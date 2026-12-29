import { useEffect, useState } from "react";
import { useStore } from "../store";

export default function RoomCode({ code }: { code: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(timer);
  }, [copied]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
    } catch {
      useStore.getState().set({ message: `Could not copy the room code ${code}.` });
    }
  };
  return (
    <button className="code" title="Copy the room code" onClick={copy}>
      {copied ? "Copied" : code}
    </button>
  );
}
