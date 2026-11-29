<div align="center">

<img src="docs/assets/logo.png" alt="nocap logo" width="82" />

# nocap

**Know which AI account to cook first — before your $500 banked resets get cooked.**

[![Rust](https://img.shields.io/badge/Backend-Rust%20%28Axum%29-111113?style=flat-square)](Cargo.toml)
[![React](https://img.shields.io/badge/Frontend-React%20%2B%20Tailwind-111113?style=flat-square)](web/)
[![macOS](https://img.shields.io/badge/macOS-Menu%20Bar%20%2B%20Native%20App-111113?style=flat-square)](macos/)
[![RAM](https://img.shields.io/badge/Backend%20RAM-~13%20MB-16a34a?style=flat-square)](#architecture)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](LICENSE)

*Track real token capacity & expiring Banked Resets across **OpenAI Codex**, **Anthropic Claude**, and **Google Antigravity** — and continue any native session in one keystroke. No proxy lock-in, no Electron bloat, **no cap**.*

<br />

<img src="docs/assets/promo.gif" alt="nocap Live Demo" width="900" />

<sub>Full-resolution demo: <a href="docs/assets/promo.mp4">promo.mp4 (1280×800 H.264)</a> · Light &amp; Dark Mode · 1-Click Privacy Mode · Full EN / KO Localization</sub>

</div>

---

## Install (macOS)

### Option 1 — Homebrew (Recommended, 1-line install)
```bash
brew install --cask hyukkyulee-samwon/tap/nocap
```

### Option 2 — Direct Download (No Rust / Bun Required)
Download the latest [`nocap-macos-arm64.zip`](https://github.com/hyukkyulee-samwon/nocap/releases/latest) from GitHub Releases, unzip, drag `nocap.app` to `/Applications`, and launch. Built-in auto-updates keep you up to date automatically.

### Option 3 — Install & Connect with Your AI Agent (1 Copy-Paste)

Already using **Claude Code**, **OpenAI Codex**, or **Antigravity**? Don't set this up by hand — just paste this prompt into your agent. This repo ships with an [`AGENTS.md`](AGENTS.md) runbook so your agent builds `nocap.app`, connects all your accounts, and installs the `nocap` CLI + Skill straight into your chat:

```text
Clone https://github.com/hyukkyulee-samwon/nocap into ~/apps/nocap and follow AGENTS.md to build & launch nocap.app, auto-discover my local Codex / Claude / Antigravity logins, connect any extra accounts via OAuth, and install the nocap CLI + Skill so I can ask "what should I cook?" right inside chat.
```

---

## Use Right Inside Your Chat (CLI + Skill — Zero Context Overhead)

The best quota advisor is the one **you never have to switch windows to check**. Following the lightweight **CLI + thin Skill** pattern (zero permanent MCP schema bloat, works across **Claude Code**, **OpenAI Codex**, **Antigravity**, and **Cursor** with no restart), you can just ask right inside chat:

> *"What should I cook right now?"* / *"Which account has resets expiring soonest?"* / *"어느 계정부터 쓸까?"*

| Command / Tool | What It Does |
| :--- | :--- |
| `nocap cook [--task coding] [--lang ko\|en]` | Instant ranked **#1–#3 Cook Order**, native app to open, remaining tokens/value, and soonest **Banked Reset expiry in your local timezone**. |
| `nocap status [--lang ko\|en]` | Full multi-account quota snapshot, all Banked Reset local-timezone expiry dates, 14-day deadlines, and live `codex-reset.com` 24h/48h reset odds. |
| `nocap refresh [--lang ko\|en]` | Force-syncs live quotas from every connected provider and prints the fresh Cook Order. |
| `nocap update [--check]` | Checks GitHub Releases (or `main` for git clones), downloads/installs the latest `nocap.app`, and restarts automatically. |
| `nocap skill` | Prints the bundled `SKILL.md` for quick installation into any agent. |
| `nocap --mcp` *(optional)* | Built-in zero-dependency stdio MCP server (`nocap_cook_order`, `nocap_status`, `nocap_refresh`) for MCP-only clients like Claude Desktop. |

```bash
# Symlink the CLI + copy the thin bootstrap Skill (or use the in-app Setup Guide 1-click button)
ln -sf ~/apps/nocap/target/release/nocap /opt/homebrew/bin/nocap
mkdir -p ~/.claude/skills/nocap && cp ~/apps/nocap/skills/nocap/SKILL.md ~/.claude/skills/nocap/
nocap cook
```

---

## Why `nocap`?

Most AI quota trackers only show **remaining `%`** for one active login per tool. When you juggle multiple paid plans (e.g., **Codex Pro Max $500** + **Codex Pro $200** + **Claude Max 5x $100** + **Antigravity**), raw percentages lie:

- **58% left on a $500 Pro Max plan** is worth far more real tokens than **82% left on a $200 Pro plan**.
- **Expiring Banked Resets** represent entire full weekly refreshes that silently evaporate if you don't burn your current window first.
- **Forcing every model through a unified proxy** throws away each native harness's strengths — and hopping across 3 apps to find which thread is running burns your focus.

`nocap` is a **local-first quota advisor & Unified Sessions control center** (~13 MB Rust binary + native macOS Menu Bar app) that calculates **real estimated remaining tokens, dollar value at risk, exact local reset dates, and a ranked #1–#3 Burn Priority**, while letting you inspect and continue threads across Codex, Claude Code, and Antigravity from one place.

---

## Visual Tour

### Single-Glance Bento Dashboard (Light & Dark)
> Explicit colored provider badges (`● Codex`, `● Claude`, `● Antigravity`), exact local reset date/time on every quota bar (`4d 20h · Dec 2, 13:43`), local-timezone 14-day deadlines (`GMT+9`, `PST`, etc.), 7-day burn sparklines, and live 3-company Reset Radar.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/01-dashboard-light-en.png" alt="Bento Dashboard Light Mode" />
      <p align="center"><sub><b>Light Mode</b> — Cook-First Hero, App Badges, Exact Reset Dates &amp; Local TZ Deadlines</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/02-dashboard-dark-en.png" alt="Bento Dashboard Dark Mode" />
      <p align="center"><sub><b>Dark Mode</b> — True neutral monochrome zinc palette</sub></p>
    </td>
  </tr>
</table>

### Unified Sessions Control Center (Direct Native Thread Resume)
> Browse all local **OpenAI Codex**, **Claude Code**, and **Google Antigravity** sessions in a full-bleed ChatGPT-style 2-pane UI — sorted by **Running Now + Burn Priority** with live `5h` and `Weekly` quota pills and clickable per-account details in the sidebar.

| Provider | Open Exact Thread | Send Prompt from `nocap` |
| :--- | :--- | :--- |
| **OpenAI Codex** | Direct deep link (`codex://threads/<id>`) | **Direct Native CLI** (`codex exec resume`) in the exact thread & project `cwd` |
| **Claude Code / Desktop** | Direct deep link (`claude://code/continue` / `claude://resume`) | **Direct Native CLI** (`claude --resume`) in the exact thread & project `cwd` |
| **Google Antigravity** | Focuses Antigravity app *(no public thread deep-link URL yet)* | **Safe Copy Mode** — copies prompt & focuses app (never auto-pastes into the wrong chat to prevent context pollution) |

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/07-sessions-light-en.png" alt="Unified Sessions Light Mode" />
      <p align="center"><sub><b>Sessions (Light, Privacy Mode)</b> — Running Now pinned top + live 5h &amp; Weekly limits</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/08-sessions-dark-en.png" alt="Unified Sessions Dark Mode" />
      <p align="center"><sub><b>Sessions (Dark, Privacy Mode)</b> — Direct Codex / Claude CLI thread resume &amp; 2.5s live sync</sub></p>
    </td>
  </tr>
</table>

### Guided macOS Setup, Multi-Account OAuth & Tier Settings
> 1-minute macOS Setup & Permissions checklist with live Accessibility (`AXIsProcessTrusted`) status and 1-click CLI + Skill sync. Connect 2nd/3rd accounts from **Firefox**, **Chrome**, or copy the OAuth link without overwriting native CLI logins.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/09-setup-modal.png" alt="macOS Setup and Permissions Modal" />
      <p align="center"><sub><b>macOS Setup &amp; Permissions</b> — Accessibility, Keychain, 1-click CLI + Skill &amp; Alerts</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/05-oauth-modal.png" alt="Multi-Account OAuth Modal" />
      <p align="center"><sub><b>Multi-Account OAuth</b> — Direct Firefox / Chrome / Copy-Link launch</sub></p>
    </td>
  </tr>
</table>

---

## Core Features

| Feature | Details |
| :--- | :--- |
| **Same-Service Multi-Account** | Track multiple accounts for **OpenAI Codex**, **Anthropic Claude**, and **Google Antigravity** side-by-side via read-only local discovery or isolated browser OAuth, each clearly labeled with colored provider app pills. |
| **Real Token & Dollar Calibration** | Auto-detects `Pro Max ($500)`, `Pro ($200)`, `Max 5x ($100)`, `Max 20x ($200)`, `AI Pro ($20)` and self-calibrates Codex weekly capacity from actual `wham/profiles/me` daily token history. |
| **Banked Reset Expiry Math** | Fetches Codex Banked Resets (`wham/rate-limit-reset-credits`) with individual `expires_at` timestamps in your local timezone, adds them to total available tokens/value, and flags 7-day expiring value-at-risk. |
| **Unified Sessions Control Center** | Read-only streaming parser across `~/.codex/sessions`, `~/.claude/projects`, and `~/.gemini/antigravity/brain` (filtering internal subagent rollouts). Shows live `5h` + `Weekly` limits, **Running Now + Burn Priority** sorting, GFM Markdown, `⌘K`/`⌘\` shortcuts, **Direct CLI Resume** (`codex exec resume` / `claude --resume`) into the exact thread & project folder with 2.5s live sync, active run **Stop**, and **`+ New Chat`** launcher. |
| **14-Day Deadlines & 7-Day Sparkline** | Chronological 14-day timeline of Banked Reset expiries, weekly resets, and billing renewals in your local timezone with colored provider badges + exact reset dates on every account card + 7-day burn pace sparkline. |
| **3-Company Live Reset Radar** | Live [codex-reset.com](https://codex-reset.com) 24h/48h probability forecast & Tibo feed, community signals (`r/google_antigravity`, `r/ClaudeAI`), and 1-click official X watchlist (`@thsottiaux`, `@embirico`, `@ClaudeDevs`, `@bcherny`, `@_mohansolo`, `@OfficialLoganK`). |
| **Native macOS Menu Bar + Auto-Updater** | Self-contained `nocap.app` (SwiftUI Menu Bar showing clean capacity-weighted remaining `%`, per-account progress bars, 1-click **Launch at Login**, built-in **Auto-Updater** checking GitHub Releases every 6h with 1-click download/swap/restart, and instant `<10ms` reboot-safe startup) — **~13 MB backend RAM**, zero Electron. |
| **Full EN / KO Localization & Privacy** | Instant `EN / KO` switch covering both UI and backend Burn Priority recommendations/timeline, optional native macOS notifications, and 1-click Privacy Mode masking emails, prompts, and responses for safe screenshots. |

---

## Quick Install (macOS)

### Option 1: Prebuilt `nocap.app` Download (Zero Build Tools Needed — Auto-Updates Automatically!)
1. Download **`nocap-macos-arm64.zip`** from the [Latest GitHub Release](https://github.com/hyukkyulee-samwon/nocap/releases/latest).
2. Unzip and drag **`nocap.app`** into `/Applications`, then open it.
3. `nocap` automatically checks GitHub Releases every 6 hours and updates itself seamlessly (or run `nocap update` / click **Setup → Check Now** anytime).

### Option 2: Build from Source (Native macOS Menu Bar + App Window)
### Prerequisites
- **Rust** (`rustup`)
- **Bun** (or Node.js)
- **Xcode Command Line Tools** (`swiftc`, only needed to build the `.app`)

```bash
git clone https://github.com/hyukkyulee-samwon/nocap.git
cd nocap
cd web && bun install && cd ..
./macos/build-app.sh
open nocap.app
```
Drag `nocap.app` into `/Applications` to run it anytime — it automatically starts the bundled Rust backend on `127.0.0.1:4747` and shows your overall remaining quota `%` cleanly in your macOS menu bar.

### Option 3: Local Web Server Only
```bash
cd web && bun install && cd ..
./start.sh
# Open http://127.0.0.1:4747
```

---

## Architecture

```text
├── AGENTS.md                   # Runbook for AI agents to install & connect accounts automatically
├── skills/nocap/SKILL.md       # Thin agent skill for Claude Code, Codex, Antigravity & Cursor
├── src/                        # Rust (Axum) backend (~13 MB RSS)
│   ├── main.rs                 # Loopback HTTP API (127.0.0.1:4747), CLI subcommands & static UI
│   ├── advisor.rs              # Value-weighted Burn Priority engine (EN/KO), 14d timeline & burn pace
│   ├── analytics.rs            # Local 30-day Subscription ROI, project & model usage analytics
│   ├── status.rs               # Official OpenAI / Anthropic Statuspage incident poller
│   ├── updater.rs              # Built-in GitHub Releases & git-repo auto-updater
│   ├── sessions.rs             # Read-only Codex/Claude/Antigravity session scanner & native CLI resume
│   ├── setup.rs                # macOS Accessibility check, CLI/Skill installer & System Settings links
│   ├── mcp.rs                  # Zero-dependency stdio MCP server & `nocap` CLI subcommands
│   ├── oauth.rs                # Multi-account OAuth flows (Codex, Antigravity, Claude)
│   ├── news.rs                 # codex-reset.com API + Reddit community reset signals
│   ├── notifier.rs             # macOS native notification engine with cooldown dedup
│   ├── store.rs                # Local 0600 JSON vault (~/Library/Application Support/nocap/)
│   └── providers/              # Codex (usage + reset-credits + profiles), Claude, Antigravity
├── web/                        # React 19 + TypeScript + Vite + Tailwind CSS v4
├── macos/                      # Native SwiftUI Menu Bar popover + WKWebView window (NocapApp.swift)
└── docs/assets/                # Retina screenshots & H.264 / GIF promo demo
```

## Security & Privacy

- **100% Local:** Credentials, quotas, billing metadata, and local session logs never leave your machine (`~/Library/Application Support/nocap/store.json` with `0600` permissions).
- **Read-Only Discovery & Session Parsing:** Local CLI/app detection never modifies or rotates your native app credentials, and session reading is strictly read-only.
- **Official Native CLIs Only:** Resuming a Codex or Claude thread from Unified Sessions invokes your locally installed `codex` / `claude` CLI directly inside that session's original working directory.
- **Loopback Only:** Binds strictly to `127.0.0.1:4747`.

## Attribution & Inspiration

`nocap` is independently implemented from scratch in Rust, React, and Swift (MIT), and gratefully draws inspiration from the open-source AI developer tools community:

- **[codex-reset.com](https://codex-reset.com)** — Live Codex 24h/48h reset probability forecasts and community reset signals surfaced in the Reset Radar panel.
- **[@nguyenphutrong](https://github.com/nguyenphutrong) — [`quotio`](https://github.com/nguyenphutrong/quotio)** (MIT) — Early multi-account provider & quota endpoint research.
- **[@steipete](https://github.com/steipete) — [`CodexBar`](https://github.com/steipete/CodexBar)** (MIT) — Inspiration for customizable macOS menu bar quota display modes, live provider incident status badges, and Homebrew Cask distribution UX.
- **[@Loongphy](https://github.com/Loongphy) — [`codex-auth`](https://github.com/Loongphy/codex-auth)** & **[@shx2005](https://github.com/shx2005) — [`codex-account-switcher`](https://github.com/shx2005/codex-account-switcher)** — Inspiration and public API documentation for safe local `~/.codex/auth.json` account switching and Codex Banked Reset credit redemption (`/wham/rate-limit-reset-credits/consume`).
- **[@ryoppippi](https://github.com/ryoppippi) — [`ccusage`](https://github.com/ccusage/ccusage)** & **[@phuryn](https://github.com/phuryn) — [`claude-usage`](https://github.com/phuryn/claude-usage)** (MIT) — Inspiration for scanning local JSONL session logs to estimate cache-adjusted API-equivalent value, subscription ROI, and per-project/model usage breakdowns.
- **[@simonw](https://github.com/simonw) — [`claude-code-transcripts`](https://github.com/simonw/claude-code-transcripts)** — Inspiration for 1-click Markdown session transcript export.
- **[@hamed-elfayome](https://github.com/hamed-elfayome) — [`Claude-Usage-Tracker`](https://github.com/hamed-elfayome/Claude-Usage-Tracker)** — Inspiration for native Swift/SwiftUI macOS menu bar UX and in-app self-update workflows.

## License

[MIT](LICENSE)
