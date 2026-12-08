//! A course's grades: your total as Canvas computes it, and your scores
//! per assignment, by assignment group (Homework, Exams, ...) like
//! Canvas' Grades page.

use std::fmt::Display;

use crate::{
    assignments::{due, format_score},
    Config,
};
use canvas_cli::{ui, ui::Select, with_spinner, Canvas, Course, DateTime};
use colored::Colorize;
use serde_derive::Deserialize;

/// The course, with your total (include[]=total_scores).
#[derive(Deserialize, Debug, Default)]
struct CourseGrades {
    /// The course doesn't show students their total.
    #[serde(default)]
    hide_final_grades: bool,
    /// The total is weighted by assignment group.
    #[serde(default)]
    apply_assignment_group_weights: bool,
    #[serde(default)]
    enrollments: Vec<Enrollment>,
}

#[derive(Deserialize, Debug)]
struct Enrollment {
    computed_current_score: Option<f64>,
    computed_current_grade: Option<String>,
    computed_current_letter_grade: Option<String>,
    computed_final_score: Option<f64>,
    computed_final_grade: Option<String>,
}

#[derive(Deserialize, Debug)]
struct Group {
    name: String,
    group_weight: Option<f64>,
    rules: Option<Rules>,
    #[serde(default)]
    assignments: Vec<Graded>,
}

#[derive(Deserialize, Debug, Default)]
struct Rules {
    drop_lowest: Option<u64>,
    drop_highest: Option<u64>,
}

#[derive(Deserialize, Debug, Clone)]
struct Graded {
    id: u64,
    name: String,
    points_possible: Option<f64>,
    due_at: Option<DateTime>,
    grading_type: Option<String>,
    #[serde(default)]
    omit_from_final_grade: bool,
    submission: Option<Submission>,
}

#[derive(Deserialize, Debug, Clone)]
struct Submission {
    score: Option<f64>,
    grade: Option<String>,
    excused: Option<bool>,
    workflow_state: Option<String>,
    submitted_at: Option<DateTime>,
    #[serde(default)]
    late: bool,
    #[serde(default)]
    missing: bool,
}

impl Group {
    fn drops(&self) -> bool {
        self.rules
            .as_ref()
            .is_some_and(|r| r.drop_lowest.unwrap_or(0) > 0 || r.drop_highest.unwrap_or(0) > 0)
    }

    /// Your score in the group, in percent, the way Canvas computes the
    /// current one: graded work only, without excused work and work that
    /// doesn't count. None when nothing's graded yet, and for groups that
    /// drop scores (Canvas picks which; that isn't redone here).
    fn score(&self) -> Option<f64> {
        if self.drops() {
            return None;
        }
        let (mut got, mut possible) = (0.0, 0.0);
        for a in &self.assignments {
            let Some(s) = &a.submission else {
                continue;
            };
            if a.omit_from_final_grade
                || s.excused == Some(true)
                || s.workflow_state.as_deref() == Some("pending_review")
            {
                continue;
            }
            if let Some(score) = s.score {
                got += score;
                possible += a.points_possible.unwrap_or(0.0);
            }
        }
        (possible > 0.0).then(|| got / possible * 100.0)
    }
}

impl Graded {
    /// "8/10", "8/10 · B", "complete", ... or what's going on instead.
    fn result(&self) -> (String, Option<colored::Color>) {
        let Some(s) = &self.submission else {
            return (String::new(), None);
        };
        if s.excused == Some(true) {
            return ("excused".to_owned(), None);
        }
        if let Some(score) = s.score {
            let points = self.points_possible.filter(|p| *p > 0.0);
            let mut text = match points {
                Some(points) => format!("{}/{}", format_score(score), format_score(points)),
                None => format_score(score),
            };
            // Letter grades, pass/fail etc.: what Canvas shows too.
            if let Some(grade) = s
                .grade
                .as_deref()
                .filter(|_| !matches!(self.grading_type.as_deref(), Some("points") | None))
            {
                text.push_str(&format!(" · {}", grade));
            } else if let Some(points) = points {
                text.push_str(&format!(
                    "  {}%",
                    format_score(round1(score / points * 100.0))
                ));
            }
            return (text, Some(colored::Color::Green));
        }
        if let Some(grade) = &s.grade {
            return (grade.clone(), Some(colored::Color::Green));
        }
        if s.workflow_state.as_deref() == Some("pending_review") {
            return ("being graded".to_owned(), None);
        }
        if s.missing {
            return ("missing".to_owned(), Some(colored::Color::Red));
        }
        if s.submitted_at.is_some() || s.workflow_state.as_deref() == Some("submitted") {
            return ("handed in, not graded yet".to_owned(), None);
        }
        (String::new(), None)
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// "84.5%"
fn percent(x: f64) -> String {
    // Two decimals at most, like Canvas.
    let text = format!("{:.2}", x);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{}%", text)
}

/// One line on the page: a group's heading, or an assignment.
enum Row<'a> {
    Group(&'a Group, bool),
    Assignment(&'a Graded),
}

impl Display for Row<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Row::Group(group, weighted) => {
                write!(f, "{}", group.name.bold())?;
                if *weighted {
                    if let Some(weight) = group.group_weight {
                        write!(
                            f,
                            "{}",
                            format!("  {}% of the total", format_score(weight)).dimmed()
                        )?;
                    }
                }
                if let Some(score) = group.score() {
                    write!(f, "  {}", percent(score).bold())?;
                } else if group.drops() {
                    write!(
                        f,
                        "{}",
                        "  (drops scores: see Canvas for the total)".dimmed()
                    )?;
                }
                Ok(())
            }
            Row::Assignment(a) => {
                write!(f, "  {}", a.name)?;
                let (result, color) = a.result();
                match color {
                    Some(color) => write!(f, "  {}", result.color(color))?,
                    None if !result.is_empty() => write!(f, "  {}", result.dimmed())?,
                    None => write!(f, "  {}", due(a.due_at).dimmed())?,
                }
                if a.submission.as_ref().is_some_and(|s| s.late) {
                    write!(f, " {}", "late".yellow())?;
                }
                if a.omit_from_final_grade {
                    write!(f, " {}", "(doesn't count)".dimmed())?;
                }
                Ok(())
            }
        }
    }
}

#[derive(clap::Parser, Debug)]
/// See your grades in a course
pub struct GradesCommand {
    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Print them instead of browsing them
    #[clap(long, short)]
    list: bool,
}

impl GradesCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let canvas = crate::canvas(cfg)?;
        let course = Course::fetch(self.course, &canvas).await?;
        run(&canvas, &course, self.list).await
    }
}

/// "Total: 84.5% (B)", or why there's none.
fn total_line(course: &CourseGrades) -> String {
    let enrollment = course
        .enrollments
        .iter()
        .find(|e| e.computed_current_score.is_some() || e.computed_current_grade.is_some());
    let Some(e) = enrollment.filter(|_| !course.hide_final_grades) else {
        return format!("{}", "This course doesn't show you a total.".dimmed());
    };
    let grade = e
        .computed_current_grade
        .clone()
        .or(e.computed_current_letter_grade.clone());
    let mut line = format!("{} ", "Total:".bold());
    match (e.computed_current_score, &grade) {
        (Some(score), Some(grade)) => line.push_str(&format!("{} ({})", percent(score), grade)),
        (Some(score), None) => line.push_str(&percent(score)),
        (None, Some(grade)) => line.push_str(grade),
        (None, None) => line.push('–'),
    }
    line = line.bold().to_string();
    // With ungraded work counted as 0, if that's different.
    if let Some(final_score) = e
        .computed_final_score
        .filter(|f| Some(*f) != e.computed_current_score)
    {
        let mut extra = format!(
            "counting work that isn't graded yet as 0: {}",
            percent(final_score)
        );
        if let Some(grade) = &e.computed_final_grade {
            extra.push_str(&format!(" ({})", grade));
        }
        line.push_str(&format!("   {}", extra.dimmed()));
    }
    line
}

pub async fn run(canvas: &Canvas, course: &Course, list: bool) -> Result<(), anyhow::Error> {
    let _session = if list {
        None
    } else {
        Some(ui::Session::start()?)
    };
    let _web = ui::web(format!("/courses/{}/grades", course.id));
    let crumbs = [course.name.as_str(), "Grades"];
    ui::page(&crumbs);
    let (info, groups) = with_spinner("Getting your grades", async {
        futures::join!(
            canvas.get::<CourseGrades>(format!(
                "/api/v1/courses/{}?include[]=total_scores",
                course.id
            )),
            canvas.get_all::<Group>(format!(
                "/api/v1/courses/{}/assignment_groups?include[]=assignments&include[]=submission\
                 &exclude_response_fields[]=description&exclude_response_fields[]=rubric",
                course.id
            )),
        )
    })
    .await;
    let groups = groups?;
    // Without the total, the scores are still worth showing.
    let info = info.unwrap_or_default();
    let weighted = info.apply_assignment_group_weights;
    let mut header = vec![total_line(&info)];
    if weighted {
        header.push(format!(
            "{}",
            "The total is weighted by assignment group.".dimmed()
        ));
    }

    let mut rows: Vec<Row> = Vec::new();
    for group in &groups {
        if group.assignments.is_empty() {
            continue;
        }
        rows.push(Row::Group(group, weighted));
        rows.extend(group.assignments.iter().map(Row::Assignment));
    }

    if list {
        println!("{}", course.name.bold());
        for line in &header {
            println!("{}", line);
        }
        for row in &rows {
            if matches!(row, Row::Group(..)) {
                println!();
            }
            println!("{}", row);
        }
        return Ok(());
    }

    if rows.is_empty() {
        ui::say(format!("No assignments in {}", course.name));
        return Ok(());
    }
    let mut cursor = 0;
    loop {
        ui::page(&crumbs);
        for line in &header {
            println!("{}", line);
        }
        println!();
        let lines: Vec<canvas_cli::Numbered<&Row>> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| canvas_cli::Numbered(i, row))
            .collect();
        let Some(line) = Select::new("Enter opens an assignment, type to search:", lines)
            .with_page_size(20)
            .with_starting_cursor(cursor)
            .prompt_skippable()?
        else {
            return Ok(());
        };
        cursor = line.0;
        let Row::Assignment(a) = rows[cursor] else {
            continue;
        };
        match crate::assignments::open(canvas, course, a.id).await {
            Ok(()) => {}
            Err(e) if canvas_cli::is_cancel(&e) => {}
            Err(e) if canvas_cli::is_interrupt(&e) => return Err(e),
            Err(e) => ui::say(format!("{} {:#}", "✗".red(), e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(json: serde_json::Value) -> Group {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn group_scores_like_canvas() {
        let g = group(serde_json::json!({
            "name": "Homework", "group_weight": 40.0, "rules": {},
            "assignments": [
                {"id": 1, "name": "A", "points_possible": 10.0,
                 "submission": {"score": 8.0, "workflow_state": "graded"}},
                {"id": 2, "name": "B", "points_possible": 10.0,
                 "submission": {"score": null, "workflow_state": "unsubmitted"}},
                {"id": 3, "name": "C", "points_possible": 10.0,
                 "submission": {"score": 0.0, "excused": true, "workflow_state": "graded"}},
                {"id": 4, "name": "D", "points_possible": 10.0, "omit_from_final_grade": true,
                 "submission": {"score": 1.0, "workflow_state": "graded"}},
                {"id": 5, "name": "E", "points_possible": 30.0,
                 "submission": {"score": 5.0, "workflow_state": "pending_review"}},
                {"id": 6, "name": "F", "points_possible": 10.0,
                 "submission": {"score": 10.0, "workflow_state": "graded"}}
            ]
        }));
        // (8 + 10) / (10 + 10)
        assert_eq!(g.score(), Some(90.0));

        let dropping = group(serde_json::json!({
            "name": "Quizzes", "rules": {"drop_lowest": 1}, "assignments": []
        }));
        assert_eq!(dropping.score(), None);
        let nothing = group(serde_json::json!({"name": "Exams", "rules": null}));
        assert_eq!(nothing.score(), None);
    }

    #[test]
    fn results() {
        let a: Graded = serde_json::from_value(serde_json::json!({
            "id": 1, "name": "A", "points_possible": 8.0, "grading_type": "points",
            "submission": {"score": 6.0, "grade": "6", "workflow_state": "graded"}
        }))
        .unwrap();
        assert_eq!(a.result().0, "6/8  75%");
        let b: Graded = serde_json::from_value(serde_json::json!({
            "id": 2, "name": "B", "points_possible": 10.0, "grading_type": "letter_grade",
            "submission": {"score": 9.0, "grade": "A-", "workflow_state": "graded"}
        }))
        .unwrap();
        assert_eq!(b.result().0, "9/10 · A-");
        let c: Graded = serde_json::from_value(serde_json::json!({
            "id": 3, "name": "C", "points_possible": 10.0,
            "submission": {"score": null, "missing": true, "workflow_state": "unsubmitted"}
        }))
        .unwrap();
        assert_eq!(c.result().0, "missing");
    }

    #[test]
    fn totals() {
        let course: CourseGrades = serde_json::from_value(serde_json::json!({
            "hide_final_grades": false,
            "enrollments": [{"type": "student", "computed_current_score": 84.456,
                             "computed_current_grade": "B", "computed_final_score": 60.0}]
        }))
        .unwrap();
        let line = total_line(&course);
        assert!(line.contains("84.46% (B)"), "{}", line);
        assert!(line.contains("60%"), "{}", line);
        let hidden: CourseGrades =
            serde_json::from_value(serde_json::json!({"hide_final_grades": true})).unwrap();
        assert!(total_line(&hidden).contains("doesn't show"));
    }
}
