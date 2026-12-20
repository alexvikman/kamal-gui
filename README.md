# Kamal GUI

A native macOS app, written entirely in Rust ([egui](https://github.com/emilk/egui)), for deploying, watching and debugging all
your [Kamal](https://kamal-deploy.org) projects from one place, without tying
deploys to the checkout you're working in.

[![CI](https://github.com/alexvikman/kamal-gui/actions/workflows/ci.yml/badge.svg)](https://github.com/alexvikman/kamal-gui/actions/workflows/ci.yml)

## Opinionated

Kamal GUI is built around one way of working with Kamal and doesn't try to
support every setup. If yours differs, the CLI is still there.

- **Deploy what's on the remote, never your working copy.** Only pushed commits
  can be deployed: the app clones from origin and deploys from its own worktree.
  Uncommitted or unpushed changes are invisible to it by design.
- **Secrets live in 1Password, references live in git.** `.kamal/secrets` is
  committed and only contains `$(kgui secret op://…)` references. A deploy stops
  early if the secrets file isn't in the commit.
- **Config by convention.** `config/deploy.yml` is the app, `config/deploy.workers.yml`
  its workers; `deploy.<name>.yml` is a Kamal destination when it only overrides
  a few keys and a separate config when it's complete.
- **Status comes from the servers.** What's running is read from Docker over ssh
  (Kamal's container labels), not from any local record.
- **One run per project at a time,** and you can't start another until it's done.
- **macOS and GitHub first.** Built for macOS, uses `gh` to find repositories and
  releases, and the system `ssh`, `git`, `op` and `kamal` as they are configured
  on your machine.
- **Kamal 2.**

## Install

Releases are published on [GitHub Releases](https://github.com/alexvikman/kamal-gui/releases)
as universal macOS binaries (Apple Silicon + Intel) in two channels:

- **Stable (`vX.Y.Z`)**: tagged releases published after CI verification and manual approval.
- **Nightly (`nightly-YYYYMMDD-HHMMSS-<sha>`)**: immutable pre-releases published on every push to `main` that passes CI (automatically pruning older nightlies while keeping the latest + 1 previous).

Each release contains:

- `KamalGUI-<version>-macos-universal.zip`: unzip, move `Kamal GUI.app` to
  `/Applications`. It isn't notarized, so clear the quarantine flag once:
  `xattr -dr com.apple.quarantine "/Applications/Kamal GUI.app"`
- `kgui-<version>-macos-universal.tar.gz`: the `kgui` CLI on its own, for a machine without the app.
  With the app you don't need it: the app is also the `kgui` command (see [Command line](#command-line)).
- `RELEASE_NOTES.md`: release notes for the release (covered by `SHA256SUMS.txt` and `SHA256SUMS.sig`).
- `SHA256SUMS.txt` and `SHA256SUMS.sig`: SHA-256 checksums signed with channel-specific Ed25519 keys.

Each artifact also has signed build provenance:
`gh attestation verify <file> -R alexvikman/kamal-gui`.

### Updates

The app checks for updates on your selected channel (**Stable** or **Nightly**)
at start and every six hours ("Update available" in the sidebar). Open
**Kamal GUI → About Kamal GUI** (or **Settings → About**) to switch channels at
any time or install an available update:

- **Stable** tracks only the highest semver published `vX.Y.Z` release.
- **Nightly** tracks the newest immutable `nightly-*` pre-release by its
  embedded timestamp and commit SHA (falling back to the latest stable release
  only if no published nightly exists).
- Switching between Stable and Nightly works in both directions.
- Release notes shown in-app come only from `RELEASE_NOTES.md` after verifying
  `SHA256SUMS.sig` and its SHA-256 digest in `SHA256SUMS.txt`; everything below
  the `---` separator (install and verification instructions) is omitted in-app.
- Before installing, the updater downloads `SHA256SUMS.txt` and `SHA256SUMS.sig`,
  verifies the OpenSSH `SSHSIG` Ed25519 signature fail-closed against the
  channel's compiled-in key and namespace (`kamal-gui-release` /
  `kamal-gui-nightly`), checks the SHA-256 digest of the archive, verifies the
  bundle id, version and code signature, swaps the app in place and relaunches.
  Updating is disabled while a deploy is running.

### Release notes convention

Curated notes for stable releases live in `docs/releases/vX.Y.Z.md` (added in
the release commit). When present, the release workflow publishes that file as
`RELEASE_NOTES.md` and as the GitHub Release body; otherwise it falls back to
the commit log since the previous `v*` tag. Structure curated notes with a
short summary and thematic `##` sections above `---` (shown both on GitHub and
in-app) and `## Install` / `## Verify the release` below `---` (shown on GitHub
only).

The `kgui` command in your terminal is updated along with the app when it is the app's link
(see [Command line](#command-line)).

## How it works

- **Projects are added to the app**, either by picking repositories from GitHub
  (through `gh`, with Kamal repos detected via code search) or by pasting a git URL
  (`https://…` or ssh, e.g. `git@github.com:org/app.git`). A URL with a password or token in it
  is refused: project URLs are stored and shown as they are.
  The app keeps its own bare clone of each one in
  `~/Library/Application Support/kgui/repos/`. Your working copies are never read or touched.
- **Deploys run from a dedicated worktree** (`…/kgui/worktrees/<project>`) checked out at
  the commit you pick: the followed branch, one of the latest commits, any branch or tag.
  You can keep working (dirty tree and all) while a deploy runs. Branches and tags are always
  looked up by their full name, so a tag called `origin/main` can never be deployed as the branch,
  and the clone follows origin when a tag is moved or deleted there.
- **Accessory commands use the last deployed commit**, like everything else that isn't a deploy. An
  accessory that was added after it runs from the latest commit on the followed branch, so it can
  be booted before the first deploy that needs it. The menu of a host's line only touches that host
  (`--hosts`). **Accessories** in a service's menu runs on every host the accessory is configured for,
  and has reboot, boot and details for all accessories at once.
- **Each project follows a branch**: origin's default branch unless you pick another one from the
  branch name under the project's title (or with `kgui branch`). Deploy defaults to it, and
  "behind" counts from it.
- **Deploy units** come from `config/deploy*.yml` on the followed branch and are grouped into targets:
  - `deploy.yml` + `deploy.workers.yml` → target `default` (web + workers)
  - `deploy.ff.yml` without `servers`/`registry`/`builder` → destination, run as `-c config/deploy.yml -d ff`
  - `deploy.acme.yml` with a full config → standalone, `-c config/deploy.acme.yml`
- **Status** comes straight from Docker on each host (`ssh <user>@<host> docker ps`, using Kamal's
  `service`/`role`/`destination` labels). It shows which commit runs where, how far behind the
  followed branch it is, and which older versions you can roll back to. The last check is saved per
  project and shown at startup; origin and the servers are only asked again on **Refresh** or after a
  run in the project. Checks share one ssh connection per server and run at most three at a time
  per server.
- **Up to three deploys run at once**, across projects; more are queued and start as slots free up.
  Each deploy builds its image locally and opens several ssh connections, so more at once tends to
  overload the Mac or the servers' sshd.
- **Logs** stream with `docker logs --follow` over ssh into a filterable console.
- **Interactive commands** (`kamal app exec -i`, aliases like `console`/`tinker`, **Open shell**
  on a service or accessory) run in a built-in terminal tab: a real pseudoterminal with an
  xterm-compatible screen (colors, cursor keys, Ctrl+C, paste, scrollback, ⌘C on a selection).
  They run against the commit in the deploy worktree, like every non-deploy command. Closing the
  tab hangs up the session. Terminal sessions aren't recorded in History.
- **History**: every run is stored with its commit, outcome and full output
  (`…/kgui/history.sqlite`, `…/kgui/logs/<id>.log`). Secret values the app fetched for
  the run are replaced with `[REDACTED]` in the output, should a command print one.

## Secrets

`.kamal/secrets` is committed to the repo and only holds references to 1Password:

```
APP_KEY=$(kgui secret op://deploy/my-app/APP_KEY)
```

Before running kamal, the app reads every reference with **one `op` call per item**
(one Touch ID prompt) and passes the values to the kamal process through environment
variables. Nothing is written to disk. In a terminal, use
`kgui kamal …` for the same: under plain `kamal`, every `kgui secret` calls `op` itself, which takes
over a second per secret while kamal prints nothing.
A field missing in 1Password is an error; an empty field resolves to an empty string.

Migrate files that use the old bash adapter (`op-read-item-field`). Without `--write` it only
shows what would change:

```bash
kgui migrate-secrets path/to/repo/.kamal/secrets*
```

```bash
kgui migrate-secrets --write path/to/repo/.kamal/secrets*
```

Both styles in use are handled: direct calls, and `$OP_HELPER $OP_ITEM …` with variables
assigned in the same file. Files using `kamal secrets fetch` are left alone; they work as-is.

## Command line

The app is also the `kgui` command. **Settings → Tools → Install command line tool** puts a link
at `~/.local/bin/kgui` that leads to the app, so the command is updated with the app and follows
it when it is moved; there is nothing to install again. `~/.local/bin` has to be on your PATH.

Settings shows which `kgui` your terminal runs: the app, or a separate copy that the app's updates
don't reach (`~/.cargo/bin/kgui`, say) and that falls behind. A copy at `~/.local/bin/kgui` is only
replaced after you confirm, and nothing outside `~/.local/bin` is touched: a copy that comes earlier
on PATH is pointed out for you to remove. `kgui --version` prints the version and commit, and
`kgui doctor` the binary that is running, so a copy left behind is easy to spot.

```
kgui projects                          # projects and their deploy targets
kgui add GIT_URL                       # add a project (clones it)
kgui remove PROJECT                    # remove a project and its clone
kgui fetch PROJECT                     # fetch from origin
kgui branch PROJECT [BRANCH|--default] # show or set the branch a project follows
kgui status PROJECT                    # containers per host
kgui kamal ARGS…                       # run kamal here, reading each 1Password item only once
kgui secret op://VAULT/ITEM/FIELD      # for .kamal/secrets
kgui migrate-secrets [--write] FILE…
kgui doctor                            # which kgui, kamal, op, gh, git and ssh are used
kgui --version                         # version and commit of this kgui
```

At every start the app links itself into `…/kgui/bin/` and puts that first on PATH for kamal
processes, so `.kamal/secrets` always uses the app's own `kgui`, with or without the link in your
terminal. Started as `kgui`, the app never opens its window: an unknown command prints the usage.
Cancelling a run stops kamal's whole process group, including the ssh and docker processes it started.

On a machine without the app, install the CLI on its own: unpack
`kgui-nightly-macos-universal.tar.gz` from the nightly release into a folder on PATH, or build it:

```bash
cargo install --path crates/kgui-cli
```

That is a separate copy, which you update yourself.

## Requirements

- `kamal` installed in some Ruby (mise, rbenv, asdf or chruby installs are auto-detected,
  newest Ruby first; override in Settings)
- `op` (1Password CLI) with desktop app integration
- `gh` signed in, for browsing GitHub (adding by URL works without it)
- ssh access to the servers (VPN)

## Development

```bash
cargo run -p kamal-gui
```

```bash
cargo test --workspace
```

Build `Kamal GUI.app` (in `target/release/bundle/`):

```bash
./scripts/bundle-macos.sh
```

Layout:

- `crates/kgui-core`: all logic (project registry, git, GitHub, secrets, kamal, status, run engine, history, CLI)
- `crates/kgui-cli`: the `kgui` binary
- `app`: the egui desktop app (sidebar, project view, console, dialogs)
- `scripts/bundle-macos.sh`: wraps the release binary in a `.app`

The UI is light-only and uses [Geist](https://vercel.com/font) (bundled, SIL Open Font License,
see `app/assets/fonts/Geist-OFL.txt`) with SF Mono for code when available.

## Current limitations

- One run per project at a time, since runs share the deploy worktree.
- Kamal runs locally: images are built on your Mac and the servers must be reachable.

## License

[MIT](LICENSE). The bundled [Geist](https://vercel.com/font) font is under the
SIL Open Font License (`app/assets/fonts/Geist-OFL.txt`).
