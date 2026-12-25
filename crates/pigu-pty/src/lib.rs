//! Native Rust host IO services for Pigu: filesystem, Git/worktree, skill discovery,
//! visual Markdown memory, cross-platform `portable-pty` terminals, and external CLI session sync.

pub mod error;
pub mod external;
pub mod fs;
pub mod git;
pub mod memory;
pub mod pty;
pub mod skill;
pub mod snapshot;

pub use error::{HostError, HostResult};
