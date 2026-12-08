//! A full-screen browser for picking files and folders from a tree (a
//! course's Files, or your own disk):
//!
//!   ↑/↓ move   space select   > or → open folder   < or ← go back
//!   a select all here   d deselect all here   enter done   esc/q cancel
//!   o open the file under the cursor (where the tree can, see `Tree::preview`)
//!
//! Selecting a folder selects everything in it.

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    queue,
    style::{Print, Stylize},
    terminal::{self, ClearType},
};
use std::{
    collections::HashMap,
    hash::Hash,
    io::{Stdout, Write},
};

/// One entry in a folder.
#[derive(Clone, Debug)]
pub struct Item<K> {
    pub key: K,
    pub name: String,
    pub is_dir: bool,
    /// Bytes, for files.
    pub size: Option<u64>,
    /// Shown dimmed after the name, e.g. a date.
    pub detail: String,
    /// Why it can't be selected (e.g. "locked"), if it can't.
    pub disabled: Option<String>,
}

/// Where the items come from.
pub trait Tree {
    type Key: Clone + Eq + Hash;
    /// The entries of folder `dir`, in display order.
    fn children(&mut self, dir: &Self::Key) -> Result<Vec<Item<Self::Key>>, anyhow::Error>;

    /// Whether files can be opened for a look (`o`).
    fn can_preview(&self) -> bool {
        false
    }

    /// The Canvas web page of folder `dir`, for Ctrl+B (None: the page
    /// that was on screen before).
    fn web_page(&self, _dir: &Self::Key) -> Option<String> {
        None
    }

    /// Open a file for a look and return when done (it has the terminal
    /// meanwhile); returns a message for the status line. `crumbs` is
    /// where you are, for its header.
    fn preview(&mut self, _file: &Self::Key, _crumbs: &[&str]) -> Result<String, anyhow::Error> {
        Err(anyhow::anyhow!("Can't open files here"))
    }
}

/// Something selected: a file, or a whole folder.
#[derive(Clone, Debug)]
pub struct Picked<K> {
    pub key: K,
    /// Names from the starting folder down to it (its own name last).
    pub path: Vec<String>,
    pub is_dir: bool,
    pub size: Option<u64>,
}

pub struct Options<'a> {
    pub title: &'a str,
    /// What enter does, e.g. "download".
    pub action: &'a str,
    /// Whether whole folders can be selected.
    pub folders_selectable: bool,
}

struct Level<K> {
    key: K,
    name: String,
    items: Vec<Item<K>>,
    cursor: usize,
    offset: usize,
}

struct Picker<'a, T: Tree> {
    tree: &'a mut T,
    options: Options<'a>,
    /// The starting folder is levels[base]; above it are its parents
    /// (paths are relative to the starting folder... see `path_of`).
    levels: Vec<Level<T::Key>>,
    selected: HashMap<T::Key, Picked<T::Key>>,
    message: Option<String>,
}

/// Let the user browse `tree` and select files (and folders). `start` is
/// the chain of folders to start in: the top first, each one's child after
/// it, as (key, name). Returns what was selected; Esc gives
/// InquireError::OperationCanceled, Ctrl-C OperationInterrupted (like the
/// other prompts).
pub fn pick<T: Tree>(
    tree: &mut T,
    start: Vec<(T::Key, String)>,
    options: Options,
) -> Result<Vec<Picked<T::Key>>, anyhow::Error> {
    let mut picker = Picker {
        tree,
        options,
        levels: Vec::new(),
        selected: HashMap::new(),
        message: None,
    };
    for (key, name) in start {
        let items = picker.tree.children(&key)?;
        // Point the parent's cursor at this folder.
        if let Some(parent) = picker.levels.last_mut() {
            if let Some(i) = parent.items.iter().position(|item| item.key == key) {
                parent.cursor = i;
            }
        }
        picker.levels.push(Level {
            key,
            name,
            items,
            cursor: 0,
            offset: 0,
        });
    }
    if picker.levels.is_empty() {
        anyhow::bail!("Nothing to browse");
    }

    let mut screen = crate::ui::RawScreen::enter()?;
    loop {
        picker.draw(&mut screen.out)?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match picker.handle(key) {
            Some(Done::Picked) => {
                drop(screen);
                let mut picked: Vec<_> = picker.selected.into_values().collect();
                picked.sort_by(|a, b| a.path.cmp(&b.path));
                return Ok(picked);
            }
            Some(Done::Cancel) => return Err(inquire::InquireError::OperationCanceled.into()),
            Some(Done::Interrupt) => return Err(inquire::InquireError::OperationInterrupted.into()),
            None => {}
        }
    }
}

enum Done {
    Picked,
    Cancel,
    Interrupt,
}

impl<T: Tree> Picker<'_, T> {
    fn current(&self) -> &Level<T::Key> {
        self.levels.last().unwrap()
    }

    fn current_mut(&mut self) -> &mut Level<T::Key> {
        self.levels.last_mut().unwrap()
    }

    /// Names of the folders below the top one, down to level `i`.
    fn level_path(&self, i: usize) -> Vec<String> {
        self.levels[1..=i].iter().map(|l| l.name.clone()).collect()
    }

    fn item_path(&self, level: usize, item: &Item<T::Key>) -> Vec<String> {
        let mut path = self.level_path(level);
        path.push(item.name.clone());
        path
    }

    /// The highest open folder that is selected as a whole, if any: then
    /// everything shown is selected through it.
    fn selected_ancestor(&self) -> Option<usize> {
        (1..self.levels.len()).find(|&i| self.selected.contains_key(&self.levels[i].key))
    }

    fn selectable(&self, item: &Item<T::Key>) -> bool {
        item.disabled.is_none() && (!item.is_dir || self.options.folders_selectable)
    }

    fn select(&mut self, level: usize, item: &Item<T::Key>) {
        if !self.selectable(item) {
            return;
        }
        let path = self.item_path(level, item);
        // Selecting a folder replaces selections inside it.
        if item.is_dir {
            self.selected
                .retain(|_, p| !(p.path.len() > path.len() && p.path.starts_with(&path)));
        }
        self.selected.insert(
            item.key.clone(),
            Picked {
                key: item.key.clone(),
                path,
                is_dir: item.is_dir,
                size: item.size,
            },
        );
    }

    /// Turn "this whole folder (an open one) is selected" into "everything
    /// in it is selected, one by one", so one thing in it can be deselected.
    fn split_selected_ancestor(&mut self) {
        let Some(top) = self.selected_ancestor() else {
            return;
        };
        let top_key = self.levels[top].key.clone();
        self.selected.remove(&top_key);
        let last = self.levels.len() - 1;
        for level in top..=last {
            let next = (level < last).then(|| self.levels[level + 1].key.clone());
            let items = self.levels[level].items.clone();
            for item in items.iter().filter(|item| Some(&item.key) != next.as_ref()) {
                self.select(level, item);
            }
        }
    }

    /// [x] selected (itself or through its folder), [-] something in it is,
    /// [ ] nothing.
    fn mark(&self, item: &Item<T::Key>, inherited: bool) -> &'static str {
        if inherited || self.selected.contains_key(&item.key) {
            return "[x]";
        }
        if item.is_dir {
            let path = self.item_path(self.levels.len() - 1, item);
            if self
                .selected
                .values()
                .any(|p| p.path.len() > path.len() && p.path.starts_with(&path))
            {
                return "[-]";
            }
        }
        "[ ]"
    }

    fn open(&mut self) {
        let Some(item) = self.current().items.get(self.current().cursor).cloned() else {
            return;
        };
        if !item.is_dir {
            return;
        }
        match self.tree.children(&item.key) {
            Ok(items) => self.levels.push(Level {
                key: item.key,
                name: item.name,
                items,
                cursor: 0,
                offset: 0,
            }),
            Err(e) => self.message = Some(format!("Can't open {}: {:#}", item.name, e)),
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Option<Done> {
        self.message = None;
        let level = self.levels.len() - 1;
        let len = self.current().items.len();
        let page = terminal::size()
            .map(|(_, h)| h.saturating_sub(5) as usize)
            .unwrap_or(10)
            .max(1);
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => Some(Done::Interrupt),
                KeyCode::Char('b') => {
                    let page = self.tree.web_page(&self.current().key);
                    self.message = Some(crate::ui::open_web_page_at(page));
                    None
                }
                _ => None,
            };
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                let l = self.current_mut();
                l.cursor = l.cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let l = self.current_mut();
                l.cursor = (l.cursor + 1).min(len.saturating_sub(1));
            }
            KeyCode::PageUp => {
                let l = self.current_mut();
                l.cursor = l.cursor.saturating_sub(page);
            }
            KeyCode::PageDown => {
                let l = self.current_mut();
                l.cursor = (l.cursor + page).min(len.saturating_sub(1));
            }
            KeyCode::Home | KeyCode::Char('g') => self.current_mut().cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.current_mut().cursor = len.saturating_sub(1),
            KeyCode::Char('>') | KeyCode::Right | KeyCode::Char('l') => self.open(),
            KeyCode::Char('<') | KeyCode::Left | KeyCode::Char('h') | KeyCode::Backspace => {
                if self.levels.len() > 1 {
                    self.levels.pop();
                }
            }
            KeyCode::Char(' ') => {
                let item = self.current().items.get(self.current().cursor).cloned()?;
                if !self.selectable(&item) {
                    self.message = Some(match &item.disabled {
                        Some(reason) => format!("{} can't be selected: {}", item.name, reason),
                        None => "Open the folder (>) and select files in it".to_owned(),
                    });
                } else {
                    if self.selected_ancestor().is_some() {
                        self.split_selected_ancestor();
                        self.selected.remove(&item.key);
                    } else if self.selected.remove(&item.key).is_none() {
                        self.select(level, &item);
                    }
                    let l = self.current_mut();
                    l.cursor = (l.cursor + 1).min(len.saturating_sub(1));
                }
            }
            KeyCode::Char('a') => {
                if self.selected_ancestor().is_none() {
                    for item in self.current().items.clone() {
                        self.select(level, &item);
                    }
                }
            }
            KeyCode::Char('d') => {
                self.split_selected_ancestor();
                let here = self.level_path(level);
                self.selected
                    .retain(|_, p| !(p.path.len() > here.len() && p.path.starts_with(&here)));
            }
            KeyCode::Enter => {
                if self.selected.is_empty() {
                    // Nothing selected: enter opens a folder or takes the
                    // file under the cursor.
                    let item = self.current().items.get(self.current().cursor).cloned()?;
                    if item.is_dir {
                        self.open();
                        return None;
                    }
                    if !self.selectable(&item) {
                        self.message = item.disabled.map(|r| format!("{}: {}", item.name, r));
                        return None;
                    }
                    self.select(level, &item);
                }
                return Some(Done::Picked);
            }
            KeyCode::Char('o') if self.tree.can_preview() => {
                let item = self.current().items.get(self.current().cursor).cloned()?;
                if item.is_dir {
                    self.open();
                } else if let Some(reason) = &item.disabled {
                    self.message = Some(format!("Can't open {}: {}", item.name, reason));
                } else {
                    let mut crumbs: Vec<String> =
                        self.levels.iter().map(|l| l.name.clone()).collect();
                    crumbs.push(item.name.clone());
                    let crumbs: Vec<&str> = crumbs.iter().map(String::as_str).collect();
                    self.message = Some(match self.tree.preview(&item.key, &crumbs) {
                        Ok(message) => format!("✓ {}", message),
                        Err(e) => format!("✗ {:#}", e),
                    });
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => return Some(Done::Cancel),
            _ => {}
        }
        None
    }

    fn draw(&mut self, out: &mut Stdout) -> Result<(), anyhow::Error> {
        let (width, height) = terminal::size()?;
        let width = width as usize;
        let rows = (height as usize).saturating_sub(4).max(1);

        let inherited = self.selected_ancestor().is_some();
        let path = self
            .levels
            .iter()
            .map(|l| l.name.as_str())
            .collect::<Vec<_>>()
            .join(" › ");
        let (files, folders, bytes) = self.selected.values().fold((0, 0, 0u64), |acc, p| {
            if p.is_dir {
                (acc.0, acc.1 + 1, acc.2)
            } else {
                (acc.0 + 1, acc.1, acc.2 + p.size.unwrap_or(0))
            }
        });

        {
            let level = self.current_mut();
            if level.cursor < level.offset {
                level.offset = level.cursor;
            }
            if level.cursor >= level.offset + rows {
                level.offset = level.cursor + 1 - rows;
            }
        }

        queue!(out, terminal::Clear(ClearType::All), cursor::MoveTo(0, 0))?;
        queue!(
            out,
            Print(fit_left(&format!("{} {}", self.options.title, path), width).bold()),
            Print("\r\n")
        )?;

        let level = self.current();
        if level.items.is_empty() {
            queue!(out, Print("  (empty folder)".dim()), Print("\r\n"))?;
        }
        for (i, item) in level.items.iter().enumerate().skip(level.offset).take(rows) {
            let pointer = if i == level.cursor { "›" } else { " " };
            let mark = if self.selectable(item) {
                self.mark(item, inherited)
            } else if item.is_dir {
                "   "
            } else {
                " - "
            };
            let name = if item.is_dir {
                format!("{}/", item.name)
            } else {
                item.name.clone()
            };
            let mut extra = String::new();
            if let Some(size) = item.size {
                extra.push_str(&format!("  {}", human_bytes::human_bytes(size as f64)));
            }
            if !item.detail.is_empty() {
                extra.push_str(&format!("  {}", item.detail));
            }
            if let Some(reason) = &item.disabled {
                extra.push_str(&format!("  ({})", reason));
            }
            let head = format!("{} {} ", pointer, mark);
            let name = fit(&name, width.saturating_sub(head.chars().count()));
            let extra = fit(
                &extra,
                width.saturating_sub(head.chars().count() + name.chars().count()),
            );
            let head = if i == level.cursor {
                head.cyan().bold()
            } else {
                head.reset()
            };
            let name = match (item.is_dir, item.disabled.is_some(), i == level.cursor) {
                (_, true, _) => name.dim(),
                (true, _, true) => name.blue().bold().underlined(),
                (true, _, false) => name.blue().bold(),
                (false, _, true) => name.underlined(),
                (false, _, false) => name.reset(),
            };
            queue!(
                out,
                Print(head),
                Print(name),
                Print(extra.dim()),
                Print("\r\n")
            )?;
        }

        queue!(out, cursor::MoveTo(0, height.saturating_sub(2)))?;
        let status = match &self.message {
            Some(message) => fit(message, width).yellow(),
            None if files + folders == 0 => "Nothing selected".to_owned().dim(),
            None => {
                let mut parts = Vec::new();
                if files > 0 {
                    parts.push(format!(
                        "{} file{} ({})",
                        files,
                        if files == 1 { "" } else { "s" },
                        human_bytes::human_bytes(bytes as f64)
                    ));
                }
                if folders > 0 {
                    parts.push(format!(
                        "{} folder{}",
                        folders,
                        if folders == 1 { "" } else { "s" }
                    ));
                }
                fit(&format!("Selected: {}", parts.join(" + ")), width).green()
            }
        };
        queue!(out, Print(status), Print("\r\n"))?;
        let help = format!(
            "↑↓ move  space select  > into  < back  a all  d none  {}enter {}  esc cancel{}",
            if self.tree.can_preview() {
                "o open  "
            } else {
                ""
            },
            self.options.action,
            if crate::ui::browser_hint().is_empty() {
                ""
            } else {
                "  ctrl+b browser"
            }
        );

        queue!(out, Print(fit(&help, width).dim()))?;
        out.flush()?;
        Ok(())
    }
}

use crate::ui::{fit, fit_left};

/// Every file in `picked`, with selected folders replaced by the files in
/// them (recursively), as (key, path, size). Unselectable files inside
/// selected folders are left out.
pub fn files_in<T: Tree>(
    tree: &mut T,
    picked: Vec<Picked<T::Key>>,
) -> Result<Vec<Picked<T::Key>>, anyhow::Error> {
    let mut files = Vec::new();
    let mut todo = picked;
    while let Some(p) = todo.pop() {
        if !p.is_dir {
            files.push(p);
            continue;
        }
        for item in tree.children(&p.key)? {
            if item.disabled.is_some() {
                continue;
            }
            let mut path = p.path.clone();
            path.push(item.name.clone());
            todo.push(Picked {
                key: item.key,
                path,
                is_dir: item.is_dir,
                size: item.size,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Your own disk, for picking files to submit.
pub struct LocalFiles {
    pub show_hidden: bool,
}

impl Tree for LocalFiles {
    type Key = std::path::PathBuf;

    fn children(&mut self, dir: &Self::Key) -> Result<Vec<Item<Self::Key>>, anyhow::Error> {
        let mut items = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !self.show_hidden && name.starts_with('.') {
                continue;
            }
            // Follows symlinks; broken ones are skipped.
            let Ok(metadata) = std::fs::metadata(entry.path()) else {
                continue;
            };
            let modified = metadata
                .modified()
                .ok()
                .map(|t| {
                    chrono::DateTime::<chrono::Local>::from(t)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            items.push(Item {
                key: entry.path(),
                name,
                is_dir: metadata.is_dir(),
                size: (!metadata.is_dir()).then_some(metadata.len()),
                detail: if metadata.is_dir() {
                    String::new()
                } else {
                    modified
                },
                disabled: None,
            });
        }
        items.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(items)
    }
}

impl LocalFiles {
    /// The folders from / down to `dir`, as `pick` wants them.
    pub fn chain(dir: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
        let mut chain: Vec<_> = dir
            .ancestors()
            .map(|p| {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string());
                (p.to_path_buf(), name)
            })
            .collect();
        chain.reverse();
        chain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a/ (x, y, b/ (z)), w
    struct Fake;
    impl Tree for Fake {
        type Key = &'static str;
        fn children(
            &mut self,
            dir: &&'static str,
        ) -> Result<Vec<Item<&'static str>>, anyhow::Error> {
            let item = |key: &'static str, is_dir| Item {
                key,
                name: key.to_owned(),
                is_dir,
                size: (!is_dir).then_some(1),
                detail: String::new(),
                disabled: None,
            };
            Ok(match *dir {
                "root" => vec![item("a", true), item("w", false)],
                "a" => vec![item("x", false), item("y", false), item("b", true)],
                "b" => vec![item("z", false)],
                _ => vec![],
            })
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn picker(tree: &mut Fake) -> Picker<'_, Fake> {
        let items = tree.children(&"root").unwrap();
        Picker {
            tree,
            options: Options {
                title: "t",
                action: "go",
                folders_selectable: true,
            },
            levels: vec![Level {
                key: "root",
                name: "root".into(),
                items,
                cursor: 0,
                offset: 0,
            }],
            selected: HashMap::new(),
            message: None,
        }
    }

    fn selected(p: &Picker<Fake>) -> Vec<String> {
        let mut v: Vec<String> = p.selected.values().map(|p| p.path.join("/")).collect();
        v.sort();
        v
    }

    #[test]
    fn deselect_inside_selected_folder() {
        let mut tree = Fake;
        let mut p = picker(&mut tree);
        p.handle(key(KeyCode::Char(' '))); // select a/
        assert_eq!(selected(&p), ["a"]);
        p.handle(key(KeyCode::Up));
        p.handle(key(KeyCode::Char('>'))); // into a/
        p.handle(key(KeyCode::Down));
        p.handle(key(KeyCode::Char(' '))); // deselect y
        assert_eq!(selected(&p), ["a/b", "a/x"]);
        p.handle(key(KeyCode::Char('<')));
        let mut tree2 = Fake;
        let files = files_in(&mut tree2, p.selected.values().cloned().collect()).unwrap();
        let paths: Vec<String> = files.iter().map(|f| f.path.join("/")).collect();
        assert_eq!(paths, ["a/b/z", "a/x"]);
    }

    #[test]
    fn select_all_and_none() {
        let mut tree = Fake;
        let mut p = picker(&mut tree);
        p.handle(key(KeyCode::Char('>'))); // into a/
        p.handle(key(KeyCode::Down));
        p.handle(key(KeyCode::Down));
        p.handle(key(KeyCode::Char('>'))); // into a/b/
        p.handle(key(KeyCode::Char(' '))); // z
        p.handle(key(KeyCode::Char('<')));
        assert_eq!(p.mark(&p.current().items[2].clone(), false), "[-]");
        p.handle(key(KeyCode::Char('a'))); // a/x a/y a/b (replaces a/b/z)
        assert_eq!(selected(&p), ["a/b", "a/x", "a/y"]);
        p.handle(key(KeyCode::Char('d')));
        assert!(p.selected.is_empty());
    }

    #[test]
    fn d_inside_selected_folder_keeps_siblings_of_path() {
        let mut tree = Fake;
        let mut p = picker(&mut tree);
        p.handle(key(KeyCode::Char('a'))); // a/ and w
        p.handle(key(KeyCode::Char('>'))); // into a/
        p.handle(key(KeyCode::Char('d')));
        assert_eq!(selected(&p), ["w"]);
    }
}
