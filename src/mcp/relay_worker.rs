// RuStudio relay: a Cloudflare Worker with one Durable Object.
//
// RuStudio (the agent) connects out to wss://<this worker>/_agent with the
// key; Claude's connector calls https://<this worker>/mcp/<secret>. Each such
// request goes down the agent's WebSocket to RuStudio, which runs it against
// its local MCP server and sends the answer back the same way. Nothing is
// stored. The relay only moves text; RuStudio checks the secret in the path.
import { DurableObject } from "cloudflare:workers";

const MAX_BODY = 900000;
const WAIT_MS = 110000;

export default {
  async fetch(request, env) {
    const stub = env.RELAY.get(env.RELAY.idFromName("main"));
    return stub.fetch(request);
  },
};

function safeEqual(a, b) {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

function json(status, body) {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

export class Relay extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.pending = new Map();
    // Keep-alive from the agent is answered without waking this object.
    this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/_agent") return this.agent(request);
    if (url.pathname === "/") return new Response("RuStudio relay is running\n");
    if (url.pathname === "/mcp" || url.pathname.startsWith("/mcp/")) return this.forward(request, url);
    return new Response("not found", { status: 404 });
  }

  agent(request) {
    if (request.headers.get("Upgrade") !== "websocket") return new Response("expected a websocket", { status: 426 });
    const auth = request.headers.get("Authorization") || "";
    if (!safeEqual(auth, "Bearer " + this.env.AGENT_KEY)) return new Response("forbidden", { status: 403 });
    for (const old of this.ctx.getWebSockets()) {
      try { old.close(1000, "replaced by a newer connection"); } catch (_) {}
    }
    const pair = new WebSocketPair();
    this.ctx.acceptWebSocket(pair[1]);
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  async forward(request, url) {
    const sockets = this.ctx.getWebSockets();
    if (sockets.length === 0) {
      return json(503, { error: "RuStudio is not connected to the relay. Open RuStudio and turn the public link on." });
    }
    const body = request.method === "GET" || request.method === "HEAD" ? "" : await request.text();
    if (body.length > MAX_BODY) return json(413, { error: "request too large" });
    const headers = {};
    for (const k of ["content-type", "accept", "mcp-session-id", "mcp-protocol-version"]) {
      const v = request.headers.get(k);
      if (v) headers[k] = v;
    }
    const id = crypto.randomUUID();
    const answer = new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error("timeout"));
      }, WAIT_MS);
      this.pending.set(id, { resolve, timer, status: 502, headers: {}, parts: [] });
    });
    answer.catch(() => {});
    try {
      sockets[0].send(JSON.stringify({ t: "req", id, method: request.method, path: url.pathname + url.search, headers, body }));
    } catch (_) {
      const p = this.pending.get(id);
      if (p) clearTimeout(p.timer);
      this.pending.delete(id);
      return json(502, { error: "could not reach RuStudio" });
    }
    try {
      const r = await answer;
      return new Response(r.body, { status: r.status, headers: r.headers });
    } catch (_) {
      return json(504, { error: "RuStudio did not answer in time" });
    }
  }

  webSocketMessage(ws, message) {
    let m;
    try {
      m = JSON.parse(typeof message === "string" ? message : new TextDecoder().decode(message));
    } catch (_) {
      return;
    }
    if (!m || m.t !== "res") return;
    const p = this.pending.get(m.id);
    if (!p) return;
    if (m.status !== undefined) {
      p.status = m.status;
      p.headers = m.headers || {};
    }
    p.parts.push(m.chunk || "");
    if (m.last) {
      clearTimeout(p.timer);
      this.pending.delete(m.id);
      p.resolve({ status: p.status, headers: p.headers, body: p.parts.join("") });
    }
  }

  webSocketClose(ws, code) {
    try { ws.close(code === 1005 ? 1000 : code, "closed"); } catch (_) {}
  }
}
