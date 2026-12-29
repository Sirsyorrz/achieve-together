import { create } from "zustand";
import type { AppState, Board } from "./types";

export type Page = "achievements" | "players" | "log";
export type Show = "all" | "needed" | "done" | "excluded";

interface State {
  /** Missing on shared and saved boards. */
  app: AppState | null;
  board: Board | null;
  /** False once updates stop arriving. */
  live: boolean;
  message: string;
  page: Page;
  grid: boolean;
  /** How many unlocks into the room to show, or null for now. */
  step: number | null;
  /** When a saved copy was made. */
  savedAt: number | null;
  search: string;
  show: Show;
  player: string | null;
  set: (patch: Partial<Omit<State, "set">>) => void;
}

declare global {
  interface Window {
    savedBoard?: { at: number; board: Board };
  }
}

export const useStore = create<State>((set) => ({
  app: null,
  board: null,
  live: false,
  message: "",
  page: "achievements",
  grid: false,
  step: null,
  savedAt: null,
  search: "",
  show: "all",
  player: null,
  set,
}));

/** The host's board comes from the app itself, a shared one through the relay. */
export function connect(): () => void {
  if (window.savedBoard) {
    const { at, board } = window.savedBoard;
    useStore.getState().set({ board, savedAt: at, live: true });
    return () => {};
  }
  const link = location.pathname.match(/^\/board\/(\w+)$/)?.[1];
  return link ? connectShared(link) : connectLocal();
}

function connectLocal(): () => void {
  const { set } = useStore.getState();
  let board: EventSource | null = null;
  const app = new EventSource("/api/app");
  app.onmessage = (e) => {
    const state: AppState = JSON.parse(e.data);
    set({ app: state, live: true });
    if (state.role === "host" && !board) {
      board = new EventSource("/api/board");
      board.onmessage = (e) => set({ board: JSON.parse(e.data) });
      board.addEventListener("problem", (e) => {
        set({ message: (e as MessageEvent<string>).data });
      });
    } else if (state.role !== "host" && board) {
      board.close();
      board = null;
      set({ board: null, step: null, page: "achievements", player: null, search: "" });
    }
  };
  app.onerror = () => set({ live: false });
  return () => {
    app.close();
    board?.close();
  };
}

const HOST_CLOSED = "The host's app is closed. The board comes back when they open it.";
const UNSHARED = 4003;

function connectShared(link: string): () => void {
  const { set } = useStore.getState();
  let socket: WebSocket;
  let timer = 0;
  let delay = 1000;
  const open = () => {
    const base = location.origin.replace(/^http/, "ws");
    socket = new WebSocket(`${base}/boards/${link}/ws`, ["achieve", "viewer"]);
    let opened = false;
    socket.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.type === "welcome" || m.type === "host") {
        const online = m.type === "host" ? m.online : m.hostOnline;
        opened = true;
        delay = 1000;
        set(online ? { message: "" } : { live: false, message: HOST_CLOSED });
      } else if (m.type === "message") {
        set({ board: m.data, live: true, message: "" });
      }
    };
    socket.onclose = (e) => {
      set({ live: false });
      if (e.code === UNSHARED) return set({ message: "The host stopped sharing this board." });
      // A browser can't see why it was refused.
      if (!opened) set({ message: "This link isn't working. The host may have turned it off." });
      timer = setTimeout(open, delay);
      delay = Math.min(delay * 2, 60_000);
    };
  };
  open();
  return () => {
    clearTimeout(timer);
    socket.onclose = null;
    socket.close();
  };
}

/** The result comes back through the updates. Returns whether it worked. */
export async function act(action: string, body: object = {}): Promise<boolean> {
  const { set } = useStore.getState();
  try {
    const response = await fetch(`/api/${action}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    set({ message: response.ok ? "" : await response.text() });
    return response.ok;
  } catch {
    set({ message: "The app is not running." });
    return false;
  }
}
