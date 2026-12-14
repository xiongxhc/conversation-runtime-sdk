# Speaker Identity: Enrolment from a Recording Design

**Status:** Approved 2026-12-07. The product owner delegated the review and the
open calls; the design was checked against the code the same day and the calls
made then are in "Review decisions" below. Revised earlier that day after a
builder's read (one file per run, stricter rule for a person who already has a
voice, list and delete added, model change moved out).

Parent design: `2026-11-03-voice-speaker-identity-design.md`. This document adds
a second way for a voice to enter the people store: the owner supplies a
recording of the person. Nothing here changes how a live turn is identified or
what a spoken name claim does.

## Problem

The runtime learns a voice in one way: the person says their name to the
companion in a live conversation. Two cases fall outside that.

1. **People the owner already has recordings of.** The owner knows who is
   speaking in them and has no way to tell the runtime.
2. **People who never introduce themselves to the companion.** Someone who is
   in the room but talks to other people, not to the companion, never says
   "I'm Jack" to it and stays "someone new" for good.

A recording also gives more speech at once. One "I'm Jack" is about a second,
and the parent design has to collect the rest over the conversation before the
person is mature. A one-minute clip is enough in one step.

## The behaviour (product-owner decision)

1. **A voice can be enrolled from a recording.** The owner gives the runtime a
   person and audio of that person speaking, outside any conversation. From
   then on the runtime recognises that voice exactly as it recognises someone
   who introduced themselves.

What follows from it, so nobody is surprised later: a person enrolled with
enough speech is mature from the start. The companion may greet them by name
the first time it hears them, although they never told it their name, and the
claim rules treat them as any other mature person.

## Goals

- One owner-run command that enrols: a person and one audio file in, voice
  signatures in the people store out, computed by the same model and encrypted
  with the same key as live enrolment.
- The two things the owner needs around it, on the same command: list the
  people in the store, and delete one.
- A check mode that reports what an enrolment would do and stores nothing.
- A wrong or mixed clip is refused, not enrolled.
- A person enrolled from a file behaves in every later conversation like a
  person enrolled live. The identity engine does not know the difference.
- The store records whether a sample came from a conversation or from a file.
- Measured recognition of file-enrolled people on a different recording of the
  same people, reported with the parent design's evaluation.

## Non-goals

- **Separating speakers.** The file must already hold one person. Cutting a
  two-person recording into one-person clips is the owner's work, outside the
  runtime.
- **Naming speakers in a finished recording.** This puts people in the store
  and does nothing else. The diarization path stays anonymous, and mapping a
  cluster onto a person stays the Meeting Agent's work, as
  `docs/architecture.md` says.
- **An SDK command or a People-screen button.** They come with the people
  management commands (plan 5) and call the same operations. Rename, merge and
  resetting every voice signature also stay with plan 5.
- **Importing signatures computed elsewhere.** The runtime only stores
  signatures it computed itself from audio. A vector from another tool is never
  accepted, even from the same model family.
- **Carrying people across a change of embedding model.** Keeping the clips
  makes that possible later, but the store is not ready for it: a person's
  signature limit counts samples of every model, and maturity is one flag that
  a reset leaves set (`crates/memory/src/sqlite/signatures.rs`,
  `delete_all_signatures`). That store work belongs with the model, in plan 3.
  Until then the command refuses a target who is marked mature and has no
  sample from the current model.
- **Undoing one import.** A person created by a wrong import is deleted whole.
- **Replacing a voice.** A clip that does not match the person's existing voice
  is refused; it never overwrites it.
- **Keeping the audio.** The file is read and left where it is. Only signatures
  are stored.

## Anti-goals (failure even if it technically works)

- Enrolling a clip that holds two voices. The signature would sit between two
  people and the runtime would name both with confidence.
- A wrong file quietly changing the voice of a person who already has one.
- The operation being reachable from a conversation, or by anything said in the
  room.
- Names, audio or signature values in logs or traces.
- Any path that stores a signature the runtime's own model did not compute.

## Decisions on the how

**Product owner's:**

- The behaviour above (2026-12-07).
- The parent design's decisions stand: signatures persist until the owner
  deletes them, there is no consent prompt, and voice audio and signatures stay
  on the machine in every privacy mode.

**Designer's calls (the owner can override):**

- **The owner stands in for the name claim; everything after follows the live
  rules.** Live, a person vouches for their own name and their later turns are
  collected under the anchor rule. Here the owner vouches for the name and the
  clip's windows are collected under the same rules. No new sample role and no
  second kind of person.
- **One file, one target, one run, all or nothing.** A run that is refused for
  any reason stores nothing. More speech for the same person is another run,
  and it is then checked against the voice the first run stored.
- **Who can be enrolled.** The run names exactly one target:
  - *a new person*, by name. The name is normalised the way a spoken name is.
    If that name already belongs to someone, the run is refused and the owner
    targets that person instead. It never creates a second person with the
    same name.
  - *an existing person*, by the identifier the list shows.
  - *the owner*. This is a second way to do the parent design's "this is me",
    from a file instead of from a recent turn. It is still only the owner's own
    action; no spoken claim can reach it.
- **The clip is cut into windows that look like live turns.** Each window is
  speech of at least `min_sample_ms` and at most the 10 s a live turn's audio
  holds, so a signature from a file and a signature from a turn are computed
  on the same kind of input. Silence is not counted as speech.
- **A target with no voice yet** (a new person, or the owner or another person
  who holds no sample):
  - If the clip as a whole confidently matches a different known person, the
    run is refused and says which person.
  - The most typical window of the clip, the one closest to the centre of all
    its windows, becomes the anchor sample. A window is kept only if it matches
    that anchor at `anchor_score` or above and matches no other known person
    better. Kept windows are stored as enrolment samples.
  - If too few of the clip's windows are kept, the run is refused as not one
    consistent voice. The share that must be kept is measured.
- **A target who already has a voice.** The clip's own centre is not used; each
  window is judged against the stored voice by the rule a live turn would meet.
  - *Provisional person:* a window is kept only if it matches the person's
    existing anchor at `anchor_score` or above and that person is its best
    match, as live collection requires. Kept windows are enrolment samples.
  - *Mature person, or the owner:* a window is kept only if it is a confident
    match to that person, the same bar a live turn needs before it refines.
    Kept windows are refinement samples, up to `refinement_cap`.
  - If too few windows are kept, by the same measured share, the run is
    refused. A clip of a similar-sounding stranger must fail here, not shift
    the person's voice.
- **Limits.** A run never takes a person past the per-person signature limit,
  and for a person who is not yet mature it leaves the configured refinement
  room free. Windows beyond that are dropped and counted in the report.
- **Maturity is the live threshold.** The person becomes mature when their
  stored speech reaches `maturity_speech_ms`, the same value live enrolment
  uses. A clip with less leaves the person provisional, and the parent design's
  rule for provisional people applies when they next speak: the companion asks.
- **Where a sample came from is recorded.** Each stored sample says whether it
  came from a conversation or from a file, and samples from one run share one
  source identifier. This is the only part that changes the store's schema; cut
  it and the feature needs no store change at all. It is kept because the owner
  should be able to see who was enrolled without ever speaking to the
  companion.
- **A command on the machine, not a protocol message.** The owner runs it
  against the gateway's own configuration file, so it uses the same memory
  database, key, thresholds and embedding model as the gateway and can disagree
  with it on nothing. It adds no protocol frame and no SDK type, so no consumer
  has to repin.
- **List and delete ship with it.** Today the people store's list and delete
  exist only as store operations with no caller outside tests. Without a list
  the owner cannot target an existing person or see what a run did, and without
  a delete a wrong import cannot be undone, so the command carries both. The
  list shows each person's identifier, names, whether they are the owner,
  provisional or mature, and how many samples came from conversations and from
  files. Delete is the store's existing operation: the person, their voice and
  every memory about them. The owner cannot be deleted.
- **Check mode.** With the check option an enrolment run does everything except
  store a person or a sample, and reports the same result. Opening the store
  can still bind the key on first use and upgrade the schema, as starting the
  gateway does.
- **What the owner is told after a run.** The target person, how many windows
  were kept and dropped and why, the seconds of speech stored, whether the
  person is now provisional or mature, and for a refusal the reason and, where
  one applies, the other person the clip matched. This goes to the owner who
  ran the command. Logs and traces get counts only.
- **When a running gateway sees it.** A voice session loads people when it
  starts and again after any store write of its own. Nothing notifies it of an
  import, so a session in progress may pick the person up at once, later or not
  until the next session. The command is meant to be run between conversations.
- **Audio in.** 16 kHz mono PCM WAV, the format the live path computes
  signatures on. Anything else is refused; the command does not resample.

## Constraints from the existing system

- **It needs the embedding model of plan 3.** Every `VoiceEmbedder` in the
  repository today is a test stand-in, and the gateway refuses
  `[speaker_identity]` for that reason
  (`apps/runtime-gateway/src/config.rs`, `voice_embedding_model_unavailable`).
  In a build without the model the enrolment run refuses the same way; list and
  delete do not need the model. All of it can be written and tested before
  plan 3 against the test embedder, as plans 4a to 4d were.
- Plan 3 has to turn recordings into signatures to compare models. That step
  and this command's are the same step and are built once.
- Configuration fails closed: a missing `[speaker_identity]` section, a missing
  or wrong key, or thresholds that do not validate stop the command before it
  reads any audio. There is no fallback model and no default threshold.
- Traces and logs stay content-free: no names, no audio, no signature values,
  no file names or paths.
- The store's limits hold: `MAX_PEOPLE`, `MAX_SIGNATURES_PER_PERSON`,
  `MAX_NAMES_PER_PERSON` (`crates/memory/src/people.rs`, `signatures.rs`).
- Anchor and enrolment samples stay immutable and only refinement samples can
  be removed, as today.
- The store's schema is at version 2 (`crates/memory/src/sqlite.rs`). Recording
  where a sample came from is a version 3 with an in-place upgrade that marks
  every existing sample as from a conversation, and the same tests the parent
  design asked of the version 2 upgrade.
- The command must be safe to run while the gateway is running: it never
  corrupts the store or blocks a session's own writes for longer than one
  store transaction.
- No personal values in the repository: no real names, clips or paths in tests,
  fixtures or examples.

## Evidence

- **About a minute of speech per person is the amount already measured.** The
  parent design's 2026-11-04 check built signatures from about 60 s of speech
  per person and got a median score of 0.58 to 0.61 for the right person
  against 0.08 to 0.11 for the other. A clip gives that amount in one step.
- **One-person clips can be cut from ordinary recordings.** On 2026-12-07 the
  product owner's four in-person, single-microphone, two-person recordings were
  split by voice (CAM++ signatures on 2 s windows, clustered). The person
  present in all four matched across recordings at 0.94 to 0.99; the other four
  people sat at 0.14 to 0.56 from that person and from each other. Each of the
  four had between 315 and 553 s of speech labelled with confidence. Those
  labels are model output checked against what was said, not hand labels.
- **Similar voices are still the hard case.** In one of the four recordings the
  two voices scored 0.62 against each other and 378 s could not be assigned to
  either person. A clip cut from a recording like that is the one most likely
  to hold two voices, which is what the one-voice check is for.
- **Prior art.** The reference project silverstein/minutes (0.34.0, observed
  2026-12-07) enrols a voice from a file only when it finds one consistent
  speaker in it: a 55 s clip from one recording was accepted, and a clip
  stitched from four recordings of the same person was refused. It also refuses
  to save a voice from stored signatures whose origin it cannot establish.

## Acceptance

- A deterministic test suite with fixture embeddings covers: a new person, an
  existing provisional person, an existing mature person and the owner as
  targets; maturity reached only at the threshold; every person the command
  creates has an anchor; refusal of a two-voice clip, of a clip that matches a
  different person, of a taken name, of a clip that does not match the target's
  existing voice (including a similar voice that is only a possible match to a
  mature person), of a mature target with no sample from the current model, of
  audio in another format, of a missing or wrong key and of a build without the
  model; a refused run storing nothing; check mode storing no person and no
  sample; the signature and refinement limits; list and delete, including that
  the owner cannot be deleted; the schema upgrade; content-free logs; and that
  no conversation path can reach any of it.
- The same suite shows, through the identity engine, that a mature
  file-enrolled person is identified with confidence in a later session, that
  their own name claim is confirmed, that their claim to another person's name
  is denied, and that a provisional file-enrolled person is asked.
- A measured check with the real model, added to the parent design's evaluation
  report: each person is enrolled from a clip of one recording and identified
  on a different recording of the same person. It reports wrong-name, unsure
  and correct-name rates, how those change with the clip's length, and how
  often a second clip of the same person from another recording is accepted.
  It also enrols clips in which two people alternate every few seconds and
  reports how often such a clip is accepted, by clip length; the share of
  windows that must be kept cannot be chosen from false refusals alone.
  The product owner sets the pass thresholds from that report; the builder
  proposes values, including the share of windows that must be kept.
- A native human check: Jack is enrolled from a clip and has never spoken to
  the companion. In a new conversation he is greeted by name without
  introducing himself, and his claim to be Chris is denied.

## Open risks

- **Biometric data, more than before.** Live enrolment at least needs the
  person to say their name to the companion. This needs nothing from them: they
  can be enrolled from a recording made for another purpose and never know. The
  legal check on consent and retention that the parent design leaves open
  matters more here and is still the deployer's responsibility.
- **A wrong file for a target with no voice yet.** The checks catch a clip that
  matches someone else and a clip with two voices. They cannot catch a clean
  clip of an unknown third person enrolled under the wrong name. For a new
  person the remedy is deleting that person. For the owner there is none until
  plan 5 exposes the reset of every voice signature, the same as for a wrong
  "this is me".
- **One recording, one room.** A signature built from a single recording
  carries that microphone and room. A second clip from another room may be
  refused against it, and a live voice may match it more weakly. The measured
  check reports both.
- **Two voices inside every window.** The one-voice check is proven only for a
  clip whose two voices fall in different windows. Two people alternating
  inside each window is untested against a real model (review decision 12). A
  clip of under about 6.5 s of speech makes a single window, which passes the
  share by itself; such a clip leaves the person provisional unless the
  maturity threshold is set below one window.
- **Clips labelled by a model.** If the owner cuts clips with an automatic
  speaker split, a wrong split goes in as a wrong person unless the one-voice
  check catches it.

## Review decisions (2026-12-07)

Made by the reviewer under the product owner's delegation. The owner can
override any of them.

1. **One store operation writes a whole run.** Today each sample is its own
   transaction and a person is created separately from their anchor
   (`crates/memory/src/sqlite/signatures.rs`, `sqlite/people.rs`). "All or
   nothing" therefore needs one new store operation that creates the person
   when the target is new, stores every sample and sets maturity in a single
   transaction. Inside that transaction it checks again that a new person's
   name is still free, that an existing target holds the same number of samples
   and the same maturity the run read, and the store's limits. A target that
   changed is refused and the owner runs the command again. A change to another
   person between the run's read and its write is not detected; the command is
   meant to be run between conversations.
2. **Where a sample came from is one new column.** `source_kind`, holding
   `conversation` or `file`, is added to the signature table in place, with
   every existing sample marked `conversation`. For a sample from a file the
   existing source column holds the run's identifier, which is the run's start
   time in Unix milliseconds. A build older than this one refuses a store that
   has been upgraded to version 3.
3. **The command is a mode of the gateway binary:**
   `conversation-runtime-gateway people list|delete|enrol --config <path>`. It
   is present wherever the gateway is, and the model plan 3 supplies reaches
   the gateway and the command through one construction. It loads the
   configuration with the gateway's own loader, so it runs in the environment
   the gateway starts in. `list` and `delete` need `[memory]`; `enrol` also
   needs `[speaker_identity]`. The report goes to standard output and a fixed
   refusal text to standard error. The command writes no log or trace line.
4. **The share of windows that must be kept is a configuration value:**
   `file_min_kept_share` in `[speaker_identity]`, above 0 and at most 1, with no
   default. The gateway does not need it. `enrol` refuses without it.
5. **Windows.** The repository has no speech detector outside the macOS
   sidecar, so the command has its own: an energy gate over 20 ms frames, the
   speech it finds cut into windows of 5 s within each stretch between removed
   pauses (plan 3's change; see decision 12). The gate's constants are
   unmeasured; plan 3's measurement may change them. A clip longer than 10
   minutes is refused.
6. **The owner is never marked mature.** The identity engine trusts the owner
   without it (`crates/runtime/src/speaker_identity.rs`, `is_trusted`). The
   owner's first file stores an anchor and enrolment samples; a later file adds
   refinement samples.
   (2026-12-14) Plan 3 holds the owner's first file to the minimum a clip
   needs to make a person mature on its own: one that keeps too few windows or
   too little speech is refused as short of maturity and stores nothing.
7. **"No voice yet" means no sample from the current model.** A provisional
   person who holds only another model's samples is enrolled as a person with
   no voice. Those older samples still count toward the per-person limit.
   (2026-12-14) Plan 3 made the limit per model: only samples of the current
   model count toward it.
8. **A window is judged against the anchor alone,** not against an average that
   grows as windows are accepted, so the result does not depend on the order of
   the windows. "Matches no other known person better" means no known person
   scores above the window's score against the anchor. "The clip as a whole" is
   the normalised mean of its windows' signatures.
9. **Nothing to store is a refusal.** A clip with no window of speech, and a
   run the limits leave no room for, both refuse and store nothing.
10. **`delete` has no check mode.** It deletes the person the owner names by
    identifier and reports who was deleted.
11. **A clip that sounds like a known person, short of a confident match, is
    enrolled and flagged.** The whole-clip check refuses only a confident match
    to someone else. Two stored people with similar voices can keep a clip of
    one of them from being confident by the margin alone, and refusing every
    possible match would stop the owner enrolling anyone who sounds like a
    person already known. So for a target with no voice, a clip that is a
    possible match to a known person is enrolled, the report names that person
    as the one the clip resembles, and a person the run creates is marked for
    the owner's review, the mark the live path already puts on a possible
    duplicate (`needs_review`). `list` shows the mark.
    The owner is the exception: the store cannot mark the owner for review and
    a wrong owner enrolment has no undo until plan 5, so for the owner such a
    clip is refused and the report names the person it matched.
12. **A window could hold more than one stretch of speech; a live sample
    cannot.** The cutter as first built joined speech across the pauses it
    removes, so a window could span several separate stretches. The live path takes a sample only from
    a single-segment turn, because a joined turn may hold two voices. A clip in
    which two people alternate every few seconds therefore puts both voices in
    every window, the windows agree with each other, and the one-voice check,
    which compares windows only with each other, may pass it. Whether it does
    depends on the embedding model and is not known. The measured check must
    answer it before `file_min_kept_share` is set. With that data the owner
    chooses between the cutter as built, windows that never span a removed
    pause, and a minimum number of windows before one clip can make a person
    mature. Plan 3 chose windows that never span a removed pause: each stretch
    of speech between removed pauses is cut on its own, and a stretch too short
    for a window is dropped and counted in `dropped-ms`.
13. **A name given on the command line is cleaned as a spoken name is.** It is
    trimmed, and a name holding a control character is refused.

## Left to the builder

- The exact wording of the command's reports.
