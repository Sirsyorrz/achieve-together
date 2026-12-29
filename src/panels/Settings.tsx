import { useEffect, useState } from "react";
import { act } from "../store";
import { NameFiles } from "./ThisPc";
import { ResetRow } from "./Reset";
import Row from "./Row";
import type { Board, HostInfo } from "../types";

function ResolveRow() {
  const [state, setState] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const install = async () => {
    setBusy(true);
    try {
      const response = await fetch("/api/install-resolve", { method: "POST" });
      setState(response.ok ? await response.json() : await response.text());
    } catch {
      setState("The app is not running.");
    }
    setBusy(false);
  };
  return (
    <Row
      label="DaVinci Resolve script"
      hint={
        state ??
        "Puts everyone's footage on a synced timeline with unlock markers. Needs Resolve Studio."
      }
    >
      <button disabled={busy} onClick={install}>
        {busy ? "Installing…" : "Install"}
      </button>
    </Row>
  );
}

export default function Settings(props: { board: Board; host: HostInfo; onClose: () => void }) {
  const { board, host, onClose } = props;
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    const close = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", close);
    return () => window.removeEventListener("keydown", close);
  }, [onClose]);

  const leave = () => {
    if (confirm("Close this room? Players' unlocks wait until you open it again.")) {
      void act("leave");
    }
  };
  const copy = async () => {
    await navigator.clipboard.writeText(host.shareUrl ?? "");
    setCopied(true);
  };

  return (
    <div className="modal-back" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="modal" role="dialog" aria-label="Settings">
        <div className="sidebar-h">Goal</div>
        <Row label="An achievement is done when" hint="Change this at any time, nothing is lost.">
          <select
            value={board.mode}
            onChange={(e) => act("mode", { mode: e.target.value })}
          >
            <option value="any">anyone unlocks it</option>
            <option value="all">everyone unlocks it</option>
          </select>
        </Row>
        {host.combined !== null && (
          <Row
            label="Reach big numbers together"
            hint={
              board.mode === "all"
                ? "Only when anyone's unlock is enough."
                : "Adds up everyone's packs, customers and different cards from their saves. Done here once the group has enough, but Steam only unlocks it for someone who gets there alone."
            }
          >
            <button
              disabled={board.mode === "all"}
              onClick={() => act("combined", { on: !host.combined })}
            >
              {host.combined ? "Turn off" : "Turn on"}
            </button>
          </Row>
        )}
        <div className="sidebar-h">Room</div>
        <Row
          label={host.locked ? "The room is locked" : "The room is open"}
          hint={
            host.locked
              ? "Only players who have already joined can connect."
              : "Anyone with the invite can join."
          }
        >
          <button onClick={() => act("lock", { on: !host.locked })}>
            {host.locked ? "Unlock" : "Lock"}
          </button>
        </Row>
        <div className="sidebar-h">Shared board</div>
        <Row
          label={host.shareUrl ? "Anyone with the link can view" : "Only you can see this board"}
          hint={
            host.shareUrl
              ? "View only, and only while this app is open. Turning it off ends this link."
              : "Sharing makes a view-only link. It doesn't show the invite."
          }
        >
          <button onClick={() => act("share", { on: !host.shareUrl })}>
            {host.shareUrl ? "Stop sharing" : "Share"}
          </button>
        </Row>
        {host.shareUrl && (
          <div className="setrow">
            <input readOnly value={host.shareUrl} onFocus={(e) => e.target.select()} />
            <button onClick={copy}>{copied ? "Copied" : "Copy"}</button>
          </div>
        )}
        <div className="sidebar-h">Editing</div>
        <ResolveRow />
        <div className="sidebar-h">Keep a copy</div>
        <Row
          label="Save the board as a file"
          hint="One page with everything on it, including Rewind. Opens in any browser."
        >
          <a className="button" href="/api/save" download="achieve-together.html">
            Save
          </a>
        </Row>
        <div className="sidebar-h">This PC</div>
        <NameFiles />
        <ResetRow appid={board.appid} />
        <Row
          label="Close this room"
          hint="Nothing is deleted. You can open it again from the start screen."
        >
          <button className="danger" onClick={leave}>
            Close room
          </button>
        </Row>
        <div className="sidebar-h">Updates</div>
        <Row label="Check for updates" hint="The app also checks each time it starts.">
          <button
            onClick={() => {
              void act("update", { request: "check" });
              onClose();
            }}
          >
            Check
          </button>
        </Row>
        <div className="modal-foot">
          <button onClick={onClose}>Close</button>
        </div>
      </div>
    </div>
  );
}
