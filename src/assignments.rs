//! A course's assignments: when they're due, whether you handed them in,
//! your grade, and Turnitin (similarity) reports where the course shows
//! them to you.
//!
//! Canvas has two kinds of Turnitin reports:
//! - the older plagiarism integrations (Turnitin's own, or LTI 2
//!   "originality reports"): in the submission's `turnitin_data` (REST),
//!   with a `view_report_url` page in Canvas;
//! - the newer LTI 1.3 "asset processors": only in GraphQL
//!   (`ltiAssetReportsConnection`), with a `launchUrlPath`.
//!
//! Reports open in your browser, signed in with a one-time link.

use std::fmt::Display;

use crate::{submit, Config};
use anyhow::anyhow;
use canvas_cli::ui::Select;
use canvas_cli::{html_to_text, ui, with_spinner, Canvas, Course, DateTime};
use colored::Colorize;
use serde_derive::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct Assignment {
    id: u64,
    name: String,
    description: Option<String>,
    due_at: Option<DateTime>,
    points_possible: Option<f64>,
    html_url: Option<String>,
    #[serde(default)]
    submission_types: Vec<String>,
    #[serde(default)]
    locked_for_user: bool,
    #[serde(default)]
    turnitin_enabled: bool,
    turnitin_settings: Option<TurnitinSettings>,
    submission: Option<Submission>,
}

#[derive(Deserialize, Debug, Clone)]
struct TurnitinSettings {
    originality_report_visibility: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct Submission {
    user_id: Option<u64>,
    workflow_state: Option<String>,
    submitted_at: Option<DateTime>,
    score: Option<f64>,
    grade: Option<String>,
    #[serde(default)]
    late: bool,
    #[serde(default)]
    missing: bool,
    #[serde(default)]
    excused: Option<bool>,
    #[serde(default)]
    attachments: Vec<Attachment>,
    /// Per submitted file ("attachment_<id>") or text ("submission_<id>").
    turnitin_data: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize, Debug, Clone)]
struct Attachment {
    id: u64,
    display_name: Option<String>,
}

/// One similarity report.
#[derive(Debug, Clone, PartialEq)]
struct Report {
    /// What it's about: the file name, or "your text".
    about: String,
    /// The similarity score in percent.
    score: Option<f64>,
    /// "scored", "pending", "error", "Processed", ...
    status: Option<String>,
    error: Option<String>,
    /// A Canvas page (path) that shows the report.
    url: Option<String>,
    /// From the newer reports: their own summary ("12%", "Low risk").
    summary: Option<String>,
}

impl Report {
    /// Whether there's something to look at yet.
    fn ready(&self) -> bool {
        self.score.is_some()
            || self.summary.is_some()
            || matches!(
                self.status
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("scored" | "processed")
            )
    }

    fn short(&self) -> String {
        if let Some(score) = self.score {
            return format!("{}% similar", format_score(score));
        }
        if let Some(summary) = &self.summary {
            return summary.clone();
        }
        match self
            .status
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("pending" | "processing" | "pendingmanual" | "notready") => {
                "being checked".to_owned()
            }
            Some("error" | "failed") => "check failed".to_owned(),
            Some("notprocessed") => "not checked".to_owned(),
            _ => "no score yet".to_owned(),
        }
    }
}

pub(crate) fn format_score(score: f64) -> String {
    if score.fract() == 0.0 {
        format!("{}", score as i64)
    } else {
        format!("{:.1}", score)
    }
}

/// The reports in a submission's `turnitin_data`.
fn reports_from(submission: &Submission, course_id: u64, assignment_id: u64) -> Vec<Report> {
    let Some(data) = &submission.turnitin_data else {
        return Vec::new();
    };
    let mut reports: Vec<Report> = data
        .iter()
        .filter(|(key, _)| key.starts_with("attachment_") || key.starts_with("submission_"))
        .filter_map(|(key, value)| {
            let value = value.as_object()?;
            let text = |name: &str| {
                value
                    .get(name)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            let about = match key.strip_prefix("attachment_") {
                Some(id) => submission
                    .attachments
                    .iter()
                    .find(|a| a.id.to_string() == id)
                    .and_then(|a| a.display_name.clone())
                    .unwrap_or_else(|| format!("file {}", id)),
                None => "your text".to_owned(),
            };
            Some(Report {
                about,
                score: value.get("similarity_score").and_then(|v| v.as_f64()),
                status: text("status"),
                error: text("error_message").or_else(|| text("public_error_message")),
                // view_report_url: Canvas' page for it (newer Canvas);
                // report_url: the LTI 2 launch; else Turnitin's old page.
                url: text("view_report_url")
                    .or_else(|| text("report_url"))
                    .or_else(|| {
                        submission.user_id.map(|user| {
                            format!(
                                "/courses/{}/assignments/{}/submissions/{}/turnitin/{}",
                                course_id, assignment_id, user, key
                            )
                        })
                    }),
                summary: None,
            })
        })
        .collect();
    reports.sort_by(|a, b| a.about.cmp(&b.about));
    reports
}

/// The newer (LTI 1.3 asset processor) reports, from GraphQL. None if
/// Canvas doesn't have them (older Canvas, feature off).
async fn asset_reports(canvas: &Canvas, assignment_id: u64) -> Option<Vec<Report>> {
    const QUERY: &str = r#"
        query AssetReports($id: ID!) {
          assignment(id: $id) {
            submissionsConnection {
              nodes {
                ltiAssetReportsConnection(latest: true) {
                  nodes {
                    title
                    result
                    resultTruncated
                    indicationAlt
                    processingProgress
                    errorCode
                    comment
                    launchUrlPath
                    asset { attachmentName }
                  }
                }
              }
            }
          }
        }"#;
    let data = canvas
        .graphql(
            QUERY,
            serde_json::json!({ "id": assignment_id.to_string() }),
        )
        .await
        .ok()?;
    let submissions = data
        .pointer("/assignment/submissionsConnection/nodes")?
        .as_array()?;
    let text = |v: &serde_json::Value, name: &str| {
        v.get(name)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let mut reports = Vec::new();
    for submission in submissions {
        let Some(nodes) = submission
            .pointer("/ltiAssetReportsConnection/nodes")
            .and_then(|n| n.as_array())
        else {
            continue;
        };
        for node in nodes {
            let title = text(node, "title");
            let file = node
                .pointer("/asset/attachmentName")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let about = match (file, &title) {
                (Some(file), Some(title)) => format!("{} ({})", file, title),
                (Some(file), None) => file,
                (None, Some(title)) => title.clone(),
                (None, None) => "your submission".to_owned(),
            };
            let summary = text(node, "result")
                .or_else(|| text(node, "resultTruncated"))
                .or_else(|| text(node, "indicationAlt"));
            reports.push(Report {
                about,
                score: None,
                status: text(node, "processingProgress"),
                error: text(node, "errorCode").or_else(|| text(node, "comment")),
                url: text(node, "launchUrlPath"),
                summary,
            });
        }
    }
    Some(reports)
}

impl Assignment {
    /// "submitted", "missing", "graded 8/10", ...
    fn status(&self) -> String {
        let Some(s) = &self.submission else {
            return if self
                .submission_types
                .iter()
                .any(|t| t == "none" || t == "not_graded")
            {
                String::new()
            } else {
                "not submitted".to_owned()
            };
        };
        if s.excused == Some(true) {
            return "excused".to_owned();
        }
        let mut parts = Vec::new();
        if let Some(score) = s
            .score
            .filter(|_| s.workflow_state.as_deref() == Some("graded"))
        {
            parts.push(match self.points_possible {
                Some(points) if points > 0.0 => {
                    format!("graded {}/{}", format_score(score), format_score(points))
                }
                _ => format!(
                    "graded {}",
                    s.grade.clone().unwrap_or_else(|| format_score(score))
                ),
            });
        } else if s.submitted_at.is_some() {
            parts.push("submitted".to_owned());
        } else if s.missing {
            parts.push("missing".to_owned());
        } else if !self
            .submission_types
            .iter()
            .any(|t| t == "none" || t == "not_graded" || t == "on_paper")
        {
            parts.push("not submitted".to_owned());
        }
        if s.late {
            parts.push("late".to_owned());
        }
        parts.join(", ")
    }

    fn uploads(&self) -> bool {
        !self.locked_for_user && self.submission_types.iter().any(|t| t == "online_upload")
    }
}

pub(crate) fn due(due_at: Option<DateTime>) -> String {
    match due_at {
        Some(due) => format!(
            "due {}",
            due.with_timezone(&chrono::Local)
                .format("%a %Y-%m-%d %H:%M")
        ),
        None => "no due date".to_owned(),
    }
}

/// One line in the list.
struct Row(Assignment, Vec<Report>);

impl Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let a = &self.0;
        let status = a.status();
        let status = match status.as_str() {
            s if s.starts_with("missing") => status.red(),
            s if s.starts_with("graded") || s.starts_with("submitted") => status.green(),
            _ => status.normal(),
        };
        write!(f, "{}  {}  {}", a.name, due(a.due_at).dimmed(), status)?;
        if !self.1.is_empty() {
            // The scores; "being checked" etc. only if there are none.
            let mut shown: Vec<String> = self
                .1
                .iter()
                .filter(|r| r.ready())
                .map(Report::short)
                .collect();
            if shown.is_empty() {
                shown.push(self.1[0].short());
            }
            write!(
                f,
                "  {}",
                format!("Turnitin: {}", shown.join(", ")).yellow()
            )?;
        }
        Ok(())
    }
}

#[derive(clap::Parser, Debug)]
/// See a course's assignments, your grades and Turnitin reports
pub struct AssignmentsCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print the list instead of browsing it
    #[clap(long, short)]
    list: bool,
}

impl AssignmentsCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(&canvas, &course, self.list).await
    }
}

async fn fetch(canvas: &Canvas, course: &Course) -> Result<Vec<Assignment>, anyhow::Error> {
    let mut assignments: Vec<Assignment> = canvas
        .get_all(format!(
            "/api/v1/courses/{}/assignments?include[]=submission&order_by=due_at",
            course.id
        ))
        .await?;
    // By due date, the ones without one last.
    assignments.sort_by_key(|a| (a.due_at.is_none(), a.due_at));
    Ok(assignments)
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    let crumbs = [course.name.as_str(), "Assignments"];
    let _web = ui::web(format!("/courses/{}/assignments", course.id));
    ui::page(&crumbs);
    let assignments = with_spinner("Getting the assignments", fetch(canvas, course)).await?;
    if assignments.is_empty() {
        ui::say("No assignments in this course");
        return Ok(());
    }
    let mut rows: Vec<Row> = assignments
        .into_iter()
        .map(|a| {
            let reports = a
                .submission
                .as_ref()
                .map(|s| reports_from(s, course.id, a.id))
                .unwrap_or_default();
            Row(a, reports)
        })
        .collect();

    if list {
        for row in &rows {
            println!("{}", row);
        }
        return Ok(());
    }

    // Start at the first one that's still to come.
    let now = chrono::Utc::now();
    let mut cursor = rows
        .iter()
        .position(|r| r.0.due_at.is_some_and(|d| d > now))
        .unwrap_or(0);
    loop {
        ui::page(&crumbs);
        let with_reports = rows.iter().filter(|r| !r.1.is_empty()).count();
        let title = if with_reports > 0 {
            format!(
                "{} assignments, {} with a Turnitin report, type to search:",
                rows.len(),
                with_reports
            )
        } else {
            format!("{} assignments, type to search:", rows.len())
        };
        let Some(choice) = Select::new(&title, rows.iter().collect())
            .with_page_size(20)
            .with_starting_cursor(cursor)
            .prompt_skippable()?
        else {
            return Ok(());
        };
        cursor = rows
            .iter()
            .position(|r| std::ptr::eq(r, choice))
            .unwrap_or(0);
        let assignment = choice.0.clone();
        match assignment_page(canvas, course, &assignment).await {
            // Handed something in: show the new state.
            Ok(true) => {
                if let Ok(fresh) = fetch(canvas, course).await {
                    rows = fresh
                        .into_iter()
                        .map(|a| {
                            let reports = a
                                .submission
                                .as_ref()
                                .map(|s| reports_from(s, course.id, a.id))
                                .unwrap_or_default();
                            Row(a, reports)
                        })
                        .collect();
                    cursor = cursor.min(rows.len().saturating_sub(1));
                }
            }
            Ok(false) => {}
            Err(e) if canvas_cli::is_cancel(&e) => {}
            Err(e) if canvas_cli::is_interrupt(&e) => return Err(e),
            Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
        }
    }
}

/// When the course shows Turnitin reports to students, from its settings.
fn visibility_note(assignment: &Assignment) -> Option<&'static str> {
    if !assignment.turnitin_enabled {
        return None;
    }
    Some(
        match assignment
            .turnitin_settings
            .as_ref()
            .and_then(|s| s.originality_report_visibility.as_deref())
        {
            Some("after_grading") => "Turnitin is on; your report shows here once it's graded.",
            Some("after_due_date") => "Turnitin is on; your report shows here after the due date.",
            Some("never") => "Turnitin is on, but this course doesn't show you the report.",
            _ => "Turnitin is on; your report shows here once Turnitin has checked it.",
        },
    )
}

/// An assignment's page: details, Turnitin reports, and what you can do.
/// True if you handed something in.
async fn assignment_page(
    canvas: &Canvas,
    course: &Course,
    assignment: &Assignment,
) -> Result<bool, anyhow::Error> {
    let crumbs = [
        course.name.as_str(),
        "Assignments",
        assignment.name.as_str(),
    ];
    let _web = ui::web(
        assignment
            .html_url
            .clone()
            .unwrap_or_else(|| format!("/courses/{}/assignments/{}", course.id, assignment.id)),
    );
    ui::page(&crumbs);
    // Your submission, fresh (with the reports, if you may see them),
    // and the newer kind of reports.
    let (submission, newer) = with_spinner("Getting your submission", async {
        futures::join!(
            canvas.get::<Submission>(format!(
                "/api/v1/courses/{}/assignments/{}/submissions/self",
                course.id, assignment.id
            )),
            asset_reports(canvas, assignment.id),
        )
    })
    .await;
    let submission = submission.ok().or_else(|| assignment.submission.clone());
    let mut reports = submission
        .as_ref()
        .map(|s| reports_from(s, course.id, assignment.id))
        .unwrap_or_default();
    reports.extend(newer.unwrap_or_default());
    let assignment = Assignment {
        submission: submission.clone(),
        ..assignment.clone()
    };

    let mut info = vec![due(assignment.due_at)];
    if let Some(points) = assignment.points_possible {
        info.push(format!("{} points", format_score(points)));
    }
    let status = assignment.status();
    if !status.is_empty() {
        let when = submission
            .as_ref()
            .and_then(|s| s.submitted_at)
            .map(|t| {
                format!(
                    " ({})",
                    t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
                )
            })
            .unwrap_or_default();
        info.push(format!("You: {}{}", status, when));
    }
    let files: Vec<&Attachment> = submission
        .as_ref()
        .map(|s| s.attachments.iter().collect())
        .unwrap_or_default();
    if !files.is_empty() {
        let names: Vec<&str> = files
            .iter()
            .map(|a| a.display_name.as_deref().unwrap_or("file"))
            .collect();
        info.push(format!("Handed in: {}", names.join(", ")));
    }
    info.push(String::new());
    if reports.is_empty() {
        if let Some(note) = visibility_note(&assignment) {
            info.push(format!("{}", note.dimmed()));
        }
    } else {
        info.push(format!("{}", "Turnitin".bold()));
        for report in &reports {
            let mut line = format!("  {}: {}", report.about, report.short());
            if let Some(error) = &report.error {
                line.push_str(&format!(" ({})", error));
            }
            info.push(line);
        }
    }

    const BACK: &str = "Back";
    const DESCRIPTION: &str = "Read the description";
    const SUBMIT: &str = "Submit files";
    const IN_BROWSER: &str = "Open in Canvas (browser)";
    let mut choices: Vec<String> = Vec::new();
    // The report choices first: they're what you came for.
    let mut report_choices = Vec::new();
    for report in reports.iter().filter(|r| r.url.is_some() && r.ready()) {
        let label = format!(
            "Open the Turnitin report: {} ({})",
            report.about,
            report.short()
        );
        report_choices.push((label.clone(), report.url.clone().unwrap()));
        choices.push(label);
    }
    let description = assignment
        .description
        .as_deref()
        .map(html_to_text)
        .filter(|d| !d.trim().is_empty());
    if description.is_some() {
        choices.push(DESCRIPTION.to_owned());
    }
    if assignment.uploads() {
        choices.push(SUBMIT.to_owned());
    }
    if assignment.html_url.is_some() {
        choices.push(IN_BROWSER.to_owned());
    }
    choices.push(BACK.to_owned());

    loop {
        ui::page(&crumbs);
        println!("{}", assignment.name.bold());
        for line in &info {
            println!("{}", line);
        }
        println!();
        let Some(choice) = Select::new("What now?", choices.clone()).prompt_skippable()? else {
            return Ok(false);
        };
        match choice.as_str() {
            BACK => return Ok(false),
            DESCRIPTION => {
                let mut crumbs = crumbs.to_vec();
                crumbs.push("Description");
                ui::view(
                    &crumbs,
                    &assignment.name,
                    &[due(assignment.due_at)],
                    description.as_deref().unwrap_or_default(),
                )?;
            }
            SUBMIT => {
                submit::run(canvas, course, Some(assignment.id), Vec::new()).await?;
                return Ok(true);
            }
            IN_BROWSER => {
                let url = assignment.html_url.clone().unwrap_or_default();
                canvas_cli::open_in_browser(canvas, &url).await?;
                ui::say(format!("✓ Opened {} in your browser", assignment.name));
            }
            label => {
                let Some((_, url)) = report_choices.iter().find(|(l, _)| l == label) else {
                    return Err(anyhow!("Unknown choice"));
                };
                canvas_cli::open_in_browser(canvas, url).await?;
                ui::say("✓ Opened the Turnitin report in your browser");
            }
        }
    }
}

/// One assignment's page (from Grades, Modules): by its ID.
pub async fn open(canvas: &Canvas, course: &Course, id: u64) -> Result<(), anyhow::Error> {
    let assignment: Assignment = with_spinner(
        "Getting the assignment",
        canvas.get(format!(
            "/api/v1/courses/{}/assignments/{}?include[]=submission",
            course.id, id
        )),
    )
    .await?;
    assignment_page(canvas, course, &assignment).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_turnitin_data() {
        let submission: Submission = serde_json::from_value(serde_json::json!({
            "user_id": 3,
            "workflow_state": "submitted",
            "submitted_at": "2026-11-01T10:00:00Z",
            "attachments": [{"id": 7, "display_name": "essay.pdf"}],
            "turnitin_data": {
                "attachment_7": {
                    "similarity_score": 12.5,
                    "state": "acceptable",
                    "status": "scored",
                    "view_report_url": "/courses/1/assignments/2/submissions/3/turnitin/attachment_7?attempt=1"
                },
                "submission_9": {"status": "pending"},
                "status": "error",
                "student_error": {"message": "x"},
                "last_processed_attempt": 1
            }
        }))
        .unwrap();
        let reports = reports_from(&submission, 1, 2);
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].about, "essay.pdf");
        assert_eq!(reports[0].short(), "12.5% similar");
        assert_eq!(
            reports[0].url.as_deref(),
            Some("/courses/1/assignments/2/submissions/3/turnitin/attachment_7?attempt=1")
        );
        assert_eq!(reports[1].about, "your text");
        assert_eq!(reports[1].short(), "being checked");
        assert_eq!(
            reports[1].url.as_deref(),
            Some("/courses/1/assignments/2/submissions/3/turnitin/submission_9")
        );
    }

    #[test]
    fn status_lines() {
        let a: Assignment = serde_json::from_value(serde_json::json!({
            "id": 1, "name": "A", "points_possible": 10.0,
            "submission_types": ["online_upload"],
            "submission": {"workflow_state": "graded", "score": 8.0, "submitted_at": "2026-11-01T10:00:00Z", "late": true}
        }))
        .unwrap();
        assert_eq!(a.status(), "graded 8/10, late");
        let b: Assignment = serde_json::from_value(serde_json::json!({
            "id": 2, "name": "B", "submission_types": ["online_upload"],
            "submission": {"workflow_state": "unsubmitted", "missing": true}
        }))
        .unwrap();
        assert_eq!(b.status(), "missing");
    }
}
