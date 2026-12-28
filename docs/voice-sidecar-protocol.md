# Voice sidecar protocol

The gateway and the macOS voice sidecar exchange binary frames. This
document gives the rules shared by both versions, then what version 2 adds. The frames are
constants with fixture tests, private to the gateway and the sidecar.

## Rules since version 1

- parent-to-child control messages use standard input;
- parent-to-child PCM frames use inherited local file descriptor `3`;
- child-to-parent events and acknowledgements use standard output;
- diagnostics use bounded standard error;
- each frame starts with an eight-byte big-endian header: unsigned
  `version: u16`, `kind: u16`, and `payload_length: u32`;
- control payloads are UTF-8 JSON bounded to `64 KiB`;
- audio payloads contain `48` bytes of metadata plus interleaved PCM; PCM sample
  bytes are bounded to `64 KiB`, so the complete audio payload is bounded to
  `65,584` bytes;
- captured diagnostics retain at most `64 KiB` for one sidecar process;
- unknown versions, kinds, invalid lengths, malformed JSON, and invalid audio
  metadata fail the session;
- the parent-to-child media queue holds at most `100` frames or two seconds of
  negotiated PCM, whichever limit is reached first;
- control and cancellation messages use standard input and cannot be blocked by
  an in-flight write on the independent PCM descriptor;
- the end of a stream is a sidecar failure unless shutdown was requested.

The protocol carries session, turn, utterance and generation identifiers where they apply. An
identifier that does not match is an error; an older generation is discarded as stale. Standard
output carries frames only, so model or diagnostic text cannot corrupt framing.

## Channels and header

Standard input carries gateway-to-sidecar control frames and standard output
carries sidecar-to-gateway frames. A separate media channel carries the audio
the sidecar plays, from the gateway to the sidecar. Captured audio stays in the
sidecar, except in a version 2 session, where each turn's `TurnAudio` frame
carries that turn's speech on standard output.

Every frame starts with an 8-byte big-endian header:

| Offset | Field | Type |
|---|---|---|
| 0 | `version` | u16 |
| 2 | `kind` | u16 |
| 4 | `payload_length` | u32 |

The payload follows. Frame kinds, control payloads and limits are those of
version 1.

## Version selection

Version 2 is version 1 plus one frame kind, `TurnAudio`. Every other frame keeps
its version 1 payload exactly.

The gateway selects the version for a session by stamping it on the first
frame, `StartSession`. The sidecar accepts 1 or 2 there, answers every frame in
that same version (including the failure that refuses the `StartSession`
itself), and treats a later frame in a different version, on either channel, as
a failure: it sends a `malformed_frame` failure in the session's version, as
for an unknown version. A failure sent before any `StartSession` is at
version 1. The gateway does the same for frames it reads. A disagreement fails
the session; there is no fallback to another version. Any other version number
is refused.

`TurnAudio` is not a version 1 frame. Kind `0x800b` at version 1 is an unknown
kind, on decode and on encode.

## TurnAudio

Kind `0x800b`, sidecar to gateway, on standard output. The payload is a 24-byte
big-endian header followed by signed 16-bit little-endian samples at 16 kHz,
mono.

| Offset | Field | Type | Rule |
|---|---|---|---|
| 0 | `session_id` | u64 | the session's id |
| 8 | `segment_id` | u64 | the turn's last engine-final segment |
| 16 | `sample_count` | u32 | 1 through 160,000 |
| 20 | `final_segments` | u16 | at least 1; distinct engine-final segments in the turn |
| 22 | `flags` | u16 | bit 0: playback overlapped the turn; other bits 0 |
| 24 | samples | s16le | exactly `sample_count` samples |

The payload limit for this kind is 320,024 bytes. A payload whose length is not
exactly 24 plus twice `sample_count`, a zero or oversized sample count, a zero
`final_segments`, or a set reserved flag bit is malformed.

## When the sidecar sends it

At most one `TurnAudio` frame is sent per turn, at the final-silence reset that
ends the turn. The samples are only the person's speech in that turn. The turn
buffer between two resets also holds silence and the companion's reply, which
are never sent. Each recognition backend marks, on the turn buffer's own sample
positions, the voice window at which the turn's first speech start was published
and the one at which its last speech end was published. The samples run from the
first speech start, moved earlier by the speech-start threshold and the
backend's 300 ms pre-roll so the onset is kept, to the last speech end, limited
to the last 160,000 samples of that span, clamped to [-1, 1], scaled by 32,767
and rounded to the nearest integer. A two-second turn after a long silence or
after the companion's reply is therefore a little over two seconds of audio (the
speech, the pre-roll before it and the voice window that ended it), not ten.

The sidecar measures the final silence that ends a turn from the last voice
window the voice detector took for speech, while the gateway finalizes the turn
from its last speech end, so after a stray speech window in the final silence
the frame arrives later than the gateway's finalization by that window's offset
from the speech end plus 100 ms. The gateway's speaker identity wait must cover
that delay, or the turn is unsure.

Nothing is sent for a turn with no speech start, no engine final, an empty
result, a capture discontinuity, or a version 1 session. A turn that ended
before a capture discontinuity but whose end reaches the session after it sends
nothing, and its remaining finals count for no later turn. Pausing capture, or
restarting recognition after a recoverable recognition failure, discards the
turn in progress, which then sends nothing either. In a version 1 session the
recognition backend copies no turn audio at all.

The playback flag is decided from capture and playback times on one clock, the
machine's monotonic uptime clock. Each captured buffer is stamped when it
arrives, and the arrival marks the end of the buffer's last sample period. A
sample's capture time is its buffer's arrival less one sample period for that
sample and every sample after it in the buffer. The companion's playback is
kept as intervals on the same clock: an interval opens when a frame is enqueued
while nothing is queued for playback, and closes when the last queued frame has
been rendered, or when a flush that leaves nothing queued has returned from the
player. An interval that is still open has no end. A turn whose capture times
the turn buffer no longer holds sends nothing.

Every interval is widened on both sides by a margin of 100 ms plus the input
and output latency the audio engine reports for the devices in use. The sidecar
reads those figures from the presentation latency of the engine's input and
output nodes once per session, straight after capture starts. An interval
touches the turn when its start, less the margin, is before the capture time of
the turn's last sample and its end, plus the margin, is after that of its first.
The turn's pre-roll is the samples captured before the first voice window the
voice detector took for speech; none when the 160,000-sample limit cuts the turn
later.

- No interval touches the turn: the samples are sent whole and unflagged.
- Every touching interval ends, plus the margin, no later than the capture time
  of the first sample after the pre-roll: the leading samples captured before
  the latest of those ends plus the margin are dropped, and the rest are sent
  unflagged. If none remain, nothing is sent.
- Otherwise the samples are sent whole and flagged.

The samples can therefore begin later than the pre-roll, when a reply ended
inside it. A turn spoken over a reply, playback in a pause inside the turn, and
playback still going on at the turn's end all flag it. A flagged turn is not used
to learn a voice and cannot answer an identity question except to clear it with
a no. Nothing carries from one turn to the next: each turn is judged only on the
capture times of its own samples, so when its voice windows, its speech start or
its end reach the session changes nothing. At each turn end, intervals that
ended, plus the margin, before the earliest sample the next turn can hold are
forgotten.

Both recognition backends queue the turn's end behind the turn's last
hypothesis and ahead of the next turn's first, and standard output preserves
frame order, so a turn's `TurnAudio` frame follows every hypothesis of that turn
and precedes every hypothesis of the next.

## Segment ids in a version 2 session

The sidecar restarts segment ids at 1 on every turn and numbers them from 1.
In a version 2 session the gateway gives every hypothesis and every `TurnAudio`
frame a session-unique id: the sidecar's id plus the highest id used by the
turns before it, partial hypotheses included. A turn ends at a `TurnAudio`
frame, at a capture discontinuity, or when a hypothesis arrives with an id at or
below one already final in the same turn; that hypothesis begins the next turn.
A segment id of 0 is malformed in a version 2 session. Version 1 sessions keep
the sidecar's ids.

The gateway keeps at most one turn's audio, replaced by the next `TurnAudio`. A
`TurnAudio` frame whose segment is not the latest final of its sidecar turn is
dropped, though it still ends the turn. A request for a segment takes the audio
only when the ids match, gets nothing once that segment's turn or the session has
ended without that audio, and otherwise waits. Each reader run of a session is
its own generation, so a reader that outlives its stop cannot end or fill a later
run that reuses the session id.

## Audio covers exactly the turn's words

The sidecar and the runtime detect turns independently, so a runtime turn can
join the finals of two sidecar turns, or end partway through one. The runtime's
request names the turn's last segment and how many engine-final segments the
turn's words join; `final_segments` says how many the sidecar turn held. The
audio is used only when the two counts are equal: the last ids already match and
finals are one ordered stream, so equal counts mean the same segments. Otherwise
the turn has no voice and is unsure. Audio counts as a single segment only when
both counts are 1. Media-bridge turns are always one segment on both sides.

The gateway counts a sidecar turn's speech as its audio less 400 ms: the 300 ms
pre-roll before the person spoke and the 100 ms window that closed the speech
are in the audio but are not speech. A media-bridge turn's speech is its whole
audio.
