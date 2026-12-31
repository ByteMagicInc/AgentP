//! TUI event loop: terminal setup, the background channels drained every frame,
//! keys handled before the keymap (go-to digits, list jumps, and the command
//! palette's own keys, its `Ctrl+V` paste included), and `apply_action`, which
//! runs every `Action`; `Action::Paste` pastes through `insert_pasted`.

use std::io::{self, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use crossterm::{
    ExecutableCommand,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::Terminal;
use ratatui::prelude::CrosstermBackend;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::app::{self, Action, App, KeyContext, Screen, WizardMode};
use crate::podcast::{
    self, download_selected_episodes, download_selected_episodes_with_targets, fetch_feed,
    fetch_feed_metadata, get_last_podcast_name,
};
use crate::ui;

/// What the latest-episode fetches report.
enum LatestUpdate {
    Episode {
        feed_url: String,
        latest: (String, Option<String>),
    },
    /// Sort by what has arrived: every feed has answered or failed, or the slow
    /// ones have had [`LATEST_SORT_DELAY`].
    Settled,
}

/// How long the podcast list waits for slow feeds before it sorts without them.
/// It sorts again once they answer or fail.
const LATEST_SORT_DELAY: Duration = Duration::from_secs(5);

type LatestRx = mpsc::UnboundedReceiver<LatestUpdate>;
type EpisodesRx = mpsc::UnboundedReceiver<(String, Result<podcast::FetchedFeed, String>)>;
type DownloadRx = mpsc::UnboundedReceiver<podcast::DownloadEvent>;
type FeedInfoRx = mpsc::UnboundedReceiver<Result<podcast::FeedMetadata, String>>;

/// Receivers for the background work the TUI starts.
///
/// Each is replaced wholesale when a new task supersedes the last, which drops
/// any results still queued from the previous one.
struct Channels {
    latest: LatestRx,
    episodes: EpisodesRx,
    downloads: DownloadRx,
    feed_info: FeedInfoRx,
}

fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

fn paste_from_clipboard(target: &mut String) {
    if let Some(text) = clipboard_text() {
        target.extend(text.chars().filter(|c| *c != '\n' && *c != '\r'));
    }
}

/// Put pasted `text` into the context's text buffer. The episode prompts
/// decide for themselves what a paste means; every other field drops line
/// breaks.
fn insert_pasted(app: &mut App, context: KeyContext, text: &str) {
    match context {
        KeyContext::EpisodeSearch => app.episode_search_paste(text),
        KeyContext::EpisodeJump => app.episode_jump_paste(text),
        _ => {
            if let Some(buffer) = text_buffer(app, context) {
                buffer.extend(text.chars().filter(|c| *c != '\n' && *c != '\r'));
            }
        }
    }
}

fn spawn_latest_fetches(app: &App) -> LatestRx {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut fetches = JoinSet::new();
    for podcast in &app.config.podcasts {
        let tx = tx.clone();
        let feed_url = podcast.feed_url.clone();
        let name = podcast.name.clone();
        if feed_url.is_empty() || name.is_empty() {
            continue;
        }
        let key = feed_url.clone();
        fetches.spawn(async move {
            let p = podcast::Podcast {
                name,
                feed_url,
                ..podcast::Podcast::default()
            };
            if let Ok(latest) = get_last_podcast_name(&p).await {
                let _ = tx.send(LatestUpdate::Episode {
                    feed_url: key,
                    latest,
                });
            }
        });
    }
    tokio::spawn(async move {
        let all_answered = async { while fetches.join_next().await.is_some() {} };
        tokio::pin!(all_answered);
        if tokio::time::timeout(LATEST_SORT_DELAY, &mut all_answered)
            .await
            .is_err()
        {
            let _ = tx.send(LatestUpdate::Settled);
            all_answered.await;
        }
        let _ = tx.send(LatestUpdate::Settled);
    });
    rx
}

/// Apply `Home`/`End`/`PageUp`/`PageDown` to whichever list the context owns.
///
/// Runs before the keymap so the jump keys reach every list without each
/// context repeating them. Contexts with no list of their own, the overlays
/// among them, return false and leave the key to the keymap.
fn apply_list_jump(app: &mut App, context: KeyContext, code: KeyCode) -> bool {
    let podcast_count = app.config.podcasts.len();
    match context {
        KeyContext::PodcastList => {
            app::apply_list_jump(&mut app.podcast_list_state, podcast_count, 0, code)
        }
        KeyContext::EpisodeSelect | KeyContext::EpisodeSelectLoading => {
            let episode_count = app.episode_visible.len();
            app::apply_list_jump(&mut app.episode_list_state, episode_count, 0, code)
        }
        KeyContext::ConfigMenu => app::apply_list_jump(
            &mut app.config_editor.menu_state,
            app::CONFIG_MENU_ITEM_COUNT,
            0,
            code,
        ),
        KeyContext::EditPodcastSelect => {
            app::apply_list_jump(&mut app.edit_podcast_select_state, podcast_count, 0, code)
        }
        KeyContext::EditorNavigate => app.podcast_editor_apply_list_jump(code),
        _ => false,
    }
}

/// The text buffer the context is editing, if it is editing one.
fn text_buffer(app: &mut App, context: KeyContext) -> Option<&mut String> {
    match context {
        KeyContext::ConfigDirEdit => Some(&mut app.config_editor.text_buffer),
        KeyContext::EditorTextEdit => Some(&mut app.podcast_editor.text_buffer),
        KeyContext::WizardText => Some(&mut app.add_podcast.text_buffer),
        KeyContext::EpisodeSearch => Some(&mut app.episode_query),
        KeyContext::EpisodeJump => Some(&mut app.episode_jump_buffer),
        _ => None,
    }
}

/// Type a key the keymap did not claim into the context's text buffer.
fn type_into_buffer(app: &mut App, context: KeyContext, code: KeyCode) {
    let Some(buffer) = text_buffer(app, context) else {
        return;
    };
    match code {
        KeyCode::Char(c) => buffer.push(c),
        KeyCode::Backspace => {
            buffer.pop();
        }
        _ => {}
    }
    app.episode_prompt_edited();
}

/// Applies `action`, then re-checks for `ffmpeg` in the background whenever it
/// turned on a setting that needs it in the editor or the wizard
/// ([`Podcast::uses_ffmpeg`](podcast::Podcast::uses_ffmpeg): Convert To MP3 or an
/// audio effect). Opening the wizard with a template that already uses `ffmpeg`
/// counts too.
fn apply_action(app: &mut App, action: Action, channels: &mut Channels) {
    let was_using_ffmpeg = editing_ffmpeg_settings(app);
    dispatch_action(app, action, channels);
    if !was_using_ffmpeg && editing_ffmpeg_settings(app) {
        podcast::ffmpeg::refresh_in_background();
    }
}

fn editing_ffmpeg_settings(app: &App) -> bool {
    match app.screen {
        Screen::EditPodcast => app.podcast_editor.working_copy.uses_ffmpeg(),
        Screen::AddPodcast => app.add_podcast.podcast.uses_ffmpeg(),
        _ => false,
    }
}

/// Spawn a background fetch for one podcast's full episode list.
fn spawn_episode_fetch(
    feed_url: String,
) -> mpsc::UnboundedReceiver<(String, Result<podcast::FetchedFeed, String>)> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let result = fetch_feed(&feed_url, true).await.map_err(|e| e.to_string());
        let _ = tx.send((feed_url, result));
    });
    rx
}

/// Clear cached feeds and drop any in-flight episode fetch receiver so a late
/// pre-refresh response cannot repopulate the cache. If the episode screen is
/// actively loading or showing a load error, restarts its fetch so it never
/// stalls or stays stuck on a stale error.
fn clear_feed_cache(app: &mut App, channels: &mut Channels) {
    app.feed_cache.clear();
    if app.screen == Screen::EpisodeSelect
        && (app.loading_episodes || app.episode_load_error.is_some())
    {
        app.episode_load_error = None;
        if let Some(podcast) = app.config.podcasts.get(app.selected_podcast_index()) {
            app.loading_episodes = true;
            channels.episodes = spawn_episode_fetch(podcast.feed_url.clone());
        } else {
            let (_tx, rx) = mpsc::unbounded_channel();
            channels.episodes = rx;
            app.loading_episodes = false;
        }
    } else {
        let (_tx, rx) = mpsc::unbounded_channel();
        channels.episodes = rx;
    }
}

fn dispatch_action(app: &mut App, action: Action, channels: &mut Channels) {
    match action {
        Action::ForceQuit => app.request_force_quit(),
        Action::Quit => app.request_quit(),
        Action::TogglePalette => {
            if app.palette.open {
                app.palette_close();
            } else {
                app.palette_open();
            }
        }
        Action::ToggleHintBar => app.toggle_hint_bar(),

        Action::GoToConfig => {
            if !app.download_in_progress() {
                app.enter_config();
            }
        }
        Action::GoToPodcastList => {
            if !app.download_in_progress() {
                app.screen = Screen::PodcastList;
            }
        }
        Action::RefreshFeeds => {
            clear_feed_cache(app, channels);
            app.latest_episodes = vec![None; app.config.podcasts.len()];
            channels.latest = spawn_latest_fetches(app);
        }
        Action::AddPodcast => {
            if !app.download_in_progress() {
                app.enter_add_podcast();
            }
        }
        Action::OpenDownloadFolder => app.open_download_folder(),
        Action::OpenPodcastFolder => app.open_podcast_folder(),
        Action::OpenRepository => app.open_repository(),
        Action::GoToAbout => {
            if !app.download_in_progress() {
                app.enter_about();
            }
        }
        Action::AboutBack => app.about_back(),
        Action::OpenIssue => app.open_issue(),
        Action::CopyVersionInfo => app.copy_version_info(),
        Action::MovePodcastUp => {
            if app.screen == Screen::PodcastList {
                let _ = app.move_podcast_up();
            }
        }
        Action::MovePodcastDown => {
            if app.screen == Screen::PodcastList {
                let _ = app.move_podcast_down();
            }
        }
        Action::TogglePodcastSort => {
            let _ = app.toggle_podcast_sort();
        }

        Action::PodcastUp => app.move_up(),
        Action::PodcastDown => app.move_down(),
        Action::OpenEpisodeList => {
            let idx = app.selected_podcast_index();
            if idx < app.config.podcasts.len() {
                let feed_url = app.config.podcasts[idx].feed_url.clone();
                app.enter_episode_select();

                let cached = app
                    .feed_cache
                    .get(&feed_url)
                    .filter(|(fetched_at, _)| fetched_at.elapsed() < app::FEED_CACHE_TTL)
                    .map(|(_, feed)| feed.clone());

                if let Some(cached) = cached {
                    let (_tx, rx) = mpsc::unbounded_channel();
                    channels.episodes = rx;
                    app.set_fetched_feed(cached);
                } else {
                    channels.episodes = spawn_episode_fetch(feed_url);
                }
            }
        }
        Action::EditSelectedPodcast => {
            let idx = app.selected_podcast_index();
            if idx < app.config.podcasts.len() {
                app.enter_podcast_editor_existing(idx);
            }
        }
        Action::PromptDeletePodcast => {
            let idx = app.selected_podcast_index();
            if idx < app.config.podcasts.len() {
                app.podcast_delete_pending = Some(idx);
            }
        }
        Action::ConfirmDeletePodcast => {
            if app.confirm_delete_podcast().is_ok() {
                channels.latest = spawn_latest_fetches(app);
            }
        }
        Action::CancelDeletePodcast => app.podcast_delete_pending = None,

        Action::EpisodeUp => app.episode_move_up(),
        Action::EpisodeDown => app.episode_move_down(),
        Action::ToggleEpisode => app.toggle_current_episode(),
        Action::ToggleAllEpisodes => app.select_all_episodes(),
        Action::ToggleSortOrder => app.toggle_sort_order(),
        Action::SearchEpisodes => app.episode_search_open(),
        Action::JumpToEpisode => app.episode_jump_open(None),
        Action::EpisodeSearchDone => app.episode_search_commit(),
        Action::EpisodeSearchCancel => app.episode_search_cancel(),
        Action::EpisodeJumpDone => app.episode_jump_commit(),
        Action::EpisodeJumpCancel => app.episode_jump_cancel(),
        Action::StartDownload => {
            let indices = app.selected_feed_indices();
            if !indices.is_empty() {
                let dir = app.config.download_dir_location.clone();
                let podcast_idx = app.selected_podcast_index();
                let p = app.config.podcasts[podcast_idx].clone();
                let targets = app.episode_targets.clone();
                app.start_download();

                let (tx, rx) = mpsc::unbounded_channel();
                channels.downloads = rx;
                tokio::spawn(async move {
                    let result = if targets.is_empty() {
                        download_selected_episodes(&dir, &p, indices, tx.clone()).await
                    } else {
                        download_selected_episodes_with_targets(
                            &dir,
                            &p,
                            targets,
                            indices,
                            tx.clone(),
                        )
                        .await
                    };
                    if let Err(e) = result {
                        let _ = tx.send(podcast::DownloadEvent::Error {
                            message: e.to_string(),
                            active_index: None,
                        });
                        let _ = tx.send(podcast::DownloadEvent::Finished);
                    }
                });
            }
        }
        Action::GoBack => app.go_back(),

        Action::ConfirmCreateFolder => app.confirm_create_and_open_folder(),
        Action::CancelCreateFolder => app.cancel_open_folder(),

        Action::ConfigMenuUp => app.config_menu_move_up(),
        Action::ConfigMenuDown => app.config_menu_move_down(),
        Action::ConfigActivateRow => app.config_activate_row(),
        Action::ConfigRestoreDirDefault => app.config_restore_dir_to_default(),
        Action::ConfigCommitDirEdit => app.config_commit_dir_edit(),
        Action::ConfigCancelDirEdit => app.config_cancel_edit(),
        Action::ConfigConfirmDirChange => {
            let _ = app.config_confirm_dir_change();
        }
        Action::ConfigCancelDirChange => {
            app.config_editor.pending_dir_change = None;
            app.config_editor.dialog = app::ConfigDialog::Closed;
        }
        Action::ConfigConfirmDirDefault => {
            let _ = app.config_confirm_dir_default();
        }
        Action::ConfigCancelDirDefault => {
            app.config_editor.dialog = app::ConfigDialog::Closed;
        }

        Action::EditSelectUp => app.edit_select_move_up(),
        Action::EditSelectDown => app.edit_select_move_down(),
        Action::OpenPodcastEditor => {
            let idx = app.edit_podcast_select_state.selected().unwrap_or(0);
            if idx < app.config.podcasts.len() {
                app.enter_podcast_editor_from_edit_select(idx);
            }
        }

        Action::EditorUp => app.podcast_editor_move_up(),
        Action::EditorDown => app.podcast_editor_move_down(),
        Action::EditorActivateField => app.podcast_editor_activate_field(),
        Action::EditorToggleBool => app.podcast_editor_toggle_bool(),
        Action::EditorIncrement => app.podcast_editor_step_field(1),
        Action::EditorDecrement => app.podcast_editor_step_field(-1),
        Action::EditorRestoreField => app.podcast_editor_restore_default(),
        Action::EditorResetAll => app.podcast_editor_reset_all_defaults(),
        Action::EditorSave => {
            if app.podcast_editor_save().is_ok() {
                clear_feed_cache(app, channels);
                channels.latest = spawn_latest_fetches(app);
            }
        }
        Action::EditorBack => app.podcast_editor_discard(),
        Action::EditorCommitEdit => app.podcast_editor_commit_edit(),
        Action::EditorCancelEdit => app.podcast_editor_cancel_edit(),
        Action::EditorConfirmSave => {
            if app.podcast_editor_save().is_ok() {
                if app.podcast_editor.quit_pending {
                    app.should_quit = true;
                } else {
                    clear_feed_cache(app, channels);
                    channels.latest = spawn_latest_fetches(app);
                }
            }
        }
        Action::EditorConfirmDiscard => {
            if app.podcast_editor.quit_pending {
                app.should_quit = true;
            } else {
                app.podcast_editor_go_back();
            }
        }
        Action::EditorConfirmCancel => {
            app.podcast_editor.quit_pending = false;
            app.podcast_editor.show_confirm_discard = false;
        }

        Action::WizardChooseManual => app.add_podcast_choose_manual(),
        Action::WizardModeUp => app.add_podcast.mode_choice = WizardMode::Feed,
        Action::WizardModeDown => app.add_podcast.mode_choice = WizardMode::Manual,
        Action::WizardModeConfirm => {
            let chosen = match app.add_podcast.mode_choice {
                WizardMode::Feed => Action::WizardUseFeed,
                WizardMode::Manual => Action::WizardChooseManual,
            };
            dispatch_action(app, chosen, channels);
        }
        Action::WizardUseFeed => {
            app.add_podcast.mode_choice = WizardMode::Feed;
            app.add_podcast.mode_select = false;
            app.add_podcast.loading_feed_info = true;
            app.add_podcast.feed_error = None;
            let url = app.add_podcast.podcast.feed_url.clone();

            let (tx, rx) = mpsc::unbounded_channel();
            channels.feed_info = rx;
            tokio::spawn(async move {
                let result = fetch_feed_metadata(&url)
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(result);
            });
        }
        Action::WizardCancelModeSelect => app.add_podcast_cancel_mode_select(),
        Action::WizardCancelFetch => app.add_podcast_cancel_fetch(),
        Action::WizardTextNext => {
            if app.add_podcast.step == 0 {
                app.add_podcast_enter_mode_select();
            } else if app.add_podcast_next() && app.add_podcast_save().is_ok() {
                channels.latest = spawn_latest_fetches(app);
            }
        }
        Action::WizardTextBack => {
            if app.add_podcast.text_buffer.is_empty() {
                app.add_podcast_prev();
            } else {
                app.add_podcast.text_buffer.pop();
            }
        }
        Action::WizardNext => {
            if app.add_podcast_next() && app.add_podcast_save().is_ok() {
                channels.latest = spawn_latest_fetches(app);
            }
        }
        Action::WizardPrev => app.add_podcast_prev(),
        Action::WizardToggleBool => app.add_podcast_toggle_bool(),
        Action::WizardIncrement => app.add_podcast_step_field(1),
        Action::WizardDecrement => app.add_podcast_step_field(-1),
        Action::WizardCancel => app.screen = Screen::Config,

        Action::Paste => {
            let context = app.key_context();
            if let Some(text) = clipboard_text() {
                insert_pasted(app, context, &text);
            }
        }
    }
}

/// Handle a single terminal key press, returning whether the UI should redraw.
fn handle_key(app: &mut App, key: KeyEvent, channels: &mut Channels) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    app.sort_follows_cursor = true;

    if let Some(action) = app::resolve_global(app, &key) {
        apply_action(app, action, channels);
        return true;
    }

    if app.palette.open {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('v') {
            let mut pasted = String::new();
            paste_from_clipboard(&mut pasted);
            for c in pasted.chars() {
                app.palette_type(c);
            }
            return true;
        }
        match key.code {
            KeyCode::Esc => app.palette_close(),
            KeyCode::Up | KeyCode::BackTab => app.palette_move_up(),
            KeyCode::Down | KeyCode::Tab => app.palette_move_down(),
            KeyCode::Backspace => app.palette_backspace(),
            KeyCode::Enter => {
                if let Some(action) = app.palette_execute() {
                    app.palette_close();
                    apply_action(app, action, channels);
                }
            }
            KeyCode::Char(c) => app.palette_type(c),
            _ => {}
        }
        return true;
    }

    if app.config_notice.take().is_some() {
        if app.screen != Screen::PodcastList {
            return true;
        }
        if let Ok((new_config, _)) = podcast::load_config() {
            app.config = new_config;
            clear_feed_cache(app, channels);
            app.latest_episodes = vec![None; app.config.podcasts.len()];
            app.rebuild_podcast_order_at_row(0);
            channels.latest = spawn_latest_fetches(app);
        }
        if key.code != KeyCode::Char('c') {
            return true;
        }
    }

    let context = app.key_context();
    if context == KeyContext::EpisodeSelect
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && let KeyCode::Char(digit) = key.code
        && digit.is_ascii_digit()
    {
        app.episode_jump_open(Some(digit));
        return true;
    }
    if apply_list_jump(app, context, key.code) {
        return true;
    }
    match app::resolve_context(app, &key) {
        Some(action) => apply_action(app, action, channels),
        None => type_into_buffer(app, context, key.code),
    }
    true
}

fn apply_latest_update(app: &mut App, update: LatestUpdate) {
    match update {
        LatestUpdate::Episode { feed_url, latest } => app.set_latest_episode(&feed_url, latest),
        LatestUpdate::Settled => app.latest_episodes_settled(),
    }
}

fn apply_episodes_update(
    app: &mut App,
    feed_url: String,
    episode_result: Result<podcast::FetchedFeed, String>,
) {
    let awaiting_this_feed = app.screen == Screen::EpisodeSelect
        && app.loading_episodes
        && app
            .config
            .podcasts
            .get(app.selected_podcast_index())
            .is_some_and(|podcast| podcast.feed_url == feed_url);

    match episode_result {
        Ok(fetched) => {
            app.feed_cache
                .insert(feed_url, (Instant::now(), fetched.clone()));
            if awaiting_this_feed {
                app.set_fetched_feed(fetched);
            }
        }
        Err(error) => {
            if awaiting_this_feed {
                app.set_episode_load_error(error);
            }
        }
    }
}

fn apply_feed_info_update(app: &mut App, feed_result: Result<podcast::FeedMetadata, String>) {
    if app.screen == Screen::AddPodcast && app.add_podcast.loading_feed_info {
        match feed_result {
            Ok(feed) => app.add_podcast_feed_loaded(feed.title, feed.author),
            Err(error) => app.add_podcast_feed_failed(error),
        }
    }
}

/// Time until the current screen next needs an animation redraw, or `None`
/// when the screen is completely static until an event arrives.
fn animation_delay(app: &App) -> Option<Duration> {
    let screen_delay = match app.screen {
        Screen::PodcastList | Screen::About => {
            Some(ui::banner_next_frame_delay(app.banner_started.elapsed()))
        }
        Screen::EpisodeSelect if app.loading_episodes => Some(Duration::from_millis(200)),
        _ => None,
    };
    let palette_delay = app.palette.open.then_some(Duration::from_millis(250));
    match (screen_delay, palette_delay) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Drain every currently queued background update before drawing so bursts
/// coalesce into a single frame.
fn drain_pending(
    app: &mut App,
    channels: &mut Channels,
    input_rx: &mut mpsc::UnboundedReceiver<io::Result<Event>>,
) -> Result<bool> {
    let mut dirty = false;

    while let Ok(update) = channels.latest.try_recv() {
        apply_latest_update(app, update);
        dirty = true;
    }

    while let Ok((feed_url, episode_result)) = channels.episodes.try_recv() {
        apply_episodes_update(app, feed_url, episode_result);
        dirty = true;
    }

    while let Ok(download_event) = channels.downloads.try_recv() {
        app.handle_download_event(download_event);
        dirty = true;
    }

    while let Ok(feed_result) = channels.feed_info.try_recv() {
        apply_feed_info_update(app, feed_result);
        dirty = true;
    }

    while let Ok(ev) = input_rx.try_recv() {
        match ev? {
            Event::Key(key) => {
                if handle_key(app, key, channels) {
                    dirty = true;
                }
            }
            Event::Resize(_, _) => dirty = true,
            _ => {}
        }
        if app.should_quit {
            break;
        }
    }

    Ok(dirty)
}

/// Spawn a dedicated terminal input thread so keypresses wake the async loop
/// with zero polling delay while forwarding any terminal I/O error cleanly.
fn spawn_input_reader(
    stop: Arc<AtomicBool>,
) -> (
    mpsc::UnboundedReceiver<io::Result<Event>>,
    std::thread::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let handle = std::thread::Builder::new()
        .name("tui-input".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(50)) {
                    Ok(true) => match event::read() {
                        Ok(ev) => {
                            if tx.send(Ok(ev)).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err));
                            break;
                        }
                    },
                    Ok(false) => {}
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                }
            }
        })
        .expect("failed to spawn terminal input thread");
    (rx, handle)
}

pub async fn run(config: podcast::Config, config_notice: Option<String>) -> Result<()> {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = disable_raw_mode();
        let _ = stdout().execute(LeaveAlternateScreen);
        original_hook(panic_info);
    }));

    let mut app = App::new(config, config_notice);
    podcast::ffmpeg::refresh_in_background();

    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;

    let (_ep_tx, ep_rx) = mpsc::unbounded_channel();
    let (_dl_tx, dl_rx) = mpsc::unbounded_channel();
    let (_feed_info_tx, feed_info_rx) = mpsc::unbounded_channel();

    let mut channels = Channels {
        latest: spawn_latest_fetches(&app),
        episodes: ep_rx,
        downloads: dl_rx,
        feed_info: feed_info_rx,
    };

    let stop_input = Arc::new(AtomicBool::new(false));
    let (mut input_rx, input_handle) = spawn_input_reader(Arc::clone(&stop_input));

    let result: Result<()> = async {
        let mut dirty = true;
        let mut seen_ffmpeg_gen = podcast::ffmpeg::generation();
        loop {
            if dirty {
                terminal.draw(|f| ui::draw(f, &mut app))?;
                dirty = false;
            }

            if app.should_quit {
                break;
            }

            let anim_delay = animation_delay(&app);
            let watch_ffmpeg = editing_ffmpeg_settings(&app);

            tokio::select! {
                ev = input_rx.recv() => {
                    match ev {
                        Some(Ok(Event::Key(key))) => {
                            if handle_key(&mut app, key, &mut channels) {
                                dirty = true;
                            }
                        }
                        Some(Ok(Event::Resize(_, _))) => dirty = true,
                        Some(Ok(_)) => {}
                        Some(Err(err)) => return Err(err.into()),
                        None => bail!("terminal input stream closed unexpectedly"),
                    }
                }
                Some(update) = channels.latest.recv() => {
                    apply_latest_update(&mut app, update);
                    dirty = true;
                }
                Some((feed_url, episode_result)) = channels.episodes.recv() => {
                    apply_episodes_update(&mut app, feed_url, episode_result);
                    dirty = true;
                }
                Some(download_event) = channels.downloads.recv() => {
                    app.handle_download_event(download_event);
                    dirty = true;
                }
                Some(feed_result) = channels.feed_info.recv() => {
                    apply_feed_info_update(&mut app, feed_result);
                    dirty = true;
                }
                _ = podcast::ffmpeg::wait_for_change(seen_ffmpeg_gen), if watch_ffmpeg => {
                    seen_ffmpeg_gen = podcast::ffmpeg::generation();
                    dirty = true;
                }
                _ = async {
                    match anim_delay {
                        Some(d) => tokio::time::sleep(d).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    dirty = true;
                }
            }

            if drain_pending(&mut app, &mut channels, &mut input_rx)? {
                dirty = true;
            }

            if app.should_quit {
                break;
            }
        }

        Ok(())
    }
    .await;

    stop_input.store(true, Ordering::Relaxed);
    let _ = input_handle.join();

    disable_raw_mode()?;
    stdout().execute(LeaveAlternateScreen)?;

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::podcast::EpisodeInfo;

    fn episode_app() -> App {
        let mut app = app::test_app_one_podcast();
        app.screen = Screen::EpisodeSelect;
        app.set_episodes(vec![
            EpisodeInfo {
                title: "Rust in production".to_string(),
                feed_index: 2,
                pub_date: None,
                description: String::new(),
            },
            EpisodeInfo {
                title: "Gardening".to_string(),
                feed_index: 1,
                pub_date: None,
                description: String::new(),
            },
        ]);
        app
    }

    #[test]
    fn a_multi_line_paste_searches_its_words() {
        let mut app = episode_app();
        app.episode_search_open();
        let context = app.key_context();
        insert_pasted(&mut app, context, "rust\nproduction\n");
        assert_eq!(app.episode_query, "rust production ");
        assert_eq!(app.episode_visible, vec![0]);
    }

    #[test]
    fn a_pasted_go_to_number_is_checked_not_stripped() {
        let mut app = episode_app();
        app.episode_jump_open(None);
        let context = app.key_context();
        insert_pasted(&mut app, context, "-2");
        assert_eq!(app.episode_jump_buffer, "");
        assert!(app.episode_jump_error.is_some());
        let context = app.key_context();
        insert_pasted(&mut app, context, "2");
        assert_eq!(app.episode_jump_buffer, "2");
    }

    #[test]
    fn other_fields_still_drop_pasted_line_breaks() {
        let mut app = app::test_app_one_podcast();
        app.screen = Screen::AddPodcast;
        let context = app.key_context();
        assert_eq!(context, KeyContext::WizardText);
        insert_pasted(&mut app, context, "https://example.com/\nfeed");
        assert_eq!(app.add_podcast.text_buffer, "https://example.com/feed");
    }

    #[test]
    fn late_feed_response_caches_without_overwriting_another_podcasts_episodes() {
        let mut app = app::test_app_one_podcast();
        app.config.podcasts.push(podcast::Podcast {
            name: "Pod2".into(),
            feed_url: "http://example.com/2".into(),
            ..podcast::Podcast::default()
        });
        app.podcast_list_state.select(Some(1));
        app.enter_episode_select();
        app.set_episodes(vec![EpisodeInfo {
            title: "Pod2 Ep".into(),
            feed_index: 1,
            pub_date: None,
            description: String::new(),
        }]);

        let stale_feed = podcast::FetchedFeed {
            episodes: vec![EpisodeInfo {
                title: "Pod1 Stale Ep".into(),
                feed_index: 1,
                pub_date: None,
                description: String::new(),
            }],
            targets: vec![],
        };
        apply_episodes_update(&mut app, "http://example.com/1".into(), Ok(stale_feed));

        assert_eq!(app.episodes.len(), 1);
        assert_eq!(app.episodes[0].title, "Pod2 Ep");
        assert!(app.feed_cache.contains_key("http://example.com/1"));

        apply_episodes_update(
            &mut app,
            "http://example.com/1".into(),
            Err("network error".into()),
        );
        assert!(app.episode_load_error.is_none());
    }

    #[tokio::test]
    async fn latest_fetches_settle_even_when_every_feed_fails() {
        let mut app = app::test_app_one_podcast();
        app.config.podcasts[0].feed_url = "not a url".into();
        let mut latest = spawn_latest_fetches(&app);
        assert!(matches!(latest.recv().await, Some(LatestUpdate::Settled)));
        assert!(latest.recv().await.is_none());
    }

    #[tokio::test]
    async fn the_launch_sort_keeps_a_podcast_the_user_moved_back_to() {
        let mut app = app::test_app_one_podcast();
        app.config.podcasts.push(podcast::Podcast {
            name: "Fresh".into(),
            feed_url: "http://example.com/fresh".into(),
            ..podcast::Podcast::default()
        });
        app.latest_episodes = vec![None; 2];
        app.rebuild_podcast_order_at_row(0);
        let mut channels = Channels {
            latest: mpsc::unbounded_channel().1,
            episodes: mpsc::unbounded_channel().1,
            downloads: mpsc::unbounded_channel().1,
            feed_info: mpsc::unbounded_channel().1,
        };
        for code in [KeyCode::Down, KeyCode::Up] {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            handle_key(&mut app, key, &mut channels);
        }

        let date = "Tue, 10 Mar 2020 10:00:00 +0000".to_string();
        app.set_latest_episode("http://example.com/fresh", ("Ep".into(), Some(date)));
        app.latest_episodes_settled();
        assert_eq!(app.podcast_order, [1, 0]);
        assert_eq!(app.selected_podcast_index(), 0);
    }

    #[tokio::test]
    async fn enter_runs_the_highlighted_add_podcast_choice() {
        let mut app = app::test_app_one_podcast();
        app.enter_add_podcast();
        app.add_podcast.text_buffer = "not a url".into();
        assert!(app.add_podcast_enter_mode_select());
        let mut channels = Channels {
            latest: mpsc::unbounded_channel().1,
            episodes: mpsc::unbounded_channel().1,
            downloads: mpsc::unbounded_channel().1,
            feed_info: mpsc::unbounded_channel().1,
        };

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        handle_key(&mut app, enter, &mut channels);
        assert!(app.add_podcast.loading_feed_info);

        app.add_podcast_cancel_fetch();
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        handle_key(&mut app, down, &mut channels);
        handle_key(&mut app, enter, &mut channels);
        assert!(!app.add_podcast.loading_feed_info);
        assert_eq!(app.add_podcast.step, 1);
    }

    #[tokio::test]
    async fn refresh_feeds_restarts_loading_or_failed_episode_fetch() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let feed_xml = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Show</title><item><title>Refreshed Ep</title></item></channel></rss>"#;
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    feed_xml.len(),
                    feed_xml
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let mut app = app::test_app_one_podcast();
        app.config.podcasts[0].feed_url = format!("http://{addr}/feed.xml");
        app.enter_episode_select();
        assert!(app.loading_episodes);

        let (_tx1, rx1) = mpsc::unbounded_channel();
        let (_tx2, rx2) = mpsc::unbounded_channel();
        let (_tx3, rx3) = mpsc::unbounded_channel();
        let (_tx4, rx4) = mpsc::unbounded_channel();
        let mut channels = Channels {
            latest: rx1,
            episodes: rx2,
            downloads: rx3,
            feed_info: rx4,
        };

        dispatch_action(&mut app, Action::RefreshFeeds, &mut channels);
        assert!(app.loading_episodes);
        assert!(app.episode_load_error.is_none());
        let (url, res) = channels
            .episodes
            .recv()
            .await
            .expect("restarted episode fetch should stay live");
        apply_episodes_update(&mut app, url, res);
        assert!(!app.loading_episodes);
        assert_eq!(app.episodes.len(), 1);
        assert_eq!(app.episodes[0].title, "Refreshed Ep");

        app.episode_load_error = Some("previous failure".into());
        dispatch_action(&mut app, Action::RefreshFeeds, &mut channels);
        assert!(app.loading_episodes);
        assert!(app.episode_load_error.is_none());
        let (url, res) = channels
            .episodes
            .recv()
            .await
            .expect("failed episode screen should retry on refresh");
        apply_episodes_update(&mut app, url, res);
        assert!(!app.loading_episodes);
        assert!(app.episode_load_error.is_none());
        assert_eq!(app.episodes[0].title, "Refreshed Ep");

        server.abort();
    }
}
