use std::{collections::HashMap, fmt::Display};

use crate::Config;
use canvas_cli::ui::Select;
use canvas_cli::{ui, with_spinner, Canvas, Course, DateTime};
use colored::Colorize;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub sortable_name: Option<String>,
    pub pronouns: Option<String>,
    pub email: Option<String>,
    pub login_id: Option<String>,
    #[serde(default)]
    pub enrollments: Vec<Enrollment>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Enrollment {
    #[serde(rename = "type")]
    pub kind: String,
    pub role: Option<String>,
    pub course_section_id: Option<u64>,
    pub last_activity_at: Option<DateTime>,
}

#[derive(Deserialize, Debug)]
struct Section {
    id: u64,
    name: String,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Teacher,
    Ta,
    Student,
    Observer,
    Designer,
}

impl Role {
    fn enrollment_type(self) -> &'static str {
        match self {
            Role::Teacher => "teacher",
            Role::Ta => "ta",
            Role::Student => "student",
            Role::Observer => "observer",
            Role::Designer => "designer",
        }
    }
}

/// "TeacherEnrollment" → "Teacher"; custom roles by their own name.
fn role_name(enrollment: &Enrollment) -> String {
    let base = match enrollment.kind.as_str() {
        "TeacherEnrollment" => "Teacher",
        "TaEnrollment" => "TA",
        "StudentEnrollment" => "Student",
        "ObserverEnrollment" => "Observer",
        "DesignerEnrollment" => "Designer",
        "StudentViewEnrollment" => "Test student",
        other => other.trim_end_matches("Enrollment"),
    };
    match &enrollment.role {
        Some(role) if role != &enrollment.kind => role.clone(),
        _ => base.to_owned(),
    }
}

/// Teachers first, then TAs, designers, students, observers.
fn role_rank(user: &User) -> u8 {
    user.enrollments
        .iter()
        .map(|e| match e.kind.as_str() {
            "TeacherEnrollment" => 0,
            "TaEnrollment" => 1,
            "DesignerEnrollment" => 2,
            "StudentEnrollment" => 3,
            "ObserverEnrollment" => 4,
            _ => 5,
        })
        .min()
        .unwrap_or(5)
}

impl User {
    pub fn roles(&self) -> String {
        let mut roles: Vec<String> = self.enrollments.iter().map(role_name).collect();
        roles.dedup();
        roles.join(", ")
    }

    pub fn display_name(&self) -> String {
        match &self.pronouns {
            Some(p) if !p.is_empty() => format!("{} ({})", self.name, p),
            _ => self.name.clone(),
        }
    }
}

struct Row(User);

impl Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let roles = self.0.roles();
        let roles = if role_rank(&self.0) < 3 {
            roles.yellow()
        } else {
            roles.dimmed()
        };
        write!(f, "{}  {}", self.0.display_name(), roles)
    }
}

#[derive(clap::Parser, Debug)]
/// See who's in a course
pub struct PeopleCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Only people with this role
    #[clap(long, short, value_enum)]
    role: Option<Role>,

    /// Only people whose name matches (at least 2 characters)
    #[clap(long, short)]
    search: Option<String>,

    /// Print the list instead of browsing it
    #[clap(long, short)]
    list: bool,
}

impl PeopleCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(
            &canvas,
            &course,
            self.role,
            self.search.as_deref(),
            self.list,
        )
        .await
    }
}

/// Everyone in the course (optionally only `role`, only matching `search`),
/// teachers first, then by last name.
pub async fn fetch(
    canvas: &Canvas,
    course: &Course,
    role: Option<Role>,
    search: Option<&str>,
) -> Result<Vec<User>, anyhow::Error> {
    let mut url = url::Url::parse(&canvas.url(&format!("/api/v1/courses/{}/users", course.id)))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("include[]", "enrollments");
        query.append_pair("include[]", "email");
        if let Some(role) = role {
            query.append_pair("enrollment_type[]", role.enrollment_type());
        }
        if let Some(search) = search {
            query.append_pair("search_term", search);
        }
    }
    let mut users = canvas.get_all::<User>(url.as_str()).await?;
    users.sort_by(|a, b| {
        role_rank(a).cmp(&role_rank(b)).then_with(|| {
            let key = |u: &User| {
                u.sortable_name
                    .clone()
                    .unwrap_or(u.name.clone())
                    .to_lowercase()
            };
            key(a).cmp(&key(b))
        })
    });
    Ok(users)
}

pub async fn run(
    canvas: &Canvas,
    course: &Course,
    role: Option<Role>,
    search: Option<&str>,
    list: bool,
) -> Result<(), anyhow::Error> {
    // Browsing: full screen, each page replacing the last.
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    let _web = ui::web(format!("/courses/{}/users", course.id));
    ui::page(&[&course.name, "People"]);
    let (users, sections) = with_spinner("Getting the people in the course", async {
        futures::join!(
            fetch(canvas, course, role, search),
            canvas.get_all::<Section>(format!("/api/v1/courses/{}/sections", course.id)),
        )
    })
    .await;
    let users = users?;
    // Section names are extra: none if Canvas won't say.
    let sections: HashMap<u64, String> = sections
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.id, s.name))
        .collect();

    if users.is_empty() {
        ui::say("Nobody found");
        return Ok(());
    }

    if list {
        let mut last_rank = None;
        for user in &users {
            let rank = role_rank(user);
            if last_rank.is_some() && last_rank != Some(rank) {
                println!();
            }
            last_rank = Some(rank);
            println!("{}", Row(user.clone()));
        }
        println!(
            "\n{} {}",
            users.len(),
            if users.len() == 1 { "person" } else { "people" }
        );
        return Ok(());
    }

    let count = users.len();
    let rows: Vec<Row> = users.into_iter().map(Row).collect();
    let mut cursor = 0;
    loop {
        ui::page(&[&course.name, "People"]);
        let choice = Select::new(
            &format!("{} people, type to search:", count),
            rows.iter().collect(),
        )
        .with_page_size(20)
        .with_starting_cursor(cursor)
        .prompt_skippable()?;
        let Some(choice) = choice else {
            return Ok(());
        };
        cursor = rows
            .iter()
            .position(|r| std::ptr::eq(r, choice))
            .unwrap_or(0);
        show(course, &choice.0, &sections)?;
    }
}

/// A person's page.
fn show(
    course: &Course,
    user: &User,
    sections: &HashMap<u64, String>,
) -> Result<(), anyhow::Error> {
    let _web = ui::web(format!("/courses/{}/users/{}", course.id, user.id));
    let mut lines = vec![format!("Role:     {}", user.roles())];

    let mut user_sections: Vec<&str> = user
        .enrollments
        .iter()
        .filter_map(|e| sections.get(&e.course_section_id?).map(String::as_str))
        .collect();
    user_sections.dedup();
    if !user_sections.is_empty() {
        lines.push(format!("Section:  {}", user_sections.join(", ")));
    }
    if let Some(email) = &user.email {
        lines.push(format!("Email:    {}", email));
    } else if let Some(login) = user.login_id.as_deref().filter(|l| l.contains('@')) {
        lines.push(format!("Login:    {}", login));
    }
    if let Some(last) = user
        .enrollments
        .iter()
        .filter_map(|e| e.last_activity_at)
        .max()
    {
        lines.push(format!(
            "Last active in this course: {}",
            last.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
        ));
    }
    ui::view(
        &[&course.name, "People", &user.name],
        &user.display_name(),
        &[],
        &lines.join("\n"),
    )
}
