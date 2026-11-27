<div align="center">

<img src="docs/assets/logo.svg" alt="nocap logo" width="76" />

# nocap

**Know which AI account to cook first — before your $500 banked resets get cooked.**

[![Rust](https://img.shields.io/badge/Backend-Rust%20%28Axum%29-111113?style=flat-square)](Cargo.toml)
[![React](https://img.shields.io/badge/Frontend-React%20%2B%20Tailwind-111113?style=flat-square)](web/)
[![macOS](https://img.shields.io/badge/macOS-Menu%20Bar%20%2B%20Native%20App-111113?style=flat-square)](macos/)
[![RAM](https://img.shields.io/badge/Backend%20RAM-~13%20MB-16a34a?style=flat-square)](#architecture)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](LICENSE)

*Keep using every model in its **native app** (Antigravity for Gemini/Neon, Codex CLI/App for OpenAI Codex, Claude Code for Claude) — no proxy lock-in, no Electron bloat, **no cap**.*

<br />

<img src="docs/assets/promo.gif" alt="nocap Live Demo" width="900" />

<sub>Full-resolution demo: <a href="docs/assets/promo.mp4">promo.mp4 (1280×800 H.264)</a> · Light &amp; Dark Mode · 1-Click Privacy Mode · EN / KO Toggle</sub>

</div>

---

## Install & Connect with Your AI Agent (1 Copy-Paste)

Already using **Claude Code**, **OpenAI Codex**, or **Antigravity**? Don't set this up by hand — just paste this prompt into your agent. This repo ships with an [`AGENTS.md`](AGENTS.md) runbook so your agent builds `nocap.app`, connects all your accounts, and installs the `nocap` CLI + Skill straight into your chat:

```text
Clone https://github.com/hyukkyulee-samwon/nocap into ~/apps/nocap and follow AGENTS.md to build & launch nocap.app, auto-discover my local Codex / Claude / Antigravity logins, connect any extra accounts via OAuth, and install the nocap CLI + Skill so I can ask "what should I cook?" right inside chat.
```

---

## Use Right Inside Your Chat (CLI + Skill — Zero Context Overhead)

The best quota advisor is the one **you never have to switch windows to check**. Following the lightweight **CLI + thin Skill** pattern (zero permanent MCP schema bloat, works across **Claude Code**, **OpenAI Codex**, **Antigravity**, and **Cursor** with no restart), you can just ask right inside chat:

> *"What should I cook right now?"* / *"Which account has resets expiring soonest?"*

| Command / Tool | What It Does |
| :--- | :--- |
| `nocap cook [--task coding]` | Instant ranked **#1–#3 Cook Order**, native app to open, remaining tokens/value, and soonest **Banked Reset expiry in your local timezone**. |
| `nocap status` | Full multi-account quota snapshot, all Banked Reset local-timezone expiry dates, 14-day deadlines, and live `codex-reset.com` 24h/48h reset odds. |
| `nocap refresh` | Force-syncs live quotas from every connected provider and prints the fresh Cook Order. |
| `nocap --mcp` *(optional)* | Built-in zero-dependency stdio MCP server (`nocap_cook_order`, `nocap_status`, `nocap_refresh`) for MCP-only clients like Claude Desktop. |

```bash
# Symlink the CLI + copy the thin bootstrap Skill
ln -sf ~/apps/nocap/target/release/token-radar /opt/homebrew/bin/nocap
mkdir -p ~/.claude/skills/nocap && cp ~/apps/nocap/skills/nocap/SKILL.md ~/.claude/skills/nocap/
nocap cook
```

---

## Why `nocap`?

Most AI quota trackers only show **remaining `%`** for one active login per tool. When you juggle multiple paid plans (e.g., **Codex Pro Max $500** + **Codex Pro $200** + **Claude Max 5x $100** + **Antigravity**), raw percentages lie:

- **58% left on a $500 Pro Max plan** is worth far more real tokens than **82% left on a $200 Pro plan**.
- **Expiring Banked Resets** represent entire full weekly refreshes that silently evaporate if you don't burn your current window first.
- **Forcing every model through a unified proxy** throws away each native harness's strengths.

`nocap` is a **local-first decision engine & command center** (~13 MB Rust binary + native macOS Menu Bar app) that calculates **real estimated remaining tokens, dollar value at risk, 7-day burn pace, and a ranked #1–#3 Burn Priority**.

---

## Visual Tour

### Light & Dark Mode (Full Overview)
> Unified KPI strip (Total Available Tokens incl. Banked Resets), #1–#3 Burn Priority Advisor, 14-day Expiry/Reset/Renewal Timeline, 7-day Burn Pace Sparklines, and 3-Company Reset Radar.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/01-dashboard-light-en.png" alt="Dashboard Light Mode" />
      <p align="center"><sub><b>Light Mode (EN)</b> — Expanded Banked Resets &amp; 7d Burn Pace Sparklines</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/02-dashboard-dark-en.png" alt="Dashboard Dark Mode" />
      <p align="center"><sub><b>Dark Mode (EN)</b> — True neutral monochrome zinc palette</sub></p>
    </td>
  </tr>
</table>

### Priority-Sorted View & Task-Fit Recommendations
> Sort all connected accounts by live **Burn Priority score**, or filter the advisor by what you're about to cook (`Coding`, `Agent`, `Refactoring`, `Reasoning`, `Writing`).

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/03-priority-dark-en.png" alt="Priority-Sorted Dark View" />
      <p align="center"><sub><b>Cook Order (By Priority)</b> — Ranked across all providers by expiry &amp; value at risk</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/04-task-filter.png" alt="Task-Fit Filter" />
      <p align="center"><sub><b>Task-Fit Filter</b> — Instant re-ranking for Reasoning / Agent / Coding</sub></p>
    </td>
  </tr>
</table>

### Same-Service Multi-Account OAuth & Tier / Billing Settings
> Connect 2nd/3rd accounts from **Firefox**, **Chrome**, or copy the OAuth link without overwriting your native CLI logins. Customize plan tiers (`$20 / $100 / $200 / $250 / $500`), renewal dates, and manual Banked Resets.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/05-oauth-modal.png" alt="Multi-Account OAuth Modal" />
      <p align="center"><sub><b>Multi-Account OAuth</b> — Direct Firefox / Chrome / Copy-Link launch</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/06-settings-modal.png" alt="Account Settings Modal" />
      <p align="center"><sub><b>Tier &amp; Renewal Settings</b> — Price presets, task tags, API + manual Banked Resets</sub></p>
    </td>
  </tr>
</table>

---

## Core Features

| Feature | Details |
| :--- | :--- |
| **Same-Service Multi-Account** | Track multiple accounts for **OpenAI Codex**, **Anthropic Claude**, and **Google Antigravity** side-by-side via read-only local discovery or isolated browser OAuth. |
| **Real Token & Dollar Calibration** | Auto-detects `Pro Max ($500)`, `Pro ($200)`, `Max 5x ($100)`, `Max 20x ($200)`, `AI Pro ($20)` and self-calibrates Codex weekly capacity from actual `wham/profiles/me` daily token history. |
| **Banked Reset Expiry Math** | Fetches Codex Banked Resets (`wham/rate-limit-reset-credits`) with individual `expires_at` timestamps, adds them to total available tokens/value, and flags 7-day expiring value-at-risk. |
| **14-Day Timeline & 7-Day Sparkline** | Chronological 14-day strip of Banked Reset expiries, weekly resets, and billing renewals + 7-day daily usage sparkline (`On-track` / `Projected waste` / `May deplete early`). |
| **3-Company Live Reset Radar** | Live [codex-reset.com](https://codex-reset.com) 24h/48h probability forecast & Tibo feed, community signals (`r/google_antigravity`, `r/ClaudeAI`), and 1-click official X watchlist (`@thsottiaux`, `@embirico`, `@ClaudeDevs`, `@bcherny`, `@_mohansolo`, `@OfficialLoganK`). |
| **Native macOS Menu Bar + App** | Self-contained `nocap.app` (SwiftUI Menu Bar popover + `WKWebView` window) bundling the Rust server — **~13 MB backend RAM**, zero Electron. |
| **macOS Notifications & Privacy** | Optional native alerts for `<24h` Banked Reset expiry, `D-3` billing renewal, 5h recovery, and high global reset probability, plus 1-click email masking for screenshots. |

---

## Manual Quick Start (macOS)

### Prerequisites
- **Rust** (`rustup`)
- **Bun** (or Node.js)
- **Xcode Command Line Tools** (`swiftc`, only needed to build the `.app`)

### Option 1: Native macOS Menu Bar + App Window
```bash
git clone https://github.com/hyukkyulee-samwon/nocap.git
cd nocap
cd web && bun install && cd ..
./macos/build-app.sh
open nocap.app
```
Drag `nocap.app` into `/Applications` to run it anytime — it automatically starts the bundled Rust backend on `127.0.0.1:4747` and lives cleanly in your macOS menu bar.

### Option 2: Local Web Server Only
```bash
cd web && bun install && cd ..
./start.sh
# Open http://127.0.0.1:4747
```

---

## Architecture

```text
├── AGENTS.md                   # Runbook for AI agents to install & connect accounts automatically
├── src/                        # Rust (Axum) backend (~13 MB RSS)
│   ├── main.rs                 # Loopback HTTP API (127.0.0.1:4747) & static UI server
│   ├── advisor.rs              # Value-weighted Burn Priority engine, 14d timeline & burn pace
│   ├── oauth.rs                # Multi-account OAuth flows (Codex, Antigravity, Claude)
│   ├── news.rs                 # codex-reset.com API + Reddit community reset signals
│   ├── notifier.rs             # macOS native notification engine with cooldown dedup
│   ├── store.rs                # Local 0600 JSON vault (~/Library/Application Support/token-radar/)
│   └── providers/              # Codex (usage + reset-credits + profiles), Claude, Antigravity
├── web/                        # React 19 + TypeScript + Vite + Tailwind CSS v4
├── macos/                      # Native SwiftUI Menu Bar popover + WKWebView window wrapper
└── docs/assets/                # Retina screenshots & H.264 / GIF promo demo
```

## Security & Privacy

- **100% Local:** Credentials, quotas, and billing metadata never leave your machine (stored in `~/Library/Application Support/token-radar/store.json` with `0600` permissions).
- **Read-Only Discovery:** Local CLI/app detection never modifies or rotates your native app credentials.
- **Loopback Only:** Binds strictly to `127.0.0.1:4747`.

## Attribution

- Codex reset probability forecasts & feed powered by [codex-reset.com](https://codex-reset.com).
- Multi-account provider & quota endpoint research inspired by [nguyenphutrong/quotio](https://github.com/nguyenphutrong/quotio) (MIT).

## License

[MIT](LICENSE)
