"""Works out which clip is which recording, and when it was recorded. Knows nothing about Resolve.

Times are seconds on the room's shared clock.
"""
import os
import re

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
        for number, recording in enumerate(player["recordings"]):
            begins = [f["at"] / 1000.0 for f in recording["files"]]
            last = begins[-1] + UNKNOWN_LENGTH if recording["end"] is None else recording["end"] / 1000.0
            for part, (f, end) in enumerate(zip(recording["files"], begins[1:] + [last])):
                out.append({
                    "player": player["name"], "player_id": player["id"], "name": f["name"],
                    "at": f["at"] / 1000.0, "end": end, "sizes": sizes.get(f["name"], set()),
                    "recording": (player["id"], number), "part": part, "rough": recording["rough"],
                })
    return out


def match(clips, files):
    """Pair clips with logged files. clips: [{id, name, size, bins}]. Returns {clip id: file}."""
    by_name = {}
    for f in files:
        by_name.setdefault(plain_name(f["name"]), []).append(f)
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


def place(clips, pairs):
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


def missing(files, pairs, groups, starts):
    """Logged files that aren't imported but were recorded at the same time as clips that are."""
    found = {id(f) for f in pairs.values()}
    spans = [(min(starts[c["id"]][0] for c in g), max(starts[c["id"]][0] + c["duration"] for c in g))
             for g in groups]
    return [f for f in files if id(f) not in found
            and any(min(f["end"], end) - max(f["at"], start) > MIN_OVERLAP for start, end in spans)]


def refine_job(group, pairs, starts, extra, tools):
    """The engine's input: everyone's clips with where the log says they are."""
    players = {}
    for clip in group:
        start, exact = starts[clip["id"]]
        players.setdefault(pairs[clip["id"]]["player"], []).append(
            {"id": clip["id"], "path": clip["path"], "hint": start, "window": 2.0 if exact else 6.0})
    for clip in extra:
        players.setdefault(owner(clip), []).append({"id": clip["id"], "path": clip["path"]})
    return {"players": [{"name": n, "files": f} for n, f in players.items()], "tools": tools}


def owner(clip):
    """Whose clip an unlogged file is, going by its bin."""
    return clip["bins"][-1] if clip["bins"] else "Unknown"


def absolute(results, starts):
    """Put the engine's offsets, which start at zero, back on the shared clock."""
    anchor = next(r for r in results if r["status"] == "anchor")
    shift = starts[anchor["id"]][0] - anchor["offset"]
    return {r["id"]: dict(r, start=r["offset"] + shift) for r in results if r["offset"] is not None}
