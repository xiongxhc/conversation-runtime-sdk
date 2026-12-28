# Browser Call Server Design

Date: 2026-12-23
Status: approved under CX's instruction to decide and proceed; version 1 is built from this document.

## Problem

A web product has an assistant that people type to. They want to talk to it: speak, hear the answer,
and cut in when it runs long. The SDK has the hard part (turn-taking, interruption, stale-audio
safety), but a browser cannot reach it. Media is a private binary protocol over TCP and control is
the standard input of a child process.

## Outcome

A person clicks Call in a web page, speaks, hears the assistant answer, interrupts it by speaking,
and hangs up. The assistant is the product's own: its prompt, tools, permissions and history. The
product's backend decides who may call.

Success for version 1:

1. A browser completes a call of several turns through the call server, with real speech recognition,
   a real agent stream and real speech synthesis behind HTTP.
2. Speaking during an answer stops the sound in the browser, stops synthesis, and stops the agent run.
3. No audio or text of an interrupted answer is heard or shown after the interruption.
4. Two calls at once never share audio, text, history or credentials.
5. A call that ends for any reason releases everything it held, including a running agent turn.

## Non-goals for version 1

- Phone apps, telephone numbers, group calls, video.
- Resuming a dropped call. The browser starts a new call with the same conversation id; history lives
  in the product, so nothing said is lost.
- Recording. No audio is stored anywhere.
- Speaker identity and SDK memory. The product owns the user's identity and the agent's memory.
- Replacing the gateway. The gateway stays the local, single-user host.

## Approaches

| | A. Call server using the runtime in-process | B. Call server that starts one gateway per call | C. WebSocket listener inside the gateway |
|---|---|---|---|
| Shape | New binary; each call builds its own `ConversationContext` and `VoiceSessionRuntime` | New binary; each call spawns a process, a config file and a private media port | Existing binary gains a network control plane |
| Isolation | Separate objects per call; a panic ends one call's tasks | Strongest | None; one conversation per process |
| Cost | One small crate | Process, config and port management; an extra audio hop | Rewrites the single-user assumption in the largest file |
| Agent | Any `GenerationLanguageModel` | Needs a new gateway backend and per-call credentials in config | Same as B |

**Chosen: A.** The runtime already accepts its audio through one trait (`VoiceIoFactory`), its agent
through one trait (`GenerationLanguageModel`) and its voice through one trait
(`StreamingSpeechSynthesizer`). Every conversation is its own object, so nothing in the runtime has to
change. B pays for process isolation with a port, a configuration file and a credential on disk per
caller. C breaks the rule that the gateway opens no control listener.

WebRTC was considered for the browser leg. It gives better behaviour on lossy mobile networks and
costs a media stack, ICE and a TURN server. WebSocket over HTTPS passes the proxies a web product
already has. Version 1 targets a wired or Wi-Fi office browser; WebRTC is the likely choice if mobile
data becomes a target.

## Parts

```text
 browser                     product backend                 call server                 services
 ───────                     ───────────────                 ───────────                 ────────
 Call button ──────────────► checks session + permission
                             POST /v1/calls ───────────────► one-use ticket
             ◄── ticket ────  (service key, agent URL
                               and user's bearer token)
 GET /v1/call (WebSocket) ─────────────────────────────────► redeem ticket, build one call
 microphone PCM ───────────────────────────────────────────► detect speech ─────────────► speech to text
                                                              turn-taking, interruption ─► product agent (SSE)
 speaker PCM  ◄─────────────────────────────────────────────  sentence by sentence ◄───── text to speech
```

| Part | Where | Job |
|---|---|---|
| Call server | `apps/call-server` | Tickets, WebSocket, limits, one runtime per call |
| Clip recogniser | `crates/model-adapters/src/clip_speech_recognition.rs` | Live recognition on an upload-a-clip server |
| Adaptive speech level | `crates/model-adapters/src/speech_level.rs` | The sidecar's microphone-floor rule, in Rust |
| Agent stream adapter | `apps/call-server/src/agent.rs` | The product's agent as a `GenerationLanguageModel` |
| Browser client | `packages/typescript/src/call.ts`, `@conversation/runtime/call` | Microphone, playback, protocol |

## Creating a call

`POST /v1/calls` on the call server, from the product backend only, with
`Authorization: Bearer <service key>`:

```json
{
  "subject": "opaque-user-reference",
  "agent": {
    "bearer_token": "the user's own token for the agent endpoint",
    "conversation_id": "",
    "body": { "agentId": 42 },
    "headers": { "Language": "en" }
  }
}
```

Reply `201`: `{"call_id": "...", "ticket": "...", "expires_in_ms": 60000}`.

- The ticket is 32 random bytes in hex, works once, and expires after 60 seconds. The server keeps only
  its SHA-256.
- The agent URL is in the call server's configuration and is never taken from the request, so a stolen
  service key cannot point the server at another host.
- `body` fields are added to each agent request. The reserved fields (`query`, `conversationId`) are
  refused. `headers` accepts only names listed in the configuration.
- The user's token never reaches the browser through this path, is held only in memory, and dies with
  the call. A call cannot outlive `max_call_seconds`; set it below the token's lifetime.

## The browser socket

`GET /v1/call` upgraded to WebSocket. The first text message must arrive within 5 seconds:
`{"type":"start","version":1,"ticket":"..."}`. The ticket travels in a message and not in the URL,
because URLs are written to proxy logs. `Origin` must match the configured list.

Text messages are JSON, at most 16 KiB. From the server:

| Type | Fields | Meaning |
|---|---|---|
| `ready` | `call_id`, `capture_rate` | Start sending audio at this rate |
| `state` | `state`: `listening`, `hearing`, `thinking`, `speaking` | What to show |
| `transcript` | `text`, `final` | What the person said; a draft until `final` |
| `answer` | `turn`, `delta` | Answer text as it is produced |
| `answer_end` | `turn`, `outcome`: `completed`, `interrupted`, `failed` | Exactly one for each answered turn |
| `flush` | `generation` | Drop all queued sound now, then reply `flushed` |
| `agent_event` | `event` | An agent frame the page may act on, such as a confirmation request |
| `problem` | `code` | A turn failed; the call goes on |
| `ended` | `reason` | Always the last message |

From the browser: `start`, `played` (`sequence`), `flushed` (`generation`), `mute` (`muted`), `end`.

Binary messages are audio. Browser to server: 16-bit little-endian mono PCM at `capture_rate`, 20 ms
per message. Server to browser: a 16-byte header (`sequence` u32, `generation` u32, `sample_rate` u32,
`reserved` u32, big-endian), then 16-bit little-endian mono PCM.

A message that breaks these rules ends the call with `ended: protocol`. Nothing is guessed.

## Hearing the person

The recognition service takes a whole clip and returns text. The recogniser makes that live:

1. It cuts audio into 100 ms windows and compares each with a level that follows the microphone's
   floor. This is the rule the macOS sidecar uses, with the same constants.
2. `speech_start_ms` of speech opens a segment, keeping 300 ms from before it.
3. While the segment is open it re-sends the clip so far, at most once per `partial_interval_ms` and
   never while a request is still out. Each answer replaces the draft.
4. `final_silence_ms` of silence closes the segment, and the whole clip is recognised once more. That
   answer is the turn.
5. A segment that reaches `max_segment_ms` is closed and recognised where it stands.

A failed draft is ignored. A failed final is reported as `problem: recognition` and the call goes on.
Empty text ends the segment with no turn, because the detector also opens on coughs and doors.

## The agent

The adapter sends one `POST` per turn and reads server-sent events. It understands frames of the form
`data: {"event": ..., ...}`:

| Event | Action |
|---|---|
| `conversation_bound` | Keep `conversation_id` for later turns |
| `message`, `agent_message` | `answer` is a text delta |
| `message_end`, `workflow_finished` | The answer is complete |
| `error` | The turn fails; the message text is not forwarded, only the code |
| names in `forward_events` | Passed to the browser as `agent_event` |
| anything else | Ignored |

The product keeps the history, so the adapter sends only the new words. When a person interrupts, the
adapter calls the configured abort URL with the conversation id, because an agent run can survive a
dropped connection. A stream that closes without a final frame is a failed turn.

A confirmation request is never answered by voice in version 1. The page shows the product's own
confirmation card. A misheard "yes" must not approve a write.

## Speaking and interruption

Answers go through the runtime's existing path: phrase splitting, Markdown removal, one request per
sentence, one sentence prefetched. Echo is the browser's job: the client asks for
`echoCancellation`, `noiseSuppression` and turns `autoGainControl` off, because gain control lifts the
room's floor into speech range.

When speech starts while an answer plays, the runtime cancels generation and synthesis and sends
`flush`. The client empties its queue and replies `flushed`. Sound with an older generation number is
dropped by the client even if it arrives later.

## Limits and failure

| Limit | Default |
|---|---|
| Calls at once | 4 |
| Calls at once per subject | 1; a second `start` is refused with `ended: busy` |
| Unredeemed tickets | 64 |
| Call length | 1,500 s |
| Silence before hang-up | 180 s |
| Audio ahead of real time | 2 s, then `ended: protocol` |

A closed socket, a lost network (two missed pings, 30 s) or a server stop ends the call. Ending cancels
the runtime, aborts a running agent turn, and joins every task before the slot is released.

One recognition or synthesis server that handles one request at a time is the real capacity limit.
Four calls each asking for a draft every second is about four requests a second at 0.2 to 0.5 s each,
which is already near the ceiling. Raise the call limit only after measuring.

## Security

- The listener binds loopback by default. Binding elsewhere needs `behind_tls_proxy = true`, which
  states that TLS ends in front of it.
- Service, recognition and synthesis keys are named by environment variable, never written in the file.
- Logs and errors carry call ids, codes, counts and times. Never words, audio, tokens, subjects, URLs
  or an upstream's own message.
- Configuration fails closed: unknown keys, out-of-range values and missing credentials stop startup.

## Expected delay

From the end of speech to the first sound: 0.6 s of silence, one final recognition (0.2 to 0.5 s), the
agent's first sentence (unknown, and longer when it uses tools), then the first sentence of speech.
The last two dominate. Version 1 claims
no target until a person measures it.

## Testing

Deterministic tests use local HTTP servers for recognition, agent and synthesis, and a real WebSocket
client: a whole call, interruption during an answer, two calls at once, ticket reuse and expiry, wrong
origin, a failed final, an agent stream cut short, abort on hang-up, and slot release after each kind of
ending. The browser client is tested against a fake socket and audio device, and once in a real browser
with a synthetic microphone. Hearing the result on real hardware stays on the human checklist.

## Later versions

1. Voice-friendly answers: the product marks a turn as spoken so the agent answers briefly.
2. Telephony-grade networks and phone apps, with WebRTC.
3. Realtime recognisers that stream over WebSocket; the SDK already has one.
4. Recording, on the existing encrypted path, once a retention rule exists.
