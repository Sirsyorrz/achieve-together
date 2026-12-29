# Achieve Sync: puts everyone's recordings on timelines using the log kept by Achieve Together.
# Workspace > Scripts > Achieve Sync. Select the bin with the footage to place first. Bins inside it count too.
# The timeline and engine handling comes from https://github.com/Sirsyorrz/resolve-pov-sync.

import datetime
import glob
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time

WINDOWS = os.name == "nt"
NO_WINDOW = {"creationflags": subprocess.CREATE_NO_WINDOW} if WINDOWS else {}
STATUS_TEXT = {
    "exact": "from the log",
    "approx": "from the log, within a second",
    "anchor": "reference",
    "ok": "matched by audio",
    "weak": "matched by audio, check",
    "logged": "from the log, audio didn't match",
    "failed": "not placed",
    "error": "unreadable",
}
CHECK = ("approx", "weak")
# Between sessions placed on the same timeline.
GAP_SECONDS = 5


# Must match data_dir() in src-tauri/src/lib.rs.
def data_dir():
    if WINDOWS:
        base = os.environ["APPDATA"]
    else:
        base = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    return os.path.join(base, "Achieve Together")


TOOLS_DIR = os.path.join(data_dir(), "resolve")
sys.path.insert(0, TOOLS_DIR)
import achieve_match  # noqa: E402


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
    candidates = [CONFIG.get("python")]
    if WINDOWS:
        candidates += [shutil.which("python"), shutil.which("python3")]
    else:
        candidates += [shutil.which("python3"), "/usr/bin/python3", "/usr/local/bin/python3"]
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


def clip_seconds(clip):
    try:
        return int(clip.GetClipProperty("Frames")) / float(clip.GetClipProperty("FPS"))
    except (TypeError, ValueError, ZeroDivisionError):
        return 0.0


def audio_stream_count(clip):
    """How many audio tracks the clip occupies on a timeline (one per embedded stream)."""
    try:
        out = subprocess.run(
            [tool_path("ffprobe") or "ffprobe", "-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0",
             clip.GetClipProperty("File Path")],
            capture_output=True, text=True, timeout=30, env=clean_env(), **NO_WINDOW,
        )
        count = len([l for l in out.stdout.splitlines() if l.strip()])
        if out.returncode == 0 and count:
            return count
    except (OSError, subprocess.SubprocessError):
        pass
    # Guess stereo streams; too many tracks is harmless, too few breaks the layout.
    try:
        return max(1, (int(clip.GetClipProperty("Audio Ch") or 2) + 1) // 2)
    except ValueError:
        return 2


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


def plan_segments(clips, tl_fps, start, compensate_drift):
    """Work out (startFrame, endFrame, recordFrame) pieces for one player's clips, sorted by offset.

    clips: [(clip_fps, frames, offset_sec, slope)]. A drifting clip is cut into pieces short enough
    that none of it is ever more than half a timeline frame off.
    """
    max_err = 0.5 / tl_fps
    plans = []
    for clip_fps, frames, offset, slope in clips:
        if compensate_drift and abs(slope) * frames / clip_fps > max_err:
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


class EngineRun:
    def __init__(self, job):
        fd, self.job_path = tempfile.mkstemp(prefix="achieve-sync-", suffix=".json")
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(job, fh)
        self.lines = queue.Queue()
        self.stderr = []
        self.proc = subprocess.Popen(
            [python_path(), os.path.join(TOOLS_DIR, "pov_sync_engine.py"), self.job_path],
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
    """Every video in a bin and the bins inside it, in the shape achieve_match works with."""
    clips = []
    for item, bins in walk_clips(root):
        path = item.GetClipProperty("File Path")
        duration = clip_seconds(item)
        if not path or not duration or not item.GetClipProperty("Video Codec"):
            continue
        try:
            size = os.path.getsize(path)
        except OSError:
            size = -1
        clips.append({
            "id": item.GetUniqueId(), "item": item, "path": path, "name": os.path.basename(path),
            "size": size, "bins": list(bins), "duration": duration,
        })
    return clips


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


def place_clips(project, timeline, clips, results, gap_seconds):
    """Put clips after everything on the timeline, one video track per player.

    results: {id: {start, slope, status, player}}. Returns (first frame used, fps, start time, clips placed).
    """
    media_pool = project.GetMediaPool()
    project.SetCurrentTimeline(timeline)
    origin = min(results[c["id"]]["start"] for c in clips)
    fps = frame_rate(timeline.GetSetting("timelineFrameRate")) or frame_rate(project.GetSetting("timelineFrameRate"))
    ends = [item.GetEnd() for item in timeline_items(timeline)]
    begin = timeline.GetStartFrame()
    if ends:
        begin = max(ends) + int(round(gap_seconds * fps))

    players = {}
    for clip in sorted(clips, key=lambda c: results[c["id"]]["start"]):
        players.setdefault(results[clip["id"]]["player"], []).append(clip)
    placed = 0
    for player, own in sorted(players.items()):
        streams = max(audio_stream_count(c["item"]) for c in own)
        video = find_tracks(timeline, "video", [player])
        audio = find_tracks(timeline, "audio", [player] if streams == 1 else [f"{player} {i + 1}" for i in range(streams)])
        specs = [(float(c["item"].GetClipProperty("FPS") or fps), int(c["item"].GetClipProperty("Frames")),
                  results[c["id"]]["start"] - origin, results[c["id"]].get("slope") or 0.0) for c in own]
        for clip, pieces in zip(own, plan_segments(specs, fps, begin, True)):
            parts = []
            for a, b, record in pieces:
                base = {"mediaPoolItem": clip["item"], "startFrame": a, "endFrame": b, "recordFrame": record}
                parts.append(dict(base, trackIndex=video, mediaType=1))
                parts.append(dict(base, trackIndex=audio, mediaType=2))
            items = media_pool.AppendToTimeline(parts) or []
            placed += bool(items)
            if results[clip["id"]]["status"] in CHECK:
                for item in items:
                    item.SetClipColor("Orange")
    return begin, fps, origin, placed


class Sync:
    """Everything after pressing Sync, one session at a time."""

    def __init__(self, project, folder, timeline, log, clips, precise, repeats, say):
        """timeline: where to add everything, or None to make one per session."""
        self.project, self.folder, self.timeline, self.log, self.say = project, folder, timeline, log, say
        used = clips_on(timeline) if timeline else set()
        self.already = {c["id"] for c in clips if c["id"] in used}
        self.unplaced = 0
        self.repeats = repeats
        self.names = {p["id"]: p["name"] for p in log["players"]}
        self.files = achieve_match.logged_files(log)
        self.pairs = achieve_match.match(clips, self.files)
        self.starts = achieve_match.place(clips, self.pairs)
        self.groups = achieve_match.sessions(clips, self.starts)
        # Only audio can place these.
        self.extra = [c for c in clips if c["id"] not in self.pairs] if precise else []
        self.unlogged = len(clips) - len(self.pairs)
        self.precise = precise
        self.results = {}
        self.index = 0
        self.engine = None
        self.built = []
        self.markers = 0
        self.done = False

    def logged(self, group):
        out = {}
        for clip in group:
            start, exact = self.starts[clip["id"]]
            out[clip["id"]] = {"start": start, "slope": 0.0, "status": "exact" if exact else "approx",
                               "player": self.pairs[clip["id"]]["player"]}
        return out

    def step(self):
        """Called again and again. Does a little work each time so the window stays alive."""
        if self.engine:
            return self.poll()
        if self.index == len(self.groups):
            self.done = True
            return
        group = self.groups[self.index]
        if self.precise and len(group) + len(self.extra) > 1:
            tools = {"ffmpeg": tool_path("ffmpeg"), "ffprobe": tool_path("ffprobe")}
            self.engine = EngineRun(achieve_match.refine_job(group, self.pairs, self.starts, self.extra, tools))
        else:
            self.build(group, self.logged(group))

    def poll(self):
        found = None
        for msg in self.engine.messages():
            if msg["type"] == "progress" and msg["stage"] == "analyse":
                self.say(f"Reading audio {msg['index'] + 1}/{msg['total']}: {msg['file']} ({int(msg['seconds']) // 60} min)")
            elif msg["type"] == "progress":
                self.say(f"Matching {msg['file']}")
            elif msg["type"] == "error":
                self.say("Audio matching failed, using logged times: " + msg["msg"])
            elif msg["type"] == "result":
                found = msg["files"]
        if found is None and not self.engine.finished():
            return
        self.engine.cleanup()
        self.engine = None
        group = self.groups[self.index]
        results = self.logged(group)
        if found:
            by_id = achieve_match.absolute(found, self.starts)
            extra = [c for c in self.extra if c["id"] in by_id]
            for clip in group + extra:
                if clip["id"] in by_id:
                    pair = self.pairs.get(clip["id"])
                    player = pair["player"] if pair else achieve_match.owner(clip)
                    results[clip["id"]] = dict(by_id[clip["id"]], player=player)
            group = group + extra
            self.extra = [c for c in self.extra if c["id"] not in by_id]
        self.build(group, results)

    def new_timeline(self, start):
        media_pool = self.project.GetMediaPool()
        media_pool.SetCurrentFolder(self.folder)
        day = datetime.datetime.fromtimestamp(start).strftime("%Y-%m-%d %H.%M")
        timeline = media_pool.CreateEmptyTimeline(unique_timeline_name(self.project, f"{self.log['game']} {day}"))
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
        begin, fps, origin, placed = place_clips(self.project, timeline, group, results, GAP_SECONDS)
        end = max(results[c["id"]]["start"] + c["duration"] for c in group)
        self.markers += add_markers(timeline, begin - timeline.GetStartFrame(), fps, origin, end,
                                    self.log["unlocks"], self.names, self.repeats)
        self.unplaced += len(group) - placed
        self.results.update({c["id"]: results[c["id"]] for c in group})
        if timeline.GetName() not in self.built:
            self.built.append(timeline.GetName())

    def stop(self):
        if self.engine:
            self.engine.stop()

    def summary(self):
        if not self.built:
            if self.already:
                return "Everything in this bin is already on the timeline."
            return "None of the clips in this bin are in the room's log. Check that they are the original files."
        where = f"'{self.built[0]}'" if len(self.built) == 1 else f"{len(self.built)} new timelines"
        text = f"Put {len(self.results) - self.unplaced} clips and {self.markers} unlock markers on {where}."
        if self.unplaced:
            text += f" Resolve refused {self.unplaced} clip(s), check that the tracks aren't locked."
        if self.already:
            text += f" {len(self.already)} clip(s) were already there and were skipped."
        check = sum(r["status"] in CHECK for r in self.results.values())
        if check:
            text += f" {check} clip(s) are orange, check their position."
        lost = len(self.extra) if self.precise else self.unlogged
        gone = self.missing()
        if lost:
            text += f" {lost} clip(s) aren't in the log" + (
                " and couldn't be matched by audio." if self.precise else ", Precise can try those by audio.")
        if gone:
            text += f" {len(gone)} recording(s) from the same time aren't in this bin, see the list."
        return text

    def missing(self):
        return achieve_match.missing(self.files, self.pairs, self.groups, self.starts)


def main(bmd):
    resolve = bmd.scriptapp("Resolve")
    project = resolve.GetProjectManager().GetCurrentProject()
    media_pool = project.GetMediaPool()
    ui = resolve.Fusion().UIManager
    disp = bmd.UIDispatcher(ui)
    logs = load_logs()

    win = disp.AddWindow({"ID": "AchieveSyncWin", "WindowTitle": "Achieve Sync", "Geometry": [200, 150, 820, 560]}, [
        ui.VGroup({"Spacing": 6}, [
            ui.HGroup({"Weight": 0}, [
                ui.Label({"Text": "Room:", "Weight": 0.2}),
                ui.ComboBox({"ID": "Room", "Weight": 0.8}),
            ]),
            ui.HGroup({"Weight": 0}, [
                ui.Label({"Text": "Footage from:", "Weight": 0.2}),
                ui.Label({"ID": "Bin", "Weight": 0.8}),
            ]),
            ui.HGroup({"Weight": 0}, [
                ui.Label({"Text": "Put it on:", "Weight": 0.2}),
                ui.ComboBox({"ID": "Target", "Weight": 0.8}),
            ]),
            ui.HGroup({"Weight": 0}, [
                ui.Label({"Text": "Mode:", "Weight": 0.2}),
                ui.ComboBox({"ID": "Mode", "Weight": 0.8}),
            ]),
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
    for col, text in enumerate(["Player", "File", "Result"]):
        header.Text[col] = text
    tree.SetHeaderItem(header)
    tree.ColumnCount = 3
    for col, width in enumerate([140, 380, 240]):
        tree.ColumnWidth[col] = width

    def set_status(text):
        itm["Status"].Text = text
        print("[Achieve Sync] " + text)

    def add_row(player, name, result):
        row = tree.NewItem()
        for col, text in enumerate((player, name, result)):
            row.Text[col] = text
        tree.AddTopLevelItem(row)

    itm["Target"].AddItem("The current timeline, after what's already there")
    itm["Target"].AddItem("A new timeline for each session")
    if not project.GetCurrentTimeline():
        itm["Target"].CurrentIndex = 1

    def show_selection():
        folder, timeline = media_pool.GetCurrentFolder(), project.GetCurrentTimeline()
        text = f"{folder.GetName()} (the selected bin, with the bins inside it)"
        if itm["Target"].CurrentIndex == 0:
            text += f"  →  {timeline.GetName()}" if timeline else "  →  no timeline is open"
        if itm["Bin"].Text != text:
            itm["Bin"].Text = text

    for log in logs:
        itm["Room"].AddItem(f"{log['game']} ({log['room']})")
    can_match = python_path() and tool_path("ffmpeg") and tool_path("ffprobe")
    itm["Mode"].AddItem("Quick: place clips from logged times")
    if can_match:
        itm["Mode"].AddItem("Precise: also line up the audio (slower)")
    if logs:
        set_status("Ready." if can_match else "Ready. Precise needs Python and ffmpeg, install again from the app.")
    else:
        itm["BtnSync"].Enabled = False
        set_status("No rooms found on this PC. Host a room in Achieve Together first.")

    state = {"open": True, "sync": None, "shown": 0}

    def on_sync(ev):
        if state["sync"]:
            return
        tree.Clear()
        folder = media_pool.GetCurrentFolder()
        clips = gather(folder)
        if not clips:
            set_status(f"There is no footage in the bin '{folder.GetName()}'. Select another one in the Media Pool.")
            return
        timeline = None
        if itm["Target"].CurrentIndex == 0:
            timeline = project.GetCurrentTimeline()
            if not timeline:
                set_status("Open a timeline first, or choose to make new ones.")
                return
        itm["BtnSync"].Enabled = False
        state["clips"] = clips
        state["sync"] = Sync(project, folder, timeline, logs[itm["Room"].CurrentIndex], clips,
                             itm["Mode"].CurrentIndex == 1, itm["Repeats"].Checked, set_status)

    def finish(sync):
        for clip in state["clips"]:
            result = sync.results.get(clip["id"])
            if clip["id"] in sync.already:
                add_row(sync.pairs[clip["id"]]["player"] if clip["id"] in sync.pairs else "", clip["name"],
                        "already on the timeline")
            elif result:
                add_row(result["player"], clip["name"], STATUS_TEXT[result["status"]])
            else:
                add_row(achieve_match.owner(clip), clip["name"], "not in the log")
        for f in sync.missing():
            add_row(f["player"], f["name"], "missing from this bin")
        set_status(sync.summary())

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
