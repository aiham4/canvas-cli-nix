use anyhow::anyhow;
use clap::{CommandFactory, Parser, Subcommand};
use serde_derive::{Deserialize, Serialize};
use std::env;

pub mod announcements;
pub mod assignments;
pub mod auth;
pub mod discussions;
pub mod download;
pub mod grades;
pub mod groups;
pub mod home;
pub mod modules;
pub mod people;
pub mod settings;
pub mod submit;

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct Config {
    url: Option<String>,
    access_token: Option<String>,

    // Only set by `canvas-cli auth --browser` (sign-in like the mobile app):
    // what's needed to get a new access token when the current one expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    /// When access_token expires (Unix time, seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_expires_at: Option<i64>,
    /// The mobile app's User-Agent the sign-in was made with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_agent: Option<String>,

    /// Your choices on the Settings page (last: it's a [table]).
    #[serde(default)]
    settings: settings::Settings,
}

/// Save the config, readable only by you (it holds your Canvas sign-in).
pub fn save_config(cfg: &Config) -> Result<(), anyhow::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let path = confy::get_configuration_file_path("canvas-cli", "config")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Create it as 0600 if it's new, and make it 0600 if it isn't,
        // before anything secret is written into it.
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    confy::store("canvas-cli", "config", cfg)?;
    Ok(())
}

/// Connect to Canvas with the saved (or environment) address and token.
pub fn canvas(cfg: &Config) -> Result<canvas_cli::Canvas, anyhow::Error> {
    match (&cfg.url, &cfg.access_token) {
        (Some(url), Some(access_token)) => canvas_cli::Canvas::new(url, access_token),
        _ => Err(anyhow!(
            "canvas-cli is not signed in yet. Run: {} auth",
            env::args()
                .next()
                .unwrap_or_else(|| "canvas-cli".to_owned())
        )),
    }
}

/// Use Canvas LMS from the command line.
///
/// Without a command: your courses page (new announcements, your school's
/// announcements, settings), then what to do in a course (modules, files,
/// assignments and Turnitin reports, grades, announcements, discussions,
/// people and groups, and the course's other pages in your browser).
/// Ctrl+B on any page opens it in your browser, signed in.
#[derive(Parser, Debug)]
#[command(author, version, about, long_about)]
struct Args {
    #[command(subcommand)]
    action: Option<Action>,

    /// Without a command: start in this course's menu (Canvas course ID)
    #[clap(long, short)]
    course: Option<u64>,
}

#[derive(Subcommand, Debug)]
enum Action {
    Auth(auth::AuthCommand),
    Download(download::DownloadCommand),
    Submit(submit::SubmitCommand),
    Modules(modules::ModulesCommand),
    Assignments(assignments::AssignmentsCommand),
    Grades(grades::GradesCommand),
    Announcements(announcements::AnnouncementsCommand),
    Discussions(discussions::DiscussionsCommand),
    People(people::PeopleCommand),
    Groups(groups::GroupsCommand),

    /// Generate shell completions
    Completions {
        /// The shell to generate the completions for
        #[arg(value_enum)]
        shell: clap_complete_command::Shell,
    },
}

/// The saved config with $CANVAS_BASE_URL / $CANVAS_ACCESS_TOKEN applied
/// (they win over what `canvas-cli auth` saved).
fn with_env(saved: &Config) -> Config {
    let mut cfg = saved.clone();
    if let Ok(url) = std::env::var("CANVAS_BASE_URL") {
        cfg.url = Some(url);
    }
    if let Ok(token) = std::env::var("CANVAS_ACCESS_TOKEN") {
        cfg.access_token = Some(token);
    }
    cfg
}

/// A browser sign-in's access token lasts about an hour: get a new one if
/// needed (and save it). Not when a token comes from the environment:
/// that one is used instead of the saved sign-in.
async fn refresh(saved: &mut Config) -> Result<(), anyhow::Error> {
    if std::env::var_os("CANVAS_ACCESS_TOKEN").is_none() {
        auth::refresh_if_needed(saved).await?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    env_logger::init();

    let args = Args::parse();

    // Don't load the config if doing completions, since that accesses the home directory and breaks the nix build
    if let Some(Action::Completions { shell }) = args.action {
        shell.generate(&mut Args::command(), &mut std::io::stdout());
        return Ok(());
    }

    let mut saved: Config = confy::load("canvas-cli", "config")?;

    if let Some(Action::Auth(command)) = args.action {
        let mut cfg = with_env(&saved);
        return command.action(&mut cfg).await;
    }

    if let Some(user_agent) = &saved.user_agent {
        canvas_cli::set_saved_user_agent(user_agent.clone());
    }
    refresh(&mut saved).await?;
    let cfg = with_env(&saved);

    let result = match args.action {
        None => menu::run(&mut saved, args.course).await,
        Some(Action::Download(command)) => command.action(&cfg).await,
        Some(Action::Submit(command)) => command.action(&cfg).await,
        Some(Action::Modules(command)) => command.action(&cfg).await,
        Some(Action::Assignments(command)) => command.action(&cfg).await,
        Some(Action::Grades(command)) => command.action(&cfg).await,
        Some(Action::Announcements(command)) => command.action(&cfg).await,
        Some(Action::Discussions(command)) => command.action(&cfg).await,
        Some(Action::People(command)) => command.action(&cfg).await,
        Some(Action::Groups(command)) => command.action(&cfg).await,
        Some(Action::Auth(_) | Action::Completions { .. }) => unreachable!(),
    };
    match result {
        // Esc in a prompt: just stop.
        Err(e) if canvas_cli::is_cancel(&e) || canvas_cli::is_interrupt(&e) => Ok(()),
        other => other,
    }
}

mod menu {
    use super::*;
    use crate::home::{Choice, Home};
    use canvas_cli::ui::{Confirm, Select};
    use canvas_cli::{ui, Canvas, Course};
    use colored::Colorize;

    /// What to do after leaving a course.
    enum Next {
        Courses,
        Settings,
        Quit,
    }

    /// Get a working Canvas connection (renewing the sign-in if needed:
    /// sessions can outlast the access token).
    async fn connect(saved: &mut Config) -> Result<Canvas, anyhow::Error> {
        refresh(saved).await?;
        canvas(&with_env(saved))
    }

    /// The courses page, and from there everything else. With `course_id`,
    /// start in that course (back goes to the courses page).
    pub async fn run(saved: &mut Config, course_id: Option<u64>) -> Result<(), anyhow::Error> {
        // Full screen: every page replaces the one before.
        let _session = ui::Session::start()?;
        // Ctrl+B on the courses page: the Canvas dashboard.
        let _web = ui::web("/");
        let canvas = connect(saved).await?;
        let mut home = Home::load(&canvas, &saved.settings).await?;

        let mut start = match course_id {
            Some(id) => Some(Course::fetch(Some(id), &canvas).await?),
            None => None,
        };
        loop {
            let choice = match start.take() {
                Some(course) => Choice::Course(course),
                None => {
                    let canvas = connect(saved).await?;
                    home.check(&canvas, &saved.settings, false);
                    tokio::task::block_in_place(|| home.show(&canvas, &saved.settings))?
                }
            };
            let canvas = connect(saved).await?;
            let result = match choice {
                Choice::Quit => return Ok(()),
                Choice::Course(course) => {
                    home.focus(course.id);
                    match course_menu(saved, &home, course.clone()).await {
                        Ok(Next::Courses) => Ok(()),
                        Ok(Next::Quit) => return Ok(()),
                        Ok(Next::Settings) => {
                            let signed_in = saved.access_token.clone();
                            match settings(saved, &mut home).await {
                                Ok(true) => return Ok(()),
                                // Back to the course (unless signed in anew).
                                Ok(false) if saved.access_token == signed_in => {
                                    start = Some(course);
                                    Ok(())
                                }
                                Ok(false) => Ok(()),
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(e),
                    }
                }
                Choice::OtherCourses => match Course::pick_any(&canvas, &home.courses).await {
                    Ok(course) => {
                        start = Some(course);
                        Ok(())
                    }
                    Err(e) => Err(e),
                },
                Choice::School => school(&canvas, &home).await,
                Choice::MarkAllRead => mark_all_read(&canvas, &home).await,
                Choice::Settings => match settings(saved, &mut home).await {
                    Ok(true) => return Ok(()),
                    Ok(false) => Ok(()),
                    Err(e) => Err(e),
                },
            };
            match result {
                Ok(()) => {}
                Err(e) if canvas_cli::is_cancel(&e) => {}
                Err(e) if canvas_cli::is_interrupt(&e) => return Ok(()),
                Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
            }
        }
    }

    /// The Settings page. Returns true when signed out (time to stop).
    async fn settings(saved: &mut Config, home: &mut Home) -> Result<bool, anyhow::Error> {
        match settings::page(saved).await? {
            settings::Outcome::SignedOut => Ok(true),
            settings::Outcome::SignedIn => {
                // Maybe someone else, or another school: start over.
                let canvas = connect(saved).await?;
                *home = Home::load(&canvas, &saved.settings).await?;
                Ok(false)
            }
            settings::Outcome::Back => {
                let canvas = connect(saved).await?;
                home.settings_changed(&canvas, &saved.settings);
                Ok(false)
            }
        }
    }

    async fn mark_all_read(canvas: &Canvas, home: &Home) -> Result<(), anyhow::Error> {
        let (total, courses) = home.total_unread();
        ui::page(&["Courses", "Mark all as read"]);
        let question = format!(
            "Mark {} new announcement{} in {} course{} as read?",
            total,
            if total == 1 { "" } else { "s" },
            courses,
            if courses == 1 { "" } else { "s" }
        );
        if !Confirm::new(&question).with_default(true).prompt()? {
            return Ok(());
        }
        let (done, failed) =
            canvas_cli::with_spinner("Marking them as read", home.mark_all_read(canvas)).await;
        if done > 0 {
            ui::say(format!(
                "{} Marked the announcements of {} course{} as read",
                "✓".green(),
                done,
                if done == 1 { "" } else { "s" }
            ));
        }
        for failure in failed {
            ui::say(format!("{} {}", "✗".red(), failure));
        }
        Ok(())
    }

    /// Your school's announcements: read them, and close them (Canvas then
    /// doesn't show them again, here or on the website).
    async fn school(canvas: &Canvas, home: &Home) -> Result<(), anyhow::Error> {
        const ALL: &str = "✓ Mark all as read (hide them)";
        let mut cursor = 0;
        loop {
            let list = home.school();
            if list.is_empty() {
                return Ok(());
            }
            let mut labels: Vec<String> = list
                .iter()
                .map(|a| {
                    let date = a
                        .start_at
                        .map(|t| {
                            t.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d")
                                .to_string()
                        })
                        .unwrap_or_else(|| "          ".to_owned());
                    format!(
                        "{}  {}",
                        date.dimmed(),
                        a.subject.as_deref().unwrap_or("(no subject)").bold()
                    )
                })
                .collect();
            labels.push(ALL.cyan().to_string());
            ui::page(&["Courses", "School announcements (beta)"]);
            let Some(choice) = Select::new("Announcements from your school:", labels.clone())
                .with_starting_cursor(cursor.min(labels.len() - 1))
                .prompt_skippable()?
            else {
                return Ok(());
            };
            cursor = labels.iter().position(|l| *l == choice).unwrap_or(0);
            if cursor == list.len() {
                let mut hidden = 0;
                for a in &list {
                    match canvas_cli::close_school_announcement(canvas, a.id).await {
                        Ok(()) => {
                            home.remove_school(a.id);
                            hidden += 1;
                        }
                        Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
                    }
                }
                if hidden > 0 {
                    ui::say(format!("{} Marked {} as read", "✓".green(), hidden));
                }
                return Ok(());
            }
            let a = &list[cursor];
            let subject = a.subject.as_deref().unwrap_or("(no subject)");
            let mut meta = Vec::new();
            if let Some(start) = a.start_at {
                let mut line = start
                    .with_timezone(&chrono::Local)
                    .format("%a %Y-%m-%d %H:%M")
                    .to_string();
                if let Some(end) = a.end_at {
                    line.push_str(&format!(
                        " · shown until {}",
                        end.with_timezone(&chrono::Local).format("%a %Y-%m-%d")
                    ));
                }
                meta.push(line);
            }
            let body = canvas_cli::html_to_text(a.message.as_deref().unwrap_or(""));
            let crumbs = ["Courses", "School announcements (beta)", subject];
            tokio::task::block_in_place(|| ui::view(&crumbs, subject, &meta, &body))?;

            const HIDE: &str = "Mark as read (hide it)";
            const KEEP: &str = "Keep it";
            ui::page(&crumbs);
            if let Some(HIDE) = Select::new(subject, vec![KEEP, HIDE]).prompt_skippable()? {
                match canvas_cli::close_school_announcement(canvas, a.id).await {
                    Ok(()) => {
                        home.remove_school(a.id);
                        ui::say(format!("{} Hidden: {}", "✓".green(), subject));
                    }
                    Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
                }
            }
        }
    }

    #[derive(Clone, PartialEq, Eq)]
    enum Item {
        Modules,
        Files,
        Assignments,
        Grades,
        Announcements,
        Discussions,
        People,
        /// A page of the course only the browser shows: (address, name).
        Web(String, String),
        Courses,
        Settings,
        Quit,
    }

    /// A page in the course's navigation (Home, Syllabus, Modules, ...).
    #[derive(serde_derive::Deserialize, Debug)]
    struct Tab {
        id: String,
        label: String,
        html_url: Option<String>,
        /// Hidden from students (teachers see these).
        #[serde(default)]
        hidden: bool,
    }

    /// Pages canvas-cli shows itself (the rest open in the browser).
    const OWN_PAGES: [&str; 7] = [
        "modules",
        "files",
        "assignments",
        "grades",
        "announcements",
        "discussions",
        "people",
    ];

    /// What you can do in a course; Announcements says how many are new.
    /// With the course's pages (`tabs`, if Canvas listed them): Modules,
    /// Grades and Discussions only where the course has them, and its
    /// other pages to open in the browser.
    fn entries(unread: usize, tabs: Option<&[Tab]>) -> Vec<(Item, String)> {
        let has = |id: &str| tabs.is_none_or(|tabs| tabs.iter().any(|t| t.id == id));
        let announcements = if unread > 0 {
            format!(
                "Announcements  {}",
                format!("● {} new", unread).cyan().bold()
            )
        } else {
            "Announcements".to_owned()
        };
        let mut entries = Vec::new();
        if has("modules") {
            entries.push((Item::Modules, "Modules".to_owned()));
        }
        entries.push((Item::Files, "Files".to_owned()));
        entries.push((Item::Assignments, "Assignments".to_owned()));
        if has("grades") {
            entries.push((Item::Grades, "Grades".to_owned()));
        }
        entries.push((Item::Announcements, announcements));
        if has("discussions") {
            entries.push((Item::Discussions, "Discussions".to_owned()));
        }
        entries.push((Item::People, "People and groups".to_owned()));
        for tab in tabs.unwrap_or_default() {
            let Some(url) = tab.html_url.clone().filter(|u| !u.is_empty()) else {
                continue;
            };
            if OWN_PAGES.contains(&tab.id.as_str()) {
                continue;
            }
            // Not to be confused with canvas-cli's Settings.
            let name = if tab.id == "settings" {
                "Course settings".to_owned()
            } else {
                tab.label.clone()
            };
            let mut label = format!("{} {}", name, "↗".dimmed());
            if tab.hidden {
                label.push_str(&format!(" {}", "(hidden from students)".dimmed()));
            }
            entries.push((Item::Web(url, name), label));
        }
        entries.push((Item::Courses, "Other courses".to_owned()));
        entries.push((Item::Settings, "Settings".to_owned()));
        entries.push((Item::Quit, "Quit".to_owned()));
        entries
    }

    /// A course's menu, until you leave it.
    async fn course_menu(
        saved: &mut Config,
        home: &Home,
        course: Course,
    ) -> Result<Next, anyhow::Error> {
        let title = match &course.past {
            Some(past) => format!("{} ({})", course.name, past),
            None => course.name.clone(),
        };
        let counts_on = saved.settings.announcement_check.max_age().is_some();
        let mut unread = if counts_on {
            course.unread.max(home.unread(course.id))
        } else {
            0
        };
        let _web = ui::web(format!("/courses/{}", course.id));
        ui::page(&[&title]);
        // The course's pages, for its menu (without them: the usual one).
        let tabs: Option<Vec<Tab>> = {
            let canvas = connect(saved).await?;
            canvas_cli::with_spinner(
                "Opening the course",
                canvas.get_all::<Tab>(format!("/api/v1/courses/{}/tabs", course.id)),
            )
            .await
            .ok()
        };
        let mut cursor = 0;
        loop {
            ui::page(&[&title]);
            let entries = entries(unread, tabs.as_deref());
            let choices: Vec<canvas_cli::Numbered<&str>> = entries
                .iter()
                .enumerate()
                .map(|(i, (_, label))| canvas_cli::Numbered(i, label.as_str()))
                .collect();
            let choice = match Select::new("What do you want to do?", choices)
                .with_starting_cursor(cursor)
                .with_page_size(25)
                .with_help_message(
                    "↑↓ to move, enter to choose, esc for your courses, ↗ opens in your browser",
                )
                .prompt()
            {
                Ok(choice) => {
                    cursor = choice.0;
                    entries[cursor].0.clone()
                }
                Err(inquire::InquireError::OperationCanceled) => Item::Courses,
                Err(e) => return Err(e.into()),
            };

            let canvas = connect(saved).await?;
            let result = match choice {
                Item::Files => {
                    let layout = saved.settings.download_layout.layout();
                    download::run(&canvas, &course, None, None, layout).await
                }
                Item::Modules => modules::run(&canvas, &course, false).await,
                Item::Assignments => assignments::run(&canvas, &course, false).await,
                Item::Grades => grades::run(&canvas, &course, false).await,
                Item::Discussions => discussions::run(&canvas, &course, false).await,
                Item::Web(url, name) => canvas_cli::open_in_browser(&canvas, &url)
                    .await
                    .map(|()| ui::say(format!("{} Opened {} in your browser", "✓".green(), name))),
                Item::Announcements => {
                    let result = announcements::run(&canvas, &course, false).await;
                    // You've probably read some: count again (one request).
                    if counts_on {
                        if home.courses.iter().any(|c| c.id == course.id) {
                            home.recount(&canvas, course.id).await;
                            unread = home.unread(course.id);
                        } else if let Some(n) =
                            canvas_cli::unread_announcements(&canvas, &[course.id])
                                .await
                                .get(&course.id)
                        {
                            unread = *n;
                        }
                    }
                    result
                }
                Item::People => people_and_groups(&canvas, &course).await,
                Item::Courses => return Ok(Next::Courses),
                Item::Settings => return Ok(Next::Settings),
                Item::Quit => return Ok(Next::Quit),
            };
            match result {
                Ok(()) => {}
                Err(e) if canvas_cli::is_cancel(&e) => {}
                Err(e) if canvas_cli::is_interrupt(&e) => return Ok(Next::Quit),
                Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
            }
        }
    }

    /// People and groups, one place: everyone in the course, or its groups.
    async fn people_and_groups(canvas: &Canvas, course: &Course) -> Result<(), anyhow::Error> {
        const EVERYONE: &str = "Everyone in the course";
        const GROUPS: &str = "Groups";
        let choices = vec![EVERYONE, GROUPS];
        let _web = ui::web(format!("/courses/{}/users", course.id));
        let mut cursor = 0;

        loop {
            ui::page(&[&course.name, "People and groups"]);
            let Some(choice) = Select::new("Which?", choices.clone())
                .with_starting_cursor(cursor)
                .prompt_skippable()?
            else {
                return Ok(());
            };
            cursor = choices.iter().position(|c| *c == choice).unwrap_or(0);
            let result = match choice {
                EVERYONE => people::run(canvas, course, None, None, false).await,
                _ => groups::run(canvas, course, false).await,
            };
            match result {
                Err(e) if canvas_cli::is_cancel(&e) => {}
                other => other?,
            }
        }
    }
}
