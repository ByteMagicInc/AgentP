//! Episode downloading with optional MP3 conversion, audio effects and tagging.

use std::fs;
use std::fs::File;
use std::io::{self, copy};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Result;
use id3::{Error, ErrorKind, Tag, TagLike};
use reqwest::Url;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use super::data::{AudioEffects, DownloadEvent, Podcast};

/// Download selected episodes by feed index, writing files, optionally re-encoding them
/// with `ffmpeg` to MP3 or with audio effects, and optionally applying tags.
pub async fn download_selected_episodes(
    main_path: &str,
    podcast: &Podcast,
    feed_indices: Vec<usize>,
    tx: mpsc::UnboundedSender<DownloadEvent>,
) -> Result<()> {
    let content = super::http::client()
        .get(&podcast.feed_url)
        .send()
        .await?
        .bytes()
        .await?;
    let channel = rss::Channel::read_from(&content[..])?;
    let length = channel.items.len();

    let channel_path = Path::new(main_path).join(podcast.effective_album_name());

    if !channel_path.is_dir() {
        fs::create_dir_all(&channel_path)?;
    }

    let total = feed_indices.len();
    let mut ffmpeg_missing = false;

    for (idx, feed_index) in feed_indices.iter().enumerate() {
        if *feed_index == 0 || *feed_index > length {
            let _ = tx.send(DownloadEvent::Error {
                message: format!(
                    "Episode index {} is out of range (feed has {} episodes) — skipping",
                    feed_index, length
                ),
            });
            continue;
        }
        let rss_idx = length - feed_index;
        let item = &channel.items[rss_idx];
        let enclosure = match item.enclosure.as_ref() {
            Some(enc) => enc,
            None => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!(
                        "Episode at index {} has no enclosure (download URL) — skipping",
                        feed_index
                    ),
                });
                continue;
            }
        };
        let episode_url = &enclosure.url;
        let episode_title = match item.title.as_ref() {
            Some(t) => t.clone(),
            None => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!("Episode at index {} has no title — skipping", feed_index),
                });
                continue;
            }
        };

        let _ = tx.send(DownloadEvent::Started {
            episode_name: episode_title.clone(),
            index: idx + 1,
            total,
        });

        let url = match Url::parse(episode_url) {
            Ok(u) => u,
            Err(e) => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!("Invalid URL for episode {} — skipping: {}", feed_index, e),
                });
                continue;
            }
        };
        let mut request = super::http::client().get(url.as_ref());
        if !podcast.user_agent.is_empty() {
            request = request.header(reqwest::header::USER_AGENT, &podcast.user_agent);
        }
        let response = match request.send().await {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!(
                        "Failed to download episode {} — skipping: {}",
                        feed_index, e
                    ),
                });
                continue;
            }
        };

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let final_url = response.url().clone();

        if content_type.starts_with("text/") {
            let blocking_domain = response.url().host_str().unwrap_or("unknown").to_string();
            let _ = tx.send(DownloadEvent::Error {
                message: format!(
                    "While downloading Episode {} — {}",
                    feed_index,
                    super::http::filter_block_message(&blocking_domain, url.as_str())
                ),
            });
            continue;
        }

        let content = match response.bytes().await {
            Ok(b) => b,
            Err(e) => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!(
                        "Failed to read response for episode {} — skipping: {}",
                        feed_index, e
                    ),
                });
                continue;
            }
        };

        let container = AudioContainer::sniff(&content);
        let file_name = download_file_name(
            podcast.overwrite_file_name,
            &episode_title,
            &url,
            &final_url,
            container,
        );

        let episode_add = channel_path.join(&file_name);

        match File::create(&episode_add) {
            Ok(mut file) => {
                if let Err(e) = copy(&mut content.as_ref(), &mut file) {
                    let _ = tx.send(DownloadEvent::Error {
                        message: format!(
                            "Failed to write episode {} — skipping: {}",
                            feed_index, e
                        ),
                    });
                    continue;
                }
            }
            Err(e) => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!(
                        "Failed to create file for episode {} — skipping: {}",
                        feed_index, e
                    ),
                });
                continue;
            }
        }

        let _ = tx.send(DownloadEvent::Completed {
            episode_name: episode_title.clone(),
        });

        let mut container = container;
        let mut episode_add = episode_add;
        if podcast.uses_ffmpeg() && container == AudioContainer::Unknown {
            let _ = tx.send(DownloadEvent::Warning {
                message: unrecognised_format_message(podcast, *feed_index),
            });
            continue;
        }
        let mut speed_mark = None;
        if !ffmpeg_missing && let Some(reencode) = Reencode::plan(podcast, container) {
            let mark = reencode.speed_mark().filter(|_| podcast.mark_speed);
            let target = reencoded_path(&episode_add, mark.as_deref());
            let _ = tx.send(DownloadEvent::Reencoding {
                episode_name: episode_title.clone(),
            });
            match convert_to_mp3(&episode_add, &target, reencode).await {
                Conversion::Converted { leftover } => {
                    if let Some(reason) = leftover {
                        let _ = tx.send(DownloadEvent::Warning {
                            message: format!(
                                "Converted episode {} to MP3 but could not delete the original {} — remove it by hand: {}",
                                feed_index,
                                episode_add.display(),
                                reason
                            ),
                        });
                    }
                    episode_add = target;
                    container = AudioContainer::Mp3;
                    speed_mark = mark;
                    let _ = tx.send(DownloadEvent::Converted {
                        episode_name: episode_title.clone(),
                        effects: reencode.effects,
                    });
                }
                Conversion::FfmpegMissing => {
                    ffmpeg_missing = true;
                    let _ = tx.send(DownloadEvent::Warning {
                        message: ffmpeg_missing_message(podcast),
                    });
                }
                Conversion::Failed(reason) => {
                    let _ = tx.send(DownloadEvent::Warning {
                        message: format!(
                            "Could not {} — kept the original file: {}",
                            reencode.describe(*feed_index),
                            reason
                        ),
                    });
                }
            }
        }

        if !podcast.overwrite_tags && !podcast.remove_images {
            continue;
        }

        let title = tag_title(podcast, *feed_index, &episode_title, speed_mark.as_deref());
        let tagged = match container {
            AudioContainer::Mp3 => write_id3_tags(&episode_add, podcast, &title),
            AudioContainer::Mpeg4 => write_mp4_tags(&episode_add, podcast, &title),
            AudioContainer::Adts
            | AudioContainer::Ogg
            | AudioContainer::Flac
            | AudioContainer::Wav => {
                let _ = tx.send(DownloadEvent::Warning {
                    message: format!(
                        "Episode {} is {} audio, which AgentP does not tag — saved without tagging",
                        feed_index,
                        container.label()
                    ),
                });
                continue;
            }
            AudioContainer::Unknown => {
                let _ = tx.send(DownloadEvent::Warning {
                    message: format!(
                        "Episode {} is not MP3 or MP4 audio — saved without tagging",
                        feed_index
                    ),
                });
                continue;
            }
        };

        match tagged {
            Ok(true) => {
                let _ = tx.send(DownloadEvent::Tagged {
                    episode_name: episode_title,
                });
            }
            Ok(false) => {}
            Err(e) => {
                let _ = tx.send(DownloadEvent::Error {
                    message: format!(
                        "Failed to write tags for episode {} — skipping tagging: {}",
                        feed_index, e
                    ),
                });
            }
        }
    }

    let _ = tx.send(DownloadEvent::Finished);
    Ok(())
}

/// The audio container of a downloaded episode, sniffed from its first bytes.
///
/// The bytes decide, never the URL or `Content-Type`: some feeds mix `audio/mp4`
/// `.m4a` episodes into an MP3 feed, and an ID3 tag prepended to an MP4 file leaves
/// it unplayable, so MP4 is tagged with `mp4ameta` instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioContainer {
    Mp3,
    Mpeg4,
    Adts,
    Ogg,
    Flac,
    Wav,
    Unknown,
}

/// Length of a leading ID3v2 tag: the 10-byte header, the syncsafe size it declares,
/// and a 10-byte footer when its flag is set. `None` when the header is not valid ID3v2.
fn id3v2_len(bytes: &[u8]) -> Option<usize> {
    let header = bytes.get(..10)?;
    if &header[..3] != b"ID3" || header[6..].iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    let size = header[6..]
        .iter()
        .fold(0usize, |len, b| (len << 7) | usize::from(*b));
    let footer = if header[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + size + footer)
}

impl AudioContainer {
    /// An ID3v2 tag is skipped, and what follows decides between raw AAC, FLAC and MP3;
    /// anything after the tag that is not clearly AAC or FLAC is treated as MP3.
    ///
    /// MPEG audio frames and AAC ADTS frames share the leading sync bits; ADTS always
    /// sets the two layer bits to `00`, which no MPEG audio frame uses.
    ///
    /// Only one leading tag is skipped, without recursing, so stacked tags from a
    /// hostile feed cannot overflow the stack.
    fn sniff(bytes: &[u8]) -> Self {
        if bytes.len() >= 8 && &bytes[4..8] == b"ftyp" {
            return Self::Mpeg4;
        }
        if bytes.starts_with(b"OggS") {
            return Self::Ogg;
        }
        if bytes.starts_with(b"fLaC") {
            return Self::Flac;
        }
        if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE" {
            return Self::Wav;
        }
        if bytes.starts_with(b"ID3") {
            let rest = id3v2_len(bytes)
                .and_then(|len| bytes.get(len..))
                .unwrap_or_default();
            return if rest.starts_with(b"fLaC") {
                Self::Flac
            } else if rest.len() >= 2 && rest[0] == 0xFF && rest[1] & 0xF6 == 0xF0 {
                Self::Adts
            } else {
                Self::Mp3
            };
        }
        if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] & 0xE0 != 0xE0 {
            return Self::Unknown;
        }
        let version = (bytes[1] >> 3) & 0b11;
        let layer = (bytes[1] >> 1) & 0b11;
        if layer == 0 {
            if bytes[1] & 0xF0 == 0xF0 {
                Self::Adts
            } else {
                Self::Unknown
            }
        } else if version == 0b01 {
            Self::Unknown
        } else {
            Self::Mp3
        }
    }

    /// The extension used when the URL's own is not one of
    /// [`allowed_extensions`](Self::allowed_extensions): it goes after the episode
    /// title, or is appended to the kept URL file name.
    fn default_extension(self) -> &'static str {
        match self {
            Self::Mpeg4 => "m4a",
            Self::Adts => "aac",
            Self::Ogg => "ogg",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Mp3 | Self::Unknown => "mp3",
        }
    }

    /// Audio extensions a file of this container may keep from its URL.
    fn allowed_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Mpeg4 => &["m4a", "m4b", "mp4"],
            Self::Mp3 => &["mp3"],
            Self::Adts => &["aac"],
            Self::Ogg => &["ogg", "oga", "opus"],
            Self::Flac => &["flac"],
            Self::Wav => &["wav"],
            Self::Unknown => &["mp3", "ogg", "oga", "opus", "flac", "wav"],
        }
    }

    /// The `ffmpeg` demuxer for this container, passed with `-f` so `ffmpeg` never
    /// probes an untrusted file into a playlist or concat demuxer. `None` means the
    /// file was not positively identified, so `ffmpeg` never runs on it.
    fn ffmpeg_input_format(self) -> Option<&'static str> {
        match self {
            Self::Mp3 => Some("mp3"),
            Self::Mpeg4 => Some("mov"),
            Self::Adts => Some("aac"),
            Self::Ogg => Some("ogg"),
            Self::Flac => Some("flac"),
            Self::Wav => Some("wav"),
            Self::Unknown => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::Mpeg4 => "MP4",
            Self::Adts => "raw AAC",
            Self::Ogg => "Ogg",
            Self::Flac => "FLAC",
            Self::Wav => "WAV",
            Self::Unknown => "unrecognised",
        }
    }

    fn accepts_extension(self, extension: &str) -> bool {
        self.allowed_extensions().contains(&extension)
    }
}

/// What `ffmpeg` does to one episode: decode it with a forced demuxer and encode MP3,
/// applying the podcast's audio effects.
///
/// Any effect always produces MP3, whatever the source and Convert To MP3 say, so
/// one `ffmpeg` pass both applies the effects and converts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reencode {
    input_format: &'static str,
    effects: AudioEffects,
}

/// The `silenceremove` settings Trim Silences uses: a pause quieter than -45 dB that
/// lasts longer than about 0.6 s is shortened to about 0.6 s (`stop_duration` plus
/// `stop_silence`, as measured on this filter), and shorter pauses, the rhythm of
/// normal speech, are left alone.
const TRIM_SILENCES_FILTER: &str =
    "silenceremove=stop_periods=-1:stop_threshold=-45dB:stop_duration=0.4:stop_silence=0.2";

/// The filter Level Volume uses: `dynaudnorm` raises quiet stretches and lowers
/// loud ones as the episode goes, without changing its sample rate.
const LEVEL_VOLUME_FILTER: &str = "dynaudnorm";

impl Reencode {
    /// `None` when the episode stays as downloaded: nothing asks for `ffmpeg`, the
    /// only request is converting a file that is already MP3, or the container was
    /// not positively identified.
    fn plan(podcast: &Podcast, container: AudioContainer) -> Option<Self> {
        let effects = podcast.audio_effects();
        let converts = podcast.convert_to_mp3 && container != AudioContainer::Mp3;
        if !converts && effects.is_none() {
            return None;
        }
        Some(Self {
            input_format: container.ffmpeg_input_format()?,
            effects,
        })
    }

    /// What the run does to episode `feed_index`, worded to follow "Could not".
    fn describe(self, feed_index: usize) -> String {
        if self.effects.is_none() {
            format!("convert episode {} to MP3", feed_index)
        } else {
            format!(
                "re-encode episode {} {}",
                feed_index,
                self.effects.details()
            )
        }
    }

    /// The suffix Mark Speed adds to the title and file name, such as ` (1.5x)`, or
    /// `None` at normal speed.
    fn speed_mark(self) -> Option<String> {
        let speed = self.effects.speed;
        (!speed.is_normal()).then(|| format!(" ({})", speed))
    }

    /// The `-filter:a` value, or `None` when there is no effect to apply.
    ///
    /// Silences are trimmed first, while the pauses are still at their quietest,
    /// then the volume is levelled, then the tempo changes. Each `atempo` stays at
    /// or below 2.0: above that one instance skips samples instead of blending them,
    /// so faster speeds chain a 2.0 with the remainder. The 0.5 floor of
    /// `PlaybackSpeed` is the lowest tempo one `atempo` accepts.
    fn audio_filter(self) -> Option<String> {
        let mut filters = Vec::new();
        if self.effects.trim_silences {
            filters.push(TRIM_SILENCES_FILTER.to_string());
        }
        if self.effects.level_volume {
            filters.push(LEVEL_VOLUME_FILTER.to_string());
        }
        let hundredths = self.effects.speed.hundredths();
        match hundredths {
            100 => {}
            0..=200 => filters.push(format!("atempo={}", f64::from(hundredths) / 100.0)),
            _ => filters.push(format!("atempo=2,atempo={}", f64::from(hundredths) / 200.0)),
        }
        (!filters.is_empty()).then(|| filters.join(","))
    }

    /// The audio filter and its companion options, empty when there is no effect.
    ///
    /// Chapters and the ID3 `TLEN` length are dropped when the timing changes,
    /// by speed or trimmed silences: `-map_metadata` would copy them unchanged, so
    /// chapters would point at the wrong audio and players that trust `TLEN` would
    /// show the old length. Levelling alone keeps the timing, so it keeps both.
    fn filter_args(self) -> Vec<String> {
        let Some(filter) = self.audio_filter() else {
            return Vec::new();
        };
        let mut args = vec!["-filter:a".to_string(), filter];
        if !self.effects.speed.is_normal() || self.effects.trim_silences {
            args.extend(["-map_chapters", "-1", "-metadata", "TLEN="].map(String::from));
        }
        args
    }
}

/// Where a re-encode writes the MP3: `source` with an `.mp3` extension, and the
/// Mark Speed suffix before it when there is one.
///
/// An unmarked source already named `.mp3` in any case keeps its exact path, so
/// the MP3 replaces it in place. Lowercasing `episode.MP3` instead would name the
/// same file on a case-insensitive disk under a path that compares unequal, and
/// the cleanup in [`convert_to_mp3`] would then delete the new MP3 as the original.
fn reencoded_path(source: &Path, speed_mark: Option<&str>) -> PathBuf {
    let Some(mark) = speed_mark else {
        let already_mp3 = source
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"));
        return if already_mp3 {
            source.to_path_buf()
        } else {
            source.with_extension("mp3")
        };
    };
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    source.with_file_name(format!("{}{}.mp3", stem, mark))
}

/// Each setting of `podcast` in use that needs `ffmpeg`, in field order: the work
/// it asks for, worded to follow "without", and how to turn it off, worded to
/// follow "install ffmpeg, or".
fn ffmpeg_settings_in_use(podcast: &Podcast) -> Vec<(String, &'static str)> {
    let speed = podcast.playback_speed;
    [
        (
            podcast.convert_to_mp3,
            "converting to MP3".to_string(),
            "turn off Convert To MP3",
        ),
        (
            !speed.is_normal(),
            format!("changing its speed to {}", speed),
            "set Playback Speed to 1.0x",
        ),
        (
            podcast.trim_silences,
            "trimming silences".to_string(),
            "turn off Trim Silences",
        ),
        (
            podcast.level_volume,
            "levelling the volume".to_string(),
            "turn off Level Volume",
        ),
    ]
    .into_iter()
    .filter(|(in_use, ..)| *in_use)
    .map(|(_, work, turn_off)| (work, turn_off))
    .collect()
}

/// The warning for an episode that needs `ffmpeg` but is not a format AgentP
/// recognises, naming the work it was saved without; tagging is named only when
/// the podcast asks for it.
fn unrecognised_format_message(podcast: &Podcast, feed_index: usize) -> String {
    let mut skipped = skipped_ffmpeg_work(podcast);
    if podcast.overwrite_tags || podcast.remove_images {
        skipped.push("tagging".to_string());
    }
    format!(
        "Episode {} is not a recognised audio format — saved as downloaded, without {}",
        feed_index,
        join_alternatives(&skipped)
    )
}

/// The steps `ffmpeg` would have taken on an episode, each worded to follow "without".
fn skipped_ffmpeg_work(podcast: &Podcast) -> Vec<String> {
    ffmpeg_settings_in_use(podcast)
        .into_iter()
        .map(|(work, _)| work)
        .collect()
}

/// `items` joined as alternatives: `a`, `a or b`, `a, b or c`.
fn join_alternatives(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} or {}", rest.join(", "), last),
    }
}

/// The one warning a batch gives when `ffmpeg` is missing, naming the settings that need it.
fn ffmpeg_missing_message(podcast: &Podcast) -> String {
    if podcast.audio_effects().is_none() {
        return "ffmpeg was not found on PATH, so episodes are kept in their original format \
            — install ffmpeg or turn off Convert To MP3"
            .to_string();
    }
    let (work, turn_off): (Vec<String>, Vec<&str>) =
        ffmpeg_settings_in_use(podcast).into_iter().unzip();
    format!(
        "ffmpeg was not found on PATH, so episodes are saved as downloaded, without {} \
            — install ffmpeg, or {}",
        join_alternatives(&work),
        turn_off.join(" and ")
    )
}

/// Outcome of re-encoding one episode to MP3.
enum Conversion {
    /// The MP3 is in place; carries the reason when the original could not be deleted.
    Converted {
        leftover: Option<String>,
    },
    /// `ffmpeg` is not on `PATH`; the batch warns once and stops trying.
    FfmpegMissing,
    Failed(String),
}

/// Re-encodes `source` to MP3 at `target` with `ffmpeg`, applying the planned effects,
/// keeping cover art and metadata.
///
/// `ffmpeg` writes to a `.part` file next to `target`, which is renamed into place only
/// after it succeeds, and `source` is removed only after that, so every failure leaves
/// the original download on disk. `source` and `target` may be the same path. When
/// copying a video stream fails, which happens for real video rather than cover art,
/// the conversion is retried once with video dropped; if that fails too, both failures
/// are reported. A run that exceeds [`FFMPEG_TIMEOUT`] is killed and not retried.
async fn convert_to_mp3(source: &Path, target: &Path, reencode: Reencode) -> Conversion {
    let (source, target) = match (std::path::absolute(source), std::path::absolute(target)) {
        (Ok(source), Ok(target)) => (source, target),
        (Err(e), _) | (_, Err(e)) => {
            return Conversion::Failed(format!("could not resolve the file path: {}", e));
        }
    };
    let mut partial = target.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);

    let mut result = run_ffmpeg(&source, &partial, reencode, FFMPEG_KEEP_ART_ARGS).await;
    if let FfmpegRun::Failed(first) = result {
        result = match run_ffmpeg(&source, &partial, reencode, FFMPEG_DROP_VIDEO_ARGS).await {
            FfmpegRun::Failed(second) if second == first => FfmpegRun::Failed(first),
            FfmpegRun::Failed(second) => {
                FfmpegRun::Failed(format!("{}; without video: {}", first, second))
            }
            other => other,
        };
    }

    match result {
        FfmpegRun::Succeeded => {}
        FfmpegRun::Missing => return Conversion::FfmpegMissing,
        FfmpegRun::TimedOut => {
            let _ = fs::remove_file(&partial);
            return Conversion::Failed(format!(
                "ffmpeg took longer than {} minutes and was stopped",
                FFMPEG_TIMEOUT.as_secs() / 60
            ));
        }
        FfmpegRun::Failed(reason) => {
            let _ = fs::remove_file(&partial);
            return Conversion::Failed(reason);
        }
    }

    if let Err(e) = fs::rename(&partial, &target) {
        let _ = fs::remove_file(&partial);
        return Conversion::Failed(format!("could not move the MP3 into place: {}", e));
    }

    let leftover = if source != target {
        fs::remove_file(&source).err().map(|e| e.to_string())
    } else {
        None
    };

    Conversion::Converted { leftover }
}

enum FfmpegRun {
    Succeeded,
    Missing,
    TimedOut,
    Failed(String),
}

/// Longest one `ffmpeg` run may take before it is killed, so one bad file cannot stall
/// the rest of a download batch.
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Runs one `ffmpeg` conversion from `source` to `output`, both absolute paths.
///
/// The input demuxer is forced with `-f`, only the `file` protocol is allowed, and both
/// paths carry a `file:` prefix so a path can never be read as an option or a URL.
///
/// On a timeout it awaits `Child::kill`, so the process has exited before the caller
/// deletes the `.part` file: Windows refuses to delete a file a dying process holds.
async fn run_ffmpeg(
    source: &Path,
    output: &Path,
    reencode: Reencode,
    stream_args: &[&str],
) -> FfmpegRun {
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .args(FFMPEG_INPUT_ARGS)
        .args(["-f", reencode.input_format, "-i"])
        .arg(file_url(source))
        .args(stream_args)
        .args(reencode.filter_args())
        .args(FFMPEG_OUTPUT_ARGS)
        .arg(file_url(output))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FfmpegRun::Missing,
        Err(e) => return FfmpegRun::Failed(format!("could not run ffmpeg: {}", e)),
    };
    let stderr = child.stderr.take();
    let read_stderr = async move {
        let mut buffer = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_end(&mut buffer).await;
        }
        buffer
    };

    let finished = tokio::time::timeout(FFMPEG_TIMEOUT, async {
        tokio::join!(child.wait(), read_stderr)
    })
    .await;
    let Ok((status, stderr)) = finished else {
        let _ = child.kill().await;
        return FfmpegRun::TimedOut;
    };

    match status {
        Ok(status) if status.success() => FfmpegRun::Succeeded,
        Ok(status) => FfmpegRun::Failed(
            ffmpeg_failure_reason(&stderr)
                .unwrap_or_else(|| format!("ffmpeg exited with {}", status)),
        ),
        Err(e) => FfmpegRun::Failed(format!("could not wait for ffmpeg: {}", e)),
    }
}

fn file_url(path: &Path) -> std::ffi::OsString {
    let mut url = std::ffi::OsString::from("file:");
    url.push(path.as_os_str());
    url
}

/// Global and input options: overwrite, never read the terminal, errors only, and no
/// protocol but local files.
const FFMPEG_INPUT_ARGS: &[&str] = &[
    "-y",
    "-nostdin",
    "-loglevel",
    "error",
    "-protocol_whitelist",
    "file",
];

/// First audio stream, plus cover art copied as an attached picture when present.
const FFMPEG_KEEP_ART_ARGS: &[&str] = &["-map", "0:a:0", "-map", "0:v?", "-c:v", "copy"];

/// First audio stream only, for sources whose video stream MP3 cannot hold.
const FFMPEG_DROP_VIDEO_ARGS: &[&str] = &["-map", "0:a:0", "-vn"];

/// Encoding: LAME VBR quality 4 (about 130–165 kbps) with the source metadata kept.
const FFMPEG_OUTPUT_ARGS: &[&str] = &[
    "-map_metadata",
    "0",
    "-codec:a",
    "libmp3lame",
    "-q:a",
    "4",
    "-id3v2_version",
    "3",
    "-f",
    "mp3",
];

/// The last non-empty line of `ffmpeg`'s stderr, cut to 200 characters.
fn ffmpeg_failure_reason(stderr: &[u8]) -> Option<String> {
    let stderr = String::from_utf8_lossy(stderr);
    let line = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if line.chars().count() > 200 {
        Some(format!("{}…", line.chars().take(200).collect::<String>()))
    } else {
        Some(line.to_string())
    }
}

/// The title tag AgentP writes: the episode title, after the episode number when
/// Append Number To Title is on, and before `speed_mark` when Mark Speed added one.
fn tag_title(
    podcast: &Podcast,
    feed_index: usize,
    episode_title: &str,
    speed_mark: Option<&str>,
) -> String {
    let mark = speed_mark.unwrap_or_default();
    if !podcast.append_number_to_title {
        return format!("{}{}", episode_title, mark);
    }
    let leading_zeros = match podcast.leading_zeros_amount {
        0 => String::new(),
        _ => get_leading_zeros(&podcast.leading_zeros_amount, feed_index),
    };
    format!("{}{} {}{}", leading_zeros, feed_index, episode_title, mark)
}

/// Applies the podcast's tag settings as ID3; returns `false` when there was nothing to change.
fn write_id3_tags(path: &Path, podcast: &Podcast, title: &str) -> Result<bool> {
    let mut tag = if podcast.remove_existing_tags && podcast.overwrite_tags {
        Tag::new()
    } else {
        match Tag::read_from_path(path) {
            Ok(tag) => tag,
            Err(Error {
                kind: ErrorKind::NoTag,
                ..
            }) => {
                if podcast.remove_images && !podcast.overwrite_tags {
                    return Ok(false);
                }
                Tag::new()
            }
            Err(err) => return Err(err.into()),
        }
    };

    if podcast.remove_images {
        tag.remove("APIC");
    }

    if podcast.overwrite_tags {
        if podcast.overwrite_title {
            tag.set_title(title);
        }
        if podcast.overwrite_album_name {
            tag.set_album(podcast.effective_album_name());
        }
        if podcast.overwrite_artist {
            tag.set_album_artist(&podcast.artist);
            tag.set_artist(&podcast.artist);
        }
    }

    tag.write_to_path(path, tag.version())?;
    Ok(true)
}

/// Applies the podcast's tag settings as MP4 metadata atoms, leaving the container intact.
fn write_mp4_tags(path: &Path, podcast: &Podcast, title: &str) -> Result<bool> {
    let mut tag = if podcast.remove_existing_tags && podcast.overwrite_tags {
        mp4ameta::Userdata::default()
    } else {
        mp4ameta::Tag::read_from_path(path)?.userdata
    };

    if podcast.remove_images {
        tag.remove_artworks();
    }

    if podcast.overwrite_tags {
        if podcast.overwrite_title {
            tag.set_title(title);
        }
        if podcast.overwrite_album_name {
            tag.set_album(podcast.effective_album_name());
        }
        if podcast.overwrite_artist {
            tag.set_album_artist(&podcast.artist);
            tag.set_artist(&podcast.artist);
        }
    }

    tag.write_to_path(path)?;
    Ok(true)
}

fn get_leading_zeros(leading_zeros_amount: &usize, i: usize) -> String {
    let number_of_zeros = leading_zeros_amount.saturating_sub(i.to_string().len() - 1);
    std::iter::repeat_n('0', number_of_zeros).collect()
}

fn download_file_name(
    overwrite_file_name: bool,
    episode_title: &str,
    request_url: &Url,
    response_url: &Url,
    container: AudioContainer,
) -> String {
    let url_name = url_file_name(request_url).or_else(|| url_file_name(response_url));

    let url_extension = url_name
        .as_deref()
        .and_then(file_extension)
        .filter(|e| container.accepts_extension(e));

    if overwrite_file_name {
        let extension = url_extension.unwrap_or_else(|| container.default_extension().to_string());
        return format!("{}.{}", sanitize_filename(episode_title), extension);
    }

    match url_name {
        Some(name) if url_extension.is_some() => name,
        Some(name) => format!("{}.{}", name, container.default_extension()),
        None => format!("default.{}", container.default_extension()),
    }
}

fn file_extension(file_name: &str) -> Option<String> {
    Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 4 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|e| e.to_ascii_lowercase())
}

fn url_file_name(url: &Url) -> Option<String> {
    let segment = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|segment| !segment.is_empty())?;

    let decoded = urlencoding::decode(segment).unwrap_or(std::borrow::Cow::Borrowed(segment));
    if let Ok(nested_url) = Url::parse(&decoded)
        && let Some(name) = nested_url
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
            .map(sanitize_filename)
            .filter(|n| !n.is_empty())
    {
        return Some(name);
    }

    let sanitized = sanitize_filename(segment);
    if sanitized.is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

pub(crate) fn sanitize_filename(filename: &str) -> String {
    let options = sanitize_filename::Options {
        truncate: true,
        windows: true,
        replacement: "_",
    };
    sanitize_filename::sanitize_with_options(filename, options)
}

#[cfg(test)]
mod tests {
    use super::super::data::PlaybackSpeed;
    use super::*;

    #[test]
    fn remove_images_strips_embedded_picture_via_round_trip() {
        use id3::Version;
        use id3::frame::{Content, Picture, PictureType};

        let dir = std::env::temp_dir().join("agentp_remove_images_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("episode.mp3");
        File::create(&path).unwrap();

        let mut tag = Tag::new();
        tag.set_title("Episode One");
        tag.add_frame(id3::Frame::with_content(
            "APIC",
            Content::Picture(Picture {
                mime_type: "image/jpeg".to_string(),
                picture_type: PictureType::CoverFront,
                description: "cover".to_string(),
                data: vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46],
            }),
        ));
        tag.write_to_path(&path, Version::Id3v24).unwrap();

        assert_eq!(
            Tag::read_from_path(&path).unwrap().pictures().count(),
            1,
            "sanity: the embedded picture should be present before removal"
        );

        let mut tag = Tag::read_from_path(&path).unwrap();
        tag.remove("APIC");
        tag.write_to_path(&path, tag.version()).unwrap();

        let result = Tag::read_from_path(&path).unwrap();
        assert_eq!(
            result.pictures().count(),
            0,
            "the embedded picture should be removed"
        );
        assert_eq!(
            result.title(),
            Some("Episode One"),
            "non-image tags should be preserved after image removal"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn leading_zeros_3_digits_index_1() {
        assert_eq!(get_leading_zeros(&3, 1), "000");
    }

    #[test]
    fn leading_zeros_3_digits_index_10() {
        assert_eq!(get_leading_zeros(&3, 10), "00");
    }

    #[test]
    fn leading_zeros_3_digits_index_100() {
        assert_eq!(get_leading_zeros(&3, 100), "0");
    }

    #[test]
    fn leading_zeros_zero_returns_empty() {
        assert_eq!(get_leading_zeros(&0, 5), "");
    }

    #[test]
    fn sanitize_normal_filename() {
        let result = sanitize_filename("hello world");
        assert_eq!(result, "hello world");
    }

    #[test]
    fn sanitize_special_chars() {
        let result = sanitize_filename("test/file:name");
        assert!(!result.contains('/'));
        assert!(!result.contains(':'));
    }

    #[test]
    fn overwrite_file_name_true_uses_episode_title() {
        let request_url = Url::parse("https://example.com/request.mp3").unwrap();
        let response_url = Url::parse("https://cdn.example.com/final.mp3").unwrap();

        let result = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &response_url,
            AudioContainer::Mp3,
        );

        assert_eq!(result, "Episode Title.mp3");
    }

    #[test]
    fn overwrite_file_name_false_prefers_request_url() {
        let request_url = Url::parse("https://example.com/original-file.mp3").unwrap();
        let response_url = Url::parse("https://cdn.example.com/transcoded.mp3").unwrap();

        let result = download_file_name(
            false,
            "Episode Title",
            &request_url,
            &response_url,
            AudioContainer::Mp3,
        );

        assert_eq!(result, "original-file.mp3");
    }

    #[test]
    fn overwrite_file_name_false_falls_back_to_response_url() {
        let request_url = Url::parse("https://example.com/").unwrap();
        let response_url = Url::parse("https://cdn.example.com/actual-file-123.mp3").unwrap();

        let result = download_file_name(
            false,
            "Episode Title",
            &request_url,
            &response_url,
            AudioContainer::Mp3,
        );

        assert_eq!(result, "actual-file-123.mp3");
    }

    #[test]
    fn overwrite_file_name_false_defaults_when_urls_have_no_filename() {
        let request_url = Url::parse("https://example.com/").unwrap();
        let response_url = Url::parse("https://cdn.example.com/").unwrap();

        let result = download_file_name(
            false,
            "Episode Title",
            &request_url,
            &response_url,
            AudioContainer::Mp3,
        );

        assert_eq!(result, "default.mp3");
    }

    #[test]
    fn url_file_name_extracts_from_encoded_nested_url() {
        let url = Url::parse("https://anchor.fm/s/abc123/podcast/play/118326598/https%3A%2F%2Fd3ctxlq1ktw2nl.cloudfront.net%2Fstaging%2F2026-3-12%2Fepisode-file.mp3").unwrap();

        let result = url_file_name(&url);

        assert_eq!(result, Some("episode-file.mp3".to_string()));
    }

    #[test]
    fn url_file_name_normal_segment_unchanged() {
        let url = Url::parse("https://example.com/test.mp3").unwrap();

        let result = url_file_name(&url);

        assert_eq!(result, Some("test.mp3".to_string()));
    }

    #[test]
    fn sniff_detects_mpeg4_by_ftyp_box() {
        let bytes = b"\x00\x00\x00\x1cftypM4A \x00\x00\x02\x00";

        assert_eq!(AudioContainer::sniff(bytes), AudioContainer::Mpeg4);
    }

    #[test]
    fn sniff_detects_mp3_with_id3_header() {
        assert_eq!(
            AudioContainer::sniff(b"ID3\x04\x00\x00\x00\x00\x01\x1b"),
            AudioContainer::Mp3
        );
    }

    fn id3_then(flags: u8, size: [u8; 4], tag_body: usize, audio: &[u8]) -> Vec<u8> {
        let mut bytes = b"ID3\x04\x00".to_vec();
        bytes.push(flags);
        bytes.extend_from_slice(&size);
        bytes.extend(std::iter::repeat_n(0u8, tag_body));
        bytes.extend_from_slice(audio);
        bytes
    }

    #[test]
    fn sniff_looks_past_an_id3_tag_for_raw_aac() {
        let bytes = id3_then(0, [0, 0, 0, 5], 5, &[0xFF, 0xF1, 0x50, 0x80]);

        assert_eq!(AudioContainer::sniff(&bytes), AudioContainer::Adts);
    }

    #[test]
    fn sniff_looks_past_an_id3_tag_for_flac() {
        let bytes = id3_then(0, [0, 0, 1, 0], 128, b"fLaC\x00\x00\x00\x22");

        assert_eq!(AudioContainer::sniff(&bytes), AudioContainer::Flac);
    }

    #[test]
    fn sniff_keeps_mp3_after_an_id3_tag() {
        let bytes = id3_then(0, [0, 0, 0, 5], 5, &[0xFF, 0xFB, 0x90, 0x64]);

        assert_eq!(AudioContainer::sniff(&bytes), AudioContainer::Mp3);
    }

    #[test]
    fn sniff_falls_back_to_mp3_for_a_malformed_or_truncated_id3_tag() {
        let not_syncsafe = id3_then(0, [0, 0, 0, 0x85], 5, &[0xFF, 0xF1, 0x50, 0x80]);
        let past_the_end = id3_then(0, [0, 0, 0x7F, 0x7F], 5, &[0xFF, 0xF1, 0x50, 0x80]);

        assert_eq!(AudioContainer::sniff(&not_syncsafe), AudioContainer::Mp3);
        assert_eq!(AudioContainer::sniff(&past_the_end), AudioContainer::Mp3);
        assert_eq!(AudioContainer::sniff(b"ID3"), AudioContainer::Mp3);
    }

    #[test]
    fn sniff_skips_only_one_id3_tag_without_recursing() {
        let mut bytes = Vec::new();
        for _ in 0..1_000_000 {
            bytes.extend_from_slice(&[b'I', b'D', b'3', 4, 0, 0, 0, 0, 0, 0]);
        }
        bytes.extend_from_slice(&[0xFF, 0xF1, 0x50, 0x80]);

        assert_eq!(AudioContainer::sniff(&bytes), AudioContainer::Mp3);
    }

    #[test]
    fn sniff_skips_an_id3_footer_when_its_flag_is_set() {
        let mut bytes = id3_then(0x10, [0, 0, 0, 5], 15, &[0xFF, 0xF1, 0x50, 0x80]);

        assert_eq!(AudioContainer::sniff(&bytes), AudioContainer::Adts);

        bytes[5] = 0;
        assert_eq!(AudioContainer::sniff(&bytes), AudioContainer::Mp3);
    }

    #[test]
    fn id3_tagged_raw_aac_named_mp3_gets_an_aac_extension() {
        let bytes = id3_then(0, [0, 0, 0, 5], 5, &[0xFF, 0xF1, 0x50, 0x80]);
        let url = Url::parse("https://example.com/ep.mp3").unwrap();

        let name = download_file_name(false, "Episode", &url, &url, AudioContainer::sniff(&bytes));

        assert_eq!(name, "ep.mp3.aac");
    }

    #[test]
    fn sniff_detects_mp3_frame_sync() {
        assert_eq!(
            AudioContainer::sniff(&[0xFF, 0xFB, 0x90, 0x64]),
            AudioContainer::Mp3
        );
    }

    #[test]
    fn sniff_reports_unknown_for_other_formats() {
        assert_eq!(
            AudioContainer::sniff(b"<html><body>"),
            AudioContainer::Unknown
        );
        assert_eq!(AudioContainer::sniff(b""), AudioContainer::Unknown);
    }

    #[test]
    fn sniff_detects_ogg_flac_and_wav_by_magic_bytes() {
        assert_eq!(
            AudioContainer::sniff(b"OggS\x00\x02\x00\x00"),
            AudioContainer::Ogg
        );
        assert_eq!(
            AudioContainer::sniff(b"fLaC\x00\x00\x00\x22"),
            AudioContainer::Flac
        );
        assert_eq!(
            AudioContainer::sniff(b"RIFF\x24\x08\x00\x00WAVEfmt "),
            AudioContainer::Wav
        );
        assert_eq!(
            AudioContainer::sniff(b"RIFF\x24\x08\x00\x00AVI LIST"),
            AudioContainer::Unknown
        );
    }

    #[test]
    fn only_positively_identified_formats_reach_ffmpeg() {
        assert_eq!(AudioContainer::Mp3.ffmpeg_input_format(), Some("mp3"));
        assert_eq!(AudioContainer::Mpeg4.ffmpeg_input_format(), Some("mov"));
        assert_eq!(AudioContainer::Adts.ffmpeg_input_format(), Some("aac"));
        assert_eq!(AudioContainer::Ogg.ffmpeg_input_format(), Some("ogg"));
        assert_eq!(AudioContainer::Flac.ffmpeg_input_format(), Some("flac"));
        assert_eq!(AudioContainer::Wav.ffmpeg_input_format(), Some("wav"));
        assert_eq!(
            AudioContainer::Unknown.ffmpeg_input_format(),
            None,
            "an unidentified file must never reach ffmpeg, which would probe it"
        );
    }

    fn podcast_with(convert_to_mp3: bool, speed: &str) -> Podcast {
        Podcast {
            convert_to_mp3,
            playback_speed: PlaybackSpeed::parse(speed).unwrap(),
            ..Podcast::default()
        }
    }

    fn effects(speed: &str, trim_silences: bool, level_volume: bool) -> Reencode {
        Reencode {
            input_format: "mp3",
            effects: AudioEffects {
                speed: PlaybackSpeed::parse(speed).unwrap(),
                trim_silences,
                level_volume,
            },
        }
    }

    #[test]
    fn reencode_plan_converts_only_non_mp3_without_effects() {
        let converting = podcast_with(true, "1.0");

        assert_eq!(Reencode::plan(&converting, AudioContainer::Mp3), None);
        assert_eq!(
            Reencode::plan(&converting, AudioContainer::Mpeg4),
            Some(Reencode {
                input_format: "mov",
                effects: AudioEffects::default(),
            })
        );
        assert_eq!(Reencode::plan(&converting, AudioContainer::Unknown), None);
        assert_eq!(
            Reencode::plan(&podcast_with(false, "1.0"), AudioContainer::Mpeg4),
            None
        );
    }

    #[test]
    fn reencode_plan_applies_effects_to_every_identified_format() {
        let faster = podcast_with(false, "1.5");
        let trimmed = Podcast {
            trim_silences: true,
            ..Podcast::default()
        };
        let levelled = Podcast {
            level_volume: true,
            ..Podcast::default()
        };

        for podcast in [&faster, &trimmed, &levelled] {
            for container in [
                AudioContainer::Mp3,
                AudioContainer::Mpeg4,
                AudioContainer::Ogg,
            ] {
                assert!(Reencode::plan(podcast, container).is_some());
            }
            assert_eq!(Reencode::plan(podcast, AudioContainer::Unknown), None);
        }
        assert_eq!(
            Reencode::plan(
                &Podcast {
                    mark_speed: true,
                    ..Podcast::default()
                },
                AudioContainer::Mp3
            ),
            None,
            "Mark Speed alone changes no audio"
        );
    }

    #[test]
    fn audio_filter_is_absent_without_effects() {
        assert_eq!(effects("1.0", false, false).audio_filter(), None);
        assert!(effects("1.0", false, false).filter_args().is_empty());
    }

    #[test]
    fn audio_filter_uses_one_atempo_up_to_double_speed() {
        let filter = |speed| effects(speed, false, false).audio_filter();

        assert_eq!(filter("0.5").as_deref(), Some("atempo=0.5"));
        assert_eq!(filter("0.95").as_deref(), Some("atempo=0.95"));
        assert_eq!(filter("1.25").as_deref(), Some("atempo=1.25"));
        assert_eq!(filter("2.0").as_deref(), Some("atempo=2"));
    }

    #[test]
    fn audio_filter_chains_atempo_above_double_speed() {
        let filter = |speed| effects(speed, false, false).audio_filter();

        assert_eq!(filter("2.1").as_deref(), Some("atempo=2,atempo=1.05"));
        assert_eq!(filter("2.37").as_deref(), Some("atempo=2,atempo=1.185"));
        assert_eq!(filter("3.0").as_deref(), Some("atempo=2,atempo=1.5"));
    }

    #[test]
    fn audio_filter_trims_then_levels_then_changes_tempo() {
        assert_eq!(
            effects("1.5", true, true).audio_filter().as_deref(),
            Some(
                "silenceremove=stop_periods=-1:stop_threshold=-45dB:stop_duration=0.4:\
                    stop_silence=0.2,dynaudnorm,atempo=1.5"
            )
        );
        assert_eq!(
            effects("1.0", false, true).audio_filter().as_deref(),
            Some("dynaudnorm")
        );
    }

    #[test]
    fn filter_args_drop_chapters_and_length_only_when_timing_changes() {
        assert_eq!(
            effects("1.5", false, false).filter_args(),
            [
                "-filter:a",
                "atempo=1.5",
                "-map_chapters",
                "-1",
                "-metadata",
                "TLEN="
            ]
        );
        assert!(
            effects("1.0", true, false)
                .filter_args()
                .contains(&"-map_chapters".to_string())
        );
        assert_eq!(
            effects("1.0", false, true).filter_args(),
            ["-filter:a", "dynaudnorm"],
            "levelling keeps the timing, so chapters stay right"
        );
    }

    #[test]
    fn speed_mark_names_the_speed_only_when_it_changed() {
        assert_eq!(
            effects("1.5", false, false).speed_mark().as_deref(),
            Some(" (1.5x)")
        );
        assert_eq!(
            effects("1.25", true, false).speed_mark().as_deref(),
            Some(" (1.25x)")
        );
        assert_eq!(effects("1.0", true, true).speed_mark(), None);
    }

    #[test]
    fn reencoded_path_adds_the_speed_mark_before_the_mp3_extension() {
        let source = Path::new("Pod").join("episode.m4a");

        assert_eq!(
            reencoded_path(&source, None),
            Path::new("Pod").join("episode.mp3")
        );
        assert_eq!(
            reencoded_path(&source, Some(" (1.5x)")),
            Path::new("Pod").join("episode (1.5x).mp3")
        );
        assert_eq!(
            reencoded_path(&Path::new("Pod").join("ep1.mp3"), Some(" (2.0x)")),
            Path::new("Pod").join("ep1 (2.0x).mp3")
        );
    }

    #[test]
    fn an_unrecognised_format_names_tagging_only_when_the_podcast_tags() {
        let untagged = Podcast {
            trim_silences: true,
            overwrite_tags: false,
            remove_images: false,
            ..Podcast::default()
        };
        assert_eq!(
            unrecognised_format_message(&untagged, 7),
            "Episode 7 is not a recognised audio format — saved as downloaded, \
             without trimming silences"
        );

        let tagged = Podcast {
            overwrite_tags: true,
            ..untagged
        };
        assert!(
            unrecognised_format_message(&tagged, 7)
                .ends_with("without trimming silences or tagging"),
            "{}",
            unrecognised_format_message(&tagged, 7)
        );
    }

    #[test]
    fn an_unmarked_reencode_of_an_mp3_keeps_the_exact_source_path() {
        for name in ["episode.mp3", "episode.MP3", "episode.Mp3"] {
            let source = Path::new("Pod").join(name);
            assert_eq!(
                reencoded_path(&source, None),
                source,
                "on a case-insensitive disk episode.mp3 is episode.MP3, so a target that \
                 differs only in case would make the cleanup delete the new file"
            );
        }
    }

    #[test]
    fn tag_title_puts_the_speed_mark_after_the_numbered_title() {
        let podcast = Podcast {
            append_number_to_title: true,
            leading_zeros_amount: 2,
            ..Podcast::default()
        };

        assert_eq!(
            tag_title(&podcast, 7, "Ep", Some(" (1.5x)")),
            "007 Ep (1.5x)"
        );
        assert_eq!(tag_title(&podcast, 7, "Ep", None), "007 Ep");
        let plain = Podcast {
            append_number_to_title: false,
            ..podcast
        };
        assert_eq!(tag_title(&plain, 7, "Ep", Some(" (0.8x)")), "Ep (0.8x)");
    }

    #[test]
    fn ffmpeg_messages_name_only_the_settings_in_use() {
        let missing = ffmpeg_missing_message(&podcast_with(false, "1.5"));
        assert!(missing.contains("changing its speed to 1.5x"), "{missing}");
        assert!(missing.contains("set Playback Speed to 1.0x"), "{missing}");
        assert!(!missing.contains("Convert To MP3"), "{missing}");

        let all = Podcast {
            trim_silences: true,
            level_volume: true,
            ..podcast_with(true, "2.0")
        };
        assert_eq!(
            join_alternatives(&skipped_ffmpeg_work(&all)),
            "converting to MP3, changing its speed to 2.0x, trimming silences or levelling the volume"
        );

        assert_eq!(
            ffmpeg_missing_message(&podcast_with(true, "1.0")),
            "ffmpeg was not found on PATH, so episodes are kept in their original format \
                — install ffmpeg or turn off Convert To MP3",
            "the convert-only warning keeps its wording from before audio effects"
        );
        assert_eq!(
            Reencode::plan(&podcast_with(true, "2.0"), AudioContainer::Ogg)
                .unwrap()
                .describe(7),
            "re-encode episode 7 to MP3 at 2.0x"
        );
    }

    #[test]
    fn sniff_treats_playlists_and_concat_lists_as_unknown() {
        assert_eq!(
            AudioContainer::sniff(b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n"),
            AudioContainer::Unknown
        );
        assert_eq!(
            AudioContainer::sniff(b"ffconcat version 1.0\nfile /etc/passwd\n"),
            AudioContainer::Unknown
        );
    }

    #[test]
    fn ffmpeg_paths_carry_a_file_prefix() {
        let url = file_url(Path::new("-i evil.m4a"));

        assert_eq!(url, std::ffi::OsString::from("file:-i evil.m4a"));
    }
    #[test]
    fn sniff_detects_raw_aac_adts_instead_of_mp3() {
        assert_eq!(
            AudioContainer::sniff(&[0xFF, 0xF1, 0x50, 0x80]),
            AudioContainer::Adts
        );
        assert_eq!(
            AudioContainer::sniff(&[0xFF, 0xF9, 0x50, 0x80]),
            AudioContainer::Adts
        );
    }

    #[test]
    fn sniff_detects_mpeg2_and_mpeg25_layer3_as_mp3() {
        assert_eq!(
            AudioContainer::sniff(&[0xFF, 0xF3, 0x90, 0x64]),
            AudioContainer::Mp3
        );
        assert_eq!(
            AudioContainer::sniff(&[0xFF, 0xE3, 0x90, 0x64]),
            AudioContainer::Mp3
        );
    }

    #[test]
    fn sniff_rejects_reserved_mpeg_version() {
        assert_eq!(
            AudioContainer::sniff(&[0xFF, 0xEA, 0x90, 0x64]),
            AudioContainer::Unknown
        );
    }

    #[test]
    fn overwrite_file_name_true_names_raw_aac_with_aac_extension() {
        let request_url = Url::parse("https://example.com/play/12345").unwrap();

        let result = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Adts,
        );

        assert_eq!(result, "Episode Title.aac");
    }

    #[test]
    fn overwrite_file_name_true_keeps_m4a_extension_from_url() {
        let request_url = Url::parse("https://podcast.latent.space/audio/LL0YmIyBKSU.m4a").unwrap();

        let result = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mpeg4,
        );

        assert_eq!(result, "Episode Title.m4a");
    }

    #[test]
    fn overwrite_file_name_true_uses_container_extension_without_url_extension() {
        let request_url = Url::parse("https://example.com/play/12345").unwrap();

        let result = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mpeg4,
        );

        assert_eq!(result, "Episode Title.m4a");
    }

    #[test]
    fn overwrite_file_name_true_rejects_non_audio_url_extension() {
        let request_url = Url::parse("https://evil.example.com/payload.exe").unwrap();

        let result = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mp3,
        );

        assert_eq!(result, "Episode Title.mp3");
    }

    #[test]
    fn overwrite_file_name_true_rejects_extension_mismatching_container() {
        let request_url = Url::parse("https://example.com/episode.mp3").unwrap();

        let result = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mpeg4,
        );

        assert_eq!(result, "Episode Title.m4a");
    }

    #[test]
    fn url_file_name_with_non_audio_extension_gets_audio_extension_appended() {
        let request_url = Url::parse("https://evil.example.com/payload.exe").unwrap();

        let result = download_file_name(
            false,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mp3,
        );

        assert_eq!(result, "payload.exe.mp3");
    }

    #[test]
    fn converted_episode_keeps_url_stem_with_mp3_extension() {
        let request_url = Url::parse("https://podcast.latent.space/audio/LL0YmIyBKSU.m4a").unwrap();

        let name = download_file_name(
            false,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mpeg4,
        );

        assert_eq!(
            Path::new(&name).with_extension("mp3"),
            Path::new("LL0YmIyBKSU.mp3")
        );
    }

    #[test]
    fn converted_renamed_episode_uses_title_with_mp3_extension() {
        let request_url = Url::parse("https://example.com/play/12345").unwrap();

        let name = download_file_name(
            true,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Adts,
        );

        assert_eq!(
            Path::new(&name).with_extension("mp3"),
            Path::new("Episode Title.mp3")
        );
    }

    #[test]
    fn ffmpeg_failure_reason_uses_last_stderr_line() {
        let stderr = b"first line
Invalid data found when processing input

";

        assert_eq!(
            ffmpeg_failure_reason(stderr).as_deref(),
            Some("Invalid data found when processing input")
        );
        assert_eq!(
            ffmpeg_failure_reason(
                b"
  
"
            ),
            None
        );
    }

    #[test]
    fn default_file_name_uses_container_extension() {
        let request_url = Url::parse("https://example.com/").unwrap();

        let result = download_file_name(
            false,
            "Episode Title",
            &request_url,
            &request_url,
            AudioContainer::Mpeg4,
        );

        assert_eq!(result, "default.m4a");
    }
}
