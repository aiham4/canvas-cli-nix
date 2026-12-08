use std::fmt::Display;

use crate::Config;
use anyhow::anyhow;
use canvas_cli::{html_to_text, ui, with_spinner, Canvas, Course, DateTime};
use colored::Colorize;
use inquire::Select;
use serde_derive::Deserialize;

/// A page as the course's list of pages gives it (without its text).
#[derive(Deserialize, Debug, Clone)]
pub struct PageInfo {
    /// Its address in the course: …/courses/<id>/pages/<url>
    pub url: String,
    pub title: Option<String>,
    pub updated_at: Option<DateTime>,
    #[serde(default)]
    pub front_page: bool,
}

/// A page with its text.
#[derive(Deserialize, Debug, Clone)]
pub struct Page {
    pub title: Option<String>,
    pub body: Option<String>,
    pub updated_at: Option<DateTime>,
    pub html_url: Option<String>,
    #[serde(default)]
    pub locked_for_user: bool,
    pub lock_explanation: Option<String>,
}

impl Page {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("(no title)")
    }

    /// Its "Updated …" line and its text (with the link at the end).
    pub fn parts(&self) -> (Vec<String>, String) {
        let meta = self
            .updated_at
            .map(|d| {
                vec![format!(
                    "Updated {}",
                    d.with_timezone(&chrono::Local).format("%a %Y-%m-%d %H:%M")
                )]
            })
            .unwrap_or_default();
        let mut body = if self.locked_for_user {
            format!(
                "(locked) {}",
                html_to_text(self.lock_explanation.as_deref().unwrap_or(""))
            )
        } else {
            html_to_text(self.body.as_deref().unwrap_or(""))
        };
        body.push('\n');
        if let Some(url) = &self.html_url {
            body.push_str(&format!("\n{}\n", url));
        }
        (meta, body)
    }

    /// The page as text: title, date, text.
    pub fn render(&self) -> String {
        let (meta, body) = self.parts();
        let mut out = format!("{}\n", self.title().bold());
        for line in meta {
            out.push_str(&format!("{}\n", line.dimmed()));
        }
        out.push('\n');
        out.push_str(&body);
        out
    }
}

/// Get one page, by its address (`url` in Canvas' terms).
pub async fn fetch(canvas: &Canvas, course_id: u64, url: &str) -> Result<Page, anyhow::Error> {
    canvas
        .get(format!(
            "/api/v1/courses/{}/pages/{}",
            course_id,
            encode_segment(url)
        ))
        .await
}

/// Percent-encode one path segment (page addresses are usually safe
/// already, but one typed by hand may not be).
fn encode_segment(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{:02X}", b),
        })
        .collect()
}

struct Row(PageInfo);

impl Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let page = &self.0;
        let date = page
            .updated_at
            .map(|d| {
                d.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_else(|| "          ".to_owned());
        write!(
            f,
            "{}  {}",
            date.dimmed(),
            page.title.as_deref().unwrap_or(&page.url)
        )?;
        if page.front_page {
            write!(f, "  {}", "(front page)".cyan())?;
        }
        Ok(())
    }
}

#[derive(clap::Parser, Debug)]
/// Read a course's pages (course information, project descriptions, ...)
pub struct PagesCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print the list of pages instead of browsing them
    #[clap(long, short)]
    list: bool,

    /// Print this page: its address (what follows /pages/ in its link) or
    /// part of its title
    page: Option<String>,
}

impl PagesCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        match &self.page {
            Some(page) => print_one(&canvas, &course, page).await,
            None => run(&canvas, &course, self.list).await,
        }
    }
}

/// The course's pages, or why there are none to list.
async fn list_pages(canvas: &Canvas, course: &Course) -> Result<Vec<PageInfo>, anyhow::Error> {
    let mut pages = with_spinner(
        "Getting the pages",
        canvas.get_all::<PageInfo>(format!("/api/v1/courses/{}/pages?sort=title", course.id)),
    )
    .await
    .map_err(|e| {
        anyhow!(
            "{:#}\nThis course's list of pages isn't available (its Pages tab may be turned off). \
             Pages in its modules can still be read: canvas-cli modules -c {} --list --pages",
            e,
            course.id
        )
    })?;
    // The front page first, then by title.
    pages.sort_by_key(|p| {
        (
            !p.front_page,
            p.title.clone().unwrap_or_default().to_lowercase(),
        )
    });
    Ok(pages)
}

/// Print one page, picked by address or by (part of) its title.
async fn print_one(canvas: &Canvas, course: &Course, wanted: &str) -> Result<(), anyhow::Error> {
    let address = match list_pages(canvas, course).await {
        Ok(pages) => {
            let lower = wanted.to_lowercase();
            if let Some(page) = pages.iter().find(|p| p.url == wanted) {
                page.url.clone()
            } else {
                let matches: Vec<&PageInfo> = pages
                    .iter()
                    .filter(|p| {
                        p.title
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&lower))
                    })
                    .collect();
                match matches.as_slice() {
                    [one] => one.url.clone(),
                    [] => wanted.to_owned(), // maybe a page that isn't listed
                    many => {
                        return Err(anyhow!(
                            "{} pages match \"{}\":\n{}",
                            many.len(),
                            wanted,
                            many.iter()
                                .map(|p| format!(
                                    "  {}  ({})",
                                    p.title.as_deref().unwrap_or(""),
                                    p.url
                                ))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ))
                    }
                }
            }
        }
        // No list (Pages tab off): try it as an address.
        Err(_) => wanted.to_owned(),
    };
    let page = with_spinner("Getting the page", fetch(canvas, course.id, &address))
        .await
        .map_err(|e| anyhow!("{:#}\nNo page \"{}\" in {}", e, wanted, course.name))?;
    crate::announcements::pager(&page.render());
    Ok(())
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    ui::page(&[&course.name, "Pages"]);
    let pages = list_pages(canvas, course).await?;
    if pages.is_empty() {
        ui::say(format!("No pages in {}", course.name));
        return Ok(());
    }

    if list {
        for page in &pages {
            println!("{}  {}", Row(page.clone()), page.url.dimmed());
        }
        return Ok(());
    }

    let rows: Vec<Row> = pages.into_iter().map(Row).collect();
    let mut cursor = 0;
    loop {
        ui::page(&[&course.name, "Pages"]);
        let Some(choice) = Select::new("Type to search:", rows.iter().collect())
            .with_page_size(20)
            .with_starting_cursor(cursor.min(rows.len() - 1))
            .prompt_skippable()?
        else {
            return Ok(());
        };
        cursor = rows
            .iter()
            .position(|r| std::ptr::eq(r, choice))
            .unwrap_or(0);
        let info = &rows[cursor].0;
        let page = with_spinner("Getting the page", fetch(canvas, course.id, &info.url)).await?;
        let (meta, body) = page.parts();
        ui::view(
            &[course.name.as_str(), "Pages", page.title()],
            page.title(),
            &meta,
            &body,
        )?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_page_addresses() {
        assert_eq!(encode_segment("group-project_2"), "group-project_2");
        assert_eq!(encode_segment("a b/c"), "a%20b%2Fc");
    }
}
