<p align="center">
  <img src="app/assets/icon.png" alt="Kamal GUI icon" width="128" height="128" />
</p>

<h1 align="center">Kamal GUI</h1>

<p align="center">
  A native <strong>macOS</strong> desktop app for deploying, watching, and debugging all your <a href="https://kamal-deploy.org">Kamal</a> projects from one place, written in Rust with <strong>egui</strong>.
</p>

<p align="center">
  <a href="https://github.com/alexvikman/kamal-gui/actions/workflows/ci.yml">
    <img src="https://github.com/alexvikman/kamal-gui/actions/workflows/ci.yml/badge.svg" alt="CI" />
  </a>
</p>

## Installation

Download the latest **Stable** (`vX.Y.Z`) or **Nightly** (`nightly-YYYYMMDD-HHMMSS-<sha>`) universal macOS build (Apple Silicon + Intel) from [GitHub Releases](https://github.com/alexvikman/kamal-gui/releases):

- **macOS App:** Unzip `KamalGUI-<version>-macos-universal.zip` and move `Kamal GUI.app` to `/Applications`. The app is not notarized, so clear the quarantine flag once:
  ```bash
  xattr -dr com.apple.quarantine "/Applications/Kamal GUI.app"
  ```
- **Standalone CLI (without the app):** Unpack `kgui-<version>-macos-universal.tar.gz` into a directory on your `PATH`. If you install `Kamal GUI.app`, you do not need the separate tarball — the app itself provides the `kgui` command (see [Command Line](#command-line)).
- **In-App Updates:** Open **Kamal GUI → About Kamal GUI** (or **Settings → About**) to switch between **Stable** tagged releases and immutable **Nightly** pre-releases in either direction. Updates check at launch and every six hours, verify channel-specific Ed25519 `SSHSIG` signatures (`SHA256SUMS.sig`), SHA-256 digests (`SHA256SUMS.txt`), bundle ID, version, and code signature before swapping in place and relaunching. Updating is disabled while a deploy is running.

> Release notes displayed in-app are loaded from `RELEASE_NOTES.md` only after verifying `SHA256SUMS.sig` and its SHA-256 digest (everything below the `---` separator is omitted in-app).

## Opinionated by Design

Kamal GUI is built around one clean workflow for **Kamal 2** on macOS and GitHub, rather than trying to support every possible setup. If your setup differs, the `kamal` CLI is always there.

- **Deploy Only What's on Origin**: Uncommitted or unpushed changes in your local checkout are invisible by design. Projects are added from GitHub (via `gh`, with Kamal repos detected through code search) or by git URL (`https://…` or SSH) and kept as bare clones in `~/Library/Application Support/kgui/repos/`. Deploys run from a dedicated worktree (`…/kgui/worktrees/<project>`) checked out at the commit, branch, or tag you pick — so you can keep working with a dirty tree while a deploy runs.
- **Config by Convention**: Deploy units are discovered from `config/deploy*.yml` on the project's followed branch:
  - `deploy.yml` + `deploy.workers.yml` → target `default` (web + workers)
  - `deploy.<name>.yml` without `servers`/`registry`/`builder` → destination (`-c config/deploy.yml -d <name>`)
  - `deploy.<name>.yml` with a full config → standalone target (`-c config/deploy.<name>.yml`)
- **Live Server Status**: What is running is read straight from Docker over SSH (`ssh <user>@<host> docker ps` via Kamal's `service`/`role`/`destination` labels), never from local guesswork. Status shows the running commit per host, commits behind the followed branch, and older versions available for rollback. Checks share one SSH connection per server (at most three at a time per server) and cache the last result between launches.
- **Controlled Concurrency**: One run per project at a time, and up to three deploys concurrently across projects (additional runs queue until a slot frees up, avoiding local build or `sshd` overload).
- **Accessories, Logs & Built-In Terminal**:
  - Run accessory actions on a single host (`--hosts`) or across all configured hosts at once; newly added accessories run from the latest commit on the followed branch so they can be booted before the first deploy that depends on them.
  - Stream live container output with `docker logs --follow` over SSH into a filterable console.
  - Run interactive commands (`kamal app exec -i`, aliases like `console`/`tinker`, or **Open shell** on a service or accessory) in a built-in PTY terminal tab with full xterm screen support (colors, cursor keys, `Ctrl+C`, paste, scrollback, `⌘C` on selection). Closing the tab hangs up the session, and terminal sessions are excluded from History.
- **Run History & Redaction**: Every run is recorded with its commit, outcome, and full log (`…/kgui/history.sqlite`, `…/kgui/logs/<id>.log`), with any secret value fetched for the run automatically replaced with `[REDACTED]`.

## Secrets

`.kamal/secrets` is committed to git and holds only 1Password references (a deploy stops early if the secrets file is missing from the commit):

```sh
APP_KEY=$(kgui secret op://deploy/my-app/APP_KEY)
```

Before invoking `kamal`, the app resolves every reference with **one `op` call per item** (a single Touch ID prompt) and injects the values into the `kamal` process via environment variables — nothing is written to disk. A missing field in 1Password fails early; an empty field resolves to an empty string.

In a terminal, run `kgui kamal …` to get the same batched resolution (plain `kamal` invokes `kgui secret` per line, taking over a second per secret).

Migrate repositories using the older bash helper (`op-read-item-field`). Without `--write`, it prints a preview only:

```bash
# Preview changes
kgui migrate-secrets path/to/repo/.kamal/secrets*

# Apply migration in place
kgui migrate-secrets --write path/to/repo/.kamal/secrets*
```

Both direct calls and `$OP_HELPER $OP_ITEM …` variable patterns are handled; files already using `kamal secrets fetch` are left untouched.

## Command Line

The app doubles as the `kgui` CLI. Choose **Settings → Tools → Install command line tool** to place a link at `~/.local/bin/kgui` pointing to the app bundle, so `kgui` updates automatically with the app and follows it if moved (`~/.local/bin` must be on your `PATH`).

Settings detects whether your terminal resolves the app's `kgui` or a stale separate copy earlier on `PATH` (such as `~/.cargo/bin/kgui`). Existing copies at `~/.local/bin/kgui` are only replaced after confirmation, and nothing outside `~/.local/bin` is modified. On every launch, the app also links itself into `…/kgui/bin/` and prepends that to `PATH` for `kamal` runs, so `.kamal/secrets` always uses the app's own `kgui`. Started as `kgui`, the binary never opens a GUI window.

```bash
kgui projects                           # List projects and their deploy targets
kgui add GIT_URL                        # Add a project and create its bare clone
kgui remove PROJECT                     # Remove a project and its clone
kgui fetch PROJECT                      # Fetch updates from origin
kgui branch PROJECT [BRANCH|--default]  # Show or change the followed branch
kgui status PROJECT                     # Show running containers per host
kgui kamal ARGS…                        # Run kamal locally, reading each 1Password item once
kgui secret op://VAULT/ITEM/FIELD       # Resolve a 1Password reference for .kamal/secrets
kgui migrate-secrets [--write] FILE…    # Migrate legacy op-read-item-field secrets files
kgui doctor                             # Show which kgui, kamal, op, gh, git, and ssh are used
kgui --version                          # Print version and commit
```

On a machine without the app, either unpack `kgui-<version>-macos-universal.tar.gz` onto your `PATH` or build from source:

```bash
cargo install --path crates/kgui-cli
```

## Security

See [`SECURITY.md`](SECURITY.md) for the security model and private vulnerability reporting.

- **In-Memory Secrets & Redaction:** 1Password values are resolved in memory, passed only via child process environment variables, and scrubbed to `[REDACTED]` in stored run logs. Project URLs containing embedded passwords or tokens are refused.
- **Exact Git Refs & Process Cleanup:** Branches and tags are always resolved by full ref name (preventing a tag named `origin/main` from masquerading as a branch). Cancelling a run terminates `kamal`'s entire process group, including spawned `ssh` and `docker` processes.
- **Signed Releases & Provenance:** Release checksums (`SHA256SUMS.txt`) are signed with channel-specific Ed25519 keys (`kamal-gui-release` / `kamal-gui-nightly` OpenSSH `SSHSIG` namespaces) and verified fail-closed by the updater. CI runs `cargo-deny` advisory/source checks and attests build provenance for every artifact:
  ```bash
  gh attestation verify <file> -R alexvikman/kamal-gui
  ```

## Development

### Requirements

- **macOS 12+**
- `kamal` (Kamal 2) installed in Ruby (`mise`, `rbenv`, `asdf`, and `chruby` installs are auto-detected, newest Ruby first; overridable in Settings)
- `op` (1Password CLI) with desktop app integration
- `gh` signed in, for browsing GitHub repositories (adding by git URL works without it)
- SSH access to your servers (e.g., VPN)

### Workspace Architecture

- `crates/kgui-core` — Core engine: project registry, git worktrees, GitHub discovery, 1Password secret resolution, Kamal runner, Docker status checks, SQLite history, and CLI commands.
- `crates/kgui-cli` — Standalone `kgui` binary.
- `app` — Native `egui` desktop app (sidebar, project view, filterable console, PTY terminal tabs, history, settings, dialogs, and signed updater). Light-only UI using bundled [Geist](https://vercel.com/font) and SF Mono for code when available.
- `scripts/bundle-macos.sh` — Packages the release binary and assets into `target/release/bundle/Kamal GUI.app`.

### Build & Run Locally

```bash
# Run the desktop app
cargo run -p kamal-gui

# Run the full test suite
cargo test --workspace

# Build Kamal GUI.app (in target/release/bundle/)
./scripts/bundle-macos.sh
```

### Release Notes Convention

Curated notes for stable releases live in `docs/releases/vX.Y.Z.md` (added in the release commit). When present, the release workflow publishes that file as `RELEASE_NOTES.md` and as the GitHub Release body; otherwise it falls back to the commit log since the previous `v*` tag. Place the summary and thematic `##` sections above `---` (shown both on GitHub and in-app) and `## Install` / `## Verify the release` below `---` (shown on GitHub only).

### Current Limitations

- One run per project at a time, since runs share the project's deploy worktree.
- Kamal runs locally on your Mac: images are built locally and target servers must be reachable over SSH.

## License

Kamal GUI is licensed under the [MIT License](LICENSE). The bundled [Geist](https://vercel.com/font) font is licensed under the SIL Open Font License ([`app/assets/fonts/Geist-OFL.txt`](app/assets/fonts/Geist-OFL.txt)).
