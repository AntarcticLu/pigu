//! Pure Rust 5-platform Pigu Mobile Remote Bot runtime.
//!
//! Supports Feishu/Lark (binary PBBP2 WebSocket), Weixin `iLink` (long-poll + AES-128-ECB CDN),
//! `DingTalk` Stream WebSocket, `WeCom` AI Bot WebSocket, and QQ Official Bot Gateway WebSocket,
//! plus QR onboarding, `AL-ROBOT-1` migration codes, dot-commands, ACL, and `simulate_inbound`.

pub mod commands;
pub mod error;
pub mod manager;
pub mod migration;
pub mod platforms;
pub mod qr;

pub use commands::{MobileCommand, parse_mobile_input};
pub use error::{MobileError, MobileResult};
pub use manager::{MobileManager, MobileManagerConfig};
pub use migration::{
    FEISHU_MIGRATION_PREFIX, UNIVERSAL_ROBOT_MIGRATION_PREFIX, decode_migration_code,
    encode_robot_migration_code, normalize_allow_from_with_owner, short_migration_code,
};
