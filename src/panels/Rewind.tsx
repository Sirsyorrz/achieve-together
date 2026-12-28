import { useEffect, useMemo, useState } from "react";
import { exact } from "../format";
import { history } from "../rewind";
import { useStore } from "../store";
import type { Board } from "../types";

/** A full replay takes about a minute, but never flickers or drags. */
const pace = (steps: number) => Math.min(600, Math.max(60, 60_000 / steps));

export default function Rewind({ board, hidden }: { board: Board; hidden: boolean }) {
  const { step, set } = useStore();
  const [playing, setPlaying] = useState(false);
  const log = useMemo(() => history(board), [board]);
  const at = Math.min(step ?? log.length, log.length);

  useEffect(() => {
    if (!playing) return;
    if (at >= log.length) return setPlaying(false);
    const timer = setTimeout(() => set({ step: at + 1 }), pace(log.length));
    return () => clearTimeout(timer);
  }, [playing, at, log.length, set]);

  const go = (to: number) => {
    setPlaying(false);
    set({ step: Math.max(0, Math.min(log.length, to)) });
  };
  const play = () => {
    if (!playing && at >= log.length) set({ step: 0 });
    setPlaying(!playing);
  };
  const last = log[at - 1];
  if (hidden) return null;

  return (
    <div className="rewind">
      <button className="small" onClick={() => go(0)}>
        Start
      </button>
      <button className="small" title="One unlock back" onClick={() => go(at - 1)}>
        ‹
      </button>
      <button className="small play" onClick={play}>
        {playing ? "Pause" : "Play"}
      </button>
      <button className="small" title="One unlock forward" onClick={() => go(at + 1)}>
        ›
      </button>
      <input
        type="range"
        aria-label="Point in time"
        min={0}
        max={log.length}
        value={at}
        onChange={(e) => go(Number(e.target.value))}
      />
      <span className="rewind-label">
        {last ? exact(last.at) : "Start"}{" "}
        <span className="dim">
          {at} / {log.length}
        </span>
      </span>
      <span className="dim">R hides this bar</span>
    </div>
  );
}
