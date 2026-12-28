import { act } from "../store";
import type { AppState } from "../types";

const ask = (request: string) => () => void act("update", { request });

/** Shows nothing until there is an update, so it stays out of the way. */
export default function Updater({ update }: { update: AppState["update"] }) {
  switch (update.kind) {
    case "idle":
      return null;
    case "found":
      return (
        <div className="updater">
          <span>
            Version <b>{update.version}</b> is available.
          </span>
          <button onClick={ask("install")}>Update</button>
          <button onClick={ask("dismiss")}>Later</button>
        </div>
      );
    case "downloading":
      return <div className="updater">Downloading… {update.percent}%</div>;
    case "ready":
      return (
        <div className="updater">
          <span>Update installed.</span>
          <button onClick={ask("restart")}>Restart now</button>
        </div>
      );
    case "note":
      return (
        <div className="updater">
          <span className="dim">{update.text}</span>
          <button onClick={ask("dismiss")}>Dismiss</button>
        </div>
      );
  }
}
