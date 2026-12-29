mod error;
mod people;
mod provider;
mod retrieval;
mod signatures;
mod sqlite;
mod store;

pub use error::{MemoryStoreError, MemoryStoreErrorKind, MemoryStoreResult};
pub use people::{
    EnrolmentBatch, EnrolmentSubject, NewPerson, PeopleStore, Person, PersonMaturity, PersonName,
    SignatureSourceCounts, MAX_NAMES_PER_PERSON, MAX_PEOPLE,
};
pub use provider::{
    MemoryClock, MemoryContextProvider, MemoryProviderFuture, SqliteMemoryContextProvider,
    SystemMemoryClock,
};
pub use retrieval::{closest_records, MemoryRetrieval, NeverCancelled, RetrievalCancellation};
pub use signatures::{
    EnrolmentRunId, SignatureId, SignatureKey, SignatureModel, SignatureRole, SignatureSource,
    VoiceSignature, VoiceSignatureDraft, MAX_SIGNATURES_PER_PERSON,
};
pub use sqlite::{SqliteMemoryStore, SCHEMA_VERSION, SQLITE_APPLICATION_ID};
pub use store::{BoundedMemoryInspection, MemoryPage, MemoryStore};

pub const MAX_MEMORY_SCAN_RECORDS: usize = 1_024;
