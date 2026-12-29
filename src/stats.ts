import type { Entry } from "./rewind";
import { GROUP } from "./types";

export interface PlayerStats {
  unlocks: number;
  /** Achievements this player got before anyone else. */
  first: number;
  latest: Entry | null;
  bestDay: number;
}

const day = (at: number) => new Date(at).toDateString();

function busiest(entries: Entry[]): { at: number; count: number } | null {
  const days = new Map<string, { at: number; count: number }>();
  for (const e of entries) {
    const found = days.get(day(e.at)) ?? { at: e.at, count: 0 };
    days.set(day(e.at), { ...found, count: found.count + 1 });
  }
  return [...days.values()].reduce<{ at: number; count: number } | null>(
    (best, d) => (best && best.count >= d.count ? best : d),
    null,
  );
}

export function playerStats(log: Entry[], player: string): PlayerStats {
  const own = log.filter((e) => e.player === player);
  return {
    unlocks: own.length,
    first: own.filter((e) => e.first).length,
    latest: own.at(-1) ?? null,
    bestDay: busiest(own)?.count ?? 0,
  };
}

export interface GroupStats {
  first: Entry;
  latest: Entry;
  rarest: Entry | null;
  gap: { from: Entry; to: Entry } | null;
  /** Most achievements in a row by one player, with nobody else getting one in between. */
  streak: { player: string; count: number } | null;
  busiest: { at: number; count: number };
}

export function groupStats(log: Entry[]): GroupStats | null {
  const entries = log.filter((e) => e.first);
  const [first, latest, busy] = [entries[0], entries.at(-1), busiest(entries)];
  if (!first || !latest || !busy) return null;

  let gap: GroupStats["gap"] = null;
  let streak: GroupStats["streak"] = null;
  let run = { player: "", count: 0 };
  for (const [i, to] of entries.entries()) {
    const from = entries[i - 1];
    if (from && (!gap || to.at - from.at > gap.to.at - gap.from.at)) gap = { from, to };
    run = { player: to.player, count: to.player === run.player ? run.count + 1 : 1 };
    if (to.player !== GROUP && run.count > (streak?.count ?? 0)) streak = run;
  }
  const known = entries.filter((e) => e.achievement.rarity !== null);
  const rarity = (e: Entry) => e.achievement.rarity ?? 100;
  const rarest = known.reduce<Entry | null>(
    (best, e) => (best && rarity(best) <= rarity(e) ? best : e),
    null,
  );
  return { first, latest, rarest, gap, streak, busiest: busy };
}
