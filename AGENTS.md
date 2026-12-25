# Agent Setup Guide

If a user asked you (Claude Code, OpenAI Codex, Antigravity, Cursor, etc.) to install and connect this app for them, follow these exact steps:

## 1. Check & Install Prerequisites (macOS)
- **Rust 1.101+ (`cargo` / `rustc`)**: If missing, install via `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y` and source `$HOME/.cargo/env` (if already installed below `1.101.0`, run `rustup update stable`).
- **Bun** (or Node.js + npm): If `bun` is missing, either install Bun (`curl -fsSL https://bun.sh/install | bash`) or run `npm install && npm run build` inside `web/`.
- **Xcode Command Line Tools (`swiftc`)**: Required only for building `nocap.app` (macOS menu bar + native window).

## 2. Build & Launch
### Full macOS Menu Bar + App Window (Recommended)
```bash
cd web && bun install && cd ..
./macos/build-app.sh
open nocap.app
```
### Or Web Server Only (`http://127.0.0.1:4747`)
```bash
cd web && bun install && bun run build && cd ..
cargo build --release
./target/release/nocap
```

## 3. Connect the User's Accounts Automatically
Once `http://127.0.0.1:4747/api/health` returns `{"ok":true}`:

1. **Auto-discover local logins (Codex, Antigravity, Claude):**
   ```bash
   curl -s -X POST http://127.0.0.1:4747/api/discover \
     -H "Content-Type: application/json" \
     -d '{"include_keychain":true}'
   ```
   *(On macOS, this may prompt the user once to click "Always Allow" for Keychain access.)*

2. **Connect extra accounts (same service, multiple accounts — e.g. 2nd ChatGPT in Firefox, Claude Max, 2nd Google/Antigravity):**
   ```bash
   # provider: "codex" | "antigravity" | "claude"
   SID=$(curl -s -X POST http://127.0.0.1:4747/api/oauth/start \
     -H "Content-Type: application/json" \
     -d '{"provider":"codex","label":"Codex #2"}' | python3 -c "import sys,json; print(json.load(sys.stdin)['id'])")

   # browser: "firefox" | "chrome" | "default"
   curl -s -X POST "http://127.0.0.1:4747/api/oauth/sessions/$SID/open" \
     -H "Content-Type: application/json" \
     -d '{"browser":"firefox"}'
   ```
   - For **Codex** and **Antigravity**: browser callback completes automatically after the user approves.
   - For **Claude**: ask the user to paste the `code#state` shown by Anthropic, then submit it:
     ```bash
     curl -s -X POST "http://127.0.0.1:4747/api/oauth/sessions/$SID/code" \
       -H "Content-Type: application/json" \
       -d '{"code":"<PASTE_CODE_HERE>"}'
     ```

3. **Verify all connected accounts:**
   ```bash
   curl -s -X POST http://127.0.0.1:4747/api/refresh
   ```

## 4. Connect `nocap` Directly Inside Your Chat (CLI + Skill — Recommended, Zero Context Overhead)
Just like `ego-browser`, using a thin `SKILL.md` + local `nocap` CLI gives instant in-chat answers with **zero permanent MCP schema token overhead** and works across Claude Code, OpenAI Codex, Antigravity, and Cursor with zero restart:

1. **Install the `nocap` CLI symlink on `PATH`:**
   ```bash
   mkdir -p "$HOME/.local/bin"
   ln -sf "$(pwd)/target/release/nocap" "$HOME/.local/bin/nocap"
   # If /opt/homebrew/bin exists and is writable, also symlink there so non-login shells find it immediately:
   [ -w /opt/homebrew/bin ] && ln -sf "$(pwd)/target/release/nocap" /opt/homebrew/bin/nocap || true
   ```

2. **Install the thin `nocap` Skill into the user's agent(s):**
   ```bash
   # Claude Code
   mkdir -p "$HOME/.claude/skills/nocap" && cp skills/nocap/SKILL.md "$HOME/.claude/skills/nocap/SKILL.md"
   # OpenAI Codex
   mkdir -p "$HOME/.codex/skills/nocap" && cp skills/nocap/SKILL.md "$HOME/.codex/skills/nocap/SKILL.md"
   # Antigravity (if ~/.gemini/config/skills exists)
   [ -d "$HOME/.gemini/config/skills" ] && mkdir -p "$HOME/.gemini/config/skills/nocap" && cp skills/nocap/SKILL.md "$HOME/.gemini/config/skills/nocap/SKILL.md" || true
   ```

3. **Verify instant in-chat CLI:**
   ```bash
   nocap cook
   nocap cook --bar       # Single-line prompt/tmux bar: [#1 CDX 56% · CLD 40% · AGY 95%]
   nocap run --dry-run    # Preview which #1 account `nocap run` would auto-route to
   ```

4. *(Optional)* **Connect Telegram Mobile Alerts & Remote Bot (1-Click Auto-Pairing):**
   If the user gives you a Telegram bot token from `@BotFather` (`/newbot`), pair it automatically:
   ```bash
   # Step 1: Register token & start auto-pairing (returns deep_link: https://t.me/<bot>?start=nocap)
   DEEP_LINK=$(curl -s -X POST http://127.0.0.1:4747/api/telegram/pair \
     -H "Content-Type: application/json" \
     -d '{"bot_token":"<BOT_TOKEN>"}' | python3 -c "import sys,json; print(json.load(sys.stdin)['deep_link'])")

   # Step 2: Open Telegram deep link so user taps [Start] once — nocap auto-captures chat_id!
   open "$DEEP_LINK"

   # Step 3: Verify pairing completed (never prints raw bot_token)
   curl -s http://127.0.0.1:4747/api/telegram/status
   ```
   Once paired, the user gets mobile pushes for global resets, #1 priority changes, 5h auto-starts, Codex 0% auto-failover, and agent session completions, and can run `/cook`, `/start5h`, `/switch`, `/sessions`, `/refresh` from Telegram.

5. *(Optional)* **Built-in stdio MCP Server** (for MCP-only clients like Claude Desktop):
   ```bash
   claude mcp add nocap -- "$(pwd)/target/release/nocap" --mcp
   ```
   Exposes `nocap_cook_order`, `nocap_status`, and `nocap_refresh`.

## Security Rules for Agents
- Never read, print, or upload `~/Library/Application Support/nocap/store.json`.
- Never ask users to paste raw API tokens or cookies into chat; always use the local discovery or OAuth endpoints above.
