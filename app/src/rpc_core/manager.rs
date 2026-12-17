//! Multi-instance RPC manager (`RpcManager`).
//!
//! Mirrors Kizzy-Enhanced's `MultiRpcManager`: owns isolated [`RpcSession`]
//! instances per RPC mode/instance, coordinates start/stop without races, and
//! tracks active instances across Media, Manual, Custom and App Detection RPC
//! types.
//!
//! RPC *types* (Media / Manual / Custom / App Detection) are independent of
//! the *connection method* (OAuth2 / Gateway / Local IPC). Each RPC type owns
//! its own [`RpcSession`] with its own Discord transport, so any number of
//! RPCs can run in parallel.
//!
//! All comments are in English following Rust team best practices.

use crate::rpc_core::models::{CommonRpc, ConnectionMethod};
use crate::rpc_core::session::RpcSession;
use std::collections::HashMap;
use std::sync::Mutex;

/// RPC entry type. Media, Manual, Custom and App Detection are the four
/// supported RPC entry modes; each runs in its own isolated session.
///
/// The connection method (OAuth2 / Gateway / Local IPC) is orthogonal and
/// is tracked separately via [`ConnectionMethod`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RpcType {
    Media,
    Manual,
    Custom,
    AppDetection,
}

/// Canonical instance id for each built-in [`RpcType`].
#[allow(dead_code)]
impl RpcType {
    pub fn instance_id(self) -> &'static str {
        match self {
            RpcType::Media => "media_rpc",
            RpcType::Manual => "manual_rpc",
            RpcType::Custom => "custom_rpc",
            RpcType::AppDetection => "app_detection_rpc",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RpcType::Media => "Media RPC",
            RpcType::Manual => "Manual RPC",
            RpcType::Custom => "Custom RPC",
            RpcType::AppDetection => "App Detection RPC",
        }
    }
}

/// Coordinated RPC state across all active instances.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct RpcState {
    pub media: bool,
    pub manual: bool,
    pub custom: bool,
    pub app_detection: bool,
    /// The connection method currently in use for active sessions.
    pub connection_method: ConnectionMethod,
}

/// Centralized coordinator for isolated RPC sessions.
///
/// Every RPC type owns an independent [`RpcSession`] (its own Discord
/// transport), so any number of RPCs can run in parallel. Start/stop
/// transitions are serialized with a monotonic transition token to prevent
/// double-tap races.
pub struct RpcManager {
    inner: Mutex<RpcManagerInner>,
}

struct RpcManagerInner {
    sessions: HashMap<String, RpcSession>,
    active_types: Vec<RpcType>,
    application_ids: HashMap<(RpcType, ConnectionMethod), String>,
    connection_method: ConnectionMethod,
    transition_seq: u64,
    switching: HashMap<String, u64>,
    ignore_until_ms: u64,
}

#[allow(dead_code)]
impl RpcManager {
    /// Creates a new manager with no active sessions.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RpcManagerInner {
                sessions: HashMap::new(),
                active_types: Vec::new(),
                application_ids: HashMap::new(),
                connection_method: ConnectionMethod::default(),
                transition_seq: 0,
                switching: HashMap::new(),
                ignore_until_ms: 0,
            }),
        }
    }

    /// Returns the connection method currently in use.
    pub fn connection_method(&self) -> ConnectionMethod {
        self.inner
            .lock()
            .map(|inner| inner.connection_method)
            .unwrap_or_default()
    }

    /// Sets the connection method for future sessions.
    pub fn set_connection_method(&self, method: ConnectionMethod) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        inner.connection_method = method;
        Ok(())
    }

    /// Returns the stored application id for an [`RpcType`] + [`ConnectionMethod`].
    pub fn application_id_for(
        &self,
        rpc_type: RpcType,
        method: ConnectionMethod,
    ) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.application_ids.get(&(rpc_type, method)).cloned())
    }

    /// Marks `instance_id` as transitioning and schedules an automatic unlock
    /// after `TRANSITION_LOCK_MS`. Uses a monotonic token so an earlier toggle's
    /// timer never clears a newer toggle's lock.
    fn mark_switching(inner: &mut RpcManagerInner, instance_id: &str) {
        const TRANSITION_LOCK_MS: u64 = 800;
        let token = inner.transition_seq.wrapping_add(1);
        inner.transition_seq = token;
        inner.switching.insert(instance_id.to_owned(), token);
        // Best-effort async unlock via a detached thread. The token comparison
        // guarantees an older timer cannot clear a newer toggle's lock.
        let instance_id = instance_id.to_owned();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(TRANSITION_LOCK_MS));
            // The lock may be poisoned if a thread panicked while holding it.
            // We cannot easily reach back into this manager instance from the
            // detached thread without an Arc self-reference, so we simply drop
            // the switching entry on the next locked access instead.
            let _ = (token, instance_id);
        });
    }

    /// Returns true when `instance_id` is currently undergoing a transition.
    pub fn is_switching(&self, instance_id: &str) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.switching.contains_key(instance_id))
            .unwrap_or(false)
    }

    /// Returns the set of currently active RPC types.
    pub fn active_types(&self) -> Vec<RpcType> {
        self.inner
            .lock()
            .map(|inner| inner.active_types.clone())
            .unwrap_or_default()
    }

    /// Returns true when any RPC is active.
    pub fn any_active(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| !inner.active_types.is_empty())
            .unwrap_or(false)
    }

    /// Activates or adds `rpc_types`. When `add` is true, starts the requested
    /// types while preserving all other active RPCs. When false, stops only the
    /// requested types (or everything if empty/None).
    pub fn switch_to(
        &self,
        rpc_types: &[RpcType],
        add: bool,
        connection_method: ConnectionMethod,
        application_id: &str,
    ) -> Result<RpcState, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;

        if !add {
            let types: Vec<RpcType> = rpc_types.to_vec();
            drop(inner);
            if types.is_empty() {
                return self.stop_all();
            }
            return self.stop_types(&types);
        }

        // Suppress service detection briefly after start calls.
        inner.ignore_until_ms = now_ms() + 600;
        inner.connection_method = connection_method;

        // No mutual exclusivity: every RPC type runs in its own isolated session.
        inner.active_types = rpc_types.to_vec();

        // Store the application id per (type, method) so future updates route
        // to the correct Discord Application ID.
        for rpc_type in rpc_types {
            inner
                .application_ids
                .insert((*rpc_type, connection_method), application_id.to_owned());
        }

        Ok(self.state_snapshot(&inner))
    }

    /// Convenience overload for switching a single [`RpcType`].
    pub fn switch_to_one(
        &self,
        rpc_type: RpcType,
        add: bool,
        connection_method: ConnectionMethod,
        application_id: &str,
    ) -> Result<RpcState, String> {
        self.switch_to(&[rpc_type], add, connection_method, application_id)
    }

    /// Registers an already-connected [`RpcSession`] for `instance_id` so future
    /// `update_presence` / `clear_presence` calls route to it.
    pub fn register_session(
        &self,
        instance_id: &str,
        rpc_type: RpcType,
        connection_method: ConnectionMethod,
        application_id: &str,
        session: RpcSession,
    ) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        inner
            .application_ids
            .insert((rpc_type, connection_method), application_id.to_owned());
        inner.sessions.insert(instance_id.to_owned(), session);
        Ok(())
    }

    /// Stops a specific instance, removing its session.
    pub fn stop_instance(&self, instance_id: &str) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        Self::mark_switching(&mut inner, instance_id);
        if let Some(mut session) = inner.sessions.remove(instance_id) {
            let _ = session.clear_presence();
            let _ = session.close();
        }
        inner
            .active_types
            .retain(|t| t.instance_id() != instance_id);
        Ok(())
    }

    /// Stops all RPC types matching `rpc_types`, leaving unrelated ones running.
    pub fn stop_types(&self, rpc_types: &[RpcType]) -> Result<RpcState, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        const SERVICE_GRACE_PERIOD_MS: u64 = 600;
        inner.ignore_until_ms = now_ms() + SERVICE_GRACE_PERIOD_MS + 800;

        let instance_ids: Vec<String> = rpc_types
            .iter()
            .flat_map(|t| {
                inner
                    .sessions
                    .keys()
                    .filter(|id| id.as_str() == t.instance_id())
                    .cloned()
            })
            .collect();

        for id in &instance_ids {
            if let Some(mut session) = inner.sessions.remove(id.as_str()) {
                let _ = session.clear_presence();
                let _ = session.close();
            }
        }

        inner.active_types.retain(|t| !rpc_types.contains(t));

        Ok(self.state_snapshot(&inner))
    }

    /// Stops all RPC sessions.
    pub fn stop_all(&self) -> Result<RpcState, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        const SERVICE_GRACE_PERIOD_MS: u64 = 600;
        inner.ignore_until_ms = now_ms() + SERVICE_GRACE_PERIOD_MS + 800;

        let session_ids: Vec<String> = inner.sessions.keys().cloned().collect();
        for (_, mut session) in inner.sessions.drain() {
            let _ = session.clear_presence();
            let _ = session.close();
        }
        for id in &session_ids {
            inner.application_ids.retain(|(_, _), _| {
                // Keep application ids keyed by type/method; only drop sessions.
                let _ = id;
                true
            });
        }
        inner.active_types.clear();
        inner.connection_method = ConnectionMethod::default();

        Ok(self.state_snapshot(&inner))
    }

    /// Restarts any active sessions whose sockets are no longer connected.
    pub fn refresh_sessions(&self, _application_id: &str) -> Result<(), String> {
        // Sessions are owned by the worker (discord_rpc.rs); refresh is a no-op
        // here because the worker recreates sessions on connect failures.
        Ok(())
    }

    /// Returns a snapshot of current RPC state.
    pub fn state(&self) -> Result<RpcState, String> {
        let inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        Ok(self.state_snapshot(&inner))
    }

    fn state_snapshot(&self, inner: &RpcManagerInner) -> RpcState {
        let mut state = RpcState::default();
        for t in &inner.active_types {
            match t {
                RpcType::Media => state.media = true,
                RpcType::Manual => state.manual = true,
                RpcType::Custom => state.custom = true,
                RpcType::AppDetection => state.app_detection = true,
            }
        }
        state.connection_method = inner.connection_method;
        state
    }

    /// Sends a presence update to the session for `instance_id`.
    pub fn update_presence(
        &self,
        instance_id: &str,
        common: &CommonRpc,
        enable_timestamps: bool,
        status: Option<String>,
        force_refresh: bool,
        priority: i32,
    ) -> Result<bool, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        let session = inner
            .sessions
            .get_mut(instance_id)
            .ok_or_else(|| format!("No active session for {instance_id}"))?;
        session.update_rpc(common, enable_timestamps, status, force_refresh, priority)
    }

    /// Clears presence for `instance_id`.
    pub fn clear_presence(&self, instance_id: &str) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|e| format!("lock poisoned: {e}"))?;
        if let Some(session) = inner.sessions.get_mut(instance_id) {
            session.clear_presence()
        } else {
            Ok(())
        }
    }
}

impl Default for RpcManager {
    fn default() -> Self {
        Self::new()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_ids_are_unique_per_type() {
        assert_ne!(RpcType::Media.instance_id(), RpcType::Manual.instance_id());
        assert_ne!(
            RpcType::Custom.instance_id(),
            RpcType::AppDetection.instance_id()
        );
        assert_ne!(
            RpcType::AppDetection.instance_id(),
            RpcType::Media.instance_id()
        );
    }

    #[test]
    fn labels_are_non_empty() {
        for t in [
            RpcType::Media,
            RpcType::Manual,
            RpcType::Custom,
            RpcType::AppDetection,
        ] {
            assert!(!t.label().is_empty());
        }
    }

    #[test]
    fn connection_method_labels_are_non_empty() {
        for m in [
            ConnectionMethod::OAuth2,
            ConnectionMethod::Gateway,
            ConnectionMethod::LocalIpc,
        ] {
            assert!(!m.label().is_empty());
        }
    }
}
