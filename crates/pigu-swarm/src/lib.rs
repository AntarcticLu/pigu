//! Pure Rust Pigu Multi-Agent orchestration: `SubAgent` delegation, persistent Team/Swarm
//! message board & task board, Git worktree isolation/merge, and cross-SSH remote execution.

pub mod error;
pub mod remote;
pub mod store;
pub mod subagent;
pub mod swarm;
pub mod worktree;

pub use error::{SwarmError, SwarmResult};
pub use remote::{RemoteServerRegistry, extract_remote_assistant_result};
pub use subagent::SubagentManager;
pub use swarm::SwarmManager;
