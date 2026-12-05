# Discord Rich Presence Desktop (UnOfficial)

A cross-platform desktop client for Windows, macOS and Linux, built with Rust
and Slint. It detects playback from supported system media sessions, browser
tabs and local players, then shares configurable Discord Rich Presence. Media,
Manual and Custom RPC modes use independent desktop sessions and may use
different Discord Application IDs. The app also supports bot Gateway activity,
Discord profile preview and Last.fm, ListenBrainz and Libre.fm scrobbling.

The desktop build does not use Android-only services or APIs. Its operating
system media readers, OAuth URL handler and credential storage are selected
for the current desktop platform.

## Discord connections

- **Activity connection method:** The Connections page defaults to Desktop
  Rich Presence and lets you switch to the optional Bot Gateway method.
- **Desktop Rich Presence:** Connects through Discord's local IPC using a
  public Application ID. Discord desktop must be running; no account token or
  browser login is required to publish activity.
- **Bot Gateway:** Select this method to log in as a Discord bot and update the
  bot's activity.
  This does not change a user's personal profile. Login and logout are
  supported. If "Remember bot token" is enabled, AES-256-GCM encrypted token
  data and its key are stored separately in the operating system credential
  store; there is no plaintext fallback. The Gateway client automatically
  reconnects/resumes recoverable sessions and republishes the current activity
  after a successful resume.
- **OAuth2 account sign-in:** Available directly from Connections and Profile.
  It opens Discord in the system browser and uses authorization code with PKCE
  and the `identify` scope to show a profile
  preview with the display name, username, user ID, avatar and banner. It uses
  Kizzy Enhanced's OAuth Client ID by default; enter your own Client ID to
  override it. The redirect URI is `kizzy://oauth2/callback`. On first sign-in,
  the app registers a per-user OS URL handler for `kizzy://`; this can replace
  an existing default handler for that scheme. The handler relays the callback
  to the running app. OAuth2 is separate from bot login and does not update a user's
  personal activity. The saved access and refresh tokens are stored in the
  operating system credential store; logout attempts to revoke the token and
  clears the local session, reporting any credential-store or revocation
  errors.

OAuth2 credentials are not bot tokens and are never passed to the bot Gateway.
Personal Rich Presence uses Discord desktop IPC; bot activity uses a bot token.

Media RPC can use automatically detected playback or manually entered media.
Turning off the Playing option marks the activity as paused and removes the RPC
timeline; it does not pause the media player. When a browser exposes a page URL,
the app includes canonical media and artist/channel links. The YouTube Music
helper creates a search URL when a canonical URL is unavailable.

To publish a manual activity, open **Manual RPC**, choose **Custom RPC**, fill
in the activity name and optional details/state, then connect to Discord
desktop with the public Application ID from the Discord Developer Portal.
Choose **Media RPC** instead to enter a track or video and its timeline
manually.

Manual and Custom RPC support three timestamp modes: use the media/app
timeline, show elapsed time since the current local midnight, or provide custom
Unix timestamps in milliseconds. Activity text fields also support
`{{media_title}}`, `{{media_artist}}`, `{{media_album}}`, `{{media_duration}}`,
`{{media_position}}`, `{{media_author}}`, `{{media_album_artist}}`,
`{{media_writer}}`, `{{media_composer}}`, `{{playback}}`, `{{media_app}}`,
`{{app_name}}`, `{{battery}}`, `{{media_source}}`, `{{media_site}}`, and
`{{media_kind}}`.
Metadata placeholders resolve only when exposed by the active desktop media
source. Placeholders are expanded when an activity is applied and refreshed
from detected media every two seconds while automatic detection is running.
Refreshes update only the corresponding desktop IPC session; Discord Gateway
supports one activity and is not changed by per-mode template refreshes. Named
Manual and Custom presets are stored separately as
bounded, versioned JSON in the user configuration directory; they contain
presence settings, not credentials.
`{{battery}}` is reported as a percentage when the operating system exposes a
battery (the reported percentages are averaged when multiple batteries are
present); it is empty on desktops without a battery or where battery telemetry
is unavailable.
Manual and Custom RPC include an in-app draft preview; it is a text preview and
does not claim to reproduce Discord's exact rendering.

The Android platform-spoofer option is intentionally not ported. Desktop
Rich Presence uses Discord's local IPC, while Bot Gateway uses an official bot
token; this app does not impersonate a mobile, console, or browser client.

## Scrobbling

The **Scrobbling** page supports Last.fm, ListenBrainz and Libre.fm. Last.fm
and Libre.fm require an API key and secret from [Last.fm's developer page](https://www.last.fm/api/account/create)
or [Libre.fm's API key page](https://libre.fm/api-keys.php) (Libre.fm documents
32-character API keys); enter them and authorize in the browser, then return
to the app and choose **Finish sign-in**.
ListenBrainz uses a user token from
[your settings](https://listenbrainz.org/settings/). All session keys and
tokens are saved in the OS credential store.

Scrobbling uses the current detected or manually entered **Media RPC** track.
The app sends a now-playing update when the track starts, then submits one
listen after half the duration or four minutes, whichever comes first; tracks
shorter than 30 seconds are ignored. Automatically detected playback updates
as it changes; manually entered tracks can be refreshed from the UI.

## Requirements

- Rust 1.95 or newer
- A desktop development environment supported by Slint's Winit backend

## Build and run

From this directory:

```sh
cargo run
```

For an optimized release build:

```sh
cargo build --release
```

The release profile uses size-oriented optimization and link-time optimization.
Measure the generated package and runtime resource use on each target before
making performance claims.

## GitHub releases

Pushing a tag like `slint-v0.1.0` runs the multi-platform release workflow and
publishes a stable GitHub release with native packages for each target below.
Running the workflow manually builds packages without publishing a release.

The Linux x86-64 release includes `.AppImage`, `.deb` and `.rpm` packages.
macOS ARM64 and x86-64 releases include `.dmg` images. Windows x86-64 is
distributed as portable `.zip` and `.7z` archives containing the executable
and this README; both use 7-Zip's maximum compression setting.
The macOS app and Windows executable are unsigned; macOS may require opening
the app through Finder's **Open** command to approve it.
The shared SVG is used for the in-app logo, native window icons where
supported, Linux desktop launchers, and the macOS Dock icon.

## Current targets

The project is configured for Windows x86-64, macOS ARM64 and x86-64, and Linux
x86-64. The release workflow builds on native runners for each target. Each
build still needs runtime and feature validation on its target platform,
including the platform credential store used for encrypted token persistence.