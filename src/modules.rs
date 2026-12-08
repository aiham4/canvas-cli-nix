//! A course's modules (for courses organized in them), like Canvas'
//! Modules page: each module with its items and what's done. Items open
//! here where canvas-cli can show them (pages, files, assignments,
//! discussions), in the browser otherwise (quizzes, links, tools).

use std::fmt::Display;

use crate::{assignments::due, Config};
use anyhow::anyhow;
use canvas_cli::{
    html_to_text, preview, ui,
    ui::{Confirm, Select},
    with_spinner, Canvas, Course, DateTime, Numbered,
};
use colored::Colorize;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct Module {
    id: u64,
    name: String,
    unlock_at: Option<DateTime>,
    /// Yours: "locked", "unlocked", "started", "completed" (not for
    /// teachers).
    state: Option<String>,
    #[serde(default)]
    require_sequential_progress: bool,
    #[serde(default)]
    items_count: usize,
    items_url: Option<String>,
    /// Missing when the module has too many; then from items_url.
    items: Option<Vec<Item>>,
}

#[derive(Deserialize, Debug, Clone)]
struct Item {
    id: u64,
    title: String,
    /// File, Page, Discussion, Assignment, Quiz, SubHeader, ExternalUrl,
    /// ExternalTool.
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    indent: usize,
    content_id: Option<u64>,
    /// Canvas' page for it (opening it there counts as viewing it).
    html_url: Option<String>,
    /// Its API address (File, Page, Assignment, Discussion, Quiz).
    url: Option<String>,
    page_url: Option<String>,
    external_url: Option<String>,
    completion_requirement: Option<Requirement>,
    content_details: Option<Details>,
}

#[derive(Deserialize, Debug, Clone)]
struct Requirement {
    #[serde(rename = "type")]
    kind: String,
    min_score: Option<f64>,
    min_percentage: Option<f64>,
    /// Only for students.
    completed: Option<bool>,
}

#[derive(Deserialize, Debug, Clone, Default)]
struct Details {
    due_at: Option<DateTime>,
    #[serde(default)]
    locked_for_user: bool,
}

impl Requirement {
    /// What it asks: "view", "submit", ...
    fn what(&self) -> String {
        match self.kind.as_str() {
            "must_view" => "view".to_owned(),
            "must_submit" => "submit".to_owned(),
            "must_contribute" => "contribute".to_owned(),
            "must_mark_done" => "mark done".to_owned(),
            "min_score" => match self.min_score {
                Some(score) => {
                    format!("score at least {}", crate::assignments::format_score(score))
                }
                None => "score".to_owned(),
            },
            "min_percentage" => match self.min_percentage {
                Some(p) => format!("score at least {}%", crate::assignments::format_score(p)),
                None => "score".to_owned(),
            },
            other => other.replace('_', " "),
        }
    }
}

impl Item {
    fn kind_label(&self) -> &str {
        match self.kind.as_str() {
            "File" => "file",
            "Page" => "page",
            "Discussion" => "discussion",
            "Assignment" => "assignment",
            "Quiz" => "quiz ↗",
            "ExternalUrl" => "link ↗",
            "ExternalTool" => "tool ↗",
            _ => "",
        }
    }

    fn done(&self) -> bool {
        self.completion_requirement
            .as_ref()
            .and_then(|r| r.completed)
            .unwrap_or(false)
    }

    fn locked(&self) -> bool {
        self.content_details
            .as_ref()
            .is_some_and(|d| d.locked_for_user)
    }
}

impl Module {
    fn items(&self) -> &[Item] {
        self.items.as_deref().unwrap_or_default()
    }

    /// (done, required) items, when there are requirements.
    fn progress(&self) -> Option<(usize, usize)> {
        let required: Vec<&Item> = self
            .items()
            .iter()
            .filter(|i| i.completion_requirement.is_some())
            .collect();
        if required.is_empty() || self.state.is_none() {
            return None;
        }
        Some((required.iter().filter(|i| i.done()).count(), required.len()))
    }
}

/// One line on the page: a module, or one of its items.
enum Row<'a> {
    Module(&'a Module),
    Item(&'a Module, &'a Item),
}

impl Display for Row<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Row::Module(m) => {
                write!(f, "{}", m.name.bold())?;
                match m.state.as_deref() {
                    Some("completed") => write!(f, "  {}", "✓ done".green())?,
                    Some("locked") => {
                        write!(f, "  {}", "locked".yellow())?;
                        if let Some(unlock) = m.unlock_at.filter(|t| *t > chrono::Utc::now()) {
                            write!(
                                f,
                                " {}",
                                format!(
                                    "until {}",
                                    unlock
                                        .with_timezone(&chrono::Local)
                                        .format("%a %Y-%m-%d %H:%M")
                                )
                                .yellow()
                            )?;
                        }
                    }
                    _ => {}
                }
                if let Some((done, required)) = m
                    .progress()
                    .filter(|_| m.state.as_deref() != Some("completed"))
                {
                    write!(f, "  {}", format!("{}/{} done", done, required).dimmed())?;
                }
                if m.require_sequential_progress {
                    write!(f, "  {}", "(in order)".dimmed())?;
                }
                Ok(())
            }
            Row::Item(_, item) => {
                let pad = "  ".repeat(1 + item.indent.min(5));
                if item.kind == "SubHeader" {
                    return write!(f, "{}{}", pad, item.title.dimmed().bold());
                }
                write!(f, "{}{}", pad, item.title)?;
                let kind = item.kind_label();
                if !kind.is_empty() {
                    write!(f, "  {}", kind.dimmed())?;
                }
                if let Some(due_at) = item.content_details.as_ref().and_then(|d| d.due_at) {
                    write!(f, "  {}", due(Some(due_at)).dimmed())?;
                }
                if let Some(r) = &item.completion_requirement {
                    match r.completed {
                        Some(true) => write!(f, "  {}", format!("✓ {}", r.what()).green())?,
                        Some(false) => write!(f, "  {}", format!("○ {}", r.what()).yellow())?,
                        None => write!(f, "  {}", format!("({})", r.what()).dimmed())?,
                    }
                }
                if item.locked() {
                    write!(f, "  {}", "locked".yellow())?;
                }
                Ok(())
            }
        }
    }
}

#[derive(clap::Parser, Debug)]
/// Go through a course's modules
pub struct ModulesCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print them instead of browsing them
    #[clap(long, short)]
    list: bool,
}

impl ModulesCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(&canvas, &course, self.list).await
    }
}

async fn fetch(canvas: &Canvas, course: &Course) -> Result<Vec<Module>, anyhow::Error> {
    let mut modules: Vec<Module> = canvas
        .get_all(format!(
            "/api/v1/courses/{}/modules?include[]=items&include[]=content_details",
            course.id
        ))
        .await?;
    // Big modules come without their items: get those separately.
    for module in &mut modules {
        if module.items.is_none() && module.items_count > 0 {
            let url = module.items_url.clone().unwrap_or_else(|| {
                format!("/api/v1/courses/{}/modules/{}/items", course.id, module.id)
            });
            let separator = if url.contains('?') { '&' } else { '?' };
            module.items = Some(
                canvas
                    .get_all(format!("{}{}include[]=content_details", url, separator))
                    .await?,
            );
        }
    }
    Ok(modules)
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    let _web = ui::web(format!("/courses/{}/modules", course.id));
    let crumbs = [course.name.as_str(), "Modules"];
    ui::page(&crumbs);
    let mut modules = with_spinner("Getting the modules", fetch(canvas, course)).await?;
    if modules.is_empty() {
        ui::say(format!("No modules in {}", course.name));
        return Ok(());
    }

    if list {
        for (i, module) in modules.iter().enumerate() {
            if i > 0 {
                println!();
            }
            println!("{}", Row::Module(module));
            for item in module.items() {
                println!("{}", Row::Item(module, item));
            }
        }
        return Ok(());
    }

    // Start at the first module that isn't done.
    let mut cursor: Option<usize> = None;
    loop {
        let rows: Vec<Row> = modules
            .iter()
            .flat_map(|m| {
                std::iter::once(Row::Module(m))
                    .chain(m.items().iter().map(move |i| Row::Item(m, i)))
            })
            .collect();
        let start = cursor.unwrap_or_else(|| {
            rows.iter()
                .position(|r| {
                    matches!(r, Row::Module(m) if m.state.as_deref().is_some_and(|s| s != "completed"))
                })
                .unwrap_or(0)
        });
        ui::page(&crumbs);
        let choices: Vec<Numbered<&Row>> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| Numbered(i, r))
            .collect();
        let Some(choice) = Select::new("Enter opens an item, type to search:", choices)
            .with_page_size(20)
            .with_starting_cursor(start)
            .prompt_skippable()?
        else {
            return Ok(());
        };
        cursor = Some(choice.0);
        let Row::Item(module, item) = &rows[choice.0] else {
            continue;
        };
        if item.kind == "SubHeader" {
            continue;
        }
        let (module, item) = ((*module).clone(), (*item).clone());
        drop(rows);
        match open_item(canvas, course, &module, &item).await {
            Ok(Some(message)) => ui::say(format!("{} {}", "✓".green(), message)),
            Ok(None) => {}
            Err(e) if canvas_cli::is_cancel(&e) => {}
            Err(e) if canvas_cli::is_interrupt(&e) => return Err(e),
            Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
        }
        // What's done may have changed.
        if item.completion_requirement.is_some() {
            if let Ok(fresh) = with_spinner("Updating", fetch(canvas, course)).await {
                modules = fresh;
            }
        }
    }
}

#[derive(Deserialize, Debug)]
struct FileInfo {
    display_name: Option<String>,
    filename: Option<String>,
    url: Option<String>,
    size: Option<u64>,
    lock_explanation: Option<String>,
}

#[derive(Deserialize, Debug)]
struct Page {
    title: Option<String>,
    body: Option<String>,
    updated_at: Option<DateTime>,
    #[serde(default)]
    locked_for_user: bool,
    lock_explanation: Option<String>,
}

/// Open a module item; a message for the next page, if any.
async fn open_item(
    canvas: &Canvas,
    course: &Course,
    module: &Module,
    item: &Item,
) -> Result<Option<String>, anyhow::Error> {
    let _web = item.html_url.clone().map(ui::web);
    let crumbs = [course.name.as_str(), "Modules", item.title.as_str()];
    ui::page(&crumbs);
    // Whether you've now seen it here (not on Canvas' own page for it).
    let mut seen_here = true;
    let message = match item.kind.as_str() {
        "File" => {
            let message = file(canvas, course, &crumbs, item).await?;
            seen_here = message.is_some();
            message
        }
        "Page" => {
            page(canvas, course, &crumbs, item).await?;
            None
        }
        "Assignment" => {
            let id = item
                .content_id
                .ok_or_else(|| anyhow!("Canvas doesn't say which assignment"))?;
            crate::assignments::open(canvas, course, id).await?;
            None
        }
        "Discussion" => {
            let id = item
                .content_id
                .ok_or_else(|| anyhow!("Canvas doesn't say which discussion"))?;
            crate::discussions::open(canvas, course, id).await?;
            None
        }
        "ExternalUrl" => {
            // Straight to the website (Canvas' page for it would only
            // send you there).
            let url = item
                .external_url
                .clone()
                .ok_or_else(|| anyhow!("Canvas gives no address for this link"))?;
            preview::open_url(&url)?;
            Some(format!("Opened {} in your browser", item.title))
        }
        // Quizzes, tools and anything else: Canvas' page for it (which
        // counts the view itself).
        _ => {
            seen_here = false;
            let url = item
                .html_url
                .clone()
                .ok_or_else(|| anyhow!("Canvas gives no page for this item"))?;
            canvas_cli::open_in_browser(canvas, &url).await?;
            Some(format!("Opened {} in your browser", item.title))
        }
    };

    if let Some(requirement) = item
        .completion_requirement
        .as_ref()
        .filter(|_| !item.done())
    {
        let path = format!(
            "/api/v1/courses/{}/modules/{}/items/{}",
            course.id, module.id, item.id
        );
        match requirement.kind.as_str() {
            // Seen here rather than on Canvas' page: tell Canvas.
            "must_view" if seen_here => {
                let _ = canvas
                    .send(
                        canvas
                            .client()
                            .post(canvas.url(&format!("{}/mark_read", path))),
                    )
                    .await;
            }
            "must_mark_done" => {
                ui::page(&crumbs);
                if Confirm::new(&format!(
                    "Mark {} as done? (the module asks for it)",
                    item.title
                ))
                .with_default(false)
                .prompt()?
                {
                    canvas.put_empty(&format!("{}/done", path)).await?;
                    return Ok(Some(format!("Marked {} as done", item.title)));
                }
            }
            _ => {}
        }
    }
    Ok(message)
}

/// A page (Canvas' wiki pages) to read.
async fn page(
    canvas: &Canvas,
    course: &Course,
    crumbs: &[&str],
    item: &Item,
) -> Result<(), anyhow::Error> {
    let path = match (&item.url, &item.page_url) {
        (Some(url), _) => url.clone(),
        (None, Some(page_url)) => format!("/api/v1/courses/{}/pages/{}", course.id, page_url),
        _ => return Err(anyhow!("Canvas doesn't say which page")),
    };
    let page: Page = with_spinner("Getting the page", canvas.get(&path)).await?;
    let title = page.title.clone().unwrap_or_else(|| item.title.clone());
    let mut meta = Vec::new();
    if let Some(updated) = page.updated_at {
        meta.push(format!(
            "updated {}",
            updated
                .with_timezone(&chrono::Local)
                .format("%a %Y-%m-%d %H:%M")
        ));
    }
    let body = if page.locked_for_user {
        format!(
            "🔒 {}",
            page.lock_explanation
                .as_deref()
                .map(html_to_text)
                .unwrap_or_else(|| "This page is locked.".to_owned())
        )
    } else {
        html_to_text(page.body.as_deref().unwrap_or(""))
    };
    tokio::task::block_in_place(|| ui::view(crumbs, &title, &meta, &body))
}

/// A file: open it for a look, or download it.
async fn file(
    canvas: &Canvas,
    course: &Course,
    crumbs: &[&str],
    item: &Item,
) -> Result<Option<String>, anyhow::Error> {
    let path = match (&item.url, item.content_id) {
        (Some(url), _) => url.clone(),
        (None, Some(id)) => format!("/api/v1/courses/{}/files/{}", course.id, id),
        _ => return Err(anyhow!("Canvas doesn't say which file")),
    };
    let info: FileInfo = with_spinner("Getting the file", canvas.get(&path)).await?;
    let name = info
        .display_name
        .clone()
        .or(info.filename.clone())
        .unwrap_or_else(|| item.title.clone());
    let Some(url) = info.url.clone().filter(|u| !u.is_empty()) else {
        let why = info
            .lock_explanation
            .as_deref()
            .map(html_to_text)
            .unwrap_or_else(|| "Canvas gives no download link for it".to_owned());
        return Err(anyhow!("{}: {}", name, why));
    };
    let size = info
        .size
        .map(|s| format!(" ({})", human_bytes::human_bytes(s as f64)))
        .unwrap_or_default();
    let open = format!(
        "Open it (a temporary copy, deleted when you close it){}",
        size
    );
    let save = format!("Download it to the current folder{}", size);
    const BACK: &str = "Back";
    ui::page(crumbs);
    let Some(choice) =
        Select::new(&name, vec![open.clone(), save.clone(), BACK.to_owned()]).prompt_skippable()?
    else {
        return Ok(None);
    };
    if choice == open {
        Ok(Some(preview::preview(canvas, crumbs, &url, &name).await?))
    } else if choice == save {
        let path = canvas_cli::save_file(canvas, &url, &name).await?;
        Ok(Some(format!("Saved {}", path.display())))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_modules() {
        let module: Module = serde_json::from_value(serde_json::json!({
            "id": 1, "name": "Week 1", "position": 1, "unlock_at": null,
            "require_sequential_progress": false, "state": "started",
            "items_count": 3, "items_url": "https://c.example.edu/api/v1/courses/5/modules/1/items",
            "items": [
                {"id": 10, "module_id": 1, "position": 1, "title": "Intro", "indent": 0,
                 "type": "SubHeader"},
                {"id": 11, "module_id": 1, "position": 2, "title": "Welcome", "indent": 1,
                 "type": "Page", "page_url": "welcome",
                 "html_url": "https://c.example.edu/courses/5/modules/items/11",
                 "url": "https://c.example.edu/api/v1/courses/5/pages/welcome",
                 "completion_requirement": {"type": "must_view", "completed": true}},
                {"id": 12, "module_id": 1, "position": 3, "title": "Homework 1", "indent": 1,
                 "type": "Assignment", "content_id": 99,
                 "completion_requirement": {"type": "min_score", "min_score": 7.0, "completed": false},
                 "content_details": {"points_possible": 10.0, "due_at": "2026-12-01T10:00:00Z",
                                     "locked_for_user": false}}
            ]
        }))
        .unwrap();
        assert_eq!(module.progress(), Some((1, 2)));
        assert_eq!(
            module.items()[2]
                .completion_requirement
                .as_ref()
                .unwrap()
                .what(),
            "score at least 7"
        );
        let text = Row::Item(&module, &module.items()[1]).to_string();
        assert!(text.contains("Welcome"), "{}", text);
        assert!(text.contains("✓ view"), "{}", text);
    }
}
