# Conversation Runtime SDK

> **Tier: standalone public product.** Independent of every other repository;
> no deployment or data coupling.

> Models are replaceable components. The runtime is the product.

Conversation Runtime SDK is a local-first foundation for natural, interruptible
voice conversations. It owns turn lifecycle, pacing, cancellation, persona,
memory, and user boundaries while keeping ASR, language, and speech models
replaceable.

The SDK is cross-platform by design. The first validated product target is
macOS on Apple Silicon, where the project proves a low-latency local voice loop
before taking on additional operating-system integrations.

## Status

R0 through R5 are complete. R3 (real-time voice loop and barge-in) was closed
by product-owner acceptance on 2026-08-23. R6 (desktop reference app and SDK
boundary) is in progress: the local gateway, public TypeScript SDK, Node
example, and macOS desktop app with shared typed/spoken conversation, Voice
Focus, persona controls, memory review, guided setup, and session continuation are
built and covered by deterministic gates. Packaging and signing, and
product-owner visual acceptance, remain open. The online meeting profile and the
browser call server are implemented and wait for their human checks.

What the repository contains today:

- **Rust runtime** with typed commands and events, single-active-turn
  orchestration, exactly one terminal event per turn, and cancellation that
  reaches generation, synthesis, queued audio, and playback.
- **Replaceable adapters**: a streaming Ollama-compatible language adapter, a
  macOS system-speech adapter, an OpenAI-compatible local HTTP speech adapter
  with buffered and streaming modes, and deterministic mocks that need no
  downloaded models.
- **Real-time voice loop**: a managed Swift macOS sidecar for capture, echo
  cancellation, local recognition, and generation-tagged playback, driven by a
  schema-v1 local-only session policy.
- **Conversation quality controls**: visible persona dimensions, four
  conversation modes, response limits, temporary corrections, and content-free
  quality decisions.
- **Controlled local memory**: an explicitly initialized SQLite store with
  revision-checked mutation, approval-gated identity and relationship records,
  bounded retrieval, optional extraction of memory candidates from completed
  exchanges, and content-free traces.
- **Gateway reference host**: a persistent Rust host speaking bounded framed
  JSON over child-process stdin and stdout. Its configured media endpoint is
  loopback-only in deterministic tests and requires TLS plus a session
  credential when non-loopback; provider and sidecar ownership stay explicit.
- **Online meeting profile**: a TLS media bridge, ordered online transcription,
  encrypted recording with recovery, reconciliation with anonymous speakers,
  and optional naming of enrolled people.
- **Browser call server**: voice calls between a web page and a product's own
  agent. See [docs/browser-call-server.md](docs/browser-call-server.md).
- **Public TypeScript SDK** (`@conversation/runtime`) with a Node stdio
  transport, a browser-safe entry, and a browser call client, speaking public
  protocol v3 by default and v4 on request.
- **Reference clients**: a minimal Node chat example, a browser call example,
  and a macOS Tauri desktop app.

The complete Rust workspace, strict Clippy and formatting gates, the acceptance
harness suite, the Swift sidecar tests, and the TypeScript workspaces pass.
[ROADMAP.md](ROADMAP.md) is the authoritative per-release status. Evidence
lives in the evaluations under [docs/](docs/):
[R3](docs/r3-real-time-voice-evaluation.md),
[R4](docs/r4-conversation-quality-evaluation.md),
[R5](docs/r5-controlled-memory-evaluation.md),
[R6 gateway](docs/r6-local-gateway-evaluation.md), and
[R6 desktop](docs/r6-desktop-app-evaluation.md).

## Architecture

```mermaid
flowchart LR
    App["Tauri reference app"] <-->|"browser-safe API"| SDK["@conversation/runtime SDK"]
    SDK <-->|"bounded protocol v3 frames"| Gateway["Gateway reference host"]
    Gateway --> Context["Shared ConversationContext"]
    Context --> LLM["Replaceable local LLM"]
    Context --> Voice["Voice session runtime"]
    Voice <-->|"acknowledged local controls and PCM"| Sidecar["Managed macOS voice sidecar"]
    Sidecar --> Devices["System-default microphone and speaker"]
    Context -.-> Memory["Optional local memory provider"]
```

The SDK owns transport-neutral commands, events, validation, and lifecycle
handles. The runtime owns turn identifiers, arbitration, completed context,
persona and quality decisions, optional memory, and cancellation across typed
and spoken turns. The gateway is the reference host: it loads private
configuration, composes adapters, and owns child-process cleanup. The desktop
is a reference application: it owns presentation, explicit microphone intent,
Focus preferences, and its own transcript history. Entering Voice Focus never
starts capture; only `Start voice` does. No layer silently falls back to a
remote provider. A meeting session that explicitly selects `online` stays online
if a provider fails; it stops response work and, where configured, keeps local
encrypted capture rather than silently selecting an offline substitute.

Rust finalizes a spoken turn after roughly `600 ms` of silence and cancels
generation, synthesis, queued audio, and playback after roughly `200 ms` of
sustained user speech. Partial transcripts stay display-only. `LocalOnly`
rejects remote or undeclared adapters before microphone access.

See [docs/architecture.md](docs/architecture.md) for the canonical diagrams,
ownership rules, invariants, and cancellation semantics.

## Quick Start

Install Rust with [rustup](https://www.rust-lang.org/tools/install) (the
workspace pins its toolchain in `rust-toolchain.toml`) and Node 22.12 or later,
then build:

```bash
npm ci
cargo build --locked -p conversation-runtime-gateway
npm run build --workspaces
```

Copy the example gateway configuration to a private absolute path outside
version control and point its loopback endpoint and model placeholder at a
local service already running on this machine:

```bash
PRIVATE_GATEWAY_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/conversation-runtime/gateway.toml"
mkdir -p "$(dirname "$PRIVATE_GATEWAY_CONFIG")"
cp configs/gateway.example.toml "$PRIVATE_GATEWAY_CONFIG"
${EDITOR:-vi} "$PRIVATE_GATEWAY_CONFIG"
```

Public examples contain generic provider, model, and voice identifiers. Choose
exact local values only in the private copy.

### Node chat

```bash
npm run chat --workspace conversation-node-chat -- \
  --gateway "$PWD/target/debug/conversation-runtime-gateway" \
  --config "$PRIVATE_GATEWAY_CONFIG"
```

The client prints the local-only privacy status, keeps one gateway process
alive across turns, and streams `text_delta` content. During an active turn
the first `SIGINT` requests interruption. A second `SIGINT`, an idle `SIGINT`,
or end-of-input closes the client and gateway. Piped input is answered line by
line before the client closes.

### Desktop app

For text-only use, leave the `[voice.*]` blocks commented. For local voice,
build the sidecar and set the voice subtree in the private configuration:

```bash
swift build -c release --package-path platform/macos/voice-sidecar
printf '%s/conversation-voice-sidecar\n' "$(swift build -c release \
  --package-path platform/macos/voice-sidecar --show-bin-path)"
```

Then launch the development app and enter the absolute gateway and
configuration paths in its setup screen:

```bash
npm run desktop:dev
printf 'Gateway: %s\nConfig: %s\n' \
  "$PWD/target/debug/conversation-runtime-gateway" \
  "$PRIVATE_GATEWAY_CONFIG"
```

Voice behavior, session history and continuation, memory review, persona
settings, and protocol compatibility are documented in
[the desktop README](apps/desktop/README.md). Hardware-dependent checks are in
[the native acceptance checklist](docs/r6-desktop-voice-session-native-check.md).

## Configuration Notes

### Local or API toggle

A schema version 3 gateway file may hold a local and an API setup for each part
and switch between them with one line. Each of `[language]`, `[voice.asr]`,
`[voice.speech]` and `[voice.diarization]` becomes a `.local` and an `.api`
block, written exactly as the plain section would be, and `mode = "local"` or
`mode = "api"` selects one. `mode_overrides = { speech = "local" }` moves single
parts to the other side. See
[`configs/gateway.toggle.example.toml`](configs/gateway.toggle.example.toml).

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

### Meeting online profile

Omitting `profile` selects `offline`; Meeting Agent explicitly requests the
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
Real provider, latency, device/Feishu, non-loopback TLS, and agent-box evidence
remain human-gated in [docs/HUMAN-CHECKLIST.md](docs/HUMAN-CHECKLIST.md). The
2,000 ms transcript, 2,500 ms first-audible, 300 ms audible-stop, one-hour
capture, provider-shape, and deployment claims are not verified locally.

### Scripted provider entry (tests only)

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

Memory is opt-in. The runtime never creates the database during startup and
never turns transcripts into durable records unless extraction is explicitly
configured. Initialize and inspect a store with the probe:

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
records and `8192` bytes, and retrieved memory is passed to the language model
as a separate, labeled untrusted message. Hard deletion removes the record and
its provenance rows but is not secure erasure of filesystem or backup remnants.

To use the store from a gateway or voice session, uncomment the memory block in
the private configuration and set an absolute path to the initialized database.
Memory and language execution must both be local; missing, relative, or remote
configurations fail before startup. The one exception is a gateway with a remote
language model and `[speaker_identity]`: the store then holds people and voices
only, no memory is retrieved, and the status reports memory as off.

## Probes and Evaluation Tools

Each probe exercises one boundary in isolation. None selects a deployment
model, voice, or backend.

**Local inference** (requires a running Ollama-compatible service):

```bash
cargo run --locked -p conversation-ollama-probe -- \
  "<installed-model-id>" "Answer briefly: hello"
```

The probe fixes `think: false`, temperature `0`, seed `42`, a 128-token cap,
and an 8K context. Results and limits are in
[docs/model-benchmarks.md](docs/model-benchmarks.md).

**Local speech** (macOS system voices or an OpenAI-compatible local HTTP host):

```bash
cargo run --locked -p conversation-tts-probe -- --list-voices
cargo run --locked -p conversation-tts-probe -- --voice "Tingting" --rate 180 \
  "你好，这是本地中文语音。"
cargo run --locked -p conversation-tts-probe -- \
  --config "$PWD/configs/speech.example.toml" --profile mandarin \
  "你好，这是命名语音配置。"
```

Precedence is `CLI > environment > selected profile > macOS system defaults`.
Options and the MLX-Audio evaluation profiles are documented in
[tests/tts/README.md](tests/tts/README.md) and
[docs/neural-tts-evaluation.md](docs/neural-tts-evaluation.md).

**Integrated text-to-audio** (one typed turn through language, speech, and
audio output):

```bash
PRIVATE_VOICE_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/conversation-runtime/voice.toml"
mkdir -p "$(dirname "$PRIVATE_VOICE_CONFIG")"
cp configs/voice.example.toml "$PRIVATE_VOICE_CONFIG"
cargo run --locked -p conversation-voice-probe -- --config "$PRIVATE_VOICE_CONFIG" \
  "Answer in two short sentences: 你好，请简短介绍你自己。"
```

See [docs/runtime-text-to-audio-evaluation.md](docs/runtime-text-to-audio-evaluation.md).

**Real-time voice CLI and acceptance harness**:

```bash
cargo build --locked --release -p conversation-voice-probe --bin conversation-voice-loop
install -m 755 "$(tests/voice/build-macos-sidecar.sh)" target/release/conversation-voice-sidecar

PRIVATE_SESSION_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/conversation-runtime/voice-session.toml"
mkdir -p "$(dirname "$PRIVATE_SESSION_CONFIG")"
cp configs/voice-session.example.toml "$PRIVATE_SESSION_CONFIG"

target/release/conversation-voice-loop --config "$PRIVATE_SESSION_CONFIG" --once
```

The CLI resolves the sidecar beside its own executable, never through ambient
`PATH`. Streaming speech is explicit (`[speech] mode = "streaming"`) and never
falls back to buffered synthesis. The ten-minute harness in
`tests/voice/acceptance-macos.sh` records content-free JSONL metrics to a
private directory and requires observed completed turns and interruptions, not
just process uptime. First audible sound and audible interruption stop need the
external procedure in [tests/voice/acoustic/README.md](tests/voice/acoustic/README.md).

**Latency harness** (deterministic mocks, verifies flow rather than a latency
target):

```bash
cargo run -p conversation-latency-harness -- "hello runtime"
```

## Project Layout

```text
apps/desktop/          macOS Tauri desktop reference app
apps/call-server/      Browser voice call server
apps/runtime-gateway/  Persistent framed-stdio gateway
configs/               Safe, portable configuration examples
crates/protocol/       Public commands, events, identifiers, and errors
crates/model-adapters/ Replaceable model contracts and test doubles
crates/memory/         Backend-neutral memory contracts and SQLite reference store
crates/runtime/        Turn orchestration and interruption behavior
crates/speaker-embedding/
                       Local voice embedding engine for speaker identity
docs/                  Architecture, evaluations, and design history
examples/browser-call/ Page and stand-in product for trying browser calls
examples/node-chat/    Minimal persistent TypeScript chat client
models/                Registry schema and local model instructions
packages/typescript/   Public @conversation/runtime TypeScript SDK
platform/macos/        Managed macOS voice sidecar package
platform/diarization-sidecar/
                       Local post-meeting speaker diarization sidecar (Python)
tests/latency/         Runnable mock latency probe and metric definitions
tests/memory/          Explicit local memory control probe
tests/ollama/          Runnable local Ollama text probe
tests/speaker/         Speaker identity measurement probe
tests/tts/             Runnable macOS system-speech and playback probe
tests/voice/           Typed and real-time voice CLIs, sidecar fixtures, and acceptance harnesses
```

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test -p conversation-runtime-gateway --features scripted-providers --test scripted_provider_entry --locked
npm ci
npm run build --workspaces
npm test --workspaces
xcrun swift test --package-path platform/macos/voice-sidecar
```

Run them in this order: the npm tests use the gateway that the cargo tests build.
[CHANGELOG.md](CHANGELOG.md) states what each version promises to keep.

The Node example suite compiles the real Rust gateway and binds a temporary
loopback-only deterministic provider to verify framed-pipe completion and
cancellation. It does not measure latency or model quality.

## Design Constraints

- One active turn per runtime instance; turn identifiers increase strictly.
- One terminal event per turn: completed, cancelled, or failed.
- Interruption cancels downstream work; it is not a playback mute.
- The protocol does not depend on adapters or runtime internals.
- Relationship behavior emerges from context and conversation state rather
  than fixed scripts. There is no affection switch, unlock level, or counter.
- Model files, private paths, credentials, and local benchmark artifacts stay
  outside version control.
- Public SDK content remains backend-neutral. Exact deployment-model choices
  and application-specific routing policy stay in configuration outside this
  repository.

Design history lives under [docs/superpowers/specs](docs/superpowers/specs/)
and [docs/superpowers/plans](docs/superpowers/plans/), starting from
[the initial design](docs/superpowers/specs/2026-07-24-conversation-runtime-sdk-design.md).
