//! Podcast-list banner: the mascot mic beside the wordmark, with a one-shot
//! typewriter reveal at startup and an idle blink, both derived from elapsed time
//! at draw time.

use std::time::Duration;

use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Padding, Paragraph},
};

use crate::podcast::BannerStyle;

use super::theme::*;

/// The mascot. Its top rows sit one column right of the bottom two, so it
/// leans slightly to the right.
const MIC: [&str; 6] = [
    "  ▄██████▄ ",
    "  █ ▀  ▀ █ ",
    "  █ ▀▄▄▀ █ ",
    "  ▀██▄▄██▀ ",
    "    ██     ",
    "  ▄████▄   ",
];

/// Today's letter shapes drawn with joined line characters, so the strokes of
/// each letter connect instead of floating inside separate cells. Needs a
/// terminal that draws box-drawing characters itself.
const WORDMARK_JOINED: [&str; 6] = [
    "    ▁                    ▁   ▁▁▁▁",
    "   ╱ ╲   ▁▁ ▁  ▁▁▁ ▁ ▁▁ │ │▁│  ▁ ╲",
    "  ╱ ▁ ╲ ╱ ▁` │╱ ▁ ╲ '▁ ╲│ ▁▁│ │▁) │",
    " ╱ ▁▁▁ ╲ (▁│ │  ▁▁╱ │ │ │ │▁│  ▁▁╱",
    "╱▁╱   ╲▁╲▁▁, │╲▁▁▁│▁│ │▁│╲▁▁│▁│",
    "        │▁▁▁╱",
];

/// The same letter shapes in plain ASCII, for terminals that draw box-drawing
/// characters from the font and leave gaps between the strokes.
const WORDMARK_ASCII: [&str; 6] = [
    "    _                    _   ____",
    "   / \\   __ _  ___ _ __ | |_|  _ \\",
    "  / _ \\ / _` |/ _ \\ '_ \\| __| |_) |",
    " / ___ \\ (_| |  __/ | | | |_|  __/",
    "/_/   \\_\\__, |\\___|_| |_|\\__|_|",
    "        |___/",
];

fn wordmark(style: BannerStyle) -> &'static [&'static str; 6] {
    match style {
        BannerStyle::Joined => &WORDMARK_JOINED,
        BannerStyle::Ascii => &WORDMARK_ASCII,
    }
}

const EYES_ROW: usize = 1;
const VERTICAL_PADDING: u16 = 1;
const REVEAL_COLUMNS_PER_SECOND: u128 = 50;
const BLINK_PERIOD_MS: u128 = 4000;
const BLINK_CLOSED_MS: u128 = 150;

/// Rows the banner occupies, padding included.
pub(super) const BANNER_HEIGHT: u16 = MIC.len() as u16 + 2 * VERTICAL_PADDING;

fn widest(rows: &[&str]) -> usize {
    rows.iter()
        .map(|row| row.chars().count())
        .max()
        .unwrap_or(0)
}

fn revealed_columns(elapsed: Duration) -> usize {
    (elapsed.as_millis() * REVEAL_COLUMNS_PER_SECOND / 1000) as usize
}

fn eyes_closed(elapsed: Duration) -> bool {
    elapsed.as_millis() % BLINK_PERIOD_MS >= BLINK_PERIOD_MS - BLINK_CLOSED_MS
}

/// Time until the banner's visual state next changes (next typewriter column
/// during the initial reveal, or the next blink edge once revealed).
pub(crate) fn next_frame_delay(elapsed: Duration) -> Duration {
    let reveal_columns = widest(&WORDMARK_JOINED).max(widest(&WORDMARK_ASCII));
    if revealed_columns(elapsed) < reveal_columns {
        return Duration::from_millis(20);
    }
    let phase = elapsed.as_millis() % BLINK_PERIOD_MS;
    let blink_start = BLINK_PERIOD_MS - BLINK_CLOSED_MS;
    let wait_ms = if phase < blink_start {
        blink_start - phase
    } else {
        BLINK_PERIOD_MS - phase
    };
    Duration::from_millis((wait_ms as u64).max(1))
}

fn prefix(row: &'static str, columns: usize) -> &'static str {
    row.char_indices()
        .nth(columns)
        .map_or(row, |(byte, _)| &row[..byte])
}

fn banner_lines(elapsed: Duration, style: BannerStyle) -> Vec<Line<'static>> {
    let mic_style = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);
    let text_style = Style::default().fg(TITLE_FG).add_modifier(Modifier::BOLD);
    let visible = revealed_columns(elapsed);
    let closed = eyes_closed(elapsed);

    MIC.iter()
        .zip(wordmark(style))
        .enumerate()
        .map(|(row, (&mic, &text))| {
            let mic = if closed && row == EYES_ROW {
                Span::styled(mic.replace('▀', "─"), mic_style)
            } else {
                Span::styled(mic, mic_style)
            };
            Line::from(vec![mic, Span::styled(prefix(text, visible), text_style)])
        })
        .collect()
}

/// Draw the banner centered in `area` as it looks `elapsed` after startup.
///
/// The lines are left-aligned inside a box as wide as the finished art, so rows
/// of different lengths and the growing reveal never shift horizontally.
pub(super) fn draw_banner(frame: &mut Frame, area: Rect, elapsed: Duration, style: BannerStyle) {
    let width = (widest(&MIC) + widest(wordmark(style))) as u16;
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    let banner = Paragraph::new(banner_lines(elapsed, style))
        .block(Block::default().padding(Padding::vertical(VERTICAL_PADDING)));
    frame.render_widget(banner, area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_rows_share_one_width_so_the_wordmark_starts_in_one_column() {
        let width = widest(&MIC);
        assert!(MIC.iter().all(|row| row.chars().count() == width));
    }

    #[test]
    fn reveal_types_the_wordmark_in_one_column_at_a_time() {
        let row = WORDMARK_JOINED[1];
        assert_eq!(prefix(row, revealed_columns(Duration::ZERO)), "");
        assert_eq!(
            prefix(row, revealed_columns(Duration::from_millis(100))),
            "   ╱ "
        );
        assert_eq!(prefix(row, revealed_columns(Duration::from_secs(1))), row);
    }

    #[test]
    fn both_wordmarks_place_the_letters_in_the_same_columns() {
        for (joined, ascii) in WORDMARK_JOINED.iter().zip(WORDMARK_ASCII) {
            assert_eq!(joined.chars().count(), ascii.chars().count());
        }
    }

    #[test]
    fn the_plain_wordmark_avoids_characters_that_need_a_drawing_terminal() {
        for row in WORDMARK_ASCII {
            assert!(row.is_ascii(), "{row} should be plain ASCII");
        }
    }

    #[test]
    fn eyes_close_briefly_at_the_end_of_each_period() {
        assert!(!eyes_closed(Duration::ZERO));
        assert!(!eyes_closed(Duration::from_millis(3849)));
        assert!(eyes_closed(Duration::from_millis(3850)));
        assert!(eyes_closed(Duration::from_millis(3999)));
        assert!(!eyes_closed(Duration::from_millis(4000)));
    }

    #[test]
    fn blinking_changes_only_the_eyes_row() {
        let open = banner_lines(Duration::from_secs(1), BannerStyle::Joined);
        let closed = banner_lines(Duration::from_millis(3900), BannerStyle::Joined);
        for row in 0..MIC.len() {
            assert_eq!(open[row] == closed[row], row != EYES_ROW);
        }
        assert_eq!(closed[EYES_ROW].width(), open[EYES_ROW].width());
    }

    #[test]
    fn next_frame_delay_ticks_fast_during_reveal_then_sleeps_until_blink() {
        assert_eq!(
            next_frame_delay(Duration::from_millis(100)),
            Duration::from_millis(20)
        );
        assert_eq!(
            next_frame_delay(Duration::from_millis(1000)),
            Duration::from_millis(2850)
        );
        assert_eq!(
            next_frame_delay(Duration::from_millis(3900)),
            Duration::from_millis(100)
        );
    }
}
