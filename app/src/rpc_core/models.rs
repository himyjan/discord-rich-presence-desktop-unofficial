//! Normalized Discord Rich Presence data models.
//!
//! Modeled directly on Discord's [Social SDK Activity](https://docs.discord.com/developers/discord-social-sdk/development-guides/setting-rich-presence)
//! so every field maps 1:1 to Discord gateway / IPC activity fields.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The single source of truth for what presence *should* be shown on Discord right now.
///
/// Produced by presence sources (media detector, manual/custom forms, gateway bot)
/// and consumed by [`RpcSession`] for transmission over Discord IPC.
///
/// - [name] → activity name
/// - [type] → activity type (0 Playing, 1 Streaming, 2 Listening, 3 Watching, 5 Competing…)
/// - [details] → details line
/// - [details_url] → clickable details URL
/// - [state] → state line
/// - [state_url] → clickable state URL
/// - [application_id] → Discord application id
/// - [start_offset] / [end_offset] → timestamps (elapsed offset from now)
/// - [assets] → large/small artwork + hover text + click URLs
/// - [party] → party/group id and size
/// - [secrets] → join/spectate/match tokens
/// - [buttons] → up to two custom action buttons
/// - [platform] → platform label
/// - [url] → streaming URL (type = 1)
/// - [status_display_type] → which field shows in member-list status text
/// - [status] → online / idle / dnd / invisible
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct DesiredPresence {
    /// Primary activity name shown on Discord (e.g., app name / track title).
    pub name: String,
    /// Activity type id. `0` = Playing, `1` = Streaming, `2` = Listening,
    /// `3` = Watching, `5` = Competing.
    pub type_: i32,
    /// Main activity description (track title / current action).
    pub details: Option<String>,
    /// Optional URL that makes [details] clickable.
    pub details_url: Option<String>,
    /// Secondary status or party state (e.g., "In Queue", "Artist · Album").
    pub state: Option<String>,
    /// Optional URL that makes [state] clickable.
    pub state_url: Option<String>,
    /// Discord application id associated with the activity.
    pub application_id: String,
    /// Parent application id (for embedded activities).
    pub parent_application_id: String,
    /// Elapsed offset from now for the timestamps start field.
    pub start_offset: Option<Duration>,
    /// Remaining offset from now for the timestamps end field.
    pub end_offset: Option<Duration>,
    /// Artwork and hover-label object (large/small image + text + URL).
    pub assets: Option<ActivityAssets>,
    /// Party/group info (id, current/max capacity).
    pub party: Option<ActivityParty>,
    /// Join/spectate/match tokens for game invites and party joins.
    pub secrets: Option<ActivitySecrets>,
    /// Up to two custom action buttons (label + url).
    pub buttons: Vec<ActivityButton>,
    /// Platform label controlling where join buttons apply.
    pub platform: Option<String>,
    /// Activity capability/state flags.
    pub flags: i32,
    /// Streaming URL when using a streaming activity type (type = 1).
    pub url: Option<String>,
    /// Controls which field (name/details/state) is used in the member-list status text.
    pub status_display_type: Option<i32>,
    /// Discord member-list status (online / idle / dnd / invisible).
    pub status: Option<String>,
    /// Originating detection source (for logging / debugging).
    pub source: String,
    /// Epoch-ms when this desire was last updated (internal bookkeeping).
    pub updated_at: u64,
}

#[allow(dead_code)]
impl DesiredPresence {
    /// True when there is nothing meaningful to show (presence should be cleared).
    pub fn is_empty(&self) -> bool {
        self.name.trim().is_empty()
    }
}

/// Artwork and hover-label object for a Discord activity, matching `assets`.
///
/// Image fields accept a Discord asset key (`mp:…`, `app-assets/…`) or an
/// external image URL that gets resolved at the gateway layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct ActivityAssets {
    /// Uploaded asset key or external image URL for the main/large artwork.
    pub large_image: Option<String>,
    /// Hover/tooltip text for the large image.
    pub large_text: Option<String>,
    /// Click target URL associated with the large image.
    pub large_url: Option<String>,
    /// Uploaded asset key or external image URL for the secondary/corner artwork.
    pub small_image: Option<String>,
    /// Hover/tooltip text for the small image.
    pub small_text: Option<String>,
    /// Click target URL associated with the small image.
    pub small_url: Option<String>,
}

/// Party/group info for a Discord activity, matching `party`.
///
/// The (x of y) party counter renders alongside [state] when size is provided.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct ActivityParty {
    /// Identifier shared by members of the same party so invites/joins work consistently.
    pub id: String,
    /// Current party size.
    pub current_size: i32,
    /// Maximum party capacity.
    pub max_size: i32,
}

/// Join/spectate/match tokens for game invites and party joins, matching `secrets`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct ActivitySecrets {
    /// Secret token used when accepting a join request or joining a party.
    pub join: Option<String>,
    /// Secret token used for spectating.
    pub spectate: Option<String>,
    /// Secret token used for match info.
    pub r#match: Option<String>,
}

/// One custom action button for a Discord activity.
///
/// Discord allows up to two buttons per activity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct ActivityButton {
    /// Button label text (max 32 chars).
    pub label: String,
    /// Button target URL (http/https, max 512 chars).
    pub url: String,
}

/// Normalized internal representation of a Discord Rich Presence activity.
///
/// Image fields ([large_image], [small_image]) hold unresolved [`RpcImage`]
/// sources that are resolved to Discord asset keys at the session layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct CommonRpc {
    /// Primary activity name displayed on the presence.
    pub name: String,
    /// Discord activity type id (`0` = Playing, `1` = Streaming, `2` = Listening,
    /// `3` = Watching, `5` = Competing).
    pub type_: i32,
    /// Main activity description (track title / current action).
    pub details: Option<String>,
    /// Optional URL that makes [details] clickable.
    pub details_url: Option<String>,
    /// Secondary status or party state.
    pub state: Option<String>,
    /// Optional URL that makes [state] clickable.
    pub state_url: Option<String>,
    /// Application id associated with the activity.
    pub application_id: String,
    /// Parent application id (for embedded activities).
    pub parent_application_id: String,
    /// Elapsed offset from now for the timestamps start field.
    pub start_offset: Option<Duration>,
    /// Remaining offset from now for the timestamps end field.
    pub end_offset: Option<Duration>,
    /// Pre-resolved artwork and hover-label object.
    pub assets: Option<ActivityAssets>,
    /// Party/group info (id, current/max capacity).
    pub party: Option<ActivityParty>,
    /// Join/spectate/match tokens.
    pub secrets: Option<ActivitySecrets>,
    /// Up to two custom action buttons.
    pub buttons: Vec<ActivityButton>,
    /// Platform label for the activity.
    pub platform: Option<String>,
    /// Activity capability/state flags.
    pub flags: i32,
    /// Streaming URL when using a streaming activity type (type = 1).
    pub url: Option<String>,
    /// Controls which field is used in the member-list status text.
    pub status_display_type: Option<i32>,
    /// Discord member-list status.
    pub status: Option<String>,
    /// Originating detection source (for logging / debugging).
    pub source: String,
    /// Unresolved large artwork source. Resolved at gateway layer.
    pub large_image: Option<RpcImage>,
    /// Unresolved small artwork source. Resolved at gateway layer.
    pub small_image: Option<RpcImage>,
    /// Hover/tooltip text for the large image.
    pub large_text: Option<String>,
    /// Hover/tooltip text for the small image.
    pub small_text: Option<String>,
    /// Click target URL associated with the large image.
    pub large_url: Option<String>,
    /// Click target URL associated with the small image.
    pub small_url: Option<String>,
    /// Channel URL used when the small image links to a channel.
    pub small_image_channel_url: Option<String>,
    /// Raw package identifier from the source tracker.
    pub package_name: String,
    /// Clean package name of the source app without legacy prefixes.
    pub app_package: String,
    /// Human-readable application name (e.g., "YouTube Music").
    pub app_name: String,
    /// Direct track/video/stream URL when available.
    pub media_url: Option<String>,
    /// Direct album URL used as a fallback link (media RPC).
    pub album_url: Option<String>,
    /// Direct playlist URL preferred for cover/playlist links (media RPC).
    pub playlist_url: Option<String>,
    /// `true` when [large_text] holds a playlist name rather than an album.
    pub large_text_is_playlist: bool,
    /// Direct artist or channel URL used as a final link fallback (media RPC).
    pub channel_url: Option<String>,
    /// Android `PlaybackState` constant describing current playback status.
    pub playback_state: Option<i32>,
    /// Media RPC only: playback is paused right now.
    pub paused: bool,
    /// Media RPC only: where playback was paused (epoch ms).
    pub paused_position_ms: Option<i64>,
    /// Current party/lobby size when party metadata is active.
    pub party_current_size: Option<i32>,
    /// Maximum party/lobby size when party metadata is active.
    pub party_max_size: Option<i32>,
    /// `true` when media session metadata indicates a music track.
    pub is_music_metadata: bool,
}

#[allow(dead_code)]
impl CommonRpc {
    /// Converts this [`CommonRpc`] into a domain-level [`DesiredPresence`].
    pub fn to_desired_presence(&self) -> DesiredPresence {
        DesiredPresence {
            name: self.name.clone(),
            type_: self.type_,
            details: self.details.clone(),
            details_url: self.details_url.clone(),
            state: self.state.clone(),
            state_url: self.state_url.clone(),
            application_id: self.application_id.clone(),
            parent_application_id: self.parent_application_id.clone(),
            start_offset: self.start_offset,
            end_offset: self.end_offset,
            assets: self.assets.clone().map(|a| ActivityAssets {
                large_url: a.large_url.or(self.large_url.clone()),
                small_url: a.small_url.or(self.small_url.clone()),
                ..a
            }),
            party: self.party.clone(),
            secrets: self.secrets.clone(),
            buttons: self.buttons.clone(),
            platform: self.platform.clone(),
            flags: self.flags,
            url: self.url.clone(),
            status_display_type: self.status_display_type,
            status: self.status.clone(),
            source: self.source.clone(),
            updated_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        }
    }
}

/// Image reference model for Rich Presence payloads and previews.
///
/// - Remote `http(s)://` URLs are resolved into Discord `mp:external/…` asset keys.
/// - Local/manual override images (file URIs or raw asset ids) are normalized
///   into canonical Discord asset references.
/// - Raw `http(s)://` URLs are never sent directly to Discord (they render as `?`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub enum RpcImage {
    /// An already-resolved Discord asset reference (or a bare asset id).
    /// No bytes are uploaded and no network call is made.
    DiscordImage { image: String },
    /// Resolves an external or manual override image into a canonical Discord asset key:
    /// - Existing `mp:` keys pass through.
    /// - Remote `http(s)://` URLs resolve via repository into `mp:external/…`.
    /// - Local Android/file URIs upload via repository and normalize to an `mp:` key.
    ExternalImage { image: String },
}

impl Default for RpcImage {
    fn default() -> Self {
        RpcImage::DiscordImage {
            image: String::new(),
        }
    }
}

#[allow(dead_code)]
impl RpcImage {
    /// Returns the raw underlying string, if any.
    pub fn as_str(&self) -> &str {
        match self {
            RpcImage::DiscordImage { image } => image,
            RpcImage::ExternalImage { image } => image,
        }
    }

    /// True when the wrapped string is empty or whitespace-only.
    pub fn is_blank(&self) -> bool {
        self.as_str().trim().is_empty()
    }
}

/// Known Discord activity type ids.
pub mod activity_type {
    pub const PLAYING: i32 = 0;
    pub const STREAMING: i32 = 1;
    pub const LISTENING: i32 = 2;
    pub const WATCHING: i32 = 3;
    pub const COMPETING: i32 = 5;

    /// All standard Rich Presence card types.
    pub const KNOWN: [i32; 5] = [PLAYING, STREAMING, LISTENING, WATCHING, COMPETING];
}

/// How a Discord presence session connects and authenticates.
///
/// The connection method is orthogonal to the RPC type. OAuth2 authenticates
/// as a user via Discord OAuth2 (token stored at rest AES-256-GCM encrypted in
/// `token_store`). Gateway authenticates as a bot over Discord's Gateway
/// WebSocket. LocalIpc connects to the locally installed Discord desktop app
/// over IPC (no token required).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ConnectionMethod {
    #[default]
    OAuth2,
    Gateway,
    LocalIpc,
}

#[allow(dead_code)]
impl ConnectionMethod {
    pub fn label(self) -> &'static str {
        match self {
            ConnectionMethod::OAuth2 => "OAuth2",
            ConnectionMethod::Gateway => "Gateway",
            ConnectionMethod::LocalIpc => "Local Discord App (IPC)",
        }
    }
}

/// Status display type ids (which field shows in member-list status text).
#[allow(dead_code)]
pub mod status_display {
    pub const NAME: i32 = 0;
    pub const DETAILS: i32 = 1;
    pub const STATE: i32 = 2;
}
