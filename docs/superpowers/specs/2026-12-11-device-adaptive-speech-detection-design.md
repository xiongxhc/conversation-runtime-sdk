# Device-Adaptive Speech Detection Design

**Status:** Approved with changes on 2026-12-11 by an independent decider the
product owner delegated the decision to; the changes are made below.

## Problem

The voice sidecar decides that someone is speaking from the level of each
tenth of a second of microphone audio. A tenth counts as speech when its level
is above 0.04, a constant in both recognition backends
(`WhisperKitRecognition.swift`, `SenseVoiceRecognition.swift`). The constant
was calibrated in August on the MacBook's own microphone, whose quiet-room
level was measured then at 0.004 to 0.028.

On 2026-12-11 the product owner used a Bluetooth clip-on headset. The app
showed "Listening" and nothing happened. A per-window diagnostic of one
session, 109 seconds long, showed why:

- between words the headset delivers exact silence, level 0;
- in ten seconds of continuous speech 63 tenths carried sound, and only 21
  of them reached 0.04; 23 sat between 0.02 and 0.04 and 15 between 0.01 and
  0.02;
- a turn starts only after `speech_start_ms` of unbroken speech tenths, 700 ms
  in the owner's configuration, and ends at the first tenth that is not
  speech (`RecognitionSpeechGate`). The longest unbroken run in the session
  was exactly seven tenths, so a turn started twice in the first 84 seconds
  and each ended in the same instant;
- what was said in between waited in the turn buffer. The second decode
  covered 71.9 seconds of audio.

The recogniser itself was not at fault: its tests on recorded Chinese and
English clips pass.

## Goals

- Speech is detected on a microphone whose levels differ from the MacBook's,
  without anyone setting a value for that microphone.
- On the MacBook's own microphone and speakers nothing changes.

## Non-goals

- Telling the owner's voice from other speech in the room, such as a podcast.
- A model-based voice detector.
- New configuration keys, or any change to the sidecar protocol or the
  gateway.
- Changing `speech_start_ms`, `final_silence_ms` or the barge-in gate.
- Changing when a segment ends. A segment still ends at the first tenth that
  is not speech. Ending it later was considered and dropped: the
  final-silence timer starts when a segment ends
  (`FinalSilenceWait`, and `crates/runtime/src/voice_session.rs`), so every
  reply on every microphone would come later by the added wait, and on the
  recorded session it gained nothing.

## Anti-goals (failure even if it technically works)

- Being less sensitive than today on any microphone.
- Phantom turns in a quiet room on the MacBook's own microphone, the fault
  the 0.04 constant was introduced to stop.
- Interrupting the companion's own speech more often than today when it plays
  through the MacBook's speakers.
- A detector whose behaviour cannot be checked from numbers alone.
- A sound that holds one turn open without end.

## Decisions on the how

**Product owner's:**

- Make the detector adapt to the device (2026-12-11).

**Designer's calls (the owner can override):**

- **The speech level follows the microphone's own floor.** The sidecar keeps
  the levels of the recent tenths in which no segment is open, the last 30
  seconds of them, and takes their median as the floor. The speech level is
  `0.01 + 15 × floor`, held between 0.01 and 0.04. A silent floor gives
  0.01; a floor of 0.002 or more gives 0.04, today's value. August's lowest
  quiet-room reading on the MacBook was 0.004, so that microphone has a
  margin of two.
- **Why the median, and why only closed tenths.** A headset that gates to
  silence has a median of 0 even when a fair share of recent tenths held
  speech the detector missed. Tenths inside an open segment are left out so
  that a sentence does not raise the floor.
- **A segment open for more than 5 seconds is recorded from then on.** Sound
  that holds a segment open for 50 tenths without one quiet tenth is treated
  as the room: its later tenths are recorded, the floor rises, the level
  returns to 0.04 and the segment ends. Without this, a steady sound between
  0.01 and 0.04 on a silent-floor microphone would hold one turn open for
  good, because nothing it did could raise the level. The longest segment in
  the recorded session was 31 tenths. (Added on 2026-12-11 after the
  whole-branch review, by the controller's ruling.)
- **It is never less sensitive than today.** The level never exceeds 0.04, so
  no tenth that counts as speech today stops counting. If missed speech
  pollutes the floor, the level drifts up to 0.04 and behaviour is today's.
- **It can be more sensitive than intended.** When more than half the
  history, or more than half of the first 20 tenths, is silence on a
  microphone that is not silent afterwards, the level stays under 0.04 until
  enough of that sound has been recorded, and room noise can open segments
  meanwhile. Because sound inside a short segment is not recorded, this takes
  longer than the history's length alone suggests; the tests pin how long.
- **Warm-up.** Until 20 closed tenths have been seen in a session, the level
  is 0.04. A capture discontinuity, which the capture ring or the voice
  mailbox overflowing produces, clears the history. A device change ends the
  session, and the next session starts with an empty history.
- **The level is measured as it is today.** With the level held at 0.04 the
  new code must flag exactly the tenths the present detector flags; a test
  pins that.
- **One type, both backends.** A small value type in `VoiceSidecarCore`
  replaces the constant in the two recognition files. It has no audio or
  system dependency and is tested with generated level traces.
- **Barge-in.** The barge-in gate keeps its own rule and receives the same
  speech flags as today, now decided with the adaptive level.
- **The diagnostic.** The per-window diagnostic becomes one switch for both
  backends, `VOICE_VAD_DIAG_PATH`, and prints the time, the level, the speech
  level in use, the flag and the gate's transition. It replaces the temporary
  one in the WhisperKit path and the one added on 2026-12-11 for this
  investigation. It carries no audio and no words.

## Evidence

The whole recorded headset session, 1,092 tenths, replayed through each
rule. It has nine
stretches of speech, counting a tenth as sound at a level of 0.005 or more
and a stretch as sound with gaps of at most a second. The decider reproduced
these counts independently.

| Rule | Stretches that opened a turn | Segments |
|---|---|---|
| 0.04, start 700 ms (before) | 2 | 2 |
| 0.04, start 300 ms | 7 | 8 |
| Adaptive level, start 700 ms | 4 | 5 |
| Adaptive level, start 300 ms | 9 | 14 |
| Adaptive level, start 200 ms | 9 | 15 |

Three of the nine stretches are shorter than 0.7 s, so at a start of 700 ms
the adaptive level alone opens four. The headset needs a `speech_start_ms`
of 300 or less as well. That is a value in the deployment's private
configuration, and lowering it also lowers the barge-in threshold.

This is one session on one headset. There is no trace from the MacBook's own
microphone from today; the claim that it keeps 0.04 rests on the August
calibration recorded in the code.

## Constraints from the existing system

- Traces, logs and the diagnostic are content-free.
- The sidecar protocol is frozen; `voiceWindow` events keep their shape.
- Only a single-segment turn can enrol a voice or carry a name claim
  (speaker identity), so fewer split segments matter beyond recognition.
- Turn audio for speaker identity is cut from the first speech start to the
  last speech end (`TurnAudioProcessor`); neither moves.

## Acceptance

- Unit tests with generated traces: a gated microphone (zeros with bursts of
  0.01 to 0.1) is detected; an open microphone (noise of 0.004 to 0.028,
  speech of 0.05 to 0.13) behaves exactly as today; long quiet speech never
  pushes the level above 0.04; a discontinuity resets the history; warm-up
  holds 0.04; and after 20 s of zeros followed by noise of 0.004 to 0.028 the
  level returns to 0.04, with the number of tenths that takes asserted.
- Unit tests that run the level and the speech gate together as the backends
  do: after silence, a steady sound of 0.015 ends its own segment and the
  level is 0.04 from then on; after silence, noise of 0.004 to 0.028 brings
  the level back to 0.04 within an asserted number of tenths; an unbroken
  12 s sentence at 0.02 after 20 s of silence leaves the level at 0.01; and
  the same sentence after only 3 s of silence raises the level to 0.04 and
  ends its own segment, at the tenth the test pins.
- A test on the SenseVoice backend, run when its model is installed: after
  2 s of silence a clip scaled to sit between 0.01 and 0.04 starts speech, and
  the same clip straight after a capture discontinuity does not.
- Every existing sidecar test passes. `RecognitionSpeechGate` and its tests
  are unchanged.
- The human checklist gains a step, stated as not yet performed: one session
  on the MacBook's own microphone and speakers, with a minute of quiet that
  must produce no turn and a reply that must not be cut off by its own sound,
  in which the speech level in use reads 0.04 on every tenth, from the first
  tenth, through a reply longer than 15 s, and for 30 s after it; any lower
  value fails the step. And one session on a wireless headset, run with a
  `speech_start_ms` of 300 or less, in which each spoken sentence becomes a
  turn and a reply longer than 15 s is not cut off by its own sound, with the
  output device written down. The person reads the result from the
  diagnostic.

## Open risks

- **The MacBook floor is assumed, not measured today.** If voice processing
  now gates the built-in microphone to silence between words, the level there
  drops to 0.01 and room noise or the companion's own echo may count as
  speech. The human check is what catches this.
- **Loud non-speech on a silent-floor device.** With the level at 0.01 a
  cough or a door opens a segment after `speech_start_ms`. The recogniser
  then decides whether there are words. While the companion is replying,
  such a sound cancels the reply before anything is decoded, as speech
  would.
- **The first seconds of a session.** With little history a long unbroken
  sentence is most of it. On a silent-floor microphone, a quiet sentence that
  runs past 5 s within about the first 7 s of a session lifts the level to
  0.04 and ends its own segment; the level comes back down once silence is
  again more than half the history.
- **One recording.** The rule's constants (the 30 seconds, the 20 tenths, the
  5 seconds and the factor) come from one session. They are named constants with their
  reason written beside them.

## Left to the builder

- The type's name and exact interface.
- How the history is kept within a fixed size.
- Where the shared diagnostic lives.
