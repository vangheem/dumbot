# dumBot

## CI and macOS

CI (`.github/workflows/ci.yml`) runs fmt, clippy and tests on Linux only. Code behind
`cfg(target_os = "macos")` / `cfg!(target_os = "macos")` (launchd, the app bundle, Docker
Desktop handling, in `src/appbundle.rs`, `src/server.rs`, `src/app.rs`, `src/container.rs`) is
not checked there. When you change macOS code, check it locally on a Mac:

    cargo clippy --all-targets -- -D warnings
    cargo test <the relevant tests>

Only the release builds that need Apple tools (the macOS universal binary and iOS) run on
macOS runners; everything else, including the Android app, builds on Linux.
