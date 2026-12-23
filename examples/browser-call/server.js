// A stand-in for a product: it serves a page, creates calls, and answers as the agent by streaming
// from any OpenAI-compatible chat server. For trying calls on one machine, not for deployment: it
// lets anyone who can reach it call.
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { fileURLToPath } from "node:url";

const FILES = {
  "/": ["text/html", new URL("./index.html", import.meta.url)],
  "/page.js": ["text/javascript", new URL("./page.js", import.meta.url)],
  "/sdk/call.js": ["text/javascript", new URL(import.meta.resolve("@conversation/runtime/call"))],
  "/sdk/call-worklet.js": [
    "text/javascript",
    new URL(import.meta.resolve("@conversation/runtime/call-worklet")),
  ],
};
const PROMPT =
  "You are on a voice call. Answer in one to three short spoken sentences, without lists or markup.";
const AGENT_TOKEN = randomUUID();

/** @param {{callServer: string, serviceKey: string, chatUrl: string, chatModel: string, chatKey?: string}} settings */
export function createExample(settings) {
  /** @type {Map<string, {role: string, content: string}[]>} */
  const conversations = new Map();
  /** @type {Map<string, AbortController>} */
  const running = new Map();

  async function createCall(response) {
    const created = await fetch(`${settings.callServer}/v1/calls`, {
      method: "POST",
      headers: { authorization: `Bearer ${settings.serviceKey}` },
      body: JSON.stringify({ subject: randomUUID(), agent: { bearer_token: AGENT_TOKEN } }),
    });
    if (!created.ok) return reply(response, 502, { error: `call server: ${created.status}` });
    const { ticket } = await created.json();
    const url = `${settings.callServer.replace(/^http/, "ws")}/v1/call`;
    return reply(response, 200, { ticket, url });
  }

  async function chat(request, response) {
    const { query, conversationId } = JSON.parse(await body(request));
    const id = conversationId || randomUUID();
    const history = conversations.get(id) ?? [];
    conversations.set(id, history);
    history.push({ role: "user", content: query });
    response.writeHead(200, { "content-type": "text/event-stream" });
    const say = (event) => response.write(`data: ${JSON.stringify(event)}\n\n`);
    say({ event: "conversation_bound", conversation_id: id });

    const stop = new AbortController();
    running.set(id, stop);
    let answer = "";
    try {
      const upstream = await fetch(settings.chatUrl, {
        method: "POST",
        signal: stop.signal,
        headers: {
          "content-type": "application/json",
          ...(settings.chatKey ? { authorization: `Bearer ${settings.chatKey}` } : {}),
        },
        body: JSON.stringify({
          model: settings.chatModel,
          stream: true,
          messages: [{ role: "system", content: PROMPT }, ...history],
        }),
      });
      if (!upstream.ok) throw new Error(`chat server: ${upstream.status}`);
      for await (const line of lines(upstream.body)) {
        if (!line.startsWith("data:") || line.includes("[DONE]")) continue;
        const delta = JSON.parse(line.slice(5)).choices?.[0]?.delta?.content;
        if (!delta) continue;
        answer += delta;
        say({ event: "message", answer: delta });
      }
      say({ event: "message_end" });
    } catch (error) {
      if (!stop.signal.aborted) console.error(error.message);
      say({ event: stop.signal.aborted ? "aborted" : "error" });
    } finally {
      if (running.get(id) === stop) running.delete(id);
      if (answer) history.push({ role: "assistant", content: answer });
      response.end();
    }
  }

  return createServer((request, response) => {
    handle(request, response).catch((error) => {
      console.error(error.message);
      if (!response.headersSent) reply(response, 500, { error: "internal" });
      else response.end();
    });
  });

  async function handle(request, response) {
    const path = new URL(request.url, "http://localhost").pathname;
    if (request.method === "GET" && Object.hasOwn(FILES, path)) {
      const [type, file] = FILES[path];
      response.writeHead(200, { "content-type": type, "cache-control": "no-store" });
      return response.end(await readFile(file));
    }
    if (request.method === "POST" && path === "/call") return createCall(response);
    if (request.method === "POST" && path.startsWith("/agent/")) {
      if (request.headers.authorization !== `Bearer ${AGENT_TOKEN}`) {
        return reply(response, 401, { error: "unauthorized" });
      }
      if (path === "/agent/chat") return chat(request, response);
      const abort = /^\/agent\/chat\/([^/]+)\/abort$/.exec(path);
      if (abort) {
        running.get(decodeURIComponent(abort[1]))?.abort();
        return reply(response, 200, {});
      }
    }
    return reply(response, 404, { error: "not_found" });
  }
}

function reply(response, status, value) {
  response.writeHead(status, { "content-type": "application/json" });
  response.end(JSON.stringify(value));
}

async function body(request) {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8");
}

async function* lines(stream) {
  const decoder = new TextDecoder();
  let rest = "";
  for await (const chunk of stream) {
    rest += decoder.decode(chunk, { stream: true });
    const complete = rest.split("\n");
    rest = complete.pop();
    yield* complete;
  }
  if (rest) yield rest;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { CALL_SERVER_SERVICE_KEY: serviceKey, CHAT_URL: chatUrl, CHAT_MODEL: chatModel } = process.env;
  if (!serviceKey || !chatUrl || !chatModel) {
    console.error("Set CALL_SERVER_SERVICE_KEY, CHAT_URL and CHAT_MODEL. See README.md.");
    process.exit(1);
  }
  const port = Number(process.env.PORT ?? 8791);
  createExample({
    callServer: process.env.CALL_SERVER_URL ?? "http://127.0.0.1:8790",
    serviceKey,
    chatUrl,
    chatModel,
    chatKey: process.env.CHAT_KEY,
  }).listen(port, "127.0.0.1", () => console.log(`Open http://localhost:${port}`));
}
