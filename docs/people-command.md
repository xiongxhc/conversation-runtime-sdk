# The people command

The gateway binary has an owner-run mode for the people the runtime knows. It
never starts a session and reads nothing from standard input.

```text
conversation-runtime-gateway people list --config <path>
conversation-runtime-gateway people delete --config <path> --person <id>
conversation-runtime-gateway people enrol --config <path> (--name <name> | --person <id> | --owner) --audio <path> [--check]
```

The arguments must appear in exactly this order. `<path>` is the gateway's
configuration file and must be absolute, as for the gateway itself. `<id>` is a
decimal person identifier. The mode runs in the gateway's environment, with the
gateway's configuration file, and uses the memory database that file names. The
configuration needs a `[memory]` section. It can run while a gateway holds the
same database.

A `--name` value that starts with `--` is refused as invalid arguments. A name
is trimmed of surrounding whitespace, and a name with a control character
inside it, such as a tab or a newline, is refused as `invalid-name`.

## Output

Each line on standard output is tab-separated.

`list` prints one line per person, in identifier order:

```text
<id>  <owner|person>  <provisional|mature>  <review|->  conversation=<n>  file=<n>  <names>
```

The fourth field is `review` for a person marked for the owner's review, such
as a person enrolled from a clip that resembles someone already known, and `-`
otherwise. `conversation` and `file` count the voice samples the person holds
from each source. `<names>` joins the person's names with `, `, or is `-` when
there are none.

`delete` prints one line:

```text
deleted  <id>  <names>
```

`enrol` prints a report, one line per field in this order. A line is left out
when it has no value.

```text
outcome           <stored|would-store|refused>
reason            <reason>
other-person      <id>  <names>
resembles         <id>  <names>
person            <id>  <names>
windows           <n>
kept              <n>
not-matching      <n>
over-limit        <n>
dropped-ms        <n>
stored-speech-ms  <n>
maturity          <provisional|mature>
```

- `reason` appears only when the run was refused.
- `other-person` is the known person a refusal names: the person the clip
  matches, or the person closest to it when it does not match the target.
- `resembles` is a known person the clip also sounds like, short of a confident
  match.
- `person` is the target. It is left out for a new person who was not created
  and for `unknown-person`.
- `windows` counts the windows of speech cut from the clip. A pause of 300 ms or
  more is removed and separates stretches of speech; a shorter pause stays in
  the speech. Each stretch is cut into windows of 5 seconds on its own, so no
  window holds speech from both sides of a removed pause, and a stretch's last
  window can be shorter. `kept` counts those stored, or that
  would be stored. `not-matching` counts those judged and not passed.
  `over-limit` counts passing windows beyond the room the person has left.
- In a refused report `kept` and `stored-speech-ms` are 0, so the counts need
  not add up to `windows`. A run refused for too few passing windows counts the
  windows that did pass nowhere. In any other refusal, passing windows beyond
  the room are still counted as `over-limit`, and the ones that had room are
  counted nowhere.
- `dropped-ms` is the speech left out because it was too short to make a
  window: the end of each stretch shorter than `min_sample_ms` in
  `[speaker_identity]`, summed, including a whole stretch that short. Removed
  pauses are not counted.
  `stored-speech-ms` is the speech in the kept windows.
- `maturity` is what the person is, or would be, after the run. A run makes a
  person mature when the speech already stored for them and the speech it keeps
  reach `maturity_speech_ms` together, and the run itself keeps at least
  `file_min_mature_windows` windows. A clip cut into fewer windows leaves the
  person provisional however much speech it holds; a later clip with enough
  windows can then make them mature, the speech stored before counting as
  usual. Only windows the run stores count, so windows left out because the
  person's samples for this model are at the limit do not count toward the
  minimum. The owner is never marked mature, but the owner's first voice from
  the current model is stored only from a run that would make a person mature
  on its own: its kept speech reaches `maturity_speech_ms` and it keeps at least
  `file_min_mature_windows` windows.

The reasons:

- `no-speech`: the clip holds no window of speech.
- `invalid-name`: the name has no letter or digit in it, holds a control
  character, or is too long to store.
- `name-taken`: a known person already has that name.
- `unknown-person`: no person has that identifier.
- `short-of-maturity`: the person is mature or is the owner, holds no sample
  from the current embedding model, and the speech the run would keep is under
  `maturity_speech_ms` or the windows it would keep are fewer than
  `file_min_mature_windows`.
- `matches-another-person`: the clip is confidently another known person, or,
  for the owner, resembles one.
- `not-one-voice`: too few of the clip's windows match its most typical window.
- `does-not-match-target`: too few windows match the voice the target already
  has.
- `no-room`: the person has no room left for another sample of the current
  embedding model.
- `people-limit`: the store holds as many people as it can.
- `store-changed`: the target changed in the store during the run; run the
  command again.

## Exit status and errors

The exit status is 0 on success and 1 otherwise. A failure prints one fixed
sentence on standard error, after `people command failed: `:

- `the owner cannot be deleted`
- `no person has that identifier`
- `the memory store refused the operation`
- `the report could not be written`, when standard output refuses the report. A
  `delete` or a stored `enrol` that prints this has still made its change.
- `people enrol requires a speaker_identity section`
- `people enrol requires file_min_kept_share`
- `people enrol requires file_min_mature_windows`
- `the audio is longer than 10 minutes`
- `the audio file could not be read`
- `the audio must be 16 kHz mono 16-bit PCM WAV`
- `the enrolment could not be completed`, when the run failed and stored nothing
- `the enrolment was refused`, after a refused run's report
- the configuration error's own text, when the configuration is refused

Arguments that do not match a form print `people arguments are invalid`.
Standard error never carries a name, a path or a configured value.

## Deleting

`delete` removes the person's voice and every memory about them, and wipes them
and the name from the database file. It cannot be undone. The owner cannot be
deleted.

A conversation in progress may keep recognising the deleted person until it
ends, because a session loads people when it starts and after its own changes.
Run `delete` between conversations.

## Enrolling a voice from a recording

`enrol` stores one person's voice from one audio file, under the rules the live
conversation applies. `--name` creates a new person with that name. `--person`
adds to a person who already exists, and `--person 1` is the owner, who follows
the owner's rules either way. `--owner` names the owner.

A clip for a new person, or for a person with no sample from the current
embedding model, that resembles someone already known, short of a confident
match, is stored, and the person is marked for review. For the
owner, before the owner has a voice, such a clip is refused as
`matches-another-person` and stores nothing: the owner cannot be marked for
review, and an owner enrolment cannot yet be undone. Once the owner has a voice,
a clip that does not match it is refused as `does-not-match-target`.

The configuration needs a `[speaker_identity]` section with
`file_min_kept_share`: the share of the clip's windows that must be kept for the
run to store anything, above 0 and at most 1, with no default; and
`file_min_mature_windows`: the number of windows the run must keep before it can
make a person mature, at least 1 and at most 64 less `refinement_cap`, with no
default. The section and the keys are checked before the audio is opened, and so
is a name that cannot be stored.

The audio must be a 16 kHz mono 16-bit PCM WAV file. Anything else is refused;
nothing is resampled. A file larger than 20 MiB, or longer than 10 minutes, is
refused with `the audio is longer than 10 minutes`.

A run is all or nothing: it stores the person and every kept sample together,
or stores nothing. `--check` prints the report the run would give and stores
nothing.

Run `enrol` between conversations. A conversation in progress may not recognise
the person until it next loads the people store.

`enrol` loads the configured model and checks its digest before the audio is
opened. It stops with a configuration error when the model file cannot be read
(`speaker identity model file could not be read`), when the file does not match
`model_sha256` (`speaker identity model file does not match model_sha256`), when
the model does not load (`speaker identity model could not be loaded`), or when
it gives no voice signature for its test input (`speaker identity model did not
give a voice signature for the test input`). `list` and `delete` never open the
model file. A store this command has opened is upgraded, and a build older than
this one refuses it.

## After a change of model

Every voice sample is bound to the embedding model file it came from. After a
deployment replaces its model file, nobody has a voice under the new one, and
everyone is someone new until enrolled again with `--person` or `--owner`, one
run each. Each person's id, names, memories and maturity are kept.

- A person with no sample from the current model is enrolled under the rules
  for a person with no voice: the clip must be one voice and must not
  confidently match anyone else.
- A mature person stays mature. Their run, and the owner's, is refused as
  `short-of-maturity` unless the speech it keeps reaches `maturity_speech_ms` on
  its own and it keeps at least `file_min_mature_windows` windows.
- The new voice is not compared with the person's voice under the old model, so
  a clip of the wrong person is undone only by deleting the person.
- The counts `list` prints include samples of every model. The limit of 64
  samples a person can hold applies to the samples of one model.
- Samples of the earlier model stay in the store, unused. Today only deleting
  the person removes them.

## The signature key

Voice signatures are stored encrypted under the key the `key_env` variable of
`[speaker_identity]` holds. A store that holds no signature takes whatever key
it is next given; once it holds one, every other key is refused with
`speaker identity key does not match the key this memory store's voice
signatures were stored with`, at gateway startup and for every `people`
command while the configuration has a `[speaker_identity]` section.

- A mistyped key that stored the first signature, for example from a name
  claimed in a conversation, binds the store to the mistyped key. With the
  intended key the gateway stops at startup, and `list`, `delete` and `enrol`
  stop with the sentence above, so a person cannot be deleted under the
  intended key. To recover, set the mistyped key again in the `key_env`
  variable and keep using it; or, with the mistyped key or with the
  `[speaker_identity]` section removed, `delete` every person whose `list` line
  counts a sample, after which the store takes the next key it is given. The
  owner cannot be deleted, so once the owner holds a sample only the first way
  is open.
- Two processes started on a store that holds no signature, each with a
  different key, each take the store for their own key; the first to store a
  signature fixes it. A gateway whose key lost that race keeps running, but
  turns in a voice session already open may proceed with the speaker unsure,
  and every new voice session fails to start with `speaker identity could not
  start for this voice session` until the gateway is restarted. Restarted with
  the losing key it stops at startup with the sentence above; give it the key
  the signatures were stored with.
