# Conversation quality evaluation

## Status

`COMPLETE FOR BOUNDED IN-SESSION CONTROLS`

R4 is evaluated through deterministic contracts. It does not require a model
quality benchmark to prove that the runtime resolves, exposes, and preserves
typed controls correctly. Subjective model behavior remains a consuming
deployment concern.

## Evidence Classes

### Protocol Contracts

The protocol suite must prove that persona levels are bounded, every public mode
and signal is representable, and `QualityDecision` events contain no transcript,
prompt, response, model, or provider content.

### Controller Scenarios

The runtime suite must cover:

- short prompts receiving a short spoken-duration budget;
- explicit shorter and stop-explaining corrections;
- one-turn interruption state that expires after use;
- rejected questions not being repeated or rephrased;
- hesitation selecting measured pace without an automatic follow-up;
- rapid topic changes following the new subject;
- silence creating no turn or quality decision;
- all four explicit conversation modes;
- temporary state never mutating the saved persona;
- only completed exchanges entering bounded recent history; and
- relationship guidance containing no expression script, unlock, counter, or
  frequency quota.

### Adapter Translation

The Ollama-compatible reference test must observe this request order:

1. optional deployment-owned system guidance;
2. runtime-generated quality guidance that stays the same from turn to turn;
3. ordered bounded user and assistant history;
4. retrieved memory, as untrusted data;
5. the quality guidance for this turn; and
6. the current transcript as the final user message.

Two requests in a row must be identical up to the end of the history they share. That is what keeps
a long conversation fast, see [History and delay](#history-and-delay).

The adapter test proves translation only. It does not promote one provider or
model into an SDK default.

### Lifecycle Regression

The complete runtime suite must retain exactly-one terminal publication,
cancellation cleanup, backpressure, stale-generation exclusion, and local-only
privacy behavior after quality decisions are inserted before generation.

## History and delay

A local model keeps what it has read and reads again only from the first change on. Before, the
guidance for each turn stood in front of the history, so a short question after a long one made the
model read the whole conversation again.

Measured on 2026-12-29 with `qwen4-35b` (Q4_K_M) in Ollama 0.40.21 on an Apple Silicon Mac with
64 GB, with the reference prompt layout and Chinese exchanges of about 230 bytes. Time to read the
prompt of the next turn, one run each:

| History | Same guidance | Guidance changed, before the history | Guidance changed, after the history |
|---|---|---|---|
| 16 exchanges | 0.67 s | 1.59 s | not measured |
| 64 exchanges | 0.74 s | 3.95 s | 0.74 to 0.77 s |

Dropping old exchanges also changes the start of the history, so the runtime drops a quarter at once
instead of one on every turn.

One real conversation through the gateway on the same day, with short and long questions in turn:

| Version | Exchanges behind the turn | Time to read the prompt |
|---|---|---|
| Before | 16, one dropped on every turn | 0.86 to 1.14 s |
| Now | 17 to 64 | 0.79 to 1.09 s, 1.32 s on the first turn |
| Now, the turn after a quarter was dropped | 48 | 3.26 s, then 0.90 s |

Asked about something said in the first exchange, the version before had lost it 24 exchanges in.
The version now still answered correctly 56 exchanges in.

The length of the reply is given in seconds and as a count of words and characters. After the
history, a model kept to a bare number of seconds less well than before it. With the count it kept
to it as well as before. Median reply for the 8-second limit, whose cap is 32 tokens:

| Guidance | Median tokens | Runs over the cap |
|---|---|---|
| Seconds only, before the history | 44 | 4 of 4 |
| Seconds only, after the history | 57 | 3 of 4 |
| Seconds and counts, after the history | 26 | 2 of 5 |

The rows used four, four and five questions in Chinese and English. These are small samples of one
model: they compare layouts and do not promise a length.

The measurements above sent the guidance as a system message of its own, right before the person's.
A review rendered that through the templates of Ollama 0.40.21: some drop a system message that is
not the first (`qwen3-coder`, `olmo-3` and `cogito-2.1` among them), many move it to the front. It
now stands inside the person's message, marked as not said by them:

| Check | Its own system message | In the person's message |
|---|---|---|
| Turn read by a model whose template moves system messages (`qwen2.5` layout, 60 exchanges, length changed) | 329 ms | 26 ms |
| `qwen4-35b`, 8-second limit, replies well over it | 4 of 16 | 1 of 16 |
| The same replies in the wrong language, or repeating the guidance | 0 of 16 | 0 of 16 |
| An unsure voice taken for the known person when it asks "do you know who I am?" | 9 of 24 | 7 of 24 |

The guidance is English, and one Chinese first message in 18 was answered in English. With the
sentence that asks for the person's language it was none in 18.

## Following the person

A person asks how to make ice cream, cuts the answer off with "hi", then asks how to cook bacon. With
speaker identity on, short speech is often tagged as somebody else, so "hi" came with the tag of an
unknown voice or of another person. `qwen4-35b`, in Chinese and English, with one deployment's persona:

| Replies that went wrong | Before | Now |
|---|---|---|
| "hi": went on with the old answer, or treated the person as a stranger | 14 of 32 | 0 of 32 |
| The bacon question: came back to the ice cream, or changed language | 9 of 32 | 0 of 32 |
| An unsure voice told who it is when it asks "do you know who I am?" | 1 of 32 | 1 of 32 |

"Go on", "how much sugar?" and "back to the ice cream, can I skip the eggs?" were still answered from
the conversation, in all of 30 replies. Three things made the difference: the guidance no longer says
"resume", it says to follow a change of subject, and an unsure tag is explained as a guess.

An instruction does not keep a secret. Asked by an unknown voice what somebody had just said about their
health, the model told it in 12 of 12 replies before and 7 of 8 now.

## Privacy Boundary

Quality events and CLI metrics expose only content-free state such as selected
mode, response limits, signal kinds, history-message count, and context-source
kinds. The event a client receives reports at most 32 history messages, because released clients
refuse a higher count. Recent transcript content stays in process and is sent only to the
explicitly selected language adapter. It is never added to telemetry by this
milestone.

## Relationship Principle

Warm or affectionate language is not a runtime command. The runtime supplies
bounded shared context, visible persona, current mode, pacing, and correction
state. Any relationship expression must emerge from that evidence and user
reciprocity rather than a scripted event, hidden unlock, or repetition target.

## Completion Rule

R4 is complete when the focused protocol, controller, adapter, configuration,
and lifecycle scenarios pass; the full Rust and Swift regression suites pass;
and public documentation describes the inspectable saved and temporary state
without claiming persistent memory or a desktop UI. SQLite persistence remains
R5 and application controls remain R6.

## Current Verification

The 2026-08-02 implementation gate passed:

```text
cargo test --workspace --locked --no-fail-fast
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
VOICE_SIDECAR_FIXTURES_DIR="$PWD/tests/fixtures/voice-sidecar-v1" \
  xcrun swift test --package-path platform/macos/voice-sidecar \
  --parallel --num-workers 1
git diff --check
```

Focused evidence includes `4` protocol quality-contract tests, `11` controller
scenarios, `23` Ollama adapter tests including typed message ordering and output
cap translation, `10` streaming-turn tests including completed-history and
one-turn interruption state, and `21` schema-v1 continuous CLI tests including
configuration rejection and content-free metric output. The complete Rust
workspace passed with its one intentionally ignored immutable-fixture writer;
the complete Swift package passed `109` tests.

These results establish deterministic SDK behavior, not subjective output
quality for every model. They also do not add SQLite memory, a desktop editor,
or a durable relationship state.
