# Speaker Identity 3: Voice Embedding Model, Measurement and Enablement Design

**Status:** Approved with changes on 2026-12-11 by an independent decider the
product owner delegated the decision to; the changes are made below. Earlier
the same day it was revised after a builder check and an independent review.

## Problem

Everything speaker identity needs is built except the part that turns audio
into a voice signature. The people store, the identity engine, the runtime
wiring, both audio paths, the playback flag and `people enrol` are on `main`,
and every one of them runs only against a test stand-in. The gateway validates
a `[speaker_identity]` section and then refuses it
(`apps/runtime-gateway/src/config.rs`, `voice_embedding_model_unavailable`),
so no session identifies anyone and `people enrol` stores no one.

The product owner has meanwhile enrolled eleven people, himself included,
outside the runtime, with labelled recordings behind each of them. None of
that reaches the companion until the gateway can compute a signature itself.

## Goals

- A voice embedding model, chosen by measurement on the owner's labelled
  recordings, computed in Rust inside the gateway.
- A gateway that accepts `[speaker_identity]`, loads the model at startup and
  identifies speakers on both audio paths; `people enrol` stores people with
  the same model through the same construction.
- One measuring tool that runs the shipped code: the runtime's own speech
  cutter, enrolment rules and matcher. It chooses the model and sets every
  `[speaker_identity]` value, and any deployment can rerun it.
- The work earlier designs and reviews assigned here: the store rules for a
  change of model, the two-voice clip measurement, the enrolment cutter's
  constants, what a mistyped signature key does to a new store, the
  content-free record of turn-audio arrival, and a test per audio path from a
  configuration file to a reported speaker.
- The owner's eleven people enrolled in the runtime from clips, and human
  checklist sections 8 and 10 made performable.

## Non-goals

- Importing voice signatures made elsewhere, from the owner's evaluation
  folder or from the Minutes app. People are enrolled again from audio with
  the runtime's own model and rules.
- A model fallback, or switching models while the gateway runs. A deployment
  names one model.
- The People screen and the SDK people operations (plan 5), meeting-agent
  integration and candidate sets.
- Any change to the identity rules, other than the `people enrol` rule for a
  change of model in Stage 3, or to the matcher, the protocol versions or the
  sidecar protocol. Where the measurement shows a rule does not hold, the
  builder returns to the owner with the figures.
- Resampling in `people enrol`, or a replay detector.
- The live-path evaluation the first design asks for: late-label rate,
  false-enrolment rate, name-claim precision and recall, and the share of
  identity questions answered. It needs people in live sessions, so it follows
  enablement and stays owed.
- The items still open from the plan 4b review: where capture stamps come
  from, guidance after a dropped claim, the WhisperKit conversation a person
  must run, the barge-in output failure and the SenseVoice decode-backlog
  overrun. They are listed under open risks and stay with the owner.

## Anti-goals (failure even if it technically works)

- Model weights, voice audio, voice signatures or a colleague's name in the
  repository, in a test fixture, in a log or in a trace.
- A build or a startup that downloads a model or a native library.
- A threshold with a default, or a threshold copied from another model or
  another tool's score scale.
- Signatures compared across models, model files or audio preparation.
- A measurement that scores one implementation while a different one ships.
- Naming someone wrongly with confidence. The measurement optimises for no
  wrong names first and few unsure turns second.

## The evidence so far

The owner's evaluation folder holds, outside this repository:

- labelled recordings from four days: one remote meeting whose 295 turns carry
  names from the meeting service's participant tiles, and seven one-to-one
  meetings and one interview call labelled by separating the voices in
  recordings where the owner said who was present;
- fifteen voiceprints for eleven people, by person and by kind (heard through
  a call, or in the room on the microphone), made with the WeSpeaker CAM++
  English model on 2 s windows;
- per-person clips of up to 150 s, 16 kHz mono, cut as input for
  `people enrol`.

What those recordings already showed:

- With CAM++ in the owner's own pipeline every held-out window of the remote
  meeting went to the right person. The same person through a call and in the
  room scored 0.68 to 0.82; the closest pair of different people scored 0.66.
- The same model file, scored the way the Minutes app scores it, could not
  separate the team: different people scored up to 0.934. How the audio is
  prepared and pooled decides the result as much as the model does.
- A second model, WeSpeaker ResNet34 with 256 values, separated the team in
  the Minutes app: the same person across two recordings 0.71 and 0.82,
  different people at most 0.50.
- On the 2026-11-04 recording in the first design, ERes2Net and CAM++ agreed
  on 97.7% of segment labels.

Two consequences shape this design. The model is chosen on these recordings
under the runtime's own cutting and pooling, not from published benchmarks or
from another pipeline's figures. And the audio preparation is part of the
model's identity.

## Decisions on the how

**Product owner's:**

- Measure the candidate models on the labelled recordings, build the winner
  into the gateway, then enrol the eleven people by running `people enrol` on
  the clips (2026-12-11).
- Plan 3 turns recordings into signatures to compare models, and that step
  and `people enrol`'s are the same step, built once (enrolment design,
  2026-12-07).
- The enrolment design (2026-12-07) also placed the store work for a change
  of model here.

**Designer's calls (the owner can override):**

### Stage 1: the embedding engine and the measuring tool

- **Candidates.** Four published ONNX files:
  - WeSpeaker CAM++, English, 512 values;
  - WeSpeaker ResNet34-LM, English, 256 values;
  - 3D-Speaker CAM++ `zh_en_16k-common_advanced`, Chinese and English, 192
    values, the only bilingual file published;
  - 3D-Speaker ERes2Net, the variant the owner ran on 2026-10-23 if it can be
    told, otherwise `eres2net_base_200k`, Chinese, 512 values.
- **SpeechBrain ECAPA is not measured unless it can be exported.** The first
  design named it. It has no published ONNX file and its audio preparation is
  its own, so it cannot run through the tool below without a maintained
  export. If a faithful export takes little work it is measured as a fifth
  candidate; otherwise the evaluation note says it was not, and why.
- **A load check comes first.** Before anything else is built, each candidate
  file is loaded in a throwaway Rust program with `tract`, the pure Rust ONNX
  library, and fed about 1 s and about 10 s of audio through one loaded
  model, the 10 s run timed against the 300 ms target. `tract` keeps the
  gates free of a native library and lets every test below run anywhere. If
  any candidate fails, the builder returns with the list and the owner
  decides whether to continue. If none runs, the builder stops, because the
  alternatives change the gates and the packaging: the Rust binding to ONNX
  Runtime is still a release candidate and fetches a native library during the
  build unless told otherwise, and the sherpa-onnx crate does the same and
  applies its own audio preparation.
- **One engine for a closed list of model kinds.** `crates/model-adapters`
  gains an engine that takes 16 kHz mono samples and returns a vector. It
  knows the two publishers' audio preparations: 80-bin Kaldi-style filterbank
  features with the mean removed, with WeSpeaker's Hamming window and samples
  scaled to 16-bit range, or 3D-Speaker's Povey window and samples within
  one. The output size is read from the model. It knows nothing of people,
  the store or the trait.
- **Where the trait is implemented.** `conversation-runtime` depends on
  `conversation-model-adapters`, so the engine cannot implement the runtime's
  `VoiceEmbedder`. A thin implementation in `crates/runtime` wraps the engine,
  where the gateway and the probe both reach it. The trait
  (`crates/runtime/src/speaker_stage.rs`) does not change.
- **Note, 14 December 2026.** The engine, the filterbank and `ModelVoiceEmbedder`
  now live in their own crate, `crates/speaker-embedding`
  (`conversation-speaker-embedding`), with their tests and fixtures. `tract`
  registers operators and kernels with static constructors, so every binary
  that linked the adapters crate carried the model library even if it never
  embedded. Only the gateway and the speaker probe depend on the new crate.
  Names, behaviour and error sentences are unchanged.
- **Parity with the publisher.** For each kind, the engine's output for fixed
  generated signals must match the publisher's reference code on the same
  model file, by cosine similarity of at least 0.999. The signals and the
  reference vectors are numbers from noise and tones, never a voice, and are
  kept as a fixture. The check needs the model file, so it runs when an
  environment variable names that file and is skipped otherwise, as the
  SenseVoice tests are.
- **The probe.** A new binary beside the existing probes, working title
  `conversation-speaker-probe`. It reads a manifest the deployer writes: audio
  files, sample ranges, an integer label and a condition tag for each, and
  which entries enrol and which are scored. It enrols each label through the
  runtime's own speech cutter and file-enrolment rules, scores items with the
  runtime's own matcher, and prints numbers: per item its label, the best
  label, the best score and the runner-up score; given candidate values, the
  counts of confident and correct, confident and wrong, possible and unknown;
  what each enrolment run kept, dropped and refused; and the time each
  embedding took. It prints no name, no path and no signature.
- **The probe's store.** The enrolment rules and the matcher work on a people
  store, and the only one is a database file. The probe makes one in a
  temporary directory with a random key and deletes it when it ends. It never
  opens a deployment's store.
- **Media-bridge items.** Audio on the media-bridge path reaches the gateway
  at 24 kHz and is brought to 16 kHz there. Manifest items tagged as
  media-bridge are given at 24 kHz and pass through that same code, so they
  are scored as the gateway would hear them.
- **Why the probe is in the repository.** The configuration demands that every
  value come from the deployment's own measurement. Without a tool that runs
  the shipped code no deployer can do that.

### Stage 2: the measurement

Run on the owner's Mac with a manifest made from the evaluation folder. The
manifest, the names and the per-person results stay there.

- **Two voices in one clip, first.** Clips are made in which two labelled
  people alternate every few seconds, at several lengths. No model or value
  is chosen yet, so this is run for every candidate that passed the load
  check, and the report gives, by clip length, the share of windows kept
  across a range of `anchor_score` values, two-voice and one-voice clips side
  by side. It also says how much speech the cutter's level gate keeps and
  drops on ordinary clips. The owner then
  chooses between the cutter as built, windows that never span a removed
  pause, and a minimum number of windows before one clip can make a person
  mature (enrolment design, decision 12). The cutter's constants
  (`crates/runtime/src/speaker_windows.rs`) change only if clips lose speech
  or keep silence. Whatever changes is built before the rest of this stage,
  so every figure below is measured with the cutter that ships.
- **Items.** One item is one labelled turn cut the way the live path delivers
  it: 16 kHz mono, at most its last 10 s, at whatever length it has. The
  stage embeds every turn, however short. Within each recording the
  even-numbered turns tune the values and the odd-numbered turns are held
  out.
- **Enrolment.** A person is enrolled from a different recording than the
  item wherever that person has two recordings. Where they have one, from the
  tuning turns of that recording, and those results are reported apart as
  weaker evidence.
- **Conditions.** Room against room, call against call, the two crossed, and
  media-bridge items. Four of the eleven people have both a call voice and a
  room voice, so the crossed figures rest on four people and say so.
- **Holding two voices for one person.** For those four the report compares
  three ways: a second clip added with `--person`, which for a mature person
  is kept only as refinement samples up to `refinement_cap`; one clip made
  of both kinds; and one kind alone. For each it says what `people enrol`
  kept and refused and how the held-out items of both kinds then score. It
  says the same for a second clip of the same kind from another recording.
- **Unknown voices.** Each person is left out of the enrolled set in turn.
  An item of theirs that comes out confident for anyone is a wrong name. One
  that comes out possible is counted apart: the companion asks instead of
  asserting.
- **Short anchors.** Live, a new person's anchor is the turn in which they
  said their name, about a second long. `anchor_score` is measured that way:
  one short turn as the anchor, against the same person's other turns and
  against everyone else's.
- **How much speech makes a person.** Each person is enrolled from 5, 10, 20,
  30 and 60 s of their clip, and the held-out scores are reported for each
  length. `maturity_speech_ms` is proposed from that curve.
- **Picking a model's values.** Over the tuning items, unknown voices
  included, take the `confident_score` and `margin` with no wrong name and
  the fewest unsure items. Then score the held-out items once. If a held-out
  item is named wrongly, raise the values to the next setting at which
  neither half has a wrong name, and say in the report that the held-out
  half was used, so its figures are no longer an independent check.
- **What is reported, per model.** At those values, the share of held-out
  items named wrongly, named correctly and left unsure; the gap between the
  lowest same-person score and the highest different-person score; the same
  figures by turn length (under 1.5 s, 1.5 to 3 s, over 3 s) and by
  condition; the time to embed a 10 s turn; and the model's licence terms as
  published.
- **Choosing the model.** The model with the fewest unsure held-out items at
  its values wins; a tie goes to the faster one. The owner drops any model
  whose terms do not fit his use and confirms the choice.
- **The other values.** `possible_score`, `anchor_score`, `min_sample_ms`,
  `maturity_speech_ms` and `file_min_kept_share` are proposed from the
  probe's output and set by the owner. `refinement_cap` is proposed from the
  number of samples a second clip needs, and the note says that those samples
  use up the room live refinement would have had. `wait_ms` starts from the
  measured embedding time plus an allowance for the name-claim call, and is
  revisited after the first live sessions. The two-voice clips are then run
  again at the chosen model and values, and the owner sees that result before
  anyone is enrolled in Stage 5.
- **Latency target.** A 10 s turn embeds in under 300 ms at the 95th
  percentile on the owner's Mac. The owner sets the pass line from the
  figures; this is the proposal.
- **Limits of the result.** Eleven people and a handful of recordings bound a
  wrong-name rate only loosely: no wrong names in N items supports a rate
  below about 3 in N, no better. The report states N.
- **If the rules do not hold.** If the best model names fewer than half of
  the held-out turns of 3 s or more, or none of the three ways holds both a
  call voice and a room voice for a person, the builder brings the figures to
  the owner. No rule or matcher change is made inside this plan.
- **The record.** `docs/` gains a note on the method and how to run the
  probe, with the totals of this one measurement as evidence from one
  deployment. It has no row per person, no chosen model and no values; those
  stay with the owner.

### Stage 3: the gateway accepts the section

- **Three keys.** `[speaker_identity]` gains `model`, one of the engine's
  kinds; `model_path`, an absolute path; and `model_sha256`, the file's
  digest. They are added to schema version 3 without a new version: no
  released build has ever accepted the section, so no working configuration
  changes meaning.
- **Fail closed.** Startup stops, with a content-free configuration error,
  when the file is missing, its digest differs, it does not load, or it does
  not give one vector for a test input. The digest in the configuration makes
  a replaced file a loud failure.
- **Who loads the model.** Starting the gateway, validating a configuration
  and `people enrol` check the digest and load the model. `people list` and
  `people delete` need only `[memory]` and never open the model file.
- **A mistyped key on a new store.** Today the first load binds the store to
  whatever key it is given, for good. After this work a store that holds no
  voice signature is bound again to the key supplied; once it holds one, the
  key is fixed.
- **What a signature is bound to.** The `SignatureModel` of every stored
  signature is the kind's name, which changes whenever that kind's audio
  preparation changes, with the file's digest as its version.
- **Running it.** The model is loaded once at startup. A turn's embedding runs
  off the async threads, honours cancellation, and stays inside the existing
  `wait_ms` bound, after which the turn proceeds as unsure as it does today.
- **A change of model.** Today a person's limit of 64 samples counts samples
  of every model, and `people enrol` refuses a mature person who has no
  sample from the current model. Two rules change, and nothing else:
  1. The limit bounds a person's samples of one model, in the store and in
     the room `people enrol` works out.
  2. `people enrol --person`, or `--owner`, on a person with no sample from
     the current model runs the rules for a person with no voice. A mature
     person stays mature, and the run is refused unless the speech it keeps
     reaches `maturity_speech_ms` on its own. A clip that resembles another
     known person marks the target for review.

  The mature flag is never cleared. That is what keeps such a person safe
  while they have no voice: they are matched by nobody, and a stranger who
  claims their name is asked whether they are someone new with that name,
  and a yes creates a second, flagged person with no memories
  (`crates/runtime/src/speaker_claims.rs`). The identity engine, the matcher
  and the claim rules are untouched.
- **The refusal goes.** `voice_embedding_model_unavailable` is removed. The
  gateway and the `people` mode receive the embedder from one construction in
  `GatewayConfig`. The loader that takes a scripted embedder stays for the
  tests that need one. The tests that assert the refusal sentence today are
  rewritten to assert the four startup failures, and their configuration
  fixtures gain the three keys.

### Stage 4: the items moved from plan 4d

- **The turn-audio record.** `[speaker_identity]` gains an optional
  `turn_audio_record`, an absolute path. When set, the gateway appends one
  line for each hypothesis, each final and each turn-audio arrival in a voice
  session: milliseconds since the session started, the kind, the segment id,
  and for turn audio the final-segment count, the sample count, `speech_ms`
  and the playback flag. Hypothesis and final lines are there because
  checklist section 8 asks a person to confirm that turn audio arrives after
  its finals and before the next turn's hypotheses. Playback-rendered and
  speech-start lines are left out: section 8 needs only the flag's value, and
  section 9 is the check of the flag against playback on hardware.
- **Where it is written.** Where the gateway reads the sidecar's frames, as
  each arrives, and not where the stage later asks for a turn's audio; a line
  written at the asking would follow its finals by construction and would
  miss a frame nobody asked for.
- **Its limits.** The file is created with owner-only permissions. It carries
  no samples, words, names or signatures. A write failure stops the record
  for that session and never touches the session. Speaker identity always
  selects a version 2 sidecar session, so the key cannot meet a version 1
  session. The media-bridge path writes nothing: its audio is cut from recent
  capture when the stage asks, so there is no arrival to record.
- **The configuration-to-speaker tests.** Each starts from a configuration
  file and ends at a reported speaker, loading a toy model file made for the
  tests: a few kilobytes of arithmetic with a real model's input and output
  shape and no trained weights, so the real loader, audio preparation and
  inference library run. Generated signals stand in for voices.
  - Sidecar turn audio goes through `GatewayConfig::load` with no test seam.
    It also proves that the voice configuration hands its turn-audio handle
    to the sidecar, without which the session would run at version 1 and
    every turn would wait out `wait_ms`.
  - Media-bridge audio exists only in the online profile, and an online
    configuration refuses loopback endpoints. That test goes through the
    scripted provider entry, which substitutes the peers, and its command is
    added to the gates in `AGENTS.md`. This is the online run plan 4b
    deferred.
- **Checklist and documents.** Sections 8 and 10 of the human checklist lose
  their "cannot be performed yet" paragraphs and keep "not yet performed".
  `docs/people-command.md`, the example configuration, `AGENTS.md` and
  `ROADMAP.md` are brought in line.

### Stage 5: the owner's own deployment

Not repository work, and nothing from it is committed:

- the private configuration moved to schema version 3 with
  `[speaker_identity]`, the measured values, the model's kind, path and
  digest, and a signature key created on the owner's Mac;
- the owner enrolled with `--owner` from his own clip, the other ten with
  `--name`, and a second clip of the other kind added with `--person` where
  the Stage 2 figures show it is kept and helps;
- checklist sections 8 and 10 and the first design's native check, each
  performed by a person and recorded as performed only then. Section 9 needs
  neither the gateway nor the model and can be performed at any time.

### Order and stops

One implementation plan covers Stages 1 to 4. It has three places where the
builder stops for the owner: after the load check, if `tract` cannot run the
candidates; after the two-voice measurement, for the cutter option; and after
the main measurement, for the model, the values and anything the rules did
not hold for. Stage 4 and the configuration work in Stage 3 do not depend on
which model wins, because the engine carries every measured kind.

## Constraints from the existing system

- Traces and logs are content-free. The probe's output and the turn-audio
  record follow the same rule.
- Configuration fails closed: unknown keys, out-of-range values, a missing
  key or a missing model stop startup. No model fallback.
- No personal settings in the repository: no measured value, model path,
  manifest or absolute home-directory path.
- Recording is never degraded by an optional consumer; neither is a voice
  session by the turn-audio record.
- Signatures are computed and matched on the Mac in every privacy mode.
- `people enrol` takes 16 kHz mono 16-bit PCM WAV of at most 10 minutes and
  cuts speech into 5 s windows. The live path delivers at most the last 10 s
  of a turn and embeds every turn, so the model must work from a turn of
  about a second up to 10 s; `min_sample_ms` limits only which turns become
  samples.
- The matcher keeps one centroid per person, the normalised mean of that
  person's samples, and a name is confident only when it leads the runner-up
  by the margin (`crates/runtime/src/speaker_matching.rs`).
- The gates in `AGENTS.md` run without a real model file and without network
  access.

## Acceptance

- The load check's result is recorded, and the engine passes parity for each
  kind on the owner's Mac with the real model files.
- The method note is in `docs/`, the owner has confirmed the model and set
  the values, and at those values the probe names no item wrongly in either
  half.
- With a configuration naming a model file, the gateway starts, and each of
  the four startup failures stops it with its own content-free error.
- The configuration-to-speaker tests pass in the gates on both audio paths.
  Every other speaker-identity test still passes, except those that asserted
  the refusal, which now assert the startup failures.
- A new store bound with a mistyped key is usable after the key is
  corrected.
- After a change of model file the owner and a mature person are each
  enrolled again from a clip with their memories kept, a clip short of
  maturity is refused, and a spoken claim of the name of a mature person who
  has no voice yet reaches none of that person's memories.
- `people enrol` stores a person from a clip and `people list` shows them; a
  later session reports that person as the speaker.
- Human observations stay unperformed in the checklist until a person
  performs them.

## Open risks

- **A small, uneven set of voices.** Three of the fifteen voiceprints rest on
  under 30 s of speech and several people have one recording. Values set on
  this set lean towards unsure and are remeasured as recordings are added.
- **Call against room.** With CAM++ in the owner's pipeline the lowest score
  for one person across the two kinds is 0.68 and the highest score between
  two different people is 0.66. Under the runtime's rules a second clip of
  the other kind is kept only where it already matches the person, so it may
  be refused exactly where it is needed. Stage 2 measures this before anyone
  is enrolled.
- **Language.** Two candidates were trained on English speech and one on
  Chinese only; the owner's conversations are mostly Chinese with English
  mixed in.
- **Licences.** The English candidates were trained on VoxCeleb, which is
  published for research purposes under CC BY 4.0, and WeSpeaker says its
  models follow the dataset's licence while one of its model pages is tagged
  Apache 2.0. The 3D-Speaker files are published as Apache 2.0 and do not name
  their largest training sets. The repository ships no weights; whether the
  terms fit a deployment is the deployer's decision, and here the owner's.
- **The media-bridge path is the least examined.** Its audio is resampled
  before it is embedded, which Stage 2 measures, and its playback flag is
  computed on the gateway's own clock and was not examined when the sidecar's
  was fixed.
- **What a change of model costs until plan 5.** The new voice is never
  compared with the old one, so a wrong clip enrolled onto a person who has
  memories is undone only by deleting that person. After each change
  everyone, the owner included, is "someone new" until enrolled again, one
  run each. And a person who matured from live speech and has no clip stays
  without a voice; nobody is in that position today.
- **The pure Rust library may not run the candidates.** The one public report
  of it with these model families is a failure from 2024 on an older version.
  The load check answers this before anything depends on it.
- **Biometric data of colleagues.** Enrolling people from meeting recordings
  stores their voice signatures without their having named themselves to the
  companion. The first design left consent and retention with the deployer;
  that has not changed.
- **Still open before the owner turns the feature on for daily use:** whether
  capture stamps should come from the tap's own time, the playback margin on a
  wireless headset (checklist section 9), guidance after a dropped claim, the
  owner's yes or no on the three plan 4c rulings, the live-path evaluation,
  and the three defects named under non-goals.

## Left to the builder

- How each kind's audio preparation is implemented, with an existing crate or
  written here, and tested.
- The probe's manifest format, argument names and output layout, within
  "numbers only".
- The kinds' names and how the digest is computed and cached.
- The toy model's contents and how it is produced reproducibly. Its test
  signals need to vary over time: with the mean removed, a steady tone gives
  features near zero.
- The record's line format and where in the session it is written.
- How an input too short for the model is reported to the stage.
- Where the 24 kHz to 16 kHz code lives so that the gateway and the probe
  share it.
