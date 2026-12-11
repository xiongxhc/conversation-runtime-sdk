# Device-Adaptive Speech Detection Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let the voice sidecar detect speech on a microphone whose levels
differ from the MacBook's, by setting the speech level from the microphone's
own floor, without changing anything on the MacBook's own microphone.

**Architecture:** A value type in `VoiceSidecarCore` keeps the levels of recent
tenths in which no segment is open and derives the speech level from their
median, between 0.01 and today's 0.04. A thin type in `VoiceSidecarMacOS`
measures each 100 ms window as the present detector does and asks it. Both
recognition backends use that type in place of their fixed `EnergyVAD`. One
env-gated diagnostic serves both.

**Tech Stack:** Swift 6 (`platform/macos/voice-sidecar`, Swift Testing,
WhisperKit's `AudioProcessor`).

**Spec:** `docs/superpowers/specs/2026-12-11-device-adaptive-speech-detection-design.md`

## Global Constraints

- The speech level is `0.01 + 15 × floor`, held between 0.01 and 0.04. It never
  exceeds 0.04.
- The floor is the median of the levels of the last 300 tenths in which no
  segment is open. Until 20 such tenths have been seen in a session the speech
  level is 0.04.
- A window is speech when its level is strictly above the speech level, the
  comparison WhisperKit's `EnergyVAD` makes today (`$0 > energyThreshold`).
- A window's level is `AudioProcessor.calculateAverageEnergy(of:)`, the RMS
  `EnergyVAD` computes today.
- `RecognitionSpeechGate`, `FinalSilenceWait`, `BargeInGate` and their tests do
  not change. A segment still ends at the first tenth that is not speech.
- No new configuration key, no sidecar protocol change, no gateway change.
  `voiceWindow` events keep their shape.
- The constants are named, each with its reason in a comment. The August
  calibration comment now in `WhisperKitRecognition.swift` (quiet-room RMS
  0.004 to 0.028, near-mic speech peaks 0.05 to 0.13, AGC disabled) moves to
  the new type.
- Traces, logs, test output and the diagnostic are content-free: numbers and
  flags, never samples or words.
- No personal settings or absolute home-directory paths in the repository.
- Human observations are never fabricated: the hardware step is written as not
  yet performed.
- If an existing test fails because detection changed, do not weaken it and do
  not change a constant to make it pass. Report the test and the old and new
  numbers. An assertion may be updated only where the test's stated intent
  still holds, and every such update is listed in the task report.
- Commits carry no `Co-Authored-By` line. Nothing is merged or pushed by this
  plan.
- Work happens on branch `fix/device-adaptive-speech-level` in worktree
  `.worktrees/device-adaptive-speech-level`. The spec and this plan are
  untracked in the main checkout; move both into the worktree and commit them
  as the branch's first commit (`docs: device-adaptive speech detection design
  and plan`).
- Gate for each task, run in the foreground:
  `xcrun swift test --package-path platform/macos/voice-sidecar`.
  Before the branch is called done the controller runs every gate in
  `AGENTS.md`.

## Review Focus

- A window with no samples, or whose samples are not finite, is not speech, is
  not recorded in the history, and traps nothing. (Tests in Tasks 1 and 2.)
- After a capture discontinuity or a new `start`, no level from before it
  affects the speech level; it is 0.04 again until 20 closed tenths are seen.
  (Reset test in Task 2; the two call sites are read by the reviewer.)
- The companion's own speech returning through the speakers on an open
  microphone raises closed-tenth levels; the speech level must stay 0.04.
  (Test in Task 1.)
- A history of more than 300 tenths: only the last 300 count, and memory does
  not grow. (Test in Task 1.)
- `VOICE_VAD_DIAG_PATH` naming a file that does not exist or cannot be
  written: nothing is written, nothing fails. (Test in Task 2.)

---

### Task 1: The adaptive speech level

**Files:**
- Create: `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/AdaptiveSpeechLevel.swift`
- Test: `platform/macos/voice-sidecar/Tests/VoiceSidecarCoreTests/AdaptiveSpeechLevelTests.swift`

**Interfaces:**
- Consumes: nothing.
- Produces:

  ```swift
  public struct AdaptiveSpeechLevel: Equatable, Sendable {
      public static let highestSpeechLevel: Float = 0.04
      public static let lowestSpeechLevel: Float = 0.01
      public static let floorFactor: Float = 15
      public static let historyTenths = 300
      public static let warmUpTenths = 20
      public init()
      /// The level a tenth must exceed to count as speech now.
      public var speechLevel: Float { get }
      /// `level > speechLevel`; false for a level that is not finite.
      public func isSpeech(level: Float) -> Bool
      /// Records one tenth in which no segment is open. A level that is not
      /// finite or is negative is ignored.
      public mutating func recordClosedTenth(level: Float)
      public mutating func reset()
  }
  ```

- [ ] **Step 1: Write the failing tests** in `AdaptiveSpeechLevelTests.swift`
  (Swift Testing, as `BargeInGateTests.swift` does). Levels are compared with a
  tolerance of `1e-6`. Noise is generated by a fixed-seed linear congruential
  generator in the test file, uniform in 0.004...0.028.

  - `warmUpHoldsTodaysLevel`: a new value has `speechLevel == 0.04`; after 19
    `recordClosedTenth(level: 0)` it is still 0.04; after the 20th it is 0.01.
  - `aSilentFloorGivesTheLowestLevel`: after 20 zeros, `isSpeech(level: 0.011)`
    is true and `isSpeech(level: 0.01)` is false.
  - `theLevelRisesWithTheFloorAndStopsAtTodays`: 20 tenths of 0.001 give 0.025;
    of 0.002 give 0.04; of 0.004 give 0.04; of 0.5 give 0.04.
  - `anOpenMicrophoneBehavesAsToday`: recording 600 noise tenths, `speechLevel`
    is 0.04 after every one; then `isSpeech(level: 0.05)` is true and
    `isSpeech(level: 0.028)` is false.
  - `aGatedMicrophoneIsDetected`: after 30 zeros, each of 0.012, 0.02, 0.035
    and 0.09 is speech.
  - `quietSpeechAndEchoNeverPushPastTodaysLevel`: recording 1,000 tenths
    alternating 0.03 and 0.2, `speechLevel` is never above 0.04.
  - `silenceThenNoiseReturnsToTodaysLevelAfter150Tenths`: 200 zeros, then
    noise tenths one at a time: after the 149th the level is 0.01, after the
    150th it is 0.04.
  - `onlyTheLast300TenthsCount`: 300 zeros then 300 tenths of 0.005 give 0.04.
  - `resetClearsTheHistory`: after 20 zeros and `reset()`, the level is 0.04,
    and it takes 20 more closed tenths to move.
  - `levelsThatAreNotFiniteAreIgnored`: `isSpeech(level: .nan)` and
    `isSpeech(level: .infinity)` are false; after 19 zeros,
    `recordClosedTenth` with `.nan`, `.infinity` and `-1` leaves the level at
    0.04, and one more zero makes it 0.01.

- [ ] **Step 2: Run them and see them fail**

  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter AdaptiveSpeechLevel`
  Expected: build error, `AdaptiveSpeechLevel` not found.

- [ ] **Step 3: Implement `AdaptiveSpeechLevel`**

  The history is a fixed-size ring of the last 300 recorded levels. The floor
  is the element at index `count / 2` of the sorted history, so the floor is 0
  exactly when more than half the history is 0. `speechLevel` is 0.04 while
  fewer than 20 levels are held, otherwise
  `min(0.04, max(0.01, 0.01 + 15 × floor))`. Put the calibration reasoning from
  `WhisperKitRecognition.swift` lines 1071 to 1075 and the reason for each
  constant in the type's comments (the spec's "Decisions on the how" gives the
  reasons).

- [ ] **Step 4: Run the tests and see them pass**

  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter AdaptiveSpeechLevel`
  Expected: all ten pass.

- [ ] **Step 5: Commit**

  ```bash
  git add platform/macos/voice-sidecar/Sources/VoiceSidecarCore/AdaptiveSpeechLevel.swift \
          platform/macos/voice-sidecar/Tests/VoiceSidecarCoreTests/AdaptiveSpeechLevelTests.swift
  git commit -m "feat(sidecar): a speech level that follows the microphone's floor"
  ```

### Task 2: Both backends use it, with one diagnostic

**Files:**
- Create: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/VoiceWindowSpeech.swift`
- Create: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/VoiceWindowDiagnostic.swift`
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/WhisperKitRecognition.swift`
  (the `vad` constant and its comment near line 1071, `start` near line 1240,
  the discontinuity near line 1554, the temporary diagnostic near lines 1575
  to 1595, `processVoiceWindow` near line 1597)
- Modify: `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/SenseVoiceRecognition.swift`
  (the `vad` constant near line 177, `start` near line 299, the discontinuity
  near line 588, `processVoiceWindow` near line 617)
- Modify: `docs/HUMAN-CHECKLIST.md`, `docs/architecture.md` (the sentence that
  says the windows "use a fixed `0.04` RMS threshold"), `AGENTS.md` (one row in
  "Already built")
- Test: `platform/macos/voice-sidecar/Tests/VoiceSidecarMacOSTests/VoiceWindowSpeechTests.swift`

**Interfaces:**
- Consumes: `AdaptiveSpeechLevel` from Task 1.
- Produces:

  ```swift
  struct VoiceWindowSpeech: Sendable {
      struct Decision: Equatable, Sendable {
          let level: Float        // the window's RMS; 0 for an empty window
          let speechLevel: Float  // the level in use for this window
          let isSpeech: Bool
      }
      init()
      /// Decides one 100 ms window before the speech gate sees it.
      mutating func decide(_ window: [Float]) -> Decision
      /// Call once after the speech gate observed that window.
      mutating func gateObserved(segmentOpen: Bool)
      mutating func reset()
  }

  enum VoiceWindowDiagnostic {
      /// "win,<ms>,<level>,<speechLevel>,<true|false>,<none|started|continued|ended>",
      /// levels with four decimals.
      static func line(
          atMilliseconds: UInt64,
          decision: VoiceWindowSpeech.Decision,
          transition: RecognitionSpeechTransition
      ) -> String
      /// Appends `line` and a newline to the file at `path` if it exists and
      /// can be opened for writing; otherwise does nothing.
      static func append(_ line: String, toFileAt path: String)
      /// `append` to the file `VOICE_VAD_DIAG_PATH` names, when it is set.
      static func log(
          atMilliseconds: UInt64,
          decision: VoiceWindowSpeech.Decision,
          transition: RecognitionSpeechTransition
      )
  }
  ```

- [ ] **Step 1: Write the failing tests** in `VoiceWindowSpeechTests.swift`.
  Windows are 1,600 samples generated in the test (a fixed-seed generator
  scaled to a chosen RMS).

  - `aNewDetectorFlagsExactlyWhatTheFixedDetectorFlags`: for 200 generated
    windows with RMS spread over 0.0 to 0.2, including values just under and
    just over 0.04, `VoiceWindowSpeech().decide(window).isSpeech` equals
    `EnergyVAD(sampleRate: 16_000, frameLength: 0.1, energyThreshold: 0.04).voiceActivity(in: window).last == true`,
    with a fresh `VoiceWindowSpeech` for each window.
  - `aSilentMicrophoneLowersTheLevelInUse`: 20 times `decide` a window of
    zeros then `gateObserved(segmentOpen: false)`; the next `decide` of a
    window with RMS 0.02 has `speechLevel == 0.01` and `isSpeech == true`.
  - `tenthsInsideAnOpenSegmentAreNotRecorded`: the same 20 windows of zeros
    with `gateObserved(segmentOpen: true)` leave `speechLevel` at 0.04.
  - `anEmptyWindowIsNotSpeechAndIsNotRecorded`: `decide([])` gives level 0 and
    `isSpeech == false`; 20 of them with `gateObserved(segmentOpen: false)`
    leave `speechLevel` at 0.04.
  - `aWindowWithSamplesThatAreNotFiniteIsNotSpeechAndIsNotRecorded`: a window
    holding `.nan` is not speech, and 20 of them leave `speechLevel` at 0.04.
  - `resetReturnsToTodaysLevel`: after the silent-microphone sequence,
    `reset()` makes the next decision's `speechLevel` 0.04.
  - `theDiagnosticLineIsNumbersAndFlagsOnly`:
    `VoiceWindowDiagnostic.line(atMilliseconds: 1200, decision: .init(level: 0.01234, speechLevel: 0.01, isSpeech: true), transition: .started)`
    equals `"win,1200,0.0123,0.0100,true,started"`.
  - `theDiagnosticWritesOnlyToAFileThatExists`: `append` to a path in a new
    temporary directory where no file exists creates nothing; after creating
    the file empty, `append("a", ...)` twice leaves `"a\na\n"`.

- [ ] **Step 2: Run them and see them fail**

  Run: `xcrun swift test --package-path platform/macos/voice-sidecar --filter VoiceWindowSpeech`
  Expected: build error, `VoiceWindowSpeech` not found.

- [ ] **Step 3: Implement `VoiceWindowSpeech` and `VoiceWindowDiagnostic`**

  `decide` measures with `AudioProcessor.calculateAverageEnergy(of:)` and keeps
  the level it measured; `gateObserved(segmentOpen: false)` records that level
  through `AdaptiveSpeechLevel.recordClosedTenth`, unless the window was empty
  or its level was not finite. `log` reads the environment once.

- [ ] **Step 4: Use them in both backends**

  In `WhisperKitRecognition` and in `SenseVoiceRecognition`: replace the
  `vad` property with `private var windowSpeech = VoiceWindowSpeech()`; in
  `processVoiceWindow` take `isSpeech` from `windowSpeech.decide(window)`,
  call `windowSpeech.gateObserved(segmentOpen: speechGate.isSpeaking)` straight
  after `speechGate.observe`, then `VoiceWindowDiagnostic.log`; call
  `windowSpeech.reset()` beside `speechGate.resetForDiscontinuity()`; and set
  `windowSpeech = VoiceWindowSpeech()` where `start` builds a new
  `RecognitionSpeechGate`. Delete `vadDiagnosticPath` and `logVadDiagnostic`
  from `WhisperKitRecognition`. Nothing else in `processVoiceWindow` moves.

- [ ] **Step 5: Run the whole sidecar suite**

  Run: `xcrun swift test --package-path platform/macos/voice-sidecar`
  Expected: every test passes, the eight new ones included. The SenseVoice
  tests that feed a recorded clip after silence now run with a speech level of
  0.01; if one fails, follow the global constraint on existing tests.

- [ ] **Step 6: Documents**

  - `docs/architecture.md`: the sentence about the fixed `0.04` threshold says
    instead that the speech level follows the microphone's floor between 0.01
    and 0.04, and stays 0.04 on a microphone with a floor of 0.002 or more.
  - `AGENTS.md`, "Already built": a row
    `Speech level that follows the microphone's floor` pointing at
    `platform/macos/voice-sidecar/Sources/VoiceSidecarCore/AdaptiveSpeechLevel.swift`.
  - `docs/HUMAN-CHECKLIST.md`: a new section 11, "Speech detection on real
    microphones", opening "Not yet performed.", saying what the automated
    tests cover and that none uses a microphone, then the two sessions from
    the spec's Acceptance with its pass conditions word for word in substance:
    the MacBook session (a minute of quiet produces no turn; a reply is not cut
    off by its own sound; the speech level in use reads 0.04 on every tenth,
    from the first tenth, through a reply longer than 15 s, and for 30 s after
    it; any lower value fails the step) and the wireless headset session (run
    with `speech_start_ms` of 300 or less; each spoken sentence becomes a
    turn). It says how to switch the diagnostic on (`VOICE_VAD_DIAG_PATH`
    naming an existing file) and what each column of a line is.

- [ ] **Step 7: Build the release binary and commit**

  Run: `swift build -c release --package-path platform/macos/voice-sidecar`
  Expected: `Build complete!`

  ```bash
  git add platform/macos/voice-sidecar docs/HUMAN-CHECKLIST.md docs/architecture.md AGENTS.md
  git commit -m "feat(sidecar): detect speech against the microphone's own floor in both backends"
  ```
