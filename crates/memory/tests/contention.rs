use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use conversation_memory::{MemoryStore, MemoryStoreErrorKind, SqliteMemoryStore};
use conversation_protocol::{
    MemoryConfidence, MemoryDraft, MemoryKind, MemoryProvenance, MemoryProvenanceKind,
    MemoryRetention, UnixTimestampMillis,
};
use rusqlite::Connection;
use tempfile::tempdir;

fn timestamp(value: i64) -> UnixTimestampMillis {
    UnixTimestampMillis::new(value).unwrap()
}

fn draft(content: &str) -> MemoryDraft {
    MemoryDraft::new(
        MemoryKind::Semantic,
        content,
        MemoryProvenance::new(
            MemoryProvenanceKind::UserProvided,
            "contention-test",
            timestamp(1_000),
            "local-user",
            None,
        )
        .unwrap(),
        MemoryConfidence::new(900).unwrap(),
        timestamp(1_000),
        MemoryRetention::UntilDeleted,
    )
    .unwrap()
}

/// Takes the write lock the moment it is free and holds it past the store's busy timeout,
/// over and over until stopped.
fn hold_the_write_lock(database: &Path, stop: &AtomicBool) {
    let connection = Connection::open(database).unwrap();
    connection.busy_timeout(Duration::ZERO).unwrap();
    while !stop.load(Ordering::SeqCst) {
        if connection.execute_batch("BEGIN IMMEDIATE").is_ok() {
            thread::sleep(Duration::from_millis(300));
            connection.execute_batch("ROLLBACK").unwrap();
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Another process may take the write lock between a change's commit and the read of its
/// result. A change that was stored must never be reported as `Busy`.
#[test]
fn a_change_reported_as_busy_was_not_stored() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("runtime.sqlite3");
    let store = SqliteMemoryStore::initialize(&database).unwrap();
    let pinned = store.create(draft("pinned")).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (database, stop) = (database.clone(), Arc::clone(&stop));
        thread::spawn(move || hold_the_write_lock(&database, &stop))
    };

    let mut created = 1;
    let mut revision = pinned.revision();
    for attempt in 0..40 {
        match store.create(draft(&format!("fact {attempt}"))) {
            Ok(_) => created += 1,
            Err(error) => {
                assert_eq!(error.kind(), MemoryStoreErrorKind::Busy)
            }
        }
        match store.set_pinned(
            pinned.id(),
            revision,
            revision % 2 == 1,
            timestamp(2_000 + attempt),
        ) {
            Ok(record) => revision = record.revision(),
            Err(error) => {
                assert_eq!(error.kind(), MemoryStoreErrorKind::Busy)
            }
        }
    }
    stop.store(true, Ordering::SeqCst);
    writer.join().unwrap();

    let records = store.list(timestamp(3_000)).unwrap();
    assert_eq!(records.len(), created);
    assert_eq!(records[0].revision(), revision);
}
