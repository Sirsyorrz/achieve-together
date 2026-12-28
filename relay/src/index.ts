import { newCode, newKey, isCode, sha256 } from "./codes";

export { Room } from "./room";

async function createRoom(env: Env): Promise<Response> {
  const hostKey = newKey();
  const hash = await sha256(hostKey);
  for (;;) {
    const code = newCode();
    if (await env.ROOMS.getByName(code).create(hash)) {
      return Response.json({ code, hostKey }, { status: 201 });
    }
  }
}

export default {
  async fetch(request, env): Promise<Response> {
    const { pathname } = new URL(request.url);
    const isCreate = request.method === "POST" && pathname === "/rooms";
    const join = pathname.match(/^\/rooms\/([^/]+)\/ws$/);
    if (!isCreate && !join) return Response.json({ error: "not-found" }, { status: 404 });

    const key = request.headers.get("CF-Connecting-IP") ?? "local";
    if (!(await env.LIMITER.limit({ key })).success) {
      return Response.json({ error: "slow-down" }, { status: 429 });
    }
    if (isCreate) return createRoom(env);

    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return Response.json({ error: "websocket-only" }, { status: 426 });
    }
    const code = join?.[1] ?? "";
    if (!isCode(code)) return Response.json({ error: "no-such-room" }, { status: 404 });
    return env.ROOMS.getByName(code).fetch(request);
  },
} satisfies ExportedHandler<Env>;
