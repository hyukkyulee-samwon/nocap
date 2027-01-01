<div align="center">

<img src="docs/assets/logo.png" alt="nocap logo" width="82" />

# nocap

**Multi-account AI quota autopilot for macOS — know which account to cook first, automate Banked Resets & 5h timers, and run Zero-Injection Quota-Gated Bots while keeping native Mac apps primary.**

[![Rust](https://img.shields.io/badge/Backend-Rust%20%28Axum%29-111113?style=flat-square)](Cargo.toml)
[![React](https://img.shields.io/badge/Frontend-React%20%2B%20Tailwind-111113?style=flat-square)](web/)
[![macOS](https://img.shields.io/badge/macOS-Menu%20Bar%20%2B%20Native%20App-111113?style=flat-square)](macos/)
[![Android](https://img.shields.io/badge/Android-Jetpack%20Compose%20%2B%20Rust%20JNI-111113?style=flat-square)](mobile/)
[![RAM](https://img.shields.io/badge/Backend%20RAM-~13%20MB-16a34a?style=flat-square)](#architecture)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](LICENSE)

*Local-first ~13 MB menu bar autopilot across **OpenAI Codex**, **Anthropic Claude**, and **Google Antigravity** — value-weighted Burn Priority, expiring Banked Reset automation, **Zero-Injection Quota-Gated Bots** (`Needs You` inbox), subscription perks & API credit studio, and QR-paired mobile control. No proxy lock-in, no Electron bloat, **no cap**.*

<br />

<img src="docs/assets/promo.gif" alt="nocap Live Demo" width="900" />

<sub>Full-resolution demo: <a href="docs/assets/promo.mp4">promo.mp4 (1280×800 H.264)</a> · Light &amp; Dark Mode · 1-Click Privacy Mode · Full EN / KO Localization · 100% Anonymized Demo Data</sub>

</div>

> **[Try the v0.0.20 beta on Mac and Android](https://github.com/hyukkyulee-samwon/nocap/releases/tag/v0.0.20)** · [한국어 릴리스 노트](https://github.com/hyukkyulee-samwon/nocap/releases/tag/v0.0.20) · [Latest release](https://github.com/hyukkyulee-samwon/nocap/releases/latest)
>
> Dictate Korean mixed with English coding terms, review the text as you speak and open the session directly from a completion alert. [Set up optional on-device dictation](#on-device-dictation).

---

## `nocap` in 5 Seconds: Native Mac Apps Stay Primary

> **TL;DR — Keep coding inside each provider's official native Mac app. `nocap` runs quietly in your menu bar (~13 MB RAM) as your multi-account quota brain, Banked Reset autopilot, and surplus-quota bot scheduler.**

- **1. Multi-Account Quota & Cook Order (Native Apps Primary):** Use **OpenAI Codex App / CLI**, **Anthropic Claude Desktop / Code**, and **Google Antigravity App / CLI** directly on Mac so you never lose native UX or day-one upstream features. `nocap` tracks every connected login side-by-side, computes real token/dollar urgency, protects reserve capacity, and switches active CLI/app credentials in 1 click.
- **2. Hands-Off Banked Reset & 5h Window Automation:** Auto-starts idle 100% 5h rolling timers with a 1-token ping, auto-redeems expiring Claude/Codex Banked Resets (holding macOS awake when needed), and fires `1h · 15m · 5m · 1m` manual expiry countdown alerts when Auto-Redeem is off.
- **3. Zero-Injection Quota-Gated Bots (`04 · Bots` & `Needs You`):** Put true surplus capacity to work without touching your active coding reserve. Schedule read-only-by-default background runs on official native CLIs (`codex exec --ephemeral`, `claude -p`, `agy -p`) with **zero prompt/skill injection** and Cook-Order trap protection — routing findings or isolated Git worktree diffs into a **`Needs You`** decision inbox.
- **4. QR-paired Android companion** — Monitor sessions, send follow-ups, review approvals and handle interrupted work from your phone. [세션 관리 사용법](docs/sessions.ko.md)

---

## Why `nocap`?

Most AI quota trackers only show **remaining `%`** for a single active login. When you juggle multiple paid plans (e.g., **Codex Pro Max $500** + **Codex Pro $200** + **Claude Max 20x $200** + **Google AI Ultra $250**), raw percentages hide what actually matters:

- **16% left on a $500 Pro Max plan with a Banked Reset expiring in 3 days** is far more urgent than **84% left on a $200 Pro plan**.
- **Idle 5h rolling windows, expiring Banked Resets, and overnight surplus capacity** silently evaporate unless started, redeemed, or safely put to work above your Protected Capacity reserve.
- **Included monthly API credits ($20–$100/mo per plan) & regional perks** (cloud storage, Colab compute, media bundles) often expire untouched every billing cycle.
- **Forcing Mac coding into a generic wrapper** throws away each provider's native app UX, local config, and latest updates.

`nocap` solves all four with a **~13 MB native Rust backend + SwiftUI macOS Menu Bar app** that computes real token capacity, dollar value at risk, 14/30-day burn-pressure timelines, and subscription utilization — while automating resets and quota-gated background bots cleanly around your native tools.

---

## Visual Tour

### 1. Field Instrument Dashboard & 14-Day Burn-Pressure Timeline (Light & Dark)
> Teenage Engineering × Braun hardware-inspired interface with **Anodized Warm Stone (Light)** & **Matte Gunmetal (Dark)** themes, **official 3-company brand colors** (OpenAI Monochrome · Anthropic Terracotta · Google Cobalt Blue), whole-card active channel highlights, **`⌘K` Command Deck**, discrete LED quota gauges with weekly pace pins, and a **heat-coded 7d / 14d / 30d Gantt Burn-Pressure Timeline** tracking Banked Reset expiries, non-renewing subscription cutoffs (`Forfeited at end` vs `Survives resubscribe`), and monthly API credit resets in your local timezone.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/01-dashboard-light-en.png" alt="Quotas Field Instrument Dashboard Light Mode" />
      <p align="center"><sub><b>Light Mode (Anodized Stone)</b> — Cook-First Hero, KPI Summary &amp; 14-Day Burn-Pressure Timeline</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/02-dashboard-dark-en.png" alt="Quotas Field Instrument Dashboard Dark Mode" />
      <p align="center"><sub><b>Dark Mode (Matte Gunmetal)</b> — Official Provider Brand Tokens &amp; Active Channel Highlights</sub></p>
    </td>
  </tr>
</table>

### 2. Multi-Account Modules, Reset Radar & 14D Field Spectrum Analytics
> Per-account hardware modules with **whole-card active glow**, 7-day VU mini-spectrums, **1-click Codex / Claude / Antigravity CLI & App switching**, isolated multi-profile **Claude.app** launching, 1-click Banked Reset redemption, live API credit strips, and **3-Company Reset Radar** (`codex-reset.com` odds + official X signals). Scroll down for permanent **`history.json` Quota Utilization & ROI Analytics** (`30d` / `90d` / `1y` / `All`) with a recessed **14D Field Spectrum Analyzer**, per-account LED recovery gauges, **AI Recap**, **Personal AI Vault**, and CSV/JSON export.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/03-accounts-bento-light-en.png" alt="Multi-Account Hardware Modules and Reset Radar" />
      <p align="center"><sub><b>Account Modules &amp; Reset Radar</b> — Active Card Highlights, 7D VU Sparklines, Banked Resets &amp; Live Odds</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/04-analytics-dark-en.png" alt="30d Subscription Utilization and 14D Field Spectrum Analytics" />
      <p align="center"><sub><b>14D Field Spectrum &amp; ROI Analytics</b> — Per-Account LED Utilization, Idle Spend &amp; API-Equivalent Value</sub></p>
    </td>
  </tr>
</table>

### 3. Country-Aware Subscription Perks & Included API Credits Studio
> Automatically maps every connected plan to a **country-aware Perks catalog** (`US`, `KR`, `JP`, `UK`, `DE`, `CA`, `AU`) so monthly API credits, cloud storage, Colab compute, and media perks never go unclaimed. Spend your expiring monthly API credits directly inside **API Studio** (**Chat**, **3-Provider Multi-Compare**, **Image Gen**) or route any local tool through the built-in **OpenAI/Anthropic/Gemini proxy with automatic key switching** (`127.0.0.1:4747`) with macOS Keychain storage and live balance sync.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/08-perks-modal.png" alt="Country-Aware Subscription Perks Modal" />
      <p align="center"><sub><b>Subscription Perks Hub</b> — Regional Availability Preview, Claim Tracking &amp; Monthly Value</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/07-api-studio-dark-en.png" alt="API Credits Pool and Multi-Compare Studio" />
      <p align="center"><sub><b>API Credits Pool &amp; Studio</b> — Active Priority Vault, Keychain Storage &amp; 3-Provider Multi-Compare</sub></p>
    </td>
  </tr>
</table>

### 4. Hands-Off Mac Automation & Mobile Companion QR Pairing
> Let `nocap` automate routine quota hygiene: **4 macOS Menu Bar display modes**, **3-provider 5h Session Timer Auto-Start**, **Expiring Banked Reset Auto-Redeem** (plus `1h · 15m · 5m · 1m` manual expiry countdown alerts and automatic macOS idle-sleep prevention), **Zero-Injection Quota-Gated Bots** (`04 · Bots`), opt-in **Automatic account switching**, and a **1-Click Telegram Bot**. Pair the **Android Companion App** in one scan over **Cloudflare Quick Tunnel** or **Tailscale HTTPS** with 3-way per-device scopes (`View only` / `Chat` / `Chat + tool approvals`) and a **3-Provider Local-Only Privacy Guard** that automatically locks down upstream cloud remote-control bridges.

Switching is manual by default. In **Settings → General & Updates → Automatic account switching**, choose providers and a remaining quota of **0%, 1% (default), 3%, 5% or 10%**. While nocap is running, it checks for another account when it sees either the 5-hour or weekly quota at or below that level. It respects your protected reserve. Running nocap replies stay in their original process. Restart open CLI sessions and the Codex or Antigravity app to use the new login. No message is retried and no banked reset is spent.

기본값은 수동 전환입니다. **설정 → 일반 · 업데이트 → 계정 자동 전환**에서 서비스와 남은 한도 **0%, 1%(기본값), 3%, 5%, 10%** 중 하나를 선택하세요. nocap이 실행 중일 때 5시간 또는 주간 한도가 설정값 이하로 확인되면 보호 용량을 제외하고 다른 계정의 한도를 확인합니다. 진행 중인 답변은 기존 세션에서 마칩니다. 새 계정을 쓰려면 열려 있는 CLI와 Codex·Antigravity 앱을 다시 시작하세요. 메시지를 다시 보내거나 저장된 리셋을 사용하지 않습니다.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/10-settings-automation-modal.png" alt="Automation Settings — Menu Bar, 5h Auto-Start and Auto-Redeem" />
      <p align="center"><sub><b>Hands-Off Automation</b> — Menu Bar Modes, 5h Auto-Start, Auto-Redeem &amp; Automatic account switching</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/09-mobile-pairing-modal.png" alt="Mobile Companion QR Pairing and Privacy Guard" />
      <p align="center"><sub><b>Mobile QR Pairing</b> — Cloudflare / Tailscale HTTPS, 3-Way Device Scopes &amp; Local Privacy Guard</sub></p>
    </td>
  </tr>
</table>

### 5. Unified Sessions (Built for Mobile Remote Control & Live Monitoring)
> Designed to bridge your Mac's official CLI harnesses (`codex app-server`, `claude --output-format stream-json`, `agy`) to your **Android companion phone** — and also available on desktop as a unified cross-provider monitor with a **Provider → Project → Chat** tree, **Git Worktree isolation**, live **Diff Drawer**, **`/btw` SideChat**, strict **`preview_id`-verified Relay Handoff**, **Manual 1-Click Interrupted Session Recovery**, and **2-pane Split View** with harmonized provider accents. *(For primary coding on Mac, we still recommend each provider's native desktop app — click the open-in-native-app button anytime.)*

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/05-sessions-studio-light-en.png" alt="Unified Sessions Studio with Live Diff Drawer" />
      <p align="center"><sub><b>Remote Sessions &amp; Diff Inspector (Light)</b> — Git Worktree Isolation &amp; Turn Diff Drawer</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/06-sessions-split-dark-en.png" alt="Unified Sessions 2-Pane Split View Dark Mode" />
      <p align="center"><sub><b>2-Pane Split Monitor (Dark)</b> — Codex &amp; Claude Harmonized Gunmetal Split View</sub></p>
    </td>
  </tr>
</table>

### 6. Personal AI Vault, Local AI Recap & Notification History
> Automatically archive your clean user & AI turns across **Codex**, **Claude**, and **Antigravity** into **Zstd-compressed local shards** with automatic secret redaction before upstream apps rotate old logs — searchable anytime and exportable as **SFT ChatML** or **RAG JSONL**. Generate **serverless 9:16 AI Recap cards** (`#d=` hash viewer), and review every alert in the persistent **In-App Notification History** center.

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/11-ai-vault-dark-en.png" alt="Personal AI Vault Zstd Local Archive" />
      <p align="center"><sub><b>Personal AI Vault (Dark)</b> — Zstd Local Archive, Secret Redaction &amp; SFT / RAG Export</sub></p>
    </td>
    <td width="50%">
      <img src="docs/assets/12-notifications-light-en.png" alt="Persistent In-App Notification History Center" />
      <p align="center"><sub><b>Notification History Center (Light)</b> — Category Filters, Unread Badges &amp; Deep-Link Jump</sub></p>
    </td>
  </tr>
</table>

---

## Try the beta on Mac and Android

nocap is in beta, so every version is numbered 0.x. The current one is [v0.0.20](https://github.com/hyukkyulee-samwon/nocap/releases/tag/v0.0.20), and the Mac app finds later versions by itself. Releases once numbered 1.0.0 to 1.9.35-beta.1 are now 0.0.1 to 0.0.20. An app that still shows 1.x sees 0.x as older and will not offer it, so install v0.0.20 once by hand.

| Device | Download from the beta release | Installation |
| --- | --- | --- |
| Apple silicon, macOS 13+ | `nocap-macos-arm64.zip` | Update the Mac first. Once work and updates finish, choose **Stop Server and Quit**. Unzip the download, replace `nocap.app` in Applications and reopen it. |
| Android 8.0+, arm64 | `nocap-android-arm64.apk` | Install the APK. For a new pairing, scan the QR code on your Mac and select the permissions for that phone. Keep the QR code and pairing link private. |

Download the matching `.sha256` file beside each package. From that folder on a Mac, run `shasum -a 256 -c nocap-macos-arm64.zip.sha256` or `shasum -a 256 -c nocap-android-arm64.apk.sha256`. Continue only if the check reports `OK`. The Mac build uses an ad hoc signature and has no Apple notarization.

⌘Q keeps the Mac server running. If you manage a separate CLI server, update and restart it too. The release-mode Android APK uses the same development certificate as the previous GitHub APK for in-place updates. Android may block installation of an older APK over a newer one. Uninstalling clears local data, including device pairings.

## Install (macOS)

### Option 1 — Homebrew Cask (Recommended)
```bash
brew install --cask hyukkyulee-samwon/tap/nocap
```

### Option 2 — Direct Download (No Build Tools Required)
Download the latest [`nocap-macos-arm64.zip`](https://github.com/hyukkyulee-samwon/nocap/releases/latest) from GitHub Releases, unzip, drag `nocap.app` into `/Applications`, and launch. Built-in auto-updates check GitHub Releases automatically (or run `nocap update` anytime).

### Option 3 — 1-Prompt Setup via Your AI Agent
Already using **Claude Code**, **OpenAI Codex**, or **Antigravity**? Paste this prompt into your agent — this repo includes an [`AGENTS.md`](AGENTS.md) runbook to build `nocap.app`, auto-discover your local logins, and wire up the `nocap` CLI + Skill:

```text
Clone https://github.com/hyukkyulee-samwon/nocap into ~/apps/nocap and follow AGENTS.md to build & launch nocap.app, auto-discover my local Codex / Claude / Antigravity logins, connect any extra accounts via OAuth, and install the nocap CLI + Skill so I can ask "what should I cook?" right inside chat.
```

### Option 4 — Build from Source
Requires **Rust 1.101+** (`rustup`), **Bun** (or Node.js), and **Xcode Command Line Tools** (`swiftc`, only for `.app` packaging). Apple Silicon app builds also use **CMake** or **uv** to build the pinned dictation engine.

```bash
git clone https://github.com/hyukkyulee-samwon/nocap.git
cd nocap
cd web && bun install && cd ..
./macos/build-app.sh
open nocap.app
```

*(Web server only without `.app`: run `./start.sh` and open `http://127.0.0.1:4747`.)*

## On-device dictation

The beta can transcribe Korean mixed with English on each device. [KoASR Nano 450M Q8](https://huggingface.co/minpeter/koasr-nano-450m-gguf) is a separate **503 MiB** download per device. Each installer checks the file size and SHA-256 against a pinned model revision. Allow additional memory for inference.

- **Mac** — With the app in Applications, run `/bin/bash /Applications/nocap.app/Contents/Resources/install-model.sh` in Terminal. From a source checkout, run `./macos/koasr/install-model.sh` instead. Use the Korean interface. To switch back to system speech, move the model out of `~/Library/Application Support/nocap/Models/` and reopen the app when idle.
- **Android** — In a chat where you can send messages, tap **⋮ → KoASR dictation → Download · 503 MiB**. Choose **Auto** or **Korean** for voice input. The model stays in the app’s private storage.

Look for **KoASR** while dictating. The app can prepare the model in advance without activating your microphone. The same model previews text and refines it as you speak. Stop dictation to review a draft or press **Send** to wait for the final words. Check names, commands and code before sending.

KoASR processes microphone audio on the device. English mode and installations without the model use system speech services, which may send audio to the recognition provider. Sending a message shares the resulting text with the selected session and provider.

Run `./macos/koasr/test.sh` for offline tests. To replay local audio through the recognition pipeline, run `./macos/koasr/test.sh /path/to/model.gguf /path/to/sample.wav --realtime`. It prints timings and character counts. Add `--show-text` only when you want to print the transcript.

---

## Use Right Inside Your Chat (CLI + Thin Skill — Zero Context Overhead)

Check quotas and switch accounts without leaving your terminal or native coding agent. Following the lightweight **CLI + thin `SKILL.md`** pattern (zero permanent MCP schema token overhead across **Claude Code**, **OpenAI Codex**, **Antigravity**, and **Cursor**):

> *"What should I cook right now?"* / *"Which account has resets expiring soonest?"* / *"어느 계정부터 쓸까?"*

| Command | What It Does |
| :--- | :--- |
| `nocap cook [--task coding] [--model <m>] [--duration <mins>] [--lang ko\|en]` | Ranked **#1–#3 Cook Order**, preflight `ExecutionPlan`, exhaustion risk prediction, recommended native app, remaining tokens/value, and soonest Banked Reset expiry in local time. |
| `nocap cook --bar` | Ultra-compact single-line prompt/tmux status bar (e.g., `[#1 CDX 16% · CLD 62% · AGY 78%]`). |
| `nocap status [--lang ko\|en]` | Full multi-account quota breakdown, Protected Capacity reserves, 30-day deadline agenda, subscription cutoff policies, and `codex-reset.com` odds. |
| `nocap sessions [--active] [--provider <p>] [--limit 1..50] [--json]` | Lists recent local sessions with ID, provider, status, model, message count and last update time. |
| `nocap bots [list\|templates\|dry-run <id>\|run <id>\|runs <id> [--limit 1..50]\|needs-you [--all]\|respond <item_id> <action_id> [--note <text>]] [--json] [--lang ko\|en]` | Inspect **Zero-Injection Quota-Gated Bots**, simulate Quota Gate admission, trigger runs, view Vault-redacted run logs, and resolve **`Needs You`** decisions via local loopback. `bots run` prints the decision on stdout and exits with status 1 when the gate denies a run, the bot is already running, or the concurrency limit is reached. |
| `nocap perks [--country US\|KR\|JP\|...] [--json] [--lang ko\|en]` | Country-aware subscription benefits catalog (monthly API credits, storage, media, compute) and claim guidance. |
| `nocap switch [<provider>:<email\|label\|id>]` | Lists switchable accounts or safely switches your active local CLI/app account (`codex`, `claude`, `antigravity`). |
| `nocap run [--task coding] [--model <m>] [--duration <mins>] [--fallback] [--dry-run]` | Auto-routes and launches the #1 Cook Order native CLI with Protected Capacity enforcement (`--dry-run` previews `ExecutionPlan`). |
| `nocap refresh [--lang ko\|en]` | Force-syncs live quotas from every connected provider and prints the updated Cook Order. |
| `nocap update [--check]` | Checks GitHub Releases (or `main` for git clones) and updates `nocap.app` seamlessly. |
| `nocap skill` / `nocap --mcp` | Prints a CLI command guide, or runs the optional zero-dependency stdio MCP server (`nocap_cook_order`, `nocap_status`, `nocap_refresh`, `nocap_bots_status`, etc.). |

```bash
# 1-click install available inside Settings → Accounts & CLI, or run manually:
ln -sf ~/apps/nocap/target/release/nocap /opt/homebrew/bin/nocap
mkdir -p ~/.claude/skills/nocap && cp ~/apps/nocap/skills/nocap/SKILL.md ~/.claude/skills/nocap/
nocap cook
```

---

## Core Features

| Area | Capabilities |
| :--- | :--- |
| **3-Channel AI Mixer & Burn Priority** | Track multiple **OpenAI Codex**, **Anthropic Claude**, and **Google Antigravity** (independent Gemini/Claude pools) accounts side-by-side in a fixed 3-channel Field Instrument mixer (`01 CODEX · 02 CLAUDE · 03 ANTIGRAVITY`). Set per-account **Protected Capacity** reserves, run preflight `ExecutionPlan` duration risk checks, and compute real token/dollar capacity (`Pro Max $500`, `Pro $200`, `Max 20x/5x`, `AI Ultra $250`), Banked Reset expiry math, and non-renewing subscription cutoffs. |
| **Playable Sequencer, 14/30-Day Timeline & ROI Analytics** | Scrub forward through a **Playable `6H` / `24H` Recovery Sequencer** to simulate future quota recovery and next-cook flips, alongside the heat-coded Gantt burn-pressure timeline (`7d`/`14d`/`30d`), **14D Field Spectrum Analyzer**, permanent local `history.json` utilization & ROI archive (`30d`/`90d`/`1y`/`All`), per-account LED recovery % vs. idle USD, top models/projects, and CSV/JSON export. |
| **Zero-Injection Quota-Gated Bots & `Needs You` Inbox** | Schedule background tasks on official native CLIs (`codex exec --ephemeral`, `claude -p --no-session-persistence`, `agy -p`) with **zero prompt/skill injection**, scrubbed API-key env vars, **`ReadOnly` default** (`WorktreeWrite` opt-in), and 5 EN/KO templates. **Cook-Order trap protection** requires fresh quota sync, 5h headroom, and strict surplus above `Protected Capacity + safety_margin` (blocking `<= 1%` depleted accounts even with expiring Banked Resets). Powered by a **pure-Rust 5-field cron & interval scheduler** with **1-shot sleep catch-up** and bounded failure backoff; Worktree diffs route into a 24h **`Needs You` Decision Inbox** across **Web Channel `04 · Bots`**, **Android 4th `Bots` tab**, **Telegram** (`/bots`, `/bot_run`, `/needs_you`), **CLI** (`nocap bots`), and **macOS keep-awake**. |
| **Interrupted sessions** | On restart, the server can continue a turn that was running at shutdown once. For other interruptions, review the last prompt and workspace summary, edit the recovery message and resume the session manually. Reconnecting the UI does not resend a message. |
| **Guarded Cross-Provider Relay & Punched-Tape Sessions** | Reviewable **Cross-Provider Relay Handoff** (`Codex ↔ Claude ↔ Antigravity`) enforcing a **mandatory cached Vault-redacted `preview_id`** (rejecting unreviewed, expired, or mismatched handoffs) and **target Protected Capacity / Banked Reset readiness checks** (`409` guard unless an eligible alternative account exists) with lineage preservation (`parent_thread_id`) — plus a **Punched-Tape Execution Strip**, 2-pane Split View, Git Worktree isolation, live Diff Drawer, `/btw` SideChat, and 1-click **Demo / Presentation Mode**. |
| **Hands-Off Automation & 1m Expiry Parity** | **3-Provider 5h Session Timer Auto-Start** (wakes idle 100% 5h clocks with a 1-token ping), **Expiring Banked Reset Auto-Redeem** (Claude & Codex, with automatic macOS idle-sleep prevention) plus **`1h · 15m · 5m · 1m` manual Banked Reset expiry countdown alerts** when Auto-Redeem is disabled, opt-in **Automatic account switching** (respecting Protected Capacity), **1-Click CLI/App Account Switching**, and **Isolated Multi-Profile `Claude.app`** launching. |
| **Personal AI Vault & Local AI Recap** | **Zstd-compressed local conversation vault** across Claude, Codex, and Antigravity with automatic secret redaction, full-text search, and SFT ChatML / RAG JSONL export — plus serverless **9:16 AI Recap cards** (`#d=` hash viewer). |
| **Subscription Perks & API Credits Studio** | Country-aware subscription perks tracker (`KR`/`US`/`JP`/`UK`/`DE`/`CA`/`AU`) + **API Studio** for spending expiring monthly API credits via Chat, 3-Provider Multi-Compare, Image Gen, or a local **OpenAI/Anthropic/Gemini proxy with automatic key switching** (`127.0.0.1:4747`), with macOS Keychain vault & live balance sync. |
| **Android TE Companion & 1:1 Real-Time Sync** | Native **Android APK** (Kotlin Jetpack Compose + Rust JNI) matching the Mac Teenage Engineering warm stone/gunmetal aesthetic and unified provider palette: **3-Channel Mixer**, **4th `Bots` & `Needs You` tab**, **1-Click Interrupted Recovery Card**, **6H/24H haptic sequencer**, **Auto-Redeem status**, mobile **Relay Handoff**, **Approval Bottom Sheet**, and **1:1 real-time Mac sync** over **Cloudflare Quick Tunnel** or **Tailscale Serve HTTPS** (`remote.sock`) with 3-way device scopes and **Local-Only Privacy Guard**. |
| **Native macOS Menu Bar, Alerts & Telegram Bot** | **18×16pt 3-channel LED menu bar icon**, 340pt TE mixer popover with **3-provider account switching**, **multi-thread approval, interrupted-session & `Needs You` queues**, active turn/bot **idle-sleep keep-awake**, and **6H recovery strip**, native `UNUserNotificationCenter` + **Persistent In-App Notification History Center**, **`⌘K` Command Deck**, **1-Click Telegram Bot** (`/cook`, `/start5h`, `/switch`, `/sessions`, `/bots`, `/bot_run`, `/needs_you`, `/refresh`), built-in **Auto-Updater**, and full **EN / KO**. |

---

## Architecture

```text
├── AGENTS.md                   # Runbook for AI agents to install & connect accounts automatically
├── DESIGN.md                   # Teenage Engineering Field Instrument design tokens & data-graph registry
├── skills/nocap/SKILL.md       # Thin agent skill for Claude Code, Codex, Antigravity & Cursor
├── crates/chat-protocol/       # Shared versioned Rust wire protocol (Desktop WS + Android JNI)
├── src/                        # Rust (Axum) backend (~13 MB RSS)
│   ├── main.rs                 # Loopback HTTP API (127.0.0.1:4747), CLI subcommands & static UI
│   ├── advisor.rs              # Value-weighted Burn Priority engine (EN/KO), 30d timeline & simulation
│   ├── routing.rs              # Unified ExecutionPlan preflight, duration risk & Protected Capacity
│   ├── relay.rs                # Strict preview_id & Protected Capacity-guarded Relay Handoff + redaction
│   ├── recovery.rs             # Restart continuation, manual recovery and redacted Git snapshot
│   ├── bots/                   # Zero-Injection Quota-Gated Bots (models, gate, pure-Rust cron, runner, templates, api)
│   ├── bots_client.rs          # Loopback-guarded `nocap bots` CLI client & Telegram `/bots` `/needs_you` UX
│   ├── analytics.rs            # Permanent history.json quota utilization & ROI analytics engine
│   ├── perks.rs                # Country-aware subscription perks catalog & claim tracker
│   ├── api_credits.rs          # Keychain API key vault, live balance sync, Studio & API proxy
│   ├── harness/                # Official Codex / Claude / Antigravity streaming harnesses + Git worktrees
│   ├── remote/                 # Ephemeral QR pairing, Cloudflare/Tailscale tunnels & private remote.sock
│   ├── local_isolation.rs      # 3-provider Local-Only Privacy Guard & Claude Remote Control lockdown
│   ├── telegram.rs             # 1-click auto-pairing Telegram push & remote command bot
│   ├── sessions.rs             # Read-only session parser, live completion watcher & native app launcher
│   ├── status.rs / news.rs     # Provider Statuspage monitor + codex-reset.com & official reset signals
│   ├── notifier.rs / mobile_alerts.rs  # macOS native, 1h/15m/5m/1m expiry, persistent history & mobile alerts
│   ├── oauth.rs / setup.rs / updater.rs # Multi-account OAuth, macOS setup checks & self-updater
│   ├── mcp.rs / store.rs       # Zero-dependency stdio MCP server & 0600 local JSON vault
│   ├── recap.rs / vault.rs     # Unified local AI Recap scanner & Zstd Personal AI Vault archive
│   └── providers/              # Codex (usage + reset-credits + profiles), Claude (Cedar), Antigravity
├── web/                        # React 19 + TypeScript + Vite + Tailwind CSS v4 (Channels 01–04 incl. Bots)
├── macos/                      # Native SwiftUI Menu Bar popover + WKWebView shell (keep-awake & action queues)
├── mobile/
│   ├── rust-core/              # Cross-compiled Rust WebSocket/JNI client core (quotas, chat, bots)
│   └── android/                # Native Kotlin Jetpack Compose companion app (Quotas, Sessions, Recovery, Bots)
└── docs/
    ├── assets/                 # 100% synthetic zero-PII 2880×1800 Retina screenshots & promo demo
    └── recap/                  # 100% client-side static 9:16 AI Recap viewer (GitHub Pages / #d= hash)
```

---

## Security & Privacy

- **Account data** — nocap keeps its local account store on your Mac and uses macOS Keychain for API Studio keys. Provider requests use your connected accounts. Paired devices can access sessions and quota data according to their permissions.
- **Read-Only Local Discovery:** Auto-discovery never silently rotates or breaks your native app credentials, and session parsing is strictly read-only.
- **Loopback + Private Socket:** The HTTP API binds strictly to `127.0.0.1:4747`; optional mobile remote access routes over a local `0600` Unix socket (`remote.sock`) with per-device permission scopes and ephemeral pairing codes.
- **3-Provider Local-Only Privacy Guard:** Audits and locks down upstream cloud remote-control bridges (such as Claude Remote Control) so local Mac sessions stay strictly under your control.
- **Recovery and automation** — Restart continuation never replays the original prompt, slash commands or stale approvals. Cross-provider handoffs require a redacted preview. Quota-gated bots default to `ReadOnly`, with `Needs You` review for changes in isolated Git worktrees.
- **1-Click Privacy Mode:** Instantly masks account identities, emails, prompts, workspace diffs, and responses across the entire UI for safe screen sharing and screenshots.

---

## Attribution & Inspiration

`nocap` is independently implemented from scratch in Rust, React, Swift, and Kotlin (MIT), and gratefully draws inspiration from the open-source AI developer tools community:

- **[codex-reset.com](https://codex-reset.com)** — Live Codex 24h/48h reset probability forecasts and community reset signals surfaced in the Reset Radar panel.
- **[@nguyenphutrong](https://github.com/nguyenphutrong) — [`quotio`](https://github.com/nguyenphutrong/quotio)** (MIT) — Early multi-account provider & quota endpoint research.
- **[@steipete](https://github.com/steipete) — [`CodexBar`](https://github.com/steipete/CodexBar)** (MIT) — Inspiration for customizable macOS menu bar quota display modes, live provider incident status badges, and Homebrew Cask distribution UX.
- **[@Loongphy](https://github.com/Loongphy) — [`codex-auth`](https://github.com/Loongphy/codex-auth)** & **[@shx2005](https://github.com/shx2005) — [`codex-account-switcher`](https://github.com/shx2005/codex-account-switcher)** — Inspiration and public API documentation for safe local `~/.codex/auth.json` account switching and Codex Banked Reset credit redemption (`/wham/rate-limit-reset-credits/consume`).
- **[@ryoppippi](https://github.com/ryoppippi) — [`ccusage`](https://github.com/ryoppippi/ccusage)** & **[@phuryn](https://github.com/phuryn) — [`claude-usage`](https://github.com/phuryn/claude-usage)** (MIT) — Inspiration for scanning local JSONL session logs to estimate cache-adjusted API-equivalent value, subscription ROI, and per-project/model usage breakdowns.
- **[@simonw](https://github.com/simonw) — [`claude-code-transcripts`](https://github.com/simonw/claude-code-transcripts)** — Inspiration for 1-click Markdown session transcript export.
- **[@hamed-elfayome](https://github.com/hamed-elfayome) — [`Claude-Usage-Tracker`](https://github.com/hamed-elfayome/Claude-Usage-Tracker)** — Inspiration for native Swift/SwiftUI macOS menu bar UX and in-app self-update workflows.
- **[@mia.aimaker](https://recap.miaai.ai/) — [`recap.miaai.ai`](https://recap.miaai.ai/)** — Inspiration for the serverless `#d=` URL-hash 9:16 AI Wrapped card format and conversational tone/habit recap concept. `nocap`'s unified multi-provider local recap engine (`src/recap.rs`) and aurora 9:16 viewer (`docs/recap/index.html`) are independently written from scratch.

## License

nocap is available under the [MIT License](LICENSE). The speech engine uses [transcribe.cpp](https://github.com/minpeter/transcribe.cpp) (MIT). The optional [KoASR Nano model by minpeter](https://huggingface.co/minpeter/koasr-nano-450m) uses [Apache 2.0](docs/licenses/KoASR-Model-Licenses.txt). Both packages include `KoASR-Engine-Licenses.txt` and `KoASR-Model-Licenses.txt` in the Mac app’s `Contents/Resources` or the APK’s `assets`.
