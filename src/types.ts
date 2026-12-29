export type Mode = "any" | "all";

/** What OBS records. */
export interface Video {
  width: number;
  height: number;
  fpsNum: number;
  fpsDen: number;
}

export interface Status {
  inGame: boolean;
  obs: "closed" | "idle" | "recording";
  recordingSince: number | null;
  video: Video | null;
  problems: string[];
}

export interface Player {
  id: string;
  name: string;
  removed: boolean;
  /** Null while the player's app is offline. */
  status: Status | null;
  /** Milliseconds. */
  played: number;
  recorded: number;
}

export interface Unlock {
  player: string;
  at: number;
}

/** Stands in for a player where the group reached something together. */
export const GROUP = "group";

/** The name to show for a player's id. */
export function namer(board: Board): (id: string) => string {
  const names = new Map(board.players.map((p) => [p.id, p.name]));
  return (id) => (id === GROUP ? "Combined" : (names.get(id) ?? "Removed player"));
}

/** An achievement where everyone's numbers are added up. */
export interface SharedProgress {
  total: number;
  target: number;
  /** Counts different cards, so the shares can add up to more than the total. */
  distinct: boolean;
  /** Only players whose save was read. */
  shares: { player: string; amount: number }[];
}

export interface Achievement {
  id: string;
  name: string;
  description: string;
  icon: string;
  excluded: boolean;
  /** Percent of all players on Steam who have it. */
  rarity: number | null;
  doneAt: number | null;
  /** In order. Only the first one unless everyone has to unlock it. */
  unlocks: Unlock[];
  shared: SharedProgress | null;
  /** Who got it on Steam after the group reached it together. */
  steam: Unlock | null;
}

export interface HostInfo {
  code: string;
  invite: string;
  connected: boolean;
  problem: string | null;
  locked: boolean;
  shareUrl: string | null;
  /** Null if the game has nothing that can be added up. */
  combined: boolean | null;
}

export interface Board {
  appid: number;
  game: string;
  mode: Mode;
  createdAt: number;
  done: number;
  total: number;
  players: Player[];
  busiestSession: { start: number; end: number; unlocks: number } | null;
  achievements: Achievement[];
  /** Only on the host's own board. Without it the board is view-only. */
  host?: HostInfo;
}

/** What this PC's app is doing. */
export interface AppState {
  version: string;
  name: string;
  role: "none" | "host" | "player";
  status: Status;
  /** Whether the app can fix the OBS problems itself. */
  fixable: boolean;
  /** The address this PC hosts on. Null until a relay link is added. */
  relay: string | null;
  /** The room's game, if there is one. */
  appid: number | null;
  /** The save that counts towards what the group reaches together. */
  shop: { counted: string; other: string | null } | null;
  update:
    | { kind: "idle" | "ready" }
    | { kind: "found"; version: string }
    | { kind: "downloading"; percent: number }
    | { kind: "note"; text: string };
  player: {
    code: string;
    invite: string;
    game: string | null;
    connected: boolean;
    hostOnline: boolean;
    refused: string | null;
    waiting: number;
  } | null;
}

export interface Game {
  appid: number;
  name: string;
}

export interface PastRoom {
  code: string;
  /** Null until there is a relay link. */
  invite: string | null;
  game: string;
}

export interface ResetPlan {
  appid: number;
  game: string;
  unlocked: { id: string; name: string; at: number; protected: boolean }[];
}

export interface ResetOutcome {
  cleared: number;
  failed: string[];
  saved: string;
}
