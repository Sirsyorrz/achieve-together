import { DurableObject } from "cloudflare:workers";
import { newLink, playerId, sha256 } from "./codes";
import {
  CLOSE,
  MAX_MESSAGE,
  MAX_NAME,
  MAX_PLAYERS,
  MAX_VIEWERS,
  OLD_PROTOCOL,
  PROTOCOL,
  type FromAnyone,
  type FromHost,
  type FromPlayer,
  type FromRelay,
  type Player,
  type Role,
  type Settings,
} from "./protocol";

/** Kept on the socket itself because memory is lost when the room hibernates. */
interface Client {
  role: Role;
  id: string;
  name: string;
}

const reject = (status: number, error: string) => Response.json({ error }, { status });

/** Finds the room behind a shared board link, so the link never contains the room code. */
export class Link extends DurableObject<Env> {
  point(code: string): void {
    this.ctx.storage.kv.put("code", code);
  }

  target(): string | undefined {
    return this.ctx.storage.kv.get<string>("code");
  }

  async forget(): Promise<void> {
    await this.ctx.storage.deleteAll();
  }
}

export class Room extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Answered without waking the room.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  /** Returns false if the code is already taken. */
  create(code: string, hostKeyHash: Uint8Array): boolean {
    const { kv } = this.ctx.storage;
    if (kv.get("hostKey")) return false;
    kv.put("hostKey", hostKeyHash);
    kv.put("code", code);
    return true;
  }

  /** Forgets the room, so its code and shared link stop working. */
  async destroy(key: string): Promise<"deleted" | "no-such-room" | "wrong-key"> {
    const hostKey = this.ctx.storage.kv.get<Uint8Array>("hostKey");
    if (!hostKey) return "no-such-room";
    if (!crypto.subtle.timingSafeEqual(await sha256(key), hostKey)) return "wrong-key";
    const { link } = this.settings();
    if (link) await this.env.LINKS.getByName(link).forget();
    for (const ws of this.sockets()) this.drop(ws, CLOSE.deleted, "deleted");
    await this.ctx.storage.deleteAll();
    return "deleted";
  }

  override async fetch(request: Request): Promise<Response> {
    const hostKey = this.ctx.storage.kv.get<Uint8Array>("hostKey");
    if (!hostKey) return reject(404, "no-such-room");

    const offered = (request.headers.get("Sec-WebSocket-Protocol") ?? "").split(/,\s*/);
    const [role, secret = ""] = (offered[1] ?? "").split(".");
    const protocol = offered[0];
    if (protocol !== PROTOCOL && protocol !== OLD_PROTOCOL) return reject(400, "bad-protocol");

    let client: Client;
    if (role === "host") {
      const given = await sha256(secret);
      if (!crypto.subtle.timingSafeEqual(given, hostKey)) return reject(403, "wrong-key");
      client = { role, id: "host", name: "" };
    } else if (role === "player") {
      const name = (new URL(request.url).searchParams.get("name") ?? "").trim();
      if (!name || name.length > MAX_NAME) return reject(400, "bad-name");
      if (secret.length < 32) return reject(400, "bad-token");
      client = { role, id: await playerId(secret), name };
      const refused = this.refusal(client.id);
      if (refused) return reject(403, refused);
    } else if (role === "viewer") {
      const link = this.settings().link;
      if (!link || new URL(request.url).pathname !== `/boards/${link}/ws`) {
        return reject(403, "not-shared");
      }
      if (this.sockets("viewer").length >= MAX_VIEWERS) return reject(503, "room-full");
      client = { role, id: crypto.randomUUID(), name: "" };
    } else {
      return reject(400, "bad-role");
    }
    return this.accept(client, protocol);
  }

  private refusal(id: string): string | null {
    const { kv } = this.ctx.storage;
    if (kv.get<string[]>("removed")?.includes(id)) return "removed";
    const allowed = kv.get<string[]>("allowed");
    if (allowed && !allowed.includes(id)) return "locked";
    const others = this.players().filter((p) => p.id !== id);
    return others.length >= MAX_PLAYERS ? "room-full" : null;
  }

  private accept(client: Client, protocol: string): Response {
    // A reconnect can arrive before the old connection is known to be dead.
    const stale = this.find(client.id);
    if (stale) this.drop(stale, CLOSE.replaced, "replaced");

    const { 0: remote, 1: local } = new WebSocketPair();
    this.ctx.acceptWebSocket(local, [client.role, client.id]);
    local.serializeAttachment(client);

    const { role, id, name } = client;
    if (role === "host") {
      const settings = this.settings();
      this.send(local, { type: "welcome", role, players: this.players(), settings });
      for (const viewer of this.viewerIds()) this.send(local, { type: "viewer", id: viewer });
      if (!stale) this.sendToRest({ type: "host", online: true });
    } else {
      const hostOnline = this.find("host") !== undefined;
      this.send(local, { type: "welcome", role, id, hostOnline });
      this.sendToHost(role === "player" ? { type: "joined", id, name } : { type: "viewer", id });
    }

    return new Response(null, {
      status: 101,
      webSocket: remote,
      headers: { "Sec-WebSocket-Protocol": protocol },
    });
  }

  override async webSocketMessage(ws: WebSocket, raw: string | ArrayBuffer): Promise<void> {
    const client = clientOf(ws);
    if (!client) return;
    const message = parse(raw);
    if (!message) return this.send(ws, { type: "error", error: "bad-message" });

    if (message.type === "time") {
      this.send(ws, { type: "time", sent: message.sent, server: Date.now() });
    } else if (client.role === "host") {
      if (message.type === "send" && !("to" in message)) {
        return this.send(ws, { type: "error", error: "bad-message" });
      }
      await this.fromHost(ws, message as FromHost);
    } else if (client.role === "player" && message.type === "send") {
      const sent = this.sendToHost({ type: "message", from: client.id, data: message.data });
      if (!sent) this.send(ws, { type: "error", error: "host-offline" });
    } else {
      this.send(ws, { type: "error", error: "not-allowed" });
    }
  }

  private async fromHost(ws: WebSocket, message: FromHost): Promise<void> {
    const { kv } = this.ctx.storage;
    const { removed, link } = this.settings();
    switch (message.type) {
      case "send": {
        const out: FromRelay = { type: "message", data: message.data };
        if (message.to === "players" || message.to === "viewers") {
          const tag = message.to === "players" ? "player" : "viewer";
          for (const target of this.sockets(tag)) this.send(target, out);
          return;
        }
        const target = this.find(message.to);
        if (target) this.send(target, out);
        else this.send(ws, { type: "error", error: "unknown-target" });
        return;
      }
      case "lock":
        kv.put("allowed", message.allow);
        break;
      case "unlock":
        kv.delete("allowed");
        break;
      case "remove": {
        if (!removed.includes(message.id)) kv.put("removed", [...removed, message.id]);
        const target = this.sockets("player").find((s) => clientOf(s)?.id === message.id);
        if (target) this.leave(target, CLOSE.removed, "removed");
        break;
      }
      case "restore":
        kv.put("removed", removed.filter((id) => id !== message.id));
        break;
      case "share": {
        if (message.on === (link !== null)) break;
        if (message.on) {
          const created = newLink();
          kv.put("link", created);
          await this.env.LINKS.getByName(created).point(kv.get<string>("code") ?? "");
        } else if (link) {
          kv.delete("link");
          for (const viewer of this.sockets("viewer")) {
            this.drop(viewer, CLOSE.unshared, "sharing was turned off");
          }
          await this.env.LINKS.getByName(link).forget();
        }
        break;
      }
    }
    this.send(ws, { type: "settings", settings: this.settings() });
  }

  private settings(): Settings {
    const { kv } = this.ctx.storage;
    return {
      locked: kv.get("allowed") !== undefined,
      removed: kv.get<string[]>("removed") ?? [],
      link: kv.get<string>("link") ?? null,
    };
  }

  override webSocketClose(ws: WebSocket): void {
    this.leave(ws, 1000, "");
  }

  override webSocketError(ws: WebSocket): void {
    this.leave(ws, 1011, "");
  }

  /** Closes a socket and tells the others, once. */
  private leave(ws: WebSocket, code: number, reason: string): void {
    const client = clientOf(ws);
    this.drop(ws, code, reason);
    if (client?.role === "host") this.sendToRest({ type: "host", online: false });
    if (client?.role === "player") {
      this.sendToHost({ type: "left", id: client.id, name: client.name });
    }
  }

  private drop(ws: WebSocket, code: number, reason: string): void {
    // The close event still arrives later; without a client it is ignored.
    ws.serializeAttachment(null);
    ws.close(code, reason);
  }

  private sockets(tag?: string): WebSocket[] {
    return this.ctx.getWebSockets(tag).filter((ws) => clientOf(ws) !== null);
  }

  private find(id: string): WebSocket | undefined {
    return this.sockets(id)[0];
  }

  private players(): Player[] {
    return this.sockets("player").flatMap((ws) => {
      const client = clientOf(ws);
      return client ? [{ id: client.id, name: client.name }] : [];
    });
  }

  private viewerIds(): string[] {
    return this.sockets("viewer").flatMap((ws) => clientOf(ws)?.id ?? []);
  }

  private send(ws: WebSocket, message: FromRelay): void {
    try {
      ws.send(JSON.stringify(message));
    } catch {
      // The socket died; its close event does the cleanup.
    }
  }

  private sendToHost(message: FromRelay): boolean {
    const host = this.find("host");
    if (host) this.send(host, message);
    return host !== undefined;
  }

  private sendToRest(message: FromRelay): void {
    for (const ws of this.sockets()) {
      if (clientOf(ws)?.role !== "host") this.send(ws, message);
    }
  }
}

function clientOf(ws: WebSocket): Client | null {
  return ws.deserializeAttachment() as Client | null;
}

const isId = (value: unknown) => typeof value === "string";

function parse(raw: string | ArrayBuffer): FromHost | FromPlayer | FromAnyone | null {
  if (typeof raw !== "string" || raw.length > MAX_MESSAGE) return null;
  let m;
  try {
    m = JSON.parse(raw) as Record<string, unknown> | null;
  } catch {
    return null;
  }
  const valid =
    (m?.type === "time" && typeof m.sent === "number") ||
    (m?.type === "send" && "data" in m && (m.to === undefined || isId(m.to))) ||
    (m?.type === "share" && typeof m.on === "boolean") ||
    (m?.type === "lock" && Array.isArray(m.allow) && m.allow.every(isId)) ||
    m?.type === "unlock" ||
    ((m?.type === "remove" || m?.type === "restore") && isId(m.id));
  return valid ? (m as FromHost | FromPlayer | FromAnyone) : null;
}
