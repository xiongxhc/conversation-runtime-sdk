# Controlled memory evaluation

## Status

`COMPLETE FOR THE DETERMINISTIC LOCAL CONTROL SURFACE`

R5 proves explicit storage, conservative promotion, bounded retrieval, runtime
injection, and operator controls without claiming automatic memory selection or
subjective long-term conversation quality.

## Implemented Boundary

- Portable record, approval, retention, retrieval-item, and trace types live in
  `conversation-protocol`.
- `conversation-memory` exposes backend-neutral store and async context-provider
  contracts plus a bundled-SQLite reference implementation.
- Database creation is explicit and accepts only an absolute path. Voice startup
  opens an existing supported database and never initializes one.
- The runtime retrieves after quality resolution and before language generation,
  publishes a reliable content-free trace, and fails closed at `Memory` when a
  configured provider fails.
- The Ollama reference adapter sends retrieved items as a separate untrusted-data
  message before the current input. The no-memory request remains unchanged.
- `conversation-memory-probe` exposes manual initialization, lifecycle,
  approval, expiration, deletion, and retrieval commands.
- Schema-v1 voice configuration opts in only when one local SQLite descriptor
  and one matching `[memory_store]` are both present with a local language model.

## Control and Privacy Guarantees

The runtime never persists a transcript or generated response automatically.
Every durable record is created through an explicit store or probe operation, or by
`[memory.extraction]` when a deployment turns it on. Identity and relationship
records begin as candidates, and so does any fact from a voice that is only probably
its subject's. Approval binds a
confirmation identifier, actor, timestamp, expected revision, and SHA-256
content digest; later content edits require reapproval.

Retrieval defaults to four items and `4096` content bytes and cannot exceed
eight items or `8192` bytes. The deterministic scan is capped, oversized items
are skipped whole, and queries are not stored. A store request returns matches only;
the conversation's own provider also fills the room they leave with general facts. Traces contain identifiers, reasons, budgets, selected totals, and
exclusion counts but no query or memory content.

`LocalOnly` rejects remote memory and remote language execution before voice
capture. Configured store failures do not silently continue with empty memory.
Sensitive content remains excluded from runtime metrics.

## Deterministic Evidence

Focused suites cover:

- schema identity, absolute paths, owner-only new-file permissions, symbolic-link
  rejection, and modified or unsupported migrations;
- CRUD round trips, expected revisions, source and approval inspection, pin
  invariants, exact expiry, session expiry, and cascading hard deletion;
- confirmation-backed identity and relationship activation and reapproval after
  edits;
- multilingual lexical ranking, stable tie-breaks, scan/item/byte caps, future
  record exclusion, cancellation rollback, and query non-persistence;
- async blocking-provider cleanup and local execution descriptors;
- language-input aggregate limits and separate untrusted-memory serialization;
- retrieval before generation, reliable trace ordering, failure stages,
  interruption cleanup, deletion before later turns, and voice-session transfer;
- the full probe lifecycle and content-safe rejected-mutation output; and
- voice descriptor/store pairing, local-only enforcement, database and budget
  preflight before sidecar spawn, real SQLite retrieval, and content-free CLI
  trace rendering.

The milestone gate is:

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast
tests/voice/acceptance-macos.test.sh
VOICE_SIDECAR_FIXTURES_DIR="$PWD/tests/fixtures/voice-sidecar-v1" \
  xcrun swift test --package-path platform/macos/voice-sidecar \
  --parallel --num-workers 1
git diff --check
```

## Current Verification

The 2026-08-02 gate passed. The complete Rust workspace passed with one
intentionally ignored immutable-fixture writer, strict Clippy and formatting
passed, the deterministic acceptance-harness suite passed, and the macOS Swift
package passed all `109` tests. The repository-wide placeholder/private-path
scan found no new matches in the R5 diff. Remaining `abliterated` identifiers
are pre-existing historical benchmark evidence and are explicitly not SDK model
recommendations.

## Notes From Conversations, 2026-12-29

A store in daily use had answered 83 retrievals since August and held no memory. Three
causes were found and fixed: exchanges the person interrupted were never read; an
exchange that arrived while another was being read was dropped; and with speaker
identity on, every turn whose voice was unsure was left out. A fourth made recall fail:
facts told in Chinese were stored in English, so no word matched the next question.

The instruction was chosen on 19 short exchanges in Chinese, English and both, on one
local model (`qwen4-35b`, Q4_K_M, temperature 0), judged by the number of notes:

| Instruction | As wanted |
|---|---|
| "When in doubt, leave it out", list of notes | 12 of 19 |
| Without that sentence, list of notes | 13 of 19 |
| The model first says what was told, then lists the notes (used) | 18 of 19 |

The first two answered plain facts ("I live in ...", "remember I'm allergic to ...")
with an empty list. The one miss of the third wrote two correct notes where one was
expected.

A review the same day led to three more changes, each chosen on its own small set, same
model and temperature:

| Question | Exchanges | Before | After |
|---|---|---|---|
| Is a note in the person's language, whatever the known facts are in? The last line of the prompt names English and Chinese. | 15 | 13 | 15 |
| Does a fact in the companion's reply stay out? The newest reply is no longer shown. | 6 | 3 | 6 |
| Is "next Tuesday" the right day? The next two weeks are listed with their weekdays. | 14 | 12 | 14 |

With all of them in place: 19 of 19 on the first set; 14 of 15 on exchanges in Chinese,
English and Arabic written after the first wording was fixed, the other gaining a second,
true note; 8 of 8 on corrections and facts that are true again; and 13 of 14 dates, the
other vague ("around late January" for "in three weeks"). Every set was looked at while
the wording was still being changed, so these numbers show that it does what it was made
for, not how it does on other people's words. A call takes 0.6 to 6 seconds on that
machine.

## Deletion Boundary

Hard deletion removes the memory row, provenance and approval rows, and stored
retrieval-item references. The store then rebuilds the database file from the rows
that are left, so the deleted words are no longer in it. It does the same each time
it is opened, which covers what an earlier version deleted. Neither reaches
filesystem snapshots, backups, or storage-device history, so this is not a
cryptographic secure-erasure claim.

Deletion also cannot retract memory already copied into an in-flight provider
request. The operator must interrupt that turn before deleting when immediate
exclusion is required. Deterministic tests prove that a deleted record is absent
from later retrieval and language input.

## Excluded Claims

R5 does not provide a desktop editor, embedding or semantic-search quality (a question
in one language does not match a fact in another unless they share a word), encrypted SQLite independent of platform disk
encryption, remote memory export consent, team memory, or iPhone/LAN access.
It does not complete R3 human, ten-minute, first-audible, or acoustic barge-in
acceptance. Those evidence classes remain separate.
