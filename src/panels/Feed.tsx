import { exact, when } from "../format";
import type { Board } from "../types";

const LIMIT = 100;

export default function Feed({ board }: { board: Board }) {
  const names = new Map(board.players.map((p) => [p.id, p.name]));
  const now = Date.now();
  const entries = board.achievements
    .flatMap((a) => a.unlocks.map((u) => ({ ...u, achievement: a })))
    .sort((a, b) => b.at - a.at)
    .slice(0, LIMIT);

  return (
    <aside className="feed">
      <div className="sidebar-h">Latest unlocks</div>
      {entries.length === 0 && <div className="pad dim">Unlocks appear here.</div>}
      {entries.map((e) => (
        <div key={`${e.player} ${e.achievement.id}`} className="entry">
          {e.achievement.icon ? (
            <img src={e.achievement.icon} alt="" loading="lazy" />
          ) : (
            <span className="noicon" />
          )}
          <div className="text">
            <div className="name">{e.achievement.name}</div>
            <div className="desc">{names.get(e.player) ?? "Removed player"}</div>
          </div>
          <div className="when" title={exact(e.at)}>
            {when(e.at, now)}
          </div>
        </div>
      ))}
    </aside>
  );
}
