//! Renders the add-podcast wizard with step progress.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph},
};

use super::theme::*;
use super::widgets::*;
use crate::app::{App, WIZARD_STEPS, WizardMode, WizardStepKind};

pub(super) fn draw_add_podcast(frame: &mut Frame, app: &mut App) {
    let step = app.add_podcast.step;
    let visible_steps: Vec<_> = WIZARD_STEPS
        .iter()
        .enumerate()
        .filter(|(step, _)| app.add_podcast_step_is_visible(*step))
        .collect();
    let total = visible_steps.len();
    let position = visible_steps
        .iter()
        .position(|(visible_step, _)| *visible_step == step)
        .unwrap_or(0);

    let (hint_lines, status_height) = hint_bar(app, frame.area().width);

    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(status_height),
    ])
    .split(frame.area());

    let title = Paragraph::new(Line::from(vec![
        Span::styled(" AgentP ", Style::default().fg(TITLE_FG).bold()),
        Span::styled(" > ", Style::default().fg(ORANGE)),
        Span::styled("Add Podcast", Style::default().fg(PINK).bold()),
        Span::styled(
            format!("  ({}/{})", position + 1, total),
            Style::default().fg(TEXT_DIM),
        ),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(BORDER)),
    );
    frame.render_widget(title, chunks[0]);

    let p = &app.add_podcast.podcast;
    let body_block = styled_block("New Podcast");
    let body_area = body_block.inner(chunks[1]);

    let mut lines: Vec<Line> = Vec::new();
    let mut focus = 0..0;

    for (si, ws) in visible_steps {
        let is_current = si == step;
        let row_start = lines.len();
        let is_done = si < step;
        let is_upcoming = si > step;

        let marker = if is_current {
            Span::styled("  ▸ ", Style::default().fg(ACCENT).bold())
        } else if is_done {
            Span::styled("  ✓ ", Style::default().fg(CHECK_ON))
        } else {
            Span::styled("    ", Style::default().fg(TEXT_DIM))
        };

        let label_color = if is_current {
            TEXT
        } else if is_done {
            ACCENT_DIM
        } else {
            TEXT_DIM
        };
        let label = Span::styled(
            format!("{:<26}", ws.label),
            Style::default().fg(label_color).bold(),
        );

        let mut spans = vec![marker, label];

        if is_current {
            match ws.kind {
                WizardStepKind::Text => {
                    spans.push(Span::styled(
                        format!("{}_", app.add_podcast.text_buffer),
                        Style::default().fg(HIGHLIGHT),
                    ));
                }
                WizardStepKind::Bool => {
                    let val = p.field_bool(si);
                    let (txt, color) = if val {
                        ("  yes", CHECK_ON)
                    } else {
                        ("  no ", TEXT_DIM)
                    };
                    spans.push(Span::styled(
                        txt.to_string(),
                        Style::default().fg(color).bold(),
                    ));
                }
                WizardStepKind::Stepper => {
                    spans.push(Span::styled(
                        format!("< {} >", p.field_stepper(si)),
                        Style::default().fg(HIGHLIGHT).bold(),
                    ));
                }
            }
        } else if is_done {
            match ws.kind {
                WizardStepKind::Text => {
                    let val = p.field_text(si);
                    let display = if val.is_empty() { "-".to_string() } else { val };
                    spans.push(Span::styled(display, Style::default().fg(ACCENT_DIM)));
                }
                WizardStepKind::Bool => {
                    let val = p.field_bool(si);
                    let (txt, color) = if val {
                        ("yes", ACCENT_DIM)
                    } else {
                        ("no", TEXT_DIM)
                    };
                    spans.push(Span::styled(txt.to_string(), Style::default().fg(color)));
                }
                WizardStepKind::Stepper => {
                    spans.push(Span::styled(
                        p.field_stepper(si),
                        Style::default().fg(ACCENT_DIM),
                    ));
                }
            }
        } else if is_upcoming {
            match ws.kind {
                WizardStepKind::Text => {
                    let val = p.field_text(si);
                    if !val.is_empty() {
                        spans.push(Span::styled(
                            format!("({})", val),
                            Style::default().fg(BORDER),
                        ));
                    }
                }
                WizardStepKind::Bool => {
                    let val = p.field_bool(si);
                    let txt = if val { "(yes)" } else { "(no)" };
                    spans.push(Span::styled(txt.to_string(), Style::default().fg(BORDER)));
                }
                WizardStepKind::Stepper => {
                    spans.push(Span::styled(
                        format!("({})", p.field_stepper(si)),
                        Style::default().fg(BORDER),
                    ));
                }
            }
        }

        lines.push(Line::from(spans));
        if !is_upcoming {
            lines.extend(ffmpeg_warning_lines(p, si, body_area.width));
        }

        if is_current {
            let hint_prefix = if ws.required {
                "required — "
            } else {
                "optional — "
            };
            let indent = FIELD_NOTE_INDENT;
            let avail = (body_area.width as usize).saturating_sub(indent);
            let chunks_text = wrap_words(ws.hint, avail.saturating_sub(hint_prefix.len()));
            let mut first = true;
            for chunk in chunks_text {
                let mut spans = vec![Span::raw(" ".repeat(indent))];
                if first {
                    spans.push(Span::styled(
                        hint_prefix,
                        Style::default()
                            .fg(if ws.required { ORANGE } else { TEXT_DIM })
                            .italic(),
                    ));
                    first = false;
                } else {
                    spans.push(Span::raw(" ".repeat(hint_prefix.len())));
                }
                spans.push(Span::styled(chunk, Style::default().fg(GAUGE_FG).italic()));
                lines.push(Line::from(spans));
            }
            focus = row_start..lines.len();
        }
    }

    if app.add_podcast.loading_feed_info {
        lines.push(Line::from(vec![]));
        lines.push(Line::from(vec![
            Span::raw("       "),
            Span::styled(
                "fetching info from feed...",
                Style::default().fg(TEXT_DIM).italic(),
            ),
        ]));
    }

    let body = Paragraph::new(lines)
        .scroll((scroll_to_show(focus, body_area.height), 0))
        .block(body_block);
    frame.render_widget(body, chunks[1]);

    if app.add_podcast.mode_select {
        render_mode_select_overlay(
            frame,
            app.add_podcast.mode_choice,
            app.add_podcast.feed_error.as_deref(),
        );
    }

    let status = Paragraph::new(hint_lines).block(status_bar_block());
    frame.render_widget(status, chunks[2]);
}

fn mode_choice_line(number: &str, label: &str, selected: bool) -> Line<'static> {
    let (marker, row) = if selected {
        ("> ", Style::default().bg(SELECTED_BG).fg(HIGHLIGHT).bold())
    } else {
        ("  ", Style::default().fg(TEXT))
    };
    Line::from(vec![
        Span::styled(marker, row),
        Span::styled(format!("{number}  "), row.fg(ORANGE).bold()),
        Span::styled(format!("{label} "), row),
    ])
}

fn render_mode_select_overlay(frame: &mut Frame, choice: WizardMode, feed_error: Option<&str>) {
    let area = frame.area();
    let width = (area.width * 60 / 100).max(44).min(area.width);
    let text_width = usize::from(width.saturating_sub(4)).max(1);
    let error_lines = feed_error
        .map(|error| wrap_words(&format!("Could not use the RSS feed: {error}"), text_width))
        .unwrap_or_default();
    let error_rows = u16::try_from(error_lines.len()).unwrap_or(u16::MAX);
    let extra = if error_rows > 0 { error_rows + 1 } else { 0 };
    let height = (7 + extra).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let dialog_area = Rect::new(x, y, width, height);

    frame.render_widget(Clear, dialog_area);

    let mut lines = vec![
        Line::from(Span::styled(
            "How would you like to fill in the details?",
            Style::default().fg(TEXT),
        )),
        Line::from(vec![]),
        mode_choice_line(
            "1",
            "Use metadata from RSS feed",
            choice == WizardMode::Feed,
        ),
        mode_choice_line("2", "Manual", choice == WizardMode::Manual),
    ];

    if !error_lines.is_empty() {
        lines.push(Line::from(vec![]));
        for chunk in error_lines {
            lines.push(Line::from(Span::styled(
                chunk,
                Style::default().fg(ERROR_FG),
            )));
        }
    }

    let dialog = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ORANGE))
            .style(Style::default().bg(BG))
            .padding(Padding::horizontal(1)),
    );
    frame.render_widget(dialog, dialog_area);
}

#[cfg(test)]
mod tests {
    use super::super::drawn_rows;
    use crate::app::{WIZARD_STEPS, test_app_one_podcast};
    use crate::podcast::PlaybackSpeed;

    #[test]
    fn the_feed_choice_is_listed_first_and_highlighted() {
        let mut app = test_app_one_podcast();
        app.enter_add_podcast();
        app.add_podcast.text_buffer = "https://example.com/feed".into();
        assert!(app.add_podcast_enter_mode_select());
        let text = drawn_rows(80, 24, |frame| super::draw_add_podcast(frame, &mut app)).join("\n");
        let feed = text.find("> 1  Use metadata from RSS feed").unwrap();
        let manual = text.find("  2  Manual").unwrap();
        assert!(feed < manual);
        assert!(!text.contains("experimental"));
    }

    #[test]
    fn every_step_scrolls_into_view_on_a_small_terminal() {
        for (step, ws) in WIZARD_STEPS.iter().enumerate() {
            let mut app = test_app_one_podcast();
            app.enter_add_podcast();
            app.add_podcast.mode_select = false;
            app.add_podcast.podcast.playback_speed = PlaybackSpeed::MAX;
            if !app.add_podcast_step_is_visible(step) {
                continue;
            }
            app.add_podcast.step = step;
            let rows = drawn_rows(80, 24, |frame| super::draw_add_podcast(frame, &mut app));
            let current = format!("▸ {}", ws.label);
            let row = rows
                .iter()
                .position(|row| row.contains(&current))
                .unwrap_or_else(|| panic!("{current} is off screen"));
            assert!(
                rows[row + 1].contains("optional") || rows[row + 1].contains("required"),
                "{current}'s hint is off screen"
            );
        }
    }
}
