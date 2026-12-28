import { exact, longDay, time } from "../format";
import { history, type Entry } from "../rewind";
import { useStore } from "../store";
import type { Board } from "../types";

function download(entries: Entry[], name: (id: string) => string) {
  const quote = (text: string) => `"${text.replace(/"/g, '""')}"`;
  const lines = entries.map((e) =>
    [
      new Date(e.at).toISOString(),
      quote(name(e.player)),
      quote(e.achievement.name),
      e.first ? "yes" : "no",
    ].join(","),
  );
  // The mark at the start makes Excel read accents correctly.
  const csv = ["\uFEFFtime,player,achievement,first in group", ...lines].join("\r\n");
  const link = document.createElement("a");
  link.href = URL.createObjectURL(new Blob([csv], { type: "text/csv" }));
  link.download = "achievement-log.csv";
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

export default function Log({ board }: { board: Board }) {
  const { search, player } = useStore();
  const names = new Map(board.players.map((p) => [p.id, p.name]));
  const name = (id: string) => names.get(id) ?? "Removed player";
  const entries = history(board)
    .filter((e) => !player || e.player === player)
    .filter((e) => e.achievement.name.toLowerCase().includes(search.toLowerCase()))
    .reverse();

  return (
    <main className="list">
      <div className="bulk">
        <span className="dim">
          {entries.length} {entries.length === 1 ? "unlock" : "unlocks"}
          {player && ` by ${name(player)}`}
        </span>
        <button className="small" disabled={!entries.length} onClick={() => download(entries, name)}>
          Download CSV
        </button>
      </div>
      {entries.map((e, i) => {
        const previous = entries[i - 1];
        const newDay = !previous || longDay(previous.at) !== longDay(e.at);
        return (
          <div key={`${e.player} ${e.achievement.id}`}>
            {newDay && <div className="sidebar-h">{longDay(e.at)}</div>}
            <div className="logrow">
              <span className="when" title={exact(e.at)}>
                {time(e.at)}
              </span>
              <span className="chip">{name(e.player)}</span>
              <span className="name">{e.achievement.name}</span>
              {!e.first && <span className="dim">already done</span>}
            </div>
          </div>
        );
      })}
    </main>
  );
}
