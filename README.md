# Conversation Runtime SDK

Add natural voice conversations to an application. People can speak, hear an answer and interrupt it at any
time, and the speech and language models behind it can be replaced.

> Models are replaceable components. The runtime is the product.

It is local-first: every part can run on hardware you control, and nothing falls back to a remote service on
its own. It takes care of turns, interruption, playback, persona, memory and privacy, so your application
does not have to.

## What you can build

| You want | Use | Runs on |
|---|---|---|
| Voice calls with your web product's own assistant | [Call server](docs/browser-call-server.md) and the browser client | Linux or macOS server, any page over HTTPS |
| A private voice companion on a Mac | [Desktop app](apps/desktop/README.md) with the gateway and the voice sidecar | macOS on Apple Silicon |
| Text or voice in your own Node or desktop program | [`conversation-runtime`](packages/typescript/README.md) with the gateway | Where the gateway runs; local voice needs macOS |
| Transcripts and recordings of online meetings | The gateway's [online profile](docs/configuration.md#meeting-online-profile) | Bring your own meeting audio |

The models are not included. You point the runtime at speech and language services you already have.

## Status

The current version is 0.3.0. Until 1.0.0 a minor version may change an interface;
[CHANGELOG.md](CHANGELOG.md) says which ones are kept.

- **In use:** the macOS desktop app with local speech and language models.
- **First calls made by a person:** browser calls, tried in Chrome and reported to work. Other browsers, headsets
  and echo still need the checks in the human checklist.
- **Built and tested automatically, not yet judged by a person:** the online meeting profile.
- **On npm:** the client, [`conversation-runtime`](https://www.npmjs.com/package/conversation-runtime). Everything
  else is built from this repository.
- **Not done:** a signed desktop installer.

[ROADMAP.md](ROADMAP.md) has the full status, and [the human checklist](docs/HUMAN-CHECKLIST.md) lists what a
person still has to confirm. Measurements are in [docs/evaluations](docs/evaluations/).

## What is inside

- **Conversation control:** one active turn at a time, one clear ending for each turn, and interruption that
  stops the answer, the speech and the sound together.
- **Replaceable adapters:** Ollama-compatible and OpenAI-compatible services, macOS system speech, and test
  doubles that need no models.
- **Voice on the Mac:** a Swift sidecar for the microphone, echo cancellation, local recognition and playback.
- **Voice in the browser:** a call server for Linux or macOS and a small browser client.
- **Persona and response controls:** tone, length, conversation modes and temporary corrections.
- **Local memory:** off by default, stored in SQLite, and open to review, editing and deletion.
- **Speaker identity:** optional recognition of enrolled people. See [the people command](docs/people-command.md).
- **Encrypted recording:** opt-in, with recovery after a crash.

## Architecture

**Browser calls.** The assistant stays yours: its prompt, tools, permissions and history.

```mermaid
flowchart LR
    Page["Your web page"] <-->|"voice over WebSocket"| Call["Call server"]
    Backend["Your backend"] -->|"creates the call"| Call
    Call --> STT["Speech to text"]
    Call --> Agent["Your agent"]
    Call --> TTS["Text to speech"]
```

**Desktop and embedded use.**

```mermaid
flowchart LR
    App["Tauri reference app"] <-->|"browser-safe API"| SDK["conversation-runtime SDK"]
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

See [docs/architecture.md](docs/architecture.md) for the full diagrams, ownership rules and cancellation
behavior.

## Quick Start

### Browser call

Follow [the browser call example](examples/browser-call/README.md). It needs a speech recognition server, a
speech synthesis server and a chat server. To connect a real product, read
[the call server guide](docs/browser-call-server.md).

### Build the gateway

Node chat and the desktop app both use it.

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
[the native acceptance checklist](docs/evaluations/desktop-voice-native-check.md).

## Going further

| Topic | Where |
|---|---|
| All documents | [docs/README.md](docs/README.md) |
| Local or API services, meetings, persona and memory settings | [docs/configuration.md](docs/configuration.md) |
| Tools that test one part at a time | [docs/probes.md](docs/probes.md) |
| Naming and enrolling people | [docs/people-command.md](docs/people-command.md) |
| Online transcription | [docs/online-transcription.md](docs/online-transcription.md) |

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
docs/                  Guides, contracts, evaluations, and design decisions
examples/browser-call/ Page and stand-in product for trying browser calls
examples/node-chat/    Minimal persistent TypeScript chat client
models/                Registry schema and local model instructions
packages/typescript/   Public conversation-runtime TypeScript SDK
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

Decisions that still apply are in [docs/design](docs/design/).

## License

[Apache License 2.0](LICENSE). Two parts include third-party work under its own terms, listed in
[NOTICE](NOTICE). The desktop app's React Bits scenes are not under the Apache License: they may be used in
an application but not sold or redistributed on their own.
