import type { Achievement, Board } from "./types";

export interface Entry {
  player: string;
  at: number;
  achievement: Achievement;
  /** The first unlock is the one that counts for the group. */
  first: boolean;
}

/** Every unlock in the order it happened. */
export function history(board: Board): Entry[] {
  return board.achievements
    .flatMap((achievement) =>
      achievement.unlocks.map((u, i) => ({ ...u, achievement, first: i === 0 })),
    )
    .sort((a, b) => a.at - b.at);
}

/** The board as it was after the first `step` unlocks. */
export function rewind(board: Board, step: number): Board {
  const kept = new Set(
    history(board)
      .slice(0, step)
      .map((e) => `${e.player} ${e.achievement.id}`),
  );
  const needed = board.players.filter((p) => !p.removed);
  const achievements = board.achievements.map((a) => {
    const unlocks = a.unlocks.filter((u) => kept.has(`${u.player} ${a.id}`));
    const done =
      board.mode === "any"
        ? unlocks.length > 0
        : needed.every((p) => unlocks.some((u) => u.player === p.id));
    // `doneAt` is still right for anything that was already done by then.
    // Only today's numbers are known.
    return { ...a, unlocks, doneAt: done ? a.doneAt : null, shared: null, steam: null };
  });
  return {
    ...board,
    achievements,
    done: achievements.filter((a) => !a.excluded && a.doneAt !== null).length,
  };
}
