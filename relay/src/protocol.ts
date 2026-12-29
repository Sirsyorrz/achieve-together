export const PROTOCOL = "achieve";
/** What version 0.1.0 of the app calls it. */
export const OLD_PROTOCOL = "achiv";
export const MAX_PLAYERS = 8;
export const MAX_VIEWERS = 20;
export const MAX_MESSAGE = 1024 * 1024;
export const MAX_NAME = 32;

export const CLOSE = {
  replaced: 4001,
  removed: 4002,
  unshared: 4003,
  deleted: 4004,
} as const;

export type Role = "host" | "player" | "viewer";

export interface Player {
  id: string;
  name: string;
}

/** Kept by the relay. The host gets a fresh copy after every change. */
export interface Settings {
  locked: boolean;
  removed: string[];
  /** Code for the shared board, or null while sharing is off. */
  link: string | null;
}

export type FromHost =
  /** `to` is "players", "viewers", or the id of one of them. */
  | { type: "send"; data: unknown; to: string }
  /** Only these player ids may join until `unlock`. */
  | { type: "lock"; allow: string[] }
  | { type: "unlock" }
  | { type: "remove"; id: string }
  | { type: "restore"; id: string }
  /** Turning sharing off closes every viewer. Turning it on again makes a new link. */
  | { type: "share"; on: boolean };

/** Dropped with a `host-offline` error if the host is away, so players keep it until confirmed. */
export type FromPlayer = { type: "send"; data: unknown };

/** Anyone can ask for the shared clock. `sent` is echoed back to measure the round trip. */
export type FromAnyone = { type: "time"; sent: number };

export type FromRelay =
  | { type: "welcome"; role: "host"; players: Player[]; settings: Settings }
  | { type: "welcome"; role: "player" | "viewer"; id: string; hostOnline: boolean }
  | { type: "settings"; settings: Settings }
  /** Tells the host a viewer needs the current board. */
  | { type: "viewer"; id: string }
  /** `from` is set on messages to the host. */
  | { type: "message"; data: unknown; from?: string }
  | { type: "time"; sent: number; server: number }
  | { type: "host"; online: boolean }
  | ({ type: "joined" } & Player)
  | ({ type: "left" } & Player)
  | { type: "error"; error: "host-offline" | "bad-message" | "not-allowed" | "unknown-target" };
