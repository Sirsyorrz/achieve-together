import { exact, longDay, span, when } from "../format";
import { history } from "../rewind";
import { groupStats, playerStats } from "../stats";
import { useStore } from "../store";
import { namer, type Board } from "../types";

function Fact({ label, value, hint }: { label: string; value: string; hint: string }) {
  return (
    <div className="fact">
      <div className="dim">{label}</div>
      <div className="value">{value}</div>
      <div className="desc">{hint}</div>
    </div>
  );
}

export default function Players({ board }: { board: Board }) {
  const { step, set } = useStore();
  const rewinding = step !== null;
  const session = rewinding ? null : board.busiestSession;
  const log = history(board).filter((e) => !e.achievement.excluded);
  const name = namer(board);
  const group = groupStats(log);
  const claimed = log.filter((e) => e.first).length;
  const cards = board.players
    .filter((p) => !p.removed)
    .map((p) => ({ ...p, ...playerStats(log, p.id) }))
    .sort((a, b) => b.first - a.first || b.unlocks - a.unlocks);
  const now = Date.now();

  return (
    <main className="page">
      {group && (
        <section className="facts">
          <Fact
            label="First unlock"
            value={group.first.achievement.name}
            hint={`${name(group.first.player)}, ${exact(group.first.at)}`}
          />
          <Fact
            label={board.done === board.total ? "Final unlock" : "Latest unlock"}
            value={group.latest.achievement.name}
            hint={`${name(group.latest.player)}, ${exact(group.latest.at)}`}
          />
          {group.rarest && (
            <Fact
              label="Rarest"
              value={group.rarest.achievement.name}
              hint={`${name(group.rarest.player)}, ${group.rarest.achievement.rarity}% of players have it`}
            />
          )}
          {group.streak && (
            <Fact
              label="Best streak"
              value={`${group.streak.count} in a row`}
              hint={`${name(group.streak.player)}, before anyone else got one`}
            />
          )}
          <Fact
            label="Busiest day"
            value={`${group.busiest.count} achievements`}
            hint={longDay(group.busiest.at)}
          />
          {session && (
            <Fact
              label="Busiest session"
              value={`${session.unlocks} achievements`}
              hint={`${exact(session.start)}, ${span(session.end - session.start)}`}
            />
          )}
          {group.gap && (
            <Fact
              label="Longest wait"
              value={span(group.gap.to.at - group.gap.from.at)}
              hint={`Ended by ${name(group.gap.to.player)}: ${group.gap.to.achievement.name}`}
            />
          )}
        </section>
      )}
      <section className="cards">
        {cards.map((p) => {
          const share = claimed ? Math.round((p.first / claimed) * 100) : 0;
          return (
            <div key={p.id} className="card">
              <div className="card-head">
                <span className="title">{p.name}</span>
                <span className="big" title="Achievements unlocked">
                  {p.unlocks}
                </span>
              </div>
              <div className="progress">
                <div style={{ width: `${share}%` }} />
              </div>
              <div className="desc">
                {board.mode === "all" && `First to ${p.first} of them, `}
                {share}% of the group's progress
              </div>
              <div className="card-row">
                <span className="dim">Best day</span>
                <span>{p.bestDay}</span>
              </div>
              {!rewinding && (
                <>
                  <div className="card-row">
                    <span className="dim">Time played</span>
                    <span>{span(p.played)}</span>
                  </div>
                  <div className="card-row">
                    <span className="dim">Time recorded</span>
                    <span>{span(p.recorded)}</span>
                  </div>
                </>
              )}
              <div className="card-row">
                <span className="dim">Latest</span>
                <span className="name" title={p.latest ? exact(p.latest.at) : ""}>
                  {p.latest ? `${p.latest.achievement.name}, ${when(p.latest.at, now)}` : "None yet"}
                </span>
              </div>
              <button className="small" onClick={() => set({ page: "log", player: p.id })}>
                View log
              </button>
            </div>
          );
        })}
      </section>
    </main>
  );
}
