//! Per-instance Discord IPC session (`RpcSession`).
//!
//! Mirrors Kizzy-Enhanced's `KizzyRPC`: owns a [`DiscordIpcClient`], assembles
//! presence payloads, enforces rate limiting and deduplication, and reapplies
//! presence on reconnect. Each session is isolated so Media, Manual, Custom and
//! Gateway RPC instances run in parallel without sharing a socket.

use crate::rpc_core::models::{activity_type, CommonRpc, RpcImage};
use crate::rpc_core::pacer::RpcPacer;
use discord_rich_presence::activity::{
    Activity as IpcActivity, ActivityType as IpcActivityType, Assets as IpcAssets,
    Button as IpcButton, StatusDisplayType as IpcStatusDisplayType, Timestamps as IpcTimestamps,
};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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

/// A single isolated Discord IPC presence session.
///
/// Owns the [`DiscordIpcClient`] socket, tracks the last sent presence for
/// deduplication, and applies rate limiting via [`RpcPacer`].
pub struct RpcSession {
    application_id: String,
    client: DiscordIpcClient,
    pacer: RpcPacer,
    connected: AtomicBool,
    connection_failures: u32,
    last_successful_send_ms: u64,
    last_reapply_ms: u64,
    last_presence_hash: i32,
    last_presence_time_ms: u64,
    last_presence_start_offset: Option<i64>,
    last_presence_end_offset: Option<i64>,
    /// Cached builder state applied on each `update_rpc` call.
    state: SessionState,
    /// In-flight update deduplication keyed by payload hash.
    in_flight: HashMap<i32, bool>,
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
    application_id_override: Option<String>,
    stream_url: Option<String>,
    buttons: Vec<(Option<String>, Option<String>)>,
}

impl RpcSession {
    /// Creates a new session for `application_id` and connects to Discord IPC.
    pub fn connect(application_id: &str) -> Result<Self, String> {
        let mut client = DiscordIpcClient::new(application_id);
        client
            .connect()
            .map_err(|error| format!("Could not connect to Discord desktop: {error}"))?;

        Ok(Self {
            application_id: application_id.to_owned(),
            client,
            pacer: RpcPacer::new(PRESENCE_MIN_INTERVAL_MS, 14_500, "rpc_session"),
            connected: AtomicBool::new(true),
            connection_failures: 0,
            last_successful_send_ms: 0,
            last_reapply_ms: 0,
            last_presence_hash: -1,
            last_presence_time_ms: 0,
            last_presence_start_offset: None,
            last_presence_end_offset: None,
            state: SessionState::default(),
            in_flight: HashMap::new(),
        })
    }

    /// Returns true when the underlying IPC socket is connected.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Clears the active Discord presence by sending an empty activity.
    pub fn clear_presence(&mut self) -> Result<(), String> {
        self.client
            .clear_activity()
            .map_err(|error| error.to_string())?;
        self.last_presence_hash = -1;
        self.last_presence_time_ms = 0;
        self.last_presence_start_offset = None;
        self.last_presence_end_offset = None;
        self.state = SessionState::default();
        self.pacer.reset();
        Ok(())
    }

    /// Closes the IPC connection.
    pub fn close(&mut self) -> Result<(), String> {
        self.client
            .close()
            .map_err(|error| error.to_string())?;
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

    pub fn set_application_id(&mut self, application_id: Option<String>) -> &mut Self {
        self.state.application_id_override = application_id.filter(|s| !s.trim().is_empty());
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
            self.state
                .buttons.push((clean_label, clean_url));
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
        self.set_small_image(
            common.small_image.clone(),
            common.small_text.clone(),
        );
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
        self.set_application_id(Some(common.application_id.clone()));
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
        let activity = self.build_ipc_activity()?;
        self.client
            .set_activity(activity)
            .map_err(|error| error.to_string())?;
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

        // Reuse prior timestamps when content and timeline stay within tolerance.
        let can_reuse_timestamps =
            !force_refresh && !is_first_run && !content_changed && !timeline_jumped;
        let _ = can_reuse_timestamps; // timestamps are anchored by build_ipc_activity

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

        let activity = self.build_ipc_activity()?;
        let sent = self
            .client
            .set_activity(activity)
            .map_err(|error| error.to_string());

        if sent.is_ok() {
            let send_ts = now_ms();
            self.last_successful_send_ms = send_ts;
            self.last_presence_time_ms = send_ts;
            self.last_presence_hash = hash;
            self.last_presence_start_offset = resolved_start_for(common);
            self.last_presence_end_offset = resolved_end_for(common);
        }
        sent.map(|()| true)
    }

    fn build_ipc_activity(&self) -> Result<IpcActivity<'static>, String> {
        let effective_name = self
            .state
            .name
            .as_deref()
            .or(self.state.details.as_deref())
            .unwrap_or("Discord Rich Presence Desktop")
            .to_string();

        let mut activity = IpcActivity::new()
            .name(sanitize_text(&effective_name))
            .activity_type(match self.state.activity_type {
                2 => IpcActivityType::Listening,
                3 => IpcActivityType::Watching,
                5 => IpcActivityType::Competing,
                _ => IpcActivityType::Playing,
            });

        if let Some(details) = &self.state.details {
            activity = activity.details(sanitize_text(details));
        }
        if let Some(state) = &self.state.state {
            activity = activity.state(sanitize_text(state));
        }

        // Build assets (large + small).
        let has_large = self.state.large_image.is_some() || self.state.large_text.is_some();
        let has_small = self.state.small_image.is_some() || self.state.small_text.is_some();
        if has_large || has_small {
            let mut assets = IpcAssets::new();
            if let Some(image) = &self.state.large_image {
                if let Some(resolved) = resolve_rpc_image(image) {
                    assets = assets.large_image(resolved);
                }
            }
            if let Some(text) = &self.state.large_text {
                assets = assets.large_text(sanitize_text(text));
            }
            if let Some(image) = &self.state.small_image {
                if let Some(resolved) = resolve_rpc_image(image) {
                    assets = assets.small_image(resolved);
                }
            }
            if let Some(text) = &self.state.small_text {
                assets = assets.small_text(sanitize_text(text));
            }
            activity = activity.assets(assets);
        }

        if let Some(status_str) = self.state.status.as_deref() {
            if let Some(code) = status_display_code(status_str) {
                activity = activity.status_display_type(match code {
                    1 => IpcStatusDisplayType::State,
                    2 => IpcStatusDisplayType::Details,
                    _ => IpcStatusDisplayType::Name,
                });
            }
        }

        let buttons: Vec<IpcButton> = self
            .state
            .buttons
            .iter()
            .filter_map(|(label, url)| {
                let label = label.as_deref()?;
                let url = url.as_deref()?;
                if label.is_empty() || url.is_empty() {
                    None
                } else {
                    Some(IpcButton::new(label.to_string(), url.to_string()))
                }
            })
            .take(MAX_BUTTONS)
            .collect();
        if !buttons.is_empty() {
            activity = activity.buttons(buttons);
        }

        // Timestamps: convert stored ms offsets to absolute epoch ms.
        if let Some(start_ms) = self.state.start_offset_ms {
            let now = now_ms();
            let start_ms_u64 = start_ms.max(0) as u64;
            let start = now.saturating_sub(start_ms_u64);
            let mut timestamps = IpcTimestamps::new().start(start as i64);
            if let Some(end_ms) = self.state.end_offset_ms {
                let end_ms_u64 = end_ms.max(0) as u64;
                let end = now.saturating_add(end_ms_u64);
                timestamps = timestamps.end(end as i64);
            }
            activity = activity.timestamps(timestamps);
        }

        Ok(activity)
    }

    fn reconnect(&mut self) -> Result<(), String> {
        if self.is_connected() {
            return Ok(());
        }
        let mut client = DiscordIpcClient::new(&self.application_id);
        client
            .connect()
            .map_err(|error| format!("Failed to reconnect Discord IPC: {error}"))?;
        self.client = client;
        self.connected.store(true, Ordering::Relaxed);
        self.connection_failures = 0;
        // Invalidate dedup cache so presence re-applies on the new socket.
        self.last_presence_hash = -1;
        self.last_presence_time_ms = 0;
        Ok(())
    }
}

impl Drop for RpcSession {
    fn drop(&mut self) {
        let _ = self.client.clear_activity();
        let _ = self.client.close();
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
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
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
    common.details_url.as_deref().unwrap_or("").hash(&mut hasher);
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
        Some(RpcImage::DiscordImage { image }) => image.as_bytes().iter().fold(0u32, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(*b as u32)
        }),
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
    if let (Some(ns), Some(ps)) = (next_start, prev_start) {
        if (ns - ps).abs() > TIMELINE_JUMP_TOLERANCE_MS {
            return true;
        }
    }
    if let (Some(ne), Some(pe)) = (next_end, prev_end) {
        if (ne - pe).abs() > TIMELINE_JUMP_TOLERANCE_MS {
            return true;
        }
    }
    false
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
        && trimmed.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return Some(format!("mp:external/{trimmed}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(resolve_rpc_image(&img), Some("mp:assets/abc123".to_string()));
    }

    #[test]
    fn is_timeline_jump_detects_large_shift() {
        assert!(is_timeline_jump(Some(1000), None, Some(5000), None));
        assert!(!is_timeline_jump(Some(1000), None, Some(1500), None));
    }
}
