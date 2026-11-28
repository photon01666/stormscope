//! GitHub Releases update check + Android APK download.
//!
//! The app is sideloaded, so the update path is intentionally simple: ask the
//! public GitHub API for the newest release, compare its tag with the running
//! version, then download the `*-android.apk` asset. The Android shell hands
//! the file to the system package installer.

use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::time::Duration;

const RELEASES_LATEST: &str = "https://api.github.com/repos/photon01666/stormscope/releases/latest";
const USER_AGENT: &str = concat!("stormscope/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub version: String,
    pub asset_url: String,
    pub page_url: String,
    pub notes: String,
}

/// Check GitHub for a newer release. `None` means the running version is
/// current. Errors are returned for the UI to show (offline, rate limit, …).
pub fn check_latest(current: &str, asset_suffix: &str) -> Result<Option<UpdateInfo>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(USER_AGENT)
        .build()
        .context("building the update client")?;
    let response = client
        .get(RELEASES_LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("contacting GitHub")?;
    if !response.status().is_success() {
        bail!("GitHub release check failed (HTTP {})", response.status());
    }
    let release: serde_json::Value = response.json().context("reading the release JSON")?;
    let tag = release
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let latest = tag.trim_start_matches('v');
    if latest.is_empty() || !is_newer(latest, current) {
        return Ok(None);
    }
    let assets = release
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let asset = assets
        .iter()
        .find(|asset| {
            asset
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| name.ends_with(asset_suffix))
        })
        .with_context(|| format!("the latest release has no {asset_suffix} asset"))?;
    let asset_url = asset
        .get("browser_download_url")
        .and_then(serde_json::Value::as_str)
        .context("the APK asset has no download URL")?
        .to_string();
    let page_url = release
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("https://github.com/photon01666/stormscope/releases")
        .to_string();
    let notes = release
        .get("body")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Some(UpdateInfo {
        version: latest.to_string(),
        asset_url,
        page_url,
        notes,
    }))
}

fn is_allowed_update_url(url: &reqwest::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".github.com")
        || host == "githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

fn valid_filename_component(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// Download an update asset into the app cache and return its path. The magic
/// check stops an HTML error page or truncated file from being handed to an
/// installer.
pub fn download_asset(url: &str, version: &str, suffix: &str) -> Result<PathBuf> {
    if !valid_filename_component(version) || !valid_filename_component(suffix) {
        bail!("invalid update filename component");
    }
    let parsed = reqwest::Url::parse(url).context("parsing the update URL")?;
    if !is_allowed_update_url(&parsed) {
        bail!("refusing to download update from untrusted URL");
    }
    let dir = crate::cache::DiskCache::default_root().join("updates");
    std::fs::create_dir_all(&dir).context("creating the update directory")?;
    let path = dir.join(format!("stormscope-{version}-{suffix}"));
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if !is_allowed_update_url(attempt.url()) {
            attempt.error("redirect to untrusted host or non-HTTPS URL")
        } else {
            attempt.follow()
        }
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(300))
        .redirect(redirect)
        .user_agent(USER_AGENT)
        .build()
        .context("building the update download client")?;
    let response = client
        .get(parsed)
        .send()
        .context("downloading the update asset")?;
    if !response.status().is_success() {
        bail!("update download failed (HTTP {})", response.status());
    }
    let expected_len = response.content_length();
    let bytes = response.bytes().context("reading the update asset")?;
    if let Some(expected) = expected_len
        && bytes.len() as u64 != expected
    {
        bail!(
            "update download truncated ({} of {} bytes)",
            bytes.len(),
            expected
        );
    }
    let valid_magic = if suffix.ends_with(".apk") {
        bytes.starts_with(b"PK\x03\x04")
    } else if suffix.ends_with(".exe") {
        bytes.starts_with(b"MZ")
    } else if suffix.ends_with(".AppImage") {
        bytes.starts_with(b"\x7fELF")
    } else {
        true
    };
    if bytes.len() < 1_000_000 || !valid_magic {
        bail!("the downloaded file is not a valid installer");
    }
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".stormscope-{version}-{suffix}.{}.{seq}.part",
        std::process::id()
    ));
    if let Err(e) = std::fs::write(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).context("writing the update to the cache");
    }
    Ok(path)
}

/// Compare dotted numeric versions (`1.5.10` > `1.5.9`), treating prereleases
/// (`-beta`, `-rc.1`) as older than their matching final release.
fn is_newer(candidate: &str, current: &str) -> bool {
    let (a, a_pre) = version_parts(candidate);
    let (b, b_pre) = version_parts(current);
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    // Equal numeric core: a final release is newer than a prerelease.
    match (a_pre, b_pre) {
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(ap), Some(bp)) => ap > bp,
        (None, None) => false,
    }
}

fn version_parts(version: &str) -> (Vec<u64>, Option<&str>) {
    // Cargo only accepts three-part semver, so a hotfix release is built as
    // `1.9.7+1` but tagged `1.9.7.1`. Strip any `-prerelease` before splitting
    // on `.` so `1.5.11-rc.1` does not parse as a 4th numeric component.
    let trimmed = version.trim().trim_start_matches('v');
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (trimmed, None),
    };
    let nums = core
        .replace('+', ".")
        .split('.')
        .map(|part| {
            part.split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or("0")
                .parse()
                .unwrap_or(0)
        })
        .collect();
    (nums, pre)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering_is_numeric() {
        assert!(is_newer("1.5.10", "1.5.9"));
        assert!(is_newer("1.5.11", "1.5.10"));
        assert!(is_newer("1.6.0", "1.5.99"));
        assert!(is_newer("1.9.7.1", "1.9.7"));
        assert!(!is_newer("1.9.7.1", "1.9.7+1"));
        assert!(is_newer("1.9.7.2", "1.9.7+1"));
        assert!(!is_newer("1.5.11", "1.5.11"));
        assert!(!is_newer("1.5.9", "1.5.10"));
        assert!(!is_newer("v1.5.11-beta", "1.5.11"));
    }
}
