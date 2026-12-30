import { useEffect, useState } from "react";
import { exact } from "./format";
import { rewind } from "./rewind";
import { connect, useStore, type Page } from "./store";
import Achievements from "./panels/Achievements";
import Feed from "./panels/Feed";
import Log from "./panels/Log";
import Playing from "./panels/Playing";
import Players from "./panels/Players";
import RoomCode from "./panels/RoomCode";
import Rewind from "./panels/Rewind";
import Settings from "./panels/Settings";
import Setup from "./panels/Setup";
import Sidebar from "./panels/Sidebar";
import Updater from "./panels/Updater";
import ThisPc from "./panels/ThisPc";
import type { Board } from "./types";

const PAGES: [Page, string][] = [
  ["achievements", "Achievements"],
  ["players", "Players"],
  ["log", "Log"],
];

export default function App() {
  const { app, board, message } = useStore();
  useEffect(connect, []);
  if (app?.role === "none") return <Setup app={app} />;
  if (app?.role === "player") return <Playing app={app} />;
  if (!board) return <div className="empty dim">{message || "Loading the board…"}</div>;
  return <BoardView current={board} />;
}

function BoardView({ current }: { current: Board }) {
  const { app, live, message, search, page, step, savedAt, set } = useStore();
  const [settings, setSettings] = useState(false);
  const [barHidden, setBarHidden] = useState(false);
  const rewinding = step !== null;
  useEffect(() => {
    const toggle = (e: KeyboardEvent) => {
      const typing = e.target instanceof HTMLInputElement && e.target.type === "search";
      if (rewinding && !typing && e.key === "r" && !e.ctrlKey && !e.metaKey) {
        setBarHidden((hidden) => !hidden);
      }
    };
    window.addEventListener("keydown", toggle);
    return () => window.removeEventListener("keydown", toggle);
  }, [rewinding]);

  const board = step === null ? current : rewind(current, step);
  const { host } = board;
  const percent = board.total ? Math.floor((board.done / board.total) * 100) : 0;

  return (
    <div className="app">
      <header className="top">
        <div className="title">{board.game}</div>
        <div className="progress" title={`${board.done} of ${board.total}`}>
          <div style={{ width: `${percent}%` }} />
        </div>
        <div className="count">
          <b>{board.done}</b> / {board.total} <span className="dim">{percent}%</span>
        </div>
        <nav className="tabs">
          {PAGES.map(([id, label]) => (
            <button
              key={id}
              className={page === id ? "sel" : ""}
              onClick={() => set(id === "log" ? { page: id, player: null } : { page: id })}
            >
              {label}
            </button>
          ))}
        </nav>
        <input
          className="search"
          type="search"
          placeholder="Search achievements"
          value={search}
          onChange={(e) => set({ search: e.target.value })}
        />
        <button
          className={rewinding ? "sel" : ""}
          onClick={() => {
            setBarHidden(false);
            set({ step: rewinding ? null : 0 });
          }}
        >
          {rewinding ? "Back to now" : "Rewind"}
        </button>
        {host && <button onClick={() => setSettings(true)}>Settings</button>}
      </header>
      <Sidebar board={board} />
      <div className="main">
        {app && !rewinding && <ThisPc app={app} />}
        {rewinding && <Rewind board={current} hidden={barHidden} />}
        {page === "achievements" && <Achievements board={board} />}
        {page === "players" && <Players board={board} />}
        {page === "log" && <Log board={board} />}
      </div>
      {page === "achievements" && <Feed board={board} />}
      <footer className="status">
        {app && <Updater update={app.update} />}
        {message && <span className="bad">{message}</span>}
        {savedAt !== null && <span>Saved {exact(savedAt)}</span>}
        <span className="spacer" />
        {!live && !message && <span className="bad">Not updating, the app is closed</span>}
        {live && host && !host.connected && (
          <span className="warn">{host.problem ?? "Reconnecting to players…"}</span>
        )}
        {host?.shareUrl && <span>Board shared</span>}
        {host?.locked && <span>Room locked</span>}
        {host && (
          <span>
            Invite <RoomCode code={host.code} invite={host.invite} />
          </span>
        )}
      </footer>
      {settings && host && (
        <Settings board={board} host={host} onClose={() => setSettings(false)} />
      )}
    </div>
  );
}
