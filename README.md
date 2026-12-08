# canvas-cli

Use Canvas LMS from the terminal: sign in once with your browser, then
pick a course and go through its modules, browse, open and download its
files, see your assignments, grades and Turnitin reports, submit, read
announcements, read and reply to discussions, see who's in it and manage
your groups. `ctrl+b` opens the page you're on in your browser, signed
in.

```sh
canvas-cli auth --browser         # sign in (once), see "Log in" below
canvas-cli                        # pick a course, then what to do in it
canvas-cli <command> --help       # all options of a command
```

This is a fork of [canvas-cli](https://github.com/mbund/canvas-cli) by
Mark Bundschuh (from upstream commit `a9f4507`), packaged for Nix and
NixOS, with these changes:

- **It works again.** Since June 2026 Canvas refuses requests without a
  User-Agent header
  ([announcement](https://community.instructure.com/en/discussion/658205/enforcing-user-agent-header-for-canvas-api-requests)),
  so upstream fails with `error decoding response body`. This version
  sends one.
- **Browser sign-in, no access token needed.** Many schools don't let
  students make access tokens. `canvas-cli auth --browser` signs in the
  way the Canvas Student mobile app does, in a window that closes by
  itself, and keeps that sign-in alive by itself.
- **Courses page first.** `canvas-cli` opens on your courses, with how
  many announcements are new in each (counted in the background, so you
  never wait for them), your school's announcements in a box above, and
  mark-all-as-read one key away. Pick a course for its Modules, Files,
  Assignments, Grades, Announcements, Discussions, and People and groups;
  the course's other pages (Syllabus, Quizzes, Zoom, ...) open in your
  browser.
- **Files with their folders.** Browse a course's folders, select files
  and whole folders, and download them in the same folders or all in one.
  Or just open a file for a look: it's a temporary copy, deleted when you
  close it.
- **Assignments and Turnitin.** Due dates, what you handed in, your
  grades, and your Turnitin similarity scores, with the full report one
  key away (in your browser, already signed in).
- **Modules, Grades and Discussions**, new: go through a course's modules
  item by item (pages, files, assignments, discussions and links, with
  what each one asks of you, marked off as you go), see your grades per
  assignment group with the course total, and read and reply to
  discussions (yours in a group discussion is your group's).
- **Announcements, People and Groups**, new: read announcements (and
  their attachments), see who's in a course, and join, switch, leave,
  start, rename and fill groups.
- **`ctrl+b` opens it in your browser**, on any page: the course, a
  module item, an assignment, a discussion, a folder of files, a group...
  It's opened signed in, the same way as the Turnitin reports.

The source is in this repository (`src/`); Nix builds it on your machine,
nothing is pre-built.

## Try it

```sh
nix run github:aiham4/canvas-cli-nix -- auth --browser
```

## Install (NixOS with flakes)

In your `flake.nix`, add the input:

```nix
inputs.canvas-cli = {
  url = "github:aiham4/canvas-cli-nix";
  inputs.nixpkgs.follows = "nixpkgs"; # use your nixpkgs, no second copy
};
```

Pass `inputs` on to your modules if you don't already
(`nixpkgs.lib.nixosSystem { specialArgs = { inherit inputs; }; ... }`),
then in `configuration.nix`:

```nix
imports = [ inputs.canvas-cli.nixosModules.default ];
programs.canvas-cli.enable = true;
```

Rebuild, and `canvas-cli` is there (with tab completion).

Other ways:

- **Home Manager:** `inputs.canvas-cli.homeManagerModules.default`, with
  the same options.
- **Only the package:**
  `inputs.canvas-cli.packages.${pkgs.stdenv.hostPlatform.system}.default`,
  or the overlay `inputs.canvas-cli.overlays.default` for `pkgs.canvas-cli`.
- **Without flakes:**
  ```nix
  environment.systemPackages = [
    (pkgs.callPackage "${builtins.fetchTarball
      "https://github.com/aiham4/canvas-cli-nix/archive/main.tar.gz"}/package.nix" { })
  ];
  ```
- **Without Nix:** `cargo install --path .` (needs Rust and OpenSSL).

Updates: `nix flake update canvas-cli`, then rebuild.

## Log in (once)

### With your browser (no token needed)

```sh
canvas-cli auth --browser -u https://canvas.example.edu
```

(Plain `canvas-cli auth` asks for the address and which way to sign in.)

1. canvas-cli opens a small window with your school's Canvas login page.
2. Log in as usual (school SSO, 2FA, ...).
3. The window closes by itself and you're signed in.

The window is a Chromium-based browser (Chromium, Chrome, Brave, Edge or
Vivaldi, whichever is installed first; choose with `--browser-command
<name or path>` or `$CANVAS_BROWSER`) with a fresh, temporary profile:
your usual browser's sessions and saved passwords aren't in it, and it's
deleted afterwards. canvas-cli watches the window through the browser's
local debugging port (only reachable from your computer) to see when
Canvas sends it to `https://sso.canvaslms.com/canvas/login?code=…`,
takes the code from that address and closes the window. Firefox-based
browsers can't be watched this way.

**Without such a window** (no Chromium-based browser installed, with
`--manual` for your default browser, or `--no-open` to only print the
address, handy over SSH): log in in the browser, and when it ends on an
address starting with `https://sso.canvaslms.com/canvas/login?code=`,
copy that **whole address** from the address bar and paste it into
canvas-cli, whatever the page shows. The code in it works once, for a
few minutes. If the address bar no longer shows `?code=`, open the
browser's developer tools on the **Network** tab before you log in, and
copy that request's address from there. Closing the sign-in window
before you're done also gets you here.

That's it. The access token lasts an hour; canvas-cli gets a new one by
itself when needed, so you stay signed in until you end it in Canvas:
**Account → Settings → Approved Integrations** (it's listed as
"canvas-cli"). The sign-in is saved in `~/.config/canvas-cli/config.toml`,
readable only by you.

**How it works** (the same requests the Canvas Student Android app 8.12.0
makes):

1. `GET https://sso.canvaslms.com/api/v1/mobile_verify.json?domain=<school>`
   gives the mobile app's OAuth client (`client_id`, `client_secret`) for
   your school.
2. The browser opens `<school>/login/oauth2/auth` with that client, a PKCE
   challenge (S256) and `redirect_uri=https://sso.canvaslms.com/canvas/login`.
3. The code from the address it ends on, plus the PKCE verifier, is traded
   at `<school>/login/oauth2/token` for an access token and a refresh
   token.
4. Later, the refresh token gets a new access token from the same address
   (5 minutes before the hour is up).

All these requests, and every request after signing in, send the app's
User-Agent, `candroid/8.12.0 (300)`. If Canvas stops accepting it after
an app update, sign in again with the newer one:
`canvas-cli auth --browser --mobile-user-agent "candroid/<version> (<build>)"`.
If your school doesn't allow the Canvas mobile apps, use an access token.

### With an access token

If your school lets you make one: in Canvas, **Account → Settings →
"+ New Access Token"**. Then either:

- **Simple:** run `canvas-cli auth -u https://canvas.example.edu -a <token>`
  (or `canvas-cli auth` and pick "Paste an access token"). It's saved in
  `~/.config/canvas-cli/config.toml` in plain text, readable only by you.
  This replaces a browser sign-in, and the other way around.
- **Encrypted** (if you use sops-nix or agenix): keep the token in a
  secret and tell the module where it is:
  ```nix
  programs.canvas-cli = {
    enable = true;
    baseUrl = "https://canvas.example.edu";
    tokenFile = config.sops.secrets.canvas-token.path;
  };
  ```
  `canvas-cli` reads the file each time it runs; nothing is saved in plain
  text. While `tokenFile` is set, a browser sign-in isn't used.

## Using it

`canvas-cli` always opens on the **courses page**:

```
Courses
──────────────────────────────────────────────────
╭─ From your school (beta) ──────────────────────╮
│ ● Campus closed on Friday                Dec 1 │
│ g to read them                                 │
╰────────────────────────────────────────────────╯

› █ Data Structures ★  ● 1 new
  █ Linear Algebra  ● 3 new
  Other courses
  School announcements (beta) (1)
  Mark all announcements as read (4)
  Settings
  Quit

New announcements checked 4 minutes ago
```

- **Your current courses**, favorites ★ first, each with how many
  announcements are new (`● 3 new`). Those counts never make you wait:
  the last ones are saved (in `~/.cache/canvas-cli/new-announcements.json`) and shown right
  away, and only when they're older than you set in Settings (15 minutes
  by default) does canvas-cli ask Canvas again, in the background; the
  page updates when the answer is in. `u` asks now. An announcement
  counts as new until you've read it (opened it or marked it as read);
  new replies to it don't count, the way the ● in a course's
  announcements list works.
- **From your school** (beta: not yet tried at a school that has
  them): your school's announcements (the ones Canvas shows in a banner
  on the dashboard). `g` (or **School announcements**)
  lists them; read one, and **mark it as read** to hide it (here and on
  the Canvas website), or all of them at once.
- **Mark all announcements as read** (`r`): every new announcement in
  all your current courses, after a yes. Inside a course, its
  Announcements list has the same at the top for that course.
- **Other courses** (`o`): every course Canvas lets you see, old ones
  marked with when they ended (`ended · Fall 2025`), most recent first.
  Old courses work like the others, as far as Canvas still allows
  (usually reading and downloading, not submitting).
- **Settings** (`s`), see below.

Keys: `↑` `↓` (or `j` `k`), `enter` to open, `ctrl+b` for Canvas'
dashboard in your browser, `q` or `esc` to quit.

Opening a course gives its menu: **Modules**, **Files**, **Assignments**,
**Grades**, **Announcements** (with `● n new`), **Discussions**, **People
and groups**, then the course's other pages, marked `↗` (Home, Pages,
Syllabus, Quizzes, its external tools and links, ... whatever the course
shows in its menu on the website), which open in your browser, signed
in. Last come **Other courses** (back to the courses page, as is `esc`),
**Settings** and **Quit**. Modules, Grades and Discussions are left out
when the course has hidden them.

canvas-cli takes over the terminal while you use it (like `less` or
`vim`): each screen replaces the previous one, with where you are at the
top (`Data Structures › Groups › Group 2`). What happened ("✓ You're now
in Group 2", errors) is shown at the top of the next screen. When you
quit, your terminal is back as it was, with a list of those messages
underneath. Pages of text (an announcement, a person, a group's members)
scroll with `↑` `↓`, PgUp/PgDn (or `space`/`b`) and Home/End; `esc`, `q`
or `enter` go back. In lists, typing filters them (every word you type
must appear); `esc` goes back.

**`ctrl+b`, everywhere,** opens the page you're on in your browser:
the course's home in the course menu, the assignment you're looking at,
the discussion, the module item, the folder in the file browser, the
group, the settings... canvas-cli asks Canvas for a one-time sign-in
link (`/login/session_token`, the way the mobile app opens web pages), so
the browser opens it signed in instead of at the login page. The page
stays where it is in the terminal.

- **Modules.** Every module with its items in order, starting at the
  first module you haven't completed:

  ```
  Week 1  2/5 done  (in order)
      Read first
      Introduction  page  ✓ view
        syllabus.pdf  file  ✓ view
      Homework 1  assignment  due Thu 2026-12-10 23:59  ○ submit
      Questions about week 1  discussion  ○ contribute
      Quiz 1  quiz ↗  ○ score at least 7
  Week 3  locked until Sun 2026-12-20 01:00
  ```

  Each item shows what the module asks of it (`○` to do, `✓` done):
  view it, mark it done, submit, contribute, score at least... Enter
  opens an item: a page is shown right there, a file can be opened (a
  temporary copy, see Files) or downloaded, assignments and discussions
  open as in their own parts below, links open in your browser, and so do
  quizzes and external tools (marked `↗`). Viewing an item ticks off
  "view"; items to mark as done ask whether to (no by default).
- **Grades.** Your total (when the course shows it to students, also
  what it would be with work that isn't graded yet counted as 0), and
  every assignment per assignment group, with your score, letter grade,
  missing/excused/being graded, and each group's weight and score
  (computed the way Canvas does, left out when the group drops its
  lowest or highest scores). Enter opens the assignment.
- **Files: browse and download.** A full-screen browser of the course's
  Files:

  | Key | |
  |---|---|
  | `↑` `↓` (or `j` `k`), PgUp/PgDn | move |
  | `space` | select / deselect (a folder: everything in it) |
  | `>` (or `→`, `l`) | open the folder |
  | `<` (or `←`, `h`, Backspace) | back to the folder above |
  | `a` / `d` | select / deselect everything in this folder |
  | `o` | open the file under the cursor (see below) |
  | `enter` | download what's selected (nothing selected: open the folder or take the file under the cursor) |
  | `esc` / `q` | cancel |

  `[x]` is selected, `[-]` means something inside the folder is. Files
  go where you choose (or set once in Settings):
  - **In a folder for the course, with Canvas' folders**: a folder named
    after the course, with Canvas' folders recreated inside it.
  - **In a folder for the course, just the files**: all in that one
    folder (same names get " (2)", " (3)"...).
  - **Right here**: just the files, straight into the folder you started
    canvas-cli in.

  (The first two are one choice when nothing is in a folder on Canvas.)
  `-d <folder>` puts them in that folder instead. Files already there
  with the same size are skipped, so downloading again only fetches
  what's new.

  **Opening a file** (`o`) downloads a temporary copy (in a folder only
  you can read, in `/tmp`) and opens it in your default app for that type
  (`xdg-open`; `open` on macOS). When you close that app (or its window),
  the copy is deleted. canvas-cli sees that by watching for the program
  that has the file (on Linux; it works the same on any desktop); if it
  can't (the file went to an app that was already running, like a tab in
  an open browser), it says so and deletes the copy when you press a key.
  Quitting canvas-cli deletes it too.
- **Assignments.** All of them by due date (starting at the next one
  due), with whether you handed them in, your grade, and the Turnitin
  similarity score if there is one. Open one for the details, the
  description, the Turnitin score per file, and:
  - **Submit files** to it (picked in the same file browser, on your own disk: it
    starts in the current folder, `<` goes up).
  - **Open the Turnitin report** in your browser. canvas-cli asks Canvas
    for a one-time sign-in link (`/login/session_token`, the way the
    mobile app opens web pages), so the browser opens it signed in
    instead of at the login page.
  - **Open it in Canvas**.

  Turnitin reports show up only when the course shows them to students
  (some only after grading or after the due date; canvas-cli says which).
  Both kinds Canvas has are covered: the older Turnitin integration and
  LTI 2 reports (the submission's `turnitin_data`), and the newer LTI 1.3
  "asset processor" reports (Canvas' GraphQL `ltiAssetReportsConnection`).
- **Announcements.** Newest first, unread ones marked ●, and **Mark all
  as read** at the top when some are. Opening one shows
  it as a page, marks it read, and offers to open its attachments (a
  temporary copy, as above) or download them into the current folder.
- **Discussions.** Pinned ones first, then by latest activity, with how
  many replies and how many are new (● for a discussion with something
  new), and whether it's graded, a group discussion or closed. Opening
  one shows the topic and all replies as a thread (new ones marked ●) and
  marks them read. Then **reply** to the topic or to someone's post (in
  your `$VISUAL`/`$EDITOR` if set, otherwise on one line; you see it
  before it's posted), or open/download its attachments. Discussions
  where you must post first say so, and show the replies once you have.
  A group discussion opens your group's copy of it.
- **People and groups**, then:
  - **Everyone in the course**, teachers first; type to search, enter for
    details (role, section, email if Canvas shows it).
  - **Groups.** The course's groups, yours (●) first, with how full they
    are. Pick one to see who's in it, **join** it (or **switch** to it
    from your group in the same set, or **ask to join**), **leave** it,
    **rename** it or **add or remove members** (from the course's
    students). **Start a new group** is at the bottom. What works depends
    on what the course allows: anything Canvas refuses is shown as
    Canvas' message.

`esc` goes back a step; `esc` in the course menu goes back to your
courses. (`canvas-cli submit` still submits straight from the command
line.)

### Settings

Saved in canvas-cli's config file (`~/.config/canvas-cli/config.toml`,
under `[settings]`):

| Setting | Choices | |
|---|---|---|
| **Downloads** | ask each time (default); in a folder for the course, with Canvas' folders; in a folder for the course, just the files; right in the current folder | Where downloaded files go. `canvas-cli download --layout folders\|flat\|here` overrides it. |
| **New announcements** | every 15 minutes (default), every hour, once a day, each time canvas-cli starts, off | How often the courses page counts new announcements. Off: no counts and no checks. |
| **School announcements on the courses page** (beta) | on (default), off | The "From your school" box. |
| **Account** | | Who you're signed in as, and where. **Sign in again** (also as someone else or at another school: the browser sign-in or a token, as with `canvas-cli auth`), or **Sign out**: canvas-cli forgets the sign-in, and for a browser sign-in Canvas ends it too. A sign-in from `CANVAS_ACCESS_TOKEN` / `tokenFile` is shown but managed there. |

Each part is also a command, for scripts or to skip the menus:

```sh
canvas-cli -c <course ID>                  # start in that course's menu
canvas-cli download [-c <course ID>] [-d folder] [--layout folders|flat|here] [<file ID>...]
canvas-cli assignments [-c <course ID>] [--list]
canvas-cli submit [-c <course ID>] [-a <assignment ID>] [files...]
canvas-cli submit -u <assignment URL> a.pdf b.zip
canvas-cli modules [-c <course ID>] [--list]
canvas-cli grades [-c <course ID>] [--list]
canvas-cli announcements [-c <course ID>] [--list]
canvas-cli discussions [-c <course ID>] [--list]
canvas-cli people [-c <course ID>] [--role teacher] [--search ann] [--list]
canvas-cli groups [-c <course ID>] [--list]
```

The course ID is the number in the course's address
(`.../courses/12345`). Without `-c` you pick the course.

## Options

| Option | Default | What it does |
|---|---|---|
| `programs.canvas-cli.enable` | `false` | Install canvas-cli. |
| `programs.canvas-cli.baseUrl` | `null` | Your Canvas address. `null`: the one from `canvas-cli auth`. |
| `programs.canvas-cli.tokenFile` | `null` | File holding your token (`$HOME` works, `~` doesn't). `null`: the sign-in from `canvas-cli auth`. |
| `programs.canvas-cli.userAgent` | `null` | How canvas-cli introduces itself. `null`: the one a browser sign-in saved, otherwise `canvas-cli/0.1.0` (right for your own token). |
| `programs.canvas-cli.package` | this flake's build | The canvas-cli package to use. |

Without the module, the same settings work as environment variables:
`CANVAS_BASE_URL`, `CANVAS_ACCESS_TOKEN`, `CANVAS_USER_AGENT`. They win
over what `canvas-cli auth` saved.

`CANVAS_OPENER=<program>` opens files and web pages with that program
instead of `xdg-open` (it gets the path or address as its argument).

## Working on the code

```sh
nix develop          # Rust, cargo, clippy, rustfmt, rust-analyzer, OpenSSL
cargo test
cargo run               # the course menu
cargo run -- auth --browser
nix build            # the package, as users get it (runs the tests too)
```

The sign-in window has a test that opens a real browser, so it only runs
when asked: point `CANVAS_TEST_URL` at a page that redirects to
`https://sso.canvaslms.com/canvas/login?code=abc123`, then
`CANVAS_TEST_URL=... cargo test -- --ignored sign_in_window`.

New files must be `git add`ed before `nix build`/`nix run .` see them
(flakes only see files git tracks). Rust dependencies come straight from
`Cargo.lock`, so there are no Nix hashes to update.

## Files

- `src/`: the program.
  - `main.rs`: commands, the course menu, school announcements, the
    config file.
  - `home.rs`: the courses page, with the background announcement
    counts (and their saved copy).
  - `settings.rs`: the settings and the Settings page (with the
    account: sign in again, sign out).
  - `auth.rs`: both ways of signing in (and the sign-in window), token
    renewal.
  - `lib.rs`: talking to Canvas (token, User-Agent, pages of results,
    GraphQL, signed-in browser links, error messages), courses,
    announcement counts, school announcements, HTML to text.
  - `ui.rs`: the full-screen screens (each replacing the last), messages,
    pages of text, `ctrl+b` (which web page you're on).
  - `prompt.rs`: the menus, checklists, yes/no questions and text input
    (type to filter, `ctrl+b`).
  - `browse.rs`: the full-screen file and folder browser.
  - `preview.rs`: opening a temporary copy of a file in its app, and
    noticing when it's closed; opening web pages.
  - `modules.rs`, `download.rs`, `assignments.rs` (with Turnitin),
    `grades.rs`, `submit.rs`, `announcements.rs`, `discussions.rs`,
    `people.rs`, `groups.rs`: the parts of the menu / the commands.
- `Cargo.toml`, `Cargo.lock`: Rust package and exact dependency versions.
- `package.nix`: the Nix build (nixpkgs' OpenSSL instead of a bundled
  copy, tab completion).
- `module.nix`: the `programs.canvas-cli` options (NixOS and Home
  Manager).
- `flake.nix`: connects it all, plus the `nix develop` shell.

## License

GPL-3.0-or-later, like upstream canvas-cli ([LICENSE](LICENSE)).
