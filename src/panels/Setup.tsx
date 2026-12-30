import { useEffect, useState, type FormEvent } from "react";
import { act, useStore } from "../store";
import type { AppState, Game, PastRoom } from "../types";
import RelayLink from "./RelayLink";
import RoomCode from "./RoomCode";
import { RevertObs } from "./ThisPc";
import Updater from "./Updater";

export default function Setup({ app }: { app: AppState }) {
  const saved = app.name;
  const { message } = useStore();
  const [name, setName] = useState(saved);
  const [invite, setInvite] = useState("");
  const [games, setGames] = useState<Game[] | null>(null);
  const [appid, setAppid] = useState("");
  const [countExisting, setCountExisting] = useState(false);
  const [rooms, setRooms] = useState<PastRoom[]>([]);
  const [busy, setBusy] = useState(false);

  const loadRooms = async () => setRooms(await (await fetch("/api/rooms")).json());
  useEffect(() => {
    const load = async () => {
      await loadRooms();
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
    void run("join", { name, invite });
  };
  const create = (e: FormEvent) => {
    e.preventDefault();
    void run("create", { name, appid: Number(appid), countExisting });
  };
  const remove = async (room: PastRoom) => {
    const warning =
      `Delete the ${room.game} room ${room.code} for good?\n\n` +
      "Its board, log and recording times are lost and its invite stops working. " +
      "Steam achievements and video files are not touched.";
    if (!confirm(warning)) return;
    await run("delete", { code: room.code });
    await loadRooms().catch(() => {});
  };
  const named = name.trim() !== "";

  return (
    <div className="setup">
      <h1>Achieve Together</h1>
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
            placeholder="Invite from the host"
            spellCheck={false}
            value={invite}
            onChange={(e) => setInvite(e.target.value.trim())}
          />
          <button disabled={busy || !named || !invite.includes("/")}>Join</button>
        </div>
      </form>
      <div className="sidebar-h">Host a new room</div>
      <RelayLink relay={app.relay} />
      <form onSubmit={create}>
        <div className="formrow">
          <select value={appid} onChange={(e) => setAppid(e.target.value)}>
            <option value="">{games ? "Pick a game" : "Looking for games…"}</option>
            {games?.map((g) => (
              <option key={g.appid} value={g.appid}>
                {g.name}
              </option>
            ))}
          </select>
          <button disabled={busy || !named || !appid || !app.relay}>Create</button>
        </div>
        <label className="check">
          <input
            type="checkbox"
            checked={countExisting}
            onChange={(e) => setCountExisting(e.target.checked)}
          />
          Add achievements players already have
        </label>
        <p className="dim">
          {countExisting
            ? "Everything each player already has on Steam is added when they join, with the original dates. Useful for replacing a room."
            : "The room starts at 0%, and only new unlocks count."}
        </p>
        <p className="dim">Only installed games that you've started at least once are listed.</p>
      </form>
      {rooms.length > 0 && (
        <>
          <div className="sidebar-h">Rooms you host</div>
          {rooms.map((room) => (
            <div key={room.code} className="formrow">
              <span className="grow">
                {room.game} <RoomCode code={room.code} invite={room.invite ?? room.code} />
              </span>
              <button disabled={busy} onClick={() => run("reopen", { code: room.code })}>
                Open
              </button>
              <button className="danger" disabled={busy} onClick={() => remove(room)}>
                Delete
              </button>
            </div>
          ))}
        </>
      )}
      <RevertObs app={app} />
      {message && <p className="bad">{message}</p>}
      <Updater update={app.update} />
    </div>
  );
}
