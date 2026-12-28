import { useEffect, useState } from "react";
import { duration } from "../format";
import { act, useStore, type Show } from "../store";
import type { Board, Player } from "../types";

function describe(player: Player, now: number): [className: string, text: string] {
  const { status } = player;
  if (!status) return ["off", "App offline"];
  if (status.obs === "recording") {
    const since = status.recordingSince;
    return ["ok", since ? `Recording ${duration(now - since)}` : "Recording"];
  }
  const obs = status.obs === "closed" ? "OBS closed" : "Not recording";
  return status.inGame ? ["bad", `In game, ${obs.toLowerCase()}`] : ["off", obs];
}

export default function Sidebar({ board }: { board: Board }) {
  const { show, player: selected, page, step, savedAt, set } = useStore();
  const statusKnown = step === null && savedAt === null;
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  const excluded = board.achievements.filter((a) => a.excluded).length;
  const filters: [Show, string, number][] = [
    ["all", "All", board.total],
    ["needed", "Still needed", board.total - board.done],
    ["done", "Done", board.done],
    ["excluded", "Not in the goal", excluded],
  ];
  const hostFps = board.players.find((p) => p.id === "host")?.status?.fps;
  const problems = (p: Player) => {
    const fps = p.status?.fps;
    const differs = fps && hostFps && fps !== hostFps;
    const mismatch = differs ? [`Records at ${fps} fps, the host at ${hostFps}.`] : [];
    return [...(p.status?.problems ?? []), ...mismatch];
  };
  const active = board.players.filter((p) => !p.removed);
  const removed = board.players.filter((p) => p.removed);

  const remove = (p: Player) => {
    if (confirm(`Remove ${p.name}? Their unlocks stay on the board.`)) {
      void act("remove", { id: p.id, removed: true });
    }
  };

  return (
    <aside className="sidebar">
      {page === "achievements" && <div className="sidebar-h">Show</div>}
      {page === "achievements" && filters.map(([id, label, count]) => (
        <button
          key={id}
          className={`item ${show === id ? "sel" : ""}`}
          onClick={() => set({ show: id })}
        >
          <span>{label}</span>
          <span className="dim">{count}</span>
        </button>
      ))}
      <div className="sidebar-h">Players</div>
      {active.map((p) => {
        const [state, text] = describe(p, now);
        const count = board.achievements.filter(
          (a) => !a.excluded && a.unlocks.some((u) => u.player === p.id),
        ).length;
        return (
          <div key={p.id} className="player">
            <button
              className={`item ${selected === p.id ? "sel" : ""}`}
              title={selected === p.id ? "Show everyone" : `Show only what ${p.name} unlocked`}
              onClick={() =>
                set({
                  player: selected === p.id ? null : p.id,
                  page: page === "players" ? "log" : page,
                })
              }
            >
              {statusKnown && <span className={`dot ${state}`} />}
              <span className="who">
                {p.name}
                {statusKnown && <small className={state}>{text}</small>}
              </span>
              <span className="dim">{count}</span>
            </button>
            {board.host && statusKnown &&
              problems(p).map((problem) => (
                <div key={problem} className="problem">
                  {problem}
                </div>
              ))}
            {board.host && p.id !== "host" && (
              <button className="remove" title={`Remove ${p.name}`} onClick={() => remove(p)}>
                ×
              </button>
            )}
          </div>
        );
      })}
      {board.host && removed.length > 0 && <div className="sidebar-h">Removed</div>}
      {board.host &&
        removed.map((p) => (
          <div key={p.id} className="removed">
            <span>{p.name}</span>
            <button className="small" onClick={() => act("remove", { id: p.id, removed: false })}>
              Allow back
            </button>
          </div>
        ))}
    </aside>
  );
}
