# Achieve Sync: lines up everyone's recordings on a timeline, from the log kept by Achieve Together,
# by matching the audio, or both.
# Workspace > Scripts > Achieve Sync. Select the bin with the footage to place first. Bins inside it count too.
#
# Resolve's own Python shows the window and builds the timeline. Audio matching needs numpy, so for that
# the script starts itself again in the system's Python: "Achieve Sync.py" --engine job.json

import datetime
import functools
import glob
import hashlib
import json
import os
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

# Only loaded by the engine. Resolve's Python may not have it, or may crash loading it.
np = None

WINDOWS = os.name == "nt"
NO_WINDOW = {"creationflags": subprocess.CREATE_NO_WINDOW} if WINDOWS else {}
STATUS_TEXT = {
    "exact": "from the log",
    "approx": "from the log, within a second",
    "anchor": "reference",
    "ok": "matched by audio",
    "weak": "matched by audio, check",
    "logged": "from the log, audio didn't match",
}
CHECK = ("approx", "weak")
HOW_TEXT = {"size": " (renamed file)", "time": " (renamed file, going by when it was recorded, check)"}
# Between sessions placed on the same timeline.
GAP_SECONDS = 5


# Must match data_dir() in src-tauri/src/lib.rs.
def data_dir():
    if WINDOWS:
        base = os.environ["APPDATA"]
    else:
        base = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    folder, old = os.path.join(base, "Achieve Together"), os.path.join(base, "Achiv Together")
    # The app stays in the folder from 0.1.0 if it couldn't rename it.
    return old if os.path.isdir(old) and not os.path.isdir(folder) else folder


TOOLS_DIR = os.path.join(data_dir(), "resolve")


def load_config():
    try:
        with open(os.path.join(TOOLS_DIR, "config.json"), encoding="utf-8") as fh:
            return json.load(fh)
    except (OSError, ValueError):
        return {}


CONFIG = load_config()


def tool_path(name):
    configured = CONFIG.get(name)
    if configured and os.path.isfile(configured):
        return configured
    return shutil.which(name)


def python_path():
    # sys.executable inside Resolve is Resolve itself, so look for a real interpreter.
    # The app has already run the one it wrote down, wherever that is.
    configured = CONFIG.get("python")
    if configured and os.path.isfile(configured):
        return configured
    if WINDOWS:
        candidates = [shutil.which("python"), shutil.which("python3")]
    else:
        candidates = [shutil.which("python3"), "/usr/bin/python3", "/usr/local/bin/python3"]
    for candidate in candidates:
        # WindowsApps holds the Microsoft Store stub that opens the Store instead of running Python.
        if candidate and os.path.isfile(candidate) and "WindowsApps" not in candidate:
            return candidate
    return None


def clean_env():
    # Resolve runs with LD_LIBRARY_PATH=/opt/resolve/libs (plus any LD_PRELOAD shims); system ffmpeg,
    # ffprobe and python crash against those libraries if they inherit it.
    env = dict(os.environ)
    for key in ("LD_LIBRARY_PATH", "LD_PRELOAD", "PYTHONHOME", "PYTHONPATH"):
        env.pop(key, None)
    return env


def embedded_audio_streams(path):
    out = subprocess.run(
        [tool_path("ffprobe") or "ffprobe", "-v", "error", "-select_streams", "a", "-show_entries", "stream=index",
         "-of", "csv=p=0", path],
        capture_output=True, text=True, timeout=30, env=clean_env(), **NO_WINDOW,
    )
    return len([line for line in out.stdout.splitlines() if line.strip()])


# OBS says "started" this long before the first frame.
START_LAG = 0.02
# OBS says "split" about this long after the new file began.
SPLIT_LATE = 0.3
# Adding up file lengths should land this close to the logged split, or a file is missing between.
CHAIN_SLACK = 3.0
SESSION_GAP = 3600.0
# Files from different players never start and end together, so tiny overlaps mean nothing.
MIN_OVERLAP = 10.0
# How long a file is taken to be if the log never saw it end. OBS splits every 59 minutes.
UNKNOWN_LENGTH = 59 * 60.0
# Files smaller than this can share a size by chance.
TELLING_SIZE = 1_000_000
# How far a player's own clock may be off, for the start time OBS writes into files.
CLOCK_SLACK = 30.0
LENGTH_SLACK = 10.0
CHAPTER_SLACK = 5.0


def plain_name(name):
    """Google Drive and browsers turn "a.mp4" into "a (1).mp4" when the name is taken."""
    stem, ext = os.path.splitext(name)
    return re.sub(r"\s*\(\d+\)$", "", stem).lower() + ext.lower()


def logged_files(log):
    """Every file in the log as a dict, recordings in order."""
    out = []
    for player in log["players"]:
        sizes = {}
        for name, size in player["sizes"]:
            sizes.setdefault(name, set()).add(size)
        renamed = dict(player.get("renamed", []))
        for number, recording in enumerate(player["recordings"]):
            begins = [f["at"] / 1000.0 for f in recording["files"]]
            last = begins[-1] + UNKNOWN_LENGTH if recording["end"] is None else recording["end"] / 1000.0
            for part, (f, end) in enumerate(zip(recording["files"], begins[1:] + [last])):
                out.append({
                    "player": player["name"], "player_id": player["id"], "name": renamed.get(f["name"], f["name"]),
                    "logged_name": f["name"], "at": f["at"] / 1000.0, "end": end, "sizes": sizes.get(f["name"], set()),
                    "recording": (player["id"], number), "part": part, "rough": recording["rough"],
                    "ended": recording["end"] is not None or part < len(recording["files"]) - 1,
                })
    return out


def match_clips(clips, files):
    """Pair clips with logged files. clips: [{id, name, size, bins}]. Returns {clip id: file}."""
    by_name = {}
    for f in files:
        for name in {plain_name(f["name"]), plain_name(f["logged_name"])}:
            by_name.setdefault(name, []).append(f)
    pairs, taken = {}, set()

    def options(clip):
        return [f for f in by_name.get(plain_name(clip["name"]), []) if id(f) not in taken]

    def take(clip, f):
        pairs[clip["id"]] = f
        taken.add(id(f))

    def in_own_bin(clip, f):
        return f["player"].lower() in [b.lower() for b in clip["bins"]]

    # Certain matches first, so they can't be used up by a guess.
    for clip in clips:
        same = [f for f in options(clip) if clip["size"] in f["sizes"]]
        same.sort(key=lambda f: not in_own_bin(clip, f))
        if same:
            take(clip, same[0])
    for clip in clips:
        if clip["id"] in pairs:
            continue
        # A known size that differs means it's another file with the same name.
        unsized = [f for f in options(clip) if not f["sizes"]]
        own = [f for f in unsized if in_own_bin(clip, f)]
        if len(own) == 1 or len(unsized) == 1:
            take(clip, (own if len(own) == 1 else unsized)[0])
    return pairs


@functools.lru_cache(maxsize=None)
def look_inside(path):
    """What OBS wrote into a file: when it was started, and its chapters as (seconds, title)."""
    try:
        out = subprocess.run(
            [tool_path("ffprobe") or "ffprobe", "-v", "error", "-show_entries", "format_tags=creation_time",
             "-show_chapters", "-of", "json", path],
            capture_output=True, text=True, encoding="utf-8", timeout=30, env=clean_env(), **NO_WINDOW,
        )
        info = json.loads(out.stdout)
        made = info.get("format", {}).get("tags", {}).get("creation_time")
        made = datetime.datetime.fromisoformat(made.replace("Z", "+00:00")).timestamp() if made else None
        chapters = [(float(c["start_time"]), c.get("tags", {}).get("title", "")) for c in info.get("chapters", [])]
        return made, chapters
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        return None, []


def match_renamed(clips, files, pairs, unlocks):
    """Add clips whose name isn't in the log to `pairs`. Returns {clip id: "size" or "time"}."""
    how, taken = {}, {id(f) for f in pairs.values()}
    names = {f["player_id"]: f["player"] for f in files}
    # Another copy of a clip that has its place already must not take someone else's.
    known_sizes = {c["size"] for c in clips if c["id"] in pairs}

    def take(clip, f, by):
        pairs[clip["id"]] = f
        taken.add(id(f))
        known_sizes.add(clip["size"])
        how[clip["id"]] = by

    def left():
        return [c for c in clips if c["id"] not in pairs and c["size"] not in known_sizes]

    def named(clip):
        """The players this clip says it's from, by its bins or else its name."""
        bins = {b.lower() for b in clip["bins"]}
        found = {p for p, name in names.items() if name.lower() in bins}
        stem = clip["name"].lower()
        return found or {p for p, name in names.items() if re.search(rf"(?<!\w){re.escape(name.lower())}(?!\w)", stem)}

    def narrow(clip, options):
        own = named(clip)
        return [f for f in options if f["player_id"] in own] if own else options

    for clip in left():
        if clip["size"] < TELLING_SIZE or clip["size"] in known_sizes:
            continue
        options = [f for f in files if id(f) not in taken and clip["size"] in f["sizes"]]
        if len(options) > 1:
            options = narrow(clip, options)
        if len(options) == 1:
            take(clip, options[0], "size")

    def chapters_of(f, chapters):
        """How many of the chapters are this player's unlocks, at the right moment."""
        return sum(any(u["player"] == f["player_id"] and u["achievement"] == title
                       and abs(f["at"] + at - u["at"] / 1000.0) <= CHAPTER_SLACK for u in unlocks)
                   for at, title in chapters)

    def recorded_then(clip):
        made, chapters = look_inside(clip["path"])
        if made is None:
            return []
        options = [f for f in files if id(f) not in taken and abs(made - f["at"]) <= CLOCK_SLACK
                   and (not f["ended"] or abs(f["end"] - f["at"] - clip["duration"]) <= LENGTH_SLACK)]
        # Everyone's files split at the same moment, so the time alone rarely says whose it is.
        scores = [chapters_of(f, chapters) for f in options]
        if any(scores):
            return [f for f, score in zip(options, scores) if score == max(scores)]
        return narrow(clip, options)

    # Each one placed can leave only one place for another.
    found = True
    while found:
        found = False
        for clip in left():
            options = recorded_then(clip)
            if len(options) == 1:
                take(clip, options[0], "time")
                found = True
    return how


def logged_starts(clips, pairs):
    """Work out when each matched clip starts. Returns {clip id: (start, exact)}."""
    recordings = {}
    for clip in clips:
        f = pairs.get(clip["id"])
        if f:
            recordings.setdefault(f["recording"], []).append((f["part"], f, clip))
    starts = {}
    for parts in recordings.values():
        parts.sort(key=lambda p: p[0])
        previous = None
        for part, f, clip in parts:
            if part == 0:
                start, exact = f["at"] + START_LAG, not f["rough"]
            else:
                start, exact = f["at"] - SPLIT_LATE, False
            if previous and previous[0] == part - 1:
                chained = previous[1] + previous[2]
                if abs(chained - f["at"]) <= CHAIN_SLACK:
                    # Splits lose no frames, so this beats the logged time.
                    start, exact = chained, previous[3]
            starts[clip["id"]] = (start, exact)
            previous = (part, start, clip["duration"], exact)
    return starts


def sessions(clips, starts):
    """Group placed clips, starting anew wherever nobody recorded for a while."""
    placed = sorted((c for c in clips if c["id"] in starts), key=lambda c: starts[c["id"]][0])
    groups, end = [], None
    for clip in placed:
        start = starts[clip["id"]][0]
        if end is None or start - end > SESSION_GAP:
            groups.append([])
            end = start
        groups[-1].append(clip)
        end = max(end, start + clip["duration"])
    return groups


def missing_files(files, pairs, groups, starts):
    """Logged files that aren't imported but were recorded at the same time as clips that are."""
    found = {id(f) for f in pairs.values()}
    spans = [(min(starts[c["id"]][0] for c in g), max(starts[c["id"]][0] + c["duration"] for c in g))
             for g in groups]
    return [f for f in files if id(f) not in found
            and any(min(f["end"], end) - max(f["at"], start) > MIN_OVERLAP for start, end in spans)]


def audio_job(group, extra, pairs, starts, owner, reference):
    """The engine's input: everyone's clips, with where the log says they are if it knows."""
    players = {}
    for clip in group:
        start, exact = starts[clip["id"]]
        players.setdefault(pairs[clip["id"]]["player"], []).append(
            {"id": clip["id"], "path": clip["path"], "hint": start, "window": 2.0 if exact else 6.0})
    for clip in extra:
        players.setdefault(owner(clip), []).append({"id": clip["id"], "path": clip["path"]})
    return {"anchor_player": reference, "players": [{"name": n, "files": f} for n, f in players.items()]}


def absolute(results, starts):
    """Put the engine's offsets, which start at zero, back on the shared clock if there is one."""
    placed = [r for r in results if r["offset"] is not None]
    shift = 0.0
    if starts:
        known = [r for r in placed if r["id"] in starts]
        if not known:
            return {}
        fixed = next((r for r in known if r["status"] == "anchor"), known[0])
        shift = starts[fixed["id"]][0] - fixed["offset"]
    return {r["id"]: dict(r, start=r["offset"] + shift) for r in placed}


ENGINE_VERSION = 1
SR = 8000
HOP = 80
WIN = 256
FPS = SR / HOP
N_BANDS = 16
PROBE_SEC = 120.0
EDGE_SKIP_SEC = 3.0
LINE_TOL_SEC = 0.08
MAX_DRIFT = 5e-4
MASTER_CHUNK = int(300 * FPS)
MIN_PEAK = 0.03
MIN_RATIO = 1.5
MIN_COVERAGE = 0.5
if WINDOWS:
    CACHE_DIR = os.path.join(os.environ.get("LOCALAPPDATA") or os.path.expanduser("~"), "achieve-sync-cache")
else:
    CACHE_DIR = os.path.join(os.path.expanduser("~"), ".cache", "achieve-sync")


def emit(**msg):
    print(json.dumps(msg), flush=True)


@functools.lru_cache(maxsize=None)
def band_matrix():
    freqs = np.fft.rfftfreq(WIN, 1.0 / SR)
    edges = np.geomspace(100.0, 3800.0, N_BANDS + 1)
    m = np.zeros((len(freqs), N_BANDS), np.float32)
    for b in range(N_BANDS):
        m[(freqs >= edges[b]) & (freqs < edges[b + 1]), b] = 1.0
    # Low bands can be narrower than one FFT bin; give them the nearest bin.
    for b in range(N_BANDS):
        if not m[:, b].any():
            m[np.argmin(np.abs(freqs - edges[b])), b] = 1.0
    return m


def decode_command(path, n_streams):
    cmd = [tool_path("ffmpeg"), "-nostdin", "-v", "error", "-i", path, "-vn"]
    if n_streams == 1:
        cmd += ["-map", "0:a:0"]
    else:
        # OBS multi-track files: mix every track so the shared voice chat track is included.
        inputs = "".join(f"[0:a:{i}]" for i in range(n_streams))
        cmd += ["-filter_complex", f"{inputs}amix=inputs={n_streams}:normalize=0[a]", "-map", "[a]"]
    return cmd + ["-ac", "1", "-ar", str(SR), "-f", "s16le", "-"]


def log_band_energies(path, on_progress):
    n_streams = embedded_audio_streams(path)
    if n_streams == 0:
        raise RuntimeError("no audio stream")
    proc = subprocess.Popen(decode_command(path, n_streams), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            **NO_WINDOW)
    hann = np.hanning(WIN).astype(np.float32)
    chunk_bytes = SR * 2 * 60
    tail = np.zeros(0, np.float32)
    odd = b""
    parts = []
    decoded = 0.0
    while True:
        buf = proc.stdout.read(chunk_bytes)
        if not buf:
            break
        buf = odd + buf
        if len(buf) % 2:
            odd, buf = buf[-1:], buf[:-1]
        else:
            odd = b""
        x = np.concatenate([tail, np.frombuffer(buf, "<i2").astype(np.float32) / 32768.0])
        n_frames = (len(x) - WIN) // HOP + 1
        if n_frames > 0:
            frames = np.lib.stride_tricks.sliding_window_view(x, WIN)[::HOP][:n_frames]
            power = np.abs(np.fft.rfft(frames * hann, axis=1)) ** 2
            parts.append((power @ band_matrix()).astype(np.float32))
            tail = x[n_frames * HOP:]
        else:
            tail = x
        decoded += len(buf) / 2 / SR
        on_progress(decoded)
    err = proc.stderr.read().decode(errors="replace").strip()
    if proc.wait() != 0:
        raise RuntimeError(f"ffmpeg failed: {err[-300:]}")
    if not parts:
        raise RuntimeError("no audio decoded")
    return np.log10(np.concatenate(parts) + 1e-9).astype(np.float32)


def onset_features(energies):
    flux = np.maximum(np.diff(energies, axis=0, prepend=energies[:1]), 0.0)
    flux -= flux.mean(axis=0)
    std = flux.std(axis=0)
    std[std < 1e-6] = 1.0
    return (flux / std).astype(np.float32)


def cache_path(path):
    st = os.stat(path)
    key = f"{ENGINE_VERSION}|{os.path.realpath(path)}|{st.st_size}|{st.st_mtime_ns}"
    return os.path.join(CACHE_DIR, hashlib.sha1(key.encode()).hexdigest() + ".npy")


def load_features(path, on_progress):
    cp = cache_path(path)
    if os.path.exists(cp):
        return onset_features(np.load(cp).astype(np.float32))
    energies = log_band_energies(path, on_progress)
    os.makedirs(CACHE_DIR, exist_ok=True)
    np.save(cp + ".tmp.npy", energies.astype(np.float16))
    os.replace(cp + ".tmp.npy", cp)
    return onset_features(energies)


class Master:
    """Average of the features of every placed recording, on a shared clock."""

    def __init__(self, files, placed):
        # Drifting files are laid down in chunks so the master stays aligned along their whole length.
        pieces = []
        for fid, (offset, slope) in placed.items():
            f = files[fid]["feat"]
            step = len(f) if slope == 0 else MASTER_CHUNK
            for a in range(0, len(f), step):
                t_mid = (a + min(step, len(f) - a) / 2) / FPS
                pieces.append((round((a / FPS + offset + slope * t_mid) * FPS), f[a:a + step]))
        self.origin = min(s for s, _ in pieces)
        n = max(s + len(f) for s, f in pieces) - self.origin
        self.y = np.zeros((n, N_BANDS), np.float32)
        count = np.zeros(n, np.float32)
        for s, f in pieces:
            i = s - self.origin
            self.y[i:i + len(f)] += f
            count[i:i + len(f)] += 1
        covered = count > 0
        self.y[covered] /= count[covered, None]
        self.covered = covered.astype(np.float64)
        self._fft_cache = {}

    def _spectra(self, p):
        if p not in self._fft_cache:
            n = len(self.y)
            lp = n + 2 * p
            nfft = 1 << int(np.ceil(np.log2(lp + p)))
            yp = np.zeros((lp, N_BANDS), np.float32)
            yp[p:p + n] = self.y
            spectra = [np.fft.rfft(yp[:, b], nfft) for b in range(N_BANDS)]
            row = yp.sum(axis=1, dtype=np.float64)
            row2 = (yp.astype(np.float64) ** 2).sum(axis=1)
            cov = np.zeros(lp)
            cov[p:p + n] = self.covered
            self._fft_cache = {p: (nfft, spectra, window_sums(row, p), window_sums(row2, p), window_sums(cov, p) / p)}
        return self._fft_cache[p]

    def correlate(self, x):
        """Normalised cross-correlation of probe x at every lag. Lag k puts the probe start at master frame k - len(x)."""
        p = len(x)
        nfft, spectra, s1, s2, coverage = self._spectra(p)
        n_lags = len(self.y) + p + 1
        c = np.zeros(n_lags)
        for b in range(N_BANDS):
            conv = np.fft.irfft(spectra[b] * np.fft.rfft(x[::-1, b], nfft), nfft)
            c += conv[p - 1:p - 1 + n_lags]
        n = x.size
        sx = float(x.sum(dtype=np.float64))
        var_x = float((x.astype(np.float64) ** 2).sum()) - sx * sx / n
        var_y = s2 - s1 * s1 / n
        valid = (var_y > 1e-6 * n) & (coverage >= MIN_COVERAGE) & (var_x > 1e-6 * n)
        out = np.zeros(n_lags)
        out[valid] = (c[valid] - sx * s1[valid] / n) / np.sqrt(var_x * var_y[valid])
        return out


def window_sums(a, w):
    cs = np.concatenate([[0.0], np.cumsum(a)])
    return cs[w:] - cs[:-w]


def best_peak(ncc):
    k = int(np.argmax(ncc))
    peak = float(ncc[k])
    frac = 0.0
    if 0 < k < len(ncc) - 1:
        a, b, c = ncc[k - 1], ncc[k], ncc[k + 1]
        denom = a - 2 * b + c
        if denom < 0:
            frac = float(np.clip(0.5 * (a - c) / denom, -0.5, 0.5))
    guard = int(0.5 * FPS)
    rest = ncc.copy()
    rest[max(0, k - guard):k + guard + 1] = -np.inf
    second = float(rest.max()) if np.isfinite(rest).any() else 0.0
    return k + frac, peak, peak / max(second, 1e-3)


def probe_starts(n_frames):
    p = int(PROBE_SEC * FPS)
    skip = int(EDGE_SKIP_SEC * FPS)
    usable = n_frames - 2 * skip
    if usable <= p:
        return max(int(0.3 * FPS), n_frames - 2 * skip), [skip if usable > 0 else 0]
    count = int(np.clip(round(n_frames / FPS / 600.0) + 2, 3, 16))
    return p, [int(s) for s in np.linspace(skip, n_frames - skip - p, count)]


def outside(ncc, expected_lag, window_sec):
    """Drop every lag that the hint rules out."""
    out = np.full(len(ncc), -np.inf)
    a = max(0, int(np.floor(expected_lag - window_sec * FPS)))
    b = min(len(ncc), int(np.ceil(expected_lag + window_sec * FPS)) + 1)
    if a < b:
        out[a:b] = ncc[a:b]
    return out


def match_audio(master, feat, expected=None, window=0.0):
    p, starts = probe_starts(len(feat))
    p = min(p, len(feat))
    probes = []
    for s in starts:
        x = feat[s:s + p]
        if len(x) < p or x.std() < 1e-3:
            continue
        ncc = master.correlate(x)
        if expected is not None:
            ncc = outside(ncc, (expected + s / FPS) * FPS + p - master.origin, window)
            if not np.isfinite(ncc).any():
                continue
        lag, peak, ratio = best_peak(ncc)
        file_start = (lag - p + master.origin) / FPS - s / FPS
        probes.append({"t": s / FPS, "offset": file_start, "peak": peak, "ratio": ratio})

    good = [pr for pr in probes if pr["peak"] >= MIN_PEAK and pr["ratio"] >= MIN_RATIO]
    best, slope, intercept = fit_drift_line(good)

    duration = len(feat) / FPS
    result = {
        "probes": len(probes),
        "agree": len(best),
        "peak": max((q["peak"] for q in best), default=max((q["peak"] for q in probes), default=0.0)),
        "ratio": max((q["ratio"] for q in best), default=0.0),
        "slope": 0.0,
        "drift_ms": 0.0,
    }
    if len(best) >= 2:
        result["offset"] = intercept
        result["slope"] = slope
        result["drift_ms"] = slope * duration * 1000.0
        result["status"] = "ok" if len(best) * 2 > len(probes) else "weak"
    elif len(best) == 1 and (len(starts) == 1 or best[0]["ratio"] >= 2.0):
        result["offset"] = best[0]["offset"]
        result["status"] = "weak"
    else:
        result["status"] = "failed"
    return result


def fit_drift_line(good):
    """Robustly fit offset = intercept + slope * t through the probe matches (RANSAC over probe pairs).

    Recordings from different machines, or a Twitch VOD against a local file, run at very slightly
    different speeds, so the offset creeps by tens of ms per hour.
    """
    if not good:
        return [], 0.0, 0.0
    candidates = [(0.0, q["offset"]) for q in good]
    for i, a in enumerate(good):
        for b in good[i + 1:]:
            if abs(b["t"] - a["t"]) > 1.0:
                slope = (b["offset"] - a["offset"]) / (b["t"] - a["t"])
                if abs(slope) <= MAX_DRIFT:
                    candidates.append((slope, a["offset"] - slope * a["t"]))
    best = []
    for slope, intercept in candidates:
        inliers = [q for q in good if abs(q["offset"] - (intercept + slope * q["t"])) <= LINE_TOL_SEC]
        if (len(inliers), sum(q["peak"] for q in inliers)) > (len(best), sum(q["peak"] for q in best)):
            best = inliers
    ts = np.array([q["t"] for q in best])
    offs = np.array([q["offset"] for q in best])
    if len(best) >= 2 and np.ptp(ts) > 1.0:
        slope, intercept = np.polyfit(ts, offs, 1)
        return best, float(slope), float(intercept)
    return best, 0.0, float(np.median(offs))


def align(job):
    """Find where each recording sits relative to the others by cross-correlating their audio.

    job: {"anchor_player": name or None, "players": [{"name", "files": [{"id", "path"}]}]}. A file can also
    say where it should be ("hint", seconds) and how far off that may be ("window"). Then only that range
    is searched, and the hint is used when the audio doesn't match.
    """
    files = {}
    order = []
    for player in job["players"]:
        for f in player["files"]:
            files[f["id"]] = {"player": player["name"], "path": f["path"], "name": os.path.basename(f["path"]),
                              "hint": f.get("hint"), "window": f.get("window", 5.0)}
            order.append(f["id"])
    if not order:
        raise RuntimeError("no recordings")

    for i, fid in enumerate(order):
        info = files[fid]

        def progress(sec, i=i, info=info):
            emit(type="progress", stage="analyse", index=i, total=len(order), file=info["name"], seconds=sec)

        progress(0.0)
        try:
            info["feat"] = load_features(info["path"], progress)
        except Exception as e:
            info["error"] = str(e)
            emit(type="log", msg=f"{info['name']}: {e}")
    usable = [fid for fid in order if "feat" in files[fid]]
    if not usable:
        raise RuntimeError("no readable audio in any recording")

    anchor_pool = [fid for fid in usable if files[fid]["player"] == job.get("anchor_player")] or usable
    # Everything else is placed relative to the anchor, so its own hint has to be known.
    anchor_pool = [fid for fid in anchor_pool if files[fid]["hint"] is not None] or anchor_pool
    anchor = max(anchor_pool, key=lambda fid: len(files[fid]["feat"]))
    placed = {anchor: (0.0, 0.0)}
    results = {anchor: {"status": "anchor", "offset": 0.0, "slope": 0.0, "probes": 0, "agree": 0, "peak": 1.0, "ratio": 0.0, "drift_ms": 0.0}}
    pending = sorted((fid for fid in usable if fid != anchor), key=lambda fid: -len(files[fid]["feat"]))

    def expected(fid):
        hint, zero = files[fid]["hint"], files[anchor]["hint"]
        return None if hint is None or zero is None else hint - zero

    master = Master(files, placed)
    while pending:
        progressed = False
        for fid in list(pending):
            emit(type="progress", stage="sync", file=files[fid]["name"], placed=len(placed), total=len(usable))
            res = match_audio(master, files[fid]["feat"], expected(fid), files[fid]["window"])
            results[fid] = res
            if res["status"] != "failed":
                placed[fid] = (res["offset"], res["slope"])
                pending.remove(fid)
                master = Master(files, placed)
                progressed = True
                emit(type="log", msg=f"{files[fid]['name']}: {res['offset']:+.3f}s ({res['status']}, {res['agree']}/{res['probes']} probes, drift {res['drift_ms']:+.0f} ms)")
        if not progressed:
            break

    for fid in order:
        if fid not in placed and expected(fid) is not None:
            placed[fid] = (expected(fid), 0.0)
            results[fid] = {**results.get(fid, {}), "status": "logged", "slope": 0.0, "drift_ms": 0.0}

    shift = min(offset for offset, _ in placed.values())
    out = []
    for fid in order:
        info = files[fid]
        res = results.get(fid, {"status": "failed"})
        entry = {
            "id": fid,
            "player": info["player"],
            "name": info["name"],
            "status": "error" if "error" in info and fid not in placed else res["status"],
            "error": info.get("error", ""),
            "duration": len(info["feat"]) / FPS if "feat" in info else 0.0,
        }
        for key in ("probes", "agree", "peak", "ratio", "slope", "drift_ms"):
            entry[key] = res.get(key, 0)
        entry["offset"] = placed[fid][0] - shift if fid in placed else None
        out.append(entry)

    for player in job["players"]:
        spans = sorted((e["offset"], e["offset"] + e["duration"], e["name"]) for e in out
                       if e["player"] == player["name"] and e["offset"] is not None)
        for (s0, e0, n0), (s1, _, n1) in zip(spans, spans[1:]):
            if s1 < e0 - 1.0:
                emit(type="log", msg=f"warning: {n0} and {n1} ({player['name']}) overlap by {e0 - s1:.1f}s, one is probably misplaced")
    return out


def engine(job_path):
    """Prints progress and the result as JSON lines."""
    global np
    try:
        import numpy as np
        with open(job_path, encoding="utf-8") as fh:
            job = json.load(fh)
        emit(type="result", files=align(job))
    except Exception as e:
        emit(type="error", msg=str(e))
        sys.exit(1)


def clip_seconds(clip):
    try:
        return int(clip.GetClipProperty("Frames")) / float(clip.GetClipProperty("FPS"))
    except (TypeError, ValueError, ZeroDivisionError):
        return 0.0


def audio_track_count(clip):
    """How many audio tracks the clip occupies on a timeline (one per embedded stream)."""
    try:
        count = embedded_audio_streams(clip.GetClipProperty("File Path"))
        if count:
            return count
    except (OSError, subprocess.SubprocessError):
        pass
    # Guess stereo streams; too many tracks is harmless, too few breaks the layout.
    try:
        return max(1, (int(clip.GetClipProperty("Audio Ch") or 2) + 1) // 2)
    except ValueError:
        return 2


def seconds_to_tc(seconds, fps):
    base = max(1, round(fps))
    seconds, frame = divmod(int(round(seconds * fps)), base)
    return "%02d:%02d:%02d:%02d" % (seconds // 3600, seconds // 60 % 60, seconds % 60, frame)


def position(seconds):
    minutes, seconds = divmod(seconds, 60)
    return "%d:%02d:%06.3f" % (minutes // 60, minutes % 60, seconds)


def frame_rate(value):
    try:
        return float(str(value).split()[0])
    except (ValueError, IndexError):
        return 0.0


def unique_timeline_name(project, name):
    existing = {project.GetTimelineByIndex(i).GetName() for i in range(1, project.GetTimelineCount() + 1)}
    if name not in existing:
        return name
    n = 2
    while f"{name} {n}" in existing:
        n += 1
    return f"{name} {n}"


def plan_segments(clips, tl_fps, start, cut_drift):
    """Work out (startFrame, endFrame, recordFrame) pieces for one player's clips, sorted by offset.

    clips: [(clip_fps, frames, offset_sec, slope)]. A drifting clip is cut into pieces short enough
    that none of it is ever more than half a timeline frame off.
    """
    max_err = 0.5 / tl_fps
    plans = []
    for clip_fps, frames, offset, slope in clips:
        if cut_drift and abs(slope) * frames / clip_fps > max_err:
            step = max(int(60 * clip_fps), int(2 * max_err / abs(slope) * clip_fps))
            bounds = list(range(0, frames, step)) + [frames]
        else:
            bounds = [0, frames]
        plans.append([
            [a, b, start + round((a / clip_fps + offset + slope * (a + b) / 2 / clip_fps) * tl_fps)]
            for a, b in zip(bounds, bounds[1:])
        ])

    # Pieces of one clip butt up against each other (filling the 1 frame drift jump by repeating a
    # source frame), and a clip running into the next split file is trimmed, because Resolve would
    # otherwise shove the later piece along instead of overlapping.
    for ci, segs in enumerate(plans):
        clip_fps, frames = clips[ci][0], clips[ci][1]
        for si, seg in enumerate(segs):
            a, b, rec = seg
            if si + 1 < len(segs):
                seg[1] = min(frames, a + round((segs[si + 1][2] - rec) * clip_fps / tl_fps))
            elif ci + 1 < len(plans):
                seg[1] = min(b, a + round((plans[ci + 1][0][2] - rec) * clip_fps / tl_fps))
            seg[1] = max(seg[1], a + 1)
    return plans


def script_path():
    # Resolve doesn't always say where a script is, so the app writes it down when it installs this.
    for path in (globals().get("__file__"), CONFIG.get("script")):
        if path and os.path.isfile(path):
            return path
    raise RuntimeError("Can't find the script's own file. Install it again from Achieve Together.")


def missing_tools():
    """What audio matching needs and this PC doesn't seem to have."""
    found = {"Python": python_path(), "ffmpeg": tool_path("ffmpeg"), "ffprobe": tool_path("ffprobe")}
    return [name for name, path in found.items() if not path]


class EngineRun:
    def __init__(self, job):
        fd, self.job_path = tempfile.mkstemp(prefix="achieve-sync-", suffix=".json")
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(job, fh)
        self.lines = queue.Queue()
        self.stderr = []
        self.proc = subprocess.Popen(
            [python_path(), script_path(), "--engine", self.job_path],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, bufsize=1, env=clean_env(), **NO_WINDOW,
        )
        threading.Thread(target=self._pump, args=(self.proc.stdout, self.lines.put), daemon=True).start()
        threading.Thread(target=self._pump, args=(self.proc.stderr, self.stderr.append), daemon=True).start()

    @staticmethod
    def _pump(stream, sink):
        for line in stream:
            sink(line)

    def messages(self):
        while True:
            try:
                line = self.lines.get_nowait()
            except queue.Empty:
                return
            try:
                yield json.loads(line)
            except ValueError:
                continue

    def finished(self):
        return self.proc.poll() is not None and self.lines.empty()

    def stop(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.cleanup()

    def cleanup(self):
        try:
            os.remove(self.job_path)
        except OSError:
            pass


def walk_clips(folder, bins=()):
    for clip in folder.GetClipList() or []:
        yield clip, bins
    for sub in folder.GetSubFolderList() or []:
        yield from walk_clips(sub, bins + (sub.GetName(),))


def gather(root):
    """Every recording in a bin and the bins inside it."""
    clips = []
    for item, bins in walk_clips(root):
        path = item.GetClipProperty("File Path")
        duration = clip_seconds(item)
        if not path or not duration:
            continue
        try:
            size = os.path.getsize(path)
        except OSError:
            size = -1
        clips.append({
            "id": item.GetUniqueId(), "item": item, "path": path, "name": os.path.basename(path),
            "size": size, "bins": list(bins), "duration": duration, "video": bool(item.GetClipProperty("Video Codec")),
        })
    return clips


def fingerprint(root):
    """Changes when another bin is selected or clips are added, without asking about every clip."""
    clips = root.GetClipList() or []
    first = clips[0].GetUniqueId() if clips else None
    return (root.GetName(), len(clips), first, *map(fingerprint, root.GetSubFolderList() or []))


def player_bins(root):
    return [sub.GetName() for sub in root.GetSubFolderList() or []]


def load_logs():
    """Every room's log, the most recently used first."""
    paths = glob.glob(os.path.join(data_dir(), "rooms", "*.sync.json"))
    logs = []
    for path in sorted(paths, key=os.path.getmtime, reverse=True):
        try:
            with open(path, encoding="utf-8") as fh:
                log = json.load(fh)
        except (OSError, ValueError):
            continue
        if log.get("version") == 1:
            logs.append(log)
    return logs


def add_markers(timeline, at_frame, fps, start, end, unlocks, names, repeats):
    """at_frame: where `start` is, counted from the beginning of the timeline."""
    added = 0
    for u in unlocks:
        at = u["at"] / 1000.0
        if not start <= at <= end or not (u["first"] or repeats):
            continue
        frame = at_frame + int(round((at - start) * fps))
        color = "Yellow" if u["first"] else "Sand"
        note = "Unlocked by " + names.get(u["player"], "a removed player")
        # Only one marker fits on a frame, and achievements often come in pairs.
        for nudge in range(20):
            if timeline.AddMarker(frame + nudge, color, u["achievement"], note, 1):
                added += 1
                break
    return added


def timeline_items(timeline):
    for kind in ("video", "audio", "subtitle"):
        for track in range(1, timeline.GetTrackCount(kind) + 1):
            yield from timeline.GetItemListInTrack(kind, track) or []


def clips_on(timeline):
    """Ids of the media pool clips a timeline already uses."""
    sources = (item.GetMediaPoolItem() for item in timeline_items(timeline))
    return {source.GetUniqueId() for source in sources if source}


def find_tracks(timeline, kind, names):
    """Tracks for these names, side by side: the ones already called that, or unused ones, or new ones."""
    count = timeline.GetTrackCount(kind)
    current = [timeline.GetTrackName(kind, i) for i in range(1, count + 1)]
    for first in range(count - len(names) + 1):
        if current[first:first + len(names)] == names:
            return first + 1

    def unused(i):
        default = current[i - 1] == f"{kind.capitalize()} {i}"
        fits = kind == "video" or timeline.GetTrackSubType(kind, i) == "stereo"
        return default and fits and not timeline.GetItemListInTrack(kind, i)

    # Only at the end, so new tracks can continue from there.
    first = count + 1
    while first > 1 and unused(first - 1):
        first -= 1
    # An empty timeline can have more unused tracks than this player needs. Start at the lowest.
    needed = first + len(names) - 1
    while timeline.GetTrackCount(kind) < needed:
        # AppendToTimeline silently falls back to track 1 when a track doesn't exist.
        if not (timeline.AddTrack(kind) if kind == "video" else timeline.AddTrack(kind, "stereo")):
            raise RuntimeError("could not add enough tracks to the timeline")
    for i, name in enumerate(names):
        timeline.SetTrackName(kind, first + i, name)
    return first


def place_clips(project, timeline, clips, results, cut_drift, stamp, unsure):
    """Put clips after everything on the timeline, one video track per player.

    results: {id: {start, slope, status, player}}. Returns (first frame used, fps, start time, clips placed).
    stamp: also write the position and player into the clips themselves.
    unsure: says whether a clip should stand out, by its id and result.
    """
    media_pool = project.GetMediaPool()
    project.SetCurrentTimeline(timeline)
    origin = min(results[c["id"]]["start"] for c in clips)
    fps = frame_rate(timeline.GetSetting("timelineFrameRate")) or frame_rate(project.GetSetting("timelineFrameRate"))
    ends = [item.GetEnd() for item in timeline_items(timeline)]
    begin = timeline.GetStartFrame()
    if ends:
        begin = max(ends) + int(round(GAP_SECONDS * fps))

    players = {}
    for clip in sorted(clips, key=lambda c: results[c["id"]]["start"]):
        players.setdefault(results[clip["id"]]["player"], []).append(clip)
    placed = 0
    for player, own in sorted(players.items()):
        streams = max(audio_track_count(c["item"]) for c in own)
        video = find_tracks(timeline, "video", [player])
        audio = find_tracks(timeline, "audio", [player] if streams == 1 else [f"{player} {i + 1}" for i in range(streams)])
        specs = [(float(c["item"].GetClipProperty("FPS") or fps), int(c["item"].GetClipProperty("Frames")),
                  results[c["id"]]["start"] - origin, results[c["id"]].get("slope") or 0.0) for c in own]
        for clip, pieces in zip(own, plan_segments(specs, fps, begin, cut_drift)):
            parts = []
            for a, b, record in pieces:
                base = {"mediaPoolItem": clip["item"], "startFrame": a, "endFrame": b, "recordFrame": record}
                if clip["video"]:
                    parts.append(dict(base, trackIndex=video, mediaType=1))
                parts.append(dict(base, trackIndex=audio, mediaType=2))
            items = media_pool.AppendToTimeline(parts) or []
            placed += bool(items)
            if unsure(clip["id"], results[clip["id"]]):
                for item in items:
                    item.SetClipColor("Orange")
            if stamp:
                source = clip["item"]
                at = 3600.0 + results[clip["id"]]["start"] - origin
                source.SetClipProperty("Start TC", seconds_to_tc(at, float(source.GetClipProperty("FPS") or fps)))
                source.SetClipProperty("Angle", player)
                source.SetMetadata("Camera #", player)
    return begin, fps, origin, placed


class Sync:
    """Everything after pressing Sync, one session at a time."""

    def __init__(self, project, folder, timeline, log, clips, options, say):
        """timeline: where to add everything, or None to make new ones. log: None to go by audio alone.

        options: precise, repeats, cut_drift, stamp (all bool), reference and name (empty for automatic).
        """
        self.project, self.folder, self.timeline, self.log, self.say = project, folder, timeline, log, say
        self.options = options
        self.precise = options["precise"] or not log
        # Music and other sounds aren't anyone's recording, but without a log an audio file in a
        # player's bin is.
        self.clips = clips = [c for c in clips if (c["video"] if log else c["bins"])]
        used = clips_on(timeline) if timeline else set()
        self.already = {c["id"] for c in clips if c["id"] in used}
        self.unplaced = 0
        self.names = {p["id"]: p["name"] for p in log["players"]} if log else {}
        self.files = logged_files(log) if log else []
        self.pairs = match_clips(clips, self.files)
        self.how = match_renamed(clips, self.files, self.pairs, log["unlocks"]) if log else {}
        self.starts = logged_starts(clips, self.pairs)
        # Without a log everything is one session, and only audio can place it.
        self.groups = sessions(clips, self.starts) if log else [[]]
        self.extra = [c for c in clips if c["id"] not in self.pairs] if self.precise else []
        self.unlogged = len(clips) - len(self.pairs)
        self.results = {}
        self.unreadable = set()
        self.trouble = ""
        self.started = False
        self.index = 0
        self.engine = None
        self.built = []
        self.markers = 0
        self.done = False

    def owner(self, clip):
        """Whose clip it is, going by the log or else its bins."""
        if clip["id"] in self.pairs:
            return self.pairs[clip["id"]]["player"]
        if not clip["bins"]:
            return "Unknown"
        if not self.log:
            return clip["bins"][0]
        players = {name.lower(): name for name in self.names.values()}
        named = [players[b.lower()] for b in clip["bins"] if b.lower() in players]
        return named[-1] if named else clip["bins"][-1]

    def unsure(self, clip_id, result):
        return result["status"] in CHECK or self.how.get(clip_id) == "time"

    def ready(self):
        """What pressing Sync would do."""
        if not self.clips:
            return "There is no footage in this bin. Import the recordings, then select their bin."
        if not self.log:
            return f"{len(self.clips)} clip(s) will be matched by audio."
        text = f"{len(self.pairs)} of {len(self.clips)} clip(s) in this bin are in the room's log."
        if self.unlogged:
            text += " Precise can try the rest by audio."
        if self.missing():
            text += f" {len(self.missing())} recording(s) from the same time aren't in this bin, see the list."
        return text

    def logged(self, group):
        out = {}
        for clip in group:
            start, exact = self.starts[clip["id"]]
            out[clip["id"]] = {"start": start, "slope": 0.0, "status": "exact" if exact else "approx",
                               "player": self.pairs[clip["id"]]["player"]}
        return out

    def step(self):
        """Called again and again. Does a little work each time so the window stays alive."""
        self.started = True
        if self.engine:
            return self.poll()
        if self.index == len(self.groups):
            self.done = True
            return
        group = self.groups[self.index]
        if self.precise and len(group) + len(self.extra) > 1:
            self.engine = EngineRun(audio_job(group, self.extra, self.pairs, self.starts, self.owner,
                                              self.options["reference"]))
        else:
            self.build(group, self.logged(group))

    def poll(self):
        found = None
        for msg in self.engine.messages():
            if msg["type"] == "progress" and msg["stage"] == "analyse":
                self.say(f"Reading audio {msg['index'] + 1}/{msg['total']}: {msg['file']} ({int(msg['seconds']) // 60} min)")
            elif msg["type"] == "progress":
                self.say(f"Matching {msg['file']}")
            elif msg["type"] == "log":
                print("[Achieve Sync] " + msg["msg"])
            elif msg["type"] == "error":
                self.trouble = msg["msg"]
            elif msg["type"] == "result":
                found = msg["files"]
        if found is None and not self.engine.finished():
            return
        if found is None and not self.trouble:
            self.trouble = "".join(self.engine.stderr).strip()[-300:] or "it stopped early"
        self.engine.cleanup()
        self.engine = None
        if found is None and not self.log:
            raise RuntimeError("Audio matching failed: " + self.trouble)
        group = self.groups[self.index]
        results = self.logged(group)
        if found:
            self.unreadable |= {r["id"] for r in found if r["status"] == "error"}
            by_id = absolute(found, self.starts)
            extra = [c for c in self.extra if c["id"] in by_id]
            group = group + extra
            for clip in group:
                if clip["id"] in by_id:
                    results[clip["id"]] = dict(by_id[clip["id"]], player=self.owner(clip))
            self.extra = [c for c in self.extra if c["id"] not in by_id]
        self.build(group, results)

    def new_timeline(self, start):
        media_pool = self.project.GetMediaPool()
        media_pool.SetCurrentFolder(self.folder)
        name = self.options["name"]
        if not name and self.log:
            day = datetime.datetime.fromtimestamp(start).strftime("%Y-%m-%d %H.%M")
            name = f"{self.log['game']} {day}"
        name = name or f"{self.folder.GetName()} synced"
        timeline = media_pool.CreateEmptyTimeline(unique_timeline_name(self.project, name))
        if not timeline:
            raise RuntimeError("could not create the timeline")
        return timeline

    def build(self, group, results):
        self.index += 1
        # They still helped to line up the others by audio.
        group = [c for c in group if c["id"] not in self.already]
        if not group:
            return
        timeline = self.timeline or self.new_timeline(min(results[c["id"]]["start"] for c in group))
        begin, fps, origin, placed = place_clips(self.project, timeline, group, results,
                                                 self.options["cut_drift"], self.options["stamp"], self.unsure)
        end = max(results[c["id"]]["start"] + c["duration"] for c in group)
        if self.log:
            self.markers += add_markers(timeline, begin - timeline.GetStartFrame(), fps, origin, end,
                                        self.log["unlocks"], self.names, self.options["repeats"])
        self.unplaced += len(group) - placed
        for clip in group:
            result = results[clip["id"]]
            self.results[clip["id"]] = dict(result, position=result["start"] - origin)
        if timeline.GetName() not in self.built:
            self.built.append(timeline.GetName())

    def stop(self):
        if self.engine:
            self.engine.stop()

    def summary(self):
        if not self.built:
            if self.already:
                return "Everything in this bin is already on the timeline."
            if not self.log:
                return "Nothing could be matched. Check that the recordings overlap and share some audio."
            return ("None of the clips in this bin are in the room's log. Check that they are the original files, "
                    "or choose to match by audio only.")
        where = f"'{self.built[0]}'" if len(self.built) == 1 else f"{len(self.built)} new timelines"
        markers = f" and {self.markers} unlock markers" if self.log else ""
        text = f"Put {len(self.results) - self.unplaced} clips{markers} on {where}."
        if self.trouble:
            text += f" Audio matching failed, so logged times were used: {self.trouble}"
        if self.unplaced:
            text += f" Resolve refused {self.unplaced} clip(s), check that the tracks aren't locked."
        if self.already:
            text += f" {len(self.already)} clip(s) were already there and were skipped."
        check = sum(self.unsure(id, r) for id, r in self.results.items())
        if check:
            text += f" {check} clip(s) are orange, check their position."
        lost = len(self.extra) if self.precise else self.unlogged
        gone = self.missing()
        if lost and not self.log:
            text += f" {lost} clip(s) couldn't be matched and were left out."
        elif lost:
            text += f" {lost} clip(s) aren't in the log" + (
                " and couldn't be matched by audio." if self.precise else ", Precise can try those by audio.")
        if gone:
            text += f" {len(gone)} recording(s) from the same time aren't in this bin, see the list."
        return text

    def missing(self):
        return missing_files(self.files, self.pairs, self.groups, self.starts) if self.log else []

    def rows(self):
        """What to list: player, file, position, result, matching probes and drift."""
        for clip in self.clips:
            found = self.results.get(clip["id"])
            row = [self.owner(clip), clip["name"], "", "", "", ""]
            how = HOW_TEXT.get(self.how.get(clip["id"]), "")
            if clip["id"] in self.already:
                row[3] = "already on the timeline"
            elif found:
                row[2:4] = position(found["position"]), STATUS_TEXT[found["status"]] + how
                if found.get("probes"):
                    row[4] = f"{found['agree']}/{found['probes']}"
                if abs(found.get("drift_ms", 0)) >= 1:
                    row[5] = f"{found['drift_ms']:+.0f} ms"
            elif clip["id"] in self.unreadable:
                row[3] = "unreadable"
            elif clip["id"] in self.pairs:
                row[3] = "in the log" + how
            elif not self.log and not self.started:
                row[3] = "to be matched by audio"
            else:
                row[3] = "not in the log" if self.log else "no match"
            yield row
        for f in self.missing():
            yield [f["player"], f["name"], "", "missing from this bin", "", ""]


def main(bmd):
    resolve = bmd.scriptapp("Resolve")
    project = resolve.GetProjectManager().GetCurrentProject()
    media_pool = project.GetMediaPool()
    ui = resolve.Fusion().UIManager
    disp = bmd.UIDispatcher(ui)
    logs = load_logs()

    def field(label, widget):
        return ui.HGroup({"Weight": 0}, [ui.Label({"Text": label, "Weight": 0.2}), widget])

    win = disp.AddWindow({"ID": "AchieveSyncWin", "WindowTitle": "Achieve Sync", "Geometry": [200, 150, 860, 680]}, [
        ui.VGroup({"Spacing": 6}, [
            field("Room:", ui.ComboBox({"ID": "Room", "Weight": 0.8})),
            field("Footage from:", ui.Label({"ID": "Bin", "Weight": 0.8, "WordWrap": True})),
            field("Put it on:", ui.ComboBox({"ID": "Target", "Weight": 0.8})),
            field("Timeline name:", ui.LineEdit({"ID": "Name", "Weight": 0.8, "PlaceholderText": "Automatic"})),
            field("Mode:", ui.ComboBox({"ID": "Mode", "Weight": 0.8})),
            field("Reference player:", ui.ComboBox({
                "ID": "Reference", "Weight": 0.8,
                "ToolTip": "Everyone else is lined up to this player's audio, and drift is measured against it."})),
            ui.CheckBox({
                "ID": "Drift", "Weight": 0, "Checked": True,
                "Text": "Correct clock drift (cuts drifting recordings into pieces)",
                "ToolTip": "Recordings from different PCs run at slightly different speeds and slide apart over "
                           "hours. This cuts them every few minutes so they stay within half a frame. "
                           "Drift is measured from the audio."}),
            ui.CheckBox({
                "ID": "Stamp", "Weight": 0, "Checked": False,
                "Text": "Also write timecode and angle to the clips (for multicam clips synced by timecode)",
                "ToolTip": "Overwrites Start TC, Angle and Camera # on the clips in the media pool. Each session "
                           "starts at 01:00:00:00. Multicam clips can't correct drift."}),
            ui.CheckBox({"ID": "Repeats", "Weight": 0, "Checked": False,
                         "Text": "Also mark unlocks the group already had"}),
            ui.Tree({"ID": "Results", "Weight": 1, "SortingEnabled": False, "RootIsDecorated": False}),
            ui.Label({"ID": "Status", "Weight": 0, "WordWrap": True, "Text": ""}),
            ui.HGroup({"Weight": 0}, [
                ui.Button({"ID": "BtnSync", "Text": "Sync", "Weight": 1}),
                ui.Button({"ID": "BtnClose", "Text": "Close", "Weight": 1}),
            ]),
        ]),
    ])
    itm = win.GetItems()
    tree = itm["Results"]
    header = tree.NewItem()
    for col, text in enumerate(["Player", "File", "Position", "Result", "Match", "Drift"]):
        header.Text[col] = text
    tree.SetHeaderItem(header)
    tree.ColumnCount = 6
    for col, width in enumerate([110, 270, 100, 210, 60, 70]):
        tree.ColumnWidth[col] = width

    def set_status(text):
        itm["Status"].Text = text
        print("[Achieve Sync] " + text)

    itm["Target"].AddItem("The current timeline, after what's already there")
    itm["Target"].AddItem("A new timeline for each session")
    if not project.GetCurrentTimeline():
        itm["Target"].CurrentIndex = 1

    for log in logs:
        itm["Room"].AddItem(f"{log['game']} ({log['room']})")
    itm["Room"].AddItem("No room, match by audio only")
    missing = missing_tools()
    can_match = not missing
    itm["Mode"].AddItem("Quick: place clips from logged times")
    if can_match:
        itm["Mode"].AddItem("Precise: also line up the audio (slower)")
    if can_match:
        advice = "" if logs else "No rooms found on this PC, so recordings are matched by audio."
    else:
        rooms = "" if logs else f"No rooms found in {data_dir()}. "
        advice = (f"{rooms}The script is installed, but matching audio also needs {' and '.join(missing)}. "
                   "In Achieve Together, press Install next to the script again, then restart Resolve.")

    def chosen_log():
        index = itm["Room"].CurrentIndex
        return logs[index] if index < len(logs) else None

    def set_if_changed(widget, prop, value):
        if getattr(widget, prop) != value:
            setattr(widget, prop, value)

    references = []

    def show_selection():
        folder, timeline, log = media_pool.GetCurrentFolder(), project.GetCurrentTimeline(), chosen_log()
        new = itm["Target"].CurrentIndex == 1
        inside = "with the bins inside it" if log else "one bin inside it per player"
        text = f"{folder.GetName()} (the selected bin, {inside})"
        if not new:
            text += f"  →  {timeline.GetName()}" if timeline else "  →  no timeline is open"
        set_if_changed(itm["Bin"], "Text", text)
        set_if_changed(itm["Name"], "Enabled", new)
        set_if_changed(itm["Mode"], "Enabled", bool(log))
        set_if_changed(itm["Repeats"], "Enabled", bool(log))
        set_if_changed(itm["BtnSync"], "Enabled", bool(log or can_match))
        audio = not log or itm["Mode"].CurrentIndex == 1
        set_if_changed(itm["Reference"], "Enabled", audio)
        set_if_changed(itm["Drift"], "Enabled", audio)

        names = [p["name"] for p in log["players"]] if log else player_bins(folder)
        if names != references or not state["listed"]:
            index = itm["Reference"].CurrentIndex
            kept = references[index - 1] if 0 < index <= len(references) else None
            references[:] = names
            state["listed"] = True
            itm["Reference"].Clear()
            itm["Reference"].AddItem("Automatic (longest recording)")
            for name in names:
                itm["Reference"].AddItem(name)
            itm["Reference"].CurrentIndex = names.index(kept) + 1 if kept in names else 0

        now = (log and log["room"], fingerprint(folder))
        if now != state["previewed"]:
            state["previewed"] = now
            preview(folder, log)

    def preview(folder, log):
        """List the footage before anything is placed."""
        set_status("Looking at the footage...")
        tree.Clear()
        options = {"precise": False, "reference": None}
        plan = Sync(project, folder, None, log, gather(folder), options, set_status)
        fill(plan)
        ready = "Ready. " if itm["BtnSync"].Enabled and plan.clips else ""
        set_status(f"{ready}{plan.ready()} {advice}".strip())

    state = {"open": True, "sync": None, "shown": 0, "listed": False, "previewed": None}

    def on_sync(ev):
        if state["sync"]:
            return
        # The bin may have changed since the last refresh.
        show_selection()
        tree.Clear()
        folder, log = media_pool.GetCurrentFolder(), chosen_log()
        clips = gather(folder)
        if not clips:
            set_status(f"There is no footage in the bin '{folder.GetName()}'. Select another one in the Media Pool.")
            return
        if not log and len({c["bins"][0] for c in clips if c["bins"]}) < 2:
            set_status(f"Matching by audio needs one bin per player inside '{folder.GetName()}', at least two.")
            return
        timeline = None
        if itm["Target"].CurrentIndex == 0:
            timeline = project.GetCurrentTimeline()
            if not timeline:
                set_status("Open a timeline first, or choose to make new ones.")
                return
        itm["BtnSync"].Enabled = False
        reference = itm["Reference"].CurrentIndex
        options = {
            "precise": itm["Mode"].CurrentIndex == 1,
            "repeats": itm["Repeats"].Checked,
            "cut_drift": itm["Drift"].Checked,
            "stamp": itm["Stamp"].Checked,
            "reference": references[reference - 1] if reference > 0 else None,
            "name": itm["Name"].Text.strip(),
        }
        state["sync"] = Sync(project, folder, timeline, log, clips, options, set_status)

    def fill(sync):
        for texts in sync.rows():
            row = tree.NewItem()
            for col, text in enumerate(texts):
                row.Text[col] = text
            tree.AddTopLevelItem(row)

    def finish(sync):
        fill(sync)
        set_status(sync.summary())
        # A new timeline is a clip in the bin too, which must not bring the preview back.
        state["previewed"] = (sync.log and sync.log["room"], fingerprint(media_pool.GetCurrentFolder()))

    def on_close(ev):
        state["open"] = False

    win.On.AchieveSyncWin.Close = on_close
    win.On.BtnClose.Clicked = on_close
    win.On.BtnSync.Clicked = on_sync
    win.Show()
    # UITimer events don't fire reliably in Resolve 21, so pump the dispatcher manually to keep the
    # window responsive while the engine runs.
    try:
        while state["open"]:
            disp.StepLoop()
            sync = state["sync"]
            if not sync and time.time() - state["shown"] > 0.5:
                show_selection()
                state["shown"] = time.time()
            if sync:
                try:
                    sync.step()
                    if sync.done:
                        finish(sync)
                except Exception as e:
                    sync.stop()
                    sync.done = True
                    set_status(f"Stopped: {e}")
                if sync.done:
                    state["sync"] = None
                    itm["BtnSync"].Enabled = True
            time.sleep(0.05)
    finally:
        if state["sync"]:
            state["sync"].stop()
        win.Hide()


try:
    bmd
except NameError:
    bmd = None

if bmd is not None:
    main(bmd)
elif __name__ == "__main__" and sys.argv[1:2] == ["--engine"]:
    engine(sys.argv[2])
