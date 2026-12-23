import assert from "node:assert/strict";
import { createServer } from "node:http";
import test from "node:test";

import { createExample } from "../server.js";

async function listen(server, t) {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return `http://127.0.0.1:${server.address().port}`;
}

test("the page, its call and the agent's answers work together", async (t) => {
  let created;
  const chats = [];
  const upstream = await listen(
    createServer(async (request, response) => {
      let text = "";
      for await (const chunk of request) text += chunk;
      if (request.url === "/v1/calls") {
        created = { authorization: request.headers.authorization, ...JSON.parse(text) };
        response.writeHead(201).end(JSON.stringify({ ticket: "ticket-1" }));
        return;
      }
      chats.push(JSON.parse(text).messages.slice(1));
      for (const content of ["Hel", "lo."]) {
        response.write(`data: ${JSON.stringify({ choices: [{ delta: { content } }] })}\n\n`);
      }
      // The third question is left unfinished, to be aborted.
      if (chats.length < 3) response.end("data: [DONE]\n\n");
    }),
    t,
  );
  const page = await listen(
    createExample({
      callServer: upstream,
      serviceKey: "service",
      chatUrl: `${upstream}/chat`,
      chatModel: "model",
    }),
    t,
  );

  for (const path of ["/", "/page.js", "/sdk/call.js", "/sdk/call-worklet.js"]) {
    assert.equal((await fetch(page + path)).status, 200, path);
  }
  assert.equal((await fetch(`${page}/server.js`)).status, 404);

  const call = await (await fetch(`${page}/call`, { method: "POST" })).json();
  assert.deepEqual(call, { ticket: "ticket-1", url: `${upstream.replace("http", "ws")}/v1/call` });
  assert.equal(created.authorization, "Bearer service");

  const authorization = `Bearer ${created.agent.bearer_token}`;
  const ask = (query, conversationId, token = authorization) =>
    fetch(`${page}/agent/chat`, {
      method: "POST",
      headers: { authorization: token },
      body: JSON.stringify({ query, conversationId }),
    });
  assert.equal((await ask("hi", "", "Bearer wrong")).status, 401);
  const events = (await (await ask("hi", "")).text())
    .trim()
    .split("\n\n")
    .map((event) => JSON.parse(event.slice(5)));
  const id = events[0].conversation_id;
  assert.deepEqual(events, [
    { event: "conversation_bound", conversation_id: id },
    { event: "message", answer: "Hel" },
    { event: "message", answer: "lo." },
    { event: "message_end" },
  ]);
  await (await ask("again", id)).text();
  assert.deepEqual(chats[1], [
    { role: "user", content: "hi" },
    { role: "assistant", content: "Hello." },
    { role: "user", content: "again" },
  ]);

  const unfinished = await ask("long", id);
  await fetch(`${page}/agent/chat/${id}/abort`, { method: "POST", headers: { authorization } });
  assert.match(await unfinished.text(), /"event":"aborted"/);
});
