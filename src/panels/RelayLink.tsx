import { useState, type FormEvent } from "react";
import { act } from "../store";

export default function RelayLink({ relay }: { relay: string | null }) {
  const [editing, setEditing] = useState(false);
  const [link, setLink] = useState("");
  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (!(await act("relay", { link }))) return;
    setLink("");
    setEditing(false);
  };

  if (relay && !editing) {
    return (
      <div className="formrow">
        <span className="grow dim">Hosting on {relay}</span>
        <button onClick={() => setEditing(true)}>Change</button>
      </div>
    );
  }
  return (
    <form onSubmit={save}>
      <div className="formrow">
        <input
          className="code"
          placeholder="Relay link"
          spellCheck={false}
          value={link}
          onChange={(e) => setLink(e.target.value.trim())}
        />
        {relay && (
          <button type="button" onClick={() => setEditing(false)}>
            Cancel
          </button>
        )}
        <button disabled={!link}>Save</button>
      </div>
      <p className="dim">
        Only needed to host. Get the link from whoever runs your relay, or set up your own with the
        steps in the README. Players just need an invite.
      </p>
    </form>
  );
}
