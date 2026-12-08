//! Looking at a file without keeping it: download a temporary copy, open
//! it in your default app for its type, and delete it when you close that
//! app (or when you say you're done).
//!
//! Knowing when it's closed, the same way on every desktop: the app that
//! opens the file gets its path (or file:// address) on its command line,
//! or keeps the file open, so on Linux canvas-cli watches the running
//! programs (/proc) for one that does, and deletes the copy when none
//! does anymore. On macOS and Windows the opener itself waits for the
//! app. When the file was handed to an app that was already running (a
//! browser that opens it in a tab), it can't tell, and asks you to press
//! a key when you're done instead.

use crate::{
    safe_file_name,
    ui::{self, fit, wrap, RawScreen},
    Canvas,
};
use anyhow::{anyhow, Context};
use crossterm::{
    event::{self, Event, KeyEventKind},
    queue,
    style::{Print, Stylize},
    terminal,
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// A temporary copy of a file, in a folder of its own that only you can
/// read; deleted (folder and all) on drop.
pub struct TempCopy {
    dir: PathBuf,
    pub path: PathBuf,
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl TempCopy {
    /// An empty, private folder for `name`.
    pub fn new(name: &str) -> Result<TempCopy, anyhow::Error> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "canvas-cli-preview-{}-{}",
            std::process::id(),
            stamp
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .with_context(|| format!("Can't create {}", dir.display()))?;
        let mut name = safe_file_name(name);
        if name.is_empty() {
            name = "file".to_owned();
        }
        let path = dir.join(name);
        Ok(TempCopy { dir, path })
    }

    /// Download `url` (a Canvas file's download address) into a new
    /// temporary copy named `name`.
    pub async fn download(
        canvas: &Canvas,
        url: &str,
        name: &str,
    ) -> Result<TempCopy, anyhow::Error> {
        let copy = TempCopy::new(name)?;
        let mut response = canvas.send(canvas.download_request(url)?).await?;
        let mut out = std::fs::File::create(&copy.path)?;
        while let Some(chunk) = response.chunk().await? {
            out.write_all(&chunk)?;
        }
        out.flush()?;
        Ok(copy)
    }
}

/// The program that opens a file (or web address) in its default app.
fn opener(target: &str) -> Command {
    if let Some(custom) = std::env::var_os("CANVAS_OPENER").filter(|c| !c.is_empty()) {
        let mut command = Command::new(custom);
        command.arg(target);
        return command;
    }
    if cfg!(target_os = "macos") {
        // -W: wait until the app quits.
        let mut command = Command::new("open");
        command.arg("-W").arg(target);
        command
    } else if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", "/WAIT", ""]).arg(target);
        command
    } else {
        let mut command = Command::new("xdg-open");
        command.arg(target);
        command
    }
}

/// Start `command` detached from the terminal: no input, output thrown
/// away (so apps can't scribble over the screen), its own process group
/// (so Ctrl-C here doesn't close them).
fn spawn_quietly(mut command: Command) -> std::io::Result<std::process::Child> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()
}

/// Open a web address in your default browser (and don't wait).
pub fn open_url(url: &str) -> Result<(), anyhow::Error> {
    let mut child = spawn_quietly(opener(url)).context("Couldn't start a browser")?;
    // Reap it in the background; it usually exits right away.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Other programs (not this one) that have `path` on their command line
/// (as a path or a file:// address) or open. Linux only; elsewhere
/// always none.
fn users_of(path: &Path) -> Vec<u32> {
    let mut found = Vec::new();
    if !cfg!(target_os = "linux") {
        return found;
    }
    let me = std::process::id();
    let wanted = path.as_os_str().as_encoded_bytes();
    // Browsers get "file:///tmp/a%20b.pdf".
    let url = url::Url::from_file_path(path)
        .map(|u| u.to_string())
        .unwrap_or_default();
    let url = url.as_bytes();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let dir = entry.path();
        let on_command_line = std::fs::read(dir.join("cmdline"))
            .map(|cmdline| {
                cmdline.split(|b| *b == 0).any(|arg| {
                    arg.ends_with(wanted)
                        || (!url.is_empty() && arg.windows(url.len()).any(|w| w == url))
                })
            })
            .unwrap_or(false);
        let has_it_open = || {
            std::fs::read_dir(dir.join("fd"))
                .map(|fds| {
                    fds.flatten()
                        .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|t| t == path))
                })
                .unwrap_or(false)
        };
        if on_command_line || has_it_open() {
            found.push(pid);
        }
    }
    found
}

/// Open `copy` in the default app and wait until it's closed (or a key is
/// pressed), showing what's going on. Returns what happened, for a
/// message. The copy is the caller's to delete (drop it).
pub fn open_and_wait(crumbs: &[&str], copy: &TempCopy) -> Result<String, anyhow::Error> {
    let name = copy
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut opener_process = spawn_quietly(opener(&copy.path.to_string_lossy()))
        .context("Couldn't start the program that opens files (xdg-open)")?;
    let mut screen = RawScreen::enter()?;
    let started = Instant::now();

    let mut opener_done = false;
    // When something was first seen using the file, and when it was last.
    let mut first_seen: Option<Instant> = None;
    let mut last_seen: Option<Instant> = None;
    let mut cant_tell = false;
    // From Ctrl+B (open the page in the browser): how it went.
    let mut note: Option<String> = None;
    loop {
        if !opener_done {
            if let Some(status) = opener_process.try_wait()? {
                opener_done = true;
                if !status.success() && started.elapsed() < Duration::from_secs(10) {
                    return Err(anyhow!(
                        "Your system has no app to open {} (the opener ended with {})",
                        name,
                        status
                    ));
                }
            }
        }
        // The opener counts as using it while it runs (on macOS it waits
        // for the app; xdg-open sometimes runs the app itself).
        let in_use = !opener_done || !users_of(&copy.path).is_empty();
        let now = Instant::now();
        if in_use {
            first_seen.get_or_insert(now);
            last_seen = Some(now);
        }
        if !cant_tell {
            match (first_seen, last_seen) {
                (Some(first), Some(last))
                    if !in_use && now - last > Duration::from_millis(1500) =>
                {
                    if last - first < Duration::from_secs(3) {
                        // Gone right away: it handed the file to an app
                        // that was already running. Can't tell from here.
                        cant_tell = true;
                    } else {
                        return Ok(format!("Closed {} (the temporary copy is deleted)", name));
                    }
                }
                (None, _) if started.elapsed() > Duration::from_secs(8) => cant_tell = true,
                _ => {}
            }
        }

        let (width, _) = terminal::size()?;
        let width = width as usize;
        let out = &mut screen.out;
        ui::header(out, crumbs, width)?;
        let text = if cant_tell {
            format!(
                "{} is open in another app.\n\nPress any key when you're done with it: the temporary copy is then deleted.",
                name
            )
        } else {
            format!(
                "Opening {} in your default app…\n\nIt's a temporary copy: it's deleted when you close the app (or press any key to delete it now).",
                name
            )
        };
        for line in wrap(&text, width) {
            queue!(out, Print(fit(&line, width)), Print("\r\n"))?;
        }
        queue!(
            out,
            Print("\r\n"),
            Print(fit(&copy.path.display().to_string(), width).dim())
        )?;
        if let Some(note) = &note {
            queue!(out, Print("\r\n\r\n"), Print(fit(note, width).yellow()))?;
        }
        out.flush()?;

        if event::poll(Duration::from_millis(400))? {
            if let Event::Key(key) = event::read()? {
                if ui::is_browser_key(&key) && key.kind != KeyEventKind::Release {
                    note = Some(ui::open_web_page());
                } else if key.kind != KeyEventKind::Release {
                    return Ok(format!(
                        "Done with {} (the temporary copy is deleted)",
                        name
                    ));
                }
            }
        }
    }
}

/// Download a Canvas file into a temporary copy, open it, and delete it
/// when it's closed. For use from a sync context in the (multi-threaded)
/// tokio runtime.
pub fn preview_blocking(
    canvas: &Canvas,
    crumbs: &[&str],
    url: &str,
    name: &str,
) -> Result<String, anyhow::Error> {
    {
        let mut screen = RawScreen::enter()?;
        let (width, _) = terminal::size()?;
        ui::header(&mut screen.out, crumbs, width as usize)?;
        queue!(screen.out, Print(format!("Downloading {}…", name)))?;
        screen.out.flush()?;
    }
    let copy = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(TempCopy::download(canvas, url, name))
    })?;
    open_and_wait(crumbs, &copy)
}

/// Like `preview_blocking`, from async code.
pub async fn preview(
    canvas: &Canvas,
    crumbs: &[&str],
    url: &str,
    name: &str,
) -> Result<String, anyhow::Error> {
    ui::page(crumbs);
    let copy = crate::with_spinner(
        format!("Downloading {}", name),
        TempCopy::download(canvas, url, name),
    )
    .await?;
    tokio::task::block_in_place(|| open_and_wait(crumbs, &copy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_copy_is_private_and_deleted() {
        let copy = TempCopy::new("a/b: c.pdf").unwrap();
        std::fs::write(&copy.path, b"x").unwrap();
        let dir = copy.path.parent().unwrap().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        assert!(copy
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".pdf"));
        drop(copy);
        assert!(!dir.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sees_a_program_using_the_file() {
        let copy = TempCopy::new("seen.txt").unwrap();
        std::fs::write(&copy.path, b"x").unwrap();
        assert!(users_of(&copy.path).is_empty());
        // `tail -f` keeps it open (and has it on its command line).
        let mut tail = Command::new("tail")
            .arg("-f")
            .arg(&copy.path)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!users_of(&copy.path).is_empty());
        tail.kill().unwrap();
        tail.wait().unwrap();
        assert!(users_of(&copy.path).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sees_a_browser_given_the_files_address() {
        let copy = TempCopy::new("week 1 notes.pdf").unwrap();
        std::fs::write(&copy.path, b"x").unwrap();
        let address = url::Url::from_file_path(&copy.path).unwrap().to_string();
        assert!(address.contains("week%201%20notes.pdf"));
        // Has only the address on its command line (like a browser).
        let mut sleeper = Command::new("sh")
            .args(["-c", "sleep 5; true", "browser"])
            .arg(&address)
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!users_of(&copy.path).is_empty());
        sleeper.kill().unwrap();
        sleeper.wait().unwrap();
        assert!(users_of(&copy.path).is_empty());
    }
}
