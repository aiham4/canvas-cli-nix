//! The windows on your screen: which there are (to see when one closes).
//!
//! Wayland has no general way for a program to see other
//! programs' windows, but compositors have their own command for it. This
//! knows a few: Umbriel (`umbriel`), Hyprland (`hyprctl`), Sway
//! (`swaymsg`) and niri (`niri msg`). On X11 it uses `wmctrl` (and
//! `xprop`), if installed. Elsewhere (GNOME and KDE on Wayland, which
//! don't let other programs see them) it does nothing.

use serde_json::Value;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct Window {
    pub id: String,
    pub title: String,
    pub focused: bool,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    Umbriel,
    Hyprland,
    Sway,
    Niri,
    /// Any X11 window manager, through `wmctrl`.
    X11,
}

/// Run a command and give its output, if it worked.
fn output(program: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn json(program: &str, args: &[&str]) -> Option<Value> {
    serde_json::from_slice(&output(program, args)?).ok()
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn pid_of(v: &Value) -> Option<u32> {
    v.get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
}

impl Desktop {
    /// The compositor you're using, if it's one this knows.
    pub fn detect() -> Option<Desktop> {
        let env = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
        let current = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_lowercase();
        if current.split(':').any(|d| d == "umbriel") {
            Some(Desktop::Umbriel)
        } else if env("HYPRLAND_INSTANCE_SIGNATURE") {
            Some(Desktop::Hyprland)
        } else if env("SWAYSOCK") {
            Some(Desktop::Sway)
        } else if env("NIRI_SOCKET") {
            Some(Desktop::Niri)
        } else if std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "x11")
            || (env("DISPLAY") && !env("WAYLAND_DISPLAY"))
        {
            Some(Desktop::X11)
        } else {
            None
        }
    }

    /// All windows (None: couldn't ask).
    pub fn windows(self) -> Option<Vec<Window>> {
        match self {
            Desktop::Umbriel => Some(parse_umbriel(&json("umbriel", &["windows", "--json"])?)),
            Desktop::Hyprland => Some(parse_hyprland(&json("hyprctl", &["clients", "-j"])?)),
            Desktop::Sway => {
                let mut found = Vec::new();
                parse_sway(&json("swaymsg", &["-t", "get_tree", "-r"])?, &mut found);
                Some(found)
            }
            Desktop::Niri => Some(parse_niri(&json("niri", &["msg", "--json", "windows"])?)),
            Desktop::X11 => {
                let list = String::from_utf8(output("wmctrl", &["-lp"])?).ok()?;
                let active = output("xprop", &["-root", "_NET_ACTIVE_WINDOW"])
                    .and_then(|o| String::from_utf8(o).ok())
                    .and_then(|o| x11_id(o.rsplit(' ').next()?));
                Some(parse_wmctrl(&list, active.as_deref()))
            }
        }
    }
}

fn parse_umbriel(list: &Value) -> Vec<Window> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|w| Window {
            id: str_of(w, "id"),
            title: str_of(w, "title"),
            focused: w.get("focused").and_then(Value::as_bool).unwrap_or(false),
            pid: pid_of(w),
        })
        .filter(|w| !w.id.is_empty())
        .collect()
}

fn parse_hyprland(list: &Value) -> Vec<Window> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|w| Window {
            id: str_of(w, "address"),
            title: str_of(w, "title"),
            // 0: the focused one.
            focused: w.get("focusHistoryID").and_then(Value::as_i64) == Some(0),
            pid: pid_of(w),
        })
        .filter(|w| !w.id.is_empty())
        .collect()
}

/// Sway's tree: windows are the containers with an app (a pid).
fn parse_sway(node: &Value, found: &mut Vec<Window>) {
    let leaf = node
        .get("nodes")
        .and_then(Value::as_array)
        .is_none_or(|n| n.is_empty())
        && node
            .get("floating_nodes")
            .and_then(Value::as_array)
            .is_none_or(|n| n.is_empty());
    if leaf && pid_of(node).is_some() {
        if let Some(id) = node.get("id").and_then(Value::as_u64) {
            found.push(Window {
                id: id.to_string(),
                title: str_of(node, "name"),
                focused: node
                    .get("focused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                pid: pid_of(node),
            });
        }
    }
    for key in ["nodes", "floating_nodes"] {
        for child in node
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            parse_sway(child, found);
        }
    }
}

fn parse_niri(list: &Value) -> Vec<Window> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some(Window {
                id: w.get("id")?.as_u64()?.to_string(),
                title: str_of(w, "title"),
                focused: w
                    .get("is_focused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                pid: pid_of(w),
            })
        })
        .collect()
}

/// An X11 window id the same way however it's written ("0x03a00003",
/// "0x3a00003").
fn x11_id(text: &str) -> Option<String> {
    let hex = text.trim().strip_prefix("0x")?;
    u64::from_str_radix(hex, 16)
        .ok()
        .map(|n| format!("0x{:x}", n))
}

/// `wmctrl -lp`: id, desktop, pid, machine, title.
fn parse_wmctrl(list: &str, active: Option<&str>) -> Vec<Window> {
    list.lines()
        .filter_map(|line| {
            let mut rest = line;
            let mut fields = Vec::new();
            for _ in 0..4 {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                fields.push(&rest[..end]);
                rest = &rest[end..];
            }
            let id = x11_id(fields[0])?;
            Some(Window {
                focused: active == Some(id.as_str()),
                pid: fields[2].parse().ok().filter(|p| *p != 0),
                title: rest.trim().to_owned(),
                id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_window_lists() {
        let umbriel = serde_json::json!([
            {"id": "e7c7", "app_id": "kitty", "title": "~", "focused": true, "pid": 5},
            {"id": "fb48", "app_id": "librewolf", "title": "notes.pdf — LibreWolf", "focused": false, "pid": 7}
        ]);
        let w = parse_umbriel(&umbriel);
        assert_eq!(w.len(), 2);
        assert!(w[0].focused && !w[1].focused);
        assert_eq!((w[1].id.as_str(), w[1].pid), ("fb48", Some(7)));

        let hypr = serde_json::json!([
            {"address": "0x55a1", "title": "a", "pid": 3, "focusHistoryID": 1},
            {"address": "0x55a2", "title": "b", "pid": 4, "focusHistoryID": 0}
        ]);
        let w = parse_hyprland(&hypr);
        assert!(!w[0].focused && w[1].focused && w[1].id == "0x55a2");

        let sway = serde_json::json!({"id": 1, "nodes": [{"id": 2, "nodes": [
            {"id": 10, "name": "kitty", "pid": 5, "focused": true, "nodes": [], "floating_nodes": []}
        ], "floating_nodes": [
            {"id": 11, "name": "notes.pdf", "pid": 7, "focused": false, "nodes": [], "floating_nodes": []}
        ]}]});
        let mut w = Vec::new();
        parse_sway(&sway, &mut w);
        let ids: Vec<&str> = w.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["10", "11"]);

        let wmctrl = "0x03a00003  0 1234   box  syllabus.pdf - Mozilla Firefox\n\
                      0x04000007 -1 0      N/A  Desktop\n";
        let w = parse_wmctrl(wmctrl, x11_id("0x3a00003").as_deref());
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].id, "0x3a00003");
        assert_eq!(w[0].title, "syllabus.pdf - Mozilla Firefox");
        assert!(w[0].focused && w[0].pid == Some(1234));
        assert!(!w[1].focused && w[1].pid.is_none() && w[1].title == "Desktop");

        let niri = serde_json::json!([{"id": 9, "title": "x", "pid": 1, "is_focused": true}]);
        let w = parse_niri(&niri);
        assert!(w[0].focused && w[0].id == "9");
    }
}
