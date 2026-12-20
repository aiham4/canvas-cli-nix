use anyhow::{anyhow, bail, Context};
use indicatif::ProgressStyle;
use inquire::{Password, PasswordDisplayMode, Select, Text};
use serde_derive::Deserialize;

use crate::{save_config, Config};

// The sign-in below is the one the Canvas Student Android app 8.12.0 does,
// as seen in its network traffic:
//   1. GET  https://sso.canvaslms.com/api/v1/mobile_verify.json
//           ?domain=<school>&user_agent=<UA>   → client_id, client_secret
//   2. browser: <school>/login/oauth2/auth?client_id&response_type=code
//           &mobile=1&purpose&code_challenge&code_challenge_method=S256
//           &redirect_uri=https://sso.canvaslms.com/canvas/login
//      → after login, redirect to https://sso.canvaslms.com/canvas/login?code=…
//   3. POST <school>/login/oauth2/token?no_verifiers=1 (form: client_id,
//           client_secret, code, redirect_uri, code_verifier, grant_type)
//      → access_token + refresh_token (no expires_in)
//   4. later: same endpoint with grant_type=refresh_token.

/// User-Agent of the Canvas Student Android app. Canvas only hands out the
/// mobile app's sign-in to a User-Agent it recognizes.
const MOBILE_USER_AGENT: &str = "candroid/8.12.0 (300)";

/// Where the mobile apps ask Canvas how to sign in to a school.
const MOBILE_VERIFY_URL: &str = "https://sso.canvaslms.com/api/v1/mobile_verify.json";

/// Where Canvas sends the browser after signing in, with ?code=… added.
/// The app catches it there; here you copy that address back.
const REDIRECT_URI: &str = "https://sso.canvaslms.com/canvas/login";

/// How long an access token lasts when Canvas doesn't say (it doesn't for
/// the mobile app): Canvas' tokens from a refresh-token sign-in last 1 hour.
const DEFAULT_TOKEN_LIFETIME_SECS: i64 = 60 * 60;

/// Get a new access token this long before the current one expires.
const REFRESH_MARGIN_SECS: i64 = 5 * 60;

/// PKCE (RFC 7636): a random secret (verifier) and its SHA-256 (challenge),
/// both base64url without padding. Like the app: 64 random bytes.
fn pkce_pair() -> Result<(String, String), anyhow::Error> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let mut secret = [0u8; 64];
    openssl::rand::rand_bytes(&mut secret)?;
    let verifier = URL_SAFE_NO_PAD.encode(secret);
    let challenge = pkce_challenge(&verifier);
    Ok((verifier, challenge))
}

/// The S256 code_challenge for a code_verifier.
fn pkce_challenge(verifier: &str) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    URL_SAFE_NO_PAD.encode(openssl::sha::sha256(verifier.as_bytes()))
}

/// When a token Canvas just gave out expires (Unix time, seconds).
fn expires_at(now: i64, expires_in: Option<f64>) -> i64 {
    match expires_in {
        Some(secs) => now + secs as i64,
        None => now + DEFAULT_TOKEN_LIFETIME_SECS,
    }
}

fn validate_url(input: &str) -> Result<String, String> {
    match url::Url::parse(input) {
        // No trailing "/": requests are made as "{url}/api/v1/...".
        Ok(url) => Ok(url.to_string().trim_end_matches('/').to_owned()),
        Err(parse_error) => Err(parse_error.to_string()),
    }
}

fn validate_access_token(token: &str) -> Result<String, String> {
    if token.trim().len() != token.len() {
        Err(String::from(
            "Token cannot have any leading or trailing whitespace",
        ))
    } else {
        Ok(token.to_owned())
    }
}

#[derive(clap::Parser, Debug)]
/// Authenticate with Canvas
pub struct AuthCommand {
    #[arg(short, long, value_parser = validate_url)]
    /// URL for Canvas Instance, https://your.instructure.com
    url: Option<String>,

    #[arg(short, long, value_parser = validate_access_token, conflicts_with = "browser")]
    /// Access token
    access_token: Option<String>,

    #[arg(short, long)]
    /// Sign in with your browser, like the Canvas mobile app does (no access token needed)
    browser: bool,

    #[arg(long)]
    /// With --browser: only print the sign-in address, don't open a browser
    no_open: bool,

    #[arg(long, conflicts_with = "no_open")]
    /// With --browser: use your default browser and paste the address you end on, instead of a sign-in window that closes by itself
    manual: bool,

    #[arg(long, value_name = "BROWSER", env = "CANVAS_BROWSER")]
    /// With --browser: the Chromium-based browser (name or path) for the sign-in window [default: the first of chromium, google-chrome, brave, edge, vivaldi found]
    browser_command: Option<String>,

    #[arg(long, value_name = "USER_AGENT")]
    /// With --browser: the Canvas Student app User-Agent to sign in as [default: "candroid/8.12.0 (300)"]
    mobile_user_agent: Option<String>,

    #[arg(long, value_name = "PATH", env = "CANVAS_REDIRECT_FILE")]
    /// With --browser --manual: watch this file for the final redirect address instead of prompting
    redirect_file: Option<std::path::PathBuf>,
}

#[derive(Deserialize, Debug)]
struct SelfResponse {
    name: String,
    pronouns: Option<String>,
}

/// Answer of mobile_verify.json: the mobile app's OAuth client for a school.
#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct MobileVerifyResponse {
    authorized: bool,
    result: i64,
    client_id: String,
    client_secret: String,
    base_url: String,
}

/// Answer of /login/oauth2/token.
#[derive(Deserialize, Debug)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    /// Seconds; absent if the token doesn't expire.
    expires_in: Option<f64>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct OAuthErrorResponse {
    error: Option<String>,
    error_description: Option<String>,
}

impl AuthCommand {
    /// As if `canvas-cli auth` was run without options: asks everything.
    pub fn interactive() -> AuthCommand {
        AuthCommand {
            url: None,
            access_token: None,
            browser: false,
            no_open: false,
            manual: false,
            browser_command: std::env::var("CANVAS_BROWSER").ok(),
            mobile_user_agent: None,
            redirect_file: std::env::var_os("CANVAS_REDIRECT_FILE").map(std::path::PathBuf::from),
        }
    }

    pub async fn action(self, cfg: &mut Config) -> Result<(), anyhow::Error> {
        let url = match self.url {
            Some(url) => Ok(url),
            None => Text::new("Canvas Instance URL:").prompt(),
        }?;

        const BROWSER: &str = "Sign in with my browser";
        const TOKEN: &str = "Paste an access token";
        let browser = if self.browser {
            true
        } else if self.access_token.is_some() {
            false
        } else {
            Select::new("How do you want to sign in?", vec![BROWSER, TOKEN]).prompt()? == BROWSER
        };

        if browser {
            let user_agent = self
                .mobile_user_agent
                .unwrap_or_else(|| MOBILE_USER_AGENT.to_owned());
            let opener = if self.no_open {
                Opener::PrintOnly
            } else if self.manual {
                Opener::Default
            } else {
                match find_chromium(self.browser_command.as_deref()) {
                    Some(browser) => Opener::Window(browser),
                    None => {
                        match &self.browser_command {
                            Some(name) => println!("✗ Can't find the browser {:?}.", name),
                            None => println!(
                                "(No Chromium-based browser found for a sign-in window that \
                                 closes by itself: using your default browser.)"
                            ),
                        }
                        Opener::Default
                    }
                }
            };
            return browser_sign_in(&url, user_agent, opener, self.redirect_file.as_deref(), cfg)
                .await;
        }

        let access_token = match self.access_token {
            Some(access_token) => Ok(access_token),
            None => Password::new("Access token:")
                .with_help_message(&format!(
                    "Generate an access token at {}/profile/settings",
                    url.trim_end_matches('/'),
                ))
                .with_display_mode(PasswordDisplayMode::Masked)
                .without_confirmation()
                .prompt(),
        }?;

        test_query(&url, &access_token, &canvas_cli::user_agent()).await?;

        cfg.url = Some(url);
        cfg.access_token = Some(access_token);
        // A token you made yourself: forget any earlier browser sign-in.
        cfg.refresh_token = None;
        cfg.client_id = None;
        cfg.client_secret = None;
        cfg.token_expires_at = None;
        cfg.user_agent = None;

        save_config(cfg)?;

        Ok(())
    }
}

/// Ask Canvas who the token belongs to, and say so.
async fn test_query(url: &str, access_token: &str, user_agent: &str) -> Result<(), anyhow::Error> {
    let client = reqwest::Client::builder()
        .user_agent(user_agent)
        .default_headers(
            std::iter::once((
                reqwest::header::AUTHORIZATION,
                reqwest::header::HeaderValue::from_str(&format!("Bearer {}", access_token))?,
            ))
            .collect(),
        )
        .build()?;

    let spinner = indicatif::ProgressBar::new_spinner();
    spinner.set_message("Test query with authentication");

    let spinner_clone = spinner.clone();
    let spinner_task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            spinner_clone.inc(1);
        }
    });

    let self_query = async {
        client
            .get(format!("{}/api/v1/users/self", url))
            .send()
            .await?
            .json::<SelfResponse>()
            .await
    }
    .await;
    spinner_task.abort();
    let self_query = match self_query {
        Ok(self_query) => self_query,
        Err(e) => {
            spinner.finish_and_clear();
            return Err(e.into());
        }
    };

    spinner.set_style(ProgressStyle::with_template("✓ {wide_msg}").unwrap());
    spinner.finish_with_message("Test query successful");
    println!("Authenticated as: ");
    match self_query.pronouns {
        Some(p) => println!("  {} ({})", self_query.name, p),
        None => println!("  {}", self_query.name),
    };
    Ok(())
}

/// "canvas.example.edu", "https://canvas.example.edu/" or any page on it
/// → "https://canvas.example.edu".
fn canvas_origin(input: &str) -> Result<url::Url, anyhow::Error> {
    let input = input.trim();
    let with_scheme = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{}", input)
    };
    let url = url::Url::parse(&with_scheme)
        .with_context(|| format!("{:?} is not a Canvas address", input))?;
    if url.host_str().is_none() || !matches!(url.scheme(), "https" | "http") {
        bail!("{:?} is not a Canvas address", input);
    }
    Ok(url::Url::parse(&url.origin().ascii_serialization())?)
}

/// The text of an error answer from /login/oauth2/token.
async fn oauth_error(response: reqwest::Response) -> anyhow::Error {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    match serde_json::from_str::<OAuthErrorResponse>(&body) {
        Ok(OAuthErrorResponse {
            error_description: Some(description),
            ..
        }) => anyhow!("Canvas said: {} ({})", description, status),
        Ok(OAuthErrorResponse {
            error: Some(error), ..
        }) => anyhow!("Canvas said: {} ({})", error, status),
        _ => anyhow!("Canvas answered {}", status),
    }
}

/// How to show the sign-in page.
enum Opener {
    /// A window of its own in this Chromium-based browser, watched and
    /// closed by canvas-cli.
    Window(std::path::PathBuf),
    /// The default browser; you paste the address you end on.
    Default,
    /// Only print the address; you paste the address you end on.
    PrintOnly,
}

/// Sign in like the Canvas mobile app: ask Canvas for the app's OAuth
/// client for this school, sign in with it in the browser, and keep the
/// refresh token so the sign-in lasts until you revoke it.
async fn browser_sign_in(
    url: &str,
    user_agent: String,
    opener: Opener,
    redirect_file: Option<&std::path::Path>,
    cfg: &mut Config,
) -> Result<(), anyhow::Error> {
    let typed = canvas_origin(url)?;
    let domain = match typed.port() {
        Some(port) => format!("{}:{}", typed.host_str().unwrap(), port),
        None => typed.host_str().unwrap().to_owned(),
    };

    let client = reqwest::Client::builder().user_agent(&user_agent).build()?;

    let verify = client
        .get(MOBILE_VERIFY_URL)
        .query(&[
            ("domain", domain.as_str()),
            ("user_agent", user_agent.as_str()),
        ])
        .send()
        .await?
        .error_for_status()
        .context("Canvas mobile sign-in lookup (mobile_verify) failed")?
        .json::<MobileVerifyResponse>()
        .await
        .context("Canvas mobile sign-in lookup (mobile_verify) gave an unexpected answer")?;

    if !verify.authorized
        || verify.result != 0
        || verify.client_id.is_empty()
        || verify.client_secret.is_empty()
    {
        match verify.result {
            2 => bail!(
                "{} doesn't allow signing in with the Canvas mobile apps. \
                 Use an access token instead: canvas-cli auth --access-token <token>",
                domain
            ),
            3 => bail!(
                "Canvas didn't accept the User-Agent {:?}. Pass the current Canvas \
                 Student app's with --mobile-user-agent \"candroid/<version> (<build>)\"",
                user_agent
            ),
            code => bail!(
                "Canvas won't let the mobile app sign in to {} (mobile_verify result {})",
                domain,
                code
            ),
        }
    }

    // The school's real Canvas address (may differ from the one typed).
    let base = if verify.base_url.trim().is_empty() {
        typed
    } else {
        canvas_origin(&verify.base_url)?
    };
    let base = base.as_str().trim_end_matches('/').to_owned();

    // PKCE: Canvas only accepts the code together with this verifier.
    let (code_verifier, code_challenge) = pkce_pair()?;

    let auth_url = url::Url::parse_with_params(
        &format!("{}/login/oauth2/auth", base),
        &[
            ("client_id", verify.client_id.as_str()),
            ("response_type", "code"),
            ("mobile", "1"),
            ("purpose", "canvas-cli"),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("redirect_uri", REDIRECT_URI),
        ],
    )?;

    // Best: a window of our own that closes by itself once signed in.
    let mut redirect = None;
    if let Opener::Window(browser) = &opener {
        println!(
            "Sign in to Canvas in the window that opens. It closes by itself when you're done."
        );
        match SignInWindow::open(browser, auth_url.as_str()) {
            Ok(mut window) => {
                let waited = canvas_cli::with_spinner(
                    "Waiting for you to sign in (close the window to paste the address instead)",
                    window.wait_for_redirect(),
                )
                .await;
                drop(window);
                match waited {
                    Ok(Some(address)) => match code_from_redirect(&address) {
                        Ok(code) => redirect = Some(code),
                        Err(e) => println!("✗ {}", e),
                    },
                    Ok(None) => println!("The window was closed before signing in finished."),
                    Err(e) => println!("✗ {:#}", e),
                }
            }
            Err(e) => println!("✗ {:#}", e),
        }
    }

    let code = match redirect {
        Some(code) => code,
        None => {
            println!("Sign in to Canvas in your browser:");
            println!();
            println!("  {}", auth_url);
            println!();
            if let Some(path) = redirect_file {
                // Ignore any leftover redirect from an earlier attempt.
                let _ = std::fs::remove_file(path);
                if matches!(opener, Opener::Default) && open_browser(auth_url.as_str()) {
                    println!(
                        "(Opening it in your browser. If nothing opens, copy the address above.)"
                    );
                }
                let address = canvas_cli::with_spinner(
                    "Waiting for you to sign in in your browser",
                    wait_for_redirect_file(path),
                )
                .await?;
                code_from_redirect(&address)?
            } else {
                if matches!(opener, Opener::Default) && open_browser(auth_url.as_str()) {
                    println!(
                        "(Opening it in your browser. If nothing opens, copy the address above.)"
                    );
                }
                println!(
                    "When you're signed in, the browser goes to an address that starts with\n\
                     {}?code=\n\
                     Whatever that page shows, its address is what's needed.",
                    REDIRECT_URI
                );
                loop {
                    let answer = Text::new("Paste that whole address:").prompt()?;
                    match code_from_redirect(&answer) {
                        Ok(code) => break code,
                        Err(e) => println!("✗ {}", e),
                    }
                }
            }
        }
    };

    let response = client
        .post(format!("{}/login/oauth2/token?no_verifiers=1", base))
        .form(&[
            ("client_id", verify.client_id.as_str()),
            ("client_secret", verify.client_secret.as_str()),
            ("code", code.as_str()),
            ("redirect_uri", REDIRECT_URI),
            ("code_verifier", code_verifier.as_str()),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(oauth_error(response)
            .await
            .context("Canvas didn't accept the sign-in (the code is single-use and expires quickly: run canvas-cli auth --browser again)"));
    }
    let token = response
        .json::<TokenResponse>()
        .await
        .context("Canvas sent an unexpected answer to the sign-in")?;

    test_query(&base, &token.access_token, &user_agent).await?;

    let now = chrono::Utc::now().timestamp();
    cfg.url = Some(base);
    cfg.token_expires_at = if token.refresh_token.is_some() || token.expires_in.is_some() {
        Some(expires_at(now, token.expires_in))
    } else {
        // Nothing to renew it with, and Canvas says it doesn't expire.
        None
    };
    cfg.access_token = Some(token.access_token);
    cfg.refresh_token = token.refresh_token;
    cfg.client_id = Some(verify.client_id);
    cfg.client_secret = Some(verify.client_secret);
    cfg.user_agent = Some(user_agent);

    save_config(cfg)?;
    println!("✓ Signed in. canvas-cli renews the sign-in by itself from now on.");

    Ok(())
}

/// Chromium-based browsers canvas-cli can open a sign-in window in and
/// watch (through its local DevTools port), in order of preference.
const CHROMIUM_BROWSERS: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome-stable",
    "google-chrome",
    "brave",
    "brave-browser",
    "microsoft-edge-stable",
    "microsoft-edge",
    "vivaldi",
    "thorium-browser",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];

/// The browser to open the sign-in window with: `explicit` (a name on
/// $PATH or a path), else the first Chromium-based browser found.
fn find_chromium(explicit: Option<&str>) -> Option<std::path::PathBuf> {
    let on_path = |name: &str| -> Option<std::path::PathBuf> {
        let candidate = std::path::Path::new(name);
        if candidate.is_absolute() || name.contains('/') {
            return candidate.is_file().then(|| candidate.to_path_buf());
        }
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    };
    match explicit {
        Some(name) => on_path(name),
        None => CHROMIUM_BROWSERS.iter().find_map(|name| on_path(name)),
    }
}

/// A browser window of its own (separate, temporary profile) that canvas-cli
/// watches through Chromium's DevTools port; closed and cleaned up on drop.
struct SignInWindow {
    child: std::process::Child,
    profile: std::path::PathBuf,
    port: u16,
}

impl SignInWindow {
    fn open(browser: &std::path::Path, url: &str) -> Result<SignInWindow, anyhow::Error> {
        let profile =
            std::env::temp_dir().join(format!("canvas-cli-sign-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile)?;
        let child = std::process::Command::new(browser)
            .arg(format!("--user-data-dir={}", profile.display()))
            // Port 0: the browser picks a free one and writes it to
            // DevToolsActivePort in the profile. Only reachable from this
            // computer.
            .arg("--remote-debugging-port=0")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            // Canvas' last redirect goes to sso.canvaslms.com/canvas/login
            // ?code=…; the mobile app never loads that page either. Not
            // loading it keeps the address (and the code) where we can
            // read it.
            .arg("--host-resolver-rules=MAP sso.canvaslms.com ~NOTFOUND")
            .arg("--window-size=520,760")
            .arg(format!("--app={}", url))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .with_context(|| format!("Couldn't start {}", browser.display()))?;
        let mut window = SignInWindow {
            child,
            profile,
            port: 0,
        };

        let port_file = window.profile.join("DevToolsActivePort");
        let started = std::time::Instant::now();
        loop {
            if let Some(port) = std::fs::read_to_string(&port_file)
                .ok()
                .and_then(|text| text.lines().next()?.trim().parse().ok())
            {
                window.port = port;
                return Ok(window);
            }
            if window.child.try_wait()?.is_some() {
                bail!("{} closed right away", browser.display());
            }
            if started.elapsed() > std::time::Duration::from_secs(30) {
                bail!("{} didn't start in time", browser.display());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Wait until the window reaches the redirect address and return it;
    /// None if the window was closed first.
    async fn wait_for_redirect(&mut self) -> Result<Option<String>, anyhow::Error> {
        #[derive(Deserialize)]
        struct Target {
            id: String,
            url: String,
        }
        // Local, so never through a proxy.
        let client = reqwest::Client::builder().no_proxy().build()?;
        let list = format!("http://127.0.0.1:{}/json/list", self.port);
        let started = std::time::Instant::now();
        loop {
            if self.child.try_wait()?.is_some() {
                return Ok(None);
            }
            if started.elapsed() > std::time::Duration::from_secs(30 * 60) {
                bail!("Gave up waiting for the sign-in after 30 minutes");
            }
            if let Ok(response) = client.get(&list).send().await {
                if let Ok(targets) = response.json::<Vec<Target>>().await {
                    if let Some(target) = targets.iter().find(|t| t.url.starts_with(REDIRECT_URI)) {
                        // Close the page (that closes the window and the browser).
                        let _ = client
                            .get(format!(
                                "http://127.0.0.1:{}/json/close/{}",
                                self.port, target.id
                            ))
                            .send()
                            .await;
                        return Ok(Some(target.url.clone()));
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
}

impl Drop for SignInWindow {
    fn drop(&mut self) {
        // Give the browser a moment to quit by itself, then make it.
        for _ in 0..30 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            #[cfg(unix)]
            unsafe {
                libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
            }
            for _ in 0..30 {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        // The temporary profile holds the school sign-in cookies.
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}
/// Try to open `url` in the default browser. True if a browser opener started.
fn open_browser(url: &str) -> bool {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// Wait for an external browser integration to write the final OAuth redirect
/// address into `path`, then read and delete the file so the single-use code is
/// not left on disk.
async fn wait_for_redirect_file(path: &std::path::Path) -> Result<String, anyhow::Error> {
    let started = std::time::Instant::now();
    loop {
        if started.elapsed() > std::time::Duration::from_secs(30 * 60) {
            bail!("Gave up waiting for the sign-in redirect after 30 minutes");
        }
        if let Ok(contents) = std::fs::read_to_string(path) {
            let trimmed = contents.trim();
            if !trimmed.is_empty() {
                let _ = std::fs::remove_file(path);
                return Ok(trimmed.to_owned());
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// The authorization code from the address Canvas ends on, or the bare code.
fn code_from_redirect(input: &str) -> Result<String, anyhow::Error> {
    let input = input.trim();
    if input.is_empty() {
        bail!("Nothing pasted");
    }
    // Some browsers hide the https:// when you copy the address.
    let address = if !input.contains("://")
        && (input.contains("code=")
            || input.contains("error=")
            || input.contains("responsekey=")
            || input.contains("samlObjectKey="))
    {
        format!("https://{}", input)
    } else {
        input.to_owned()
    };
    let Ok(url) = url::Url::parse(&address) else {
        // Not an address: take it as the code itself.
        if input.chars().any(char::is_whitespace) || input.contains('/') {
            bail!("That isn't the page's address");
        }
        return Ok(input.to_owned());
    };
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if let Some(code) = param("code").filter(|code| !code.is_empty()) {
        return Ok(code);
    }
    if let Some(error) =
        param("error").filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("false"))
    {
        match param("error_description") {
            Some(description) => bail!("Canvas says: {} ({})", description, error),
            None => bail!("Canvas says: {} (sign in again with the link above)", error),
        }
    }
    let is_saml_callback = url.query_pairs().any(|(key, _)| {
        key.eq_ignore_ascii_case("responsekey") || key.eq_ignore_ascii_case("samlObjectKey")
    });
    if is_saml_callback {
        bail!(
            "That is an intermediate Canvas SAML sign-in address, not the final OAuth redirect: \
             finish signing in and copy the address starting with {}?code=",
            REDIRECT_URI
        );
    }
    bail!("That address has no ?code= in it: copy it from the page you end on after signing in")
}

/// For a browser sign-in whose access token has expired (or is about to):
/// get a new one with the refresh token and save it. Does nothing for an
/// access token you made yourself.
pub async fn refresh_if_needed(cfg: &mut Config) -> Result<(), anyhow::Error> {
    let (Some(url), Some(refresh_token), Some(client_id), Some(client_secret)) = (
        cfg.url.clone(),
        cfg.refresh_token.clone(),
        cfg.client_id.clone(),
        cfg.client_secret.clone(),
    ) else {
        return Ok(());
    };

    let now = chrono::Utc::now().timestamp();
    let needed = match cfg.token_expires_at {
        Some(expires_at) => now >= expires_at - REFRESH_MARGIN_SECS,
        // Unknown: renew to be safe.
        None => true,
    };
    if !needed {
        return Ok(());
    }
    log::info!("Refreshing the access token");

    let response = reqwest::Client::builder()
        .user_agent(canvas_cli::user_agent())
        .build()?
        .post(format!(
            "{}/login/oauth2/token?no_verifiers=1",
            url.trim_end_matches('/')
        ))
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("redirect_uri", REDIRECT_URI),
        ])
        .send()
        .await
        .context("Couldn't renew your Canvas sign-in")?;

    let status = response.status();
    if !status.is_success() {
        let error = oauth_error(response).await;
        return Err(if status.is_client_error() {
            error.context(
                "Your Canvas sign-in has ended (signed out, or revoked under Account → \
                 Settings → Approved Integrations). Run canvas-cli auth to sign in again",
            )
        } else {
            error.context("Couldn't renew your Canvas sign-in")
        });
    }
    let token = response
        .json::<TokenResponse>()
        .await
        .context("Canvas sent an unexpected answer when renewing your sign-in")?;

    cfg.token_expires_at = Some(expires_at(now, token.expires_in));
    cfg.access_token = Some(token.access_token);
    // Canvas keeps the same refresh token unless it sends a new one.
    if let Some(new_refresh_token) = token.refresh_token {
        cfg.refresh_token = Some(new_refresh_token);
    }
    save_config(cfg)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_from_full_address() {
        assert_eq!(
            code_from_redirect("https://sso.canvaslms.com/canvas/login?code=abc%2B123").unwrap(),
            "abc+123"
        );
    }

    #[test]
    fn code_address_without_scheme() {
        assert_eq!(
            code_from_redirect("sso.canvaslms.com/canvas/login?code=abc").unwrap(),
            "abc"
        );
    }

    #[test]
    fn code_bare() {
        assert_eq!(code_from_redirect("  abc123 ").unwrap(), "abc123");
    }

    #[test]
    fn code_access_denied() {
        let e = code_from_redirect("https://sso.canvaslms.com/canvas/login?error=access_denied")
            .unwrap_err();
        assert!(e.to_string().contains("access_denied"));
    }

    #[test]
    fn code_ignores_error_false_and_explains_saml_redirect() {
        let url = "https://00000000-0000-0000-0000-000000000001.dub.login.instructure.com/?realm=/alpha&responsekey=11111111-1111-1111-1111-111111111111&samlObjectKey=11111111-1111-1111-1111-111111111111&error=false";
        let e = code_from_redirect(url).unwrap_err();
        assert!(e.to_string().contains("SAML"), "{}", e);
        assert!(!e.to_string().contains("Canvas says: false"), "{}", e);

        let no_scheme = "00000000-0000-0000-0000-000000000001.dub.login.instructure.com/?realm=/alpha&responsekey=11111111-1111-1111-1111-111111111111&samlObjectKey=11111111-1111-1111-1111-111111111111&error=false";
        let e2 = code_from_redirect(no_scheme).unwrap_err();
        assert!(e2.to_string().contains("SAML"), "{}", e2);
    }

    #[test]
    fn code_missing() {
        assert!(code_from_redirect("https://sso.canvaslms.com/canvas/login").is_err());
        assert!(code_from_redirect("https://sso.canvaslms.com/canvas/login?code=").is_err());
        assert!(code_from_redirect("https://sso.canvaslms.com/canvas/login?error=false")
            .unwrap_err()
            .to_string()
            .contains("no ?code="));
        assert!(code_from_redirect("not a code").is_err());
    }

    #[tokio::test]
    async fn redirect_file_reads_and_removes() {
        let path = std::env::temp_dir().join(format!(
            "canvas-cli-redirect-test-{}",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "https://sso.canvaslms.com/canvas/login?code=xyz123\n",
        )
        .unwrap();
        let got = wait_for_redirect_file(&path).await.unwrap();
        assert_eq!(code_from_redirect(&got).unwrap(), "xyz123");
        assert!(!path.exists(), "redirect file should be deleted after reading");
    }

    #[test]
    fn url_flag_has_no_trailing_slash() {
        assert_eq!(
            validate_url("https://canvas.example.edu").unwrap(),
            "https://canvas.example.edu"
        );
        assert_eq!(
            validate_url("https://canvas.example.edu/").unwrap(),
            "https://canvas.example.edu"
        );
    }

    #[test]
    fn origins() {
        assert_eq!(
            canvas_origin("canvas.example.edu").unwrap().as_str(),
            "https://canvas.example.edu/"
        );
        assert_eq!(
            canvas_origin("https://canvas.example.edu/courses/1?x=y")
                .unwrap()
                .as_str(),
            "https://canvas.example.edu/"
        );
        assert_eq!(
            canvas_origin("http://localhost:3000/").unwrap().as_str(),
            "http://localhost:3000/"
        );
        assert!(canvas_origin("").is_err());
        assert!(canvas_origin("ftp://canvas.example.edu").is_err());
    }

    #[test]
    fn pkce_pair_matches() {
        let (verifier, challenge) = pkce_pair().unwrap();
        assert_eq!(verifier.len(), 86); // 64 bytes, base64url, like the app
        assert_eq!(pkce_challenge(&verifier), challenge);
        assert_ne!(pkce_pair().unwrap().0, verifier);
    }

    #[test]
    fn pkce_challenge_is_s256() {
        // SHA-256, then base64url without padding (RFC 7636), as the Canvas
        // app sends it. Expected value from Python: base64.urlsafe_b64encode(
        // hashlib.sha256(verifier).digest()).rstrip(b"=").
        assert_eq!(
            pkce_challenge("canvas-cli-test-verifier-0123456789-abcdefghijklmnopqrstuvwxyz"),
            "xWNJzn8hNBOI0zd6aYQhuxBlnnQgmJRLdCwj4ZZJy-A"
        );
    }
}

/// Opens a real browser: run with
/// `CANVAS_TEST_BROWSER=<chromium> CANVAS_TEST_URL=<page that redirects to
/// the sso address> cargo test -- --ignored sign_in_window`.
#[cfg(test)]
mod window_tests {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn sign_in_window_catches_redirect() {
        let browser =
            find_chromium(std::env::var("CANVAS_TEST_BROWSER").ok().as_deref()).expect("browser");
        let url = std::env::var("CANVAS_TEST_URL").expect("CANVAS_TEST_URL");
        let mut window = SignInWindow::open(&browser, &url).unwrap();
        let profile = window.profile.clone();
        let address = window.wait_for_redirect().await.unwrap().expect("redirect");
        let started = std::time::Instant::now();
        drop(window);
        println!("closed in {:?}", started.elapsed());
        assert_eq!(code_from_redirect(&address).unwrap(), "abc123");
        assert!(!profile.exists(), "temporary profile left behind");
    }
}
