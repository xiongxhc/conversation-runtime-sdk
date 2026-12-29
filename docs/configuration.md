# Configuration notes

## Local or API toggle

A schema version 3 gateway file may hold a local and an API setup for each part
and switch between them with one line. Each of `[language]`, `[voice.asr]`,
`[voice.speech]` and `[voice.diarization]` becomes a `.local` and an `.api`
block, written exactly as the plain section would be, and `mode = "local"` or
`mode = "api"` selects one. `mode_overrides = { speech = "local" }` moves single
parts to the other side. See
[`configs/gateway.toggle.example.toml`](../configs/gateway.toggle.example.toml).

- `profile` and `privacy_mode` are derived: every part local gives `offline` /
  `local-only`, any part on API gives `online` / `cloud`. Explicit values are
  allowed only when they agree.
- `[media]` serves API ASR. Local ASR hears the voice sidecar's microphone, so
  an all-local file drops `[media]`, and an online file with local ASR must
  not configure it.
- Both blocks of a part are checked for unknown, missing, or mistyped keys;
  environment variables and paths are checked only for the selected one.
- Only provider hosts referenced by a selected block are started.
- A file without `mode` is read exactly as before.

## Meeting online profile

Omitting `profile` selects `offline`; a meeting application explicitly requests the
pinned `online` profile per session. Online status uses the existing `cloud`
privacy mode and `remote` component locations. Configuration stores only
environment-variable names for credentials, never values in TOML, status,
events, commands, or diagnostics.

TypeScript is control-plane only: media goes bridge-to-Rust and Rust-to-adapter,
with no plaintext meeting audio on disk. Loopback plaintext is only for local
tests; non-loopback media needs TLS and the session credential. An external-gated
segment starts no language or TTS work until the caller authorizes that segment.
Recording is opt-in and encrypted before provider work with a runtime-host key.
`reconcileRecording` and `processText` are profile-neutral post-meeting batch
contracts; local SpeechBrain and online diarization stay explicit choices.

The monotonic timing events cover first audio, final transcript, authorization,
first text/synthesis/validated PCM, and output flush acknowledgement. First
playable PCM and flush acknowledgement are internal handoffs, not audible claims.
Real provider, latency, device, non-loopback TLS and deployment evidence
remain human-gated in [docs/HUMAN-CHECKLIST.md](HUMAN-CHECKLIST.md). The
2,000 ms transcript, 2,500 ms first-audible, 300 ms audible-stop, one-hour
capture, provider-shape, and deployment claims are not verified locally.

## Scripted provider entry (tests only)

`conversation-runtime-gateway-scripted` is the scripted E2E executable, not the
production CLI. It exists so an online meeting can be driven end to end without a
network: it composes the same public `GatewaySession`, framed stdio control,
media server and provider adapters as `conversation-runtime-gateway`, admits the
pinned `online` profile unchanged, and keeps capture, recognition, alignment,
reconciliation and finalization on the real engine paths. Only the provider
transports move, to loopback plaintext peers.

It is compiled only with the `scripted-providers` feature, which no deployed
gateway is built with, and it reads a configuration the production loader
refuses: the ordinary online deployment file plus a `[scripted_providers]` table
naming `http://127.0.0.1:…` and `ws://127.0.0.1:…` peers. The deployment half is
still validated by the production rules, so it must still name remote HTTPS and
WSS providers on non-loopback hosts, and there is no flag that turns the
production binary into this mode. `conversation-runtime-scripted-peers` serves
the four peers it needs — transcription over WebSocket, language, speech and
diarization over HTTP — and appends a redacted line per request to its log.

```bash
cargo test -p conversation-runtime-gateway --features scripted-providers \
  --test scripted_provider_entry
```

To drive it by hand, start the peers, take the JSON endpoint line they print,
write it into `[scripted_providers]`, and run:

```bash
cargo run -p conversation-runtime-gateway --features scripted-providers \
  --bin conversation-runtime-scripted-peers -- --log /tmp/scripted-peers.jsonl
cargo run -p conversation-runtime-gateway --features scripted-providers \
  --bin conversation-runtime-gateway-scripted -- \
  --config /absolute/path/scripted-online.toml --client-protocol-version 4
```

Record that executable by name in scripted E2E evidence. A run of it is not a
run of the production CLI.

## Persona, response and quality settings

Schema-v1 session configuration accepts optional `[persona]`, `[response]`,
and `[quality_metrics]` sections with explicit defaults:

```toml
[persona]
warmth = 0.8
humor = 0.6
teasing = 0.4
initiative = 0.35
directness = 0.8
intimacy = 0.3
verbosity = 0.2
follow_up_frequency = 0.25

[response]
mode = "direct-answer"
maximum_spoken_seconds = 20
pace = "natural"
allow_silence = true
ask_follow_up_by_default = false

[quality_metrics]
enabled = true
record_content = false
```

Modes are `direct-answer`, `companionship`, `brainstorming`, and `reflective`.
Pace values are `measured`, `natural`, and `brisk`. Persona values are finite
`0.0..=1.0` inputs. `record_content = true` is rejected because quality metrics
are content-free by contract. Temporary corrections never overwrite the saved
persona, and failed exchanges never enter the bounded in-session
history. An interrupted one enters with only the part of the reply that was heard or shown.

## Conversation history and the model's window

A session keeps its last 64 exchanges, up to 32 KiB of text. At the limit the oldest quarter is
dropped at once. For the `ollama-compatible` backend, `num_ctx` in `[language]` also limits the
history, so the model server never cuts the prompt by itself:

| `num_ctx` | History kept |
|---|---|
| 8192 | about 12 KiB |
| 16384 or more | up to 32 KiB, the longest |

The history never goes below 4 KiB, so a window under about 5,500 tokens can still overflow, and
memories come on top. Use at least 8192, and never more than the model supports.

The example files use 16384. A larger window costs memory, more on some models than on others. Changing
it makes Ollama load the model again, so give every program that shares the model the same value.
The `openai-compatible` backend ignores `num_ctx` and always keeps up to 32 KiB.

## Memory

Memory is opt-in. The runtime never creates the database during startup and
never turns what people say into durable records unless extraction is explicitly
configured. The desktop app's guided setup asks, and creates the store in its own
data folder. Elsewhere, initialize and inspect a store with the probe:

```bash
MEMORY_DB="$HOME/Library/Application Support/Conversation Runtime/runtime.sqlite3"
cargo run --locked -p conversation-memory-probe -- --database "$MEMORY_DB" init
cargo run --locked -p conversation-memory-probe -- --database "$MEMORY_DB" \
  add --kind semantic --content "Prefers concise technical explanations"
cargo run --locked -p conversation-memory-probe -- --database "$MEMORY_DB" list
```

The probe also supports `inspect`, `edit`, `pin`, `unpin`, `approve`, `expire`,
`delete`, and bounded `retrieve`. Mutations require the current revision.
Identity and relationship records remain candidates until approved. Retrieval
defaults to four records and `4096` content bytes with hard ceilings of eight
records and `8192` bytes. Records that share a word with what was said come first;
general facts about the person fill what is left. Retrieved memory is passed to the
language model as a separate, labeled untrusted message. Hard deletion removes the record and
its provenance rows but is not secure erasure of filesystem or backup remnants.

To use the store from a gateway or voice session, uncomment the memory block in
the private configuration and set an absolute path to the initialized database.
Memory and language execution must both be local; missing, relative, or remote
configurations fail before startup. The one exception is a gateway with a remote
language model and `[speaker_identity]`: the store then holds people and voices
only, no memory is retrieved, and the status reports memory as off.

`[memory.extraction]` notes lasting facts from what people say, in their own words
and language, with real dates. Notes about who someone is, and who people are to
them, wait for approval; other notes are used at once. `max_memories_per_turn`
(1 to 5) limits one exchange, and dated events expire after
`episodic_retention_days`. One person can have 1,024 memories; after that nothing new is
noted, and the gateway's log says so, until some are deleted.

With `[speaker_identity]`, only a turn whose voice is sure reads or adds memories.
On a machine that is mostly the owner's this leaves many of the owner's own turns
unnoted. `owner_note_score` lets what is said in a turn that is probably the owner's be
noted for them. It waits for approval, unless a sure turn says it again, and the turn
still reads no memories. Such a turn is not asked who is speaking. Once someone in a voice
session answers that they are not the owner, or gives another name, only a sure voice is
noted for the owner until the session ends. The score must lie from `possible_score` to
`confident_score`. Choose it from your own recordings with the speaker probe: the share of
the owner's turns at or above it, against how often other voices, enrolled or not, reach it
with the owner as their best match.
