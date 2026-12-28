# Browser call server

`conversation-call-server` lets a person talk to a web product's own agent from a browser. It joins
the conversation runtime to three HTTP services you already have: speech recognition that takes a
clip, an agent that answers with server-sent events, and speech synthesis that returns WAV. The
reasons behind the shape are in
[the design](design/browser-call-server.md).

It has been tested with scripted services and a synthetic microphone. On 2026-12-25 one person also made a
call in Chrome, on a real deployment with local models, and reported that it worked. Other browsers,
headsets, echo and interruption still need the checks in section 12 of
[the human checklist](HUMAN-CHECKLIST.md).

## Run it

```bash
cargo build --release -p conversation-call-server
target/release/conversation-call-server --config /absolute/path/call-server.toml
```

Start from [`configs/call-server.example.toml`](../configs/call-server.example.toml). `GET /healthz`
answers `{"status":"ok"}`. On SIGTERM or Ctrl-C every call is ended and its agent run aborted before
the process exits.

Put it behind the product's HTTPS, on a path that allows WebSocket upgrades. Browsers give a page the
microphone only over HTTPS. The proxy must also limit connections for each address and drop requests
that arrive too slowly; the server itself only bounds how many callers without a ticket it keeps.

## 1. Your backend creates the call

After checking that the user may call, `POST /v1/calls` with `Authorization: Bearer <service key>`:

```json
{
  "subject": "opaque-user-reference",
  "agent": {
    "bearer_token": "the user's token for the agent",
    "conversation_id": "",
    "body": { "agentId": 42 },
    "headers": { "Language": "en" }
  }
}
```

| Field | Meaning |
|---|---|
| `subject` | Who is calling, 1 to 256 bytes. Only used to limit calls per person |
| `agent.bearer_token` | Sent to the agent as `Authorization: Bearer ...`. Kept in memory until the call ends |
| `agent.conversation_id` | Continue this conversation, or empty to start one |
| `agent.body` | Extra fields for every agent request. `query` and `conversationId` are refused |
| `agent.headers` | Extra headers, only those named in `agent.allowed_headers` |

`201` returns `{"call_id", "ticket", "expires_in_ms"}`. Pass only `ticket` to the page. It works once,
within 60 seconds. Refusals are `{"error": "<code>"}`: `401 unauthorized`,
`429 too_many_waiting_calls`, or `400` with `invalid_request`, `invalid_subject`,
`invalid_bearer_token`, `invalid_conversation_id`, `reserved_body_field`, `header_not_allowed` or
`invalid_header`.

## 2. The page joins

```ts
import { CallClient } from "conversation-runtime/call";

const call = new CallClient({
  url: "wss://product.example/voice/v1/call",
  ticket,
  onState: (state) => {},              // listening | hearing | thinking | speaking
  onTranscript: (text, final) => {},   // what the person said
  onAnswer: (turn, delta) => {},       // answer text as it is produced
  onAnswerEnd: (turn, outcome) => {},  // completed | interrupted | failed
  onAgentEvent: (event) => {},         // for example a confirmation request
  onProblem: (code) => {},             // the call goes on
  onEnded: (reason) => {},             // last, once; not called if start() fails
});
await call.start(); // from a click: browsers require it for sound
call.setMuted(true);
call.end();
```

`start` asks for the microphone, opens the socket and resolves when the server is ready. If it cannot,
it rejects with a `CallError` and lets go of the microphone. Reasons are the `ended` reasons below, or
`microphone` when it was refused or taken away. The client turns on the browser's echo cancellation; without it the agent would hear and interrupt itself.

## The socket

Use this section to write another client. The page's `Origin` must be in `server.allowed_origins`.
Text messages are JSON, and the browser's may be at most 16 KiB. A message that breaks these rules
ends the call.

From the browser:

| Message | When |
|---|---|
| `{"type":"start","version":1,"ticket":"..."}` | First, within 5 seconds |
| `{"type":"played","sequence":n}` | Everything up to audio message `n` has been played |
| `{"type":"flushed","generation":n}` | Answer to `flush`, after the queue is emptied |
| `{"type":"mute","muted":true}` | What was said so far is answered; sound is ignored until unmuted |
| `{"type":"end"}` | Hang up |

From the server:

| Message | Meaning |
|---|---|
| `{"type":"ready","call_id","capture_rate"}` | Start sending sound |
| `{"type":"state","state"}` | `listening`, `hearing`, `thinking`, `speaking` |
| `{"type":"transcript","text","final"}` | A draft, replaced by the next one, until `final` |
| `{"type":"answer","turn","delta"}` | Answer text |
| `{"type":"answer_end","turn","outcome"}` | `completed`, `interrupted` or `failed`; once per turn |
| `{"type":"flush","generation"}` | Stop all sound now. It can arrive more than once |
| `{"type":"agent_event","event"}` | An agent event named in `agent.forward_events` |
| `{"type":"problem","code"}` | `recognition`, `agent`, `speech`, `playback` or `internal` |
| `{"type":"ended","reason"}` | Last. `hangup`, `ticket`, `version`, `busy`, `protocol`, `network`, `idle`, `time_limit`, `server_stopping` or `failed` |

Binary messages are 16-bit little-endian mono PCM. The browser sends plain samples at
`capture_rate`, at real speed, ideally 20 ms each. The server puts a 16-byte header first, four
big-endian 32-bit numbers: `sequence`, `generation`, `sample_rate`, zero.

Report `played` as sound is heard and not as it arrives. The server holds back once about 8 seconds
are waiting. When the browser plays nothing for 12 seconds, it reports `problem: playback` and forgets
that sound.

## What the agent must do

Answer the `POST` with `text/event-stream`, one JSON object in each `data:`.

| `event` | Effect |
|---|---|
| `conversation_bound` with `conversation_id` | Used for the later turns of the call and for the abort. Send it first: a run without it cannot be aborted |
| `message` or `agent_message` with `answer` | Text to show and say |
| `message_end` or `workflow_finished` | The answer is complete |
| `error` or `aborted` | The turn failed. Its message is not passed on |

Other events are ignored unless forwarded. A forwarded event over 64 KiB fails the turn. A comment line now and then keeps a slow tool run from
being taken for a stall (`agent.stall_seconds`).

A confirmation is never given by voice: the page shows the product's own card. A misheard "yes" must
not approve a change.

## What is kept

Nothing. Sound, words and tokens live in memory for the length of the call. The log has one line when
a call starts and one when it ends, with the call id, the reason, the number of turns and the length.

## Capacity

Each person speaking costs about one recognition request a second plus one at the end of each
sentence, and one synthesis request for each sentence of the answer. A recognition or synthesis
server that handles one request at a time is the limit, so measure before raising
`limits.max_calls`.
