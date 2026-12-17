//! RPC core layer ported from Kizzy-Enhanced behavior and logic.
//!
//! Provides a normalized Discord Rich Presence data model (`CommonRpc`,
//! `DesiredPresence`), isolated per-instance RPC sessions (`RpcSession`),
//! a multi-instance manager (`RpcManager`), a rate pacer (`RpcPacer`),
//! and media-placeholder template expansion (`TemplateProcessor`).
//!
//! Every field maps 1:1 to Discord's Social SDK Activity / gateway payload
//! fields so Media, Manual, Custom and App Detection RPC instances can run
//! in parallel without stomping on each other.
//!
//! The connection method (OAuth2 / Gateway / Local IPC) is orthogonal to the
//! RPC type and is selected when a session is created.

// Public API re-exports — allowed to be unused within this crate until the
// full UI integration is complete.

pub mod manager;
pub mod models;
pub mod pacer;
pub mod session;
pub mod template;
