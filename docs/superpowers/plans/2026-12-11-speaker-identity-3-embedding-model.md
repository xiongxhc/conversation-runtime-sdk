# Speaker Identity 3: Voice Embedding Model, Measurement and Enablement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A voice embedding model computed in Rust inside the gateway, chosen
and tuned by a probe that runs the shipped code on the owner's labelled
recordings, so that a configured `[speaker_identity]` starts, identifies
speakers on both audio paths, and `people enrol` stores people.

**Architecture:** `crates/model-adapters` gains a filterbank and an engine that
loads one ONNX file with `tract` and turns 16 kHz samples into a vector;
`crates/runtime` wraps it as the existing `VoiceEmbedder`. A new probe crate
enrols and scores a deployer's manifest through the runtime's own cutter,
enrolment rules and matcher. The gateway's `[speaker_identity]` gains the
model's kind, path and digest, loads it once at startup, and the refusal that
blocked the section is removed. The store rules for a change of model, the
key rule for a new store and the turn-audio record land beside it.

**Tech Stack:** Rust (`tract-onnx` 0.23.11, `rustfft`, rusqlite, tokio), the
existing `VoiceEmbedder`, `FileEnrolment`, `VoiceDirectory`, `PeopleStore`,
`SidecarTurnAudio`; Python with torchaudio, onnx and onnxruntime only for the
committed fixture scripts, never in a gate.

**Spec:** `docs/superpowers/specs/2026-12-11-speaker-identity-3-embedding-model-design.md`

## Global Constraints

- No model weights, voice audio, voice signature of a person or person's name
  in the repository, a fixture, a log or a trace. Fixtures hold generated
  signals (noise, swept and switched tones) and numbers computed from them.
- No build and no startup downloads a model or a native library.
  `tract-onnx = "=0.23.11"` with no added feature, single-threaded (no
  `multithread-mm`), the time dimension left symbolic, one plan per loaded
  model.
- No threshold has a default and none is copied from another model or tool.
  Every `[speaker_identity]` value, model path, digest, manifest, per-person
  figure and the chosen model stay outside the repository.
- Signatures are never compared across models, model files or audio
  preparation: a stored signature's `SignatureModel` id is the kind's name and
  its version is the file's SHA-256.
- The measurement scores the code that ships. The probe calls
  `speech_windows`, `FileEnrolment`, `decide_file_enrolment`, `VoiceDirectory`,
  `classify`, `resample_24k_to_16k` and the engine, and reimplements none.
- Values are chosen for no wrong names first and few unsure turns second.
- People are enrolled from audio with the runtime's own model and rules. No
  path accepts a signature made elsewhere.
- A deployment names one model. It is loaded once at startup and never
  switched or replaced by a fallback while the gateway runs.
- Signatures are computed and matched on the Mac in every privacy mode.
- Unchanged: the `VoiceEmbedder` trait, the identity engine, the matcher, the
  claim rules, every protocol version, the sidecar protocol and the SDK types.
- The rules that change, and no others: the limit of 64 samples bounds one
  model's samples (Task 9); a store that holds no voice signature takes the
  key supplied (Task 9); `people enrol` on a person with no sample from the
  current model runs the rules for a person with no voice (Task 10); and the
  cutter option the owner chooses at Task 8 (Task 15: where windows are cut, a
  minimum number of windows before one clip matures a person, the cutter's
  constants). Where the measurement shows any other rule does not hold, stop
  and bring the figures to the owner; no task changes it.
- `people enrol` takes 16 kHz mono 16-bit PCM WAV of at most 10 minutes and
  does not resample. The live path delivers at most a turn's last 10 s
  (160,000 samples) and every turn is embedded.
- Configuration fails closed: unknown keys, out-of-range values, a missing key
  or a missing model stop startup. No model fallback. The three model keys
  join schema version 3 without a new version.
- Traces, logs, the probe's output and the turn-audio record are content-free:
  numbers and fixed words only, no sample, word, name, path or signature.
- Store limits: `MAX_PEOPLE` 256, `MAX_NAMES_PER_PERSON` 16,
  `MAX_SIGNATURES_PER_PERSON` 64, which after Task 9 bounds a person's samples
  of one model. The memory schema stays at version 3: no migration.
- The gates run without a real model file and without network. A test that
  needs a real model reads `CONVERSATION_SPEAKER_MODEL_PATH` and
  `CONVERSATION_SPEAKER_MODEL_KIND` and returns at once without them.
- Recording is never degraded by an optional consumer; neither is a voice
  session by the turn-audio record.
- Human observations are never fabricated: checklist steps stay "not yet
  performed" until a person performs them.
- No personal settings: tests, examples and documents use `Jack` and `Chris`,
  generated audio and temporary paths. No absolute home-directory path in any
  committed file.
- Commits carry no `Co-Authored-By` line. Nothing is merged or pushed by this
  plan.
- Work happens on branch `feat/speaker-identity-embedding-model` in worktree
  `.worktrees/speaker-identity-embedding-model`, cut from `main`. The spec and
  this plan are untracked in the main checkout; move both into the worktree
  and commit them as the branch's first commit (`docs: plan 3 design and
  plan`).
- Before a task is called done: `cargo fmt --all -- --check`, `cargo clippy
  --workspace --all-targets --locked -- -D warnings`, and `cargo test -p
  <crate> --locked` for every crate the task touched, in the foreground. A
  task that adds a dependency updates `Cargo.lock` in the same commit.
- Before the branch is called done (Task 18), every gate in `AGENTS.md`, run
  serially on a quiet machine, with `RUNTIME14_INSTALLED_ARTIFACTS` built from
  the tree under test: `A=$(mktemp -d); mkdir -p $A/stage $A/target/debug;
  cargo build -p conversation-runtime-gateway --locked; cp
  target/debug/conversation-runtime-gateway $A/target/debug/; (cd
  packages/typescript && npm pack --pack-destination $A/stage)`. Two SDK timing
  tests (`stdio.test.ts`, `stdio-gateway-owner.test.ts`) fail intermittently
  straight after cargo; re-run `npm test` in `packages/typescript` alone
  before treating that as a failure. The Swift gate is not needed: no sidecar
  file changes.

## Established before this plan

Tasks cite these; none is re-derived.

- **The load check passed, so the design's first owner stop is behind us.**
  Done 2026-12-11 on the owner's Mac (Apple Silicon, rustc 1.97.1, release
  build, machine under load). `tract-onnx` 0.23.11 (licence MIT OR Apache-2.0,
  122 packages in a scratch crate's lock file, no feature flag, no operator
  rejected) loads and runs all four candidate files, and one loaded model
  handles any number of frames with the time dimension symbolic. Declared
  inputs: `feats`, shaped B,T,80 float32 (WeSpeaker files) and `x`, shaped
  N,T,80 float32 (3D-Speaker files); outputs B×512, B×256, N×192, N×512.
  1,000 frames (10 s), median / 95th percentile in ms, one thread: WeSpeaker
  CAM++ 93.8 / 96.1; WeSpeaker ResNet34-LM 196.8 / 201.9; 3D-Speaker CAM++
  zh_en advanced 92.5 / 93.4; 3D-Speaker ERes2Net base 200k 362.9 / 369.0.
  Optimising a model into a symbolic plan at load takes 53 to 558 ms. The
  controller ruled this a pass for all four: ERes2Net stays a candidate and
  its latency is reported with the measurement.
- **The four files** are on the owner's Mac, outside the repository, with
  digests that matched the publisher's checksum list:
  `wespeaker_en_voxceleb_CAM++`, `wespeaker_en_voxceleb_resnet34_LM`,
  `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced`,
  `3dspeaker_speech_eres2net_base_200k_sv_zh-cn_16k-common`.
- **Audio preparation** (publishers' reference code, checked 2026-12-11):
  80-bin Kaldi-style log mel filterbank, 25 ms frames, 10 ms shift, 16 kHz,
  dither 0, no energy feature, each bin's mean over the utterance removed, no
  variance normalisation. WeSpeaker multiplies samples by 32768 and uses a
  Hamming window; 3D-Speaker keeps samples within -1..1 and uses the Povey
  window. Everything else is torchaudio's Kaldi default.
- **`rustfft` is already in the tree.** `tract-core` 0.23.11 depends on
  `rustfft` "6.1" (read from its published manifest); the filterbank uses it
  as a direct dependency. Confirm with `cargo tree -i rustfft` that no second
  version appears.

## Review Focus

Inputs the design implies and a person will meet, each pinned by a named test
in the task shown.

1. **A turn too short, silent or broken for the model**: a one-word turn under
   half a second, digital silence from a muted microphone, a non-finite
   sample. The turn proceeds with no voice, as someone new, is not reported
   late, and the session continues. (Task 2,
   `inputs_outside_the_bounds_are_refused`; Task 3,
   `a_turn_too_short_for_the_model_proceeds_with_no_voice_and_is_not_late`.)
2. **The model file is swapped for another of the same kind**, with another
   output size. Nobody enrolled under the old file is matched or compared, the
   gateway still starts, and enrolling again works. (Task 3,
   `a_person_enrolled_with_one_model_file_is_unknown_to_another`; Task 13,
   `a_person_enrolled_with_another_model_file_is_someone_new_until_enrolled_again`.)
3. **`model_path` names something that is not a readable model file**: a
   directory, a named pipe, a file over the size bound. Startup stops with the
   unreadable error and never waits on the pipe. (Task 2,
   `a_directory_or_a_named_pipe_is_unreadable_without_waiting`,
   `a_file_over_the_size_bound_is_unreadable`.)
4. **The turn-audio record cannot be written**: its file is a symbolic link,
   has wider permissions, or a write fails mid-session. The voice session is
   untouched and the record stops for that session only. (Task 12,
   `a_record_that_cannot_be_opened_or_written_never_touches_the_session`.)
5. **Two processes hold different keys for one new store**: the gateway with a
   mistyped key and `people enrol` with the right one. Whichever stores the
   first signature fixes the key; the other is refused from then on and
   nothing is stored under two keys. (Task 9,
   `once_a_signature_is_stored_under_one_key_the_other_key_is_refused`.)

---

## File Structure

| File | Responsibility |
|---|---|
| `crates/model-adapters/src/speaker_fbank.rs` (new) | The Kaldi-style filterbank, parameterised by window and sample scale. |
| `crates/model-adapters/src/synthetic_voice.rs` (new) | The generated signal used as the load-time test input and by every test. |
| `crates/model-adapters/src/speaker_embedding.rs` (new) | Kinds, file and digest check, `tract` plan, samples to vector. |
| `crates/model-adapters/src/resample.rs` (new) | `resample_24k_to_16k`, moved from the gateway so the probe shares it. |
| `crates/model-adapters/tests/fixtures/speaker-embedding/` (new) | Generated signals, reference values, toy models, and the scripts that made them. |
| `crates/runtime/src/speaker_embedder.rs` (new) | `ModelVoiceEmbedder`: the engine behind the `VoiceEmbedder` trait. |
| `tests/speaker/` (new crate `conversation-speaker-probe`) | The measuring tool. |
| `crates/memory/src/sqlite/signatures.rs`, `sqlite/people.rs`, `people.rs` | Per-model limit, key rule for a store with no signature, review mark. |
| `crates/runtime/src/speaker_enrolment.rs` | Enrolment after a change of model. |
| `apps/runtime-gateway/src/config.rs`, `people_command.rs` | The three keys, the one construction of the embedder, the four startup failures. |
| `crates/model-adapters/src/turn_audio.rs`, `macos_voice_sidecar/process.rs`, `apps/runtime-gateway/src/turn_audio_record.rs` (new) | The turn-audio record. |
| `docs/speaker-identity-evaluation.md` (new) | Method, how to run the probe, totals of one measurement. |

Task order: Tasks 1 to 5 build what the measurement needs. Tasks 6 to 8 need
the owner's Mac and then the owner. Tasks 9 to 14 need neither and no figure
depends on them, so they may run while Tasks 6 to 8 wait, in number order.
Task 15 needs Task 8's answer and follows Task 14, because it edits tests
that Tasks 3, 5, 13 and 14 write. Task 16 needs Task 15.

---

### Task 1: The filterbank

**Files:**
- Create: `crates/model-adapters/src/speaker_fbank.rs`, `crates/model-adapters/tests/speaker_fbank.rs`, and under `crates/model-adapters/tests/fixtures/speaker-embedding/`: `make_fbank_reference.py`, `signal-sweep.s16le`, `signal-gated.s16le`, `fbank-wespeaker-sweep.f32le`, `fbank-wespeaker-gated.f32le`, `fbank-3dspeaker-sweep.f32le`, `fbank-3dspeaker-gated.f32le`
- Modify: `Cargo.toml` (`rustfft = "6"` in `[workspace.dependencies]`, with a comment that `tract-core` already locks it), `crates/model-adapters/Cargo.toml`, `crates/model-adapters/src/lib.rs`, `Cargo.lock`

**Interfaces:**
- Consumes: nothing.
- Produces:
  ```rust
  pub const FBANK_BINS: usize = 80;
  pub const FBANK_FRAME_SAMPLES: usize = 400;   // 25 ms at 16 kHz
  pub const FBANK_SHIFT_SAMPLES: usize = 160;   // 10 ms
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum FbankWindow { Hamming, Povey }
  #[derive(Clone, Copy, Debug, PartialEq)]
  pub struct FbankOptions { pub window: FbankWindow, pub sample_scale: f32 }
  pub struct Fbank { /* window, mel weights, FFT plan, built once */ }
  impl Fbank {
      pub fn new(options: FbankOptions) -> Self;
      /// Row-major, frames × 80, each bin's mean over the frames removed. `samples` is 16 kHz
      /// mono. Empty when `samples` holds no whole frame.
      pub fn features(&self, samples: &[f32]) -> Vec<f32>;
  }
  ```
  The algorithm, exactly (torchaudio `compliance.kaldi.fbank` with the values above):
  1. Multiply every sample by `sample_scale`.
  2. Frames: `1 + (len - 400) / 160` frames of 400 samples, frame `i` starting at `160 * i`; none when `len < 400` (snip edges).
  3. Per frame: subtract the frame's mean; pre-emphasis 0.97 computed from the frame before it is changed, `y[n] = x[n] - 0.97 * x[n-1]` and `y[0] = x[0] - 0.97 * x[0]`; multiply by the window; pad with zeros to 512.
  4. Window, `n` in `0..400`: Hamming `0.54 - 0.46 * cos(2πn / 399)`; Povey `(0.5 - 0.5 * cos(2πn / 399))^0.85`.
  5. Power spectrum: squared magnitude of the 512-point real FFT, bins `0..=256`.
  6. Mel weights: `mel(f) = 1127 * ln(1 + f / 700)`; low 20 Hz, high 8000 Hz; `delta = (mel(8000) - mel(20)) / 81`; bin `b` in `0..80` has left `mel(20) + b * delta`, centre one `delta` on, right two `delta` on. FFT bin `k` in `0..256` at `31.25 * k` Hz has weight `max(0, min((m - left) / (centre - left), (right - m) / (right - centre)))` with `m = mel(31.25 * k)`. FFT bin 256 has weight 0.
  7. Each of the 80 values is `ln(max(energy, 1.1920929e-7))`.
  8. Subtract from every value its bin's mean over all frames, the mean summed in `f64`.

- [ ] **Step 1: Write the reference script and produce the fixtures.** `make_fbank_reference.py` takes the fixture directory as its one argument and its header states that invocation (`python3 crates/model-adapters/tests/fixtures/speaker-embedding/make_fbank_reference.py crates/model-adapters/tests/fixtures/speaker-embedding`), that it needs Python with numpy, torch and torchaudio, the versions it was run with, and that it is not part of any gate. It writes:
  - `signal-sweep.s16le`: 32,000 samples (2 s), a linear sweep from 200 Hz to 4000 Hz at amplitude 0.3 plus uniform noise of amplitude 0.02 from `numpy.random.default_rng(1)`; `signal-gated.s16le`: 32,000 samples (2 s), uniform noise of amplitude 0.02 from `default_rng(2)` plus a 1000 Hz tone of amplitude 0.3 present in every other 100 ms. Both as `round(x * 32767)` in 16-bit little-endian.
  - the four `fbank-*.f32le` files: for the first 4,000 samples of each signal read back as `int16 / 32768`, shaped `(1, 4000)`, the publisher's call followed by `f = f - f.mean(dim=0, keepdim=True)`, 23 frames × 80 little-endian `float32`:
    ```python
    wespeaker = kaldi.fbank(x * (1 << 15), num_mel_bins=80, frame_length=25, frame_shift=10,
                            dither=0.0, sample_frequency=16000, window_type="hamming", use_energy=False)
    threed = kaldi.fbank(x, num_mel_bins=80, sample_frequency=16000, dither=0)
    ```
  If Python with torchaudio is not available to you, stop and ask the controller to run the script. Reference values are written no other way.

- [ ] **Step 2: Write the failing tests** in `crates/model-adapters/tests/speaker_fbank.rs`. Signals are read from the committed `.s16le` files as `i16 / 32768.0`.
  ```rust
  fn the_wespeaker_preparation_matches_the_publishers_reference()
  // FbankOptions { window: Hamming, sample_scale: 32768.0 }, first 4_000 samples of both signals:
  // 23 * 80 values, max |ours - reference| <= 1e-3
  fn the_3dspeaker_preparation_matches_the_publishers_reference()
  // FbankOptions { window: Povey, sample_scale: 1.0 }, same bound
  fn frame_count_follows_snip_edges()
  // lengths 399 -> 0 values, 400 -> 80, 559 -> 80, 560 -> 160, 16_000 -> 98 * 80
  fn every_bins_mean_over_the_frames_is_zero()          // sweep, both options: |mean| <= 1e-4 per bin
  fn sample_scale_cancels_once_the_mean_is_removed()    // Hamming at 32768.0 and at 1.0 on the gated signal: |difference| <= 1e-3
  fn digital_silence_gives_zeros()                      // 16_000 zeros: 98 * 80 finite values, every |value| <= 1e-6
  ```
- [ ] **Step 3: Run.** `cargo test -p conversation-model-adapters --test speaker_fbank --locked`. Expected: compile failure, `Fbank` not found.
- [ ] **Step 4: Implement** `Fbank` as the eight steps, with `rustfft`'s planner built once in `new`. Export the items from `lib.rs`. No other filterbank crate is added.
- [ ] **Step 5: Run** the test file, `cargo tree -p conversation-model-adapters -i rustfft` (one version), fmt and clippy. Expected: all pass. A reference mismatch is fixed in the Rust code; the bound is not loosened.
- [ ] **Step 6: Commit.** `git commit -m "feat(adapters): Kaldi-style filterbank for the two voice model preparations"`

---

### Task 2: The embedding engine and the toy models

**Files:**
- Create: `crates/model-adapters/src/speaker_embedding.rs`, `crates/model-adapters/src/synthetic_voice.rs`, `crates/model-adapters/tests/speaker_embedding.rs`, `crates/model-adapters/tests/speaker_embedding_real.rs`, and under the fixture directory: `make_toy_speaker_models.py`, `toy-speaker.onnx`, `toy-speaker-b.onnx`, `toy-no-vector.onnx`, `make_embedding_reference.py`
- Modify: `Cargo.toml` (`tract-onnx = "=0.23.11"` in `[workspace.dependencies]`, with a comment: pure Rust, pinned to the version the load check ran), `crates/model-adapters/Cargo.toml`, `crates/model-adapters/src/lib.rs`, `Cargo.lock`

**Interfaces:**
- Consumes: Task 1's `Fbank`, `FbankOptions`, `FbankWindow`.
- Produces:
  ```rust
  // synthetic_voice.rs
  /// Steady noise with a tone present in every other 100 ms: a generated signal that varies
  /// over time. Never a voice.
  pub fn synthetic_voice(tone_hz: f32, sample_rate_hz: u32, samples: usize, seed: u32) -> Vec<f32>;

  // speaker_embedding.rs
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum SpeakerEmbeddingKind { WeSpeaker, ThreeDSpeaker }
  impl SpeakerEmbeddingKind {
      pub const ALL: [Self; 2];
      /// "wespeaker-fbank-v1" and "3dspeaker-fbank-v1". The name changes whenever the kind's
      /// audio preparation changes.
      pub const fn name(self) -> &'static str;
      pub fn parse(name: &str) -> Option<Self>;
      /// WeSpeaker: Hamming, 32768.0. ThreeDSpeaker: Povey, 1.0.
      pub const fn fbank(self) -> FbankOptions;
  }
  pub const MAX_SPEAKER_MODEL_BYTES: u64 = 512 * 1024 * 1024;
  pub const MIN_EMBEDDING_SAMPLES: usize = 8_000;     // 0.5 s
  pub const MAX_EMBEDDING_SAMPLES: usize = 160_000;   // 10 s
  /// Lower-case SHA-256 of a model file's bytes, as `load` compares it.
  pub fn speaker_model_digest(bytes: &[u8]) -> String;
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum SpeakerEmbeddingLoadError { Unreadable, DigestMismatch, NotLoadable, NoVector }
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum SpeakerEmbeddingError { TooShort, TooLong, NotFinite, NoSignal, Inference }
  pub struct SpeakerEmbeddingEngine { /* plan, filterbank, kind, digest, dimension */ }
  impl SpeakerEmbeddingEngine {
      pub fn load(kind: SpeakerEmbeddingKind, path: &Path, sha256: &[u8; 32])
          -> Result<Self, SpeakerEmbeddingLoadError>;
      pub const fn kind(&self) -> SpeakerEmbeddingKind;
      pub fn sha256_hex(&self) -> &str;
      pub const fn dimension(&self) -> usize;
      /// Blocking. `samples` is 16 kHz mono within -1..1.
      pub fn embed(&self, samples: &[f32]) -> Result<Vec<f32>, SpeakerEmbeddingError>;
  }
  ```
  `synthetic_voice`, exactly: `state` starts at `seed`; for sample `n`, `state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)`, noise is `((state >> 8) as f32 / 8_388_608.0 - 1.0) * 0.02`, the tone is `0.25 * sin(2π * tone_hz * n / sample_rate_hz)` (computed in `f64`) when `(n * 10 / sample_rate_hz) % 2 == 0` and 0 otherwise; the sample is their sum.

  `load`, in this order: `path` is a regular file no larger than `MAX_SPEAKER_MODEL_BYTES`, checked by metadata before it is opened and again on the opened file, and is read whole (otherwise `Unreadable`); the SHA-256 of those bytes equals `sha256` (otherwise `DigestMismatch`); the same bytes parse as ONNX with input 0 set to `float32 [1, T, 80]`, `T` symbolic, and optimise into one runnable plan (otherwise `NotLoadable`); `embed`'s steps on `synthetic_voice(440.0, 16_000, 16_000, 1)` give one vector of 1 to 4096 finite values that are not all zero, whose length becomes `dimension` (otherwise `NoVector`). The `tract` calls follow the load check's scratch program: `tract_onnx::onnx().model_for_read`, `with_input_fact(0, …)`, `into_optimized`, `into_runnable`. Input 0 is fed by position, so both publishers' input names work.

  `embed`: fewer than `MIN_EMBEDDING_SAMPLES` is `TooShort`; more than `MAX_EMBEDDING_SAMPLES` is `TooLong`; a non-finite sample is `NotFinite`; every sample equal to the first is `NoSignal`; then `Fbank::features`, one run of the plan on `[1, frames, 80]`, and output 0 as a `Vec<f32>` of `dimension` values (any failure or other shape is `Inference`). The engine knows nothing of people, the store or the trait, never logs, and is `Send + Sync`.

  The toy models, all opset 13 with a `float32 [B, T, 80]` input named `feats`, `B` and `T` symbolic, and no trained weights:
  - `toy-speaker.onnx`: `Mul(feats, feats)`, `ReduceMean(axes=[1], keepdims=0)`, `MatMul` with a constant `[80, 16]` matrix whose entry `[j][i]` is 1.0 when `j / 5 == i` and 0.0 otherwise; output `embs`, `[B, 16]`. (A plain mean over frames would be zero: the features have their mean removed.)
  - `toy-speaker-b.onnx`: the same with a `[80, 20]` matrix, 1.0 when `j / 4 == i`; another digest and another size.
  - `toy-no-vector.onnx`: `Identity(feats)`; output `[B, T, 80]`.

  The store and the matcher accept 16 and 20 values: `MAX_EMBEDDING_DIMENSION` is 4,096 (`crates/memory/src/signatures.rs`) and `VoiceDirectory` takes any one size.

- [ ] **Step 1: Write the generator and produce the toy models.** `make_toy_speaker_models.py` takes the fixture directory, builds the three graphs with `onnx.helper`, sets no producer name, version or doc string, and writes each with `SerializeToString(deterministic=True)`. Its header states the invocation, the `onnx` version it was run with, and that it is not part of any gate. Each file is under 8 KiB. If Python with `onnx` is not available to you, stop and ask the controller to run it.
- [ ] **Step 2: Write `make_embedding_reference.py`** (run only in Task 6): `--kind <kind name> --model <path> --out <fixture directory>`. For each committed 2 s signal it computes the publisher's features exactly as Task 1's script does for that kind, runs the model with `onnxruntime` on input 0, and writes `reference-<first 16 hex digits of the model's SHA-256>-<sweep|gated>.f32le`. It prints nothing but those file names.
- [ ] **Step 3: Write the failing tests.**

  `crates/model-adapters/tests/speaker_embedding.rs` (`voice(hz, n, seed)` is `synthetic_voice(hz, 16_000, n, seed)`):
  ```rust
  fn the_toy_model_loads_and_reports_its_kind_digest_and_size()
  // WeSpeaker: dimension() == 16, sha256_hex() == speaker_model_digest(&bytes)
  fn the_toy_fixtures_are_the_committed_bytes()
  // each of the three files is under 8 * 1024 bytes and its digest equals a constant pinned in this test
  fn one_loaded_model_embeds_inputs_of_any_length()
  // 8_000, 16_000, 80_000 and 160_000 samples of voice(300.0, n, 1): Ok, 16 finite values, not all zero
  fn the_same_generated_voice_scores_high_and_another_scores_low()
  // for both kinds: a1 = voice(300.0, 32_000, 1), a2 = voice(300.0, 80_000, 2), b = voice(3000.0, 32_000, 3)
  // cosine(a1, a2) >= 0.90 and cosine(a1, b) <= 0.50
  fn inputs_outside_the_bounds_are_refused()
  // 7_999 samples -> TooShort; 160_001 -> TooLong; one NaN -> NotFinite; 16_000 zeros and 16_000 of 0.25 -> NoSignal
  fn a_missing_file_is_unreadable()
  fn a_directory_or_a_named_pipe_is_unreadable_without_waiting()   // unix; each returns Unreadable within 2 s
  fn a_file_over_the_size_bound_is_unreadable()                    // a sparse file of MAX_SPEAKER_MODEL_BYTES + 1
  fn another_digest_is_a_mismatch()                                // the toy file with [0; 32]
  fn bytes_that_are_not_a_model_do_not_load()                      // 1_024 bytes of 0x5A with their own digest -> NotLoadable
  fn a_model_that_gives_no_vector_is_refused()                     // toy-no-vector.onnx -> NoVector
  fn the_engine_is_send_and_sync()
  fn kind_names_parse_back_and_nothing_else_does()                 // ALL round-trips; "", "wespeaker", "WESPEAKER-FBANK-V1" -> None
  ```
  If the generated voices miss the two cosine bounds, report it; change the signal's constants in `synthetic_voice`, never the bounds.

  `crates/model-adapters/tests/speaker_embedding_real.rs`, each test returning at once unless both environment variables are set:
  ```rust
  fn the_engine_matches_the_publishers_reference()
  // both 2 s signals: cosine(ours, reference-<digest16>-<signal>.f32le) >= 0.999; a missing reference file fails
  fn the_model_gives_a_usable_vector_at_the_shortest_and_longest_input()   // 8_000 and 160_000 samples of voice(300.0, n, 1)
  fn ten_seconds_embed_time_is_printed()   // 20 runs of 160_000 samples; prints only "median_us=<n> p95_us=<n> load_us=<n> dimension=<n>"
  ```
- [ ] **Step 4: Run.** `cargo test -p conversation-model-adapters --test speaker_embedding --locked`. Expected: compile failure.
- [ ] **Step 5: Implement** the two modules and export their items from `lib.rs`.
- [ ] **Step 6: Run** `cargo test -p conversation-model-adapters --locked`, fmt and clippy. Expected: all pass; the three real-model tests pass by returning early.
- [ ] **Step 7: Commit.** `git commit -m "feat(adapters): voice embedding engine on tract with toy models for the gates"`

---

### Task 3: The engine as a `VoiceEmbedder`

**Files:**
- Create: `crates/runtime/src/speaker_embedder.rs`, `crates/runtime/tests/speaker_embedder.rs`
- Modify: `crates/runtime/src/lib.rs`

**Interfaces:**
- Consumes: Task 2's `SpeakerEmbeddingEngine`, `SpeakerEmbeddingError`, `synthetic_voice`; `VoiceEmbedder`, `SpeakerFuture` (`crates/runtime/src/speaker_stage.rs`, unchanged); `SignatureModel::new`.
- Produces:
  ```rust
  /// A loaded voice embedding model as the runtime's `VoiceEmbedder`.
  pub struct ModelVoiceEmbedder { /* Arc<SpeakerEmbeddingEngine>, SignatureModel */ }
  impl ModelVoiceEmbedder {
      /// The signature model is the engine's kind name with the file's digest as its version.
      pub fn new(engine: SpeakerEmbeddingEngine) -> Result<Self, RuntimeError>;
      pub fn dimension(&self) -> usize;
  }
  impl VoiceEmbedder for ModelVoiceEmbedder { /* model(), embed() */ }
  ```
  `embed` runs the engine in `tokio::task::spawn_blocking`. The closure checks the token before the features and again before the model runs and does no work once it is cancelled; the future returns as soon as the token fires. Every failure is a `RuntimeError` of kind `Adapter`, stage `Memory`, with a fixed sentence: `the turn's audio cannot give a voice embedding` for `TooShort`, `TooLong`, `NotFinite` and `NoSignal`; `the voice embedding model failed` for `Inference` and a failed task; `the voice embedding was cancelled`. This is how an input too short for the model reaches the stage: `SessionSpeakerIdentity::gather` already turns an embedder error into a turn with no voice, which the engine labels someone new.

- [ ] **Step 1: Write the failing tests** in `crates/runtime/tests/speaker_embedder.rs`, loading `toy-speaker.onnx` and `toy-speaker-b.onnx` from `crates/model-adapters/tests/fixtures/speaker-embedding/` relative to `CARGO_MANIFEST_DIR`, with a temporary `SqliteMemoryStore`, the policy of `tests/support/speaker_fakes.rs` (`0.80, 0.60, 0.10, 0.85, 1500, 5000, 3`) and share 0.75:
  ```rust
  fn the_signature_model_is_the_kinds_name_and_the_files_digest()
  // model() == SignatureModel::new("wespeaker-fbank-v1", <digest of the file>)
  fn two_files_of_one_kind_are_two_signature_models()
  async fn the_embedder_returns_the_engines_vector()            // on a current-thread runtime, equal to engine.embed
  async fn a_cancelled_embedding_gives_no_vector()              // token cancelled before the call: Err within 100 ms
  async fn a_generated_voice_enrolled_from_a_file_is_identified_in_a_session()
  // FileEnrolment::run, NewPerson "Jack", synthetic_voice(300.0, 16_000, 177_600, 2): Stored, Mature.
  // SpeakerIdentityStage with a source giving synthetic_voice(300.0, 16_000, 32_000, 5), one final segment,
  // speech_ms 1_600: Identified, Speaker::Person Jack, confirmed, memory_subject Some(jack).
  // The same with 3000.0: Identified, Speaker::SomeoneNew, memory_subject None.
  async fn a_turn_too_short_for_the_model_proceeds_with_no_voice_and_is_not_late()
  // 4_000 samples, then 16_000 zeros, then a NaN sample: each StageOutcome::Identified with Speaker::SomeoneNew
  async fn a_person_enrolled_with_one_model_file_is_unknown_to_another()
  // enrol Jack with toy-speaker; a stage on toy-speaker-b hears the same voice: SomeoneNew;
  // store.signatures(key, <model b>) is empty and Jack's 2 samples under model a are unchanged
  ```
  (177,600 samples end inside a tone stretch, so the cutter keeps two whole 5 s windows.)
- [ ] **Step 2: Run.** `cargo test -p conversation-runtime --test speaker_embedder --locked`. Expected: compile failure.
- [ ] **Step 3: Implement** `ModelVoiceEmbedder`; export it from `lib.rs`.
- [ ] **Step 4: Run** `cargo test -p conversation-runtime --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(runtime): run the voice embedding engine behind VoiceEmbedder"`

---

### Task 4: The probe: manifest, windows and timing

**Files:**
- Create: `tests/speaker/Cargo.toml` (package and binary `conversation-speaker-probe`, laid out as `tests/memory/Cargo.toml` is), `tests/speaker/src/main.rs`, `tests/speaker/src/manifest.rs`, `tests/speaker/src/measure.rs`, `tests/speaker/tests/probe_cli.rs`, `crates/model-adapters/src/resample.rs`
- Modify: `Cargo.toml` (workspace member `tests/speaker`), `Cargo.lock`, `crates/model-adapters/src/lib.rs`, `crates/model-adapters/src/wav_pcm.rs`, `crates/model-adapters/tests/wav_pcm.rs`, `apps/runtime-gateway/src/speaker_audio.rs`

**Interfaces:**
- Consumes: Tasks 2 and 3; `speech_windows`, `embed_speech_windows`, `decide_file_enrolment`, `TargetVoice`, `EnrolmentRoom`, `VoiceDirectory`, `IdentityPolicy` (`crates/runtime`).
- Produces:
  ```rust
  // model-adapters resample.rs: moved unchanged, with its filter and its tests, from
  // apps/runtime-gateway/src/speaker_audio.rs; the gateway now imports it.
  pub fn resample_24k_to_16k(samples: &[i16]) -> Vec<f32>;
  // model-adapters wav_pcm.rs, reusing the chunk parser; wav_pcm16_mono_16k now calls it.
  /// Mono 16-bit PCM WAV at exactly `sample_rate_hz`, as its samples. Any other format is an error.
  pub fn wav_pcm16_mono(bytes: &[u8], sample_rate_hz: u32) -> Result<Vec<i16>, AdapterError>;
  ```
  The probe's command line. Every form begins with the model, loaded through `SpeakerEmbeddingEngine::load` and `ModelVoiceEmbedder::new`:
  ```
  conversation-speaker-probe timing  --model-kind <kind> --model-path <abs> --model-sha256 <64 hex> [--runs <n>]
  conversation-speaker-probe windows --model-kind … --model-path … --model-sha256 … --manifest <abs> --min-sample-ms <n> --anchor-scores <v,v,…>
  ```
  The manifest is TOML the deployer writes; unknown keys are refused; it holds no name:
  ```toml
  [[audio]]
  id = 1                      # unique integer
  path = "/absolute/file.wav" # mono 16-bit PCM WAV
  rate_hz = 16000             # 16000, or 24000 for media-bridge items

  [[clip]]                    # read by `windows`
  audio = 1
  start = 0                   # samples of the file's own rate, [start, end)
  end = 480000
  tag = "two-3s-30"           # [a-z0-9-]{1,32}
  ```
  Task 5 adds `[[enrol]]` and `[[item]]`; this task's parser accepts and ignores them.

  Output on standard output, one record per line, `key=value` fields separated by one space, scores with four decimals:
  - `timing`: `load load_us=<n> dimension=<n>`, then, for `--runs` (default 20) embeddings of `synthetic_voice(300.0, 16_000, 160_000, 1)`, `timing samples=160000 runs=<n> median_us=<n> p95_us=<n>`.
  - `windows`, per clip in manifest order: `clip index=<n> tag=<tag> clip_ms=<n> windows=<n> speech_ms=<n> dropped_ms=<n>`, where `speech_ms` is the sum of the windows' `speech_ms`; then per anchor score `clip-kept index=<n> anchor_score=<v> kept=<n> not_matching=<n>`. The clip is cut by `speech_windows(samples, min_sample_ms)` and embedded once by `embed_speech_windows`; each `clip-kept` line is one call of `decide_file_enrolment(TargetVoice::None, …)` with an empty `VoiceDirectory`, `min_kept_share` `f32::MIN_POSITIVE`, `EnrolmentRoom { enrolment: usize::MAX, refinement: 0 }` and a policy whose `anchor_score` is the grid value (its other fields have no effect on this call). `windows` clips must be 16 kHz.

  Standard error carries one fixed sentence after `speaker probe failed: ` and the exit status is 1: `the arguments are invalid`; `the manifest is not valid`; `an audio file could not be read`; `an audio file is not mono 16-bit PCM WAV at its declared rate`; `a range lies outside its audio file`; `this audio must be 16 kHz`; `the model file could not be read`; `the model file does not match its digest`; `the model could not be loaded`; `the model did not give a voice signature for the test input`; `the measurement could not be completed`. The probe prints no name, no path and no signature, and never logs.

- [ ] **Step 1: Write the failing tests.** `crates/model-adapters/tests/wav_pcm.rs`: `a_24k_mono_pcm16_file_decodes_at_24k_and_is_refused_at_16k`. `tests/speaker/tests/probe_cli.rs` runs the built binary (`CARGO_BIN_EXE_conversation-speaker-probe`) with `toy-speaker.onnx` and WAV files of `synthetic_voice` written into a temporary directory:
  ```rust
  fn timing_prints_only_numbers()
  // --runs 3: stdout is exactly two lines, "load load_us=<digits> dimension=16" and
  // "timing samples=160000 runs=3 median_us=<digits> p95_us=<digits>"
  fn windows_reports_what_the_cutter_and_the_enrolment_rule_keep()
  // clip 0, tag "one": 241_600 samples of the 300 Hz voice; clip 1, tag "two": 5 s at 300 Hz, 5 s at 3000 Hz,
  // then 81_600 samples at 300 Hz; --min-sample-ms 1500 --anchor-scores 0.5,0.9
  // clip 0: windows=3, and "clip-kept index=0 anchor_score=0.9000 kept=3 not_matching=0"
  // clip 1: windows=3, and "clip-kept index=1 anchor_score=0.9000 kept=2 not_matching=1"
  fn manifest_errors_are_fixed_sentences_without_paths()
  // a range past the end of its file; an unknown audio id; a relative path; rate_hz 8000; a file whose header
  // rate differs from rate_hz; a tag with an upper-case letter; an unknown key; a 24 kHz clip for `windows`:
  // exit 1, empty stdout, stderr is one of the sentences above and contains no path given to the probe
  fn a_wrong_digest_stops_the_probe_before_any_audio_is_read()   // the audio path does not exist
  ```
- [ ] **Step 2: Run.** `cargo test -p conversation-speaker-probe --locked`. Expected: the package does not exist.
- [ ] **Step 3: Implement.** Move the resampler first, with its two tests (`resampling_keeps_speech_band_tones_and_removes_aliases`, `resampling_keeps_its_edges_quiet_and_in_range`) and their helpers `sine` and `rms`. `assert_all_near` is copied into the new module and also stays in `speaker_audio.rs`, where the `MediaTurnAudio` tests use it. Run `cargo test -p conversation-model-adapters --lib --locked resampling` to see the two tests pass from their new home and `cargo test -p conversation-runtime-gateway --lib --locked speaker_audio` to see the tests that stayed; then the WAV helper; then the probe.
- [ ] **Step 4: Run** `cargo test -p conversation-speaker-probe -p conversation-model-adapters -p conversation-runtime-gateway --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(probe): speaker probe with the windows and timing measurements"`

---

### Task 5: The probe: enrolment, scoring and anchors

**Files:**
- Modify: `tests/speaker/src/main.rs`, `manifest.rs`, `measure.rs`, `tests/speaker/tests/probe_cli.rs`, `crates/runtime/src/speaker_enrolment.rs`, `crates/runtime/tests/speaker_enrolment_rules.rs`, `apps/runtime-gateway/src/people_command.rs` (its `reason` function now calls `code`), `AGENTS.md`
- Create: `docs/speaker-identity-evaluation.md`

**Interfaces:**
- Consumes: Task 4; `FileEnrolment`, `FileEnrolmentRequest`, `FileEnrolmentTarget`, `FileEnrolmentOutcome`, `classify`, `cosine`, `VoiceEvidence`; `SqliteMemoryStore::initialize`, `SignatureKey::from_hex`, `PeopleStore::signatures`; `resample_24k_to_16k`.
- Produces:
  ```rust
  // crates/runtime speaker_enrolment.rs: the strings people_command.rs prints today, moved here unchanged
  impl EnrolmentRefusal { pub const fn code(self) -> &'static str; }
  ```
  ```
  conversation-speaker-probe score   --model-… --manifest <abs> --values <abs> [--enrol-set <tag>] [--leave-one-out]
                                     [--confident-scores <v,…> --margins <v,…>]
  conversation-speaker-probe anchors --model-… --manifest <abs>
  ```
  ```toml
  [[enrol]]                  # one `people enrol` run each, applied in file order
  label = 3                  # integer person label
  audio = 1                  # must be a 16 kHz file
  start = 0
  end = 2400000
  set = "main"               # optional tag, default "main"; --enrol-set picks one set

  [[item]]
  label = 3
  audio = 2
  start = 16000
  end = 80000
  split = "tune"             # "tune" or "held-out"
  condition = "room-room"    # tag
  group = "cross"            # optional tag, default "main"
  anchor = false             # optional; read by `anchors`
  ```
  `--values` is a TOML file with exactly `confident_score`, `possible_score`, `margin`, `anchor_score`, `min_sample_ms`, `maturity_speech_ms`, `refinement_cap` and `file_min_kept_share`: every key required, unknown keys refused, checked by `IdentityPolicy::validate` and the share rule; otherwise `the values file is not valid`.

  `score`:
  1. A `SqliteMemoryStore` in a new temporary directory with a key of 32 random bytes; the directory is removed when the probe ends, on every path. The probe never opens another store.
  2. Each `[[enrol]]` entry of the chosen set, in order, is one `FileEnrolment::run` with `check` false: `NewPerson { display: "probe <label>" }` while the label has no person, `Person(id)` afterwards. Output: `enrol index=<n> label=<l> set=<s> outcome=<stored|refused> reason=<code|-> windows=<n> kept=<n> not_matching=<n> over_limit=<n> dropped_ms=<n> stored_speech_ms=<n> maturity=<provisional|mature|->`.
  3. Each item's samples are its range, passed through `resample_24k_to_16k` when its file is 24 kHz, then cut to their last 160,000. The embedding is timed. Scores are `VoiceDirectory::new(&store.signatures(…)).scores(…)`, the evidence is `classify` under the values. Output: `item index=<n> label=<l> known=<0|1> split=<s> condition=<c> group=<g> ms=<n> best=<label|-> best_score=<v> runner_up=<v> evidence=<confident|possible|unknown|none> embed_us=<n>`; `evidence=none` when the embedder refused the item.
  4. With `--leave-one-out`, for each label that has items: a fresh store, every enrol entry of the set except that label's, and that label's items scored again with `known=0`. Embeddings are cached by the SHA-256 of their samples, so nothing is embedded twice.
  5. Counts. A known item is `confident_correct` or `confident_wrong` by whether the confident person is its label; an item with `known=0` that comes out confident for anyone is `left_out_confident`. An item's length is `short` under 1,500 ms, `medium` up to 3,000 ms and `long` above. One line for every combination of split, group, condition and length that has items, and one with `length=all` for every split, group and condition that has items: `summary split= group= condition= length= items= confident_correct= confident_wrong= possible= unknown= left_out_items= left_out_confident= left_out_possible= left_out_unknown=`. With the two grids, one line per pair and split, `grid confident_score=<v> margin=<v> split=<s> …` with the same counts, each from `classify` with those two values replaced.

  `anchors`: every item is embedded; for each item with `anchor = true` and every other item, `pair anchor=<index> item=<index> same=<0|1> score=<v>` with `cosine` of the two embeddings.

- [ ] **Step 1: Write the failing tests** in `probe_cli.rs`. Labels 1 and 2 are the 300 Hz and 3000 Hz voices, each enrolled from 177,600 samples; values `0.80, 0.60, 0.10, 0.85, 1500, 5000, 3, 0.75`:
  ```rust
  fn score_enrols_and_scores_generated_voices()
  // "enrol index=0 label=1 set=main outcome=stored reason=- windows=2 kept=2 not_matching=0 over_limit=0 …
  //  stored_speech_ms=10000 maturity=mature"; a 2 s item of each label and a 2 s item of label 1 from a
  // 24 kHz file: each has best == its label and evidence=confident; the tune summary for length=all has confident_wrong=0
  fn leave_one_out_scores_the_left_out_label_as_unknown()
  // label 2's item again with known=0 and evidence=unknown; left_out_items=1 left_out_unknown=1 left_out_confident=0
  fn a_second_enrol_entry_for_a_label_goes_to_that_person()
  // a second entry of the same voice: outcome=stored; of the other voice: outcome=refused reason=does-not-match-target
  fn enrol_sets_select_which_entries_apply()            // an entry in set "s5" is not run without --enrol-set s5
  fn the_grid_counts_follow_the_shipped_classifier()    // --confident-scores 0.5,1.0 --margins 0.0: at 1.0000 no item is confident
  fn anchors_prints_one_pair_per_anchor_and_other_item()   // same=1 pairs score >= 0.90, same=0 pairs <= 0.50
  fn enrolling_from_24_khz_audio_is_refused()              // "this audio must be 16 kHz"
  fn a_values_file_missing_a_key_or_holding_another_is_refused()
  fn output_holds_no_path_no_name_and_no_vector()          // stdout and stderr hold no path given, no "probe 1", no '['
  fn the_temporary_store_is_gone_when_the_probe_ends()     // TMPDIR points at a test directory, empty afterwards; also after a refused run
  ```
  In `crates/runtime/tests/speaker_enrolment_rules.rs`: `every_refusal_has_its_report_code` (the eleven strings `people_command.rs` prints today).
- [ ] **Step 2: Run.** `cargo test -p conversation-speaker-probe --locked`. Expected: the new tests fail with `the arguments are invalid`.
- [ ] **Step 3: Implement** the two subcommands and `code`.
- [ ] **Step 4: Write `docs/speaker-identity-evaluation.md`:** what the probe is for and that it runs the shipped cutter, enrolment rules and matcher; the manifest and values formats; the four subcommands and every output record; the method of the design's Stage 2 in the order Tasks 7 and 16 run it; the load check's result from "Established before this plan"; and one sentence that SpeechBrain ECAPA was not measured and why: it has no published ONNX file, its audio preparation is not the Kaldi one the engine carries, and two upstream issues on exporting it were open on 2026-12-11, so a faithful export is not little work. No task tries an export. The note has no row per person, no chosen model and no value. Add one row to the "Already built" table in `AGENTS.md`: `Voice embedding engine and speaker probe`, pointing at `crates/model-adapters/src/speaker_embedding.rs`, `speaker_fbank.rs`, `crates/runtime/src/speaker_embedder.rs`, `tests/speaker`, `docs/speaker-identity-evaluation.md`.
- [ ] **Step 5: Run** `cargo test -p conversation-speaker-probe -p conversation-runtime -p conversation-runtime-gateway --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 6: Commit.** `git commit -m "feat(probe): enrol and score a manifest through the shipped rules"`

---

### Task 6: Parity and input bounds on the real model files (controller, owner's Mac)

Not an implementer task. The controller runs it on the owner's Mac. No model path is written into any repository file.

**Interfaces:**
- Consumes: Task 2's `speaker_embedding_real.rs` and `make_embedding_reference.py`.
- Produces: eight committed reference files, `reference-<digest16>-<sweep|gated>.f32le`, and a pass for all four candidates.

- [ ] **Step 1:** For each of the four files, run `make_embedding_reference.py` with its kind (`wespeaker-fbank-v1` for the two WeSpeaker files, `3dspeaker-fbank-v1` for the two 3D-Speaker files) and the fixture directory as `--out`.
- [ ] **Step 2:** For each file, with `CONVERSATION_SPEAKER_MODEL_PATH` and `CONVERSATION_SPEAKER_MODEL_KIND` set: `cargo test -p conversation-model-adapters --test speaker_embedding_real --release --locked -- --nocapture`. Expected: parity at 0.999 or above on both signals, a usable vector at 8,000 and at 160,000 samples, and one timing line.
- [ ] **Step 3:** If parity fails for a kind, the filterbank is wrong: return to Task 1 with the failing kind; do not lower 0.999. If a candidate gives no usable vector at 8,000 samples, raise `MIN_EMBEDDING_SAMPLES` to the smallest multiple of 1,600 at which all four do, in Task 2's file and tests, before Task 7.
- [ ] **Step 4:** Check that each reference file holds only `dimension` × 4 bytes, then commit the eight files: `git commit -m "test(adapters): publisher reference vectors for the generated signals"`. Keep the four timing lines for Task 17.

---

### Task 7: The two-voice and cutter measurement (controller, owner's Mac)

Not an implementer task. The manifest, the clips and every figure stay on the owner's Mac.

**Interfaces:**
- Consumes: the probe's `windows` subcommand, built with `cargo build --release -p conversation-speaker-probe --locked`; Task 6's pass.
- Produces: the private tables Task 8 brings to the owner.

- [ ] **Step 1: Prepare the clips**, each 16 kHz mono 16-bit PCM WAV cut from the labelled turn ranges with no silence added:
  - two-voice clips: two labelled people alternating, for at least three pairs of people that include the closest pair of different people in the evidence, with stretches of about 3 s and of about 6 s, at total lengths 15, 30, 60 and 150 s; tags `two-3s-15` through `two-6s-150`;
  - one-voice clips of the same four lengths from one person each; tags `one-15` through `one-150`;
  - every person's existing enrolment clip; tag `ordinary`.
- [ ] **Step 2: Write the manifest** (`[[audio]]` and `[[clip]]` entries only) outside the repository.
- [ ] **Step 3: Run** `windows` for each of the four candidates with `--min-sample-ms 1500 --anchor-scores 0.30,0.35,…,0.95` (fourteen values), keeping each output outside the repository.
- [ ] **Step 4: Tabulate**, per candidate: by clip length and stretch length, the share of windows kept (`kept / windows`) at each anchor score, two-voice beside one-voice; and for the ordinary clips, `speech_ms + dropped_ms` beside the clip's labelled speech duration from the turn ranges, so lost speech and kept silence both show.

---

### Task 8: Owner stop: the cutter

Work on Tasks 15 and 16 stops here until the owner answers. Tasks 9 to 14 do not wait.

- [ ] **Step 1: Bring to the owner**, in the conversation and in no repository file: Task 7's two tables for each candidate; one sentence on what the level gate kept and dropped on ordinary clips; and one recommendation among the options below, with the figure that supports it.
- [ ] **Step 2: Record the answer** in the controller's notes. Each answer changes later tasks as follows.

  | Answer | Effect |
  |---|---|
  | The cutter as built | Task 15 is skipped. |
  | Windows never span a removed pause | Task 15, variant A, before Task 16. |
  | A minimum number of windows before one clip can make a person mature | Task 15, variant B, before Task 16; the number itself is set at Task 17 and lives in private configuration. |
  | The cutter's constants change (only if clips lost speech or kept silence) | Task 15, variant C, with the constants the owner approved, before Task 16. It can combine with any answer above. |

  Every figure in Task 16 is measured with the cutter that results.

---

### Task 9: The store: a limit per model, the key of a store with no signature, a review mark

**Files:**
- Modify: `crates/memory/src/sqlite/signatures.rs` (`check_key` at line 315, `signature_count` at line 246, `insert_signature` at line 45), `crates/memory/src/sqlite/people.rs` (`apply_enrolment`, lines 236-282), `crates/memory/src/people.rs` (`EnrolmentBatch` and the trait comments), `crates/memory/src/signatures.rs` (the comment on `MAX_SIGNATURES_PER_PERSON`), `crates/runtime/src/speaker_enrolment.rs` (the one `EnrolmentBatch` literal), every test that builds an `EnrolmentBatch`
- Test: `crates/memory/tests/signatures.rs`, `crates/memory/tests/enrolment.rs`, `apps/runtime-gateway/src/config_speaker_identity_tests.rs`, `apps/runtime-gateway/tests/config.rs`, `apps/runtime-gateway/tests/people_enrol.rs`

**Interfaces:**
- Produces:
  ```rust
  pub struct EnrolmentBatch {
      pub subject: EnrolmentSubject,
      pub samples: Vec<VoiceSignatureDraft>,
      pub mark_mature: bool,
      /// Marks the person for the owner's review. `Conflict` for the owner.
      pub mark_for_review: bool,
  }
  ```
  The rules, with no schema change:
  - **The limit bounds a person's samples of one model.** Every place the limit is enforced or the count is read:

    | Place | After this task |
    |---|---|
    | `insert_signature`, `sqlite/signatures.rs:45`, through `signature_count` (line 246) | counts the person's samples of the draft's model |
    | `apply_enrolment`, `sqlite/people.rs:263-270` | the change check at line 264 still compares the count of every model with `expected_signatures`; the limit at line 270 refuses with `LimitExceeded` when, for any model in the batch, the person's samples of that model plus the batch's exceed 64 |
    | `read_source_counts`, `sqlite/signatures.rs:53` (`signature_source_counts`) | unchanged: every model. Read by `people list` (`people_command.rs:182`) and by `FileEnrolment::run` (`speaker_enrolment.rs:471`) |
    | `FileEnrolment::run`, room, `speaker_enrolment.rs:510` | Task 10 |
    | `SpeakerIdentitySession::add_sample`, `speaker_identity.rs:481` | unchanged: it relies on `insert_signature`'s refusal, so a live session now fills 64 samples of its own model |
    | `IdentityPolicy::validate`, `speaker_matching.rs:45` | unchanged: `refinement_cap` at most 64 |
    | `merge_people`, `sqlite/people.rs:152` | unchanged: a merge is never refused for the limit |
  - **A store that holds no voice signature is bound again to the key supplied.** The store is bound to its key in `check_key` (`sqlite/signatures.rs:315`), called by `verify_key`, `insert_signature`, `read_signatures` and `apply_enrolment`. When the stored check value does not open under the key: if `voice_signatures` has no row, replace the check value with one sealed under this key and return `Ok`; otherwise `KeyMismatch` as today. The gateway reaches it through `SpeakerIdentityConfig::settings` (`apps/runtime-gateway/src/config.rs:2676`).
  - `mark_for_review` sets `needs_review` on the batch's person in the same transaction.

- [ ] **Step 1: Write the failing tests.**

  `crates/memory/tests/signatures.rs`:
  ```rust
  fn a_store_with_no_signature_is_bound_again_to_the_key_supplied()   // replaces first_key_used_is_the_only_key_accepted:
  // verify(a) ok, verify(b) ok, verify(a) ok
  fn once_a_signature_is_stored_under_one_key_the_other_key_is_refused()
  // verify(a), verify(b), add_signature(b): then verify(a), signatures(a), add_signature(a) and apply_enrolment(a)
  // with a one-sample batch are each KeyMismatch, and signatures(b) holds 1. (An empty batch is Conflict before
  // the key is checked, sqlite/people.rs:241.)
  fn deleting_the_last_signature_frees_the_key_again()               // delete the only person holding samples: verify(b) ok
  fn resetting_voice_signatures_lets_a_new_key_start_over()          // rewritten: after the reset and verify(b),
  // add a signature under b; only then is verify(a) KeyMismatch
  fn signatures_per_person_are_bounded()                             // extended: the 65th of the same model is LimitExceeded
  // and one of another model is stored
  ```
  `crates/memory/tests/enrolment.rs`:
  ```rust
  fn the_sample_limit_bounds_samples_of_one_model()   // replaces the_sample_limit_counts_samples_of_every_model:
  // 63 of model "ecapa" plus a batch of 2 of "eres2net": stored; 64 of "ecapa" plus a batch of 1 "ecapa":
  // LimitExceeded and nothing stored; 64 of each model held together
  fn an_existing_person_is_marked_for_review_in_the_same_write()
  fn marking_the_owner_for_review_is_refused_and_stores_nothing()   // Conflict
  ```
  `the_expected_count_includes_samples_of_every_model` and `the_first_enrolment_binds_the_key_and_a_different_key_is_refused` stay as they are.

  Gateway tests that assumed a store with no signature keeps its first key:
  - `config_speaker_identity_tests.rs`, `settings_carry_the_key_the_policy_and_the_wait`: its last assertion becomes "another key is accepted while the store holds no signature".
  - `config_speaker_identity_tests.rs`, `a_test_voice_embedder_lets_the_section_load`: a signature is stored before the other key is tried.
  - `tests/config.rs`, `a_different_speaker_identity_key_is_refused_for_a_store_already_bound`: a signature is stored under the first key before the second is tried.
  - `tests/config.rs`, new: `a_mistyped_key_on_a_new_store_is_corrected_by_supplying_the_right_key` (validate with one key, then with another: both pass the key check, and a signature stored under the second key reads back).
  - `tests/people_enrol.rs`, `a_wrong_signature_key_is_refused_before_the_audio_is_opened`: Chris is enrolled before the key is changed.
- [ ] **Step 2: Run.** `cargo test -p conversation-memory --locked`. Expected: the new tests fail; `mark_for_review` does not compile.
- [ ] **Step 3: Implement** the three rules. Every `EnrolmentBatch` literal gains `mark_for_review: false`.
- [ ] **Step 4: Run** `cargo test -p conversation-memory -p conversation-runtime -p conversation-runtime-gateway --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(memory): bound samples per model and let a store with no signature take a corrected key"`

---

### Task 10: Enrolment after a change of model

**Files:**
- Modify: `crates/runtime/src/speaker_enrolment.rs` (`FileEnrolment::run` steps 3, 5, 7 and 8; `EnrolmentRefusal`), `apps/runtime-gateway/src/people_command.rs`, `docs/people-command.md`
- Test: `crates/runtime/tests/speaker_enrolment.rs`, `crates/runtime/tests/speaker_identity.rs`, `apps/runtime-gateway/tests/people_enrol.rs`

**Interfaces:**
- Consumes: Task 9's `mark_for_review` and per-model limit.
- Produces:
  ```rust
  pub enum EnrolmentRefusal {
      NoSpeech, InvalidName, NameTaken, UnknownPerson,
      /// A mature person with no voice from the current model, and a clip whose kept speech is
      /// under `maturity_speech_ms`.
      ShortOfMaturity,
      MatchesAnotherPerson(PersonId), NotOneVoice,
      DoesNotMatchTarget { closest: Option<PersonId> },
      NoRoom, PeopleLimit, StoreChanged,
  }
  // code(): "short-of-maturity". `MatureWithoutCurrentModel` and "mature-without-current-model" are removed.
  ```
  `FileEnrolment::run` changes in these places and no other:
  - Step 3: a target with no sample from the current model is `TargetVoice::None`, a mature person included.
  - Step 5: room is worked out from the target's samples of the current model (those in the signatures just read), not of every model. `expected_signatures` is still the count of every model.
  - After the rules pass, for a mature person who is not the owner and had no sample from the current model: kept speech under `maturity_speech_ms` is `Refused(ShortOfMaturity)` and nothing is stored. The person's maturity is never changed by the run.
  - Step 8: an existing target who is not the owner, had `TargetVoice::None`, and whose clip `resembles` a known person is written with `mark_for_review: true`. The owner's existing refusal for a resembling clip stands.

  The identity engine, the matcher and `decide_claim` are not touched.

- [ ] **Step 1: Write the failing tests.**

  `crates/runtime/tests/speaker_enrolment.rs` (the person's earlier samples are of `other_model()`):
  ```rust
  async fn a_mature_person_with_no_voice_from_this_model_is_enrolled_again_and_stays_mature()
  // replaces a_mature_person_with_no_sample_from_this_model_is_refused: a clip of maturity_speech_ms is Stored,
  // with one Anchor and the rest Enrolment under model(); the person's id, names, maturity and other-model samples are
  // unchanged, and a memory about them added before the run (as crates/memory/tests/subject.rs adds one) is still theirs
  async fn a_clip_short_of_maturity_is_refused_for_a_mature_person_with_no_voice()
  // Refused(ShortOfMaturity); people() and signature_source_counts() unchanged
  async fn the_owner_with_no_voice_from_this_model_is_enrolled_again()
  // the owner holds samples of other_model() and a memory stored before the run: any kept clip is Stored, the owner
  // is not marked mature, and the memory read back after the run is still the owner's
  async fn a_person_enrolled_again_from_a_clip_resembling_someone_is_marked_for_review()   // needs_review true, report.resembles Some
  async fn room_counts_only_samples_of_the_current_model()
  // 64 samples of other_model() held: a two-window clip is Stored with kept 2
  ```
  `crates/runtime/tests/speaker_identity.rs`:
  ```rust
  fn a_claim_to_the_name_of_a_mature_person_with_no_voice_reaches_none_of_their_memories()
  // Jack is mature with samples of another model only. A stranger's turn claiming "Jack": memory_subject None and
  // IdentityQuestion::IsNamed { name: "Jack" }. A yes: a second person, needs_review true, and memory_subject is that person, not Jack.
  ```
  `apps/runtime-gateway/tests/people_enrol.rs`: `a_mature_person_enrolled_again_short_of_maturity_is_refused_with_its_reason` (report line `reason\tshort-of-maturity`, exit failure). Task 5's `every_refusal_has_its_report_code` swaps the removed code for the new one.
- [ ] **Step 2: Run.** `cargo test -p conversation-runtime --test speaker_enrolment --locked`. Expected: compile failure, `ShortOfMaturity` not found.
- [ ] **Step 3: Implement.** In `docs/people-command.md` replace the `mature-without-current-model` reason with `short-of-maturity`, and add a short section "After a change of model": everyone is someone new until enrolled again with `--person` or `--owner`, one run each; a mature person stays mature and needs a clip that reaches `maturity_speech_ms` on its own; the new voice is not compared with the old one, so a wrong clip is undone only by deleting the person; the counts `people list` prints include samples of every model.
- [ ] **Step 4: Run** `cargo test -p conversation-runtime -p conversation-runtime-gateway -p conversation-speaker-probe --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(runtime): enrol a person again after a change of model"`

---

### Task 11: The gateway accepts the section

**Files:**
- Modify: `apps/runtime-gateway/src/config.rs`, `apps/runtime-gateway/src/people_command.rs`, `apps/runtime-gateway/src/lib.rs`, `apps/runtime-gateway/src/main.rs` and `src/bin/conversation-runtime-gateway-scripted.rs` (the comments at lines 141 and 116 only), `configs/gateway.example.toml`, `docs/people-command.md`, `docs/HUMAN-CHECKLIST.md` (section 10), `AGENTS.md`, `ROADMAP.md`
- Test: `apps/runtime-gateway/tests/config.rs`, `apps/runtime-gateway/src/config_speaker_identity_tests.rs`, `apps/runtime-gateway/tests/people_enrol.rs`, `apps/runtime-gateway/tests/people_command.rs`, `apps/runtime-gateway/tests/speaker_identity.rs`

**Interfaces:**
- Consumes: `SpeakerEmbeddingEngine::load`, `SpeakerEmbeddingKind`, `SpeakerEmbeddingLoadError`, `speaker_model_digest`, `ModelVoiceEmbedder::new`.
- Produces:
  ```rust
  // SpeakerIdentityConfig gains three required keys, after the existing ones:
  model: String,            // a SpeakerEmbeddingKind name
  model_path: PathBuf,      // absolute
  model_sha256: String,     // 64 hexadecimal characters, either case
  pub struct VoiceModelSettings { pub kind: SpeakerEmbeddingKind, pub path: PathBuf, pub sha256: [u8; 32] }
  pub struct SpeakerIdentitySettings { /* existing fields */ pub model: VoiceModelSettings }
  impl SpeakerIdentitySettings {
      /// The one construction of the embedder: reads the file, checks its digest, loads the model
      /// and runs it once.
      pub fn load_embedder(&self) -> Result<Arc<dyn VoiceEmbedder>, GatewayConfigError>;
  }
  ```
  `SpeakerIdentityConfig::settings` checks the three keys last, after `file_min_kept_share`, and opens no file: `speaker identity model must be a supported kind`; `speaker identity model_path must be an absolute path`; `speaker identity model_sha256 must be 64 hexadecimal characters`.

  `load_embedder` maps the four startup failures, each to its own content-free error:

  | `SpeakerEmbeddingLoadError` | Configuration error |
  |---|---|
  | `Unreadable` | `speaker identity model file could not be read` |
  | `DigestMismatch` | `speaker identity model file does not match model_sha256` |
  | `NotLoadable` | `speaker identity model could not be loaded` |
  | `NoVector` | `speaker identity model did not give a voice signature for the test input` |

  Who calls it:
  - `GatewayConfig::validate`: after `deployment_plan`, when the section is present.
  - `build_adapters_with_provider_endpoints`: last, as today's final check is, unless a test embedder was passed. `GatewayConfig::load` and `ScriptedGatewayConfig::load` therefore both load the model.
  - `run_people_command` for `Enrol`, in its step 1, when its `embedder` argument is `None`. `Some` remains the tests' stand-in and opens no model file. `main` still passes `None`.
  - `deployment_plan` and `people_access` never call it, so `people list` and `people delete` never open the model file.

  `voice_embedding_model_unavailable` is deleted. `load_with_test_voice_embedder` stays.

- [ ] **Step 1: Write the failing tests.** Fixtures name `toy-speaker.onnx` by its path under `crates/model-adapters/tests/fixtures/speaker-embedding/` relative to `CARGO_MANIFEST_DIR` and its digest from `speaker_model_digest`; the three lines join every `[speaker_identity]` fixture.

  The five tests that assert the refusal sentence today, each rewritten below: in `apps/runtime-gateway/tests/config.rs`, `a_complete_speaker_identity_section_stops_only_at_the_missing_voice_model`, `a_different_speaker_identity_key_is_refused_for_a_store_already_bound` and `speaker_identity_values_are_required_and_bounded`; in `apps/runtime-gateway/src/config_speaker_identity_tests.rs`, `a_test_voice_embedder_lets_the_section_load`; in `apps/runtime-gateway/tests/people_enrol.rs`, `the_shipped_binary_refuses_enrol_for_want_of_a_model_before_opening_the_audio`.

  `apps/runtime-gateway/tests/config.rs` (the constant `MISSING_VOICE_MODEL` is deleted; each failure is asserted for `validate` and for `load`, and no message contains the model path, the digest or the key):
  ```rust
  fn a_configuration_naming_a_model_file_starts()
  // replaces a_complete_speaker_identity_section_stops_only_at_the_missing_voice_model: validate is Ok; load gives
  // speaker_identity whose embedder.model() is ("wespeaker-fbank-v1", <toy digest>); the file without the section still loads
  fn a_missing_model_file_stops_startup()                 // "speaker identity model file could not be read"; also a directory
  fn a_model_file_with_another_digest_stops_startup()     // model_sha256 of 64 zeros
  fn a_file_that_is_not_a_model_stops_startup()           // 1_024 bytes of 0x5A named with their own digest
  fn a_model_that_gives_no_vector_stops_startup()         // toy-no-vector.onnx with its own digest
  fn the_model_keys_are_checked_for_form_before_any_file_is_opened()
  // model "ecapa"; a relative model_path; model_sha256 of 63 characters and of 64 with a 'g': the three sentences above;
  // an upper-case digest is accepted
  ```
  and, rewritten in the same file: `a_different_speaker_identity_key_is_refused_for_a_store_already_bound` and `speaker_identity_values_are_required_and_bounded` use a passing `validate` where they used the refusal sentence as their pass marker, and the latter's list of required lines gains `model`, `model_path` and `model_sha256`.

  `apps/runtime-gateway/src/config_speaker_identity_tests.rs`: `a_test_voice_embedder_lets_the_section_load` is rewritten as `a_test_voice_embedder_stands_in_for_the_model_file`: with a `model_path` that does not exist, `GatewayConfig::load` fails with `speaker identity model file could not be read` and `load_with_test_voice_embedder` loads; the earlier checks still apply to both. `section()` gains the three keys, which reaches the file's other four tests.

  `apps/runtime-gateway/tests/people_enrol.rs`:
  ```rust
  fn the_shipped_binary_refuses_enrol_when_the_model_file_is_missing_before_opening_the_audio()
  // replaces the_shipped_binary_refuses_enrol_for_want_of_a_model_before_opening_the_audio: exit 1, empty stdout,
  // stderr exactly "people command failed: speaker identity model file could not be read\n"
  fn the_shipped_binary_enrols_a_generated_voice_with_the_configured_model()
  // toy model, a WAV of synthetic_voice(300.0, 16_000, 177_600, 2), --name Jack: exit 0, "outcome\tstored", "kept\t2"
  ```
  `apps/runtime-gateway/tests/people_command.rs`: `list_and_delete_never_open_the_model_file` (the section names a model path that does not exist; both succeed). `apps/runtime-gateway/tests/speaker_identity.rs`: the `SpeakerIdentitySettings` literal gains `model`.
- [ ] **Step 2: Run.** `cargo test -p conversation-runtime-gateway --test config --locked`. Expected: compile failure or the refusal sentence.
- [ ] **Step 3: Implement** the items above. Reword the comments that say this build has no model: `config.rs` (on `load_with_test_voice_embedder` and `validate`), `main.rs:141`, the scripted binary's line 116, `config_speaker_identity_tests.rs:82`, `tests/speaker_identity.rs:580`, and the module comments of `tests/people_enrol.rs` and of the `[speaker_identity]` block in `tests/config.rs`.
- [ ] **Step 4: Documents.**
  - `configs/gateway.example.toml`: the comment no longer says the section is refused; the commented block gains `model =`, `model_path =` and `model_sha256 =` with no value, a line listing the two kind names, and a line that the digest is the file's SHA-256 and that a replaced file stops startup.
  - `docs/people-command.md`: in the closing paragraph, the sentence about a build without a model is replaced by: `enrol` loads the configured model and checks its digest before the audio is opened, and each of the four failures is named; `list` and `delete` never open the model file. The paragraph's last sentence, that a store this command has opened is upgraded and an older build refuses it, stays.
  - `docs/HUMAN-CHECKLIST.md`, section 10: the "cannot be performed yet" paragraph goes; "Not yet performed." stays, with one sentence that the steps need a configuration naming a model and values from the deployment's own measurement.
  - `AGENTS.md`: the "Already built" row for the strict gateway configuration also names the model keys.
  - `ROADMAP.md`, "Current State": one item saying that speaker identity is built end to end behind an optional `[speaker_identity]` section, with a voice embedding model the deployer supplies and measures, and that its human checks are in the checklist and not yet performed. No model, value or person is named.
- [ ] **Step 5: Run** `cargo test -p conversation-runtime-gateway --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 6: Commit.** `git commit -m "feat(gateway): load the configured voice embedding model and accept speaker identity"`

---

### Task 12: The turn-audio record

**Files:**
- Create: `apps/runtime-gateway/src/turn_audio_record.rs`
- Modify: `crates/model-adapters/src/turn_audio.rs`, `crates/model-adapters/src/macos_voice_sidecar/process.rs`, `crates/model-adapters/src/lib.rs`, `apps/runtime-gateway/src/config.rs`, `apps/runtime-gateway/src/lib.rs`, `configs/gateway.example.toml`, `docs/HUMAN-CHECKLIST.md` (section 8)
- Test: the test modules of `turn_audio.rs` and `process.rs`, unit tests in `turn_audio_record.rs`, `apps/runtime-gateway/tests/config.rs`, `apps/runtime-gateway/tests/speaker_identity.rs`

**Interfaces:**
- Produces:
  ```rust
  // model-adapters turn_audio.rs
  /// What a version 2 sidecar session's reader saw arrive. Segment ids are the session-unique ones.
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub enum TurnAudioArrival {
      Hypothesis { segment_id: u64 },
      Final { segment_id: u64 },
      TurnAudio { segment_id: u64, final_segments: u16, samples: u32, speech_ms: u32, playback_overlap: bool },
  }
  pub trait TurnAudioArrivalObserver: Send + Sync {
      /// A sidecar session's reader started.
      fn session_began(&self);
      /// Called as each frame is read. Must return quickly and cannot fail the session.
      fn arrived(&self, since_session_start: Duration, arrival: TurnAudioArrival);
  }
  impl SidecarTurnAudio {
      /// A handle whose reader reports every arrival to `observer`.
      pub fn observed(observer: Arc<dyn TurnAudioArrivalObserver>) -> Self;
  }
  // gateway turn_audio_record.rs, exported from lib.rs (`pub use turn_audio_record::TurnAudioRecord;`)
  pub struct TurnAudioRecord { /* path, the open file and session start, behind a Mutex */ }
  impl TurnAudioRecord { pub fn new(path: PathBuf) -> Self; }
  impl TurnAudioArrivalObserver for TurnAudioRecord { /* … */ }
  // config.rs: SpeakerIdentityConfig gains
  #[serde(default, skip_serializing_if = "Option::is_none")] turn_audio_record: Option<PathBuf>,
  // and SpeakerIdentitySettings gains
  pub turn_audio_record: Option<PathBuf>,
  ```
  Where the record is written: the gateway reads the sidecar's frames in `run_stdout_reader` (`crates/model-adapters/src/macos_voice_sidecar/process.rs:1268`), which hands hypotheses and finals to `TurnAudioCollector::hypothesis` (line 1575) and turn audio to `TurnAudioCollector::turn_audio` (line 1599). `TurnAudioCollector::begin` calls `session_began` and notes the time. `hypothesis` reports `Hypothesis` or `Final` once the session-unique id is known. `turn_audio` reports `TurnAudio` once the id is known and before it decides whether to offer the audio, so a frame nobody asks for is still recorded; `speech_ms` is `captured_turn_audio`'s. Nothing is reported from `SidecarTurnAudio::take`, from the stage, or on the media-bridge path.

  The file, one line per arrival, tab-separated:
  ```
  <session start, Unix ms>	<ms since session start>	hypothesis	<segment id>
  <session start, Unix ms>	<ms since session start>	final	<segment id>
  <session start, Unix ms>	<ms since session start>	turn-audio	<segment id>	<final segments>	<samples>	<speech_ms>	<0|1 playback flag>
  ```
  `session_began` opens the file for appending, creating it with mode 0600 and without following a symbolic link, and uses it only when it is a regular file whose mode is exactly 0600; otherwise that session has no record (the mode and link rules are Unix's, as in `media_admission_evidence.rs`). A failed write drops the file for the rest of that session. Neither is reported anywhere and neither reaches the session.

  Configuration: `turn_audio_record` must be an absolute path whose parent is an existing directory, checked in `SpeakerIdentityConfig::settings` after the model keys: `speaker identity turn_audio_record must be an absolute path in an existing directory`. `VoiceConfig::build` (`config.rs:1195`) takes `speaker_identity: Option<&SpeakerIdentitySettings>` in place of its `speaker_identity: bool` and builds the handle with `SidecarTurnAudio::observed(Arc::new(TurnAudioRecord::new(path)))` when the key is set, `SidecarTurnAudio::new()` when it is not, and no handle without the section.

- [ ] **Step 1: Write the failing tests.**

  `process.rs` test module, with the existing reader harness and a recording observer:
  ```rust
  async fn every_hypothesis_final_and_turn_audio_frame_is_reported_in_arrival_order()
  // partial 4, final 4, turn audio 4 (16_000 samples, 1 final segment): session_began once, then
  // Hypothesis { 4 }, Final { 4 }, TurnAudio { 4, 1, 16_000, 600, false }, with non-decreasing times
  async fn turn_audio_nobody_can_take_is_still_reported()     // audio naming a segment that is not the turn's latest final
  async fn the_second_turns_ids_are_the_session_unique_ones() // two turns, both sidecar segment 1: reported as 1 and 2
  async fn an_observed_handle_still_offers_the_turns_audio_and_taking_it_reports_nothing()
  // with the observer attached, `take` for segment 4 returns the 16_000 samples as it does on a plain handle, and the
  // observer's count of arrivals is the same before and after the take
  ```
  `turn_audio_record.rs`:
  ```rust
  fn the_file_is_created_owner_only_and_holds_one_line_per_arrival()   // mode 0o600; the three line shapes exactly
  fn a_second_session_appends_under_its_own_start_time()
  fn a_record_that_cannot_be_opened_or_written_never_touches_the_session()
  // the path is a symbolic link; an existing file with mode 0o644; a directory; the file's directory removed after
  // session_began: no call panics or blocks, nothing is written to the link's target, and the 0o644 file is unchanged
  fn lines_hold_only_digits_tabs_and_the_three_kind_words()
  ```
  `tests/config.rs`: `the_turn_audio_record_path_is_optional_absolute_and_in_an_existing_directory`. `tests/speaker_identity.rs`: the `SpeakerIdentitySettings` literal in the `Gateway` fixture gains `turn_audio_record: None`; new `a_voice_session_writes_the_turn_audio_record` (the existing `Gateway` fixture with scenario `turn-audio` and a handle built with `SidecarTurnAudio::observed(Arc::new(TurnAudioRecord::new(path)))`: after the turn the file holds a `hypothesis`, a `final` and a `turn-audio` line for segment 4, in that order, the last ending `1\t16000\t600\t0`).
- [ ] **Step 2: Run.** `cargo test -p conversation-model-adapters --lib --locked`. Expected: compile failure.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Documents.** `configs/gateway.example.toml`: a commented `turn_audio_record =` line with what the file holds and that it is for checklist section 8. `docs/HUMAN-CHECKLIST.md`, section 8: the "cannot be performed yet" paragraph goes and "Not yet performed." stays; the run-up says to set `turn_audio_record`, gives the three line shapes, and step 3 says which fields show each thing the person must observe.
- [ ] **Step 5: Run** `cargo test -p conversation-model-adapters -p conversation-runtime-gateway --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 6: Commit.** `git commit -m "feat(gateway): content-free record of turn-audio arrival"`

---

### Task 13: From a configuration file to a reported speaker: sidecar turn audio

**Files:**
- Modify: `tests/voice/src/bin/conversation-fake-voice-sidecar.rs`, `apps/runtime-gateway/tests/speaker_identity.rs`, `apps/runtime-gateway/tests/support/mod.rs`

**Interfaces:**
- Consumes: Tasks 11 and 12; `run_people_command`, `PeopleCommand`, `GatewayConfig::load`, `attach_speaker_identity`; `synthetic_voice`; `support::fake_sidecar_binary`.
- Produces, in `apps/runtime-gateway/tests/support/mod.rs`:
  ```rust
  /// Schema 3, offline: the language model on a declared external provider host `language-host`, and `[memory]`
  /// on `database`. The shape of `tests/people_enrol.rs`'s private `config`, without a `[speaker_identity]`.
  pub fn schema_v3_offline_config_contents(language_endpoint: &str, database: &Path) -> String;
  /// The schema 3 form of `voice_lane_config_contents`: the same `[voice.*]` sections wired to the fake sidecar,
  /// with `provider_host = "speech-host"` on `[voice.speech]` and the `[[provider_hosts]]` entry that declares it
  /// (external, readiness at `speech_endpoint`), which a schema 3 local speech lane must name.
  #[cfg(unix)]
  pub fn schema_v3_voice_lane_config_contents(model_path: &Path, speech_endpoint: &str) -> String;
  ```
- Produces: two fake sidecar scenarios, each the `turn-audio` scenario with other samples (`round(v * 32767)` as `i16`): `turn-audio-generated` sends `synthetic_voice(300.0, 16_000, 32_000, 5)` and `turn-audio-generated-other` sends `synthetic_voice(3000.0, 16_000, 32_000, 5)`.

- [ ] **Step 1: Write the failing tests** in `apps/runtime-gateway/tests/speaker_identity.rs`, with a second fixture, `ConfiguredGateway`. It writes one schema 3 offline configuration file: `support::schema_v3_offline_config_contents`, then `support::schema_v3_voice_lane_config_contents`, then `[speaker_identity]` naming `toy-speaker.onnx` with values `wait_ms = 2000`, `0.80, 0.60, 0.10, 0.85, 1500, 5000, 3`, `file_min_kept_share = 0.75`. It then calls `GatewayConfig::load` on that file and builds the session from the returned adapters as `main` does: the voice adapters' `io` and `sidecar_turn_audio` and the returned `speaker_identity` are used as loaded. Only the speech synthesizer and the language model are replaced, with `OneFrameSpeech` and `AnsweringLanguage`. The scenario variable is set under `environment_lock()` until the sidecar has started.
  ```rust
  async fn a_person_enrolled_from_a_clip_is_reported_as_the_speaker_of_a_sidecar_turn()
  // run_people_command(config, Enrol { NewPerson "Jack", a WAV of synthetic_voice(300.0, 16_000, 177_600, 2) }, None, …):
  // the report holds "outcome\tstored" and "maturity\tmature"; List prints "2\tperson\tmature\t-\tconversation=0\tfile=2\tJack".
  // Then scenario turn-audio-generated: a voice_speaker event with Jack's person_id and confirmed true, before the
  // turn's terminal event, and no voice_identity_late.
  async fn another_generated_voice_is_not_named()
  // scenario turn-audio-generated-other: the turn's voice_speaker event does not carry Jack's person_id and is not confirmed
  async fn a_person_enrolled_with_another_model_file_is_someone_new_until_enrolled_again()
  // enrol Jack under toy-speaker.onnx; point the same configuration at toy-speaker-b.onnx: load succeeds, the turn is not
  // Jack's; `people enrol --person 2` with the same clip is stored; a new session then reports Jack
  ```
  The first test is also the proof that the voice configuration hands its turn-audio handle to the sidecar: without it the session runs at version 1 and the turn is reported late.
- [ ] **Step 2: Run.** `cargo test -p conversation-runtime-gateway --test speaker_identity --locked`. Expected: the fake sidecar reports a missing scenario.
- [ ] **Step 3: Implement** the two scenarios and the fixture.
- [ ] **Step 4: Run** `cargo test -p conversation-runtime-gateway -p conversation-voice-probe --locked`, fmt and clippy. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "test(gateway): a configured model identifies a sidecar turn's speaker"`

---

### Task 14: From a configuration file to a reported speaker: media-bridge audio

This is the online run plan 4b deferred. Read `scripted_entry_runs_an_online_meeting_turn_through_real_engine_paths` first; its `ScriptedPeers`, `GatewayProcess`, `Producer`, `online_deployment` and `scripted_table` are reused.

**Files:**
- Modify: `apps/runtime-gateway/src/bin/conversation-runtime-scripted-peers.rs`, `apps/runtime-gateway/tests/scripted_provider_entry.rs`, `AGENTS.md`

**Interfaces:**
- Consumes: Task 11 (`ScriptedGatewayConfig::load` loads the configured model); `FileEnrolment`, `ModelVoiceEmbedder`, `SpeakerEmbeddingEngine`, `resample_24k_to_16k`, `synthetic_voice`.
- Produces: the scripted peers binary takes an optional `--utterance-ms <n>` after `--log <path>`. With it, the transcription peer sends its four final-transcript events only once it has been sent at least `n` ms of audio (24 kHz 16-bit mono, counted from the decoded length of each `input_audio_buffer.append`), with `audio_start_ms` 0 and `audio_end_ms` `n`. Without it the peer behaves exactly as today (after the first append, `audio_end_ms` 1): that 1 ms utterance is too short to embed.

- [ ] **Step 1: Write the failing test.**
  ```rust
  #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
  async fn a_configured_model_identifies_a_media_bridge_turn()
  ```
  - Peers started with `--utterance-ms 2000`.
  - The file is `online_deployment` plus `[memory]`, plus `[speaker_identity]` naming `toy-speaker.onnx` with the values of Task 13 and its key in an environment variable the test sets for the gateway process, plus `scripted_table`.
  - Before the gateway starts, the test enrols Jack into that memory database with `FileEnrolment` and a `ModelVoiceEmbedder` on the toy model, from `resample_24k_to_16k` of `synthetic_voice(300.0, 24_000, 266_400, 2)` as 16-bit samples, so the stored voice has passed through the code the gateway uses; the run is `Stored` and Jack is mature.
  - The producer sends 150 frames (3 s) whose PCM is consecutive 480-sample pieces of `synthetic_voice(300.0, 24_000, 72_000, 5)` in place of `frame_pcm()`.
  - After the final transcript the turn is authorised as the existing test does, and the test reads control messages until a `voice_speaker` event: it carries Jack's `person_id` and `confirmed` true, and no `voice_identity_late` came before it.
  - The session is stopped as the existing test stops it. Standard error holds no name and no path.
- [ ] **Step 2: Run.** `cargo test -p conversation-runtime-gateway --features scripted-providers --test scripted_provider_entry --locked a_configured_model`. Expected: the peers refuse `--utterance-ms`.
- [ ] **Step 3: Implement** the peer option and the test. If the gateway reports the turn late, find out which part did not arrive (no capture range on the final, the range not fully buffered, the embedding) and report it to the controller before changing anything outside the two files above.
- [ ] **Step 4: Add the command to the gates** in `AGENTS.md`, after `cargo test --workspace --locked`: `cargo test -p conversation-runtime-gateway --features scripted-providers --test scripted_provider_entry --locked`.
- [ ] **Step 5: Run** that command in full, fmt, and clippy with `--features scripted-providers` for the gateway crate as well. Expected: all pass, the existing scripted tests included.
- [ ] **Step 6: Commit.** `git commit -m "test(gateway): a configured model identifies a media-bridge turn's speaker"`

---

### Task 15: Build the owner's cutter choice

Skipped when Task 8's answer is "the cutter as built". Build only the variants the owner chose, each with its own commit, after Task 14 and before Task 16.

**Variant A: windows never span a removed pause.**
- Files: `crates/runtime/src/speaker_windows.rs`, `crates/runtime/tests/speaker_windows.rs`.
- `speech_windows` keeps its signature. Step 4 of its rule changes: each stretch of speech between two removed pauses is cut into windows on its own. A stretch's last, shorter window is kept when it reaches `min_sample_ms` and otherwise dropped, and `dropped_ms` is the sum over stretches. A bridged pause and a left-out non-finite frame do not end a stretch.
- Tests: `a_long_silence_is_removed` is rewritten as `a_removed_pause_separates_windows` (`s(0.5, 2) + s(0.0, 1) + s(0.5, 2)`: two windows of 32,000); `a_pause_of_fifteen_frames_is_removed` now expects `[32_000, 32_000]` where it expected `[64_000]`, and `a_pause_of_fourteen_frames_is_bridged` keeps `[68_480]`; new `a_stretch_too_short_on_each_side_of_a_pause_is_dropped_and_counted` (`s(0.5, 1) + s(0.0, 1) + s(0.5, 1)`: no window, `dropped_ms` 2000) and `a_bridged_pause_does_not_separate_windows` (`a_short_pause_stays_in_the_speech`'s clip: still one window of 67,200). Every other test in the file passes unchanged.
- Commit: `feat(runtime): cut speech windows within each stretch between pauses`.

**Variant B: a minimum number of windows before one clip can make a person mature.**
- Files: `crates/runtime/src/speaker_enrolment.rs`, `apps/runtime-gateway/src/config.rs`, `people_command.rs`, `config_speaker_identity_tests.rs`, `configs/gateway.example.toml`, `docs/people-command.md`, `docs/speaker-identity-evaluation.md`, and every place that builds a `FileEnrolment` or runs `people enrol` from a configuration: `crates/runtime/tests/speaker_enrolment.rs`, `crates/runtime/tests/speaker_embedder.rs` (Task 3), `tests/speaker/src` and `tests/speaker/tests/probe_cli.rs` (the values file gains the key), `apps/runtime-gateway/tests/people_enrol.rs`, `apps/runtime-gateway/tests/speaker_identity.rs` (Task 13's configuration), `apps/runtime-gateway/tests/scripted_provider_entry.rs` (Task 14). The last is compiled only with `--features scripted-providers`.
- Interfaces: `FileEnrolment` gains `pub min_mature_windows: usize`; `[speaker_identity]` gains optional `file_min_mature_windows` (an integer of at least 1, no default: `speaker identity file_min_mature_windows must be at least 1`), carried as `SpeakerIdentitySettings::file_min_mature_windows: Option<usize>`; `people enrol` refuses without it as it does without the share (`people enrol requires file_min_mature_windows`). In `run`'s step 7, `mark_mature` also needs the run's kept windows to number at least `min_mature_windows`. A mature person enrolled again (Task 10) needs the same number or the run is `ShortOfMaturity`.
- Tests: `a_clip_with_enough_speech_but_too_few_windows_leaves_the_person_provisional`, `a_second_clip_can_then_mature_them` (the stored speech counts as before), `a_mature_person_enrolled_again_from_too_few_windows_is_refused`, and the configuration tests for the key: absent accepted by the gateway, 0 refused, `people enrol` refused without it.
- Commit: `feat(runtime): require a minimum number of windows before one clip matures a person`.

**Variant C: the cutter's constants.**
- Files: `crates/runtime/src/speaker_windows.rs`, `crates/runtime/tests/speaker_windows.rs`, `docs/people-command.md` if it states a constant.
- The constants named in Task 8's answer (`SPEECH_GATE_RELATIVE`, `SPEECH_GATE_FLOOR`, `SPEECH_BRIDGE_FRAMES`) take the approved values. Each test whose clip sits at a boundary (`a_pause_of_fourteen_frames_is_bridged`, `a_pause_of_fifteen_frames_is_removed`, `a_clip_at_the_gate_floor_is_speech_and_just_below_it_is_not`, `the_gate_follows_the_95th_percentile_not_the_loudest_frame`, `quiet_noise_beside_speech_is_not_speech`) is restated at the new boundary, one frame or one level step each side.
- Commit: `feat(runtime): speech gate constants from the cutter measurement`.

- [ ] **Step 1:** Write the chosen variants' failing tests and run them.
- [ ] **Step 2:** Implement, then run `cargo test -p conversation-runtime -p conversation-runtime-gateway -p conversation-speaker-probe --locked`, fmt and clippy; for variant B also `cargo test -p conversation-runtime-gateway --features scripted-providers --test scripted_provider_entry --locked` and `cargo clippy -p conversation-runtime-gateway --all-targets --features scripted-providers --locked -- -D warnings`, since nothing else compiles that test. The probe's own tests that count windows are restated if a variant changes what the generated clips give.
- [ ] **Step 3:** Commit each variant. Update the cutter's description in `docs/speaker-identity-evaluation.md` if it says how windows are cut.

---

### Task 16: The main measurement (controller, owner's Mac)

Not an implementer task. Run for each of the four candidates with the cutter that ships after Task 15, the probe built in release from the branch head. Manifests, values files, outputs and every figure per person stay on the owner's Mac.

**Interfaces:**
- Consumes: the probe's `score`, `anchors`, `windows` and `timing`; Task 6's timing lines.
- Produces: the per-model report Task 17 brings to the owner.

- [ ] **Step 1: Write the manifests.**
  - Items: every labelled turn as one `[[item]]` with its range (the probe keeps the last 10 s). Turns are numbered from 1 in time order within each recording: even numbers are `split = "tune"`, odd are `"held-out"`. `condition` is `room-room`, `call-call`, `room-call` or `call-room` (the kind enrolled, then the kind heard), or `bridge` for a copy of a turn supplied at 24 kHz. `group` is `cross` when the person is enrolled from another recording than the item's and `same` when they have one recording and are enrolled from its tuning turns; `same` results are reported apart as weaker evidence. A person with two recordings gets one manifest per direction.
  - Enrol sets: `main` (one clip per person); `s5`, `s10`, `s20`, `s30`, `s60` (the first 5, 10, 20, 30 and 60 s of each person's clip); and for the four people with a call voice and a room voice: `one-room`, `one-call`, `both-one-clip` (one clip made of both kinds) and `second-clip` (the room clip, then the call clip as a second entry for the same label); `second-same` (a second clip of the same kind from another recording, where a person has one).
  - Anchors: about one short turn of roughly a second per person marked `anchor = true`.
- [ ] **Step 2: Short anchors first.** `anchors`: for each candidate, the lowest same-person and the highest different-person pair score. Propose `anchor_score` from that gap and from Task 7's table.
- [ ] **Step 3: A working values file** per candidate: the proposed `anchor_score`, `min_sample_ms` 1500, and provisional values for the rest, to be replaced below. Nothing here is a default: every value is revisited from the output.
- [ ] **Step 4: The runs**, per candidate:

  | Run | Command | What it gives |
  |---|---|---|
  | Baseline | `score --enrol-set main --leave-one-out --confident-scores <grid> --margins <grid>` | per item: label, best label, best and runner-up score; the grid of counts with unknown voices included |
  | Speech to make a person | `score --enrol-set s5` … `s60` | held-out scores by enrolled length; proposes `maturity_speech_ms` |
  | Two voices for one person | `score` with `one-room`, `one-call`, `both-one-clip`, `second-clip`, `second-same` | what each enrol run kept and refused, and how held-out items of both kinds then score |
  | Embedding time | `timing` | median and 95th percentile for 10 s |
- [ ] **Step 5: Pick each candidate's values** by the design's rule. From the tuning lines of the grid, take the `confident_score` and `margin` with `confident_wrong` 0 and `left_out_confident` 0 and the fewest `possible` plus `unknown`. Score the held-out half once at those values. If a held-out item is named wrongly, raise to the next grid setting at which neither half has a wrong name, and say in the report that the held-out half was used and is no longer an independent check.
- [ ] **Step 6: Write the per-model report** (private): at its values, the share of held-out items named wrongly, named correctly and left unsure; the gap between the lowest same-person and the highest different-person score; the same by turn length and by condition, the crossed conditions marked as resting on four people; `cross` and `same` apart; the three ways of holding two voices; the 10 s embedding time against the 300 ms proposal; the licence terms as published; N, and that no wrong name in N items supports a rate below about 3 in N.
- [ ] **Step 7: Propose** the model (fewest unsure held-out items at its own values; a tie goes to the faster), `possible_score`, `anchor_score`, `min_sample_ms`, `maturity_speech_ms`, `file_min_kept_share`, `refinement_cap` (from the samples a second clip needs, noting that those samples use the room live refinement would have had), `wait_ms` (the measured embedding time plus an allowance for the name-claim call), and `file_min_mature_windows` if Task 15's variant B was built.

---

### Task 17: Owner stop: the model, the values, and anything the rules did not hold for

Task 18 does not start until the owner answers.

- [ ] **Step 1: Bring to the owner**, in the conversation and in no repository file: Task 16's report for each candidate, side by side; the proposal of Step 7; each candidate's licence terms as published; ERes2Net's latency against the 300 ms proposal, for the owner to set the pass line; and, stated first if either is true, that the best model names fewer than half of the held-out turns of 3 s or more, or that none of the three ways holds both a call voice and a room voice for a person.
- [ ] **Step 2: Record the answer** in the controller's notes.

  | Answer | Effect |
  |---|---|
  | The owner confirms a model and sets the values | Task 18 runs with them. Nothing in the repository changes: the engine already carries both kinds. |
  | The owner drops a model for its terms | The next candidate by the same rule is proposed; no rerun is needed. |
  | The owner sets other values than proposed | Task 18's confirmation runs at the owner's values. |
  | A rule does not hold | The plan stops. No rule and no matcher change is made here; the figures go into a new design. Tasks 1 to 15 stand and Task 18's gates still run. |

---

### Task 18: Confirm at the chosen values, write the record, run the gates

**Files:**
- Modify: `docs/speaker-identity-evaluation.md`

- [ ] **Step 1 (controller, owner's Mac): Confirm.** With the chosen model and the owner's values, run `score --enrol-set main --leave-one-out`. Required: `confident_wrong` 0 and `left_out_confident` 0 in both splits. Any other result returns to Task 17.
- [ ] **Step 2 (controller, owner's Mac): The two-voice clips again.** Run Task 7's two-voice and one-voice clips as `[[enrol]]` entries through `score` at the chosen model and values, and show the owner which were stored and which refused, by clip length, before anyone is enrolled in the owner's deployment.
- [ ] **Step 3: Add the totals** to `docs/speaker-identity-evaluation.md` as evidence from one deployment: the number of people, recordings and items in each half; per candidate, the held-out shares named wrongly, correctly and left unsure at that candidate's own values, and its 10 s embedding time; how many people the crossed conditions rest on; and the bound a clean result supports. The note has no row per person, no value, no statement of which model was chosen, no path and no name. Check that it still says, in one sentence, that SpeechBrain ECAPA was not measured and why. Commit: `git commit -m "docs: method and totals of the speaker identity measurement"`.
- [ ] **Step 4: Run every gate** in `AGENTS.md` on the branch head, serially, the scripted-provider command of Task 14 included.
- [ ] **Step 5: Check the branch.** `git log main..HEAD` has no `Co-Authored-By` line. `git diff main..HEAD` adds no absolute home-directory path, no `.onnx` file beyond the three toy files, and no new file over 100 KiB. No file under `packages/`, `crates/protocol/` or `platform/` changed. `grep -rn "build does not include\|has no voice embedding model" apps crates tests configs docs --exclude-dir=superpowers` finds nothing.
- [ ] **Step 6: Check the design's acceptance** line by line against the tests named in Tasks 6, 9, 10, 11, 13 and 14, and report any line with no passing test.

---

## After the plan: the owner's deployment

Not repository work; nothing from it is committed. In order:

1. Create a signature key on the owner's Mac and put it in the environment the gateway runs in.
2. Move the private configuration to schema version 3 and add `[speaker_identity]` with the owner's values, the chosen model's kind, path and SHA-256, and `turn_audio_record` for the checklist run.
3. Run the gateway's configuration validation once and see it start.
4. Enrol the owner with `people enrol --owner` from his own clip, then the other ten with `--name`. Add a second clip of the other kind with `--person` only where Task 16's figures show it is kept and helps.
5. `people list`, and compare it with the eleven people.
6. Perform checklist sections 8 and 10 and the first design's native check, each by a person, and record each as performed only then. Section 9 needs neither the gateway nor the model.
7. After the first live sessions, revisit `wait_ms`.

## Open points for the controller

- **Not verified by building.** I read `tract` 0.23.11's source for the entry points (`model_for_read`, `with_input_fact`, `into_optimized`, `into_runnable`) but did not compile against it. The load check's scratch program is the working reference for the symbolic time dimension; hand it to Task 2's implementer.
- **The toy model's separation is computed by hand.** I estimate cosine about 0.99 between two runs of one generated voice and about 0.1 between the 300 Hz and 3000 Hz voices; the tests ask for 0.90 and 0.50. If Task 2 misses them, the signal's constants change, not the bounds, and Tasks 3, 4, 5, 13 and 14 inherit the result.
- **`MIN_EMBEDDING_SAMPLES` is 8,000 by my choice.** The load check ran about 1 s and 10 s only. Task 6 tests all four candidates at the floor and raises it if one fails. A turn under the floor has no voice and is someone new; the design says every turn is embedded "however short", which no model can honour below one frame.
- **`NoSignal` is my addition.** A constant input gives features of exactly zero and a real model then returns the same vector for every speaker; the engine refuses it. The design does not ask for this.
- **The fixture scripts need Python** with torchaudio (Task 1), onnx (Task 2) and onnxruntime (Task 6). An implementer without them must stop and ask; nothing else in the gates needs Python.
- **Where the record is written.** The design says "where the gateway reads the sidecar's frames"; that reader is in `crates/model-adapters` (`run_stdout_reader`), not in `session.rs`. I resolved it with an observer trait in `model-adapters` and the file writer in the gateway. I also added the session's start time as each line's first field, so sessions and gateway restarts can be told apart in one appended file, and a startup check that the record's directory exists.
- **Task 14 is riskier than it looks.** The scripted transcription peer declares a 1 ms utterance today, so the peer must change; I did not trace whether the online path gives the final a capture range that `MediaTurnAudio::turn_audio` can cut, nor when an externally gated turn is identified. Step 3 tells the implementer to report rather than widen the change.
- **Task 13 replaces two adapters after `GatewayConfig::load`:** speech and language, which would otherwise need network peers. The embedder, the sidecar and the turn-audio handle are the loaded ones, which is what the design's sentence is about.
- **Key rule fallout.** Four existing gateway tests and two memory tests assumed a store with no signature keeps its first key; they are rewritten in Task 9, before Task 11 rewrites the refusal tests, so two tasks touch `a_different_speaker_identity_key_is_refused_for_a_store_already_bound` and `a_test_voice_embedder_lets_the_section_load`.
- **Design and code, resolved without a design change.** `expected_signatures` and `people list`'s counts still cover every model; only the limit is per model. A person enrolled again and resembling someone is marked for review whether they were mature or provisional. `MatureWithoutCurrentModel` is removed and `ShortOfMaturity` added, so one printed reason changes.
- **Task 15's variant B needs a number that the design does not place.** I made it an optional private key, `file_min_mature_windows`, required by `people enrol` once it exists, in the manner of `file_min_kept_share`.
- **"Totals" in the note.** I read it as aggregate shares per candidate with no value and no statement of the choice. The best candidate can be inferred from them; narrow this if that is too much.
- **`GatewayConfig::validate` now reads and loads the model file**, as the design says. I found no caller outside tests; any tool that validates often will take the load time (53 to 558 ms) each time.
- **The main checkout has an uncommitted change** to `platform/macos/voice-sidecar/Sources/VoiceSidecarMacOS/SenseVoiceRecognition.swift` that is not part of this work. The worktree is cut from `main`'s commit and must not carry it.
- **Eighteen tasks**, at the top of the range asked for: two owner stops, three controller measurement tasks, one conditional task.
