//! The questions canvas-cli asks: pick from a list (`Select`, or several
//! with `MultiSelect`), yes or no (`Confirm`), type something (`Text`).
//! They look and work like the `inquire` prompts canvas-cli used before,
//! but canvas-cli draws them itself so that Ctrl+B works in every one:
//! it opens the page you're on in your browser (see `ui::web`).
//!
//! Errors are `inquire::InquireError`s, as before: Esc gives
//! `OperationCanceled`, Ctrl+C `OperationInterrupted`.

use crate::ui;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    queue,
    style::{Print, Stylize},
    terminal::{self, ClearType},
};
use inquire::InquireError;
use std::{
    fmt::Display,
    io::{IsTerminal, Stdout, Write},
};
use unicode_width::UnicodeWidthChar;

type Result<T> = std::result::Result<T, InquireError>;

/// Visible width of `text`, skipping color codes.
fn visible_width(text: &str) -> usize {
    let mut width = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            skip_escape(&mut chars);
        } else {
            width += c.width().unwrap_or(0);
        }
    }
    width
}

/// After an ESC: skip the rest of a color (CSI) code.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut code = String::new();
    if chars.peek() == Some(&'[') {
        code.push(chars.next().unwrap());
        for c in chars.by_ref() {
            code.push(c);
            if ('@'..='~').contains(&c) {
                break;
            }
        }
    }
    code
}

/// Cut `text` (which may have color codes) to `width` columns, with …
/// if cut.
fn fit_colored(text: &str, width: usize) -> String {
    if visible_width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            out.push_str(&skip_escape(&mut chars));
            continue;
        }
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push_str("\x1b[0m…");
    out
}

/// `text` without color codes.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            skip_escape(&mut chars);
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether every word of `filter` is in `label` (ignoring case).
fn matches(label_lower: &str, filter: &str) -> bool {
    filter
        .to_lowercase()
        .split_whitespace()
        .all(|word| label_lower.contains(word))
}

/// The lines of a question, drawn below what's on screen and redrawn in
/// place; raw mode (keys one by one) while it's there.
struct Area {
    out: Stdout,
    /// Lines drawn last time.
    lines: usize,
    was_raw: bool,
}

impl Area {
    fn start() -> Result<Area> {
        if !std::io::stdin().is_terminal() {
            return Err(InquireError::NotTTY);
        }
        let was_raw = terminal::is_raw_mode_enabled()?;
        terminal::enable_raw_mode()?;
        let mut out = std::io::stdout();
        queue!(out, cursor::Hide)?;
        Ok(Area {
            out,
            lines: 0,
            was_raw,
        })
    }

    fn width() -> usize {
        terminal::size()
            .map(|(w, _)| w as usize)
            .unwrap_or(80)
            .max(10)
    }

    fn height() -> usize {
        terminal::size()
            .map(|(_, h)| h as usize)
            .unwrap_or(24)
            .max(3)
    }

    /// Replace what was drawn with `lines` (each is cut to the width).
    fn draw(&mut self, lines: &[String]) -> Result<()> {
        let width = Area::width() - 1;
        if self.lines > 1 {
            queue!(
                self.out,
                cursor::MoveToPreviousLine((self.lines - 1) as u16)
            )?;
        } else {
            queue!(self.out, cursor::MoveToColumn(0))?;
        }
        queue!(self.out, terminal::Clear(ClearType::FromCursorDown))?;
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                queue!(self.out, Print("\r\n"))?;
            }
            queue!(self.out, Print(fit_colored(line, width)))?;
        }
        self.out.flush()?;
        self.lines = lines.len();
        Ok(())
    }

    /// Leave one line saying what was answered.
    fn finish(mut self, line: String) -> Result<()> {
        self.draw(&[line])?;
        queue!(self.out, Print("\r\n"))?;
        self.out.flush()?;
        Ok(())
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        if !self.was_raw {
            let _ = crossterm::execute!(self.out, cursor::Show);
            let _ = terminal::disable_raw_mode();
        }
    }
}

/// The next key press (not releases; other events give None, e.g. a
/// resize, to redraw).
fn next_key() -> Result<Option<KeyEvent>> {
    match event::read()? {
        Event::Key(key) if key.kind != KeyEventKind::Release => Ok(Some(key)),
        _ => Ok(None),
    }
}

/// What a key means to every question, if anything.
enum Common {
    Cancel,
    Interrupt,
    /// Opened the page in the browser (or not): the message.
    Browser(String),
}

fn common(key: &KeyEvent) -> Option<Common> {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return match key.code {
            KeyCode::Char('c') => Some(Common::Interrupt),
            KeyCode::Char('b') => Some(Common::Browser(ui::open_web_page())),
            _ => None,
        };
    }
    match key.code {
        KeyCode::Esc => Some(Common::Cancel),
        _ => None,
    }
}

/// A typed character (no Ctrl/Alt), if it is one.
fn typed(key: &KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            Some(c)
        }
        _ => None,
    }
}

fn question(message: &str) -> String {
    format!("{} {}", "?".green(), message.bold())
}

fn answered(message: &str, answer: &str) -> String {
    format!("{} {} {}", ">".green(), message, answer.cyan())
}

/// The help line: `help`, or a message (from Ctrl+B) instead.
fn help_line(help: &str, message: &Option<String>) -> String {
    match message {
        Some(message) => message.clone().yellow().to_string(),
        None => format!("[{}{}]", help, ui::browser_hint())
            .dim()
            .to_string(),
    }
}

/// The options and where you are in them, shared by Select and
/// MultiSelect.
struct List {
    labels: Vec<String>,
    lower: Vec<String>,
    filter: String,
    /// Indices of the options that match the filter.
    shown: Vec<usize>,
    /// Position in `shown`.
    cursor: usize,
    /// First of `shown` on screen.
    offset: usize,
}

impl List {
    fn new<T: Display>(options: &[T], start: usize) -> List {
        let labels: Vec<String> = options.iter().map(|o| o.to_string()).collect();
        let lower = labels.iter().map(|l| plain(l).to_lowercase()).collect();
        let shown: Vec<usize> = (0..labels.len()).collect();
        List {
            cursor: start.min(labels.len().saturating_sub(1)),
            labels,
            lower,
            filter: String::new(),
            shown,
            offset: 0,
        }
    }

    fn current(&self) -> Option<usize> {
        self.shown.get(self.cursor).copied()
    }

    fn refilter(&mut self) {
        let was = self.current();
        self.shown = (0..self.labels.len())
            .filter(|&i| matches(&self.lower[i], &self.filter))
            .collect();
        self.cursor = was
            .and_then(|w| self.shown.iter().position(|&i| i == w))
            .unwrap_or(0);
    }

    /// Move or filter; true if the key was one of those.
    fn handle(&mut self, key: &KeyEvent, page: usize, space_types: bool) -> bool {
        let len = self.shown.len();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => {
                self.cursor = if self.cursor == 0 {
                    len.saturating_sub(1)
                } else {
                    self.cursor - 1
                }
            }
            KeyCode::Char('p') if ctrl => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down => {
                self.cursor = if self.cursor + 1 >= len {
                    0
                } else {
                    self.cursor + 1
                }
            }
            KeyCode::Char('n') if ctrl => {
                self.cursor = (self.cursor + 1).min(len.saturating_sub(1))
            }
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(page),
            KeyCode::PageDown => self.cursor = (self.cursor + page).min(len.saturating_sub(1)),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len.saturating_sub(1),
            KeyCode::Backspace => {
                self.filter.pop();
                self.refilter();
            }
            KeyCode::Char('u') if ctrl => {
                self.filter.clear();
                self.refilter();
            }
            _ => match typed(key) {
                Some(' ') if !space_types => return false,
                Some(c) => {
                    self.filter.push(c);
                    self.refilter();
                }
                None => return false,
            },
        }
        true
    }

    /// The lines for the options on screen; `mark` is put before each
    /// (for MultiSelect's ticks).
    fn lines(&mut self, page: usize, mark: impl Fn(usize) -> String) -> Vec<String> {
        if self.cursor < self.offset {
            self.offset = self.cursor;
        }
        if self.cursor >= self.offset + page {
            self.offset = self.cursor + 1 - page;
        }
        self.offset = self.offset.min(self.shown.len().saturating_sub(page));
        let mut lines = Vec::new();
        if self.shown.is_empty() {
            lines.push("  (nothing matches)".dim().to_string());
        }
        let end = (self.offset + page).min(self.shown.len());
        for position in self.offset..end {
            let i = self.shown[position];
            let pointer = if position == self.cursor {
                ">".cyan().bold().to_string()
            } else {
                " ".to_owned()
            };
            // Arrows at the edges when there's more above or below.
            let more = if position == self.offset && self.offset > 0 {
                "↑".dim().to_string()
            } else if position + 1 == end && end < self.shown.len() {
                "↓".dim().to_string()
            } else {
                " ".to_owned()
            };
            let label = if position == self.cursor {
                // Keep the option's own colors; make the rest cyan.
                format!(
                    "\x1b[36m{}\x1b[0m",
                    self.labels[i].replace("\x1b[0m", "\x1b[0m\x1b[36m")
                )
            } else {
                self.labels[i].clone()
            };
            lines.push(format!("{}{}{}{}", pointer, more, mark(i), label));
        }
        lines
    }

    /// How many options fit: at most `wanted`, leaving room for the
    /// question, the help line and a line above.
    fn page(wanted: usize) -> usize {
        wanted.min(Area::height().saturating_sub(3)).max(1)
    }
}

/// Pick one of a list. Type to filter it.
pub struct Select<'a, T> {
    message: &'a str,
    options: Vec<T>,
    start: usize,
    page_size: usize,
    help: Option<&'a str>,
}

impl<'a, T: Display> Select<'a, T> {
    pub fn new(message: &'a str, options: Vec<T>) -> Self {
        Select {
            message,
            options,
            start: 0,
            page_size: 7,
            help: None,
        }
    }

    pub fn with_starting_cursor(mut self, start: usize) -> Self {
        self.start = start;
        self
    }

    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size;
        self
    }

    pub fn with_help_message(mut self, help: &'a str) -> Self {
        self.help = Some(help);
        self
    }

    /// The chosen option; Esc gives None.
    pub fn prompt_skippable(self) -> Result<Option<T>> {
        match self.prompt() {
            Ok(choice) => Ok(Some(choice)),
            Err(InquireError::OperationCanceled) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn prompt(mut self) -> Result<T> {
        if self.options.is_empty() {
            return Err(InquireError::InvalidConfiguration(
                "Nothing to choose from".to_owned(),
            ));
        }
        let mut list = List::new(&self.options, self.start);
        let mut area = Area::start()?;
        let help = self
            .help
            .unwrap_or("↑↓ to move, enter to select, type to filter");
        let mut message: Option<String> = None;
        loop {
            let page = List::page(self.page_size);
            let mut lines = vec![format!("{} {}", question(self.message), list.filter)];
            lines.extend(list.lines(page, |_| String::new()));
            lines.push(help_line(help, &message));
            area.draw(&lines)?;

            let Some(key) = next_key()? else {
                continue;
            };
            message = None;
            match common(&key) {
                Some(Common::Cancel) => {
                    area.finish(answered(self.message, "<canceled>"))?;
                    return Err(InquireError::OperationCanceled);
                }
                Some(Common::Interrupt) => return Err(InquireError::OperationInterrupted),
                Some(Common::Browser(text)) => {
                    message = Some(text);
                    continue;
                }
                None => {}
            }
            if key.code == KeyCode::Enter {
                if let Some(i) = list.current() {
                    area.finish(answered(self.message, &plain(&list.labels[i])))?;
                    return Ok(self.options.swap_remove(i));
                }
                continue;
            }
            list.handle(&key, page, true);
        }
    }
}

/// Tick any number of a list (space), then enter.
pub struct MultiSelect<'a, T> {
    message: &'a str,
    options: Vec<T>,
    ticked: Vec<bool>,
    page_size: usize,
}

impl<'a, T: Display> MultiSelect<'a, T> {
    pub fn new(message: &'a str, options: Vec<T>) -> Self {
        let ticked = vec![false; options.len()];
        MultiSelect {
            message,
            options,
            ticked,
            page_size: 7,
        }
    }

    /// Ticked at the start (indices).
    pub fn with_default(mut self, ticked: &[usize]) -> Self {
        for &i in ticked {
            if let Some(t) = self.ticked.get_mut(i) {
                *t = true;
            }
        }
        self
    }

    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size;
        self
    }

    /// The ticked options, in their order in the list.
    pub fn prompt(mut self) -> Result<Vec<T>> {
        if self.options.is_empty() {
            return Ok(Vec::new());
        }
        let mut list = List::new(&self.options, 0);
        let mut area = Area::start()?;
        let mut message: Option<String> = None;
        loop {
            let page = List::page(self.page_size);
            let mut lines = vec![format!("{} {}", question(self.message), list.filter)];
            let ticked = self.ticked.clone();
            lines.extend(list.lines(page, |i| {
                if ticked[i] {
                    "[x] ".green().to_string()
                } else {
                    "[ ] ".to_owned()
                }
            }));
            lines.push(help_line(
                "↑↓ to move, space to tick, → all, ← none, type to filter, enter when done",
                &message,
            ));
            area.draw(&lines)?;

            let Some(key) = next_key()? else {
                continue;
            };
            message = None;
            match common(&key) {
                Some(Common::Cancel) => {
                    area.finish(answered(self.message, "<canceled>"))?;
                    return Err(InquireError::OperationCanceled);
                }
                Some(Common::Interrupt) => return Err(InquireError::OperationInterrupted),
                Some(Common::Browser(text)) => {
                    message = Some(text);
                    continue;
                }
                None => {}
            }
            match key.code {
                KeyCode::Enter => break,
                KeyCode::Char(' ') if typed(&key).is_some() => {
                    if let Some(i) = list.current() {
                        self.ticked[i] = !self.ticked[i];
                    }
                }
                KeyCode::Right => list.shown.iter().for_each(|&i| self.ticked[i] = true),
                KeyCode::Left => list.shown.iter().for_each(|&i| self.ticked[i] = false),
                _ => {
                    list.handle(&key, page, false);
                }
            }
        }
        let names: Vec<String> = (0..self.options.len())
            .filter(|&i| self.ticked[i])
            .map(|i| plain(&list.labels[i]))
            .collect();
        area.finish(answered(self.message, &names.join(", ")))?;
        let ticked = self.ticked;
        Ok(self
            .options
            .into_iter()
            .zip(ticked)
            .filter_map(|(option, t)| t.then_some(option))
            .collect())
    }
}

/// Yes or no.
pub struct Confirm<'a> {
    message: &'a str,
    default: Option<bool>,
}

impl<'a> Confirm<'a> {
    pub fn new(message: &'a str) -> Self {
        Confirm {
            message,
            default: None,
        }
    }

    pub fn with_default(mut self, default: bool) -> Self {
        self.default = Some(default);
        self
    }

    pub fn prompt(self) -> Result<bool> {
        let mut area = Area::start()?;
        let choices = match self.default {
            Some(true) => "(Y/n)",
            Some(false) => "(y/N)",
            None => "(y/n)",
        };
        let mut message: Option<String> = None;
        loop {
            let mut lines = vec![format!("{} {}", question(self.message), choices.dim())];
            if message.is_some() || !ui::browser_hint().is_empty() {
                lines.push(help_line("y or n", &message));
            }
            area.draw(&lines)?;

            let Some(key) = next_key()? else {
                continue;
            };
            message = None;
            match common(&key) {
                Some(Common::Cancel) => {
                    area.finish(answered(self.message, "<canceled>"))?;
                    return Err(InquireError::OperationCanceled);
                }
                Some(Common::Interrupt) => return Err(InquireError::OperationInterrupted),
                Some(Common::Browser(text)) => {
                    message = Some(text);
                    continue;
                }
                None => {}
            }
            let answer = match (key.code, typed(&key)) {
                (_, Some('y' | 'Y')) => Some(true),
                (_, Some('n' | 'N')) => Some(false),
                (KeyCode::Enter, _) => self.default,
                _ => None,
            };
            if let Some(answer) = answer {
                area.finish(answered(self.message, if answer { "Yes" } else { "No" }))?;
                return Ok(answer);
            }
        }
    }
}

/// A line of text.
pub struct Text<'a> {
    message: &'a str,
    initial: String,
    help: Option<&'a str>,
}

impl<'a> Text<'a> {
    pub fn new(message: &'a str) -> Self {
        Text {
            message,
            initial: String::new(),
            help: None,
        }
    }

    pub fn with_initial_value(mut self, initial: &str) -> Self {
        self.initial = initial.to_owned();
        self
    }

    pub fn with_help_message(mut self, help: &'a str) -> Self {
        self.help = Some(help);
        self
    }

    pub fn prompt(self) -> Result<String> {
        let mut area = Area::start()?;
        let mut text: Vec<char> = self.initial.chars().collect();
        let mut at = text.len();
        let mut message: Option<String> = None;
        loop {
            // The text with a block for the cursor; the end of it if it's
            // too long.
            let head = format!("{} ", question(self.message));
            let room = Area::width()
                .saturating_sub(visible_width(&head) + 2)
                .max(5);
            let start = (at + 1).saturating_sub(room);
            let mut shown = String::new();
            for (i, c) in text.iter().enumerate().skip(start).take(room) {
                if i == at {
                    shown.push_str(&c.to_string().reverse().to_string());
                } else {
                    shown.push(*c);
                }
            }
            if at == text.len() {
                shown.push_str(&" ".reverse().to_string());
            }
            let mut lines = vec![format!("{}{}", head, shown)];
            if let Some(help) = self.help {
                lines.push(help_line(help, &message));
            } else if message.is_some() || !ui::browser_hint().is_empty() {
                lines.push(help_line("enter when done, esc to cancel", &message));
            }
            area.draw(&lines)?;

            let Some(key) = next_key()? else {
                continue;
            };
            message = None;
            match common(&key) {
                Some(Common::Cancel) => {
                    area.finish(answered(self.message, "<canceled>"))?;
                    return Err(InquireError::OperationCanceled);
                }
                Some(Common::Interrupt) => return Err(InquireError::OperationInterrupted),
                Some(Common::Browser(text)) => {
                    message = Some(text);
                    continue;
                }
                None => {}
            }
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Enter => {
                    let text: String = text.into_iter().collect();
                    area.finish(answered(self.message, &text))?;
                    return Ok(text);
                }
                KeyCode::Backspace if at > 0 => {
                    at -= 1;
                    text.remove(at);
                }
                KeyCode::Delete if at < text.len() => {
                    text.remove(at);
                }
                KeyCode::Left => at = at.saturating_sub(1),
                KeyCode::Right => at = (at + 1).min(text.len()),
                KeyCode::Home => at = 0,
                KeyCode::Char('a') if ctrl => at = 0,
                KeyCode::End => at = text.len(),
                KeyCode::Char('e') if ctrl => at = text.len(),
                KeyCode::Char('u') if ctrl => {
                    text.drain(..at);
                    at = 0;
                }
                KeyCode::Char('w') if ctrl => {
                    // Delete the word before the cursor.
                    let mut start = at;
                    while start > 0 && text[start - 1] == ' ' {
                        start -= 1;
                    }
                    while start > 0 && text[start - 1] != ' ' {
                        start -= 1;
                    }
                    text.drain(start..at);
                    at = start;
                }
                _ => {
                    if let Some(c) = typed(&key) {
                        text.insert(at, c);
                        at += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_skip_colors() {
        let red = "\x1b[31mabc\x1b[0m";
        assert_eq!(visible_width(red), 3);
        assert_eq!(plain(red), "abc");
        assert_eq!(visible_width("日本"), 4);
        assert_eq!(plain(&fit_colored("\x1b[1mabcdef\x1b[0m", 4)), "abc…");
        assert_eq!(fit_colored("abc", 4), "abc");
    }

    #[test]
    fn filter_by_words() {
        let mut list = List::new(&["Linear Algebra", "Calculus", "Algebra II"], 0);
        list.filter = "alg".to_owned();
        list.refilter();
        assert_eq!(list.shown, [0, 2]);
        list.filter = "alg ii".to_owned();
        list.refilter();
        assert_eq!(list.shown, [2]);
        // The cursor stays on the same option when it's still shown.
        assert_eq!(list.current(), Some(2));
        list.filter = "alg".to_owned();
        list.refilter();
        assert_eq!(list.shown, [0, 2]);
        assert_eq!(list.current(), Some(2));
        // And goes to the first when it isn't.
        list.filter = "linear".to_owned();
        list.refilter();
        assert_eq!(list.current(), Some(0));
    }
}
