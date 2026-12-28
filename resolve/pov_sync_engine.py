#!/usr/bin/env python3
"""Find where each recording sits relative to the others by cross-correlating audio.

From https://github.com/Sirsyorrz/resolve-pov-sync, plus hints: a file can say where it should
be ("hint", seconds) and how far off that may be ("window"). Only that range is searched, and
the hint is used when the audio doesn't match.

Runs outside Resolve (needs numpy and ffmpeg). Input is a JSON job file:
    {"anchor_player": "P2", "players": [{"name": "P1", "files": [{"id": "...", "path": "..."}]}],
     "tools": {"ffmpeg": "/path/to/ffmpeg", "ffprobe": "/path/to/ffprobe"}}   (tools is optional)
Progress and the final result are printed to stdout as JSON lines.
"""
import argparse
import hashlib
import json
import os
import subprocess
import sys

import numpy as np
from numpy.lib.stride_tricks import sliding_window_view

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
if os.name == "nt":
    CACHE_DIR = os.path.join(os.environ.get("LOCALAPPDATA") or os.path.expanduser("~"), "resolve-pov-sync-cache")
else:
    CACHE_DIR = os.path.join(os.path.expanduser("~"), ".cache", "resolve-pov-sync")
# Resolve starts the engine without a console; without this every ffmpeg call flashes a window on Windows.
NO_WINDOW = {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}
TOOLS = {"ffmpeg": "ffmpeg", "ffprobe": "ffprobe"}


def emit(**msg):
    print(json.dumps(msg), flush=True)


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


BANDS = band_matrix()
HANN = np.hanning(WIN).astype(np.float32)


def audio_stream_count(path):
    out = subprocess.run(
        [TOOLS["ffprobe"], "-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0", path],
        capture_output=True, text=True, **NO_WINDOW,
    )
    return len([l for l in out.stdout.splitlines() if l.strip()])


def decode_command(path, n_streams):
    cmd = [TOOLS["ffmpeg"], "-nostdin", "-v", "error", "-i", path, "-vn"]
    if n_streams == 1:
        cmd += ["-map", "0:a:0"]
    else:
        # OBS multi-track files: mix every track so the shared voice chat track is included.
        inputs = "".join(f"[0:a:{i}]" for i in range(n_streams))
        cmd += ["-filter_complex", f"{inputs}amix=inputs={n_streams}:normalize=0[a]", "-map", "[a]"]
    return cmd + ["-ac", "1", "-ar", str(SR), "-f", "s16le", "-"]


def log_band_energies(path, on_progress):
    n_streams = audio_stream_count(path)
    if n_streams == 0:
        raise RuntimeError("no audio stream")
    proc = subprocess.Popen(decode_command(path, n_streams), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            **NO_WINDOW)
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
            frames = sliding_window_view(x, WIN)[::HOP][:n_frames]
            power = np.abs(np.fft.rfft(frames * HANN, axis=1)) ** 2
            parts.append((power @ BANDS).astype(np.float32))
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


def sync_file(master, feat, expected=None, window=0.0):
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


def run(job):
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
            res = sync_file(master, files[fid]["feat"], expected(fid), files[fid]["window"])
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


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("job", help="job JSON file")
    args = ap.parse_args()
    with open(args.job, encoding="utf-8") as fh:
        job = json.load(fh)
    TOOLS.update({k: v for k, v in (job.get("tools") or {}).items() if v})
    try:
        emit(type="result", files=run(job))
    except Exception as e:
        emit(type="error", msg=str(e))
        sys.exit(1)


if __name__ == "__main__":
    main()
