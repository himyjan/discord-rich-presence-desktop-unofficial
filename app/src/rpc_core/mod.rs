//! RPC core layer ported from Kizzy-Enhanced behavior and logic.
//!
//! Provides a normalized Discord Rich Presence data model (`CommonRpc`,
//! `DesiredPresence`), isolated per-instance RPC sessions (`RpcSession`),
//! a multi-instance manager (`RpcManager`), a rate pacer (`RpcPacer`),
//! and media-placeholder template expansion (`TemplateProcessor`).
//!
//! Every field maps 1:1 to Discord's Social SDK Activity / gateway payload
//! fields so Media, Manual, Custom and Gateway RPC instances can run in
//! parallel without stomping on each other.

pub mod manager;
pub mod models;
pub mod pacer;
pub mod session;
pub mod template;

pub use manager::{RpcManager, RpcState, RpcType};
pub use models::{
    ActivityAssets, ActivityButton, ActivityParty, ActivitySecrets, CommonRpc, DesiredPresence,
    RpcImage,
};
pub use pacer::RpcPacer;
pub use session::RpcSession;
pub use template::TemplateProcessor;
