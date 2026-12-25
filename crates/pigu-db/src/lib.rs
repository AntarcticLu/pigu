//! Pure Pigu SQLite persistence layer with safe one-time migration from legacy databases.

pub mod error;
pub mod migrate;
pub mod paths;
pub mod schema;
pub mod session_store;
pub mod store;

pub use error::{DbError, DbResult};
pub use migrate::{MigrationOutcome, OpenOptions};
pub use paths::PiguPaths;
pub use session_store::{
    CommitRevertResult, EnqueueInboxOutcome, SessionListFilter, StoredCredential,
    TurnSnapshotRange, generate_ascending_message_id,
};
pub use store::{DbStats, ExternalRepairReport, ExternalSessionUpsert, PiguDb, ProjectUpsert};
