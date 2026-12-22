//! Renders the download progress screen with gauge and completed list.

use std::borrow::Cow;

use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Gauge, List, ListItem, Paragraph},
};

use crate::app::{App, CompletedEpisode, DownloadProgress};

use super::theme::*;
use super::widgets::*;

/// Format a single completed episode row with its optional re-encode, tag, or
/// in-progress re-encoding suffix.
fn completed_episode_item(ep: &CompletedEpisode, is_reencoding: bool) -> ListItem<'_> {
    let suffix = match (ep.reencoded.as_deref(), ep.tagged) {
        (Some(label), true) => Cow::Owned(format!("  {label} · tagged")),
        (Some(label), false) => Cow::Owned(format!("  {label}")),
        (None, true) => Cow::Borrowed("  tagged"),
        (None, false) if is_reencoding => Cow::Borrowed("  re-encoding…"),
        (None, false) => Cow::Borrowed(""),
    };
    ListItem::new(Line::from(vec![
        Span::styled("  + ", Style::default().fg(CHECK_ON)),
        Span::styled(ep.name.as_str(), Style::default().fg(TEXT)),
        Span::styled(suffix, Style::default().fg(ACCENT_DIM).italic()),
    ]))
}

/// Wrap the newest warnings and errors that fit within `line_budget` terminal
/// lines, returning them in display order (warnings then errors) alongside the
/// total line height they occupy.
///
/// Walks backwards from the last error to the first warning so off-screen
/// notices are never wrapped. If the newest notice alone wraps taller than
/// `line_budget`, its lines are clipped to fit so it still renders.
fn tail_notice_items(
    progress: &DownloadProgress,
    line_budget: usize,
    notice_width: usize,
) -> (Vec<ListItem<'static>>, usize) {
    if line_budget == 0 {
        return (Vec::new(), 0);
    }

    let notices_rev = progress
        .errors
        .iter()
        .rev()
        .map(|message| (message, ERROR_FG))
        .chain(
            progress
                .warnings
                .iter()
                .rev()
                .map(|message| (message, ORANGE)),
        );

    let mut items = Vec::new();
    let mut used_lines = 0usize;

    for (message, color) in notices_rev {
        let mut wrapped = wrap_words(message, notice_width);
        if used_lines + wrapped.len() > line_budget {
            if items.is_empty() {
                wrapped.truncate(line_budget);
            } else {
                break;
            }
        }
        used_lines += wrapped.len();
        let lines: Vec<Line> = wrapped
            .into_iter()
            .enumerate()
            .map(|(i, segment)| {
                let prefix = if i == 0 { "  ! " } else { "    " };
                Line::from(vec![
                    Span::styled(prefix, Style::default().fg(color).bold()),
                    Span::styled(segment, Style::default().fg(color)),
                ])
            })
            .collect();
        items.push(ListItem::new(Text::from(lines)));
        if used_lines == line_budget {
            break;
        }
    }

    items.reverse();
    (items, used_lines)
}

/// Build only the visible rows for the Completed panel, bounded to
/// `visible_rows` terminal lines.
///
/// When the batch overflows the panel, completed episodes scroll to the tail
/// and notices (warnings, then errors) keep their place after them, also
/// scrolling to the tail if notices alone exceed their share. Whenever both
/// completed episodes and notices are present and the panel has at least two
/// lines, one line is reserved for the newest completed episode so active
/// re-encoding stays visible alongside notices. Building only the on-screen
/// slice keeps per-frame work proportional to the panel height.
fn visible_completed_items(
    progress: &DownloadProgress,
    visible_rows: usize,
    notice_width: usize,
) -> Vec<ListItem<'_>> {
    let min_completed = usize::from(!progress.completed.is_empty() && visible_rows > 1);
    let notice_budget = visible_rows - min_completed;
    let (notice_items, notice_lines) = tail_notice_items(progress, notice_budget, notice_width);

    let completed_budget = visible_rows.saturating_sub(notice_lines);
    let completed_start = progress.completed.len().saturating_sub(completed_budget);

    progress
        .completed
        .iter()
        .enumerate()
        .skip(completed_start)
        .map(|(row, ep)| completed_episode_item(ep, progress.is_reencoding(row)))
        .chain(notice_items)
        .collect()
}

pub(super) fn draw_download_progress(frame: &mut Frame, app: &mut App) {
    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(3),
    ])
    .split(frame.area());

    let (title_text, title_color) = if app.download_progress.finished {
        (
            format!(" Download Complete - {}", app.selected_podcast_name()),
            CHECK_ON,
        )
    } else {
        (
            format!(" Downloading: {}", app.selected_podcast_name()),
            HIGHLIGHT,
        )
    };
    let title = Paragraph::new(Line::styled(
        title_text,
        Style::default().fg(title_color).bold(),
    ))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(BORDER)),
    );
    frame.render_widget(title, chunks[0]);

    let progress = &app.download_progress;
    let ratio = if progress.total > 0 {
        (progress.completed.len() as f64 / progress.total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let gauge_label = if progress.finished {
        format!(
            "{}/{} episodes complete",
            progress.completed.len(),
            progress.total
        )
    } else if progress.waiting_for_quota {
        format!(
            "{}/{}  Waiting for the host's request limit to reset",
            progress.completed.len(),
            progress.total
        )
    } else if progress.rate_limited && progress.active_downloads() > 0 {
        format!(
            "{}/{}  Rate limited by the host, going one at a time",
            progress.completed.len(),
            progress.total
        )
    } else if progress.active_reencodes.len() > 1 {
        format!(
            "{}/{}  Re-encoding {} episodes",
            progress.completed.len(),
            progress.total,
            progress.active_reencodes.len()
        )
    } else if let Some(name) = progress.reencoding_name() {
        format!(
            "{}/{}  Re-encoding: {}",
            progress.current_index, progress.total, name
        )
    } else if progress.active_downloads() > 1 {
        format!(
            "{}/{}  Downloading {} episodes",
            progress.completed.len(),
            progress.total,
            progress.active_downloads()
        )
    } else if !progress.current_episode.is_empty() {
        format!(
            "{}/{}  {}",
            progress.current_index, progress.total, progress.current_episode
        )
    } else {
        "Fetching feed...".to_string()
    };

    let gauge_style = if progress.finished {
        Style::default().fg(CHECK_ON)
    } else {
        Style::default().fg(GAUGE_FG)
    };

    let gauge = Gauge::default()
        .block(styled_block("Progress"))
        .gauge_style(gauge_style)
        .ratio(ratio)
        .label(Span::styled(gauge_label, Style::default().fg(TEXT)));
    frame.render_widget(gauge, chunks[1]);

    let completed_block = styled_block("Completed");
    let visible_rows = usize::from(completed_block.inner(chunks[2]).height);
    let err_text_width = chunks[2].width.saturating_sub(6) as usize;
    let items = visible_completed_items(progress, visible_rows, err_text_width);

    let completed_list = List::new(items).block(completed_block);
    frame.render_widget(completed_list, chunks[2]);

    let mut spans: Vec<Span> = hint_bar_spans(app);
    if spans.is_empty() {
        spans.push(Span::styled(
            "  Downloading... ",
            Style::default()
                .fg(HIGHLIGHT)
                .add_modifier(Modifier::ITALIC),
        ));
    }

    let status = Paragraph::new(Line::from(spans)).block(status_bar_block());
    frame.render_widget(status, chunks[3]);
}

#[cfg(test)]
mod tests {
    use super::super::drawn_rows;
    use super::*;
    use crate::app::test_app_one_podcast;
    use crate::podcast::{AudioEffects, DownloadEvent};

    fn download_rows(app: &mut App, width: u16, height: u16) -> Vec<String> {
        drawn_rows(width, height, |frame| draw_download_progress(frame, app))
    }

    #[test]
    fn overflowing_completed_list_keeps_reencoding_row_and_gauge_visible() {
        let mut app = test_app_one_podcast();
        app.start_download();
        let total = 20;
        for index in 1..=total {
            let name = format!("Episode {index}");
            app.handle_download_event(DownloadEvent::Started {
                episode_name: name.clone(),
                index,
                total,
            });
            app.handle_download_event(DownloadEvent::Completed {
                episode_name: name.clone(),
                index,
            });
            if index < total {
                app.handle_download_event(DownloadEvent::Tagged {
                    episode_name: name,
                    index,
                });
            } else {
                app.handle_download_event(DownloadEvent::Reencoding {
                    episode_name: name,
                    index,
                });
            }
        }

        let rows = download_rows(&mut app, 80, 16);
        let screen = rows.join("\n");

        assert!(
            rows.iter()
                .any(|row| row.contains("20/20") && row.contains("Re-encoding: Episode 20")),
            "expected gauge to show active re-encoding:\n{screen}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("+ Episode 20") && row.contains("re-encoding…")),
            "expected newest re-encoding row to be visible:\n{screen}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("+ Episode 1 ")),
            "expected oldest completed rows to scroll out of view:\n{screen}"
        );
    }

    #[test]
    fn gauge_says_when_the_host_is_rate_limiting() {
        let mut app = test_app_one_podcast();
        app.start_download();
        for index in 1..=3 {
            app.handle_download_event(DownloadEvent::Started {
                episode_name: format!("Episode {index}"),
                index,
                total: 5,
            });
        }
        app.handle_download_event(DownloadEvent::RateLimited {
            wait: std::time::Duration::from_secs(30),
        });

        let screen = download_rows(&mut app, 80, 16).join("\n");
        assert!(
            screen.contains("0/5  Rate limited by the host, going one at a time"),
            "expected the gauge to explain the wait:\n{screen}"
        );

        app.handle_download_event(DownloadEvent::QuotaReached {
            wait: std::time::Duration::from_secs(9),
        });
        let screen = download_rows(&mut app, 80, 16).join("\n");
        assert!(
            screen.contains("Waiting for the host's request limit"),
            "{screen}"
        );
        app.handle_download_event(DownloadEvent::QuotaReset);
        app.handle_download_event(DownloadEvent::Completed {
            episode_name: "Episode 1".into(),
            index: 1,
        });
        app.handle_download_event(DownloadEvent::Reencoding {
            episode_name: "Episode 1".into(),
            index: 1,
        });
        let screen = download_rows(&mut app, 80, 16).join("\n");
        assert!(screen.contains("going one at a time"), "{screen}");
    }

    #[test]
    fn notices_stay_visible_after_overflowing_completed_rows() {
        let mut app = test_app_one_podcast();
        app.start_download();
        let total = 15;
        for index in 1..=total {
            let name = format!("Episode {index}");
            app.handle_download_event(DownloadEvent::Started {
                episode_name: name.clone(),
                index,
                total,
            });
            app.handle_download_event(DownloadEvent::Completed {
                episode_name: name.clone(),
                index,
            });
            if index == total {
                app.handle_download_event(DownloadEvent::Warning {
                    message: "ffmpeg warning on earlier episode".into(),
                });
                app.handle_download_event(DownloadEvent::Error {
                    message: "skipped missing episode".into(),
                    active_index: None,
                });
                app.handle_download_event(DownloadEvent::Reencoding {
                    episode_name: name,
                    index,
                });
            }
        }

        let rows = download_rows(&mut app, 80, 16);
        let screen = rows.join("\n");
        let reencoding_y = rows
            .iter()
            .position(|row| row.contains("+ Episode 15") && row.contains("re-encoding…"))
            .unwrap_or_else(|| panic!("re-encoding row missing:\n{screen}"));
        let warning_y = rows
            .iter()
            .position(|row| row.contains("! ffmpeg warning on earlier episode"))
            .unwrap_or_else(|| panic!("warning missing:\n{screen}"));
        let error_y = rows
            .iter()
            .position(|row| row.contains("! skipped missing episode"))
            .unwrap_or_else(|| panic!("error missing:\n{screen}"));

        assert!(reencoding_y < warning_y && warning_y < error_y, "{screen}");
    }

    #[test]
    fn row_suffixes_render_all_states_unchanged() {
        let mut app = test_app_one_podcast();
        app.start_download();
        for event in [
            DownloadEvent::Completed {
                episode_name: "Plain".into(),
                index: 1,
            },
            DownloadEvent::Completed {
                episode_name: "TaggedOnly".into(),
                index: 2,
            },
            DownloadEvent::Tagged {
                episode_name: "TaggedOnly".into(),
                index: 2,
            },
            DownloadEvent::Completed {
                episode_name: "ConvertedOnly".into(),
                index: 3,
            },
            DownloadEvent::Converted {
                episode_name: "ConvertedOnly".into(),
                index: 3,
                effects: AudioEffects::default(),
            },
            DownloadEvent::Completed {
                episode_name: "Both".into(),
                index: 4,
            },
            DownloadEvent::Converted {
                episode_name: "Both".into(),
                index: 4,
                effects: AudioEffects::default(),
            },
            DownloadEvent::Tagged {
                episode_name: "Both".into(),
                index: 4,
            },
            DownloadEvent::Completed {
                episode_name: "Active".into(),
                index: 5,
            },
            DownloadEvent::Reencoding {
                episode_name: "Active".into(),
                index: 5,
            },
        ] {
            app.handle_download_event(event);
        }

        let rows = download_rows(&mut app, 80, 20);
        let screen = rows.join("\n");
        let label = AudioEffects::default().reencode_label();

        assert!(
            rows.iter()
                .any(|row| row.trim_end_matches([' ', '│']).ends_with("+ Plain")),
            "{screen}"
        );
        assert!(
            rows.iter().any(|row| row.contains("+ TaggedOnly  tagged")),
            "{screen}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains(&format!("+ ConvertedOnly  {label}"))
                    && !row.contains("· tagged")),
            "{screen}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains(&format!("+ Both  {label} · tagged"))),
            "{screen}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("+ Active  re-encoding…")),
            "{screen}"
        );
    }

    #[test]
    fn visible_items_only_build_the_on_screen_slice() {
        let mut progress = DownloadProgress::new();
        for index in 1..=200 {
            progress.completed.push(CompletedEpisode {
                name: format!("Episode {index}"),
                reencoded: Some("MP3".into()),
                tagged: true,
            });
        }
        for index in 1..=50 {
            progress.warnings.push(format!("Warning {index}"));
        }

        let items = visible_completed_items(&progress, 5, 70);
        assert_eq!(items.len(), 5);
    }

    #[test]
    fn multi_episode_gauge_labels_reflect_concurrent_downloads_and_reencodes() {
        let mut app = test_app_one_podcast();
        app.start_download();
        app.handle_download_event(DownloadEvent::Started {
            episode_name: "Ep 2".into(),
            index: 2,
            total: 3,
        });
        app.handle_download_event(DownloadEvent::Started {
            episode_name: "Ep 1".into(),
            index: 1,
            total: 3,
        });

        let downloading_screen = download_rows(&mut app, 80, 14).join("\n");
        assert!(
            downloading_screen.contains("0/3  Downloading 2 episodes"),
            "{downloading_screen}"
        );
        assert!(
            !downloading_screen.contains("Downloading 2 episodes ("),
            "{downloading_screen}"
        );

        app.handle_download_event(DownloadEvent::Completed {
            episode_name: "Ep 1".into(),
            index: 1,
        });
        app.handle_download_event(DownloadEvent::Reencoding {
            episode_name: "Ep 1".into(),
            index: 1,
        });
        let one_reencode_screen = download_rows(&mut app, 80, 14).join("\n");
        assert!(
            one_reencode_screen.contains("2/3  Re-encoding: Ep 1"),
            "{one_reencode_screen}"
        );

        app.handle_download_event(DownloadEvent::Completed {
            episode_name: "Ep 2".into(),
            index: 2,
        });
        app.handle_download_event(DownloadEvent::Reencoding {
            episode_name: "Ep 2".into(),
            index: 2,
        });
        let two_reencodes_screen = download_rows(&mut app, 80, 14).join("\n");
        assert!(
            two_reencodes_screen.contains("2/3  Re-encoding 2 episodes"),
            "{two_reencodes_screen}"
        );
    }
}
