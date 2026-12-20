//! Version information baked in by `build.rs`.

pub const VERSION: &str = env!("KGUI_BUILD_VERSION");
pub const SEMVER: &str = env!("KGUI_BUILD_SEMVER");
pub const SHA: &str = env!("KGUI_BUILD_SHA");
pub const DATE: &str = env!("KGUI_BUILD_DATE");
pub const REPO: &str = "alexvikman/kamal-gui";

const NIGHTLY_COMMIT: &str = env!("KGUI_BUILD_NIGHTLY_COMMIT");

/// Commit SHA baked into CI nightly builds; `None` for stable and local dev builds.
pub fn nightly_commit() -> Option<&'static str> {
    (!NIGHTLY_COMMIT.is_empty()).then_some(NIGHTLY_COMMIT)
}

pub fn is_nightly() -> bool {
    nightly_commit().is_some()
}

pub fn short_sha() -> &'static str {
    &SHA[..SHA.len().min(7)]
}

pub fn repo_url() -> String {
    format!("https://github.com/{REPO}")
}
