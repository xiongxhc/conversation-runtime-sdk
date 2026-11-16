# Speaker Identity, Plan 4c: Parked Fixes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close three defects the plan 4b final review left open, so they are
gone before plan 3 lets the `[speaker_identity]` section be enabled.

**Architecture:** Three independent fixes. The identity engine stops acting on
a name claim, and stops asking an identity question, on a turn that joins
several recognised segments. Both Swift recognition backends schedule the
final-silence reset again when a stray speech window cancelled it and speech
did not follow. The sidecar session marks a turn's playback flag when playback
was active in the windows the turn's audio starts with.

**Tech Stack:** Rust (`crates/runtime`), Swift 6 with Swift Testing
(`platform/macos/voice-sidecar`).

**Spec:** `docs/superpowers/specs/2026-11-03-voice-speaker-identity-design.md`

## Global Constraints

- Traces, logs, error details and `Debug` output stay content-free: no
  transcript text, names, audio or sample values.
- The private sidecar protocol's wire format does not change: no new frame, no
  new field, no version bump. Version 1 sessions behave as before except for
  the reset fix in Task 2, which applies to every session.
- No personal values, endpoints or absolute home-directory paths in the diff.
- No commit carries a `Co-Authored-By` line.
- Each task commits only the files it names.

## Review Focus

- A two-segment turn that says a name: nobody is enrolled, and no question is
  remembered whose yes would enrol from that turn's voice (Task 1).
- A turn that joins segments and confidently matches a trusted person is still
  labelled as that person (Task 1); only enrolment and questions stop.
- Continuous stray speech windows closer together than the final silence: the
  reset keeps being put off and fires once they stop (Task 2).
- A stray speech window after the reset already ran: no second reset (Task 2).
- A person who starts speaking more than the lead after playback stopped is
  not marked (Task 3), so ordinary turn-taking still yields usable samples.

---

### Task 1: The engine acts on a claim only from a single-segment turn

**Files:**
- Modify: `crates/runtime/src/speaker_identity.rs:228-241`
- Modify: `docs/superpowers/specs/2026-11-03-voice-speaker-identity-design.md` (the "companion's own voice and barge-in" bullet)
- Test: `crates/runtime/tests/speaker_identity.rs`

**Decision.** A turn with `single_segment == false` may hold two voices. It is
treated exactly like a playback-overlapped or barge-in turn: it is still
identified, but its claim is not acted on and it raises no identity question.
The existing variable `can_enrol` gains `&& turn.single_segment`; it already
gates both the claim (`.filter(|_| can_enrol)`) and the question
(`identify(.., can_enrol)`). Refusing the question matters because a yes to a
remembered question creates a person anchored on the asked turn's embedding
(`answer_yes` → `create_person`). A pending question from an earlier turn is
still answered by a later multi-segment turn, as today: `answerable` is not
changed.

- [ ] **Step 1: Write the failing tests** in `crates/runtime/tests/speaker_identity.rs`, next to `playback_overlapped_claim_enrols_nobody`, using the file's `Fixture`, `turn`, `assert_someone_new`, `person_of`, `NEW` and `JACK` helpers:

```rust
#[test]
fn a_claim_on_a_turn_joining_segments_enrols_nobody() {
    let fixture = Fixture::new();
    let mut session = fixture.session(1);
    let mut joined = turn("I'm Jack", Some("Jack"), Some(&NEW), 2_000);
    joined.single_segment = false;

    let identity = session.observe(joined).unwrap();

    assert_someone_new(&identity);
    assert_eq!(identity.claim, None);
    assert_eq!(identity.question, None);
    assert!(fixture.named("jack").is_empty());
    assert_eq!(fixture.signature_count(), 0);
}
```

  - `a_yes_after_a_turn_joining_segments_creates_nobody`: a mature Jack exists
    from an earlier session; in a new session a multi-segment turn with no
    claim and a voice in Jack's possible range (about 0.7 against him, not
    confident) is observed, then a single-segment `"yes"` turn with no
    embedding. Assert the first identity has `question == None`, and after the
    yes the number of people and `fixture.signature_count()` are unchanged.
  - `a_turn_joining_segments_is_still_identified`: a mature Jack; a
    multi-segment turn with `Some("Chris")` as claim and Jack's embedding.
    Assert `person_of(&identity) == Some(jack)`, `identity.label.confirmed`,
    `identity.claim == None`, and nobody named `chris` exists.

- [ ] **Step 2: Run them and see the first two fail**

Run: `cargo test -p conversation-runtime --locked --test speaker_identity joining_segments`
Expected: `a_claim_on_a_turn_joining_segments_enrols_nobody` FAILS (a person named jack exists). Use the package name `cargo metadata` reports for `crates/runtime` if it differs.

- [ ] **Step 3: Add `&& turn.single_segment` to `can_enrol`** and extend its comment to name turns that join segments.

- [ ] **Step 4: Run the whole file**

Run: `cargo test -p <runtime package> --locked --test speaker_identity`
Expected: all pass, including every existing test.

- [ ] **Step 5: Amend the spec bullet** "The companion's own voice and barge-in" with one sentence: a turn that joins several recognised segments is treated the same way, still identified, its name claim not acted on and no identity question asked, because it may hold two voices.

- [ ] **Step 6: Commit**

```bash
git add crates/runtime/src/speaker_identity.rs crates/runtime/tests/speaker_identity.rs docs/superpowers/specs/2026-11-03-voice-speaker-identity-design.md
git commit -m "fix(runtime): act on a name claim only from a single-segment turn"
```

---

### Task 2: A stray speech window no longer cancels the final-silence reset for good

**Files:**
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/WhisperKitRecognition.swift` (next to `RecognitionSpeechGate` at `:814`, `scheduleRecognitionReset` at `:1376`, `processVoiceInput` at `:1477`, `processVoiceWindow` at `:1534`)
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/SenseVoiceRecognition.swift` (`scheduleRecognitionReset` at `:538`, `requestTurnReset` at `:559`, `processVoiceInput` at `:564`, `processVoiceWindow` at `:605`)
- Test: `platform/macos/voice-sidecar/Tests/VoiceSidecarMacOSTests/RecognitionMappingTests.swift`, `SenseVoiceRecognitionTests.swift`

**The defect.** Both backends cancel the reset timer on any window the voice
detector takes for speech (`if isSpeech { recognitionResetTask?.cancel() … }`)
and schedule it only on the gate's `.ended` transition. One stray speech
window after a speech end, too short to reach the speech-start threshold,
cancels the reset and nothing schedules it again: the turn stays open until
the next real utterance ends, so two turns join and a version 2 session's turn
audio is late.

**Decision.** Final silence is measured from the last window the detector took
for speech. One small value type, shared by both backends and declared next to
`RecognitionSpeechGate`, decides when the timer is started:

```swift
/// Whether a turn is waiting for its final-silence reset.
struct FinalSilenceWait: Sendable {
    /// Call once per voice window, after the speech gate observed it.
    /// Returns true when the final-silence timer must be started now.
    mutating func observe(
        isSpeech: Bool,
        transition: RecognitionSpeechTransition
    ) -> Bool

    /// The timer ran out and the reset was requested.
    mutating func resetRequested()

    /// A capture discontinuity dropped the turn.
    mutating func discontinuity()
}
```

Rules, in order:
- `.ended` → waiting, timer running; returns true.
- `.started` → not waiting; false.
- a speech window with `.none` while waiting → timer not running; false.
- a non-speech window with `.none` while waiting and the timer not running →
  timer running; true.
- anything else → false.
- `resetRequested()` and `discontinuity()` → not waiting.

Each backend keeps its existing `if isSpeech { recognitionResetTask?.cancel();
recognitionResetTask = nil }` block exactly as it is, so the handling of
WhisperKit's discontinuity restart task, which shares that variable, does not
change. The `.ended` branch's direct `scheduleRecognitionReset()` call is
replaced by one call after the gate observed the window:
`if finalSilenceWait.observe(...) { scheduleRecognitionReset() }`. The backend
calls `resetRequested()` where the timer's sleep completes and the reset is
requested, and `discontinuity()` in the `.discontinuity` branch.

- [ ] **Step 1: Write failing tests** for `FinalSilenceWait` in `RecognitionMappingTests.swift`, each driving a `RecognitionSpeechGate(thresholdMilliseconds: 200)` and the wait together over a window sequence and asserting the list of returned values:
  - `aStraySpeechWindowPutsTheFinalSilenceResetOffAndTheNextSilenceSchedulesItAgain`: speech, speech, silence, speech, silence, silence → `[false, false, true, false, true, false]`.
  - `straySpeechWindowsKeepPuttingTheResetOff`: after a speech end, one speech then one silence window, three times → `false, true` each time.
  - `aStrayWindowAfterTheResetRanSchedulesNothing`: speech end, `resetRequested()`, speech, silence → `[false, false]`.
  - `realSpeechAfterAStrayWindowLeavesSchedulingToItsOwnEnd`: speech end, then speech, speech, speech, silence → `[false, false, false, true]`.
  - `aDiscontinuityStopsTheWait`: speech end, `discontinuity()` on both the gate (`resetForDiscontinuity()`) and the wait, silence → `[false]`.
- [ ] **Step 2: Add the end-to-end proof in `SenseVoiceRecognitionTests.swift`, before any fix.** The test at about `:297` cuts the model's clip to its first 4.4 s because "a lone window the VAD takes for speech follows the speech end and cancels the final-silence reset". Add a test in a version 2 session that feeds the whole `zh.wav` clip once at the same pace, then silence, and expects a turn audio frame before a 30 s deadline. Keep the model-missing skip the neighbouring tests use. Run it now, against the unfixed backends, and record in the report whether it failed; if the whole clip does not reproduce the stray window, say so and keep the test as a guard.
- [ ] **Step 3: Run the unit tests, see them fail to compile**: `xcrun swift test --package-path platform/macos/voice-sidecar --filter RecognitionMappingTests`
- [ ] **Step 4: Implement `FinalSilenceWait` and use it in both backends** as described.
- [ ] **Step 5: Run the sidecar suite**: `xcrun swift test --package-path platform/macos/voice-sidecar`. Expected: every test passes; the count is 198 plus the new ones.
- [ ] **Step 6: Update `docs/HUMAN-CHECKLIST.md`** where it says "The WhisperKit final-silence reset path has no automated test": add that the rule deciding when the reset timer is started is unit-tested and shared by both backends, and that the WhisperKit restart itself still has no automated test.
- [ ] **Step 7: Commit**

```bash
git add platform/macos/voice-sidecar docs/HUMAN-CHECKLIST.md
git commit -m "fix(sidecar): schedule the final-silence reset again after a stray speech window"
```

---

### Task 3: Playback in the windows a turn's audio starts with marks the turn

**Files:**
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/SidecarSession.swift` (`sendVoiceActivity` at `:543`, `processBargeIn` at `:607`, the turn state at `:182-188`)
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/TurnAudioProcessor.swift:72` (take the pre-roll default from the shared constant)
- Modify: `docs/voice-sidecar-protocol.md:86-91`, `docs/HUMAN-CHECKLIST.md:275-277`
- Test: `platform/macos/voice-sidecar/Tests/VoiceSidecarCoreTests/SidecarSessionTests.swift`

**The defect.** A turn's audio starts the speech-start threshold plus 300 ms of
pre-roll before the window where the gate started. Playback active in a
non-speech window inside that lead is sent but does not set the flag.

**Decision.** The session counts voice windows since the last one in which
playback was active (`playbackBuffer.isPlaybackActive` when the window is
processed, speech or not). At a turn's first speech start
(`!turn.speechStarted`), the turn is marked with
`markPlaybackOverlap(atMilliseconds:)` when that count is at most the lead in
windows: the speech-start threshold in whole 100 ms windows, rounded up, plus
the pre-roll in windows, plus the 1,000 ms capture buffering allowance in
windows, which also covers window alignment. A window is counted when it is
processed, and a window captured while playback was active can be processed
after it ended. With a 200 ms threshold and the 300 ms pre-roll that is
2 + 3 + 10 = 15 windows. The pre-roll length becomes one public constant in
`VoiceSidecarCore` (`turnAudioPreRollMilliseconds = 300`) that
`TurnAudioProcessor`'s default (`4_800` samples) is derived from, and the
allowance another (`captureBufferingAllowanceMilliseconds = 1_000`), which the
turn end's next-turn start also uses. The count starts as "no playback seen",
survives a turn end (the reply's tail belongs to the next turn's lead), and is
cleared by a capture discontinuity.

- [ ] **Step 1: Write failing tests** in `SidecarSessionTests.swift`, modelled on `overlapThatOvertakesTwoTurnEndsStillMarksItsTurn` and its helpers, each in a version 2 session with a 200 ms speech-start threshold, asserting the turn audio frame's playback flag:
  - `playbackInThePreRollMarksTheTurn`: one non-speech window with playback active, playback ends, then 2 or 15 non-speech windows at a 200 ms threshold, or 16 at 250 ms, speech start, final, turn end with samples → flag set.
  - `playbackLongBeforeTheTurnDoesNotMarkIt`: the same with 16 non-speech windows at 200 ms, or 17 at 250 ms, after playback ends → flag clear.
  - `playbackBeforeACaptureDiscontinuityDoesNotMarkTheNextTurn`: playback window, discontinuity, speech start within the lead → flag clear.
  - `playbackInTheLeadMarksTheNextTurnAcrossATurnEnd` and `playbackBeforeTheLeadDoesNotMarkTheNextTurnAcrossATurnEnd`: a reply in a turn's closing silence that stops before that turn's end reaches the session, then the next turn 15 or 16 windows after the reply's last window → the next turn's flag set, then clear.
  - `aSecondSpeechStartInTheTurnDoesNotMarkTheNextTurnThroughThePreRollRule`: a turn marked by overlap during its speech, then a second speech start right after the playback window, after the next turn's audio can begin → the next turn's flag clear (the rule applies only to a turn's first speech start).
- [ ] **Step 2: Run them and see the first fail**: `xcrun swift test --package-path platform/macos/voice-sidecar --filter SidecarSessionTests`
- [ ] **Step 3: Implement the count and the mark.**
- [ ] **Step 4: Correct the two documents.** `docs/voice-sidecar-protocol.md`: the flag is also set when playback was active in the lead before the turn's first speech start (threshold, pre-roll, capture buffering allowance), and the sentence "those samples are not sent" becomes true only for playback earlier than that lead. `docs/HUMAN-CHECKLIST.md`: replace "The silence before the turn and the companion's reply are not in it" with what is true: silence before the lead is not in it, and a reply that plays inside the lead or in a pause inside the turn is in it and sets the playback flag.
- [ ] **Step 5: Run the sidecar suite**: `xcrun swift test --package-path platform/macos/voice-sidecar`. Expected: every test passes.
- [ ] **Step 6: Commit**

```bash
git add platform/macos/voice-sidecar docs/voice-sidecar-protocol.md docs/HUMAN-CHECKLIST.md
git commit -m "fix(sidecar): mark a turn whose audio starts with playback in its pre-roll"
```

## Added during execution

- A. The lead rule stamps its mark with the time of the last voice window in which playback was active, not the speech start's, so a short turn it marks no longer marks the turn after it too.
- B. A plain no on a turn that carries the playback flag clears a pending identity question; a flagged yes still neither answers nor clears it.
- C. The stage skips the name-claim call for a turn that joins several segments, whose claim the engine never acts on.
