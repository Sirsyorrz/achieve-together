import { useEffect, useState } from "react";
import { useStore } from "../store";

export default function RoomCode({ code, invite }: { code: string; invite: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(timer);
  }, [copied]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(invite);
      setCopied(true);
    } catch {
      useStore.getState().set({ message: `Could not copy the invite ${invite}` });
    }
  };
  return (
    <button className="code" title={`Copy the invite ${invite}`} onClick={copy}>
      {copied ? "Copied" : code}
    </button>
  );
}
