//! Self-update from GitHub Releases with separate Stable (`vX.Y.Z`) and
//! Nightly (`nightly-YYYYMMDD-HHMMSS-<sha>`) channels.
//!
//! Check: fetch recent GitHub Releases and pick the best candidate for the
//! chosen channel without ever comparing `published_at` across channels.
//! Install: download `SHA256SUMS.txt` and `SHA256SUMS.sig`, verify the OpenSSH
//! `SSHSIG` Ed25519 signature fail-closed against the channel's compiled-in
//! public key and namespace, download and SHA-256 verify the app archive, check
//! the bundle identifier, version and code signature, then swap the app bundle
//! in place. The caller relaunches.

use anyhow::{Context, Result, bail};
use kgui_core::build_info;
use kgui_core::env::{command, output_within, run, run_within};
use kgui_core::settings::UpdateChannel;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BUNDLE_ID: &str = "io.github.alexvikman.kamal-gui";
const SUMS_ASSET: &str = "SHA256SUMS.txt";
const SIG_ASSET: &str = "SHA256SUMS.sig";
const NOTES_ASSET: &str = "RELEASE_NOTES.md";
const MAX_META_BYTES: usize = 2 * 1024 * 1024;

/// OpenSSH `SSHSIG` namespace used to sign stable `vX.Y.Z` release `SHA256SUMS.txt` files.
pub const RELEASE_SIG_NAMESPACE: &str = "kamal-gui-release";
/// OpenSSH `SSHSIG` namespace used to sign rolling `nightly` `SHA256SUMS.txt` files.
pub const NIGHTLY_SIG_NAMESPACE: &str = "kamal-gui-nightly";

/// Trusted Ed25519 public keys (`ssh-ed25519 AAAA...`) authorized to sign stable `vX.Y.Z`
/// releases.
pub const RELEASE_KEYS: &[&str] = &["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMQUPl0bfFaYNXYvaFx5Jysc/eZpq/iIOT9FNwVF5fKy"];

/// Trusted Ed25519 public keys (`ssh-ed25519 AAAA...`) authorized to sign rolling `nightly`
/// pre-releases. Kept separate from [`RELEASE_KEYS`] so CI nightly credentials can never forge a
/// stable release.
pub const NIGHTLY_KEYS: &[&str] = &["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILEnQ6DNpzj2/uZcxjco0by7vZNBIRFfepi8fxBo5HKp"];

/// Returns the `(namespace, trusted_keys)` pair required to verify `release`.
pub fn signing_policy_for(release: &Release) -> (&'static str, &'static [&'static str]) {
    if release.is_nightly() { (NIGHTLY_SIG_NAMESPACE, NIGHTLY_KEYS) } else { (RELEASE_SIG_NAMESPACE, RELEASE_KEYS) }
}

/// Verify an OpenSSH `SSHSIG` signature (`SHA256SUMS.sig`) over `sums_bytes` under `namespace`
/// against one of the trusted `allowed_keys` (Ed25519 only). Fails closed when `allowed_keys` is
/// empty.
pub fn verify_checksums_signature(
    sums_bytes: &[u8],
    sig_bytes: &[u8],
    namespace: &str,
    allowed_keys: &[&str],
) -> Result<()> {
    if allowed_keys.is_empty() {
        bail!("in-app updates are disabled: no trusted signing keys configured for namespace '{namespace}'");
    }
    let sig = ssh_key::SshSig::from_pem(sig_bytes).context("failed to parse SHA256SUMS.sig as OpenSSH SSHSIG")?;
    if sig.namespace() != namespace {
        bail!("SHA256SUMS.sig namespace mismatch (expected '{namespace}', got '{}')", sig.namespace());
    }
    for key_str in allowed_keys {
        let Ok(pk) = key_str.parse::<ssh_key::PublicKey>() else {
            continue;
        };
        if !matches!(pk.algorithm(), ssh_key::Algorithm::Ed25519) {
            continue;
        }
        if pk.verify(namespace, sums_bytes, &sig).is_ok() {
            return Ok(());
        }
    }
    bail!("SHA256SUMS.sig failed Ed25519 signature verification against trusted keys")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag_name: String,
    pub title: String,
    /// Commit or ref the release was built from.
    pub target_commitish: String,
    pub published_at: String,
    pub draft: bool,
    pub prerelease: bool,
    pub url: String,
    /// Signed in-app release notes (the section above `---` in `RELEASE_NOTES.md`),
    /// populated only after Ed25519 `SHA256SUMS.sig` + SHA-256 verification succeeds.
    pub notes: Option<String>,
    assets: Vec<ReleaseAsset>,
}

impl Release {
    pub fn is_nightly(&self) -> bool {
        self.tag_name == "nightly" || self.tag_name.starts_with("nightly-")
    }

    pub fn nightly_short_sha(&self) -> Option<String> {
        parse_nightly_tag(&self.tag_name, &self.target_commitish).map(|(_, sha)| sha)
    }

    /// Version token used in asset filenames: `"nightly"` or `"0.1.0"`.
    pub fn asset_version(&self) -> &str {
        if self.is_nightly() { "nightly" } else { parse_semver_tag(&self.tag_name).unwrap_or(&self.tag_name) }
    }

    pub fn zip_asset_name(&self) -> String {
        if self.is_nightly() {
            if self.tag_name == "nightly" {
                "KamalGUI-nightly-macos-universal.zip".to_string()
            } else if let Some(short) = self.nightly_short_sha() {
                format!("KamalGUI-nightly-{short}-macos-universal.zip")
            } else {
                "KamalGUI-nightly-macos-universal.zip".to_string()
            }
        } else {
            format!("KamalGUI-{}-macos-universal.zip", self.asset_version())
        }
    }

    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            self.title.clone()
        } else if self.is_nightly() {
            match self.nightly_short_sha() {
                Some(short) => format!("Nightly ({short})"),
                None => "Nightly".into(),
            }
        } else {
            format!("Kamal GUI {}", self.tag_name)
        }
    }

    /// Whether installing this release switches between Stable and Nightly.
    pub fn is_channel_switch(&self) -> bool {
        self.is_nightly() != build_info::is_nightly()
    }

    /// Decide whether this release should be offered to a running build on `channel`.
    pub fn is_update_for(
        &self,
        running_semver: &str,
        running_nightly_commit: Option<&str>,
        channel: UpdateChannel,
    ) -> bool {
        if self.draft {
            return false;
        }
        let running_short = running_nightly_commit.and_then(short_sha);
        match channel {
            UpdateChannel::Stable => {
                if self.is_nightly() || self.prerelease || parse_semver_tag(&self.tag_name).is_none() {
                    return false;
                }
                // Switching from Nightly back to Stable offers the latest Stable release
                // even if the base semver matches.
                if running_short.is_some() {
                    return true;
                }
                is_newer_semver(self.asset_version(), running_semver)
            }
            UpdateChannel::Nightly => {
                if self.is_nightly() {
                    match (self.nightly_short_sha(), running_short) {
                        (Some(avail), Some(running)) => avail != running,
                        (Some(_), None) => true,
                        (None, _) => false,
                    }
                } else {
                    if self.prerelease || parse_semver_tag(&self.tag_name).is_none() {
                        return false;
                    }
                    is_newer_semver(self.asset_version(), running_semver)
                }
            }
        }
    }

    pub fn is_available_for_current(&self, channel: UpdateChannel) -> bool {
        self.is_update_for(build_info::SEMVER, build_info::nightly_commit(), channel)
    }

    pub fn compare_url(&self) -> Option<String> {
        if build_info::SHA == "unknown" {
            return None;
        }
        let target = if self.is_nightly() {
            is_full_sha(&self.target_commitish).then_some(self.target_commitish.as_str())?
        } else {
            self.tag_name.as_str()
        };
        if commits_match(build_info::SHA, target) {
            return None;
        }
        Some(format!("{}/compare/{}...{}", build_info::repo_url(), build_info::SHA, target))
    }

    fn find_asset(&self, name: &str) -> Result<&ReleaseAsset> {
        let asset = self
            .assets
            .iter()
            .find(|a| a.name == name)
            .with_context(|| format!("release {} has no {name}", self.tag_name))?;
        validate_asset_url(&asset.browser_download_url, name)?;
        Ok(asset)
    }
}

/// Outcome of checking GitHub Releases for a specific channel.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub channel: UpdateChannel,
    pub candidate: Option<Release>,
}

impl CheckResult {
    /// Returns the candidate release only when it should be offered as an update
    /// or channel switch for the running build.
    pub fn available_update(&self) -> Option<&Release> {
        self.candidate.as_ref().filter(|r| r.is_available_for_current(self.channel))
    }
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    target_commitish: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    html_url: String,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
}

/// First 7 lowercase hex characters of a commit SHA, if valid.
pub fn short_sha(sha: &str) -> Option<String> {
    let sha = sha.trim();
    (sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sha[..7].to_ascii_lowercase())
}

fn is_full_sha(sha: &str) -> bool {
    let sha = sha.trim();
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn commits_match(a: &str, b: &str) -> bool {
    let a = a.trim().to_ascii_lowercase();
    let b = b.trim().to_ascii_lowercase();
    let valid = |s: &str| s.len() >= 7 && s.bytes().all(|c| c.is_ascii_hexdigit());
    if !valid(&a) || !valid(&b) {
        return false;
    }
    let prefix = a.len().min(b.len());
    a[..prefix] == b[..prefix]
}

/// Parse an immutable nightly tag (`nightly-YYYYMMDD-HHMMSS-<sha>`) or legacy `nightly` tag
/// into a deterministic lexicographical sort key and 7-char lowercase commit SHA.
pub fn parse_nightly_tag(tag: &str, target_commitish: &str) -> Option<(String, String)> {
    if tag == "nightly" {
        return Some(("0".to_string(), short_sha(target_commitish)?));
    }
    let rest = tag.strip_prefix("nightly-")?;
    let parts: Vec<&str> = rest.split('-').collect();
    if parts.len() == 3
        && parts[0].len() == 8
        && parts[0].bytes().all(|b| b.is_ascii_digit())
        && parts[1].len() == 6
        && parts[1].bytes().all(|b| b.is_ascii_digit())
        && let Some(commit) = short_sha(parts[2])
    {
        Some((format!("1-{}-{}", parts[0], parts[1]), commit))
    } else {
        None
    }
}

/// Parse a `vX.Y.Z` tag into `"X.Y.Z"`.
pub fn parse_semver_tag(tag: &str) -> Option<&str> {
    let ver = tag.strip_prefix('v')?;
    let parts: Vec<&str> = ver.split('.').collect();
    if parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        Some(ver)
    } else {
        None
    }
}

fn semver_tuple(ver: &str) -> (u64, u64, u64) {
    let mut parts = ver.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

pub fn is_newer_semver(candidate: &str, current: &str) -> bool {
    semver_tuple(candidate) > semver_tuple(current)
}

fn validate_release_url(url: &str) -> Result<()> {
    let expected = format!("{}/releases/", build_info::repo_url());
    anyhow::ensure!(url.starts_with(&expected), "unexpected release address: {url}");
    Ok(())
}

fn validate_asset_url(url: &str, name: &str) -> Result<()> {
    let downloads = format!("{}/releases/download/", build_info::repo_url());
    anyhow::ensure!(url.starts_with(&downloads), "unexpected download address for {name}: {url}");
    Ok(())
}

fn parse_releases(json: &str) -> Result<Vec<Release>> {
    let api: Vec<ApiRelease> = serde_json::from_str(json).context("unexpected response from GitHub")?;
    let mut releases = Vec::with_capacity(api.len());
    for r in api {
        validate_release_url(&r.html_url)?;
        let assets = r
            .assets
            .into_iter()
            .map(|a| ReleaseAsset { name: a.name, browser_download_url: a.browser_download_url })
            .collect();
        releases.push(Release {
            tag_name: r.tag_name,
            title: r.name.unwrap_or_default(),
            target_commitish: r.target_commitish,
            published_at: r.published_at.unwrap_or_default(),
            draft: r.draft,
            prerelease: r.prerelease,
            url: r.html_url,
            notes: None,
            assets,
        });
    }
    Ok(releases)
}

/// Select the best candidate release from a GitHub Releases list for `channel`.
///
/// Channels are strictly separated and never compared by `published_at`:
/// - `Stable` chooses only the highest semver among published, non-draft,
///   non-prerelease `vX.Y.Z` tags.
/// - `Nightly` always chooses the newest published nightly pre-release (ordered
///   deterministically by its embedded tag timestamp, never `published_at`),
///   falling back to the latest `Stable` release only if no published nightly
///   release exists at all.
pub fn select_release_for_channel(releases: &[Release], channel: UpdateChannel) -> Option<Release> {
    let stable = releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease && parse_semver_tag(&r.tag_name).is_some())
        .max_by_key(|r| semver_tuple(r.asset_version()))
        .cloned();

    if channel == UpdateChannel::Stable {
        return stable;
    }

    let nightly_releases: Vec<&Release> = releases.iter().filter(|r| !r.draft && r.is_nightly()).collect();
    if !nightly_releases.is_empty() {
        return nightly_releases
            .into_iter()
            .filter_map(|r| parse_nightly_tag(&r.tag_name, &r.target_commitish).map(|(order, _)| (order, r)))
            .max_by(|(a, _), (b, _)| a.cmp(b))
            .map(|(_, r)| r.clone());
    }

    stable
}

/// A macOS system tool by absolute path, so the updater doesn't depend on
/// what happens to come first on PATH.
fn system(tool: &str) -> std::process::Command {
    std::process::Command::new(format!("/usr/bin/{tool}"))
}

/// curl that only speaks HTTPS, also when following redirects.
fn curl() -> std::process::Command {
    let mut c = system("curl");
    c.args(["--proto", "=https", "--proto-redir", "=https", "-fsSL"]);
    c
}

/// `0.1.0-nightly.42` → 42 (the CI run that built it). None for stable/dev builds.
fn nightly_number(version: &str) -> Option<u64> {
    version.rsplit_once("-nightly.")?.1.parse().ok()
}

/// Verify that an unpacked nightly bundle's `KguiNightlyCommit` matches the release's commit.
fn check_install_nightly_commit(release: &Release, plist_commit: Option<&str>) -> Result<()> {
    if !release.is_nightly() {
        return Ok(());
    }
    let expected = release.nightly_short_sha().context("nightly release has no valid commit SHA")?;
    match plist_commit.and_then(short_sha) {
        Some(actual) if actual == expected => Ok(()),
        Some(actual) => {
            bail!("downloaded nightly bundle commit ({actual}) does not match release commit ({expected})")
        }
        None if release.tag_name == "nightly" => Ok(()),
        None => bail!("downloaded nightly bundle is missing KguiNightlyCommit"),
    }
}

/// Prevent same-channel downgrades while allowing explicit channel switches
/// (`Stable ↔ Nightly`) and local development builds.
fn check_install_version(
    release: &Release,
    unpacked_version: &str,
    running_version: &str,
    running_semver: &str,
    running_nightly_commit: Option<&str>,
) -> Result<()> {
    if release.is_nightly() {
        let Some(new_n) = nightly_number(unpacked_version) else {
            bail!("expected a nightly build in the download, got {unpacked_version}");
        };
        if running_nightly_commit.is_some()
            && let Some(installed_n) = nightly_number(running_version)
            && new_n < installed_n
        {
            bail!("the download ({unpacked_version}) is older than this version ({running_version}); not installing");
        }
        return Ok(());
    }

    let expected_ver = release.asset_version();
    if unpacked_version != expected_ver {
        bail!("downloaded bundle version ({unpacked_version}) does not match release {expected_ver}");
    }
    if running_nightly_commit.is_none()
        && !running_version.ends_with("-dev")
        && semver_tuple(unpacked_version) < semver_tuple(running_semver)
    {
        bail!("the download ({unpacked_version}) is older than this version ({running_version}); not installing");
    }
    Ok(())
}

/// Return only the in-app release notes portion: everything above the first
/// standalone `---` horizontal rule separator (excluding install/verify sections).
pub fn in_app_release_notes(markdown: &str) -> Option<String> {
    let mut lines = Vec::new();
    for line in markdown.lines() {
        if line.trim() == "---" {
            break;
        }
        lines.push(line);
    }
    let text = lines.join("\n");
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Verify `RELEASE_NOTES.md` against the Ed25519-signed `SHA256SUMS.txt` + `SHA256SUMS.sig`
/// and return the in-app portion above `---`. Returns `None` on any signature, checksum, or
/// encoding failure (fail closed).
pub fn verify_signed_notes(
    sums_bytes: &[u8],
    sig_bytes: &[u8],
    notes_bytes: &[u8],
    namespace: &str,
    allowed_keys: &[&str],
) -> Option<String> {
    verify_checksums_signature(sums_bytes, sig_bytes, namespace, allowed_keys).ok()?;
    let sums_text = std::str::from_utf8(sums_bytes).ok()?;
    let expected = expected_digest(sums_text, NOTES_ASSET).ok()?;
    if sha256_hex(notes_bytes) != expected {
        return None;
    }
    let notes_text = std::str::from_utf8(notes_bytes).ok()?;
    in_app_release_notes(notes_text)
}

fn download_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let max_arg = max_bytes.to_string();
    let out = output_within(
        curl().args(["--max-time", "15", "--max-filesize", &max_arg, "-H", "User-Agent: kamal-gui", url]),
        Duration::from_secs(20),
    )?;
    if !out.status.success() {
        bail!("download failed: {url}");
    }
    if out.stdout.len() > max_bytes {
        bail!("download exceeded maximum allowed size ({max_bytes} bytes)");
    }
    Ok(out.stdout)
}

/// Download and cryptographically verify `RELEASE_NOTES.md` for `release`.
/// Never trusts unsigned GitHub release text.
fn fetch_verified_notes(release: &Release) -> Option<String> {
    let (namespace, allowed_keys) = signing_policy_for(release);
    if allowed_keys.is_empty() {
        return None;
    }
    let sums_asset = release.find_asset(SUMS_ASSET).ok()?;
    let sig_asset = release.find_asset(SIG_ASSET).ok()?;
    let notes_asset = release.find_asset(NOTES_ASSET).ok()?;
    let sums_bytes = download_bytes(&sums_asset.browser_download_url, MAX_META_BYTES).ok()?;
    let sig_bytes = download_bytes(&sig_asset.browser_download_url, MAX_META_BYTES).ok()?;
    let notes_bytes = download_bytes(&notes_asset.browser_download_url, MAX_META_BYTES).ok()?;
    verify_signed_notes(&sums_bytes, &sig_bytes, &notes_bytes, namespace, allowed_keys)
}

/// Query GitHub Releases for the best candidate on `channel` (public API, no login needed).
pub fn check(channel: UpdateChannel) -> Result<CheckResult> {
    let url = format!("https://api.github.com/repos/{}/releases?per_page=30", build_info::REPO);
    let json = run_within(
        curl().args([
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: kamal-gui",
            &url,
        ]),
        Duration::from_secs(25),
    )
    .map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("Could not resolve host") || msg.contains("timed out") {
            anyhow::anyhow!("GitHub can't be reached right now (offline?)")
        } else {
            e.context("could not reach GitHub")
        }
    })?;
    let releases = parse_releases(&json)?;
    let mut candidate = select_release_for_channel(&releases, channel);
    if let Some(release) = candidate.as_mut()
        && release.is_available_for_current(channel)
    {
        release.notes = fetch_verified_notes(release);
    }
    Ok(CheckResult { channel, candidate })
}

/// `/Applications/Kamal GUI.app` when running from an app bundle; None for
/// `cargo run` builds, which can't update themselves.
pub fn current_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    bundle_of(&exe)
}

fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension().is_some_and(|e| e == "app"))
    .then(|| bundle.to_path_buf())
}

/// Expected 64-hex SHA-256 digest for `file_name` from a `SHA256SUMS.txt` listing.
fn expected_digest(sums: &str, file_name: &str) -> Result<String> {
    for raw_line in sums.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(digest) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        if name.trim_start_matches('*') == file_name {
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("malformed SHA-256 digest in {SUMS_ASSET} for {file_name}");
            }
            return Ok(digest.to_ascii_lowercase());
        }
    }
    bail!("{SUMS_ASSET} doesn't list {file_name}")
}

fn sha256(path: &Path) -> Result<String> {
    let out = run(system("shasum").args(["-a", "256"]).arg(path))?;
    out.split_whitespace().next().map(str::to_lowercase).context("shasum printed nothing")
}

fn download(url: &str, to: &Path) -> Result<()> {
    run(curl().args(["--max-time", "600", "-H", "User-Agent: kamal-gui", "-o"]).arg(to).arg(url))
        .with_context(|| format!("download failed: {url}"))?;
    Ok(())
}

/// Download, verify and install `release` over the running app bundle.
/// `step` is told what's happening. Returns the bundle path to relaunch.
pub fn install(release: &Release, step: &dyn Fn(&str)) -> Result<PathBuf> {
    let bundle = current_bundle().context("this is a development build; updates install into Kamal GUI.app")?;
    install_into(release, &bundle, step)?;
    Ok(bundle)
}

/// Replace the app bundle at `bundle` with `release`.
pub fn install_into(release: &Release, bundle: &Path, step: &dyn Fn(&str)) -> Result<()> {
    let (_, allowed_keys) = signing_policy_for(release);
    if allowed_keys.is_empty() {
        bail!("in-app installation requires compiled-in signing keys; download the app from GitHub Releases instead");
    }
    let parent = bundle.parent().context("app bundle has no parent folder")?;
    // Work next to the bundle so the final swap is a rename on one volume.
    let work = parent.join(format!(".kamal-gui-update-{}", std::process::id()));
    if work.symlink_metadata().is_ok() {
        std::fs::remove_dir_all(&work)?;
    }
    // /Applications is writable by every admin user. Create the folder
    // ourselves (fail if something appears in its place) and keep it private,
    // so nothing can be swapped in between verifying and installing.
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&work)
        .with_context(|| format!("can't write to {} (move the app somewhere you can write to)", parent.display()))?;
    let result = install_in(release, bundle, &work, step);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn install_in(release: &Release, bundle: &Path, work: &Path, step: &dyn Fn(&str)) -> Result<()> {
    let (namespace, allowed_keys) = signing_policy_for(release);
    let zip_name = release.zip_asset_name();
    let zip_asset = release.find_asset(&zip_name)?;
    let sums_asset = release.find_asset(SUMS_ASSET)?;
    let sig_asset = release.find_asset(SIG_ASSET)?;

    let zip = work.join(&zip_name);
    let sums = work.join(SUMS_ASSET);
    let sig = work.join(SIG_ASSET);

    step("Verifying signature…");
    download(&sums_asset.browser_download_url, &sums)?;
    download(&sig_asset.browser_download_url, &sig)?;
    let sums_bytes = std::fs::read(&sums)?;
    let sig_bytes = std::fs::read(&sig)?;
    verify_checksums_signature(&sums_bytes, &sig_bytes, namespace, allowed_keys)?;

    let listing = std::str::from_utf8(&sums_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
    let expected = expected_digest(listing, &zip_name)?;

    step("Downloading…");
    download(&zip_asset.browser_download_url, &zip)?;

    step("Verifying checksum…");
    let actual = sha256(&zip)?;
    if actual != expected {
        bail!("checksum mismatch for {zip_name}: expected {expected}, got {actual}");
    }

    step("Unpacking…");
    let extract = work.join("extract");
    run(system("ditto").args(["-x", "-k"]).arg(&zip).arg(&extract))?;
    let new_app = extract.join("Kamal GUI.app");
    let plist = new_app.join("Contents/Info.plist");
    let id = run(command("/usr/libexec/PlistBuddy").args(["-c", "Print :CFBundleIdentifier"]).arg(&plist))?;
    if id.trim() != BUNDLE_ID {
        bail!("unexpected bundle id {id:?} in the download");
    }
    let version =
        run(command("/usr/libexec/PlistBuddy").args(["-c", "Print :CFBundleShortVersionString"]).arg(&plist))?;
    let plist_commit =
        run(command("/usr/libexec/PlistBuddy").args(["-c", "Print :KguiNightlyCommit"]).arg(&plist)).ok();
    check_install_nightly_commit(release, plist_commit.as_deref().map(str::trim))?;
    check_install_version(
        release,
        version.trim(),
        build_info::VERSION,
        build_info::SEMVER,
        build_info::nightly_commit(),
    )?;
    // The app is ad-hoc signed (no Apple Developer ID to pin a Team ID to), so
    // this checks integrity and identifier; authenticity is established by the
    // Ed25519 SSHSIG verification of SHA256SUMS.txt above.
    let requirement = format!("-R=identifier \"{BUNDLE_ID}\"");
    run(system("codesign").args(["--verify", "--deep", "--strict", &requirement]).arg(&new_app))
        .context("the downloaded app's signature is invalid")?;

    step("Installing…");
    let old = work.join("previous.app");
    std::fs::rename(bundle, &old).context("could not move the current app aside")?;
    if let Err(e) = std::fs::rename(&new_app, bundle) {
        let _ = std::fs::rename(&old, bundle);
        return Err(e).context("could not move the new app into place");
    }
    Ok(())
}

/// Start the (new) app and let the caller close this one.
pub fn relaunch(bundle: &Path) -> Result<()> {
    std::process::Command::new("/usr/bin/open").arg("-n").arg(bundle).spawn().context("could not relaunch")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_release(tag: &str, commit: &str, prerelease: bool, draft: bool, published_at: &str) -> Release {
        let zip_name = if tag == "nightly" {
            "KamalGUI-nightly-macos-universal.zip".to_string()
        } else if let Some((_, sha)) = parse_nightly_tag(tag, commit) {
            format!("KamalGUI-nightly-{sha}-macos-universal.zip")
        } else {
            let ver = parse_semver_tag(tag).unwrap_or(tag);
            format!("KamalGUI-{ver}-macos-universal.zip")
        };
        let dl = format!("https://github.com/{}/releases/download/{tag}", build_info::REPO);
        Release {
            tag_name: tag.to_string(),
            title: tag.to_string(),
            target_commitish: commit.to_string(),
            published_at: published_at.to_string(),
            draft,
            prerelease,
            url: format!("https://github.com/{}/releases/tag/{tag}", build_info::REPO),
            notes: None,
            assets: vec![
                ReleaseAsset { name: zip_name.clone(), browser_download_url: format!("{dl}/{zip_name}") },
                ReleaseAsset { name: SUMS_ASSET.to_string(), browser_download_url: format!("{dl}/{SUMS_ASSET}") },
                ReleaseAsset { name: SIG_ASSET.to_string(), browser_download_url: format!("{dl}/{SIG_ASSET}") },
            ],
        }
    }

    #[test]
    fn select_release_keeps_channels_strictly_separated() {
        let stable_010 = fake_release("v0.1.0", "main", false, false, "2026-12-20T12:08:03Z");
        let stable_020 = fake_release("v0.2.0", "main", false, false, "2026-12-21T12:00:00Z");
        let stable_draft = fake_release("v0.9.0", "main", false, true, "2026-12-22T12:00:00Z");
        let prerelease_rc = fake_release("v0.3.0", "main", true, false, "2026-12-22T12:00:00Z");
        let nightly_legacy =
            fake_release("nightly", "000000001f0468e8facf14cc53a8eeb0abe00f82", true, false, "2026-12-22T17:00:00Z");
        let nightly_older = fake_release(
            "nightly-20261219-090000-1111111",
            "111111101f0468e8facf14cc53a8eeb0abe00f82",
            true,
            false,
            "2026-12-20T19:00:00Z",
        );
        // Newer versioned nightly has an older published_at than both stable_020 and nightly_legacy;
        // selection must use the deterministic tag timestamp, never published_at.
        let nightly_newest = fake_release(
            "nightly-20261220-120000-8878c15",
            "8878c1501f0468e8facf14cc53a8eeb0abe00f82",
            true,
            false,
            "2026-12-18T10:29:58Z",
        );

        let releases = vec![
            stable_010.clone(),
            stable_020.clone(),
            stable_draft,
            prerelease_rc,
            nightly_legacy,
            nightly_older,
            nightly_newest.clone(),
        ];

        // Stable always picks the highest published, non-draft, non-prerelease semver tag.
        let picked_stable = select_release_for_channel(&releases, UpdateChannel::Stable).expect("stable");
        assert_eq!(picked_stable.tag_name, "v0.2.0");

        // Nightly always picks the newest versioned nightly tag even when stable or legacy nightly
        // has a newer published_at.
        let picked_nightly = select_release_for_channel(&releases, UpdateChannel::Nightly).expect("nightly");
        assert_eq!(picked_nightly.tag_name, "nightly-20261220-120000-8878c15");
        assert_eq!(picked_nightly.nightly_short_sha().as_deref(), Some("8878c15"));
        assert_eq!(picked_nightly.zip_asset_name(), "KamalGUI-nightly-8878c15-macos-universal.zip");

        // Nightly falls back to latest stable ONLY when no published nightly release exists
        // (missing or draft-only).
        let draft_nightly = fake_release(
            "nightly-20261220-120000-deadbee",
            "deadbeef12345678901234567890123456789012",
            true,
            true,
            "2026-12-22T12:00:00Z",
        );
        let stable_and_draft_nightly = vec![stable_010.clone(), stable_020.clone(), draft_nightly];
        let fallback = select_release_for_channel(&stable_and_draft_nightly, UpdateChannel::Nightly).expect("fallback");
        assert_eq!(fallback.tag_name, "v0.2.0");

        // When a published nightly release exists with an unparseable tag/commit, do not silently
        // fall back to stable.
        let bad_nightly = fake_release("nightly-invalid", "main", true, false, "2026-12-22T12:00:00Z");
        assert!(select_release_for_channel(&[stable_020, bad_nightly], UpdateChannel::Nightly).is_none());

        // Stable returns None when only nightly exists.
        assert!(select_release_for_channel(&[nightly_newest], UpdateChannel::Stable).is_none());
    }

    #[test]
    fn stable_and_nightly_channel_switching_rules() {
        let stable_020 = fake_release("v0.2.0", "main", false, false, "2026-12-21T08:00:00Z");
        let stable_010 = fake_release("v0.1.0", "main", false, false, "2026-12-19T08:00:00Z");
        let nightly_new = fake_release(
            "nightly-20261220-120000-abcdef1",
            "abcdef1234567890abcdef1234567890abcdef12",
            true,
            false,
            "2026-12-18T09:00:00Z",
        );

        // Stable user sees newer stable, not same stable, not nightly.
        assert!(stable_020.is_update_for("0.1.0", None, UpdateChannel::Stable));
        assert!(!stable_010.is_update_for("0.1.0", None, UpdateChannel::Stable));
        assert!(!nightly_new.is_update_for("0.1.0", None, UpdateChannel::Stable));

        // Stable -> Nightly always offers the newest nightly release.
        assert!(nightly_new.is_update_for("0.1.0", None, UpdateChannel::Nightly));
        assert!(nightly_new.is_update_for("0.2.0", None, UpdateChannel::Nightly));

        // Nightly user on the same commit is up to date; on a different commit gets an update.
        assert!(!nightly_new.is_update_for(
            "0.1.0",
            Some("abcdef1234567890abcdef1234567890abcdef12"),
            UpdateChannel::Nightly,
        ));
        assert!(!nightly_new.is_update_for("0.1.0", Some("abcdef1"), UpdateChannel::Nightly));
        assert!(nightly_new.is_update_for(
            "0.1.0",
            Some("1111111222222233333334444444555555566666"),
            UpdateChannel::Nightly,
        ));

        // Nightly -> Stable always offers latest stable even when semver matches.
        assert!(stable_010.is_update_for("0.1.0", Some("abcdef1"), UpdateChannel::Stable));
        assert!(stable_020.is_update_for("0.2.0", Some("abcdef1"), UpdateChannel::Stable));
    }

    #[test]
    fn per_commit_archive_binding_and_plist_commit_verification() {
        let nightly = fake_release(
            "nightly-20261220-120000-a1b2c3d",
            "a1b2c3d4e5f60708090a0b0c0d0e0f1011121314",
            true,
            false,
            "2026-12-20T12:00:00Z",
        );
        // Validly formatted checksums for an older nightly commit cannot satisfy a newer nightly.
        let older_sums = format!("{}  KamalGUI-nightly-1111111-macos-universal.zip\n", "a".repeat(64));
        assert!(expected_digest(&older_sums, &nightly.zip_asset_name()).is_err());

        let matching_sums = format!("{}  KamalGUI-nightly-a1b2c3d-macos-universal.zip\n", "b".repeat(64));
        assert_eq!(expected_digest(&matching_sums, &nightly.zip_asset_name()).unwrap(), "b".repeat(64));

        // Info.plist KguiNightlyCommit must match on versioned nightly releases.
        assert!(check_install_nightly_commit(&nightly, Some("a1b2c3d4e5f60708090a0b0c0d0e0f1011121314")).is_ok());
        assert!(check_install_nightly_commit(&nightly, Some("a1b2c3d")).is_ok());
        assert!(check_install_nightly_commit(&nightly, Some("deadbee")).is_err());
        assert!(check_install_nightly_commit(&nightly, None).is_err());
    }

    #[test]
    fn parses_releases_and_validates_urls() {
        const SHA: &str = "1272bf9abc1272bf9abc1272bf9abc1272bf9abc";
        const DL: &str = "https://github.com/alexvikman/kamal-gui/releases/download/nightly";
        let json = |zip: &str, html: &str| {
            format!(
                r#"[{{"tag_name":"nightly","name":"Nightly 2026-11-18 (1272bf9)","target_commitish":"{SHA}",
                "published_at":"2026-11-18T19:20:00Z","draft":false,"prerelease":true,
                "html_url":"{html}",
                "assets":[{{"name":"SHA256SUMS.txt","browser_download_url":"{DL}/SHA256SUMS.txt"}},
                          {{"name":"SHA256SUMS.sig","browser_download_url":"{DL}/SHA256SUMS.sig"}},
                          {{"name":"KamalGUI-nightly-macos-universal.zip","browser_download_url":"{zip}"}}]}}]"#
            )
        };
        let zip = format!("{DL}/KamalGUI-nightly-macos-universal.zip");
        let html = "https://github.com/alexvikman/kamal-gui/releases/tag/nightly";
        let releases = parse_releases(&json(&zip, html)).unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].nightly_short_sha().as_deref(), Some("1272bf9"));
        assert_eq!(releases[0].find_asset("KamalGUI-nightly-macos-universal.zip").unwrap().browser_download_url, zip);

        // Untrusted release URL fails parsing.
        assert!(parse_releases(&json(&zip, "https://github.com/evil/x/releases/tag/nightly")).is_err());

        // Untrusted asset download URL fails asset lookup.
        let bad_zip = parse_releases(&json("https://evil.example/app.zip", html)).unwrap();
        assert!(bad_zip[0].find_asset("KamalGUI-nightly-macos-universal.zip").is_err());
        let http_zip =
            parse_releases(&json("http://github.com/alexvikman/kamal-gui/releases/download/nightly/a.zip", html))
                .unwrap();
        assert!(http_zip[0].find_asset("KamalGUI-nightly-macos-universal.zip").is_err());
    }

    #[test]
    fn install_version_guards_same_channel_downgrades_and_allows_channel_switches() {
        let nightly =
            fake_release("nightly", "abcdef1234567890abcdef1234567890abcdef12", true, false, "2026-12-20T09:00:00Z");
        let stable_010 = fake_release("v0.1.0", "main", false, false, "2026-12-20T09:00:00Z");
        let stable_020 = fake_release("v0.2.0", "main", false, false, "2026-12-21T09:00:00Z");

        // Same-channel nightly updates only go forward.
        assert!(
            check_install_version(&nightly, "0.1.0-nightly.43", "0.1.0-nightly.42", "0.1.0", Some("1111111")).is_ok()
        );
        assert!(
            check_install_version(&nightly, "0.1.0-nightly.42", "0.1.0-nightly.42", "0.1.0", Some("1111111")).is_ok()
        );
        assert!(
            check_install_version(&nightly, "0.1.0-nightly.41", "0.1.0-nightly.42", "0.1.0", Some("1111111")).is_err()
        );

        // Same-channel stable updates only go forward and must match release version.
        assert!(check_install_version(&stable_020, "0.2.0", "0.1.0", "0.1.0", None).is_ok());
        assert!(check_install_version(&stable_010, "0.1.0", "0.2.0", "0.2.0", None).is_err());
        assert!(check_install_version(&stable_020, "0.1.0", "0.1.0", "0.1.0", None).is_err());

        // Switching Stable <-> Nightly is allowed in both directions.
        assert!(check_install_version(&nightly, "0.1.0-nightly.1", "0.2.0", "0.2.0", None).is_ok());
        assert!(check_install_version(&stable_010, "0.1.0", "0.1.0-nightly.42", "0.1.0", Some("1111111")).is_ok());

        // Dev builds can install either channel.
        assert!(check_install_version(&nightly, "0.1.0-nightly.1", "0.1.0-dev", "0.1.0", None).is_ok());
        assert!(check_install_version(&stable_010, "0.1.0", "0.1.0-dev", "0.1.0", None).is_ok());
    }

    #[test]
    fn verifies_ed25519_sshsig_and_fails_closed() {
        let kp_a = ssh_key::private::Ed25519Keypair::from_seed(&[0x11u8; 32]);
        let kp_b = ssh_key::private::Ed25519Keypair::from_seed(&[0x22u8; 32]);
        let priv_a = ssh_key::PrivateKey::from(kp_a);
        let pub_a = priv_a.public_key().to_openssh().expect("pub_a openssh");
        let pub_b = ssh_key::PrivateKey::from(kp_b).public_key().to_openssh().expect("pub_b openssh");

        let sums = b"deadbeef  KamalGUI-0.1.0-macos-universal.zip\n";
        let sig = priv_a.sign(RELEASE_SIG_NAMESPACE, ssh_key::HashAlg::Sha512, sums).expect("sign sums");
        let sig_pem = sig.to_pem(ssh_key::LineEnding::LF).expect("pem");

        // Valid signature in expected namespace succeeds.
        assert!(verify_checksums_signature(sums, sig_pem.as_bytes(), RELEASE_SIG_NAMESPACE, &[pub_a.as_str()]).is_ok());

        // Tampered checksums fail.
        let tampered = b"00000000  KamalGUI-0.1.0-macos-universal.zip\n";
        assert!(
            verify_checksums_signature(tampered, sig_pem.as_bytes(), RELEASE_SIG_NAMESPACE, &[pub_a.as_str()]).is_err()
        );

        // Wrong namespace (nightly vs release) fails.
        assert!(
            verify_checksums_signature(sums, sig_pem.as_bytes(), NIGHTLY_SIG_NAMESPACE, &[pub_a.as_str()]).is_err()
        );

        // Wrong trusted key fails.
        assert!(
            verify_checksums_signature(sums, sig_pem.as_bytes(), RELEASE_SIG_NAMESPACE, &[pub_b.as_str()]).is_err()
        );

        // Empty trusted key list fails closed.
        assert!(verify_checksums_signature(sums, sig_pem.as_bytes(), RELEASE_SIG_NAMESPACE, &[]).is_err());

        // Built-in release and nightly public keys parse as distinct Ed25519 keys.
        assert!(!RELEASE_KEYS.is_empty());
        assert!(!NIGHTLY_KEYS.is_empty());
        assert_ne!(RELEASE_KEYS, NIGHTLY_KEYS);
        assert_ne!(RELEASE_SIG_NAMESPACE, NIGHTLY_SIG_NAMESPACE);
        for key_str in RELEASE_KEYS.iter().chain(NIGHTLY_KEYS.iter()) {
            let pk = key_str.parse::<ssh_key::PublicKey>().expect("valid compiled-in openssh public key");
            assert!(matches!(pk.algorithm(), ssh_key::Algorithm::Ed25519));
        }

        // Signing policy routes stable and nightly to separate namespaces and keys.
        let stable = fake_release("v0.1.0", "main", false, false, "2026-12-20T09:00:00Z");
        let nightly = fake_release("nightly", "1234567", true, false, "2026-12-20T09:00:00Z");
        assert_eq!(signing_policy_for(&stable), (RELEASE_SIG_NAMESPACE, RELEASE_KEYS));
        assert_eq!(signing_policy_for(&nightly), (NIGHTLY_SIG_NAMESPACE, NIGHTLY_KEYS));
    }

    #[test]
    fn verifies_signed_release_notes_and_strips_install_footer() {
        let full = "\
Adds separate Stable and Nightly update channels with Ed25519 signature verification.

## Updates

- **Separate channels.** Stable tracks `vX.Y.Z`; Nightly tracks `nightly`.
- **Signed checksums.** Verifies `SHA256SUMS.sig` fail-closed before installing.

---

## Install

1. Download `KamalGUI-0.2.0-macos-universal.zip`.
";
        let in_app = in_app_release_notes(full).expect("notes above ---");
        assert!(in_app.contains("Adds separate Stable and Nightly"));
        assert!(in_app.contains("## Updates"));
        assert!(!in_app.contains("## Install"));
        assert!(!in_app.contains("---"));
        assert_eq!(in_app_release_notes("---\n\n## Install\n"), None);

        let kp_a = ssh_key::private::Ed25519Keypair::from_seed(&[0x33u8; 32]);
        let kp_b = ssh_key::private::Ed25519Keypair::from_seed(&[0x44u8; 32]);
        let priv_a = ssh_key::PrivateKey::from(kp_a);
        let pub_a = priv_a.public_key().to_openssh().expect("pub_a");
        let pub_b = ssh_key::PrivateKey::from(kp_b).public_key().to_openssh().expect("pub_b");

        let notes_bytes = full.as_bytes();
        let sums = format!("{}  RELEASE_NOTES.md\n", sha256_hex(notes_bytes));
        let sig = priv_a
            .sign(RELEASE_SIG_NAMESPACE, ssh_key::HashAlg::Sha512, sums.as_bytes())
            .expect("sign")
            .to_pem(ssh_key::LineEnding::LF)
            .expect("pem");

        // Valid signature + matching SHA-256 returns notes above `---`.
        assert_eq!(
            verify_signed_notes(sums.as_bytes(), sig.as_bytes(), notes_bytes, RELEASE_SIG_NAMESPACE, &[pub_a.as_str()],),
            Some(in_app)
        );

        // Tampered notes fail closed.
        assert_eq!(
            verify_signed_notes(
                sums.as_bytes(),
                sig.as_bytes(),
                b"Injected release notes\n",
                RELEASE_SIG_NAMESPACE,
                &[pub_a.as_str()],
            ),
            None
        );

        // Wrong namespace or wrong key fails closed.
        assert_eq!(
            verify_signed_notes(sums.as_bytes(), sig.as_bytes(), notes_bytes, NIGHTLY_SIG_NAMESPACE, &[pub_a.as_str()],),
            None
        );
        assert_eq!(
            verify_signed_notes(sums.as_bytes(), sig.as_bytes(), notes_bytes, RELEASE_SIG_NAMESPACE, &[pub_b.as_str()],),
            None
        );
    }

    #[test]
    fn finds_digest() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let sums = format!(
            "{}  KamalGUI-nightly-macos-universal.zip\n{} *kgui-nightly-macos-universal.tar.gz\n",
            a.to_uppercase(),
            b
        );
        assert_eq!(expected_digest(&sums, "KamalGUI-nightly-macos-universal.zip").unwrap(), a);
        assert_eq!(expected_digest(&sums, "kgui-nightly-macos-universal.tar.gz").unwrap(), b);
        assert!(expected_digest(&sums, "missing").is_err());
        assert!(
            expected_digest("short  KamalGUI-nightly-macos-universal.zip\n", "KamalGUI-nightly-macos-universal.zip")
                .is_err()
        );
    }

    /// End to end against the real nightly: download, verify, swap.
    /// `cargo test -p kamal-gui installs_latest_nightly -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn installs_latest_nightly_into_a_scratch_bundle() {
        let dir = std::env::temp_dir().join(format!("kgui-update-test-{}", std::process::id()));
        let bundle = dir.join("Kamal GUI.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/kamal-gui"), b"old").unwrap();

        let result = check(UpdateChannel::Nightly).expect("nightly check");
        let release = result.candidate.expect("nightly release");
        println!("release: {} ({:?})", release.display_title(), release.nightly_short_sha());
        install_into(&release, &bundle, &|s| println!("  {s}")).expect("install");

        let exe = std::fs::read(bundle.join("Contents/MacOS/kamal-gui")).unwrap();
        assert!(exe.len() > 1_000_000, "binary was not replaced");
        let id = run(command("/usr/libexec/PlistBuddy")
            .args(["-c", "Print :CFBundleIdentifier"])
            .arg(bundle.join("Contents/Info.plist")))
        .unwrap();
        assert_eq!(id, BUNDLE_ID);
        assert!(std::fs::read_dir(&dir).unwrap().count() == 1, "work dir left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_bundles() {
        let exe = Path::new("/Applications/Kamal GUI.app/Contents/MacOS/kamal-gui");
        assert_eq!(bundle_of(exe).as_deref(), Some(Path::new("/Applications/Kamal GUI.app")));
        assert_eq!(bundle_of(Path::new("/repo/target/debug/kamal-gui")), None);
    }
}
