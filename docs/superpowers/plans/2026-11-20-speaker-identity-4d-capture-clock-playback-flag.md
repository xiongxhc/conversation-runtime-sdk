# Speaker Identity, Plan 4d: Playback Flag on the Capture Clock Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Decide a turn's playback flag from when its samples were captured, so
a quick answer after the companion's reply is usable, and stop `speech_ms`
counting audio that is not speech.

**Architecture:** The capture tap stamps every buffer with its arrival time on
the uptime clock, and the stamp follows the samples into the turn buffer. The
sidecar session records when playback was audible as intervals on the same
clock. At a turn end the session compares the two and sends the turn clear,
trimmed or flagged. All window counting and turn-to-turn carry-over is deleted.
On the Rust side each audio source reports its own speech duration.

**Tech Stack:** Swift 6 (`platform/macos/voice-sidecar`, Swift Testing,
AVFoundation, WhisperKit), Rust (`crates/model-adapters`, `crates/runtime`,
`apps/runtime-gateway`).

**Spec:** `docs/superpowers/specs/2026-11-17-speaker-identity-capture-clock-playback-flag-design.md`

## Global Constraints

- No wire change: the `TurnAudio` frame layout, its flag bit, sidecar protocol
  version 2 and the gateway's client protocol stay as they are.
- The identity engine's rulings do not change, and neither does barge-in: the
  barge-in gate still reads `playbackBuffer.isPlaybackActive` at processing time.
- One clock everywhere: `DispatchTime.now().uptimeNanoseconds`, as `UInt64`
  nanoseconds. One 16 kHz sample is 62,500 ns.
- The margin is 100 ms plus the input and output latency the audio engine
  reports. It is computed in one place.
- The tap callback is real-time: stamping is one clock read and one store, no
  lock, no allocation.
- All time arithmetic saturates (`subtractingReportingOverflow` or a guarded
  subtraction); nothing traps on a small or missing time.
- Traces, logs and test output are content-free: no samples, words or names.
- No personal settings or absolute home-directory paths in the repository.
- Human observations are never fabricated: hardware steps are written as not
  yet performed.
- Version 1 sessions keep working unchanged and still copy no turn audio.
- Commits carry no `Co-Authored-By` line. Nothing is merged or pushed by this
  plan.
- Work happens on branch `fix/speaker-identity-capture-clock-flag` in worktree
  `.worktrees/speaker-identity-capture-clock-flag`. The spec and this plan are
  untracked in the main checkout; move both into the worktree and commit them
  as the branch's first commit (`docs: plan 4d design and plan`).
- Gates before the branch is called done (from `AGENTS.md`), run serially on a
  quiet machine:

  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
  cargo test --workspace --locked
  npm ci
  npm run build --workspaces
  npm test --workspaces   # needs RUNTIME14_INSTALLED_ARTIFACTS, see below
  xcrun swift test --package-path platform/macos/voice-sidecar
  ```

  `npm test` needs `RUNTIME14_INSTALLED_ARTIFACTS` pointing at a directory
  built from the tree under test: `A=$(mktemp -d); mkdir -p $A/stage
  $A/target/debug; cargo build -p conversation-runtime-gateway --locked; cp
  target/debug/conversation-runtime-gateway $A/target/debug/; (cd
  packages/typescript && npm pack --pack-destination $A/stage)`. Two SDK timing
  tests (`stdio.test.ts`, `stdio-gateway-owner.test.ts`) fail intermittently
  when the suite runs straight after cargo; re-run `npm test` in
  `packages/typescript` alone before treating that as a failure.

## Review Focus

Conditions the spec implies and a person will meet, each pinned by a test in
the task that owns the code:

1. **Playback underruns.** The playback buffer empties and refills in the
   middle of a reply. Speech that begins in the gap and continues under the
   resumed reply must be flagged. (Task 1, `aTurnThatStartsInAGapAndRunsIntoTheNextIntervalIsFlagged`.)
2. **A turn longer than ten seconds.** Only its last 160,000 samples are sent.
   Playback over its unsent start must not flag it, and its pre-roll count is
   zero. (Task 3, `playbackOverOnlyTheUnsentStartOfALongTurnLeavesItUnmarked`.)
3. **A capture pause or recognition restart between a reply and the next
   turn.** The turn buffer's positions restart; capture times must not, and the
   next turn is judged on its own samples. (Task 2,
   `captureTimesStayRightAfterTheProcessorIsReset`; Task 3,
   `aTurnCapturedAfterAPauseIsJudgedOnItsOwnSamples`.)
4. **A late or repeated rendered acknowledgement.** One that arrives after a
   flush, or after the next reply has started, must not close the newer
   interval. (Task 3, `aStaleRenderedAcknowledgementDoesNotCloseALaterInterval`.)
5. **Times near zero and a missing stamp.** No subtraction traps, and a turn
   whose capture time cannot be computed sends nothing rather than going out
   unflagged. (Task 1, `timesNearZeroDoNotTrap`; Task 3,
   `aTurnWhoseCaptureTimeIsUnknownSendsNothing`.)

---

## File Structure

| File | Responsibility |
|---|---|
| `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/PlaybackIntervals.swift` (new) | The margin base, `TurnCapture`, `TurnPlaybackVerdict`, `PlaybackIntervals`: the whole rule, pure. |
| `.../VoiceSidecarMacOS/VoiceProcessingEngine.swift` | Stamp buffers in the tap; carry the stamp through the ring and the capture event; report device latency. |
| `.../VoiceSidecarMacOS/VoiceProcessingAudioProcessor.swift` | Hand converted samples on with their stamp. |
| `.../VoiceSidecarMacOS/TurnAudioProcessor.swift` | Keep stamps for held samples; give a turn's capture times at its end. |
| `.../VoiceSidecarCore/SidecarSession.swift` | Record playback intervals; apply the verdict at a turn end; old rule deleted. |
| `.../VoiceSidecarCore/TurnAudioSnapshot.swift` | `captureBufferingAllowanceMilliseconds` deleted. |
| `.../VoiceSidecarMacOS/WhisperKitRecognition.swift`, `SenseVoiceRecognition.swift` | Feed the turn buffer with stamps; new turn-end shape. |
| `crates/model-adapters/src/turn_audio.rs`, `macos_voice_sidecar/process.rs`, `apps/runtime-gateway/src/speaker_audio.rs`, `crates/runtime/src/speaker_stage.rs` | `speech_ms` reported by each source. |
| `docs/voice-sidecar-protocol.md`, `docs/HUMAN-CHECKLIST.md` | The new rule; the hardware section. |

Run Swift tests from the repository root with
`xcrun swift test --package-path platform/macos/voice-sidecar --filter <name>`.

---

### Task 1: The rule as a pure type

**Files:**
- Create: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/PlaybackIntervals.swift`
- Test: `platform/macos/voice-sidecar/Tests/VoiceSidecarCoreTests/PlaybackIntervalsTests.swift`

**Interfaces:**
- Consumes: nothing.
- Produces:

```swift
public let playbackMarginBaseNanoseconds: UInt64 = 100_000_000
public let turnAudioSampleNanoseconds: UInt64 = 62_500

/// When a turn's sent samples were captured, on the uptime clock.
public struct TurnCapture: Equatable, Sendable {
    public let firstSampleNanoseconds: UInt64
    public let lastSampleNanoseconds: UInt64
    /// Leading samples captured before the first window taken for speech.
    public let preRollSamples: Int
    /// Capture time of the earliest sample the next turn can hold.
    public let nextTurnEarliestNanoseconds: UInt64
    public init(firstSampleNanoseconds: UInt64, lastSampleNanoseconds: UInt64,
                preRollSamples: Int, nextTurnEarliestNanoseconds: UInt64)
}

public enum TurnPlaybackVerdict: Equatable, Sendable {
    case clear
    case trimmed(leadingSamples: Int)
    case flagged
}

public struct PlaybackIntervals: Sendable {
    public static let maximumCount = 32
    public init()
    public var count: Int { get }
    public mutating func open(atNanoseconds: UInt64)    // no effect while one is open
    public mutating func close(atNanoseconds: UInt64)   // no effect when none is open
    public func verdict(for capture: TurnCapture, marginNanoseconds: UInt64) -> TurnPlaybackVerdict
    /// The latest end of a closed interval at or before the given time.
    public func latestEnd(atOrBefore nanoseconds: UInt64) -> UInt64?
    public mutating func forget(endedBefore nanoseconds: UInt64, marginNanoseconds: UInt64)
}
```

The rule `verdict` implements, with `M` the margin and
`speechStart = first + preRollSamples * 62_500`:

- An interval *touches* when `start - M < last` and it is open or
  `end + M > first`.
- None touches: `.clear`.
- Any touching interval is open or has `end + M > speechStart`: `.flagged`.
- Otherwise, with `E` the greatest `end + M` among touching intervals:
  `.trimmed(leadingSamples: n)`, `n = ceil((E - first) / 62_500)`, at most
  `preRollSamples`.

`open` at the cap merges the two oldest intervals into one spanning both.
`forget` drops closed intervals with `end + M < nanoseconds`.

- [ ] **Step 1: Write the failing tests.** Use `M = 100_000_000`,
  `first = 10_000_000_000`, `last = 12_000_000_000`, `preRollSamples = 4_800`
  (so `speechStart = 10_300_000_000`) unless stated. `s(x)` below means `x`
  seconds in nanoseconds.

| Test | Intervals | Expect |
|---|---|---|
| `playbackThatEndedBeforeTheMarginIsClear` | `[s(5), s(9.85)]` | `.clear` |
| `playbackEndingExactlyTheMarginBeforeTheFirstSampleIsClear` | `[s(5), s(9.9)]` | `.clear` |
| `playbackEndingInThePreRollTrimsIt` | `[s(5), s(10.0)]` | `.trimmed(leadingSamples: 1_600)` |
| `playbackEndingTheMarginBeforeSpeechTrimsTheWholePreRoll` | `[s(5), s(10.2)]` | `.trimmed(leadingSamples: 4_800)` |
| `playbackReachingSpeechIsFlagged` | `[s(5), s(10.2) + 1]` | `.flagged` |
| `playbackInAPauseInsideTheTurnIsFlagged` | `[s(11), s(11.2)]` | `.flagged` |
| `anOpenIntervalIsFlagged` | open at `s(11.5)` | `.flagged` |
| `playbackStartingWithinTheMarginAfterTheLastSampleIsFlagged` | open at `s(12.05)` | `.flagged` |
| `playbackStartingTheMarginAfterTheLastSampleIsClear` | open at `s(12.1)` | `.clear` |
| `twoIntervalsInThePreRollTrimToTheLaterOne` | `[s(5), s(10.0)]`, `[s(10.05), s(10.15)]` | `.trimmed(leadingSamples: 4_000)` |
| `aTurnThatStartsInAGapAndRunsIntoTheNextIntervalIsFlagged` | `[s(5), s(10.0)]`, `[s(10.5), s(11)]` | `.flagged` |
| `aTurnWithNoPreRollIsFlaggedByAnyTouch` | `preRollSamples = 0`, `[s(5), s(9.95)]` | `.flagged` |
| `timesNearZeroDoNotTrap` | `first = s(0.05)`, `last = s(1)`, `[0, s(0.01)]` | `.trimmed(leadingSamples: 960)` |

  Also:
  - `openingWhileOpenAndClosingWhileClosedChangeNothing`: `open(1)`, `open(2)`,
    `close(3)`, `close(4)` leaves `count == 1` and `latestEnd(atOrBefore: 10) == 3`.
  - `theListIsCappedByMergingTheOldest`: for `i` in `0..<40`, `open(s(i))` then
    `close(s(i) + s(0.5))`; `count == 32`; a capture with `first = s(1.6)`,
    `last = s(1.9)`, `preRollSamples = 0` is `.flagged`.
  - `forgettingDropsOnlyIntervalsThatEndedBeforeTheMargin`: intervals
    `[s(1), s(2)]`, `[s(3), s(4)]`, open at `s(5)`;
    `forget(endedBefore: s(4.05), marginNanoseconds: M)` leaves `count == 2`
    and `latestEnd(atOrBefore: s(10)) == s(4)`.

- [ ] **Step 2: Run them and see them fail.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter PlaybackIntervalsTests`
  Expected: compile failure, `PlaybackIntervals` not found.

- [ ] **Step 3: Implement the file** to the interface and rule above.

- [ ] **Step 4: Run the tests.** Expected: all pass.

- [ ] **Step 5: Commit.** `feat(sidecar): playback intervals and the capture-clock overlap rule`

---

### Task 2: Capture stamps from the tap to the turn buffer

**Files:**
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/VoiceProcessingEngine.swift` (`CapturePCMEvent`, `CapturePCMBufferRing.Slot`, `copyFromTap`, `drain`, `CaptureBufferPump.enqueue`)
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/VoiceProcessingAudioProcessor.swift` (`consumeCaptureEvent`, `process`)
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/TurnAudioProcessor.swift` (`append`, state)
- Modify: `WhisperKitRecognition.swift` (the `startRecordingLive` feed near line 1307), `SenseVoiceRecognition.swift` (near line 391)
- Test: `Tests/VoiceSidecarMacOSTests/VoiceProcessingEngineTests.swift`, new `Tests/VoiceSidecarMacOSTests/TurnAudioCaptureTimeTests.swift`

**Interfaces:**
- Consumes: `turnAudioSampleNanoseconds` (Task 1).
- Produces:

```swift
// VoiceProcessingEngine.swift
public enum CapturePCMEvent { case buffer(AVAudioPCMBuffer, arrivedAtNanoseconds: UInt64); case discontinuity }
// CapturePCMBufferRing
public func copyFromTap(_ source: AVAudioPCMBuffer, arrivedAtNanoseconds: UInt64) -> CaptureRingPushResult

// VoiceProcessingAudioProcessor.swift
public typealias StampedSamplesHandler = @Sendable (_ samples: [Float], _ arrivedAtNanoseconds: UInt64) -> Void
public func setStampedSamplesHandler(_ handler: StampedSamplesHandler?)

// TurnAudioProcessor.swift
func append(_ samples: [Float], arrivedAtNanoseconds: UInt64 = DispatchTime.now().uptimeNanoseconds)
/// Nil for a position not yet captured or no longer held.
func captureNanoseconds(ofPosition position: UInt64) -> UInt64?
```

Decisions:
- `CaptureBufferPump.enqueue` reads the clock as its first statement, in the
  tap callback, and passes it to `copyFromTap`, which stores it in the slot
  before the write sequence advances. `drain` hands it on with the buffer.
- `VoiceProcessingAudioProcessor.process` calls the stamped-samples handler
  exactly where it calls the recording callback today (after the state lock,
  before the voice-window handlers), with the converted samples and the
  buffer's stamp. The resampler's own delay is ignored.
- Both backends pass `callback: nil` to `audioProcessor.startRecordingLive` and
  feed the turn buffer from the stamped-samples handler instead:
  `turnAudioProcessor.append(samples, arrivedAtNanoseconds: stamp)`. Clear the
  handler wherever the backend clears its other handlers on stop.
- `TurnAudioProcessor` keeps one `(endPosition, arrivedAtNanoseconds)` pair per
  appended chunk, for every position still held by the turn buffer, the
  pre-roll or the transition samples, and drops older pairs on append and on
  purge. `captureNanoseconds(ofPosition: p)` finds the chunk with the smallest
  `endPosition > p` and returns
  `arrivedAt - (endPosition - p) * 62_500`, saturating at zero.

- [ ] **Step 1: Write the failing ring test** in `VoiceProcessingEngineTests.swift`:
  `theCaptureRingCarriesEachBuffersArrivalTime`: push two buffers with
  `arrivedAtNanoseconds: 111` and `222`; `drain` yields
  `.buffer(_, arrivedAtNanoseconds: 111)` then `222`, in order.

- [ ] **Step 2: Write the failing turn-buffer tests** in
  `TurnAudioCaptureTimeTests.swift`, with `TurnAudioProcessor()` (pre-roll
  4,800 samples) and `s(x)` as in Task 1:

  - `aSamplesCaptureTimeIsItsBuffersArrivalLessTheSamplesAfterIt`: after
    `startRecordingLive`, `append` 1,600 samples at `s(1.0)` then 800 at
    `s(1.05)`. Position 0 is `s(0.9)`; 1,599 is `s(1.0) - 62_500`; 1,600 is
    `s(1.0)`; 2,399 is `s(1.05) - 62_500`; 2,400 is `nil`.
  - `capturePositionsOlderThanThePreRollAreForgotten`: without recording,
    append ten chunks of 1,600 at `s(1.0), s(1.1), ...`. Position 11,199 is
    `nil`; position 11,200 is `s(1.6)` (the eighth chunk ends at 12,800 and
    arrived at `s(1.7)`).
  - `captureTimesSurviveAPurge`: `startRecordingLive`, append five chunks of
    1,600, `purgeAudioSamples(keepingLast: 1_600)`. Position 3,199 is `nil`;
    3,200 is not.
  - `captureTimesCoverTransitionSamples`: append 4,800, `beginTransition()`,
    append 3,200, `startRecordingLive`; the capture time of the turn buffer's
    first held position is not `nil`.
  - `captureTimesStayRightAfterTheProcessorIsReset`: append 1,600 at `s(1.0)`,
    `reset()`, `startRecordingLive`, append 1,600 at `s(50.0)`; position 0 is
    `s(49.9)`.

- [ ] **Step 3: Run them and see them fail.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter "theCaptureRingCarries|TurnAudioCaptureTimeTests"`
  Expected: compile failure on the new signatures.

- [ ] **Step 4: Implement** the stamp path. Update every existing caller and
  test of `CapturePCMEvent.buffer`, `copyFromTap` and `consumeCaptureEvent`
  to the new shapes (find them with
  `grep -rn "copyFromTap\|\.buffer(\|consumeCaptureEvent" platform/macos/voice-sidecar`).

- [ ] **Step 5: Run the whole sidecar suite.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar`
  Expected: all pass, the same count as before plus the new tests. Behaviour of
  the playback flag has not changed yet.

- [ ] **Step 6: Commit.** `feat(sidecar): stamp capture buffers and keep capture times in the turn buffer`

---

### Task 3: The session decides the flag from capture times

**Files:**
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/SidecarSession.swift`
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/TurnAudioSnapshot.swift` (delete `captureBufferingAllowanceMilliseconds`)
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/TurnAudioProcessor.swift` (`turnEnd`)
- Modify: `WhisperKitRecognition.swift` (turn end near 1481-1498), `SenseVoiceRecognition.swift` (near 521-528 and 596-603)
- Modify: `docs/voice-sidecar-protocol.md` (the section "When the sidecar sends it")
- Test: `Tests/VoiceSidecarCoreTests/SidecarSessionTests.swift`, `Tests/VoiceSidecarCoreTests/Fakes.swift`, `Tests/VoiceSidecarMacOSTests/TurnAudioSpanTests.swift`

**Interfaces:**
- Consumes: `PlaybackIntervals`, `TurnCapture`, `TurnPlaybackVerdict`,
  `playbackMarginBaseNanoseconds` (Task 1); `captureNanoseconds(ofPosition:)` (Task 2).
- Produces:

```swift
public struct RecognitionTurnEnd: Equatable, Sendable {
    public let samples: ContiguousArray<Float>
    /// Nil exactly when `samples` is empty.
    public let capture: TurnCapture?
    public let discontinuities: UInt64
    public init(samples: ContiguousArray<Float>, capture: TurnCapture?, discontinuities: UInt64)
}

// SidecarSession
public init(
    audioService: any SidecarAudioService,
    recognitionService: any SidecarRecognitionService,
    playbackService: any SidecarPlaybackService,
    eventSink: any SidecarEventSink,
    clock: @escaping @Sendable () -> UInt64 = { DispatchTime.now().uptimeNanoseconds }
)

// TurnAudioProcessor
func turnEnd(configuration: SidecarConfiguration, discontinuities: UInt64) -> RecognitionTurnEnd
```

`RecognitionTurnEnd`'s description and mirror keep printing `sampleCount`,
never samples.

Decisions:
- **Intervals.** The session opens an interval when `handleMedia` enqueues into
  an empty `playbackBuffer`, before `playbackService.enqueue`. It closes one in
  `playbackRendered` when `markRenderedThrough` leaves the buffer empty. At both
  flush sites (the barge-in flush and the control-frame flush) it closes one
  only after `playbackService.flush` has returned, and only if the buffer is
  empty then.
- **Turn end.** After the discontinuity check, the session replaces the turn
  with a fresh one. With a final, a non-nil `capture` and samples, it takes
  `verdict(for:marginNanoseconds:)`: `.clear` sends the samples unflagged;
  `.trimmed(n)` drops the first `n` and sends the rest unflagged, or nothing if
  none remain; `.flagged` sends all of them with the flag. Then it calls
  `forget(endedBefore: capture.nextTurnEarliestNanoseconds, ...)`.
- **Margin.** A stored `playbackMarginNanoseconds`, `playbackMarginBaseNanoseconds`
  in this task. Task 4 adds the reported latency.
- **Turn buffer.** `turnEnd` builds `TurnCapture` from the cut range:
  first and last sample times from `captureNanoseconds(ofPosition:)`;
  `preRollSamples` is the count of range samples before position
  `firstSpeechStart - thresholdSamples`, zero when the range starts later;
  `nextTurnEarliestNanoseconds` is the capture time of the oldest pre-roll
  sample at the call. If any of those times is `nil`, it returns empty samples
  and a nil capture.
- **Deleted, with every use:** `latestOverlapMilliseconds`,
  `latestSpeechStartMilliseconds`, `windowsSincePlayback`,
  `latestPlaybackWindowMilliseconds`, `turnAudioLeadWindows`,
  `markPlaybackOverlap`, the `startsOverPlayback` logic in `sendVoiceActivity`,
  the playback bookkeeping at the top of `processBargeIn` (the gate below it
  stays), `VoiceTurn.playbackOverlap`, `.speechStarted`,
  `.pausePlaybackMilliseconds`, `nextTurnFromMilliseconds`, the `atMilliseconds`
  parameter of `turnEnd`, and `captureBufferingAllowanceMilliseconds`.
  `dropTurnForRecognitionRestart` keeps only `turn = VoiceTurn()`.

- [ ] **Step 1: Add a manual clock to `Fakes.swift`.**
  `final class ManualClock: @unchecked Sendable` with `func set(_ nanoseconds: UInt64)`
  and `var read: @Sendable () -> UInt64`, lock-protected.

- [ ] **Step 2: Rewrite the session's playback-flag tests.** In
  `SidecarSessionTests.swift`, delete the tests from `playbackDuringSpeechMarksTheTurn`
  through `playbackBeforeACapturePauseMarksOnlyTheFirstTurnAfterIt`, plus
  `aStaleTurnEndDropsTheFinalsThatPrecededItButKeepsTheOverlap` and
  `overlapAfterADiscontinuitySurvivesAStaleTurnEnd`. They encode window
  counting and carry-over, which no longer exist. Keep and adapt to the new
  initialisers: `versionTwoSessionSendsTurnAudioAfterTheTurnsFinals`,
  `versionOneSessionNeverSendsTurnAudio`, `aTurnWithoutAFinalSendsNoTurnAudio`,
  `aJoinedTurnReportsItsFinalSegmentCount`, `aCaptureDiscontinuityDropsTheTurn`,
  `aTurnEndFromBeforeADiscontinuitySendsNothing`,
  `onlyAVersionTwoSessionAsksForTurnAudio`. Keep the stale-turn-end assertion
  that the dropped turn's finals count for no later turn, as
  `aStaleTurnEndDropsTheFinalsThatPrecededIt`.

  Add, each in a version 2 session with a `ManualClock`, a reply of one frame
  enqueued at clock `s(5)` and rendered at the stated time, one final, and a
  turn end of 32,000 ramp samples (`samples[i] = Float(i) / 32_000`) with
  `first = s(10)`, `last = s(12)`, `preRollSamples = 4_800` unless stated:

  | Test | Playback | Expect on the `TurnAudio` frame |
  |---|---|---|
  | `playbackThatEndedBeforeTheMarginLeavesTheTurnUnmarked` | rendered at `s(9.85)` | 32,000 samples, unflagged |
  | `playbackThatEndedInThePreRollTrimsItAndLeavesTheTurnUnmarked` | rendered at `s(10.0)` | 30,400 samples, unflagged, first sample is the PCM of ramp index 1,600 |
  | `playbackReachingIntoSpeechMarksTheTurn` | rendered at `s(10.5)` | 32,000 samples, flagged |
  | `playbackInAPauseInsideTheTurnMarksIt` | enqueued `s(11)`, rendered `s(11.2)` | flagged |
  | `playbackStillActiveAtTheTurnEndMarksIt` | never rendered | flagged |
  | `aBargeInMarksTheTurn` | barge-in flush at `s(10.6)` | flagged |
  | `aTurnAfterAShortTurnAndAReplyIsUnmarked` | first turn of 6,400 samples, `first = s(1)`, `last = s(1.4)`, ended before the reply; reply `s(2)` to `s(4)`; second turn as default | both unflagged |
  | `processingDelayChangesNoFlag` | reply `s(5)` to `s(9.85)`; publish the turn's voice windows and speech start while a *second* reply is active (enqueued at `s(13)`), then the turn end | unflagged |
  | `aTurnWhoseSamplesAreAllTrimmedSendsNothing` | `preRollSamples = 32_000`, rendered at `s(11.9)` | no `TurnAudio` frame |
  | `aTurnWhoseCaptureTimeIsUnknownSendsNothing` | turn end with empty samples and nil capture | no `TurnAudio` frame |
  | `aTurnCapturedAfterAPauseIsJudgedOnItsOwnSamples` | reply `s(5)` to `s(7)`, pause and resume capture, turn as default | unflagged |

  And two that need a controllable playback service (`ControllablePlaybackService`
  in `Fakes.swift` already suspends `flush`):

  - `aFlushClosesItsIntervalOnlyAfterThePlaybackServiceHasFlushed`: enqueue at
    `s(5)`; start a control flush at `s(9)` and hold the service's `flush`;
    advance the clock to `s(10.4)`; release the flush. A turn with the default
    capture is flagged (the interval closed at `s(10.4)`, not `s(9)`).
  - `aStaleRenderedAcknowledgementDoesNotCloseALaterInterval`: reply A enqueued
    at `s(5)` and flushed at `s(6)`; reply B (a later generation) enqueued at
    `s(9)`; a rendered acknowledgement for A's frame arrives at `s(9.5)`; B is
    never rendered. The default turn is flagged.

- [ ] **Step 3: Update `TurnAudioSpanTests.swift`.** Its harness drives a real
  `TurnAudioProcessor` and session; give it a `ManualClock` shared by the
  session and by the stamps it passes to `append`. Adapt the four existing
  tests, keeping their intent, and add:

  - `thePreRollCountIsTheSamplesBeforeTheFirstSpeechWindow`: at a 200 ms
    threshold, a turn after long silence has `capture.preRollSamples == 4_800`.
  - `playbackOverOnlyTheUnsentStartOfALongTurnLeavesItUnmarked`: a reply
    during the first second of a twelve-second turn; the frame holds 160,000
    samples, unflagged, and the turn end's `capture.preRollSamples == 0`.
  - `anAnswerStraightAfterTheReplyIsTrimmedAndUnmarked`: speech whose first
    speech window begins 150 ms after the reply was rendered; the frame is
    unflagged and shorter than the untrimmed span by the trimmed count.

- [ ] **Step 4: Run and see them fail.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter "SidecarSessionTests|TurnAudioSpanTests"`
  Expected: compile failure on `RecognitionTurnEnd(samples:capture:discontinuities:)` and `clock:`.

- [ ] **Step 5: Implement** the session, the turn buffer's `turnEnd`, and both
  backends' call sites (`capture: nil` at the discontinuity sites). Remove
  everything on the deleted list; `grep -rn "nextTurnFrom\|windowsSincePlayback\|captureBufferingAllowance\|pausePlayback\|latestOverlap" platform/macos/voice-sidecar`
  must print nothing.

- [ ] **Step 6: Rewrite the protocol document.** In
  `docs/voice-sidecar-protocol.md`, replace the paragraphs from "The playback
  flag is set when" through "that reached the session before its end." with the
  new rule: one clock for capture and playback; the three outcomes; the margin
  as 100 ms plus reported device latency; that the samples can begin later than
  the pre-roll when the reply ended inside it; that nothing carries between
  turns. State the rule only, in the document's own voice.

- [ ] **Step 7: Run the whole sidecar suite.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar`
  Expected: all pass. Record the test count in the report.

- [ ] **Step 8: Commit.** `fix(sidecar): decide the playback flag from capture times`

---

### Task 4: The margin includes reported device latency

**Files:**
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/SidecarSession.swift`
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/VoiceProcessingEngine.swift`
- Test: `Tests/VoiceSidecarCoreTests/SidecarSessionTests.swift`, `Tests/VoiceSidecarCoreTests/Fakes.swift`, `Tests/VoiceSidecarMacOSTests/VoiceProcessingEngineTests.swift`

**Interfaces:**
- Consumes: the session's `playbackMarginNanoseconds` (Task 3).
- Produces:

```swift
public struct ReportedAudioLatency: Equatable, Sendable {
    public let inputNanoseconds: UInt64
    public let outputNanoseconds: UInt64
    public init(inputNanoseconds: UInt64, outputNanoseconds: UInt64)
}
public protocol SidecarAudioLatencyProviding: Sendable {
    func reportedAudioLatency() async -> ReportedAudioLatency
}
// VoiceProcessingEngine: SidecarAudioLatencyProviding
static func latencyNanoseconds(_ seconds: TimeInterval) -> UInt64
```

Decisions:
- The session asks its audio service, when it conforms, once, straight after
  `audioService.start` succeeds, and sets the margin to
  `100 ms + input + output`, saturating. A service that does not conform leaves
  the margin at 100 ms. A device change ends the session (the engine reports
  `audioDeviceUnavailable`), so the figures cannot go stale.
- The engine reads `engine.inputNode.presentationLatency` and
  `engine.outputNode.presentationLatency` (`AVAudioIONode`). A negative,
  NaN or infinite value counts as zero.

- [ ] **Step 1: Write the failing tests.**
  - `latencyInSecondsBecomesNanoseconds`: `latencyNanoseconds(0.0213) == 21_300_000`;
    `-1`, `.nan` and `.infinity` give `0`.
  - Add `LatencyReportingAudioService` to `Fakes.swift` (a `SidecarAudioService`
    that also reports a fixed `ReportedAudioLatency`).
  - `theMarginAddsTheReportedLatency`: with 150 ms input and 120 ms output
    reported the margin is 370 ms. A reply rendered at `s(9.85)` and the
    default turn of Task 3 give `E = s(10.22)`, so 3,520 samples are trimmed:
    assert an unflagged frame of 28,480 samples.
  - `aServiceThatReportsNoLatencyKeepsTheBaseMargin`: the same playback with
    the plain recording service gives 32,000 samples, unflagged.

- [ ] **Step 2: Run and see them fail.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter "latencyInSeconds|theMarginAdds|aServiceThatReportsNoLatency"`

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run the whole sidecar suite.** Expected: all pass.

- [ ] **Step 5: Add one sentence to `docs/voice-sidecar-protocol.md`** saying
  where the latency figures come from and that they are read once per session.

- [ ] **Step 6: Commit.** `feat(sidecar): add reported device latency to the playback margin`

---

### Task 5: Each audio source reports its speech duration

Independent of Tasks 1 to 4; it can run beside them.

**Files:**
- Modify: `crates/model-adapters/src/turn_audio.rs` (`CapturedTurnAudio`, its `Debug`)
- Modify: `crates/model-adapters/src/macos_voice_sidecar/process.rs` (`captured_turn_audio`, near line 1637)
- Modify: `apps/runtime-gateway/src/speaker_audio.rs` (`MediaTurnAudio::turn_audio`, `GatewayTurnAudio::turn_audio`)
- Modify: `crates/runtime/src/speaker_stage.rs` (`TurnAudio`, and the `speech_ms` computed near line 176)
- Modify: `crates/runtime/tests/support/speaker_fakes.rs` (`FakeAudio`), and every other constructor (`grep -rn "TurnAudio {" crates apps`)
- Test: `crates/runtime/tests/speaker_stage.rs`
- Modify: `docs/voice-sidecar-protocol.md`

**Interfaces:**
- Produces: `CapturedTurnAudio.speech_ms: u32` and `TurnAudio.speech_ms: u32`,
  "how long the person spoke in this audio, by the source's own reckoning".
  In `process.rs`: `const SIDECAR_NON_SPEECH_MS: u32 = 400;` (the 300 ms
  pre-roll and the 100 ms window that closes the speech).

Decisions:
- Sidecar source: `speech_ms = (samples * 1000 / 16_000).saturating_sub(400)`.
- Media-bridge source: `speech_ms = samples * 1000 / 16_000` of the resampled
  audio, as today.
- The stage passes the source's value to the engine and no longer derives one
  from the sample count.
- `CapturedTurnAudio`'s `Debug` prints `speech_ms`; it still prints no samples.

- [ ] **Step 1: Write the failing tests.**
  - In `process.rs` tests: `a_sidecar_turn_reports_speech_without_its_pre_roll_and_closing_window`:
    a frame of 32,000 samples gives `speech_ms == 1_600`; a frame of 4,800
    samples gives `speech_ms == 0`.
  - In `speaker_audio.rs` tests: extend
    `an_utterance_inside_the_buffer_comes_back_at_sixteen_kilohertz` to assert
    `speech_ms` equals `samples.len() * 1000 / 16_000`.
  - `FakeAudio` builds its samples as `speech_ms * 16` today. Add
    `speak_with_audio_ms(segment_id, voice, speech_ms, audio_ms)` so the audio
    can be longer than the speech it reports; `speak` keeps both equal.
  - In `crates/runtime/tests/speaker_stage.rs`:
    `a_turn_whose_source_reports_too_little_speech_adds_no_sample`: 2,000 ms of
    audio reporting `speech_ms = 1_400`, against `min_sample_ms = 1_500`, adds
    no sample for a confirmed speaker; the same audio reporting
    `speech_ms = 1_500` adds one.

- [ ] **Step 2: Run and see them fail.**
  Run: `cargo test -p conversation-model-adapters --locked a_sidecar_turn_reports_speech` and
  `cargo test -p conversation-runtime --locked a_turn_whose_source_reports_too_little_speech`.
  Expected: compile failure, no field `speech_ms`.

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets --locked -- -D warnings` and
  `cargo test --workspace --locked`. Expected: all pass.

- [ ] **Step 5: Add to `docs/voice-sidecar-protocol.md`**, under "Audio covers
  exactly the turn's words", that the gateway counts a sidecar turn's speech as
  its audio less 400 ms, and why.

- [ ] **Step 6: Commit.** `fix(speaker): count a turn's speech without its pre-roll and closing window`

---

### Task 6: A hardware check a person can run

**Files:**
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/SidecarSession.swift`
- Modify: `platform/macos/voice-sidecar/Tests/VoiceSidecarMacOSTests/HardwareAcceptanceTests.swift`
- Modify: `docs/HUMAN-CHECKLIST.md`
- Test: `Tests/VoiceSidecarCoreTests/SidecarSessionTests.swift`

**Interfaces:**
- Consumes: Tasks 3 and 4.
- Produces:

```swift
/// What the session decided for one sent turn. It holds no audio.
public struct TurnPlaybackReport: Equatable, Sendable {
    public let sampleCount: Int
    public let playbackOverlap: Bool
    public let trimmedSamples: Int
    /// From the latest playback end at or before the first speech sample to
    /// that sample; nil when no playback ended before it.
    public let sinceLastPlaybackEndNanoseconds: UInt64?
    public let marginNanoseconds: UInt64
    public let latency: ReportedAudioLatency
}
// SidecarSession
public func setTurnPlaybackReportHandler(_ handler: (@Sendable (TurnPlaybackReport) -> Void)?)

// HardwareAcceptanceTests.swift
func playbackFlagCheckLine(_ report: TurnPlaybackReport) -> String
```

Decisions:
- The handler is called once for every `TurnAudio` frame the session sends,
  after the frame is sent. No handler, no cost.
- The line, exactly, in whole milliseconds rounded down:
  `turn-audio samples=<n> flagged=<true|false> trimmed=<n> since_playback_ms=<n|none> margin_ms=<n> input_latency_ms=<n> output_latency_ms=<n>`
- The test is `optInPlaybackFlagHardwareCheck`. It returns at once unless both
  `CONVERSATION_RUN_HARDWARE_ACCEPTANCE=1` and
  `CONVERSATION_PLAYBACK_FLAG_CHECK=1` are set, so the existing smoke test does
  not start waiting for a person. It takes the model path from
  `CONVERSATION_WHISPERKIT_MODEL_PATH` as the smoke test does.
- It wires the real engine, audio processor, playback and one recognition
  backend to a version 2 `SidecarSession` the way
  `Sources/ConversationVoiceSidecar/main.swift` does, with an in-memory event
  sink. For each of three rounds it plays a 1.5 second 440 Hz tone as the
  reply, then waits up to 30 seconds for one report and prints its line, or
  `turn-audio none`. It asserts nothing about what the person did, and it
  always stops the session.

- [ ] **Step 1: Write the failing tests.**
  - `aSentTurnIsReportedWithoutItsAudio` (session): with the trimmed case of
    Task 3 (reply rendered at `s(10.0)`), the handler receives
    `TurnPlaybackReport(sampleCount: 30_400, playbackOverlap: false, trimmedSamples: 1_600, sinceLastPlaybackEndNanoseconds: 300_000_000, marginNanoseconds: 100_000_000, latency: ReportedAudioLatency(inputNanoseconds: 0, outputNanoseconds: 0))`.
  - `aTurnWithNoPlaybackBeforeItReportsNoGap` (session): no reply;
    `sinceLastPlaybackEndNanoseconds == nil`, `trimmedSamples == 0`.
  - `thePlaybackFlagCheckLineHoldsOnlyCounts`: the report above formats as
    `turn-audio samples=30400 flagged=false trimmed=1600 since_playback_ms=300 margin_ms=100 input_latency_ms=0 output_latency_ms=0`;
    a nil gap prints `since_playback_ms=none`.

- [ ] **Step 2: Run and see them fail.**
  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter "aSentTurnIsReported|aTurnWithNoPlaybackBefore|thePlaybackFlagCheckLine"`

- [ ] **Step 3: Implement** the report, the handler, the line and the opt-in test.

- [ ] **Step 4: Run the whole sidecar suite** without the switches.
  Expected: all pass; the hardware check returns at once. Do not run it with
  the switches: that step belongs to a person.

- [ ] **Step 5: Update `docs/HUMAN-CHECKLIST.md`.**
  - Add section 9, "The playback flag on real hardware", stated as not yet
    performed. It gives the command with both switches and the model path
    variable, to be run once on the built-in microphone and speaker and once
    on a wireless headset, and three things to do, one per round: answer
    straight after the tone ends; answer after a clear pause; start speaking
    before the tone ends. It says what to read from the lines: the first two
    rounds print `flagged=false`, the first with `since_playback_ms` near
    `margin_ms` and possibly a non-zero `trimmed`; the third prints
    `flagged=true`. It says to write down the three lines and the device used.
  - In section 8: say it is blocked on the embedding model of plan 3 as well as
    on the record of turn-audio arrival, and replace the instruction to wait at
    least two seconds before speaking with the new rule (a turn is flagged only
    when the reply was still audible while its audio was being captured). Fix
    the sentence that describes the 1.3 second lead in the same section.

- [ ] **Step 6: Commit.** `test(sidecar): an opt-in hardware check of the playback flag and margin`

---

### Task 7: Gates

- [ ] **Step 1:** Run every gate in Global Constraints, serially, on the
  branch head, with a clean tree before and after.
- [ ] **Step 2:** Check the branch diff: no line added with an absolute home
  path (`git diff main...HEAD | grep -E '^\+' | grep -cE '/(Users|home)/[A-Za-z0-9_]+/'` prints 0),
  no `Co-Authored-By` in any commit message, no file under `docs/` that names a
  person's observation as made.
- [ ] **Step 3:** Report the result of each gate with its exit code and test
  counts. The branch is not merged and not pushed.
