# Agent Setup Guide

If a user asked you (Claude Code, OpenAI Codex, Antigravity, Cursor, etc.) to install and connect this app for them, follow these exact steps:

## 1. Check & Install Prerequisites (macOS)
- **Rust (`cargo` / `rustc`)**: If missing, install via `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y` and source `$HOME/.cargo/env`.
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
./target/release/token-radar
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

## Security Rules for Agents
- Never read, print, or upload `~/Library/Application Support/token-radar/store.json`.
- Never ask users to paste raw API tokens or cookies into chat; always use the local discovery or OAuth endpoints above.
