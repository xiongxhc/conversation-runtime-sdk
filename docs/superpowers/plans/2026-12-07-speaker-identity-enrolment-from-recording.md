# Speaker Identity: Enrolment from a Recording Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An owner-run mode of the gateway binary that lists people, deletes a person, and enrols one person's voice from one audio file into the people store under the live enrolment rules.

**Architecture:** The memory crate gains a record of where a sample came from (schema version 3) and one operation that writes a whole enrolment in a single transaction. The runtime crate gains a speech-window cutter, the pure enrolment rules, and an orchestrator that embeds windows and calls the store once. The gateway binary gains a `people` mode that loads the gateway's own configuration and prints a report. No protocol frame, SDK type or Swift code changes.

**Tech Stack:** Rust (rusqlite, tokio), the existing `PeopleStore`, `VoiceEmbedder`, `VoiceDirectory`, `IdentityPolicy`.

**Spec:** `docs/superpowers/specs/2026-12-07-speaker-identity-enrolment-from-recording-design.md`. Its "Review decisions" section is binding where it is more specific than the sections above it.

## Global Constraints

- All or nothing: a run that is refused or fails stores no person and no sample.
- The runtime stores only signatures its own `VoiceEmbedder` computed in this run. No path accepts a vector from outside.
- No log or trace line is written by the `people` mode. Standard error carries fixed sentences only: no names, no file names or paths, no audio, no signature values, no configured values. Names appear only in the report on standard output.
- Configuration fails closed: unknown keys, a missing section, a missing or wrong key and invalid thresholds stop the command before any audio is read. No default threshold, no fallback model.
- Nothing said in a conversation can reach these operations: no protocol frame, no session command, no SDK type. `run_people_command` has exactly one production caller, `main`.
- Store limits hold: `MAX_PEOPLE` 256, `MAX_SIGNATURES_PER_PERSON` 64, `MAX_NAMES_PER_PERSON` 16. Anchor and enrolment samples stay immutable.
- Audio in is 16 kHz mono 16-bit PCM WAV. Anything else is refused; there is no resampling.
- In a build without an embedding model, `people enrol` refuses with the sentence `voice_embedding_model_unavailable` already produces (`apps/runtime-gateway/src/config.rs`). `list` and `delete` work without a model.
- No personal values: tests, fixtures, examples and documents use generic names (`Jack`, `Chris` as already used in tests), generated audio and temporary paths. No absolute home-directory path in any committed file.
- Commit messages carry no `Co-Authored-By` line. Nothing is pushed.
- Gates before a task is called done: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test -p <crate> --locked` for every crate the task touched, run in the foreground.

## Not in this plan

- The measured check with a real embedding model, and the values of `file_min_kept_share` and the speech gate's constants that come from it. They need the model plan 3 supplies and are added to plan 3. That measurement includes clips in which two people alternate every few seconds, with how often they are accepted by clip length, and the choice it informs between the cutter as built, windows that never span a removed pause, and a minimum number of windows before one clip can make a person mature (spec, review decision 12).
- The native human check. It is written into `docs/HUMAN-CHECKLIST.md` as not yet performed (Task 7).

## Review Focus

Each line is an input the spec implies and is pinned by a named test in the task shown.

1. A clip that is all silence or below the gate: refused as no speech, nothing stored (Tasks 3, 5).
2. A WAV with a valid header and broken data: truncated, odd byte count, a zero or `0xFFFFFFFF` data length: refused as a format error without a panic (Task 7).
3. An embedding that is empty, non-finite, all zero, or a different size from the stored signatures: the run fails and stores nothing (Task 5).
4. A name that normalises to nothing or is longer than 128 bytes: refused before the audio file is opened (Tasks 5, 7).
5. The target gains a sample from a live session between the run's read and its write: refused as changed, nothing stored (Tasks 2, 5).
6. `--person 1`: the owner by identifier follows the owner's rules, never the ordinary person's (Tasks 5, 7).

---

### Task 1: Record where a sample came from (schema version 3)

**Files:**
- Create: `crates/memory/migrations/0003_signature_source.sql`, `crates/memory/tests/fixtures/memory-v2.sqlite3`
- Modify: `crates/memory/src/sqlite.rs`, `crates/memory/src/signatures.rs`, `crates/memory/src/sqlite/signatures.rs`, `crates/memory/src/lib.rs`, `crates/runtime/src/speaker_identity.rs` (`draft`, lines 522-537), every test that calls `VoiceSignatureDraft::new` or `source_session()`
- Test: `crates/memory/tests/schema_upgrade.rs`, `crates/memory/tests/signatures.rs`, `crates/memory/tests/sqlite_schema.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const SCHEMA_VERSION: u32 = 3;
  #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
  pub struct EnrolmentRunId(u64);            // new(u64) -> Self, get(self) -> u64, both const
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum SignatureSource { Conversation(SessionId), File(EnrolmentRunId) }
  VoiceSignatureDraft::new(model, role, embedding, speech_ms, created_at, source: SignatureSource)
  VoiceSignature::source(&self) -> SignatureSource      // source_session() is removed
  ```

- [ ] **Step 1: Before changing any source, generate the version 2 fixture.** With the code as it stands, write a throwaway test that initialises a store in a temporary directory, creates a person named `Jack`, adds two signatures (`ecapa`/`1`, roles anchor and enrolment, embeddings `[0.25, -0.5, 1.0]` and `[1.0, 0.0, 0.0]`, session 7) under the key of 64 `a` characters, and copies the database file to `crates/memory/tests/fixtures/memory-v2.sqlite3`. Checkpoint the WAL first so the single file is complete. Delete the throwaway test.

- [ ] **Step 2: Write the failing tests.**

  In `schema_upgrade.rs`, mirroring each version 2 upgrade test that file already has:
  ```rust
  #[test] fn a_version_2_store_upgrades_in_place_and_marks_every_sample_as_from_a_conversation()
  // open a copy of memory-v2.sqlite3; PRAGMA user_version == 3;
  // signatures(key_a, ecapa/1) has 2 rows, both source() == SignatureSource::Conversation(SessionId::new(7)),
  // embeddings equal the fixture's values (the ciphertext still opens).
  #[test] fn a_version_1_store_upgrades_through_version_2_to_version_3()
  #[test] fn a_new_store_and_an_upgraded_store_have_the_same_schema()      // compare sqlite_master sql for voice_signatures
  #[test] fn a_failed_version_3_upgrade_leaves_the_file_at_version_2()     // same technique the version 2 failure test uses
  #[test] fn two_processes_opening_a_version_2_store_upgrade_it_once()     // open twice; schema_migrations has one row for version 3
  ```
  In `signatures.rs`:
  ```rust
  #[test] fn a_file_sample_round_trips_its_run_identifier()
  // add a draft with SignatureSource::File(EnrolmentRunId::new(1_700_000_000_000)); read back equal.
  #[test] fn a_source_kind_outside_conversation_and_file_is_refused_by_the_schema()
  // direct SQL UPDATE voice_signatures SET source_kind = 'tape' fails.
  ```
  Update the existing "newer than this runtime" test to use version 4.

- [ ] **Step 3: Run them.** `cargo test -p conversation-memory --locked`. Expected: the new tests fail to compile (`SignatureSource` not found).

- [ ] **Step 4: Implement.**
  - `0003_signature_source.sql` is one statement: `ALTER TABLE voice_signatures ADD COLUMN source_kind TEXT NOT NULL DEFAULT 'conversation' CHECK (source_kind IN ('conversation', 'file'));`
  - `upgrade_to_version_3` follows `apply_version_2`'s shape without the foreign-key switch: immediate transaction, return if `user_version != 2`, run the migration, record its checksum, set `user_version` to 3. `open` validates and upgrades 1 to 2 to 3 and 2 to 3; `initialize_database` ends at 3 by the same path.
  - `insert_signature` writes `source_kind` and puts the session or run identifier in `source_session_id`; `read_signatures` reads both back into `SignatureSource`. The AAD is unchanged.
  - Update `speaker_identity.rs` `draft` to pass `SignatureSource::Conversation(self.session)`, and every test caller.

- [ ] **Step 5: Run.** `cargo test -p conversation-memory -p conversation-runtime -p conversation-runtime-gateway --locked`, then fmt and clippy. Expected: all pass.

- [ ] **Step 6: Commit.** `git add crates apps && git commit -m "feat(memory): record whether a voice sample came from a conversation or a file"`

---

### Task 2: Write a whole enrolment in one transaction

**Files:**
- Modify: `crates/memory/src/people.rs`, `crates/memory/src/sqlite/people.rs`, `crates/memory/src/sqlite/signatures.rs`, `crates/memory/src/lib.rs`, every other `impl PeopleStore` in the workspace (find with `grep -rn "impl PeopleStore"`)
- Test: `crates/memory/tests/enrolment.rs` (new)

**Interfaces:**
- Consumes: Task 1's `SignatureSource`, `VoiceSignatureDraft`.
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
  pub struct SignatureSourceCounts { pub conversation: usize, pub file: usize }
  pub enum EnrolmentSubject {
      New(NewPerson),
      Existing { person: PersonId, expected_signatures: usize, expected_maturity: PersonMaturity },
  }
  pub struct EnrolmentBatch { pub subject: EnrolmentSubject, pub samples: Vec<VoiceSignatureDraft>, pub mark_mature: bool }
  trait PeopleStore {
      /// Creates the person when the subject is new, stores every sample in order and sets
      /// maturity, in one transaction. Any refusal stores nothing.
      fn apply_enrolment(&self, key: &SignatureKey, batch: EnrolmentBatch) -> MemoryStoreResult<Person>;
      /// Samples per person across every model, for people who hold at least one, by person.
      fn signature_source_counts(&self) -> MemoryStoreResult<Vec<(PersonId, SignatureSourceCounts)>>;
  }
  ```
  Refusals, by `MemoryStoreErrorKind`:

  | Condition | Kind |
  |---|---|
  | `samples` is empty | `Conflict` |
  | New: the name key is held by anyone, as a name or an alias | `Conflict` |
  | New: the store holds `MAX_PEOPLE` | `LimitExceeded` |
  | Existing: no such person | `NotFound` |
  | Existing: sample count (every model) or maturity differs from the expected values | `Conflict` |
  | held + `samples.len()` exceeds `MAX_SIGNATURES_PER_PERSON` | `LimitExceeded` |
  | key differs from the store's | `KeyMismatch` |

  `expected_signatures` counts samples of every model. A new person is created provisional with `needs_review` as given. `mark_mature` sets maturity to mature; false leaves it as it is.

- [ ] **Step 1: Write the failing tests** in `crates/memory/tests/enrolment.rs`, one per table row plus:
  ```rust
  #[test] fn a_new_person_and_all_their_samples_appear_together()            // person, names, 3 samples in order, provisional
  #[test] fn mark_mature_is_applied_in_the_same_write()
  #[test] fn an_existing_person_gains_the_samples_and_keeps_their_names()
  #[test] fn a_refused_batch_stores_no_person_and_no_sample()               // for each refusal: people() and counts unchanged
  #[test] fn a_target_that_gained_a_sample_since_it_was_read_is_refused()    // expected_signatures 1, store holds 2 -> Conflict
  #[test] fn the_sample_limit_counts_samples_of_every_model()               // 63 of model A + 2 of model B -> LimitExceeded, none stored
  #[test] fn counts_split_samples_by_source_across_models()
  #[test] fn the_first_enrolment_binds_the_key_and_a_different_key_is_refused()
  ```

- [ ] **Step 2: Run.** `cargo test -p conversation-memory --test enrolment --locked`. Expected: compile failure, `apply_enrolment` not found.

- [ ] **Step 3: Implement** `apply_enrolment` as one `TransactionBehavior::Immediate` transaction that reuses `check_key`, `insert_name` and the insert statement of `insert_signature` (factor the insert into a function taking a `&Transaction`; do not copy the SQL). Implement `signature_source_counts` with one grouped query. Add both to every other `PeopleStore` implementer.

- [ ] **Step 4: Run.** `cargo test -p conversation-memory --locked` and the crates of any other implementer you touched, then fmt and clippy. Expected: all pass.

- [ ] **Step 5: Commit.** `git commit -m "feat(memory): write a whole voice enrolment in one transaction"`

---

### Task 3: Cut a clip into windows of speech

**Files:**
- Create: `crates/runtime/src/speaker_windows.rs`
- Modify: `crates/runtime/src/lib.rs`
- Test: `crates/runtime/tests/speaker_windows.rs` (new)

**Interfaces:**
- Produces:
  ```rust
  pub const SPEECH_FRAME_SAMPLES: usize = 320;        // 20 ms at 16 kHz
  pub const SPEECH_WINDOW_SAMPLES: usize = 80_000;    // 5 s
  pub const SPEECH_GATE_RELATIVE: f32 = 0.1;          // of the 95th-percentile frame level
  pub const SPEECH_GATE_FLOOR: f32 = 0.001;
  pub const SPEECH_BRIDGE_FRAMES: usize = 15;         // a pause under 300 ms stays in the speech
  #[derive(Clone, Debug, PartialEq)]
  pub struct SpeechWindow { pub samples: Vec<f32>, pub speech_ms: u32 }
  #[derive(Clone, Debug, PartialEq)]
  pub struct SpeechWindows { pub windows: Vec<SpeechWindow>, pub dropped_ms: u32 }
  /// `samples` is 16 kHz mono.
  pub fn speech_windows(samples: &[f32], min_sample_ms: u32) -> SpeechWindows
  ```
  The algorithm, exactly:
  1. Split into whole 320-sample frames; a trailing partial frame is discarded. A frame's level is its RMS; a frame holding a non-finite sample has level 0.
  2. Sort the levels ascending; `p95` is the level at index `ceil(0.95 * n) - 1`. The gate is `max(SPEECH_GATE_FLOOR, SPEECH_GATE_RELATIVE * p95)`. A frame is loud when its level is at or above the gate.
  3. A run of fewer than `SPEECH_BRIDGE_FRAMES` quiet frames between two loud frames is speech. Every other quiet frame is silence.
  4. Join the speech frames in order and cut the result into consecutive windows of `SPEECH_WINDOW_SAMPLES`. The last, shorter window is kept when `len * 1000 / 16000 >= min_sample_ms`; otherwise it is dropped and its milliseconds are `dropped_ms`. `speech_ms` is `len * 1000 / 16000`.

- [ ] **Step 1: Write the failing tests** (`min_sample_ms` 1500 throughout; `s(v, seconds)` is a helper returning that many seconds of the constant value `v`):
  ```rust
  #[test] fn twelve_seconds_of_speech_become_three_windows()
  // s(0.5, 12): lengths [80_000, 80_000, 32_000], speech_ms [5000, 5000, 2000], dropped_ms 0
  #[test] fn a_last_window_under_the_minimum_is_dropped_and_counted()
  // s(0.5, 6): one window of 80_000, dropped_ms 1000
  #[test] fn a_long_silence_is_removed()
  // s(0.5, 2) + s(0.0, 1) + s(0.5, 2): one window of 64_000
  #[test] fn a_short_pause_stays_in_the_speech()
  // s(0.5, 2) + 3_200 zeros + s(0.5, 2): one window of 67_200
  #[test] fn silence_alone_gives_no_window()
  // s(0.0, 10) and an empty slice: windows empty, dropped_ms 0
  #[test] fn quiet_noise_beside_speech_is_not_speech()
  // s(0.01, 5) + s(0.5, 5): one window of 80_000 whose first sample is 0.5
  #[test] fn a_uniformly_quiet_clip_is_still_speech()
  // s(0.002, 5): one window of 80_000
  #[test] fn a_trailing_partial_frame_is_discarded()
  // s(0.5, 2) plus 160 samples: one window of 32_000
  #[test] fn two_stretches_of_five_seconds_become_two_windows_in_order()
  // s(1.0, 5) + s(2.0, 5): first samples [1.0, 2.0]
  #[test] fn a_non_finite_sample_silences_only_its_frame()
  ```

- [ ] **Step 2: Run.** `cargo test -p conversation-runtime --test speaker_windows --locked`. Expected: compile failure.
- [ ] **Step 3: Implement** `speech_windows` as the four steps above; export the items from `lib.rs`.
- [ ] **Step 4: Run** the test file, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(runtime): cut a clip into windows of speech"`

---

### Task 4: The enrolment rules

**Files:**
- Create: `crates/runtime/src/speaker_enrolment.rs`
- Modify: `crates/runtime/src/lib.rs`
- Test: `crates/runtime/tests/speaker_enrolment_rules.rs` (new)

**Interfaces:**
- Consumes: `VoiceDirectory`, `IdentityPolicy`, `classify`, `cosine`, `VoiceEvidence` (`crates/runtime/src/speaker_matching.rs`).
- Produces:
  ```rust
  #[derive(Clone, Debug, PartialEq)]
  pub struct WindowVoice { pub embedding: Vec<f32>, pub speech_ms: u32 }
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum TargetVoice {
      /// No sample from the current model.
      None,
      Provisional(PersonId),
      /// A mature person, or the owner, who has a voice.
      Trusted(PersonId),
  }
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub struct EnrolmentRoom { pub enrolment: usize, pub refinement: usize }
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub struct KeptWindow { pub index: usize, pub role: SignatureRole }
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum EnrolmentRefusal {
      NoSpeech, InvalidName, NameTaken, UnknownPerson, MatureWithoutCurrentModel,
      MatchesAnotherPerson(PersonId), NotOneVoice,
      DoesNotMatchTarget { closest: Option<PersonId> },
      NoRoom, PeopleLimit, StoreChanged,
  }
  #[derive(Clone, Debug, PartialEq)]
  pub struct FileEnrolmentDecision {
      pub kept: Vec<KeptWindow>,   // in storing order; the anchor first when there is one
      pub not_matching: usize,
      pub over_limit: usize,
      pub refusal: Option<EnrolmentRefusal>,   // Some means kept is empty
  }
  /// Every window's embedding is usable and has the directory's dimension; the caller checks.
  pub fn decide_file_enrolment(
      target: TargetVoice, windows: &[WindowVoice], directory: &VoiceDirectory,
      policy: &IdentityPolicy, min_kept_share: f32, room: EnrolmentRoom,
  ) -> FileEnrolmentDecision
  ```
  The rules:
  - No windows: `NoSpeech`.
  - `TargetVoice::None`:
    1. The clip's voice is the normalised mean of the normalised window embeddings. If `classify` of its directory scores is `Confident { person, .. }`: `MatchesAnotherPerson(person)`.
    2. The anchor is the window with the highest mean cosine to all windows; ties go to the lowest index.
    3. A window passes when its cosine to the anchor is at least `anchor_score` and no person in the directory scores above that cosine.
    4. Fewer passing windows than the share: `NotOneVoice`.
    5. Kept: the anchor with `SignatureRole::Anchor`, then the other passing windows in clip order with `Enrolment`, `room.enrolment` in total.
  - `TargetVoice::Provisional(p)`: a window passes when `directory.anchor(p)` exists, its cosine to that anchor is at least `anchor_score`, and `p` is first in its directory scores. Kept as `Enrolment` in clip order, up to `room.enrolment`.
  - `TargetVoice::Trusted(p)`: a window passes when `classify` of its scores is `Confident { person: p, .. }`. Kept as `Refinement` in clip order, up to `room.refinement`.
  - For a target with a voice, fewer passing windows than the share is `DoesNotMatchTarget { closest }`, where `closest` is the person the clip's voice is confident or possible for, when that is not `p`.
  - The share test is `passed as f32 / windows.len() as f32 >= min_kept_share`, applied before room.
  - Passing windows beyond the room are `over_limit`. Windows that did not pass are `not_matching`. If the share passes and the room for the target's role is 0: `NoRoom`.

- [ ] **Step 1: Write the failing tests.** Policy: `confident_score 0.80, possible_score 0.60, margin 0.10, anchor_score 0.85, min_sample_ms 1500, maturity_speech_ms 5000, refinement_cap 3`; share 0.75. Build directories from `VoiceSignature`s in a temporary `SqliteMemoryStore`, as `crates/runtime/tests/speaker_matching.rs` does.
  ```rust
  fn no_windows_is_no_speech()
  fn a_clean_clip_for_a_new_person_keeps_every_window_with_one_anchor_first()
  fn the_anchor_is_the_most_typical_window_not_the_first()          // an outlier first window never becomes the anchor
  fn a_clip_that_is_confidently_someone_else_is_refused_and_names_them()
  fn a_two_voice_clip_is_not_one_voice()                           // half the windows on each of two orthogonal voices
  fn a_window_another_known_person_matches_better_is_not_kept()
  fn one_stray_window_in_four_still_passes_the_share_and_is_counted() // 3 of 4 at share 0.75: kept 3, not_matching 1
  fn window_order_does_not_change_which_windows_are_kept()          // reverse the windows: same set of kept voices
  fn a_provisional_person_keeps_windows_near_their_stored_anchor()
  fn a_provisional_person_with_no_stored_anchor_keeps_nothing()
  fn a_window_near_the_anchor_but_best_matched_by_someone_else_is_not_kept()
  fn a_mature_person_keeps_only_confident_windows_as_refinement()
  fn a_similar_voice_that_is_only_possible_for_a_mature_person_is_refused()   // every window Possible: DoesNotMatchTarget
  fn a_clip_of_someone_else_names_the_closer_person_in_the_refusal()
  fn kept_windows_stop_at_the_room_and_the_rest_are_over_limit()
  fn no_room_for_the_targets_role_is_a_refusal()
  fn an_empty_directory_never_refuses_a_new_person_as_someone_else()
  ```

- [ ] **Step 2: Run.** `cargo test -p conversation-runtime --test speaker_enrolment_rules --locked`. Expected: compile failure.
- [ ] **Step 3: Implement** `decide_file_enrolment`. It reads nothing but its arguments and never logs.
- [ ] **Step 4: Run** the test file, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(runtime): decide which windows of a recording enrol a voice"`

---

### Task 5: Run an enrolment against the store

**Files:**
- Modify: `crates/runtime/src/speaker_enrolment.rs`, `crates/runtime/src/lib.rs`
- Test: `crates/runtime/tests/speaker_enrolment.rs` (new)

**Interfaces:**
- Consumes: Task 2's `apply_enrolment`, `signature_source_counts`, `EnrolmentBatch`; Task 3's `speech_windows`; Task 4's rules, whose `FileEnrolmentDecision` also carries `resembles: Option<PersonId>` (for a target with no voice, the known person the clip is a possible match for); `VoiceEmbedder` (`crates/runtime/src/speaker_stage.rs`); `name_key`; `SpeakerIdentityError`.
- Produces:
  ```rust
  #[derive(Clone, Debug, Eq, PartialEq)]
  pub enum FileEnrolmentTarget { NewPerson { display: String }, Person(PersonId), Owner }
  pub struct FileEnrolment {
      pub store: Arc<dyn PeopleStore>, pub key: Arc<SignatureKey>, pub embedder: Arc<dyn VoiceEmbedder>,
      pub policy: IdentityPolicy, pub min_kept_share: f32,
  }
  pub struct FileEnrolmentRequest { pub target: FileEnrolmentTarget, pub samples: Vec<f32>, pub at: UnixTimestampMillis, pub check: bool }
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum FileEnrolmentOutcome { Stored, WouldStore, Refused(EnrolmentRefusal) }
  #[derive(Clone, Debug, Eq, PartialEq)]
  pub struct FileEnrolmentReport {
      pub person: Option<PersonId>,            // None for a new person who was not created
      pub windows: usize, pub kept: usize, pub not_matching: usize, pub over_limit: usize,
      pub dropped_ms: u32, pub stored_speech_ms: u32,
      pub maturity: Option<PersonMaturity>,    // what the person is, or would be, after the run
      pub resembles: Option<PersonId>,         // the decision's `resembles`: a known person the clip also sounds like
      pub outcome: FileEnrolmentOutcome,
  }
  impl FileEnrolment {
      pub async fn run(&self, request: FileEnrolmentRequest, cancellation: CancellationToken)
          -> Result<FileEnrolmentReport, SpeakerIdentityError>;
  }
  ```
  `run`, in this order:
  1. `policy.validate()`; `min_kept_share` finite, above 0 and at most 1. Otherwise `SpeakerIdentityError::Configuration`.
  2. Resolve the target before any audio is processed. `Person(PersonId::OWNER)` is `Owner`. New person: no `name_key` or `PersonName::new` fails is `InvalidName`; `people_named` not empty is `NameTaken`; the store at `MAX_PEOPLE` is `PeopleLimit`. Existing: `NotFound` from the store is `UnknownPerson`.
  3. Read `signatures(key, embedder.model())` into a `VoiceDirectory` and read `signature_source_counts`. The target's voice: with no sample from the current model, a mature person who is not the owner is `MatureWithoutCurrentModel`, anyone else is `TargetVoice::None`; with samples, the owner or a mature person is `Trusted`, anyone else `Provisional`.
  4. `speech_windows(samples, policy.min_sample_ms)`; embed each window in order with the caller's cancellation. An embedder error is returned. An embedding that is empty, non-finite or all zero, differs in size from another window's, or differs from the directory's dimension is `SpeakerIdentityError::Configuration`.
  5. Room, with `held` the target's samples of every model: for `Trusted`, `refinement = min(refinement_cap - refinements held, 64 - held)`; otherwise `enrolment = 64 - refinement_cap - held`. All subtractions saturate at 0.
  6. `decide_file_enrolment`. A refusal is reported and nothing is written.
  7. Maturity: a target who is neither the owner nor `Trusted` becomes mature when their stored speech from the current model plus the kept windows' speech is at least `maturity_speech_ms`. The owner is never marked mature.
  8. With `check`, report `WouldStore` and write nothing. Otherwise call `apply_enrolment` once: every draft has `SignatureSource::File(EnrolmentRunId::new(at as u64))` and `created_at` `at`; a new person has `needs_review` true when the decision's `resembles` is `Some` and false otherwise; an existing target carries `held` and the maturity read in step 3. Store refusals map as: `Conflict` to `NameTaken` for a new person and `StoreChanged` for an existing one; `LimitExceeded` to `PeopleLimit` and `NoRoom`; `NotFound` to `UnknownPerson`. Any other store error is returned.
  The module never logs.

- [ ] **Step 1: Write the failing tests** with a temporary `SqliteMemoryStore`, the policy of Task 4, share 0.75, and a test embedder that maps a window's first sample to a fixed embedding from a table (as `FakeEmbedder` in `tests/support/speaker_fakes.rs` does). Clips are built from constant stretches so that each 5 s window carries one voice.
  ```rust
  // targets and maturity
  fn a_new_person_is_created_with_one_anchor_and_enrolment_samples_from_a_file()
  fn a_clip_at_the_maturity_threshold_makes_the_person_mature()      // exactly maturity_speech_ms of kept speech
  fn a_clip_one_window_short_of_the_threshold_leaves_them_provisional()
  fn a_second_file_for_a_provisional_person_is_checked_against_the_first_and_matures_them()
  fn a_file_for_a_mature_person_adds_refinement_up_to_the_cap()
  fn the_owners_first_file_stores_an_anchor_and_never_marks_the_owner_mature()
  fn the_owners_second_file_adds_refinement_only()
  fn the_owner_named_by_identifier_follows_the_owners_rules()
  fn a_provisional_person_with_only_another_models_samples_is_enrolled_as_having_no_voice()
  // refusals: each asserts people() and signature_source_counts() are unchanged
  fn a_name_that_normalises_to_nothing_is_refused()                  // "!!!"; the embedder is never called
  fn a_taken_name_is_refused_and_no_second_person_is_created()
  fn an_unknown_person_is_refused()
  fn a_mature_person_with_no_sample_from_this_model_is_refused()
  fn a_silent_clip_is_refused_as_no_speech()
  fn a_two_voice_clip_is_refused()
  fn a_clip_of_another_known_person_is_refused_and_names_them()
  fn a_clip_that_does_not_match_the_targets_voice_is_refused()
  fn a_person_with_no_room_left_is_refused()
  fn a_target_who_gained_a_sample_during_the_run_is_refused_as_changed() // a wrapping PeopleStore adds a sample before apply_enrolment
  // failures
  fn an_embedder_failure_fails_the_run_and_stores_nothing()
  fn an_unusable_or_wrong_sized_embedding_fails_the_run_and_stores_nothing()
  fn an_invalid_share_is_a_configuration_error()                     // 0.0, 1.5, NaN
  // check mode
  fn check_mode_reports_what_would_happen_and_stores_no_person_and_no_sample()
  // limits
  fn a_long_clip_stops_at_the_sample_limit_and_leaves_refinement_room()  // kept == 64 - 3, over_limit counts the rest
  // a possible duplicate (spec, review decision 11)
  fn a_new_person_whose_clip_resembles_a_known_person_is_marked_for_review_and_the_report_names_them()
  fn a_new_person_whose_clip_resembles_nobody_is_not_marked_for_review()
  // every sample this run stored reads back as SignatureSource::File with one run identifier
  fn stored_samples_carry_the_runs_identifier()
  // through the identity engine, in a SpeakerIdentitySession started after the run
  fn a_mature_file_enrolled_person_is_identified_with_confidence_without_a_claim()
  fn their_own_name_claim_is_confirmed()
  fn their_claim_to_another_mature_persons_name_is_denied()
  fn a_provisional_file_enrolled_person_is_asked()
  ```

- [ ] **Step 2: Run.** `cargo test -p conversation-runtime --test speaker_enrolment --locked`. Expected: compile failure.
- [ ] **Step 3: Implement** `FileEnrolment::run` as the eight steps above.
- [ ] **Step 4: Run** `cargo test -p conversation-runtime --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(runtime): enrol a voice from a recording under the live rules"`

---

### Task 6: `people list` and `people delete`

**Files:**
- Create: `apps/runtime-gateway/src/people_command.rs`, `docs/people-command.md`
- Modify: `apps/runtime-gateway/src/main.rs`, `apps/runtime-gateway/src/lib.rs`, `apps/runtime-gateway/src/config.rs`
- Test: `apps/runtime-gateway/tests/people_command.rs` (new), unit tests beside `parse_arguments` in `main.rs`

**Interfaces:**
- Consumes: Task 2's `signature_source_counts`; `PeopleStore::people`, `person`, `delete_person`.
- Produces:
  ```rust
  // config.rs
  pub struct PeopleAccess { pub store: SqliteMemoryStore, pub speaker_identity: Option<SpeakerIdentitySettings> }
  impl GatewayConfig {
      /// What the people mode needs, from the same validated plan the gateway starts from.
      pub fn people_access(path: &Path) -> Result<PeopleAccess, GatewayConfigError>;
      // load_toml(path)?.deployment_plan()?; no memory section: config_error("people command requires a memory section")
  }
  // people_command.rs
  #[derive(Clone, Debug, Eq, PartialEq)]
  pub enum PeopleCommand { List, Delete { person: PersonId } }
  /// The arguments after the leading `people`. `None` when they are not exactly one of the forms below.
  pub fn parse_people_arguments(arguments: impl Iterator<Item = OsString>) -> Option<(PathBuf, PeopleCommand)>;
  pub struct PeopleCommandError;   // Display is one fixed sentence; holds no name, path or value
  pub async fn run_people_command(
      config: &Path, command: PeopleCommand, embedder: Option<Arc<dyn VoiceEmbedder>>,
      output: &mut (dyn std::io::Write + Send),
  ) -> Result<(), PeopleCommandError>;
  ```
  Forms, in exactly this order: `list --config <path>` and `delete --config <path> --person <id>`. `<path>` meets the rule the gateway applies to its own `--config` value; `<id>` is a decimal `PersonId`.

  Output, tab-separated, one line each:
  - `list`: `<id>\t<owner|person>\t<provisional|mature>\tconversation=<n>\tfile=<n>\t<names joined by ", ", or "-" when there are none>`, in identifier order.
  - `delete`: `deleted\t<id>\t<names as above>`.

  Fixed sentences on standard error, each after `people command failed: `: `the owner cannot be deleted`; `no person has that identifier`; the configuration error's own text for a configuration failure; `the memory store refused the operation` for any other store error. Invalid arguments print `people arguments are invalid`. Exit status is 0 on success and 1 otherwise.

  `main` runs the people mode when its first argument is `people`, with `embedder` `None` and standard output, and never starts a session in that case. `embedder` is unused until Task 7.

- [ ] **Step 1: Write the failing tests.** Integration tests run the built binary (`env!("CARGO_BIN_EXE_conversation-runtime-gateway")`) against a configuration from `tests/support` with a memory database in a temporary directory, seeded through `SqliteMemoryStore`.
  ```rust
  fn list_prints_everyone_with_their_sample_counts_by_source()
  // owner (no name, no samples) and Jack (1 conversation sample, 2 file samples):
  // "1\towner\t<the maturity the store holds for the owner>\tconversation=0\tfile=0\t-"
  // and "2\tperson\tprovisional\tconversation=1\tfile=2\tJack"
  fn delete_removes_the_person_with_their_samples_and_reports_them()
  fn deleting_the_owner_is_refused_and_the_owner_remains()
  fn deleting_an_unknown_identifier_is_refused()
  fn invalid_people_arguments_are_refused()                 // missing --config, extra word, non-numeric id, unknown subcommand
  fn a_configuration_without_memory_is_refused()
  fn failures_never_print_a_name_or_a_path()                // seed Jack; assert_content_free_stderr(&["Jack", <config path>, <database path>])
  fn list_and_delete_work_while_a_gateway_holds_the_same_store()   // GatewayProcess::start_with_memory, then run both
  ```
  Unit tests in `main.rs`: `parse_arguments` still returns `None` for `["--config", "/abs/config", "people"]`; `parse_people_arguments` accepts the two forms and nothing else.

- [ ] **Step 2: Run.** `cargo test -p conversation-runtime-gateway --test people_command --locked`. Expected: compile failure or a failing exit status.
- [ ] **Step 3: Implement** the items above. `docs/people-command.md` documents the two forms, the output lines, the exit status, that the mode runs in the gateway's environment with the gateway's configuration file, and that `delete` removes the person's voice and every memory about them and cannot be undone.
- [ ] **Step 4: Run** `cargo test -p conversation-runtime-gateway --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(gateway): list and delete people from the command line"`

---

### Task 7: `people enrol`

**Files:**
- Modify: `apps/runtime-gateway/src/people_command.rs`, `apps/runtime-gateway/src/config.rs`, `apps/runtime-gateway/src/config_speaker_identity_tests.rs`, `crates/model-adapters/src/wav_pcm.rs`, `crates/model-adapters/src/lib.rs`, `configs/gateway.example.toml`, `docs/people-command.md`, `docs/HUMAN-CHECKLIST.md`, `AGENTS.md`
- Test: `apps/runtime-gateway/tests/people_enrol.rs` (new), `crates/model-adapters/tests/wav_pcm.rs`

**Interfaces:**
- Consumes: Task 5's `FileEnrolment`, `FileEnrolmentTarget`, `FileEnrolmentReport`; Task 6's `people_access`, `run_people_command`.
- Produces:
  ```rust
  // model-adapters wav_pcm.rs, reusing the chunk parser already in that file
  /// 16 kHz mono 16-bit PCM WAV as samples in -1.0..1.0. Any other format is an error.
  pub fn wav_pcm16_mono_16k(bytes: &[u8]) -> Result<Vec<f32>, AdapterError>;
  // config.rs: SpeakerIdentityConfig gains
  #[serde(default, skip_serializing_if = "Option::is_none")] file_min_kept_share: Option<f32>,
  // validated when present: finite, above 0, at most 1; otherwise
  // config_error("speaker identity file_min_kept_share must be above 0 and at most 1")
  pub struct SpeakerIdentitySettings { /* existing fields */ pub file_min_kept_share: Option<f32> }
  // people_command.rs
  pub enum PeopleCommand { List, Delete { person: PersonId }, Enrol { target: FileEnrolmentTarget, audio: PathBuf, check: bool } }
  pub const MAX_ENROLMENT_CLIP_SAMPLES: usize = 9_600_000;   // 10 minutes
  ```
  Form, in exactly this order: `enrol --config <path> (--name <name> | --person <id> | --owner) --audio <path> [--check]`.

  `run_people_command` for `Enrol`, in this order, stopping at the first failure:
  1. `people_access`. No `[speaker_identity]`: `people enrol requires a speaker_identity section`. No `file_min_kept_share`: `people enrol requires file_min_kept_share`. No embedder: the sentence `voice_embedding_model_unavailable` produces.
  2. The audio file. Larger than 20 MiB on disk or more than `MAX_ENROLMENT_CLIP_SAMPLES` after decoding: `the audio is longer than 10 minutes`. Unreadable: `the audio file could not be read`. Not the format: `the audio must be 16 kHz mono 16-bit PCM WAV`.
  3. `FileEnrolment::run` with the current time and a fresh cancellation token. An error: `the enrolment could not be completed`.
  4. The report on standard output, tab-separated, these lines in this order, a line omitted when it has no value:
     ```
     outcome	<stored|would-store|refused>
     reason	<no-speech|invalid-name|name-taken|unknown-person|mature-without-current-model|matches-another-person|not-one-voice|does-not-match-target|no-room|people-limit|store-changed>
     other-person	<id>	<names>
     resembles	<id>	<names>
     person	<id>	<names>
     windows	<n>
     kept	<n>
     not-matching	<n>
     over-limit	<n>
     dropped-ms	<n>
     stored-speech-ms	<n>
     maturity	<provisional|mature>
     ```
     `other-person` is the person a refusal names; `resembles` is the report's `resembles`.

     `list` gains a field after the maturity: `review` for a person marked for the owner's review (`Person::needs_review`), `-` otherwise. Update Task 6's list tests and `docs/people-command.md` for it.

     A refused run prints its report, then `people command failed: the enrolment was refused` on standard error, and exits 1.

- [ ] **Step 1: Write the failing tests.**

  `crates/model-adapters/tests/wav_pcm.rs`:
  ```rust
  fn a_16k_mono_pcm16_file_decodes_to_scaled_samples()        // i16 16384 -> 0.5
  fn other_rates_channel_counts_and_sample_sizes_are_refused() // 8 kHz, 24 kHz, stereo, 8-bit, 24-bit, float format tag
  fn broken_data_is_refused_without_a_panic()
  // truncated data chunk, odd byte count, data length 0, data length 0xFFFFFFFF, no data chunk, not RIFF, empty input
  ```
  `apps/runtime-gateway/tests/people_enrol.rs`, calling `run_people_command` with a table embedder and WAV files generated into a temporary directory, with a configuration holding `[speaker_identity]` and `file_min_kept_share = 0.75`:
  ```rust
  fn a_new_person_is_enrolled_and_then_listed_with_file_samples()
  fn check_mode_prints_would_store_and_stores_nothing()
  fn a_two_voice_clip_is_refused_with_its_reason_and_exit_failure()
  fn a_clip_of_another_person_names_them_in_the_report()
  fn a_clip_that_resembles_a_known_person_is_stored_reports_them_and_lists_the_new_person_for_review()
  fn the_owner_by_person_1_and_by_owner_take_the_same_path()
  fn a_name_that_normalises_to_nothing_is_refused()
  fn audio_in_another_format_is_refused_and_nothing_is_stored()
  fn a_clip_over_ten_minutes_is_refused()
  fn a_configuration_without_speaker_identity_is_refused_before_the_audio_is_opened()   // the audio path does not exist
  fn a_configuration_without_file_min_kept_share_is_refused_before_the_audio_is_opened()
  fn a_wrong_signature_key_is_refused_before_the_audio_is_opened()
  fn the_report_never_contains_the_audio_path_and_standard_error_never_contains_a_name()
  ```
  and, running the built binary:
  ```rust
  fn the_shipped_binary_refuses_enrol_for_want_of_a_model_before_opening_the_audio()
  // exit 1; stderr is exactly "people command failed: speaker identity needs a voice embedding model, which this build does not include"
  fn enrol_arguments_outside_the_form_are_refused()   // two targets, no target, --check before --audio, missing --audio
  ```
  `config_speaker_identity_tests.rs`: `file_min_kept_share` absent is accepted; 0, a negative value, 1.01 and a non-number are refused; 1.0 and 0.5 are accepted.

- [ ] **Step 2: Run.** `cargo test -p conversation-runtime-gateway --test people_enrol --locked` and `cargo test -p conversation-model-adapters --test wav_pcm --locked`. Expected: compile failures.
- [ ] **Step 3: Implement** the items above.
- [ ] **Step 4: Documents.**
  - `docs/people-command.md`: the `enrol` form, the report lines and each reason in one sentence, the audio format and the 10-minute limit, check mode, that a run is all or nothing, that it is meant to be run between conversations because a session in progress may not see the person until it next reloads, that a build without an embedding model refuses `enrol`, and that a build older than this one refuses a store this one has opened.
  - `configs/gateway.example.toml`: a commented `file_min_kept_share` line in the commented `[speaker_identity]` block, with no value suggested as a default.
  - `docs/HUMAN-CHECKLIST.md`: a new section 10, "Enrol a person from a recording", written as not yet performed and blocked on the embedding model: a person who has never spoken to the companion is enrolled from a clip, is greeted by name in a new conversation without introducing themselves, and their claim to be another enrolled person is denied.
  - `AGENTS.md`: one row in "Already built": `People command (list, delete, enrol a voice from a recording)` pointing at `apps/runtime-gateway/src/people_command.rs`, `crates/runtime/src/speaker_enrolment.rs`, `docs/people-command.md`.
- [ ] **Step 5: Run** `cargo test -p conversation-runtime-gateway -p conversation-model-adapters --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 6: Commit.** `git commit -m "feat(gateway): enrol a voice from a recording with people enrol"`

---

### Task 8: Gates

- [ ] Run every gate in `AGENTS.md` on the branch head, serially, with `RUNTIME14_INSTALLED_ARTIFACTS` built from the tree under test. The Swift gate is not needed: no sidecar file changes.
- [ ] Confirm `git log main..HEAD` has no `Co-Authored-By` line and `git diff main..HEAD` adds no absolute home-directory path.
- [ ] Confirm `run_people_command` has one production caller and that no file under `packages/`, `crates/protocol/` or `platform/` changed.
