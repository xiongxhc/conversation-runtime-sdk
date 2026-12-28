# Roadmap

A reusable, local-first conversation runtime, proved by a desktop voice app and by browser calls. The
contracts are cross-platform; the first complete reference is macOS on Apple Silicon.

This page says what is done, what is open and what comes later. What changed in each version is in
[CHANGELOG.md](CHANGELOG.md), measurements are in [docs/evaluations](docs/evaluations/), and steps that need a
person are in [the human checklist](docs/HUMAN-CHECKLIST.md). R0 to R9 are the milestone names used in older
commits.

## Status

| Milestone | Outcome | Status |
|---|---|---|
| R0 Feasibility | Pinned toolchain, measured local models | Done |
| R1 Runtime foundation | One active turn, one ending for each turn, cancellation, test doubles | Done |
| R2 Text to audio | Typed input spoken by local services | Done |
| R3 Real-time voice and interruption | Continuous conversation through the macOS sidecar | Done, accepted 2026-08-23 |
| R4 Conversation quality | Persona, modes, response limits, temporary corrections | Done |
| R5 Controlled memory | Local store with review, approval, expiry and deletion | Done |
| R6 Desktop app and SDK boundary | Gateway, TypeScript SDK, Node example, desktop app | Built, items open |
| Online meetings | Media bridge, online transcription, encrypted recording, speakers | Built, human checks open |
| Speaker identity | Names enrolled people, off unless configured | Built, human checks open |
| R9 Browser calls | A web product's own agent, by voice | Version 1 built, first human call made, checks open |
| R7 Paired iPhone | An iPhone talks to the runtime on a Mac | Not started |
| R8 Linux and Windows voice | Local microphone and speaker beyond macOS | Not started |

The call server already runs on Linux, because the browser handles the microphone and the speaker.

## Open before 1.0.0

**Desktop app**

- Packaging, signing, notarization, installation and upgrades, with no model weights or private settings inside.
- A screen for model setup and benchmarks. The commands behind it exist.
- Memory management beyond approving candidates and deleting.
- A person's check of the interface and of real devices: window sizes, light and dark, keyboard, 200% zoom,
  sessions, permission, interruption and device changes.

**Voice**

- First audible sound and audible stop, measured by the
  [acoustic procedure](tests/voice/acoustic/README.md). The targets are useful sound within 1.2 seconds of the
  end of speech, and a stop within 500 ms at the 95th percentile.
- Subjective quality in English and Chinese.

**Online meetings and speaker identity**

- Real providers, latency, a real meeting, the TLS bridge, and speaker identity on real hardware: sections 1 to
  11 of the human checklist. [The identity measurements](docs/evaluations/speaker-identity.md) are modest.

**Browser calls**

- The checks in section 12 of the human checklist.
- Time to first sound and the number of calls, measured with the services of a real deployment.

## Later

**R7, paired iPhone.** The Mac stays the authority for models and memory. It needs an opt-in local network
gateway, short-lived pairing codes, encrypted transport and no conversation store on the phone. An unpaired
device must reach nothing.

**R8, Linux and Windows voice.** Linux first, with one documented audio stack, then Windows. Each platform gets
its own measured profile. A successful build alone does not count as support.

**Browser calls after version 1.** Phone apps, telephone numbers, resuming a dropped call, recording, and tools
by voice.

## Not planned

Cloud synchronization, model marketplaces, hosted inference by this project, provider failover, multi-agent
orchestration, team memory, internet mobile clients, and separate vector databases. Each needs a demonstrated
need first.
