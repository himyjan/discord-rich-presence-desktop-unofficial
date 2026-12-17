//! Media-placeholder template processor.
//!
//! Expands `{{media_title}}`, `{{media_artist}}`, etc. tokens in Manual/Custom
//! RPC templates using live media metadata. Mirrors Kizzy-Enhanced's
//! `TemplateProcessor`.

use crate::presence::DetectedMedia;

/// Template token keys resolved from [`DetectedMedia`].
pub mod keys {
    pub const MEDIA_TITLE: &str = "media_title";
    pub const MEDIA_ARTIST: &str = "media_artist";
    pub const MEDIA_AUTHOR: &str = "media_author";
    pub const MEDIA_ALBUM: &str = "media_album";
    pub const MEDIA_ALBUM_ARTIST: &str = "media_album_artist";
    pub const MEDIA_WRITER: &str = "media_writer";
    pub const MEDIA_COMPOSER: &str = "media_composer";
    pub const BATTERY: &str = "battery";
    pub const MEDIA_DURATION: &str = "media_duration";
    pub const MEDIA_POSITION: &str = "media_position";
    pub const PLAYBACK: &str = "playback";
    pub const MEDIA_APP: &str = "media_app";
    pub const APP_NAME: &str = "app_name";
    pub const MEDIA_SOURCE: &str = "media_source";
    pub const MEDIA_SITE: &str = "media_site";
    pub const MEDIA_KIND: &str = "media_kind";
}

/// Resolves media placeholder tokens from a [`DetectedMedia`] snapshot into
/// `(key, value)` pairs.
pub fn media_values(media: &DetectedMedia) -> Vec<(&'static str, String)> {
    let duration = format_duration(media.duration_seconds);
    let position = format_duration(media.position_seconds);
    let battery = media
        .battery_percent
        .map(|percent| format!("{percent}%"))
        .unwrap_or_default();
    let kind = if media.watching { "Music video" } else { "Song" };

    vec![
        (keys::MEDIA_TITLE, media.title.clone()),
        (keys::MEDIA_ARTIST, media.artist.clone()),
        (keys::MEDIA_AUTHOR, media.author.clone()),
        (keys::MEDIA_ALBUM, media.album.clone()),
        (keys::MEDIA_ALBUM_ARTIST, media.album_artist.clone()),
        (keys::MEDIA_WRITER, media.writer.clone()),
        (keys::MEDIA_COMPOSER, media.composer.clone()),
        (keys::BATTERY, battery),
        (keys::MEDIA_DURATION, duration),
        (keys::MEDIA_POSITION, position),
        (
            keys::PLAYBACK,
            if media.playing { "Playing" } else { "Paused" }.to_string(),
        ),
        (keys::MEDIA_APP, media.app.clone()),
        (keys::APP_NAME, media.app.clone()),
        (keys::MEDIA_SOURCE, media.source.clone()),
        (keys::MEDIA_SITE, media.site.clone()),
        (keys::MEDIA_KIND, kind.to_string()),
    ]
}

/// Process a template string, replacing `{{key}}` tokens with media values.
// `context` fields are reserved for future per-source overrides; kept to mirror
// Kizzy-Enhanced's `TemplateProcessor` signature.
pub struct TemplateProcessor<'a> {
    media: Option<&'a DetectedMedia>,
}

impl<'a> TemplateProcessor<'a> {
    /// Creates a processor bound to an optional media snapshot.
    pub fn new(media: Option<&'a DetectedMedia>) -> Self {
        Self { media }
    }

    /// Expands `{{key}}` tokens in `value`. Unknown tokens are left unchanged.
    pub fn process(&self, value: &str) -> String {
        let Some(media) = self.media else {
            return value.to_string();
        };
        expand_placeholders(value, &media_values(media))
    }
}

/// Expands `{{key}}` placeholders in `value` using the provided `(key, replacement)` pairs.
///
/// Unknown tokens are preserved verbatim. Inserted text is not reprocessed
/// (prevents recursive placeholder expansion).
fn expand_placeholders(value: &str, values: &[(&str, String)]) -> String {
    let mut expanded = String::with_capacity(value.len());
    let mut remaining = value;
    while let Some(open) = remaining.find("{{") {
        expanded.push_str(&remaining[..open]);
        let placeholder_start = open + 2;
        let Some(close) = remaining[placeholder_start..].find("}}") else {
            expanded.push_str(&remaining[open..]);
            return expanded;
        };
        let placeholder_end = placeholder_start + close;
        let name = &remaining[placeholder_start..placeholder_end];
        if let Some((_, replacement)) = values.iter().find(|(key, _)| *key == name) {
            expanded.push_str(replacement);
        } else {
            expanded.push_str(&remaining[open..placeholder_end + 2]);
        }
        remaining = &remaining[placeholder_end + 2..];
    }
    expanded.push_str(remaining);
    expanded
}

fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presence::DetectedMedia;

    fn media() -> DetectedMedia {
        DetectedMedia {
            title: "Bohemian Rhapsody".into(),
            artist: "Queen".into(),
            album: "A Night at the Opera".into(),
            duration_seconds: 354,
            position_seconds: 30,
            playing: true,
            site: "YouTube".into(),
            app: "Chrome".into(),
            watching: false,
            ..DetectedMedia::default()
        }
    }

    #[test]
    fn expands_known_tokens_and_preserves_unknown() {
        let media = media();
        let proc = TemplateProcessor::new(Some(&media));
        let out = proc.process("{{media_title}} · {{media_artist}} · {{unknown_token}}");
        assert_eq!(
            out,
            "Bohemian Rhapsody · Queen · {{unknown_token}}"
        );
    }

    #[test]
    fn returns_input_unchanged_when_no_media() {
        let proc = TemplateProcessor::new(None);
        assert_eq!(proc.process("{{media_title}}"), "{{media_title}}");
    }

    #[test]
    fn resolves_duration_and_playback() {
        let media = media();
        let proc = TemplateProcessor::new(Some(&media));
        assert_eq!(proc.process("{{media_duration}}"), "5:54");
        assert_eq!(proc.process("{{playback}}"), "Playing");
    }
}
