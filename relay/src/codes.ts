// No I, L, O or U, so a code never contains letters that look like digits.
const ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LENGTH = 6;

const hex = (bytes: Uint8Array) => bytes.toHex();

export function newCode(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(LENGTH));
  return Array.from(bytes, (b) => ALPHABET[b % ALPHABET.length]).join("");
}

export function isCode(input: string): boolean {
  return input.length === LENGTH && [...input].every((c) => ALPHABET.includes(c));
}

export function newKey(): string {
  return hex(crypto.getRandomValues(new Uint8Array(32)));
}

/** Long enough that a shared board can't be found by guessing. */
export function newLink(): string {
  return hex(crypto.getRandomValues(new Uint8Array(16)));
}

export async function sha256(text: string): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
}

/** The public id is derived from the player's secret token, so seeing an id doesn't let you use it. */
export async function playerId(token: string): Promise<string> {
  return hex((await sha256(token)).slice(0, 8));
}
