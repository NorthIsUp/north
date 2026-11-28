//! Self-update from GitHub releases, with a live progress view.
//!
//! Alfred can't update workflows outside its Gallery, so this downloads the
//! release's `.alfredworkflow` asset and opens it; Alfred then offers its own
//! update dialog. [`crate::Workflow`] runs a throttled background check and
//! shows progress for the configured keyword, followed by the changelog: the
//! notes of every release newer than the installed one, or of the installed
//! one when it's the latest.

use std::cmp::Reverse;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::{BoxFuture, FutureExt};
use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::cache::{atomic_write, cache_dir, spawn_self};
use crate::feature::{After, Context, Feature, is_phrase};
use crate::job::{Job, Status};
use crate::okta::seconds;
use crate::shell::{output, tool};
use crate::{Error, Item, Menu, Result};

/// Runs a check, skipping a release that was already offered.
pub const CHECK_COMMAND: &str = "self-update";
/// Runs a check that re-offers the latest release.
pub const FORCE_COMMAND: &str = "self-update-now";
/// `ui-update start|status`: the Alfred UI progress window's script (`assets/update.alfredui`).
pub const UI_COMMAND: &str = "ui-update";
/// External Trigger id that opens the progress window.
pub const UI_TRIGGER: &str = "we-love-update";
const UI_MESSAGE: &str = "we_love_update_message";
const UI_PROGRESS: &str = "we_love_update_progress";
const UI_NOTES: &str = "we_love_update_notes";
const STARTED_VARIABLE: &str = "we_love_update_started";

/// The `[update]` config table.
///
/// ```toml
/// [update]
/// repo = "owner/my-workflow"
/// asset = "MyWorkflow.alfredworkflow"
/// keyword = "update"              # query showing live progress
/// check_every = 86400             # seconds between background checks
/// token_env = "update_github_token"
/// clear_cache = true              # clear every cache once after an update
/// window = true                   # offer the Alfred 6 progress window (see below)
/// ```
///
/// `window` needs the workflow to ship `update.alfredui` (from this crate's `assets/`) and an
/// External Trigger with id [`UI_TRIGGER`] connected to an Alfred UI object for it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Updater {
    pub repo: String,
    pub asset: String,
    #[serde(default = "default_keyword")]
    pub keyword: String,
    #[serde(default = "default_interval", deserialize_with = "seconds")]
    pub check_every: Duration,
    /// Environment variable holding a GitHub token; else `gh auth token`.
    /// Not `GITHUB_TOKEN`, which `gh` would also pick up for everything else.
    #[serde(default = "default_token_env")]
    pub token_env: String,
    #[serde(default = "default_api")]
    pub api_url: String,
    /// Clear every cache the first time a new `alfred_workflow_version` runs.
    #[serde(default)]
    pub clear_cache: bool,
    /// Offer "Open progress window", an Alfred 6 UI with a native progress bar and the changelog.
    #[serde(default)]
    pub window: bool,
}

fn default_keyword() -> String {
    "update".into()
}

fn default_interval() -> Duration {
    Duration::from_secs(24 * 60 * 60)
}

fn default_token_env() -> String {
    "update_github_token".into()
}

fn default_api() -> String {
    "https://api.github.com".into()
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<Asset>,
}

/// One changelog line, as the live view shows it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Change {
    tag: String,
    text: String,
}

impl Release {
    /// The bullets of GitHub's generated notes (`* Title by @who in url`), as `Title`.
    fn changes(&self) -> impl Iterator<Item = Change> {
        self.body
            .as_deref()
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("* ")
                    .or(line.trim().strip_prefix("- "))
            })
            .map(|line| Change {
                tag: self.tag_name.clone(),
                text: line.split(" by @").next().unwrap_or(line).trim().to_owned(),
            })
    }
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    url: String,
}

impl Updater {
    pub fn new(repo: impl Into<String>, asset: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            asset: asset.into(),
            keyword: default_keyword(),
            check_every: default_interval(),
            token_env: default_token_env(),
            api_url: default_api(),
            clear_cache: false,
            window: false,
        }
    }

    fn state_path(&self, extension: &str) -> PathBuf {
        cache_dir().join(format!(
            "{}-update.{extension}",
            self.repo.replace('/', "-")
        ))
    }

    /// Progress shared between the updater process and the live view.
    fn job(&self) -> Job {
        Job::at(self.state_path("status"))
    }

    async fn report(&self, running: bool, message: impl Into<String>) -> Result<()> {
        self.job()
            .report(&Status {
                running,
                message: message.into(),
                progress: None,
            })
            .await
    }

    pub async fn status(&self) -> Option<Status> {
        self.job().status().await
    }

    /// Start a background check unless one started within `check_every`.
    pub async fn check_in_background(&self) -> bool {
        spawn_self([CHECK_COMMAND], &self.state_path("pid"), self.check_every).await
    }

    /// The live view: starts a forced update once per Alfred session, then redraws its progress.
    ///
    /// # Errors
    ///
    /// I/O errors writing the status file.
    pub async fn view(&self) -> Result<Menu> {
        self.view_with(std::env::var_os(STARTED_VARIABLE).is_some())
            .await
    }

    async fn view_with(&self, started: bool) -> Result<Menu> {
        let job = self.job();
        if !started {
            job.start([FORCE_COMMAND], Duration::ZERO, "Starting").await;
        }
        let status = job
            .status()
            .await
            .unwrap_or_else(|| Status::running("Starting"));
        let mut menu = status.menu("Workflow update");
        if let Some(open) = self.window_item() {
            menu.items.push(open);
        }
        menu.items.extend(
            self.changes()
                .await
                .into_iter()
                .map(|change| Item::message(change.text, format!("{} changelog", change.tag))),
        );
        Ok(Menu {
            variables: [(STARTED_VARIABLE.to_owned(), "1".to_owned())].into(),
            ..menu
        })
    }

    async fn changes(&self) -> Vec<Change> {
        fs::read(self.state_path("changelog"))
            .await
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    }

    /// A row that fires [`UI_TRIGGER`], when `window` is on and this runs inside Alfred.
    fn window_item(&self) -> Option<Item> {
        let bundle = std::env::var("alfred_workflow_bundleid").ok()?;
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        if !self.window || bundle.is_empty() || !bundle.chars().all(plain) {
            return None;
        }
        Some(Item {
            title: "Open progress window".into(),
            subtitle: "Progress bar and the full changelog in their own window".into(),
            arg: format!(
                "zsh://osascript -e 'tell application id \"com.runningwithcrayons.Alfred\" to \
                 run trigger \"{UI_TRIGGER}\" in workflow \"{bundle}\"'"
            ),
            valid: Some(true),
            ..Item::default()
        })
    }

    /// The progress window's state: message, bar, changelog; the pulse stops once finished.
    ///
    /// `start` begins a forced check first, like the `update` keyword does.
    pub async fn ui(&self, start: bool) -> crate::ui::Actions {
        let job = self.job();
        if start {
            job.start([FORCE_COMMAND], Duration::ZERO, "Starting").await;
        }
        let status = job
            .status()
            .await
            .unwrap_or_else(|| Status::running("Starting"));
        let progress = status
            .progress
            .map_or(if status.running { 0.0 } else { 1.0 }, |p| {
                f64::from(p) / 100.0
            });
        let mut notes = String::new();
        let mut tag = None;
        for change in self.changes().await {
            if tag.as_ref() != Some(&change.tag) {
                let _ = write!(notes, "\n### {}\n\n", change.tag);
                tag = Some(change.tag);
            }
            let _ = writeln!(notes, "- {}", change.text);
        }
        let actions = crate::ui::Actions::default()
            .set(UI_MESSAGE, serde_json::json!({ "text": status.message }))
            .set(UI_PROGRESS, serde_json::json!({ "progress": progress }))
            .set(UI_NOTES, serde_json::json!({ "text": notes.trim_start() }));
        if status.running {
            actions
        } else {
            actions.stop_pulse()
        }
    }

    /// Check for a newer release than `$alfred_workflow_version`, download it and open it.
    ///
    /// # Errors
    ///
    /// [`Error::Http`] from GitHub, [`Error::Open`] if the installer won't open, and I/O errors; each is also reported in the live view.
    pub async fn run(&self, force: bool) -> Result<()> {
        let current = std::env::var("alfred_workflow_version")
            .ok()
            .filter(|v| !v.is_empty());
        let result = self.run_with(current.as_deref(), force).await;
        if let Err(e) = &result {
            self.report(false, format!("Update failed: {e}")).await?;
        }
        result
    }

    async fn run_with(&self, current: Option<&str>, force: bool) -> Result<()> {
        let Some(current) = current else {
            return self.report(false, "Not running inside Alfred").await;
        };
        self.report(true, "Checking GitHub for a new release")
            .await?;
        let client = self.client().await?;
        let latest = client
            .get(format!(
                "{}/repos/{}/releases?per_page=20",
                self.api_url, self.repo
            ))
            .send()
            .await?;
        if !latest.status().is_success() {
            return self
                .report(
                    false,
                    format!(
                        "Couldn't read GitHub releases: set ${} or sign in to gh",
                        self.token_env
                    ),
                )
                .await;
        }
        let mut releases: Vec<Release> = latest.json().await?;
        releases.retain(|r| !r.draft && !r.prerelease);
        releases.sort_by_key(|r| Reverse(version_key(&r.tag_name)));
        self.write_changelog(&releases, current).await?;
        let Some(release) = releases.first() else {
            return self.report(false, "No releases yet").await;
        };
        if version_key(&release.tag_name) <= version_key(current) {
            return self.report(false, format!("{current} is up to date")).await;
        }
        let offered = self.state_path("tag");
        if !force
            && fs::read_to_string(&offered)
                .await
                .is_ok_and(|tag| tag.trim() == release.tag_name)
        {
            return self
                .report(false, format!("{} was already offered", release.tag_name))
                .await;
        }
        let Some(asset) = release.assets.iter().find(|a| a.name == self.asset) else {
            return self
                .report(
                    false,
                    format!("{} has no {} asset", release.tag_name, self.asset),
                )
                .await;
        };
        let bundle = self.state_path("download").join(&self.asset);
        self.download(&client, &asset.url, &bundle, &release.tag_name)
            .await?;
        fs::write(&offered, &release.tag_name).await?;
        if !Command::new("open").arg(&bundle).status().await?.success() {
            return Err(Error::Open(bundle.display().to_string()));
        }
        self.report(
            false,
            format!(
                "Opened the {} installer: accept Alfred's update dialog",
                release.tag_name
            ),
        )
        .await
    }

    /// Notes of the releases newer than `current`, else of `current` itself.
    async fn write_changelog(&self, releases: &[Release], current: &str) -> Result<()> {
        let current = version_key(current);
        let newer: Vec<&Release> = releases
            .iter()
            .filter(|r| version_key(&r.tag_name) > current)
            .collect();
        let shown = if newer.is_empty() {
            releases
                .iter()
                .filter(|r| version_key(&r.tag_name) == current)
                .collect()
        } else {
            newer
        };
        let changes: Vec<Change> = shown.into_iter().flat_map(Release::changes).collect();
        atomic_write(
            &self.state_path("changelog"),
            &serde_json::to_vec(&changes)?,
        )
        .await
    }

    async fn download(&self, client: &Client, url: &str, path: &PathBuf, tag: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let mut response = client
            .get(url)
            .header(ACCEPT, "application/octet-stream")
            .send()
            .await?
            .error_for_status()?;
        let total = response.content_length().unwrap_or(0);
        let mut out = File::create(path).await?;
        let mut done = 0u64;
        while let Some(chunk) = response.chunk().await? {
            out.write_all(&chunk).await?;
            done += chunk.len() as u64;
            let progress = (done * 100).checked_div(total).map(|p| p.min(100) as u8);
            let message = format!("Downloading {tag} ({} MB)", done >> 20);
            self.job()
                .report(&Status {
                    running: true,
                    message,
                    progress,
                })
                .await?;
        }
        out.flush().await?;
        Ok(())
    }

    /// Authorization is dropped on the cross-origin redirect to the asset's storage URL.
    async fn client(&self) -> Result<Client> {
        let mut headers = HeaderMap::from_iter([(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        )]);
        if let Some(token) = self.token().await
            && let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}"))
        {
            headers.insert(AUTHORIZATION, value);
        }
        Ok(Client::builder()
            .user_agent("we-love-alfred")
            .default_headers(headers)
            .timeout(Duration::from_secs(60))
            .build()?)
    }

    async fn token(&self) -> Option<String> {
        if let Some(token) = std::env::var(&self.token_env)
            .ok()
            .filter(|t| !t.is_empty())
        {
            return Some(token);
        }
        let token = output(tool("gh").args(["auth", "token"]), Duration::from_secs(10))
            .await
            .ok()?;
        Some(token.trim().to_owned()).filter(|t| !t.is_empty())
    }
}

impl Feature for Updater {
    fn command<'a>(
        &'a self,
        _ctx: &'a Context,
        args: &'a [String],
    ) -> Option<BoxFuture<'a, Result<After>>> {
        let force = match args.first()?.as_str() {
            CHECK_COMMAND => false,
            FORCE_COMMAND => true,
            UI_COMMAND => {
                let start = args.get(1).is_some_and(|a| a == "start");
                return Some(
                    async move {
                        println!("{}", self.ui(start).await);
                        Ok(After::Exit)
                    }
                    .boxed(),
                );
            }
            _ => return None,
        };
        Some(
            async move {
                self.run(force).await?;
                Ok(After::Exit)
            }
            .boxed(),
        )
    }

    fn answer<'a>(
        &'a self,
        _ctx: &'a Context,
        query: &'a str,
    ) -> Option<BoxFuture<'a, Result<Menu>>> {
        is_phrase(query, &self.keyword).then(|| self.view().boxed())
    }

    fn background<'a>(&'a self, _ctx: &'a Context) -> BoxFuture<'a, ()> {
        async move {
            self.check_in_background().await;
        }
        .boxed()
    }
}

/// `v1.10.2` → `[1, 10, 2]`; non-numeric parts count as 0.
fn version_key(version: &str) -> Vec<u64> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;

    fn releases_api(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {}
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        base
    }

    fn updater(test: &str, api_url: String) -> Updater {
        let repo = format!("test-{test}/{}", std::process::id());
        Updater {
            api_url,
            token_env: "WE_LOVE_TEST_TOKEN".into(),
            ..Updater::new(repo, "Test.alfredworkflow")
        }
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(version_key("v1.10.0") > version_key("1.9.9"));
        assert_eq!(version_key("v2.0"), [2, 0]);
    }

    #[tokio::test]
    async fn reports_up_to_date_and_missing_assets() {
        // Runs `gh auth token` when the token variable is unset.
        let _serial = crate::serial().await;
        let up_to_date = updater(
            "run",
            releases_api(
                r###"[
                    {"tag_name": "v1.1.0", "body": "* Old fix by @a in u", "assets": []},
                    {"tag_name": "v1.3.0", "prerelease": true, "assets": []},
                    {"tag_name": "v1.2.0", "body": "## What's Changed\n* New thing by @a in u\n\n**Full Changelog**: x", "assets": []}
                ]"###,
            ),
        );
        up_to_date.run_with(Some("1.2.0"), false).await.unwrap();
        assert_eq!(
            up_to_date.status().await.unwrap(),
            Status {
                running: false,
                message: "1.2.0 is up to date".into(),
                progress: None
            }
        );

        let changelog = |view: Menu| -> Vec<(String, String)> {
            view.items[1..]
                .iter()
                .map(|i| (i.title.clone(), i.subtitle.clone()))
                .collect()
        };
        assert_eq!(
            changelog(up_to_date.view_with(true).await.unwrap()),
            [("New thing".to_owned(), "v1.2.0 changelog".to_owned())]
        );

        up_to_date.run_with(Some("1.0.0"), false).await.unwrap();
        assert_eq!(
            up_to_date.status().await.unwrap().message,
            "v1.2.0 has no Test.alfredworkflow asset"
        );
        assert_eq!(
            changelog(up_to_date.view_with(true).await.unwrap()),
            [
                ("New thing".to_owned(), "v1.2.0 changelog".to_owned()),
                ("Old fix".to_owned(), "v1.1.0 changelog".to_owned())
            ]
        );

        up_to_date.run_with(None, false).await.unwrap();
        assert_eq!(
            up_to_date.status().await.unwrap().message,
            "Not running inside Alfred"
        );
        let _ = std::fs::remove_file(up_to_date.state_path("status"));
        let _ = std::fs::remove_file(up_to_date.state_path("changelog"));
    }

    #[tokio::test]
    async fn ui_window_mirrors_status_and_changelog() {
        let ui_json: serde_json::Value =
            serde_json::from_str(include_str!("../assets/update.alfredui/ui.json")).unwrap();
        let text = ui_json.to_string();
        for id in [UI_MESSAGE, UI_PROGRESS, UI_NOTES] {
            assert!(
                text.contains(&format!("\"id\":\"{id}\"")),
                "{id} missing from ui.json"
            );
        }

        let updater = updater("ui", String::new());
        let downloading = Status {
            running: true,
            message: "Downloading v2 (3 MB)".into(),
            progress: Some(40),
        };
        updater.job().report(&downloading).await.unwrap();
        let changes =
            [("v2", "New thing"), ("v2", "Fix"), ("v1", "Old")].map(|(tag, text)| Change {
                tag: tag.into(),
                text: text.into(),
            });
        atomic_write(
            &updater.state_path("changelog"),
            &serde_json::to_vec(&changes).unwrap(),
        )
        .await
        .unwrap();
        let running = serde_json::to_value(updater.ui(false).await).unwrap();
        assert_eq!(running["update"]["ids"][UI_PROGRESS]["progress"], 0.4);
        assert_eq!(
            running["update"]["ids"][UI_MESSAGE]["text"],
            "Downloading v2 (3 MB)"
        );
        assert_eq!(
            running["update"]["ids"][UI_NOTES]["text"],
            "### v2\n\n- New thing\n- Fix\n\n### v1\n\n- Old\n"
        );
        assert!(running.get("pulse").is_none());

        updater.report(false, "Done").await.unwrap();
        let done = serde_json::to_value(updater.ui(false).await).unwrap();
        assert_eq!(done["update"]["ids"][UI_PROGRESS]["progress"], 1.0);
        assert_eq!(done["pulse"]["interval"], 0.0);
        for extension in ["status", "changelog"] {
            let _ = std::fs::remove_file(updater.state_path(extension));
        }
    }

    #[tokio::test]
    async fn view_redraws_while_running() {
        let updater = updater("view", String::new());
        updater.report(true, "Downloading").await.unwrap();
        let view = updater.view_with(true).await.unwrap();
        assert_eq!(view.rerun, Some(0.1));
        assert!(view.items[0].title.ends_with("Downloading"));
        assert_eq!(view.items[0].subtitle, "Workflow update");
        let downloading = Status {
            running: true,
            message: "Downloading v2 (3 MB)".into(),
            progress: Some(50),
        };
        updater.job().report(&downloading).await.unwrap();
        let view = updater.view_with(true).await.unwrap();
        assert!(view.items[0].subtitle.ends_with(" \u{2007}50%"));
        updater.report(false, "Done").await.unwrap();
        let view = updater.view_with(true).await.unwrap();
        assert_eq!((view.rerun, view.items[0].title.as_str()), (None, "Done"));
        let _ = std::fs::remove_file(updater.state_path("status"));
    }
}
