//! Settings (saved in config.toml under [settings]) and the Settings page,
//! which also has your account: who's signed in, sign in again, sign out.

use crate::{auth, save_config, Config};
use canvas_cli::ui::{Confirm, Select};
use canvas_cli::{ui, with_spinner};
use colored::Colorize;
use serde_derive::{Deserialize, Serialize};

/// How downloads are laid out.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DownloadLayout {
    /// Ask each time (only when something is in a folder).
    #[default]
    Ask,
    /// In Canvas' folders.
    Folders,
    /// All files in one folder.
    Flat,
    /// All files right in the current folder.
    Here,
}

impl DownloadLayout {
    fn label(self) -> &'static str {
        match self {
            DownloadLayout::Ask => "ask each time",
            DownloadLayout::Folders => "in a folder for the course, with Canvas' folders",
            DownloadLayout::Flat => "in a folder for the course, just the files",
            DownloadLayout::Here => "right in the current folder, just the files",
        }
    }

    /// For download::run: None = ask.
    pub fn layout(self) -> Option<crate::download::Layout> {
        match self {
            DownloadLayout::Ask => None,
            DownloadLayout::Folders => Some(crate::download::Layout::Folders),
            DownloadLayout::Flat => Some(crate::download::Layout::Flat),
            DownloadLayout::Here => Some(crate::download::Layout::Here),
        }
    }
}

/// How often the courses page asks Canvas for new announcements (in the
/// background; in between it shows what it knew).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AnnouncementCheck {
    /// Don't show new-announcement counts at all.
    Off,
    /// Each time canvas-cli starts.
    EveryStart,
    #[default]
    #[serde(rename = "every-15-minutes", alias = "every15-minutes")]
    Every15Minutes,
    Hourly,
    Daily,
}

impl AnnouncementCheck {
    const ALL: [AnnouncementCheck; 5] = [
        AnnouncementCheck::Every15Minutes,
        AnnouncementCheck::Hourly,
        AnnouncementCheck::Daily,
        AnnouncementCheck::EveryStart,
        AnnouncementCheck::Off,
    ];

    fn label(self) -> &'static str {
        match self {
            AnnouncementCheck::Off => "off (no counts)",
            AnnouncementCheck::EveryStart => "each time canvas-cli starts",
            AnnouncementCheck::Every15Minutes => "every 15 minutes",
            AnnouncementCheck::Hourly => "every hour",
            AnnouncementCheck::Daily => "once a day",
        }
    }

    /// How old saved counts may be before checking again (None: off).
    pub fn max_age(self) -> Option<std::time::Duration> {
        use std::time::Duration;
        match self {
            AnnouncementCheck::Off => None,
            AnnouncementCheck::EveryStart => Some(Duration::ZERO),
            AnnouncementCheck::Every15Minutes => Some(Duration::from_secs(15 * 60)),
            AnnouncementCheck::Hourly => Some(Duration::from_secs(3600)),
            AnnouncementCheck::Daily => Some(Duration::from_secs(24 * 3600)),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub download_layout: DownloadLayout,
    pub announcement_check: AnnouncementCheck,
    /// Show your school's announcements above the courses.
    pub school_announcements: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            download_layout: DownloadLayout::Ask,
            announcement_check: AnnouncementCheck::Every15Minutes,
            school_announcements: true,
        }
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// What the Settings page did, for the caller.
#[derive(PartialEq, Eq)]
pub enum Outcome {
    /// Back, settings maybe changed.
    Back,
    /// Signed in again (maybe as someone else): reload everything.
    SignedIn,
    /// Signed out: stop.
    SignedOut,
}

/// Where the sign-in comes from, if not from canvas-cli's own config.
fn external_token() -> Option<&'static str> {
    std::env::var_os("CANVAS_ACCESS_TOKEN")
        .map(|_| "CANVAS_ACCESS_TOKEN (or the NixOS/Home Manager option tokenFile)")
}

pub async fn page(saved: &mut Config) -> Result<Outcome, anyhow::Error> {
    let _web = ui::web("/profile/settings");
    let mut cursor = 0;

    loop {
        let s = saved.settings.clone();
        let account = match (&saved.url, external_token()) {
            (_, Some(_)) => "from the environment".to_owned(),
            (Some(url), None) => format!(
                "{} ({})",
                url.trim_start_matches("https://"),
                if saved.refresh_token.is_some() {
                    "browser sign-in"
                } else {
                    "access token"
                }
            ),
            (None, None) => "not signed in".to_owned(),
        };
        let choices = vec![
            format!("Downloads: {}", s.download_layout.label()),
            format!("New announcements: {}", s.announcement_check.label()),
            format!(
                "School announcements on the courses page (beta): {}",
                on_off(s.school_announcements)
            ),
            format!("Account: {}", account),
            "Back".to_owned(),
        ];
        ui::page(&["Settings"]);
        let Some(choice) = Select::new("Settings:", choices.clone())
            .with_starting_cursor(cursor)
            .prompt_skippable()?
        else {
            return Ok(Outcome::Back);
        };
        cursor = choices.iter().position(|c| *c == choice).unwrap_or(0);
        match cursor {
            0 => {
                let options = [
                    DownloadLayout::Ask,
                    DownloadLayout::Folders,
                    DownloadLayout::Flat,
                    DownloadLayout::Here,
                ];
                ui::page(&["Settings", "Downloads"]);
                let labels: Vec<&str> = options.iter().map(|o| o.label()).collect();
                let start = options
                    .iter()
                    .position(|o| *o == s.download_layout)
                    .unwrap_or(0);
                if let Some(label) = Select::new("Where downloaded files go:", labels.clone())
                    .with_starting_cursor(start)
                    .prompt_skippable()?
                {
                    let i = labels.iter().position(|l| *l == label).unwrap_or(0);
                    saved.settings.download_layout = options[i];
                }
            }
            1 => {
                ui::page(&["Settings", "New announcements"]);
                let labels: Vec<&str> = AnnouncementCheck::ALL.iter().map(|o| o.label()).collect();
                let start = AnnouncementCheck::ALL
                    .iter()
                    .position(|o| *o == s.announcement_check)
                    .unwrap_or(0);
                if let Some(label) = Select::new(
                    "Check for new announcements (in the background):",
                    labels.clone(),
                )
                .with_starting_cursor(start)
                .with_help_message(
                    "between checks the courses page shows the last counts; u checks now",
                )
                .prompt_skippable()?
                {
                    let i = labels.iter().position(|l| *l == label).unwrap_or(0);
                    saved.settings.announcement_check = AnnouncementCheck::ALL[i];
                }
            }
            2 => saved.settings.school_announcements = !s.school_announcements,
            3 => match account_page(saved).await? {
                Outcome::Back => continue,
                other => return Ok(other),
            },
            _ => return Ok(Outcome::Back),
        }
        if saved.settings != s {
            save_config(saved)?;
            ui::say(format!("{} Saved", "✓".green()));
        }
    }
}

/// Who's signed in; sign in again or sign out.
async fn account_page(saved: &mut Config) -> Result<Outcome, anyhow::Error> {
    #[derive(serde_derive::Deserialize)]
    struct Me {
        name: String,
        login_id: Option<String>,
    }
    ui::page(&["Settings", "Account"]);
    let canvas = crate::canvas(&crate::with_env(saved)).ok();
    let me = match &canvas {
        Some(canvas) => with_spinner(
            "Asking Canvas who you are",
            canvas.get::<Me>("/api/v1/users/self"),
        )
        .await
        .ok(),
        None => None,
    };
    let mut info = Vec::new();
    match (&me, &saved.url) {
        (Some(me), Some(url)) => info.push(format!(
            "Signed in as {}{} on {}",
            me.name.bold(),
            me.login_id
                .as_deref()
                .map(|l| format!(" ({})", l))
                .unwrap_or_default(),
            url
        )),
        (None, Some(url)) => info.push(format!("Signed in on {} (Canvas didn't say as whom)", url)),
        _ => info.push("Not signed in".to_owned()),
    }
    if let Some(from) = external_token() {
        info.push(format!(
            "The sign-in comes from {}: change or remove it there.",
            from
        ));
    } else if saved.refresh_token.is_some() {
        info.push(
            "Browser sign-in: it stays signed in until you sign out here or remove \
             \"canvas-cli\" in Canvas under Account → Settings → Approved Integrations."
                .to_owned(),
        );
    } else if saved.access_token.is_some() {
        info.push("With an access token you made in Canvas.".to_owned());
    }

    const AGAIN: &str = "Sign in again (or as someone else, or at another school)";
    const OUT: &str = "Sign out";
    const BACK: &str = "Back";
    let mut choices = vec![];
    if external_token().is_none() {
        choices.push(AGAIN);
        if saved.access_token.is_some() {
            choices.push(OUT);
        }
    }
    choices.push(BACK);

    loop {
        ui::page(&["Settings", "Account"]);
        for line in &info {
            println!("{}", line);
        }
        println!();
        let Some(choice) = Select::new("What now?", choices.clone()).prompt_skippable()? else {
            return Ok(Outcome::Back);
        };
        match choice {
            AGAIN => {
                ui::page(&["Settings", "Account", "Sign in"]);
                let mut cfg = saved.clone();
                auth::AuthCommand::interactive().action(&mut cfg).await?;
                *saved = cfg;
                crate::home::forget_cached_counts();
                ui::say(format!("{} Signed in", "✓".green()));
                return Ok(Outcome::SignedIn);
            }
            OUT => {
                let browser = saved.refresh_token.is_some();
                ui::page(&["Settings", "Account", "Sign out"]);
                if browser {
                    println!("canvas-cli forgets the sign-in, and Canvas ends it (it disappears from Approved Integrations).");
                } else {
                    println!("canvas-cli forgets the access token. The token itself keeps working until you delete it in Canvas (Account → Settings).");
                }
                println!();
                if !Confirm::new("Sign out?").with_default(false).prompt()? {
                    continue;
                }
                if browser {
                    // Ask Canvas to end it; forget it here either way.
                    if let Some(canvas) = &canvas {
                        let ended = with_spinner(
                            "Ending the sign-in at Canvas",
                            canvas.send(canvas.client().delete(canvas.url("/login/oauth2/token"))),
                        )
                        .await;
                        if let Err(e) = ended {
                            ui::say(format!(
                                "{} Canvas didn't end the sign-in ({:#}); remove \"canvas-cli\" under Account → Settings → Approved Integrations to be sure",
                                "!".yellow(),
                                e
                            ));
                        }
                    }
                }
                saved.access_token = None;
                saved.refresh_token = None;
                saved.client_id = None;
                saved.client_secret = None;
                saved.token_expires_at = None;
                saved.user_agent = None;
                save_config(saved)?;
                crate::home::forget_cached_counts();
                ui::say(format!(
                    "{} Signed out. Sign in again with: canvas-cli auth",
                    "✓".green()
                ));
                return Ok(Outcome::SignedOut);
            }
            _ => return Ok(Outcome::Back),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_the_config_file() {
        let s: Settings = serde_json::from_str(
            r#"{"download_layout": "flat", "announcement_check": "every-15-minutes"}"#,
        )
        .unwrap();
        assert_eq!(s.announcement_check, AnnouncementCheck::Every15Minutes);
        assert_eq!(s.download_layout, DownloadLayout::Flat);
        assert!(s.school_announcements);
        let old: Settings =
            serde_json::from_str(r#"{"announcement_check": "every15-minutes"}"#).unwrap();
        assert_eq!(old.announcement_check, AnnouncementCheck::Every15Minutes);
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains(r#""every-15-minutes""#), "{}", text);
    }
}
