# Speaker Identity: Playback Flag on the Capture Clock (Plan 4d) Design

**Status:** Draft for product-owner review, 2026-11-17; revised the same day
after design review (scope cut to the playback flag and `speech_ms`).

Parent design: `2026-11-03-voice-speaker-identity-design.md`. This document
changes how one input of that design is computed, the playback flag on the voice
sidecar path, and corrects one more, `speech_ms`. Nothing here changes what the
identity engine does with a flagged turn.

## Problem

Speaker identity cannot be switched on in this build: the gateway refuses a
configured `[speaker_identity]` until a voice embedding model exists (plan 3).
This plan removes a fault that would make it close to useless on the day it is
switched on.

A person who answers the companion quickly is treated as if the companion's own
voice were in their audio, so their turn teaches nothing and cannot answer an
identity question. "I'm Chris", "Did you say Chris?", "yes" is the ordinary
enrolment exchange, and under today's rule it would rarely complete.

The cause is where the flag is decided. The sidecar asks "is playback active?"
at the moment a 100 ms voice window is *processed*. The samples in that window
were *captured* earlier: they waited in a capture buffer of up to 8,192 frames,
a ring of eight such buffers, a mailbox of eight windows and a worker. To stay
safe, the current rule pads for that unknown delay with a fixed one-second
allowance, and it carries playback from one turn to the next when it cannot tell
which turn a window belongs to. The result:

1. A turn that starts within about 1.3 to 1.4 seconds of the reply ending is
   flagged.
2. After any short turn (last speech start within 1.3 seconds of the turn's
   reset), the next turn is flagged whenever a reply played between them,
   however long the person waits.

Beside it, `speech_ms` over-counts. It is the length of the audio sent, which
includes the pre-roll before the person spoke and the silent window after.

## Intent

The playback flag says one thing: *the companion's playback was audible while
some sample of this turn's audio was being captured.* It is decided from when
the samples were captured, never from when they were processed, so no delay
inside the sidecar can move it.

## Goals

1. A turn is flagged when playback overlapped the capture of any sample that is
   sent for it, and not otherwise, within the margin stated below.
2. A turn whose speech starts at least the margin after playback stopped is not
   flagged, and its audio is used. On the built-in devices the margin is a
   little over 100 ms.
3. A turn's flag depends only on that turn's own samples. Nothing carries from
   one turn to the next.
4. A person can check the flag and the margin on a real microphone and speaker
   without the gateway and without an embedding model.
5. `speech_ms` no longer counts the pre-roll or the silent window that closes
   the speech.

## Non-goals

- No wire change. The `TurnAudio` frame layout, its flag bit and sidecar
  protocol version 2 stay as they are. The gateway's client protocol is
  untouched.
- No change to the identity engine's rulings: a flagged turn still enrols
  nobody, a flagged plain no still clears a pending question, a multi-segment
  turn's claim and question are still ignored.
- No change to barge-in. The barge-in gate keeps deciding from playback at
  processing time; it interrupts playback, it does not judge audio.
- No change to the media-bridge path's flag, which the gateway computes from its
  own playback state. It was not examined for the same fault; that is recorded
  under open risks.
- No way to start a version 2 session without an embedding model.
- Moved to plan 3, where the embedding model makes them possible: the
  content-free record of turn-audio arrival at the gateway, section 8 of the
  human checklist, and the tests that run from a configuration file to a
  reported speaker on both audio paths.
- Not in this plan either: guidance to the companion when a claim is dropped,
  the WhisperKit conversation a person must run, the barge-in output failure and
  the SenseVoice decode-backlog overrun.

## Anti-goals (failure even if it technically works)

- A turn that holds the companion's voice goes out unflagged.
- Any constant that stands for queueing delay inside the sidecar survives. The
  only allowance left may be for what the sidecar cannot observe: device latency
  and the room.
- The hardware test prints samples, transcript text or names.
- A hardware observation is written down without a person having made it.

## Decisions on the how

### One clock for capture and playback

Both sides are stamped on the machine's monotonic uptime clock, in nanoseconds.

- **Capture.** The capture tap stamps each buffer with its arrival time, in the
  tap callback, and the stamp travels with the buffer through the ring and the
  capture event to the turn buffer. A sample's capture time is its buffer's
  arrival time minus the duration of the samples after it in that buffer. The
  turn buffer keeps enough of these stamps to give the capture time of any
  sample it still holds, pre-roll included.
- **Playback.** The session keeps playback intervals. An interval opens when a
  frame is enqueued into an empty playback buffer and closes when the buffer
  becomes empty, by the last frame being rendered or by a flush. On a flush the
  session empties its buffer before the player is stopped, so the close is
  stamped only after the playback service's flush has returned. An interval
  that is still open has no end.
- **Turn end.** The recognition backend hands the session the turn's samples,
  the capture time of the first and of the last sample, how many of the
  leading samples are pre-roll (captured before the first window the voice
  detector took for speech), and the capture time of the earliest sample the
  next turn can hold.

The session reads its clock through an injected source, so tests drive time
directly. Uptime never restarts, so a recognition restart or a capture pause
needs no special forgetting. A turn with a capture discontinuity still sends
nothing.

### The rule

A playback interval *touches* the turn when it starts, less the margin, before
the turn's last sample was captured and ends, plus the margin, after the turn's
first sample was captured. The margin on the start side costs nothing: a reply
cannot begin within the margin of the speech it answers.

- No interval touches the turn: send it whole, unflagged.
- Every touching interval ends, plus the margin, no later than the capture time
  of the first speech sample (the sample after the pre-roll): drop the leading
  samples captured before the latest of those ends plus the margin, and send
  the rest unflagged. The pre-roll exists to keep the onset of speech; giving
  part of it up costs less than discarding the turn. *(My call, confirmed
  against nothing the product owner said; listed for review.)*
- Otherwise: send the turn whole, flagged.

A turn spoken over a reply is flagged as before, because the reply's interval
reaches into its speech. If trimming leaves no samples, nothing is sent, as for
any empty turn.

### The margin

100 ms, one voice window, plus the input and output latency the audio engine
reports for the devices in use. The stamp is taken when a buffer arrives, so a
sample looks later than it was by the input latency; and output keeps leaving
the device for the output latency after a flush. A wireless headset can add
more than 100 ms on either side, which is why the reported figures are added
rather than assumed. The fixed 100 ms covers scheduling jitter of the tap
callback and the tail of the room. None of this is measured: the margin is
computed in one place, and the hardware test below is how a person checks it.
*(My call.)*

### What is removed

Everything that served only the old rule goes: counting windows since playback,
the lead-window allowance, playback remembered in a pause, the time each turn
end names for the next turn's audio on the processing clock, the carry-over of
overlap and speech start between turns, and the one-second capture buffering
allowance, which has no other user. The protocol document's playback paragraphs
are rewritten to state the new rule.

Both recognition backends share the turn buffer, so the change is made once.
Playback intervals are bounded: at each turn end, an interval that ended, plus
the margin, before the earliest sample the next turn can hold is dropped, and
if the list still reaches its cap the two oldest are merged, which can only
over-flag.

### A hardware test a person can run

An opt-in test beside the existing full-duplex hardware smoke test, skipped
unless the same environment switch is set. It runs the real audio engine,
playback, one recognition backend and a version 2 sidecar session, with no
gateway. It plays a synthetic sound as the reply, several times, and after each
one waits for the person to speak a turn.

For every turn-audio frame the session produces, it prints one line: the sample
count, the playback flag, how many pre-roll samples were trimmed, the time from
the reply's end to the turn's first speech sample on the capture clock, and the
margin in use with the two reported latencies. It prints no samples and no
words. It asserts nothing about what the person did.

The human checklist gains a section for it, stated as not yet performed, to be
run once on the built-in microphone and speaker and once on a wireless headset:
answer straight after the sound ends, answer after a clear pause, and start
speaking over the end of the sound. The first two should print unflagged turns,
the first with a gap near the margin; the third a flagged turn. Section 8 of
the checklist stays blocked, now on plan 3 as well, and its advice to wait two
seconds before speaking is replaced by the new rule.

### `speech_ms`

Today it is the sent sample count divided by the sample rate. The engine learns
only from single-segment turns, so pauses between segments never reach the
learning thresholds. What does reach them is 400 ms a turn that is not speech:
the 300 ms pre-roll, and the 100 ms window that ended the speech, which the
voice detector took for silence.

Each audio source reports its own speech duration instead of the runtime
deriving it from the sample count. The sidecar source subtracts those 400 ms,
floored at zero; when the sidecar trimmed the pre-roll this under-counts, which
is the safe direction. The media-bridge source reports the length of its
utterance range as it does now. *(My call: no wire field is added for an exact
figure.)* The effect to expect: a sidecar turn with 1.5 to 1.9 seconds of sent
audio no longer counts as a learning sample at the 1,500 ms minimum. The
remaining over-count, a pause inside a single-segment turn whose first part
decoded to nothing, is documented and left.

## Constraints from the existing system

- Sidecar protocol version 2 and the `TurnAudio` frame are fixed.
- The tap callback runs on a real-time thread: stamping is one clock read and
  one store, with no lock and no allocation.
- Converted samples reach the turn buffer through the recording callback of
  WhisperKit's `AudioProcessing` protocol, whose signature carries samples
  only. The stamp needs a path of its own beside it, as the voice window
  handler already has.
- Traces, logs and test output are content-free.
- No personal settings or absolute home paths enter the repository.
- Version 1 sessions copy no turn audio and must keep working unchanged.
- Human observations are never fabricated.

## Acceptance

- Sidecar session tests, driven by an injected clock: playback ending before the
  margin leaves the turn unflagged; playback ending inside the pre-roll trims
  it and leaves the turn unflagged; playback reaching into speech flags it;
  playback in a pause inside the turn flags it; an open interval flags it; a
  flush closes its interval only after the playback service has flushed; a
  short turn, a reply, then a second turn after a long wait leaves the second
  unflagged; processing delay of any length changes no flag.
- Turn buffer tests: the capture time of a sample is right across buffers of
  different sizes, after the pre-roll rolls, and after a purge.
- The existing sidecar tests that encoded the old lead and carry-over rules are
  rewritten to the new rule, each change explained in the plan.
- `speech_ms` tests for both audio sources.
- The hardware test compiles and is skipped without its switch.
- All repository gates pass.
- The human checklist states the hardware steps as not yet performed.

## Open risks

- **The margin is unmeasured.** If a device under-reports its latency, a turn
  can go out unflagged with a trace of the reply at its start. The echo
  canceller still applies. Only a person on hardware can settle it.
- **The media-bridge path** may flag on its own processing clock. Not examined
  here.
- **A flagged quick yes still confirms nothing**, by ruling. This plan makes
  flagged turns rarer; it does not change that rule.
- **Nothing here runs in a shipped session until plan 3.** The session-level
  proof is the sidecar's tests and the hardware test.

## Left to the builder

- The representation of capture stamps in the ring, the capture event and the
  turn buffer, and how the resampler's small delay is treated.
- How the reported device latencies are read and reach the session.
- The cap on playback intervals.
- Whether version 1 sessions skip stamping.
- How the hardware test assembles its session, which backend it uses and what
  sound it plays.
