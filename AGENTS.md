# dumBot

Self-rewriting markdown bots that run on a schedule through opencode, each in its own Docker
container. One Rust binary, `dumbot`, is the desktop app, the command line, the server and
the tool bots run inside their containers. `README.md` covers what it does for users.

## Layout

- `src/`: the `dumbot` crate.
  - `app/`: the desktop app (Rune UI). `mod.rs` holds the state, scheduler loop and
    layout; `agent.rs` the right-hand run panel; `dialogs.rs` the modal dialogs.
    `view.rs`: the server browser's viewer in the app.
  - `api.rs`: every operation on bots as a `Request`; `handle` runs it on the machine the
    bots live on, whether that's this computer or a server, for an acting user (root,
    owner, shared user).
  - `remote.rs` (pairing, mutual TLS by fingerprint), `transport.rs` (TCP or WebSocket),
    `server.rs` (`dumbot server`, `install-server`, the self-updater), `context.rs` (what a
    server takes from the app's computer: opencode config, logins, gh token, git identity).
  - `container.rs`: each bot's container `dumbot-<slug>` and the image `dumbot-runner:<hash>`.
    It sets the container's environment, including `PATH`, which replaces the image's.
  - `bots.rs` (bots on disk), `schedule.rs` (wake-ups), `env.rs` (bots' env vars and
    `dumbot shell`), `mcp.rs`, `messages.rs` (bots messaging each other, `dumbot tell`),
    `users.rs` (server users, root, bot ownership and sharing),
    `browser.rs` (the server's Chrome), `opencode.rs`,
    `store.rs`, `update.rs` (release checks and self-install), `appbundle.rs` (macOS).
  - `cli.rs`: `dumbot <command>`; its `USAGE` is `dumbot help`.
  - `docker/Dockerfile`: the bots' image, built on the user's machine; any change to it (or
    the version) gives a new hash, so it's rebuilt. `docker/browser.Dockerfile`: the server
    browser.
  - `prompts/`: the prompts compiled into the binary (`agent.md` is what every bot is told
    about itself and its container, so keep it in step with the Dockerfile).
- `mobile/`: the iOS and Android apps (`dumbot-mobile`), which only manage bots on a server.
  Its own Cargo workspace, on a newer Rune revision; it depends on `dumbot` by path.
  `mobile/build.sh android|ios|ios-sim` builds them into `mobile/dist`; `cargo run` in
  `mobile/` opens a phone-sized window for development.
- `install.sh`: `curl … | sh` installer (`--server` also runs `dumbot install-server`).

## Features

`gui` (default) is the desktop app. `--no-default-features` is the command line only: what
runs inside bots' containers and on servers without a display. Code using Rune belongs behind
`gui`; check both builds when touching shared code.

## Developing

The toolchain is pinned in `rust-toolchain.toml` (and `mobile/rust-toolchain.toml`).

    cargo fmt
    cargo clippy --all-targets -- -D warnings
    cargo clippy --no-default-features --all-targets -- -D warnings
    cargo test <name>          # targeted; tests that reach GitHub or opencode are #[ignore]d
    cd mobile && cargo check   # the phone apps; not in CI

`make` has shortcuts (`make lint`, `make android`, …).

Style: comments and doc comments are short plain prose about behaviour, written for someone
reading the code cold. User-facing strings are plain, friendly sentences.

## CI and macOS

CI (`.github/workflows/ci.yml`) runs fmt, clippy and tests on Linux only. Code behind
`cfg(target_os = "macos")` / `cfg!(target_os = "macos")` (launchd, the app bundle, Docker
Desktop handling, in `src/appbundle.rs`, `src/server.rs`, `src/app/`, `src/container.rs`) is
not checked there. When you change macOS code, check it locally on a Mac:

    cargo clippy --all-targets -- -D warnings
    cargo test <the relevant tests>

Only the release builds that need Apple tools (the macOS universal binary and iOS) run on
macOS runners; everything else, including the Android app, builds on Linux.

## Releases

`.github/workflows/release.yml` builds on every push to `main` (replacing the rolling `latest`
prerelease: the Linux app, the CLIs and the Android APK) and on `v*` tags (a GitHub release
with every app, then the Homebrew tap). Assets: the macOS universal app, the Linux x86_64
app, the Linux CLI (x86_64 and aarch64, which bots' containers download to match the app's
version), the Android APK and the iOS builds.

If GitHub can't assign a hosted runner, `release-retry.yml` retries the failed jobs up to
twice, as soon as the release run finishes or on the half-hour schedule. It skips versions
superseded by a published release. Tag releases require every platform archive and checksum.

To release, run the "Release new version" workflow (`bump-version.yml`), or by hand: bump
`version` in `Cargo.toml` and the `dumbot` entry in `Cargo.lock` and `mobile/Cargo.lock`,
commit as `Release vX.Y.Z: <what changed>`, tag `vX.Y.Z` and push both. The release job
checks the tag matches `Cargo.toml`.

Installed copies update themselves: the app offers it, and `dumbot server` checks every 6
hours, installs the new binary and exits for its service manager to restart it.
`dumbot update` does it now (and restarts the server service, if there is one).
