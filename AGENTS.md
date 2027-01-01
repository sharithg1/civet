# Notes for coding agents

Civet is a remote-first workspace for coding agents: a Rust daemon (`civetd`)
on a Linux dev box owns repos, worktrees and every pane's PTY and screen, and a
macOS app (`civet-app`, pure Rust on [GPUI](https://www.gpui.rs)) draws them
over a mosh-style QUIC transport. The full developer guide is
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md); this file is the short version
plus the rules that matter when an agent is working here.

## Layout

```
crates/civet-proto/      wire types, handshake, version gates; no I/O
crates/civet-transport/  QUIC + stream transport, the resumable ClientSession
crates/civet-term/       server-side terminal per pane, diffs, scrollback
crates/civet-session/    PTYs, repos/worktrees (git CLI), agent status
crates/civetd/           the daemon, the client bootstrap library, civet-cli
crates/civet-client/     the app's client core (no UI toolkit)
crates/civet-app/        the GPUI desktop app (macOS only; not a default member)
crates/civet-update-signer/ signs update bundles for scripts/bundle.sh (not a default member)
tests/e2e/               civet-e2e hardening harness (not a default member)
scripts/                 dev fixtures, remote builds, bundling, releases
docs/                    ARCHITECTURE, INTERFACES (the binding contract), RELEASING, …
.claude/skills/          make-pr, babysit-pr
```

`cargo build` / `cargo test` at the root cover the daemon-side crates and
`civet-client` only; build the app with `-p civet-app`. `.cargo/config.toml`
has `check-core`, `test-core` and `clippy-core` aliases for everything but the
app.

## Requirements

- Rust via rustup; `rust-toolchain.toml` pins the version. In non-interactive
  shells: `export PATH="$HOME/.cargo/bin:$PATH"`.
- The app builds and runs on macOS only (Command Line Tools are enough).
- Linux daemons for remote hosts: zig + `cargo-zigbuild`
  (`scripts/build-remote.sh`).

## kit (shared with Boa)

The theme, fonts, chrome, toasts, platform hooks, the generic updater and the
dev input / screenshot tooling come from [kit](https://github.com/sharithg1/kit),
a git dependency pinned by release tag (`tag = "vX.Y.Z"`, see kit's
[releases](https://github.com/sharithg1/kit/releases)) in
`crates/civet-app/Cargo.toml` (both the
`[dependencies]` and `[dev-dependencies]` lines). kit pins gpui /
gpui-component with `=`, and the workspace `Cargo.toml` must pin exactly the
same versions.

To work on kit and Civet together, clone kit next to this repo. This repo's
`.cargo/config.toml` is committed, so don't put the patch there; use a Cargo
config in a parent directory (Cargo reads every `.cargo/config.toml` from the
current directory up), e.g. `../.cargo/config.toml`:

```toml
[patch."https://github.com/sharithg1/kit"]
kit = { path = "kit" }   # relative to the directory holding .cargo/
```

That applies to every repo under that directory (Boa too), so remove it when
done. It does not reach Civet's worktrees (`~/.civet/worktrees/<repo>/`): put
the same file, with an absolute `path`, in `~/.civet/worktrees/.cargo/`. Land the change in kit first (its own CI and PR) and release it (kit's
README, "Releases"), then bump the `tag` here and run `cargo update -p kit`
in a Civet PR.

## Protocol compatibility

Old daemons keep running with live panes after the app updates, so the wire
format is append-only (details: [docs/INTERFACES.md](docs/INTERFACES.md)):

- postcard is positional: new `Request` / `Response` / `Event` variants go at
  the end of the enum in `crates/civet-proto`; never reorder, remove or change
  existing variants or struct fields.
- A new request gets a `*_MIN_DAEMON_VERSION` constant
  (`crates/civet-proto/src/lib.rs`) set to the version that introduces it, and
  clients check the daemon's version before sending it. A new event the
  daemon sends gets a `*_MIN_CLIENT_VERSION` the same way.
- The version lives in `[workspace.package]` and in the app bundle; they must
  agree (`scripts/check-version.sh`).

## Checks before merging

CI (`.github/workflows/ci.yml`) runs the full suite on macOS and Linux. Locally,
run what matches the change and check each exit code (piping into `grep` /
`tail` hides failures):

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo nextest run -p <crate> --all-features --locked      # each crate you changed
cargo nextest run -p civetd --test e2e <filter>           # daemon / session / transport / protocol changes
cargo nextest run -p civet-e2e <filter>
scripts/check-version.sh                                  # version changes
cargo deny --locked check licenses                        # dependency changes
```

Run `export CARGO_INCREMENTAL=0` in the same shell command as these (CI sets it
too): each mix of packages and features gets its own incremental cache, Cargo
never deletes old ones, and `target/` grows by tens of GB in a day. Run
`cargo clean` in a worktree you are done with, once nothing is running from its
`target/`.

Don't run the whole workspace's tests locally: the e2e tests make it slow and
CI runs them on every PR. The `make-pr` skill has the full PR recipe
(branch, checks, one release-notes label).

Dependencies must stay MIT / Apache-2.0 / BSD-style or unmodified MPL-2.0
(`deny.toml`); no GPL / AGPL / LGPL. Replace a dependency rather than widening
the allow list.

## Running the app while the user works

The user keeps working on this Mac while you test, so the app must never pop up
or take the focus, and must never touch real Civet state:

- Every run: `CIVET_DEV_BACKGROUND=1` (feature `dev-hooks` or `screenshot`),
  a scratch `CIVET_STATE_DIR`, and `CIVET_WEBKIT_DIR` pointed at scratch.
  `scripts/gpui-dev-fixtures.sh <scratch>` sets all of that up (a local
  daemon, a repo with worktrees, panes) and writes `<scratch>/env`.
- Capture with `CIVET_SCREENSHOT=<png>` or `shot <png>` in a
  `CIVET_DEV_INPUT` command file; both render offscreen. Prefer
  `#[gpui::test]` tests for behaviour.
- Never use `osascript` / System Events activation, `open` on the app, or
  `screencapture` of the live window. Native chrome (traffic lights, menus,
  dialogs, notifications) needs a visible run: ask the user first.
- Never use `~/.civet` or the user's real app state. Kill only the processes
  you started (`kill <pid>`, never `pkill`), and stop the fixture's detached
  daemon with `scripts/gpui-dev-fixtures.sh <scratch> --stop`.

All dev variables are listed in
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#desktop-app).
