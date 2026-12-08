//! Course groups, like Canvas' People → Groups page: see the groups and
//! who's in them, join / switch / leave, and (for groups you're in, if
//! Canvas lets you) rename them and add or remove members, or start a new
//! group.

use std::{collections::HashMap, fmt::Display};

use crate::{people, Config};
use anyhow::anyhow;
use canvas_cli::ui::{Confirm, MultiSelect, Select, Text};
use canvas_cli::{ui, with_spinner, Canvas, Course};
use colored::Colorize;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct Group {
    id: u64,
    name: String,
    description: Option<String>,
    join_level: Option<String>,
    group_category_id: Option<u64>,
    members_count: Option<u64>,
    /// Not in the API docs, but Canvas sends it.
    max_membership: Option<u64>,
    is_full: Option<bool>,
    course_id: Option<u64>,
    leader: Option<Leader>,
}

#[derive(Deserialize, Debug, Clone)]
struct Leader {
    id: u64,
    display_name: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct Category {
    id: u64,
    name: String,
    /// "enabled", "restricted" (own section only) or null.
    self_signup: Option<String>,
    group_limit: Option<u64>,
    /// "student_organized" for groups students made themselves.
    role: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct Member {
    id: u64,
    name: String,
    pronouns: Option<String>,
}

#[derive(Deserialize, Debug)]
struct Membership {
    workflow_state: Option<String>,
}

#[derive(Deserialize, Debug)]
struct Me {
    id: u64,
}

#[derive(clap::Parser, Debug)]
/// See, join and manage a course's groups
pub struct GroupsCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print the groups instead of browsing them
    #[clap(long, short)]
    list: bool,
}

impl GroupsCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(&canvas, &course, self.list).await
    }
}

/// Everything shown on the groups page.
struct State {
    me: u64,
    groups: Vec<Group>,
    categories: HashMap<u64, Category>,
    mine: Vec<u64>,
}

impl State {
    async fn load(canvas: &Canvas, course: &Course) -> Result<State, anyhow::Error> {
        with_spinner("Getting the course's groups", async {
            let (me, groups, mine, categories) = futures::join!(
                canvas.get::<Me>("/api/v1/users/self"),
                canvas.get_all::<Group>(format!("/api/v1/courses/{}/groups", course.id)),
                canvas.get_all::<Group>("/api/v1/users/self/groups?context_type=Course"),
                canvas
                    .get_all::<Category>(format!("/api/v1/courses/{}/group_categories", course.id)),
            );
            let mine: Vec<Group> = mine?
                .into_iter()
                .filter(|g| g.course_id == Some(course.id))
                .collect();
            let mut groups = groups?;
            // Your groups, even if the course list leaves them out.
            for group in &mine {
                if !groups.iter().any(|g| g.id == group.id) {
                    groups.push(group.clone());
                }
            }
            Ok(State {
                me: me?.id,
                mine: mine.iter().map(|g| g.id).collect(),
                groups,
                // Students can't always see the group sets: then without
                // their names and sign-up rules.
                categories: categories
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| (c.id, c))
                    .collect(),
            })
        })
        .await
    }

    fn is_mine(&self, group: &Group) -> bool {
        self.mine.contains(&group.id)
    }

    fn category(&self, group: &Group) -> Option<&Category> {
        self.categories.get(&group.group_category_id?)
    }

    /// Your group in the same group set as `group` (joining `group` moves
    /// you out of it).
    fn my_group_in_set(&self, group: &Group) -> Option<&Group> {
        self.groups.iter().find(|g| {
            g.id != group.id
                && self.is_mine(g)
                && g.group_category_id.is_some()
                && g.group_category_id == group.group_category_id
        })
    }

    fn size(&self, group: &Group) -> String {
        let count = group.members_count.unwrap_or(0);
        match group
            .max_membership
            .or_else(|| self.category(group).and_then(|c| c.group_limit))
        {
            Some(max) => format!("{}/{}", count, max),
            None => format!("{}", count),
        }
    }

    fn is_full(&self, group: &Group) -> bool {
        group.is_full.unwrap_or(false)
            || matches!(
                (group.members_count, group.max_membership),
                (Some(count), Some(max)) if count >= max
            )
    }
}

enum Entry<'a> {
    Group(&'a State, &'a Group),
    Create,
}

impl Display for Entry<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Entry::Create => write!(f, "{}", "+ Start a new group".green()),
            Entry::Group(state, group) => {
                let mine = state.is_mine(group);
                write!(
                    f,
                    "{} {}  {}",
                    if mine { "●".green() } else { " ".normal() },
                    if mine {
                        group.name.bold()
                    } else {
                        group.name.normal()
                    },
                    state.size(group).dimmed()
                )?;
                if let Some(category) = state.category(group) {
                    write!(f, "  {}", category.name.dimmed())?;
                }
                if state.is_full(group) && !mine {
                    write!(f, "  {}", "full".red())?;
                }
                Ok(())
            }
        }
    }
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    // Browsing: full screen, each page replacing the last.
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    let _web = ui::web(format!("/courses/{}/groups", course.id));
    ui::page(&[&course.name, "Groups"]);
    let mut state = State::load(canvas, course).await?;

    if list {
        if state.groups.is_empty() {
            println!("No groups you can see in this course");
        }
        for group in sorted(&state) {
            println!("{}", Entry::Group(&state, group));
        }
        return Ok(());
    }

    let mut cursor = 0;
    // After a change the list is reloaded: keep the cursor on this group.
    let mut focus: Option<u64> = None;
    loop {
        let mut entries: Vec<Entry> = sorted(&state)
            .into_iter()
            .map(|g| Entry::Group(&state, g))
            .collect();
        entries.push(Entry::Create);
        let title = if state.groups.is_empty() {
            format!("No groups you can see in {}.", course.name)
        } else {
            "● = yours, type to search:".to_owned()
        };
        let count = entries.len();
        if let Some(id) = focus.take() {
            if let Some(i) = sorted(&state).iter().position(|g| g.id == id) {
                cursor = i;
            }
        }
        ui::page(&[&course.name, "Groups"]);
        let Some(choice) = Select::new(&title, entries)
            .with_page_size(20)
            .with_starting_cursor(cursor.min(count - 1))
            .prompt_skippable()?
        else {
            return Ok(());
        };

        let changed = match choice {
            Entry::Create => {
                let created = create_group(canvas, course, &state).await;
                report(created)
            }
            Entry::Group(_, group) => {
                cursor = sorted(&state)
                    .iter()
                    .position(|g| g.id == group.id)
                    .unwrap_or(0);
                let group = group.clone();
                focus = Some(group.id);
                report(group_menu(canvas, course, &state, &group).await)
            }
        };
        if changed {
            state = State::load(canvas, course).await?;
        }
    }
}

/// Print an error and go on (Esc just goes back). True if something
/// changed on Canvas.
fn report(result: Result<bool, anyhow::Error>) -> bool {
    match result {
        Ok(changed) => changed,
        Err(e) if canvas_cli::is_cancel(&e) => false,
        Err(e) => {
            ui::say(format!("{} {:#}", "✗".red(), e));
            // It may have half worked: reload to be safe.
            true
        }
    }
}

/// Yours first, then by group set and name.
fn sorted(state: &State) -> Vec<&Group> {
    let mut groups: Vec<&Group> = state.groups.iter().collect();
    groups.sort_by(|a, b| {
        state.is_mine(b).cmp(&state.is_mine(a)).then_with(|| {
            let set = |g: &Group| state.category(g).map(|c| c.name.to_lowercase());
            set(a)
                .cmp(&set(b))
                .then_with(|| natural_key(&a.name).cmp(&natural_key(&b.name)))
        })
    });
    groups
}

/// Sort "Group 2" before "Group 10".
fn natural_key(name: &str) -> Vec<(String, u64)> {
    let mut key = Vec::new();
    let mut text = String::new();
    let mut digits = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            if !digits.is_empty() {
                key.push((
                    std::mem::take(&mut text),
                    digits.parse().unwrap_or(u64::MAX),
                ));
                digits.clear();
            }
            text.push(c);
        }
    }
    key.push((text, digits.parse().unwrap_or(0)));
    key
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Members,
    Join,
    Leave,
    Rename,
    ManageMembers,
    Back,
}

impl Display for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Action::Members => "See who's in it",
            Action::Join => "Join",
            Action::Leave => "Leave",
            Action::Rename => "Rename",
            Action::ManageMembers => "Add or remove members",
            Action::Back => "Back",
        })
    }
}

async fn group_menu(
    canvas: &Canvas,
    course: &Course,
    state: &State,
    group: &Group,
) -> Result<bool, anyhow::Error> {
    let mine = state.is_mine(group);
    let crumbs = [course.name.as_str(), "Groups", group.name.as_str()];
    let _web = ui::web(format!("/groups/{}", group.id));

    // What the group's page shows above the choices.
    let mut info = vec![format!(
        "{}  ({} members){}",
        group.name.bold(),
        state.size(group),
        if mine {
            " — you're in it".green()
        } else {
            "".normal()
        }
    )];
    if let Some(category) = state.category(group) {
        let signup = match category.self_signup.as_deref() {
            Some("enabled") => "students can sign up",
            Some("restricted") => "students can sign up (own section only)",
            _ if category.role.as_deref() == Some("student_organized") => "made by students",
            _ => "assigned by the teacher",
        };
        info.push(format!("Group set: {} ({})", category.name, signup));
    }
    if let Some(leader) = &group.leader {
        let name = leader.display_name.clone().unwrap_or_default();
        let you = if leader.id == state.me { " (you)" } else { "" };
        info.push(format!("Leader: {}{}", name, you));
    }
    if let Some(description) = group
        .description
        .as_deref()
        .map(canvas_cli::html_to_text)
        .filter(|d| !d.is_empty())
    {
        info.push(String::new());
        info.extend(description.lines().map(str::to_owned));
    }

    let join_label = join_label_for(group, state);
    let mut actions = vec![Action::Members];
    if mine {
        actions.extend([Action::Leave, Action::Rename, Action::ManageMembers]);
    } else {
        match &join_label {
            Some(_) if state.is_full(group) => {
                info.push(format!("{}", "This group is full.".yellow()))
            }
            Some(_) => actions.push(Action::Join),
            None => info.push(format!(
                "{}",
                "You can only join this group when invited.".dimmed()
            )),
        }
    }
    actions.push(Action::Back);

    loop {
        ui::page(&crumbs);
        for line in &info {
            println!("{}", line);
        }
        println!();
        let labels: Vec<String> = actions
            .iter()
            .map(|a| match (a, &join_label) {
                (Action::Join, Some(label)) => label.clone(),
                _ => a.to_string(),
            })
            .collect();
        let Some(label) = Select::new("What now?", labels.clone()).prompt_skippable()? else {
            return Ok(false);
        };
        let action = actions[labels.iter().position(|l| *l == label).unwrap()];
        match action {
            Action::Back => return Ok(false),
            Action::Members => show_members(canvas, &crumbs, group, state).await?,
            Action::Join => {
                let membership: Membership = canvas
                    .post(
                        &format!("/api/v1/groups/{}/memberships", group.id),
                        &[("user_id", "self".to_owned())],
                    )
                    .await?;
                match membership.workflow_state.as_deref() {
                    Some("requested") => ui::say(format!("✓ Asked to join {}", group.name)),
                    Some("invited") => ui::say(format!("✓ Invited to {}", group.name)),
                    _ => ui::say(format!("✓ You're now in {}", group.name)),
                }
                return Ok(true);
            }
            Action::Leave => {
                if Confirm::new(&format!("Leave {}?", group.name))
                    .with_default(false)
                    .prompt()?
                {
                    canvas
                        .delete(&format!("/api/v1/groups/{}/memberships/self", group.id))
                        .await?;
                    ui::say(format!("✓ You left {}", group.name));
                    return Ok(true);
                }
            }
            Action::Rename => {
                let name = Text::new("New name:")
                    .with_initial_value(&group.name)
                    .prompt()?;
                let name = name.trim();
                if name.is_empty() || name == group.name {
                    continue;
                }
                let _: Group = canvas
                    .put(
                        &format!("/api/v1/groups/{}", group.id),
                        &[("name", name.to_owned())],
                    )
                    .await?;
                ui::say(format!("✓ Renamed to {}", name));
                return Ok(true);
            }
            Action::ManageMembers => {
                if manage_members(canvas, course, state, group).await? {
                    return Ok(true);
                }
            }
        }
    }
}

fn join_label_for(group: &Group, state: &State) -> Option<String> {
    match (
        group.join_level.as_deref().unwrap_or(""),
        state.my_group_in_set(group),
    ) {
        ("invitation_only", _) => None,
        ("parent_context_request", _) => Some("Ask to join".to_owned()),
        (_, Some(current)) => Some(format!("Switch to this group (leaves {})", current.name)),
        _ => Some("Join".to_owned()),
    }
}

async fn members(canvas: &Canvas, group: &Group) -> Result<Vec<Member>, anyhow::Error> {
    with_spinner(
        "Getting the members",
        canvas.get_all::<Member>(format!("/api/v1/groups/{}/users", group.id)),
    )
    .await
}

/// The members, on a page of their own.
async fn show_members(
    canvas: &Canvas,
    crumbs: &[&str],
    group: &Group,
    state: &State,
) -> Result<(), anyhow::Error> {
    let mut members = members(canvas, group).await?;
    members.sort_by_key(|m| m.name.to_lowercase());
    let mut lines = Vec::new();
    if members.is_empty() {
        lines.push(format!("Nobody is in {} yet.", group.name));
    }
    for member in &members {
        let mut line = format!("• {}", member.name);
        if let Some(p) = member.pronouns.as_deref().filter(|p| !p.is_empty()) {
            line.push_str(&format!(" ({})", p));
        }
        if group.leader.as_ref().is_some_and(|l| l.id == member.id) {
            line.push_str(" — leader");
        }
        if member.id == state.me {
            line.push_str(" (you)");
        }
        lines.push(line);
    }
    let mut crumbs = crumbs.to_vec();
    crumbs.push("Members");
    ui::view(
        &crumbs,
        &format!("{} — {} members", group.name, members.len()),
        &[],
        &lines.join("\n"),
    )
}

/// Pick the group's members from the course's students and save that list.
async fn manage_members(
    canvas: &Canvas,
    course: &Course,
    state: &State,
    group: &Group,
) -> Result<bool, anyhow::Error> {
    let crumbs = [
        course.name.as_str(),
        "Groups",
        group.name.as_str(),
        "Members",
    ];
    let _web = ui::web(format!("/groups/{}/users", group.id));
    ui::page(&crumbs);

    let (current, students) = with_spinner("Getting the members and students", async {
        futures::join!(
            canvas.get_all::<Member>(format!("/api/v1/groups/{}/users", group.id)),
            people::fetch(canvas, course, Some(people::Role::Student), None),
        )
    })
    .await;
    let current = current?;
    let mut students = students?;
    // Members who aren't students (anymore) stay choosable too.
    for member in &current {
        if !students.iter().any(|s| s.id == member.id) {
            students.push(people::User {
                id: member.id,
                name: member.name.clone(),
                sortable_name: None,
                pronouns: member.pronouns.clone(),
                email: None,
                login_id: None,
                enrollments: Vec::new(),
            });
        }
    }

    struct Choice(people::User, bool);
    impl Display for Choice {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "{}{}",
                self.0.display_name(),
                if self.1 { " (you)" } else { "" }
            )
        }
    }
    let choices: Vec<Choice> = students
        .into_iter()
        .map(|u| {
            let me = u.id == state.me;
            Choice(u, me)
        })
        .collect();
    let defaults: Vec<usize> = choices
        .iter()
        .enumerate()
        .filter(|(_, c)| current.iter().any(|m| m.id == c.0.id))
        .map(|(i, _)| i)
        .collect();
    ui::page(&crumbs);
    let picked = MultiSelect::new(
        &format!("Members of {} (space to tick, type to search):", group.name),
        choices,
    )
    .with_default(&defaults)
    .with_page_size(20)
    .prompt()?;

    let new_ids: Vec<u64> = picked.iter().map(|c| c.0.id).collect();
    let added: Vec<&str> = picked
        .iter()
        .filter(|c| !current.iter().any(|m| m.id == c.0.id))
        .map(|c| c.0.name.as_str())
        .collect();
    let removed: Vec<&str> = current
        .iter()
        .filter(|m| !new_ids.contains(&m.id))
        .map(|m| m.name.as_str())
        .collect();
    if added.is_empty() && removed.is_empty() {
        ui::say("No changes");
        return Ok(false);
    }
    if new_ids.is_empty() {
        return Err(anyhow!(
            "A group needs at least one member (to leave it yourself, use Leave)"
        ));
    }
    if let Some(max) = group.max_membership {
        if new_ids.len() as u64 > max {
            return Err(anyhow!(
                "{} can have at most {} members, you picked {}",
                group.name,
                max,
                new_ids.len()
            ));
        }
    }
    ui::page(&crumbs);
    if !added.is_empty() {
        println!("  Add:    {}", added.join(", "));
    }
    if !removed.is_empty() {
        println!("  Remove: {}", removed.join(", "));
    }
    if !new_ids.contains(&state.me) {
        println!("  {}", "This removes you from the group.".yellow());
    }
    if !Confirm::new("Save these changes?")
        .with_default(true)
        .prompt()?
    {
        return Ok(false);
    }
    // members[] is the complete new member list: Canvas removes everyone
    // not in it and adds the rest.
    let form: Vec<(&str, String)> = new_ids
        .iter()
        .map(|id| ("members[]", id.to_string()))
        .collect();
    let _: Group = canvas
        .put(&format!("/api/v1/groups/{}", group.id), &form)
        .await?;
    ui::say(format!("✓ Saved the members of {}", group.name));
    Ok(true)
}

/// Start a student group (only if the course allows students to make
/// groups), with you in it.
async fn create_group(
    canvas: &Canvas,
    course: &Course,
    state: &State,
) -> Result<bool, anyhow::Error> {
    // Canvas files students' own groups under the course's
    // student-organized group set, whichever set the request names; it
    // needs some set of this course in the address.
    let category = state
        .categories
        .values()
        .find(|c| c.role.as_deref() == Some("student_organized"))
        .map(|c| c.id)
        .or_else(|| state.groups.iter().find_map(|g| g.group_category_id))
        .or_else(|| state.categories.keys().next().copied())
        .ok_or_else(|| {
            anyhow!(
                "Canvas shows no group sets in {}, so a group can't be started from here. \
                 Try Canvas' People → Groups page in your browser.",
                course.name
            )
        })?;

    ui::page(&[&course.name, "Groups", "New group"]);
    let name = Text::new("Name of the new group:").prompt()?;
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Ok(false);
    }
    const OPEN: &str = "Anyone in the course can join";
    const REQUEST: &str = "People ask to join, members accept";
    const INVITE: &str = "Only people you add";
    let join_level = match Select::new("Who can join?", vec![OPEN, REQUEST, INVITE]).prompt()? {
        OPEN => "parent_context_auto_join",
        REQUEST => "parent_context_request",
        _ => "invitation_only",
    };

    let group: Group = canvas
        .post(
            &format!("/api/v1/group_categories/{}/groups", category),
            &[
                ("name", name.clone()),
                ("join_level", join_level.to_owned()),
            ],
        )
        .await
        .map_err(|e| e.context("Canvas didn't let you start a group in this course"))?;
    if group.course_id.is_some_and(|id| id != course.id) {
        return Err(anyhow!("Canvas made the group in another course"));
    }

    // Make sure you're in it.
    let members = members(canvas, &group).await.unwrap_or_default();
    if !members.iter().any(|m| m.id == state.me) {
        let _: Membership = canvas
            .post(
                &format!("/api/v1/groups/{}/memberships", group.id),
                &[("user_id", "self".to_owned())],
            )
            .await?;
    }
    ui::say(format!("✓ Started {}", group.name));

    ui::page(&[&course.name, "Groups", &group.name]);
    if Confirm::new("Add members now?")
        .with_default(true)
        .prompt()?
    {
        let mut new_state = State::load(canvas, course).await?;
        if !new_state.groups.iter().any(|g| g.id == group.id) {
            new_state.groups.push(group.clone());
            new_state.mine.push(group.id);
        }
        manage_members(canvas, course, &new_state, &group).await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut names = vec!["Group 10", "Group 2", "Group 1", "Alpha"];
        names.sort_by_key(|n| natural_key(n));
        assert_eq!(names, ["Alpha", "Group 1", "Group 2", "Group 10"]);
    }
}
