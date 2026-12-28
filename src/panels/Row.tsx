import type { ReactNode } from "react";

export default function Row({ label, hint, children }: { label: string; hint: string; children: ReactNode }) {
  return (
    <div className="setrow">
      <div>
        <div>{label}</div>
        <div className="dim">{hint}</div>
      </div>
      {children}
    </div>
  );
}
