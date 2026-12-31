//! Runs each CLI subcommand. `resolve_podcast` turns a `--podcast` selector into
//! an index, trying an exact case-insensitive name before a 1-based number.

use anyhow::{Result, bail};
use tokio::sync::mpsc;

use crate::podcast::{
    Config, DownloadEvent, EpisodeInfo, EpisodeQuery, Podcast, config_dir, config_path,
    download_selected_episodes, download_selected_episodes_with_targets, fetch_feed,
    fetch_feed_metadata, get_last_podcast_name, load_config, sanitize_filename, save_config,
};

use super::args::*;

fn resolve_podcast(config: &Config, selector: &str) -> Result<usize> {
    let lower = selector.to_lowercase();
    if let Some(i) = config
        .podcasts
        .iter()
        .position(|p| p.name.to_lowercase() == lower)
    {
        return Ok(i);
    }
    if let Ok(n) = selector.parse::<usize>() {
        if n == 0 || n > config.podcasts.len() {
            bail!(
                "Podcast index {} is out of range (1–{})",
                n,
                config.podcasts.len()
            );
        }
        return Ok(n - 1);
    }
    bail!("No podcast found with name \"{}\"", selector)
}

fn bool_label(v: bool) -> &'static str {
    if v { "on" } else { "off" }
}

pub async fn run(command: Command) -> Result<()> {
    match command {
        Command::Podcast { command } => run_podcast(command).await,
        Command::Download(args) => run_download(args).await,
        Command::Config { command } => run_config(command),
        Command::Open { command } => run_open(command),
        Command::Skill => {
            print!("{}", AGENT_SKILL);
            Ok(())
        }
    }
}

/// The agent skill shipped in `skills/agentp/`, embedded so `agentp skill` prints the
/// copy that matches this binary's flags.
const AGENT_SKILL: &str = include_str!("../../skills/agentp/SKILL.md");

async fn run_podcast(command: PodcastCommand) -> Result<()> {
    match command {
        PodcastCommand::List(args) => podcast_list(args).await,
        PodcastCommand::Show(args) => podcast_show(args).await,
        PodcastCommand::Episodes(args) => podcast_episodes(args).await,
        PodcastCommand::Add(args) => podcast_add(args).await,
        PodcastCommand::Edit(args) => podcast_edit(args),
        PodcastCommand::Delete(args) => podcast_delete(args),
    }
}

async fn podcast_list(args: ListPodcastArgs) -> Result<()> {
    let (config, _) = load_config()?;
    if config.podcasts.is_empty() {
        println!("No podcasts configured.");
        return Ok(());
    }
    if args.no_fetch {
        for (i, podcast) in config.podcasts.iter().enumerate() {
            println!("{}. {}", i + 1, podcast.name);
        }
        return Ok(());
    }
    let mut set = tokio::task::JoinSet::new();
    for (i, podcast) in config.podcasts.iter().enumerate() {
        let p = podcast.clone();
        set.spawn(async move {
            let latest = match get_last_podcast_name(&p).await {
                Ok((title, date)) => {
                    let date_str = date.unwrap_or_default();
                    if date_str.is_empty() {
                        title
                    } else {
                        format!("{} ({})", title, date_str)
                    }
                }
                Err(_) => "(could not fetch latest)".to_string(),
            };
            (i, p.name, latest)
        });
    }
    let mut results = set.join_all().await;
    results.sort_by_key(|(i, _, _)| *i);
    for (i, name, latest) in results {
        println!("{}. {} — {}", i + 1, name, latest);
    }
    Ok(())
}

async fn podcast_show(args: ShowPodcastArgs) -> Result<()> {
    let (config, _) = load_config()?;
    let idx = resolve_podcast(&config, &args.podcast)?;
    let p = &config.podcasts[idx];

    println!("Name:                  {}", p.name);
    println!("Feed URL:              {}", p.feed_url);
    println!("Album name:            {}", p.effective_album_name());
    if !p.artist.is_empty() {
        println!("Artist:                {}", p.artist);
    }
    println!("Write tags:            {}", bool_label(p.overwrite_tags));
    println!(
        "Remove existing tags:  {}",
        bool_label(p.remove_existing_tags)
    );
    println!("Remove images:         {}", bool_label(p.remove_images));
    println!(
        "Write album tag:       {}",
        bool_label(p.overwrite_album_name)
    );
    println!("Write artist tag:      {}", bool_label(p.overwrite_artist));
    println!("Write title tag:       {}", bool_label(p.overwrite_title));
    println!(
        "Rename files:          {}",
        bool_label(p.overwrite_file_name)
    );
    println!("Convert to MP3:        {}", bool_label(p.convert_to_mp3));
    println!(
        "Append number:         {}",
        bool_label(p.append_number_to_title)
    );
    println!("Leading zeros:         {}", p.leading_zeros_amount);
    println!("Playback speed:        {}", p.playback_speed);
    println!("Trim silences:         {}", bool_label(p.trim_silences));
    println!("Level volume:          {}", bool_label(p.level_volume));
    println!("Mark speed:            {}", bool_label(p.mark_speed));
    println!("Simultaneous downloads: {}", p.simultaneous_downloads);

    let folder = std::path::Path::new(&config.download_dir_location).join(p.effective_album_name());
    println!("Download folder:       {}", folder.display());

    match get_last_podcast_name(p).await {
        Ok((title, date)) => {
            let date_str = date.unwrap_or_default();
            if date_str.is_empty() {
                println!("Latest episode:        {}", title);
            } else {
                println!("Latest episode:        {} ({})", title, date_str);
            }
        }
        Err(_) => println!("Latest episode:        (could not fetch)"),
    }

    Ok(())
}

/// The episodes `search` matches, in feed order; every episode when there is
/// no search. A range term that is not a date is an error here, where the TUI
/// would only hint, because a script cannot see the hint.
fn search_episodes<'a>(
    episodes: &'a [EpisodeInfo],
    search: Option<&str>,
) -> Result<Vec<&'a EpisodeInfo>> {
    let Some(search) = search else {
        return Ok(episodes.iter().collect());
    };
    let query = EpisodeQuery::parse(search);
    if let Some(notice) = query.notice() {
        bail!("Invalid --search: {notice}");
    }
    Ok(episodes
        .iter()
        .filter(|episode| query.matches_episode(episode))
        .collect())
}

async fn podcast_episodes(args: EpisodesArgs) -> Result<()> {
    let (config, _) = load_config()?;
    let idx = resolve_podcast(&config, &args.podcast)?;
    let podcast = &config.podcasts[idx];
    let fetched = fetch_feed(&podcast.feed_url, args.search.is_some()).await?;
    let episodes = fetched.episodes;
    if episodes.is_empty() {
        println!("No episodes found for \"{}\".", podcast.name);
        return Ok(());
    }
    let matching = search_episodes(&episodes, args.search.as_deref())?;
    if matching.is_empty() {
        println!(
            "No episodes of \"{}\" match \"{}\".",
            podcast.name,
            args.search.as_deref().unwrap_or_default()
        );
        return Ok(());
    }
    let show = &matching[..args.limit.unwrap_or(matching.len()).min(matching.len())];
    let counted = match &args.search {
        Some(query) => format!(
            "{} of {} episodes match \"{query}\"",
            matching.len(),
            episodes.len()
        ),
        None => format!("{} episodes", episodes.len()),
    };
    println!(
        "{counted} for \"{}\"{}:",
        podcast.name,
        if args.limit.is_some() {
            format!(" (showing {})", show.len())
        } else {
            String::new()
        }
    );
    for ep in show {
        let date = ep.pub_date.as_deref().unwrap_or("");
        println!("{:>4}  {}  {}", ep.feed_index, date, ep.title);
    }
    Ok(())
}

fn apply_podcast_fields(podcast: &mut Podcast, fields: PodcastFieldArgs) {
    if let Some(v) = fields.album_name {
        podcast.album_name = v;
    }
    if let Some(v) = fields.artist {
        podcast.artist = v;
    }
    if let Some(v) = fields.user_agent {
        podcast.user_agent = v;
    }
    if let Some(v) = fields.overwrite_tags {
        podcast.overwrite_tags = v;
    }
    if let Some(v) = fields.remove_existing_tags {
        podcast.remove_existing_tags = v;
    }
    if let Some(v) = fields.remove_images {
        podcast.remove_images = v;
    }
    if let Some(v) = fields.overwrite_album_name {
        podcast.overwrite_album_name = v;
    }
    if let Some(v) = fields.overwrite_artist {
        podcast.overwrite_artist = v;
    }
    if let Some(v) = fields.overwrite_file_name {
        podcast.overwrite_file_name = v;
    }
    if let Some(v) = fields.convert_to_mp3 {
        podcast.convert_to_mp3 = v;
    }
    if let Some(v) = fields.overwrite_title {
        podcast.overwrite_title = v;
    }
    if let Some(v) = fields.append_number_to_title {
        podcast.append_number_to_title = v;
    }
    if let Some(v) = fields.leading_zeros_amount {
        podcast.leading_zeros_amount = v;
    }
    if let Some(v) = fields.playback_speed {
        podcast.playback_speed = v;
    }
    if let Some(v) = fields.trim_silences {
        podcast.trim_silences = v;
    }
    if let Some(v) = fields.level_volume {
        podcast.level_volume = v;
    }
    if let Some(v) = fields.mark_speed {
        podcast.mark_speed = v;
    }
    if let Some(v) = fields.simultaneous_downloads {
        podcast.simultaneous_downloads = v;
    }
}

async fn podcast_add(args: AddPodcastArgs) -> Result<()> {
    let (mut config, _) = load_config()?;
    let mut podcast = config.default_podcast.clone();
    podcast.feed_url = args.feed_url.clone();

    if args.from_feed {
        let meta = fetch_feed_metadata(&args.feed_url).await?;
        podcast.name = args.name.unwrap_or_else(|| meta.title.clone());
        if podcast.album_name.is_empty() {
            podcast.album_name = sanitize_filename(&meta.title);
        }
        if podcast.artist.is_empty() && !meta.author.is_empty() {
            podcast.artist = meta.author;
        }
    } else {
        let Some(name) = args.name else {
            bail!("--name is required unless --from-feed is specified");
        };
        podcast.name = name;
    }

    apply_podcast_fields(&mut podcast, args.fields);
    let name = podcast.name.clone();
    config.podcasts.push(podcast);
    save_config(&config)?;
    println!("Added podcast \"{}\".", name);
    warn_if_settings_lack_ffmpeg(config.podcasts.last().expect("just pushed"));
    Ok(())
}

fn podcast_edit(args: EditPodcastArgs) -> Result<()> {
    let (mut config, _) = load_config()?;
    let idx = resolve_podcast(&config, &args.podcast)?;
    let podcast = &mut config.podcasts[idx];
    if let Some(v) = args.name {
        podcast.name = v;
    }
    if let Some(v) = args.feed_url {
        podcast.feed_url = v;
    }
    apply_podcast_fields(podcast, args.fields);
    save_config(&config)?;
    println!("Updated podcast \"{}\".", config.podcasts[idx].name);
    warn_if_settings_lack_ffmpeg(&config.podcasts[idx]);
    Ok(())
}

/// Tells the user, without failing, that a setting needing `ffmpeg` is on but
/// `ffmpeg` cannot run.
fn warn_if_settings_lack_ffmpeg(podcast: &Podcast) {
    if !podcast.uses_ffmpeg() || crate::podcast::ffmpeg::probe() {
        return;
    }
    if podcast.convert_to_mp3 {
        eprintln!(
            "Warning: Convert To MP3 is on, but ffmpeg was not found on PATH. Episodes that \
             are not MP3 will be kept in their original format until ffmpeg is installed."
        );
    }
    if !podcast.playback_speed.is_normal() {
        eprintln!(
            "Warning: Playback speed is {}, but ffmpeg was not found on PATH. Episodes will \
             be kept at their original speed until ffmpeg is installed.",
            podcast.playback_speed
        );
    }
    if podcast.trim_silences {
        eprintln!(
            "Warning: Trim Silences is on, but ffmpeg was not found on PATH. Silences will \
             stay untrimmed until ffmpeg is installed."
        );
    }
    if podcast.level_volume {
        eprintln!(
            "Warning: Level Volume is on, but ffmpeg was not found on PATH. The volume will \
             stay as recorded until ffmpeg is installed."
        );
    }
}

/// `text` with its first letter in upper case, for a label that starts a line.
fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn podcast_delete(args: DeletePodcastArgs) -> Result<()> {
    let (mut config, _) = load_config()?;
    let idx = resolve_podcast(&config, &args.podcast)?;
    let name = config.podcasts[idx].name.clone();
    config.podcasts.remove(idx);
    save_config(&config)?;
    println!("Deleted podcast \"{}\".", name);
    Ok(())
}

async fn run_download(args: DownloadArgs) -> Result<()> {
    let (config, _) = load_config()?;
    let idx = resolve_podcast(&config, &args.podcast)?;
    let podcast = &config.podcasts[idx];
    let dir = config.download_dir_location.clone();

    let (episodes, prefetched_targets) = if let Some(indices) = args.episodes {
        (indices, None)
    } else if args.latest.is_some() || args.oldest.is_some() || args.all {
        let fetched = fetch_feed(&podcast.feed_url, false).await?;
        let feed_episodes = fetched.episodes;
        if feed_episodes.is_empty() {
            bail!("No episodes found for \"{}\"", podcast.name);
        }
        let total = feed_episodes.len();
        let selected = if args.all {
            feed_episodes.iter().map(|ep| ep.feed_index).collect()
        } else if let Some(n) = args.latest {
            feed_episodes
                .iter()
                .take(n.min(total))
                .map(|ep| ep.feed_index)
                .collect()
        } else if let Some(n) = args.oldest {
            feed_episodes
                .iter()
                .rev()
                .take(n.min(total))
                .map(|ep| ep.feed_index)
                .collect()
        } else {
            vec![]
        };
        (selected, Some(fetched.targets))
    } else {
        bail!("Specify episodes with --episodes, --latest, --oldest, or --all");
    };

    if episodes.is_empty() {
        println!("No episodes to download.");
        return Ok(());
    }

    println!(
        "Downloading {} episode(s) from \"{}\"...",
        episodes.len(),
        podcast.name
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let podcast_clone = podcast.clone();

    tokio::spawn(async move {
        let result = match prefetched_targets {
            Some(targets) => {
                download_selected_episodes_with_targets(
                    &dir,
                    &podcast_clone,
                    targets,
                    episodes,
                    tx.clone(),
                )
                .await
            }
            None => download_selected_episodes(&dir, &podcast_clone, episodes, tx.clone()).await,
        };
        if let Err(e) = result {
            let _ = tx.send(DownloadEvent::Error {
                message: e.to_string(),
                active_index: None,
            });
            let _ = tx.send(DownloadEvent::Finished);
        }
    });

    let mut had_error = false;
    while let Some(event) = rx.recv().await {
        match event {
            DownloadEvent::Started {
                episode_name,
                index,
                total,
            } => {
                println!("[{}/{}] Downloading: {}", index, total, episode_name);
            }
            DownloadEvent::Completed { episode_name, .. } => {
                println!("  Downloaded: {}", episode_name);
            }
            DownloadEvent::Reencoding { episode_name, .. } => {
                println!("  Re-encoding: {}", episode_name);
            }
            DownloadEvent::Converted {
                episode_name,
                effects,
                ..
            } => {
                println!(
                    "  {}: {}",
                    capitalize_first(&effects.reencode_label()),
                    episode_name
                );
            }
            DownloadEvent::ReencodeEnded { .. } => {}
            DownloadEvent::Tagged { episode_name, .. } => {
                println!("  Tagged: {}", episode_name);
            }
            DownloadEvent::RateLimited { wait } => {
                println!(
                    "  Rate limited by the host: waiting {}s, then downloading one at a time",
                    wait.as_secs_f64().ceil()
                );
            }
            DownloadEvent::QuotaReached { wait } => {
                println!(
                    "  Host's request limit reached: waiting {}s for it to reset",
                    wait.as_secs_f64().ceil()
                );
            }
            DownloadEvent::QuotaReset => {}
            DownloadEvent::Warning { message } => {
                eprintln!("  Warning: {}", message);
            }
            DownloadEvent::Error { message, .. } => {
                eprintln!("  Error: {}", message);
                had_error = true;
            }
            DownloadEvent::Finished => break,
        }
    }

    if had_error {
        bail!("One or more episodes failed to download");
    }
    println!("Done.");
    Ok(())
}

fn run_config(command: ConfigCommand) -> Result<()> {
    match command {
        ConfigCommand::Show => {
            let (config, _) = load_config()?;
            println!("download_dir:   {}", config.download_dir_location);
            println!("default_mode:   {}", config.default_mode);
            println!("banner_style:   {}", config.banner_style);
            println!("podcast_sort:   {}", config.podcast_sort);
            println!("podcasts:       {}", config.podcasts.len());
            println!();
            println!("Default podcast template:");
            let d = &config.default_podcast;
            println!("  write_tags:            {}", bool_label(d.overwrite_tags));
            println!(
                "  remove_existing_tags:  {}",
                bool_label(d.remove_existing_tags)
            );
            println!("  remove_images:         {}", bool_label(d.remove_images));
            println!(
                "  write_album_tag:       {}",
                bool_label(d.overwrite_album_name)
            );
            println!(
                "  write_artist_tag:      {}",
                bool_label(d.overwrite_artist)
            );
            println!("  write_title_tag:       {}", bool_label(d.overwrite_title));
            println!(
                "  rename_files:          {}",
                bool_label(d.overwrite_file_name)
            );
            println!("  convert_to_mp3:        {}", bool_label(d.convert_to_mp3));
            println!(
                "  append_number:         {}",
                bool_label(d.append_number_to_title)
            );
            println!("  leading_zeros:         {}", d.leading_zeros_amount);
            println!("  playback_speed:        {}", d.playback_speed);
            println!("  trim_silences:         {}", bool_label(d.trim_silences));
            println!("  level_volume:          {}", bool_label(d.level_volume));
            println!("  mark_speed:            {}", bool_label(d.mark_speed));
            println!("  simultaneous_downloads: {}", d.simultaneous_downloads);
            println!();
            println!(
                "ffmpeg:         {}",
                if crate::podcast::ffmpeg::probe() {
                    "found"
                } else {
                    "not found on PATH (needed only for Convert To MP3, Playback Speed, Trim Silences and Level Volume)"
                }
            );
            println!();
            println!("Config files:");
            println!(
                "  config.json:   {}",
                config_path().map_or("(unknown)".into(), |p| p.display().to_string())
            );
            println!(
                "  podcasts.json: {}",
                config_dir()
                    .map(|d| d.join("podcasts.json"))
                    .map_or("(unknown)".into(), |p| p.display().to_string())
            );
            Ok(())
        }
        ConfigCommand::Set(args) => {
            let (mut config, _) = load_config()?;
            if let Some(dir) = args.download_dir {
                config.download_dir_location = dir;
            }
            if let Some(mode) = args.default_mode {
                config.default_mode = mode;
            }
            if let Some(style) = args.banner_style {
                config.banner_style = style;
            }
            if let Some(sort) = args.podcast_sort {
                config.podcast_sort = sort;
            }
            let template_before = config.default_podcast.audio_effects();
            let template = &mut config.default_podcast;
            if let Some(speed) = args.default_playback_speed {
                template.playback_speed = speed;
            }
            if let Some(on) = args.default_trim_silences {
                template.trim_silences = on;
            }
            if let Some(on) = args.default_level_volume {
                template.level_volume = on;
            }
            if let Some(on) = args.default_mark_speed {
                template.mark_speed = on;
            }
            if let Some(count) = args.default_simultaneous_downloads {
                template.simultaneous_downloads = count;
            }
            save_config(&config)?;
            println!("Config updated.");
            if config.default_podcast.audio_effects() != template_before {
                warn_if_settings_lack_ffmpeg(&config.default_podcast);
            }
            Ok(())
        }
        ConfigCommand::Path => {
            let dir = config_dir()?;
            println!("{}", dir.display());
            Ok(())
        }
    }
}

fn run_open(command: OpenCommand) -> Result<()> {
    match command {
        OpenCommand::Downloads { create } => {
            let (config, _) = load_config()?;
            let path = std::path::Path::new(&config.download_dir_location);
            if !path.exists() {
                if create {
                    std::fs::create_dir_all(path)?;
                } else {
                    bail!(
                        "Download folder does not exist: {} — use --create to create it",
                        config.download_dir_location
                    );
                }
            }
            open::that(&config.download_dir_location)?;
            Ok(())
        }
        OpenCommand::Podcast(args) => {
            let (config, _) = load_config()?;
            let idx = resolve_podcast(&config, &args.podcast)?;
            let podcast = &config.podcasts[idx];
            let album = podcast.effective_album_name();
            let folder = std::path::Path::new(&config.download_dir_location).join(album);
            if !folder.exists() {
                if args.create {
                    std::fs::create_dir_all(&folder)?;
                } else {
                    bail!(
                        "Podcast folder does not exist: {} — use --create to create it",
                        folder.display()
                    );
                }
            }
            open::that(&folder)?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_agent_skill_is_the_agentp_skill_file() {
        let front_matter = AGENT_SKILL.lines().take(3).collect::<Vec<_>>();
        assert_eq!(front_matter[0].trim_end(), "---");
        assert_eq!(front_matter[1].trim_end(), "name: agentp");
        assert!(front_matter[2].starts_with("description: "));
    }

    fn episode(title: &str, feed_index: usize, date: &str) -> EpisodeInfo {
        EpisodeInfo {
            title: title.to_string(),
            feed_index,
            pub_date: Some(date.to_string()),
            description: String::new(),
        }
    }

    fn titles(found: &[&EpisodeInfo]) -> Vec<String> {
        found.iter().map(|episode| episode.title.clone()).collect()
    }

    #[test]
    fn search_uses_the_same_grammar_as_the_tui() {
        let episodes = vec![
            episode("Copilot deep dive", 3, "Mon, 02 Nov 2026 09:00:00 +0000"),
            episode("Copilot intro", 2, "Fri, 02 Jan 2026 09:00:00 +0000"),
            episode("Gardening", 1, "Fri, 02 Jan 2026 09:00:00 +0000"),
        ];
        assert_eq!(search_episodes(&episodes, None).unwrap().len(), 3);
        assert_eq!(
            titles(&search_episodes(&episodes, Some("copilot")).unwrap()),
            vec!["Copilot deep dive", "Copilot intro"]
        );
        assert_eq!(
            titles(&search_episodes(&episodes, Some("11/2/2026")).unwrap()),
            vec!["Copilot deep dive"]
        );
        assert_eq!(
            titles(&search_episodes(&episodes, Some("copilot before:2026-06")).unwrap()),
            vec!["Copilot intro"]
        );
    }

    #[test]
    fn phrases_exclusions_and_numbers_reach_the_cli() {
        let episodes = vec![
            episode(
                "GitHub Copilot deep dive",
                3,
                "Mon, 02 Nov 2026 09:00:00 +0000",
            ),
            episode("Copilot on GitHub", 2, "Fri, 02 Jan 2026 09:00:00 +0000"),
            episode("GitHub Copilot intro", 1, "Fri, 02 Jan 2026 09:00:00 +0000"),
        ];
        assert_eq!(
            titles(&search_episodes(&episodes, Some("\"github copilot\" -intro")).unwrap()),
            vec!["GitHub Copilot deep dive"]
        );
        assert_eq!(
            titles(&search_episodes(&episodes, Some("#1-2 -\"on github\"")).unwrap()),
            vec!["GitHub Copilot intro"]
        );
    }

    #[test]
    fn an_unfinished_range_is_an_error_for_scripts() {
        let episodes = vec![episode("A", 1, "Fri, 02 Jan 2026 09:00:00 +0000")];
        let error = search_episodes(&episodes, Some("since:soon")).unwrap_err();
        assert!(error.to_string().contains("since: needs a date"), "{error}");
    }
}
