export type Mode = "any" | "all";

export interface Status {
  inGame: boolean;
  obs: "closed" | "idle" | "recording";
  recordingSince: number | null;
}

export interface Player {
  id: string;
  name: string;
  removed: boolean;
  /** Null while the player's app is offline. */
  status: Status | null;
}

export interface Unlock {
  player: string;
  at: number;
}

export interface Achievement {
  id: string;
  name: string;
  description: string;
  icon: string;
  excluded: boolean;
  doneAt: number | null;
  unlocks: Unlock[];
}

export interface HostInfo {
  code: string;
  connected: boolean;
  locked: boolean;
  shareUrl: string | null;
}

export interface Board {
  appid: number;
  game: string;
  mode: Mode;
  countEarlier: boolean;
  createdAt: number;
  done: number;
  total: number;
  players: Player[];
  achievements: Achievement[];
  /** Only on the host's own board. Without it the board is view-only. */
  host?: HostInfo;
}
