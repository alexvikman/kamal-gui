use crate::env::{command, run};
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The kamal executable.
///
/// Version-manager shims (mise, rbenv, asdf) pick a Ruby based on the current
/// directory, and the app runs kamal in its own worktrees where no project
/// pins a Ruby. So look for a real kamal binary inside the installed Rubies
/// (newest Ruby first) before falling back to whatever `kamal` is on PATH.
pub fn binary(settings: &Settings) -> PathBuf {
    if let Some(p) = &settings.kamal_path {
        return p.clone();
    }
    if let Some(p) = installed_kamal() {
        return p;
    }
    if let Ok(p) = run(command("which").arg("kamal"))
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    PathBuf::from("kamal")
}

fn installed_kamal() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let mise = std::env::var_os("MISE_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share/mise"));
    let roots = [
        mise.join("installs/ruby"),
        home.join(".rbenv/versions"),
        home.join(".asdf/installs/ruby"),
        home.join(".rubies"),
    ];
    let mut found: Vec<(Vec<u64>, PathBuf)> = roots
        .iter()
        .filter_map(|r| std::fs::read_dir(r).ok())
        .flat_map(|rd| rd.flatten())
        .map(|e| e.path())
        .filter(|dir| !dir.is_symlink())
        .filter_map(|dir| {
            let bin = dir.join("bin/kamal");
            bin.is_file().then(|| (version_key(&dir), bin))
        })
        .collect();
    found.sort();
    found.pop().map(|(_, p)| p)
}

/// `3.4.1` → [3, 4, 1] for ordering Ruby install directories.
fn version_key(dir: &Path) -> Vec<u64> {
    dir.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_start_matches("ruby-")
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// Kamal's name for every accessory in the config. It takes it for `boot`,
/// `reboot`, `details` and `remove`, not for `start`, `stop` or `restart`.
pub const ALL_ACCESSORIES: &str = "all";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Deploy,
    Redeploy,
    Rollback {
        version: String,
    },
    AppBoot,
    AppDetails,
    LockStatus,
    LockRelease,
    /// `kamal accessory <verb> <name>`, e.g. boot redis. See also
    /// [`ALL_ACCESSORIES`].
    Accessory {
        name: String,
        verb: AccessoryVerb,
        /// Only on this host. Without it kamal goes to every host the
        /// accessory is configured for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    Custom {
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessoryVerb {
    /// Create and start the container from the config.
    Boot,
    /// Remove and recreate the container (picks up config changes).
    Reboot,
    Start,
    Stop,
    Restart,
    Details,
    /// Remove the container, image and data directory.
    Remove,
}

impl AccessoryVerb {
    pub fn as_str(self) -> &'static str {
        match self {
            AccessoryVerb::Boot => "boot",
            AccessoryVerb::Reboot => "reboot",
            AccessoryVerb::Start => "start",
            AccessoryVerb::Stop => "stop",
            AccessoryVerb::Restart => "restart",
            AccessoryVerb::Details => "details",
            AccessoryVerb::Remove => "remove",
        }
    }
}

impl Action {
    pub fn kamal_args(&self) -> Vec<String> {
        let v: Vec<&str> = match self {
            Action::Deploy => vec!["deploy"],
            Action::Redeploy => vec!["redeploy"],
            Action::Rollback { version } => return vec!["rollback".into(), version.clone()],
            Action::AppBoot => vec!["app", "boot"],
            Action::AppDetails => vec!["app", "details"],
            Action::LockStatus => vec!["lock", "status"],
            Action::LockRelease => vec!["lock", "release"],
            Action::Accessory { name, verb, host } => {
                let mut args = vec!["accessory".to_string(), verb.as_str().to_string(), name.clone()];
                if let Some(host) = host {
                    args.extend(["--hosts".to_string(), host.clone()]);
                }
                // The app has already asked; kamal would otherwise prompt on stdin.
                if *verb == AccessoryVerb::Remove {
                    args.push("-y".into());
                }
                return args;
            }
            Action::Custom { args } => return args.clone(),
        };
        v.into_iter().map(String::from).collect()
    }

    pub fn label(&self) -> String {
        match self {
            Action::Rollback { version } => format!("rollback {}", version.chars().take(7).collect::<String>()),
            _ => self.kamal_args().join(" "),
        }
    }

    /// Rollback versions are read from the servers (image tags) and accessory
    /// names from deploy configs. Both become kamal arguments, so neither may
    /// look like an option.
    pub fn check(&self) -> anyhow::Result<()> {
        let word = crate::config::is_name;
        match self {
            Action::Rollback { version } => anyhow::ensure!(word(version), "refusing unsafe version {version:?}"),
            Action::Accessory { name, host, .. } => {
                anyhow::ensure!(word(name), "refusing unsafe accessory name {name:?}");
                // `--hosts` also takes lists and wildcards, which would reach more than one.
                let single =
                    |h: &str| !h.starts_with('-') && h.chars().all(|c| c.is_ascii_alphanumeric() || "_.-:".contains(c));
                if let Some(host) = host {
                    anyhow::ensure!(!host.is_empty() && single(host), "refusing unsafe host {host:?}");
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Deploys check out the requested ref. Everything else runs against the
    /// commit that is already in the deploy worktree (normally what's live),
    /// except an accessory that isn't in it yet: that one runs against the
    /// latest commit of the followed branch.
    pub fn uses_ref(&self) -> bool {
        matches!(self, Action::Deploy | Action::Redeploy)
    }

    /// Prefetch secrets for commands that boot containers. Read-only commands
    /// skip it; Kamal loads secrets lazily, and `kgui secret` falls back to op.
    pub fn needs_secrets(&self) -> bool {
        match self {
            Action::AppDetails | Action::LockStatus | Action::LockRelease => false,
            // Booting an accessory passes its env (e.g. REDIS_PASSWORD).
            Action::Accessory { verb, .. } => matches!(verb, AccessoryVerb::Boot | AccessoryVerb::Reboot),
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessory_commands() {
        let a = |verb| Action::Accessory { name: "redis".into(), verb, host: None };
        assert_eq!(a(AccessoryVerb::Boot).kamal_args(), ["accessory", "boot", "redis"]);
        assert_eq!(a(AccessoryVerb::Remove).kamal_args(), ["accessory", "remove", "redis", "-y"]);
        let on = |verb| Action::Accessory { name: "redis".into(), verb, host: Some("10.0.0.1".into()) };
        assert_eq!(on(AccessoryVerb::Reboot).kamal_args(), ["accessory", "reboot", "redis", "--hosts", "10.0.0.1"]);
        assert_eq!(on(AccessoryVerb::Remove).kamal_args().last().unwrap(), "-y");
        assert!(a(AccessoryVerb::Reboot).needs_secrets());
        assert!(!a(AccessoryVerb::Restart).needs_secrets());
        assert!(!a(AccessoryVerb::Boot).uses_ref());
    }

    #[test]
    fn rejects_option_like_arguments() {
        let rollback = |v: &str| Action::Rollback { version: v.into() };
        assert!(rollback("0f3a9c1d2e4b5a69788796a5b4c3d2e1f0a9b8c7").check().is_ok());
        assert!(rollback("0f3a9c1_uncommitted_ab12").check().is_ok());
        assert!(rollback("--hosts=evil").check().is_err());
        assert!(rollback("v1 -h evil").check().is_err());
        assert!(rollback("").check().is_err());
        assert_eq!(rollback("åäöåäöåäö").label(), "rollback åäöåäöå");
        let accessory = |n: &str| Action::Accessory { name: n.into(), verb: AccessoryVerb::Boot, host: None };
        assert!(accessory("redis").check().is_ok());
        assert!(accessory("-y").check().is_err());
        let on = |h: &str| Action::Accessory { name: "redis".into(), verb: AccessoryVerb::Stop, host: Some(h.into()) };
        assert!(on("10.0.0.1").check().is_ok());
        assert!(on("db-1.example.com").check().is_ok());
        for host in ["", "-y", "10.0.0.*", "10.0.0.1,10.0.0.2"] {
            assert!(on(host).check().is_err(), "{host:?}");
        }
        assert!(Action::Custom { args: vec!["app".into(), "exec".into(), "-i".into()] }.check().is_ok());
    }

    #[test]
    fn ruby_versions_sort_numerically() {
        let mut v =
            [version_key(Path::new("3.10.0")), version_key(Path::new("3.4.1")), version_key(Path::new("ruby-3.2.2"))];
        v.sort();
        assert_eq!(v[2], vec![3, 10, 0]);
        assert_eq!(v[0], vec![3, 2, 2]);
    }
}
