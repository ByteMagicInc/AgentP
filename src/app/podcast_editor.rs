//! Podcast editor: field navigation, text/bool/stepper editing, typed speeds, save, and discard.

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::widgets::ListState;

use crate::podcast::{PlaybackSpeed, Podcast, save_config};

use super::state::*;

impl App {
    pub fn enter_edit_podcast_select(&mut self) {
        let mut ls = ListState::default();
        if !self.config.podcasts.is_empty() {
            ls.select(Some(0));
        }
        self.edit_podcast_select_state = ls;
        self.screen = Screen::EditPodcastSelect;
    }

    /// Move the cursor up in the pick-a-podcast-to-edit list.
    pub fn edit_select_move_up(&mut self) {
        let i = self.edit_podcast_select_state.selected().unwrap_or(0);
        if i > 0 {
            self.edit_podcast_select_state.select(Some(i - 1));
        }
    }

    /// Move the cursor down in the pick-a-podcast-to-edit list.
    pub fn edit_select_move_down(&mut self) {
        let i = self.edit_podcast_select_state.selected().unwrap_or(0);
        if i < self.config.podcasts.len().saturating_sub(1) {
            self.edit_podcast_select_state.select(Some(i + 1));
        }
    }

    pub fn enter_podcast_editor_from_edit_select(&mut self, idx: usize) {
        self.enter_podcast_editor(
            PodcastEditorTarget::Existing(idx),
            Screen::EditPodcastSelect,
        );
    }

    pub fn move_podcast_up(&mut self) -> Result<()> {
        let i = self.selected_podcast_index();
        if i > 0 && i < self.config.podcasts.len() {
            self.config.podcasts.swap(i, i - 1);
            if i < self.latest_episodes.len() {
                self.latest_episodes.swap(i, i - 1);
            }
            self.podcast_list_state.select(Some(i - 1));
            save_config(&self.config)?;
        }
        Ok(())
    }

    pub fn move_podcast_down(&mut self) -> Result<()> {
        let i = self.selected_podcast_index();
        if i + 1 < self.config.podcasts.len() {
            self.config.podcasts.swap(i, i + 1);
            if i + 1 < self.latest_episodes.len() {
                self.latest_episodes.swap(i, i + 1);
            }
            self.podcast_list_state.select(Some(i + 1));
            save_config(&self.config)?;
        }
        Ok(())
    }

    /// Delete the pending podcast, persisting before mutating in-memory state.
    ///
    /// The candidate config is saved first and adopted only on success, so a
    /// failed write leaves both the list and the pending marker untouched and
    /// the confirmation stays open to retry. Ordering matters: removing before
    /// saving would let a retry delete whichever podcast had shifted into that
    /// index.
    pub fn confirm_delete_podcast(&mut self) -> Result<()> {
        if let Some(i) = self.podcast_delete_pending
            && i < self.config.podcasts.len()
        {
            let mut next = self.config.clone();
            next.podcasts.remove(i);
            save_config(&next)?;
            self.config = next;
            let new_len = self.config.podcasts.len();
            self.latest_episodes = vec![None; new_len];
            let mut s = ListState::default();
            if new_len > 0 {
                s.select(Some(i.min(new_len - 1)));
            }
            self.podcast_list_state = s;
        }
        self.podcast_delete_pending = None;
        Ok(())
    }

    pub fn enter_podcast_editor(&mut self, target: PodcastEditorTarget, back_to: Screen) {
        let working_copy = match &target {
            PodcastEditorTarget::Existing(i) => {
                if *i < self.config.podcasts.len() {
                    self.config.podcasts[*i].clone()
                } else {
                    Podcast::default()
                }
            }
            PodcastEditorTarget::Template => self.config.default_podcast.clone(),
        };
        let first_field = match &target {
            PodcastEditorTarget::Template => PODCAST_FIELD_BOOL_START,
            _ => 0,
        };
        let mut ls = ListState::default();
        ls.select(Some(first_field));
        self.podcast_editor = PodcastEditorState {
            target,
            back_to,
            working_copy,
            list_state: ls,
            edit_mode: ConfigEditMode::Navigate,
            text_buffer: String::new(),
            edit_error: None,
            dirty: false,
            show_confirm_discard: false,
            quit_pending: false,
        };
        self.screen = Screen::EditPodcast;
    }

    pub fn enter_podcast_editor_existing(&mut self, idx: usize) {
        self.enter_podcast_editor(PodcastEditorTarget::Existing(idx), Screen::PodcastList);
    }

    pub fn enter_template_editor(&mut self) {
        self.enter_podcast_editor(PodcastEditorTarget::Template, Screen::Config);
    }

    pub fn podcast_editor_first_field(&self) -> usize {
        match self.podcast_editor.target {
            PodcastEditorTarget::Template => PODCAST_FIELD_BOOL_START,
            _ => 0,
        }
    }

    /// Whether the editor lists `field`: it is past the identity fields when editing
    /// the template, and it applies to the working copy's other settings.
    pub fn podcast_editor_shows_field(&self, field: usize) -> bool {
        field >= self.podcast_editor_first_field()
            && field < PODCAST_FIELD_COUNT
            && self.podcast_editor.working_copy.field_applies(field)
    }

    pub fn podcast_editor_move_up(&mut self) {
        let i = self.podcast_editor.list_state.selected().unwrap_or(0);
        if let Some(previous) = (0..i).rev().find(|&f| self.podcast_editor_shows_field(f)) {
            self.podcast_editor.list_state.select(Some(previous));
        }
    }

    pub fn podcast_editor_move_down(&mut self) {
        let i = self.podcast_editor.list_state.selected().unwrap_or(0);
        if let Some(next) =
            (i + 1..PODCAST_FIELD_COUNT).find(|&f| self.podcast_editor_shows_field(f))
        {
            self.podcast_editor.list_state.select(Some(next));
        }
    }

    /// Applies a list jump (`Home`, `End`, `PageUp`, `PageDown`) to the editor's
    /// fields, then steps off a hidden field it may have landed on.
    pub fn podcast_editor_apply_list_jump(&mut self, code: KeyCode) -> bool {
        let floor = self.podcast_editor_first_field();
        let jumped = apply_list_jump(
            &mut self.podcast_editor.list_state,
            PODCAST_FIELD_COUNT,
            floor,
            code,
        );
        self.podcast_editor_keep_cursor_on_shown_field();
        jumped
    }

    /// Moves the cursor off a field a change just hid, such as Mark Speed when the
    /// speed is reset to 1.0x, onto the nearest shown field above it.
    fn podcast_editor_keep_cursor_on_shown_field(&mut self) {
        let i = self.podcast_editor.list_state.selected().unwrap_or(0);
        if !self.podcast_editor_shows_field(i) {
            self.podcast_editor_move_up();
        }
    }

    /// Act on the highlighted field: toggle a bool, or start typing into a text
    /// field or Playback Speed.
    ///
    /// Leading Zeros has no activation — it changes with `+` and `-`.
    pub fn podcast_editor_activate_field(&mut self) {
        let field = self.podcast_editor.list_state.selected().unwrap_or(0);
        if is_bool_field(field) {
            self.podcast_editor_toggle_bool();
        } else if field != PODCAST_FIELD_LEADING_ZEROS {
            self.podcast_editor_enter_edit_mode();
        }
    }

    pub fn podcast_editor_enter_edit_mode(&mut self) {
        let fi = self.podcast_editor.list_state.selected().unwrap_or(0);
        let value = match fi {
            0 => self.podcast_editor.working_copy.feed_url.clone(),
            1 => self.podcast_editor.working_copy.name.clone(),
            2 => self.podcast_editor.working_copy.album_name.clone(),
            3 => self.podcast_editor.working_copy.artist.clone(),
            14 => self
                .podcast_editor
                .working_copy
                .playback_speed
                .number_text(),
            18 => self.podcast_editor.working_copy.user_agent.clone(),
            _ => return,
        };
        self.podcast_editor.text_buffer = value;
        self.podcast_editor.edit_error = None;
        self.podcast_editor.edit_mode = ConfigEditMode::EditingText;
    }

    /// Stores the typed value. A speed that does not parse keeps the editor typing,
    /// with the reason in `edit_error`, so nothing is lost or silently changed.
    pub fn podcast_editor_commit_edit(&mut self) {
        let fi = self.podcast_editor.list_state.selected().unwrap_or(0);
        let buf = self.podcast_editor.text_buffer.clone();
        match fi {
            0 => self.podcast_editor.working_copy.feed_url = buf,
            1 => self.podcast_editor.working_copy.name = buf,
            2 => self.podcast_editor.working_copy.album_name = buf,
            3 => self.podcast_editor.working_copy.artist = buf,
            14 => match PlaybackSpeed::parse(&buf) {
                Ok(speed) => self.podcast_editor.working_copy.playback_speed = speed,
                Err(reason) => {
                    self.podcast_editor.edit_error = Some(reason);
                    return;
                }
            },
            18 => self.podcast_editor.working_copy.user_agent = buf,
            _ => {}
        }
        self.podcast_editor.dirty = true;
        self.podcast_editor.text_buffer.clear();
        self.podcast_editor.edit_error = None;
        self.podcast_editor.edit_mode = ConfigEditMode::Navigate;
    }

    pub fn podcast_editor_cancel_edit(&mut self) {
        self.podcast_editor.text_buffer.clear();
        self.podcast_editor.edit_error = None;
        self.podcast_editor.edit_mode = ConfigEditMode::Navigate;
    }

    pub fn podcast_editor_toggle_bool(&mut self) {
        let fi = self.podcast_editor.list_state.selected().unwrap_or(0);
        let p = &mut self.podcast_editor.working_copy;
        let changed = match fi {
            4 => {
                p.overwrite_tags = !p.overwrite_tags;
                true
            }
            5 => {
                p.remove_images = !p.remove_images;
                true
            }
            6 => {
                p.remove_existing_tags = !p.remove_existing_tags;
                true
            }
            7 => {
                p.overwrite_album_name = !p.overwrite_album_name;
                true
            }
            8 => {
                p.overwrite_artist = !p.overwrite_artist;
                true
            }
            9 => {
                p.overwrite_file_name = !p.overwrite_file_name;
                true
            }
            10 => {
                p.convert_to_mp3 = !p.convert_to_mp3;
                true
            }
            11 => {
                p.overwrite_title = !p.overwrite_title;
                true
            }
            12 => {
                p.append_number_to_title = !p.append_number_to_title;
                true
            }
            15 => {
                p.trim_silences = !p.trim_silences;
                true
            }
            16 => {
                p.level_volume = !p.level_volume;
                true
            }
            17 => {
                p.mark_speed = !p.mark_speed;
                true
            }
            _ => false,
        };
        if changed {
            self.podcast_editor.dirty = true;
        }
    }

    /// Move the highlighted stepper field by `delta` steps; a step past a limit
    /// changes nothing and leaves the editor clean.
    pub fn podcast_editor_step_field(&mut self, delta: i64) {
        let fi = self.podcast_editor.list_state.selected().unwrap_or(0);
        if self.podcast_editor.working_copy.step_field(fi, delta) {
            self.podcast_editor.dirty = true;
        }
    }

    pub fn podcast_editor_restore_default(&mut self) {
        let fi = self.podcast_editor.list_state.selected().unwrap_or(0);
        let def = Podcast::default();
        let p = &mut self.podcast_editor.working_copy;
        match fi {
            0 => p.feed_url = def.feed_url,
            1 => p.name = def.name,
            2 => p.album_name = def.album_name,
            3 => p.artist = def.artist,
            4 => p.overwrite_tags = def.overwrite_tags,
            5 => p.remove_images = def.remove_images,
            6 => p.remove_existing_tags = def.remove_existing_tags,
            7 => p.overwrite_album_name = def.overwrite_album_name,
            8 => p.overwrite_artist = def.overwrite_artist,
            9 => p.overwrite_file_name = def.overwrite_file_name,
            10 => p.convert_to_mp3 = def.convert_to_mp3,
            11 => p.overwrite_title = def.overwrite_title,
            12 => p.append_number_to_title = def.append_number_to_title,
            13 => p.leading_zeros_amount = def.leading_zeros_amount,
            14 => p.playback_speed = def.playback_speed,
            15 => p.trim_silences = def.trim_silences,
            16 => p.level_volume = def.level_volume,
            17 => p.mark_speed = def.mark_speed,
            18 => p.user_agent = def.user_agent,
            _ => return,
        }
        self.podcast_editor.dirty = true;
        self.podcast_editor_keep_cursor_on_shown_field();
    }

    pub fn podcast_editor_reset_all_defaults(&mut self) {
        let def = Podcast::default();
        let p = &mut self.podcast_editor.working_copy;
        p.overwrite_tags = def.overwrite_tags;
        p.remove_images = def.remove_images;
        p.remove_existing_tags = def.remove_existing_tags;
        p.overwrite_album_name = def.overwrite_album_name;
        p.overwrite_artist = def.overwrite_artist;
        p.overwrite_file_name = def.overwrite_file_name;
        p.convert_to_mp3 = def.convert_to_mp3;
        p.overwrite_title = def.overwrite_title;
        p.append_number_to_title = def.append_number_to_title;
        p.leading_zeros_amount = def.leading_zeros_amount;
        p.playback_speed = def.playback_speed;
        p.trim_silences = def.trim_silences;
        p.level_volume = def.level_volume;
        p.mark_speed = def.mark_speed;
        self.podcast_editor.dirty = true;
        self.podcast_editor_keep_cursor_on_shown_field();
    }

    pub fn podcast_editor_save(&mut self) -> Result<()> {
        match &self.podcast_editor.target {
            PodcastEditorTarget::Existing(i) => {
                let i = *i;
                if i < self.config.podcasts.len() {
                    self.config.podcasts[i] = self.podcast_editor.working_copy.clone();
                }
            }
            PodcastEditorTarget::Template => {
                self.config.default_podcast = self.podcast_editor.working_copy.clone();
            }
        }
        save_config(&self.config)?;
        let count = self.config.podcasts.len();
        self.latest_episodes = vec![None; count];
        let mut ls = ListState::default();
        ls.select(Some(0));
        self.podcast_list_state = ls;
        self.podcast_editor_go_back();
        Ok(())
    }

    pub fn podcast_editor_discard(&mut self) {
        if self.podcast_editor.dirty {
            self.podcast_editor.show_confirm_discard = true;
        } else {
            self.podcast_editor_go_back();
        }
    }

    pub fn podcast_editor_go_back(&mut self) {
        match self.podcast_editor.back_to {
            Screen::Config => self.enter_config(),
            Screen::EditPodcastSelect => self.screen = Screen::EditPodcastSelect,
            _ => self.screen = Screen::PodcastList,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_app_one_podcast as test_app;
    use super::*;

    fn editor_on(field: usize) -> App {
        let mut app = test_app();
        app.enter_podcast_editor_existing(0);
        app.podcast_editor.list_state.select(Some(field));
        app
    }

    #[test]
    fn enter_on_playback_speed_types_an_exact_speed() {
        let mut app = editor_on(PODCAST_FIELD_PLAYBACK_SPEED);

        app.podcast_editor_activate_field();
        assert_eq!(app.podcast_editor.edit_mode, ConfigEditMode::EditingText);
        assert_eq!(app.podcast_editor.text_buffer, "1.0");

        app.podcast_editor.text_buffer = "1.37".into();
        app.podcast_editor_commit_edit();

        assert_eq!(app.podcast_editor.edit_mode, ConfigEditMode::Navigate);
        assert_eq!(
            app.podcast_editor.working_copy.playback_speed.hundredths(),
            137
        );
        assert!(app.podcast_editor.dirty);
    }

    #[test]
    fn a_refused_speed_keeps_typing_and_says_why() {
        let mut app = editor_on(PODCAST_FIELD_PLAYBACK_SPEED);
        app.podcast_editor_activate_field();
        app.podcast_editor.text_buffer = "4".into();

        app.podcast_editor_commit_edit();

        assert_eq!(app.podcast_editor.edit_mode, ConfigEditMode::EditingText);
        assert_eq!(app.podcast_editor.text_buffer, "4");
        assert!(app.podcast_editor.edit_error.is_some());
        assert!(app.podcast_editor.working_copy.playback_speed.is_normal());
        assert!(!app.podcast_editor.dirty);

        app.podcast_editor_cancel_edit();
        assert!(app.podcast_editor.edit_error.is_none());
    }

    #[test]
    fn leading_zeros_still_has_no_typed_value() {
        let mut app = editor_on(PODCAST_FIELD_LEADING_ZEROS);

        app.podcast_editor_activate_field();

        assert_eq!(app.podcast_editor.edit_mode, ConfigEditMode::Navigate);
    }

    #[test]
    fn navigation_skips_mark_speed_at_normal_speed() {
        let mut app = editor_on(PODCAST_FIELD_LEVEL_VOLUME);

        app.podcast_editor_move_down();
        assert_eq!(
            app.podcast_editor.list_state.selected(),
            Some(PODCAST_FIELD_COUNT - 1)
        );
        app.podcast_editor_move_up();
        assert_eq!(
            app.podcast_editor.list_state.selected(),
            Some(PODCAST_FIELD_LEVEL_VOLUME)
        );

        app.podcast_editor
            .list_state
            .select(Some(PODCAST_FIELD_PLAYBACK_SPEED));
        app.podcast_editor_step_field(1);
        app.podcast_editor
            .list_state
            .select(Some(PODCAST_FIELD_LEVEL_VOLUME));
        app.podcast_editor_move_down();
        assert_eq!(
            app.podcast_editor.list_state.selected(),
            Some(PODCAST_FIELD_MARK_SPEED)
        );
    }

    #[test]
    fn list_jumps_never_land_on_a_hidden_field() {
        let mut app = editor_on(PODCAST_FIELD_BOOL_START);

        for code in [
            KeyCode::PageDown,
            KeyCode::PageDown,
            KeyCode::End,
            KeyCode::PageUp,
        ] {
            assert!(app.podcast_editor_apply_list_jump(code));
            let field = app.podcast_editor.list_state.selected().unwrap();
            assert!(
                app.podcast_editor_shows_field(field),
                "{code:?} landed on {field}"
            );
        }

        app.podcast_editor
            .list_state
            .select(Some(PODCAST_FIELD_MARK_SPEED - LIST_PAGE_STEP));
        app.podcast_editor_apply_list_jump(KeyCode::PageDown);
        assert_eq!(
            app.podcast_editor.list_state.selected(),
            Some(PODCAST_FIELD_LEVEL_VOLUME),
            "a page that lands on the hidden Mark Speed stops just above it"
        );
    }

    #[test]
    fn resetting_the_speed_moves_the_cursor_off_a_hidden_mark_speed() {
        let mut app = editor_on(PODCAST_FIELD_MARK_SPEED);
        app.enter_template_editor();
        app.podcast_editor.working_copy.playback_speed = PlaybackSpeed::parse("1.5").unwrap();
        app.podcast_editor
            .list_state
            .select(Some(PODCAST_FIELD_MARK_SPEED));

        app.podcast_editor_reset_all_defaults();

        assert_eq!(
            app.podcast_editor.list_state.selected(),
            Some(PODCAST_FIELD_LEVEL_VOLUME)
        );
    }

    #[test]
    fn effect_fields_toggle_and_restore() {
        let mut app = editor_on(PODCAST_FIELD_TRIM_SILENCES);
        app.podcast_editor_activate_field();
        assert!(app.podcast_editor.working_copy.trim_silences);

        app.podcast_editor
            .list_state
            .select(Some(PODCAST_FIELD_LEVEL_VOLUME));
        app.podcast_editor_toggle_bool();
        assert!(app.podcast_editor.working_copy.level_volume);

        app.podcast_editor_restore_default();
        assert!(!app.podcast_editor.working_copy.level_volume);
        assert!(app.podcast_editor.working_copy.trim_silences);
    }
}
