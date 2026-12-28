import { useEffect, useState, type ReactNode } from "react";
import { act } from "../store";
import type { Board, HostInfo } from "../types";

function Row({ label, hint, children }: { label: string; hint: string; children: ReactNode }) {
  return (
    <div className="setrow">
      <div>
        <div>{label}</div>
        <div className="dim">{hint}</div>
      </div>
      {children}
    </div>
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

  const { mode, countEarlier } = board;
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
            value={mode}
            onChange={(e) => act("options", { mode: e.target.value, countEarlier })}
          >
            <option value="any">anyone unlocks it</option>
            <option value="all">everyone unlocks it</option>
          </select>
        </Row>
        <Row
          label="Unlocks from before this room"
          hint="Whether achievements players already had count towards the goal."
        >
          <button onClick={() => act("options", { mode, countEarlier: !countEarlier })}>
            {countEarlier ? "Stop counting" : "Count them"}
          </button>
        </Row>
        <div className="sidebar-h">Room</div>
        <Row
          label={host.locked ? "The room is locked" : "The room is open"}
          hint={
            host.locked
              ? "Only players who have already joined can connect."
              : "Anyone with the room code can join."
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
              : "Sharing makes a view-only link. It doesn't show the room code."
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
        <div className="modal-foot">
          <button onClick={onClose}>Close</button>
        </div>
      </div>
    </div>
  );
}
