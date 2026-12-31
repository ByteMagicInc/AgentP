# Changelog

All notable changes to this project will be documented in this file.

<!-- next-header -->

## [Unreleased]

### Fixed

- CLI commands no longer crash when the program reading their output stops early, as in `agentp config show | head -1`. A download or a settings change now finishes.

## [0.5.3] - 2026-12-31

### Added

- The podcast list can show the podcast with the newest episode first, and opens that way. Press `s` to switch between latest first and your manual order, or set **Podcast Sort** in the config menu, `podcast_sort` in `config.json`, or `agentp config set --podcast-sort`. Your saved order and the podcast numbers do not change.

### Changed

- New podcasts download 1 episode at a time by default, down from 3. Existing podcasts, and a saved **New Podcast Defaults** template, keep their setting.
- The podcast and episode lists show dates from the last 30 days as `Today`, `Yesterday`, `5 days ago` or `3 weeks ago`.
- When you add a podcast, **Use metadata from RSS feed** is now the first choice and starts highlighted, and is no longer marked experimental. `1` now picks it and `2` picks **Manual**; the arrow keys and `Enter` work too.
- `Shift+↑` / `Shift+↓` reorder podcasts only in manual order.

## [0.5.2] - 2026-12-22

### Added

- **Simultaneous Downloads**, a per-podcast setting from 1 to 30 for how many episodes download at the same time. It is in the podcast editor, the add-podcast wizard and **New Podcast Defaults**, and on the CLI as `--simultaneous-downloads` (`--default-simultaneous-downloads` for `config set`). `podcast show` and `config show` print it.
- AgentP follows the request quota a host announces in `RateLimit` or `X-RateLimit` headers: once it is used up, new requests hold until it resets. A quota that resets more than 5 minutes later is ignored.

### Changed

- AgentP downloads up to 3 episodes at once by default, down from 6.

### Fixed

- Downloads recover when a podcast host rate limits them (HTTP 429, or 503 with a `Retry-After`). The whole batch waits as long as the host's `Retry-After` asks, up to 5 minutes, then continues one episode at a time. Before, each episode retried on its own after at most 10 seconds while the others kept sending requests. If the host asks for a longer wait, AgentP stops sending requests and says when to try again.
- The download screen and `agentp download` say when the host is rate limiting.

## [0.5.1] - 2026-12-17

### Changed

- AgentP reuses HTTP connections and accepts gzip, Brotli, and deflate compression. It parses RSS feeds as they arrive. Latest-episode checks stop after the first item, and metadata checks stop once AgentP finds both the channel title and an `<itunes:author>` or reaches the end of the channel.
- AgentP downloads up to 6 episodes at once and streams audio to disk. It can update MP3 ID3 tags as it writes the file.
- AgentP runs up to 12 ffmpeg jobs in parallel, leaving at least one CPU core free when possible. Each job applies tag and artwork settings as it re-encodes the audio.
- Downloads reuse the feed already loaded for episode selection. The TUI caches episode lists for 5 minutes. Press `r` on the podcast list to refresh them sooner.
- Episode search checks numbers and dates before text, prepares substring matchers once per query, and reuses formatted dates.
- The TUI waits for input, background events, or animation frames between redraws.

### Fixed

- AgentP rejects non-2xx audio responses so it no longer saves error pages as episodes. It retries HTTP 429 and 503 responses up to twice.
- Temporary files now use short, unique names such as `.agentp-<pid>-<n>.dl.part` and `.agentp-<pid>-<n>.mp3.part`. Long titles and titles with multibyte characters no longer make temporary filenames too long. AgentP removes these files when you cancel.
- ffmpeg removes chapter markers when both `overwrite_tags` and `remove_existing_tags` are on.
- AgentP reads RSS 1.0 (RDF) feeds with items after `</channel>`.
- Case-insensitive episode searches match Greek final sigma.
- The TUI ignores late feed responses after you switch podcasts.

## [0.5.0] - 2026-12-16

### Added

- **Playback Speed**, a per-podcast setting from 0.5x to 3.0x, 1.0x by default. Episodes are re-encoded to MP3 at that speed with ffmpeg, keeping the voice's pitch. The arrow keys step by 0.05x, and in the podcast editor `Enter` types an exact speed such as `1.37`. At 1.0x episodes are left untouched.
- **Trim Silences**, off by default: pauses longer than about 0.6 seconds are shortened to about 0.6 seconds.
- **Level Volume**, off by default: evens out loud and quiet stretches.
- **Mark Speed**, off by default: adds the speed to the end of the file name and the title tag, such as `Episode (1.5x)`. It is shown only while the speed is not 1.0x.
- All four are in the podcast editor, the add-podcast wizard and **New Podcast Defaults**, and on the CLI as `--playback-speed`, `--trim-silences`, `--level-volume` and `--mark-speed` (`--default-…` for `config set`). `podcast show` and `config show` print them. Every effect is applied in one ffmpeg pass, which takes about 30 seconds per hour of audio.
- The download screen shows `re-encoding…` on an episode while ffmpeg works on it, and `agentp download` prints `Re-encoding: <episode>`.
- The podcast editor and the add-podcast wizard scroll, so every field stays reachable in an 80x24 terminal.

### Changed

- When the speed or Trim Silences changes an episode's timing, its chapters and ID3 length (`TLEN`) are dropped, because they would no longer match the audio. Cover art is kept.
- The warning for a missing ffmpeg names every setting in use that needs it. The original file is kept, and `agentp download` still exits 0.

## [0.4.0] - 2026-11-10

### Added

- **An agent skill** for coding agents such as Claude Code and Codex: it finds a podcast's feed, adds the podcast or downloads from it once, finds an episode by topic, date or number, and downloads it. Install it with `npx skills add ByteMagicInc/AgentP --skill agentp -g`, or save the copy that matches your version with `agentp skill`.
- Episode search understands dates and ranges, written month first or year first: `11/2/2026`, `2026-11-02`, a month (`2026-11`), a day in any year (`11/2`), and `since:`, `until:`, `after:` and `before:` with a date, a month, a year, `today`, `yesterday` or `30d`/`2w`/`6m`/`1y`. It also takes `"phrases"`, `-exclusions`, and `#500` or `#100-120` episode numbers, and underlines the matching words in each title.
- `agentp podcast episodes --search QUERY` filters episodes with the same terms as the TUI search; `--limit` caps the matches.
- **Convert To MP3**, an optional per-podcast setting, off by default. When it is on, episodes a feed serves as M4A, AAC, Ogg, FLAC, or WAV are re-encoded to MP3 with ffmpeg and tagged like any other MP3. Turn it on in the podcast editor, in the add-podcast wizard, in **New Podcast Defaults**, or with `--convert-to-mp3 true`. It needs ffmpeg on `PATH`: the TUI shows a warning beside the setting, and `podcast add`/`podcast edit` print one, while ffmpeg is missing. Without ffmpeg, or when a conversion fails, the original file is kept and the download log shows a warning. Files AgentP cannot identify are never passed to ffmpeg, and ffmpeg runs with the input format fixed and local-file access only.
- `agentp config show` reports whether ffmpeg was found. The Homebrew formula and Scoop manifest recommend ffmpeg after install without installing it.

### Fixed

- Search matched the feed's raw date string instead of the date the list shows, so a date typed as shown found nothing and short numbers such as `06` matched every episode.
- `Esc` in the search bar puts back the filter it opened with, and changing the sort order keeps the cursor on its episode.
- Episodes a feed serves as AAC audio (`.m4a`, `audio/mp4`) were left unplayable, because tagging wrote an MP3 ID3 tag in front of the MP4 data. They are now tagged with MP4 metadata and stay valid, or converted to MP3 when **Convert To MP3** is on. Raw AAC and other formats that are not converted are saved untagged, with a notice when tagging or image removal is on.
- With **Rename Files** on, the file takes its extension from the enclosure URL when it matches the detected audio format, falling back to that format's default (`.mp3`, `.m4a`, `.aac`, `.ogg`, `.flac`, or `.wav`), instead of always ending in `.mp3`.
- A download whose first bytes are neither an ID3 tag nor a recognised audio header is now saved untagged with a warning, where it used to get an ID3 tag regardless.
- Raw AAC and FLAC files that start with an ID3 tag were treated as MP3: saved as `.mp3`, given an ID3 tag, and never converted. AgentP now looks past the tag, so they get their real extension and **Convert To MP3** converts them. With conversion off they are saved untagged.
- A conversion that runs longer than 20 minutes is stopped, so one bad file cannot stall the rest of a download. The original is kept, with a warning.
- When a conversion and its retry without video both fail, the warning gives both of ffmpeg's errors rather than only the retry's.
- A download keeps its URL's file extension only when it is an audio extension matching the downloaded format; otherwise an audio extension is added, so a feed cannot have AgentP save an episode as, say, an `.exe`.

## [0.3.0] - 2026-11-02

### Added

- Search the episode list by title, description, or publish date with `/`; every word must match, `Enter` keeps the filter and `Esc` clears it.
- Jump to an episode by its number with `#` or by typing a digit on the episode list; each row now starts with that number.
- Both actions are also in the command palette once a podcast's episodes have loaded.
- When Prepopulate from feed fails, the add-podcast dialog now says why instead of failing silently.

### Changed

- Feed errors now tell apart an unreachable feed, an HTTP error, a response that is not a valid RSS feed, and a content filter or proxy that redirected the request to a block page.
- With a search active, `a` toggles only the episodes shown, and `Esc` clears the search before leaving the list.
- Filter and proxy error messages leave out the URL's query string, which can carry access tokens.
- Long URLs in error messages wrap instead of being cut off.
- Dependency updates, including tokio 1.54.1 and arboard 3.7.0, and clipboard-win 5.4.3 in place of a release that was yanked.

### Fixed

- The README and contributor docs had episode numbering backwards: number 1 is the feed's last item, usually the oldest episode, and the newest has the highest number.

## [0.2.0] - 2026-10-21

### Added

- About screen with version and build info (git SHA, platform, build profile) and links to the repository and issue tracker; reachable from the config menu and the command palette.
- Report issues and star the repository from inside the app: palette entries on every screen, a Report Issue row on the config menu, and issue pages prefilled with build information.
- Copy the version and build information to the clipboard from the About screen.

### Changed

- Podcast and episode lists render only the rows that fit on screen, cutting redraw cost by about 65% and keeping large feeds light on CPU while idle.
- CI now runs as part of tagged releases (or on demand) and gates every release build.

## [0.1.0] - 2026-09-18

Initial public release of AgentP, a podcast downloader with an interactive terminal interface and a scriptable CLI.

### Added

- Browse RSS podcast feeds, preview the latest episode, and select episodes for download in a Dracula-themed terminal interface.
- Add podcasts manually or prepopulate their name, album, and artist from feed metadata; edit, reorder, and delete podcasts from the library.
- Download selected episodes, the latest or oldest episodes, or an entire feed through the CLI, using podcast names or 1-based indices.
- Customize ID3 title, album, artist, and album-artist tags; remove existing tags or artwork; rename files and add zero-padded episode-number prefixes.
- Organize downloads into per-podcast folders with a configurable download location and reusable defaults for new podcasts.
- Override the audio-download User-Agent per podcast for hosts that reject the default client.
- Search actions through the command palette, navigate lists with keyboard shortcuts, and paste into text fields from the clipboard.
- Choose TUI or CLI as the default mode and select a joined or ASCII banner for terminal compatibility.
- Save configuration as JSON, seed new installations with demo podcasts, and accept legacy podcast option names.
- Provide release archives for Linux (x86_64 GNU, x86_64 musl, and ARM64), macOS (Intel and Apple Silicon), and Windows (x86_64), with Cargo, Homebrew, and Scoop distribution workflows.
