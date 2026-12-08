//! The courses page canvas-cli starts on: your school's announcements in a
//! box at the top, your current courses (with how many announcements are
//! new), and the way to old courses, settings, etc.
//!
//! New-announcement counts never make you wait: the last counts are saved
//! (in ~/.cache/canvas-cli/new-announcements.json) and shown right away, and when
//! they're older than the Settings allow, Canvas is asked again in the
//! background; the page updates when the answer is in.

use std::{
    collections::HashMap,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::settings::Settings;
use canvas_cli::{
    ui::{self, fit},
    with_spinner, Canvas, Course, SchoolAnnouncement,
};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    queue,
    style::{Color, Print, Stylize},
    terminal::{self, ClearType},
};
use serde_derive::{Deserialize, Serialize};

/// Saved counts, for one Canvas.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    base_url: String,
    /// Unix time (seconds) of the last check.
    checked_at: u64,
    counts: HashMap<u64, usize>,
}

fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("canvas-cli").join("new-announcements.json"))
}

/// Forget the saved counts (after signing in or out).
pub fn forget_cached_counts() {
    if let Some(path) = cache_path() {
        let _ = std::fs::remove_file(&path);
        // Where older versions kept them (counting differently).
        let _ = std::fs::remove_file(path.with_file_name("unread.json"));
    }
}

/// What the background work found, shared with the page.
#[derive(Default)]
struct Shared {
    counts: HashMap<u64, usize>,
    checked_at: Option<SystemTime>,
    checking: bool,
    school: Vec<SchoolAnnouncement>,
    /// Bumped on every change, so the page knows to redraw.
    version: u64,
}

pub enum Choice {
    Course(Course),
    OtherCourses,
    School,
    MarkAllRead,
    Settings,
    Quit,
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Course(usize),
    OtherCourses,
    School,
    MarkAllRead,
    Settings,
    Quit,
}

pub struct Home {
    base_url: String,
    pub courses: Vec<Course>,
    shared: Arc<Mutex<Shared>>,
    cursor: usize,
}

impl Home {
    /// Get your courses (and start the background checks).
    pub async fn load(canvas: &Canvas, settings: &Settings) -> Result<Home, anyhow::Error> {
        ui::page(&["Courses"]);
        let courses = with_spinner("Getting your courses", Course::current(canvas)).await?;
        let mut shared = Shared::default();
        if let Some(saved) = cache_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
            .filter(|s| s.base_url == canvas.base_url)
        {
            shared.counts = saved.counts;
            shared.checked_at = Some(UNIX_EPOCH + Duration::from_secs(saved.checked_at));
        }
        let home = Home {
            base_url: canvas.base_url.clone(),
            courses,
            shared: Arc::new(Mutex::new(shared)),
            cursor: 0,
        };
        home.check(canvas, settings, false);
        if settings.school_announcements {
            home.load_school(canvas);
        }
        Ok(home)
    }

    /// Ask Canvas for the new-announcement counts in the background, if
    /// the saved ones are too old (or `now`).
    pub fn check(&self, canvas: &Canvas, settings: &Settings, now: bool) {
        let Some(max_age) = settings.announcement_check.max_age() else {
            return;
        };
        {
            let mut shared = self.shared.lock().unwrap();
            if shared.checking {
                return;
            }
            let fresh = shared
                .checked_at
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < max_age);
            if fresh && !now {
                return;
            }
            shared.checking = true;
            shared.version += 1;
        }
        let canvas = canvas.clone();
        let ids: Vec<u64> = self.courses.iter().map(|c| c.id).collect();
        let shared = self.shared.clone();
        let base_url = self.base_url.clone();
        tokio::spawn(async move {
            let counts = canvas_cli::unread_announcements(&canvas, &ids).await;
            let mut shared = shared.lock().unwrap();
            shared.counts.extend(counts);
            shared.checked_at = Some(SystemTime::now());
            shared.checking = false;
            shared.version += 1;
            save(&base_url, &shared);
        });
    }

    fn load_school(&self, canvas: &Canvas) {
        let canvas = canvas.clone();
        let shared = self.shared.clone();
        tokio::spawn(async move {
            // Only a hint on this page: nothing if Canvas won't say.
            if let Ok(list) = canvas_cli::school_announcements(&canvas).await {
                let mut shared = shared.lock().unwrap();
                shared.school = list;
                shared.version += 1;
            }
        });
    }

    /// After the settings changed: start what's now on.
    pub fn settings_changed(&self, canvas: &Canvas, settings: &Settings) {
        self.check(canvas, settings, false);
        if settings.school_announcements && self.school().is_empty() {
            self.load_school(canvas);
        }
    }

    pub fn unread(&self, course_id: u64) -> usize {
        self.shared
            .lock()
            .unwrap()
            .counts
            .get(&course_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn total_unread(&self) -> (usize, usize) {
        let shared = self.shared.lock().unwrap();
        let courses = self
            .courses
            .iter()
            .filter(|c| shared.counts.get(&c.id).copied().unwrap_or(0) > 0)
            .count();
        let total = self
            .courses
            .iter()
            .map(|c| shared.counts.get(&c.id).copied().unwrap_or(0))
            .sum();
        (total, courses)
    }

    pub fn set_unread(&self, course_id: u64, count: usize) {
        let mut shared = self.shared.lock().unwrap();
        shared.counts.insert(course_id, count);
        shared.version += 1;
        save(&self.base_url, &shared);
    }

    /// Count one course's new announcements again (one small request).
    pub async fn recount(&self, canvas: &Canvas, course_id: u64) {
        if let Some(count) = canvas_cli::unread_announcements(canvas, &[course_id])
            .await
            .get(&course_id)
        {
            self.set_unread(course_id, *count);
        }
    }

    /// Mark the announcements of every current course with new ones as
    /// read. Returns (courses done, courses that failed).
    pub async fn mark_all_read(&self, canvas: &Canvas) -> (usize, Vec<String>) {
        let todo: Vec<&Course> = self
            .courses
            .iter()
            .filter(|c| self.unread(c.id) > 0)
            .collect();
        let results = futures::future::join_all(
            todo.iter()
                .map(|c| canvas_cli::mark_announcements_read(canvas, c.id)),
        )
        .await;
        let mut done = 0;
        let mut failed = Vec::new();
        for (course, result) in todo.iter().zip(results) {
            match result {
                Ok(()) => {
                    done += 1;
                    self.set_unread(course.id, 0);
                }
                Err(e) => failed.push(format!("{}: {:#}", course.name, e)),
            }
        }
        (done, failed)
    }

    pub fn school(&self) -> Vec<SchoolAnnouncement> {
        self.shared.lock().unwrap().school.clone()
    }

    pub fn remove_school(&self, id: u64) {
        let mut shared = self.shared.lock().unwrap();
        shared.school.retain(|a| a.id != id);
        shared.version += 1;
    }

    /// Put the cursor on this course (when coming back from it).
    pub fn focus(&mut self, course_id: u64) {
        if let Some(i) = self.courses.iter().position(|c| c.id == course_id) {
            self.cursor = i;
        }
    }

    fn entries(&self, settings: &Settings) -> Vec<Entry> {
        let mut entries: Vec<Entry> = (0..self.courses.len()).map(Entry::Course).collect();
        entries.push(Entry::OtherCourses);
        if settings.school_announcements && !self.school().is_empty() {
            entries.push(Entry::School);
        }
        if settings.announcement_check.max_age().is_some() && self.total_unread().0 > 0 {
            entries.push(Entry::MarkAllRead);
        }
        entries.push(Entry::Settings);
        entries.push(Entry::Quit);
        entries
    }

    /// Show the page until you choose something. Counts and school
    /// announcements appear as they come in.
    pub fn show(&mut self, canvas: &Canvas, settings: &Settings) -> Result<Choice, anyhow::Error> {
        let notices = ui::take_notices();
        let mut screen = ui::RawScreen::enter()?;
        let mut drawn = None;
        let mut message: Option<String> = None;
        loop {
            let version = self.shared.lock().unwrap().version;
            let entries = self.entries(settings);
            self.cursor = self.cursor.min(entries.len() - 1);
            if drawn != Some(version) {
                self.draw(
                    &mut screen.out,
                    settings,
                    &entries,
                    &notices,
                    message.as_deref(),
                )?;
                drawn = Some(version);
            }
            if !event::poll(Duration::from_millis(200))? {
                // Also redraw now and then for "checked 3 minutes ago".
                continue;
            }
            let event = event::read()?;
            let Event::Key(key) = event else {
                drawn = None; // resized: draw again
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            drawn = None;
            message = None;
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                match key.code {
                    KeyCode::Char('c') => return Ok(Choice::Quit),
                    KeyCode::Char('b') => message = Some(ui::open_web_page()),
                    _ => {}
                }
                continue;
            }
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.cursor = (self.cursor + 1).min(entries.len() - 1)
                }
                KeyCode::Home => self.cursor = 0,
                KeyCode::End => self.cursor = entries.len() - 1,
                KeyCode::Enter | KeyCode::Right => {
                    return Ok(match entries[self.cursor] {
                        Entry::Course(i) => {
                            let mut course = self.courses[i].clone();
                            course.unread = self.unread(course.id);
                            Choice::Course(course)
                        }
                        Entry::OtherCourses => Choice::OtherCourses,
                        Entry::School => Choice::School,
                        Entry::MarkAllRead => Choice::MarkAllRead,
                        Entry::Settings => Choice::Settings,
                        Entry::Quit => Choice::Quit,
                    })
                }
                KeyCode::Char('o') => return Ok(Choice::OtherCourses),
                KeyCode::Char('g') if settings.school_announcements => {
                    if self.school().is_empty() {
                        message = Some("No announcements from your school".to_owned());
                    } else {
                        return Ok(Choice::School);
                    }
                }
                KeyCode::Char('r') => {
                    if settings.announcement_check.max_age().is_some() && self.total_unread().0 > 0
                    {
                        return Ok(Choice::MarkAllRead);
                    }
                    message = Some("No new announcements to mark as read".to_owned());
                }
                KeyCode::Char('u') => {
                    if settings.announcement_check.max_age().is_none() {
                        message = Some(
                            "New-announcement counts are off (turn them on in Settings)".to_owned(),
                        );
                    } else {
                        self.check(canvas, settings, true);
                    }
                }
                KeyCode::Char('s') => return Ok(Choice::Settings),
                KeyCode::Char('q') | KeyCode::Esc => return Ok(Choice::Quit),
                _ => {}
            }
        }
    }

    fn draw(
        &self,
        out: &mut std::io::Stdout,
        settings: &Settings,
        entries: &[Entry],
        notices: &[String],
        message: Option<&str>,
    ) -> Result<(), anyhow::Error> {
        let (width, height) = terminal::size()?;
        let (width, height) = (width as usize, height as usize);
        let shared = self.shared.lock().unwrap();
        ui::header(out, &["Courses"], width)?;
        let mut used = 2;
        for notice in notices {
            queue!(out, Print(notice), Print("\r\n"))?;
            used += 1;
        }
        if !notices.is_empty() {
            queue!(out, Print("\r\n"))?;
            used += 1;
        }

        // Your school's announcements, in a box.
        if settings.school_announcements && !shared.school.is_empty() {
            let inner = width.min(80).saturating_sub(4).max(10);
            let title = " From your school (beta) ";
            queue!(
                out,
                Print(
                    format!(
                        "╭─{}{}╮",
                        title,
                        "─".repeat((inner + 1).saturating_sub(title.chars().count()))
                    )
                    .yellow()
                ),
                Print("\r\n")
            )?;
            let shown = shared.school.len().min(3);
            for a in shared.school.iter().take(shown) {
                let date = a
                    .start_at
                    .map(|t| t.with_timezone(&chrono::Local).format("%b %-d").to_string())
                    .unwrap_or_default();
                let subject = a.subject.clone().unwrap_or_else(|| "(no subject)".into());
                let room = inner.saturating_sub(date.chars().count() + 3);
                let subject = fit(&subject, room);
                let pad = room.saturating_sub(subject.chars().count());
                queue!(
                    out,
                    Print("│ ".yellow()),
                    Print("● ".yellow()),
                    Print(subject.bold()),
                    Print(" ".repeat(pad + 1)),
                    Print(date.dim()),
                    Print(" │".yellow()),
                    Print("\r\n")
                )?;
            }
            let more = shared.school.len() - shown;
            let hint = if more > 0 {
                format!("+{} more · g to read them", more)
            } else {
                "g to read them".to_owned()
            };
            let hint = fit(&hint, inner);
            queue!(
                out,
                Print("│ ".yellow()),
                Print(format!("{:width$}", hint, width = inner).dim()),
                Print(" │".yellow()),
                Print("\r\n"),
                Print(format!("╰{}╯", "─".repeat(inner + 2)).yellow()),
                Print("\r\n\r\n")
            )?;
            used += shown + 4;
        }

        // The list (scrolls if the window is small).
        let rows = height.saturating_sub(used + 3).max(3);
        let offset = self.cursor.saturating_sub(rows.saturating_sub(1));
        for (i, entry) in entries.iter().enumerate().skip(offset).take(rows) {
            let here = i == self.cursor;
            let pointer = if here {
                "› ".cyan().bold()
            } else {
                "  ".reset()
            };
            queue!(out, Print(pointer))?;
            match entry {
                Entry::Course(c) => {
                    let course = &self.courses[*c];
                    let [r, g, b] = course.color();
                    let unread = shared.counts.get(&course.id).copied().unwrap_or(0);
                    let star = if course.is_favorite { " ★" } else { "" };
                    let badge = if unread > 0 && settings.announcement_check.max_age().is_some() {
                        format!("  ● {} new", unread)
                    } else {
                        String::new()
                    };
                    let name = fit(
                        &course.name,
                        width.saturating_sub(4 + star.chars().count() + badge.chars().count()),
                    );
                    let name = if here { name.bold() } else { name.reset() };
                    queue!(
                        out,
                        Print("█ ".with(Color::Rgb { r, g, b })),
                        Print(name),
                        Print(star.yellow()),
                        Print(badge.cyan().bold())
                    )?;
                }
                other => {
                    let text = match other {
                        Entry::OtherCourses => "Other courses".to_owned(),
                        Entry::School => {
                            format!("School announcements (beta) ({})", shared.school.len())
                        }
                        Entry::MarkAllRead => {
                            let total: usize = self
                                .courses
                                .iter()
                                .map(|c| shared.counts.get(&c.id).copied().unwrap_or(0))
                                .sum();
                            format!("Mark all announcements as read ({})", total)
                        }
                        Entry::Settings => "Settings".to_owned(),
                        _ => "Quit".to_owned(),
                    };
                    let text = fit(&text, width.saturating_sub(2));
                    queue!(out, Print(if here { text.bold() } else { text.dim() }))?;
                }
            }
            queue!(out, Print("\r\n"))?;
        }

        // Status and keys at the bottom.
        let status = if let Some(message) = message {
            fit(message, width).yellow()
        } else if settings.announcement_check.max_age().is_none() {
            fit("New-announcement counts are off", width).dim()
        } else if shared.checking {
            fit("Checking for new announcements…", width).dim()
        } else {
            match shared.checked_at.and_then(|t| t.elapsed().ok()) {
                Some(age) => fit(&format!("New announcements checked {}", ago(age)), width).dim(),
                None => String::new().reset(),
            }
        };
        let mut keys = String::from("↑↓ move  enter open  o other courses");
        if settings.announcement_check.max_age().is_some() {
            keys.push_str("  r all read  u check now");
        }
        if settings.school_announcements {
            keys.push_str("  g school");
        }
        keys.push_str("  s settings  ctrl+b browser  q quit");

        queue!(
            out,
            terminal::Clear(ClearType::FromCursorDown),
            cursor::MoveTo(0, height.saturating_sub(2) as u16),
            Print(status),
            cursor::MoveTo(0, height.saturating_sub(1) as u16),
            Print(fit(&keys, width).dim())
        )?;
        out.flush()?;
        Ok(())
    }
}

fn save(base_url: &str, shared: &Shared) {
    let Some(path) = cache_path() else {
        return;
    };
    let saved = Saved {
        base_url: base_url.to_owned(),
        checked_at: shared
            .checked_at
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
        counts: shared.counts.clone(),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec(&saved) {
        let _ = std::fs::write(path, json);
    }
}

/// "just now", "4 minutes ago", "2 hours ago", "3 days ago".
fn ago(age: Duration) -> String {
    let minutes = age.as_secs() / 60;
    match minutes {
        0 => "just now".to_owned(),
        1 => "a minute ago".to_owned(),
        m if m < 60 => format!("{} minutes ago", m),
        m if m < 120 => "an hour ago".to_owned(),
        m if m < 48 * 60 => format!("{} hours ago", m / 60),
        m => format!("{} days ago", m / 60 / 24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        assert_eq!(ago(Duration::from_secs(10)), "just now");
        assert_eq!(ago(Duration::from_secs(300)), "5 minutes ago");
        assert_eq!(ago(Duration::from_secs(3 * 3600)), "3 hours ago");
        assert_eq!(ago(Duration::from_secs(3 * 86400)), "3 days ago");
    }
}
