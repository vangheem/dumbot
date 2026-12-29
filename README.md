<p align="center">
  <img src="assets/logo.png" width="128" height="128" alt="dumBot logo: a smiling robot over a .md tag">
</p>

<h1 align="center">dumBot</h1>

A native desktop app for running your own bots, like a local Grok bot, powered by
[opencode](https://opencode.ai) and a folder of markdown files. Built with
[Rune](https://github.com/anomalyco/rune),
like [gitsnack](https://github.com/vangheem/gitsnack).

A bot is a folder of markdown. You give it a name and a purpose. It writes its own
instructions, keeps notes, does the job (on your computer, or in your browser through the
browse MCP), and decides when it should run next. The next run starts from whatever it wrote
down.

## Install

On macOS or Linux (Ubuntu, Debian, Fedora, …):

```sh
curl -fsSL https://raw.githubusercontent.com/vangheem/dumbot/main/install.sh | sh
```

It downloads the latest release for your machine, checks its SHA-256 and installs `dumbot` to
`~/.local/bin`, and links it into `/usr/local/bin` too (sudo only if that needs it), so every
shell finds it. Options (after `sh -s --`): `--server` installs it as a server (below),
`--cli` the command line only, `--version v0.3.0` a given release, `--dir DIR` somewhere
else. On macOS, Homebrew works too:

```sh
brew install vangheem/tap/dumbot
dumbot install-app        # optional: ~/Applications/dumbot.app (macOS)
```

To run your bots on another machine (a home server, a VPS), install it there as a server:

```sh
curl -fsSL https://raw.githubusercontent.com/vangheem/dumbot/main/install.sh | sh -s -- --server
```

It runs at boot (systemd or launchd) on port 7457; then connect to it from the app (see
[Bots on a server](#bots-on-a-server)).

### Requirements

- [Docker](https://www.docker.com/) (Docker Desktop on macOS). Every run is in a container.
- [`opencode`](https://opencode.ai) v2 where you run the app, set up with your providers:
  bots use its config and logins (a server gets them from the app).
- Strongly recommended: [Browse](https://opencode.ai/product/browse) from opencode, so bots
  can use your browser ([how dumBot uses it](#browser-automation-with-browse)).

### Updates

The app checks GitHub for new releases every few hours and offers **Update and restart**
(through Homebrew for Homebrew installs; otherwise it downloads the release, checks its
SHA-256 and replaces itself). A server updates itself: it installs each new release and
restarts (`DUMBOT_NO_AUTO_UPDATE=1` in its service turns that off). Prebuilt binaries are also
on the [releases page](https://github.com/vangheem/dumbot/releases), and `make install` builds
from source into `~/.local/bin`.

## Getting started

1. Run `dumbot` to open the app.
2. Set up [Browse](https://opencode.ai/product/browse) so bots can use your browser (bots on a
   server use [the server browser](#the-server-browser) instead).
3. **New bot** (⌘N): give it a name and describe what it's for ("Every morning, check my
   Gmail, archive newsletters and summarize what needs a reply"). Its first run works out
   how to do the job, rewrites its own instructions and picks its schedule.
4. Give it what it needs from the bot's **•••** menu: secrets (**Environment…**), documents
   (**Upload…**), MCP servers (**MCP…**) and tools (**Container…**).

## Features

- A list of bots with their next wake-up or running status. **New bot** (⌘N) creates one and
  starts its first run, where it works out how to do its job and picks a schedule.
- The bot's markdown files, rendered, refreshed as runs change them.
- Each run's model, token usage and cost, and its transcript: tool calls, permission requests to allow or reject, a composer to
  message the run, and **Stop**. What a run used is kept with its history, and a bot's
  totals by model sit under its model picker.
- A **Schedule** tab listing each wake-up (a one-off, an interval, each weekly rule) with its
  next time and note, to remove any of them or add one: once on a day and time, weekly on
  chosen days, or repeating every so many minutes, hours or days.
- **Run now** opens a small dialog where you can tell the bot what to focus on; what you
  type becomes your message to it for that run.
- **Upload…** in the bot's **•••** menu (or drop files and folders on the bot) copies them into
  the bot's `files/`, wherever it runs, for it to use and refer to; the Files tab lists them.
- **Artifacts**: bots publish pages (HTML with its CSS and scripts, or Markdown, shown
  rendered) from their `artifacts/` folder with `dumbot publish <bot> <path>`, and give you
  the link. Each bot's **Apps** tab lists what it published, with a button to open each
  one. Each link carries a key that opens one folder and everything in it, and nothing else. A page can have a backend: `dumbot serve <bot> todo/api --port 8123 -- <command>`
  sends requests for `artifacts/todo/api/…` to that port in the bot's container, starting
  the command whenever nothing listens there, so artifacts can be little apps that keep
  data. Pages aren't sandboxed: they share the server's address and storage, and their
  scripts can reach what else it serves there (including the server browser's viewer, if
  you've opened it). Bots on this computer are served at `http://127.0.0.1:7458` while the
  app runs; on a server, on its own port, at the address `dumbot server url` shows
  (`dumbot server tunnel` sets it to the tunnel's). Deleting `artifacts.key` in dumBot's
  data folder revokes every link.
- **Bot messaging is opt-in**: in a bot's **••• › Bot messaging…**, choose which bots it can
  message. Only those bots and their purposes appear in its system prompt on each new run.
  For two-way messaging, enable each bot in the other's settings. Folders, files and variables
  stay each bot's own.
- A default model (bottom of the sidebar) and a model per bot. Changing either also switches
  the bot's latest run, so a run that's working or that you message next uses it.
- **Users and shared bots** (on a server): bots belong to the user who created them, and a
  bot's owner (or root) can share it with other users from **••• › Sharing…**. Shared users
  can use the bot — read and edit its files, start runs, change its schedule and settings —
  but only the owner or root can share or delete it. Root, the server's owner, sees every
  bot, adds and removes users, approves new apps, and is the only one who changes global
  settings and variables (Instructions, global environment variables, global MCP servers, the
  default model). Existing bots and paired apps belong to root.

## Bots on a server

The app can manage bots that run on another machine (a home server, a VPS), which runs them on
schedule while your computer is off or the app is closed, with a browser of its own.

```sh
# On the server (Linux with systemd, or macOS), with Docker:
dumbot install-server          # runs `dumbot server` now and at boot (port 7457)
dumbot server approve <code> [user]
                               # pairs an app (the app shows the code), as root or `user`
dumbot server clients          # paired apps; `dumbot server revoke <fingerprint>` unpairs
dumbot server tunnel <host>    # reach it from anywhere through Cloudflare (below)
```

In the app, **Server…** (bottom of the sidebar) connects to it (or `dumbot connect <host>`).

- **Pairing**: each machine has its own key and self-signed certificate. The first time an app
  connects, the server doesn't know it; the app shows a code made from both keys. Approve it
  as the root user from **Users** in the app (first pairing: `dumbot server approve <code>` on
  the server, or `dumbot server approve <code> <user>` for another user). From then on all
  traffic is TLS between those two keys only: the app pins the server's, the server only
  answers approved apps. Someone in the middle would change a key, so the codes wouldn't
  match.
- **Users**: each paired app belongs to a user. Root (`dumbot server approve <code>`) owns the
  server: it can see and use every bot, manages users and paired apps under **Users** in the
  sidebar, and controls global settings and variables. Other users see the bots they own and
  the ones shared with them; they can share their own bots with others (`••• › Sharing…`).
  Bots on the server share its browser, and every bot gets the root user's opencode setup
  (models, agents, skills, MCP servers, logins, GitHub CLI token, git identity, time zone),
  which the root's app sends when it connects and every 10 minutes. Removing a user moves their
  bots to root and unpairs their apps.
- **Moving bots**: once paired, the app offers to move this computer's bots there (their
  folders, schedules, settings and own variables; not their run history).
- **Your setup**: bots on a server use the root user's opencode config (models, agents,
  skills, MCP servers), logins, opencode version, GitHub CLI token, git identity and time
  zone, which the root's app sends when it connects and every 10 minutes. The server keeps
  the latest (owner-only) for runs while the app is closed.
- **It all comes back after a reboot**: the server and tunnel are services (systemd with
  lingering, or launchd), the server browser restarts with Docker, and pairings, bots and
  logins are files on the server.

### The server browser

Bots on a server use a real Chrome running on the server (Linux x86_64), with the browse
extension and relay, set up and paired by itself the first time the server starts
(`dumbot-browser` container). It works while your computer is off.

- **Signing in**: **Server browser** in the sidebar opens it in your own browser (a remote view,
  carried over the paired connection; nothing is exposed on the network). Sign in to the sites
  your bots use once: Chrome's profile lives in `~/.local/share/dumbot/browser` on the server,
  so logins survive restarts, reboots and updates (Chrome saves new cookies within about 30
  seconds).
- **Handoffs**: when a bot needs you (a login, 2FA, a captcha), the app tells you (and shows
  it under **Server browser**); open the browser, do your part and click **Continue** on the
  page. A bot whose handoff times out leaves that part for a later run.
- Chrome keeps its own sandbox (the container runs with Docker's seccomp filter off instead of
  Chrome's `--no-sandbox`). The relay and the viewer listen on the server's loopback only.

### From anywhere: a Cloudflare tunnel

```sh
cloudflared tunnel login                         # once, if cloudflared isn't logged in yet
dumbot server tunnel bots.example.com            # on the server
```

It creates a tunnel of its own (`dumbot`), points the hostname at it and runs it as a service.
In the app, change the server's address to `wss://bots.example.com`. The connection is a
WebSocket through Cloudflare, with the same pinned TLS inside it: Cloudflare carries it but
can't read or change it. Changing the address keeps the pairing, and the app only accepts the
server it paired with, so a wrong address can't stand in for it.

### On your phone

The iOS and Android apps manage the bots on a dumBot server (there are no bots on the phone).
Connect with the server's address and approve the code from the root user's app (**Users**) or
with `dumbot server approve <code>`, as for the desktop app. From the phone you can see each bot's status, read its files and
runs, message a run, answer its permission requests, stop or start runs, remove wake-ups, and
create or delete bots. Bots use the opencode setup the desktop app last sent the server.

The apps aren't in the App Store or Google Play yet; install them by hand from the
[releases page](https://github.com/vangheem/dumbot/releases).

**Android** (8.0 or newer):

The easiest way, with automatic updates, is [Obtainium](https://obtainium.imranr.dev), which
installs and updates apps straight from GitHub releases. Install Obtainium, then on the phone
tap [Add dumBot to Obtainium](https://apps.obtainium.imranr.dev/redirect?r=obtainium://add/https://github.com/vangheem/dumbot)
(or in Obtainium tap **Add App** and paste `https://github.com/vangheem/dumbot`). It follows
tagged releases and skips the rolling `latest` prerelease.

Releases are signed with dumBot's release key. To check an APK, `apksigner verify --print-certs
dumbot-android.apk` should show the SHA-256 certificate digest
`6ce1a254568449a414316d96cfa58751177f78c474726aefd56e3c2e0eae9cd8`.

To install by hand instead:

1. On the phone, open the release page and download `dumbot-android.apk`.
2. Open it. Android asks to allow installing apps from your browser (or Files app): allow it,
   go back and tap **Install**. Play Protect may warn about an unknown developer; choose
   **Install anyway**.

Or from a computer with `adb` and USB debugging on: `adb install -r dumbot-android.apk`.
Builds signed with a different key than the one installed (debug-signed builds, or releases
up to v0.6.6) won't install over it: uninstall dumBot first (pairing is redone on the next
connect).

**iOS** (16 or newer): `dumbot-ios.ipa` is unsigned, so iOS won't install it as it is. Either:

- Sign it as you install it with [Sideloadly](https://sideloadly.io) or
  [AltStore](https://altstore.io) and your Apple ID. A free Apple ID's install lasts 7 days
  (AltStore refreshes it); a paid developer account's lasts a year. Then on the phone, trust
  your Apple ID under Settings › General › VPN & Device Management, and turn on Developer Mode
  (Settings › Privacy & Security) when asked.
- Or build it signed on a Mac with Xcode, from a checkout of this repository:

  ```sh
  rustup target add aarch64-apple-ios
  IOS_SIGN_IDENTITY="Apple Development: you@example.com (TEAMID)" \
  IOS_PROVISIONING_PROFILE=~/Downloads/dumbot.mobileprovision \
  IOS_BUNDLE_ID=com.example.dumbot make ios
  xcrun devicectl device install app --device <device-id> mobile/target/ios/dumBot.app
  ```

  The profile (from the Apple developer site, or one Xcode made for any app with that bundle
  id) must cover the bundle id and your phone; `xcrun devicectl list devices` shows the id.

**iOS simulator**: unzip `dumbot-ios-simulator.app.zip` and
`xcrun simctl install booted dumBot.app`.

Allow dumBot on the local network when iOS asks, if your server is on your network.

## Browser automation with browse

Most useful bots work on websites: your email, a fantasy league, a store, an admin
dashboard. Many of those sites have no API, or need you logged in.
[**Browse**](https://opencode.ai/product/browse) from opencode is what makes those bots
possible. It's an MCP server and a Chromium extension that let agents use your real browser
(Chrome, Edge, Brave, Arc and others), with your tabs, logins and extensions. Agents open tabs
in the background, in collapsed groups out of your way, and read pages, click, type and take
screenshots. When it's your turn (a login, 2FA or a payment), they hand the tab back to you
and continue once you click Continue.

dumBot builds on it:

- Every bot's instructions tell it to use the browse tools for anything on a website, and to
  write down what it learns about a site (URLs, page layout, what to click) in its
  `AGENTS.md`, so later runs go straight to the right page.
- Subagents each open their own tabs, so a bot can research several pages at once.
- Bots can turn browser routines into skills and scripts that later runs reuse.

To set it up, install the
[browse extension](https://chromewebstore.google.com/detail/mfnicocicmmlkpjnaffgihfjhdgjkdjg)
from the Chrome Web Store; it walks you through the rest, including adding browse to opencode.
See [opencode.ai/product/browse](https://opencode.ai/product/browse) for details and
[github.com/anomalyco/browse](https://github.com/anomalyco/browse) for the source. Bots
without browse still work, but only with what the shell and simple web fetches can reach.

## Instructions, environment variables and scripts

- **Instructions** (sidebar) is markdown added to every bot's system prompt, and
  its subagents'. Use it for what every bot should know: "I have Gotify at …; the token is in
  `$GOTIFY_TOKEN`", your time zone, house rules. It's kept in
  `~/.local/share/dumbot/instructions.md`.
- **Environment variables**, global (sidebar) or per bot (••• › **Environment…**), are for secrets
  and settings. They live in `~/.local/share/dumbot/env.json` (owner-only), outside every
  bot's folder; each bot's container sees only its own. Each bot folder's opencode config
  sets its `shell` to the container's `dumbot-shell` (running `dumbot shell <slug>`), so every
  shell command the bot or its subagents run gets them. Bots are told only the names. The wrapper
  replaces any value in command output with `[$NAME]`, and permission rules block reading
  `env.json` and dumping the environment. A bot could still put a value somewhere outside
  command output (say, write it into a file and open that with the read tool); its
  instructions forbid that, but it isn't enforced.
- **Scripts**: bots keep reusable scripts in `scripts/`, which they can run without asking.
  Scripts get the environment variables and show up in the app.

## MCP servers for bots

Besides the MCP servers in your opencode config (turned on per bot under ••• ›
**Container…**), bots can have MCP servers of their own: for every bot (**MCP** in the sidebar)
or one bot (••• › **MCP…**). Add a remote server by URL (with headers) or a local one by
command (with environment variables); `{env:NAME}` fills in one of your variables. They're kept in
`~/.local/share/dumbot/mcp.json` (owner-only) where the bots run, and only bots get them.

Bots can also install MCP servers for themselves: `dumbot mcp <bot> add <name> --url …` or
`… add <name> -- npx -y <package>`, kept in the bot's `mcp.json` and on from its next run
(its container restarts opencode with them). Values can use `{env:NAME}` for the bot's
environment variables, filled in when dumBot writes the bot's opencode config, which bots
aren't allowed to read. The image has Node.js (npx) and uv (uvx); what a bot installs
itself (`npm install -g`, `pip install --user`, `uv tool install`) goes to its home, which
outlives its container.

## How bots work

Each bot lives in `~/.local/share/dumbot/bots/<slug>/`:

- `AGENTS.md`: who the bot is and how it works. Runs use the bot's folder as their working
  directory, so opencode loads it into every session. The bot rewrites it as it learns.
- `memory/*.md`: everything else it keeps (notes, logs, to-dos, things already handled).
- `files/`: files you uploaded for it to use (documents, data, references).
- `bot.json`: dumBot's record of the bot's model, schedule and runs.
- `.opencode/`: what dumBot writes before every run (from `src/prompts/`):
  - `agents/dumbot.md`: the agent every run uses. Its system prompt is the bot's operating
    loop: journal and update memory after each step, edit `AGENTS.md` the moment it learns
    something, fan independent work out to several subagents at once, review itself, then
    schedule the next run if its purpose needs one (bots that just wait for you stay on
    demand). It may edit its folder and run `dumbot wake` without asking.
  - `agents/dumbot-worker.md`: a subagent for parallel tasks, which writes its results under
    `memory/work/`.
  - `skills/dumbot-evolve/SKILL.md`: how to restructure `AGENTS.md` and write its own skills
    and subagents.

  The bot's own skills and subagents live beside them, and show up in the app.

The folder is a git repository, because opencode only loads a folder's `AGENTS.md` and
`.opencode/` agents in a project.

Every run is a new opencode session. Its first prompt says why the bot woke up and passes on
any note its last run left, and any messages waiting for it. Bots schedule themselves with:

```sh
dumbot wake <bot> in 30m                     # one-off: in 2h, in 1d, at 09:00, at 2026-12-01 09:00
dumbot wake <bot> every 6h --note "check the PR queue first"
dumbot wake <bot> on wed,thu at 19:00        # weekly rules add up: mon..sun, weekdays,
dumbot wake <bot> on sat,sun at 10:00,18:00  #   weekends, daily; several times per rule
dumbot wake <bot> off                        # clears everything
dumbot list                                  # every wake-up and its note
dumbot run <bot> [message]                   # start a run now, from a script or cron
```

A bot wakes at the earliest of its one-off, interval and weekly times. A `--note` belongs to
the rule or wake-up it was given with, and the run that wakes gets the notes of what fired. `dumbot wake` writes
`bot.json`; the running app re-reads bots every few seconds and starts the ones that are due.
A bot whose last run is still working (or waiting on its subagents) waits for it to finish.
On this computer, bots only wake while the app is running; times missed while it was closed
run once when it next starts. A server wakes its bots whether or not the app is open.

A bot can use `dumbot tell <bot> <message>` with its configured peers. The `peers` field in
its `bot.json` is a list of bot slugs (for example, `"peers": ["inbox-triage"]`) and defaults
to empty. Each run starts with the messages waiting for it. An idle bot wakes within a
minute; a busy one gets the message on its next run. From inside a container the message
waits in its `outbox/` for the app or server to move it. From your terminal you can tell
any bot, and the message goes to its inbox at once.

## Containers

Every run happens in the bot's own Docker container (`dumbot-<slug>`), running
`opencode serve`. Docker is required.

- **Image**: `dumbot-runner:<hash>`, built on your computer the first time a bot runs, so it
  matches your architecture. It has opencode (your host's version), git, gh, browse, a full
  dev toolchain (C/C++, Rust, Python, Node.js) and everyday tools, plus a Linux `dumbot`
  command line: downloaded from the release matching the app's version, or built from the
  checkout for development builds. The hash covers the
  Dockerfile (`src/docker/Dockerfile`), dumBot's version (and source, in development), and
  the host's opencode and browse versions, so a change to any of them builds a new image.
- **Mounts**, at the same paths as on the host: the bot's folder, your opencode config
  (models, auth, agents, skills), a file with the bot's environment variables, a persistent
  home of its own (`~/.local/share/dumbot/containers/<slug>/home`, where its opencode sessions
  live), and any folders you add.
- **Pausing**: containers aren't stopped between runs. One with no working run that isn't the
  selected bot is paused (`docker pause`) after a minute, and resumed in an instant for the
  next run or when you select the bot. A container whose image or settings changed is
  recreated on its next run.
- **Opt-in per bot** (••• › **Container…**): tools set up from your computer's own (GitHub CLI,
  logged in with your `gh auth token`; Browse, through the relay on your computer), MCP
  servers from your opencode config (ones that run a local command are flagged: they run
  inside the container), and more folders to mount.
- **Starting** shows each step (checking Docker, building the image, resuming the container,
  waiting for opencode, …) with its time, live in the run panel and the sidebar.
- **Issues**: the sidebar shows problems running bots (Docker missing, a failed image build
  with its log, a container that stopped, a tool that isn't logged in on the host, …).
  `dumbot doctor` prints the same.

## Development

```sh
make run
make test
make lint
cargo test -- --ignored        # also hits the local opencode service and GitHub
DUMBOT_DATA_DIR=/tmp/c cargo test remote_bot -- --ignored   # a bot on a paired server
cargo build --no-default-features   # the command line only, as built into the image
cargo run -- --snap out.png --scene demo --size 1440x900 --theme dark
```

- `src/app/`: app state, the scheduler loop and the views (`agent.rs`: the right-hand
  run panel; `dialogs.rs`: the modal dialogs).
- `src/bots.rs`: bot folders, `bot.json`, the `dumbot` agent and starting runs.
- `src/schedule.rs`: parsing and describing wake-up times.
- `src/cli.rs`: `dumbot wake`, `run` and `list`.
- `src/env.rs`: bots' environment variables and the `dumbot shell` wrapper.
- `src/container.rs`: the image, bots' containers, pausing, and `dumbot doctor`.
- `src/opencode.rs`: client for opencode's HTTP API (in each bot's container).
- `src/api.rs`: every request the app makes, handled in-process or by a server.
- `src/remote.rs`, `src/transport.rs`, `src/server.rs`: pairing and TLS (over TCP, or a
  WebSocket through a proxy), `dumbot server`, its service and its Cloudflare tunnel.
- `src/browser.rs`, `src/view.rs`, `src/docker/browser.Dockerfile`: the server browser and
  its remote view.
- `src/context.rs`: what a server's bots take from the app's computer.
- `src/mcp.rs`: bot-only MCP servers.
- `src/store.rs`: app settings (`~/.local/share/dumbot/state.json`).
- `src/update.rs`, `src/appbundle.rs`: self-update and the macOS app bundle.
- `mobile/`: the phone apps, a workspace of its own on a newer Rune (with Android). The UI is
  `mobile/src/lib.rs`, on the same `api` requests as the desktop app. Android runs it in
  Rune's Android host (`RuneActivity`); iOS in a small UIKit shell (`mobile/ios/Host.swift`,
  scene-based, with the keyboard) that drives `rune::embed::LayerHost` (`mobile/src/ios.rs`).

```sh
cd mobile && cargo run                 # a phone-sized window on the desktop
cargo run -- --snap out.png --scene bot
make android                           # mobile/dist/dumbot-android.apk (ANDROID_HOME, an NDK, kotlinc)
make ios                               # mobile/dist/dumbot-ios.ipa; IOS_SIGN_IDENTITY and
                                       # IOS_PROVISIONING_PROFILE sign it
make ios-sim                           # for the iOS simulator
```

## Releasing

Run the **Release new version** workflow (`gh workflow run bump-version.yml -f bump=patch`).
It bumps the version, tags `vX.Y.Z`, and the release workflow builds macOS and Linux
binaries and the phone apps, publishes the GitHub release, and updates the formula in
[vangheem/homebrew-tap](https://github.com/vangheem/homebrew-tap). Every push to `main` also
refreshes a rolling `latest` prerelease. It needs the `RELEASE_DEPLOY_KEY` and
`HOMEBREW_TAP_DEPLOY_KEY` secrets, as gitsnack does. With `ANDROID_KEYSTORE_B64` (a base64
keystore), `ANDROID_KEYSTORE_PASSWORD` and `ANDROID_KEY_ALIAS` the APK is signed with that key
instead of a debug one, so updates install over it; tagged releases fail without them. Never
change the key: Android and Obtainium refuse updates signed with another one.

## License

MIT
