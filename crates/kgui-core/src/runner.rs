//! Runs kamal commands and log streams in background threads and reports
//! their output as [`Event`]s over a channel. UI-agnostic: the app drains the
//! channel each frame, and `notify` wakes the UI when something arrives.

use crate::config::SshTarget;
use crate::history::{self, History, Run};
use crate::kamal::{self, ALL_ACCESSORIES, Action};
use crate::project::{self, Unit};
use crate::settings::Settings;
use crate::{env, git, secrets, status};
use anyhow::Context;
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// Messages from the app itself.
    Info,
    Out,
    Err,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Ok,
    Failed,
    Cancelled,
    Interrupted,
}

impl Status {
    pub fn from_run(s: &str) -> Self {
        match s {
            "running" => Status::Running,
            "ok" => Status::Ok,
            "failed" => Status::Failed,
            "cancelled" => Status::Cancelled,
            _ => Status::Interrupted,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Ok => "ok",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
            Status::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Line {
        key: String,
        stream: Stream,
        line: String,
    },
    End {
        key: String,
        status: Status,
    },
    /// A deploy is waiting for a free slot (true), or has got one (false).
    Queued {
        key: String,
        queued: bool,
    },
    RunUpdated(Run),
}

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Deploys (and redeploys) running at the same time, across all projects.
pub const MAX_PARALLEL_DEPLOYS: usize = 3;
static DEPLOY_SLOTS: crate::env::Limit = crate::env::Limit::new(MAX_PARALLEL_DEPLOYS);

/// Handle to the background runner. Cheap to clone.
#[derive(Clone)]
pub struct Runner {
    inner: Arc<Inner>,
}

struct Inner {
    tx: Sender<Event>,
    notify: Notify,
    /// Coalesces repaints until the UI clears it before draining the channel.
    notify_pending: AtomicBool,
    /// Cancel flags for running sessions, keyed `run:<id>` / `log:<n>`.
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// One kamal run per project at a time (they share the deploy worktree).
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    next_log: AtomicU64,
}

pub fn run_key(id: i64) -> String {
    format!("run:{id}")
}

impl Runner {
    pub fn new(tx: Sender<Event>, notify: Notify) -> Self {
        Self {
            inner: Arc::new(Inner {
                tx,
                notify,
                notify_pending: AtomicBool::new(false),
                cancels: Mutex::default(),
                locks: Mutex::default(),
                next_log: AtomicU64::new(0),
            }),
        }
    }

    /// Call before draining the event channel so subsequent events wake the UI again.
    pub fn clear_notify(&self) {
        self.inner.notify_pending.store(false, Ordering::SeqCst);
    }

    fn send(&self, event: Event) {
        let _ = self.inner.tx.send(event);
        if !self.inner.notify_pending.swap(true, Ordering::SeqCst) {
            (self.inner.notify)();
        }
    }

    fn register(&self, key: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.inner.cancels.lock().unwrap().insert(key.to_string(), flag.clone());
        flag
    }

    fn unregister(&self, key: &str) {
        self.inner.cancels.lock().unwrap().remove(key);
    }

    pub fn cancel(&self, key: &str) {
        if let Some(flag) = self.inner.cancels.lock().unwrap().get(key) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Cancel every active run and log stream (used when the app exits).
    pub fn cancel_all(&self) {
        let cancels: Vec<_> = self.inner.cancels.lock().unwrap().values().cloned().collect();
        for flag in cancels {
            flag.store(true, Ordering::SeqCst);
        }
    }

    fn project_lock(&self, name: &str) -> Arc<Mutex<()>> {
        self.inner.locks.lock().unwrap().entry(name.to_string()).or_default().clone()
    }

    /// Start a kamal run. Deploys take one of [`MAX_PARALLEL_DEPLOYS`]
    /// slots and queue when none is free. Returns the history row right away; output and the
    /// final status arrive as events keyed [`run_key`].
    pub fn start_run(
        &self,
        project: &str,
        unit_ids: Vec<String>,
        action: Action,
        git_ref: Option<String>,
    ) -> anyhow::Result<Run> {
        anyhow::ensure!(!unit_ids.is_empty(), "no units selected");
        action.check()?;
        let history = History::open()?;
        let run_id = history.start(project, &unit_ids.join(", "), &action.label())?;
        let run = history.get(run_id)?.context("run disappeared")?;
        let key = run_key(run_id);
        let cancel = self.register(&key);
        let runner = self.clone();
        let project = project.to_string();

        thread::spawn(move || {
            let out = Output::new(runner.clone(), key.clone(), Some(history::log_path(run_id)));
            let lock = runner.project_lock(&project);
            let guard = match lock.try_lock() {
                Ok(g) => g,
                Err(TryLockError::WouldBlock) => {
                    out.info("Waiting for another run in this project to finish…");
                    lock.lock().unwrap_or_else(|e| e.into_inner())
                }
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
            };
            // Deploys build images locally and open many ssh connections to the
            // servers: only a few at once.
            let builds = matches!(action, Action::Deploy | Action::Redeploy);
            let slot = if builds {
                match DEPLOY_SLOTS.try_acquire("deploy") {
                    Some(p) => Some(p),
                    None => {
                        out.info(format!(
                            "Queued: {MAX_PARALLEL_DEPLOYS} deploys are already running. This one starts when one of them finishes."
                        ));
                        runner.send(Event::Queued { key: key.clone(), queued: true });
                        let p = DEPLOY_SLOTS.acquire("deploy", &|| cancel.load(Ordering::Relaxed));
                        runner.send(Event::Queued { key: key.clone(), queued: false });
                        p
                    }
                }
            } else {
                None
            };
            let result = if builds && slot.is_none() {
                Err(RunError::Cancelled)
            } else {
                execute(&out, run_id, &project, &unit_ids, &action, git_ref, &cancel)
            };
            drop(slot);
            drop(guard);
            runner.unregister(&key);

            let (status, code) = match result {
                Ok(()) => (Status::Ok, Some(0)),
                Err(RunError::Exit(code)) => (Status::Failed, code),
                Err(RunError::Cancelled) => (Status::Cancelled, None),
                Err(RunError::Other(msg)) => {
                    for l in msg.lines() {
                        out.error(l);
                    }
                    (Status::Failed, None)
                }
            };
            out.info(match status {
                Status::Ok => "✓ Done".to_string(),
                Status::Cancelled => "Cancelled".to_string(),
                _ => format!("✗ Failed{}", code.map(|c| format!(" (exit {c})")).unwrap_or_default()),
            });
            out.flush();
            if let Ok(h) = History::open() {
                let _ = h.finish(run_id, status.as_str(), code);
                if let Ok(Some(run)) = h.get(run_id) {
                    runner.send(Event::RunUpdated(run));
                }
            }
            runner.send(Event::End { key, status });
        });
        Ok(run)
    }

    /// Follow `docker logs` of a container over ssh. Returns the session key.
    pub fn start_logs(&self, host: &str, ssh: &SshTarget, container: &str, tail: u32) -> anyhow::Result<String> {
        anyhow::ensure!(
            !container.is_empty() && container.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)),
            "invalid container name: {container}"
        );
        let key = format!("log:{}", self.inner.next_log.fetch_add(1, Ordering::Relaxed) + 1);
        let mut cmd = status::ssh_command(host, ssh)?;
        cmd.arg(format!("docker logs --follow --timestamps --tail {tail} {container}"));
        let cancel = self.register(&key);
        let runner = self.clone();
        let k = key.clone();
        thread::spawn(move || {
            let out = Output::new(runner.clone(), k.clone(), None);
            let status = match run_process(&out, cmd, &cancel) {
                Ok(s) if s.success() => Status::Ok,
                Ok(_) => Status::Failed,
                Err(RunError::Cancelled) => Status::Cancelled,
                Err(RunError::Other(msg)) => {
                    out.error(msg);
                    Status::Failed
                }
                Err(RunError::Exit(_)) => Status::Failed,
            };
            runner.unregister(&k);
            runner.send(Event::End { key: k, status });
        });
        Ok(key)
    }
}

/// Emits output lines for one session, and for runs also appends them to the
/// run's log file (`I`/`O`/`E` prefix = info/stdout/stderr).
struct Output {
    runner: Runner,
    key: String,
    file: Mutex<Option<BufWriter<File>>>,
    /// Secret values to mask in everything emitted, longest first.
    masked: Mutex<Vec<String>>,
    /// The output shows kamal's SSH agent giving up (see [`AGENT_GAVE_UP`]).
    agent_gave_up: AtomicBool,
}

/// How kamal reports that the SSH agent closed the connection without
/// signing: net-ssh then reads an empty reply and fails on it with this
/// error. 1Password does that when its approval prompt was held back (the
/// app wasn't in front) and nobody answered it.
const AGENT_GAVE_UP: &str = "can't modify frozen String: \"\"";
const AGENT_HINT: &str = "The SSH agent (1Password) gave up without signing. 1Password holds back its approval \
     prompt while Kamal GUI isn't the frontmost app: approve it from the 1Password menu bar icon \
     (\"SSH request waiting\"), or keep Kamal GUI in front, and run again.";

const MASK: &str = "[REDACTED]";
/// Shorter values (`true`, a port number) would mask ordinary output.
const MIN_MASKED_LEN: usize = 8;

impl Output {
    fn new(runner: Runner, key: String, log_file: Option<std::path::PathBuf>) -> Arc<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = log_file.and_then(|p| {
            std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(p).ok().map(BufWriter::new)
        });
        Arc::new(Self {
            runner,
            key,
            file: Mutex::new(file),
            masked: Mutex::default(),
            agent_gave_up: AtomicBool::new(false),
        })
    }

    fn flush(&self) {
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let _ = f.flush();
        }
    }

    /// Never show these values, in the console or the stored log, should a
    /// command, hook or error message print them. Output is handled line by
    /// line, so a multi-line value (a private key) is masked per line.
    fn mask<'a>(&self, values: impl IntoIterator<Item = &'a str>) {
        let mut masked = self.masked.lock().unwrap();
        for line in values.into_iter().flat_map(str::lines).map(str::trim) {
            if line.len() >= MIN_MASKED_LEN && !masked.iter().any(|m| m == line) {
                masked.push(line.to_string());
            }
        }
        masked.sort_by_key(|m| std::cmp::Reverse(m.len()));
    }

    fn emit(&self, stream: Stream, line: impl Into<String>) {
        let mut line = line.into();
        if stream != Stream::Info && line.contains(AGENT_GAVE_UP) {
            self.agent_gave_up.store(true, Ordering::Relaxed);
        }
        for secret in self.masked.lock().unwrap().iter() {
            if line.contains(secret.as_str()) {
                line = line.replace(secret.as_str(), MASK);
            }
        }
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let tag = match stream {
                Stream::Out => 'O',
                Stream::Err => 'E',
                Stream::Info => 'I',
            };
            let _ = writeln!(f, "{tag} {line}");
            if stream == Stream::Info {
                let _ = f.flush();
            }
        }
        self.runner.send(Event::Line { key: self.key.clone(), stream, line });
    }

    fn info(&self, line: impl Into<String>) {
        self.emit(Stream::Info, line)
    }

    fn error(&self, line: impl Into<String>) {
        self.emit(Stream::Err, line)
    }
}

/// Read a run's stored log back as `(stream, line)` pairs.
pub fn read_log(id: i64) -> anyhow::Result<Vec<(Stream, String)>> {
    let f = File::open(history::log_path(id)).context("log file not found")?;
    Ok(BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .map(|l| {
            // Not `split_at`: a damaged file must not panic on a char boundary.
            let (tag, rest) = l.split_once(' ').filter(|(tag, _)| matches!(*tag, "O" | "E" | "I")).unwrap_or(("I", &l));
            let stream = match tag {
                "O" => Stream::Out,
                "E" => Stream::Err,
                _ => Stream::Info,
            };
            (stream, rest.to_string())
        })
        .collect())
}

enum RunError {
    Exit(Option<i32>),
    Cancelled,
    Other(String),
}

impl From<anyhow::Error> for RunError {
    fn from(e: anyhow::Error) -> Self {
        RunError::Other(format!("{e:#}"))
    }
}

impl From<String> for RunError {
    fn from(s: String) -> Self {
        RunError::Other(s)
    }
}

fn execute(
    out: &Arc<Output>,
    run_id: i64,
    project_name: &str,
    unit_ids: &[String],
    action: &Action,
    git_ref: Option<String>,
    cancel: &AtomicBool,
) -> Result<(), RunError> {
    let settings = Settings::load();
    out.info(format!("› Fetching {project_name} from origin…"));

    let mut co = checkout(project_name, action.uses_ref(), git_ref)?;
    if let Action::Accessory { name, .. } = action
        && co.from_worktree
        && name == ALL_ACCESSORIES
    {
        // Runs with the deployed config, so say which ones that leaves out.
        let latest = checkout_latest(project_name)?;
        let deployed = accessory_names(&co.worktree, unit_ids);
        for name in accessory_names(&latest.worktree, unit_ids).difference(&deployed) {
            out.info(format!(
                "› Skipping {name}: it is not in the last deployed commit ({}). Boot it on its own, or deploy first.",
                co.commit.short
            ));
        }
    } else if let Action::Accessory { name, .. } = action
        && co.from_worktree
        && !has_accessory(&co.worktree, unit_ids, name)
    {
        let latest = checkout_latest(project_name)?;
        if has_accessory(&latest.worktree, unit_ids, name) {
            out.info(format!(
                "› {name} is not in the last deployed commit ({}), using the latest one instead",
                co.commit.short
            ));
            co = latest;
        }
    }
    let (wt, commit) = (co.worktree, co.commit);
    let rev = git::short_rev(&co.rev);
    if let Ok(h) = History::open() {
        let _ = h.set_commit(run_id, rev, &commit.sha, &commit.subject);
    }
    if co.from_worktree {
        out.info(format!("› Last deployed commit: {} {}", commit.short, commit.subject));
    } else {
        out.info(format!("› {rev} → {} {} ({})", commit.short, commit.subject, commit.author));
    }
    let units = find_units(&wt, unit_ids, &commit)?;

    if action.needs_secrets() {
        let mut problems: Vec<String> = units
            .iter()
            .filter_map(|u| {
                secrets::missing_files_problem(&wt, u.config.secrets_path.as_deref(), u.destination.as_deref())
            })
            .collect();
        problems.dedup();
        if !problems.is_empty() {
            return Err(RunError::Other(problems.join("\n")));
        }
    }

    let mut envs: Vec<(String, String)> = vec![("KGUI_OP_ACCOUNT".into(), settings.op_account.clone())];
    if action.needs_secrets() {
        let refs = secrets::scan_dir(&wt);
        if !refs.is_empty() {
            let items: BTreeSet<_> = refs.iter().map(|r| (&r.vault, &r.item)).collect();
            out.info(format!("› Reading {} secrets ({} items) from 1Password…", refs.len(), items.len()));
            let resolved = secrets::resolve_all(&settings.op_account, &refs)?;
            out.mask(resolved.iter().map(|(_, value)| value.as_str()));
            envs.extend(resolved);
        } else if secrets::uses_legacy_adapter(&wt) {
            out.info("› .kamal/secrets uses op-read-item-field (one op call per field). `kgui migrate-secrets` converts it to kgui secret.");
        }
    }

    let servers = status::servers_of(&units);
    if !servers.is_empty() {
        out.info("› Logging in to the servers (approve the SSH key in 1Password if it asks)…");
        // Not fatal: kamal connects on its own and reports its own errors.
        for (host, error) in status::authorize(&servers) {
            out.info(format!("  {host}: {error}"));
        }
    }

    let kamal_bin = kamal::binary(&settings);
    let path = path_with(&kamal_bin);

    for unit in &units {
        if cancel.load(Ordering::SeqCst) {
            return Err(RunError::Cancelled);
        }
        let mut args = action.kamal_args();
        args.extend(unit.kamal_args());
        out.info(format!("━━ kamal {} ━━", args.join(" ")));

        let mut cmd = Command::new(&kamal_bin);
        cmd.args(&args).current_dir(&wt).env("PATH", &path).envs(envs.iter().map(|(k, v)| (k, v)));
        match run_process(out, cmd, cancel) {
            Ok(status) if status.success() => {}
            Ok(status) => {
                if out.agent_gave_up.load(Ordering::Relaxed) {
                    out.error(AGENT_HINT);
                }
                return Err(RunError::Exit(status.code()));
            }
            Err(RunError::Cancelled) => {
                out.error("Cancelled mid-run. Check `kamal lock status`; the deploy lock may need releasing.");
                return Err(RunError::Cancelled);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

struct Checkout {
    rev: String,
    commit: git::Commit,
    /// The commit was already in the deploy worktree (not a requested ref).
    from_worktree: bool,
    worktree: PathBuf,
}

/// Fetch the project and check out the commit to run kamal against: the
/// requested ref for deploys, otherwise whatever the deploy worktree has (the
/// last deployed commit), falling back to the branch the project follows.
fn checkout(project_name: &str, uses_ref: bool, git_ref: Option<String>) -> anyhow::Result<Checkout> {
    let p = project::find(project_name)?;
    let mirror = git::ensure_mirror(&p.name, &p.url)?;
    let default = git::tracked_branch(&mirror, p.branch.as_deref());
    let (rev, from_worktree) = match (uses_ref, git::worktree_head(&p.name)) {
        (true, _) => (git_ref.unwrap_or(default), false),
        (false, Some(head)) => (head, true),
        (false, None) => (default, false),
    };
    let commit = git::resolve(&mirror, &rev)?;
    let worktree = git::prepare_worktree(&p.name, &mirror, &commit.sha)?;
    Ok(Checkout { rev, commit, from_worktree, worktree })
}

/// Check out the newest commit of the branch the project follows, without
/// touching the deploy worktree. Expects [`checkout`] to have fetched.
fn checkout_latest(project_name: &str) -> anyhow::Result<Checkout> {
    let p = project::find(project_name)?;
    let mirror = git::mirror_dir(&p.name);
    let rev = git::tracked_branch(&mirror, p.branch.as_deref());
    let commit = git::resolve(&mirror, &rev)?;
    let worktree = git::prepare_latest_worktree(&p.name, &mirror, &commit.sha)?;
    Ok(Checkout { rev, commit, from_worktree: false, worktree })
}

/// Whether every one of these units has the accessory in its deploy config.
fn has_accessory(wt: &Path, unit_ids: &[String], name: &str) -> bool {
    let (targets, _) = project::targets_in_dir(wt);
    let units: Vec<&Unit> = targets.iter().flat_map(|t| &t.units).collect();
    unit_ids.iter().all(|id| units.iter().any(|u| &u.id == id && u.config.accessories.iter().any(|a| a.name == name)))
}

/// Names of the accessories in these units' deploy configs.
fn accessory_names(wt: &Path, unit_ids: &[String]) -> BTreeSet<String> {
    let (targets, _) = project::targets_in_dir(wt);
    targets
        .iter()
        .flat_map(|t| &t.units)
        .filter(|u| unit_ids.contains(&u.id))
        .flat_map(|u| u.config.accessories.iter().map(|a| a.name.clone()))
        .collect()
}

fn find_units(wt: &Path, unit_ids: &[String], commit: &git::Commit) -> Result<Vec<Unit>, String> {
    let (targets, _) = project::targets_in_dir(wt);
    let all: Vec<&Unit> = targets.iter().flat_map(|t| &t.units).collect();
    unit_ids
        .iter()
        .map(|id| {
            all.iter()
                .find(|u| &u.id == id)
                .map(|u| (*u).clone())
                .ok_or_else(|| format!("{id} does not exist in commit {}", commit.short))
        })
        .collect()
}

/// PATH for kamal processes. `.kamal/secrets` may call `kamal secrets fetch`
/// itself, and version-manager shims can't resolve kamal in the app's
/// worktrees, so kamal's own directory goes first.
fn path_with(kamal_bin: &Path) -> String {
    match kamal_bin.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => format!("{}:{}", dir.display(), env::path_env()),
        None => env::path_env(),
    }
}

/// A kamal command ready to run in a terminal.
#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub envs: Vec<(String, String)>,
    /// Shown above the session, e.g. `kamal app exec -i … (abc1234 Fix login)`.
    pub summary: String,
}

impl Runner {
    /// Check out the deployed commit and build the kamal command for an
    /// interactive session (`kamal app exec -i`, an alias, `accessory exec`).
    /// Blocks; waits for a run in the same project to finish, since both use
    /// the deploy worktree. Secrets aren't prefetched: these commands don't
    /// boot anything, and `kgui secret` reads 1Password itself if one is used.
    pub fn prepare_interactive(
        &self,
        project_name: &str,
        unit_id: &str,
        args: &[String],
    ) -> anyhow::Result<CommandSpec> {
        anyhow::ensure!(!args.is_empty(), "no kamal command given");
        let lock = self.project_lock(project_name);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let co = checkout(project_name, false, None)?;
        let unit = find_units(&co.worktree, &[unit_id.to_string()], &co.commit).map_err(anyhow::Error::msg)?.remove(0);
        let settings = Settings::load();
        let program = kamal::binary(&settings);
        let mut full = args.to_vec();
        full.extend(unit.kamal_args());
        Ok(CommandSpec {
            summary: format!("kamal {} · {} {}", full.join(" "), co.commit.short, co.commit.subject),
            envs: vec![
                ("PATH".into(), path_with(&program)),
                ("KGUI_OP_ACCOUNT".into(), settings.op_account),
                ("TERM".into(), "xterm-256color".into()),
            ],
            program,
            args: full,
            cwd: co.worktree,
        })
    }
}

/// Run a command, streaming its output, until it exits or `cancel` is set.
/// The child gets its own process group so cancelling also stops whatever it
/// spawned (ssh, docker).
fn run_process(out: &Arc<Output>, mut cmd: Command, cancel: &AtomicBool) -> Result<ExitStatus, RunError> {
    if cancel.load(Ordering::SeqCst) || env::is_shutting_down() {
        return Err(RunError::Cancelled);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd.spawn().map_err(|e| format!("could not start {program}: {e}"))?;
    let pgid = child.id();
    let _group = env::ProcessGroupGuard::track(pgid);
    if env::is_shutting_down() {
        env::signal_group(pgid, "-KILL");
        let _ = child.wait();
        return Err(RunError::Cancelled);
    }
    let readers = [
        pump(out.clone(), child.stdout.take().unwrap(), Stream::Out),
        pump(out.clone(), child.stderr.take().unwrap(), Stream::Err),
    ];
    let join = |readers: [JoinHandle<()>; 2]| readers.into_iter().for_each(|r| drop(r.join()));

    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("{program}: {e}"))? {
            join(readers);
            return Ok(status);
        }
        if cancel.load(Ordering::SeqCst) {
            env::signal_group(pgid, "-TERM");
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(50));
            }
            env::signal_group(pgid, "-KILL");
            let _ = child.wait();
            join(readers);
            return Err(RunError::Cancelled);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Longest stretch of output handled as one line; a longer line continues on
/// the next. Output comes from servers and containers: without a limit, one
/// that never sends a newline would fill the app's memory.
const MAX_LINE: u64 = 256 * 1024;

fn pump(out: Arc<Output>, reader: impl Read + Send + 'static, stream: Stream) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    out.emit(stream, line.trim_end_matches(['\n', '\r']));
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn collect(rx: &mpsc::Receiver<Event>, key: &str) -> (Vec<(Stream, String)>, Status) {
        let mut lines = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("timed out") {
                Event::Line { key: k, stream, line } if k == key => lines.push((stream, line)),
                Event::End { key: k, status } if k == key => return (lines, status),
                _ => {}
            }
        }
    }

    #[test]
    fn streams_output_and_exit() {
        let (tx, rx) = mpsc::channel();
        let runner = Runner::new(tx, Arc::new(|| {}));
        let key = "t:1".to_string();
        let cancel = runner.register(&key);
        let out = Output::new(runner.clone(), key.clone(), None);
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo one; echo two >&2; exit 3"]);
        let status = run_process(&out, cmd, &cancel).ok().unwrap();
        assert_eq!(status.code(), Some(3));
        runner.send(Event::End { key: key.clone(), status: Status::Failed });
        let (lines, _) = collect(&rx, &key);
        assert!(lines.contains(&(Stream::Out, "one".into())));
        assert!(lines.contains(&(Stream::Err, "two".into())));
    }

    #[test]
    fn finds_accessories_in_the_deploy_config() {
        let dir = std::env::temp_dir().join(format!("kgui-accessory-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let base = "service: s\nimage: i\nservers:\n  web:\n    - 10.0.0.1\nregistry:\n  username: u\nbuilder:\n  arch: amd64\n";
        let redis = "accessories:\n  redis:\n    image: redis\n    host: 10.0.0.1\n";
        std::fs::write(dir.join("config/deploy.yml"), format!("{base}{redis}")).unwrap();

        let unit = ["config/deploy.yml".to_string()];
        assert!(has_accessory(&dir, &unit, "redis"));
        assert!(!has_accessory(&dir, &unit, "vector"));
        assert!(!has_accessory(&dir, &["config/deploy.workers.yml".to_string()], "redis"));
        assert_eq!(accessory_names(&dir, &unit), BTreeSet::from(["redis".to_string()]));
        assert!(accessory_names(&dir, &["config/deploy.workers.yml".to_string()]).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn masks_secret_values_in_output() {
        let (tx, rx) = mpsc::channel();
        let runner = Runner::new(tx, Arc::new(|| {}));
        let key = "t:3".to_string();
        let out = Output::new(runner.clone(), key.clone(), None);
        out.mask(["s3cr3t-registry-token", "-----BEGIN KEY-----\nAAAABBBBCCCCDDDD\n-----END KEY-----", "true", ""]);
        out.emit(Stream::Out, "docker login -p s3cr3t-registry-token registry");
        out.emit(Stream::Err, "key: AAAABBBBCCCCDDDD");
        out.emit(Stream::Out, "healthy: true");
        runner.send(Event::End { key: key.clone(), status: Status::Ok });
        let (lines, _) = collect(&rx, &key);
        assert_eq!(
            lines,
            [
                (Stream::Out, "docker login -p [REDACTED] registry".to_string()),
                (Stream::Err, "key: [REDACTED]".to_string()),
                (Stream::Out, "healthy: true".to_string()),
            ]
        );
    }

    #[test]
    fn notices_the_ssh_agent_giving_up() {
        let (tx, _rx) = mpsc::channel();
        let runner = Runner::new(tx, Arc::new(|| {}));
        let out = Output::new(runner.clone(), "t:4".into(), None);
        let cancel = AtomicBool::new(false);
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo 'Running docker login on 10.0.0.25'"]);
        run_process(&out, cmd, &cancel).ok().unwrap();
        assert!(!out.agent_gave_up.load(Ordering::Relaxed));
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r#"echo 'ERROR (FrozenError): Exception while executing on host 10.0.0.25: can'"'"'t modify frozen String: ""' >&2"#]);
        run_process(&out, cmd, &cancel).ok().unwrap();
        assert!(out.agent_gave_up.load(Ordering::Relaxed));
    }

    #[test]
    fn cancel_kills_process_group() {
        let (tx, _rx) = mpsc::channel();
        let runner = Runner::new(tx, Arc::new(|| {}));
        let key = "t:2".to_string();
        let cancel = runner.register(&key);
        let out = Output::new(runner.clone(), key.clone(), None);
        let mut cmd = Command::new("sh");
        // The grandchild `sleep` must die too.
        cmd.args(["-c", "sleep 30 & wait"]);
        let r2 = runner.clone();
        let k2 = key.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            r2.cancel(&k2);
        });
        let started = Instant::now();
        assert!(matches!(run_process(&out, cmd, &cancel), Err(RunError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn coalesces_notifications_until_cleared() {
        let (tx, rx) = mpsc::channel();
        let wakes = Arc::new(AtomicU64::new(0));
        let w = wakes.clone();
        let runner = Runner::new(
            tx,
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        for i in 0..10 {
            runner.send(Event::Line { key: "k".into(), stream: Stream::Out, line: format!("l{i}") });
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        runner.clear_notify();
        while rx.try_recv().is_ok() {}
        runner.send(Event::End { key: "k".into(), status: Status::Ok });
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn cancel_all_stops_all_registered_sessions() {
        let (tx, _rx) = mpsc::channel();
        let runner = Runner::new(tx, Arc::new(|| {}));
        let a = runner.register("run:1");
        let b = runner.register("log:1");
        runner.cancel_all();
        assert!(a.load(Ordering::SeqCst));
        assert!(b.load(Ordering::SeqCst));
    }
}
