# Human-gated steps

Steps that an automated run must not attempt. Each is
recorded with the exact command or action a person runs. The code and tests around
each step are implemented; only the step itself is deferred.

## 1. Confirm the real streaming transcription wire format

The old POST/NDJSON prototype is superseded by the ordered transcription WebSocket
implementation. See [online transcription](online-transcription.md) for its configured
endpoint, bootstrap, server-VAD, finalized-utterance and capture-evidence contracts.
Its automated evidence uses scripted local peers. Before a real meeting, an authorized
operator must verify the configured provider/model and real deployment behavior; no paid
request, real credential, device or live-provider acceptance is implied by local tests.

## 2. Real-provider latency measurement

The real-provider latency tests are opt-in and must never run unattended. They call
a paid provider and report distributions rather than a pass/fail from one sample.

```bash
# from the repository root
export OPENAI_API_KEY=...
export GATEWAY_ONLINE_LATENCY_REAL_PROVIDER=1
export GATEWAY_ONLINE_LATENCY_CONFIG=/absolute/path/to/private/online-gateway.toml
export GATEWAY_ONLINE_LATENCY_CAPTURE_COMMAND=/absolute/path/to/private/capture-s16le-pcm
export GATEWAY_ONLINE_LATENCY_SAMPLES=5 # must be at least 2
cargo test -p conversation-runtime-gateway --test online_latency -- --ignored --nocapture
```

The private configuration must report the explicit `online`/`cloud`/remote profile and advertise
a loopback TCP media endpoint. `GATEWAY_ONLINE_LATENCY_CAPTURE_COMMAND` is a human-gated private
helper: every invocation must write at least 32,768 and at most 1,048,576 bytes of raw signed-16-bit
little-endian mono 16 kHz PCM capture to stdout, then exit successfully. The harness invokes it
once for initial speech and once for barge-in speech; it passes no lease credential, discards its
stderr, and never prints or persists its path or PCM. The helper receives a cleared environment
with only `LC_ALL=C`; use an absolute executable with all device/private configuration supplied
by that executable, and do not rely on inherited `PATH`, `HOME`, or provider credentials.
Capture and reap are bounded. EOF with a still-live helper fails closed and terminates it;
the helper must exit when its finite capture completes, without a lingering stdout-closed process.
Each sample has one absolute 120-second deadline, unaffected by unrelated control messages.
Media failure cancels control/capture promptly; cancellation and deadline expiry still explicitly
terminate and reap a live helper, with a separate five-second reap grace before gateway cleanup.
The shared runner splits capture using the private configuration's `media.max_payload_bytes`
(rounded down to an even byte count), continuously acknowledges playback, and waits for the
actual flush acknowledgment before stopping the sample. The output contains only count, p50, p95,
and max for the internal handoffs. `first_synthesis_request→first_playable_audio` ends at
validated PCM ready for output, not audibility; `barge_in_onset→playback_flush_acknowledged` ends
at an internal output-path flush acknowledgement, not the 300 ms audible-stop claim.

## 3. A real meeting

Not in this repository. Here the runtime is tested with scripted local servers and fake bridges. The
application that joins the meeting owns the real-device run.

## 4. Confirm the structured-output directive shape against the real provider

`processText` sends the caller's JSON Schema to the provider as a structured-output
directive: `response_format.json_schema` with `strict: true` on the OpenAI-compatible
endpoint, and `format` on Ollama. Neither shape has been exercised against a live
provider; both were verified only against scripted local servers.

OpenAI's `strict: true` mode requires every object in the schema to carry
`additionalProperties: false` and to list every property in `required`. This runtime's
validator neither requires nor rejects that, so a schema the runtime accepts can be one
the provider refuses outright rather than degrades. Confirm before the first real note
synthesis, and decide whether the runtime should reject such a schema up front.

```bash
# from the repository root
export OPENAI_API_KEY=...            # never commit; never echo
cargo test -p conversation-runtime-gateway --test text_processing -- --ignored --nocapture
```

## 5. Confirm the batch diarization request shape against the real provider

The adapter now posts multipart to the configured API base plus `/audio/transcriptions`:
in-memory PCM16 WAV (`window.wav`, `audio/wav`), exact configured model,
`response_format=diarized_json`, `chunking_strategy=auto`, and optional singular language.
The required diarized response schema and fractional-second semantics are exercised against
scripted local HTTP peers, not a paid provider. See [the recovery contract](finalized-recording-recovery.md)
for sample provenance, strict raw endpoint admission, limits and the fixture-process boundary.

The current adapter deliberately namespaces labels returned by separate bounded requests. Do
not remove that isolation unless the selected provider proves that one request/session preserves
speaker identity across every window.

Before real meeting acceptance, an authorized operator must configure the intended HTTPS
API base/model and private credential reference, then run a permitted synthetic recording
through the application's finalized-recovery flow. Verify actual multipart/model support,
response schema, cancellation, limits and deployment TLS without logging audio, transcript
or credentials. The normal adapter tests do not call a live provider; `--ignored` is not a
live-provider harness. No such paid run has been performed here.

Keep labels window-scoped and final attribution anonymous across requests. Diarization does no
cross-window voice matching; naming an enrolled person is speaker identity's work (section 10). Do not infer stable identity from a repeated provider label.

## 6. Install the local diarization sidecar and fetch its model

`platform/diarization-sidecar/` holds the local diarization backend. Its clustering and its
protocol are exercised by tests that import neither torch nor SpeechBrain, so an automated run
installs neither and downloads no model. The steps below are the only ones that do, and the
model download is the reason they are human-gated: it reaches Hugging Face, once, and everything
after it runs offline.

```bash
cd $REPO/platform/diarization-sidecar
python3.12 -m venv .venv
.venv/bin/pip install -e .                   # pulls SpeechBrain and the torch stack, ~2.5 GB

# One-time model fetch, while online. The sidecar itself never downloads: it sets
# HF_HUB_OFFLINE=1 before importing, so a missing checkpoint fails closed mid-meeting.
mkdir -p ~/.cache/conversation-runtime/diarization
.venv/bin/python - <<'PY'
from speechbrain.inference.speaker import EncoderClassifier

EncoderClassifier.from_hparams(
    source="speechbrain/spkrec-ecapa-voxceleb",
    savedir="$HOME/.cache/conversation-runtime/diarization",
    run_opts={"device": "cpu"},
)
PY
```

Then point the gateway at the installed console script and that directory:

```toml
[voice.diarization]
backend = "speechbrain-sidecar"
execution = "local"
provider = "speechbrain"
sidecar_executable = "$REPO/platform/diarization-sidecar/.venv/bin/diarization-sidecar"
model = "speechbrain/spkrec-ecapa-voxceleb"
model_cache_dir = "$HOME/.cache/conversation-runtime/diarization"
max_speakers = 12
```

The test-only install, which is what an automated run does, deliberately skips the heavy stack:

```bash
cd $REPO/platform/diarization-sidecar
python3.12 -m venv .venv
.venv/bin/pip install --no-deps -e .
.venv/bin/pip install "pytest>=8" "numpy>=1.26,<3"
.venv/bin/pytest
```

Two things in the pipeline have never met real audio and should be checked on the first real
meeting rather than trusted:

- **`AMBIGUITY_RATIO = 0.8`** decides when a frame is left unattributed instead of assigned to a
  speaker. It is calibrated against synthetic embeddings, where a mixed frame sits exactly
  between two voices. Real overlapped speech does not. If real meetings leave too much
  unattributed, or attribute overlap to whoever is louder, this is the number to move.
- **The frame budget** merges adjacent frames once a recording passes 2 048 of them, so a
  meeting beyond about 51 minutes is clustered at 3-second resolution and one beyond 102
  minutes at 6-second resolution. Confirm that is acceptable for real meeting lengths before
  raising the budget, which costs memory as the square of the frame count.
- **The PCM energy VAD threshold** (`SPEECH_ACTIVITY_THRESHOLD = 256`) is exercised only with
  deterministic synthetic PCM. Run the installed sidecar against a consented real recording
  containing silence, steady room noise, separated speech, and overlap; expected evidence is
  no segment for silence/background, separate timestamped turns across silence, and `null`
  speaker labels for overlap. Do not change the threshold from a model-only or synthetic run.

## 7. Validate the private TLS media bridge, client token, and dual capture fan-out

This is deliberately unexecuted by automated tests. The tests use only plaintext loopback fake
bridges. Run this once on the authorised deployment host and again with a consented real meeting device;
do not run it from CI, a developer laptop on a public network, or an untrusted bridge.

1. Have the deployment host operator install a server certificate and private key at the service-owned
   paths selected for the deployment. The key must be readable only by the gateway service
   account; do not place certificate contents, key contents, lease credentials, or audio in shell
   history, tickets, logs, packet captures, or the configuration repository. Confirm the
   certificate's subject/SAN matches the private address the bridge will use and that the
   deployment host firewall allows the media port only from the bridge network.

2. In the already-valid schema-v3 gateway configuration, add a bounded non-loopback `[media]`
   section using the actual private address and the two installed file references. The following
   is a shape-only example, not a deployable endpoint or filesystem location:

   ```toml
   [media]
   bind = "10.0.0.25:9443"
   advertised_endpoint = "tls://10.0.0.25:9443"
   credential_lifetime_ms = 60000
   reconnect_window_ms = 10000
   max_frames_per_second = 100
   max_payload_bytes = 32768
   max_outbound_queue_bytes = 262144
   max_outbound_queue_ms = 10000
   packet_read_timeout_ms = 5000
   tls_certificate_path = "/service-managed/certificates/media-server.pem"
   tls_private_key_path = "/service-managed/certificates/media-server-key.pem"
   ```

   Keep the reconnect window no greater than the credential lifetime and the queue time no
   greater than the reconnect window. `packet_read_timeout_ms` bounds only completion of an
   already-started authenticated media packet; an idle authenticated bridge remains connected
   until normal cancellation, disconnect, replacement by a newer connection with the same
   credential, or lease expiry. A bridge whose host vanishes without closing is reported lost after
   about 35 seconds; unplug its network once and confirm that. Confirm that removing either TLS file
   reference makes startup fail, and that the listener does not start before the configuration is
   valid.

   Deploy the gateway and the SDK from the same package. Once `[media]` is configured, the gateway
   advertises `media_lease_renewal` in its ready message, and an older SDK refuses that ready
   message, so a control client on an older SDK cannot connect. With a `[recording]` section, a v4
   control client is likewise told `closed_recording_adoption`, which an older SDK refuses.

3. Start the gateway under the normal service manager, then use a protocol-v3 control client to
   start exactly one voice session. Retain the returned `connect_endpoint`, authoritative session
   id, and opaque credential only in the bridge process's volatile memory. Verify that a v1/v2
   start is request-scoped rejected for this media-configured deployment, and that no status or
   error line displays the credential.

4. From the authorised bridge, verify the TLS certificate chain and private endpoint before
   sending any media bytes. Only after that TLS handshake completes, authenticate the bridge with
   the exact session id and short-lived credential returned by its own v3 acceptance. A plaintext
   connection, a token before TLS, a token from another session, an expired token, and a replay
   after stop must each be refused without media delivery. This token is the required client
   authentication mechanism; do not add or depend on mTLS unless the deployment separately adopts
   it.

5. With a consented real input device, send a small sequence of known capture frames, then induce
   one controlled disconnect and reconnect within the lease window. Retain only metadata evidence:
   TLS connection/packet counts and timing, session id, frame sequence range, timestamps, byte
   counts, and a bridge-computed checksum for each test frame. Do not capture or retain raw packet
   payloads. The expected result is monotonic capture sequence, one explicit recording gap at the
   disconnect, no fabricated silence, no duplicated pre-disconnect frame after reconnect, and
   refusal after the reconnect window expires. For meetings longer than the credential lifetime,
   the control client sends `renew_media_lease` (advertised by the `media_lease_renewal`
   capability) well inside each lifetime; confirm that a
   disconnect after the original lifetime still reconnects with the unchanged credential, that a
   lapsed lease is neither renewed nor admitted, and that a drop that can no longer reconnect
   produces one non-terminal `voice_session_failed` (code `media_lease_lost`, stage
   `audio_capture`, recovery `continue_session`) while the recording stays open until stop.

6. Stop the voice session and finalize its recording through the v3 control client. On the
   authorised deployment host, use the runtime's normal encrypted-recording reader with the service key
   available only to that host; confirm its decrypted frame sequence and checksums equal the
   bridge metadata from step 5. Confirm the recording directory contains the encrypted artifact
   only and that no plaintext capture bytes were written to temporary storage.

   Then repeat steps 3 to 5 on a v4 control client and end that client's process during the
   meeting, without stopping or finalizing. Confirm the gateway closed the recording on input
   EOF, then start a new v4 control client against the same recording directory and key and
   adopt the recording by the session id its voice session reported and the handle its file is
   named by. Confirm the reply carries the summary and a recovery capability, that recovery
   with that capability succeeds, that a second adoption returns the same capability, and that
   adopting a recording another gateway is still writing is refused as `recording_not_closed`.
   Keep the capability in private state only.

7. For the same frames, confirm the recognizer's `AudioCapture` consumer receives the matching
   sequence/byte-count/checksum evidence and, once the separately-authorised online recognizer is
   configured, produces the expected transcript from the consented device. The recorder check in
   step 6 and this recognizer check must both pass for the same session: a successful transcript
   alone is not evidence that encrypted recording received capture, and a finalized recording
   alone is not evidence that recognition received capture. Record only aggregate checksums and
   transcript approval evidence, never raw audio or a bearer credential.

## 8. Turn audio from the voice sidecar on real hardware

Not yet performed.

The automated tests drive the sidecar session with fakes, and drive the turn buffer and speech
gate with synthetic windows. For SenseVoice only, three tests also feed a recorded clip from the
installed model's `test_wavs` through the real backend, one of them after twelve seconds of
silence and one with a stray speech window after the speech end. No test uses a microphone, a
speaker or a person. The rule deciding when the final-silence reset timer is started is
unit-tested and shared by both backends; the WhisperKit restart itself still has no automated
test. The SenseVoice tests are skipped when the SenseVoice model is not installed.

A turn's frame holds only that turn's speech: from its first speech start, moved earlier by the
speech-start threshold and the 300 ms pre-roll, to its last speech end, and at most 160,000
samples. Silence before that lead is not in it. A turn is flagged only when the companion's reply
was still audible while its audio was being captured: spoken over, playing in a pause inside the
turn, or still playing at its end. Audible means within a margin of 100 ms plus the input and
output latency the audio engine reports. A reply that ended inside the pre-roll drops the samples
captured before its end plus the margin, and the rest of the turn is sent unflagged.

Run this once per recognition backend (`--asr-backend whisperkit` and `--asr-backend
sensevoice`), each in a version 2 session, which the gateway selects when speaker identity is
configured. Set `turn_audio_record` in `[speaker_identity]` to an absolute path in an existing
directory. Each voice session then appends one tab-separated line to that file for every
hypothesis, final and turn-audio frame the gateway reads from the sidecar, as it reads it:

```text
<session start, Unix ms>	<ms since session start>	hypothesis	<segment id>
<session start, Unix ms>	<ms since session start>	final	<segment id>
<session start, Unix ms>	<ms since session start>	turn-audio	<segment id>	<final segments>	<samples>	<speech_ms>	<0|1 playback flag>
```

The lines hold numbers and those three words only, never samples or the words spoken. Segment
ids are the gateway's session-unique ones, the ids the session's finals carry. The gateway
creates the file owner-only (mode 0600). When the path is a symbolic link, or an existing file
other than a regular file of mode 0600, that session has no record and the file is left as it
was. The file grows for as long as the key is set; remove `turn_audio_record` from the
configuration after the check.

1. After more than ten seconds of silence, one person speaks a short turn (about two seconds).
   Then, after the companion's reply has finished playing, the person speaks a long turn (more
   than ten seconds). A turn carries the playback flag, and enrols nobody, only when the
   companion's reply was still audible while it was being captured; a turn such as saying their
   name, started once the reply has finished, does not. The person pauses past the configured
   final silence after each turn.
2. The same person speaks one more turn while the companion's reply is playing.
3. The person must observe, from the record:
   - that each finished turn produced exactly one turn-audio frame, after that turn's finals
     and before the next turn's hypotheses: one `turn-audio` line per turn, naming the segment
     id of that turn's last `final` line, whose second field (milliseconds since the session
     started) falls after that turn's `final` lines and before the next turn's first
     `hypothesis` or `final` line;
   - that the short turn's sample count is close to its own length plus under half a second,
     far below 160,000: the `<samples>` field of its `turn-audio` line, at 16,000 samples a
     second;
   - that the long turn's frame holds 160,000 samples: its `<samples>` field reads `160000`;
   - that the turn spoken over playback has the playback flag set while the short and long
     turns do not: the last field reads `1` for it and `0` for the other two.

## 9. The playback flag on real hardware

Not yet performed. The sidecar decides a turn's playback flag from capture times, with a margin
of 100 ms plus the input and output latency the audio engine reports. The automated tests drive
that rule with a test clock; none uses a microphone, a speaker or a person. This step needs
neither the gateway nor an embedding model.

Run it once on the built-in microphone and speaker and once on a wireless headset, with the
WhisperKit model installed and a person at the microphone:

```bash
CONVERSATION_RUN_HARDWARE_ACCEPTANCE=1 \
CONVERSATION_PLAYBACK_FLAG_CHECK=1 \
CONVERSATION_WHISPERKIT_MODEL_PATH=/absolute/path/to/whisperkit-model \
xcrun swift test --package-path platform/macos/voice-sidecar --filter optInPlaybackFlagHardwareCheck
```

The test plays a 1.5 second 440 Hz tone as the companion's reply, three times. Before each tone
it prints `playback-flag-check round=<n>`. A round waits up to 30 seconds from the start of its
tone for a turn, and at most 3 seconds more after its first turn; the next round's marker
follows. In each round the person speaks one short sentence, then stays silent until the next
tone:

1. Answer straight after the tone ends.
2. Answer after a clear pause.
3. Start speaking before the tone ends.

Every turn prints one line, `turn-audio samples=<n> flagged=<true|false> trimmed=<n>
since_playback_ms=<n|none> margin_ms=<n> input_latency_ms=<n> output_latency_ms=<n>`, as it
arrives. A round with no turn prints `turn-audio none`. Turns that arrive in the 5 seconds after
the third round print under its marker. The lines hold counts and times only. If the session
fails during the rounds, the test prints `playback-flag-check session-failed` and fails.

The lines under a marker belong to that round. A round with more than one line, or with `none`,
is repeated by running the check again. The first two rounds should print `flagged=false`, the first with
`since_playback_ms` near `margin_ms` and possibly a non-zero `trimmed`. The third should print
`flagged=true`, usually with `since_playback_ms=none`, because the tone was still playing when
the speech began.

A turn spoken after the tone ended is flagged exactly when the tone ended less than the margin
before its first speech sample, so a line with `since_playback_ms` below `margin_ms` reads
`flagged=true`. Both are rounded down, so equal values can go either way. A turn that began
while the tone was playing is flagged whatever `since_playback_ms` reads. A quick answer on a
device that reports a large latency can therefore print `flagged=true` in the first round
without the rule being wrong; the check is then run again with a slightly longer pause in that
round.

Write down the three lines, with their markers, and the device used for each run.

## 10. Enrol a person from a recording

Not yet performed. The steps need a configuration that names a voice embedding model, with
values from the deployment's own measurement of that model.

The automated tests run `people enrol` with a test embedder on generated audio. They show that a
file-enrolled person is stored and listed, that a refused run stores nothing, and, through the
identity engine, that a mature file-enrolled person is identified in a later session and their
claim to another person's name is denied. No test uses a real voice, a microphone or a person.

With a gateway configured for speaker identity and a person, Jack, who has
never spoken to the companion, and with Sara already enrolled:

1. Between conversations, run `people enrol` with `--name Jack` and a 16 kHz mono 16-bit PCM WAV
   clip of Jack alone, taken from a recording made elsewhere and long enough to make him mature.
   Confirm the report says `outcome stored` and `maturity mature`, and that `people list` shows
   Jack with file samples. A provisional person is asked who they are rather than greeted.
2. Start a new conversation. Jack speaks without introducing himself. The person must observe that
   the companion greets him by name.
3. Jack says that he is Sara. The person must observe that the companion denies the claim.

## 11. Speech detection on real microphones

Not yet performed. A 100 ms window of microphone audio is speech when its RMS is above a speech
level that follows the microphone's own floor: `0.01 + 15 × floor`, held between 0.01 and 0.04,
where the floor is the median level of the last 30 seconds of windows in which no segment was
open. A segment that stays open for more than 50 windows (5 s) has its later windows recorded as
well, so steady sound raises the floor, the level returns to 0.04 and the segment ends. The level
is 0.04 for the first 2 s of a session, until 20 windows have been recorded, and again after a
capture discontinuity, which the capture ring or the voice mailbox overflowing produces.

The automated tests drive the rule with generated level traces and generated windows. They show
that on a gated microphone (a floor of zeros) levels from 0.012 to 0.09 count as speech; that on
an open microphone (noise of 0.004 to 0.028) the level stays 0.04, so 0.05 is speech and 0.028 is
not; that levels well above the floor hold the level at 0.04; that a reset clears the history;
that warm-up holds 0.04; that windows inside a segment open for 50 windows or fewer, empty windows
and windows with samples that are not finite are not recorded; and that with the level at 0.04
the sidecar flags exactly the windows the earlier fixed detector flagged. After 20 s of zeros,
noise of 0.004 to 0.028 returns the level to 0.04 on the 150th tenth when the level is driven
alone; run with the speech gate at 300 ms, as the backends run it, the same noise takes 288
windows, because noise that opens a short segment is not recorded. Three more tests run the level
and the gate together. After 20 s of zeros, a steady sound at 0.015 starts a segment on its 3rd
window and ends it on its 201st, and the level stays 0.04 from then on. An unbroken 12 s sentence
at 0.02 after 20 s of zeros leaves the level at 0.01; after only 3 s of zeros the same sentence
lifts the level to 0.04 on its 81st window, which ends its own segment. On the SenseVoice
backend, when its model is installed, a clip scaled to sit between 0.01 and 0.04 starts speech
after 2 s of silence and starts nothing in its first 2 s straight after a capture discontinuity.
None uses a microphone, a speaker or a person.

The person reads the result from the diagnostic. To switch it on, create an empty file and set
`VOICE_VAD_DIAG_PATH` to its absolute path in the environment the gateway starts from; the voice
sidecar inherits it, and writes nothing when the variable is unset or the file does not exist.
Each 100 ms window appends one line, `win,<ms>,<level>,<speechLevel>,<isSpeech>,<transition>`:

- `<ms>`: the window's time in milliseconds since recognition started.
- `<level>`: the window's RMS, four decimals.
- `<speechLevel>`: the speech level in use for that window, four decimals.
- `<isSpeech>`: `true` when the level is above the speech level, else `false`.
- `<transition>`: what the speech gate did with the window, `none`, `started`, `continued` or
  `ended`.

The lines hold numbers and flags only, no audio and no words. A segment shows in the diagnostic
as a `started` line; a turn shows in the app. One turn can hold several segments.

1. On the MacBook's own microphone and speakers, run one session with the diagnostic on. It holds
   a minute of quiet, which must produce no `started` line and no turn, and a reply from the
   companion longer than 15 s, which must not be cut off by its own sound. The speech level in
   use must read `0.0400` on every line, from the first line, through that reply, and for 30 s
   after it. Any lower value fails the step.
2. On a wireless headset, run one session with the diagnostic on and `speech_start_ms` set to 300
   or less in the private configuration. Each spoken sentence must give at least one `started`
   line in the diagnostic and become a turn in the app. A reply from the companion longer than
   15 s must not be cut off by its own sound.
3. On the WhisperKit backend, leave one session open and silent for 11 minutes, then speak one
   sentence. The session must report no recognition failure in that time, and the sentence must
   become a turn in the app with its first word intact. While no speech has started, the turn
   buffer is cut back to the speech-start threshold and the 300 ms pre-roll each time it passes
   10 s. An automated test runs 11 silent minutes through the SenseVoice backend when its model is
   installed, and others show that the cut changes no sample of the turn audio that follows; the
   WhisperKit transcriber that the cut replaces is not run by any test.
4. While the companion is speaking a long reply, connect or disconnect a headset, so that the
   input or output device changes. The session must end with a reported failure, not with an
   unexplained exit of the voice sidecar. The automated test stops an engine that renders offline
   under a playing reply and shows that the next frame is refused; it changes no real device.
5. Start a session and change the input device in the same moment, several times. Each session
   must either hear speech or report `audio_device_unavailable`; none may report that capture
   started and then stay silent. The automated tests record a capture fault, and stop an offline
   engine, before the engine is marked running and show that the start fails; none changes a real
   device or runs the whole start.

Write down the device used for input and the device used for output, the backend and the
`speech_start_ms` for each session, and whether each condition held.

## 12. A call from a browser

`conversation-call-server` has been tested with scripted services, and once in Chrome with a
synthetic microphone and local models. On 2026-12-25 one person made a call in Chrome and reported
that it worked, without recording the steps below. Echo, how an interruption feels, and other browsers
still need a person. Set it up with [`examples/browser-call`](../examples/browser-call/README.md).

Run each step in Chrome, Safari and Firefox:

1. On the laptop's own microphone and speakers at normal volume, ask a question with a long answer
   and stay silent. The answer must play to its end without the page showing `hearing`.
2. Speak over an answer. The sound must stop, and what you said must be answered.
3. Speak a sentence with a pause of about half a second in it. It must become one turn.
4. Mute during an answer and talk. Nothing you say may appear. Unmute and ask again.
5. Repeat steps 1 and 2 on a wireless headset.
6. Switch to another tab during an answer. The answer must go on, and the page must hear you.
7. Refuse the microphone. The page must say so, and a second try must ask again.

Write down the browser and version, the devices, and for each step whether it held. For step 2 also
write down about how long the sound went on after you began to speak. Measure the time from the end
of a question to the first sound ten times, with the services you will deploy.
