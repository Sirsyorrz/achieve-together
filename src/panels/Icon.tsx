import { useEffect, useState } from "react";

const RETRY_MS = [2_000, 10_000, 30_000];

/** Steam's image servers drop a request now and then, and browsers never ask twice. */
export default function Icon({ src, name }: { src: string; name: string }) {
  const [tries, setTries] = useState(0);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    if (!failed || tries >= RETRY_MS.length) return;
    const timer = setTimeout(() => {
      setTries(tries + 1);
      setFailed(false);
    }, RETRY_MS[tries]);
    return () => clearTimeout(timer);
  }, [failed, tries]);

  if (!src || failed) {
    return (
      <span className="noicon" title={name}>
        {name.slice(0, 1).toUpperCase()}
      </span>
    );
  }
  return (
    <img
      src={tries ? `${src}?retry=${tries}` : src}
      alt=""
      loading="lazy"
      onError={() => setFailed(true)}
    />
  );
}
