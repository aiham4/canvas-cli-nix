//! The files a course links to from its modules, pages, syllabus and
//! assignments.
//!
//! Canvas' list of a course's files leaves some out: all of them when the
//! course's Files tab is turned off, and files hidden in Files ("only
//! available with a link"), which teachers often link from a schedule
//! page, the syllabus or an assignment. Through those links they still
//! open, as on the web. `download` uses this to show them too.

use std::collections::HashSet;

use canvas_cli::{Canvas, Course};
use futures::StreamExt;
use regex::Regex;
use serde_derive::Deserialize;

/// A link to a file: which course it's in, and its ID.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FileRef {
    pub course: u64,
    pub file: u64,
}

/// Where links were found (a module, a page, "Syllabus", an assignment)
/// and the files they point to, in order.
pub struct Source {
    pub title: String,
    pub files: Vec<FileRef>,
}

#[derive(Deserialize)]
struct PageText {
    title: Option<String>,
    body: Option<String>,
    #[serde(default)]
    front_page: bool,
}

#[derive(Deserialize)]
struct Syllabus {
    syllabus_body: Option<String>,
}

#[derive(Deserialize)]
struct AssignmentText {
    name: Option<String>,
    description: Option<String>,
}

/// Everything the course links to, in this order: its modules (their
/// files), its pages (front page first, then by title; with the Pages tab
/// turned off: the pages in its modules and the front page), the
/// syllabus, the assignments' descriptions. Each file is listed once,
/// where it's linked first; sources without files are left out.
///
/// Best effort: whatever Canvas refuses (a tab turned off) is skipped.
/// No spinner (it runs next to other requests, which show their own).
pub async fn sources(canvas: &Canvas, course: &Course) -> Vec<Source> {
    let id = course.id;
    let (modules, pages, front_page, syllabus, assignments) = futures::join!(
        crate::modules::links(canvas, course),
        canvas.get_all::<PageText>(format!("/api/v1/courses/{}/pages?include[]=body", id)),
        canvas.get::<PageText>(format!("/api/v1/courses/{}/front_page", id)),
        canvas.get::<Syllabus>(format!("/api/v1/courses/{}?include[]=syllabus_body", id)),
        canvas.get_all::<AssignmentText>(format!("/api/v1/courses/{}/assignments", id)),
    );
    let modules = skipped(modules, "modules").unwrap_or_default();

    // (title, HTML) of everything with text, in order.
    let mut texts: Vec<(String, String)> = Vec::new();
    match pages {
        Ok(mut pages) => {
            pages.sort_by_key(|p| {
                (
                    !p.front_page,
                    p.title.clone().unwrap_or_default().to_lowercase(),
                )
            });
            texts.extend(pages.into_iter().map(page_text));
        }
        Err(e) => {
            log::debug!(
                "No list of pages ({:#}): using the front page and the modules' pages",
                e
            );
            if let Some(page) = skipped(front_page, "front page") {
                texts.push(page_text(page));
            }
            let mut seen = HashSet::new();
            let addresses: Vec<&String> = modules
                .iter()
                .flat_map(|m| &m.pages)
                .filter(|a| seen.insert(*a))
                .collect();
            let fetched: Vec<_> = futures::stream::iter(
                addresses
                    .into_iter()
                    .map(|address| crate::pages::fetch(canvas, id, address)),
            )
            .buffered(8)
            .collect()
            .await;
            for page in fetched.into_iter().filter_map(|p| skipped(p, "page")) {
                texts.push((page.title().to_owned(), page.body.unwrap_or_default()));
            }
        }
    }
    if let Some(html) = skipped(syllabus, "syllabus").and_then(|s| s.syllabus_body) {
        texts.push(("Syllabus".to_owned(), html));
    }
    for assignment in skipped(assignments, "assignments").unwrap_or_default() {
        texts.push((
            assignment.name.unwrap_or_else(|| "Assignment".to_owned()),
            assignment.description.unwrap_or_default(),
        ));
    }

    let mut sources: Vec<Source> = modules
        .into_iter()
        .map(|m| Source {
            title: m.name,
            files: m
                .files
                .into_iter()
                .map(|file| FileRef { course: id, file })
                .collect(),
        })
        .collect();
    sources.extend(texts.into_iter().map(|(title, html)| Source {
        files: file_links(&html, &canvas.base_url, id),
        title,
    }));

    // Each file once, where it's linked first.
    let mut seen = HashSet::new();
    for source in &mut sources {
        source.files.retain(|f| seen.insert(f.file));
    }
    sources.retain(|s| !s.files.is_empty());
    sources
}

fn page_text(page: PageText) -> (String, String) {
    (
        page.title.unwrap_or_else(|| "Page".to_owned()),
        page.body.unwrap_or_default(),
    )
}

/// The value, or None (logged) if Canvas refused it.
fn skipped<T>(result: Result<T, anyhow::Error>, what: &str) -> Option<T> {
    result
        .map_err(|e| log::debug!("Skipping the {}: {:#}", what, e))
        .ok()
}

/// The Canvas files that links (`<a href>`) in `html` point to, in order
/// (repeats included). Pictures shown in the text (`<img>`: icons,
/// banners) don't count. Links without a course (`/files/<id>`) count as
/// `course`'s; links to another site are left out.
pub fn file_links(html: &str, base_url: &str, course: u64) -> Vec<FileRef> {
    let anchor = Regex::new(r#"(?is)<a\b[^>]*?\shref\s*=\s*["']([^"']*)["']"#).unwrap();
    let file = Regex::new(
        r"^(?:https?://([^/?#]+))?(?:/api/v1)?(?:/courses/(\d+))?/files/(\d+)(?:[/?#]|$)",
    )
    .unwrap();
    let host = base_url
        .split("://")
        .nth(1)
        .unwrap_or(base_url)
        .trim_end_matches('/')
        .to_lowercase();
    anchor
        .captures_iter(html)
        .filter_map(|a| {
            let found = file.captures(a[1].trim())?;
            if let Some(link_host) = found.get(1) {
                if link_host.as_str().to_lowercase() != host {
                    return None;
                }
            }
            Some(FileRef {
                course: found
                    .get(2)
                    .and_then(|c| c.as_str().parse().ok())
                    .unwrap_or(course),
                file: found[3].parse().ok()?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://canvas.example.edu";

    fn ids(html: &str) -> Vec<(u64, u64)> {
        file_links(html, BASE, 7)
            .into_iter()
            .map(|f| (f.course, f.file))
            .collect()
    }

    #[test]
    fn finds_canvas_file_links() {
        let html = r#"
            <p><a class="instructure_file_link" title="Hard Problems.pptx"
                  href="https://canvas.example.edu/courses/7/files/101?verifier=x&amp;wrap=1"
                  data-api-endpoint="https://canvas.example.edu/api/v1/courses/7/files/101">slides</a></p>
            <a href="/courses/7/files/102/download?verifier=y">notes</a>
            <A HREF='/files/103'>old style</A>
            <a href="https://canvas.example.edu/courses/9/files/104/preview">other course</a>
            <a href="https://canvas.example.edu/api/v1/courses/7/files/105">api</a>"#;
        assert_eq!(
            ids(html),
            [(7, 101), (7, 102), (7, 103), (9, 104), (7, 105)]
        );
    }

    #[test]
    fn skips_pictures_folders_and_other_sites() {
        let html = r#"
            <img src="https://canvas.example.edu/courses/7/files/201/preview">
            <a href="/courses/7/files/folder/Slides">a folder</a>
            <a href="https://elsewhere.org/courses/7/files/202">another site</a>
            <a href="https://canvas.example.edu/courses/7/pages/schedule">a page</a>
            <a href="/courses/7/files/203abc">not a file ID</a>"#;
        assert!(ids(html).is_empty());
    }

    #[test]
    fn keeps_repeats_in_order() {
        let html = r#"<a href="/courses/7/files/2">b</a><a href="/courses/7/files/1">a</a>
                      <a href="/courses/7/files/2/preview">b again</a>"#;
        assert_eq!(ids(html), [(7, 2), (7, 1), (7, 2)]);
    }
}
