use std::{
    collections::HashMap,
    fmt::Display,
    path::{Path, PathBuf},
};

use crate::Config;
use anyhow::{anyhow, Context};
use canvas_cli::ui::{Confirm, Select};
use canvas_cli::{browse, ui, with_spinner, Canvas, Course, DateTime};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use regex::Regex;
use reqwest::{multipart::Form, Client};
use serde_derive::Deserialize;

#[derive(Debug)]
struct Assignment {
    id: u64,
    name: String,
    due_at: Option<DateTime>,
    is_graded: bool,
}

impl Display for Assignment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name)?;
        if let Some(due) = self.due_at {
            write!(
                f,
                "  (due {})",
                due.with_timezone(&chrono::Local)
                    .format("%a %Y-%m-%d %H:%M")
            )?;
        }
        if self.is_graded {
            write!(f, " ✓")?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Debug)]
struct AssignmentResponse {
    id: u64,
    name: String,
    due_at: Option<DateTime>,
    #[serde(default)]
    locked_for_user: bool,
    #[serde(default)]
    graded_submissions_exist: bool,
    #[serde(default)]
    submission_types: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct UploadBucket {
    upload_url: String,
    upload_params: HashMap<String, String>,
}

#[derive(Deserialize, Debug)]
struct UploadResponse {
    id: u64,
    display_name: Option<String>,
}

#[derive(clap::Parser, Debug)]
/// Submit files to an assignment
pub struct SubmitCommand {
    /// File(s) [default: pick them in a file browser]
    files: Vec<PathBuf>,

    /// Canvas URL to parse
    #[clap(long, short)]
    url: Option<String>,

    /// Canvas course ID
    #[clap(long, short)]
    course: Option<u64>,

    /// Canvas assignment ID
    #[clap(long, short)]
    assignment: Option<u64>,
}

impl SubmitCommand {
    pub async fn action(&self, cfg: &Config) -> Result<(), anyhow::Error> {
        let mut canvas = crate::canvas(cfg)?;

        // Check all files exist before doing anything over the network.
        check_files(&self.files)?;

        let mut course_id = self.course;
        let mut assignment_id = self.assignment;
        let canvas_assignment_url = std::env::var("CANVAS_URL").ok().or(self.url.clone());
        if let Some(canvas_assignment_url) = canvas_assignment_url {
            let regex =
                Regex::new(r#"(https?://[^/]+)/courses/(\d+)(?:/assignments/(\d+))?"#).unwrap();
            let captures = regex.captures(&canvas_assignment_url).ok_or_else(|| {
                anyhow!("{} isn't a Canvas course address", canvas_assignment_url)
            })?;
            canvas.base_url = captures[1].to_string();
            course_id = Some(captures[2].parse()?);
            if let Some(a_id) = captures.get(3) {
                assignment_id = Some(a_id.as_str().parse()?);
            }
        }
        if let Ok(env_canvas_course_id) = std::env::var("CANVAS_COURSE_ID") {
            course_id = Some(env_canvas_course_id.parse()?);
        }
        if let Ok(env_canvas_assignment_id) = std::env::var("CANVAS_ASSIGNMENT_ID") {
            assignment_id = Some(env_canvas_assignment_id.parse()?);
        }

        let course = Course::fetch(course_id, &canvas).await?;
        run(&canvas, &course, assignment_id, self.files.clone()).await
    }
}

fn check_files(files: &[PathBuf]) -> Result<(), anyhow::Error> {
    for file in files {
        let metadata = std::fs::metadata(file).map_err(|e| anyhow!("{}: {}", e, file.display()))?;
        if !metadata.is_file() {
            return Err(anyhow!("{} is not a file", file.display()));
        }
    }
    Ok(())
}

/// Pick an assignment (unless given) and files (unless given), upload the
/// files and submit them.
pub async fn run(
    canvas: &Canvas,
    course: &Course,
    assignment_id: Option<u64>,
    mut files: Vec<PathBuf>,
) -> Result<(), anyhow::Error> {
    let _web = ui::web(format!("/courses/{}/assignments", course.id));
    ui::page(&[&course.name, "Assignments"]);
    let assignment = if let Some(assignment_id) = assignment_id {
        let a = with_spinner(
            "Getting the assignment",
            canvas.get::<AssignmentResponse>(&format!(
                "/api/v1/courses/{}/assignments/{}",
                course.id, assignment_id
            )),
        )
        .await?;
        let assignment = Assignment {
            name: a.name,
            id: a.id,
            due_at: a.due_at,
            is_graded: a.graded_submissions_exist,
        };
        if !ui::active() {
            println!("✓ Found {assignment}");
        }
        assignment
    } else {
        let mut assignments: Vec<Assignment> = with_spinner(
            "Getting the assignments",
            canvas.get_all::<AssignmentResponse>(&format!(
                "/api/v1/courses/{}/assignments",
                course.id
            )),
        )
        .await?
        .into_iter()
        .filter(|a| !a.locked_for_user && a.submission_types.iter().any(|t| t == "online_upload"))
        .map(|a| Assignment {
            name: a.name,
            id: a.id,
            due_at: a.due_at,
            is_graded: a.graded_submissions_exist,
        })
        .collect();
        if assignments.is_empty() {
            return Err(anyhow!(
                "This course has no open assignments you can upload files to"
            ));
        }
        assignments.sort_by(|a, b| a.is_graded.cmp(&b.is_graded).then(a.due_at.cmp(&b.due_at)));
        Select::new("Which assignment?", assignments)
            .with_page_size(15)
            .prompt()?
    };

    let _assignment_web = ui::web(format!(
        "/courses/{}/assignments/{}",
        course.id, assignment.id
    ));
    if files.is_empty() {
        let start = std::env::current_dir()?;

        let picked = browse::pick(
            &mut browse::LocalFiles { show_hidden: false },
            browse::LocalFiles::chain(&start),
            browse::Options {
                title: "Files to submit:",
                action: "submit",
                folders_selectable: false,
            },
        )?;
        files = picked.into_iter().map(|p| p.key).collect();
        if files.is_empty() {
            ui::say("No files selected");
            return Ok(());
        }
        ui::page(&[&course.name, "Assignments", &assignment.name, "Submit"]);
        println!("Files to submit:");
        for file in &files {
            println!("  {}", file.display());
        }
        if !Confirm::new(&format!("Submit these to {}?", assignment.name))
            .with_default(true)
            .prompt()?
        {
            return Ok(());
        }
    }
    check_files(&files)?;

    ui::page(&[&course.name, "Assignments", &assignment.name, "Submit"]);
    let multi_progress = MultiProgress::new();
    let uploads = files
        .iter()
        .map(|path| upload_file(canvas, course, &assignment, path, &multi_progress));
    let uploaded = futures::future::join_all(uploads)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let mut params: Vec<(&'static str, String)> = uploaded
        .into_iter()
        .map(|f| ("submission[file_ids][]", f.id.to_string()))
        .collect();
    params.push(("submission[submission_type]", "online_upload".to_string()));
    canvas
        .send(
            canvas
                .client()
                .post(canvas.url(&format!(
                    "/api/v1/courses/{}/assignments/{}/submissions",
                    course.id, assignment.id
                )))
                .form(&params),
        )
        .await
        .context("Canvas didn't accept the submission")?;

    ui::say(format!(
        "✓ Submitted {} file{} to {} 🎉",
        files.len(),
        if files.len() > 1 { "s" } else { "" },
        assignment.name
    ));

    Ok(())
}

async fn upload_file(
    canvas: &Canvas,
    course: &Course,
    assignment: &Assignment,
    path: &Path,
    multi_progress: &MultiProgress,
) -> Result<UploadResponse, anyhow::Error> {
    let metadata = std::fs::metadata(path)?;
    let basename = path
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?
        .to_string_lossy()
        .into_owned();

    let spinner = multi_progress.add(ProgressBar::new_spinner());
    spinner.enable_steady_tick(std::time::Duration::from_millis(100));
    spinner.set_message(format!("Uploading {}", path.display()));

    let result = async {
        // 1. Ask Canvas where to upload.
        let upload_bucket: UploadBucket = canvas
            .post(
                &format!(
                    "/api/v1/courses/{}/assignments/{}/submissions/self/files",
                    course.id, assignment.id
                ),
                &[
                    ("name", basename.clone()),
                    ("size", metadata.len().to_string()),
                ],
            )
            .await?;

        // 2. Upload there (file storage, not Canvas: no token).
        let response = Client::builder()
            .user_agent(canvas_cli::user_agent())
            .redirect(reqwest::redirect::Policy::none())
            .build()?
            .post(upload_bucket.upload_url)
            .multipart(
                upload_bucket
                    .upload_params
                    .into_iter()
                    .fold(Form::new(), |form, (k, v)| form.text(k, v))
                    .file("file", path)
                    .await?,
            )
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() && !status.is_redirection() {
            return Err(canvas_cli::api_error(response).await);
        }

        // 3. Confirm the upload with Canvas (if the storage asks for it).
        match response.headers().get(reqwest::header::LOCATION) {
            Some(location) => {
                let location = location.to_str()?.to_owned();
                let response = canvas
                    .send(
                        canvas
                            .client()
                            .post(location)
                            .header(reqwest::header::CONTENT_LENGTH, 0),
                    )
                    .await?;
                Ok(response.json::<UploadResponse>().await?)
            }
            None => Ok(response.json::<UploadResponse>().await?),
        }
    }
    .await;

    match &result {
        Ok(upload) => {
            spinner.set_style(ProgressStyle::with_template("✓ {wide_msg}").unwrap());
            spinner.finish_with_message(match &upload.display_name {
                Some(name) => format!("Uploaded {} as {}", path.display(), name),
                None => format!("Uploaded {}", path.display()),
            });
        }
        Err(e) => {
            spinner.set_style(ProgressStyle::with_template("✗ {wide_msg}").unwrap());
            spinner.finish_with_message(format!("{}: {:#}", path.display(), e));
        }
    }
    result
}
