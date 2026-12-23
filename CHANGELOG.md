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
| `@conversation/runtime` | The exports of `.`, `./browser` and `./call` |
| Rust crates | None. Use them from this workspace or by git revision |

1.0.0 waits for the open steps in [the human checklist](docs/HUMAN-CHECKLIST.md) and for a licence.

## 0.2.0 — 2026-12-23

### Added

- Browser voice calls: `conversation-call-server`, the `@conversation/runtime/call` client and
  `examples/browser-call`. See [the contract](docs/browser-call-server.md).
- Live recognition on a server that only takes whole clips.
- Speaker identity can use a configured local voice model, and people can be enrolled from a recording.
- Speech detection on the Mac follows the microphone's own floor, so a quiet headset is heard.

@@FIXES@@
