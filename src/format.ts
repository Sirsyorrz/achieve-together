const clock = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const date = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" });
const day = new Intl.DateTimeFormat(undefined, { dateStyle: "full" });
const full = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

/** The time for today, otherwise the day. */
export function when(at: number, now: number): string {
  if (new Date(at).toDateString() === new Date(now).toDateString()) return clock.format(at);
  const year = new Date(at).getFullYear();
  const short = date.format(at);
  return year === new Date(now).getFullYear() ? short : `${short} ${year}`;
}

export const time = (at: number) => clock.format(at);
export const longDay = (at: number) => day.format(at);
export const exact = (at: number) => full.format(at);

export function duration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const parts = [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60];
  return parts.map((n, i) => (i ? String(n).padStart(2, "0") : n)).join(":");
}

/** A rough length, such as "3 days" or "2 h 5 min". */
export function span(ms: number): string {
  const minutes = Math.round(ms / 60_000);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 100) return `${hours} h ${minutes % 60} min`;
  return `${Math.round(hours / 24)} days`;
}
