# Speaker identity evaluation

The speaker probe (`tests/speaker`, binary `conversation-speaker-probe`) measures a
voice embedding model on labelled recordings, so that a deployment can choose a model
and every `[speaker_identity]` value from evidence. It drives the code that ships and
reimplements none of it: the runtime's speech cutter (`speech_windows`), its window
embedding and enrolment rule (`embed_speech_windows`, `decide_file_enrolment`), the
file enrolment `people enrol` runs (`FileEnrolment`), the matcher (`VoiceDirectory`), the
classifier (`classify`), the shared 24 kHz resampler (`resample_24k_to_16k`) and the
engine behind `ModelVoiceEmbedder`.

The probe prints numbers and fixed words only: no name, path, signature or sample, on
standard output or standard error, in success, failure or panic. People are integer
labels. No threshold has a default; every value comes from the arguments or a values
file the deployer writes. Recordings, manifests, values files and outputs stay outside
the repository.

## The probe's store

`score` enrols into a SQLite people store in a new temporary directory (under `TMPDIR`)
with a signature key of 32 random bytes. Each leave-one-out pass uses another fresh
store in the same directory. The directory is removed when the probe ends, on success,
on a failure and on a panic. The probe takes no store path and never opens a
deployment's store.

## Command line

```
conversation-speaker-probe timing  --model-kind <kind> --model-path <abs> --model-sha256 <hex> [--runs <n>]
conversation-speaker-probe windows --model-kind <kind> --model-path <abs> --model-sha256 <hex> --manifest <abs> --min-sample-ms <n> --anchor-scores <v,...>
conversation-speaker-probe score   --model-kind <kind> --model-path <abs> --model-sha256 <hex> --manifest <abs> --values <abs> [--enrol-set <tag>] [--leave-one-out] [--confident-scores <v,...> --margins <v,...>]
conversation-speaker-probe anchors --model-kind <kind> --model-path <abs> --model-sha256 <hex> --manifest <abs>
```

- The subcommand comes first; flags follow in any order, each at most once. Every flag
  takes a value except `--leave-one-out`.
- `--model-kind` is `wespeaker-fbank-v1` or `3dspeaker-fbank-v1`; `--model-sha256` is the
  file's SHA-256 as 64 hexadecimal digits. Paths are absolute.
- `--runs` is at least 1 and defaults to 20.
- `--anchor-scores`, `--confident-scores` and `--margins` are comma-separated numbers within
  -1 through 1. The two grid lists come together or not at all, at most 101 values each.
- `--enrol-set` is a tag and defaults to `main`.

A failure prints `speaker probe failed: <sentence>` on standard error, nothing on standard
output, and exits 1. The sentences: `the arguments are invalid`, `the manifest is not
valid`, `the values file is not valid`, `an audio file could not be read`, `an audio file
is not mono 16-bit PCM WAV at its declared rate`, `a range lies outside its audio file`,
`this audio must be 16 kHz`, `the model file could not be read`, `the model file does not
match its digest`, `the model could not be loaded`, `the model did not give a voice
signature for the test input`, `the measurement could not be completed`.

## The manifest

TOML. Unknown keys are refused everywhere. Tags are 1 to 32 characters of `a-z`, `0-9`
and `-`. Tags and labels must not be names or anything else that identifies a person: the
probe prints them in its output. Ranges are `[start, end)` in samples at the file's own rate, with `start < end`.

```toml
[[audio]]
id = 1                      # integer, unique
path = "/absolute/file.wav" # mono 16-bit PCM WAV
rate_hz = 16000             # 16000 or 24000

[[clip]]                    # read by `windows`
audio = 1
start = 0
end = 480000
tag = "two-3s-30"

[[enrol]]                   # read by `score`: one `people enrol` run each, in file order
label = 3                   # integer person label
audio = 1                   # must be a 16 kHz file
start = 0
end = 2400000
set = "main"                # optional, default "main"; --enrol-set picks one set

[[item]]                    # read by `score` and `anchors`
label = 3
audio = 2                   # 16 or 24 kHz
start = 16000
end = 80000
split = "tune"              # "tune" or "held-out"
condition = "room-room"     # tag
group = "cross"             # optional tag, default "main"
anchor = false              # optional, default false; read by `anchors`
```

An item's samples are its range, taken to 16 kHz by the runtime's resampler when its
file is 24 kHz, then cut to their last 160,000 (10 s).

## The values file

TOML with exactly these keys, every one required, no other key allowed:

```toml
confident_score = 0.0
possible_score = 0.0
margin = 0.0
anchor_score = 0.0
min_sample_ms = 0
maturity_speech_ms = 0
refinement_cap = 0
file_min_kept_share = 0.0
file_min_mature_windows = 0
```

The numbers above only show each key's type (scores are written with a decimal point);
they are not values to use. The file is checked by the runtime's `IdentityPolicy::validate`
and the file enrolment's rules that the kept share is above 0 and at most 1 and that the
windows one clip needs before it can make a person mature number at least 1, and, as the
gateway's configuration checks, at most 64 less `refinement_cap`, the most samples one file
run can store.

## Output

`timing`:

```
load load_us=<n> dimension=<n>
timing samples=160000 runs=<n> median_us=<n> p95_us=<n>
```

`load_us` covers loading the model; each run embeds 10 s of a generated signal and is
timed alone; percentiles are nearest-rank.

`windows`, per clip in manifest order, then one `clip-kept` line per anchor score:

```
clip index=<n> tag=<tag> clip_ms=<n> windows=<n> speech_ms=<n> dropped_ms=<n>
clip-kept index=<n> anchor_score=<v> kept=<n> not_matching=<n>
```

`windows` is what the cutter made of the clip at `--min-sample-ms`; `speech_ms` is the
windows' speech and `dropped_ms` the speech at the end of each stretch between removed
pauses too short for a window, summed; `kept` and `not_matching` are what the enrolment
rule keeps for a new person at that anchor score.

`score`, in this order:

```
enrol index=<n> label=<l> set=<s> outcome=<stored|refused> reason=<code|-> windows=<n> kept=<n> not_matching=<n> over_limit=<n> dropped_ms=<n> stored_speech_ms=<n> maturity=<provisional|mature|->
item index=<n> label=<l> known=<0|1> split=<s> condition=<c> group=<g> ms=<n> best=<label|-> best_score=<v|-> runner_up=<v|-> evidence=<confident|possible|unknown|none> embed_us=<n>
summary split=<s> group=<g> condition=<c> length=<short|medium|long|all> items=<n> confident_correct=<n> confident_wrong=<n> possible=<n> unknown=<n> left_out_items=<n> left_out_confident=<n> left_out_possible=<n> left_out_unknown=<n>
grid confident_score=<v> margin=<v> split=<s> items=<n> ... left_out_unknown=<n> valid=<0|1>
```

- `enrol`: one line per entry of the chosen set, `index` being its position among all
  `[[enrol]]` entries. The first stored run of a label creates a person; later entries of
  that label enrol to that person. The fields are the run's report as `people enrol`
  prints it; `reason` is the refusal code `people enrol` prints (`no-speech`,
  `invalid-name`, `name-taken`, `unknown-person`, `short-of-maturity`,
  `matches-another-person`, `not-one-voice`, `does-not-match-target`, `no-room`,
  `people-limit`, `store-changed`).
- `item`: one line per item in manifest order, scored against everyone in the store.
  `known` is 1 when the item's label has a person in that store. `ms` is the scored
  length. `best` is the best-scoring person's label, `best_score` and `runner_up` the two
  highest scores (`-` when there is no such person; the classifier then measures the lead
  against 0). `evidence` is the runtime's classification under the values file; `none`
  means the engine refused the item. `embed_us` is the engine's time for the item.
- With `--leave-one-out`, after the items: for each label that has a person in the full
  store, a fresh store with every entry of the set except that label's, and that label's
  items scored again with `known=0`. These passes print no `enrol` lines. Embeddings are
  cached by the SHA-256 of their samples, so nothing is embedded twice; a re-scored item
  shows the time of its first embedding.
- Counts. A line with `known=1` counts in `items` and in `confident_correct` (confident
  for its own person), `confident_wrong` (confident for anyone else), `possible` or
  `unknown`. A line with `known=0` counts in `left_out_items` and in `left_out_confident`,
  `left_out_possible` or `left_out_unknown`. A refused item counts only in `items` or
  `left_out_items`. Length is `short` under 1,500 ms, `medium` up to 3,000 ms and `long`
  above.
- `summary`: one line for every split, group, condition and length that has lines, and
  one with `length=all` for every split, group and condition.
- `grid`: only with both grid lists; for every confident score, margin and split that has
  lines, the same counts over all of that split's lines, each from the runtime's
  classifier with the values file's `confident_score` and `margin` replaced by the pair.
  `valid` is 1 when the runtime's `IdentityPolicy::validate` accepts the values file with
  that pair substituted, and 0 when the gateway would refuse it (for example a confident
  score below `possible_score` or above `anchor_score`). A line with `valid=0` is shown for
  comparison only and must never be chosen.

`anchors`:

```
pair anchor=<index> item=<index> same=<0|1> score=<v|->
```

For each item with `anchor = true`, one line per other item in manifest order: `same` is
1 when the labels match, `score` the cosine of the two embeddings (`-` when the engine
refused either).

## Method

The design's Stage 2, in the order it is run on the owner's machine.

1. **The cutter** (`windows`). Two-voice clips (two labelled people alternating in
   stretches of about 3 s and 6 s, 15 to 150 s long), one-voice clips of the same lengths,
   and every person's existing enrolment clip, for each candidate at a range of anchor
   scores. Tabulate the share of windows kept, two-voice beside one-voice, and for the
   enrolment clips `speech_ms + dropped_ms` beside the labelled speech.
2. **Manifests.** Every labelled turn is an item, alternately `tune` and `held-out` in time
   order within each recording; `condition` records the kind enrolled and the kind heard,
   or a 24 kHz copy; `group` separates items whose person is enrolled from another
   recording from those enrolled from the same one. Enrol sets hold one clip per person,
   the first 5 to 60 s of it, and the ways of holding a call voice and a room voice for one
   person.
3. **Short anchors** (`anchors`). The lowest same-person and highest different-person pair
   score over short anchor turns propose `anchor_score`, with the cutter's table.
4. **A working values file** per candidate from that proposal, every other value
   provisional and revisited from the output.
5. **The runs** (`score`): the baseline with leave-one-out and the grid, so unknown voices
   are counted; the enrol sets by length, for `maturity_speech_ms`; the two-voice sets, for
   what each run kept or refused and how items of both kinds then score; and `timing`.
6. **Values.** From the tuning lines of the grid with `valid=1`, the `confident_score` and
   `margin` with `confident_wrong` 0 and `left_out_confident` 0 and the fewest `possible` plus `unknown`.
   The held-out half is scored once at those values; if it names an item wrongly, the next
   setting at which neither half does is taken, and the report says the held-out half is no
   longer an independent check.
7. **The report and the proposal** per candidate, kept private, go to the owner, who
   chooses the model and the values.

## What the rules constrain

The runtime refuses values whose `confident_score` is above `anchor_score`
(`IdentityPolicy::validate`, `crates/runtime/src/speaker_matching.rs`). `anchor_score` is
also the threshold of the one-voice check on an enrolment clip, where each window is
compared with the clip's most typical window, so the two cannot be chosen independently:
an anchor score low enough to keep one person's windows is usable only if the wanted
confident score is no higher. The `windows` subcommand prints kept shares for every anchor
score it is given, including scores no valid values file could hold together with a wanted
confident score, so a reader must check each pair against that rule.

As built, a second clip for a mature person or the owner keeps only windows already a
confident match for them, a clip for a person with no voice is judged as one voice against
its most typical window at `anchor_score`, and the matcher holds one voice per person. A
person whose voice differs strongly between two kinds of recording, such as a call and a
room, may therefore not be held by any way of enrolling, and the measurement must test that.

The model kind and the model file are not checked against each other. A file named under
the wrong kind loads and gives silently worse figures, in the probe and in the gateway
alike; the deployer must name the kind the file was published for.

## Not measured

- Live refinement: confirmed turns in conversation add samples that move a person's voice,
  up to `refinement_cap`. The probe scores against the store as file enrolment left it.
- In conversation a confident match to a provisional person is asked, not named. The probe
  counts it in `confident_correct`, so that count overstates naming for people left
  provisional.
- The owner's rules: the probe never enrols with the owner target.
- A turn under half a second carries no voice, so no voice rule applies to it; in
  particular the guard that ignores a "yes" from a confidently different voice cannot act
  on it.

## Established before the measurement

The load check passed on 2026-12-11 on the owner's Mac (Apple Silicon, release build).
`tract-onnx` 0.23.11 loads and runs all four candidate files (WeSpeaker CAM++, WeSpeaker
ResNet34-LM, 3D-Speaker CAM++ zh_en advanced, 3D-Speaker ERes2Net base 200k) with no
operator rejected, and one loaded model handles any number of frames. For 10 s of audio
on one thread, median and 95th percentile: WeSpeaker CAM++ 93.8 / 96.1 ms, WeSpeaker
ResNet34-LM 196.8 / 201.9 ms, 3D-Speaker CAM++ 92.5 / 93.4 ms, 3D-Speaker ERes2Net
362.9 / 369.0 ms. All four remain candidates.

SpeechBrain ECAPA was not measured: it has no published ONNX file, its audio preparation
is not the Kaldi one the engine carries, and two upstream issues on exporting it were open
on 2026-12-11, so a faithful export is not little work.

## One deployment's measurement

One deployment ran the method above on its own recordings: 13 labelled voices, 12 of them
enrolled and one never enrolled, kept as an unknown voice; 10 recordings; 1,792 labelled
turns, split by turn order into a tuning half of 893 and a held-out half of 899. No turn
was hand-labelled. One recording's turns are named by the meeting tool, with estimated
ends; seven recordings' turns are model clusters whose identity the owner confirmed; two
recordings are single-person channels. Each candidate was scored at its own values, chosen
from the tuning half for no wrong name first and fewest unsure turns second. The counts
below are of distinct 16 kHz held-out turns. Candidates are listed in alphabetical
order.

| Candidate | Turns | Named correctly | Named wrongly | Left unsure | Turns of 3 s or more | Named correctly | Named wrongly | Left unsure |
|---|---|---|---|---|---|---|---|---|
| `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced` | 897 | 214 (24%) | 2 (0.2%) | 681 (76%) | 614 | 172 (28%) | 1 | 441 (72%) |
| `3dspeaker_speech_eres2net_base_200k_sv_zh-cn_16k-common` | - | - | - | - | - | - | - | - |
| `wespeaker_en_voxceleb_CAM++` | 591 | 38 (6%) | 0 | 553 (94%) | 419 | 36 (9%) | 0 | 383 (91%) |
| `wespeaker_en_voxceleb_resnet34_LM` | 784 | 66 (8%) | 0 | 718 (92%) | 551 | 66 (12%) | 0 | 485 (88%) |

For `3dspeaker_speech_eres2net_base_200k_sv_zh-cn_16k-common`, no values the runtime's
rules allow gave a tuning half without a wrong name. The number of turns differs between
candidates because a person whose enrolment clip a candidate's values refuse has no
enrolled voice in that candidate's run.

Embedding 10 s, median and 95th percentile of 20 runs on one Apple Silicon laptop on mains
power: `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced` 104.6 / 105.8 ms,
`3dspeaker_speech_eres2net_base_200k_sv_zh-cn_16k-common` 433.3 / 440.0 ms,
`wespeaker_en_voxceleb_CAM++` 105.6 / 111.9 ms, `wespeaker_en_voxceleb_resnet34_LM` 204.0 /
209.9 ms. On the media-bridge path the resampler from 24 kHz adds to this; it is not
included.

- **Where the enrolment came from.** These figures were computed for one candidate only,
  `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced`: people enrolled from their own
  recording's tuning turns were named in 81 to 88% of their held-out turns. Turns from a
  recording other than the enrolment's were named in 7% (39 of 547) in one direction and
  31% (115 of 371) in the other. The naming rate did not rise with the amount of
  enrolment speech between 5 s and about 100 s (24 to 25%).
- **A call voice against a room voice.** These crossed conditions rest on four people,
  three of them with call clips under 40 s. For the one person with enough call-side turns
  to judge (72), none of the four ways tried held both voices: enrolling from the room,
  from the call, from one clip of both, or a second clip of the other kind.
- **Length.** With about 1 s of audio, same-person and different-person scores overlapped
  completely for every candidate. With 3 to 10 s, the 5th percentile of same-person scores
  was above the 99th percentile of different-person scores for every candidate.
- **The enrolment cutter.** On 207 generated-pause and whole-turn clips (67 two-voice, 140
  one-voice), the cutter as first built accepted 52 to 63 of the 67 two-voice clips as one
  voice at a kept share of 0.75, depending on the candidate. Cutting within each stretch
  between pauses and requiring at least three windows, two of the four candidates refused
  all 56 two-voice clips of three or more windows and none of 137 one-voice clips, at
  settings chosen on the same clips. The share and the window count are the conditions of
  this measurement, not values for a deployment.
- **24 kHz copies.** Copies at 24 kHz of 16 kHz turns, the media-bridge condition, gave a
  different verdict from their originals on 3 to 6 of 1,069 turns for two candidates and
  on 4 of 547 for a third.

The limits. One candidate's result was not clean: 2 wrong names in 897 held-out turns. For
that candidate the held-out half was then searched for values that cleared both halves,
and none the runtime's rules allow did, so for it that half is not an independent check.
The other two candidates with values named no held-out turn of an enrolled person wrongly,
and named far fewer turns. A result with no wrong name in N turns supports a rate of wrong
names below about 3 in N and nothing stronger; with N of 591 and 784 that is about 0.5% and
0.4%. Of 1,279 lines in which the voice was not in the store (a person left out of that
pass, or the voice never enrolled), the three candidates with values named 2, 1 and 0, in
the table's order.
