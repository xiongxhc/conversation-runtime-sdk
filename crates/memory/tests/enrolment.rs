use conversation_memory::{
    EnrolmentBatch, EnrolmentRunId, EnrolmentSubject, MemoryStoreErrorKind, NewPerson, PeopleStore,
    PersonMaturity, PersonName, SignatureKey, SignatureModel, SignatureRole, SignatureSource,
    SignatureSourceCounts, SqliteMemoryStore, VoiceSignatureDraft, MAX_PEOPLE,
    MAX_SIGNATURES_PER_PERSON,
};
use conversation_protocol::{PersonId, SessionId, UnixTimestampMillis};
use tempfile::{tempdir, TempDir};

const RUN: SignatureSource = SignatureSource::File(EnrolmentRunId::new(1_700_000_000_000));

fn timestamp(value: i64) -> UnixTimestampMillis {
    UnixTimestampMillis::new(value).unwrap()
}

fn key_a() -> SignatureKey {
    SignatureKey::from_hex(&"11".repeat(32)).unwrap()
}

fn key_b() -> SignatureKey {
    SignatureKey::from_hex(&"22".repeat(32)).unwrap()
}

fn model(id: &str) -> SignatureModel {
    SignatureModel::new(id, "1").unwrap()
}

fn ecapa() -> SignatureModel {
    model("ecapa")
}

fn sample_of(model: SignatureModel, source: SignatureSource, value: f32) -> VoiceSignatureDraft {
    VoiceSignatureDraft::new(
        model,
        SignatureRole::Enrolment,
        vec![value, 0.5],
        1_800,
        timestamp(1_000),
        source,
    )
    .unwrap()
}

fn file_sample(value: f32) -> VoiceSignatureDraft {
    sample_of(ecapa(), RUN, value)
}

fn conversation_sample(value: f32) -> VoiceSignatureDraft {
    sample_of(
        ecapa(),
        SignatureSource::Conversation(SessionId::new(7)),
        value,
    )
}

fn file_samples(count: usize) -> Vec<VoiceSignatureDraft> {
    (0..count).map(|index| file_sample(index as f32)).collect()
}

fn store() -> (TempDir, SqliteMemoryStore) {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("runtime.sqlite3");
    let store = SqliteMemoryStore::initialize(&database).unwrap();
    (temporary, store)
}

fn new_person(display: &str) -> NewPerson {
    NewPerson::new(
        PersonName::new(display, display.to_lowercase()).unwrap(),
        false,
        timestamp(1_000),
    )
}

fn person(store: &SqliteMemoryStore, display: &str) -> PersonId {
    store.create_person(new_person(display)).unwrap().id()
}

fn new_batch(display: &str, samples: Vec<VoiceSignatureDraft>) -> EnrolmentBatch {
    EnrolmentBatch {
        subject: EnrolmentSubject::New(new_person(display)),
        samples,
        mark_mature: false,
        mark_for_review: false,
    }
}

fn existing_batch(
    person: PersonId,
    expected_signatures: usize,
    expected_maturity: PersonMaturity,
    samples: Vec<VoiceSignatureDraft>,
) -> EnrolmentBatch {
    EnrolmentBatch {
        subject: EnrolmentSubject::Existing {
            person,
            expected_signatures,
            expected_maturity,
        },
        samples,
        mark_mature: false,
        mark_for_review: false,
    }
}

fn embeddings(store: &SqliteMemoryStore, model: &SignatureModel) -> Vec<(PersonId, Vec<f32>)> {
    store
        .signatures(&key_a(), model)
        .unwrap()
        .iter()
        .map(|signature| (signature.person(), signature.embedding().to_vec()))
        .collect()
}

/// Applies the batch, expects the refusal, and checks that people and samples are
/// exactly as they were before.
fn assert_refused(
    store: &SqliteMemoryStore,
    key: &SignatureKey,
    batch: EnrolmentBatch,
    kind: MemoryStoreErrorKind,
) {
    let people = store.people().unwrap();
    let counts = store.signature_source_counts().unwrap();
    assert_eq!(store.apply_enrolment(key, batch).unwrap_err().kind(), kind);
    assert_eq!(store.people().unwrap(), people);
    assert_eq!(store.signature_source_counts().unwrap(), counts);
}

#[test]
fn a_new_person_and_all_their_samples_appear_together() {
    let (_temporary, store) = store();

    let jack = store
        .apply_enrolment(&key_a(), new_batch("Jack", file_samples(3)))
        .unwrap();

    assert_eq!(jack.display_name(), Some("Jack"));
    assert_eq!(jack.maturity(), PersonMaturity::Provisional);
    assert!(!jack.is_owner());
    assert!(!jack.needs_review());
    assert_eq!(store.person(jack.id()).unwrap(), jack);
    assert_eq!(store.people_named("jack").unwrap(), vec![jack.id()]);
    let stored = store.signatures(&key_a(), &ecapa()).unwrap();
    assert_eq!(
        stored
            .iter()
            .map(|signature| (signature.person(), signature.embedding()[0]))
            .collect::<Vec<_>>(),
        vec![(jack.id(), 0.0), (jack.id(), 1.0), (jack.id(), 2.0)]
    );
    assert!(stored.iter().all(|signature| signature.source() == RUN));
}

#[test]
fn a_new_person_is_created_with_the_review_flag_as_given() {
    let (_temporary, store) = store();
    let batch = EnrolmentBatch {
        subject: EnrolmentSubject::New(NewPerson::new(
            PersonName::new("Jack", "jack").unwrap(),
            true,
            timestamp(1_000),
        )),
        samples: file_samples(1),
        mark_mature: false,
        mark_for_review: false,
    };

    let jack = store.apply_enrolment(&key_a(), batch).unwrap();

    assert!(jack.needs_review());
}

#[test]
fn mark_mature_is_applied_in_the_same_write() {
    let (_temporary, store) = store();
    let mut batch = new_batch("Jack", file_samples(2));
    batch.mark_mature = true;

    let jack = store.apply_enrolment(&key_a(), batch).unwrap();

    assert_eq!(jack.maturity(), PersonMaturity::Mature);
    assert_eq!(
        store.person(jack.id()).unwrap().maturity(),
        PersonMaturity::Mature
    );
    let unchanged = store
        .apply_enrolment(
            &key_a(),
            existing_batch(jack.id(), 2, PersonMaturity::Mature, file_samples(1)),
        )
        .unwrap();
    assert_eq!(unchanged.maturity(), PersonMaturity::Mature);
}

#[test]
fn an_existing_person_gains_the_samples_and_keeps_their_names() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_name(jack, PersonName::new("Jacky", "jacky").unwrap())
        .unwrap();
    store
        .add_signature(&key_a(), jack, conversation_sample(9.0))
        .unwrap();
    let before = store.person(jack).unwrap();

    let after = store
        .apply_enrolment(
            &key_a(),
            existing_batch(jack, 1, PersonMaturity::Provisional, file_samples(2)),
        )
        .unwrap();

    assert_eq!(after, before);
    assert_eq!(
        embeddings(&store, &ecapa()),
        vec![
            (jack, vec![9.0, 0.5]),
            (jack, vec![0.0, 0.5]),
            (jack, vec![1.0, 0.5])
        ]
    );
    assert_eq!(store.people().unwrap().len(), 2);
}

#[test]
fn an_empty_batch_is_refused() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");

    assert_refused(
        &store,
        &key_a(),
        new_batch("Chris", Vec::new()),
        MemoryStoreErrorKind::Conflict,
    );
    assert_refused(
        &store,
        &key_a(),
        existing_batch(jack, 0, PersonMaturity::Provisional, Vec::new()),
        MemoryStoreErrorKind::Conflict,
    );
}

#[test]
fn a_new_name_held_by_anyone_as_a_name_or_an_alias_is_refused() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_name(jack, PersonName::new("Chris", "chris").unwrap())
        .unwrap();

    for held in ["Jack", "Chris"] {
        assert_refused(
            &store,
            &key_a(),
            new_batch(held, file_samples(1)),
            MemoryStoreErrorKind::Conflict,
        );
    }
}

#[test]
fn a_namesake_is_created_beside_the_person_who_holds_the_name() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    let batch = EnrolmentBatch {
        subject: EnrolmentSubject::NewNamesake(new_person("Jack")),
        samples: file_samples(1),
        mark_mature: false,
        mark_for_review: false,
    };

    let second = store.apply_enrolment(&key_a(), batch).unwrap();

    assert_eq!(store.people_named("jack").unwrap(), vec![jack, second.id()]);
}

#[test]
fn a_new_person_in_a_full_store_is_refused() {
    let (_temporary, store) = store();
    for index in 1..MAX_PEOPLE {
        store
            .create_person(NewPerson::new(
                PersonName::new("Guest", format!("guest-{index}")).unwrap(),
                false,
                timestamp(1_000),
            ))
            .unwrap();
    }

    assert_refused(
        &store,
        &key_a(),
        new_batch("Jack", file_samples(1)),
        MemoryStoreErrorKind::LimitExceeded,
    );
}

#[test]
fn an_unknown_existing_person_is_not_found() {
    let (_temporary, store) = store();

    assert_refused(
        &store,
        &key_a(),
        existing_batch(
            PersonId::new(42).unwrap(),
            0,
            PersonMaturity::Provisional,
            file_samples(1),
        ),
        MemoryStoreErrorKind::NotFound,
    );
}

#[test]
fn an_existing_person_whose_maturity_differs_from_the_expected_is_refused() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store.mark_mature(jack).unwrap();

    assert_refused(
        &store,
        &key_a(),
        existing_batch(jack, 0, PersonMaturity::Provisional, file_samples(1)),
        MemoryStoreErrorKind::Conflict,
    );
}

#[test]
fn a_target_that_gained_a_sample_since_it_was_read_is_refused() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_signature(&key_a(), jack, conversation_sample(1.0))
        .unwrap();
    store
        .add_signature(&key_a(), jack, conversation_sample(2.0))
        .unwrap();

    assert_refused(
        &store,
        &key_a(),
        existing_batch(jack, 1, PersonMaturity::Provisional, file_samples(1)),
        MemoryStoreErrorKind::Conflict,
    );
}

#[test]
fn more_samples_than_a_person_may_hold_are_refused() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_signature(&key_a(), jack, conversation_sample(1.0))
        .unwrap();

    assert_refused(
        &store,
        &key_a(),
        new_batch("Chris", file_samples(MAX_SIGNATURES_PER_PERSON + 1)),
        MemoryStoreErrorKind::LimitExceeded,
    );
    assert_refused(
        &store,
        &key_a(),
        existing_batch(
            jack,
            1,
            PersonMaturity::Provisional,
            file_samples(MAX_SIGNATURES_PER_PERSON),
        ),
        MemoryStoreErrorKind::LimitExceeded,
    );
    store
        .apply_enrolment(
            &key_a(),
            existing_batch(
                jack,
                1,
                PersonMaturity::Provisional,
                file_samples(MAX_SIGNATURES_PER_PERSON - 1),
            ),
        )
        .unwrap();
}

#[test]
fn the_sample_limit_bounds_samples_of_one_model() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    for index in 0..MAX_SIGNATURES_PER_PERSON - 1 {
        store
            .add_signature(&key_a(), jack, conversation_sample(index as f32))
            .unwrap();
    }
    let eres2net = |count: usize| -> Vec<VoiceSignatureDraft> {
        (0..count)
            .map(|index| sample_of(model("eres2net"), RUN, index as f32))
            .collect()
    };

    store
        .apply_enrolment(
            &key_a(),
            existing_batch(
                jack,
                MAX_SIGNATURES_PER_PERSON - 1,
                PersonMaturity::Provisional,
                eres2net(2),
            ),
        )
        .unwrap();
    assert_eq!(embeddings(&store, &model("eres2net")).len(), 2);

    store
        .add_signature(&key_a(), jack, conversation_sample(99.0))
        .unwrap();
    let held = MAX_SIGNATURES_PER_PERSON + 2;
    assert_refused(
        &store,
        &key_a(),
        existing_batch(jack, held, PersonMaturity::Provisional, file_samples(1)),
        MemoryStoreErrorKind::LimitExceeded,
    );
    // One model over the limit refuses the whole batch, whatever else it carries.
    let mut mixed = eres2net(1);
    mixed.push(file_sample(100.0));
    assert_refused(
        &store,
        &key_a(),
        existing_batch(jack, held, PersonMaturity::Provisional, mixed),
        MemoryStoreErrorKind::LimitExceeded,
    );
    assert_eq!(
        embeddings(&store, &ecapa()).len(),
        MAX_SIGNATURES_PER_PERSON
    );

    store
        .apply_enrolment(
            &key_a(),
            existing_batch(
                jack,
                held,
                PersonMaturity::Provisional,
                eres2net(MAX_SIGNATURES_PER_PERSON - 2),
            ),
        )
        .unwrap();
    assert_eq!(
        embeddings(&store, &ecapa()).len(),
        MAX_SIGNATURES_PER_PERSON
    );
    assert_eq!(
        embeddings(&store, &model("eres2net")).len(),
        MAX_SIGNATURES_PER_PERSON
    );
}

#[test]
fn an_existing_person_is_marked_for_review_in_the_same_write() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_signature(&key_a(), jack, conversation_sample(9.0))
        .unwrap();
    store.mark_mature(jack).unwrap();

    let mut stale = existing_batch(jack, 0, PersonMaturity::Mature, file_samples(1));
    stale.mark_for_review = true;
    assert_refused(&store, &key_a(), stale, MemoryStoreErrorKind::Conflict);
    assert!(!store.person(jack).unwrap().needs_review());

    let mut batch = existing_batch(jack, 1, PersonMaturity::Mature, file_samples(2));
    batch.mark_for_review = true;
    let after = store.apply_enrolment(&key_a(), batch).unwrap();

    assert!(after.needs_review());
    assert_eq!(after.maturity(), PersonMaturity::Mature);
    assert_eq!(store.person(jack).unwrap(), after);
    assert_eq!(embeddings(&store, &ecapa()).len(), 3);
}

#[test]
fn marking_the_owner_for_review_is_refused_and_stores_nothing() {
    let (_temporary, store) = store();
    let owner = store.person(PersonId::OWNER).unwrap();
    let mut batch = existing_batch(PersonId::OWNER, 0, owner.maturity(), file_samples(1));
    batch.mark_for_review = true;

    assert_refused(&store, &key_a(), batch, MemoryStoreErrorKind::Conflict);

    assert!(!store.person(PersonId::OWNER).unwrap().needs_review());
    assert!(store.signature_source_counts().unwrap().is_empty());
}

#[test]
fn the_expected_count_includes_samples_of_every_model() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_signature(&key_a(), jack, conversation_sample(1.0))
        .unwrap();
    store
        .add_signature(
            &key_a(),
            jack,
            sample_of(
                model("eres2net"),
                SignatureSource::Conversation(SessionId::new(7)),
                2.0,
            ),
        )
        .unwrap();

    assert_refused(
        &store,
        &key_a(),
        existing_batch(jack, 1, PersonMaturity::Provisional, file_samples(1)),
        MemoryStoreErrorKind::Conflict,
    );
    store
        .apply_enrolment(
            &key_a(),
            existing_batch(jack, 2, PersonMaturity::Provisional, file_samples(1)),
        )
        .unwrap();
}

#[test]
fn a_refused_batch_stores_no_person_and_no_sample() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    store
        .add_signature(&key_a(), jack, conversation_sample(1.0))
        .unwrap();
    let refusals = [
        (
            new_batch("Chris", Vec::new()),
            key_a(),
            MemoryStoreErrorKind::Conflict,
        ),
        (
            new_batch("Jack", file_samples(1)),
            key_a(),
            MemoryStoreErrorKind::Conflict,
        ),
        (
            existing_batch(
                PersonId::new(42).unwrap(),
                0,
                PersonMaturity::Provisional,
                file_samples(1),
            ),
            key_a(),
            MemoryStoreErrorKind::NotFound,
        ),
        (
            existing_batch(jack, 0, PersonMaturity::Provisional, file_samples(1)),
            key_a(),
            MemoryStoreErrorKind::Conflict,
        ),
        (
            existing_batch(jack, 1, PersonMaturity::Mature, file_samples(1)),
            key_a(),
            MemoryStoreErrorKind::Conflict,
        ),
        (
            new_batch("Chris", file_samples(MAX_SIGNATURES_PER_PERSON + 1)),
            key_a(),
            MemoryStoreErrorKind::LimitExceeded,
        ),
        (
            new_batch("Chris", file_samples(1)),
            key_b(),
            MemoryStoreErrorKind::KeyMismatch,
        ),
    ];

    for (batch, key, kind) in refusals {
        assert_refused(&store, &key, batch, kind);
    }
    assert!(store.people_named("chris").unwrap().is_empty());
    assert_eq!(embeddings(&store, &ecapa()), vec![(jack, vec![1.0, 0.5])]);
}

#[test]
fn a_refused_first_enrolment_does_not_bind_the_key() {
    let (_temporary, store) = store();

    assert_refused(
        &store,
        &key_a(),
        new_batch("Jack", file_samples(MAX_SIGNATURES_PER_PERSON + 1)),
        MemoryStoreErrorKind::LimitExceeded,
    );

    store.verify_signature_key(&key_b()).unwrap();
}

#[test]
fn a_failure_part_way_through_the_samples_stores_no_person_and_no_sample() {
    let (_temporary, store) = store();
    // A run identifier beyond SQLite's integer range fails while the third sample is
    // written, after the person and the first two samples were inserted.
    let unstorable = SignatureSource::File(EnrolmentRunId::new(u64::MAX));
    let batch = new_batch(
        "Jack",
        vec![
            file_sample(0.0),
            file_sample(1.0),
            sample_of(ecapa(), unstorable, 2.0),
        ],
    );

    assert_refused(&store, &key_a(), batch, MemoryStoreErrorKind::Conflict);

    assert!(store.people_named("jack").unwrap().is_empty());
    assert_eq!(store.people().unwrap().len(), 1);
    assert!(store.signature_source_counts().unwrap().is_empty());
    store.verify_signature_key(&key_b()).unwrap();
}

#[test]
fn a_refused_batch_that_would_mark_mature_leaves_the_person_provisional() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    let mut batch = existing_batch(
        jack,
        0,
        PersonMaturity::Provisional,
        file_samples(MAX_SIGNATURES_PER_PERSON + 1),
    );
    batch.mark_mature = true;

    assert_refused(&store, &key_a(), batch, MemoryStoreErrorKind::LimitExceeded);

    assert_eq!(
        store.person(jack).unwrap().maturity(),
        PersonMaturity::Provisional
    );
}

#[test]
fn counts_split_samples_by_source_across_models() {
    let (_temporary, store) = store();
    let jack = person(&store, "Jack");
    let chris = person(&store, "Chris");
    person(&store, "Nobody");
    store
        .add_signature(&key_a(), jack, conversation_sample(1.0))
        .unwrap();
    store
        .add_signature(
            &key_a(),
            jack,
            sample_of(
                model("eres2net"),
                SignatureSource::Conversation(SessionId::new(8)),
                2.0,
            ),
        )
        .unwrap();
    store
        .add_signature(&key_a(), jack, sample_of(model("eres2net"), RUN, 3.0))
        .unwrap();
    store
        .apply_enrolment(
            &key_a(),
            existing_batch(chris, 0, PersonMaturity::Provisional, file_samples(2)),
        )
        .unwrap();
    store
        .add_signature(&key_a(), PersonId::OWNER, conversation_sample(4.0))
        .unwrap();

    assert_eq!(
        store.signature_source_counts().unwrap(),
        vec![
            (
                PersonId::OWNER,
                SignatureSourceCounts {
                    conversation: 1,
                    file: 0
                }
            ),
            (
                jack,
                SignatureSourceCounts {
                    conversation: 2,
                    file: 1
                }
            ),
            (
                chris,
                SignatureSourceCounts {
                    conversation: 0,
                    file: 2
                }
            ),
        ]
    );
}

#[test]
fn the_first_enrolment_binds_the_key_and_a_different_key_is_refused() {
    let (_temporary, store) = store();

    let jack = store
        .apply_enrolment(&key_a(), new_batch("Jack", file_samples(1)))
        .unwrap();

    assert_eq!(
        store.verify_signature_key(&key_b()).unwrap_err().kind(),
        MemoryStoreErrorKind::KeyMismatch
    );
    assert_refused(
        &store,
        &key_b(),
        existing_batch(jack.id(), 1, PersonMaturity::Provisional, file_samples(1)),
        MemoryStoreErrorKind::KeyMismatch,
    );
    assert_refused(
        &store,
        &key_b(),
        new_batch("Chris", file_samples(1)),
        MemoryStoreErrorKind::KeyMismatch,
    );
}
