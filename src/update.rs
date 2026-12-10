//! "Is there a newer version?": asks GitHub for this tool's latest release
//! (prereleases and drafts never count) and compares it with the running
//! version. Notify only: nothing is downloaded or installed.
//!
//! It's quiet by design. Offline, rate-limited or any other failure means
//! "no news" (logged at debug level only), and it runs on its own thread so
//! it never holds up startup. Turned off by the GUI's Settings, the CLI's
//! `--no-update-check`, or the [`ENV_OFF`] environment variable.

use anyhow::{bail, Context, Result};
use semver::Version;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Set (to anything but `0` or empty) to never check.
pub const ENV_OFF: &str = "VPAE_NO_UPDATE_CHECK";

/// This tool's GitHub repository (`owner/name`).
macro_rules! repo {
    () => {
        "bca3244/Virtual-Pinball-Audio-Extraction-Tool"
    };
}
const REPO: &str = repo!();
const API: &str = concat!("https://api.github.com/repos/", repo!(), "/releases/latest");
/// GitHub is asked at most this often; in between, its last answer is used.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Where the last answer is kept: `<seconds since 1970>\n<latest version or empty>`.
const STAMP: &str = "update-check.txt";
/// The answer is about 10 KB per asset; more than this isn't a release.
const MAX_BODY_BYTES: u64 = 1 << 20;

/// A release newer than the one running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: Version,
    /// Its release page (built here from the version, not taken from the
    /// answer).
    pub url: String,
}

/// The running version.
pub fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo.toml's version is semver")
}

/// The environment variable turns checks off.
pub fn disabled_by_env() -> bool {
    std::env::var_os(ENV_OFF).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Checks on a thread of its own. The receiver gets one message: the
/// newer release, or `None` (up to date, or the check failed). `done` runs
/// after it's sent (the GUI repaints). With a `data` folder, GitHub is
/// asked at most once a day and its last answer reused in between.
pub fn spawn(
    data: Option<PathBuf>,
    done: impl FnOnce() + Send + 'static,
) -> mpsc::Receiver<Option<Update>> {
    let (tx, rx) = mpsc::channel();
    let r = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let found = match check_cached(data.as_deref()) {
                Ok(u) => u,
                Err(e) => {
                    log::debug!("update check: {e:#}");
                    None
                }
            };
            if let Some(u) = &found {
                log::debug!("update check: {} is available", u.version);
            }
            let _ = tx.send(found);
            done();
        });
    if let Err(e) = r {
        log::debug!("update check: couldn't start a thread: {e}");
    }
    rx
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The answer kept in `data`: when it was asked, and the latest version.
fn stored(data: &Path) -> Option<(u64, Option<Version>)> {
    let text = std::fs::read_to_string(data.join(STAMP)).ok()?;
    let (at, v) = text.split_once('\n')?;
    let at: u64 = at.trim().parse().ok()?;
    let v = match v.trim() {
        "" => None,
        v => Some(Version::parse(v).ok()?),
    };
    Some((at, v))
}

/// The last answer kept in `data`, if it's under a day old.
fn cached(data: &Path, now: u64) -> Option<Option<Version>> {
    let (at, v) = stored(data)?;
    // A clock set back counts as stale too.
    if at > now || now - at >= EVERY.as_secs() {
        return None;
    }
    Some(v)
}

fn store(data: &Path, at: u64, v: Option<&Version>) {
    let text = format!("{at}\n{}\n", v.map(|v| v.to_string()).unwrap_or_default());
    if let Err(e) = std::fs::write(data.join(STAMP), text) {
        log::debug!("update check: couldn't save the answer: {e}");
    }
}

/// [`check`], or the answer kept from one under a day ago.
fn check_cached(data: Option<&Path>) -> Result<Option<Update>> {
    let running = current();
    let Some(d) = data else {
        return check();
    };
    let now = now();
    if let Some(latest) = cached(d, now) {
        return Ok(latest.and_then(|v| offer(&running, v)));
    }
    // Stamped before asking, keeping the version last seen: a check that
    // fails, or that outlives a short CLI run (no answer within its 2 s),
    // isn't tried again for a day, and a known newer version stays known.
    let previous = stored(d).and_then(|(_, v)| v);
    store(d, now, previous.as_ref());
    let latest = latest()?;
    store(d, now, latest.as_ref());
    Ok(latest.and_then(|v| offer(&running, v)))
}

/// Asks GitHub now (blocks for up to about 10 s).
pub fn check() -> Result<Option<Update>> {
    Ok(latest()?.and_then(|v| offer(&current(), v)))
}

/// The latest full release's version, from GitHub.
fn latest() -> Result<Option<Version>> {
    let agent = crate::https_agent(Duration::from_secs(5), Duration::from_secs(10));
    let resp = agent
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .context("asking GitHub for the latest release")?;
    let mut body = String::new();
    resp.into_body()
        .into_with_config()
        .limit(MAX_BODY_BYTES)
        .reader()
        .read_to_string(&mut body)
        .context("reading GitHub's answer")?;
    parse_latest(&body)
}

/// The release in GitHub's `releases/latest` answer, if it's a full
/// release newer than `running`.
pub fn newer_than(running: &Version, body: &str) -> Result<Option<Update>> {
    Ok(parse_latest(body)?.and_then(|v| offer(running, v)))
}

/// The version of the full release in GitHub's answer (None: a draft or
/// prerelease, or no release at all).
fn parse_latest(body: &str) -> Result<Option<Version>> {
    let v: serde_json::Value = serde_json::from_str(body).context("GitHub's answer isn't JSON")?;
    if v["draft"].as_bool() != Some(false) || v["prerelease"].as_bool() != Some(false) {
        // `latest` never gives either, but a beta is never offered.
        return Ok(None);
    }
    let Some(tag) = v["tag_name"].as_str() else {
        bail!("GitHub's answer has no tag_name");
    };
    let latest = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .with_context(|| format!("the latest release's tag {tag:?} isn't a version"))?;
    if !latest.pre.is_empty() {
        return Ok(None);
    }
    Ok(Some(latest))
}

/// `latest`, if it's newer than `running`. Build metadata (`+...`) is
/// ignored: 0.3.8+1 isn't newer than 0.3.8.
fn offer(running: &Version, mut latest: Version) -> Option<Update> {
    latest.build = semver::BuildMetadata::EMPTY;
    let mut running = running.clone();
    running.build = semver::BuildMetadata::EMPTY;
    if !latest.pre.is_empty() || latest <= running {
        return None;
    }
    Some(Update {
        // From the parsed version, so it's only ever this repository's page.
        url: format!("https://github.com/{REPO}/releases/tag/v{latest}"),
        version: latest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(tag: &str, prerelease: bool, draft: bool) -> String {
        serde_json::json!({
            "tag_name": tag,
            "prerelease": prerelease,
            "draft": draft,
            "html_url": "https://example.com/elsewhere",
        })
        .to_string()
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn newer_release_is_offered_with_its_page() {
        let u = newer_than(&v("0.3.7"), &body("v0.4.0", false, false))
            .unwrap()
            .unwrap();
        assert_eq!(u.version, v("0.4.0"));
        assert_eq!(
            u.url,
            "https://github.com/bca3244/Virtual-Pinball-Audio-Extraction-Tool/releases/tag/v0.4.0"
        );
        // Tags without the v work too.
        assert!(newer_than(&v("0.3.7"), &body("0.3.10", false, false))
            .unwrap()
            .is_some());
    }

    #[test]
    fn same_or_older_is_not_offered() {
        for tag in ["v0.3.7", "v0.3.6", "v0.2.99"] {
            assert_eq!(
                newer_than(&v("0.3.7"), &body(tag, false, false)).unwrap(),
                None
            );
        }
        // A beta of the next version is newer than the last full release.
        assert_eq!(
            newer_than(&v("0.3.8-beta.1"), &body("v0.3.7", false, false)).unwrap(),
            None
        );
        // ... but not than the full release it leads to.
        assert!(
            newer_than(&v("0.3.8-beta.1"), &body("v0.3.8", false, false))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn prereleases_and_drafts_are_never_offered() {
        let r = v("0.3.7");
        assert_eq!(newer_than(&r, &body("v0.4.0", true, false)).unwrap(), None);
        assert_eq!(newer_than(&r, &body("v0.4.0", false, true)).unwrap(), None);
        assert_eq!(
            newer_than(&r, &body("v0.4.0-beta.1", false, false)).unwrap(),
            None
        );
    }

    #[test]
    fn odd_answers_are_errors_not_offers() {
        let r = v("0.3.7");
        assert!(newer_than(&r, "<html>rate limited</html>").is_err());
        assert!(newer_than(&r, r#"{"message":"Not Found"}"#).is_ok_and(|u| u.is_none()));
        assert!(newer_than(&r, &body("latest", false, false)).is_err());
        assert!(newer_than(&r, &body("v1.0.0/../../evil", false, false)).is_err());
    }

    #[test]
    fn build_metadata_is_not_newer() {
        assert_eq!(
            newer_than(&v("0.3.8"), &body("v0.3.8+1", false, false)).unwrap(),
            None
        );
        assert_eq!(
            newer_than(&v("0.3.8+local"), &body("v0.3.8", false, false)).unwrap(),
            None
        );
        let u = newer_than(&v("0.3.8"), &body("v0.3.9+1", false, false))
            .unwrap()
            .unwrap();
        assert!(u.url.ends_with("/releases/tag/v0.3.9"));
    }

    #[test]
    fn answer_is_kept_for_a_day() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        let day = EVERY.as_secs();
        assert_eq!(cached(p, 1000), None);
        std::fs::write(p.join(STAMP), "1000\n0.4.0\n").unwrap();
        assert_eq!(cached(p, 1000 + day - 1), Some(Some(v("0.4.0"))));
        assert_eq!(cached(p, 1000 + day), None);
        // Clock set back: asked again.
        assert_eq!(cached(p, 999), None);
        std::fs::write(p.join(STAMP), "1000\n\n").unwrap();
        assert_eq!(cached(p, 1001), Some(None));
        std::fs::write(p.join(STAMP), "junk").unwrap();
        assert_eq!(cached(p, 1001), None);
    }

    #[test]
    fn store_round_trips() {
        let d = tempfile::tempdir().unwrap();
        store(d.path(), 5, Some(&v("0.4.0")));
        assert_eq!(stored(d.path()), Some((5, Some(v("0.4.0")))));
        store(d.path(), 6, None);
        assert_eq!(stored(d.path()), Some((6, None)));
    }

    #[test]
    fn api_names_the_repo() {
        assert!(API.contains(REPO));
    }

    #[test]
    fn running_version_parses() {
        let _ = current();
    }
}
