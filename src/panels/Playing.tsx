import { useEffect, useState } from "react";
import { duration } from "../format";
import { act, useStore } from "../store";
import type { AppState } from "../types";
import { ResetRow } from "./Reset";
import RoomCode from "./RoomCode";
import ThisPc, { NameFiles } from "./ThisPc";
import Updater from "./Updater";

function roomState(room: NonNullable<AppState["player"]>): [className: string, text: string] {
  if (room.refused) return ["bad", room.refused];
  if (!room.connected) return ["warn", "Connecting…"];
  if (!room.hostOnline) return ["warn", "Connected. The host's app is closed."];
  return ["ok", "Connected"];
}

export default function Playing({ app }: { app: AppState }) {
  const { live, message } = useStore();
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const { player: room, status } = app;
  if (!room) return null;

  const [state, text] = roomState(room);
  const obs = {
    closed: "Closed",
    idle: "Open, not recording",
    recording: `Recording ${duration(now - (status.recordingSince ?? now))}`,
  }[status.obs];
  const leave = () => {
    if (confirm("Leave this room? You can join again with the invite.")) void act("leave");
  };

  return (
    <div className="setup">
      <h1>{room.game ?? "Waiting for the host"}</h1>
      <ThisPc app={app} />
      <dl>
        <dt>
          Room <RoomCode code={room.code} invite={room.invite} />
        </dt>
        <dd className={state}>{text}</dd>
        <dt>Game</dt>
        <dd>{status.inGame ? "Running" : "Not running"}</dd>
        <dt>OBS</dt>
        <dd className={status.obs === "recording" ? "ok" : ""}>{obs}</dd>
        {app.shop && (
          <>
            <dt>Shop</dt>
            <dd>{app.shop.counted}, read from your save</dd>
          </>
        )}
        {room.waiting > 0 && (
          <>
            <dt>Waiting to send</dt>
            <dd>{room.waiting}, safe on this PC until the host has them</dd>
          </>
        )}
      </dl>
      <NameFiles key={`${status.obs === "closed"} ${status.problems.join()}`} />
      {app.appid !== null && <ResetRow appid={app.appid} />}
      <p className="dim">
        Playing as {app.name}. You can close this window, the app keeps running in the tray.
      </p>
      {message && <p className="bad">{message}</p>}
      {!live && <p className="bad">The app is closed.</p>}
      <button className="danger" onClick={leave}>
        Leave room
      </button>
      <Updater update={app.update} />
    </div>
  );
}
