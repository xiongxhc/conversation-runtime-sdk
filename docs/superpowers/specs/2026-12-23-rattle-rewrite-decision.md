# Decision: do not rewrite the SDK in Rattle

Date: 2026-12-23
Status: decided

Rattle is Anthropic's Rust-like language in which a program can be proved correct down to its x86
instructions. It was published on 2026-12-17.

**Decision: stay on Rust. Do not port any module now.**

| Reason | Source |
|---|---|
| "Research preview. Not maintained and not accepting contributions" | [README](https://github.com/anthropics/rattle) |
| "AnTT and Rattle both have known holes ... Please do not use either for production use cases" | README, Security considerations |
| It targets only x86-64 Linux without glibc. The SDK's first target is macOS on Apple Silicon | README, Open questions |
| It has no package registry. The SDK depends on tokio, reqwest, rustls, ring, rusqlite and serde | README, Open questions |
| Adopting it piece by piece inside a Rust crate graph is an open question for its authors | README, Open questions |

The SDK's faults are also not the kind it removes. The workspace already forbids unsafe code. What
fails here is timing, device behaviour, provider behaviour and speech quality, and none of those are
covered by a proof about one Linux process.

**What to take from the idea:** state the rule a pure module must keep, then test it over many
generated inputs. The candidates are the WAV decoder, the recording format reader and the turn state
machine.

**Look again when** Rattle is maintained, builds for Apple Silicon, and can be linked from a Cargo
workspace. The first experiment then would be the WAV decoder (`wav_pcm.rs`), which uses only the
standard library and is full of checked arithmetic.
