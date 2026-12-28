import { useEffect, useState } from "react";
import { connect, useStore } from "./store";
import Achievements from "./panels/Achievements";
import Feed from "./panels/Feed";
import Settings from "./panels/Settings";
import Sidebar from "./panels/Sidebar";

export default function App() {
  const { board, live, message, search, set } = useStore();
  const [settings, setSettings] = useState(false);
  useEffect(connect, []);

  if (!board) {
    return <div className="empty dim">{message || "Loading the board…"}</div>;
  }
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
        <input
          className="search"
          type="search"
          placeholder="Search achievements"
          value={search}
          onChange={(e) => set({ search: e.target.value })}
        />
        {host && <button onClick={() => setSettings(true)}>Settings</button>}
      </header>
      <Sidebar board={board} />
      <Achievements board={board} />
      <Feed board={board} />
      <footer className="status">
        {message && <span className="bad">{message}</span>}
        <span className="spacer" />
        {!live && !message && <span className="bad">Not updating, the app is closed</span>}
        {live && host && !host.connected && <span className="warn">Reconnecting to players…</span>}
        {host?.shareUrl && <span>Board shared</span>}
        {host?.locked && <span>Room locked</span>}
        {host && (
          <span>
            Room code <b className="code">{host.code}</b>
          </span>
        )}
      </footer>
      {settings && host && (
        <Settings board={board} host={host} onClose={() => setSettings(false)} />
      )}
    </div>
  );
}
