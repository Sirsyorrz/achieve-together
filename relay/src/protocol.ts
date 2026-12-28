export const PROTOCOL = "achiv";
export const MAX_PLAYERS = 8;
export const MAX_VIEWERS = 20;
export const MAX_MESSAGE = 256 * 1024;
export const MAX_NAME = 32;

export const CLOSE = {
  replaced: 4001,
  removed: 4002,
} as const;

export type Role = "host" | "player" | "viewer";

export interface Player {
  id: string;
  name: string;
}

export type FromHost =
  /** `to` is a player id. Without it the message goes to every player and viewer. */
  | { type: "send"; data: unknown; to?: string }
  /** Only these player ids may join until `unlock`. */
  | { type: "lock"; allow: string[] }
  | { type: "unlock" }
  | { type: "remove"; id: string }
  | { type: "restore"; id: string };

/** Dropped with a `host-offline` error if the host is away, so players keep it until confirmed. */
export type FromPlayer = { type: "send"; data: unknown };

/** Anyone can ask for the shared clock. `sent` is echoed back to measure the round trip. */
export type FromAnyone = { type: "time"; sent: number };

export type FromRelay =
  | { type: "welcome"; role: Role; id?: string; hostOnline: boolean; players?: Player[] }
  /** `from` is set on messages to the host. */
  | { type: "message"; data: unknown; from?: string }
  | { type: "time"; sent: number; server: number }
  | { type: "host"; online: boolean }
  | ({ type: "joined" } & Player)
  | ({ type: "left" } & Player)
  | { type: "error"; error: "host-offline" | "bad-message" | "not-allowed" | "unknown-player" };
