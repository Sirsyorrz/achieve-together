import { exact, when } from "../format";
import { act, useStore } from "../store";
import { namer, type Achievement, type Board } from "../types";
import Icon from "./Icon";
import Together from "./Together";

function matches(a: Achievement, search: string): boolean {
  const text = `${a.name} ${a.description}`.toLowerCase();
  return search.toLowerCase().split(/\s+/).every((word) => text.includes(word));
}

export default function Achievements({ board }: { board: Board }) {
  const { search, show, player, grid, set } = useStore();
  const name = namer(board);
  const now = Date.now();
  const rows = board.achievements.filter(
    (a) =>
      a.excluded === (show === "excluded") &&
      (show !== "needed" || a.doneAt === null) &&
      (show !== "done" || a.doneAt !== null) &&
      (!player || a.unlocks.some((u) => u.player === player)) &&
      matches(a, search),
  );
  const setExcluded = (excluded: boolean) =>
    act("exclude", { ids: rows.map((a) => a.id), excluded });
  const narrowed = search !== "" && rows.length > 0;

  return (
    <main className="list">
      <div className="bulk">
        <span className="dim">{rows.length} shown</span>
        <span className="spacer" />
        {board.host && narrowed && (
          <button className="small" onClick={() => setExcluded(show !== "excluded")}>
            {show === "excluded" ? "Add all to the goal" : "Leave all out of the goal"}
          </button>
        )}
        <button className="small" onClick={() => set({ grid: !grid })}>
          {grid ? "Show as list" : "Show as grid"}
        </button>
      </div>
      {rows.length === 0 && <div className="empty dim">Nothing here.</div>}
      {grid && (
        <div className="icons">
          {rows.map((a) => {
            const by = a.unlocks.map((u) => name(u.player)).join(", ");
            return (
              <div
                key={a.id}
                className={`tile ${a.doneAt !== null ? "done" : ""}`}
                title={`${a.name}\n${a.description}${by && `\n\n${by}`}`}
              >
                <Icon key={a.icon} src={a.icon} name={a.name} />
              </div>
            );
          })}
        </div>
      )}
      {!grid && rows.map((a) => (
        <div key={a.id} className={`ach ${a.doneAt !== null ? "done" : ""}`}>
          <Icon key={a.icon} src={a.icon} name={a.name} />
          <div className="text">
            <div className="name">{a.name}</div>
            <div className="desc">{a.description}</div>
            {a.shared && <Together board={board} shared={a.shared} />}
          </div>
          {a.rarity !== null && (
            <div className="rarity" title="Players on Steam who have this">
              {a.rarity}%
            </div>
          )}
          <div className="who">
            {a.unlocks.map((u) => (
              <span key={u.player} className="chip" title={exact(u.at)}>
                {name(u.player)}
              </span>
            ))}
            {a.steam && (
              <span className="desc" title={exact(a.steam.at)}>
                also unlocked on Steam by {name(a.steam.player)}
              </span>
            )}
          </div>
          <div className="when" title={a.doneAt !== null ? exact(a.doneAt) : ""}>
            {a.doneAt !== null && when(a.doneAt, now)}
          </div>
          {board.host && (
            <button
              className="small"
              title={a.excluded ? "Count this towards 100%" : "Don't count this towards 100%"}
              onClick={() => act("exclude", { ids: [a.id], excluded: !a.excluded })}
            >
              {a.excluded ? "Add back" : "Leave out"}
            </button>
          )}
        </div>
      ))}
    </main>
  );
}
