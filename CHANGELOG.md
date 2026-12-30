# Changelog

## What a version promises

Until 1.0.0, a minor version may change any interface below, and this file says so. A patch version
only fixes defects.

| Interface | Kept across versions |
|---|---|
| Client protocol 1 to 4 | Frozen. A released version's messages never change; see [finalized recording recovery](docs/finalized-recording-recovery.md) |
| Recording format | A newer runtime reads every older recording |
| Memory database | Upgraded in place, forwards only. Keep a copy before upgrading |
| Gateway and call server configuration | Unknown or removed keys stop startup and are named; nothing is silently reinterpreted |
| Call protocol 1 | May change before 1.0.0; the page and the server must come from the same version |
| `conversation-runtime` on npm | The exports of `.`, `./browser` and `./call` |
| Rust crates | None. Use them from this workspace or by git revision |

1.0.0 waits for the open steps in [the human checklist](docs/HUMAN-CHECKLIST.md).

## Unreleased

### Added

- The desktop app is laid out as a companion and no longer as an instrument panel. It finds the local
  models, connects by itself, keeps past chats by day in a sidebar, and starts voice with one press.
  **Appearance** offers three looks: Natural, Moonstone and Dusk rose.
  See [the desktop guide](apps/desktop/README.md).
- Long-term memory in the desktop app's guided setup: a switch that creates a local store and turns
  notes on. The chat shows what was remembered and asks about what it is unsure of.
- `[speaker_identity]` accepts `owner_note_score`: what is said in a turn that is probably, not surely,
  the owner's is noted for the owner and waits for approval. Such a turn still reads no memories.
- Retrieval fills the room its matches leave with general facts about the person, so "what do you know
  about me?" has an answer.
- A conversation remembers its last 48 to 64 exchanges, up to 32 KiB. It was the last 16. Old exchanges
  are dropped a quarter at a time.
- The history stays within the model's window: `num_ctx` decides how much fits. 16384 holds the longest
  history. 8192 holds about 12 KiB of it, which is less than the 32 KiB earlier versions sent whether
  it fitted or not, so raise `num_ctx` in an existing configuration if the model supports more.

### Changed

- Notes for long-term memory are written in the language the person used, with real dates, and leave out
  what is already known. The model reads them back with the day each was noted, and a fact that is true
  again gets the new day.
- Retrieval ranks a rare shared word above a common one, and keeps room for what someone pinned and who
  the person is.
- A session that ends normally waits up to 2.5 seconds for what was just said to be noted.
- One exchange can give up to 5 notes where `max_memories_per_turn` is not set; it was 3. What matters
  longest is noted first.
- The example configurations and the desktop's guided setup ask for `num_ctx = 16384` instead of 8192.
  An existing configuration keeps its value.
- The Ollama adapter sends the guidance for one turn after the history, in the person's message and
  marked as not said by them. It stood before the history, so a local model read the whole conversation
  again when the length of the reply changed.
- The length of a reply is also given to the model as a count of words and characters. The model is
  told the day, and to reply in the person's language unless its instructions say otherwise.
- A quality event still reports at most 32 history messages, so released clients keep working.
- The model is told to answer what the person says now, to go along with a change of subject, and to
  keep a greeting short. In a spoken turn it is also told that the reply is heard, so that it leaves out
  lists, headings, bold and emoji.

### Fixed

- What a person said is remembered when they interrupt the answer, when it fails, when they close the
  app during it, and when they speak again before the previous exchange was read.
- Without `[speaker_identity]`, a turn finds the owner's memories only. Before, it could also find what
  was noted about other people in the same store.
- Speaking again while Ollama is still loading the model no longer makes the loading start over, which
  could go on until the person gave up. The model now begins to load when voice starts, and the desktop
  app says that it heard you when an answer takes long.
- A voice sidecar that stops because it has no permission is reported with that reason on a busy machine
  too.
- After an interruption a local model often went on with the reply it was stopped in, even when the
  person only said "hi". The guidance began with "Resume"; it now says to leave the rest unsaid unless
  the person asks for it.
- With `[speaker_identity]`, the companion no longer greets the same person as a stranger when a turn is
  short or unclear: the model is told that an unsure tag is a guess. It no longer asks "are you Jack?"
  while the voice fits the owner nearly as well, within `margin`.
- Deleting a chat, a memory or a person also wipes the words from the database file. SQLite had kept them
  there as free space. What an earlier version deleted is wiped when the file is next opened.

## 0.3.0 — 2026-12-28

### Added

- The Apache License 2.0. The desktop app's React Bits scenes keep their own terms; see [NOTICE](NOTICE).
- The TypeScript client is on npm.

### Changed

- The TypeScript client is named `conversation-runtime`; it was `@conversation/runtime`. Only the name in
  imports and `package.json` changes.

### Fixed

- Interrupting a reply no longer makes the companion forget it. What the person said stays in the
  conversation, with the reply up to the sentence being spoken, or the text already shown for a
  typed turn. Before, a question about an interrupted reply was answered as if it had never been said.
- Desktop: `Stop voice` stays reachable in a small window with the transcript open.
- Desktop: the Voice Focus orb is no longer cut to a square, and the last question stays visible until
  its reply has been spoken.
- Desktop: a long conversation follows the newest reply, and `Delete` in Sessions is no longer cut off.
- Desktop: pressing `Delete` the moment a memory or a session opens no longer loses the confirmation.
- Desktop: the voice exit dialog accepts `Tab` and `Escape` as soon as it shows that stopping failed.
- Speech synthesis no longer reuses a connection that was idle for more than 3 seconds, so a reply
  after a pause is not sent to a server that has already closed it.
- Browser calls: each sentence of an answer is sent to be spoken as soon as it ends, as the design
  says. Before, a short answer was spoken only once all of it had been written and turned to sound.

## 0.2.0 — 2026-12-23

### Added

- Browser voice calls: `conversation-call-server`, the `@conversation/runtime/call` client and
  `examples/browser-call`. See [the contract](docs/browser-call-server.md).
- Live recognition on a server that only takes whole clips.
- Speaker identity can use a configured local voice model, and people can be enrolled from a recording.
- Speech detection on the Mac follows the microphone's own floor, so a quiet headset is heard.

### Changed

- A configuration with `[memory]` and a remote language model is refused, because stored memories were
  sent to that provider. With `[speaker_identity]` it loads and keeps memories out of the conversation.
- `[memory.extraction]` with a remote language model is refused. It could never work.
- Voice settings that no session could start with are refused at startup. This includes local voice whose
  only remote part is diarization.
- A client on protocol 1 or 2 cannot start voice when the response mode is `external_gate`, because it has
  no command to authorize a reply.
- `[voice] response_mode` now applies when a client does not name one.
- SIGTERM and SIGHUP make the gateway shut down in order. SIGINT does so only at a terminal.
- `StdioGatewayTransport` gives the gateway up to 3 s, 2 s and 1 s to stop, not 100 ms each.
- An owned provider host gets 1 s to stop before it is killed, not 250 ms.
- `conversation-node-chat` answers every line of piped input before it closes. At a terminal, the end of
  input still stops it at once.
- Ollama errors no longer carry the server's own text.
- The npm package holds only built code.

### Fixed

A review of the whole code base found these. The ones a person would have met:

- Voice sessions no longer end when someone says something transcribed with a quotation mark, mutes
  during a reply, interrupts at an unlucky moment, stays silent for ten minutes, or gets an empty reply.
- Interrupting now also stops the end of a reply that had finished being made.
- What someone says while a typed answer runs, or just after a pause, is answered and not lost.
- Local diarization works again; it had failed on every recording. Online diarization no longer fails
  on long meetings.
- One failed disk write no longer makes the rest of a recording unreadable.
- A media bridge can reconnect after its network vanished, and a lost one is reported.
- A command that arrives in pieces no longer ends the session, and text with half an emoji is refused
  before it is sent.
- A full memory store no longer stops every answer, and the same fact can be kept for two people.
- Desktop: Stop, Return to setup, very long messages, long sessions and page reloads no longer leave
  the app stuck or lose text.
- Tests that failed under load now wait for events and not for the clock.
