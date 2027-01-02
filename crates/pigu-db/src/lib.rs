//! Pure Pigu SQLite persistence layer with safe one-time migration from legacy databases.

pub mod error;
pub mod migrate;
pub mod paths;
pub mod schema;
pub mod session_store;
pub mod store;

pub use error::{DbError, DbResult};
pub use migrate::{MigrationOutcome, OpenOptions};
pub use paths::{
    PiguPaths, resolve_user_home_dir, strip_windows_verbatim_path, strip_windows_verbatim_prefix,
};
pub use session_store::{
    CommitRevertResult, EnqueueInboxOutcome, SessionListFilter, StoredCredential,
    TurnSnapshotRange, generate_ascending_message_id,
};
pub use store::{
    DbStats, EXTERNAL_PARSER_VERSION, ExternalRefreshTarget, ExternalRepairReport,
    ExternalSessionUpsert, PiguDb, ProjectUpsert, owned_external_ids_for_native_session,
    record_owned_native_session,
};
