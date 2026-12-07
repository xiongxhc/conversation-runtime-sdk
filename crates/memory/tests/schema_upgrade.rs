use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;

use conversation_memory::{
    MemoryStore, MemoryStoreErrorKind, PeopleStore, SignatureKey, SignatureModel, SignatureSource,
    SqliteMemoryStore,
};
use conversation_protocol::{
    MemoryConfidence, MemoryDraft, MemoryKind, MemoryProvenance, MemoryProvenanceKind,
    MemoryRetention, SessionId, UnixTimestampMillis,
};
use rusqlite::types::Value;
use rusqlite::Connection;
use tempfile::{tempdir, TempDir};

const MEMORY_COLUMNS: &str = concat!(
    "id, kind, state, content, confidence, created_at_ms, updated_at_ms, retention_kind, ",
    "expires_at_ms, session_id, pinned, prior_retention_kind, prior_expires_at_ms, ",
    "prior_session_id, revision, last_used_at_ms, last_retrieval_reason"
);

fn timestamp(value: i64) -> UnixTimestampMillis {
    UnixTimestampMillis::new(value).unwrap()
}

fn draft(content: &str) -> MemoryDraft {
    MemoryDraft::new(
        MemoryKind::Semantic,
        content,
        MemoryProvenance::new(
            MemoryProvenanceKind::UserProvided,
            "settings",
            timestamp(900),
            "local-user",
            None::<String>,
        )
        .unwrap(),
        MemoryConfidence::new(800).unwrap(),
        timestamp(1_000),
        MemoryRetention::UntilDeleted,
    )
    .unwrap()
}

fn copy_fixture() -> (TempDir, PathBuf) {
    copy_named_fixture("memory-v1.sqlite3")
}

fn copy_version_2_fixture() -> (TempDir, PathBuf) {
    copy_named_fixture("memory-v2.sqlite3")
}

fn copy_named_fixture(name: &str) -> (TempDir, PathBuf) {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("runtime.sqlite3");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
        &database,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
    }
    (temporary, database)
}

fn raw(database: &Path) -> Connection {
    Connection::open(database).unwrap()
}

fn rows(database: &Path, sql: &str) -> Vec<Vec<Value>> {
    let connection = raw(database);
    let mut statement = connection.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map([], |row| {
            (0..width)
                .map(|index| row.get::<_, Value>(index))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn record_rows(database: &Path) -> (Vec<Vec<Value>>, Vec<Vec<Value>>) {
    (
        rows(
            database,
            &format!("SELECT {MEMORY_COLUMNS} FROM memories ORDER BY id"),
        ),
        rows(database, "SELECT * FROM memory_sources ORDER BY id"),
    )
}

fn pragma_user_version(database: &Path) -> u32 {
    raw(database)
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

fn table_exists(database: &Path, table: &str) -> bool {
    raw(database)
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

fn column_exists(database: &Path, table: &str, column: &str) -> bool {
    raw(database)
        .query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

fn migration_versions(database: &Path) -> Vec<Vec<Value>> {
    rows(
        database,
        "SELECT version FROM schema_migrations ORDER BY version",
    )
}

/// Everything the version 2 fixture holds, read without the columns version 3 adds.
fn version_2_rows(database: &Path) -> Vec<Vec<Vec<Value>>> {
    vec![
        rows(database, "SELECT * FROM people ORDER BY id"),
        rows(
            database,
            "SELECT * FROM person_names ORDER BY person_id, ordinal",
        ),
        rows(
            database,
            concat!(
                "SELECT id, person_id, model_id, model_version, role, dimension, speech_ms, ",
                "created_at_ms, source_session_id, nonce, ciphertext FROM voice_signatures ",
                "ORDER BY id"
            ),
        ),
        rows(database, "SELECT * FROM signature_key_check"),
    ]
}

/// The key the version 2 fixture's signatures were sealed under.
fn fixture_key() -> SignatureKey {
    SignatureKey::from_hex(&"a".repeat(64)).unwrap()
}

fn ecapa() -> SignatureModel {
    SignatureModel::new("ecapa", "1").unwrap()
}

fn schema(database: &Path) -> Vec<Vec<Value>> {
    rows(
        database,
        "SELECT type, name, sql FROM sqlite_schema ORDER BY type, name",
    )
}

#[test]
fn upgrade_preserves_every_record_and_keeps_ids_increasing() {
    let (_temporary, database) = copy_fixture();
    let before = record_rows(&database);
    assert_eq!(before.0.len(), 3);

    let store = SqliteMemoryStore::open(&database).unwrap();

    assert_eq!(pragma_user_version(&database), 3);
    assert_eq!(record_rows(&database), before);
    assert_eq!(
        rows(&database, "SELECT DISTINCT subject_person_id FROM memories"),
        vec![vec![Value::Integer(1)]]
    );
    let created = store.create(draft("new after upgrade")).unwrap();
    assert_eq!(created.id().get(), 5);
}

#[test]
fn upgraded_database_opens_again_without_change() {
    let (_temporary, database) = copy_fixture();
    SqliteMemoryStore::open(&database).unwrap();
    let after_first = (schema(&database), record_rows(&database));
    SqliteMemoryStore::open(&database).unwrap();
    assert_eq!((schema(&database), record_rows(&database)), after_first);
}

#[test]
fn fresh_database_and_upgraded_database_have_the_same_schema() {
    let (_upgraded_directory, upgraded) = copy_fixture();
    SqliteMemoryStore::open(&upgraded).unwrap();
    let fresh_directory = tempdir().unwrap();
    let fresh = fresh_directory.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&fresh).unwrap();

    assert_eq!(schema(&fresh), schema(&upgraded));
}

#[test]
fn owner_person_exists_after_upgrade_and_after_initialize() {
    let owner = vec![vec![Value::Integer(1), Value::Integer(1)]];
    let (_temporary, upgraded) = copy_fixture();
    SqliteMemoryStore::open(&upgraded).unwrap();
    assert_eq!(rows(&upgraded, "SELECT id, is_owner FROM people"), owner);

    let fresh_directory = tempdir().unwrap();
    let fresh = fresh_directory.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&fresh).unwrap();
    assert_eq!(rows(&fresh, "SELECT id, is_owner FROM people"), owner);
}

#[test]
fn invalid_version_1_database_is_refused_and_left_unchanged() {
    let (_temporary, database) = copy_fixture();
    raw(&database)
        .execute(
            "UPDATE schema_migrations SET checksum = '0000000000000000'",
            [],
        )
        .unwrap();
    let before = record_rows(&database);

    let error = SqliteMemoryStore::open(&database).unwrap_err();

    assert_eq!(error.kind(), MemoryStoreErrorKind::InvalidDatabase);
    assert_eq!(pragma_user_version(&database), 1);
    assert!(!table_exists(&database, "people"));
    assert_eq!(record_rows(&database), before);
}

#[test]
fn unknown_future_version_is_refused() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    raw(&database)
        .pragma_update(None, "user_version", 4)
        .unwrap();

    let error = SqliteMemoryStore::open(&database).unwrap_err();

    assert_eq!(error.kind(), MemoryStoreErrorKind::UnsupportedSchema);
}

#[test]
fn a_version_2_store_upgrades_in_place_and_marks_every_sample_as_from_a_conversation() {
    let (_temporary, database) = copy_version_2_fixture();
    let before = version_2_rows(&database);

    let store = SqliteMemoryStore::open(&database).unwrap();

    assert_eq!(pragma_user_version(&database), 3);
    assert_eq!(version_2_rows(&database), before);
    let signatures = store.signatures(&fixture_key(), &ecapa()).unwrap();
    assert_eq!(signatures.len(), 2);
    for signature in &signatures {
        assert_eq!(
            signature.source(),
            SignatureSource::Conversation(SessionId::new(7))
        );
    }
    assert_eq!(signatures[0].embedding(), &[0.25, -0.5, 1.0]);
    assert_eq!(signatures[1].embedding(), &[1.0, 0.0, 0.0]);
}

#[test]
fn a_version_1_store_upgrades_through_version_2_to_version_3() {
    let (_temporary, database) = copy_fixture();
    let before = record_rows(&database);

    SqliteMemoryStore::open(&database).unwrap();

    assert_eq!(pragma_user_version(&database), 3);
    assert_eq!(
        migration_versions(&database),
        vec![
            vec![Value::Integer(1)],
            vec![Value::Integer(2)],
            vec![Value::Integer(3)]
        ]
    );
    assert!(table_exists(&database, "people"));
    assert!(column_exists(&database, "voice_signatures", "source_kind"));
    assert_eq!(record_rows(&database), before);
}

#[test]
fn a_new_store_and_an_upgraded_store_have_the_same_schema() {
    let (_upgraded_directory, upgraded) = copy_version_2_fixture();
    SqliteMemoryStore::open(&upgraded).unwrap();
    let fresh_directory = tempdir().unwrap();
    let fresh = fresh_directory.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&fresh).unwrap();

    for table in ["voice_signatures", "schema_migrations"] {
        let table_sql =
            format!("SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = '{table}'");
        assert_eq!(rows(&fresh, &table_sql), rows(&upgraded, &table_sql));
    }
    assert!(column_exists(&fresh, "voice_signatures", "source_kind"));
    assert_eq!(schema(&fresh), schema(&upgraded));
}

#[test]
fn an_upgraded_store_refuses_a_migration_version_this_runtime_does_not_ship() {
    let (_upgraded_directory, upgraded) = copy_version_2_fixture();
    SqliteMemoryStore::open(&upgraded).unwrap();
    let fresh_directory = tempdir().unwrap();
    let fresh = fresh_directory.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&fresh).unwrap();

    for database in [&upgraded, &fresh] {
        let result = raw(database).execute(
            "INSERT INTO schema_migrations (version, checksum) VALUES (4, '0000000000000000')",
            [],
        );
        assert!(result.is_err());
        assert_eq!(
            migration_versions(database),
            vec![
                vec![Value::Integer(1)],
                vec![Value::Integer(2)],
                vec![Value::Integer(3)]
            ]
        );
    }
}

#[test]
fn a_failed_version_3_upgrade_leaves_the_file_at_version_2() {
    // A version 2 file whose recorded migration does not match is refused before any change.
    let (_refused_directory, refused) = copy_version_2_fixture();
    raw(&refused)
        .execute(
            "UPDATE schema_migrations SET checksum = '0000000000000000' WHERE version = 2",
            [],
        )
        .unwrap();
    let before = version_2_rows(&refused);

    let error = SqliteMemoryStore::open(&refused).unwrap_err();

    assert_eq!(error.kind(), MemoryStoreErrorKind::InvalidDatabase);
    assert_eq!(pragma_user_version(&refused), 2);
    assert!(!column_exists(&refused, "voice_signatures", "source_kind"));
    assert_eq!(version_2_rows(&refused), before);

    // An upgrade that fails part way rolls back: the clashing column makes the migration
    // itself fail after the transaction began.
    let (_failed_directory, failed) = copy_version_2_fixture();
    raw(&failed)
        .execute(
            "ALTER TABLE voice_signatures ADD COLUMN source_kind TEXT",
            [],
        )
        .unwrap();
    let before = (schema(&failed), version_2_rows(&failed));

    let error = SqliteMemoryStore::open(&failed).unwrap_err();

    assert_eq!(error.kind(), MemoryStoreErrorKind::Storage);

    assert_eq!(pragma_user_version(&failed), 2);
    assert_eq!(
        migration_versions(&failed),
        vec![vec![Value::Integer(1)], vec![Value::Integer(2)]]
    );
    assert_eq!((schema(&failed), version_2_rows(&failed)), before);
}

#[test]
fn two_processes_opening_a_version_2_store_upgrade_it_once() {
    let (_temporary, database) = copy_version_2_fixture();
    // Both openers race for the upgrade, not for the switch to write-ahead logging.
    raw(&database)
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    let start = Arc::new(Barrier::new(2));
    let openers: Vec<_> = (0..2)
        .map(|_| {
            let start = Arc::clone(&start);
            let database = database.clone();
            thread::spawn(move || {
                start.wait();
                SqliteMemoryStore::open(&database).map(|_| ())
            })
        })
        .collect();
    for opener in openers {
        opener.join().unwrap().unwrap();
    }

    assert_eq!(pragma_user_version(&database), 3);
    assert_eq!(
        rows(
            &database,
            "SELECT count(*) FROM schema_migrations WHERE version = 3"
        ),
        vec![vec![Value::Integer(1)]]
    );
    let store = SqliteMemoryStore::open(&database).unwrap();
    assert_eq!(store.signatures(&fixture_key(), &ecapa()).unwrap().len(), 2);
}
