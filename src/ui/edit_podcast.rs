//! Renders the podcast editor and podcast selection screens.

use std::ops::Range;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, HighlightSpacing, List, ListItem, Paragraph, Scrollbar,
        ScrollbarOrientation, ScrollbarState,
    },
};

use crate::app::{App, ConfigEditMode, PodcastEditorTarget, WIZARD_STEPS, WizardStepKind};
use crate::podcast::Podcast;

use super::theme::*;
use super::widgets::*;

pub(super) fn draw_edit_podcast_select(frame: &mut Frame, app: &mut App) {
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
        Span::styled("Config", Style::default().fg(PINK).bold()),
        Span::styled(" > ", Style::default().fg(ORANGE)),
        Span::styled("Edit Podcast", Style::default().fg(PINK).bold()),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(BORDER)),
    );
    frame.render_widget(title, chunks[0]);

    let items: Vec<ListItem> = app
        .config
        .podcasts
        .iter()
        .enumerate()
        .map(|(i, podcast)| {
            ListItem::new(Line::from(vec![
                Span::styled(format!(" {:>2}  ", i + 1), Style::default().fg(ORANGE)),
                Span::styled(
                    if podcast.name.is_empty() {
                        "(unnamed)".to_string()
                    } else {
                        podcast.name.clone()
                    },
                    Style::default().fg(PINK).bold(),
                ),
            ]))
        })
        .collect();

    let item_count = items.len();
    let list = List::new(items)
        .block(styled_block("Select Podcast to Edit"))
        .highlight_style(
            Style::default()
                .bg(SELECTED_BG)
                .fg(HIGHLIGHT)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("  > ")
        .highlight_spacing(HighlightSpacing::Always);

    frame.render_stateful_widget(list, chunks[1], &mut app.edit_podcast_select_state);

    let scrollbar =
        Scrollbar::new(ScrollbarOrientation::VerticalRight).style(Style::default().fg(BORDER));
    let mut scrollbar_state = ScrollbarState::new(item_count)
        .position(app.edit_podcast_select_state.selected().unwrap_or(0));
    frame.render_stateful_widget(
        scrollbar,
        chunks[1].inner(Margin {
            vertical: 1,
            horizontal: 0,
        }),
        &mut scrollbar_state,
    );

    let status = Paragraph::new(hint_lines).block(status_bar_block());
    frame.render_widget(status, chunks[2]);
}

/// One line per field the editor shows, skipping those that do not apply to the
/// podcast's other settings, with the selected field's hint and any refused typed
/// value's reason under it. Also returns the selected field's lines, for scrolling.
fn podcast_field_lines<'a>(
    p: &Podcast,
    selected_fi: usize,
    in_edit: bool,
    text_buf: &str,
    edit_error: Option<&str>,
    first_field: usize,
    body_width: u16,
) -> (Vec<Line<'a>>, Range<usize>) {
    let field_count = WIZARD_STEPS.len();
    let mut lines: Vec<Line> = Vec::new();
    let mut focus = 0..0;

    for (si, ws) in WIZARD_STEPS
        .iter()
        .enumerate()
        .take(field_count)
        .skip(first_field)
    {
        if !p.field_applies(si) {
            continue;
        }
        let is_selected = si == selected_fi;
        let row_start = lines.len();

        let marker = if is_selected {
            Span::styled("  ▸ ", Style::default().fg(ACCENT).bold())
        } else {
            Span::styled("    ", Style::default().fg(TEXT_DIM))
        };

        let label_color = if is_selected { TEXT } else { TEXT_DIM };
        let label = Span::styled(
            format!("{:<26}", ws.label),
            Style::default().fg(label_color).bold(),
        );

        let mut spans = vec![marker, label];

        match ws.kind {
            WizardStepKind::Text => {
                if in_edit && is_selected {
                    spans.push(Span::styled(
                        format!("{}_", text_buf),
                        Style::default().fg(HIGHLIGHT),
                    ));
                } else {
                    let val = p.field_text(si);
                    let display = if val.is_empty() { "-".to_string() } else { val };
                    let color = if is_selected { PINK } else { TEXT_DIM };
                    spans.push(Span::styled(display, Style::default().fg(color)));
                }
            }
            WizardStepKind::Bool => {
                let val = p.field_bool(si);
                let (txt, color) = if val {
                    ("  yes", CHECK_ON)
                } else {
                    ("  no ", TEXT_DIM)
                };
                let style = if is_selected {
                    Style::default().fg(color).bold()
                } else {
                    Style::default().fg(color)
                };
                spans.push(Span::styled(txt.to_string(), style));
                spans.extend(ffmpeg_warning(p, si));
            }
            WizardStepKind::Stepper => {
                if in_edit && is_selected {
                    spans.push(Span::styled(
                        format!("{}_x", text_buf),
                        Style::default().fg(HIGHLIGHT),
                    ));
                } else if is_selected {
                    spans.push(Span::styled(
                        format!("< {} >", p.field_stepper(si)),
                        Style::default().fg(HIGHLIGHT).bold(),
                    ));
                } else {
                    spans.push(Span::styled(
                        p.field_stepper(si),
                        Style::default().fg(TEXT_DIM),
                    ));
                }
                spans.extend(ffmpeg_warning(p, si));
            }
        }

        lines.push(Line::from(spans));

        if is_selected {
            let indent = 7usize;
            let avail = (body_width as usize).saturating_sub(indent);
            for chunk in edit_error
                .map(|error| wrap_words(error, avail))
                .unwrap_or_default()
            {
                lines.push(Line::from(vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(chunk, Style::default().fg(ERROR_FG).bold()),
                ]));
            }
            for chunk in wrap_words(ws.hint, avail) {
                lines.push(Line::from(vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(chunk, Style::default().fg(GAUGE_FG).italic()),
                ]));
            }
            focus = row_start..lines.len();
        }
    }
    (lines, focus)
}

pub(super) fn draw_podcast_editor(frame: &mut Frame, app: &mut App) {
    let (hint_lines, status_height) = hint_bar(app, frame.area().width);

    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(status_height),
    ])
    .split(frame.area());

    let dirty_marker = if app.podcast_editor.dirty { " *" } else { "" };
    let podcast_label = match &app.podcast_editor.target {
        PodcastEditorTarget::Template => "Default Template".to_string(),
        PodcastEditorTarget::Existing(_) => {
            let name = &app.podcast_editor.working_copy.name;
            if name.is_empty() {
                "(unnamed)".to_string()
            } else {
                name.clone()
            }
        }
    };

    let title = Paragraph::new(Line::from(vec![
        Span::styled(" AgentP ", Style::default().fg(TITLE_FG).bold()),
        Span::styled(" > ", Style::default().fg(ORANGE)),
        Span::styled(
            format!("{}{}", podcast_label, dirty_marker),
            Style::default().fg(PINK).bold(),
        ),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(BORDER)),
    );
    frame.render_widget(title, chunks[0]);

    let in_edit = app.podcast_editor.edit_mode == ConfigEditMode::EditingText;
    let selected_fi = app.podcast_editor.list_state.selected().unwrap_or(0);

    let first_field = app.podcast_editor_first_field();
    let body_block = styled_block("Fields");
    let body_area = body_block.inner(chunks[1]);
    let (lines, focus) = podcast_field_lines(
        &app.podcast_editor.working_copy,
        selected_fi,
        in_edit,
        &app.podcast_editor.text_buffer,
        app.podcast_editor.edit_error.as_deref(),
        first_field,
        body_area.width,
    );

    let body = Paragraph::new(lines)
        .scroll((scroll_to_show(focus, body_area.height), 0))
        .block(body_block);
    frame.render_widget(body, chunks[1]);

    if app.podcast_editor.show_confirm_discard {
        render_centered_dialog(
            frame,
            Line::from(vec![
                Span::styled("  Unsaved changes — ", Style::default().fg(TEXT)),
                Span::styled(" s ", Style::default().fg(BG).bg(PINK).bold()),
                Span::styled(" Save  ", Style::default().fg(TEXT_DIM)),
                Span::styled(" d ", Style::default().fg(BG).bg(PINK).bold()),
                Span::styled(" Discard  ", Style::default().fg(TEXT_DIM)),
                Span::styled(" Esc ", Style::default().fg(BG).bg(PINK).bold()),
                Span::styled(" Cancel", Style::default().fg(TEXT_DIM)),
            ]),
            ORANGE,
        );
    }

    let status = Paragraph::new(hint_lines).block(status_bar_block());
    frame.render_widget(status, chunks[2]);
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::app::{PODCAST_FIELD_PLAYBACK_SPEED, test_app_one_podcast};

    fn editor_rows(app: &mut App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("test backend");
        terminal
            .draw(|frame| draw_podcast_editor(frame, app))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn playback_speed_row_shows_the_stepped_speed() {
        let mut app = test_app_one_podcast();
        app.enter_podcast_editor_existing(0);
        app.podcast_editor
            .list_state
            .select(Some(PODCAST_FIELD_PLAYBACK_SPEED));
        app.podcast_editor_step_field(1);

        let rows = editor_rows(&mut app);
        let speed_row = rows
            .iter()
            .find(|row| row.contains("Playback Speed"))
            .expect("the editor lists Playback Speed");

        assert!(speed_row.contains("< 1.05x >"), "{speed_row}");
        assert!(app.podcast_editor.dirty);
    }

    #[test]
    fn every_field_scrolls_into_view_on_a_small_terminal() {
        for (field, ws) in WIZARD_STEPS.iter().enumerate() {
            let mut app = test_app_one_podcast();
            app.enter_podcast_editor_existing(0);
            app.config.podcasts[0].playback_speed = crate::podcast::PlaybackSpeed::MAX;
            app.podcast_editor.working_copy.playback_speed = crate::podcast::PlaybackSpeed::MAX;
            app.podcast_editor.list_state.select(Some(field));
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("test backend");
            terminal
                .draw(|frame| draw_podcast_editor(frame, &mut app))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect()
                })
                .collect();
            let selected = format!("▸ {}", ws.label);
            let row = rows
                .iter()
                .position(|row| row.contains(&selected))
                .unwrap_or_else(|| panic!("{selected} is off screen"));
            assert!(
                rows[row + 1].contains(&ws.hint[..12]),
                "{selected}'s hint is off screen"
            );
        }
    }

    #[test]
    fn field_hints_wrap_inside_the_panel_without_losing_text() {
        for width in [60, 80, 100, 110, 140] {
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).expect("test backend");
            let mut app = test_app_one_podcast();
            app.enter_podcast_editor_existing(0);
            app.podcast_editor
                .list_state
                .select(Some(PODCAST_FIELD_PLAYBACK_SPEED));
            terminal
                .draw(|frame| draw_podcast_editor(frame, &mut app))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let text: String = (0..buffer.area.height)
                .map(|y| {
                    (1..buffer.area.width - 2)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .trim()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(" ");
            let hint = WIZARD_STEPS[PODCAST_FIELD_PLAYBACK_SPEED].hint;

            assert!(
                text.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .contains(&hint.split_whitespace().collect::<Vec<_>>().join(" ")),
                "the hint is cut at width {width}"
            );
        }
    }
}
