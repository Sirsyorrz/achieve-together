const time = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const date = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" });
const full = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

/** The time for today, otherwise the day. */
export function when(at: number, now: number): string {
  if (new Date(at).toDateString() === new Date(now).toDateString()) return time.format(at);
  const year = new Date(at).getFullYear();
  const day = date.format(at);
  return year === new Date(now).getFullYear() ? day : `${day} ${year}`;
}

export const exact = (at: number) => full.format(at);

export function duration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const parts = [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60];
  return parts.map((n, i) => (i ? String(n).padStart(2, "0") : n)).join(":");
}
