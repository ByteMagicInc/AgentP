//! Core data types for podcasts, episodes, and download events.

use std::fmt;
use std::sync::LazyLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum DefaultMode {
    #[default]
    Tui,
    Cli,
}

impl fmt::Display for DefaultMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DefaultMode::Tui => write!(f, "tui"),
            DefaultMode::Cli => write!(f, "cli"),
        }
    }
}

/// Which wordmark the TUI banner draws.
///
/// `Joined` uses box-drawing characters whose strokes meet across cell edges,
/// which needs a terminal that draws those characters itself; `Ascii` is the
/// plain `/ \ | _` art that renders anywhere.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum BannerStyle {
    #[default]
    Joined,
    Ascii,
}

impl fmt::Display for BannerStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BannerStyle::Joined => write!(f, "joined"),
            BannerStyle::Ascii => write!(f, "ascii"),
        }
    }
}

/// The order the TUI's podcast list shows.
///
/// `Latest` puts the podcast with the newest episode first; `Manual` keeps the
/// order of `podcasts.json`, which `Shift+↑/↓` rearranges.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum PodcastSort {
    #[default]
    Latest,
    Manual,
}

impl PodcastSort {
    pub fn toggle(self) -> Self {
        match self {
            PodcastSort::Latest => PodcastSort::Manual,
            PodcastSort::Manual => PodcastSort::Latest,
        }
    }

    /// The hint bar's name for this order.
    pub fn label(self) -> &'static str {
        match self {
            PodcastSort::Latest => "Latest first",
            PodcastSort::Manual => "Manual order",
        }
    }
}

impl fmt::Display for PodcastSort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PodcastSort::Latest => write!(f, "latest"),
            PodcastSort::Manual => write!(f, "manual"),
        }
    }
}

/// A single podcast with its feed URL, naming, and tag-override settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Podcast {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub feed_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artist: String,
    /// Per-podcast `User-Agent` for audio downloads; empty falls back to the
    /// built-in `AgentP/<version>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_agent: String,
    #[serde(alias = "override_tags")]
    pub overwrite_tags: bool,
    #[serde(alias = "override_album_name")]
    pub overwrite_album_name: bool,
    #[serde(alias = "override_artist")]
    pub overwrite_artist: bool,
    #[serde(alias = "override_title")]
    pub overwrite_title: bool,
    #[serde(alias = "override_file_name")]
    pub overwrite_file_name: bool,
    #[serde(default)]
    pub append_number_to_title: bool,
    #[serde(alias = "leading_zeros_to_title")]
    pub leading_zeros_amount: usize,
    /// When true, remove the source file's existing ID3 tag before writing a fresh
    /// minimal tag containing only the frames AgentP sets (title/album/artist).
    /// Useful when the source's existing tag is huge (e.g. Adobe XMP metadata) and
    /// confuses MP3 players. Only applies when `overwrite_tags` is true. Defaults
    /// to false.
    #[serde(default, alias = "create_new_tags")]
    pub remove_existing_tags: bool,
    #[serde(default, alias = "remove_image")]
    pub remove_images: bool,
    /// When true, episodes the feed serves as M4A, AAC, Ogg, FLAC or WAV are
    /// re-encoded to MP3 with `ffmpeg` after download. The original is kept when
    /// `ffmpeg` is missing or fails. Off by default: it needs `ffmpeg` and the
    /// re-encode is lossy.
    #[serde(default)]
    pub convert_to_mp3: bool,
    /// How fast downloaded episodes play: `ffmpeg` re-encodes them to MP3 at this
    /// tempo, keeping the pitch. Normal speed (1.0) leaves episodes untouched.
    #[serde(default)]
    pub playback_speed: PlaybackSpeed,
    /// When true, `ffmpeg` shortens pauses longer than about 0.6 s to about 0.6 s,
    /// the way podcast apps' smart speed does; it works at any playback speed.
    #[serde(default)]
    pub trim_silences: bool,
    /// When true, `ffmpeg` evens out loud and quiet stretches, so a quiet guest is
    /// as easy to hear as the host.
    #[serde(default)]
    pub level_volume: bool,
    /// When true and the playback speed is not normal, the speed is appended to
    /// the written title tag and the file name, such as `Episode (1.5x)`.
    #[serde(default)]
    pub mark_speed: bool,
    /// How many episodes of this podcast download at the same time. A host that
    /// rate limits brings it down to one for the rest of that batch.
    ///
    /// New podcasts start at 1, from `default.config.json`. A saved podcast without
    /// the setting predates it and keeps [`SimultaneousDownloads::WHEN_UNSET`].
    #[serde(default = "SimultaneousDownloads::when_unset")]
    pub simultaneous_downloads: SimultaneousDownloads,
}

impl Podcast {
    pub fn effective_album_name(&self) -> &str {
        if self.album_name.is_empty() {
            &self.name
        } else {
            &self.album_name
        }
    }

    pub fn field_text(&self, step: usize) -> String {
        match step {
            0 => self.feed_url.clone(),
            1 => self.name.clone(),
            2 => self.album_name.clone(),
            3 => self.artist.clone(),
            19 => self.user_agent.clone(),
            _ => String::new(),
        }
    }

    pub fn field_bool(&self, step: usize) -> bool {
        match step {
            4 => self.overwrite_tags,
            5 => self.remove_images,
            6 => self.remove_existing_tags,
            7 => self.overwrite_album_name,
            8 => self.overwrite_artist,
            9 => self.overwrite_file_name,
            10 => self.convert_to_mp3,
            11 => self.overwrite_title,
            12 => self.append_number_to_title,
            15 => self.trim_silences,
            16 => self.level_volume,
            17 => self.mark_speed,
            _ => false,
        }
    }

    /// Flips a bool field; returns whether `step` is one, so whether anything changed.
    pub fn toggle_field(&mut self, step: usize) -> bool {
        let field = match step {
            4 => &mut self.overwrite_tags,
            5 => &mut self.remove_images,
            6 => &mut self.remove_existing_tags,
            7 => &mut self.overwrite_album_name,
            8 => &mut self.overwrite_artist,
            9 => &mut self.overwrite_file_name,
            10 => &mut self.convert_to_mp3,
            11 => &mut self.overwrite_title,
            12 => &mut self.append_number_to_title,
            15 => &mut self.trim_silences,
            16 => &mut self.level_volume,
            17 => &mut self.mark_speed,
            _ => return false,
        };
        *field = !*field;
        true
    }

    /// The value of a stepper field as the editor and wizard show it, such as `3` or `1.5x`.
    pub fn field_stepper(&self, step: usize) -> String {
        match step {
            13 => self.leading_zeros_amount.to_string(),
            14 => self.playback_speed.to_string(),
            18 => self.simultaneous_downloads.to_string(),
            _ => String::new(),
        }
    }

    /// Moves a stepper field `delta` steps, stopping at its limits; returns whether it changed.
    pub fn step_field(&mut self, step: usize, delta: i64) -> bool {
        let steppers = |podcast: &Self| {
            (
                podcast.leading_zeros_amount,
                podcast.playback_speed,
                podcast.simultaneous_downloads,
            )
        };
        let before = steppers(self);
        match step {
            13 => {
                self.leading_zeros_amount =
                    (self.leading_zeros_amount as i64 + delta).max(0) as usize;
            }
            14 => self.playback_speed = self.playback_speed.stepped(delta),
            18 => self.simultaneous_downloads = self.simultaneous_downloads.stepped(delta),
            _ => {}
        }
        before != steppers(self)
    }

    /// Whether a field applies to this podcast's other settings, so the editor and
    /// wizard show it: Mark Speed only means something when the speed is not normal.
    pub fn field_applies(&self, step: usize) -> bool {
        step != 17 || !self.playback_speed.is_normal()
    }

    /// The changes `ffmpeg` makes to this podcast's episodes besides converting to MP3.
    pub fn audio_effects(&self) -> AudioEffects {
        AudioEffects {
            speed: self.playback_speed,
            trim_silences: self.trim_silences,
            level_volume: self.level_volume,
        }
    }

    /// Whether downloads of this podcast run `ffmpeg`: to convert to MP3 or to apply
    /// an audio effect.
    pub fn uses_ffmpeg(&self) -> bool {
        self.convert_to_mp3 || !self.audio_effects().is_none()
    }
}

/// The audio changes `ffmpeg` makes to an episode: its tempo, shortened pauses and
/// levelled volume. Any of them re-encodes the episode to MP3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioEffects {
    pub speed: PlaybackSpeed,
    pub trim_silences: bool,
    pub level_volume: bool,
}

impl AudioEffects {
    /// No effect at all, so an episode needs `ffmpeg` only to convert to MP3.
    pub fn is_none(self) -> bool {
        self.speed.is_normal() && !self.trim_silences && !self.level_volume
    }

    /// What a re-encode with these effects did, as the download lists show it, such
    /// as `converted to MP3` or `re-encoded to MP3 at 1.5x, silences trimmed`.
    pub fn reencode_label(self) -> String {
        if self.is_none() {
            "converted to MP3".to_string()
        } else {
            format!("re-encoded {}", self.details())
        }
    }

    /// The effects worded to follow "re-encoded" or "re-encode", such as
    /// `to MP3 at 1.5x, silences trimmed`.
    pub fn details(self) -> String {
        let mut details = "to MP3".to_string();
        if !self.speed.is_normal() {
            details.push_str(&format!(" at {}", self.speed));
        }
        if self.trim_silences {
            details.push_str(", silences trimmed");
        }
        if self.level_volume {
            details.push_str(", volume levelled");
        }
        details
    }
}

/// A playback speed from 0.5x to 3.0x in hundredths, such as `1.25x`.
///
/// The arrow keys move it in steps of [`PlaybackSpeed::STEP`]; a typed value may
/// fall between steps. It is written to JSON as a number such as `1.5`. Loading
/// never fails on a hand-edited value: one outside the range is clamped to it and
/// a finer one is rounded to the nearest hundredth, so a typo cannot make
/// `podcasts.json` unreadable. Typed values are strict instead, through
/// [`PlaybackSpeed::parse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "f64", into = "f64")]
pub struct PlaybackSpeed(u16);

impl PlaybackSpeed {
    /// Normal speed, which leaves episodes untouched.
    pub const NORMAL: Self = Self(100);
    /// The slowest speed, which is also the lowest tempo `ffmpeg`'s `atempo` accepts.
    pub const MIN: Self = Self(50);
    pub const MAX: Self = Self(300);
    /// How far one arrow-key press moves the speed, in hundredths.
    pub const STEP: u16 = 5;

    /// The speed in hundredths, so `1.25x` is `125`.
    pub fn hundredths(self) -> u16 {
        self.0
    }

    pub fn is_normal(self) -> bool {
        self == Self::NORMAL
    }

    /// This speed moved `delta` arrow-key steps, held inside the range.
    ///
    /// A typed speed between steps lands on the nearest step in the direction of
    /// travel first, so `1.37x` goes up to `1.40x` and down to `1.35x`.
    pub fn stepped(self, delta: i64) -> Self {
        let step = i64::from(Self::STEP);
        let current = i64::from(self.0);
        let target = if delta > 0 {
            (current.div_euclid(step) + delta) * step
        } else if delta < 0 {
            ((current + step - 1).div_euclid(step) + delta) * step
        } else {
            current
        };
        Self(target.clamp(i64::from(Self::MIN.0), i64::from(Self::MAX.0)) as u16)
    }

    /// Parses a typed speed such as `1.5`, `1.25` or `1.5x`, rejecting anything
    /// outside 0.5 to 3.0 or with more than two decimals.
    ///
    /// The text is read as plain decimal digits, never through `f64`, so forms a
    /// float parser accepts, such as `1e0`, `inf` or `3.000000001`, are refused
    /// rather than rounded. Trailing zeros past two decimals, as in `1.500`, are
    /// harmless and allowed; one `x` may follow the number.
    pub fn parse(text: &str) -> Result<Self, String> {
        let trimmed = text.trim();
        let invalid = || {
            format!(
                "'{}' is not a speed from 0.5 to 3.0 with at most two decimals, such as 1.5 or 1.25",
                trimmed
            )
        };
        let number = trimmed
            .strip_suffix(['x', 'X'])
            .unwrap_or(trimmed)
            .trim_end();
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let fraction = fraction.trim_end_matches('0');
        let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if (whole.is_empty() && fraction.is_empty())
            || whole.len() > 3
            || fraction.len() > 2
            || !all_digits(whole)
            || !all_digits(fraction)
        {
            return Err(invalid());
        }
        let whole: u32 = if whole.is_empty() {
            0
        } else {
            whole.parse().map_err(|_| invalid())?
        };
        let fraction: u32 = format!("{:0<2}", fraction).parse().map_err(|_| invalid())?;
        let hundredths = whole * 100 + fraction;
        if !(u32::from(Self::MIN.0)..=u32::from(Self::MAX.0)).contains(&hundredths) {
            return Err(invalid());
        }
        u16::try_from(hundredths).map(Self).map_err(|_| invalid())
    }

    /// The speed as a plain number, such as `1.5` or `1.25`, the form typing takes.
    pub fn number_text(self) -> String {
        if self.0.is_multiple_of(10) {
            format!("{}.{}", self.0 / 100, (self.0 / 10) % 10)
        } else {
            format!("{}.{:02}", self.0 / 100, self.0 % 100)
        }
    }
}

impl Default for PlaybackSpeed {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl From<f64> for PlaybackSpeed {
    fn from(value: f64) -> Self {
        if !value.is_finite() {
            return Self::NORMAL;
        }
        let hundredths = (value * 100.0)
            .round()
            .clamp(f64::from(Self::MIN.0), f64::from(Self::MAX.0));
        Self(hundredths as u16)
    }
}

impl From<PlaybackSpeed> for f64 {
    fn from(speed: PlaybackSpeed) -> Self {
        f64::from(speed.0) / 100.0
    }
}

impl fmt::Display for PlaybackSpeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x", self.number_text())
    }
}

/// How many episodes of one podcast download at the same time, from 1 to 30.
///
/// Loading never fails on a hand-edited number: one outside the range is clamped to
/// it, so `0` cannot leave a download waiting forever. Typed values are strict
/// instead, through [`SimultaneousDownloads::parse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "f64", into = "u8")]
pub struct SimultaneousDownloads(u8);

impl SimultaneousDownloads {
    pub const MIN: Self = Self(1);
    pub const MAX: Self = Self(30);
    /// What a saved podcast that does not name a count uses, so lowering the
    /// default for new podcasts leaves existing ones alone.
    pub const WHEN_UNSET: Self = Self(3);

    fn when_unset() -> Self {
        Self::WHEN_UNSET
    }

    pub fn get(self) -> u32 {
        self.0.into()
    }

    /// This count moved by `delta`, held inside the range.
    pub fn stepped(self, delta: i64) -> Self {
        let target = i64::from(self.0).saturating_add(delta);
        Self(target.clamp(Self::MIN.0.into(), Self::MAX.0.into()) as u8)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        text.trim()
            .parse()
            .ok()
            .filter(|count| (Self::MIN.0..=Self::MAX.0).contains(count))
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "'{text}' is not a whole number from {} to {}",
                    Self::MIN,
                    Self::MAX
                )
            })
    }
}

impl From<f64> for SimultaneousDownloads {
    fn from(value: f64) -> Self {
        if !value.is_finite() {
            return Self::WHEN_UNSET;
        }
        Self(value.round().clamp(Self::MIN.0.into(), Self::MAX.0.into()) as u8)
    }
}

impl From<SimultaneousDownloads> for u8 {
    fn from(count: SimultaneousDownloads) -> Self {
        count.0
    }
}

impl fmt::Display for SimultaneousDownloads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

static DEFAULT_PODCAST: LazyLock<Podcast> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../default.config.json"))
        .expect("default.config.json must be valid")
});

impl Default for Podcast {
    fn default() -> Self {
        DEFAULT_PODCAST.clone()
    }
}

/// Top-level configuration combining download path, podcast list, and defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub download_dir_location: String,
    pub podcasts: Vec<Podcast>,
    #[serde(default)]
    pub default_podcast: Podcast,
    #[serde(default)]
    pub default_mode: DefaultMode,
    #[serde(default)]
    pub banner_style: BannerStyle,
    #[serde(default)]
    pub podcast_sort: PodcastSort,
}

/// Metadata for a single episode parsed from an RSS feed.
#[derive(Debug, Clone)]
pub struct EpisodeInfo {
    pub title: String,
    pub feed_index: usize,
    pub pub_date: Option<String>,
    /// The feed's description of the episode as plain text; empty when it has none.
    pub description: String,
}

/// Progress events sent from the download task to the UI over mpsc.
#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Started {
        episode_name: String,
        index: usize,
        total: usize,
    },
    Completed {
        episode_name: String,
        index: usize,
    },
    /// `ffmpeg` has started re-encoding the episode, which can take minutes on a
    /// long episode with effects on; `Converted` or `ReencodeEnded` follows.
    Reencoding {
        episode_name: String,
        index: usize,
    },
    /// `ffmpeg` re-encoded the episode to MP3, applying `effects`.
    Converted {
        episode_name: String,
        index: usize,
        effects: AudioEffects,
    },
    /// `ffmpeg` stopped without producing a converted file (missing, timed out,
    /// or failed); a `Warning` carries the reason.
    ReencodeEnded {
        episode_name: String,
        index: usize,
    },
    Tagged {
        episode_name: String,
        index: usize,
    },
    /// The host refused a request for coming too fast. The batch waits `wait`,
    /// then downloads one episode at a time; nothing has failed.
    RateLimited {
        wait: Duration,
    },
    /// The host's headers say its request quota is used up, so new requests hold
    /// for `wait`, until it resets. No request was refused.
    QuotaReached {
        wait: Duration,
    },
    /// The hold announced by `QuotaReached` is over.
    QuotaReset,
    /// Something went wrong but the episode is on disk and usable, such as a
    /// conversion that could not run; it does not fail the download.
    Warning {
        message: String,
    },
    Error {
        message: String,
        active_index: Option<usize>,
    },
    Finished,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_to_mp3_defaults_to_false_when_missing_from_saved_json() {
        let podcast: Podcast = serde_json::from_str(
            r#"{
                "name": "Old Podcast",
                "feed_url": "https://example.com/feed.xml",
                "overwrite_tags": true,
                "overwrite_album_name": true,
                "overwrite_artist": true,
                "overwrite_title": true,
                "overwrite_file_name": false,
                "leading_zeros_amount": 3
            }"#,
        )
        .unwrap();

        assert!(!podcast.convert_to_mp3);
    }

    #[test]
    fn convert_to_mp3_true_round_trips() {
        let podcast = Podcast {
            convert_to_mp3: true,
            ..Podcast::default()
        };

        let json = serde_json::to_string(&podcast).unwrap();
        let back: Podcast = serde_json::from_str(&json).unwrap();

        assert!(json.contains("\"convert_to_mp3\":true"));
        assert!(back.convert_to_mp3);
    }

    #[test]
    fn new_podcast_template_does_not_convert_by_default() {
        assert!(!Podcast::default().convert_to_mp3);
        assert!(!Podcast::default().field_bool(10));
    }

    #[test]
    fn default_config_json_holds_the_new_podcast_defaults() {
        let template: serde_json::Value =
            serde_json::from_str(include_str!("../../default.config.json")).unwrap();

        assert_eq!(template["convert_to_mp3"], serde_json::Value::Bool(false));
        assert_eq!(template["playback_speed"], serde_json::json!(1.0));
        assert_eq!(template["simultaneous_downloads"], serde_json::json!(1));
        for effect in ["trim_silences", "level_volume", "mark_speed"] {
            assert_eq!(template[effect], serde_json::Value::Bool(false), "{effect}");
        }
    }

    #[test]
    fn audio_settings_default_to_off_when_missing_from_saved_json() {
        let podcast: Podcast = serde_json::from_str(
            r#"{
                "name": "Old Podcast",
                "feed_url": "https://example.com/feed.xml",
                "overwrite_tags": true,
                "overwrite_album_name": true,
                "overwrite_artist": true,
                "overwrite_title": true,
                "overwrite_file_name": false,
                "leading_zeros_amount": 3
            }"#,
        )
        .unwrap();

        assert_eq!(podcast.playback_speed, PlaybackSpeed::NORMAL);
        assert!(!podcast.trim_silences);
        assert!(!podcast.level_volume);
        assert!(!podcast.mark_speed);
        assert!(!podcast.uses_ffmpeg());
    }

    #[test]
    fn each_audio_effect_needs_ffmpeg_but_mark_speed_alone_does_not() {
        let with = |change: fn(&mut Podcast)| {
            let mut podcast = Podcast::default();
            change(&mut podcast);
            podcast.uses_ffmpeg()
        };

        assert!(with(|p| p.trim_silences = true));
        assert!(with(|p| p.level_volume = true));
        assert!(with(
            |p| p.playback_speed = PlaybackSpeed::parse("0.9").unwrap()
        ));
        assert!(!with(|p| p.mark_speed = true));
    }

    #[test]
    fn playback_speed_round_trips_as_a_plain_number() {
        let podcast = Podcast {
            playback_speed: PlaybackSpeed::parse("1.25").unwrap(),
            ..Podcast::default()
        };

        let json = serde_json::to_string(&podcast).unwrap();
        let back: Podcast = serde_json::from_str(&json).unwrap();

        assert!(json.contains("\"playback_speed\":1.25"), "{json}");
        assert_eq!(back.playback_speed.hundredths(), 125);
        assert!(back.uses_ffmpeg());
    }

    #[test]
    fn hand_edited_playback_speed_is_clamped_and_rounded_on_load() {
        let load = |speed: &str| {
            let json = format!(
                r#"{{"overwrite_tags": true, "overwrite_album_name": true, "overwrite_artist": true, "overwrite_title": true, "overwrite_file_name": false, "leading_zeros_amount": 0, "playback_speed": {speed}}}"#
            );
            serde_json::from_str::<Podcast>(&json)
                .unwrap()
                .playback_speed
                .hundredths()
        };

        assert_eq!(load("9"), 300);
        assert_eq!(load("0.1"), 50);
        assert_eq!(load("-2"), 50);
        assert_eq!(load("1.236"), 124);
        assert_eq!(load("2"), 200);
    }

    #[test]
    fn simultaneous_downloads_defaults_and_clamps_on_load() {
        let load = |setting: &str| {
            let json = format!(
                r#"{{"overwrite_tags": true, "overwrite_album_name": true, "overwrite_artist": true, "overwrite_title": true, "overwrite_file_name": false, "leading_zeros_amount": 0{setting}}}"#
            );
            serde_json::from_str::<Podcast>(&json)
                .unwrap()
                .simultaneous_downloads
                .get()
        };

        assert_eq!(load(""), 3, "configs saved before the setting existed");
        assert_eq!(load(r#", "simultaneous_downloads": 0"#), 1);
        assert_eq!(load(r#", "simultaneous_downloads": -4"#), 1);
        assert_eq!(load(r#", "simultaneous_downloads": 6"#), 6);
        assert_eq!(load(r#", "simultaneous_downloads": 2.9"#), 3);
        assert_eq!(load(r#", "simultaneous_downloads": 500"#), 30);
    }

    #[test]
    fn simultaneous_downloads_round_trips_as_a_whole_number() {
        let podcast = Podcast {
            simultaneous_downloads: SimultaneousDownloads::parse("5").unwrap(),
            ..Podcast::default()
        };
        let json = serde_json::to_string(&podcast).unwrap();
        assert!(json.contains("\"simultaneous_downloads\":5"), "{json}");
    }

    #[test]
    fn simultaneous_downloads_parse_and_steps_stay_in_range() {
        for bad in ["0", "31", "-1", "2.5", "", "many"] {
            assert!(SimultaneousDownloads::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(SimultaneousDownloads::parse("30").unwrap().get(), 30);
        let mut podcast = Podcast::default();
        assert_eq!(podcast.field_stepper(18), "1", "new podcasts download one");
        assert!(podcast.step_field(18, 3));
        assert_eq!(podcast.field_stepper(18), "4");
        podcast.step_field(18, -10);
        assert_eq!(podcast.simultaneous_downloads, SimultaneousDownloads::MIN);
        assert!(
            !podcast.step_field(18, -1),
            "a step past the limit is no change"
        );
        podcast.step_field(18, 100);
        assert_eq!(podcast.simultaneous_downloads, SimultaneousDownloads::MAX);
    }

    #[test]
    fn playback_speed_parse_takes_hundredths_from_half_to_triple_speed() {
        assert_eq!(PlaybackSpeed::parse("1.5").unwrap().hundredths(), 150);
        assert_eq!(PlaybackSpeed::parse("1.5x").unwrap().hundredths(), 150);
        assert_eq!(PlaybackSpeed::parse(" 1.37 ").unwrap().hundredths(), 137);
        assert_eq!(PlaybackSpeed::parse("3").unwrap(), PlaybackSpeed::MAX);
        assert_eq!(PlaybackSpeed::parse(".5").unwrap(), PlaybackSpeed::MIN);
        assert_eq!(PlaybackSpeed::parse("1.500").unwrap().hundredths(), 150);
        assert_eq!(PlaybackSpeed::parse("2.").unwrap().hundredths(), 200);
        assert_eq!(PlaybackSpeed::parse("1.25 x").unwrap().hundredths(), 125);

        for bad in [
            "0.49",
            "3.01",
            "1.255",
            "fast",
            "",
            "x",
            ".",
            "NaN",
            "inf",
            "1.5xxx",
            "1e0",
            "3.000000001",
            "+1.5",
            "-1",
            "1,5",
            "99999.5",
            "656",
            "999.99",
        ] {
            assert!(
                PlaybackSpeed::parse(bad).is_err(),
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn playback_speed_shows_one_or_two_decimals() {
        let shown = |text: &str| PlaybackSpeed::parse(text).unwrap().to_string();

        assert_eq!(shown("1"), "1.0x");
        assert_eq!(shown("1.5"), "1.5x");
        assert_eq!(shown("1.25"), "1.25x");
        assert_eq!(shown("1.05"), "1.05x");
        assert_eq!(shown("3"), "3.0x");
        assert_eq!(PlaybackSpeed::parse("1.37").unwrap().number_text(), "1.37");
    }

    #[test]
    fn playback_speed_steps_by_five_hundredths_and_stops_at_its_limits() {
        let mut podcast = Podcast::default();

        assert!(podcast.step_field(14, 1));
        assert_eq!(podcast.field_stepper(14), "1.05x");
        assert!(podcast.step_field(14, 1));
        assert_eq!(podcast.field_stepper(14), "1.1x");
        assert!(podcast.step_field(14, -12));
        assert_eq!(podcast.field_stepper(14), "0.5x");
        assert!(!podcast.step_field(14, -1));
        assert!(podcast.step_field(14, 100));
        assert_eq!(podcast.field_stepper(14), "3.0x");
        assert!(!podcast.step_field(14, 1));
    }

    #[test]
    fn a_typed_speed_between_steps_snaps_to_the_next_step_in_that_direction() {
        let typed = PlaybackSpeed::parse("1.37").unwrap();

        assert_eq!(typed.stepped(1).hundredths(), 140);
        assert_eq!(typed.stepped(-1).hundredths(), 135);
        assert_eq!(typed.stepped(2).hundredths(), 145);
        assert_eq!(
            PlaybackSpeed::parse("2.99").unwrap().stepped(1),
            PlaybackSpeed::MAX
        );
    }

    #[test]
    fn mark_speed_applies_only_when_the_speed_is_changed() {
        let mut podcast = Podcast::default();
        assert!(!podcast.field_applies(17));
        assert!(podcast.field_applies(15));

        podcast.playback_speed = PlaybackSpeed::parse("0.8").unwrap();
        assert!(podcast.field_applies(17));
    }

    #[test]
    fn reencode_label_names_every_effect() {
        let effects = |speed: &str, trim_silences, level_volume| {
            AudioEffects {
                speed: PlaybackSpeed::parse(speed).unwrap(),
                trim_silences,
                level_volume,
            }
            .reencode_label()
        };

        assert_eq!(effects("1", false, false), "converted to MP3");
        assert_eq!(effects("1.5", false, false), "re-encoded to MP3 at 1.5x");
        assert_eq!(
            effects("1", true, false),
            "re-encoded to MP3, silences trimmed"
        );
        assert_eq!(
            effects("1.25", true, true),
            "re-encoded to MP3 at 1.25x, silences trimmed, volume levelled"
        );
    }

    #[test]
    fn toggle_field_flips_each_bool_field_and_nothing_else() {
        for step in 0..19 {
            let mut podcast = Podcast::default();
            let before = podcast.field_bool(step);
            let toggled = podcast.toggle_field(step);
            assert_eq!(
                podcast.field_bool(step),
                before != toggled,
                "field {step} must read back flipped exactly when it toggled"
            );
            if !toggled {
                assert_eq!(
                    serde_json::to_value(&podcast).unwrap(),
                    serde_json::to_value(Podcast::default()).unwrap(),
                    "field {step} is not a bool, so nothing changes"
                );
            }
        }
    }

    #[test]
    fn leading_zeros_step_stops_at_zero() {
        let mut podcast = Podcast {
            leading_zeros_amount: 1,
            ..Podcast::default()
        };

        assert!(podcast.step_field(13, -1));
        assert!(!podcast.step_field(13, -1));
        assert_eq!(podcast.field_stepper(13), "0");
    }
}
