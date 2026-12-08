use anyhow::{anyhow, Context};
use colored::Colorize;
use reqwest::{Client, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use serde_derive::Deserialize;
use std::{collections::HashMap, fmt::Display};

pub mod browse;
pub mod preview;
pub mod prompt;
pub mod ui;

use ui::Select;

pub type DateTime = chrono::DateTime<chrono::Utc>;

/// User-Agent saved by `canvas-cli auth --browser`: that sign-in belongs to
/// the Canvas mobile app, so later requests introduce themselves as it too.
static SAVED_USER_AGENT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Use this User-Agent when $CANVAS_USER_AGENT isn't set. Only the first
/// call counts.
pub fn set_saved_user_agent(user_agent: String) {
    let _ = SAVED_USER_AGENT.set(user_agent);
}

/// User-Agent sent with every request: since June 2026 Canvas refuses
/// requests without one (a 403 HTML page instead of JSON). From
/// $CANVAS_USER_AGENT if set, otherwise the one saved by browser sign-in,
/// otherwise "canvas-cli/<version>".
pub fn user_agent() -> String {
    std::env::var("CANVAS_USER_AGENT")
        .ok()
        .or_else(|| SAVED_USER_AGENT.get().cloned())
        .unwrap_or_else(|| concat!("canvas-cli/", env!("CARGO_PKG_VERSION")).to_string())
}

/// True if the error is the user pressing Esc (go back) in a prompt.
pub fn is_cancel(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<inquire::InquireError>(),
        Some(inquire::InquireError::OperationCanceled)
    )
}

/// True if the error is the user pressing Ctrl-C (quit) in a prompt.
pub fn is_interrupt(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<inquire::InquireError>(),
        Some(inquire::InquireError::OperationInterrupted)
    )
}

/// A signed-in connection to one Canvas: every request carries the access
/// token and the User-Agent, and failed requests become readable errors.
#[derive(Clone)]
pub struct Canvas {
    /// "https://canvas.example.edu", no trailing slash.
    pub base_url: String,
    client: Client,
}

impl Canvas {
    pub fn new(base_url: &str, access_token: &str) -> Result<Canvas, anyhow::Error> {
        let mut auth = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", access_token))
            .context("The saved access token contains invalid characters")?;
        auth.set_sensitive(true);
        let client = Client::builder()
            .user_agent(user_agent())
            .default_headers(std::iter::once((reqwest::header::AUTHORIZATION, auth)).collect())
            .build()?;
        let canvas = Canvas {
            base_url: base_url.trim_end_matches('/').to_owned(),
            client,
        };
        // Ctrl+B (open the page in the browser) signs in with the newest.
        ui::set_canvas(&canvas);
        Ok(canvas)
    }

    /// Whether `url` (an address or a path) is on this Canvas.
    pub fn is_own(&self, url: &str) -> bool {
        let host = |u: &str| {
            url::Url::parse(u).ok().map(|u| {
                (
                    u.scheme().to_owned(),
                    u.host_str().map(str::to_owned),
                    u.port(),
                )
            })
        };
        host(&self.url(url)) == host(&self.base_url)
    }

    /// The underlying HTTP client (sends the token). reqwest drops the
    /// token when a redirect leaves this host (e.g. to the file storage).
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// GET a file address: with the token if it's on this Canvas (reqwest
    /// drops it if Canvas redirects elsewhere), without it otherwise.
    pub fn download_request(&self, url: &str) -> Result<RequestBuilder, anyhow::Error> {
        let host = |u: &str| {
            url::Url::parse(u)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
        };
        Ok(
            if host(url).is_some() && host(url) == host(&self.base_url) {
                self.client.get(url)
            } else {
                Client::builder().user_agent(user_agent()).build()?.get(url)
            },
        )
    }

    /// "/api/v1/..." → full address; full addresses stay as they are.
    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            format!("{}{}", self.base_url, path)
        }
    }

    /// Send a request; a non-2xx answer becomes an error with Canvas' message.
    pub async fn send(&self, request: RequestBuilder) -> Result<Response, anyhow::Error> {
        let response = request.send().await?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(api_error(response).await)
        }
    }

    pub async fn get<T: DeserializeOwned>(
        &self,
        path: impl AsRef<str>,
    ) -> Result<T, anyhow::Error> {
        let path = path.as_ref();
        let response = self.send(self.client.get(self.url(path))).await?;
        parse_json(response, path).await
    }

    /// GET every page of a list (follows Canvas' Link: rel="next").
    pub async fn get_all<T: DeserializeOwned>(
        &self,
        path: impl AsRef<str>,
    ) -> Result<Vec<T>, anyhow::Error> {
        let path = path.as_ref();
        let mut next = Some(with_per_page(&self.url(path)));
        let mut all = Vec::new();
        while let Some(url) = next.take() {
            let response = self.send(self.client.get(&url)).await?;
            next = next_link(response.headers());
            let page: Vec<T> = parse_json(response, path).await?;
            all.extend(page);
        }
        Ok(all)
    }

    pub async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
    ) -> Result<T, anyhow::Error> {
        let response = self
            .send(self.client.post(self.url(path)).form(form))
            .await?;
        parse_json(response, path).await
    }

    pub async fn put<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
    ) -> Result<T, anyhow::Error> {
        let response = self
            .send(self.client.put(self.url(path)).form(form))
            .await?;
        parse_json(response, path).await
    }

    /// PUT whose answer doesn't matter (e.g. 204 No Content).
    pub async fn put_empty(&self, path: &str) -> Result<(), anyhow::Error> {
        self.send(
            self.client
                .put(self.url(path))
                .header(reqwest::header::CONTENT_LENGTH, 0),
        )
        .await?;
        Ok(())
    }

    pub async fn delete(&self, path: &str) -> Result<(), anyhow::Error> {
        self.send(self.client.delete(self.url(path))).await?;
        Ok(())
    }

    /// A GraphQL query (Canvas' /api/graphql); the `data` part of the
    /// answer. Errors Canvas reports in the answer become an error.
    pub async fn graphql(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<serde_json::Value, anyhow::Error> {
        let response = self
            .send(
                self.client
                    .post(self.url("/api/graphql"))
                    .json(&serde_json::json!({ "query": query, "variables": variables })),
            )
            .await?;
        let mut answer: serde_json::Value = parse_json(response, "/api/graphql").await?;
        if let Some(errors) = answer.get("errors").and_then(|e| e.as_array()) {
            if !errors.is_empty() && answer.get("data").is_none_or(|d| d.is_null()) {
                let messages: Vec<&str> = errors
                    .iter()
                    .filter_map(|e| e.get("message").and_then(|m| m.as_str()))
                    .collect();
                anyhow::bail!("Canvas refused the query: {}", messages.join("; "));
            }
        }
        Ok(answer
            .get_mut("data")
            .map(serde_json::Value::take)
            .unwrap_or_default())
    }

    /// An address that opens `path` (a Canvas web page) in a browser
    /// already signed in: a one-time sign-in link from
    /// /login/session_token, like the mobile app uses. Plain address if
    /// Canvas won't give one (then the browser may ask you to log in).
    pub async fn web_url(&self, path: &str) -> String {
        #[derive(Deserialize)]
        struct SessionToken {
            session_url: String,
        }
        let target = self.url(path);
        // Another website: signing in to Canvas is no use there.
        if !self.is_own(&target) {
            return target;
        }
        let Ok(mut address) = url::Url::parse(&self.url("/api/v1/login/session_token")) else {
            return target;
        };
        address.query_pairs_mut().append_pair("return_to", &target);
        match self.get::<SessionToken>(address.as_str()).await {
            Ok(token) if token.session_url.starts_with(&self.base_url) => token.session_url,
            _ => target,
        }
    }
}

async fn parse_json<T: DeserializeOwned>(
    response: Response,
    what: &str,
) -> Result<T, anyhow::Error> {
    let text = response.text().await?;
    serde_json::from_str(&text).with_context(|| {
        format!(
            "Canvas sent an unexpected answer for {}",
            what.split('?').next().unwrap_or(what)
        )
    })
}

/// Add per_page=100 (Canvas' usual maximum) unless the address has one.
fn with_per_page(url: &str) -> String {
    if url.contains("per_page=") {
        url.to_owned()
    } else if url.contains('?') {
        format!("{}&per_page=100", url)
    } else {
        format!("{}?per_page=100", url)
    }
}

/// The rel="next" address from a Link header, if any.
fn next_link(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get_all(reqwest::header::LINK)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|part| {
            let mut pieces = part.split(';');
            let url = pieces.next()?.trim().strip_prefix('<')?.strip_suffix('>')?;
            pieces
                .any(|p| {
                    let p = p.trim().to_ascii_lowercase();
                    p == "rel=\"next\"" || p == "rel=next"
                })
                .then(|| url.to_owned())
        })
}

/// A readable error from a failed Canvas request: its messages, if any.
pub async fn api_error(response: Response) -> anyhow::Error {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let mut messages = Vec::new();
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
        collect_messages(&json, &mut messages);
    }
    messages.dedup();
    let reason = match status.as_u16() {
        401 | 403 => "Canvas doesn't let you do that",
        404 => "Canvas couldn't find that (or it's hidden from you)",
        _ => "Canvas refused the request",
    };
    if messages.is_empty() {
        anyhow!("{} ({})", reason, status)
    } else {
        anyhow!("{}: {} ({})", reason, messages.join("; "), status)
    }
}

/// Canvas puts error text in "message" (and "error_description") fields,
/// at varying depths: {"errors":[{"message":..}]}, {"errors":{"name":[..]}}.
fn collect_messages(json: &serde_json::Value, out: &mut Vec<String>) {
    match json {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                match (key.as_str(), value) {
                    ("message" | "error_description", serde_json::Value::String(text)) => {
                        out.push(text.clone())
                    }
                    _ => collect_messages(value, out),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|v| collect_messages(v, out)),
        _ => {}
    }
}

/// Open a Canvas page (a path like "/courses/1", or an address) in the
/// default browser, signed in if Canvas allows.
pub async fn open_in_browser(canvas: &Canvas, path: &str) -> Result<(), anyhow::Error> {
    let url = with_spinner("Opening your browser", canvas.web_url(path)).await;
    preview::open_url(&url)
}

/// Download a Canvas file (its download address) into the current
/// folder as `name`, next to (not over) a file that's already there.
/// Returns where it went.
pub async fn save_file(
    canvas: &Canvas,
    url: &str,
    name: &str,
) -> Result<std::path::PathBuf, anyhow::Error> {
    use std::path::{Path, PathBuf};
    let name = safe_file_name(name);
    let mut path = PathBuf::from(&name);
    let mut n = 1;
    while path.exists() {
        let p = Path::new(&name);
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        path = match p.extension() {
            Some(ext) => PathBuf::from(format!("{} ({}).{}", stem, n, ext.to_string_lossy())),
            None => PathBuf::from(format!("{} ({})", stem, n)),
        };
        n += 1;
    }
    let bytes = with_spinner(format!("Downloading {}", name), async {
        canvas
            .send(canvas.download_request(url)?)
            .await?
            .bytes()
            .await
            .map_err(anyhow::Error::from)
    })
    .await?;
    std::fs::write(&path, &bytes).with_context(|| format!("Can't write {}", path.display()))?;
    Ok(path)
}

/// Plain text (what you typed) as HTML for Canvas: paragraphs at blank
/// lines, line breaks kept, < > & made safe.
pub fn text_to_html(text: &str) -> String {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let text = text.replace("\r\n", "\n");
    text.split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            format!(
                "<p>{}</p>",
                p.lines().map(escape).collect::<Vec<_>>().join("<br>")
            )
        })
        .collect()
}

/// A list entry that knows its place in the list (labels can repeat).
pub struct Numbered<T>(pub usize, pub T);

impl<T: Display> Display for Numbered<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.1.fmt(f)
    }
}

/// A spinner with a message, for while waiting on Canvas.
pub fn spinner(message: impl Into<std::borrow::Cow<'static, str>>) -> indicatif::ProgressBar {
    let spinner = indicatif::ProgressBar::new_spinner();
    spinner.set_message(message);
    spinner.enable_steady_tick(std::time::Duration::from_millis(100));
    spinner
}

/// Run `future` with a spinner showing `message`; the spinner disappears
/// when it's done.
pub async fn with_spinner<T>(
    message: impl Into<std::borrow::Cow<'static, str>>,
    future: impl std::future::Future<Output = T>,
) -> T {
    let spinner = spinner(message);
    let result = future.await;
    spinner.finish_and_clear();
    result
}

/// A name usable as a file or folder name: no "/" or NUL, not "." or "..".
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    match cleaned.as_str() {
        "" | "." | ".." => "_".to_owned(),
        _ => cleaned,
    }
}

/// Canvas HTML (announcements, descriptions) as plain text for a terminal.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    let mut link: Option<String> = None;
    let mut list_depth: usize = 0;
    let mut pre = false;

    fn newline(out: &mut String, count: usize) {
        let trimmed_len = out.trim_end_matches([' ', '\t']).len();
        out.truncate(trimmed_len);
        if out.is_empty() {
            return;
        }
        let have = out.len() - out.trim_end_matches('\n').len();
        for _ in have..count {
            out.push('\n');
        }
    }

    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map(|i| &after[i + 3..]).unwrap_or("");
            continue;
        }
        if rest.starts_with('<') {
            let Some(end) = rest.find('>') else {
                out.push_str(&decode_entities(rest));
                break;
            };
            let tag = &rest[1..end];
            rest = &rest[end + 1..];
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            match (name.as_str(), closing) {
                ("script" | "style", false) => {
                    let close = format!("</{}", name);
                    let lower = rest.to_ascii_lowercase();
                    rest = lower.find(&close).map(|i| &rest[i..]).unwrap_or("");
                }
                ("br", _) => {
                    let trimmed_len = out.trim_end_matches([' ', '\t']).len();
                    out.truncate(trimmed_len);
                    out.push('\n');
                }
                ("p" | "div" | "table" | "blockquote" | "section" | "article", _) => {
                    newline(&mut out, 2)
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", _) => newline(&mut out, 2),
                ("tr" | "dt" | "dd", _) => newline(&mut out, 1),
                ("td" | "th", false) => {
                    // Cells side by side: "a │ b │ c".
                    let line = out.rsplit('\n').next().unwrap_or("");
                    if !line.trim().is_empty() {
                        let trimmed_len = out.trim_end_matches([' ', '\t']).len();
                        out.truncate(trimmed_len);
                        out.push_str(" │ ");
                    }
                }
                ("hr", _) => {
                    newline(&mut out, 1);
                    out.push_str("────────");
                    newline(&mut out, 1);
                }
                ("ul" | "ol", false) => {
                    list_depth += 1;
                    newline(&mut out, 1);
                }
                ("ul" | "ol", true) => {
                    list_depth = list_depth.saturating_sub(1);
                    newline(&mut out, if list_depth == 0 { 2 } else { 1 });
                }
                ("li", false) => {
                    newline(&mut out, 1);
                    out.push_str(&"  ".repeat(list_depth.saturating_sub(1)));
                    out.push_str("• ");
                }
                ("pre", open) => {
                    pre = !open;
                    newline(&mut out, 2);
                }
                ("a", false) => link = attribute(tag, "href"),
                ("a", true) => {
                    if let Some(href) = link.take() {
                        if href.starts_with("http") && !out.ends_with(&href) {
                            out.push_str(&format!(" <{}>", href));
                        }
                    }
                }
                ("img", _) => {
                    if let Some(alt) = attribute(tag, "alt").filter(|a| !a.trim().is_empty()) {
                        out.push_str(&format!("[image: {}]", alt.trim()));
                    }
                }
                _ => {}
            }
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        let text = decode_entities(&rest[..end]);
        rest = &rest[end..];
        if pre {
            out.push_str(&text);
        } else {
            // HTML whitespace: any run of it is one space.
            let words: Vec<&str> = text.split_whitespace().collect();
            if text.starts_with(char::is_whitespace)
                && !out.is_empty()
                && !out.ends_with([' ', '\n'])
            {
                out.push(' ');
            }
            out.push_str(&words.join(" "));
            if !words.is_empty() && text.ends_with(char::is_whitespace) {
                out.push(' ');
            }
        }
    }
    let lines: Vec<&str> = out.lines().map(|l| l.trim_end()).collect();
    let mut text = lines.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim().to_owned()
}

/// Value of attribute `name` in the inside of a tag (`a href="..."`).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut search = 0;
    while let Some(found) = lower[search..].find(name) {
        let start = search + found;
        search = start + name.len();
        let before_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let after = lower[search..].trim_start();
        if !before_ok || !after.starts_with('=') {
            continue;
        }
        let value_start = tag.len() - after.len() + 1;
        let value = tag[value_start..].trim_start();
        let raw = match value.chars().next() {
            Some(q @ ('"' | '\'')) => value[1..].split(q).next().unwrap_or(""),
            _ => value.split_whitespace().next().unwrap_or(""),
        };
        return Some(decode_entities(raw));
    }
    None
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let entity_end = rest[1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
            .map(|j| j + 1)
            .unwrap_or(rest.len());
        let name = &rest[1..entity_end];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            "hellip" => Some('…'),
            "euro" => Some('€'),
            "rsquo" => Some('’'),
            "lsquo" => Some('‘'),
            "rdquo" => Some('”'),
            "ldquo" => Some('“'),
            _ => name.strip_prefix('#').and_then(|num| {
                match num.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse().ok(),
                }
                .and_then(char::from_u32)
            }),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[entity_end..];
                if rest.starts_with(';') {
                    rest = &rest[1..];
                }
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[derive(Debug, Hash, Clone, PartialEq, Eq)]
pub struct Course {
    pub name: String,
    pub id: u64,
    pub is_favorite: bool,
    css_color: Option<String>,
    created_at: Option<DateTime>,
    /// Announcements you haven't read (filled in by the caller; shown
    /// when more than 0).
    pub unread: usize,
    /// Not a current course: why ("ended · Fall 2025", ...).
    pub past: Option<String>,
    /// When its term ended, for sorting old courses.
    ended_at: Option<DateTime>,
}

#[derive(Deserialize, Debug)]
struct CourseResponse {
    id: u64,
    name: String,
    #[serde(default)]
    is_favorite: bool,
    created_at: Option<DateTime>,
    #[serde(default)]
    concluded: bool,
    term: Option<Term>,
    end_at: Option<DateTime>,
}

#[derive(Deserialize, Debug)]
struct Term {
    name: Option<String>,
    end_at: Option<DateTime>,
}

#[derive(Deserialize, Debug)]
struct ColorsResponse {
    custom_colors: HashMap<String, String>,
}

impl Display for Course {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [r, g, b] = self.color();
        write!(
            f,
            "{}{}{}",
            "█ ".truecolor(r, g, b),
            self.name,
            if self.is_favorite { " ★" } else { "" }.yellow()
        )?;
        if self.unread > 0 {
            write!(f, "  {}", format!("● {} new", self.unread).cyan().bold())?;
        }
        if let Some(past) = &self.past {
            write!(f, "  {}", format!("({})", past).dimmed())?;
        }
        Ok(())
    }
}

/// "● 1 new announcement", "● 3 new announcements".
pub fn unread_label(unread: usize) -> String {
    format!(
        "● {} new announcement{}",
        unread,
        if unread == 1 { "" } else { "s" }
    )
}

/// The course's color in Canvas (yours, if you picked one), as RGB.
async fn course_colors(canvas: &Canvas) -> HashMap<u64, String> {
    // Only for decoration: no colors if this fails.
    canvas
        .get::<ColorsResponse>("/api/v1/users/self/colors")
        .await
        .map(|colors| {
            colors
                .custom_colors
                .into_iter()
                .filter_map(|(k, v)| Some((k.strip_prefix("course_")?.parse().ok()?, v)))
                .collect()
        })
        .unwrap_or_default()
}

/// How many announcements you haven't read, per course. One small
/// request per course (only the unread ones come back), all at once.
/// Courses Canvas doesn't answer for are left out.
pub async fn unread_announcements(canvas: &Canvas, course_ids: &[u64]) -> HashMap<u64, usize> {
    use futures::StreamExt;
    futures::stream::iter(course_ids.iter().copied())
        .map(|id| async move {
            let topics = canvas
                .get_all::<ReadState>(format!(
                    "/api/v1/courses/{}/discussion_topics?only_announcements=true&filter_by=unread&per_page=100",
                    id
                ))
                .await
                .ok()?;
            Some((id, count_unread(&topics)))
        })
        .buffer_unordered(8)
        .filter_map(|x| async move { x })
        .collect()
        .await
}

/// Just whether an announcement (its own text) is read.
#[derive(Deserialize)]
struct ReadState {
    read_state: Option<String>,
}

/// How many are unread themselves. Canvas' `filter_by=unread` also
/// returns announcements you've read that have replies you haven't, and
/// "mark as read" (one or all) doesn't touch replies: counting those, the
/// count would never go to 0.
fn count_unread(topics: &[ReadState]) -> usize {
    topics
        .iter()
        .filter(|t| t.read_state.as_deref() == Some("unread"))
        .count()
}

/// Mark every announcement of a course as read (one request).
pub async fn mark_announcements_read(canvas: &Canvas, course_id: u64) -> Result<(), anyhow::Error> {
    canvas
        .put_empty(&format!(
            "/api/v1/courses/{}/discussion_topics/read_all?only_announcements=true",
            course_id
        ))
        .await
}

/// An announcement from your school (Canvas calls them global
/// announcements or account notifications).
#[derive(Deserialize, Debug, Clone)]
pub struct SchoolAnnouncement {
    pub id: u64,
    pub subject: Option<String>,
    pub message: Option<String>,
    pub start_at: Option<DateTime>,
    pub end_at: Option<DateTime>,
}

/// Your school's current announcements that you haven't closed.
pub async fn school_announcements(
    canvas: &Canvas,
) -> Result<Vec<SchoolAnnouncement>, anyhow::Error> {
    let mut list: Vec<SchoolAnnouncement> = canvas
        .get_all("/api/v1/accounts/self/account_notifications")
        .await?;
    list.sort_by_key(|a| std::cmp::Reverse(a.start_at));
    Ok(list)
}

/// Close (mark as read) a school announcement: Canvas stops showing it.
pub async fn close_school_announcement(canvas: &Canvas, id: u64) -> Result<(), anyhow::Error> {
    canvas
        .delete(&format!(
            "/api/v1/accounts/self/account_notifications/{}",
            id
        ))
        .await
}

const COURSE_INCLUDES: &str = "include[]=favorites&include[]=concluded&include[]=term";

impl Course {
    fn from_response(course: CourseResponse, colors: &HashMap<u64, String>) -> Course {
        let past =
            course
                .concluded
                .then(|| match course.term.as_ref().and_then(|t| t.name.clone()) {
                    Some(term) => format!("ended · {}", term),
                    None => "ended".to_owned(),
                });
        Course {
            css_color: colors.get(&course.id).cloned(),
            ended_at: course
                .term
                .as_ref()
                .and_then(|t| t.end_at)
                .or(course.end_at),
            name: course.name,
            id: course.id,
            is_favorite: course.is_favorite,
            created_at: course.created_at,
            unread: 0,
            past,
        }
    }

    /// The course's color as RGB (grey if it has none).
    pub fn color(&self) -> [u8; 3] {
        self.css_color
            .as_deref()
            .and_then(|c| csscolorparser::parse(c).ok())
            .map(|c| c.to_linear_rgba_u8())
            .map(|[r, g, b, _]| [r, g, b])
            .unwrap_or([128, 128, 128])
    }

    /// Your current courses, favorites first.
    pub async fn current(canvas: &Canvas) -> Result<Vec<Course>, anyhow::Error> {
        let (courses, colors) = futures::join!(
            canvas.get_all::<serde_json::Value>(format!("/api/v1/courses?{}", COURSE_INCLUDES)),
            course_colors(canvas),
        );
        let mut current: Vec<Course> = courses?
            .into_iter()
            // Courses you can't see the details of come back without a name.
            .filter_map(|v| serde_json::from_value::<CourseResponse>(v).ok())
            .map(|course| Course::from_response(course, &colors))
            .filter(|course| course.past.is_none())
            .collect();
        current.sort_by(|a, b| {
            b.is_favorite
                .cmp(&a.is_favorite)
                .then(a.created_at.cmp(&b.created_at))
        });
        Ok(current)
    }

    /// Every course Canvas lets you see: `current` first, then the others,
    /// most recently ended first.
    pub async fn all(canvas: &Canvas, current: &[Course]) -> Result<Vec<Course>, anyhow::Error> {
        // Canvas' plain list is only the current ones. Courses that ended
        // (by the course, or by the end of your enrollment) need asking for.
        let (by_course_state, by_enrollment, colors) = futures::join!(
            canvas.get_all::<serde_json::Value>(format!(
                "/api/v1/courses?state[]=available&state[]=completed&{}",
                COURSE_INCLUDES
            )),
            canvas.get_all::<serde_json::Value>(format!(
                "/api/v1/courses?enrollment_state=completed&{}",
                COURSE_INCLUDES
            )),
            course_colors(canvas),
        );
        if let (Err(e), Err(_)) = (&by_course_state, &by_enrollment) {
            return Err(anyhow!("Canvas didn't list your old courses: {:#}", e));
        }
        let mut others: Vec<Course> = Vec::new();
        for value in by_course_state
            .unwrap_or_default()
            .into_iter()
            .chain(by_enrollment.unwrap_or_default())
        {
            let Ok(response) = serde_json::from_value::<CourseResponse>(value) else {
                continue;
            };
            if current.iter().any(|c| c.id == response.id)
                || others.iter().any(|c| c.id == response.id)
            {
                continue;
            }
            let term = response.term.as_ref().and_then(|t| t.name.clone());
            let mut course = Course::from_response(response, &colors);
            if course.past.is_none() {
                course.past = Some(match term {
                    Some(term) => format!("not current · {}", term),
                    None => "not current".to_owned(),
                });
            }
            others.push(course);
        }
        others.sort_by(|a, b| {
            b.ended_at
                .or(b.created_at)
                .cmp(&a.ended_at.or(a.created_at))
        });
        Ok(current.iter().cloned().chain(others).collect())
    }

    /// Pick from all courses (old ones too). Esc: OperationCanceled.
    pub async fn pick_any(canvas: &Canvas, current: &[Course]) -> Result<Course, anyhow::Error> {
        let _web = ui::web("/courses");
        ui::page(&["Courses", "Other courses"]);
        let courses =
            with_spinner("Getting all your courses", Course::all(canvas, current)).await?;
        if courses.is_empty() {
            return Err(anyhow!("Canvas shows you no courses"));
        }
        let old = courses.iter().filter(|c| c.past.is_some()).count();
        ui::page(&["Courses", "Other courses"]);
        Ok(Select::new(
            &format!("All your courses ({} old), type to search:", old),
            courses,
        )
        .with_page_size(15)
        .prompt()?)
    }

    /// The course with this ID, or (None) the one you pick (for the
    /// commands; the menu has its own courses page).
    pub async fn fetch(course_id: Option<u64>, canvas: &Canvas) -> Result<Course, anyhow::Error> {
        if let Some(course_id) = course_id {
            let (course, colors) = with_spinner("Getting the course", async {
                futures::join!(
                    canvas.get::<CourseResponse>(format!(
                        "/api/v1/courses/{}?{}",
                        course_id, COURSE_INCLUDES
                    )),
                    course_colors(canvas),
                )
            })
            .await;
            let course = Course::from_response(course?, &colors);
            if !ui::active() {
                println!("✓ Found {course}");
            }
            return Ok(course);
        }

        let _web = ui::web("/courses");
        let current = with_spinner("Getting your courses", Course::current(canvas)).await?;
        if current.is_empty() {
            return Course::pick_any(canvas, &current).await;
        }
        const ALL: &str = "… Other courses";
        let mut choices: Vec<String> = current.iter().map(|c| c.to_string()).collect();
        choices.push(ALL.dimmed().to_string());
        ui::page(&["Courses"]);
        let choice = Select::new("Which course?", choices.clone())
            .with_page_size(15)
            .prompt()?;
        match choices.iter().position(|c| *c == choice) {
            Some(i) if i < current.len() => Ok(current[i].clone()),
            _ => Course::pick_any(canvas, &current).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_replies_dont_count() {
        let topics: Vec<ReadState> = serde_json::from_str(
            r#"[{"id":1,"read_state":"unread","unread_count":0},
                {"id":2,"read_state":"read","unread_count":3},
                {"id":3}]"#,
        )
        .unwrap();
        assert_eq!(count_unread(&topics), 1);
    }

    #[test]
    fn html_paragraphs_and_lists() {
        let html =
            "<p>Dear students,</p><p>The exam is on <strong>Friday</strong>&nbsp;at 9:00.</p>\
                    <ul><li>Bring your ID</li><li>No&nbsp;phones</li></ul><p>Good luck!</p>";
        assert_eq!(
            html_to_text(html),
            "Dear students,\n\nThe exam is on Friday at 9:00.\n\n• Bring your ID\n• No phones\n\nGood luck!"
        );
    }

    #[test]
    fn html_links_breaks_entities() {
        let html = "Slides: <a href=\"https://example.edu/s.pdf\">here</a><br>Q&amp;A &lt;3 &#8364;5 &#x41;";
        assert_eq!(
            html_to_text(html),
            "Slides: here <https://example.edu/s.pdf>\nQ&A <3 €5 A"
        );
    }

    #[test]
    fn html_tables() {
        let html = "<table><tr><th>Group</th><th>Qubit</th></tr>\
                    <tr><td>6</td><td>Silicon <b>spin</b></td></tr></table>";
        assert_eq!(html_to_text(html), "Group │ Qubit\n6 │ Silicon spin");
    }

    #[test]
    fn html_drops_scripts_and_comments() {
        let html = "<style>p{}</style><!-- x --><script>alert(1)</script><div>Hi</div>";
        assert_eq!(html_to_text(html), "Hi");
    }

    #[test]
    fn next_page_link() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::LINK,
            "<https://c.edu/api/v1/x?page=1>; rel=\"current\",<https://c.edu/api/v1/x?page=2>; rel=\"next\",<https://c.edu/api/v1/x?page=1>; rel=\"first\""
                .parse()
                .unwrap(),
        );
        assert_eq!(
            next_link(&headers).as_deref(),
            Some("https://c.edu/api/v1/x?page=2")
        );
        headers.insert(
            reqwest::header::LINK,
            "<https://c.edu/api/v1/x?page=1>; rel=\"current\""
                .parse()
                .unwrap(),
        );
        assert_eq!(next_link(&headers), None);
    }

    #[test]
    fn per_page_added_once() {
        assert_eq!(with_per_page("https://c/a"), "https://c/a?per_page=100");
        assert_eq!(
            with_per_page("https://c/a?x=1"),
            "https://c/a?x=1&per_page=100"
        );
        assert_eq!(
            with_per_page("https://c/a?per_page=5"),
            "https://c/a?per_page=5"
        );
    }

    #[test]
    fn error_messages() {
        let mut out = Vec::new();
        collect_messages(
            &serde_json::json!({"errors":[{"message":"Group is full"}]}),
            &mut out,
        );
        collect_messages(
            &serde_json::json!({"errors":{"name":[{"attribute":"name","message":"too long"}]}}),
            &mut out,
        );
        assert_eq!(out, vec!["Group is full", "too long"]);
    }

    #[test]
    fn text_becomes_html() {
        assert_eq!(
            text_to_html("Hi <all> & you,\nline two\n\n\nNew paragraph\n"),
            "<p>Hi &lt;all&gt; &amp; you,<br>line two</p><p>New paragraph</p>"
        );
    }

    #[test]
    fn own_addresses() {
        let canvas = Canvas::new("https://canvas.example.edu", "x").unwrap();
        assert!(canvas.is_own("/courses/1"));
        assert!(canvas.is_own("https://canvas.example.edu/courses/1"));
        assert!(!canvas.is_own("https://example.com/resource"));
        assert!(!canvas.is_own("http://canvas.example.edu/courses/1"));
    }

    #[test]
    fn file_names() {
        assert_eq!(safe_file_name("a/b.pdf"), "a_b.pdf");
        assert_eq!(safe_file_name(".."), "_");
        assert_eq!(safe_file_name(" Week 1 "), "Week 1");
    }
}
