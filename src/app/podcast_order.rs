//! The order the podcast list shows: the saved order, or latest update first.
//!
//! Sorting changes only the view. `config.podcasts` keeps the order the user
//! arranged, which is also the numbering `--podcast` uses, and
//! `App::podcast_order` maps each row of the list to an index into it.

use std::cmp::Reverse;

use anyhow::Result;

use crate::podcast::{PodcastSort, parse_pub_datetime, save_config};

use super::state::*;

impl App {
    /// Rebuild the row order from the sort setting and the dates known so far,
    /// leaving the cursor on the podcast at `index` in `config.podcasts`.
    ///
    /// Podcasts whose latest date is unknown come last, in their saved order.
    /// Every change to `config.podcasts` calls this or
    /// [`App::rebuild_podcast_order_at_row`], so the two lists stay the same length.
    pub fn rebuild_podcast_order(&mut self, index: usize) {
        self.sort_podcast_rows();
        let row = self.podcast_order.iter().position(|&i| i == index);
        self.podcast_list_state.select(row);
    }

    /// Rebuild the row order, leaving the cursor on `row` or on the last row.
    pub fn rebuild_podcast_order_at_row(&mut self, row: usize) {
        self.sort_podcast_rows();
        let last = self.podcast_order.len().checked_sub(1);
        self.podcast_list_state
            .select(last.map(|last| row.min(last)));
    }

    fn sort_podcast_rows(&mut self) {
        let podcasts = &self.config.podcasts;
        self.podcast_order = (0..podcasts.len()).collect();
        if self.config.podcast_sort == PodcastSort::Latest {
            let dates = &self.latest_dates;
            self.podcast_order
                .sort_by_key(|&i| Reverse(dates.get(&podcasts[i].feed_url)));
        }
    }

    /// Record the latest episode of every podcast that reads `feed_url`.
    ///
    /// The rows stay where they are until [`App::latest_episodes_settled`], so
    /// they do not shuffle while feeds are still answering.
    pub fn set_latest_episode(&mut self, feed_url: &str, latest: (String, Option<String>)) {
        match parse_pub_datetime(latest.1.as_deref()) {
            Some(date) => self.latest_dates.insert(feed_url.to_string(), date),
            None => self.latest_dates.remove(feed_url),
        };
        for (podcast, shown) in self
            .config
            .podcasts
            .iter()
            .zip(self.latest_episodes.iter_mut())
        {
            if podcast.feed_url == feed_url {
                *shown = Some(latest.clone());
            }
        }
    }

    /// Sort by the dates that have arrived.
    ///
    /// The cursor follows its podcast, which any other screen may be working on.
    /// Only the first sort after launch leaves a cursor on the first row there, so
    /// AgentP opens on the most recently updated podcast.
    pub fn latest_episodes_settled(&mut self) {
        let at_top = self.podcast_list_state.selected().unwrap_or(0) == 0;
        let launching = !std::mem::replace(&mut self.launch_sort_done, true);
        if launching && self.screen == Screen::PodcastList && at_top {
            self.rebuild_podcast_order_at_row(0);
        } else {
            self.rebuild_podcast_order(self.selected_podcast_index());
        }
    }

    /// Apply `sort`, keeping the cursor on its podcast.
    pub fn set_podcast_sort(&mut self, sort: PodcastSort) {
        let index = self.selected_podcast_index();
        self.config.podcast_sort = sort;
        self.rebuild_podcast_order(index);
    }

    /// Switch the sort and save it, putting the old one back when the save fails.
    pub fn toggle_podcast_sort(&mut self) -> Result<()> {
        let previous = self.config.podcast_sort;
        self.set_podcast_sort(previous.toggle());
        save_config(&self.config).inspect_err(|_| self.set_podcast_sort(previous))
    }

    /// Whether the list shows the saved order, the only one that can be rearranged.
    pub fn podcasts_in_manual_order(&self) -> bool {
        self.config.podcast_sort == PodcastSort::Manual
    }
}

#[cfg(test)]
mod tests {
    use crate::podcast::Podcast;

    use super::super::test_app_one_podcast;
    use super::*;

    const OLD: &str = "Mon, 05 Jan 2026 10:00:00 +0000";
    const MID: &str = "Tue, 10 Mar 2026 23:00:00 -0800";
    const NEW: &str = "Wed, 11 Mar 2026 08:00:00 +0000";

    fn app_with(count: usize) -> App {
        let mut app = test_app_one_podcast();
        app.config.podcasts = (0..count)
            .map(|i| Podcast {
                name: format!("Pod{i}"),
                feed_url: format!("http://example.com/{i}"),
                ..Podcast::default()
            })
            .collect();
        app.latest_episodes = vec![None; count];
        app.rebuild_podcast_order_at_row(0);
        app
    }

    fn arrive(app: &mut App, index: usize, date: Option<&str>) {
        let latest = ("Episode".to_string(), date.map(str::to_string));
        app.set_latest_episode(&format!("http://example.com/{index}"), latest);
    }

    /// Pod0 old, Pod1 unknown, Pod2 newest, Pod3 between them.
    fn dated_app() -> App {
        let mut app = app_with(4);
        arrive(&mut app, 0, Some(OLD));
        arrive(&mut app, 2, Some(NEW));
        arrive(&mut app, 3, Some(MID));
        app
    }

    #[test]
    fn rows_wait_for_the_feeds_then_sort_newest_first_with_unknown_dates_last() {
        let mut app = dated_app();
        assert_eq!(app.podcast_order, [0, 1, 2, 3]);
        app.latest_episodes_settled();
        assert_eq!(app.podcast_order, [2, 3, 0, 1]);
    }

    #[test]
    fn an_untouched_cursor_stays_on_top_and_a_moved_one_follows_its_podcast() {
        let mut app = dated_app();
        app.latest_episodes_settled();
        assert_eq!(app.selected_podcast_index(), 2);

        let mut app = dated_app();
        app.move_down();
        app.latest_episodes_settled();
        assert_eq!(app.selected_podcast_index(), 1);
        assert_eq!(app.podcast_list_state.selected(), Some(3));
    }

    #[test]
    fn a_late_feed_never_swaps_the_podcast_under_the_cursor() {
        let mut app = dated_app();
        app.latest_episodes_settled();
        assert_eq!(app.podcast_list_state.selected(), Some(0));
        arrive(&mut app, 1, Some("Thu, 12 Mar 2026 08:00:00 +0000"));
        app.latest_episodes_settled();
        assert_eq!(app.podcast_order, [1, 2, 3, 0]);
        assert_eq!(app.selected_podcast_index(), 2);
    }

    #[test]
    fn a_sort_behind_another_screen_never_changes_the_selected_podcast() {
        let mut app = dated_app();
        app.enter_episode_select();
        app.latest_episodes_settled();
        assert_eq!(app.podcast_order, [2, 3, 0, 1]);
        assert_eq!(
            app.selected_podcast_index(),
            0,
            "a download would use another podcast's folder and settings"
        );
    }

    #[test]
    fn switching_the_sort_keeps_the_podcast_and_the_saved_order() {
        let mut app = dated_app();
        app.latest_episodes_settled();
        app.set_podcast_sort(PodcastSort::Manual);
        assert_eq!(app.podcast_order, [0, 1, 2, 3]);
        assert_eq!(app.selected_podcast_index(), 2);
        app.set_podcast_sort(PodcastSort::Latest);
        assert_eq!(app.podcast_order, [2, 3, 0, 1]);
        assert_eq!(app.selected_podcast_index(), 2);
        assert_eq!(app.config.podcasts[0].name, "Pod0");
    }

    #[test]
    fn a_refresh_that_reaches_no_feed_keeps_the_order() {
        let mut app = dated_app();
        app.latest_episodes_settled();
        app.latest_episodes = vec![None; 4];
        app.latest_episodes_settled();
        assert_eq!(app.podcast_order, [2, 3, 0, 1]);
    }

    #[test]
    fn podcasts_sharing_a_feed_share_its_latest_episode() {
        let mut app = app_with(2);
        app.config.podcasts[1].feed_url = app.config.podcasts[0].feed_url.clone();
        arrive(&mut app, 0, Some(NEW));
        assert!(app.latest_episodes.iter().all(Option::is_some));
    }

    #[test]
    fn a_sorted_list_cannot_be_rearranged() {
        let mut app = dated_app();
        app.latest_episodes_settled();
        app.move_podcast_down().unwrap();
        assert_eq!(app.config.podcasts[2].name, "Pod2");
        assert_eq!(app.podcast_order, [2, 3, 0, 1]);
    }

    #[test]
    fn an_empty_list_has_no_cursor() {
        let mut app = app_with(0);
        app.latest_episodes_settled();
        assert_eq!(app.podcast_list_state.selected(), None);
    }
}
