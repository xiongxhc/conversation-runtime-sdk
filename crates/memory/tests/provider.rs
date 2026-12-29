use std::sync::Arc;

use conversation_memory::{
    MemoryClock, MemoryContextProvider, MemoryStore, MemoryStoreErrorKind,
    SqliteMemoryContextProvider, SqliteMemoryStore,
};
use conversation_protocol::{
    ExecutionLocation, MemoryConfidence, MemoryContextItem, MemoryDraft, MemoryKind,
    MemoryProvenance, MemoryProvenanceKind, MemoryRetention, TurnId, UnixTimestampMillis,
};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn timestamp(value: i64) -> UnixTimestampMillis {
    UnixTimestampMillis::new(value).unwrap()
}

struct FixedClock(UnixTimestampMillis);

impl MemoryClock for FixedClock {
    fn now(&self) -> conversation_memory::MemoryStoreResult<UnixTimestampMillis> {
        Ok(self.0)
    }
}

#[tokio::test]
async fn sqlite_provider_runs_bounded_retrieval_on_an_async_boundary() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("runtime.sqlite3");
    let store = SqliteMemoryStore::initialize(&database).unwrap();
    let record = store
        .create(
            MemoryDraft::new(
                MemoryKind::Semantic,
                "Local project context",
                MemoryProvenance::new(
                    MemoryProvenanceKind::UserProvided,
                    "settings",
                    timestamp(1_000),
                    "local-user",
                    None,
                )
                .unwrap(),
                MemoryConfidence::new(900).unwrap(),
                timestamp(1_000),
                MemoryRetention::UntilDeleted,
            )
            .unwrap(),
        )
        .unwrap();
    let provider = SqliteMemoryContextProvider::new(store, Arc::new(FixedClock(timestamp(2_000))));

    assert_eq!(provider.execution_location(), ExecutionLocation::Local);
    let retrieval = provider
        .retrieve(
            TurnId::new(4),
            "local project".to_owned(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(retrieval.items().len(), 1);
    assert_eq!(retrieval.items()[0].memory_id(), record.id());
    assert_eq!(retrieval.trace().turn_id(), TurnId::new(4));
}

#[tokio::test]
async fn sqlite_provider_waits_for_cancelled_retrieval_cleanup() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("runtime.sqlite3");
    let store = SqliteMemoryStore::initialize(&database).unwrap();
    let provider = SqliteMemoryContextProvider::new(store, Arc::new(FixedClock(timestamp(2_000))));
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let error = provider
        .retrieve(
            TurnId::new(5),
            "private query".to_owned(),
            None,
            cancellation,
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind(), MemoryStoreErrorKind::Cancelled);

    let connection = rusqlite::Connection::open(&database).unwrap();
    let traces: i64 = connection
        .query_row("SELECT count(*) FROM retrieval_traces", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(traces, 0);
}

#[tokio::test]
async fn provider_scopes_retrieval_to_one_subject() {
    use conversation_memory::{NewPerson, PeopleStore, PersonName};
    use conversation_protocol::PersonId;
    let temporary = tempdir().unwrap();
    let store = SqliteMemoryStore::initialize(temporary.path().join("runtime.sqlite3")).unwrap();
    let jack = store
        .create_person(NewPerson::new(
            PersonName::new("Jack", "jack").unwrap(),
            false,
            timestamp(1_000),
        ))
        .unwrap()
        .id();
    let draft_of = |kind, retention, content: &str, subject: PersonId| {
        MemoryDraft::new(
            kind,
            content,
            MemoryProvenance::new(
                MemoryProvenanceKind::UserProvided,
                "settings",
                timestamp(900),
                "local-user",
                None,
            )
            .unwrap(),
            MemoryConfidence::new(900).unwrap(),
            timestamp(1_000),
            retention,
        )
        .unwrap()
        .with_subject(subject)
    };
    let draft = |content, subject| {
        draft_of(
            MemoryKind::Semantic,
            MemoryRetention::UntilDeleted,
            content,
            subject,
        )
    };
    store.create(draft("tea at noon", PersonId::OWNER)).unwrap();
    let jacks = store.create(draft("tea with lemon", jack)).unwrap();
    let working = MemoryRetention::working(timestamp(3_000));
    store
        .create(draft_of(
            MemoryKind::Working,
            working,
            "is on the phone",
            jack,
        ))
        .unwrap();
    let provider = SqliteMemoryContextProvider::new(store, Arc::new(FixedClock(timestamp(2_000))));

    let scoped = provider
        .retrieve(
            TurnId::new(6),
            "tea".to_owned(),
            Some(jack),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let everyone = provider
        .retrieve(
            TurnId::new(7),
            "tea".to_owned(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(scoped.items()[0].memory_id(), jacks.id());
    let contents = |items: &[MemoryContextItem]| {
        items
            .iter()
            .map(|item| item.content().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        contents(scoped.items()),
        ["tea with lemon", "is on the phone"]
    );
    assert_eq!(
        contents(everyone.items()),
        ["tea with lemon", "tea at noon"]
    );

    // A greeting shares no word with any of it, and finds only general facts: the owner's when
    // nobody said who is speaking.
    for (subject, found, left_out) in [
        (None, &["tea at noon"][..], 2),
        (Some(jack), &["is on the phone", "tea with lemon"][..], 0),
    ] {
        let greeting = provider
            .retrieve(
                TurnId::new(8),
                "hello there".to_owned(),
                subject,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(contents(greeting.items()), found);
        assert_eq!(greeting.trace().exclusions().by_relevance(), left_out);
    }
}
