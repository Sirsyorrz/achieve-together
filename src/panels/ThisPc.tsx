import { useEffect, useState } from "react";
import { act } from "../store";
import type { AppState } from "../types";
import Row from "./Row";

/** What to fix on this PC. Shows nothing when all is well. */
export default function ThisPc({ app }: { app: AppState }) {
  const { status, fixable } = app;
  const [busy, setBusy] = useState(false);
  const missing = status.inGame && status.obs !== "recording";
  if (!missing && status.problems.length === 0) return null;

  const fix = async () => {
    setBusy(true);
    await act("fix-obs");
    setBusy(false);
  };
  return (
    <div className="thispc">
      <div>
        {missing && <div className="bad">You're in the game but OBS isn't recording.</div>}
        {status.problems.map((problem) => (
          <div key={problem} className="warn">
            {problem}
          </div>
        ))}
      </div>
      {fixable && (
        <button disabled={busy || status.obs === "recording"} onClick={fix}>
          Fix OBS settings
        </button>
      )}
    </div>
  );
}

/** Undoes the fix button. Shows nothing if it changed nothing. */
export function RevertObs({ app }: { app: AppState }) {
  const [busy, setBusy] = useState(false);
  const [reverted, setReverted] = useState(false);
  if (!app.revertable) {
    return reverted ? (
      <p className="dim">Your own OBS settings are back. Restart OBS to finish.</p>
    ) : null;
  }
  const revert = async () => {
    setBusy(true);
    setReverted(await act("revert-obs"));
    setBusy(false);
  };
  return (
    <Row
      label="Your own OBS settings"
      hint="Puts back what you had before the fix. Do this when you're done playing, then restart OBS."
    >
      <button disabled={busy || app.status.obs === "recording"} onClick={revert}>
        Revert
      </button>
    </Row>
  );
}

/** Only OBS knows whether this is on, so it is asked each time. */
export function NameFiles() {
  const [on, setOn] = useState<boolean | null>(null);
  const read = async () => {
    const response = await fetch("/api/name-files").catch(() => null);
    setOn(response?.ok ? await response.json() : null);
  };
  useEffect(() => void read(), []);

  return (
    <Row
      label="Your name in recording file names"
      hint={
        on === null
          ? "Open OBS to change this."
          : on
            ? "Finished files are renamed to your name, the game and the host's hour."
            : "Needed to name finished files after you, the game and the host's hour."
      }
    >
      <button
        disabled={on === null}
        onClick={async () => {
          await act("name-files", { on: !on });
          await read();
        }}
      >
        {on ? "Remove" : "Add"}
      </button>
    </Row>
  );
}
