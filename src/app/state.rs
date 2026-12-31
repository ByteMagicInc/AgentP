//! Core application state, screen enum, and episode/download logic.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset};
use crossterm::event::KeyCode;
use ratatui::widgets::ListState;

use super::episode_filter::EpisodePrompt;
use crate::podcast::{
    Config, DownloadEvent, DownloadTarget, EpisodeInfo, FetchedFeed, Podcast, SearchEntry,
};

use super::add_podcast_wizard::{AddPodcastState, WIZARD_STEPS, WizardMode, WizardStepKind};
use super::commands::{COMMANDS, CommandPaletteState, palette_command_visible};

/// Available screens in the application.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Screen {
    PodcastList,
    EpisodeSelect,
    Downloading,
    Config,
    EditPodcast,
    EditPodcastSelect,
    AddPodcast,
    About,
}

/// Episode list sort direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SortOrder {
    Desc,
    Asc,
}

impl SortOrder {
    /// Return the opposite sort order.
    pub fn toggle(&self) -> Self {
        match self {
            SortOrder::Desc => SortOrder::Asc,
            SortOrder::Asc => SortOrder::Desc,
        }
    }

    /// Human-readable label for the current sort order.
    pub fn label(&self) -> &'static str {
        match self {
            SortOrder::Desc => "Newest first",
            SortOrder::Asc => "Oldest first",
        }
    }
}

/// A completed episode row on the download progress screen, with the
/// post-download steps that have finished for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedEpisode {
    pub name: String,
    /// Pre-formatted `AudioEffects::reencode_label()`, computed once when
    /// `DownloadEvent::Converted` arrives.
    pub reencoded: Option<String>,
    pub tagged: bool,
}

/// How long a cached episode list stays fresh in the TUI before being
/// re-fetched on podcast open.
pub const FEED_CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// Tracks progress of an in-flight download batch, including concurrent
/// episode downloads and parallel `ffmpeg` re-encodes.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub current_episode: String,
    pub current_index: usize,
    pub total: usize,
    pub completed: Vec<CompletedEpisode>,
    /// Batch index (1-based) corresponding to each entry in `completed`, so
    /// concurrent events match their exact row even when two episodes share a title.
    completed_indices: Vec<usize>,
    /// Positions in `completed` of every episode `ffmpeg` is re-encoding right
    /// now, in start order; the last entry is the one the header shows.
    pub active_reencodes: Vec<usize>,
    /// Batch indices of HTTP audio transfers currently in flight.
    in_flight_downloads: HashSet<usize>,
    /// Whether the host has rate limited this batch, which then downloads one
    /// episode at a time until it finishes.
    pub rate_limited: bool,
    /// Whether new requests are holding until the host's announced quota resets.
    pub waiting_for_quota: bool,
    pub finished: bool,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

impl DownloadProgress {
    /// Create an empty download progress tracker.
    pub fn new() -> Self {
        Self {
            current_episode: String::new(),
            current_index: 0,
            total: 0,
            completed: Vec::new(),
            completed_indices: Vec::new(),
            active_reencodes: Vec::new(),
            in_flight_downloads: HashSet::new(),
            rate_limited: false,
            waiting_for_quota: false,
            finished: false,
            warnings: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// The `completed` row for batch position `index`, falling back to the
    /// most recent row named `episode_name` when `index` is zero.
    pub fn completed_row(&self, index: usize, episode_name: &str) -> Option<usize> {
        if index != 0
            && let Some(row) = self.completed_indices.iter().rposition(|&i| i == index)
        {
            return Some(row);
        }
        self.completed
            .iter()
            .rposition(|ep| ep.name == episode_name)
    }

    /// Whether `completed[row]` is currently being re-encoded by `ffmpeg`.
    pub fn is_reencoding(&self, row: usize) -> bool {
        self.active_reencodes.contains(&row)
    }

    /// Batch position in `completed` of the most recently started active
    /// `ffmpeg` re-encode, if any.
    pub fn reencoding(&self) -> Option<usize> {
        self.active_reencodes.last().copied()
    }

    /// Name of the most recently started episode `ffmpeg` is re-encoding, if any.
    pub fn reencoding_name(&self) -> Option<&str> {
        self.reencoding()
            .and_then(|row| self.completed.get(row))
            .map(|ep| ep.name.as_str())
    }

    /// Number of HTTP audio transfers currently in flight.
    pub fn active_downloads(&self) -> usize {
        self.in_flight_downloads.len()
    }

    /// Forget that `row`'s re-encode is active, exposing any earlier one that
    /// is still running as the newest.
    fn finish_reencode(&mut self, row: usize) {
        self.active_reencodes.retain(|&r| r != row);
    }

    /// True until the batch reports `Finished`.
    ///
    /// Per-episode errors do not end a batch: `download_selected_episodes`
    /// records the failure and carries on with the remaining selections, so
    /// only `Finished` marks the run complete.
    pub fn is_active(&self) -> bool {
        !self.finished
    }
}

/// Editing mode for config and podcast editor screens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConfigEditMode {
    Navigate,
    EditingText,
}

/// Which confirmation dialog is open on the config screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConfigDialog {
    Closed,
    ConfirmDirChange,
    ConfirmDirDefault,
    ConfirmCreateDir,
}

/// Number of rows Page Up and Page Down travel in a list.
pub const LIST_PAGE_STEP: usize = 10;

/// Apply a jump or page key to a list selection.
///
/// Handles `Home`/`g`, `End`/`G`, `PageUp` and `PageDown`, clamping the result
/// to `floor..len`. Returns true when the key was consumed.
pub fn apply_list_jump(state: &mut ListState, len: usize, floor: usize, code: KeyCode) -> bool {
    if len == 0 || floor >= len {
        return false;
    }
    let last = len - 1;
    let current = state.selected().unwrap_or(floor).clamp(floor, last);
    let target = match code {
        KeyCode::Home | KeyCode::Char('g') => floor,
        KeyCode::End | KeyCode::Char('G') => last,
        KeyCode::PageUp => current.saturating_sub(LIST_PAGE_STEP).max(floor),
        KeyCode::PageDown => current.saturating_add(LIST_PAGE_STEP).min(last),
        _ => return false,
    };
    state.select(Some(target));
    true
}

/// Number of items in the config menu.
pub const CONFIG_MENU_ITEM_COUNT: usize = 12;
/// Total number of editable fields in the podcast editor.
///
/// The editor and the add-podcast wizard address fields by position, so adding
/// or reordering a `Podcast` field means updating every site that matches on a
/// field number, as well as `WIZARD_STEPS` and these constants:
///
/// - `Podcast::field_text`, `Podcast::field_bool`, `Podcast::toggle_field`,
///   `Podcast::field_stepper`, `Podcast::step_field` and `Podcast::field_applies`
///   in `podcast/data.rs`
/// - `podcast_editor_enter_edit_mode`, `podcast_editor_commit_edit` and
///   `podcast_editor_restore_default`
/// - `podcast_editor_reset_all_defaults`, which resets the template by name
/// - `add_podcast_step_is_visible` and `add_podcast_commit_text`
/// - the field constants below, read by `ffmpeg_warning_text` in `ui/widgets.rs` and by
///   the typed speed in `podcast_editor.rs`
/// - the `wizard_has_twenty_steps` test
///
/// Their catch-all arms make a missed site fail silently, and
/// `wizard_steps_match_field_index_constants` checks only `WIZARD_STEPS`
/// against these constants, not the match arms.
pub const PODCAST_FIELD_COUNT: usize = 20;
/// Index of the first field after the identity text fields, where the template
/// editor starts.
pub const PODCAST_FIELD_BOOL_START: usize = 4;
/// Index of the Convert To MP3 bool field in the podcast editor and wizard.
pub const PODCAST_FIELD_CONVERT_TO_MP3: usize = 10;
/// Index of the Leading Zeros Amount stepper.
pub const PODCAST_FIELD_LEADING_ZEROS: usize = 13;
/// Index of the Playback Speed stepper, which can also be typed in the editor.
pub const PODCAST_FIELD_PLAYBACK_SPEED: usize = 14;
/// Index of the Trim Silences bool field.
pub const PODCAST_FIELD_TRIM_SILENCES: usize = 15;
/// Index of the Level Volume bool field.
pub const PODCAST_FIELD_LEVEL_VOLUME: usize = 16;
/// Index of the Mark Speed bool field, shown only while the speed is not 1.0x.
pub const PODCAST_FIELD_MARK_SPEED: usize = 17;
/// Index of the Simultaneous Downloads stepper.
pub const PODCAST_FIELD_SIMULTANEOUS_DOWNLOADS: usize = 18;

/// Whether the field at `field` is a yes/no field, toggled with `Space`.
pub fn is_bool_field(field: usize) -> bool {
    WIZARD_STEPS
        .get(field)
        .is_some_and(|step| step.kind == WizardStepKind::Bool)
}

/// Whether the field at `field` is a stepper, changed with `+` and `-`.
pub fn is_stepper_field(field: usize) -> bool {
    WIZARD_STEPS
        .get(field)
        .is_some_and(|step| step.kind == WizardStepKind::Stepper)
}

/// UI state for the config menu screen.
pub struct ConfigEditorState {
    pub menu_state: ListState,
    pub edit_mode: ConfigEditMode,
    pub text_buffer: String,
    pub pending_dir_change: Option<String>,
    pub dialog: ConfigDialog,
}

/// Whether the podcast editor is editing an existing podcast or the default template.
#[derive(Debug)]
pub enum PodcastEditorTarget {
    Existing(usize),
    Template,
}

/// UI state for the single-podcast editor screen.
pub struct PodcastEditorState {
    pub target: PodcastEditorTarget,
    pub back_to: Screen,
    pub working_copy: Podcast,
    pub list_state: ListState,
    pub edit_mode: ConfigEditMode,
    pub text_buffer: String,
    /// Why the typed value was refused, shown under the field until the edit
    /// is committed or cancelled.
    pub edit_error: Option<String>,
    pub dirty: bool,
    pub show_confirm_discard: bool,
    pub quit_pending: bool,
}

/// Application state for the TUI podcast manager.
pub struct App {
    pub screen: Screen,
    pub config: Config,
    /// The cursor's row in the podcast list. Rows follow `podcast_order`, so read
    /// the podcast itself through [`App::selected_podcast_index`].
    pub podcast_list_state: ListState,
    /// Indices into `config.podcasts` in the order the list shows them.
    pub podcast_order: Vec<usize>,
    /// Publish date of each feed's latest episode, keyed by `feed_url`. Unlike
    /// `latest_episodes` it outlives a refresh, so the sorted list keeps its order.
    pub latest_dates: HashMap<String, DateTime<FixedOffset>>,
    /// Whether a sort keeps the cursor on its podcast. The first key press or the
    /// launch sort turns it on; until then the cursor stays on the first row.
    pub sort_follows_cursor: bool,
    pub latest_episodes: Vec<Option<(String, Option<String>)>>,
    pub download_progress: DownloadProgress,
    pub should_quit: bool,

    pub episodes: Vec<EpisodeInfo>,
    /// Download targets parsed from the same RSS feed as `episodes`, so
    /// starting a download reuses them without a second HTTP fetch.
    pub episode_targets: Vec<DownloadTarget>,
    /// Cached feeds keyed by `feed_url` with fetch timestamp for instant
    /// re-entry; entries expire after [`FEED_CACHE_TTL`] and clear on refresh.
    pub feed_cache: HashMap<String, (Instant, FetchedFeed)>,
    /// Highest `feed_index` in `episodes`, cached to avoid scanning every frame.
    pub max_feed_index: usize,
    pub episode_selected: Vec<bool>,
    pub episode_list_state: ListState,
    /// Indices into `episodes` that the search leaves showing, in list order.
    pub episode_visible: Vec<usize>,
    /// Each episode's searchable text, kept in the same order as `episodes`.
    pub episode_search_index: Vec<SearchEntry>,
    pub episode_query: String,
    /// The query as it stood when the search prompt opened, restored by `Esc`.
    pub episode_query_before: String,
    /// A hint about an unfinished range term in the query, shown in the search bar.
    pub episode_search_notice: Option<String>,
    /// The search's words and phrases, lowercased, marked where they appear in titles.
    pub episode_highlights: Vec<String>,
    pub episode_prompt: Option<EpisodePrompt>,
    pub episode_jump_buffer: String,
    pub episode_jump_error: Option<String>,
    pub loading_episodes: bool,
    pub episode_load_error: Option<String>,
    pub sort_order: SortOrder,
    pub config_notice: Option<String>,

    pub config_editor: ConfigEditorState,
    pub palette: CommandPaletteState,
    pub podcast_delete_pending: Option<usize>,
    pub podcast_editor: PodcastEditorState,
    pub edit_podcast_select_state: ListState,
    pub add_podcast: AddPodcastState,
    pub pending_open_folder: Option<String>,
    pub hint_bar_expanded: bool,
    pub banner_started: Instant,
    pub about_back_to: Screen,
    pub about_notice: Option<String>,
    /// Kept alive after a copy: on Linux the copied text lives only as long as this handle.
    pub clipboard: Option<arboard::Clipboard>,
}

impl App {
    /// Initialize the app with the given config and an optional startup notice.
    pub fn new(config: Config, config_notice: Option<String>) -> Self {
        let podcast_count = config.podcasts.len();
        let mut list_state = ListState::default();
        list_state.select(Some(0));

        let mut menu_state = ListState::default();
        menu_state.select(Some(0));

        let palette_matches: Vec<usize> = (0..COMMANDS.len())
            .filter(|&i| palette_command_visible(Screen::PodcastList, &COMMANDS[i]))
            .collect();
        let mut palette_list_state = ListState::default();
        if !palette_matches.is_empty() {
            palette_list_state.select(Some(0));
        }

        let mut ped_list_state = ListState::default();
        ped_list_state.select(Some(0));

        Self {
            screen: Screen::PodcastList,
            config,
            podcast_list_state: list_state,
            podcast_order: (0..podcast_count).collect(),
            latest_dates: HashMap::new(),
            sort_follows_cursor: false,
            latest_episodes: vec![None; podcast_count],
            download_progress: DownloadProgress::new(),
            should_quit: false,
            episodes: Vec::new(),
            episode_targets: Vec::new(),
            feed_cache: HashMap::new(),
            max_feed_index: 0,
            episode_selected: Vec::new(),
            episode_list_state: ListState::default(),
            episode_visible: Vec::new(),
            episode_search_index: Vec::new(),
            episode_query: String::new(),
            episode_query_before: String::new(),
            episode_search_notice: None,
            episode_highlights: Vec::new(),
            episode_prompt: None,
            episode_jump_buffer: String::new(),
            episode_jump_error: None,
            loading_episodes: false,
            episode_load_error: None,
            sort_order: SortOrder::Desc,
            config_notice,
            config_editor: ConfigEditorState {
                menu_state,
                edit_mode: ConfigEditMode::Navigate,
                text_buffer: String::new(),
                pending_dir_change: None,
                dialog: ConfigDialog::Closed,
            },
            palette: CommandPaletteState {
                open: false,
                query: String::new(),
                list_state: palette_list_state,
                matches: palette_matches,
            },
            podcast_delete_pending: None,
            podcast_editor: PodcastEditorState {
                target: PodcastEditorTarget::Existing(0),
                back_to: Screen::PodcastList,
                working_copy: Podcast::default(),
                list_state: ped_list_state,
                edit_mode: ConfigEditMode::Navigate,
                text_buffer: String::new(),
                edit_error: None,
                dirty: false,
                show_confirm_discard: false,
                quit_pending: false,
            },
            edit_podcast_select_state: ListState::default(),
            add_podcast: AddPodcastState {
                step: 0,
                podcast: Podcast::default(),
                text_buffer: String::new(),
                loading_feed_info: false,
                mode_select: false,
                mode_choice: WizardMode::default(),
                feed_error: None,
            },
            pending_open_folder: None,
            hint_bar_expanded: false,
            banner_started: Instant::now(),
            about_back_to: Screen::PodcastList,
            about_notice: None,
            clipboard: None,
        }
    }

    pub fn toggle_hint_bar(&mut self) {
        self.hint_bar_expanded = !self.hint_bar_expanded;
    }

    /// True while a download batch is still running.
    pub fn download_in_progress(&self) -> bool {
        self.screen == Screen::Downloading && self.download_progress.is_active()
    }

    /// Quit, unless a download is running or the editor has unsaved changes.
    ///
    /// The one path both `q` and the palette's quit entry take, so the guards
    /// cannot drift apart. Unsaved editor changes open the save/discard
    /// confirmation instead of quitting.
    pub fn request_quit(&mut self) {
        if self.download_in_progress() {
            return;
        }
        self.request_force_quit();
    }

    /// Quit even mid-download, still asking about unsaved editor changes.
    pub fn request_force_quit(&mut self) {
        self.palette_close();
        if self.screen == Screen::About
            && self.about_back_to == Screen::EditPodcast
            && self.podcast_editor.dirty
        {
            self.about_back();
        }
        if self.screen == Screen::EditPodcast && self.podcast_editor.dirty {
            self.podcast_editor.quit_pending = true;
            self.podcast_editor.show_confirm_discard = true;
        } else {
            self.should_quit = true;
        }
    }

    /// Index into `config.podcasts` of the highlighted podcast, whatever the sort.
    pub fn selected_podcast_index(&self) -> usize {
        let row = self.podcast_list_state.selected().unwrap_or(0);
        self.podcast_order.get(row).copied().unwrap_or(row)
    }

    /// Name of the currently highlighted podcast.
    pub fn selected_podcast_name(&self) -> &str {
        &self.config.podcasts[self.selected_podcast_index()].name
    }

    /// Navigate one podcast up in the list.
    pub fn move_up(&mut self) {
        let i = self.podcast_list_state.selected().unwrap_or(0);
        if i > 0 {
            self.podcast_list_state.select(Some(i - 1));
        }
    }

    /// Navigate one podcast down in the list.
    pub fn move_down(&mut self) {
        let i = self.podcast_list_state.selected().unwrap_or(0);
        if i < self.config.podcasts.len().saturating_sub(1) {
            self.podcast_list_state.select(Some(i + 1));
        }
    }

    /// Switch to the episode selection screen for the current podcast.
    pub fn enter_episode_select(&mut self) {
        self.podcast_delete_pending = None;
        self.screen = Screen::EpisodeSelect;
        self.episodes.clear();
        self.episode_targets.clear();
        self.episode_selected.clear();
        self.episode_list_state = ListState::default();
        self.reset_episode_view();
        self.loading_episodes = true;
        self.episode_load_error = None;
    }

    /// Store a fetched episode list and reset selection state.
    pub fn set_episodes(&mut self, episodes: Vec<EpisodeInfo>) {
        let count = episodes.len();
        self.episodes = episodes;
        self.episode_targets.clear();
        self.episode_selected = vec![false; count];
        self.reset_episode_view();
        if count > 0 {
            self.episode_list_state.select(Some(0));
        }
        self.loading_episodes = false;
    }

    /// Store a fetched feed (episodes and download targets) and reset selection state.
    pub fn set_fetched_feed(&mut self, fetched: FetchedFeed) {
        self.set_episodes(fetched.episodes);
        self.episode_targets = fetched.targets;
    }

    /// Reverse the episode list sort order, keeping the cursor on its episode.
    pub fn toggle_sort_order(&mut self) {
        self.sort_order = self.sort_order.toggle();
        let current = self.current_episode_index();
        let last = self.episodes.len().saturating_sub(1);
        self.episodes.reverse();
        self.episode_selected.reverse();
        self.episode_search_index.reverse();
        self.episode_list_state.select(None);
        self.refresh_episode_visible();
        let position = current.and_then(|index| {
            self.episode_visible
                .iter()
                .position(|&shown| shown == last - index)
        });
        if position.is_some() {
            self.episode_list_state.select(position);
        }
    }

    /// Record an error that occurred while loading episodes.
    pub fn set_episode_load_error(&mut self, err: String) {
        self.episode_load_error = Some(err);
        self.loading_episodes = false;
    }

    /// Move the episode cursor up by one.
    pub fn episode_move_up(&mut self) {
        if let Some(i) = self.episode_list_state.selected()
            && i > 0
        {
            self.episode_list_state.select(Some(i - 1));
        }
    }

    /// Move the episode cursor down by one.
    pub fn episode_move_down(&mut self) {
        if let Some(i) = self.episode_list_state.selected()
            && i < self.episode_visible.len().saturating_sub(1)
        {
            self.episode_list_state.select(Some(i + 1));
        }
    }

    /// Toggle the download checkbox on the current episode.
    pub fn toggle_current_episode(&mut self) {
        if let Some(i) = self.current_episode_index()
            && i < self.episode_selected.len()
        {
            self.episode_selected[i] = !self.episode_selected[i];
        }
    }

    /// Toggle the checkboxes of every episode the search leaves showing.
    pub fn select_all_episodes(&mut self) {
        let all_selected = self
            .episode_visible
            .iter()
            .all(|&index| self.episode_selected[index]);
        for &index in &self.episode_visible {
            self.episode_selected[index] = !all_selected;
        }
    }

    /// Number of currently selected episodes.
    pub fn selected_count(&self) -> usize {
        self.episode_selected.iter().filter(|&&s| s).count()
    }

    /// Feed indices of all selected episodes for download.
    pub fn selected_feed_indices(&self) -> Vec<usize> {
        self.episodes
            .iter()
            .zip(self.episode_selected.iter())
            .filter(|&(_, &sel)| sel)
            .map(|(ep, _)| ep.feed_index)
            .collect()
    }

    /// Navigate back from the current screen.
    pub fn go_back(&mut self) {
        match self.screen {
            Screen::EpisodeSelect if self.episode_filter_active() => self.clear_episode_filter(),
            Screen::EpisodeSelect => self.screen = Screen::PodcastList,
            Screen::Downloading if !self.download_progress.is_active() => {
                self.screen = Screen::PodcastList;
                self.download_progress = DownloadProgress::new();
            }
            _ => {}
        }
    }

    /// Switch to the downloading screen and reset progress.
    pub fn start_download(&mut self) {
        self.screen = Screen::Downloading;
        self.download_progress = DownloadProgress::new();
    }

    /// Process a download progress event from the background task.
    pub fn handle_download_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Started {
                episode_name,
                index,
                total,
            } => {
                if index >= self.download_progress.current_index {
                    self.download_progress.current_index = index;
                    self.download_progress.current_episode = episode_name;
                }
                self.download_progress.total = total;
                self.download_progress.in_flight_downloads.insert(index);
            }
            DownloadEvent::Completed {
                episode_name,
                index,
            } => {
                self.download_progress.in_flight_downloads.remove(&index);
                self.download_progress.completed.push(CompletedEpisode {
                    name: episode_name,
                    reencoded: None,
                    tagged: false,
                });
                self.download_progress.completed_indices.push(index);
            }
            DownloadEvent::Reencoding {
                episode_name,
                index,
            } => {
                if let Some(row) = self.download_progress.completed_row(index, &episode_name)
                    && !self.download_progress.active_reencodes.contains(&row)
                {
                    self.download_progress.active_reencodes.push(row);
                }
            }
            DownloadEvent::Converted {
                episode_name,
                index,
                effects,
            } => {
                if let Some(row) = self.download_progress.completed_row(index, &episode_name) {
                    self.download_progress.completed[row].reencoded =
                        Some(effects.reencode_label());
                    self.download_progress.finish_reencode(row);
                }
            }
            DownloadEvent::ReencodeEnded {
                episode_name,
                index,
            } => {
                if let Some(row) = self.download_progress.completed_row(index, &episode_name) {
                    self.download_progress.finish_reencode(row);
                }
            }
            DownloadEvent::Tagged {
                episode_name,
                index,
            } => {
                if let Some(row) = self.download_progress.completed_row(index, &episode_name) {
                    self.download_progress.completed[row].tagged = true;
                }
            }
            DownloadEvent::RateLimited { .. } => {
                self.download_progress.rate_limited = true;
            }
            DownloadEvent::QuotaReached { .. } => {
                self.download_progress.waiting_for_quota = true;
            }
            DownloadEvent::QuotaReset => {
                self.download_progress.waiting_for_quota = false;
            }
            DownloadEvent::Warning { message } => {
                self.download_progress.warnings.push(message);
            }
            DownloadEvent::Error {
                message,
                active_index,
            } => {
                if let Some(index) = active_index {
                    self.download_progress.in_flight_downloads.remove(&index);
                }
                self.download_progress.errors.push(message);
            }
            DownloadEvent::Finished => {
                self.download_progress.in_flight_downloads.clear();
                self.download_progress.active_reencodes.clear();
                self.download_progress.finished = true;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_app_one_podcast() -> App {
    use crate::podcast::{Config, Podcast};
    let config = Config {
        download_dir_location: "/tmp/test".to_string(),
        podcasts: vec![Podcast {
            name: "Pod1".into(),
            feed_url: "http://example.com/1".into(),
            ..Podcast::default()
        }],
        default_podcast: Podcast::default(),
        default_mode: crate::podcast::DefaultMode::default(),
        banner_style: crate::podcast::BannerStyle::default(),
        podcast_sort: crate::podcast::PodcastSort::default(),
    };
    App::new(config, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::podcast::{AudioEffects, Config, Podcast};

    fn test_app() -> App {
        let config = Config {
            download_dir_location: "/tmp/test".to_string(),
            podcasts: vec![
                Podcast {
                    name: "Pod1".into(),
                    feed_url: "http://example.com/1".into(),
                    ..Podcast::default()
                },
                Podcast {
                    name: "Pod2".into(),
                    feed_url: "http://example.com/2".into(),
                    ..Podcast::default()
                },
            ],
            default_podcast: Podcast::default(),
            default_mode: crate::podcast::DefaultMode::default(),
            banner_style: crate::podcast::BannerStyle::default(),
            podcast_sort: crate::podcast::PodcastSort::default(),
        };
        App::new(config, None)
    }

    #[test]
    fn sort_order_toggle_desc_to_asc() {
        assert_eq!(SortOrder::Desc.toggle(), SortOrder::Asc);
    }

    #[test]
    fn sort_order_toggle_asc_to_desc() {
        assert_eq!(SortOrder::Asc.toggle(), SortOrder::Desc);
    }

    #[test]
    fn sort_order_desc_label() {
        assert_eq!(SortOrder::Desc.label(), "Newest first");
    }

    #[test]
    fn sort_order_asc_label() {
        assert_eq!(SortOrder::Asc.label(), "Oldest first");
    }

    #[test]
    fn download_progress_new_defaults() {
        let dp = DownloadProgress::new();
        assert!(!dp.finished);
        assert_eq!(dp.total, 0);
        assert_eq!(dp.current_index, 0);
        assert!(dp.current_episode.is_empty());
        assert!(dp.completed.is_empty());
        assert!(dp.errors.is_empty());
    }

    #[test]
    fn list_jump_home_and_end_reach_the_bounds() {
        let mut st = ListState::default();
        st.select(Some(3));
        assert!(apply_list_jump(&mut st, 8, 0, KeyCode::End));
        assert_eq!(st.selected(), Some(7));
        assert!(apply_list_jump(&mut st, 8, 0, KeyCode::Char('g')));
        assert_eq!(st.selected(), Some(0));
    }

    #[test]
    fn list_jump_pages_clamp_at_both_ends() {
        let mut st = ListState::default();
        st.select(Some(2));
        assert!(apply_list_jump(&mut st, 30, 0, KeyCode::PageUp));
        assert_eq!(st.selected(), Some(0));
        assert!(apply_list_jump(&mut st, 30, 0, KeyCode::PageDown));
        assert_eq!(st.selected(), Some(LIST_PAGE_STEP));
        st.select(Some(25));
        assert!(apply_list_jump(&mut st, 30, 0, KeyCode::PageDown));
        assert_eq!(st.selected(), Some(29));
    }

    #[test]
    fn list_jump_respects_the_floor() {
        let mut st = ListState::default();
        st.select(Some(9));
        assert!(apply_list_jump(&mut st, 14, 4, KeyCode::Home));
        assert_eq!(st.selected(), Some(4));
        assert!(apply_list_jump(&mut st, 14, 4, KeyCode::PageUp));
        assert_eq!(st.selected(), Some(4));
    }

    #[test]
    fn list_jump_handles_no_selection_and_empty_lists() {
        let mut st = ListState::default();
        assert!(apply_list_jump(&mut st, 5, 0, KeyCode::End));
        assert_eq!(st.selected(), Some(4));

        let mut empty = ListState::default();
        assert!(!apply_list_jump(&mut empty, 0, 0, KeyCode::End));
        assert_eq!(empty.selected(), None);

        let mut other = ListState::default();
        other.select(Some(1));
        assert!(!apply_list_jump(&mut other, 5, 0, KeyCode::Char('j')));
        assert_eq!(other.selected(), Some(1));
    }

    #[test]
    fn move_up_at_zero_stays() {
        let mut app = test_app();
        app.podcast_list_state.select(Some(0));
        app.move_up();
        assert_eq!(app.selected_podcast_index(), 0);
    }

    #[test]
    fn move_down_advances_index() {
        let mut app = test_app();
        app.podcast_list_state.select(Some(0));
        app.move_down();
        assert_eq!(app.selected_podcast_index(), 1);
    }

    #[test]
    fn toggle_sort_order_reverses_episodes() {
        let mut app = test_app();
        app.set_episodes(vec![
            EpisodeInfo {
                title: "Ep1".into(),
                feed_index: 1,
                pub_date: None,
                description: String::new(),
            },
            EpisodeInfo {
                title: "Ep2".into(),
                feed_index: 2,
                pub_date: None,
                description: String::new(),
            },
        ]);
        assert_eq!(app.sort_order, SortOrder::Desc);
        app.toggle_sort_order();
        assert_eq!(app.sort_order, SortOrder::Asc);
        assert_eq!(app.episodes[0].title, "Ep2");
        assert_eq!(app.episodes[1].title, "Ep1");
    }

    #[test]
    fn select_all_then_deselect_all() {
        let mut app = test_app();
        app.set_episodes(vec![
            EpisodeInfo {
                title: "Ep1".into(),
                feed_index: 1,
                pub_date: None,
                description: String::new(),
            },
            EpisodeInfo {
                title: "Ep2".into(),
                feed_index: 2,
                pub_date: None,
                description: String::new(),
            },
        ]);
        app.select_all_episodes();
        assert!(app.episode_selected.iter().all(|&s| s));
        app.select_all_episodes();
        assert!(app.episode_selected.iter().all(|&s| !s));
    }

    #[test]
    fn selected_feed_indices_returns_correct() {
        let mut app = test_app();
        app.set_episodes(vec![
            EpisodeInfo {
                title: "Ep1".into(),
                feed_index: 10,
                pub_date: None,
                description: String::new(),
            },
            EpisodeInfo {
                title: "Ep2".into(),
                feed_index: 20,
                pub_date: None,
                description: String::new(),
            },
            EpisodeInfo {
                title: "Ep3".into(),
                feed_index: 30,
                pub_date: None,
                description: String::new(),
            },
        ]);
        app.episode_selected[0] = true;
        app.episode_selected[2] = true;
        assert_eq!(app.selected_feed_indices(), vec![10, 30]);
    }

    #[test]
    fn go_back_from_episode_select_to_podcast_list() {
        let mut app = test_app();
        app.screen = Screen::EpisodeSelect;
        app.go_back();
        assert_eq!(app.screen, Screen::PodcastList);
    }

    #[test]
    fn handle_download_event_started() {
        let mut app = test_app();
        app.handle_download_event(DownloadEvent::Started {
            episode_name: "Test Ep".into(),
            index: 1,
            total: 5,
        });
        assert_eq!(app.download_progress.current_episode, "Test Ep");
        assert_eq!(app.download_progress.current_index, 1);
        assert_eq!(app.download_progress.total, 5);
    }

    #[test]
    fn handle_download_event_completed() {
        let mut app = test_app();
        app.handle_download_event(DownloadEvent::Completed {
            episode_name: "Done Ep".into(),
            index: 1,
        });
        assert_eq!(
            app.download_progress.completed,
            vec![CompletedEpisode {
                name: "Done Ep".into(),
                reencoded: None,
                tagged: false,
            }]
        );
    }

    #[test]
    fn an_episode_error_does_not_end_the_batch() {
        let mut app = test_app();
        app.start_download();
        app.handle_download_event(DownloadEvent::Started {
            episode_name: "Ep 1".into(),
            index: 1,
            total: 3,
        });
        app.handle_download_event(DownloadEvent::Error {
            message: "Episode index 9 is out of range — skipping".into(),
            active_index: None,
        });
        assert_eq!(
            app.download_progress.active_downloads(),
            1,
            "an error for an unstarted episode must not decrement active_downloads"
        );
        assert!(
            app.download_progress.is_active(),
            "a skipped episode must not end a batch that is still downloading"
        );
        app.handle_download_event(DownloadEvent::Finished);
        assert!(!app.download_progress.is_active());
    }

    #[test]
    fn a_reencoding_row_is_marked_until_reencode_ends() {
        let mut app = test_app_one_podcast();
        app.start_download();
        app.handle_download_event(DownloadEvent::Completed {
            episode_name: "Long Ep".into(),
            index: 1,
        });
        app.handle_download_event(DownloadEvent::Reencoding {
            episode_name: "Long Ep".into(),
            index: 1,
        });
        assert_eq!(app.download_progress.reencoding(), Some(0));
        assert_eq!(app.download_progress.reencoding_name(), Some("Long Ep"));
        app.handle_download_event(DownloadEvent::Warning {
            message: "unrelated warning from another episode".into(),
        });
        assert_eq!(
            app.download_progress.reencoding(),
            Some(0),
            "an unrelated warning must not clear an active re-encode"
        );
        app.handle_download_event(DownloadEvent::ReencodeEnded {
            episode_name: "Long Ep".into(),
            index: 1,
        });
        assert_eq!(
            app.download_progress.reencoding(),
            None,
            "a failed re-encode must not leave the row marked as running"
        );
        assert_eq!(app.download_progress.reencoding_name(), None);
        app.handle_download_event(DownloadEvent::Reencoding {
            episode_name: "Long Ep".into(),
            index: 1,
        });
        app.handle_download_event(DownloadEvent::Converted {
            episode_name: "Long Ep".into(),
            index: 1,
            effects: AudioEffects::default(),
        });
        assert_eq!(app.download_progress.reencoding(), None);
        assert_eq!(
            app.download_progress.completed[0].reencoded,
            Some(AudioEffects::default().reencode_label())
        );
    }

    #[test]
    fn handle_download_event_finished() {
        let mut app = test_app();
        assert!(!app.download_progress.finished);
        app.handle_download_event(DownloadEvent::Finished);
        assert!(app.download_progress.finished);
    }

    #[test]
    fn conversion_and_tagging_mark_only_their_own_row_when_titles_repeat_concurrently() {
        let mut app = test_app_one_podcast();
        for event in [
            DownloadEvent::Completed {
                episode_name: "Bonus".into(),
                index: 1,
            },
            DownloadEvent::Completed {
                episode_name: "Bonus".into(),
                index: 2,
            },
            DownloadEvent::Tagged {
                episode_name: "Bonus".into(),
                index: 1,
            },
            DownloadEvent::Converted {
                episode_name: "Bonus".into(),
                index: 2,
                effects: AudioEffects::default(),
            },
        ] {
            app.handle_download_event(event);
        }

        assert_eq!(
            app.download_progress.completed,
            vec![
                CompletedEpisode {
                    name: "Bonus".into(),
                    reencoded: None,
                    tagged: true,
                },
                CompletedEpisode {
                    name: "Bonus".into(),
                    reencoded: Some(AudioEffects::default().reencode_label()),
                    tagged: false,
                },
            ]
        );
    }

    #[test]
    fn warnings_are_kept_apart_from_errors() {
        let mut app = test_app_one_podcast();
        app.handle_download_event(DownloadEvent::Warning {
            message: "ffmpeg was not found".into(),
        });

        assert_eq!(app.download_progress.warnings, vec!["ffmpeg was not found"]);
        assert!(app.download_progress.errors.is_empty());
    }

    #[test]
    fn concurrent_reencodes_track_each_episode_independently() {
        let mut app = test_app_one_podcast();
        app.start_download();
        for event in [
            DownloadEvent::Started {
                episode_name: "Ep 1".into(),
                index: 1,
                total: 3,
            },
            DownloadEvent::Started {
                episode_name: "Ep 2".into(),
                index: 2,
                total: 3,
            },
            DownloadEvent::Completed {
                episode_name: "Ep 1".into(),
                index: 1,
            },
            DownloadEvent::Reencoding {
                episode_name: "Ep 1".into(),
                index: 1,
            },
            DownloadEvent::Completed {
                episode_name: "Ep 2".into(),
                index: 2,
            },
            DownloadEvent::Reencoding {
                episode_name: "Ep 2".into(),
                index: 2,
            },
        ] {
            app.handle_download_event(event);
        }

        assert!(app.download_progress.is_reencoding(0));
        assert!(app.download_progress.is_reencoding(1));
        assert_eq!(app.download_progress.active_reencodes, vec![0, 1]);

        app.handle_download_event(DownloadEvent::Converted {
            episode_name: "Ep 1".into(),
            index: 1,
            effects: AudioEffects::default(),
        });
        assert!(!app.download_progress.is_reencoding(0));
        assert!(app.download_progress.is_reencoding(1));
        assert_eq!(app.download_progress.reencoding_name(), Some("Ep 2"));

        app.handle_download_event(DownloadEvent::ReencodeEnded {
            episode_name: "Ep 2".into(),
            index: 2,
        });
        assert!(!app.download_progress.is_reencoding(1));
        assert_eq!(app.download_progress.reencoding_name(), None);
    }
}
