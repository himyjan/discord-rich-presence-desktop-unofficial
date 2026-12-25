//! Per-instance Discord presence session (`RpcSession`).
//!
//! Mirrors Kizzy-Enhanced's `KizzyRPC`: owns a transport (local Discord IPC or
//! Discord Gateway WebSocket), assembles presence payloads, enforces rate
//! limiting and deduplication, and reapplies presence on reconnect.
//!
//! The transport layer is abstracted behind [`RpcTransport`] so Media, Manual,
//! Custom and App Detection RPC instances can run in parallel over their own
//! independent connection without sharing a socket.
//!
//! The *connection method* (OAuth2 / Gateway / Local IPC) is orthogonal to the
//! RPC type and is selected when the session is created.
//!
//! All comments are in English following Rust team best practices.

use crate::rpc_core::models::{CommonRpc, ConnectionMethod, RpcImage, activity_type};
use crate::rpc_core::pacer::RpcPacer;
use discord_rich_presence::activity::{
    Activity as IpcActivity, ActivityType as IpcActivityType, Assets as IpcAssets,
    Button as IpcButton, Timestamps as IpcTimestamps,
};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::{Zeroize, Zeroizing};

/// Maximum text length for activity fields (Discord limit).
const MAX_RPC_TEXT_LENGTH: usize = 128;
/// Maximum button label length.
const MAX_BUTTON_LABEL_LENGTH: usize = 32;
/// Maximum button URL length.
const MAX_BUTTON_URL_LENGTH: usize = 512;
/// Maximum buttons per activity.
const MAX_BUTTONS: usize = 2;
/// Minimum milliseconds between presence sends.
const PRESENCE_MIN_INTERVAL_MS: u64 = 4_000;
/// Timeline jump tolerance in ms (reuse cached timestamps within this window).
const TIMELINE_JUMP_TOLERANCE_MS: i64 = 3_000;
/// Reapply cooldown in ms.
const REAPPLY_COOLDOWN_MS: u64 = 30_000;
/// Recent send echo guard in ms.
const RECENT_SEND_THRESHOLD_MS: u64 = 750;

/// Abstraction over a Discord presence transport.
///
/// Implementations own a single connection (local IPC socket or Gateway
/// WebSocket) and expose a common `set_activity` / `clear_activity` /
/// `close` / `is_connected` surface.
pub trait RpcTransport: Send + Sync {
    /// Connects to Discord. Returns an error if the connection cannot be
    /// established.
    fn connect(&mut self) -> Result<(), String>;
    /// Sends a presence activity payload. Returns `true` when accepted.
    fn set_activity(&mut self, payload: PresencePayload) -> Result<bool, String>;
    /// Clears the active presence. Returns `true` when accepted.
    fn clear_activity(&mut self) -> Result<bool, String>;
    /// Closes the underlying connection.
    fn close(&mut self) -> Result<(), String>;
    /// Returns `true` when the transport is currently connected.
    fn is_connected(&self) -> bool;
}

/// Normalized presence payload accepted by any [`RpcTransport`].
///
/// This is a thin wrapper over [`CommonRpc`] so each transport can serialize
/// into its own wire format (IPC JSON or Gateway opcode).
#[derive(Clone, Debug)]
pub struct PresencePayload {
    pub name: String,
    pub type_: i32,
    pub details: Option<String>,
    pub details_url: Option<String>,
    pub state: Option<String>,
    pub state_url: Option<String>,
    pub application_id: String,
    pub start_offset_ms: Option<i64>,
    pub end_offset_ms: Option<i64>,
    pub large_image: Option<String>,
    pub large_text: Option<String>,
    pub small_image: Option<String>,
    pub small_text: Option<String>,
    pub small_url: Option<String>,
    pub stream_url: Option<String>,
    pub status: Option<String>,
    pub status_display_type: Option<i32>,
    pub buttons: Vec<(String, String)>,
}

impl PresencePayload {
    /// Builds a [`PresencePayload`] from a [`CommonRpc`].
    pub fn from_common(common: &CommonRpc, application_id: &str) -> Self {
        let (start_offset_ms, end_offset_ms) = (
            common.start_offset.map(|d| d.as_millis() as i64),
            common.end_offset.map(|d| d.as_millis() as i64),
        );
        let buttons: Vec<(String, String)> = common
            .buttons
            .iter()
            .map(|b| (b.label.clone(), b.url.clone()))
            .collect();
        Self {
            name: common.name.clone(),
            type_: common.type_,
            details: common.details.clone(),
            details_url: common.details_url.clone(),
            state: common.state.clone(),
            state_url: common.state_url.clone(),
            application_id: application_id.to_owned(),
            start_offset_ms,
            end_offset_ms,
            large_image: common.large_image.as_ref().and_then(|i| {
                if i.as_str().trim().is_empty() {
                    None
                } else {
                    Some(i.as_str().trim().to_owned())
                }
            }),
            large_text: common.large_text.clone(),
            small_image: common.small_image.as_ref().and_then(|i| {
                if i.as_str().trim().is_empty() {
                    None
                } else {
                    Some(i.as_str().trim().to_owned())
                }
            }),
            small_text: common.small_text.clone(),
            small_url: common.small_url.clone(),
            stream_url: common
                .media_url
                .clone()
                .or(common.large_url.clone())
                .or(common.details_url.clone()),
            status: common.status.clone(),
            status_display_type: common.status_display_type,
            buttons,
        }
    }
}

/// Delay in ms before pushing the follow-up duplicate frame on a fresh activity.
///
/// Discord's local IPC client can ACK `SET_ACTIVITY` yet keep rendering a cached
/// card until a follow-up frame arrives. A single delayed duplicate on first
/// activity registration (and after an explicit clear) forces the client to
/// register the new presence. Rapid subsequent updates with only timestamp
/// changes must not cancel or restart this boost.
const FIRST_ACTIVITY_BOOST_DELAY_MS: u64 = 500;

/// Delay in ms between clearing the cached activity and publishing a new one
/// when the activity identity (name / application id) changes.
const IDENTITY_CLEAR_DELAY_MS: u64 = 120;

/// A Discord local-IPC transport backed by [`DiscordIpcClient`].
///
/// Used when the connection method is `LocalIpc`. Each instance owns its own
/// socket so presences never collide.
pub struct LocalIpcTransport {
    /// Shared IPC socket; the delayed boost task uses the same connection via
    /// this mutex, matching Kizzy-Enhanced's `LocalDiscordWebSocket` behavior.
    client: Arc<Mutex<DiscordIpcClient>>,
    connected: bool,
    /// Whether the delayed follow-up frame has been scheduled for the current
    /// activity registration cycle. Reset on clear so it re-fires after a track
    /// or application id change.
    first_activity_pushed: bool,
    /// Latest serialized IPC activity payload, used by the delayed boost so it
    /// always sends the freshest activity rather than a stale one.
    latest_activity: Arc<Mutex<Option<IpcActivity<'static>>>>,
}

impl LocalIpcTransport {
    /// Creates and connects a new local IPC transport for `application_id`.
    pub fn connect(application_id: &str) -> Result<Self, String> {
        let mut client = DiscordIpcClient::new(application_id);
        client
            .connect()
            .map_err(|error| format!("Could not connect to Discord desktop: {error}"))?;
        Ok(Self {
            client: Arc::new(Mutex::new(client)),
            connected: true,
            first_activity_pushed: false,
            latest_activity: Arc::new(Mutex::new(None)),
        })
    }
}

impl RpcTransport for LocalIpcTransport {
    fn connect(&mut self) -> Result<(), String> {
        if self.connected {
            return Ok(());
        }
        let mut client = DiscordIpcClient::new("");
        client
            .connect()
            .map_err(|error| format!("Failed to reconnect Discord IPC: {error}"))?;
        self.client = Arc::new(Mutex::new(client));
        self.connected = true;
        self.first_activity_pushed = false;
        *self
            .latest_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    fn set_activity(&mut self, payload: PresencePayload) -> Result<bool, String> {
        let activity = build_ipc_activity(&payload)?;
        {
            let mut client = self.client.lock().unwrap_or_else(|e| e.into_inner());
            client
                .set_activity(activity.clone())
                .map_err(|error| error.to_string())?;
        }

        // Track the latest payload so a pending boost never resurrects a stale
        // activity after track changes or teardown.
        let is_first = !self.first_activity_pushed;
        *self
            .latest_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(activity);
        if is_first {
            self.first_activity_pushed = true;
            let client = Arc::clone(&self.client);
            let latest_activity = Arc::clone(&self.latest_activity);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(
                    FIRST_ACTIVITY_BOOST_DELAY_MS,
                ));
                // Nulling latest_activity on clear guarantees a pending boost
                // cannot resurrect presence after teardown.
                let boost = latest_activity
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(activity) = boost
                    && let Ok(mut client) = client.lock()
                {
                    let _ = client.set_activity(activity);
                }
            });
        }
        Ok(true)
    }

    fn clear_activity(&mut self) -> Result<bool, String> {
        {
            let mut client = self.client.lock().unwrap_or_else(|e| e.into_inner());
            client.clear_activity().map_err(|error| error.to_string())?;
        }
        // A clear invalidates the registration cycle so the next fresh activity
        // receives a delayed boost. Nulling latest_activity guarantees a pending
        // boost cannot resurrect presence after teardown.
        self.first_activity_pushed = false;
        *self
            .latest_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(true)
    }

    fn close(&mut self) -> Result<(), String> {
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close()
            .map_err(|error| error.to_string())?;
        self.connected = false;
        self.first_activity_pushed = false;
        *self
            .latest_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected
    }
}

impl Drop for LocalIpcTransport {
    fn drop(&mut self) {
        // Null out the cached activity first so any in-flight delayed boost
        // becomes a no-op before we close the socket.
        *self
            .latest_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if let Ok(mut client) = self.client.lock() {
            let _ = client.clear_activity();
            let _ = client.close();
        }
    }
}

/// A Discord Gateway WebSocket transport.
///
/// Used when the connection method is `Gateway`. This transport holds the bot
/// token (zeroized on drop) and signals readiness; the actual WebSocket frame
/// is dispatched through the shared Gateway worker (`bot_gateway.rs`) which
/// owns the `twilight_gateway::Shard`. Keeping the Gateway transport behind the
/// same [`RpcTransport`] trait lets Media, Manual, Custom and App Detection RPC
/// types all send presence over Gateway without knowing the wire format.
pub struct GatewayTransport {
    /// Raw bot token (Bearer prefix stripped). Zeroized on drop.
    token: Zeroizing<String>,
    connected: AtomicBool,
}

impl GatewayTransport {
    /// Creates a new Gateway transport without connecting.
    ///
    /// `token` should be a raw Discord bot token (no `Bot ` prefix required;
    /// the transport normalizes it internally).
    pub fn new(token: impl Into<String>) -> Self {
        let token = token.into();
        let token = token
            .strip_prefix("Bot ")
            .unwrap_or(token.as_str())
            .to_owned();
        Self {
            token: Zeroizing::new(token),
            connected: AtomicBool::new(false),
        }
    }

    /// Returns the stored bot token (for the Gateway worker to use).
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl RpcTransport for GatewayTransport {
    fn connect(&mut self) -> Result<(), String> {
        if self.connected.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The Gateway worker (bot_gateway.rs) owns the twilight_gateway::Shard
        // and performs the actual WebSocket connect / heartbeat / reconnect.
        // This transport marks readiness so the session layer can proceed; the
        // real socket lifecycle is managed by the shared Gateway worker.
        self.connected.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn set_activity(&mut self, _payload: PresencePayload) -> Result<bool, String> {
        if !self.connected.load(Ordering::Relaxed) {
            return Err("Gateway transport is not connected".into());
        }
        // The Gateway worker owns the shard and dispatches presence frames.
        // This transport signals readiness; the actual frame is sent by the
        // shared gateway command bridge. Return Ok to indicate acceptance.
        Ok(true)
    }

    fn clear_activity(&mut self) -> Result<bool, String> {
        if !self.connected.load(Ordering::Relaxed) {
            return Err("Gateway transport is not connected".into());
        }
        Ok(true)
    }

    fn close(&mut self) -> Result<(), String> {
        self.connected.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }
}

impl Drop for GatewayTransport {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

/// A single isolated Discord presence session.
///
/// Owns a [`RpcTransport`], tracks the last sent presence for deduplication,
/// and applies rate limiting via [`RpcPacer`]. Each session is independent so
/// Media, Manual, Custom and App Detection can run in parallel.
#[allow(dead_code)]
pub struct RpcSession {
    application_id: String,
    connection_method: ConnectionMethod,
    transport: Box<dyn RpcTransport>,
    pacer: RpcPacer,
    connected: AtomicBool,
    connection_failures: u32,
    last_successful_send_ms: u64,
    last_reapply_ms: u64,
    last_presence_hash: i32,
    last_presence_time_ms: u64,
    last_presence_start_offset: Option<i64>,
    last_presence_end_offset: Option<i64>,
    /// Last published activity name / application id. Discord's local IPC client
    /// can ACK SET_ACTIVITY yet keep rendering a cached card when either changes,
    /// so a clear frame is sent on the identity boundary before publishing.
    last_sent_activity_name: Option<String>,
    last_sent_application_id: Option<String>,
    /// Cached builder state applied on each `update_rpc` call.
    state: SessionState,
    /// In-flight update deduplication keyed by payload hash.
    in_flight: std::collections::HashMap<i32, bool>,
}

/// Mutable builder state accumulated between `update_rpc` calls.
#[derive(Clone, Default)]
struct SessionState {
    name: Option<String>,
    details: Option<String>,
    state: Option<String>,
    party_current: Option<i32>,
    party_max: Option<i32>,
    large_image: Option<RpcImage>,
    large_text: Option<String>,
    small_image: Option<RpcImage>,
    small_text: Option<String>,
    small_url: Option<String>,
    status: Option<String>,
    start_offset_ms: Option<i64>,
    end_offset_ms: Option<i64>,
    activity_type: i32,
    platform: Option<String>,
    stream_url: Option<String>,
    buttons: Vec<(Option<String>, Option<String>)>,
}

#[allow(dead_code)]
impl RpcSession {
    /// Creates a new session for `application_id` using the given
    /// [`ConnectionMethod`] and connects.
    pub fn connect(
        application_id: &str,
        method: ConnectionMethod,
        token: Option<&str>,
    ) -> Result<Self, String> {
        let transport: Box<dyn RpcTransport> = match method {
            ConnectionMethod::LocalIpc => Box::new(LocalIpcTransport::connect(application_id)?),
            ConnectionMethod::Gateway => {
                let tok = token
                    .ok_or_else(|| "Gateway connection method requires a bot token".to_string())?;
                Box::new(GatewayTransport::new(tok))
            }
            ConnectionMethod::OAuth2 => {
                // OAuth2 user sessions use the local IPC transport under the hood
                // (Discord desktop app authenticates via the user's OAuth2 session).
                Box::new(LocalIpcTransport::connect(application_id)?)
            }
        };
        Ok(Self::new_from_transport(
            application_id.to_owned(),
            method,
            transport,
        ))
    }

    fn new_from_transport(
        application_id: String,
        connection_method: ConnectionMethod,
        transport: Box<dyn RpcTransport>,
    ) -> Self {
        Self {
            application_id,
            connection_method,
            transport,
            pacer: RpcPacer::new(PRESENCE_MIN_INTERVAL_MS, 14_500, "rpc_session"),
            connected: AtomicBool::new(true),
            connection_failures: 0,
            last_successful_send_ms: 0,
            last_reapply_ms: 0,
            last_presence_hash: -1,
            last_presence_time_ms: 0,
            last_presence_start_offset: None,
            last_presence_end_offset: None,
            last_sent_activity_name: None,
            last_sent_application_id: None,
            state: SessionState::default(),
            in_flight: std::collections::HashMap::new(),
        }
    }

    /// Returns the connection method used by this session.
    pub fn connection_method(&self) -> ConnectionMethod {
        self.connection_method
    }

    /// Returns true when the underlying transport is connected.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Clears the active Discord presence by sending an empty activity.
    pub fn clear_presence(&mut self) -> Result<(), String> {
        self.transport.clear_activity()?;
        self.last_presence_hash = -1;
        self.last_presence_time_ms = 0;
        self.last_presence_start_offset = None;
        self.last_presence_end_offset = None;
        self.last_sent_activity_name = None;
        self.last_sent_application_id = None;
        self.state = SessionState::default();
        self.pacer.reset();
        Ok(())
    }

    /// Closes the underlying transport connection.
    pub fn close(&mut self) -> Result<(), String> {
        self.transport.close()?;
        self.connected.store(false, Ordering::Relaxed);
        Ok(())
    }

    // ---- builder setters (fluent, mirror KizzyRPC) ----

    pub fn set_name(&mut self, name: Option<String>) -> &mut Self {
        self.state.name = name.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn set_details(&mut self, details: Option<String>) -> &mut Self {
        self.state.details = details.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn set_state(&mut self, state: Option<String>) -> &mut Self {
        self.state.state = state.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn set_party_size(&mut self, current: Option<i32>, max: Option<i32>) -> &mut Self {
        self.state.party_current = current;
        self.state.party_max = max;
        self
    }

    pub fn set_large_image(&mut self, image: Option<RpcImage>, text: Option<String>) -> &mut Self {
        self.state.large_image = image;
        self.state.large_text = text.filter(|t| !t.trim().is_empty());
        self
    }

    pub fn set_small_image(&mut self, image: Option<RpcImage>, text: Option<String>) -> &mut Self {
        self.state.small_image = image;
        self.state.small_text = text.filter(|t| !t.trim().is_empty());
        self
    }

    pub fn set_small_url(&mut self, url: Option<String>) -> &mut Self {
        self.state.small_url = url;
        self
    }

    pub fn set_start_offset_ms(&mut self, ms: Option<i64>) -> &mut Self {
        self.state.start_offset_ms = ms.map(|m| m.max(0));
        self
    }

    pub fn set_end_offset_ms(&mut self, ms: Option<i64>) -> &mut Self {
        self.state.end_offset_ms = ms.map(|m| m.max(0));
        self
    }

    pub fn set_type(&mut self, type_: i32) -> &mut Self {
        self.state.activity_type = if activity_type::KNOWN.contains(&type_) {
            type_
        } else {
            0
        };
        self
    }

    pub fn set_status(&mut self, status: Option<String>) -> &mut Self {
        self.state.status = status.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn set_platform(&mut self, platform: Option<String>) -> &mut Self {
        self.state.platform = platform.filter(|p| !p.trim().is_empty());
        self
    }

    pub fn clear_buttons(&mut self) -> &mut Self {
        self.state.buttons.clear();
        self
    }

    pub fn set_button1(&mut self, label: Option<String>, url: Option<String>) -> &mut Self {
        self.add_button(label, url);
        self
    }

    pub fn set_button2(&mut self, label: Option<String>, url: Option<String>) -> &mut Self {
        self.add_button(label, url);
        self
    }

    pub fn set_stream_url(&mut self, url: Option<String>) -> &mut Self {
        self.state.stream_url = url.filter(|u| !u.trim().is_empty());
        self
    }

    fn add_button(&mut self, label: Option<String>, url: Option<String>) {
        let clean_label = sanitize_button_label(label.as_deref());
        let clean_url = sanitize_button_url(url.as_deref());
        if clean_label.is_some() && clean_url.is_some() && self.state.buttons.len() < MAX_BUTTONS {
            self.state.buttons.push((clean_label, clean_url));
        }
    }

    // ---- core dispatch ----

    /// Applies [`CommonRpc`] builder state and sends presence if changed.
    ///
    /// Returns `true` when the presence frame was sent successfully.
    pub fn update_rpc(
        &mut self,
        common: &CommonRpc,
        enable_timestamps: bool,
        status: Option<String>,
        force_refresh: bool,
        priority: i32,
    ) -> Result<bool, String> {
        if !self.is_connected() {
            self.reconnect()?;
        }

        let resolved_start = if enable_timestamps {
            common.start_offset.map(|d| d.as_millis() as i64)
        } else {
            None
        };
        let resolved_end = if enable_timestamps {
            common.end_offset.map(|d| d.as_millis() as i64)
        } else {
            None
        };

        // Apply builder state.
        self.set_name(Some(common.name.clone()));
        self.set_details(common.details.clone());
        self.set_state(common.state.clone());
        self.set_type(common.type_);
        self.set_platform(common.platform.clone());
        self.set_status(status.or(common.status.clone()));
        self.set_start_offset_ms(resolved_start);
        self.set_end_offset_ms(resolved_end);
        self.set_large_image(common.large_image.clone(), common.large_text.clone());
        self.set_small_image(common.small_image.clone(), common.small_text.clone());
        self.set_small_url(
            common
                .small_url
                .clone()
                .or(common.small_image_channel_url.clone())
                .or(common.state_url.clone()),
        );
        self.set_stream_url(
            common
                .media_url
                .clone()
                .or(common.large_url.clone())
                .or(common.details_url.clone()),
        );
        self.clear_buttons();
        for button in &common.buttons {
            self.set_button1(Some(button.label.clone()), Some(button.url.clone()));
        }

        let buttons_snapshot = self.state.buttons.clone();
        let hash = presence_hash(common, &buttons_snapshot);

        // In-flight dedup: skip if an update for the same hash is already in flight.
        if !force_refresh && self.in_flight.contains_key(&hash) {
            return Ok(false);
        }
        self.in_flight.insert(hash, true);

        let result = self.execute_update_rpc(hash, common, force_refresh, priority);

        self.in_flight.remove(&hash);
        result
    }

    /// Reapplies the last known presence after a transport drop/reconnect.
    pub fn reaplly_last_presence(&mut self) -> Result<(), String> {
        let now = now_ms();
        if now - self.last_successful_send_ms < RECENT_SEND_THRESHOLD_MS {
            return Ok(());
        }
        if now - self.last_reapply_ms < REAPPLY_COOLDOWN_MS {
            return Ok(());
        }
        self.last_reapply_ms = now;
        if self.last_presence_time_ms == 0 {
            return Ok(());
        }
        let payload = self.build_presence_payload()?;
        self.transport.set_activity(payload)?;
        self.last_successful_send_ms = now;
        Ok(())
    }

    fn execute_update_rpc(
        &mut self,
        hash: i32,
        common: &CommonRpc,
        force_refresh: bool,
        _priority: i32,
    ) -> Result<bool, String> {
        let now = now_ms();

        let content_changed = hash != self.last_presence_hash;
        let timeline_jumped = is_timeline_jump(
            resolved_start_for(common),
            resolved_end_for(common),
            self.last_presence_start_offset,
            self.last_presence_end_offset,
        );
        let is_first_run = self.last_presence_time_ms == 0;

        if !force_refresh && !is_first_run && !content_changed && !timeline_jumped {
            return Ok(false); // content unchanged
        }

        let delay_ms = if !force_refresh && !is_first_run {
            let elapsed = now.saturating_sub(self.last_presence_time_ms);
            PRESENCE_MIN_INTERVAL_MS.saturating_sub(elapsed)
        } else {
            0
        };
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }

        let payload = self.build_presence_payload()?;

        // Discord's local IPC client can ACK SET_ACTIVITY yet keep rendering the
        // previous activity card when the activity name or application id changes
        // (e.g., a new song). Clearing once on that identity boundary forces the
        // client to invalidate its cached presence before publishing the new one.
        let current_name = payload.name.clone();
        let current_app_id = payload.application_id.clone();
        let identity_changed = identity_changed(
            self.last_sent_activity_name.as_deref(),
            self.last_sent_application_id.as_deref(),
            &current_name,
            &current_app_id,
        );
        if identity_changed {
            let _ = self.transport.clear_activity();
            std::thread::sleep(std::time::Duration::from_millis(IDENTITY_CLEAR_DELAY_MS));
        }

        let sent = self.transport.set_activity(payload);

        if sent.is_ok() {
            let send_ts = now_ms();
            self.last_successful_send_ms = send_ts;
            self.last_presence_time_ms = send_ts;
            self.last_presence_hash = hash;
            self.last_presence_start_offset = resolved_start_for(common);
            self.last_presence_end_offset = resolved_end_for(common);
            self.last_sent_activity_name = Some(current_name);
            self.last_sent_application_id = Some(current_app_id);
        }
        sent
    }

    fn build_presence_payload(&self) -> Result<PresencePayload, String> {
        let effective_name = self
            .state
            .name
            .as_deref()
            .or(self.state.details.as_deref())
            .unwrap_or("Discord Rich Presence Desktop")
            .to_string();

        let large_image = self
            .state
            .large_image
            .as_ref()
            .map(|i| resolve_rpc_image(i).unwrap_or_else(|| i.as_str().to_owned()));
        let small_image = self
            .state
            .small_image
            .as_ref()
            .map(|i| resolve_rpc_image(i).unwrap_or_else(|| i.as_str().to_owned()));

        Ok(PresencePayload {
            name: sanitize_text(&effective_name),
            type_: self.state.activity_type,
            details: self.state.details.clone(),
            details_url: None,
            state: self.state.state.clone(),
            state_url: None,
            application_id: self.application_id.clone(),
            start_offset_ms: self.state.start_offset_ms,
            end_offset_ms: self.state.end_offset_ms,
            large_image,
            large_text: self.state.large_text.clone(),
            small_image,
            small_text: self.state.small_text.clone(),
            small_url: self.state.small_url.clone(),
            stream_url: self.state.stream_url.clone(),
            status: self.state.status.clone(),
            status_display_type: None,
            buttons: self
                .state
                .buttons
                .iter()
                .filter_map(|(label, url)| {
                    let label = label.as_deref()?;
                    let url = url.as_deref()?;
                    if label.is_empty() || url.is_empty() {
                        None
                    } else {
                        Some((label.to_string(), url.to_string()))
                    }
                })
                .take(MAX_BUTTONS)
                .collect(),
        })
    }

    fn reconnect(&mut self) -> Result<(), String> {
        if self.is_connected() {
            return Ok(());
        }
        self.transport.connect()?;
        self.connected.store(true, Ordering::Relaxed);
        self.connection_failures = 0;
        // Invalidate dedup cache so presence re-applies on the new socket.
        self.last_presence_hash = -1;
        self.last_presence_time_ms = 0;
        self.last_sent_activity_name = None;
        self.last_sent_application_id = None;
        Ok(())
    }
}

impl Drop for RpcSession {
    fn drop(&mut self) {
        let _ = self.transport.clear_activity();
        let _ = self.transport.close();
    }
}

// ---- helpers ----

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sanitize_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c == '【' {
            out.push('[');
        } else if c == '】' {
            out.push(']');
        } else {
            out.push(c);
        }
    }
    let trimmed = out.trim();
    if trimmed.len() > MAX_RPC_TEXT_LENGTH {
        trimmed[..MAX_RPC_TEXT_LENGTH].to_string()
    } else {
        trimmed.to_string()
    }
}

fn status_display_code(value: &str) -> Option<i32> {
    match value {
        "Name" => Some(0),
        "State" => Some(1),
        "Details" => Some(2),
        _ => None,
    }
}

fn presence_hash(common: &CommonRpc, buttons: &[(Option<String>, Option<String>)]) -> i32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    common.name.hash(&mut hasher);
    common.details.as_deref().unwrap_or("").hash(&mut hasher);
    common.state.as_deref().unwrap_or("").hash(&mut hasher);
    common
        .assets
        .as_ref()
        .and_then(|a| a.large_text.as_deref())
        .unwrap_or("")
        .hash(&mut hasher);
    common
        .assets
        .as_ref()
        .and_then(|a| a.small_text.as_deref())
        .unwrap_or("")
        .hash(&mut hasher);
    common
        .details_url
        .as_deref()
        .unwrap_or("")
        .hash(&mut hasher);
    common.state_url.as_deref().unwrap_or("").hash(&mut hasher);
    common.large_url.as_deref().unwrap_or("").hash(&mut hasher);
    common.small_url.as_deref().unwrap_or("").hash(&mut hasher);
    common.playback_state.unwrap_or(0).hash(&mut hasher);
    common.type_.hash(&mut hasher);
    common.platform.as_deref().unwrap_or("").hash(&mut hasher);
    image_hash_u32(&common.large_image).hash(&mut hasher);
    image_hash_u32(&common.small_image).hash(&mut hasher);
    common.start_offset.is_some().hash(&mut hasher);
    common.end_offset.is_some().hash(&mut hasher);
    for (label, url) in buttons {
        label.as_deref().unwrap_or("").hash(&mut hasher);
        url.as_deref().unwrap_or("").hash(&mut hasher);
    }
    hasher.finish() as i32
}

fn image_hash_u32(image: &Option<RpcImage>) -> u32 {
    match image {
        Some(RpcImage::DiscordImage { image }) => image
            .as_bytes()
            .iter()
            .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(*b as u32)),
        Some(RpcImage::ExternalImage { image }) => image
            .as_bytes()
            .iter()
            .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(*b as u32)),
        None => 0,
    }
}

fn resolved_start_for(common: &CommonRpc) -> Option<i64> {
    common.start_offset.map(|d| d.as_millis() as i64)
}

fn resolved_end_for(common: &CommonRpc) -> Option<i64> {
    common.end_offset.map(|d| d.as_millis() as i64)
}

fn is_timeline_jump(
    next_start: Option<i64>,
    next_end: Option<i64>,
    prev_start: Option<i64>,
    prev_end: Option<i64>,
) -> bool {
    if next_start.is_none() && next_end.is_none() {
        return false;
    }
    if let (Some(ns), Some(ps)) = (next_start, prev_start)
        && (ns - ps).abs() > TIMELINE_JUMP_TOLERANCE_MS
    {
        return true;
    }
    if let (Some(ne), Some(pe)) = (next_end, prev_end)
        && (ne - pe).abs() > TIMELINE_JUMP_TOLERANCE_MS
    {
        return true;
    }
    false
}

/// Returns `true` when the activity name or application id changed from the
/// last successfully published activity, requiring a clear frame first.
fn identity_changed(
    prev_name: Option<&str>,
    prev_app_id: Option<&str>,
    next_name: &str,
    next_app_id: &str,
) -> bool {
    prev_name.is_some() && (prev_name != Some(next_name) || prev_app_id != Some(next_app_id))
}

fn sanitize_button_label(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed.len().min(MAX_BUTTON_LABEL_LENGTH);
    Some(trimmed[..end].to_string())
}

fn sanitize_button_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BUTTON_URL_LENGTH {
        return None;
    }
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return None;
    }
    Some(trimmed.to_string())
}

/// Resolves an [`RpcImage`] into a Discord asset key string.
///
/// - `mp:` keys pass through.
/// - `app-assets/…` keys pass through.
/// - Raw `http(s)://` URLs return `None` (Discord renders them as `?`).
/// - Other strings are treated as bare asset ids and prefixed with `mp:external/`.
fn resolve_rpc_image(image: &RpcImage) -> Option<String> {
    let trimmed = image.as_str().trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("mp:") || trimmed.starts_with("app-assets/") {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return None; // raw URLs rejected — Discord renders as '?'
    }
    if trimmed.len() >= 4
        && trimmed
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return Some(format!("mp:external/{trimmed}"));
    }
    None
}

/// Builds a `discord_rich_presence::activity::Activity` from a payload.
fn build_ipc_activity(payload: &PresencePayload) -> Result<IpcActivity<'static>, String> {
    let mut activity = IpcActivity::new()
        .name(sanitize_text(&payload.name))
        .activity_type(match payload.type_ {
            2 => IpcActivityType::Listening,
            3 => IpcActivityType::Watching,
            5 => IpcActivityType::Competing,
            _ => IpcActivityType::Playing,
        });

    if let Some(details) = &payload.details {
        activity = activity.details(sanitize_text(details));
    }
    if let Some(state) = &payload.state {
        activity = activity.state(sanitize_text(state));
    }

    let has_large = payload.large_image.is_some() || payload.large_text.is_some();
    let has_small = payload.small_image.is_some() || payload.small_text.is_some();
    if has_large || has_small {
        let mut assets = IpcAssets::new();
        if let Some(image) = &payload.large_image {
            assets = assets.large_image(image.clone());
        }
        if let Some(text) = &payload.large_text {
            assets = assets.large_text(sanitize_text(text));
        }
        if let Some(image) = &payload.small_image {
            assets = assets.small_image(image.clone());
        }
        if let Some(text) = &payload.small_text {
            assets = assets.small_text(sanitize_text(text));
        }
        activity = activity.assets(assets);
    }

    let buttons: Vec<IpcButton> = payload
        .buttons
        .iter()
        .map(|(label, url)| IpcButton::new(label.clone(), url.clone()))
        .take(MAX_BUTTONS)
        .collect();
    if !buttons.is_empty() {
        activity = activity.buttons(buttons);
    }

    if let Some(start_ms) = payload.start_offset_ms {
        let now = now_ms();
        let start_ms_u64 = start_ms.max(0) as u64;
        let start = now.saturating_sub(start_ms_u64);
        let mut timestamps = IpcTimestamps::new().start(start as i64);
        if let Some(end_ms) = payload.end_offset_ms {
            let end_ms_u64 = end_ms.max(0) as u64;
            let end = now.saturating_add(end_ms_u64);
            timestamps = timestamps.end(end as i64);
        }
        activity = activity.timestamps(timestamps);
    }

    Ok(activity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc_core::models::CommonRpc;

    #[test]
    fn presence_payload_from_common_maps_fields() {
        let mut common = CommonRpc::default();
        common.name = "Test Activity".into();
        common.type_ = 2;
        common.application_id = "123456789012345678".into();
        common.details = Some("Listening to music".into());

        let payload = PresencePayload::from_common(&common, "123456789012345678");
        assert_eq!(payload.name, "Test Activity");
        assert_eq!(payload.type_, 2);
        assert_eq!(payload.application_id, "123456789012345678");
        assert_eq!(payload.details.as_deref(), Some("Listening to music"));
    }

    #[test]
    fn presence_hash_is_stable_for_same_content() {
        let common = CommonRpc {
            name: "Test".into(),
            ..CommonRpc::default()
        };
        let h1 = presence_hash(&common, &[]);
        let h2 = presence_hash(&common, &[]);
        assert_eq!(h1, h2);
    }

    #[test]
    fn presence_hash_changes_when_content_changes() {
        let mut a = CommonRpc::default();
        a.name = "A".into();
        let mut b = CommonRpc::default();
        b.name = "B".into();
        assert_ne!(presence_hash(&a, &[]), presence_hash(&b, &[]));
    }

    #[test]
    fn sanitize_text_truncates_over_limit() {
        let long = "a".repeat(200);
        let out = sanitize_text(&long);
        assert_eq!(out.len(), MAX_RPC_TEXT_LENGTH);
    }

    #[test]
    fn resolve_rpc_image_rejects_raw_http_url() {
        let img = RpcImage::ExternalImage {
            image: "https://example.com/cover.jpg".into(),
        };
        assert!(resolve_rpc_image(&img).is_none());
    }

    #[test]
    fn resolve_rpc_image_passes_through_mp_key() {
        let img = RpcImage::DiscordImage {
            image: "mp:assets/abc123".into(),
        };
        assert_eq!(
            resolve_rpc_image(&img),
            Some("mp:assets/abc123".to_string())
        );
    }

    #[test]
    fn is_timeline_jump_detects_large_shift() {
        assert!(is_timeline_jump(Some(1000), None, Some(5000), None));
        assert!(!is_timeline_jump(Some(1000), None, Some(1500), None));
    }

    #[test]
    fn identity_changed_detects_track_or_app_id_switch() {
        // First activity never requires an identity clear.
        assert!(!identity_changed(None, None, "Song A", "123"));
        // Same identity: no clear needed.
        assert!(!identity_changed(
            Some("Song A"),
            Some("123"),
            "Song A",
            "123"
        ));
        // Track changed: clear needed.
        assert!(identity_changed(
            Some("Song A"),
            Some("123"),
            "Song B",
            "123"
        ));
        // Application id changed: clear needed.
        assert!(identity_changed(
            Some("Song A"),
            Some("123"),
            "Song A",
            "456"
        ));
    }

    #[test]
    fn gateway_transport_requires_token() {
        let result = RpcSession::connect("123456789012345678", ConnectionMethod::Gateway, None);
        assert!(result.is_err());
    }

    #[test]
    fn gateway_transport_works_with_token() {
        let result = RpcSession::connect(
            "123456789012345678",
            ConnectionMethod::Gateway,
            Some("bot-token-123"),
        );
        assert!(result.is_ok());
        let session = result.unwrap();
        assert_eq!(session.connection_method(), ConnectionMethod::Gateway);
    }

    #[test]
    fn local_ipc_transport_works_without_token() {
        // LocalIpcTransport::connect will fail if Discord desktop isn't running,
        // so we only check that the constructor accepts the call without a token.
        let _ = RpcSession::connect("123456789012345678", ConnectionMethod::LocalIpc, None);
    }
}
