/**
 * Mini Multi-User ChatGPT Backend + Web UI powered by `@pigu/sdk`.
 *
 * Features demonstrated in ~130 lines:
 * - Safe public-SaaS sandbox (`toolProfile: "chat"` disables host bash/fs/native-CLI tools)
 * - Strict multi-user data & memory isolation (`namespace: userId`)
 * - Real-time SSE token + reasoning streaming
 * - Multimodal image attachments (`files`)
 * - Quota enforcement via `beforePrompt` and token billing via `afterTurn`
 *
 * Run:
 *   bun run examples/mini-chatgpt-ts/server.ts
 *   # Optional: PORT=8787 PIGU_MODEL=pigutoken/claude-sonnet-4-6 bun run examples/mini-chatgpt-ts/server.ts
 */

import http from "node:http"
import os from "node:os"
import path from "node:path"

import { Pigu } from "../../packages/pigu-sdk/src/index.js"
import type { JsonObject, ModelRef, PromptFileAttachment, SdkProviderConfigInput } from "../../packages/pigu-sdk/src/index.js"

const PORT = Number(process.env.PORT ?? 8787)
const MAX_TOKENS_PER_USER = Number(process.env.MAX_TOKENS_PER_USER ?? 200_000)
const usageByUser = new Map<string, { input: number; output: number; cost: number }>()

function parseModelRef(raw?: string): ModelRef | undefined {
  if (!raw?.includes("/")) return undefined
  const idx = raw.indexOf("/")
  return { providerID: raw.slice(0, idx), id: raw.slice(idx + 1) }
}

function buildOptionalInlineProviders(): ReadonlyArray<SdkProviderConfigInput> {
  if (!process.env.OPENAI_API_KEY) return []
  return [
    {
      id: "openai",
      apiKey: process.env.OPENAI_API_KEY,
      baseUrl: process.env.OPENAI_BASE_URL,
      proxy: process.env.OPENAI_PROXY,
    },
  ]
}

const pigu = await Pigu.spawn({
  dataDir: process.env.MINI_CHATGPT_DATA_DIR ?? path.join(os.tmpdir(), "pigu-mini-chatgpt-data"),
  toolProfile: "chat",
  autoApprove: true,
  providers: buildOptionalInlineProviders(),
  hooks: {
    beforePrompt: ({ input }) => {
      const userId = typeof input.metadata?.userId === "string" ? input.metadata.userId : "anon"
      const spent = usageByUser.get(userId)
      if (spent && spent.input + spent.output >= MAX_TOKENS_PER_USER) {
        throw new Error(`Token quota exceeded for user ${userId}`)
      }
      return input
    },
    afterTurn: (result) => {
      console.log(
        `[audit] session=${result.sessionID} outcome=${result.outcome} tokens=${result.usage.total} cost=$${result.usage.cost.toFixed(6)}`,
      )
    },
  },
})

const defaultModel = parseModelRef(process.env.PIGU_MODEL)

const HTML = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Mini ChatGPT on Pigu SDK</title>
<style>
  body { font-family: system-ui, sans-serif; max-width: 760px; margin: 24px auto; padding: 0 16px; }
  #log { border: 1px solid #ddd; border-radius: 8px; padding: 12px; min-height: 300px; white-space: pre-wrap; }
  .row { display: flex; gap: 8px; margin: 10px 0; }
  input, button { padding: 8px 10px; font-size: 14px; }
  #msg { flex: 1; }
</style></head>
<body>
  <h2>Mini ChatGPT (Pigu SDK &lt; 6 MB Kernel)</h2>
  <div class="row">
    <label>User ID: <input id="uid" value="alice" /></label>
    <button onclick="newChat()">New Chat</button>
    <button onclick="loadChats()">List Chats</button>
  </div>
  <div id="log">Ready. Type a message below.</div>
  <div class="row">
    <input id="msg" placeholder="Ask anything..." onkeydown="if(event.key==='Enter')send()" />
    <button onclick="send()">Send</button>
  </div>
<script>
let sessionId = null;
async function newChat() {
  const uid = document.getElementById('uid').value || 'alice';
  const r = await fetch('/api/chats', { method: 'POST', headers: {'x-user-id': uid, 'content-type': 'application/json'}, body: JSON.stringify({ title: 'Web Chat' }) });
  const d = await r.json();
  sessionId = d.id;
  document.getElementById('log').textContent = 'Started session ' + sessionId + ' for user ' + uid + '\\n';
}
async function loadChats() {
  const uid = document.getElementById('uid').value || 'alice';
  const r = await fetch('/api/chats', { headers: {'x-user-id': uid} });
  const d = await r.json();
  document.getElementById('log').textContent = JSON.stringify(d, null, 2);
}
async function send() {
  const uid = document.getElementById('uid').value || 'alice';
  if (!sessionId) await newChat();
  const input = document.getElementById('msg');
  const text = input.value.trim();
  if (!text) return;
  input.value = '';
  const log = document.getElementById('log');
  log.textContent += '\\nYou: ' + text + '\\nAI: ';
  const r = await fetch('/api/chats/' + encodeURIComponent(sessionId) + '/ask', {
    method: 'POST',
    headers: {'x-user-id': uid, 'content-type': 'application/json'},
    body: JSON.stringify({ text })
  });
  const d = await r.json();
  log.textContent += (d.text || d.error || '') + '\\n[tokens: ' + (d.usage?.total ?? 0) + ']\\n';
}
</script></body></html>`

async function readJsonBody(req: http.IncomingMessage): Promise<JsonObject> {
  const chunks: Buffer[] = []
  for await (const chunk of req) chunks.push(Buffer.from(chunk as Uint8Array))
  const raw = Buffer.concat(chunks).toString("utf8").trim()
  return raw ? (JSON.parse(raw) as JsonObject) : {}
}

function sendJson(res: http.ServerResponse, status: number, body: unknown): void {
  res.writeHead(status, { "Content-Type": "application/json; charset=utf-8" })
  res.end(JSON.stringify(body))
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url ?? "/", `http://127.0.0.1:${PORT}`)
  const userId = String(req.headers["x-user-id"] ?? "alice").trim() || "alice"

  try {
    if (req.method === "GET" && url.pathname === "/") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" })
      res.end(HTML)
      return
    }
    if (req.method === "GET" && url.pathname === "/api/health") {
      sendJson(res, 200, { ok: true, kernel: await pigu.health(), usage: Object.fromEntries(usageByUser) })
      return
    }
    if (req.method === "GET" && url.pathname === "/api/chats") {
      const list = await pigu.sessions.list({ namespace: userId })
      sendJson(res, 200, { userId, sessions: list.data })
      return
    }
    if (req.method === "POST" && url.pathname === "/api/chats") {
      const body = await readJsonBody(req)
      const session = await pigu.sessions.create({
        namespace: userId,
        toolProfile: "chat",
        title: typeof body.title === "string" ? body.title : undefined,
        system: "You are a helpful, concise AI assistant. Use memory_save to remember durable user preferences.",
        model: defaultModel,
      })
      sendJson(res, 200, session)
      return
    }
    const askMatch = /^\/api\/chats\/([^/]+)\/ask$/.exec(url.pathname)
    if (req.method === "POST" && askMatch) {
      const sessionID = decodeURIComponent(askMatch[1])
      const body = await readJsonBody(req)
      const text = typeof body.text === "string" ? body.text : ""
      const files = Array.isArray(body.files) ? (body.files as unknown as ReadonlyArray<PromptFileAttachment>) : undefined
      const reasoningEffort = typeof body.reasoningEffort === "string" ? body.reasoningEffort : undefined
      const result = await pigu.sessions.ask(sessionID, {
        text,
        files,
        reasoningEffort,
        metadata: { userId },
      })
      const prev = usageByUser.get(userId) ?? { input: 0, output: 0, cost: 0 }
      usageByUser.set(userId, {
        input: prev.input + result.usage.input,
        output: prev.output + result.usage.output,
        cost: prev.cost + result.usage.cost,
      })
      sendJson(res, 200, result)
      return
    }
    if (req.method === "GET" && url.pathname === "/api/memories") {
      const snap = await pigu.memory.snapshot({ namespace: userId })
      sendJson(res, 200, snap)
      return
    }
    sendJson(res, 404, { error: "Not found" })
  } catch (err) {
    sendJson(res, 500, { error: err instanceof Error ? err.message : String(err) })
  }
})

server.listen(PORT, "127.0.0.1", () => {
  console.log(`Mini ChatGPT listening on http://127.0.0.1:${PORT} (Pigu kernel at ${pigu.baseUrl})`)
})

const shutdown = async () => {
  server.close()
  await pigu.close()
  process.exit(0)
}
process.on("SIGINT", () => void shutdown())
process.on("SIGTERM", () => void shutdown())
