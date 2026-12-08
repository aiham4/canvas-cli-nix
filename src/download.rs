use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::Config;
use anyhow::{anyhow, Context};
use canvas_cli::ui::Select;
use canvas_cli::{
    browse::{self, Item, Picked, Tree},
    preview, safe_file_name, ui, with_spinner, Canvas, Course, DateTime,
};
use futures::StreamExt;
use indicatif::{ProgressBar, ProgressStyle};
use regex::Regex;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct Folder {
    id: u64,
    name: String,
    parent_folder_id: Option<u64>,
    #[serde(default)]
    locked_for_user: bool,
    #[serde(default)]
    hidden_for_user: bool,
}

#[derive(Deserialize, Debug, Clone)]
struct File {
    id: u64,
    display_name: String,
    folder_id: Option<u64>,
    /// Empty or missing when you may not download it.
    url: Option<String>,
    size: Option<u64>,
    updated_at: Option<DateTime>,
    #[serde(default)]
    locked_for_user: bool,
}

/// A course's Files: folders and files, as `browse` shows them.
struct CourseFiles {
    canvas: Canvas,
    course_id: u64,
    root: u64,
    folders: HashMap<u64, Folder>,
    subfolders: HashMap<u64, Vec<u64>>,
    files: HashMap<u64, File>,
    files_in: HashMap<u64, Vec<u64>>,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Node {
    Folder(u64),
    File(u64),
}

/// The folder (inside the course's own) for files that are hidden in
/// Files but linked from the course's pages.
const HIDDEN_BUT_LINKED: &str = "Linked from pages (hidden in Files)";

impl CourseFiles {
    async fn load(canvas: &Canvas, course: &Course) -> Result<CourseFiles, anyhow::Error> {
        let (folders, files, sources) = with_spinner("Getting the course's files", async {
            futures::join!(
                canvas.get_all::<Folder>(format!("/api/v1/courses/{}/folders", course.id)),
                canvas.get_all::<File>(format!("/api/v1/courses/{}/files", course.id)),
                crate::linked::sources(canvas, course),
            )
        })
        .await;

        // Canvas' list leaves files out: all of them when the course's
        // Files tab is turned off (403), and files hidden in Files. Both
        // still open through the course's links (modules, pages such as a
        // schedule, syllabus, assignments), as on the web: add those, in
        // folders named after where they're linked from.
        let (mut folders, mut files, files_tab) = match files {
            Ok(files) => {
                let folders = folders.context("Couldn't get the course's folders")?;
                (folders, files, true)
            }
            Err(e) if sources.is_empty() => {
                return Err(
                    e.context("Couldn't get the course's files (its Files page may be turned off)")
                )
            }
            // No Files tab: a made-up top folder, named after the course.
            Err(_) => (
                vec![made_up_folder(u64::MAX, &course.name, None)],
                Vec::new(),
                false,
            ),
        };

        let root = folders
            .iter()
            .find(|f| f.parent_folder_id.is_none())
            .map(|f| f.id)
            .ok_or_else(|| anyhow!("This course has no Files"))?;

        let added =
            add_linked_files(canvas, &sources, root, files_tab, &mut folders, &mut files).await;
        if !files_tab {
            if added == 0 {
                return Err(anyhow!(
                    "Couldn't get the course's files: its Files page is turned off, \
                     and none of the files linked in the course open"
                ));
            }
            ui::say(format!(
                "Canvas won't list this course's files (its Files page is turned off): \
                 showing the {} files its modules and pages link to",
                added
            ));
        } else if added > 0 {
            ui::say(format!(
                "{} file{} hidden in Files but linked from the course's pages: in \"{}\"",
                added,
                if added == 1 { "" } else { "s" },
                HIDDEN_BUT_LINKED
            ));
        }

        let mut subfolders: HashMap<u64, Vec<u64>> = HashMap::new();
        for folder in &folders {
            if let Some(parent) = folder.parent_folder_id {
                subfolders.entry(parent).or_default().push(folder.id);
            }
        }
        let mut files_in: HashMap<u64, Vec<u64>> = HashMap::new();
        for file in &files {
            // Files in folders you can't see are listed under the top.
            let folder = file
                .folder_id
                .filter(|id| folders.iter().any(|f| f.id == *id))
                .unwrap_or(root);
            files_in.entry(folder).or_default().push(file.id);
        }
        Ok(CourseFiles {
            canvas: canvas.clone(),
            course_id: course.id,
            root,
            folders: folders.into_iter().map(|f| (f.id, f)).collect(),
            subfolders,
            files: files.into_iter().map(|f| (f.id, f)).collect(),
            files_in,
        })
    }

    /// Folder names from the top (not included) down to `folder`.
    fn folder_path(&self, mut folder: u64) -> Vec<String> {
        let mut path = Vec::new();
        while folder != self.root {
            let Some(f) = self.folders.get(&folder) else {
                break;
            };
            path.push(f.name.clone());
            match f.parent_folder_id {
                Some(parent) => folder = parent,
                None => break,
            }
        }
        path.reverse();
        path
    }
}

/// A folder that isn't Canvas' own (IDs counted down from the top, far
/// from Canvas' IDs).
fn made_up_folder(id: u64, name: &str, parent: Option<u64>) -> Folder {
    Folder {
        id,
        name: name.to_owned(),
        parent_folder_id: parent,
        locked_for_user: false,
        hidden_for_user: false,
    }
}

/// Look up the linked files that aren't in `files` yet (one request each)
/// and add them, each in a folder named after where it's linked from:
/// right under `root` when there's no Files tab (`files_tab` false),
/// otherwise inside one folder HIDDEN_BUT_LINKED. Files you may not see
/// are left out. Returns how many were added.
async fn add_linked_files(
    canvas: &Canvas,
    sources: &[crate::linked::Source],
    root: u64,
    files_tab: bool,
    folders: &mut Vec<Folder>,
    files: &mut Vec<File>,
) -> usize {
    let listed: std::collections::HashSet<u64> = files.iter().map(|f| f.id).collect();
    let wanted: Vec<(usize, crate::linked::FileRef)> = sources
        .iter()
        .enumerate()
        .flat_map(|(i, s)| s.files.iter().map(move |f| (i, *f)))
        .filter(|(_, f)| !listed.contains(&f.file))
        .collect();
    if wanted.is_empty() {
        return 0;
    }
    let found: Vec<(usize, Result<File, anyhow::Error>)> = with_spinner(
        format!("Looking up {} linked files", wanted.len()),
        futures::stream::iter(wanted.into_iter().map(|(i, f)| async move {
            let path = format!("/api/v1/courses/{}/files/{}", f.course, f.file);
            (i, canvas.get::<File>(path).await)
        }))
        .buffered(8)
        .collect(),
    )
    .await;

    let mut next_id = u64::MAX - 1;
    let mut new_folder = |folders: &mut Vec<Folder>, name: &str, parent: u64| {
        let id = next_id;
        next_id -= 1;
        folders.push(made_up_folder(id, name, Some(parent)));
        id
    };
    let mut parent = (!files_tab).then_some(root);
    let mut folder_of: HashMap<usize, u64> = HashMap::new();
    let mut added = 0;
    for (i, file) in found {
        let mut file = match file {
            Ok(file) => file,
            Err(e) => {
                log::debug!("Skipping a linked file: {:#}", e);
                continue;
            }
        };
        let parent = match parent {
            Some(parent) => parent,
            None => *parent.insert(new_folder(folders, HIDDEN_BUT_LINKED, root)),
        };
        let folder = match folder_of.get(&i) {
            Some(folder) => *folder,
            None => {
                let folder = new_folder(folders, &sources[i].title, parent);
                folder_of.insert(i, folder);
                folder
            }
        };
        file.folder_id = Some(folder);
        files.push(file);
        added += 1;
    }
    added
}

impl Tree for CourseFiles {
    type Key = Node;

    fn children(&mut self, dir: &Node) -> Result<Vec<Item<Node>>, anyhow::Error> {
        let Node::Folder(id) = dir else {
            return Ok(Vec::new());
        };
        let mut folders: Vec<&Folder> = self
            .subfolders
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.folders.get(id))
            .filter(|f| !f.hidden_for_user)
            .collect();
        folders.sort_by_key(|f| f.name.to_lowercase());
        let mut files: Vec<&File> = self
            .files_in
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.files.get(id))
            .collect();
        files.sort_by_key(|f| f.display_name.to_lowercase());

        let folder_items = folders.into_iter().map(|f| Item {
            key: Node::Folder(f.id),
            name: f.name.clone(),
            is_dir: true,
            size: None,
            detail: String::new(),
            disabled: f.locked_for_user.then(|| "locked".to_owned()),
        });
        let file_items = files.into_iter().map(|f| Item {
            key: Node::File(f.id),
            name: f.display_name.clone(),
            is_dir: false,
            size: f.size,
            detail: f
                .updated_at
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d")
                        .to_string()
                })
                .unwrap_or_default(),
            disabled: if f.locked_for_user {
                Some("locked".to_owned())
            } else if f.url.as_deref().unwrap_or("").is_empty() {
                Some("not downloadable".to_owned())
            } else {
                None
            },
        });
        Ok(folder_items.chain(file_items).collect())
    }

    fn can_preview(&self) -> bool {
        true
    }

    /// The folder's page in Canvas: /courses/1/files/folder/Week%201/...
    fn web_page(&self, dir: &Node) -> Option<String> {
        let Node::Folder(id) = dir else {
            return None;
        };
        let mut url = url::Url::parse(
            &self
                .canvas
                .url(&format!("/courses/{}/files", self.course_id)),
        )
        .ok()?;
        let path = self.folder_path(*id);
        if !path.is_empty() {
            let mut segments = url.path_segments_mut().ok()?;
            segments.push("folder");
            for name in &path {
                segments.push(name);
            }
        }
        Some(url.to_string())
    }

    fn preview(&mut self, file: &Node, crumbs: &[&str]) -> Result<String, anyhow::Error> {
        let Node::File(id) = file else {
            return Err(anyhow!("That's a folder"));
        };
        let file = self.files.get(id).ok_or_else(|| anyhow!("No such file"))?;
        let url = file
            .url
            .as_deref()
            .filter(|u| !u.is_empty())
            .ok_or_else(|| anyhow!("Canvas gives no download link for it"))?;
        preview::preview_blocking(&self.canvas, crumbs, url, &file.display_name)
    }
}

/// How downloaded files are laid out.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// In the course's folders, like on Canvas
    Folders,
    /// All in one folder, without the course's folders
    Flat,
    /// All right in the current folder (no folder for the course either)
    Here,
}

impl Layout {
    /// Where the files go without -d: a folder named after the course, or
    /// (Here) the current folder.
    fn default_directory(self, course: &Course) -> PathBuf {
        match self {
            Layout::Here => PathBuf::from("."),
            _ => PathBuf::from(safe_file_name(&course.name)),
        }
    }
}

/// Where each file goes, relative to the download folder. Flat: just the
/// file name, with " (2)", " (3)"... when names repeat.
fn relative_paths(paths: &[Vec<String>], layout: Layout) -> Vec<PathBuf> {
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    paths
        .iter()
        .map(|path| match layout {
            Layout::Folders => path.iter().map(|part| safe_file_name(part)).collect(),
            Layout::Flat | Layout::Here => {
                let name = safe_file_name(path.last().map(String::as_str).unwrap_or("file"));
                let mut candidate = name.clone();
                let mut n = 2;
                while !taken.insert(candidate.to_lowercase()) {
                    let p = Path::new(&name);
                    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
                    candidate = match p.extension() {
                        Some(ext) => format!("{} ({}).{}", stem, n, ext.to_string_lossy()),
                        None => format!("{} ({})", stem, n),
                    };
                    n += 1;
                }
                PathBuf::from(candidate)
            }
        })
        .collect()
}

/// Ask where the files go: in a folder for the course (with Canvas'
/// folders or without; only asked when something is in a folder), or
/// right in the current folder.
fn ask_layout(course: &Course, picked: &[Picked<Node>]) -> Result<Layout, anyhow::Error> {
    let course_dir = safe_file_name(&course.name);
    let example = picked
        .iter()
        .find(|p| p.path.len() > 1)
        .or(picked.first())
        .map(|p| p.path.clone())
        .unwrap_or_default();
    let in_folders = example.len() > 1;
    let file_name = safe_file_name(example.last().map(String::as_str).unwrap_or("file"));
    let mut choices: Vec<(Layout, String)> = Vec::new();
    if in_folders {
        let folders: PathBuf = example.iter().map(|p| safe_file_name(p)).collect();
        choices.push((
            Layout::Folders,
            format!(
                "In a folder for the course, with Canvas' folders   ({}/{})",
                course_dir,
                folders.display()
            ),
        ));
        choices.push((
            Layout::Flat,
            format!(
                "In a folder for the course, just the files   ({}/{})",
                course_dir, file_name
            ),
        ));
    } else {
        choices.push((
            Layout::Flat,
            format!(
                "In a folder for the course   ({}/{})",
                course_dir, file_name
            ),
        ));
    }
    choices.push((
        Layout::Here,
        format!("Right here, in the current folder   (./{})", file_name),
    ));
    let here = std::env::current_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|_| ".".to_owned());
    ui::page(&[&course.name, "Files", "Download"]);
    let labels: Vec<String> = choices.iter().map(|(_, l)| l.clone()).collect();
    let choice = Select::new(
        &format!(
            "Download {} file{} where?",
            picked.len(),
            if picked.len() == 1 { "" } else { "s" }
        ),
        labels.clone(),
    )
    .with_help_message(&format!("the current folder is {}", here))
    .prompt()?;
    let i = labels.iter().position(|l| *l == choice).unwrap_or(0);
    Ok(choices[i].0)
}

#[derive(clap::Parser, Debug)]
/// Download files from a course, folders and all
pub struct DownloadCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Canvas URL to parse
    #[clap(long, short)]
    url: Option<String>,

    /// Canvas file IDs (skips browsing)
    #[clap(value_parser, num_args = 1.., value_delimiter = ' ')]
    files: Option<Vec<u64>>,

    /// Output directory [default: a folder named after the course, or
    /// the current folder with --layout here]
    #[clap(long, short)]
    directory: Option<PathBuf>,

    /// Keep the course's folders (folders), all files in one folder for
    /// the course (flat), or all right in the current folder (here)
    /// [default: as set in Settings; ask when browsing, folders with file IDs]
    #[clap(long, value_enum)]
    layout: Option<Layout>,
}

impl DownloadCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let mut canvas = crate::canvas(cfg)?;

        let mut course_id = self.course;
        let canvas_file_url = std::env::var("CANVAS_URL").ok().or(self.url.clone());
        if let Some(canvas_file_url) = canvas_file_url {
            let regex = Regex::new(r#"(https?://[^/]+)/courses/(\d+)"#).unwrap();
            let captures = regex
                .captures(&canvas_file_url)
                .ok_or_else(|| anyhow!("{} isn't a Canvas course address", canvas_file_url))?;
            canvas.base_url = captures[1].to_string();
            course_id = Some(captures[2].parse()?);
        }
        if let Ok(env_canvas_course_id) = std::env::var("CANVAS_COURSE_ID") {
            course_id = Some(env_canvas_course_id.parse()?);
        }

        let course = Course::fetch(course_id, &canvas).await?;
        run(
            &canvas,
            &course,
            self.files.as_deref(),
            self.directory.clone(),
            // Not given: what's set in Settings (asks only when browsing).
            self.layout.or(cfg.settings.download_layout.layout()),
        )
        .await
    }
}

/// Pick files (and folders) from the course's Files and download them,
/// in the course's folders or all in one (`layout`; asked if not given
/// and browsing).
pub async fn run(
    canvas: &Canvas,
    course: &Course,
    file_ids: Option<&[u64]>,
    directory: Option<PathBuf>,
    layout: Option<Layout>,
) -> Result<(), anyhow::Error> {
    let browsing = file_ids.is_none();
    let _web = ui::web(format!("/courses/{}/files", course.id));
    ui::page(&[&course.name, "Files"]);

    let mut tree = CourseFiles::load(canvas, course).await?;
    if tree.files.is_empty() {
        ui::say("No files available");
        return Ok(());
    }

    let picked: Vec<Picked<Node>> = match file_ids {
        Some(ids) => ids
            .iter()
            .map(|id| {
                let file = tree
                    .files
                    .get(id)
                    .ok_or_else(|| anyhow!("No file with ID {} in this course", id))?;
                let mut path = tree.folder_path(file.folder_id.unwrap_or(tree.root));
                path.push(file.display_name.clone());
                Ok(Picked {
                    key: Node::File(*id),
                    path,
                    is_dir: false,
                    size: file.size,
                })
            })
            .collect::<Result<_, anyhow::Error>>()?,
        None => {
            let root = tree.root;
            let picked = browse::pick(
                &mut tree,
                vec![(Node::Folder(root), course.name.clone())],
                browse::Options {
                    title: "Files:",
                    action: "download",
                    folders_selectable: true,
                },
            )?;
            browse::files_in(&mut tree, picked)?
        }
    };

    if picked.is_empty() {
        ui::say("No files selected");
        return Ok(());
    }
    let layout = match layout {
        Some(layout) => layout,
        None if browsing => ask_layout(course, &picked)?,
        None => Layout::Folders,
    };

    let directory = match directory {
        Some(directory) => directory,
        None => layout.default_directory(course),
    };
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("Can't create {}", directory.display()))?;
    let directory = directory.canonicalize()?;

    let picked: Vec<(File, Vec<String>)> = picked
        .into_iter()
        .filter_map(|p| match p.key {
            Node::File(id) => tree.files.get(&id).cloned().map(|f| (f, p.path)),
            Node::Folder(_) => None,
        })
        .collect();
    let paths: Vec<Vec<String>> = picked.iter().map(|(_, path)| path.clone()).collect();
    let jobs: Vec<(File, PathBuf)> = picked
        .into_iter()
        .zip(relative_paths(&paths, layout))
        .map(|((file, _), relative)| (file, directory.join(relative)))
        .collect();

    ui::page(&[&course.name, "Files", "Downloading"]);
    let total: u64 = jobs.iter().map(|(f, _)| f.size.unwrap_or(0)).sum();
    println!(
        "Downloading {} file{} ({}) into {}",
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" },
        human_bytes::human_bytes(total as f64),
        directory.display()
    );

    let progress = ProgressBar::new(total).with_style(
        ProgressStyle::with_template("{bar:30} {bytes}/{total_bytes} {wide_msg}")
            .unwrap()
            .progress_chars("█▉▊▋▌▍▎▏ "),
    );
    let results: Vec<(PathBuf, Result<bool, anyhow::Error>)> =
        futures::stream::iter(jobs.into_iter().map(|(file, path)| {
            let progress = progress.clone();
            async move {
                let result = download_file(canvas, &file, &path, &progress).await;
                (path, result)
            }
        }))
        .buffer_unordered(4)
        .collect()
        .await;
    progress.finish_and_clear();

    let mut results = results;
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let mut downloaded = 0;
    let mut skipped = 0;
    let mut failed = 0;
    for (path, result) in &results {
        let shown = path.strip_prefix(&directory).unwrap_or(path).display();
        match result {
            Ok(true) => {
                downloaded += 1;
                if !ui::active() {
                    println!("✓ {}", shown);
                }
            }
            Ok(false) => {
                skipped += 1;
                if !ui::active() {
                    println!("= {} (already there)", shown);
                }
            }
            Err(e) => {
                failed += 1;
                ui::say(format!("✗ {}: {:#}", shown, e));
            }
        }
    }
    ui::say(format!(
        "✓ {} downloaded{}{} into {}",
        downloaded,
        if skipped > 0 {
            format!(", {} already there", skipped)
        } else {
            String::new()
        },
        if failed > 0 {
            format!(", {} failed", failed)
        } else {
            String::new()
        },
        directory.display()
    ));
    if failed > 0 {
        return Err(anyhow!("{} file(s) couldn't be downloaded", failed));
    }
    Ok(())
}

/// Download one file to `path`. False if an identical-size file is
/// already there (not downloaded again).
async fn download_file(
    canvas: &Canvas,
    file: &File,
    path: &Path,
    progress: &ProgressBar,
) -> Result<bool, anyhow::Error> {
    if let (Ok(existing), Some(size)) = (std::fs::metadata(path), file.size) {
        if existing.is_file() && existing.len() == size {
            progress.inc(size);
            return Ok(false);
        }
    }
    let url = file
        .url
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow!("Canvas gives no download link for it"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Canvas' own address gets the token (and drops it when redirecting
    // to the file storage); anything else is fetched without it.
    let mut response = canvas.send(canvas.download_request(url)?).await?;

    // Write next to it first, so a broken download leaves no half file.
    let part = path.with_file_name(format!(
        ".{}.part",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let mut out = std::fs::File::create(&part)?;
    let result = async {
        use std::io::Write;
        while let Some(chunk) = response.chunk().await? {
            out.write_all(&chunk)?;
            progress.inc(chunk.len() as u64);
        }
        out.flush()?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    drop(out);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let paths: Vec<Vec<String>> = [
            vec!["Week 1", "notes.pdf"],
            vec!["Week 2", "notes.pdf"],
            vec!["Week 2", "Notes.PDF"],
            vec!["syllabus.pdf"],
        ]
        .iter()
        .map(|p| p.iter().map(|s| s.to_string()).collect())
        .collect();
        assert_eq!(
            relative_paths(&paths, Layout::Folders),
            [
                PathBuf::from("Week 1/notes.pdf"),
                PathBuf::from("Week 2/notes.pdf"),
                PathBuf::from("Week 2/Notes.PDF"),
                PathBuf::from("syllabus.pdf"),
            ]
        );
        assert_eq!(
            relative_paths(&paths, Layout::Flat),
            [
                PathBuf::from("notes.pdf"),
                PathBuf::from("notes (2).pdf"),
                PathBuf::from("Notes (3).PDF"),
                PathBuf::from("syllabus.pdf"),
            ]
        );
        // Right here: the same names, just elsewhere.
        assert_eq!(
            relative_paths(&paths, Layout::Here),
            relative_paths(&paths, Layout::Flat)
        );
    }
}
