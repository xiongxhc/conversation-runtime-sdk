//! Enrolling a voice from a recording against a real store.
//!
//! A clip is built from 5 s stretches of one constant level, so each stretch is cut as one
//! window; the test embedder maps a window's first sample to a fixed voice. Embeddings have
//! five axes: Chris on the first, Jack on the second, a stranger nobody has stored on the
//! fifth. The policy is the rules' own, except that maturity takes three windows (15 s)
//! so that one window short of it is a whole window. One clip can make a person mature from
//! one kept window, so that only speech decides maturity; the tests of the window minimum
//! raise it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use conversation_memory::{
    EnrolmentBatch, MemoryStore, MemoryStoreError, MemoryStoreErrorKind, MemoryStoreResult,
    NewPerson, PeopleStore, Person, PersonMaturity, PersonName, SignatureId, SignatureKey,
    SignatureModel, SignatureRole, SignatureSource, SignatureSourceCounts, SqliteMemoryStore,
    VoiceSignature, VoiceSignatureDraft,
};
use conversation_memory::{EnrolmentRunId, MAX_NAMES_PER_PERSON, MAX_SIGNATURES_PER_PERSON};
use conversation_protocol::{
    MemoryConfidence, MemoryDraft, MemoryId, MemoryKind, MemoryProvenance, MemoryProvenanceKind,
    MemoryRetention, PersonId, RuntimeError, RuntimeErrorKind, RuntimeStage, SessionId,
    UnixTimestampMillis,
};
use conversation_runtime::{embed_speech_windows, enrolment_name, speech_windows, WindowVoice};
use conversation_runtime::{
    ClaimOutcome, EnrolmentRefusal, FileEnrolment, FileEnrolmentOutcome, FileEnrolmentReport,
    FileEnrolmentRequest, FileEnrolmentTarget, IdentityPolicy, IdentityQuestion, Speaker,
    SpeakerFuture, SpeakerIdentityError, SpeakerIdentitySession, SpeakerLabel, VoiceEmbedder,
    VoiceTurn,
};
use tempfile::{tempdir, TempDir};
use tokio_util::sync::CancellationToken;
use SignatureRole::{Anchor, Enrolment, Refinement};

const SHARE: f32 = 0.75;
const MATURE_WINDOWS: usize = 1;
const WINDOW: usize = 80_000;

// Levels a clip's stretches are made of; each names the voice the embedder returns.
const CHRIS: f32 = 0.5;
const JACK: f32 = 0.6;
const STRANGER: f32 = 0.8;
/// Scores about 0.7 against Chris: a possible match, not a confident one.
const LIKE_CHRIS: f32 = 0.4;
const ZERO: f32 = 0.3;
const NOT_FINITE: f32 = 0.25;
const EMPTY: f32 = 0.2;
const FOUR_VALUES: f32 = 0.15;

const CHRIS_VOICE: [f32; 5] = [1.0, 0.0, 0.0, 0.0, 0.0];
const JACK_VOICE: [f32; 5] = [0.0, 1.0, 0.0, 0.0, 0.0];

fn voice(level: f32) -> Vec<f32> {
    let table: [(f32, &[f32]); 8] = [
        (CHRIS, &CHRIS_VOICE),
        (JACK, &JACK_VOICE),
        (STRANGER, &[0.0, 0.0, 0.0, 0.0, 1.0]),
        (LIKE_CHRIS, &[0.7, 0.0, 0.0, 0.714, 0.0]),
        (ZERO, &[0.0; 5]),
        (NOT_FINITE, &[1.0, f32::NAN, 0.0, 0.0, 0.0]),
        (EMPTY, &[]),
        (FOUR_VALUES, &[0.0, 0.0, 1.0, 0.0]),
    ];
    table
        .iter()
        .find(|(known, _)| *known == level)
        .map(|(_, embedding)| embedding.to_vec())
        .expect("a level the table knows")
}

fn policy() -> IdentityPolicy {
    IdentityPolicy {
        confident_score: 0.80,
        possible_score: 0.60,
        margin: 0.10,
        anchor_score: 0.85,
        min_sample_ms: 1_500,
        maturity_speech_ms: 15_000,
        refinement_cap: 3,
        owner_memory_score: None,
    }
}

fn at() -> UnixTimestampMillis {
    UnixTimestampMillis::new(1_700_000_000_000).unwrap()
}

fn model() -> SignatureModel {
    SignatureModel::new("ecapa", "1").unwrap()
}

fn other_model() -> SignatureModel {
    SignatureModel::new("older", "1").unwrap()
}

/// One 5 s window per level.
fn clip(levels: &[f32]) -> Vec<f32> {
    levels
        .iter()
        .flat_map(|&level| std::iter::repeat_n(level, WINDOW))
        .collect()
}

/// `count` 2 s stretches of `level`, each followed by 1 s of silence: one 2 s window each.
fn short_windows(level: f32, count: usize) -> Vec<f32> {
    (0..count)
        .flat_map(|_| std::iter::repeat_n(level, 32_000).chain(std::iter::repeat_n(0.0, 16_000)))
        .collect()
}

fn new_person(name: &str) -> FileEnrolmentTarget {
    FileEnrolmentTarget::NewPerson {
        display: name.to_owned(),
    }
}

struct TableEmbedder {
    model: SignatureModel,
    calls: AtomicUsize,
    fail: AtomicBool,
    /// Cancels the caller's token on this call (counted from 1), before embedding, or after
    /// it when the flag is set.
    cancel_on: Mutex<Option<(usize, bool)>>,
}

impl VoiceEmbedder for TableEmbedder {
    fn model(&self) -> &SignatureModel {
        &self.model
    }

    fn embed(
        &self,
        samples: Vec<f32>,
        cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Result<Vec<f32>, RuntimeError>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let fail = self.fail.load(Ordering::SeqCst);
        let cancel_on = *self.cancel_on.lock().unwrap();
        Box::pin(async move {
            if cancel_on == Some((call, false)) {
                cancellation.cancel();
            }
            if fail || cancellation.is_cancelled() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::Adapter,
                    RuntimeStage::Memory,
                    "test embedder failed",
                ));
            }
            let embedding = voice(samples[0]);
            if cancel_on == Some((call, true)) {
                cancellation.cancel();
            }
            Ok(embedding)
        })
    }
}

type Snapshot = (Vec<Person>, Vec<(PersonId, SignatureSourceCounts)>);

struct Fixture {
    _temporary: TempDir,
    store: Arc<SqliteMemoryStore>,
    key: Arc<SignatureKey>,
    embedder: Arc<TableEmbedder>,
    mature_windows: usize,
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempdir().unwrap();
        let store = Arc::new(
            SqliteMemoryStore::initialize(temporary.path().join("runtime.sqlite3")).unwrap(),
        );
        Self {
            _temporary: temporary,
            store,
            key: Arc::new(SignatureKey::from_hex(&"11".repeat(32)).unwrap()),
            embedder: Arc::new(TableEmbedder {
                model: model(),
                calls: AtomicUsize::new(0),
                fail: AtomicBool::new(false),
                cancel_on: Mutex::new(None),
            }),
            mature_windows: MATURE_WINDOWS,
        }
    }

    /// One clip needs `mature_windows` kept windows to make a person mature.
    fn needing(mature_windows: usize) -> Self {
        Self {
            mature_windows,
            ..Self::new()
        }
    }

    fn enrolment(&self) -> FileEnrolment {
        self.enrolment_on(self.store.clone())
    }

    fn enrolment_on(&self, store: Arc<dyn PeopleStore>) -> FileEnrolment {
        FileEnrolment {
            store,
            key: self.key.clone(),
            embedder: self.embedder.clone(),
            policy: policy(),
            min_kept_share: SHARE,
            min_mature_windows: self.mature_windows,
        }
    }

    async fn attempt(
        &self,
        target: FileEnrolmentTarget,
        samples: Vec<f32>,
        check: bool,
    ) -> Result<FileEnrolmentReport, SpeakerIdentityError> {
        self.enrolment()
            .run(
                FileEnrolmentRequest {
                    target,
                    samples,
                    at: at(),
                    check,
                },
                CancellationToken::new(),
            )
            .await
    }

    async fn run(&self, target: FileEnrolmentTarget, samples: Vec<f32>) -> FileEnrolmentReport {
        self.attempt(target, samples, false).await.unwrap()
    }

    async fn check(&self, target: FileEnrolmentTarget, samples: Vec<f32>) -> FileEnrolmentReport {
        self.attempt(target, samples, true).await.unwrap()
    }

    /// A person with an anchor and an enrolment sample of `level`'s voice, from a
    /// conversation, under `model`.
    fn person(&self, name: &str, level: f32, model: SignatureModel, mature: bool) -> PersonId {
        let id = self
            .store
            .create_person(NewPerson::new(
                PersonName::new(name, name.to_lowercase()).unwrap(),
                false,
                at(),
            ))
            .unwrap()
            .id();
        self.add(id, Anchor, level, model.clone());
        self.add(id, Enrolment, level, model);
        if mature {
            self.store.mark_mature(id).unwrap();
        }
        id
    }

    fn mature(&self, name: &str, level: f32) -> PersonId {
        self.person(name, level, model(), true)
    }

    fn add(&self, person: PersonId, role: SignatureRole, level: f32, model: SignatureModel) {
        self.store
            .add_signature(
                &self.key,
                person,
                VoiceSignatureDraft::new(
                    model,
                    role,
                    voice(level),
                    5_000,
                    at(),
                    SignatureSource::Conversation(SessionId::new(1)),
                )
                .unwrap(),
            )
            .unwrap();
    }

    fn snapshot(&self) -> Snapshot {
        (
            self.store.people().unwrap(),
            self.store.signature_source_counts().unwrap(),
        )
    }

    /// The person's samples from the embedder's model, in storing order.
    fn samples(&self, person: PersonId) -> Vec<VoiceSignature> {
        self.store
            .signatures(&self.key, &model())
            .unwrap()
            .into_iter()
            .filter(|signature| signature.person() == person)
            .collect()
    }

    fn roles(&self, person: PersonId) -> Vec<SignatureRole> {
        self.samples(person)
            .iter()
            .map(VoiceSignature::role)
            .collect()
    }

    fn calls(&self) -> usize {
        self.embedder.calls.load(Ordering::SeqCst)
    }

    fn maturity(&self, person: PersonId) -> PersonMaturity {
        self.store.person(person).unwrap().maturity()
    }
}

fn stored(person: PersonId, windows: usize, maturity: PersonMaturity) -> FileEnrolmentReport {
    FileEnrolmentReport {
        person: Some(person),
        windows,
        kept: windows,
        not_matching: 0,
        over_limit: 0,
        dropped_ms: 0,
        stored_speech_ms: 5_000 * windows as u32,
        maturity: Some(maturity),
        resembles: None,
        outcome: FileEnrolmentOutcome::Stored,
    }
}

fn refused_before_audio(
    person: Option<PersonId>,
    refusal: EnrolmentRefusal,
) -> FileEnrolmentReport {
    FileEnrolmentReport {
        person,
        windows: 0,
        kept: 0,
        not_matching: 0,
        over_limit: 0,
        dropped_ms: 0,
        stored_speech_ms: 0,
        maturity: None,
        resembles: None,
        outcome: FileEnrolmentOutcome::Refused(refusal),
    }
}

fn only_person_named(fixture: &Fixture, key: &str) -> PersonId {
    let named = fixture.store.people_named(key).unwrap();
    assert_eq!(named.len(), 1);
    named[0]
}

// Targets and maturity.

#[tokio::test]
async fn a_new_person_is_created_with_one_anchor_and_enrolment_samples_from_a_file() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);

    let report = fixture.run(new_person("Jack"), clip(&[JACK, JACK])).await;

    let jack = only_person_named(&fixture, "jack");
    assert_eq!(report, stored(jack, 2, PersonMaturity::Provisional));
    let person = fixture.store.person(jack).unwrap();
    assert_eq!(person.display_name(), Some("Jack"));
    assert!(!person.needs_review());
    assert!(!person.is_owner());
    assert_eq!(fixture.roles(jack), [Anchor, Enrolment]);
    assert!(fixture
        .samples(jack)
        .iter()
        .all(|sample| sample.embedding() == JACK_VOICE && sample.speech_ms() == 5_000));
}

#[tokio::test]
async fn a_clip_at_the_maturity_threshold_makes_the_person_mature() {
    let fixture = Fixture::new();

    let report = fixture.run(new_person("Jack"), clip(&[JACK; 3])).await;

    let jack = only_person_named(&fixture, "jack");
    assert_eq!(report, stored(jack, 3, PersonMaturity::Mature));
    assert_eq!(fixture.maturity(jack), PersonMaturity::Mature);
    assert_eq!(fixture.roles(jack), [Anchor, Enrolment, Enrolment]);
}

#[tokio::test]
async fn a_clip_one_window_short_of_the_threshold_leaves_them_provisional() {
    let fixture = Fixture::new();

    let report = fixture.run(new_person("Jack"), clip(&[JACK; 2])).await;

    let jack = only_person_named(&fixture, "jack");
    assert_eq!(report, stored(jack, 2, PersonMaturity::Provisional));
    assert_eq!(fixture.maturity(jack), PersonMaturity::Provisional);
}

#[tokio::test]
async fn a_second_file_for_a_provisional_person_is_checked_against_the_first_and_matures_them() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    fixture.run(new_person("Jack"), clip(&[JACK; 2])).await;
    let jack = only_person_named(&fixture, "jack");

    // A stranger's clip does not match the voice the first file stored.
    let before = fixture.snapshot();
    let stranger = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[STRANGER; 2]))
        .await;
    assert_eq!(
        stranger.outcome,
        FileEnrolmentOutcome::Refused(EnrolmentRefusal::DoesNotMatchTarget { closest: None })
    );
    assert_eq!(fixture.snapshot(), before);

    // Three of four windows match: 10 s stored and 15 s kept reach maturity.
    let report = fixture
        .run(
            FileEnrolmentTarget::Person(jack),
            clip(&[JACK, STRANGER, JACK, JACK]),
        )
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 4,
            kept: 3,
            not_matching: 1,
            stored_speech_ms: 15_000,
            ..stored(jack, 3, PersonMaturity::Mature)
        }
    );
    assert_eq!(fixture.maturity(jack), PersonMaturity::Mature);
    assert_eq!(
        fixture.roles(jack),
        [Anchor, Enrolment, Enrolment, Enrolment, Enrolment]
    );
}

#[tokio::test]
async fn a_clip_with_enough_speech_but_too_few_windows_leaves_the_person_provisional() {
    let fixture = Fixture::needing(4);

    // Three 5 s windows reach the 15 s of maturity but not the four windows.
    let report = fixture.run(new_person("Jack"), clip(&[JACK; 3])).await;

    let jack = only_person_named(&fixture, "jack");
    assert_eq!(report, stored(jack, 3, PersonMaturity::Provisional));
    assert_eq!(fixture.maturity(jack), PersonMaturity::Provisional);
    assert_eq!(fixture.roles(jack), [Anchor, Enrolment, Enrolment]);
}

#[tokio::test]
async fn a_second_clip_can_then_mature_them() {
    let fixture = Fixture::needing(4);
    fixture.run(new_person("Jack"), clip(&[JACK; 3])).await;
    let jack = only_person_named(&fixture, "jack");
    assert_eq!(fixture.maturity(jack), PersonMaturity::Provisional);

    // Four 2 s windows: 8 s is short of maturity on its own, and the 15 s the first clip
    // stored counts towards it as before.
    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), short_windows(JACK, 4))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            stored_speech_ms: 8_000,
            ..stored(jack, 4, PersonMaturity::Mature)
        }
    );
    assert_eq!(fixture.maturity(jack), PersonMaturity::Mature);
    assert_eq!(
        fixture.roles(jack),
        [Anchor, Enrolment, Enrolment, Enrolment, Enrolment, Enrolment, Enrolment]
    );
}

#[tokio::test]
async fn windows_are_counted_per_run_not_across_runs() {
    let fixture = Fixture::needing(4);
    fixture.run(new_person("Jack"), clip(&[JACK; 3])).await;
    let jack = only_person_named(&fixture, "jack");

    // Three windows and then two more: five across the runs, never four in one. The speech,
    // 15 s and then 4 s, is enough.
    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), short_windows(JACK, 2))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            stored_speech_ms: 4_000,
            ..stored(jack, 2, PersonMaturity::Provisional)
        }
    );
    assert_eq!(fixture.maturity(jack), PersonMaturity::Provisional);
}

#[tokio::test]
async fn a_file_for_a_mature_person_adds_refinement_up_to_the_cap() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);
    fixture.mature("Jack", JACK);

    let report = fixture
        .run(FileEnrolmentTarget::Person(chris), clip(&[CHRIS; 5]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 5,
            over_limit: 2,
            ..stored(chris, 3, PersonMaturity::Mature)
        }
    );
    assert_eq!(
        fixture.roles(chris),
        [Anchor, Enrolment, Refinement, Refinement, Refinement]
    );

    // The cap is reached: a further file has no room.
    let before = fixture.snapshot();
    let full = fixture
        .run(FileEnrolmentTarget::Person(chris), clip(&[CHRIS]))
        .await;
    assert_eq!(
        full.outcome,
        FileEnrolmentOutcome::Refused(EnrolmentRefusal::NoRoom)
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn the_owners_first_file_stores_an_anchor_and_never_marks_the_owner_mature() {
    let fixture = Fixture::new();
    let maturity = fixture.maturity(PersonId::OWNER);
    assert_eq!(maturity, PersonMaturity::Provisional);

    // 20 s of speech, past the maturity threshold.
    let report = fixture
        .run(FileEnrolmentTarget::Owner, clip(&[CHRIS; 4]))
        .await;

    assert_eq!(report, stored(PersonId::OWNER, 4, maturity));
    assert_eq!(fixture.maturity(PersonId::OWNER), maturity);
    assert_eq!(
        fixture.roles(PersonId::OWNER),
        [Anchor, Enrolment, Enrolment, Enrolment]
    );
}

#[tokio::test]
async fn the_owners_first_clip_too_short_is_refused_and_stores_nothing() {
    // Three windows of 15 s against a minimum of four windows; two windows of 10 s against
    // the 15 s of maturity. Either way the clip would not mature an ordinary person.
    let cases = [(4, [CHRIS; 3].as_slice()), (1, [CHRIS; 2].as_slice())];
    for (mature_windows, levels) in cases {
        // The owner's first voice ever, and the owner's first voice after a change of model.
        for earlier_model in [false, true] {
            for target in [
                FileEnrolmentTarget::Owner,
                FileEnrolmentTarget::Person(PersonId::OWNER),
            ] {
                let case = format!("{mature_windows} {levels:?} {earlier_model} {target:?}");
                let fixture = Fixture::needing(mature_windows);
                if earlier_model {
                    fixture.add(PersonId::OWNER, Anchor, CHRIS, other_model());
                    fixture.add(PersonId::OWNER, Enrolment, CHRIS, other_model());
                }
                let before = fixture.snapshot();

                let report = fixture.run(target, clip(levels)).await;

                assert_eq!(
                    report,
                    FileEnrolmentReport {
                        windows: levels.len(),
                        maturity: Some(PersonMaturity::Provisional),
                        ..refused_before_audio(
                            Some(PersonId::OWNER),
                            EnrolmentRefusal::ShortOfMaturity
                        )
                    },
                    "{case}"
                );
                assert_eq!(fixture.snapshot(), before, "{case}");
                assert!(fixture.samples(PersonId::OWNER).is_empty(), "{case}");
            }
        }
    }
}

#[tokio::test]
async fn the_owners_first_clip_meeting_both_minimums_is_stored() {
    // Exactly three windows and exactly the 15 s of maturity.
    let fixture = Fixture::needing(3);

    let report = fixture
        .run(FileEnrolmentTarget::Owner, clip(&[CHRIS; 3]))
        .await;

    assert_eq!(
        report,
        stored(PersonId::OWNER, 3, PersonMaturity::Provisional)
    );
    assert_eq!(
        fixture.roles(PersonId::OWNER),
        [Anchor, Enrolment, Enrolment]
    );
    assert_eq!(
        fixture.maturity(PersonId::OWNER),
        PersonMaturity::Provisional
    );
}

#[tokio::test]
async fn an_owner_who_already_has_a_voice_is_unchanged_by_the_minimum() {
    let fixture = Fixture::needing(4);
    fixture.add(PersonId::OWNER, Anchor, CHRIS, model());
    fixture.add(PersonId::OWNER, Enrolment, CHRIS, model());

    // One window of 5 s: short of both minimums, and kept as refinement all the same.
    let report = fixture
        .run(FileEnrolmentTarget::Owner, clip(&[CHRIS]))
        .await;

    assert_eq!(
        report,
        stored(PersonId::OWNER, 1, PersonMaturity::Provisional)
    );
    assert_eq!(
        fixture.roles(PersonId::OWNER),
        [Anchor, Enrolment, Refinement]
    );
}

#[tokio::test]
async fn the_owners_second_file_adds_refinement_only() {
    let fixture = Fixture::new();
    fixture
        .run(FileEnrolmentTarget::Owner, clip(&[CHRIS; 3]))
        .await;

    let report = fixture
        .run(FileEnrolmentTarget::Owner, clip(&[CHRIS; 4]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 4,
            over_limit: 1,
            ..stored(PersonId::OWNER, 3, PersonMaturity::Provisional)
        }
    );
    assert_eq!(
        fixture.roles(PersonId::OWNER),
        [Anchor, Enrolment, Enrolment, Refinement, Refinement, Refinement]
    );
    assert_eq!(
        fixture.maturity(PersonId::OWNER),
        PersonMaturity::Provisional
    );
}

#[tokio::test]
async fn the_owner_named_by_identifier_follows_the_owners_rules() {
    let by_owner = Fixture::new();
    let by_identifier = Fixture::new();
    for clip_levels in [[CHRIS; 4], [CHRIS; 4]] {
        let expected = by_owner
            .run(FileEnrolmentTarget::Owner, clip(&clip_levels))
            .await;
        let report = by_identifier
            .run(
                FileEnrolmentTarget::Person(PersonId::OWNER),
                clip(&clip_levels),
            )
            .await;
        assert_eq!(report, expected);
    }
    assert_eq!(
        by_identifier.roles(PersonId::OWNER),
        [Anchor, Enrolment, Enrolment, Enrolment, Refinement, Refinement, Refinement]
    );
    assert_eq!(
        by_identifier.maturity(PersonId::OWNER),
        PersonMaturity::Provisional
    );
}

#[tokio::test]
async fn a_provisional_person_with_only_another_models_samples_is_enrolled_as_having_no_voice() {
    let fixture = Fixture::new();
    let jack = fixture.person("Jack", JACK, other_model(), false);

    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 2]))
        .await;

    assert_eq!(report, stored(jack, 2, PersonMaturity::Provisional));
    assert_eq!(fixture.roles(jack), [Anchor, Enrolment]);
    assert_eq!(
        fixture.store.signature_source_counts().unwrap(),
        [(
            jack,
            SignatureSourceCounts {
                conversation: 2,
                file: 2
            }
        )]
    );
}

// Refusals: each stores nothing.

#[tokio::test]
async fn a_name_that_normalises_to_nothing_is_refused() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    let report = fixture.run(new_person("!!!"), clip(&[JACK; 2])).await;

    assert_eq!(
        report,
        refused_before_audio(None, EnrolmentRefusal::InvalidName)
    );
    assert_eq!(fixture.calls(), 0);
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_name_holding_a_control_character_is_refused() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    for display in ["Ja\tck", "Ja\nck", "Ja\0ck"] {
        let report = fixture.run(new_person(display), clip(&[JACK; 2])).await;

        assert_eq!(
            report,
            refused_before_audio(None, EnrolmentRefusal::InvalidName),
            "{display:?}"
        );
    }
    assert_eq!(fixture.calls(), 0);
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_name_with_surrounding_spaces_is_stored_trimmed() {
    let fixture = Fixture::new();

    fixture.run(new_person("  Jack \t"), clip(&[JACK; 2])).await;

    let jack = only_person_named(&fixture, "jack");
    let names = fixture.store.person(jack).unwrap().names().to_vec();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].display(), "Jack");
}

#[test]
fn an_enrolment_name_is_cleaned_as_a_spoken_name_is() {
    // Trimmed first, as a spoken name is, so whitespace at either end is not refused.
    for display in [" Jack ", "\tJack\n"] {
        let name = enrolment_name(display).unwrap();
        assert_eq!(
            (name.display(), name.key()),
            ("Jack", "jack"),
            "{display:?}"
        );
    }
    for refused in [
        "",
        "   ",
        "!!!",
        "Ja\tck",
        "Ja\rck",
        "Ja\u{7f}ck",
        &"a".repeat(129),
    ] {
        assert!(enrolment_name(refused).is_none(), "{refused:?}");
    }
}

#[tokio::test]
async fn a_taken_name_is_refused_and_no_second_person_is_created() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let before = fixture.snapshot();

    let report = fixture.run(new_person("CHRIS"), clip(&[JACK; 2])).await;

    assert_eq!(
        report,
        refused_before_audio(None, EnrolmentRefusal::NameTaken)
    );
    assert_eq!(fixture.calls(), 0);
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn an_unknown_person_is_refused() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    let report = fixture
        .run(
            FileEnrolmentTarget::Person(PersonId::new(99).unwrap()),
            clip(&[JACK; 2]),
        )
        .await;

    assert_eq!(
        report,
        refused_before_audio(None, EnrolmentRefusal::UnknownPerson)
    );
    assert_eq!(fixture.calls(), 0);
    assert_eq!(fixture.snapshot(), before);
}

/// A memory about `person`, stored as any memory is.
fn remember(fixture: &Fixture, person: PersonId) -> MemoryId {
    fixture
        .store
        .create(
            MemoryDraft::new(
                MemoryKind::Semantic,
                "likes tea",
                MemoryProvenance::new(
                    MemoryProvenanceKind::UserProvided,
                    "settings",
                    at(),
                    "local-user",
                    None::<String>,
                )
                .unwrap(),
                MemoryConfidence::new(800).unwrap(),
                at(),
                MemoryRetention::UntilDeleted,
            )
            .unwrap()
            .with_subject(person),
        )
        .unwrap()
        .id()
}

fn subject_of(fixture: &Fixture, memory: MemoryId) -> PersonId {
    fixture.store.inspect(memory, at()).unwrap().subject()
}

/// The person's samples of `other_model()`.
fn other_model_samples(fixture: &Fixture, person: PersonId) -> Vec<VoiceSignature> {
    fixture
        .store
        .signatures(&fixture.key, &other_model())
        .unwrap()
        .into_iter()
        .filter(|signature| signature.person() == person)
        .collect()
}

#[tokio::test]
async fn a_mature_person_with_no_voice_from_this_model_is_enrolled_again_and_stays_mature() {
    let fixture = Fixture::new();
    let jack = fixture.person("Jack", JACK, other_model(), true);
    let memory = remember(&fixture, jack);
    let person_before = fixture.store.person(jack).unwrap();
    let old_samples = other_model_samples(&fixture, jack);

    // Three 5 s windows reach the policy's 15 s of maturity.
    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 3]))
        .await;

    assert_eq!(report, stored(jack, 3, PersonMaturity::Mature));
    assert_eq!(fixture.roles(jack), [Anchor, Enrolment, Enrolment]);
    assert_eq!(fixture.store.person(jack).unwrap(), person_before);
    assert_eq!(fixture.maturity(jack), PersonMaturity::Mature);
    assert_eq!(other_model_samples(&fixture, jack), old_samples);
    assert_eq!(subject_of(&fixture, memory), jack);
}

#[tokio::test]
async fn a_clip_short_of_maturity_is_refused_for_a_mature_person_with_no_voice() {
    let fixture = Fixture::new();
    let jack = fixture.person("Jack", JACK, other_model(), true);
    let before = fixture.snapshot();

    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 2]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 2,
            maturity: Some(PersonMaturity::Mature),
            ..refused_before_audio(Some(jack), EnrolmentRefusal::ShortOfMaturity)
        }
    );
    assert_eq!(fixture.snapshot(), before);
    assert_eq!(fixture.maturity(jack), PersonMaturity::Mature);
}

#[tokio::test]
async fn a_mature_person_enrolled_again_from_too_few_windows_is_refused() {
    let fixture = Fixture::needing(4);
    let jack = fixture.person("Jack", JACK, other_model(), true);
    let before = fixture.snapshot();

    // 15 s of speech is enough; three windows are not.
    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 3]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 3,
            maturity: Some(PersonMaturity::Mature),
            ..refused_before_audio(Some(jack), EnrolmentRefusal::ShortOfMaturity)
        }
    );
    assert_eq!(fixture.snapshot(), before);
    assert_eq!(fixture.maturity(jack), PersonMaturity::Mature);
}

#[tokio::test]
async fn the_owner_with_no_voice_from_this_model_is_enrolled_again() {
    for target in [
        FileEnrolmentTarget::Owner,
        FileEnrolmentTarget::Person(PersonId::OWNER),
    ] {
        let fixture = Fixture::new();
        fixture.add(PersonId::OWNER, Anchor, CHRIS, other_model());
        fixture.add(PersonId::OWNER, Enrolment, CHRIS, other_model());
        let memory = remember(&fixture, PersonId::OWNER);

        // A clip that would mature an ordinary person; the owner is still not marked mature.
        let report = fixture.run(target.clone(), clip(&[CHRIS; 3])).await;

        assert_eq!(
            report,
            stored(PersonId::OWNER, 3, PersonMaturity::Provisional),
            "{target:?}"
        );
        assert_eq!(
            fixture.roles(PersonId::OWNER),
            [Anchor, Enrolment, Enrolment],
            "{target:?}"
        );
        assert_eq!(
            fixture.maturity(PersonId::OWNER),
            PersonMaturity::Provisional,
            "{target:?}"
        );
        assert_eq!(
            other_model_samples(&fixture, PersonId::OWNER).len(),
            2,
            "{target:?}"
        );
        assert_eq!(subject_of(&fixture, memory), PersonId::OWNER, "{target:?}");
    }
}

#[tokio::test]
async fn a_person_enrolled_again_from_a_clip_resembling_someone_is_marked_for_review() {
    for mature in [true, false] {
        let fixture = Fixture::new();
        let chris = fixture.mature("Chris", CHRIS);
        let jack = fixture.person("Jack", JACK, other_model(), mature);

        // Three windows reach maturity, so a provisional person matures as well.
        let report = fixture
            .run(FileEnrolmentTarget::Person(jack), clip(&[LIKE_CHRIS; 3]))
            .await;

        assert_eq!(
            report,
            FileEnrolmentReport {
                resembles: Some(chris),
                ..stored(jack, 3, PersonMaturity::Mature)
            },
            "mature {mature}"
        );
        assert!(
            fixture.store.person(jack).unwrap().needs_review(),
            "mature {mature}"
        );
        assert!(!fixture.store.person(chris).unwrap().needs_review());
    }
}

#[tokio::test]
async fn a_person_enrolled_again_from_a_clip_resembling_nobody_is_not_marked_for_review() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let jack = fixture.person("Jack", JACK, other_model(), true);

    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 3]))
        .await;

    assert_eq!(report.outcome, FileEnrolmentOutcome::Stored);
    assert_eq!(report.resembles, None);
    assert!(!fixture.store.person(jack).unwrap().needs_review());
}

#[tokio::test]
async fn room_counts_only_samples_of_the_current_model() {
    let fixture = Fixture::new();
    let jack = fixture.person("Jack", JACK, other_model(), false);
    for _ in 2..MAX_SIGNATURES_PER_PERSON {
        fixture.add(jack, Enrolment, JACK, other_model());
    }
    assert_eq!(
        other_model_samples(&fixture, jack).len(),
        MAX_SIGNATURES_PER_PERSON
    );

    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 2]))
        .await;

    assert_eq!(report, stored(jack, 2, PersonMaturity::Provisional));
    assert_eq!(report.kept, 2);
    assert_eq!(fixture.roles(jack), [Anchor, Enrolment]);
}

#[tokio::test]
async fn a_silent_clip_is_refused_as_no_speech() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    let report = fixture.run(new_person("Jack"), vec![0.0; 2 * WINDOW]).await;

    assert_eq!(
        report,
        refused_before_audio(None, EnrolmentRefusal::NoSpeech)
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_two_voice_clip_is_refused() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let before = fixture.snapshot();

    let report = fixture
        .run(new_person("Jack"), clip(&[JACK, JACK, STRANGER, STRANGER]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 4,
            not_matching: 2,
            ..refused_before_audio(None, EnrolmentRefusal::NotOneVoice)
        }
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_clip_of_another_known_person_is_refused_and_names_them() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);
    let before = fixture.snapshot();

    let report = fixture.run(new_person("Jack"), clip(&[CHRIS; 2])).await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 2,
            ..refused_before_audio(None, EnrolmentRefusal::MatchesAnotherPerson(chris))
        }
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_clip_that_does_not_match_the_targets_voice_is_refused() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);
    let jack = fixture.mature("Jack", JACK);
    let before = fixture.snapshot();

    let report = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[CHRIS; 2]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 2,
            not_matching: 2,
            maturity: Some(PersonMaturity::Mature),
            ..refused_before_audio(
                Some(jack),
                EnrolmentRefusal::DoesNotMatchTarget {
                    closest: Some(chris)
                }
            )
        }
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_person_with_no_room_left_is_refused() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);
    for _ in 0..3 {
        fixture.add(chris, Refinement, CHRIS, model());
    }
    let before = fixture.snapshot();

    let report = fixture
        .run(FileEnrolmentTarget::Person(chris), clip(&[CHRIS; 2]))
        .await;

    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 2,
            over_limit: 2,
            maturity: Some(PersonMaturity::Mature),
            ..refused_before_audio(Some(chris), EnrolmentRefusal::NoRoom)
        }
    );
    assert_eq!(fixture.snapshot(), before);
}

/// When a wrapped store adds its sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Moment {
    AfterCountingSamples,
    AfterReadingSignatures,
    BeforeWriting,
}

/// Delegates to the store, adding a conversation sample to one person at a chosen moment,
/// as a live session might, or refusing the enrolment write with a chosen error.
struct Interfering {
    inner: Arc<SqliteMemoryStore>,
    person: PersonId,
    key: Arc<SignatureKey>,
    moment: Moment,
    sample: Mutex<Option<VoiceSignatureDraft>>,
    refusal: Mutex<Option<MemoryStoreError>>,
}

impl Interfering {
    fn adding(fixture: &Fixture, person: PersonId, moment: Moment) -> Arc<Self> {
        let draft = VoiceSignatureDraft::new(
            model(),
            Refinement,
            CHRIS_VOICE.to_vec(),
            5_000,
            at(),
            SignatureSource::Conversation(SessionId::new(2)),
        )
        .unwrap();
        Arc::new(Self {
            inner: fixture.store.clone(),
            person,
            key: fixture.key.clone(),
            moment,
            sample: Mutex::new(Some(draft)),
            refusal: Mutex::new(None),
        })
    }

    fn refusing(fixture: &Fixture, error: MemoryStoreError) -> Arc<Self> {
        Arc::new(Self {
            inner: fixture.store.clone(),
            person: PersonId::OWNER,
            key: fixture.key.clone(),
            moment: Moment::BeforeWriting,
            sample: Mutex::new(None),
            refusal: Mutex::new(Some(error)),
        })
    }

    fn at_moment(&self, moment: Moment) {
        if moment != self.moment {
            return;
        }
        if let Some(draft) = self.sample.lock().unwrap().take() {
            self.inner
                .add_signature(&self.key, self.person, draft)
                .unwrap();
        }
    }

    fn added(&self) -> bool {
        self.sample.lock().unwrap().is_none()
    }
}

impl PeopleStore for Interfering {
    fn people(&self) -> MemoryStoreResult<Vec<Person>> {
        self.inner.people()
    }

    fn person(&self, id: PersonId) -> MemoryStoreResult<Person> {
        self.inner.person(id)
    }

    fn people_named(&self, key: &str) -> MemoryStoreResult<Vec<PersonId>> {
        self.inner.people_named(key)
    }

    fn create_person(&self, person: NewPerson) -> MemoryStoreResult<Person> {
        self.inner.create_person(person)
    }

    fn add_name(&self, id: PersonId, name: PersonName) -> MemoryStoreResult<Person> {
        self.inner.add_name(id, name)
    }

    fn rename(&self, id: PersonId, name: PersonName) -> MemoryStoreResult<Person> {
        self.inner.rename(id, name)
    }

    fn mark_mature(&self, id: PersonId) -> MemoryStoreResult<Person> {
        self.inner.mark_mature(id)
    }

    fn delete_person(&self, id: PersonId) -> MemoryStoreResult<()> {
        self.inner.delete_person(id)
    }

    fn merge_people(&self, from: PersonId, into: PersonId) -> MemoryStoreResult<Person> {
        self.inner.merge_people(from, into)
    }

    fn verify_signature_key(&self, key: &SignatureKey) -> MemoryStoreResult<()> {
        self.inner.verify_signature_key(key)
    }

    fn add_signature(
        &self,
        key: &SignatureKey,
        person: PersonId,
        draft: VoiceSignatureDraft,
    ) -> MemoryStoreResult<VoiceSignature> {
        self.inner.add_signature(key, person, draft)
    }

    fn signatures(
        &self,
        key: &SignatureKey,
        model: &SignatureModel,
    ) -> MemoryStoreResult<Vec<VoiceSignature>> {
        let signatures = self.inner.signatures(key, model);
        self.at_moment(Moment::AfterReadingSignatures);
        signatures
    }

    fn remove_signature(&self, id: SignatureId) -> MemoryStoreResult<()> {
        self.inner.remove_signature(id)
    }

    fn reset_voice_signatures(&self) -> MemoryStoreResult<()> {
        self.inner.reset_voice_signatures()
    }

    fn apply_enrolment(
        &self,
        key: &SignatureKey,
        batch: EnrolmentBatch,
    ) -> MemoryStoreResult<Person> {
        self.at_moment(Moment::BeforeWriting);
        if let Some(error) = self.refusal.lock().unwrap().take() {
            return Err(error);
        }
        self.inner.apply_enrolment(key, batch)
    }

    fn signature_source_counts(&self) -> MemoryStoreResult<Vec<(PersonId, SignatureSourceCounts)>> {
        let counts = self.inner.signature_source_counts();
        self.at_moment(Moment::AfterCountingSamples);
        counts
    }
}

async fn run_on(
    fixture: &Fixture,
    store: Arc<dyn PeopleStore>,
    target: FileEnrolmentTarget,
    samples: Vec<f32>,
) -> Result<FileEnrolmentReport, SpeakerIdentityError> {
    fixture
        .enrolment_on(store)
        .run(
            FileEnrolmentRequest {
                target,
                samples,
                at: at(),
                check: false,
            },
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn a_target_who_gained_a_sample_during_the_run_is_refused_as_changed() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);
    let store = Interfering::adding(&fixture, chris, Moment::BeforeWriting);
    let people = fixture.store.people().unwrap();

    let report = run_on(
        &fixture,
        store.clone(),
        FileEnrolmentTarget::Person(chris),
        clip(&[CHRIS; 2]),
    )
    .await
    .unwrap();

    assert!(store.added());
    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 2,
            maturity: Some(PersonMaturity::Mature),
            ..refused_before_audio(Some(chris), EnrolmentRefusal::StoreChanged)
        }
    );
    // Only the live session's sample is there: none from the file.
    assert_eq!(
        fixture.snapshot(),
        (
            people,
            vec![(
                chris,
                SignatureSourceCounts {
                    conversation: 3,
                    file: 0
                }
            )]
        )
    );
}

#[tokio::test]
async fn a_sample_added_while_the_store_is_read_refuses_the_run_as_changed() {
    // Chris holds one refinement of a cap of three and the live sample is a second. A run
    // that counted four samples but judged a voice with one refinement would keep two
    // windows and end with four refinements; whichever of the run's two reads the sample
    // falls between, the run must be refused as changed.
    for moment in [Moment::AfterCountingSamples, Moment::AfterReadingSignatures] {
        let fixture = Fixture::new();
        let chris = fixture.mature("Chris", CHRIS);
        fixture.add(chris, Refinement, CHRIS, model());
        let store = Interfering::adding(&fixture, chris, moment);
        let people = fixture.store.people().unwrap();

        let report = run_on(
            &fixture,
            store.clone(),
            FileEnrolmentTarget::Person(chris),
            clip(&[CHRIS; 2]),
        )
        .await
        .unwrap();

        assert!(store.added(), "{moment:?}");
        assert_eq!(
            report.outcome,
            FileEnrolmentOutcome::Refused(EnrolmentRefusal::StoreChanged),
            "{moment:?}"
        );
        assert_eq!(
            fixture.snapshot(),
            (
                people,
                vec![(
                    chris,
                    SignatureSourceCounts {
                        conversation: 4,
                        file: 0
                    }
                )]
            ),
            "{moment:?}"
        );
        assert_eq!(
            fixture
                .roles(chris)
                .iter()
                .filter(|role| **role == Refinement)
                .count(),
            2,
            "{moment:?}"
        );
    }
}

/// A store error of each kind the run maps, produced by a scratch store.
fn store_error(kind: MemoryStoreErrorKind) -> MemoryStoreError {
    let error = match kind {
        MemoryStoreErrorKind::Conflict => PersonName::new(" ", " ").unwrap_err(),
        MemoryStoreErrorKind::Cancelled => MemoryStoreError::cancelled(),
        MemoryStoreErrorKind::NotFound | MemoryStoreErrorKind::LimitExceeded => {
            let temporary = tempdir().unwrap();
            let scratch =
                SqliteMemoryStore::initialize(temporary.path().join("scratch.sqlite3")).unwrap();
            if kind == MemoryStoreErrorKind::NotFound {
                scratch.person(PersonId::new(99).unwrap()).unwrap_err()
            } else {
                // One person can hold only so many names.
                (0..=MAX_NAMES_PER_PERSON)
                    .find_map(|index| {
                        let name = format!("name{index}");
                        scratch
                            .add_name(PersonId::OWNER, PersonName::new(&name, &name).unwrap())
                            .err()
                    })
                    .unwrap()
            }
        }
        _ => unreachable!("no test needs {kind:?}"),
    };
    assert_eq!(error.kind(), kind);
    error
}

#[tokio::test]
async fn refusals_of_the_write_map_to_the_runs_refusals() {
    use MemoryStoreErrorKind::{Conflict, LimitExceeded, NotFound};
    // (store error, whether the target is new, expected refusal)
    let cases = [
        (Conflict, true, EnrolmentRefusal::NameTaken),
        (Conflict, false, EnrolmentRefusal::StoreChanged),
        (LimitExceeded, true, EnrolmentRefusal::PeopleLimit),
        (LimitExceeded, false, EnrolmentRefusal::NoRoom),
        (NotFound, true, EnrolmentRefusal::UnknownPerson),
        (NotFound, false, EnrolmentRefusal::UnknownPerson),
    ];
    for (kind, new, refusal) in cases {
        let fixture = Fixture::new();
        let chris = fixture.mature("Chris", CHRIS);
        let (target, samples) = if new {
            (new_person("Jack"), clip(&[JACK; 2]))
        } else {
            (FileEnrolmentTarget::Person(chris), clip(&[CHRIS; 2]))
        };
        let before = fixture.snapshot();
        let store = Interfering::refusing(&fixture, store_error(kind));

        let report = run_on(&fixture, store.clone(), target, samples)
            .await
            .unwrap();

        assert_eq!(
            report.outcome,
            FileEnrolmentOutcome::Refused(refusal),
            "{kind:?} new {new}"
        );
        assert_eq!(report.kept, 0);
        assert_eq!(report.stored_speech_ms, 0);
        let person = if new || kind == NotFound {
            None
        } else {
            Some(chris)
        };
        assert_eq!(report.person, person, "{kind:?} new {new}");
        assert!(
            store.refusal.lock().unwrap().is_none(),
            "the write was tried"
        );
        assert_eq!(fixture.snapshot(), before, "{kind:?} new {new}");
    }
}

#[tokio::test]
async fn any_other_store_error_on_the_write_fails_the_run() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    let store = Interfering::refusing(&fixture, store_error(MemoryStoreErrorKind::Cancelled));

    let result = run_on(&fixture, store, new_person("Jack"), clip(&[JACK; 2])).await;

    assert!(
        matches!(
            &result,
            Err(SpeakerIdentityError::Store(error)) if error.kind() == MemoryStoreErrorKind::Cancelled
        ),
        "{result:?}"
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_run_cancelled_while_embedding_stores_nothing() {
    let fixture = Fixture::new();
    *fixture.embedder.cancel_on.lock().unwrap() = Some((2, false));
    let before = fixture.snapshot();

    let result = fixture
        .attempt(new_person("Jack"), clip(&[JACK; 3]), false)
        .await;

    assert!(
        matches!(&result, Err(SpeakerIdentityError::Embedder(_))),
        "{result:?}"
    );
    assert_eq!(fixture.calls(), 2);
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_run_cancelled_after_its_last_embedding_stores_nothing() {
    let fixture = Fixture::new();
    *fixture.embedder.cancel_on.lock().unwrap() = Some((3, true));
    let before = fixture.snapshot();

    let result = fixture
        .attempt(new_person("Jack"), clip(&[JACK; 3]), false)
        .await;

    assert!(
        matches!(&result, Err(SpeakerIdentityError::Cancelled)),
        "{result:?}"
    );
    assert_eq!(fixture.calls(), 3);
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_cancelled_check_run_reports_cancelled_and_not_would_store() {
    let fixture = Fixture::new();
    *fixture.embedder.cancel_on.lock().unwrap() = Some((3, true));
    let before = fixture.snapshot();

    let result = fixture
        .attempt(new_person("Jack"), clip(&[JACK; 3]), true)
        .await;

    assert!(
        matches!(&result, Err(SpeakerIdentityError::Cancelled)),
        "{result:?}"
    );
    assert_eq!(fixture.calls(), 3);
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn a_run_entered_already_cancelled_is_cancelled_and_not_a_refusal() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    // An unknown person would otherwise be refused before any audio is processed.
    let result = fixture
        .enrolment()
        .run(
            FileEnrolmentRequest {
                target: FileEnrolmentTarget::Person(PersonId::new(99).unwrap()),
                samples: clip(&[JACK; 3]),
                at: at(),
                check: false,
            },
            cancellation,
        )
        .await;

    assert!(
        matches!(&result, Err(SpeakerIdentityError::Cancelled)),
        "{result:?}"
    );
    assert_eq!(fixture.calls(), 0);
    assert_eq!(fixture.snapshot(), before);
}

// The embed step on its own.

#[tokio::test]
async fn the_embed_step_gives_each_window_its_voice_and_length() {
    let fixture = Fixture::new();
    let cut = speech_windows(&clip(&[JACK, CHRIS]), policy().min_sample_ms);

    let voices = embed_speech_windows(
        fixture.embedder.as_ref(),
        cut.windows,
        Some(5),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(
        voices,
        [
            WindowVoice {
                embedding: JACK_VOICE.to_vec(),
                speech_ms: 5_000
            },
            WindowVoice {
                embedding: CHRIS_VOICE.to_vec(),
                speech_ms: 5_000
            },
        ]
    );
    assert_eq!(fixture.calls(), 2);
}

#[tokio::test]
async fn the_embed_step_refuses_an_embedding_of_the_wrong_size() {
    let fixture = Fixture::new();

    for (levels, dimension) in [
        // Unlike the store's signatures.
        (vec![FOUR_VALUES], Some(5)),
        // Unlike the clip's first window, with nothing stored.
        (vec![JACK, FOUR_VALUES], None),
    ] {
        let cut = speech_windows(&clip(&levels), policy().min_sample_ms);

        let result = embed_speech_windows(
            fixture.embedder.as_ref(),
            cut.windows,
            dimension,
            &CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(&result, Err(SpeakerIdentityError::Configuration(_))),
            "{levels:?}: {result:?}"
        );
    }
}

// Failures.

#[tokio::test]
async fn an_embedder_failure_fails_the_run_and_stores_nothing() {
    let fixture = Fixture::new();
    fixture.embedder.fail.store(true, Ordering::SeqCst);
    let before = fixture.snapshot();

    let result = fixture
        .attempt(new_person("Jack"), clip(&[JACK; 2]), false)
        .await;

    assert!(
        matches!(
            &result,
            Err(SpeakerIdentityError::Embedder(error)) if error.kind() == RuntimeErrorKind::Adapter
        ),
        "{result:?}"
    );
    assert_eq!(fixture.snapshot(), before);
}

#[tokio::test]
async fn an_unusable_or_wrong_sized_embedding_fails_the_run_and_stores_nothing() {
    // (clip, whether Chris is stored first)
    let cases: [(&[f32], bool); 6] = [
        (&[ZERO], false),
        (&[JACK, ZERO], false),
        (&[NOT_FINITE], false),
        (&[EMPTY], false),
        // The windows differ from each other, with nobody stored to compare against.
        (&[JACK, FOUR_VALUES], false),
        // The windows differ from the stored signatures.
        (&[FOUR_VALUES, FOUR_VALUES], true),
    ];
    for (levels, chris_stored) in cases {
        let fixture = Fixture::new();
        if chris_stored {
            fixture.mature("Chris", CHRIS);
        }
        let before = fixture.snapshot();

        let result = fixture
            .attempt(new_person("Jack"), clip(levels), false)
            .await;

        assert!(
            matches!(
                &result,
                Err(SpeakerIdentityError::Configuration(error))
                    if error.kind() == RuntimeErrorKind::Configuration
            ),
            "{levels:?}: {result:?}"
        );
        assert_eq!(fixture.snapshot(), before, "{levels:?}");
    }
}

#[tokio::test]
async fn an_invalid_share_is_a_configuration_error() {
    let fixture = Fixture::new();
    for share in [0.0, -0.5, 1.5, f32::NAN, f32::INFINITY] {
        let enrolment = FileEnrolment {
            min_kept_share: share,
            ..fixture.enrolment()
        };
        let result = enrolment
            .run(
                FileEnrolmentRequest {
                    target: new_person("Jack"),
                    samples: clip(&[JACK; 2]),
                    at: at(),
                    check: false,
                },
                CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(result, Err(SpeakerIdentityError::Configuration(_))),
            "{share}"
        );
    }
    // So is a minimum of no windows.
    let enrolment = FileEnrolment {
        min_mature_windows: 0,
        ..fixture.enrolment()
    };
    let result = enrolment
        .run(
            FileEnrolmentRequest {
                target: new_person("Jack"),
                samples: clip(&[JACK; 2]),
                at: at(),
                check: false,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(
        result,
        Err(SpeakerIdentityError::Configuration(_))
    ));
    // An invalid policy is refused the same way.
    let enrolment = FileEnrolment {
        policy: IdentityPolicy {
            margin: 2.0,
            ..policy()
        },
        ..fixture.enrolment()
    };
    let result = enrolment
        .run(
            FileEnrolmentRequest {
                target: new_person("Jack"),
                samples: clip(&[JACK; 2]),
                at: at(),
                check: false,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(
        result,
        Err(SpeakerIdentityError::Configuration(_))
    ));
    assert_eq!(fixture.calls(), 0);
    assert_eq!(fixture.store.people().unwrap().len(), 1);
}

// Check mode.

#[tokio::test]
async fn check_mode_reports_what_would_happen_and_stores_no_person_and_no_sample() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);
    let before = fixture.snapshot();

    let new = fixture.check(new_person("Jack"), clip(&[JACK; 3])).await;
    let refinement = fixture
        .check(FileEnrolmentTarget::Person(chris), clip(&[CHRIS; 4]))
        .await;
    let refusal = fixture.check(new_person("Jack"), clip(&[CHRIS; 2])).await;

    assert_eq!(fixture.snapshot(), before);
    assert_eq!(
        refusal.outcome,
        FileEnrolmentOutcome::Refused(EnrolmentRefusal::MatchesAnotherPerson(chris))
    );

    // The same runs without the check store what the check reported.
    let stored_new = fixture.run(new_person("Jack"), clip(&[JACK; 3])).await;
    let stored_refinement = fixture
        .run(FileEnrolmentTarget::Person(chris), clip(&[CHRIS; 4]))
        .await;
    assert_eq!(
        new,
        FileEnrolmentReport {
            person: None,
            outcome: FileEnrolmentOutcome::WouldStore,
            ..stored_new.clone()
        }
    );
    assert_eq!(stored_new.maturity, Some(PersonMaturity::Mature));
    assert_eq!(
        refinement,
        FileEnrolmentReport {
            outcome: FileEnrolmentOutcome::WouldStore,
            ..stored_refinement.clone()
        }
    );
    assert_eq!(stored_refinement.kept, 3);
}

// Limits.

#[tokio::test]
async fn a_long_clip_stops_at_the_sample_limit_and_leaves_refinement_room() {
    let fixture = Fixture::new();

    let report = fixture.run(new_person("Jack"), clip(&[JACK; 70])).await;

    let jack = only_person_named(&fixture, "jack");
    let room = MAX_SIGNATURES_PER_PERSON - policy().refinement_cap;
    assert_eq!(room, 61);
    assert_eq!(
        report,
        FileEnrolmentReport {
            windows: 70,
            over_limit: 70 - room,
            ..stored(jack, room, PersonMaturity::Mature)
        }
    );
    assert_eq!(fixture.samples(jack).len(), room);

    // The refinement room is left: a later file refines up to the cap.
    let later = fixture
        .run(FileEnrolmentTarget::Person(jack), clip(&[JACK; 5]))
        .await;
    assert_eq!(later.kept, 3);
    assert_eq!(fixture.samples(jack).len(), MAX_SIGNATURES_PER_PERSON);
}

// A possible duplicate.

#[tokio::test]
async fn a_new_person_whose_clip_resembles_a_known_person_is_marked_for_review_and_the_report_names_them(
) {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);

    let report = fixture
        .run(new_person("Jack"), clip(&[LIKE_CHRIS; 2]))
        .await;

    let jack = only_person_named(&fixture, "jack");
    assert_eq!(
        report,
        FileEnrolmentReport {
            resembles: Some(chris),
            ..stored(jack, 2, PersonMaturity::Provisional)
        }
    );
    assert!(fixture.store.person(jack).unwrap().needs_review());
}

#[tokio::test]
async fn the_owners_clip_that_resembles_a_known_person_is_refused_and_names_them() {
    for target in [
        FileEnrolmentTarget::Owner,
        FileEnrolmentTarget::Person(PersonId::OWNER),
    ] {
        let fixture = Fixture::new();
        let chris = fixture.mature("Chris", CHRIS);
        let before = fixture.snapshot();

        let report = fixture.run(target.clone(), clip(&[LIKE_CHRIS; 2])).await;

        assert_eq!(
            report,
            FileEnrolmentReport {
                windows: 2,
                maturity: Some(PersonMaturity::Provisional),
                resembles: Some(chris),
                ..refused_before_audio(
                    Some(PersonId::OWNER),
                    EnrolmentRefusal::MatchesAnotherPerson(chris)
                )
            },
            "{target:?}"
        );
        assert_eq!(fixture.snapshot(), before, "{target:?}");
    }
}

#[tokio::test]
async fn a_new_person_whose_clip_resembles_nobody_is_not_marked_for_review() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);

    let report = fixture.run(new_person("Jack"), clip(&[JACK; 2])).await;

    let jack = only_person_named(&fixture, "jack");
    assert_eq!(report.resembles, None);
    assert!(!fixture.store.person(jack).unwrap().needs_review());
}

#[tokio::test]
async fn stored_samples_carry_the_runs_identifier() {
    let fixture = Fixture::new();
    let chris = fixture.mature("Chris", CHRIS);

    fixture.run(new_person("Jack"), clip(&[JACK; 3])).await;

    let jack = only_person_named(&fixture, "jack");
    let run = SignatureSource::File(EnrolmentRunId::new(1_700_000_000_000));
    let samples = fixture.samples(jack);
    assert_eq!(samples.len(), 3);
    assert!(samples
        .iter()
        .all(|sample| sample.source() == run && sample.created_at() == at()));
    assert!(fixture
        .samples(chris)
        .iter()
        .all(|sample| matches!(sample.source(), SignatureSource::Conversation(_))));
}

// Through the identity engine, in a session started after the run.

fn session(fixture: &Fixture) -> SpeakerIdentitySession {
    SpeakerIdentitySession::start(
        fixture.store.clone(),
        fixture.key.clone(),
        model(),
        policy(),
        SessionId::new(7),
    )
    .unwrap()
}

fn turn(claim: Option<&str>, embedding: [f32; 5]) -> VoiceTurn {
    VoiceTurn {
        transcript: "hello there".to_owned(),
        claimed_name: claim.map(str::to_owned),
        embedding: Some(embedding.to_vec()),
        speech_ms: 4_000,
        single_segment: true,
        playback_overlap: false,
        barge_in: false,
        at: at(),
    }
}

fn jack_label(jack: PersonId, confirmed: bool) -> SpeakerLabel {
    SpeakerLabel {
        speaker: Speaker::Person {
            person: jack,
            name: Some("Jack".to_owned()),
        },
        confirmed,
    }
}

async fn enrolled_jack(fixture: &Fixture, windows: usize) -> PersonId {
    fixture
        .run(new_person("Jack"), clip(&vec![JACK; windows]))
        .await;
    only_person_named(fixture, "jack")
}

#[tokio::test]
async fn a_mature_file_enrolled_person_is_identified_with_confidence_without_a_claim() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let jack = enrolled_jack(&fixture, 3).await;

    let identity = session(&fixture).observe(turn(None, JACK_VOICE)).unwrap();

    assert_eq!(identity.label, jack_label(jack, true));
    assert_eq!(identity.question, None);
    assert_eq!(identity.memory_subject, Some(jack));
}

#[tokio::test]
async fn their_own_name_claim_is_confirmed() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let jack = enrolled_jack(&fixture, 3).await;

    let identity = session(&fixture)
        .observe(turn(Some("Jack"), JACK_VOICE))
        .unwrap();

    assert_eq!(identity.label, jack_label(jack, true));
    assert_eq!(identity.claim, Some(ClaimOutcome::Confirmed));
}

#[tokio::test]
async fn their_claim_to_another_mature_persons_name_is_denied() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let jack = enrolled_jack(&fixture, 3).await;

    let identity = session(&fixture)
        .observe(turn(Some("Chris"), JACK_VOICE))
        .unwrap();

    assert_eq!(identity.label, jack_label(jack, true));
    assert_eq!(
        identity.claim,
        Some(ClaimOutcome::Denied {
            claimed_name: "Chris".to_owned()
        })
    );
}

#[tokio::test]
async fn a_provisional_file_enrolled_person_is_asked() {
    let fixture = Fixture::new();
    fixture.mature("Chris", CHRIS);
    let jack = enrolled_jack(&fixture, 2).await;

    let identity = session(&fixture).observe(turn(None, JACK_VOICE)).unwrap();

    assert_eq!(identity.label, jack_label(jack, false));
    assert_eq!(
        identity.question,
        Some(IdentityQuestion::IsThisPerson {
            person: jack,
            name: "Jack".to_owned()
        })
    );
    assert_eq!(identity.memory_subject, None);
}
