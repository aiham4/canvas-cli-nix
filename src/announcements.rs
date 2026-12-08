use std::{fmt::Display, io::Write, path::PathBuf};

use crate::Config;
use anyhow::anyhow;
use canvas_cli::{
    html_to_text, preview, safe_file_name, ui, with_spinner, Canvas, Course, DateTime,
};
use colored::Colorize;
use inquire::Select;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct Topic {
    id: u64,
    title: Option<String>,
    message: Option<String>,
    posted_at: Option<DateTime>,
    delayed_post_at: Option<DateTime>,
    /// "read" or "unread".
    read_state: Option<String>,
    author: Option<Author>,
    user_name: Option<String>,
    html_url: Option<String>,
    #[serde(default)]
    attachments: Vec<Attachment>,
}

#[derive(Deserialize, Debug, Clone)]
struct Author {
    display_name: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct Attachment {
    display_name: Option<String>,
    filename: Option<String>,
    url: Option<String>,
    size: Option<u64>,
}

impl Topic {
    fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("(no title)")
    }

    fn author(&self) -> Option<&str> {
        self.author
            .as_ref()
            .and_then(|a| a.display_name.as_deref())
            .or(self.user_name.as_deref())
    }

    fn date(&self) -> Option<DateTime> {
        self.posted_at.or(self.delayed_post_at)
    }

    fn unread(&self) -> bool {
        self.read_state.as_deref() == Some("unread")
    }
}

struct Row(Topic);

/// An entry in the announcements list.
enum Item<'a> {
    MarkAll(usize),
    Topic(&'a Row),
}

impl Display for Item<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Item::MarkAll(n) => write!(f, "{}", format!("✓ Mark all as read ({})", n).cyan()),
            Item::Topic(row) => row.fmt(f),
        }
    }
}

impl Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let topic = &self.0;
        let date = topic
            .date()
            .map(|d| {
                d.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_else(|| "          ".to_owned());
        write!(
            f,
            "{} {}  {}",
            if topic.unread() {
                "●".blue()
            } else {
                " ".normal()
            },
            date.dimmed(),
            if topic.unread() {
                topic.title().bold()
            } else {
                topic.title().normal()
            }
        )?;
        if let Some(author) = topic.author() {
            write!(f, "  {}", author.dimmed())?;
        }
        Ok(())
    }
}

#[derive(clap::Parser, Debug)]
/// Read a course's announcements
pub struct AnnouncementsCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print them all (newest first) instead of browsing them
    #[clap(long, short)]
    list: bool,
}

impl AnnouncementsCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(&canvas, &course, self.list).await
    }
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    // Browsing: full screen, each page replacing the last.
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    ui::page(&[&course.name, "Announcements"]);
    let mut topics = with_spinner(
        "Getting the announcements",
        canvas.get_all::<Topic>(format!(
            "/api/v1/courses/{}/discussion_topics?only_announcements=true",
            course.id
        )),
    )
    .await?;
    topics.sort_by_key(|t| std::cmp::Reverse(t.date()));
    if topics.is_empty() {
        ui::say(format!("No announcements in {}", course.name));
        return Ok(());
    }

    if list {
        let text: String = topics
            .iter()
            .map(|t| format!("{}\n\n", render(t)))
            .collect();
        pager(&text);
        return Ok(());
    }

    let mut rows: Vec<Row> = topics.into_iter().map(Row).collect();
    let mut cursor = 0;
    loop {
        ui::page(&[&course.name, "Announcements"]);
        let unread = rows.iter().filter(|r| r.0.unread()).count();
        let title = if unread > 0 {
            format!("{} unread, type to search:", unread)
        } else {
            "Type to search:".to_owned()
        };
        // "Mark all as read" first when there's something to mark.
        let mut items: Vec<Item> = Vec::new();
        if unread > 0 {
            items.push(Item::MarkAll(unread));
        }
        items.extend(rows.iter().map(Item::Topic));
        let skip = items.len() - rows.len();
        let Some(choice) = Select::new(&title, items)
            .with_page_size(20)
            .with_starting_cursor((cursor + skip).min(rows.len() + skip - 1))
            .prompt_skippable()?
        else {
            return Ok(());
        };
        let choice = match choice {
            Item::Topic(row) => row,
            Item::MarkAll(_) => {
                match with_spinner(
                    "Marking all announcements as read",
                    canvas_cli::mark_announcements_read(canvas, course.id),
                )
                .await
                {
                    Ok(()) => {
                        for row in &mut rows {
                            row.0.read_state = Some("read".to_owned());
                        }
                        ui::say(format!("{} All announcements marked as read", "✓".green()));
                    }
                    Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
                }
                continue;
            }
        };
        cursor = rows
            .iter()
            .position(|r| std::ptr::eq(r, choice))
            .unwrap_or(0);
        let topic = rows[cursor].0.clone();
        let crumbs = [course.name.as_str(), "Announcements", topic.title()];
        let (meta, body) = parts(&topic);
        ui::view(&crumbs, topic.title(), &meta, &body)?;

        if topic.unread() {
            // Marking it read is a nicety: ignore failures.
            if canvas
                .put_empty(&format!(
                    "/api/v1/courses/{}/discussion_topics/{}/read",
                    course.id, topic.id
                ))
                .await
                .is_ok()
            {
                rows[cursor].0.read_state = Some("read".to_owned());
            }
        }

        if !topic.attachments.is_empty() {
            attachments_menu(canvas, &crumbs, &topic).await?;
        }
    }
}

/// An announcement's author and date lines, and its text (with the
/// attachments and the link at the end).
fn parts(topic: &Topic) -> (Vec<String>, String) {
    let mut meta = Vec::new();
    if let Some(author) = topic.author() {
        meta.push(author.to_owned());
    }
    if let Some(date) = topic.date() {
        meta.push(
            date.with_timezone(&chrono::Local)
                .format("%a %Y-%m-%d %H:%M")
                .to_string(),
        );
    }
    let meta = if meta.is_empty() {
        Vec::new()
    } else {
        vec![meta.join(" · ")]
    };
    let mut body = html_to_text(topic.message.as_deref().unwrap_or(""));
    body.push('\n');
    if !topic.attachments.is_empty() {
        body.push_str("\nAttachments:\n");
        for a in &topic.attachments {
            body.push_str(&format!(
                "  📎 {}{}\n",
                attachment_name(a),
                a.size
                    .map(|s| format!(" ({})", human_bytes::human_bytes(s as f64)))
                    .unwrap_or_default()
            ));
        }
    }
    if let Some(url) = &topic.html_url {
        body.push_str(&format!("\n{}\n", url));
    }
    (meta, body)
}

/// An announcement as text (for --list).
fn render(topic: &Topic) -> String {
    let (meta, body) = parts(topic);
    let mut out = format!("{}\n", topic.title().bold());
    for line in meta {
        out.push_str(&format!("{}\n", line.dimmed()));
    }
    out.push('\n');
    out.push_str(&body);
    out
}

fn attachment_name(a: &Attachment) -> String {
    a.display_name
        .clone()
        .or(a.filename.clone())
        .unwrap_or_else(|| "attachment".to_owned())
}

/// Show text; through $PAGER (default `less -R`) if it's longer than the
/// terminal.
pub(crate) fn pager(text: &str) {
    use std::io::IsTerminal;
    let height = crossterm::terminal::size()
        .map(|(_, h)| h as usize)
        .unwrap_or(usize::MAX);
    if std::io::stdout().is_terminal() && text.lines().count() + 2 > height {
        let pager = std::env::var("PAGER").unwrap_or_else(|_| "less -R".to_owned());
        let mut parts = pager.split_whitespace();
        if let Some(program) = parts.next() {
            if let Ok(mut child) = std::process::Command::new(program)
                .args(parts)
                .stdin(std::process::Stdio::piped())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return;
            }
        }
    }
    println!();
    println!("{}", text);
}

async fn attachments_menu(
    canvas: &Canvas,
    crumbs: &[&str],
    topic: &Topic,
) -> Result<(), anyhow::Error> {
    const BACK: &str = "Back to the announcements";
    let mut choices = vec![BACK.to_owned()];
    // Per attachment: open it for a look, or keep it.
    for a in &topic.attachments {
        choices.push(format!("Open {}", attachment_name(a)));
        choices.push(format!("Download {}", attachment_name(a)));
    }
    loop {
        ui::page(crumbs);
        let Some(choice) = Select::new("Attachments:", choices.clone()).prompt_skippable()? else {
            return Ok(());
        };
        let Some(index) = choices.iter().position(|c| *c == choice).filter(|i| *i > 0) else {
            return Ok(());
        };
        let attachment = &topic.attachments[(index - 1) / 2];
        let result = if (index - 1) % 2 == 0 {
            let name = attachment_name(attachment);
            let mut crumbs = crumbs.to_vec();
            crumbs.push(&name);
            match attachment.url.as_deref().filter(|u| !u.is_empty()) {
                Some(url) => preview::preview(canvas, &crumbs, url, &name).await,
                None => Err(anyhow!("Canvas gives no download link for it")),
            }
        } else {
            download(canvas, attachment)
                .await
                .map(|path| format!("Saved {}", path.display()))
        };
        match result {
            Ok(message) => ui::say(format!("✓ {}", message)),
            Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
        }
    }
}

/// Save an attachment in the current folder (not over an existing file).
async fn download(canvas: &Canvas, attachment: &Attachment) -> Result<PathBuf, anyhow::Error> {
    let url = attachment
        .url
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow!("Canvas gives no download link for it"))?;
    let name = safe_file_name(&attachment_name(attachment));
    let mut path = PathBuf::from(&name);
    let mut n = 1;
    while path.exists() {
        let p = std::path::Path::new(&name);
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
    std::fs::write(&path, &bytes)?;
    Ok(path)
}
