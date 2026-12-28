import { useEffect, useState, type FormEvent } from "react";
import { act, useStore } from "../store";
import type { AppState, Game, PastRoom } from "../types";
import Updater from "./Updater";

export default function Setup({ app }: { app: AppState }) {
  const saved = app.name;
  const { message } = useStore();
  const [name, setName] = useState(saved);
  const [code, setCode] = useState("");
  const [games, setGames] = useState<Game[] | null>(null);
  const [appid, setAppid] = useState("");
  const [rooms, setRooms] = useState<PastRoom[]>([]);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    const load = async () => {
      setRooms(await (await fetch("/api/rooms")).json());
      setGames(await (await fetch("/api/games")).json());
    };
    load().catch(() => setGames([]));
  }, []);

  const run = async (action: string, body: object) => {
    setBusy(true);
    await act(action, body);
    setBusy(false);
  };
  const join = (e: FormEvent) => {
    e.preventDefault();
    void run("join", { name, code });
  };
  const create = (e: FormEvent) => {
    e.preventDefault();
    void run("create", { name, appid: Number(appid) });
  };
  const named = name.trim() !== "";

  return (
    <div className="setup">
      <h1>Achiv Together</h1>
      <label>
        Your name
        <input
          autoFocus={!saved}
          maxLength={32}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      </label>
      <form onSubmit={join}>
        <div className="sidebar-h">Join a room</div>
        <div className="formrow">
          <input
            className="code"
            placeholder="Room code"
            maxLength={6}
            spellCheck={false}
            value={code}
            onChange={(e) => setCode(e.target.value.trim())}
          />
          <button disabled={busy || !named || code.length !== 6}>Join</button>
        </div>
      </form>
      <form onSubmit={create}>
        <div className="sidebar-h">Host a new room</div>
        <div className="formrow">
          <select value={appid} onChange={(e) => setAppid(e.target.value)}>
            <option value="">{games ? "Pick a game" : "Looking for games…"}</option>
            {games?.map((g) => (
              <option key={g.appid} value={g.appid}>
                {g.name}
              </option>
            ))}
          </select>
          <button disabled={busy || !named || !appid}>Create</button>
        </div>
        <p className="dim">
          Only installed games that you've started at least once are listed. The room starts at 0%.
        </p>
      </form>
      {rooms.length > 0 && (
        <>
          <div className="sidebar-h">Rooms you host</div>
          {rooms.map((room) => (
            <div key={room.code} className="formrow">
              <span className="grow">
                {room.game} <span className="dim">{room.code}</span>
              </span>
              <button disabled={busy} onClick={() => run("reopen", { code: room.code })}>
                Open
              </button>
            </div>
          ))}
        </>
      )}
      {message && <p className="bad">{message}</p>}
      <Updater update={app.update} />
    </div>
  );
}
