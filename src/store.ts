import { create } from "zustand";
import type { Board } from "./types";

export type Show = "all" | "needed" | "done" | "excluded";

interface State {
  board: Board | null;
  /** False once updates stop arriving. */
  live: boolean;
  message: string;
  search: string;
  show: Show;
  player: string | null;
  set: (patch: Partial<Omit<State, "set">>) => void;
}

export const useStore = create<State>((set) => ({
  board: null,
  live: false,
  message: "",
  search: "",
  show: "all",
  player: null,
  set,
}));

/** The host's board comes from the app itself, a shared one through the relay. */
export function connect(): () => void {
  const link = location.pathname.match(/^\/board\/(\w+)$/)?.[1];
  return link ? connectShared(link) : connectLocal();
}

function connectLocal(): () => void {
  const { set } = useStore.getState();
  const source = new EventSource("/api/board");
  source.onmessage = (e) => set({ board: JSON.parse(e.data), live: true });
  source.addEventListener("problem", (e) => set({ message: (e as MessageEvent<string>).data }));
  source.onerror = () => set({ live: false });
  return () => source.close();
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
    socket = new WebSocket(`${base}/boards/${link}/ws`, ["achiv", "viewer"]);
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

/** Changes come back through the board updates, so there is nothing to return. */
export async function act(action: string, body: object): Promise<void> {
  const { set } = useStore.getState();
  try {
    const response = await fetch(`/api/${action}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    set({ message: response.ok ? "" : await response.text() });
  } catch {
    set({ message: "The app is not running." });
  }
}
