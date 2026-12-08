//! Screens: while the interactive menus run, canvas-cli uses the
//! terminal's alternate screen (like `less` or `vim`), and every page
//! replaces the previous one instead of being printed below it. Results of
//! what you did ("✓ Joined Group 2") are shown at the top of the next page,
//! and listed again in the normal terminal when you quit.
//!
//! Ctrl+B, on any page: open that page in your browser, signed in. Each
//! page says which Canvas web page it is with `web`.

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Print, Stylize},
    terminal::{self, ClearType},
};
use std::{
    io::{Stdout, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Mutex,
    },
};

pub use crate::prompt::{Confirm, MultiSelect, Select, Text};
use crate::Canvas;

/// The Canvas web pages of what's on screen, innermost last, with an id
/// each (see `WebPage`).
static WEB: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
static WEB_ID: AtomicU64 = AtomicU64::new(0);
/// The Canvas to make signed-in links with (the newest connection).
static CANVAS: Mutex<Option<Canvas>> = Mutex::new(None);

/// While this is kept, Ctrl+B opens its page (see `web`). Pages inside it
/// set their own; when they end (drop theirs), this one counts again.
#[must_use = "the page counts only while this is kept"]
pub struct WebPage(u64);

impl Drop for WebPage {
    fn drop(&mut self) {
        WEB.lock().unwrap().retain(|(id, _)| *id != self.0);
    }
}

/// Say which Canvas web page is on screen, for Ctrl+B: `path` is a
/// Canvas address like "/courses/1/modules", or a full one.
pub fn web(path: impl Into<String>) -> WebPage {
    let id = WEB_ID.fetch_add(1, Ordering::SeqCst);
    WEB.lock().unwrap().push((id, path.into()));
    WebPage(id)
}

/// The Canvas web page on screen, if any.
pub fn web_page() -> Option<String> {
    WEB.lock().unwrap().last().map(|(_, path)| path.clone())
}

/// Use this connection for Ctrl+B's signed-in links (Canvas::new does).
pub(crate) fn set_canvas(canvas: &Canvas) {
    *CANVAS.lock().unwrap() = Some(canvas.clone());
}

/// ", ctrl+b browser" for help lines, when Ctrl+B can do something.
pub fn browser_hint() -> &'static str {
    if CANVAS.lock().unwrap().is_some() {
        ", ctrl+b browser"
    } else {
        ""
    }
}

/// Ctrl+B?
pub fn is_browser_key(key: &event::KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('b')
}

/// Open `path` (the page on screen if None; the Canvas dashboard if no
/// page is known) in the browser, signed in. Returns a message saying how
/// it went. For sync code running in the (multi-threaded) tokio runtime,
/// like the prompts and full-screen pages.
pub fn open_web_page_at(path: Option<String>) -> String {
    let Some(canvas) = CANVAS.lock().unwrap().clone() else {
        return "✗ Not signed in to Canvas".to_owned();
    };
    let path = path.or_else(web_page).unwrap_or_else(|| "/".to_owned());
    let url = match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(canvas.web_url(&path))),
        Err(_) => canvas.url(&path),
    };
    match crate::preview::open_url(&url) {
        Ok(()) => "✓ Opened this page in your browser".to_owned(),
        Err(e) => format!("✗ {:#}", e),
    }
}

/// Open the page on screen in the browser (see `open_web_page_at`).
pub fn open_web_page() -> String {
    open_web_page_at(None)
}

/// Run `f` (an editor, say) on the normal screen, out of the full-screen
/// session for a moment.
pub fn suspended<T>(f: impl FnOnce() -> T) -> T {
    if !active() {
        return f();
    }
    let _ = execute!(std::io::stdout(), terminal::LeaveAlternateScreen);
    let result = f();
    let _ = execute!(std::io::stdout(), terminal::EnterAlternateScreen);
    result
}

/// Whether the full-screen session is on.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// How many RawScreens are open (one inside another changes nothing).
static RAW_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Messages for the top of the next page.
static NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Every message of the session, printed when it ends.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// The full-screen session; ends (back to the normal terminal) on drop.
pub struct Session {
    owner: bool,
}

impl Session {
    /// Start the full-screen session (does nothing if it's already on, or
    /// if this isn't a terminal).
    pub fn start() -> Result<Session, anyhow::Error> {
        use std::io::IsTerminal;
        if active() || !std::io::stdout().is_terminal() {
            return Ok(Session { owner: false });
        }
        execute!(std::io::stdout(), terminal::EnterAlternateScreen)?;
        ACTIVE.store(true, Ordering::SeqCst);
        Ok(Session { owner: true })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.owner {
            return;
        }
        let _ = execute!(
            std::io::stdout(),
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
        ACTIVE.store(false, Ordering::SeqCst);
        NOTICES.lock().unwrap().clear();
        for line in LOG.lock().unwrap().drain(..) {
            println!("{}", line);
        }
    }
}

/// Report something that happened: on the next page during the session,
/// right away otherwise.
pub fn say(message: impl Into<String>) {
    let message = message.into();
    if active() {
        NOTICES.lock().unwrap().push(message.clone());
        LOG.lock().unwrap().push(message);
    } else {
        println!("{}", message);
    }
}

/// The messages for the next page (taken: shown once), for screens that
/// draw themselves.
pub fn take_notices() -> Vec<String> {
    NOTICES.lock().unwrap().drain(..).collect()
}

/// Start a new page: clear the screen and show where you are
/// (`crumbs` joined with ›) and the latest messages. Nothing outside the
/// session.
pub fn page(crumbs: &[&str]) {
    if !active() {
        return;
    }
    let mut out = std::io::stdout();
    let width = terminal::size().map(|(w, _)| w as usize).unwrap_or(80);
    let _ = queue!(
        out,
        terminal::Clear(ClearType::All),
        terminal::Clear(ClearType::Purge),
        cursor::MoveTo(0, 0)
    );
    let title = crumbs.join(" › ");
    let _ = queue!(
        out,
        Print(fit_left(&title, width).bold()),
        Print("\r\n"),
        Print("─".repeat(width.min(80)).dim()),
        Print("\r\n")
    );
    let notices: Vec<String> = NOTICES.lock().unwrap().drain(..).collect();
    for notice in &notices {
        let _ = queue!(out, Print(notice), Print("\r\n"));
    }
    if !notices.is_empty() {
        let _ = queue!(out, Print("\r\n"));
    }
    let _ = out.flush();
}

/// Cut `text` to at most `width` characters (with … if cut).
pub fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_owned()
    } else if width == 0 {
        String::new()
    } else {
        let mut cut: String = text.chars().take(width - 1).collect();
        cut.push('…');
        cut
    }
}

/// Like `fit`, but keeps the end (for paths: where you are).
pub fn fit_left(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        text.to_owned()
    } else if width == 0 {
        String::new()
    } else {
        let mut cut = String::from("…");
        cut.extend(text.chars().skip(count - (width - 1)));
        cut
    }
}

/// Raw mode (keys one by one, no echo) and a hidden cursor, on the
/// alternate screen (its own one if the session isn't on); undone on drop.
/// Inside another RawScreen it changes nothing.
pub struct RawScreen {
    pub out: Stdout,
    own_screen: bool,
    outer: bool,
}

impl RawScreen {
    pub fn enter() -> Result<RawScreen, anyhow::Error> {
        let mut out = std::io::stdout();
        if RAW_DEPTH.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(RawScreen {
                out,
                own_screen: false,
                outer: false,
            });
        }
        let own_screen = !active();
        let mut screen = RawScreen {
            out: std::io::stdout(),
            own_screen: false,
            outer: true,
        };
        terminal::enable_raw_mode()?;
        if own_screen {
            execute!(out, terminal::EnterAlternateScreen)?;
            screen.own_screen = true;
        }
        execute!(out, cursor::Hide)?;
        Ok(screen)
    }
}

impl Drop for RawScreen {
    fn drop(&mut self) {
        RAW_DEPTH.fetch_sub(1, Ordering::SeqCst);
        if !self.outer {
            return;
        }
        let _ = execute!(self.out, cursor::Show);
        if self.own_screen {
            let _ = execute!(self.out, terminal::LeaveAlternateScreen);
        } else {
            let _ = execute!(
                self.out,
                terminal::Clear(ClearType::All),
                cursor::MoveTo(0, 0)
            );
        }
        let _ = terminal::disable_raw_mode();
    }
}

/// Clear the screen and draw the header (`crumbs` and a rule), in raw mode.
pub fn header(out: &mut Stdout, crumbs: &[&str], width: usize) -> std::io::Result<()> {
    queue!(
        out,
        terminal::Clear(ClearType::All),
        cursor::MoveTo(0, 0),
        Print(fit_left(&crumbs.join(" › "), width).bold()),
        Print("\r\n"),
        Print("─".repeat(width.min(80)).dim()),
        Print("\r\n")
    )
}

/// Wrap text to `width` columns, at spaces where possible. A line that
/// starts with spaces keeps them on its continuation lines (for replies
/// and lists).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut lines = Vec::new();
    for line in text.lines() {
        let indent = line
            .chars()
            .take_while(|c| *c == ' ')
            .count()
            .min(width / 2);
        let mut rest: Vec<char> = line.chars().collect();
        if rest.is_empty() {
            lines.push(String::new());
        }
        let mut first = true;
        while !rest.is_empty() {
            let pad = if first { 0 } else { indent };
            let room = width - pad;
            if rest.len() <= room {
                lines.push(" ".repeat(pad) + &rest.iter().collect::<String>());
                break;
            }
            let cut = rest[..=room]
                .iter()
                .rposition(|c| *c == ' ')
                .filter(|i| *i > 0 && rest[..*i].iter().any(|c| *c != ' '))
                .unwrap_or(room);
            lines.push(" ".repeat(pad) + rest[..cut].iter().collect::<String>().trim_end());
            rest = rest[cut..].to_vec();
            while rest.first() == Some(&' ') {
                rest.remove(0);
            }
            first = false;
        }
    }
    lines
}

/// A page of text to read: `heading` (bold), `meta` (dimmed lines under
/// it) and `body`, scrollable. Esc, q, enter or < go back; Ctrl-C gives
/// InquireError::OperationInterrupted.
pub fn view(
    crumbs: &[&str],
    heading: &str,
    meta: &[String],
    body: &str,
) -> Result<(), anyhow::Error> {
    let mut screen = RawScreen::enter()?;
    let mut top = 0usize;
    let mut message: Option<String> = None;
    loop {
        let (width, height) = terminal::size()?;
        let (width, height) = (width as usize, height as usize);
        let mut lines: Vec<(String, u8)> = Vec::new(); // 0 plain, 1 bold, 2 dim
        lines.extend(wrap(heading, width).into_iter().map(|l| (l, 1)));
        for m in meta {
            lines.extend(wrap(m, width).into_iter().map(|l| (l, 2)));
        }
        lines.push((String::new(), 0));
        lines.extend(wrap(body, width).into_iter().map(|l| (l, 0)));

        // Two lines of header, one of footer.
        let rows = height.saturating_sub(3).max(1);
        let max_top = lines.len().saturating_sub(rows);
        top = top.min(max_top);

        let out = &mut screen.out;
        header(out, crumbs, width)?;
        for (line, style) in lines.iter().skip(top).take(rows) {
            let line = fit(line, width);
            match style {
                1 => queue!(out, Print(line.bold()))?,
                2 => queue!(out, Print(line.dim()))?,
                _ => queue!(out, Print(line))?,
            }
            queue!(out, Print("\r\n"))?;
        }
        let position = if lines.len() > rows {
            format!(
                "  lines {}–{} of {}",
                top + 1,
                (top + rows).min(lines.len()),
                lines.len()
            )
        } else {
            String::new()
        };
        queue!(out, cursor::MoveTo(0, height.saturating_sub(1) as u16))?;
        match message.take() {
            Some(message) => queue!(out, Print(fit(&message, width).yellow()))?,
            None => queue!(
                out,
                Print(
                    fit(
                        &format!(
                            "↑↓ scroll  esc back{}{}",
                            if browser_hint().is_empty() {
                                ""
                            } else {
                                "  ctrl+b browser"
                            },
                            position
                        ),
                        width
                    )
                    .dim()
                )
            )?,
        }
        out.flush()?;

        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if is_browser_key(&key) {
            message = Some(open_web_page());
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('c') {
                return Err(inquire::InquireError::OperationInterrupted.into());
            }
            continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => top = top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => top = (top + 1).min(max_top),
            KeyCode::PageUp | KeyCode::Char('b') => top = top.saturating_sub(rows),
            KeyCode::PageDown | KeyCode::Char(' ') => top = (top + rows).min(max_top),
            KeyCode::Home | KeyCode::Char('g') => top = 0,
            KeyCode::End | KeyCode::Char('G') => top = max_top,
            KeyCode::Esc
            | KeyCode::Char('q')
            | KeyCode::Enter
            | KeyCode::Char('<')
            | KeyCode::Left
            | KeyCode::Backspace => return Ok(()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_at_spaces() {
        assert_eq!(
            wrap("the quick brown fox jumps", 10),
            ["the quick", "brown fox", "jumps"]
        );
        assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
        assert_eq!(wrap("abcdefghijklmno", 10), ["abcdefghij", "klmno"]);
        assert_eq!(
            wrap("    one two three four", 12),
            ["    one two", "    three", "    four"]
        );
    }

    #[test]
    fn web_pages_nest() {
        let outer = web("/courses/1");
        {
            let _inner = web("/courses/1/modules");
            assert_eq!(web_page().as_deref(), Some("/courses/1/modules"));
        }
        assert_eq!(web_page().as_deref(), Some("/courses/1"));
        drop(outer);
    }

    #[test]
    fn fits() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit_left("abcdef", 4), "…def");
        assert_eq!(fit("abc", 4), "abc");
    }
}
