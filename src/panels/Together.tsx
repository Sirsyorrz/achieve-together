import { namer, type Board, type SharedProgress } from "../types";

/** How far the group is with an achievement everyone adds to. */
export default function Together({ board, shared }: { board: Board; shared: SharedProgress }) {
  const { total, target, distinct, shares } = shared;
  const name = namer(board);
  const unread = board.players.filter(
    (p) => !p.removed && !shares.some((s) => s.player === p.id),
  );
  const parts = [...shares]
    .sort((a, b) => b.amount - a.amount)
    .map((s) => `${name(s.player)} ${s.amount.toLocaleString()}`);
  return (
    <div className="together">
      <div className="progress">
        <div style={{ width: `${Math.min(100, (total / target) * 100)}%` }} />
      </div>
      <span className="amount">
        {Math.min(total, target).toLocaleString()} / {target.toLocaleString()}
        {distinct && " different"}
      </span>
      <span className="desc">
        {parts.join(", ")}
        {unread.length > 0 && ` (nothing yet from ${unread.map((p) => p.name).join(", ")})`}
      </span>
    </div>
  );
}
