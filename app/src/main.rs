#![allow(dead_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bot_gateway;
mod discord_rpc;
mod localization;
mod media_detector;
mod oauth;
mod oauth_protocol;
mod presence;
mod presence_settings;
mod rpc_core;
mod rpc_settings;
mod scrobbling;
mod token_store;
mod tray;
mod urls;

use bot_gateway::Command as GatewayCommand;
use discord_rpc::{Command as RpcCommand, Mode as RpcMode};
use localization::Localizer;
use oauth::Command as OAuthCommand;
use presence::{
    DetectedMedia, PresenceDraft, TimestampMode, apply_media_placeholders, presence_from_detected,
    youtube_music_search_url,
};
use presence_settings::PresetMode;
use rpc_core::models::ConnectionMethod;
use scrobbling::{Command as ScrobbleCommand, Provider as ScrobbleProvider, ScrobbleTrack};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use zeroize::Zeroizing;

/// Independent on/off flags for the separate desktop RPC sessions,
/// plus the selected connection method (OAuth2 / Gateway / Local IPC).
pub(crate) struct RpcModeFlags {
    media: Arc<AtomicBool>,
    manual: Arc<AtomicBool>,
    custom: Arc<AtomicBool>,
    app_detection: Arc<AtomicBool>,
    connection_method: Arc<std::sync::Mutex<ConnectionMethod>>,
}

impl Default for RpcModeFlags {
    fn default() -> Self {
        Self {
            media: Arc::new(AtomicBool::new(false)),
            manual: Arc::new(AtomicBool::new(false)),
            custom: Arc::new(AtomicBool::new(false)),
            app_detection: Arc::new(AtomicBool::new(false)),
            connection_method: Arc::new(std::sync::Mutex::new(ConnectionMethod::default())),
        }
    }
}

impl RpcModeFlags {
    pub(crate) fn set(&self, mode: RpcMode, value: bool) {
        let flag = match mode {
            RpcMode::Media => &self.media,
            RpcMode::Manual => &self.manual,
            RpcMode::Custom => &self.custom,
            RpcMode::AppDetection => &self.app_detection,
        };
        flag.store(value, Ordering::Relaxed);
    }

    /// Returns the currently selected connection method.
    pub(crate) fn connection_method(&self) -> ConnectionMethod {
        *self.connection_method.lock().unwrap()
    }

    /// Sets the connection method (OAuth2 / Gateway / Local IPC).
    pub(crate) fn set_connection_method(&self, method: ConnectionMethod) {
        *self.connection_method.lock().unwrap() = method;
    }

    fn any(&self) -> bool {
        self.media.load(Ordering::Relaxed)
            || self.manual.load(Ordering::Relaxed)
            || self.custom.load(Ordering::Relaxed)
            || self.app_detection.load(Ordering::Relaxed)
    }
}

slint::include_modules!();

#[cfg(target_os = "macos")]
fn set_macos_application_icon() -> Result<(), Box<dyn std::error::Error>> {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    const ICON_SVG: &[u8] =
        include_bytes!("../packaging/discord-rich-presence-desktop-unofficial.svg");

    let main_thread = MainThreadMarker::new().ok_or_else(|| {
        std::io::Error::other("Could not set the macOS app icon outside the main thread.")
    })?;
    let icon_data =
        unsafe { NSData::dataWithBytes_length(ICON_SVG.as_ptr().cast(), ICON_SVG.len()) };
    let icon = NSImage::initWithData(NSImage::alloc(), &icon_data).ok_or_else(|| {
        std::io::Error::other(
            "Could not load the Discord Rich Presence Desktop (UnOfficial) SVG app icon on macOS.",
        )
    })?;
    let application = NSApplication::sharedApplication(main_thread);
    unsafe {
        application.setApplicationIconImage(Some(&icon));
    }
    Ok(())
}

fn register_application_fonts() {
    use slint::fontique_012::fontique;
    let mut collection = fontique::Collection::new(fontique::CollectionOptions {
        system_fonts: true,
        ..Default::default()
    });
    let fonts = [
        include_bytes!("../assets/fonts/google_sans_text_regular.ttf").as_slice(),
        include_bytes!("../assets/fonts/google_sans_text_medium.ttf").as_slice(),
        include_bytes!("../assets/fonts/google_sans_text_bold.ttf").as_slice(),
        include_bytes!("../assets/fonts/google_sans_display_bold.ttf").as_slice(),
    ];
    let mut family_ids = Vec::new();
    for data in fonts {
        let blob = fontique::Blob::new(Arc::new(data.to_vec()));
        for (family, _) in collection.register_fonts(blob, None) {
            if !family_ids.contains(&family) {
                family_ids.push(family);
            }
        }
    }
    collection.set_generic_families(fontique::GenericFamily::SansSerif, family_ids.into_iter());
    if let Err(error) = slint::fontique_012::set_shared_collection(collection) {
        eprintln!("Could not register Google Sans fonts: {error}");
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(callback_uri) = oauth_protocol::callback_argument() {
        oauth_protocol::forward_callback(&callback_uri).map_err(std::io::Error::other)?;
        return Ok(());
    }

    register_application_fonts();
    let window = MainWindow::new()?;
    let rpc_modes = Arc::new(RpcModeFlags::default());
    match rpc_settings::load() {
        Ok(ids) => {
            window.set_rpc_media_application_id(ids.media.into());
            window.set_rpc_manual_application_id(ids.manual.into());
            window.set_rpc_custom_application_id(ids.custom.into());
        }
        Err(error) => window.set_rpc_mode_status(error.into()),
    }
    let (rpc_settings_tx, rpc_settings_rx) = mpsc::channel();
    let rpc_settings_ui = window.as_weak();
    let rpc_settings_worker = thread::Builder::new()
        .name("rpc-settings".into())
        .spawn(move || rpc_settings::run_worker(rpc_settings_rx, rpc_settings_ui))?;
    let localizer = Arc::new(Localizer::bundled());
    let localization = window.global::<AppLocalization>();
    localization.set_language_options(ModelRc::new(VecModel::from_iter(
        localizer
            .languages()
            .iter()
            .map(|language| SharedString::from(language.label.as_str())),
    )));
    let translate_localizer = Arc::clone(&localizer);
    localization.on_translate(move |locale, source| {
        translate_localizer
            .translate(locale.as_str(), source.as_str())
            .into()
    });
    let saved_language = localizer.load_saved_language();
    localization.set_current_locale(saved_language.clone().into());
    if let Some(label) = localizer.label_for_code(&saved_language) {
        localization.set_selected_language(label.into());
    }

    let language_window = window.as_weak();
    let selected_localizer = Arc::clone(&localizer);
    localization.on_language_selected(move |label| {
        let Some(code) = selected_localizer.code_for_label(label.as_str()) else {
            eprintln!("Ignoring unsupported language selection: {label}");
            return;
        };
        let code = code.to_owned();
        let Some(window) = language_window.upgrade() else {
            return;
        };
        let localization = window.global::<AppLocalization>();
        localization.set_selected_language(label);
        localization.set_current_locale(code.clone().into());
        if let Err(error) = selected_localizer.save_language(&code) {
            eprintln!("Could not save the selected language: {error}");
        }
    });

    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id("discord-rich-presence-desktop-unofficial")?;
    #[cfg(target_os = "macos")]
    let _macos_icon_timer = {
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(500),
            || {
                if let Err(error) = set_macos_application_icon() {
                    eprintln!("Could not set the macOS Dock icon: {error}");
                }
            },
        );
        timer
    };
    if let Err(error) = restore_saved_token(&window) {
        window.set_gateway_status(error.into());
    }

    let (rpc_tx, rpc_rx) = mpsc::channel();
    let rpc_ui = window.as_weak();
    let rpc_worker_modes = Arc::clone(&rpc_modes);
    let rpc_worker = thread::Builder::new()
        .name("discord-rich-presence".into())
        .spawn(move || discord_rpc::run_worker(rpc_rx, rpc_ui, rpc_worker_modes))?;

    let (gateway_tx, gateway_rx) = mpsc::channel();
    let gateway_ui = window.as_weak();
    let gateway_worker = thread::Builder::new()
        .name("discord-bot-gateway".into())
        .spawn(move || bot_gateway::run_worker(gateway_rx, gateway_ui))?;

    let (oauth_tx, oauth_rx) = mpsc::channel();
    let oauth_ui = window.as_weak();
    let oauth_stopping = Arc::new(AtomicBool::new(false));
    let oauth_worker_stopping = oauth_stopping.clone();
    let oauth_cancel_login = Arc::new(AtomicBool::new(false));
    let oauth_worker_cancel_login = oauth_cancel_login.clone();
    let oauth_worker = thread::Builder::new()
        .name("discord-oauth2".into())
        .spawn(move || {
            oauth::run_worker(
                oauth_rx,
                oauth_ui,
                oauth_worker_stopping,
                oauth_worker_cancel_login,
            )
        })?;

    let (scrobble_tx, scrobble_rx) = mpsc::channel();
    let scrobble_ui = window.as_weak();
    let scrobble_worker = thread::Builder::new()
        .name("music-scrobbling".into())
        .spawn(move || scrobbling::run_worker(scrobble_rx, scrobble_ui))?;

    let (detector_tx, detector_rx) = mpsc::channel();
    let detector_ui = window.as_weak();
    let detector_rpc_tx = rpc_tx.clone();
    let detector_gateway_tx = gateway_tx.clone();
    let detector_scrobble_tx = scrobble_tx.clone();
    let detector_media_enabled = Arc::clone(&rpc_modes.media);
    let detector_manual_enabled = Arc::clone(&rpc_modes.manual);
    let detector_custom_enabled = Arc::clone(&rpc_modes.custom);
    let detector_app_detection_enabled = Arc::clone(&rpc_modes.app_detection);
    let detector_worker =
        thread::Builder::new()
            .name("media-detector".into())
            .spawn(move || {
                media_detector::run_worker(media_detector::DetectorWorkerConfig {
                    rx: detector_rx,
                    ui: detector_ui,
                    rpc_tx: detector_rpc_tx,
                    gateway_tx: detector_gateway_tx,
                    scrobble_tx: detector_scrobble_tx,
                    media_rpc_enabled: detector_media_enabled,
                    manual_rpc_enabled: detector_manual_enabled,
                    custom_rpc_enabled: detector_custom_enabled,
                    app_detection_enabled: detector_app_detection_enabled,
                })
            })?;

    let connect_tx = rpc_tx.clone();
    let connect_detector_tx = detector_tx.clone();
    let connect_scrobble_tx = scrobble_tx.clone();
    let connect_flags = Arc::clone(&rpc_modes);
    let connect_ui = window.as_weak();
    window.on_connect_requested(move || {
        let Some(window) = connect_ui.upgrade() else {
            return;
        };
        match presence_from_ui(&window) {
            Ok(presence) => {
                if !application_id_is_unique(&window, RpcMode::Manual, &connect_flags) {
                    window.set_connection_status(
                        "Manual RPC needs a different Discord Application ID.".into(),
                    );
                    return;
                }
                let template = match presence_template_from_ui(&window, RpcMode::Manual) {
                    Ok(template) => template,
                    Err(error) => {
                        window.set_connection_status(error.into());
                        return;
                    }
                };
                if let Err(error) = connect_tx.send(RpcCommand::Start {
                    mode: RpcMode::Manual,
                    application_id: rpc_application_id_for_mode(&window, RpcMode::Manual),
                    presence: Some(presence),
                }) {
                    window.set_connected(false);
                    window.set_connecting(false);
                    window.set_connection_status(format!("Could not connect: {error}").into());
                } else {
                    connect_flags.set(RpcMode::Manual, true);
                    set_rpc_mode_enabled(&window, RpcMode::Manual, true);
                    if let Err(error) =
                        set_presence_template(&connect_detector_tx, RpcMode::Manual, template)
                    {
                        window.set_rpc_mode_status(error.into());
                    }
                    set_scrobble_track(&connect_scrobble_tx, &window);
                }
            }
            Err(error) => {
                window.set_connecting(false);
                window.set_connection_status(error.into());
            }
        }
    });

    let disconnect_tx = rpc_tx.clone();
    let disconnect_detector_tx = detector_tx.clone();
    let disconnect_flags = Arc::clone(&rpc_modes);
    let disconnect_ui = window.as_weak();
    window.on_disconnect_requested(move || {
        if let Some(window) = disconnect_ui.upgrade() {
            if let Err(error) = disconnect_tx.send(RpcCommand::Stop(RpcMode::Manual)) {
                window.set_connecting(false);
                window.set_connection_status(format!("Could not disconnect: {error}").into());
            } else {
                disconnect_flags.set(RpcMode::Manual, false);
                set_rpc_mode_enabled(&window, RpcMode::Manual, false);
                if let Err(error) =
                    set_presence_template(&disconnect_detector_tx, RpcMode::Manual, None)
                {
                    window.set_rpc_mode_status(error.into());
                }
            }
        }
    });

    let update_rpc_tx = rpc_tx.clone();
    let update_detector_tx = detector_tx.clone();
    let update_gateway_tx = gateway_tx.clone();
    let update_scrobble_tx = scrobble_tx.clone();
    let update_rpc_flags = Arc::clone(&rpc_modes);
    let update_ui = window.as_weak();
    window.on_presence_update_requested(move || {
        let Some(window) = update_ui.upgrade() else {
            return;
        };
        match presence_from_ui(&window) {
            Ok(presence) => {
                let rpc_result = update_rpc_tx.send(RpcCommand::Update {
                    mode: RpcMode::Manual,
                    presence: presence.clone(),
                });
                let gateway_result =
                    update_gateway_tx.send(GatewayCommand::UpdatePresence(presence));
                let rpc_updated = rpc_result.is_ok();
                if let Err(error) = rpc_result {
                    window.set_connection_status(
                        format!("Could not update desktop RPC: {error}").into(),
                    );
                }
                if let Err(error) = gateway_result {
                    window.set_gateway_status(
                        format!("Could not update bot activity: {error}").into(),
                    );
                }
                if rpc_updated && update_rpc_flags.manual.load(Ordering::Relaxed) {
                    match presence_template_from_ui(&window, RpcMode::Manual) {
                        Ok(template) => {
                            if let Err(error) = set_presence_template(
                                &update_detector_tx,
                                RpcMode::Manual,
                                template,
                            ) {
                                window.set_rpc_mode_status(error.into());
                            }
                        }
                        Err(error) => window.set_connection_status(error.into()),
                    }
                }
                set_scrobble_track(&update_scrobble_tx, &window);
            }
            Err(error) => window.set_connection_status(error.into()),
        }
    });

    let link_ui = window.as_weak();
    window.on_generate_youtube_music_link(move || {
        if let Some(window) = link_ui.upgrade() {
            let title = window.get_media_title().to_string();
            let artist = window.get_media_artist().to_string();
            let album = window.get_media_album().to_string();
            let query = [title.as_str(), artist.as_str(), album.as_str()]
                .into_iter()
                .filter(|value| !value.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let url = youtube_music_search_url(&query, &window.get_media_kind());
            window.set_button1_url(url.into());
            if window.get_button1_label().trim().is_empty() {
                window.set_button1_label("Open in YouTube Music".into());
            }
        }
    });

    let login_tx = gateway_tx.clone();
    let login_scrobble_tx = scrobble_tx.clone();
    let login_ui = window.as_weak();
    window.on_gateway_login_requested(move || {
        let Some(window) = login_ui.upgrade() else {
            return;
        };
        match presence_from_ui(&window) {
            Ok(presence) => {
                let command = GatewayCommand::Login {
                    token: Zeroizing::new(window.get_gateway_token().to_string()),
                    remember: window.get_remember_gateway_token(),
                    presence,
                };
                if let Err(error) = login_tx.send(command) {
                    window.set_gateway_connecting(false);
                    window.set_gateway_status(format!("Could not start bot login: {error}").into());
                } else {
                    window.set_gateway_token("".into());
                    set_scrobble_track(&login_scrobble_tx, &window);
                }
            }
            Err(error) => {
                window.set_gateway_connecting(false);
                window.set_gateway_status(error.into());
            }
        }
    });

    let logout_tx = gateway_tx.clone();
    let logout_ui = window.as_weak();
    window.on_gateway_logout_requested(move || {
        if let Err(error) = logout_tx.send(GatewayCommand::Logout)
            && let Some(window) = logout_ui.upgrade()
        {
            window.set_gateway_connecting(false);
            window.set_gateway_status(format!("Could not log out: {error}").into());
        }
    });

    let oauth_login_tx = oauth_tx.clone();
    let oauth_login_ui = window.as_weak();
    let oauth_cancel_login_on_start = oauth_cancel_login.clone();
    window.on_oauth_login_requested(move || {
        let Some(window) = oauth_login_ui.upgrade() else {
            return;
        };
        oauth_cancel_login_on_start.store(false, Ordering::Relaxed);
        if let Err(error) =
            oauth_login_tx.send(OAuthCommand::Login(window.get_application_id().to_string()))
        {
            window.set_oauth_connecting(false);
            window
                .set_oauth_status(format!("Could not start Discord OAuth2 login: {error}").into());
        }
    });

    let oauth_logout_tx = oauth_tx.clone();
    let oauth_logout_ui = window.as_weak();
    window.on_oauth_logout_requested(move || {
        if let Err(error) = oauth_logout_tx.send(OAuthCommand::Logout)
            && let Some(window) = oauth_logout_ui.upgrade()
        {
            window.set_oauth_connecting(false);
            window.set_oauth_status(format!("Could not log out of Discord: {error}").into());
        }
    });

    let cancel_login_ui = window.as_weak();
    window.on_oauth_cancel_requested(move || {
        oauth_cancel_login.store(true, Ordering::Relaxed);
        if let Some(window) = cancel_login_ui.upgrade() {
            window.set_oauth_status("Canceling browser sign-in...".into());
        }
    });

    let open_oauth_link_ui = window.as_weak();
    window.on_oauth_open_authorize_url_requested(move || {
        let Some(window) = open_oauth_link_ui.upgrade() else {
            return;
        };
        let authorize_url = window.get_oauth_authorize_url().to_string();
        match oauth::open_authorization_url(&authorize_url) {
            Ok(()) => {
                window.set_oauth_status("Opened the Discord sign-in link in your browser.".into())
            }
            Err(error) => window.set_oauth_status(
                format!("Could not open the browser: {error}. Copy the link above into a browser.")
                    .into(),
            ),
        }
    });

    let scrobble_lastfm_authorize_tx = scrobble_tx.clone();
    let scrobble_lastfm_authorize_ui = window.as_weak();
    window.on_scrobble_lastfm_authorize_requested(move || {
        let Some(window) = scrobble_lastfm_authorize_ui.upgrade() else {
            return;
        };
        send_scrobble_command(
            &scrobble_lastfm_authorize_tx,
            &window,
            ScrobbleCommand::Authorize {
                provider: ScrobbleProvider::LastFm,
                api_key: window.get_scrobble_lastfm_api_key().to_string(),
                api_secret: Zeroizing::new(window.get_scrobble_lastfm_api_secret().to_string()),
            },
            ScrobbleProvider::LastFm,
        );
        window.set_scrobble_lastfm_api_secret("".into());
    });

    let scrobble_lastfm_finish_tx = scrobble_tx.clone();
    let scrobble_lastfm_finish_ui = window.as_weak();
    window.on_scrobble_lastfm_finish_requested(move || {
        if let Some(window) = scrobble_lastfm_finish_ui.upgrade() {
            send_scrobble_command(
                &scrobble_lastfm_finish_tx,
                &window,
                ScrobbleCommand::CompleteAuthorization(ScrobbleProvider::LastFm),
                ScrobbleProvider::LastFm,
            );
        }
    });

    let scrobble_lastfm_disconnect_tx = scrobble_tx.clone();
    let scrobble_lastfm_disconnect_ui = window.as_weak();
    window.on_scrobble_lastfm_disconnect_requested(move || {
        if let Some(window) = scrobble_lastfm_disconnect_ui.upgrade() {
            send_scrobble_command(
                &scrobble_lastfm_disconnect_tx,
                &window,
                ScrobbleCommand::Disconnect(ScrobbleProvider::LastFm),
                ScrobbleProvider::LastFm,
            );
        }
    });

    let scrobble_listenbrainz_save_tx = scrobble_tx.clone();
    let scrobble_listenbrainz_save_ui = window.as_weak();
    window.on_scrobble_listenbrainz_save_requested(move || {
        let Some(window) = scrobble_listenbrainz_save_ui.upgrade() else {
            return;
        };
        send_scrobble_command(
            &scrobble_listenbrainz_save_tx,
            &window,
            ScrobbleCommand::SaveListenBrainzToken(Zeroizing::new(
                window.get_scrobble_listenbrainz_token().to_string(),
            )),
            ScrobbleProvider::ListenBrainz,
        );
        window.set_scrobble_listenbrainz_token("".into());
    });

    let scrobble_listenbrainz_disconnect_tx = scrobble_tx.clone();
    let scrobble_listenbrainz_disconnect_ui = window.as_weak();
    window.on_scrobble_listenbrainz_disconnect_requested(move || {
        if let Some(window) = scrobble_listenbrainz_disconnect_ui.upgrade() {
            send_scrobble_command(
                &scrobble_listenbrainz_disconnect_tx,
                &window,
                ScrobbleCommand::Disconnect(ScrobbleProvider::ListenBrainz),
                ScrobbleProvider::ListenBrainz,
            );
        }
    });

    let scrobble_librefm_authorize_tx = scrobble_tx.clone();
    let scrobble_librefm_authorize_ui = window.as_weak();
    window.on_scrobble_librefm_authorize_requested(move || {
        let Some(window) = scrobble_librefm_authorize_ui.upgrade() else {
            return;
        };
        send_scrobble_command(
            &scrobble_librefm_authorize_tx,
            &window,
            ScrobbleCommand::Authorize {
                provider: ScrobbleProvider::LibreFm,
                api_key: window.get_scrobble_librefm_api_key().to_string(),
                api_secret: Zeroizing::new(window.get_scrobble_librefm_api_secret().to_string()),
            },
            ScrobbleProvider::LibreFm,
        );
        window.set_scrobble_librefm_api_secret("".into());
    });

    let scrobble_librefm_finish_tx = scrobble_tx.clone();
    let scrobble_librefm_finish_ui = window.as_weak();
    window.on_scrobble_librefm_finish_requested(move || {
        if let Some(window) = scrobble_librefm_finish_ui.upgrade() {
            send_scrobble_command(
                &scrobble_librefm_finish_tx,
                &window,
                ScrobbleCommand::CompleteAuthorization(ScrobbleProvider::LibreFm),
                ScrobbleProvider::LibreFm,
            );
        }
    });

    let scrobble_librefm_disconnect_tx = scrobble_tx.clone();
    let scrobble_librefm_disconnect_ui = window.as_weak();
    window.on_scrobble_librefm_disconnect_requested(move || {
        if let Some(window) = scrobble_librefm_disconnect_ui.upgrade() {
            send_scrobble_command(
                &scrobble_librefm_disconnect_tx,
                &window,
                ScrobbleCommand::Disconnect(ScrobbleProvider::LibreFm),
                ScrobbleProvider::LibreFm,
            );
        }
    });

    let detect_now_tx = detector_tx.clone();
    let detect_now_ui = window.as_weak();
    window.on_detect_now_requested(move || {
        let Some(window) = detect_now_ui.upgrade() else {
            return;
        };
        let _ = detect_now_tx.send(media_detector::Control::Configure(Box::new(
            detector_settings_from_ui(&window),
        )));
        if let Err(error) = detect_now_tx.send(media_detector::Control::DetectNow) {
            window.set_detection_status(format!("Could not start detection: {error}").into());
        }
    });

    let auto_detect_tx = detector_tx.clone();
    let auto_detect_ui = window.as_weak();
    window.on_auto_detect_changed(move |enabled| {
        let Some(window) = auto_detect_ui.upgrade() else {
            return;
        };
        let _ = auto_detect_tx.send(media_detector::Control::Configure(Box::new(
            detector_settings_from_ui(&window),
        )));
        let control = if enabled {
            media_detector::Control::Start
        } else {
            media_detector::Control::Stop
        };
        if let Err(error) = auto_detect_tx.send(control) {
            window.set_detection_status(format!("Could not change auto-detect: {error}").into());
        }
    });

    let detector_settings_tx = detector_tx.clone();
    let detector_settings_ui = window.as_weak();
    window.on_detector_settings_changed(move || {
        if let Some(window) = detector_settings_ui.upgrade() {
            let _ = detector_settings_tx.send(media_detector::Control::Configure(Box::new(
                detector_settings_from_ui(&window),
            )));
        }
    });

    let open_url_ui = window.as_weak();
    window.on_open_url_requested(move |url| {
        if url.trim().is_empty() {
            return;
        }
        if let Err(error) = webbrowser::open(url.as_str())
            && let Some(window) = open_url_ui.upgrade()
        {
            window.set_detection_status(format!("Could not open link: {error}").into());
        }
    });

    let mode_tx = rpc_tx.clone();
    let mode_detector_tx = detector_tx.clone();
    let mode_gateway_tx = gateway_tx.clone();
    let mode_ui = window.as_weak();
    let mode_flags = Arc::clone(&rpc_modes);
    window.on_rpc_mode_toggled(move |mode_name, enabled| {
        let Some(mode) = RpcMode::parse(mode_name.as_str()) else {
            return;
        };
        mode_flags.set(mode, enabled);
        if let Some(window) = mode_ui.upgrade() {
            window.set_rpc_mode_status(
                format!(
                    "Media RPC {} · Manual RPC {} · Custom RPC {} · App Detection RPC {}",
                    if mode_flags.media.load(Ordering::Relaxed) {
                        "on"
                    } else {
                        "off"
                    },
                    if mode_flags.manual.load(Ordering::Relaxed) {
                        "on"
                    } else {
                        "off"
                    },
                    if mode_flags.custom.load(Ordering::Relaxed) {
                        "on"
                    } else {
                        "off"
                    },
                    if mode_flags.app_detection.load(Ordering::Relaxed) {
                        "on"
                    } else {
                        "off"
                    },
                )
                .into(),
            );
        }
        if !enabled {
            if let Err(error) = mode_tx.send(RpcCommand::Stop(mode))
                && let Some(window) = mode_ui.upgrade()
            {
                window.set_rpc_mode_status(
                    format!("Could not stop {} RPC: {error}", mode.label()).into(),
                );
            }
            if let Err(error) = set_presence_template(&mode_detector_tx, mode, None)
                && let Some(window) = mode_ui.upgrade()
            {
                window.set_rpc_mode_status(error.into());
            }
            if !mode_flags.any()
                && let Err(error) = mode_gateway_tx.send(GatewayCommand::ClearPresence)
                && let Some(window) = mode_ui.upgrade()
            {
                window.set_gateway_status(format!("Could not clear bot activity: {error}").into());
            }
            return;
        }
        let Some(window) = mode_ui.upgrade() else {
            return;
        };
        let presence = match mode {
            RpcMode::Media
                if window.get_media_title().trim().is_empty()
                    && window.get_media_artist().trim().is_empty() =>
            {
                Ok(None)
            }
            RpcMode::Media => media_presence_from_ui(&window).map(Some),
            RpcMode::Manual => presence_from_ui(&window).map(Some),
            RpcMode::Custom => custom_presence_from_ui(&window).map(Some),
            // App Detection RPC presence is driven automatically by the media detector.
            RpcMode::AppDetection => Ok(None),
        };
        match presence {
            Ok(presence) => {
                if !application_id_is_unique(&window, mode, &mode_flags) {
                    mode_flags.set(mode, false);
                    set_rpc_mode_enabled(&window, mode, false);
                    window.set_rpc_mode_status(
                        "Each active RPC mode needs a different Discord Application ID.".into(),
                    );
                    return;
                }
                let template = match presence_template_from_ui(&window, mode) {
                    Ok(template) => template,
                    Err(error) => {
                        mode_flags.set(mode, false);
                        set_rpc_mode_enabled(&window, mode, false);
                        window.set_rpc_mode_status(error.into());
                        return;
                    }
                };
                if let Err(error) = mode_tx.send(RpcCommand::Start {
                    mode,
                    application_id: rpc_application_id_for_mode(&window, mode),
                    presence: presence.clone(),
                }) {
                    mode_flags.set(mode, false);
                    set_rpc_mode_enabled(&window, mode, false);
                    window.set_rpc_mode_status(
                        format!("Could not start {} RPC: {error}", mode.label()).into(),
                    );
                    return;
                }
                if let Err(error) = set_presence_template(&mode_detector_tx, mode, template) {
                    window.set_rpc_mode_status(error.into());
                }
                if let Some(presence) = presence
                    && let Err(error) =
                        mode_gateway_tx.send(GatewayCommand::UpdatePresence(presence))
                {
                    window.set_gateway_status(
                        format!("Could not update bot activity: {error}").into(),
                    );
                }
            }
            Err(error) => {
                mode_flags.set(mode, false);
                if let Some(window) = mode_ui.upgrade() {
                    set_rpc_mode_enabled(&window, mode, false);
                    window.set_rpc_mode_status(error.into());
                }
            }
        }
    });

    let custom_tx = rpc_tx.clone();
    let custom_detector_tx = detector_tx.clone();
    let custom_gateway_tx = gateway_tx.clone();
    let custom_ui = window.as_weak();
    let custom_flags = Arc::clone(&rpc_modes);
    window.on_custom_presence_update_requested(move || {
        let Some(window) = custom_ui.upgrade() else {
            return;
        };
        match custom_presence_from_ui(&window) {
            Ok(presence) => {
                let mode = if custom_flags.custom.load(Ordering::Relaxed) {
                    RpcMode::Custom
                } else {
                    RpcMode::Manual
                };
                let template = if custom_flags.custom.load(Ordering::Relaxed)
                    || custom_flags.manual.load(Ordering::Relaxed)
                {
                    match presence_template_from_ui(&window, mode) {
                        Ok(template) => template,
                        Err(error) => {
                            window.set_rpc_mode_status(error.into());
                            return;
                        }
                    }
                } else {
                    None
                };
                if let Err(error) = custom_tx.send(RpcCommand::Update {
                    mode,
                    presence: presence.clone(),
                }) {
                    window.set_rpc_mode_status(format!("Could not update RPC: {error}").into());
                    return;
                }
                if let Err(error) = set_presence_template(&custom_detector_tx, mode, template) {
                    window.set_rpc_mode_status(error.into());
                }
                if let Err(error) = custom_gateway_tx.send(GatewayCommand::UpdatePresence(presence))
                {
                    window.set_gateway_status(
                        format!("Could not update bot activity: {error}").into(),
                    );
                } else {
                    window.set_rpc_mode_status("Custom RPC applied.".into());
                }
            }
            Err(error) => window.set_rpc_mode_status(error.into()),
        }
    });

    let save_rpc_settings_tx = rpc_settings_tx.clone();
    let rpc_settings_ui = window.as_weak();
    window.on_rpc_application_ids_changed(move || {
        let Some(window) = rpc_settings_ui.upgrade() else {
            return;
        };
        if let Err(error) = save_rpc_settings_tx.send(rpc_application_ids_from_ui(&window)) {
            window
                .set_rpc_mode_status(format!("Could not queue RPC settings save: {error}").into());
        }
    });

    let save_preset_ui = window.as_weak();
    window.on_presence_preset_save_requested(move |mode_label| {
        let Some(window) = save_preset_ui.upgrade() else {
            return;
        };
        let Some(mode) = PresetMode::from_label(mode_label.as_str()) else {
            window.set_rpc_mode_status("Unknown RPC preset mode.".into());
            return;
        };
        let draft = match mode {
            PresetMode::Manual => presence_for_preset_from_ui(&window),
            PresetMode::Custom => custom_presence_for_preset_from_ui(&window),
        };
        match draft {
            Ok(draft) => {
                match presence_settings::save(window.get_rpc_preset_name().as_str(), mode, &draft) {
                    Ok(()) => window
                        .set_rpc_mode_status(format!("Saved {} RPC preset.", mode.label()).into()),
                    Err(error) => window.set_rpc_mode_status(error.into()),
                }
            }
            Err(error) => window.set_rpc_mode_status(error.into()),
        }
    });

    let load_preset_ui = window.as_weak();
    window.on_presence_preset_load_requested(move |mode_label| {
        let Some(window) = load_preset_ui.upgrade() else {
            return;
        };
        let Some(mode) = PresetMode::from_label(mode_label.as_str()) else {
            window.set_rpc_mode_status("Unknown RPC preset mode.".into());
            return;
        };
        match presence_settings::load(window.get_rpc_preset_name().as_str(), mode) {
            Ok(Some(draft)) => {
                apply_presence_preset(&window, mode, &draft);
                window.set_rpc_mode_status(
                    format!(
                        "Loaded {} RPC preset. Apply it to update the current presence.",
                        mode.label()
                    )
                    .into(),
                );
            }
            Ok(None) => window.set_rpc_mode_status("No saved RPC preset has that name.".into()),
            Err(error) => window.set_rpc_mode_status(error.into()),
        }
    });

    // System tray icon (Menu Bar / System Tray) — cross-platform, native APIs only.
    // Kept alive for the lifetime of the window so the tray icon remains visible.
    let tray_rpc_enabled = Arc::new(AtomicBool::new(false));
    let _tray_app = tray::TrayApp::new(window.as_weak(), Arc::clone(&tray_rpc_enabled));

    let run_result = window.run();
    drop(window);
    oauth_stopping.store(true, Ordering::Relaxed);
    drop(_tray_app);
    drop(rpc_tx);
    drop(gateway_tx);
    drop(oauth_tx);
    drop(scrobble_tx);
    drop(detector_tx);
    drop(rpc_settings_tx);

    if rpc_worker.join().is_err() {
        eprintln!("Discord Rich Presence worker stopped unexpectedly");
    }
    if gateway_worker.join().is_err() {
        eprintln!("Discord bot Gateway worker stopped unexpectedly");
    }
    if oauth_worker.join().is_err() {
        eprintln!("Discord OAuth2 worker stopped unexpectedly");
    }
    if scrobble_worker.join().is_err() {
        eprintln!("Scrobbling worker stopped unexpectedly");
    }
    if detector_worker.join().is_err() {
        eprintln!("Media detector worker stopped unexpectedly");
    }
    if rpc_settings_worker.join().is_err() {
        eprintln!("RPC settings worker stopped unexpectedly");
    }

    run_result?;
    Ok(())
}

fn detector_settings_from_ui(window: &MainWindow) -> media_detector::Settings {
    media_detector::Settings {
        native: window.get_detect_native(),
        browser: window.get_detect_browser(),
        players: window.get_detect_players(),
        auto_update: window.get_auto_detect(),
        activity_type: window.get_media_activity_type().to_string(),
        show_album: window.get_media_show_album(),
        hide_paused: window.get_media_hide_paused(),
        status_display_type: window.get_status_display_type().to_string(),
        show_artist: window.get_media_show_artist(),
        cover_art: window.get_media_cover_art(),
        timestamps: window.get_media_timestamps(),
    }
}

fn rpc_application_ids_from_ui(window: &MainWindow) -> rpc_settings::ApplicationIds {
    rpc_settings::ApplicationIds {
        media: window.get_rpc_media_application_id().to_string(),
        manual: window.get_rpc_manual_application_id().to_string(),
        custom: window.get_rpc_custom_application_id().to_string(),
        gateway: window.get_rpc_gateway_application_id().to_string(),
    }
}

fn rpc_application_id_for_mode(window: &MainWindow, mode: RpcMode) -> String {
    let configured = match mode {
        RpcMode::Media => window.get_rpc_media_application_id(),
        RpcMode::Manual => window.get_rpc_manual_application_id(),
        RpcMode::Custom => window.get_rpc_custom_application_id(),
        RpcMode::AppDetection => window.get_rpc_app_detection_application_id(),
    };
    let configured = configured.trim();
    if configured.is_empty() {
        window.get_application_id().trim().to_owned()
    } else {
        configured.to_owned()
    }
}

fn application_id_is_unique(window: &MainWindow, mode: RpcMode, flags: &RpcModeFlags) -> bool {
    let application_id = rpc_application_id_for_mode(window, mode);
    [
        (RpcMode::Media, flags.media.load(Ordering::Relaxed)),
        (RpcMode::Manual, flags.manual.load(Ordering::Relaxed)),
        (RpcMode::Custom, flags.custom.load(Ordering::Relaxed)),
        (
            RpcMode::AppDetection,
            flags.app_detection.load(Ordering::Relaxed),
        ),
    ]
    .into_iter()
    .all(|(other_mode, enabled)| {
        other_mode == mode
            || !enabled
            || rpc_application_id_for_mode(window, other_mode) != application_id
    })
}

fn set_rpc_mode_enabled(window: &MainWindow, mode: RpcMode, enabled: bool) {
    match mode {
        RpcMode::Media => window.set_rpc_media_enabled(enabled),
        RpcMode::Manual => window.set_rpc_manual_enabled(enabled),
        RpcMode::Custom => window.set_rpc_custom_enabled(enabled),
        // App Detection mode is tracked in `mode_flags` but has no dedicated Slint toggle yet.
        RpcMode::AppDetection => {}
    }
}

fn restore_saved_token(window: &MainWindow) -> Result<(), String> {
    match token_store::load()? {
        Some(token) => {
            window.set_gateway_token(token.as_str().into());
            window.set_remember_gateway_token(true);
            Ok(())
        }
        None => Ok(()),
    }
}

fn set_scrobble_track(tx: &mpsc::Sender<ScrobbleCommand>, window: &MainWindow) {
    let track = match scrobble_track_from_ui(window) {
        Ok(track) => track,
        Err(error) => {
            window.set_scrobble_lastfm_status(error.clone().into());
            window.set_scrobble_listenbrainz_status(error.clone().into());
            window.set_scrobble_librefm_status(error.into());
            return;
        }
    };
    if let Err(error) = tx.send(ScrobbleCommand::SetTrack(track)) {
        let message = format!("Could not update scrobbling: {error}");
        window.set_scrobble_lastfm_status(message.clone().into());
        window.set_scrobble_listenbrainz_status(message.clone().into());
        window.set_scrobble_librefm_status(message.into());
    }
}

fn send_scrobble_command(
    tx: &mpsc::Sender<ScrobbleCommand>,
    window: &MainWindow,
    command: ScrobbleCommand,
    provider: ScrobbleProvider,
) {
    if let Err(error) = tx.send(command) {
        let message = format!("Could not start scrobbling action: {error}");
        match provider {
            ScrobbleProvider::LastFm => {
                window.set_scrobble_lastfm_busy(false);
                window.set_scrobble_lastfm_status(message.into());
            }
            ScrobbleProvider::ListenBrainz => {
                window.set_scrobble_listenbrainz_busy(false);
                window.set_scrobble_listenbrainz_status(message.into());
            }
            ScrobbleProvider::LibreFm => {
                window.set_scrobble_librefm_busy(false);
                window.set_scrobble_librefm_status(message.into());
            }
        }
    }
}

fn scrobble_track_from_ui(window: &MainWindow) -> Result<Option<ScrobbleTrack>, String> {
    if window.get_rpc_mode() != "Media RPC" {
        return Ok(None);
    }
    let kind = window.get_media_kind();
    if kind != "Song" && kind != "Music video" {
        return Ok(None);
    }
    let duration = parse_seconds(&window.get_media_duration(), "duration")?;
    let position = parse_seconds(&window.get_media_position(), "position")?;
    Ok(Some(ScrobbleTrack {
        title: window.get_media_title().to_string(),
        artist: window.get_media_artist().to_string(),
        album: window.get_media_album().to_string(),
        duration_seconds: (duration > 0).then_some(duration),
        position_seconds: position,
        playing: window.get_media_playing(),
    }))
}

fn media_presence_from_ui(window: &MainWindow) -> Result<PresenceDraft, String> {
    let media = detected_media_from_ui(window)?;
    presence_from_detected(
        &media,
        &window.get_media_activity_type(),
        window.get_media_show_album(),
        &window.get_status_display_type(),
    )
}

fn detected_media_from_ui(window: &MainWindow) -> Result<DetectedMedia, String> {
    Ok(DetectedMedia {
        title: window.get_media_title().to_string(),
        artist: window.get_media_artist().to_string(),
        author: window.get_media_author().to_string(),
        album: window.get_media_album().to_string(),
        album_artist: window.get_media_album_artist().to_string(),
        writer: window.get_media_writer().to_string(),
        composer: window.get_media_composer().to_string(),
        battery_percent: media_detector::battery_percentage(),
        duration_seconds: parse_seconds(&window.get_media_duration(), "duration")?,
        position_seconds: parse_seconds(&window.get_media_position(), "position")?,
        playing: window.get_media_playing(),
        video_url: window.get_media_video_url().to_string(),
        channel_url: window.get_media_channel_url().to_string(),
        artwork_url: window.get_large_image().to_string(),
        site: window.get_detected_site().to_string(),
        watching: window.get_media_kind() == "Music video",
        source: window.get_media_source().to_string(),
        app: window.get_detected_app().to_string(),
        status: String::new(),
    })
}

fn custom_presence_from_ui(window: &MainWindow) -> Result<PresenceDraft, String> {
    custom_presence_from_ui_with_templates(window, true)
}

fn custom_presence_for_preset_from_ui(window: &MainWindow) -> Result<PresenceDraft, String> {
    custom_presence_from_ui_with_templates(window, false)
}

fn presence_template_from_ui(
    window: &MainWindow,
    mode: RpcMode,
) -> Result<Option<PresenceDraft>, String> {
    match mode {
        RpcMode::Media => Ok(None),
        RpcMode::Manual => presence_for_preset_from_ui(window).map(Some),
        RpcMode::Custom => custom_presence_for_preset_from_ui(window).map(Some),
        // App Detection RPC presence is driven automatically by the media detector.
        RpcMode::AppDetection => Ok(None),
    }
}

fn set_presence_template(
    tx: &mpsc::Sender<media_detector::Control>,
    mode: RpcMode,
    draft: Option<PresenceDraft>,
) -> Result<(), String> {
    if mode == RpcMode::Media {
        return Ok(());
    }
    tx.send(media_detector::Control::SetPresenceTemplate {
        mode,
        draft: Box::new(draft),
    })
    .map_err(|error| {
        format!(
            "Could not configure live {} placeholder updates: {error}",
            mode.label()
        )
    })
}

fn custom_presence_from_ui_with_templates(
    window: &MainWindow,
    expand_templates: bool,
) -> Result<PresenceDraft, String> {
    let (timestamp_mode, custom_start_timestamp_ms, custom_end_timestamp_ms) =
        timestamp_settings_from_ui(window)?;
    let mut draft = PresenceDraft {
        name: window.get_custom_name().to_string(),
        details: window.get_custom_details().to_string(),
        state: window.get_custom_state().to_string(),
        activity_type: match window.get_custom_activity_type().as_str() {
            "Listening" => 2,
            "Watching" => 3,
            "Competing" => 5,
            _ => 0,
        },
        playing: false,
        position_seconds: 0,
        duration_seconds: 0,
        large_image: window.get_custom_large_image().to_string(),
        large_text: window.get_custom_large_text().to_string(),
        details_url: window.get_custom_details_url().to_string(),
        state_url: window.get_custom_state_url().to_string(),
        large_url: window.get_custom_large_url().to_string(),
        small_url: String::new(),
        status_display_type: window.get_status_display_type().to_string(),
        button1_label: window.get_custom_button1_label().to_string(),
        button1_url: window.get_custom_button1_url().to_string(),
        button2_label: window.get_custom_button2_label().to_string(),
        button2_url: window.get_custom_button2_url().to_string(),
        timestamp_mode,
        custom_start_timestamp_ms,
        custom_end_timestamp_ms,
    };
    if expand_templates {
        apply_media_placeholders(&mut draft, &detected_media_from_ui(window)?);
    }
    draft.validate()?;
    Ok(draft)
}

fn presence_from_ui(window: &MainWindow) -> Result<PresenceDraft, String> {
    presence_from_ui_with_templates(window, true)
}

fn presence_for_preset_from_ui(window: &MainWindow) -> Result<PresenceDraft, String> {
    presence_from_ui_with_templates(window, false)
}

fn presence_from_ui_with_templates(
    window: &MainWindow,
    expand_templates: bool,
) -> Result<PresenceDraft, String> {
    let is_media = window.get_rpc_mode() == "Media RPC";
    let (timestamp_mode, custom_start_timestamp_ms, custom_end_timestamp_ms) = if is_media {
        (TimestampMode::Media, None, None)
    } else {
        timestamp_settings_from_ui(window)?
    };
    let (name, details, state, activity_type, playing, duration, position) = if is_media {
        let title = window.get_media_title().to_string();
        if title.trim().is_empty() {
            return Err("Enter a media title.".into());
        }
        let artist = window.get_media_artist().to_string();
        let album = window.get_media_album().to_string();
        let mut state = match (artist.trim().is_empty(), album.trim().is_empty()) {
            (false, false) => format!("{artist} · {album}"),
            (false, true) => artist,
            (true, false) => album,
            (true, true) => String::new(),
        };
        if !window.get_media_playing() {
            state = if state.is_empty() {
                "Paused".into()
            } else {
                format!("{state} · Paused")
            };
        }
        (
            "YouTube Music".to_owned(),
            title,
            state,
            2,
            window.get_media_playing(),
            parse_seconds(&window.get_media_duration(), "duration")?,
            parse_seconds(&window.get_media_position(), "position")?,
        )
    } else {
        (
            window.get_activity_name().to_string(),
            window.get_activity_details().to_string(),
            window.get_activity_state().to_string(),
            match window.get_activity_type().as_str() {
                "Listening" => 2,
                "Watching" => 3,
                "Competing" => 5,
                _ => 0,
            },
            false,
            0,
            0,
        )
    };

    let mut draft = PresenceDraft {
        name,
        details,
        state,
        activity_type,
        playing,
        position_seconds: position,
        duration_seconds: duration,
        large_image: window.get_large_image().to_string(),
        large_text: window.get_large_text().to_string(),
        details_url: window.get_details_url().to_string(),
        state_url: window.get_state_url().to_string(),
        large_url: window.get_large_url().to_string(),
        small_url: window.get_small_url().to_string(),
        status_display_type: window.get_status_display_type().to_string(),
        button1_label: window.get_button1_label().to_string(),
        button1_url: window.get_button1_url().to_string(),
        button2_label: window.get_button2_label().to_string(),
        button2_url: window.get_button2_url().to_string(),
        timestamp_mode,
        custom_start_timestamp_ms,
        custom_end_timestamp_ms,
    };
    if expand_templates {
        apply_media_placeholders(&mut draft, &detected_media_from_ui(window)?);
    }
    draft.validate()?;
    Ok(draft)
}

fn timestamp_settings_from_ui(
    window: &MainWindow,
) -> Result<(TimestampMode, Option<i64>, Option<i64>), String> {
    let mode = TimestampMode::from_label(&window.get_rpc_timestamp_mode());
    if mode != TimestampMode::Custom {
        return Ok((mode, None, None));
    }

    let parse = |value: &str, field: &str| -> Result<Option<i64>, String> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(None);
        }
        let timestamp = value.parse::<i64>().map_err(|_| {
            format!("{field} must be a non-negative Unix timestamp in milliseconds.")
        })?;
        if timestamp < 0 {
            return Err(format!(
                "{field} must be a non-negative Unix timestamp in milliseconds."
            ));
        }
        Ok(Some(timestamp))
    };

    Ok((
        mode,
        parse(&window.get_rpc_start_timestamp_ms(), "Start timestamp")?,
        parse(&window.get_rpc_end_timestamp_ms(), "End timestamp")?,
    ))
}

fn apply_presence_preset(window: &MainWindow, mode: PresetMode, draft: &PresenceDraft) {
    let activity_type = match draft.activity_type {
        1 => "Streaming",
        2 => "Listening",
        3 => "Watching",
        5 => "Competing",
        _ => "Playing",
    };
    match mode {
        PresetMode::Manual => {
            window.set_activity_name(draft.name.clone().into());
            window.set_activity_details(draft.details.clone().into());
            window.set_activity_state(draft.state.clone().into());
            window.set_activity_type(activity_type.into());
            window.set_large_image(draft.large_image.clone().into());
            window.set_large_text(draft.large_text.clone().into());
            window.set_details_url(draft.details_url.clone().into());
            window.set_state_url(draft.state_url.clone().into());
            window.set_large_url(draft.large_url.clone().into());
            window.set_small_url(draft.small_url.clone().into());
            window.set_button1_label(draft.button1_label.clone().into());
            window.set_button1_url(draft.button1_url.clone().into());
            window.set_button2_label(draft.button2_label.clone().into());
            window.set_button2_url(draft.button2_url.clone().into());
        }
        PresetMode::Custom => {
            window.set_custom_name(draft.name.clone().into());
            window.set_custom_details(draft.details.clone().into());
            window.set_custom_state(draft.state.clone().into());
            window.set_custom_activity_type(activity_type.into());
            window.set_custom_large_image(draft.large_image.clone().into());
            window.set_custom_large_text(draft.large_text.clone().into());
            window.set_custom_details_url(draft.details_url.clone().into());
            window.set_custom_state_url(draft.state_url.clone().into());
            window.set_custom_large_url(draft.large_url.clone().into());
            window.set_custom_button1_label(draft.button1_label.clone().into());
            window.set_custom_button1_url(draft.button1_url.clone().into());
            window.set_custom_button2_label(draft.button2_label.clone().into());
            window.set_custom_button2_url(draft.button2_url.clone().into());
        }
    }

    window.set_status_display_type(draft.status_display_type.clone().into());
    window.set_rpc_timestamp_mode(
        match draft.timestamp_mode {
            TimestampMode::Media => "Media / App (default)",
            TimestampMode::CurrentTime => "Same as current time of day",
            TimestampMode::Custom => "Custom",
        }
        .into(),
    );
    window.set_rpc_start_timestamp_ms(
        draft
            .custom_start_timestamp_ms
            .map(|timestamp| timestamp.to_string())
            .unwrap_or_default()
            .into(),
    );
    window.set_rpc_end_timestamp_ms(
        draft
            .custom_end_timestamp_ms
            .map(|timestamp| timestamp.to_string())
            .unwrap_or_default()
            .into(),
    );
}

fn parse_seconds(value: &str, field: &str) -> Result<u64, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(0);
    }
    value
        .parse::<u64>()
        .map_err(|_| format!("Media {field} must be a non-negative whole number of seconds."))
}
