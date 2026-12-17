//! RSS feed fetching: streaming early-exit for latest episode and channel
//! metadata, plus lean `quick-xml` parsing for full episode lists and download
//! targets without building an intermediate RSS DOM.

use anyhow::{Context, Result, bail};
use memchr::{memchr2, memmem};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use reqwest::StatusCode;

use super::data::{EpisodeInfo, Podcast};

/// Channel-level metadata extracted from an RSS feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedMetadata {
    pub title: String,
    pub author: String,
}

/// Downloadable metadata for one episode extracted from an RSS feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadTarget {
    pub feed_index: usize,
    pub title: Option<String>,
    pub enclosure_url: Option<String>,
}

/// Full episode list alongside the download targets parsed from the same feed,
/// so starting a download needs no second HTTP request.
#[derive(Debug, Clone)]
pub struct FetchedFeed {
    pub episodes: Vec<EpisodeInfo>,
    pub targets: Vec<DownloadTarget>,
}

/// Metadata captured from the HTTP response headers before reading the body.
struct ResponseMeta {
    host: String,
    is_web_page: bool,
    filter_page: bool,
}

impl ResponseMeta {
    fn from_headers(url: &str, host: &str, status: StatusCode, content_type: &str) -> Result<Self> {
        let is_web_page = content_type.starts_with("text/") && !content_type.contains("xml");
        let requested_host = reqwest::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
        let redirected_away = requested_host.is_some_and(|h| h != host.to_ascii_lowercase());
        let filter_page = is_web_page && redirected_away;
        if !status.is_success() {
            if filter_page {
                bail!(
                    "the feed server returned HTTP {status} and a web page - {}",
                    super::http::filter_block_message(host, url)
                );
            }
            bail!("the feed server returned HTTP {status}");
        }
        Ok(Self {
            host: host.to_string(),
            is_web_page,
            filter_page,
        })
    }

    fn invalid_feed_error(&self, url: &str, detail: &str) -> anyhow::Error {
        if self.filter_page {
            anyhow::anyhow!(super::http::filter_block_message(&self.host, url))
        } else if self.is_web_page {
            anyhow::anyhow!("the feed URL returned a web page instead of an RSS feed")
        } else {
            anyhow::anyhow!("the response is not a valid RSS feed: {detail}")
        }
    }
}

async fn send_feed_request(url: &str) -> Result<(reqwest::Response, ResponseMeta)> {
    let response = super::http::client()
        .get(url)
        .send()
        .await
        .context("could not reach the feed")?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let host = response.url().host_str().unwrap_or("unknown").to_string();
    let meta = ResponseMeta::from_headers(url, &host, status, &content_type)?;
    Ok((response, meta))
}

/// Whether `name` matches an RSS element with local name `expected`, ignoring
/// case only where XML allows none (exact ASCII match on local name).
fn is_local_name(raw: &[u8], expected: &[u8]) -> bool {
    let local = match raw.iter().rposition(|&b| b == b':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    };
    local == expected
}

/// Whether `raw` is a non-prefixed element matching `expected`.
fn is_plain_name(raw: &[u8], expected: &[u8]) -> bool {
    raw == expected
}

/// XML namespace prefixes tracked from `xmlns:*` attributes on enclosing RSS
/// elements, defaulting to `itunes` and `content`.
#[derive(Clone)]
struct Namespaces {
    itunes_prefixes: Vec<Vec<u8>>,
    content_prefixes: Vec<Vec<u8>>,
}

impl Default for Namespaces {
    fn default() -> Self {
        Self {
            itunes_prefixes: vec![b"itunes".to_vec()],
            content_prefixes: vec![b"content".to_vec()],
        }
    }
}

impl Namespaces {
    fn record(&mut self, tag: &BytesStart<'_>, reader: &Reader<&[u8]>) {
        for attr in tag.attributes().flatten() {
            let key = attr.key.as_ref();
            let Some(prefix) = key.strip_prefix(b"xmlns:") else {
                continue;
            };
            let Ok(uri) = attr
                .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, reader.decoder())
            else {
                continue;
            };
            self.itunes_prefixes
                .retain(|p| !p.eq_ignore_ascii_case(prefix));
            self.content_prefixes
                .retain(|p| !p.eq_ignore_ascii_case(prefix));
            let lower = uri.to_ascii_lowercase();
            if lower.contains("itunes.com/dtds/podcast") {
                self.itunes_prefixes.push(prefix.to_vec());
            } else if lower.contains("modules/content") {
                self.content_prefixes.push(prefix.to_vec());
            }
        }
    }

    fn with_tag<'a>(
        &'a self,
        tag: &BytesStart<'_>,
        reader: &Reader<&[u8]>,
    ) -> std::borrow::Cow<'a, Self> {
        let has_xmlns = tag
            .attributes()
            .flatten()
            .any(|attr| attr.key.as_ref().starts_with(b"xmlns:"));
        if !has_xmlns {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut scoped = self.clone();
        scoped.record(tag, reader);
        std::borrow::Cow::Owned(scoped)
    }

    fn is_itunes(&self, raw: &[u8], local: &[u8]) -> bool {
        let Some(pos) = raw.iter().position(|&b| b == b':') else {
            return false;
        };
        let prefix = &raw[..pos];
        &raw[pos + 1..] == local
            && self
                .itunes_prefixes
                .iter()
                .any(|p| p.eq_ignore_ascii_case(prefix))
    }

    fn is_content_encoded(&self, raw: &[u8]) -> bool {
        let Some(pos) = raw.iter().position(|&b| b == b':') else {
            return false;
        };
        let prefix = &raw[..pos];
        &raw[pos + 1..] == b"encoded"
            && self
                .content_prefixes
                .iter()
                .any(|p| p.eq_ignore_ascii_case(prefix))
    }
}

/// Decode a single general reference (`&amp;`, `&#8217;`, `&#x2014;`, etc.) into
/// `out`. Unknown entity names are preserved verbatim as `&name;`.
fn append_general_ref(raw: &quick_xml::events::BytesRef<'_>, out: &mut String) {
    if let Ok(Some(ch)) = raw.resolve_char_ref() {
        out.push(ch);
        return;
    }
    let name = match raw.decode() {
        Ok(decoded) => decoded,
        Err(_) => String::from_utf8_lossy(raw.as_ref()),
    };
    if let Some(resolved) = quick_xml::escape::resolve_xml_entity(&name) {
        out.push_str(resolved);
    } else if let Some(ch) = decode_named_html_entity(&name) {
        out.push(ch);
    } else {
        out.push('&');
        out.push_str(&name);
        out.push(';');
    }
}

/// Read the trimmed text content of the currently open element, skipping any
/// nested child elements and stopping after its matching closing tag. Returns
/// `Ok(None)` when the element is empty or whitespace-only, matching `rss`.
fn read_element_text(reader: &mut Reader<&[u8]>) -> Result<Option<String>> {
    let mut text = String::new();
    let mut depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(_)) => depth += 1,
            Ok(Event::End(_)) => {
                if depth == 0 {
                    let trimmed = text.trim();
                    return Ok((!trimmed.is_empty()).then(|| trimmed.to_string()));
                }
                depth -= 1;
            }
            Ok(Event::Text(e)) if depth == 0 => match e.decode() {
                Ok(decoded) => text.push_str(&decoded),
                Err(_) => text.push_str(&String::from_utf8_lossy(e.as_ref())),
            },
            Ok(Event::CData(e)) if depth == 0 => match e.decode() {
                Ok(decoded) => text.push_str(&decoded),
                Err(_) => text.push_str(&String::from_utf8_lossy(e.as_ref())),
            },
            Ok(Event::GeneralRef(e)) if depth == 0 => {
                append_general_ref(&e, &mut text);
            }
            Ok(Event::Eof) => bail!("unexpected end of XML while reading element"),
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Advance past the currently open element and all of its descendants without
/// decoding or allocating any text.
fn skip_element(reader: &mut Reader<&[u8]>) -> Result<()> {
    let mut depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(_)) => depth += 1,
            Ok(Event::End(_)) => {
                if depth == 0 {
                    return Ok(());
                }
                depth -= 1;
            }
            Ok(Event::Eof) => bail!("unexpected end of XML while skipping element"),
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Extract the `url` attribute from an `<enclosure ...>` tag.
fn enclosure_url(tag: &BytesStart<'_>, reader: &Reader<&[u8]>) -> Option<String> {
    for attr in tag.attributes().flatten() {
        if attr.key.as_ref() == b"url" {
            let value = attr
                .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, reader.decoder())
                .ok()?;
            return Some(value.into_owned());
        }
    }
    None
}

/// Outcome of scanning a partial or complete RSS buffer for an early-exit query.
enum ScanOutcome<T> {
    Found(T),
    NeedMore,
}

/// Distinguishes a confirmed non-RSS root element (fatal even on a partial
/// buffer) from truncation or malformed XML that may resolve once more chunks
/// arrive.
enum ScanError {
    InvalidRoot(anyhow::Error),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for ScanError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

/// Parse channel-level metadata (`<title>`, `<itunes:author>`, `<managingEditor>`)
/// from a complete or prefix RSS buffer. Stops early once both channel title and
/// `itunes:author` have been seen; otherwise scans to `</channel>` so a late
/// author element placed after `<item>` is not missed.
fn scan_channel_metadata(bytes: &[u8], eof: bool) -> Result<ScanOutcome<FeedMetadata>> {
    match scan_channel_metadata_inner(bytes, eof) {
        Ok(outcome) => Ok(outcome),
        Err(ScanError::InvalidRoot(err)) => Err(err),
        Err(ScanError::Other(_)) if !eof => Ok(ScanOutcome::NeedMore),
        Err(ScanError::Other(err)) => Err(err),
    }
}

fn scan_channel_metadata_inner(
    bytes: &[u8],
    eof: bool,
) -> std::result::Result<ScanOutcome<FeedMetadata>, ScanError> {
    let mut reader = Reader::from_reader(bytes);
    let mut namespaces = Namespaces::default();
    let mut in_rss = false;
    let mut in_channel = false;
    let mut title: Option<String> = None;
    let mut itunes_author: Option<String> = None;
    let mut managing_editor: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let raw = name.as_ref();
                if !in_rss {
                    if is_plain_name(raw, b"rss") || is_local_name(raw, b"RDF") {
                        namespaces.record(&e, &reader);
                        in_rss = true;
                    } else if is_plain_name(raw, b"channel") {
                        namespaces.record(&e, &reader);
                        in_rss = true;
                        in_channel = true;
                    } else {
                        return Err(ScanError::InvalidRoot(anyhow::anyhow!(
                            "unexpected root element"
                        )));
                    }
                } else if !in_channel {
                    if is_plain_name(raw, b"channel") {
                        namespaces.record(&e, &reader);
                        in_channel = true;
                    } else {
                        skip_element(&mut reader)?;
                    }
                } else if is_plain_name(raw, b"item") {
                    if title.is_some() && itunes_author.is_some() {
                        return Ok(ScanOutcome::Found(FeedMetadata {
                            title: title.unwrap_or_default(),
                            author: itunes_author.unwrap_or_default(),
                        }));
                    }
                    skip_element(&mut reader)?;
                } else if is_plain_name(raw, b"title") && title.is_none() {
                    title = read_element_text(&mut reader)?;
                    if title.is_some() && itunes_author.is_some() {
                        return Ok(ScanOutcome::Found(FeedMetadata {
                            title: title.unwrap_or_default(),
                            author: itunes_author.unwrap_or_default(),
                        }));
                    }
                } else if namespaces.with_tag(&e, &reader).is_itunes(raw, b"author")
                    && itunes_author.is_none()
                {
                    itunes_author = read_element_text(&mut reader)?;
                    if title.is_some() && itunes_author.is_some() {
                        return Ok(ScanOutcome::Found(FeedMetadata {
                            title: title.unwrap_or_default(),
                            author: itunes_author.unwrap_or_default(),
                        }));
                    }
                } else if is_plain_name(raw, b"managingEditor") && managing_editor.is_none() {
                    managing_editor = read_element_text(&mut reader)?;
                } else {
                    skip_element(&mut reader)?;
                }
            }
            Ok(Event::Empty(e)) => {
                if !in_rss {
                    let raw = e.name();
                    if !is_plain_name(raw.as_ref(), b"rss") && !is_local_name(raw.as_ref(), b"RDF")
                    {
                        return Err(ScanError::InvalidRoot(anyhow::anyhow!(
                            "unexpected empty root element"
                        )));
                    }
                }
            }
            Ok(Event::End(e)) => {
                if in_channel && is_plain_name(e.name().as_ref(), b"channel") {
                    let author = itunes_author.or(managing_editor).unwrap_or_default();
                    return Ok(ScanOutcome::Found(FeedMetadata {
                        title: title.unwrap_or_default(),
                        author,
                    }));
                }
            }
            Ok(Event::Eof) => {
                if !eof {
                    return Ok(ScanOutcome::NeedMore);
                }
                if !in_channel {
                    return Err(ScanError::Other(anyhow::anyhow!(
                        "missing <channel> element"
                    )));
                }
                let author = itunes_author.or(managing_editor).unwrap_or_default();
                return Ok(ScanOutcome::Found(FeedMetadata {
                    title: title.unwrap_or_default(),
                    author,
                }));
            }
            Ok(_) => {}
            Err(e) => return Err(ScanError::Other(e.into())),
        }
    }
}

/// Title and optional publish date from the first `<item>` of a feed.
struct FirstItem {
    title: Option<String>,
    pub_date: Option<String>,
}

/// Parse just the first `<item>`'s title and publish date from a complete or
/// prefix RSS buffer, returning as soon as that item's `</item>` tag closes.
fn scan_first_item(bytes: &[u8], eof: bool) -> Result<ScanOutcome<Option<FirstItem>>> {
    match scan_first_item_inner(bytes, eof) {
        Ok(outcome) => Ok(outcome),
        Err(ScanError::InvalidRoot(err)) => Err(err),
        Err(ScanError::Other(_)) if !eof => Ok(ScanOutcome::NeedMore),
        Err(ScanError::Other(err)) => Err(err),
    }
}

fn scan_first_item_inner(
    bytes: &[u8],
    eof: bool,
) -> std::result::Result<ScanOutcome<Option<FirstItem>>, ScanError> {
    let mut reader = Reader::from_reader(bytes);
    let mut in_rss = false;
    let mut is_rdf = false;
    let mut in_channel = false;
    let mut saw_channel = false;
    let mut in_item = false;
    let mut title: Option<String> = None;
    let mut pub_date: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let raw = name.as_ref();
                if !in_rss {
                    if is_plain_name(raw, b"rss") {
                        in_rss = true;
                    } else if is_local_name(raw, b"RDF") {
                        in_rss = true;
                        is_rdf = true;
                    } else if is_plain_name(raw, b"channel") {
                        in_rss = true;
                        in_channel = true;
                        saw_channel = true;
                    } else {
                        return Err(ScanError::InvalidRoot(anyhow::anyhow!(
                            "unexpected root element"
                        )));
                    }
                } else if !in_channel && !in_item {
                    if is_plain_name(raw, b"channel") {
                        in_channel = true;
                        saw_channel = true;
                    } else if is_rdf && saw_channel && is_plain_name(raw, b"item") {
                        in_item = true;
                    } else {
                        skip_element(&mut reader)?;
                    }
                } else if in_channel && !in_item {
                    if is_plain_name(raw, b"item") {
                        in_item = true;
                    } else {
                        skip_element(&mut reader)?;
                    }
                } else if is_plain_name(raw, b"title") && title.is_none() {
                    title = read_element_text(&mut reader)?;
                } else if is_plain_name(raw, b"pubDate") && pub_date.is_none() {
                    pub_date = read_element_text(&mut reader)?;
                } else {
                    skip_element(&mut reader)?;
                }
            }
            Ok(Event::Empty(e)) => {
                if !in_rss {
                    let raw = e.name();
                    if !is_plain_name(raw.as_ref(), b"rss") && !is_local_name(raw.as_ref(), b"RDF")
                    {
                        return Err(ScanError::InvalidRoot(anyhow::anyhow!(
                            "unexpected empty root element"
                        )));
                    }
                } else if (in_channel || (is_rdf && saw_channel))
                    && !in_item
                    && is_plain_name(e.name().as_ref(), b"item")
                {
                    return Ok(ScanOutcome::Found(Some(FirstItem {
                        title: None,
                        pub_date: None,
                    })));
                }
            }
            Ok(Event::End(e)) => {
                let raw = e.name();
                if in_item && is_plain_name(raw.as_ref(), b"item") {
                    return Ok(ScanOutcome::Found(Some(FirstItem { title, pub_date })));
                }
                if in_channel && is_plain_name(raw.as_ref(), b"channel") {
                    in_channel = false;
                    if !is_rdf {
                        return Ok(ScanOutcome::Found(None));
                    }
                }
                if is_rdf && is_local_name(raw.as_ref(), b"RDF") {
                    return Ok(ScanOutcome::Found(None));
                }
            }
            Ok(Event::Eof) => {
                if !eof {
                    return Ok(ScanOutcome::NeedMore);
                }
                if !saw_channel {
                    return Err(ScanError::Other(anyhow::anyhow!(
                        "missing <channel> element"
                    )));
                }
                return Ok(ScanOutcome::Found(None));
            }
            Ok(_) => {}
            Err(e) => return Err(ScanError::Other(e.into())),
        }
    }
}

/// Raw fields parsed from one `<item>` before numbering from the feed tail.
struct RawItem {
    title: Option<String>,
    pub_date: Option<String>,
    enclosure_url: Option<String>,
    description: String,
}

/// Enclosing root element kind seen by [`parse_feed_items`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum FeedRoot {
    None,
    Rss,
    Rdf,
    BareChannel,
}

/// Parse every `<item>` in an RSS feed in one pass. Requires the enclosing root
/// element (`</rss>`, `</rdf:RDF>`, or bare `</channel>`) to close cleanly so a
/// truncated response cannot silently shift episode numbers. When
/// `include_descriptions` is false, `<description>`, `<itunes:summary>`, and
/// `<content:encoded>` are skipped without decoding or HTML stripping.
fn parse_feed_items(bytes: &[u8], include_descriptions: bool) -> Result<Vec<RawItem>> {
    let mut reader = Reader::from_reader(bytes);
    let mut namespaces = Namespaces::default();
    let mut root = FeedRoot::None;
    let mut in_channel = false;
    let mut saw_channel = false;
    let mut closed_channel = false;
    let mut closed_feed = false;
    let mut items = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let raw = name.as_ref();
                if root == FeedRoot::None {
                    if is_plain_name(raw, b"rss") {
                        namespaces.record(&e, &reader);
                        root = FeedRoot::Rss;
                    } else if is_local_name(raw, b"RDF") {
                        namespaces.record(&e, &reader);
                        root = FeedRoot::Rdf;
                    } else if is_plain_name(raw, b"channel") {
                        namespaces.record(&e, &reader);
                        root = FeedRoot::BareChannel;
                        in_channel = true;
                        saw_channel = true;
                    } else {
                        bail!("unexpected root element");
                    }
                } else if !in_channel {
                    if is_plain_name(raw, b"channel") {
                        namespaces.record(&e, &reader);
                        in_channel = true;
                        saw_channel = true;
                    } else if root == FeedRoot::Rdf && saw_channel && is_plain_name(raw, b"item") {
                        let item_ns = namespaces.with_tag(&e, &reader);
                        items.push(parse_one_item(&mut reader, &item_ns, include_descriptions)?);
                    } else {
                        skip_element(&mut reader)?;
                    }
                } else if is_plain_name(raw, b"item") {
                    let item_ns = namespaces.with_tag(&e, &reader);
                    items.push(parse_one_item(&mut reader, &item_ns, include_descriptions)?);
                } else {
                    skip_element(&mut reader)?;
                }
            }
            Ok(Event::Empty(e)) => {
                if root == FeedRoot::None {
                    if !is_plain_name(e.name().as_ref(), b"rss")
                        && !is_local_name(e.name().as_ref(), b"RDF")
                    {
                        bail!("unexpected empty root element");
                    }
                } else if (in_channel || (root == FeedRoot::Rdf && saw_channel))
                    && is_plain_name(e.name().as_ref(), b"item")
                {
                    items.push(RawItem {
                        title: None,
                        pub_date: None,
                        enclosure_url: None,
                        description: String::new(),
                    });
                }
            }
            Ok(Event::End(e)) => {
                let raw = e.name();
                if in_channel && is_plain_name(raw.as_ref(), b"channel") {
                    in_channel = false;
                    closed_channel = true;
                    if root == FeedRoot::BareChannel {
                        closed_feed = true;
                    }
                } else if closed_channel
                    && ((root == FeedRoot::Rss && is_plain_name(raw.as_ref(), b"rss"))
                        || (root == FeedRoot::Rdf && is_local_name(raw.as_ref(), b"RDF")))
                {
                    closed_feed = true;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
    }

    if !saw_channel {
        bail!("missing <channel> element");
    }
    if !closed_feed {
        bail!("truncated RSS feed (unclosed root element)");
    }

    Ok(items)
}

/// Parse the body of one `<item>` until its closing `</item>`.
fn parse_one_item(
    reader: &mut Reader<&[u8]>,
    namespaces: &Namespaces,
    include_descriptions: bool,
) -> Result<RawItem> {
    let mut title: Option<String> = None;
    let mut pub_date: Option<String> = None;
    let mut enclosure: Option<String> = None;
    let mut desc_text: Option<String> = None;
    let mut summary_text: Option<String> = None;
    let mut content_text: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let raw = name.as_ref();
                if is_plain_name(raw, b"title") && title.is_none() {
                    title = read_element_text(reader)?;
                } else if is_plain_name(raw, b"pubDate") && pub_date.is_none() {
                    pub_date = read_element_text(reader)?;
                } else if is_plain_name(raw, b"enclosure") {
                    if enclosure.is_none() {
                        enclosure = enclosure_url(&e, reader);
                    }
                    skip_element(reader)?;
                } else if include_descriptions && is_plain_name(raw, b"description") {
                    if let Some(raw_html) = read_element_text(reader)?
                        && desc_text.is_none()
                    {
                        let cleaned = plain_text(&raw_html);
                        if !cleaned.is_empty() {
                            desc_text = Some(cleaned);
                        }
                    }
                } else if include_descriptions
                    && desc_text.is_none()
                    && namespaces.with_tag(&e, reader).is_itunes(raw, b"summary")
                {
                    if let Some(raw_html) = read_element_text(reader)?
                        && summary_text.is_none()
                    {
                        let cleaned = plain_text(&raw_html);
                        if !cleaned.is_empty() {
                            summary_text = Some(cleaned);
                        }
                    }
                } else if include_descriptions
                    && desc_text.is_none()
                    && summary_text.is_none()
                    && namespaces.with_tag(&e, reader).is_content_encoded(raw)
                {
                    if let Some(raw_html) = read_element_text(reader)?
                        && content_text.is_none()
                    {
                        let cleaned = plain_text(&raw_html);
                        if !cleaned.is_empty() {
                            content_text = Some(cleaned);
                        }
                    }
                } else {
                    skip_element(reader)?;
                }
            }
            Ok(Event::Empty(e)) => {
                if enclosure.is_none() && is_plain_name(e.name().as_ref(), b"enclosure") {
                    enclosure = enclosure_url(&e, reader);
                }
            }
            Ok(Event::End(e)) if is_plain_name(e.name().as_ref(), b"item") => {
                let description = desc_text
                    .or(summary_text)
                    .or(content_text)
                    .unwrap_or_default();
                return Ok(RawItem {
                    title,
                    pub_date,
                    enclosure_url: enclosure,
                    description,
                });
            }
            Ok(Event::Eof) => bail!("unexpected end of XML inside <item>"),
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Convert raw parsed RSS items into `FetchedFeed`, numbering episodes from the
/// feed's tail (`length - rss_idx`).
fn build_fetched_feed(raw_items: Vec<RawItem>) -> FetchedFeed {
    let length = raw_items.len();
    let mut episodes = Vec::with_capacity(length);
    let mut targets = Vec::with_capacity(length);
    for (rss_idx, item) in raw_items.into_iter().enumerate() {
        let feed_index = length - rss_idx;
        let display_title = item
            .title
            .clone()
            .unwrap_or_else(|| format!("Episode {}", feed_index));
        episodes.push(EpisodeInfo {
            title: display_title,
            feed_index,
            pub_date: item.pub_date,
            description: item.description,
        });
        targets.push(DownloadTarget {
            feed_index,
            title: item.title,
            enclosure_url: item.enclosure_url,
        });
    }
    FetchedFeed { episodes, targets }
}

/// Fetch channel-level metadata (title and author) from an RSS feed URL,
/// stopping the HTTP stream as soon as the channel header finishes.
pub async fn fetch_feed_metadata(feed_url: &str) -> Result<FeedMetadata> {
    let (mut response, meta) = send_feed_request(feed_url).await?;
    let mut buf = Vec::with_capacity(16 * 1024);
    let item_finder = memmem::Finder::new(b"<item");
    let end_channel_finder = memmem::Finder::new(b"</channel>");

    while let Some(chunk) = response
        .chunk()
        .await
        .context("failed to read the feed response")?
    {
        let prev_len = buf.len();
        buf.extend_from_slice(&chunk);
        let scan_start = prev_len.saturating_sub(10);
        let tail = &buf[scan_start..];
        if item_finder.find(tail).is_some() || end_channel_finder.find(tail).is_some() {
            match scan_channel_metadata(&buf, false) {
                Ok(ScanOutcome::Found(found)) => return Ok(found),
                Ok(ScanOutcome::NeedMore) => {}
                Err(err) => return Err(meta.invalid_feed_error(feed_url, &err.to_string())),
            }
        }
    }

    match scan_channel_metadata(&buf, true) {
        Ok(ScanOutcome::Found(found)) => Ok(found),
        Ok(ScanOutcome::NeedMore) => Err(meta.invalid_feed_error(feed_url, "truncated RSS feed")),
        Err(err) => Err(meta.invalid_feed_error(feed_url, &err.to_string())),
    }
}

/// Fetch the title and publish date of the most recent episode from the feed,
/// stopping the HTTP stream immediately once the first `</item>` arrives.
pub async fn get_last_podcast_name(podcast: &Podcast) -> Result<(String, Option<String>)> {
    let (mut response, meta) = send_feed_request(&podcast.feed_url).await?;
    let mut buf = Vec::with_capacity(16 * 1024);
    let end_item_finder = memmem::Finder::new(b"</item>");

    while let Some(chunk) = response
        .chunk()
        .await
        .context("failed to read the feed response")?
    {
        let prev_len = buf.len();
        buf.extend_from_slice(&chunk);
        let scan_start = prev_len.saturating_sub(7);
        if end_item_finder.find(&buf[scan_start..]).is_some() {
            match scan_first_item(&buf, false) {
                Ok(ScanOutcome::Found(Some(item))) => {
                    let episode_title = item.title.context("Episode has no title")?;
                    return Ok((episode_title, item.pub_date));
                }
                Ok(ScanOutcome::Found(None)) => bail!("RSS feed has no episodes"),
                Ok(ScanOutcome::NeedMore) => {}
                Err(err) => {
                    return Err(meta.invalid_feed_error(&podcast.feed_url, &err.to_string()));
                }
            }
        }
    }

    match scan_first_item(&buf, true) {
        Ok(ScanOutcome::Found(Some(item))) => {
            let episode_title = item.title.context("Episode has no title")?;
            Ok((episode_title, item.pub_date))
        }
        Ok(ScanOutcome::Found(None)) => bail!("RSS feed has no episodes"),
        Ok(ScanOutcome::NeedMore) => {
            Err(meta.invalid_feed_error(&podcast.feed_url, "truncated RSS feed"))
        }
        Err(err) => Err(meta.invalid_feed_error(&podcast.feed_url, &err.to_string())),
    }
}

/// Fetch the full episode list and download targets from an RSS feed URL.
/// Set `include_descriptions` to `false` when episode notes are not needed
/// (such as `--latest` downloads or plain episode listings without `--search`).
pub async fn fetch_feed(feed_url: &str, include_descriptions: bool) -> Result<FetchedFeed> {
    let (response, meta) = send_feed_request(feed_url).await?;
    let body = response
        .bytes()
        .await
        .context("failed to read the feed response")?;
    let raw_items = parse_feed_items(&body, include_descriptions)
        .map_err(|err| meta.invalid_feed_error(feed_url, &err.to_string()))?;
    Ok(build_fetched_feed(raw_items))
}

/// Return the subset of `targets` matching `feed_indices`, preserving the
/// caller's requested order while flagging any out-of-range indices.
pub fn resolve_targets_for_indices(
    targets: &[DownloadTarget],
    feed_indices: &[usize],
) -> Vec<(usize, Option<DownloadTarget>)> {
    let length = targets.len();
    feed_indices
        .iter()
        .map(|&feed_index| {
            if feed_index == 0 || feed_index > length {
                (feed_index, None)
            } else {
                let rss_idx = length - feed_index;
                (feed_index, Some(targets[rss_idx].clone()))
            }
        })
        .collect()
}

const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "blockquote",
    "br",
    "dd",
    "div",
    "dl",
    "dt",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "td",
    "th",
    "tr",
    "ul",
];

/// Whether the tag body between `<` and `>` names a block-level element,
/// which separates words, as opposed to inline markup such as `<b>`.
fn is_block_tag(tag: &str) -> bool {
    let bytes = tag.trim_start_matches('/').as_bytes();
    let len = bytes
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric())
        .count();
    if len == 0 || len > 10 {
        return false;
    }
    let mut lower = [0u8; 10];
    for (dst, &src) in lower[..len].iter_mut().zip(&bytes[..len]) {
        *dst = src.to_ascii_lowercase();
    }
    let Ok(name) = std::str::from_utf8(&lower[..len]) else {
        return false;
    };
    BLOCK_TAGS.binary_search(&name).is_ok()
}

fn decode_named_html_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "hellip" => '…',
        "bull" => '•',
        "middot" => '·',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "deg" => '°',
        "eacute" => 'é',
        "egrave" => 'è',
        "aacute" => 'á',
        "iacute" => 'í',
        "oacute" => 'ó',
        "uacute" => 'ú',
        "ntilde" => 'ñ',
        "uuml" => 'ü',
        "ouml" => 'ö',
        "auml" => 'ä',
        "ccedil" => 'ç',
        _ => return None,
    })
}

/// Decode the character reference at the start of `text` (which begins with
/// `&`): numeric references and the named entities feeds commonly use.
/// Returns the character and the reference's length in bytes.
fn decode_entity(text: &str) -> Option<(char, usize)> {
    let bytes = text.as_bytes();
    let limit = bytes.len().min(12);
    let end = memchr::memchr(b';', &bytes[..limit])?;
    let name = &text[1..end];
    let decoded = if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        char::from_u32(code)?
    } else {
        decode_named_html_entity(name)?
    };
    Some((decoded, end + 1))
}

/// Append `chunk` into `out`, collapsing runs of Unicode whitespace into a
/// single ASCII space and avoiding leading or trailing whitespace.
fn push_collapsed_str(out: &mut String, pending_space: &mut bool, chunk: &str) {
    let mut rest = chunk;
    while !rest.is_empty() {
        let ws_len = rest
            .char_indices()
            .find(|&(_, c)| !c.is_whitespace())
            .map_or(rest.len(), |(i, _)| i);
        if ws_len > 0 {
            if !out.is_empty() {
                *pending_space = true;
            }
            rest = &rest[ws_len..];
            if rest.is_empty() {
                break;
            }
        }
        let word_len = rest
            .char_indices()
            .find(|&(_, c)| c.is_whitespace())
            .map_or(rest.len(), |(i, _)| i);
        if *pending_space && !out.is_empty() {
            out.push(' ');
            *pending_space = false;
        }
        out.push_str(&rest[..word_len]);
        rest = &rest[word_len..];
    }
}

/// Append a single decoded character into `out` with whitespace collapsing.
fn push_collapsed_char(out: &mut String, pending_space: &mut bool, ch: char) {
    if ch.is_whitespace() {
        if !out.is_empty() {
            *pending_space = true;
        }
    } else {
        if *pending_space && !out.is_empty() {
            out.push(' ');
            *pending_space = false;
        }
        out.push(ch);
    }
}

/// Reduce a feed's HTML description to searchable plain text: tags dropped,
/// with block-level tags separating words and inline ones not, character
/// references decoded, whitespace collapsed. A `<` that does not open a tag,
/// as in `<3`, is kept as text.
fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(4096));
    let mut pending_space = false;
    let mut rest = html;

    while !rest.is_empty() {
        match memchr2(b'<', b'&', rest.as_bytes()) {
            None => {
                push_collapsed_str(&mut out, &mut pending_space, rest);
                break;
            }
            Some(pos) => {
                if pos > 0 {
                    push_collapsed_str(&mut out, &mut pending_space, &rest[..pos]);
                    rest = &rest[pos..];
                }
                let first = rest.as_bytes()[0];
                if first == b'<' {
                    let after = &rest.as_bytes()[1..];
                    if let Some(&next) = after.first()
                        && (next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
                        && let Some(end) = memchr::memchr(b'>', rest.as_bytes())
                    {
                        if is_block_tag(&rest[1..end]) && !out.is_empty() {
                            pending_space = true;
                        }
                        rest = &rest[end + 1..];
                        continue;
                    }
                    push_collapsed_char(&mut out, &mut pending_space, '<');
                    rest = &rest[1..];
                } else {
                    if let Some((decoded, len)) = decode_entity(rest) {
                        push_collapsed_char(&mut out, &mut pending_space, decoded);
                        rest = &rest[len..];
                        continue;
                    }
                    push_collapsed_char(&mut out, &mut pending_space, '&');
                    rest = &rest[1..];
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_drops_tags_and_decodes_entities() {
        assert_eq!(
            plain_text("<p>Fish &amp; chips</p><p>with&nbsp;<b>vinegar</b></p>\n"),
            "Fish & chips with vinegar"
        );
        assert_eq!(plain_text(""), "");
    }

    #[test]
    fn inline_tags_keep_words_whole_and_block_tags_separate_them() {
        assert_eq!(plain_text("<b>Fish</b>ing<br/>trip"), "Fishing trip");
        assert_eq!(plain_text("<li>one</li><li>two</li>"), "one two");
    }

    #[test]
    fn a_tag_only_description_falls_back_to_the_content() {
        let xml = r#"<?xml version="1.0"?><rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/"><channel><title>Show</title><item><title>Ep 1</title><description>&lt;p&gt;&lt;/p&gt;</description><content:encoded>&lt;p&gt;The real notes&lt;/p&gt;</content:encoded></item></channel></rss>"#;
        let items = parse_feed_items(xml.as_bytes(), true).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].description, "The real notes");
    }

    #[test]
    fn a_bare_angle_bracket_is_text() {
        assert_eq!(plain_text("I <3 this > that"), "I <3 this > that");
        assert_eq!(plain_text("a < b"), "a < b");
    }

    #[test]
    fn numeric_and_named_references_decode() {
        assert_eq!(
            plain_text("It&#8217;s &ldquo;here&rdquo; &#x2014; caf&eacute; &amp;lt;"),
            "It’s “here” — café &lt;"
        );
        assert_eq!(
            plain_text("&unknown; &#xZZ; & alone"),
            "&unknown; &#xZZ; & alone"
        );
    }

    const FEED: &str = r#"<?xml version="1.0"?><rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><title>Show</title><itunes:author>Host</itunes:author><image><title>Logo</title></image><link>https://example.com</link><description>d</description><item><title>Ep 2 &amp; More</title><pubDate>Mon, 02 Nov 2026 09:00:00 +0000</pubDate><enclosure url="https://example.com/2.mp3" type="audio/mpeg" /><description><![CDATA[<p>Second</p>]]></description></item><item><title>Ep 1</title><pubDate>Fri, 02 Jan 2026 09:00:00 +0000</pubDate><enclosure url="https://example.com/1.mp3" type="audio/mpeg" /><description>First</description></item></channel></rss>"#;
    const PAGE: &str = "<html><body>Blocked by your administrator</body></html>";
    const URL: &str = "https://feeds.example.com/show";

    fn parse_meta(status: u16, content_type: &str, body: &str) -> Result<FeedMetadata> {
        let status = StatusCode::from_u16(status).unwrap();
        let meta = ResponseMeta::from_headers(URL, "filter.corp", status, content_type)?;
        match scan_channel_metadata(body.as_bytes(), true) {
            Ok(ScanOutcome::Found(found)) => Ok(found),
            Ok(ScanOutcome::NeedMore) => Err(meta.invalid_feed_error(URL, "truncated")),
            Err(err) => Err(meta.invalid_feed_error(URL, &err.to_string())),
        }
    }

    #[test]
    fn feed_served_as_plain_text_still_parses() {
        assert_eq!(parse_meta(200, "text/plain", FEED).unwrap().title, "Show");
    }

    #[test]
    fn rss_content_types_parse() {
        for content_type in ["application/rss+xml", "text/xml", ""] {
            assert_eq!(parse_meta(200, content_type, FEED).unwrap().title, "Show");
        }
    }

    #[test]
    fn web_page_instead_of_feed_is_reported_as_filter_block() {
        let message = parse_meta(200, "text/html; charset=utf-8", PAGE)
            .unwrap_err()
            .to_string();
        assert!(message.contains("(internet-filter/proxy) blocked URL"));
        assert!(message.contains("filter.corp"));
        assert!(message.contains(URL));
    }

    #[test]
    fn error_status_is_shown_and_flags_a_filter_only_for_web_pages() {
        let page = parse_meta(403, "text/html", PAGE).unwrap_err().to_string();
        assert!(page.contains("HTTP 403"));
        assert!(page.contains("internet-filter/proxy"));

        let plain = parse_meta(404, "application/xml", "")
            .unwrap_err()
            .to_string();
        assert!(plain.contains("HTTP 404"));
        assert!(!plain.contains("internet-filter/proxy"));
    }

    #[test]
    fn web_page_from_the_feed_host_itself_is_not_blamed_on_a_filter() {
        let not_found = StatusCode::from_u16(404).unwrap();
        let missing = ResponseMeta::from_headers(URL, "feeds.example.com", not_found, "text/html")
            .err()
            .unwrap()
            .to_string();
        assert!(missing.contains("HTTP 404"));
        assert!(!missing.contains("internet-filter/proxy"));

        let ok = StatusCode::from_u16(200).unwrap();
        let meta = ResponseMeta::from_headers(URL, "FEEDS.example.com", ok, "text/html").unwrap();
        let err = scan_channel_metadata(PAGE.as_bytes(), true).err().unwrap();
        let page = meta.invalid_feed_error(URL, &err.to_string()).to_string();
        assert!(page.contains("web page instead of an RSS feed"));
        assert!(!page.contains("internet-filter/proxy"));
    }

    #[test]
    fn filter_message_drops_query_tokens() {
        let message = super::super::http::filter_block_message(
            "filter.corp",
            "https://feeds.example.com/show?token=secret#frag",
        );
        assert!(message.contains("https://feeds.example.com/show"));
        assert!(!message.contains("secret"));
    }

    #[test]
    fn invalid_non_page_body_is_not_blamed_on_a_filter() {
        let message = parse_meta(200, "application/xml", "not a feed")
            .unwrap_err()
            .to_string();
        assert!(message.contains("not a valid RSS feed"));
        assert!(!message.contains("internet-filter/proxy"));
    }

    #[test]
    fn streaming_first_item_stops_after_first_item_without_reading_rest() {
        let cut = FEED.find("</item>").unwrap() + "</item>".len();
        let truncated = format!("{}<item><title>Truncated", &FEED[..cut]);
        let found = scan_first_item(truncated.as_bytes(), false).unwrap();
        match found {
            ScanOutcome::Found(Some(item)) => {
                assert_eq!(item.title.as_deref(), Some("Ep 2 & More"));
                assert_eq!(
                    item.pub_date.as_deref(),
                    Some("Mon, 02 Nov 2026 09:00:00 +0000")
                );
            }
            _ => panic!("expected first item from truncated prefix"),
        }
    }

    #[test]
    fn streaming_channel_metadata_ignores_nested_image_title_and_stops_at_first_item() {
        let cut = FEED.find("<item>").unwrap() + "<item>".len();
        let truncated = format!("{}<title>Truncated", &FEED[..cut]);
        let found = scan_channel_metadata(truncated.as_bytes(), false).unwrap();
        match found {
            ScanOutcome::Found(meta) => {
                assert_eq!(meta.title, "Show");
                assert_eq!(meta.author, "Host");
            }
            ScanOutcome::NeedMore => panic!("expected metadata at first item boundary"),
        }
    }

    #[test]
    fn full_feed_parser_extracts_episodes_and_targets_with_optional_descriptions() {
        let with_desc = build_fetched_feed(parse_feed_items(FEED.as_bytes(), true).unwrap());
        assert_eq!(with_desc.episodes.len(), 2);
        assert_eq!(with_desc.episodes[0].feed_index, 2);
        assert_eq!(with_desc.episodes[0].title, "Ep 2 & More");
        assert_eq!(with_desc.episodes[0].description, "Second");
        assert_eq!(
            with_desc.targets[0].enclosure_url.as_deref(),
            Some("https://example.com/2.mp3")
        );
        assert_eq!(with_desc.episodes[1].feed_index, 1);
        assert_eq!(with_desc.episodes[1].description, "First");

        let without_desc = build_fetched_feed(parse_feed_items(FEED.as_bytes(), false).unwrap());
        assert_eq!(without_desc.episodes.len(), 2);
        assert_eq!(without_desc.episodes[0].title, "Ep 2 & More");
        assert!(without_desc.episodes[0].description.is_empty());
        assert_eq!(
            without_desc.targets[0].enclosure_url.as_deref(),
            Some("https://example.com/2.mp3")
        );
    }

    #[test]
    fn block_tags_table_is_sorted_for_binary_search() {
        assert!(BLOCK_TAGS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[tokio::test]
    async fn get_last_podcast_name_returns_as_soon_as_first_item_closes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let first_chunk = concat!(
                "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Big Show</title>",
                "<item><title>Latest Ep</title><pubDate>Mon, 02 Nov 2026 09:00:00 +0000</pubDate></item>"
            );
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
                first_chunk.len(),
                first_chunk
            );
            let _ = socket.write_all(header.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        });

        let podcast = Podcast {
            name: "Big Show".into(),
            feed_url: format!("http://{addr}/feed.xml"),
            ..Podcast::default()
        };

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            get_last_podcast_name(&podcast),
        )
        .await
        .expect("should return without waiting for the rest of the feed")
        .unwrap();

        assert_eq!(result.0, "Latest Ep");
        assert_eq!(result.1.as_deref(), Some("Mon, 02 Nov 2026 09:00:00 +0000"));
        server.abort();
    }

    #[test]
    fn trimmed_text_empty_titles_and_lossy_utf8_match_rss_behavior() {
        let mut bytes = b"<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>\n  Show \n</title><item><title>\n  Ep 2 \n</title><pubDate>  Mon, 02 Nov 2026 09:00:00 +0000  </pubDate></item><item><title>   </title></item><item><title>Bad ".to_vec();
        bytes.push(0xFF);
        bytes.extend_from_slice(b" byte</title></item></channel></rss>");

        let fetched = build_fetched_feed(parse_feed_items(&bytes, false).unwrap());
        assert_eq!(fetched.episodes[0].title, "Ep 2");
        assert_eq!(
            fetched.episodes[0].pub_date.as_deref(),
            Some("Mon, 02 Nov 2026 09:00:00 +0000")
        );
        assert_eq!(fetched.targets[1].title, None);
        assert_eq!(fetched.episodes[1].title, "Episode 2");
        assert!(fetched.episodes[2].title.starts_with("Bad "));
        assert!(fetched.episodes[2].title.ends_with(" byte"));
    }

    #[test]
    fn early_exit_returns_need_more_on_partial_cdata_or_missing_title() {
        let partial_cdata = r#"<?xml version="1.0"?><rss version="2.0"><channel><description><![CDATA[mentions </item> inside"#;
        assert!(matches!(
            scan_first_item(partial_cdata.as_bytes(), false).unwrap(),
            ScanOutcome::NeedMore
        ));
        let partial_no_title =
            r#"<?xml version="1.0"?><rss version="2.0"><channel><item><title>Ep 1</title>"#;
        assert!(matches!(
            scan_channel_metadata(partial_no_title.as_bytes(), false).unwrap(),
            ScanOutcome::NeedMore
        ));
    }

    #[test]
    fn rdf_feeds_expose_items_after_channel_and_truncated_feeds_fail() {
        let rdf = r#"<?xml version="1.0"?><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><channel><title>RDF Show</title></channel><item><title>RDF Ep 1</title></item></rdf:RDF>"#;
        match scan_first_item(rdf.as_bytes(), true).unwrap() {
            ScanOutcome::Found(Some(item)) => assert_eq!(item.title.as_deref(), Some("RDF Ep 1")),
            _ => panic!("expected RDF item"),
        }
        let items = parse_feed_items(rdf.as_bytes(), false).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title.as_deref(), Some("RDF Ep 1"));

        let truncated = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Show</title><item><title>Ep 1</title></item>"#;
        assert!(parse_feed_items(truncated.as_bytes(), false).is_err());

        let missing_rss_close = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Show</title><item><title>Ep 1</title></item></channel>"#;
        assert!(parse_feed_items(missing_rss_close.as_bytes(), false).is_err());
    }

    #[test]
    fn custom_itunes_and_content_namespace_prefixes_work() {
        let xml = r#"<?xml version="1.0"?><rss version="2.0" xmlns:it="http://www.itunes.com/dtds/podcast-1.0.dtd" xmlns:c="http://purl.org/rss/1.0/modules/content/"><channel><title>Show</title><it:author>Custom Host</it:author><item><title>Ep 1</title><c:encoded>&lt;p&gt;Body&lt;/p&gt;</c:encoded></item></channel></rss>"#;
        match scan_channel_metadata(xml.as_bytes(), true).unwrap() {
            ScanOutcome::Found(meta) => assert_eq!(meta.author, "Custom Host"),
            ScanOutcome::NeedMore => panic!("expected metadata"),
        }
        let items = parse_feed_items(xml.as_bytes(), true).unwrap();
        assert_eq!(items[0].description, "Body");

        let item_scoped = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Show</title><item xmlns:c="http://purl.org/rss/1.0/modules/content/"><title>Ep 2</title><c:encoded>&lt;p&gt;Item Body&lt;/p&gt;</c:encoded></item><item><title>Ep 1</title><c:encoded>&lt;p&gt;Leaked&lt;/p&gt;</c:encoded></item><itunes:author>Late Host</itunes:author></channel></rss>"#;
        match scan_channel_metadata(item_scoped.as_bytes(), true).unwrap() {
            ScanOutcome::Found(meta) => {
                assert_eq!(meta.title, "Show");
                assert_eq!(meta.author, "Late Host");
            }
            ScanOutcome::NeedMore => panic!("expected late metadata"),
        }
        let scoped_items = parse_feed_items(item_scoped.as_bytes(), true).unwrap();
        assert_eq!(scoped_items[0].description, "Item Body");
        assert_eq!(scoped_items[1].description, "");

        let shadowed = r#"<?xml version="1.0"?><rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/"><channel><title>Show</title><item xmlns:content="https://example.com/custom"><title>Ep 1</title><content:encoded>&lt;p&gt;Shadowed&lt;/p&gt;</content:encoded></item></channel></rss>"#;
        let shadowed_items = parse_feed_items(shadowed.as_bytes(), true).unwrap();
        assert_eq!(shadowed_items[0].description, "");
    }
}
