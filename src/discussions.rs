//! A course's discussions: the topics, each with its replies as a
//! thread, and replying (to the topic or to a reply).
//!
//! Group discussions: the course has one topic, and each group its own
//! copy where the group's replies are; canvas-cli opens your group's.

use std::fmt::Display;

use crate::Config;
use anyhow::anyhow;
use canvas_cli::{
    html_to_text, preview, ui,
    ui::{Confirm, Select, Text},
    with_spinner, Canvas, Course, DateTime, Numbered,
};
use colored::Colorize;
use serde::Deserialize as _;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
pub struct Topic {
    id: u64,
    title: Option<String>,
    message: Option<String>,
    posted_at: Option<DateTime>,
    last_reply_at: Option<DateTime>,
    /// "read" or "unread": the topic's own text.
    read_state: Option<String>,
    /// Replies you haven't read.
    #[serde(default)]
    unread_count: u64,
    #[serde(default)]
    discussion_subentry_count: u64,
    author: Option<Author>,
    user_name: Option<String>,
    html_url: Option<String>,
    #[serde(default)]
    attachments: Vec<Attachment>,
    /// Closed for replies.
    #[serde(default)]
    locked: bool,
    /// Not open to you (yet), e.g. by a module or a date.
    #[serde(default)]
    locked_for_user: bool,
    lock_explanation: Option<String>,
    #[serde(default)]
    pinned: bool,
    assignment_id: Option<u64>,
    #[serde(default)]
    require_initial_post: bool,
    user_can_see_posts: Option<bool>,
    #[serde(default)]
    group_topic_children: Vec<Child>,
}

#[derive(Deserialize, Debug, Clone)]
struct Child {
    id: u64,
    group_id: u64,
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
}

impl Attachment {
    fn name(&self) -> String {
        self.display_name
            .clone()
            .or(self.filename.clone())
            .unwrap_or_else(|| "attachment".to_owned())
    }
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

    fn unread(&self) -> bool {
        self.read_state.as_deref() == Some("unread") || self.unread_count > 0
    }

    fn last_activity(&self) -> Option<DateTime> {
        self.last_reply_at.max(self.posted_at)
    }
}

/// Canvas IDs, as numbers or (some setups) strings.
fn id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    #[derive(serde_derive::Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(u64),
        Text(String),
    }
    match Id::deserialize(d)? {
        Id::Number(n) => Ok(n),
        Id::Text(s) => s.parse().map_err(serde::de::Error::custom),
    }
}

fn opt_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    #[derive(serde_derive::Deserialize)]
    struct Wrap(#[serde(deserialize_with = "id")] u64);
    Ok(Option::<Wrap>::deserialize(d)?.map(|w| w.0))
}

fn ids<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    #[derive(serde_derive::Deserialize)]
    struct Wrap(#[serde(deserialize_with = "id")] u64);
    Ok(Option::<Vec<Wrap>>::deserialize(d)?
        .unwrap_or_default()
        .into_iter()
        .map(|w| w.0)
        .collect())
}

/// The whole discussion (GET .../view).
#[derive(Deserialize, Debug, Default)]
struct Full {
    #[serde(default, deserialize_with = "ids")]
    unread_entries: Vec<u64>,
    #[serde(default)]
    participants: Vec<Participant>,
    #[serde(default)]
    view: Vec<Entry>,
    /// Replies too new to be in `view` yet.
    #[serde(default)]
    new_entries: Vec<Entry>,
}

#[derive(Deserialize, Debug)]
struct Participant {
    #[serde(deserialize_with = "id")]
    id: u64,
    display_name: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct Entry {
    #[serde(deserialize_with = "id")]
    id: u64,
    #[serde(default, deserialize_with = "opt_id")]
    user_id: Option<u64>,
    #[serde(default, deserialize_with = "opt_id")]
    parent_id: Option<u64>,
    user_name: Option<String>,
    created_at: Option<DateTime>,
    message: Option<String>,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    replies: Vec<Entry>,
}

impl Full {
    /// Put the new entries (not in the view yet) in their places.
    fn merge_new(&mut self) {
        fn contains(entries: &[Entry], id: u64) -> bool {
            entries
                .iter()
                .any(|e| e.id == id || contains(&e.replies, id))
        }
        fn insert(entries: &mut [Entry], entry: &Entry) -> bool {
            for e in entries.iter_mut() {
                if Some(e.id) == entry.parent_id {
                    e.replies.push(entry.clone());
                    return true;
                }
                if insert(&mut e.replies, entry) {
                    return true;
                }
            }
            false
        }
        for entry in std::mem::take(&mut self.new_entries) {
            if contains(&self.view, entry.id) {
                continue;
            }
            if entry.parent_id.is_none() || !insert(&mut self.view, &entry) {
                self.view.push(entry);
            }
        }
    }

    fn name(&self, entry: &Entry) -> String {
        entry
            .user_id
            .and_then(|id| self.participants.iter().find(|p| p.id == id))
            .and_then(|p| p.display_name.clone())
            .or(entry.user_name.clone())
            .unwrap_or_else(|| "Someone".to_owned())
    }

    /// Every entry with its depth, in reading order.
    fn flat(&self) -> Vec<(usize, &Entry)> {
        fn walk<'a>(entries: &'a [Entry], depth: usize, out: &mut Vec<(usize, &'a Entry)>) {
            for e in entries {
                out.push((depth, e));
                walk(&e.replies, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.view, 0, &mut out);
        out
    }
}

/// Where a topic is: in the course, or (group discussions) your group.
#[derive(Clone)]
struct Place {
    /// "/courses/1" or "/groups/2".
    context: String,
    topic_id: u64,
}

impl Place {
    fn api(&self) -> String {
        format!(
            "/api/v1{}/discussion_topics/{}",
            self.context, self.topic_id
        )
    }
}

/// One line in the list.
struct Row(Topic);

impl Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let t = &self.0;
        let date = t
            .last_activity()
            .map(|d| {
                d.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_else(|| "          ".to_owned());
        write!(
            f,
            "{} {}  {}",
            if t.unread() {
                "●".blue()
            } else {
                " ".normal()
            },
            date.dimmed(),
            if t.unread() {
                t.title().bold()
            } else {
                t.title().normal()
            }
        )?;
        let replies = t.discussion_subentry_count;
        if replies > 0 {
            write!(
                f,
                "  {}",
                format!("{} repl{}", replies, if replies == 1 { "y" } else { "ies" }).dimmed()
            )?;
        }
        if t.unread_count > 0 {
            write!(f, " {}", format!("{} new", t.unread_count).cyan().bold())?;
        }
        let mut tags = Vec::new();
        if t.pinned {
            tags.push("pinned");
        }
        if t.assignment_id.is_some() {
            tags.push("graded");
        }
        if !t.group_topic_children.is_empty() {
            tags.push("group");
        }
        if t.locked || t.locked_for_user {
            tags.push("closed");
        }
        if !tags.is_empty() {
            write!(f, "  {}", format!("({})", tags.join(", ")).dimmed())?;
        }
        Ok(())
    }
}

#[derive(clap::Parser, Debug)]
/// Read and reply to a course's discussions
pub struct DiscussionsCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print the list of topics instead of browsing them
    #[clap(long, short)]
    list: bool,
}

impl DiscussionsCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(&canvas, &course, self.list).await
    }
}

async fn fetch(canvas: &Canvas, course: &Course) -> Result<Vec<Topic>, anyhow::Error> {
    let mut topics: Vec<Topic> = canvas
        .get_all(format!("/api/v1/courses/{}/discussion_topics", course.id))
        .await?;
    // Pinned first (in the course's order), then the latest activity.
    topics.sort_by(|a, b| {
        b.pinned.cmp(&a.pinned).then_with(|| {
            if a.pinned {
                std::cmp::Ordering::Equal
            } else {
                b.last_activity().cmp(&a.last_activity())
            }
        })
    });
    Ok(topics)
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    let _web = ui::web(format!("/courses/{}/discussion_topics", course.id));
    let crumbs = [course.name.as_str(), "Discussions"];
    ui::page(&crumbs);
    let mut rows: Vec<Row> = with_spinner("Getting the discussions", fetch(canvas, course))
        .await?
        .into_iter()
        .map(Row)
        .collect();
    if rows.is_empty() {
        ui::say(format!("No discussions in {}", course.name));
        return Ok(());
    }
    if list {
        for row in &rows {
            println!("{}", row);
        }
        return Ok(());
    }

    let mut cursor = 0;
    loop {
        ui::page(&crumbs);
        let unread = rows.iter().filter(|r| r.0.unread()).count();
        let title = if unread > 0 {
            format!("{} with something new, type to search:", unread)
        } else {
            "Type to search:".to_owned()
        };
        let choices: Vec<Numbered<&Row>> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| Numbered(i, r))
            .collect();
        let Some(choice) = Select::new(&title, choices)
            .with_page_size(20)
            .with_starting_cursor(cursor)
            .prompt_skippable()?
        else {
            return Ok(());
        };
        cursor = choice.0;
        let topic = rows[cursor].0.clone();
        match topic_page(canvas, course, topic).await {
            Ok(()) => {}
            Err(e) if canvas_cli::is_cancel(&e) => {}
            Err(e) if canvas_cli::is_interrupt(&e) => return Err(e),
            Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
        }
        // What's new has changed (read, replied).
        if let Ok(fresh) = fetch(canvas, course).await {
            rows = fresh.into_iter().map(Row).collect();
            cursor = cursor.min(rows.len().saturating_sub(1));
            if rows.is_empty() {
                return Ok(());
            }
        }
    }
}

/// One topic's page, by its ID (from Modules).
pub async fn open(canvas: &Canvas, course: &Course, topic_id: u64) -> Result<(), anyhow::Error> {
    let topic: Topic = with_spinner(
        "Getting the discussion",
        canvas.get(format!(
            "/api/v1/courses/{}/discussion_topics/{}",
            course.id, topic_id
        )),
    )
    .await?;
    topic_page(canvas, course, topic).await
}

/// Where the replies are: for a group discussion, your group's copy (and
/// that copy's details); None there if you're in none of its groups.
async fn place_of(
    canvas: &Canvas,
    course: &Course,
    topic: &Topic,
) -> Result<Option<(Place, Topic)>, anyhow::Error> {
    if topic.group_topic_children.is_empty() {
        let place = Place {
            context: format!("/courses/{}", course.id),
            topic_id: topic.id,
        };
        return Ok(Some((place, topic.clone())));
    }
    #[derive(Deserialize)]
    struct MyGroup {
        id: u64,
    }
    let mine: Vec<MyGroup> = canvas
        .get_all("/api/v1/users/self/groups?context_type=Course")
        .await?;
    let Some(child) = topic
        .group_topic_children
        .iter()
        .find(|c| mine.iter().any(|g| g.id == c.group_id))
    else {
        return Ok(None);
    };
    let place = Place {
        context: format!("/groups/{}", child.group_id),
        topic_id: child.id,
    };
    let group_topic: Topic = canvas.get(place.api()).await?;
    Ok(Some((place, group_topic)))
}

/// The discussion, or why there's none to show.
async fn load(canvas: &Canvas, place: &Place, topic: &Topic) -> Result<Full, String> {
    if topic.user_can_see_posts == Some(false) {
        return Err("This discussion shows the replies once you've posted one yourself.".into());
    }
    // Canvas may still be preparing it (503): try again a few times.
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        }
        let response = canvas
            .client()
            .get(canvas.url(&format!("{}/view?include_new_entries=1", place.api())))
            .send()
            .await
            .map_err(|e| format!("Couldn't get the replies: {:#}", e))?;
        let status = response.status();
        if status.as_u16() == 503 {
            continue;
        }
        if status.as_u16() == 403 && topic.require_initial_post {
            return Err(
                "This discussion shows the replies once you've posted one yourself.".into(),
            );
        }
        if !status.is_success() {
            let error = canvas_cli::api_error(response).await;
            return Err(format!("Couldn't get the replies: {:#}", error));
        }
        let text = response
            .text()
            .await
            .map_err(|e| format!("Couldn't get the replies: {:#}", e))?;
        let mut full: Full = serde_json::from_str(&text)
            .map_err(|_| "Canvas sent the replies in an unexpected form".to_owned())?;
        full.merge_new();
        return Ok(full);
    }
    Err("Canvas is still preparing the replies; try again in a moment.".into())
}

fn when(date: Option<DateTime>) -> String {
    date.map(|d| {
        d.with_timezone(&chrono::Local)
            .format("%a %Y-%m-%d %H:%M")
            .to_string()
    })
    .unwrap_or_default()
}

/// The topic's text with the replies under it.
fn body(topic: &Topic, replies: &Result<Full, String>, note: Option<&str>) -> String {
    let mut out = html_to_text(topic.message.as_deref().unwrap_or(""));
    if topic.locked_for_user {
        if let Some(why) = &topic.lock_explanation {
            out.push_str(&format!("\n\n🔒 {}", html_to_text(why)));
        }
    }
    if !topic.attachments.is_empty() {
        out.push_str("\n\nAttachments:\n");
        for a in &topic.attachments {
            out.push_str(&format!("  📎 {}\n", a.name()));
        }
    }
    if let Some(note) = note {
        out.push_str(&format!("\n\n{}", note));
    }
    match replies {
        Err(why) if !why.is_empty() => out.push_str(&format!("\n\n{}", why)),
        Err(_) => {}
        Ok(full) => {
            let all = full.flat();
            let count = all.iter().filter(|(_, e)| !e.deleted).count();
            let new = all
                .iter()
                .filter(|(_, e)| !e.deleted && full.unread_entries.contains(&e.id))
                .count();
            let mut rule = format!("{} repl{}", count, if count == 1 { "y" } else { "ies" });

            if new > 0 {
                rule.push_str(&format!(", {} new", new));
            }
            out.push_str(&format!("\n\n──────── {} ────────\n", rule));
            for (depth, entry) in all {
                let pad = " ".repeat(4 * depth.min(5));
                let mut head = format!(
                    "{}{}{}",
                    pad,
                    if full.unread_entries.contains(&entry.id) {
                        "● "
                    } else {
                        ""
                    },
                    if entry.deleted {
                        "(deleted post)".to_owned()
                    } else {
                        full.name(entry)
                    }
                );
                let date = when(entry.created_at);
                if !date.is_empty() {
                    head.push_str(&format!(" · {}", date));
                }
                out.push_str(&format!("\n{}\n", head));
                let text = if entry.deleted {
                    String::new()
                } else {
                    html_to_text(entry.message.as_deref().unwrap_or(""))
                };
                for line in text.lines() {
                    out.push_str(&format!("{}{}\n", pad, line));
                }
            }
        }
    }
    out
}

/// A topic's page: its text and replies, then what you can do.
async fn topic_page(canvas: &Canvas, course: &Course, topic: Topic) -> Result<(), anyhow::Error> {
    let title = topic.title().to_owned();
    let crumbs = [course.name.as_str(), "Discussions", title.as_str()];
    let _web = ui::web(
        topic
            .html_url
            .clone()
            .unwrap_or_else(|| format!("/courses/{}/discussion_topics/{}", course.id, topic.id)),
    );
    ui::page(&crumbs);
    let found = with_spinner("Getting the discussion", place_of(canvas, course, &topic)).await?;
    let (place, mut topic, note) = match found {
        Some((place, group_topic)) => (Some(place), group_topic, None),
        None => (
            None,
            topic,
            Some("This is a group discussion, and you're not in any of its groups."),
        ),
    };
    // Your group's copy has its own page.
    let _group_web = place
        .as_ref()
        .filter(|p| p.context.starts_with("/groups/"))
        .map(|p| ui::web(format!("{}/discussion_topics/{}", p.context, p.topic_id)));

    let mut meta = Vec::new();
    let mut line = Vec::new();
    if let Some(author) = topic.author() {
        line.push(author.to_owned());
    }
    let posted = when(topic.posted_at);
    if !posted.is_empty() {
        line.push(posted);
    }
    if topic.assignment_id.is_some() {
        line.push("graded".to_owned());
    }
    if !line.is_empty() {
        meta.push(line.join(" · "));
    }

    let mut show = true;
    loop {
        ui::page(&crumbs);
        let replies = match &place {
            Some(place) => with_spinner("Getting the replies", load(canvas, place, &topic)).await,
            None => Err(String::new()),
        };
        if show {
            let text = body(&topic, &replies, note);
            ui::view(&crumbs, &title, &meta, &text)?;
            // Read now: mark it so (a nicety; failures don't matter).
            if let Some(place) = &place {
                if topic.read_state.as_deref() == Some("unread") {
                    let _ = canvas.put_empty(&format!("{}/read", place.api())).await;
                }
                if replies.as_ref().is_ok_and(|f| !f.unread_entries.is_empty()) {
                    let _ = canvas.put_empty(&format!("{}/read_all", place.api())).await;
                }
            }
        }
        show = true;

        // What you can do.
        const AGAIN: &str = "Read it again";
        const REPLY: &str = "Reply to the topic";
        const REPLY_TO: &str = "Reply to someone's post";
        const BACK: &str = "Back to the discussions";
        let can_reply = place.is_some() && !topic.locked && !topic.locked_for_user;
        let mut choices: Vec<String> = Vec::new();
        if can_reply {
            choices.push(REPLY.to_owned());
            if replies.as_ref().is_ok_and(|f| !f.view.is_empty()) {
                choices.push(REPLY_TO.to_owned());
            }
        }
        let mut files = Vec::new();
        for a in &topic.attachments {
            let name = a.name();
            choices.push(format!("Open {}", name));
            files.push((format!("Open {}", name), a, false));
            choices.push(format!("Download {}", name));
            files.push((format!("Download {}", name), a, true));
        }
        choices.push(AGAIN.to_owned());
        choices.push(BACK.to_owned());

        ui::page(&crumbs);
        let Some(choice) = Select::new("What now?", choices).prompt_skippable()? else {
            return Ok(());
        };
        let result: Result<Option<String>, anyhow::Error> = match choice.as_str() {
            BACK => return Ok(()),
            AGAIN => Ok(None),
            REPLY => {
                let place = place.as_ref().unwrap();
                let posted =
                    reply(canvas, &crumbs, &format!("{}/entries", place.api()), &title).await;
                after_reply(&mut topic, posted)
            }
            REPLY_TO => {
                let place = place.as_ref().unwrap();
                let Ok(full) = &replies else {
                    continue;
                };
                match pick_entry(&crumbs, full)? {
                    Some((id, name)) => {
                        let posted = reply(
                            canvas,
                            &crumbs,
                            &format!("{}/entries/{}/replies", place.api(), id),
                            &name,
                        )
                        .await;
                        after_reply(&mut topic, posted)
                    }
                    None => {
                        show = false;
                        Ok(None)
                    }
                }
            }
            label => {
                show = false;
                match files.iter().find(|(l, _, _)| l == label) {
                    Some((_, a, download)) => attachment(canvas, &crumbs, a, *download).await,
                    None => Err(anyhow!("Unknown choice")),
                }
            }
        };
        match result {
            Ok(Some(message)) => ui::say(format!("{} {}", "✓".green(), message)),
            Ok(None) => {}
            Err(e) if canvas_cli::is_cancel(&e) => show = false,
            Err(e) if canvas_cli::is_interrupt(&e) => return Err(e),
            Err(e) => {
                show = false;
                ui::say(format!("{} {:#}", "✗".red(), e));
            }
        }
    }
}

/// What a reply did, for the page's message. Once you've posted you can
/// see the others' replies (in a discussion that asks you to post first).
fn after_reply(
    topic: &mut Topic,
    posted: Result<(bool, String), anyhow::Error>,
) -> Result<Option<String>, anyhow::Error> {
    let (posted, message) = posted?;
    if posted {
        topic.user_can_see_posts = Some(true);
    }
    Ok(Some(message))
}

async fn attachment(
    canvas: &Canvas,
    crumbs: &[&str],
    a: &Attachment,
    download: bool,
) -> Result<Option<String>, anyhow::Error> {
    let url = a
        .url
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow!("Canvas gives no download link for it"))?;
    let name = a.name();
    if download {
        let path = canvas_cli::save_file(canvas, url, &name).await?;
        Ok(Some(format!("Saved {}", path.display())))
    } else {
        let mut crumbs = crumbs.to_vec();
        crumbs.push(&name);
        Ok(Some(preview::preview(canvas, &crumbs, url, &name).await?))
    }
}

/// Pick a post to reply to: (its ID, who wrote it).
fn pick_entry(crumbs: &[&str], full: &Full) -> Result<Option<(u64, String)>, anyhow::Error> {
    let entries: Vec<(u64, String)> = full
        .flat()
        .into_iter()
        .filter(|(_, e)| !e.deleted)
        .map(|(depth, e)| {
            let text = html_to_text(e.message.as_deref().unwrap_or(""));
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            let label = format!(
                "{}{}: {}",
                "  ".repeat(depth.min(5)),
                full.name(e).bold(),
                first
            );
            (e.id, label)
        })
        .collect();
    if entries.is_empty() {
        return Ok(None);
    }
    let mut page_crumbs = crumbs.to_vec();
    page_crumbs.push("Reply to");
    ui::page(&page_crumbs);
    let choices: Vec<Numbered<&str>> = entries
        .iter()
        .enumerate()
        .map(|(i, (_, label))| Numbered(i, label.as_str()))
        .collect();
    let Some(choice) = Select::new("Reply to which post? (type to search)", choices)
        .with_page_size(20)
        .prompt_skippable()?
    else {
        return Ok(None);
    };
    let (id, _) = entries[choice.0];
    let name = full
        .flat()
        .into_iter()
        .find(|(_, e)| e.id == id)
        .map(|(_, e)| format!("{}'s post", full.name(e)))
        .unwrap_or_else(|| "the post".to_owned());
    Ok(Some((id, name)))
}

/// Write a reply and post it to `path` (an entries or replies address).
async fn reply(
    canvas: &Canvas,
    crumbs: &[&str],
    path: &str,
    to: &str,
) -> Result<(bool, String), anyhow::Error> {
    let mut page_crumbs = crumbs.to_vec();
    page_crumbs.push("Reply");
    ui::page(&page_crumbs);
    let Some(text) = tokio::task::block_in_place(|| write_text(&page_crumbs))? else {
        return Ok((false, "Nothing posted".to_owned()));
    };

    ui::page(&page_crumbs);
    println!("{}", format!("Your reply to {}:", to).bold());
    println!();
    for line in text.lines() {
        println!("  {}", line);
    }
    println!();
    if !Confirm::new("Post it?").with_default(true).prompt()? {
        return Ok((false, "Not posted".to_owned()));
    }
    let _: serde_json::Value = with_spinner(
        "Posting your reply",
        canvas.post(path, &[("message", canvas_cli::text_to_html(&text))]),
    )
    .await?;
    Ok((true, format!("Posted your reply to {}", to)))
}

/// What you want to say: in your editor ($VISUAL or $EDITOR) if you have
/// one set, else typed on one line here. None if it's empty.
fn write_text(crumbs: &[&str]) -> Result<Option<String>, anyhow::Error> {
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|e| !e.trim().is_empty())
        });
    let text = match editor {
        Some(editor) => {
            let file = preview::TempCopy::new("reply.txt")?;
            std::fs::write(&file.path, "")?;
            let mut parts = editor.split_whitespace();
            let program = parts.next().unwrap_or_default().to_owned();
            let args: Vec<&str> = parts.collect();
            let status = ui::suspended(|| {
                std::process::Command::new(&program)
                    .args(&args)
                    .arg(&file.path)
                    .status()
            })
            .map_err(|e| anyhow!("Couldn't start your editor ({}): {}", program, e))?;
            ui::page(crumbs);
            if !status.success() {
                return Err(anyhow!("Your editor ({}) ended with {}", program, status));
            }
            std::fs::read_to_string(&file.path)?
        }
        None => Text::new("Your reply:")
            .with_help_message("enter posts it (after a check); for more lines set $EDITOR")
            .prompt()?,
    };
    let text = text.trim().to_owned();
    Ok((!text.is_empty()).then_some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_and_new_entries() {
        let mut full: Full = serde_json::from_value(serde_json::json!({
            "unread_entries": [3, "5"],
            "participants": [{"id": 10, "display_name": "Ann"}, {"id": 11, "display_name": "Bo"}],
            "view": [
                {"id": 1, "user_id": 10, "parent_id": null, "message": "<p>First</p>",
                 "replies": [{"id": 3, "user_id": 11, "parent_id": 1, "message": "Re"}]},
                {"id": 2, "deleted": true}
            ],
            "new_entries": [
                {"id": 3, "user_id": 11, "parent_id": 1, "message": "Re"},
                {"id": 5, "user_id": "10", "parent_id": "3", "message": "Re re"}
            ]
        }))
        .unwrap();
        full.merge_new();
        let flat: Vec<(usize, u64)> = full.flat().iter().map(|(d, e)| (*d, e.id)).collect();
        assert_eq!(flat, [(0, 1), (1, 3), (2, 5), (0, 2)]);
        assert_eq!(full.unread_entries, [3, 5]);
        assert_eq!(full.name(&full.view[0]), "Ann");

        let topic: Topic = serde_json::from_value(serde_json::json!({
            "id": 7, "title": "Week 1", "message": "<p>Say hi</p>"
        }))
        .unwrap();
        let text = body(&topic, &Ok(full), None);
        assert!(text.contains("3 replies, 2 new"), "{}", text);
        assert!(text.contains("\n    ● Bo"), "{}", text);
        assert!(text.contains("\n        Re re"), "{}", text);
        assert!(text.contains("(deleted post)"));
    }
}
