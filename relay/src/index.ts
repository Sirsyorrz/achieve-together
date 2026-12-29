import { newCode, newKey, isCode, sha256 } from "./codes";

export { Link, Room } from "./room";

/** Without this, anyone who finds the address could host on it. */
async function mayHost(request: Request, env: Env): Promise<boolean> {
  const given = request.headers.get("Authorization")?.replace(/^Bearer /, "") ?? "";
  if (!env.HOST_PASSWORD) return false;
  return crypto.subtle.timingSafeEqual(await sha256(given), await sha256(env.HOST_PASSWORD));
}

async function createRoom(request: Request, env: Env): Promise<Response> {
  if (!(await mayHost(request, env))) {
    return Response.json({ error: "wrong-password" }, { status: 401 });
  }
  const hostKey = newKey();
  const hash = await sha256(hostKey);
  for (;;) {
    const code = newCode();
    if (await env.ROOMS.getByName(code).create(code, hash)) {
      return Response.json({ code, hostKey, createdAt: Date.now() }, { status: 201 });
    }
  }
}

async function deleteRoom(request: Request, env: Env, code: string): Promise<Response> {
  const key = request.headers.get("Authorization")?.replace(/^Bearer /, "") ?? "";
  const result = isCode(code) ? await env.ROOMS.getByName(code).destroy(key) : "no-such-room";
  if (result === "deleted") return new Response(null, { status: 204 });
  return Response.json({ error: result }, { status: result === "wrong-key" ? 403 : 404 });
}

export default {
  async fetch(request, env): Promise<Response> {
    const { pathname } = new URL(request.url);
    const isCreate = request.method === "POST" && pathname === "/rooms";
    const join = pathname.match(/^\/rooms\/([^/]+)\/ws$/);
    if (/^\/board\/[0-9a-f]{32}$/.test(pathname)) {
      return env.ASSETS.fetch(new URL("/", request.url));
    }
    const remove = request.method === "DELETE" && pathname.match(/^\/rooms\/([^/]+)$/);
    const board = pathname.match(/^\/boards\/([0-9a-f]{32})\/ws$/);
    if (!isCreate && !join && !board && !remove) {
      return Response.json({ error: "not-found" }, { status: 404 });
    }

    const key = request.headers.get("CF-Connecting-IP") ?? "local";
    if (!(await env.LIMITER.limit({ key })).success) {
      return Response.json({ error: "slow-down" }, { status: 429 });
    }
    if (isCreate) return createRoom(request, env);
    if (remove) return deleteRoom(request, env, remove[1] ?? "");

    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return Response.json({ error: "websocket-only" }, { status: 426 });
    }
    const code = board ? await env.LINKS.getByName(board[1] ?? "").target() : join?.[1];
    if (!code || !isCode(code)) return Response.json({ error: "no-such-room" }, { status: 404 });
    return env.ROOMS.getByName(code).fetch(request);
  },
} satisfies ExportedHandler<Env>;
