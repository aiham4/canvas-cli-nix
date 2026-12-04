//! Screens: while the interactive menus run, canvas-cli uses the
//! terminal's alternate screen (like `less` or `vim`), and every page
//! replaces the previous one instead of being printed below it. Results of
//! what you did ("✓ Joined Group 2") are shown at the top of the next page,
//! and listed again in the normal terminal when you quit.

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
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
};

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

/// Wrap text to `width` columns, at spaces where possible.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut rest: Vec<char> = line.chars().collect();
        if rest.is_empty() {
            lines.push(String::new());
        }
        while !rest.is_empty() {
            if rest.len() <= width {
                lines.push(rest.iter().collect());
                break;
            }
            let cut = rest[..=width]
                .iter()
                .rposition(|c| *c == ' ')
                .filter(|i| *i > 0)
                .unwrap_or(width);
            lines.push(rest[..cut].iter().collect::<String>().trim_end().to_owned());
            rest = rest[cut..].to_vec();
            while rest.first() == Some(&' ') {
                rest.remove(0);
            }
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
        queue!(
            out,
            cursor::MoveTo(0, height.saturating_sub(1) as u16),
            Print(fit(&format!("↑↓ scroll  esc back{}", position), width).dim())
        )?;
        out.flush()?;

        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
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
    }

    #[test]
    fn fits() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit_left("abcdef", 4), "…def");
        assert_eq!(fit("abc", 4), "abc");
    }
}
