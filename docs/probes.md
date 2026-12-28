# Probes and evaluation tools

Each probe exercises one boundary in isolation. None selects a deployment
model, voice, or backend.

**Local inference** (requires a running Ollama-compatible service):

```bash
cargo run --locked -p conversation-ollama-probe -- \
  "<installed-model-id>" "Answer briefly: hello"
```

The probe fixes `think: false`, temperature `0`, seed `42`, a 128-token cap,
and an 8K context. Results and limits are in
[docs/evaluations/language-models.md](evaluations/language-models.md).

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
[tests/tts/README.md](../tests/tts/README.md) and
[docs/evaluations/neural-speech.md](evaluations/neural-speech.md).

**Integrated text-to-audio** (one typed turn through language, speech, and
audio output):

```bash
PRIVATE_VOICE_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/conversation-runtime/voice.toml"
mkdir -p "$(dirname "$PRIVATE_VOICE_CONFIG")"
cp configs/voice.example.toml "$PRIVATE_VOICE_CONFIG"
cargo run --locked -p conversation-voice-probe -- --config "$PRIVATE_VOICE_CONFIG" \
  "Answer in two short sentences: 你好，请简短介绍你自己。"
```

See [docs/evaluations/text-to-audio.md](evaluations/text-to-audio.md).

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
external procedure in [tests/voice/acoustic/README.md](../tests/voice/acoustic/README.md).

**Latency harness** (deterministic mocks, verifies flow rather than a latency
target):

```bash
cargo run -p conversation-latency-harness -- "hello runtime"
```
