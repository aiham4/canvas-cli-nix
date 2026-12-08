use std::{
    fmt::Display,
    io::Write,
    path::{Path, PathBuf},
};

use crate::{pages, Config};
use anyhow::anyhow;
use canvas_cli::{preview, safe_file_name, ui, with_spinner, Canvas, Course, DateTime};
use colored::Colorize;
use inquire::Select;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct Module {
    name: Option<String>,
    /// Left out by Canvas when there are too many; then use `items_url`.
    items: Option<Vec<ModuleItem>>,
    items_url: Option<String>,
    /// "locked", "unlocked", "started" or "completed".
    state: Option<String>,
    unlock_at: Option<DateTime>,
}

impl Module {
    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("(no name)")
    }

    fn items(&self) -> &[ModuleItem] {
        self.items.as_deref().unwrap_or(&[])
    }
}

#[derive(Deserialize, Debug, Clone)]
struct ModuleItem {
    title: Option<String>,
    /// File, Page, Discussion, Assignment, Quiz, SubHeader, ExternalUrl or
    /// ExternalTool.
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    indent: usize,
    content_id: Option<u64>,
    html_url: Option<String>,
    /// The API address of what it points to (files: …/api/v1/…/files/<id>).
    url: Option<String>,
    page_url: Option<String>,
    external_url: Option<String>,
    content_details: Option<ContentDetails>,
}

#[derive(Deserialize, Debug, Clone)]
struct ContentDetails {
    due_at: Option<DateTime>,
    #[serde(default)]
    locked_for_user: bool,
}

#[derive(Deserialize, Debug)]
struct FileInfo {
    display_name: Option<String>,
    filename: Option<String>,
    size: Option<u64>,
    /// The download address (empty when it's locked).
    url: Option<String>,
    #[serde(default)]
    locked_for_user: bool,
}

impl FileInfo {
    fn name(&self) -> String {
        self.display_name
            .clone()
            .or(self.filename.clone())
            .unwrap_or_else(|| "file".to_owned())
    }
}

impl ModuleItem {
    fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("(no title)")
    }

    fn icon(&self) -> &'static str {
        match self.kind.as_str() {
            "Page" => "📄",
            "File" => "📎",
            "Assignment" => "📝",
            "Quiz" => "❓",
            "Discussion" => "💬",
            "ExternalUrl" | "ExternalTool" => "🔗",
            _ => "  ",
        }
    }

    fn locked(&self) -> bool {
        self.content_details
            .as_ref()
            .is_some_and(|d| d.locked_for_user)
    }

    /// What it points to, for --list: the page address, file ID, link, due date.
    fn detail(&self) -> Option<String> {
        let due = self
            .content_details
            .as_ref()
            .and_then(|d| d.due_at)
            .map(|d| {
                format!(
                    "due {}",
                    d.with_timezone(&chrono::Local).format("%a %Y-%m-%d %H:%M")
                )
            });
        match self.kind.as_str() {
            "Page" => self.page_url.as_ref().map(|u| format!("page {}", u)),
            "File" => self.content_id.map(|id| format!("file {}", id)),
            "ExternalUrl" => self.external_url.as_ref().map(|u| format!("<{}>", u)),
            _ => due,
        }
    }

    /// Where it is on the web (to open in a browser).
    fn web_address(&self) -> Option<&str> {
        self.external_url.as_deref().or(self.html_url.as_deref())
    }
}

impl Display for ModuleItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let indent = "  ".repeat(self.indent);
        if self.kind == "SubHeader" {
            return write!(f, "{}{}", indent, self.title().bold());
        }
        write!(f, "{}{} {}", indent, self.icon(), self.title())?;
        if self.locked() {
            write!(f, "  {}", "(locked)".yellow())?;
        }
        if let Some(detail) = self.detail() {
            write!(f, "  {}", detail.dimmed())?;
        }
        Ok(())
    }
}

impl Display for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}  {}",
            self.name(),
            format!("{} items", self.items().len()).dimmed()
        )?;
        if self.state.as_deref() == Some("locked") {
            let until = self
                .unlock_at
                .map(|d| {
                    format!(
                        " until {}",
                        d.with_timezone(&chrono::Local).format("%Y-%m-%d")
                    )
                })
                .unwrap_or_default();
            write!(f, "  {}", format!("(locked{})", until).yellow())?;
        }
        Ok(())
    }
}

#[derive(clap::Parser, Debug)]
/// See a course's modules: pages, files, links and assignments, in order
pub struct ModulesCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print the modules and their items instead of browsing them
    #[clap(long, short)]
    list: bool,

    /// With --list: also print the text of every page in the modules
    #[clap(long, short, requires = "list")]
    pages: bool,

    /// Only modules whose name contains this (any case)
    #[clap(long, short)]
    module: Option<String>,

    /// Download every file in the modules into this folder, one folder per
    /// module (works even when the course's Files tab is turned off)
    #[clap(long, short, value_name = "FOLDER", conflicts_with = "list")]
    download: Option<PathBuf>,
}

impl ModulesCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        if let Some(folder) = &self.download {
            let modules = load(&canvas, &course, self.module.as_deref()).await?;
            return download_all(&canvas, &modules, folder).await;
        }
        if self.list {
            let modules = load(&canvas, &course, self.module.as_deref()).await?;
            return print_list(&canvas, &course, &modules, self.pages).await;
        }
        run(&canvas, &course).await
    }
}

/// The course's modules with all their items (only those matching
/// `filter`, if given), with a spinner.
async fn load(
    canvas: &Canvas,
    course: &Course,
    filter: Option<&str>,
) -> Result<Vec<Module>, anyhow::Error> {
    with_spinner("Getting the modules", load_quietly(canvas, course, filter)).await
}

/// `load` without a spinner (for running next to other requests, which
/// show their own).
async fn load_quietly(
    canvas: &Canvas,
    course: &Course,
    filter: Option<&str>,
) -> Result<Vec<Module>, anyhow::Error> {
    let mut modules = canvas
        .get_all::<Module>(format!(
            "/api/v1/courses/{}/modules?include[]=items&include[]=content_details",
            course.id
        ))
        .await?;
    if let Some(filter) = filter {
        let filter = filter.to_lowercase();
        modules.retain(|m| m.name().to_lowercase().contains(&filter));
    }
    // Canvas leaves the items out of big modules: get those separately.
    let missing: Vec<usize> = (0..modules.len())
        .filter(|&i| modules[i].items.is_none() && modules[i].items_url.is_some())
        .collect();
    let fetched = futures::future::join_all(missing.iter().map(|&i| {
        let url = format!(
            "{}?include[]=content_details",
            modules[i].items_url.as_deref().unwrap_or_default()
        );
        async move { canvas.get_all::<ModuleItem>(url).await }
    }))
    .await;
    for (i, items) in missing.into_iter().zip(fetched) {
        modules[i].items = Some(items?);
    }
    Ok(modules)
}

/// What one module links to: its files and its pages.
pub(crate) struct ModuleLinks {
    pub name: String,
    /// File IDs (files of this course).
    pub files: Vec<u64>,
    /// Page addresses (what follows /pages/), not locked ones.
    pub pages: Vec<String>,
}

/// What the course's modules link to, module by module (no spinner).
/// Their files can be downloaded even when the course's Files tab is
/// turned off (then Canvas refuses to list the course's files).
pub(crate) async fn links(
    canvas: &Canvas,
    course: &Course,
) -> Result<Vec<ModuleLinks>, anyhow::Error> {
    let modules = load_quietly(canvas, course, None).await?;
    Ok(modules
        .iter()
        .map(|m| ModuleLinks {
            name: m.name().to_owned(),
            files: m
                .items()
                .iter()
                .filter(|i| i.kind == "File")
                .filter_map(|i| i.content_id)
                .collect(),
            pages: m
                .items()
                .iter()
                .filter(|i| i.kind == "Page" && !i.locked())
                .filter_map(|i| i.page_url.clone())
                .collect(),
        })
        .collect())
}

async fn print_list(
    canvas: &Canvas,
    course: &Course,
    modules: &[Module],
    with_pages: bool,
) -> Result<(), anyhow::Error> {
    if modules.is_empty() {
        ui::say(format!("No modules in {}", course.name));
        return Ok(());
    }
    let mut out = String::new();
    for module in modules {
        out.push_str(&format!("{}\n", format!("█ {}", module).bold()));
        for item in module.items() {
            out.push_str(&format!("    {}\n", item));
            if with_pages && item.kind == "Page" && !item.locked() {
                if let Some(address) = &item.page_url {
                    match pages::fetch(canvas, course.id, address).await {
                        Ok(page) => {
                            let (_, body) = page.parts();
                            for line in body.trim_end().lines() {
                                out.push_str(format!("        {}", line).trim_end());
                                out.push('\n');
                            }
                            out.push('\n');
                        }
                        Err(e) => out.push_str(&format!("        {} {:#}\n", "✗".red(), e)),
                    }
                }
            }
        }
        out.push('\n');
    }
    crate::announcements::pager(&out);
    Ok(())
}

/// Download every file in `modules` into `folder/<module>/`.
async fn download_all(
    canvas: &Canvas,
    modules: &[Module],
    folder: &Path,
) -> Result<(), anyhow::Error> {
    let (mut got, mut had, mut failed) = (0, 0, 0);
    for module in modules {
        let files: Vec<&ModuleItem> = module.items().iter().filter(|i| i.kind == "File").collect();
        if files.is_empty() {
            continue;
        }
        let dir = folder.join(safe_file_name(module.name()));
        for item in files {
            match download_file(canvas, item, &dir).await {
                Ok((path, true)) => {
                    got += 1;
                    println!("{} {}", "✓".green(), path.display());
                }
                Ok((path, false)) => {
                    had += 1;
                    println!(
                        "{} {} {}",
                        "=".dimmed(),
                        path.display(),
                        "(already there)".dimmed()
                    );
                }
                Err(e) => {
                    failed += 1;
                    println!("{} {}: {:#}", "✗".red(), item.title(), e);
                }
            }
        }
    }
    println!(
        "{} {} downloaded, {} already there, {} failed, into {}",
        "✓".green(),
        got,
        had,
        failed,
        folder.display()
    );
    if failed > 0 {
        Err(anyhow!("{} file(s) couldn't be downloaded", failed))
    } else {
        Ok(())
    }
}

/// Look up a file item and download it into `dir` (true), unless a file
/// of the same name and size is already there (false).
async fn download_file(
    canvas: &Canvas,
    item: &ModuleItem,
    dir: &Path,
) -> Result<(PathBuf, bool), anyhow::Error> {
    let info = file_info(canvas, item).await?;
    let path = dir.join(safe_file_name(&info.name()));
    if let (Ok(meta), Some(size)) = (std::fs::metadata(&path), info.size) {
        if meta.len() == size {
            return Ok((path, false));
        }
    }
    let url = info
        .url
        .as_deref()
        .filter(|u| !u.is_empty() && !info.locked_for_user)
        .ok_or_else(|| anyhow!("locked"))?;
    std::fs::create_dir_all(dir)?;
    // Into a temporary name first, so a broken download isn't mistaken
    // for the file.
    let partial = path.with_extension(match path.extension() {
        Some(ext) => format!("{}.part", ext.to_string_lossy()),
        None => "part".to_owned(),
    });
    let mut response = canvas.send(canvas.download_request(url)?).await?;
    let mut out = std::fs::File::create(&partial)?;
    while let Some(chunk) = response.chunk().await? {
        out.write_all(&chunk)?;
    }
    out.flush()?;
    std::fs::rename(&partial, &path)?;
    Ok((path, true))
}

async fn file_info(canvas: &Canvas, item: &ModuleItem) -> Result<FileInfo, anyhow::Error> {
    let api = item
        .url
        .as_deref()
        .ok_or_else(|| anyhow!("Canvas gave no address for this file"))?;
    canvas.get(api).await
}

/// Browse: pick a module, then an item. Pages open as text, files open in
/// their app (or download), the rest open in the browser.
pub async fn run(canvas: &Canvas, course: &Course) -> Result<(), anyhow::Error> {
    let _session = ui::Session::start()?;
    ui::page(&[&course.name, "Modules"]);
    let modules = load(canvas, course, None).await?;
    if modules.is_empty() {
        ui::say(format!("No modules in {}", course.name));
        return Ok(());
    }
    let mut module_cursor = 0;
    loop {
        ui::page(&[&course.name, "Modules"]);
        let Some(module) = Select::new("Modules, type to search:", modules.iter().collect())
            .with_page_size(20)
            .with_starting_cursor(module_cursor.min(modules.len() - 1))
            .prompt_skippable()?
        else {
            return Ok(());
        };
        module_cursor = modules
            .iter()
            .position(|m| std::ptr::eq(m, module))
            .unwrap_or(0);
        let items = module.items();
        if items.is_empty() {
            ui::say(format!("{} is empty", module.name()));
            continue;
        }
        let mut item_cursor = 0;
        loop {
            let crumbs = [course.name.as_str(), "Modules", module.name()];
            ui::page(&crumbs);
            let Some(item) = Select::new("Type to search:", items.iter().collect())
                .with_page_size(20)
                .with_starting_cursor(item_cursor.min(items.len() - 1))
                .prompt_skippable()?
            else {
                break;
            };
            item_cursor = items
                .iter()
                .position(|i| std::ptr::eq(i, item))
                .unwrap_or(0);
            if let Err(e) = open_item(canvas, course, &crumbs, item).await {
                if canvas_cli::is_cancel(&e) {
                    continue;
                }
                ui::say(format!("{} {:#}", "✗".red(), e));
            }
        }
    }
}

async fn open_item(
    canvas: &Canvas,
    course: &Course,
    crumbs: &[&str],
    item: &ModuleItem,
) -> Result<(), anyhow::Error> {
    let mut crumbs = crumbs.to_vec();
    crumbs.push(item.title());
    match item.kind.as_str() {
        "SubHeader" => Ok(()),
        "Page" => {
            let address = item
                .page_url
                .as_deref()
                .ok_or_else(|| anyhow!("Canvas gave no address for this page"))?;
            let page =
                with_spinner("Getting the page", pages::fetch(canvas, course.id, address)).await?;
            let (meta, body) = page.parts();
            ui::view(&crumbs, page.title(), &meta, &body)
        }
        "File" => {
            const OPEN: &str = "Open";
            const SAVE: &str = "Download to the current folder";
            let choice = Select::new(item.title(), vec![OPEN, SAVE]).prompt()?;
            let info = with_spinner("Looking up the file", file_info(canvas, item)).await?;
            if choice == OPEN {
                let url = info
                    .url
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .ok_or_else(|| anyhow!("locked"))?;
                let status = preview::preview(canvas, &crumbs, url, &info.name()).await?;
                ui::say(status);
            } else {
                let (path, new) = with_spinner(
                    format!("Downloading {}", info.name()),
                    download_file(canvas, item, Path::new(".")),
                )
                .await?;
                ui::say(format!(
                    "{} {}{}",
                    "✓".green(),
                    path.display(),
                    if new { "" } else { " (already there)" }
                ));
            }
            Ok(())
        }
        _ => {
            let address = item
                .web_address()
                .ok_or_else(|| anyhow!("Canvas gave no address for this item"))?;
            let open = inquire::Confirm::new(&format!("Open {} in the browser?", item.title()))
                .with_help_message(address)
                .with_default(true)
                .prompt()?;
            if open {
                preview::open_url(address)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modules_and_items() {
        let modules: Vec<Module> = serde_json::from_str(
            r#"[{"id":1,"name":"Group project","state":"unlocked","items_url":"https://c/api/v1/courses/1/modules/1/items",
                 "items":[
                   {"id":10,"title":"Peer review tasks","type":"Page","indent":1,"page_url":"peer-review-tasks","html_url":"https://c/courses/1/modules/items/10"},
                   {"id":11,"title":"Manual","type":"File","content_id":77,"url":"https://c/api/v1/courses/1/files/77"},
                   {"id":12,"title":"QIA","type":"ExternalUrl","external_url":"https://quantum-internet.team"},
                   {"id":13,"title":"Report","type":"Assignment","content_details":{"due_at":"2027-01-12T22:59:00Z","locked_for_user":false}}
                 ]},
                {"id":2,"name":"Big","items_url":"https://c/api/v1/courses/1/modules/2/items"}]"#,
        )
        .unwrap();
        assert_eq!(modules[0].items().len(), 4);
        assert!(modules[1].items.is_none());
        let items = modules[0].items();
        assert_eq!(items[0].detail().as_deref(), Some("page peer-review-tasks"));
        assert_eq!(items[1].detail().as_deref(), Some("file 77"));
        assert_eq!(
            items[2].web_address(),
            Some("https://quantum-internet.team")
        );
        assert!(items[3].detail().unwrap().starts_with("due "));
    }
}
