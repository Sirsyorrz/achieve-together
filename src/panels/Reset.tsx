import { useEffect, useState } from "react";
import { exact } from "../format";
import type { ResetOutcome, ResetPlan } from "../types";
import Row from "./Row";

export function ResetRow({ appid }: { appid: number }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Row
        label="Achievements you already have"
        hint="These don't count for the room. Resetting them on Steam lets you earn them again."
      >
        <button onClick={() => setOpen(true)}>Reset…</button>
      </Row>
      {open && <Reset appid={appid} onClose={() => setOpen(false)} />}
    </>
  );
}

async function ask<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, init);
  if (!response.ok) throw new Error(await response.text());
  return response.json();
}

function Reset({ appid, onClose }: { appid: number; onClose: () => void }) {
  const [plan, setPlan] = useState<ResetPlan | null>(null);
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<ResetOutcome | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    ask<ResetPlan>(`/api/reset/${appid}`).then(setPlan, (e: Error) => setError(e.message));
  }, [appid]);

  const run = async () => {
    setBusy(true);
    setError("");
    try {
      const body = JSON.stringify({ appid, typed });
      const headers = { "Content-Type": "application/json" };
      setOutcome(await ask<ResetOutcome>("/api/reset", { method: "POST", headers, body }));
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(false);
  };

  const clearable = plan?.unlocked.filter((u) => !u.protected) ?? [];
  const locked = plan?.unlocked.filter((u) => u.protected) ?? [];
  const matches = plan !== null && typed.trim().toLowerCase() === plan.game.trim().toLowerCase();

  return (
    <div className="modal-back">
      <div className="modal" role="dialog" aria-label="Reset achievements">
        <div className="sidebar-h">Reset your achievements{plan && ` in ${plan.game}`}</div>
        {!plan && !error && <div className="pad dim">Reading your achievements…</div>}
        {plan && !outcome && clearable.length === 0 && (
          <div className="pad">
            {locked.length
              ? `Your ${locked.length} achievements here are controlled by the game's servers and can't be reset.`
              : "You have no achievements in this game yet, so there is nothing to reset."}
          </div>
        )}
        {plan && !outcome && clearable.length > 0 && (
          <>
            <ul className="warnings">
              <li>
                This removes <b>{clearable.length}</b> achievements from your Steam account. It
                can't be undone, and the original dates are lost for good.
              </li>
              <li>
                Don't use this on games with anti-cheat. Valve has never said whether it is allowed,
                so a ban can't be ruled out.
              </li>
              <li>
                Old saves can bring achievements back as soon as you start the game. Start with a
                new save.
              </li>
              <li>The game's own statistics are kept, which can also bring some back.</li>
              {locked.length > 0 && (
                <li>{locked.length} more are controlled by the game's servers and will stay.</li>
              )}
              <li>A list of what you had is saved on this PC first.</li>
            </ul>
            <div className="resetlist">
              {clearable.map((u) => (
                <div key={u.id} className="card-row">
                  <span className="name">{u.name}</span>
                  <span className="when">{exact(u.at * 1000)}</span>
                </div>
              ))}
            </div>
            <label className="pad confirm">
              <span>
                Close all games, then type <b>{plan.game}</b> to confirm
              </span>
              <input value={typed} onChange={(e) => setTyped(e.target.value)} />
            </label>
          </>
        )}
        {outcome && (
          <div className="pad">
            <p>
              Reset {outcome.cleared} achievements. The old list is in{" "}
              <span className="path">{outcome.saved}</span>
            </p>
            {outcome.failed.length > 0 && <p>Not reset: {outcome.failed.join(", ")}</p>}
          </div>
        )}
        {error && <div className="pad bad">{error}</div>}
        <div className="modal-foot">
          <button disabled={busy} onClick={onClose}>
            {outcome ? "Done" : "Cancel"}
          </button>
          {!outcome && clearable.length > 0 && (
            <button className="danger" disabled={!matches || busy} onClick={run}>
              {busy ? "Resetting…" : "Reset achievements"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
