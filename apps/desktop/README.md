# Desktop Reference App

A macOS app (Tauri) for talking with a companion that runs on this Mac, by
voice or by typing. It is built only on the public browser-safe SDK and the
compiled local gateway, so it also shows how to write a client.

| Screen | What it does |
| --- | --- |
| First run | Finds the models Ollama has on this Mac, asks which one to use and whether to remember things between chats, then starts. |
| Chat | Opens by itself on later runs. Past chats are in the sidebar by day, and **New chat** begins with an empty context. |
| Voice | Press the pearl. The microphone starts and the voice room opens with live captions. |
| Memory | Everything the companion knows about you, with a delete for each line and an answer for the ones it is unsure of. |
| Personality | Four ways of talking to choose from, sliders for the finer points under **Fine-tune**, and the ones you saved yourself. |
| Appearance | Three looks for the whole app, chosen by their pearl. Light or dark follows the Mac. |
| **Private**, top right | The model in use, whether voice, memory, and the microphone are on, **Show in Finder** for the saved chats, **Change setup**, and **Turn off**. |

The desktop is a reference application, not the SDK boundary. It owns what is
on screen, the setup paths, the look of the voice room, and the saved chats.
The public SDK owns protocol validation and lifecycle handles; the Rust runtime
owns turn identifiers, context, persona/quality decisions, optional memory, and
cancellation; the gateway owns private configuration and child cleanup.

## Run from a Clean Checkout

From the repository root, install the exact lockfile dependencies and build the
browser-safe SDK plus gateway:

```bash
npm ci
npm run build --workspace conversation-runtime
cargo build --locked -p conversation-runtime-gateway
```

Copy the example gateway configuration to a private absolute path, then edit
the loopback endpoint and generic model placeholder for a local service already
running on this Mac:

```bash
PRIVATE_GATEWAY_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/conversation-runtime/gateway.toml"
mkdir -p "$(dirname "$PRIVATE_GATEWAY_CONFIG")"
cp configs/gateway.example.toml "$PRIVATE_GATEWAY_CONFIG"
${EDITOR:-vi} "$PRIVATE_GATEWAY_CONFIG"
```

For text-only use, leave the optional `[voice.*]` blocks commented. For voice:

1. Build the managed macOS sidecar.
2. Set `[voice.asr].model_path` to an existing local ASR model directory.
3. Set `[voice.audio].sidecar_executable` to the printed absolute path.
4. Set the speech endpoint, model, and voice to an explicitly selected local
   service; public placeholders are not deployment defaults.
5. Uncomment the complete voice subtree together.

```bash
swift build -c release --package-path platform/macos/voice-sidecar
printf '%s/conversation-voice-sidecar\n' "$(swift build -c release \
  --package-path platform/macos/voice-sidecar --show-bin-path)"
```

Configuration loading validates voice paths and policy but does not access the
microphone, spawn the sidecar, or contact providers. The app asks for the
microphone only when you press the pearl. Local-only status is enforced and
there is no silent fallback to a remote provider.

Launch the native development app:

```bash
npm run desktop:dev
```

The first screen offers the models it finds in Ollama. To use the configuration
from above instead, open **More options** and, under **Use my own
configuration**, enter these two absolute paths:

```text
<repository>/target/debug/conversation-runtime-gateway
<value printed by: printf '%s\n' "$PRIVATE_GATEWAY_CONFIG">
```

For copyable values:

```bash
printf 'Gateway: %s\nConfig: %s\n' \
  "$PWD/target/debug/conversation-runtime-gateway" \
  "$PRIVATE_GATEWAY_CONFIG"
```

The app keeps the paths and connects by itself from then on. **Change setup** in
the **Private** menu brings this screen back.

The gateway can connect before the configured loopback language service is
running, but the service must be available before the first text or spoken turn.

## Voice Behavior

- Pressing the pearl starts the microphone and opens the voice room. Nothing
  else starts it. The room says "Starting" until the sidecar confirms that it is
  listening, and after a moment adds that macOS may ask for the microphone.
- Typed and finalized spoken turns appear in one chat and use one bounded
  runtime context. Partial ASR text is display-only and is not saved.
- Focusing the composer pauses capture before typed send. Send remains disabled
  until pause is acknowledged. Capture resumes only after that typed turn is
  terminal, the draft is empty, and the same voice session still owns the pause.
- **Back to chat** leaves voice on. A bar at the bottom of every page then shows
  its state, with **Back to voice** and **End**. **End** stops the microphone and waits for
  voice cleanup; if that fails, the reason stays in sight with another try.
- The room says "Speaking" while a reply is spoken, also when you are muted.
  Nothing reports the end of playback, so it can say so up to two seconds longer.
- Speaking during playback produces barge-in lifecycle state and cancels old
  generation, synthesis, queued audio, and active playback in the runtime.
- Recoverable voice failures leave typed chat usable and offer another try, in
  the room or in the chat, wherever you are. When the runtime itself stops, the
  chat stays on screen with **Restart** and **Change setup**.
- App close uses bounded voice and gateway cleanup rather than silently leaving
  the sidecar running.

Without a configured voice the pearl is not offered and the app is a text chat.
Captions are shown until you turn them off, and the choice is remembered. The
room is plain by default; Soft Aurora, Silk, Threads, Prism, Orb, and Still
Gradient can be its background. Reduced-motion uses static fallbacks.

## History and Memory

Chats are stored by the native app in `conversations.sqlite3` under the
operating system's private app-data directory. **Show in Finder** in the
**Private** menu opens the place. Chats are separate from runtime semantic memory, and opening a
past chat is read-only: it does not restore a provider session or change the
model's active context.

A chat can be deleted from the sidebar or from its own page, against the
revision that was shown. Its messages go with it: the app rebuilds the file from
the chats that are left, right after the delete and again at each start, so the
words are no longer in it. **Continue this chat** checks the saved source
revision, leaves that source immutable, and creates a separately persisted
branch. It copies only the latest whole completed nonblank exchanges that fit
all three limits: 16 pairs, 32,768 UTF-8 content bytes, and 16 KiB for each
individual user or assistant message. It never truncates, summarizes, compresses, or skips across an
oversized gap. The copied context is labelled separately from new live turns;
future turns use the currently connected model, current response persona, and
currently active and eligible memory policy.

The branch records source provenance, copied-context versus live-turn origin,
and revision-checked `preparing`, `confirmed`, or `unconfirmed` recovery state.
The runtime exposes only the last opaque context-seed operation ID for
reconciliation. Deleting the source later does not delete or mutate its copied
branch context.

**New chat**, **Restart**, **Change setup**, and **Turn off** store what was said
first. A chat that could not be stored is tried once more; if that fails too, the
app stays and offers to go on without saving. Deleting the current chat starts
the runtime anew, as soon as no reply and no voice runs, so that the runtime
forgets it as well.

Runtime memory is opt-in. On the first run it is the switch **Remember things
between chats**; with your own configuration, initialize a chosen SQLite
database with `conversation-memory-probe` and put its absolute path in the
gateway configuration. **Memory** appears only when the gateway reports enabled
local memory and `memory_inspection`.

When the runtime reports that it stored something, the chat shows the line with
**Forget**, or with **Keep** and **Don't keep** when it needs an answer. The
runtime lists memories only between replies and while voice is off, so the
voice room says no more than that something new was remembered, and the lines
appear in the chat once voice ends. The desktop reads, approves, and deletes
records through the public SDK, always against the revision that was shown, and
has no runtime SQLite access. **Personality** loads and updates the runtime
persona through the same public SDK surface.

## Protocol Compatibility

The current gateway speaks protocol v3 by default and v4 on request. The updated `conversation-runtime`
client reads the Ready version once and uses the matching strict codec: its
existing status, text, voice, persona, and memory operations continue to work
with a v1 server, while context seeding is locally unavailable unless v2 and
`conversation_context_seed` are advertised. An old v1-only client binary cannot
connect to the v2 gateway.

## Developer Checks

```bash
npm test --workspace conversation-desktop
cargo test -p conversation-desktop
npm run build --workspace conversation-desktop
```

For hardware-dependent observations, use
[the native macOS checklist](../../docs/evaluations/desktop-voice-native-check.md).
Automated gates do not prove microphone selection, audible playback, subjective
voice quality, first-audible latency, audible-stop latency, or ten-minute device
continuity.

## Open Work

- Additional runtime-memory management beyond candidate approval and deletion.
- A person's look at the redesigned screens in the native window: light and
  dark, 600 px wide, 200% zoom, keyboard only, and VoiceOver.
- Packaging, signing, notarization, installation, and upgrade validation.
- Native deletion and continuation of real chats, typed and spoken follow-up,
  branch reopening, source-deletion survival, restart reconciliation, and
  v1-unavailable disclosure.
- Native microphone, playback, GPU-scene, ten-minute, first-audible,
  audible-stop, and 30-sample acoustic acceptance.

See [the desktop evaluation](../../docs/evaluations/desktop-app.md) for current
automated evidence and what remains open.
