---
name: nocap
description: Create and preview recurring nocap bots from any conversation (봇 등록, 봇에 추가, 자동화, 주기적 작업, schedule a bot). Check multi-account AI quotas (OpenAI Codex, Claude, Antigravity), expiring Banked Resets in the user's local timezone, and the live Cook Order (#1 account to burn first) directly inside chat. Use whenever the user asks "what should I cook?", "which account should I use first?", "check my quotas / tokens / banked resets", or "어느 계정부터 쓸까?".
metadata:
  version: "1.1.0"
  bootstrap: "true"
---

# nocap

Use the CLI to check local quotas and deadlines. Add `--lang ko` for Korean.

- `nocap cook [--task <t>] [--model <m>] [--duration <mins>]` ranks accounts and estimates interruption risk. Add `--bar` for a one-line summary.
- `nocap run [--dry-run] [--task <t>] [--model <m>] [--fallback]` previews or launches the selected client. Add `--duration <mins>` for the same estimate.
- `nocap sessions [--active] [--json]` lists session metadata without titles or message bodies. Filter with `--provider codex|claude|antigravity` and `--limit 1..50`.
- `nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <text>]] [--json]` inspects Quota-Gated Bots, simulates Quota Gate admission, triggers a bot run, views redacted run history, and resolves pending `Needs You` decisions via the local daemon.

Tasks include `coding`, `agent`, `refactoring`, `reasoning`, and `writing`. Cook and run require a task match unless the user explicitly requests `--fallback`. Model and provider constraints still apply. Report protected capacity, required Banked Reset redemption, and any ready alternative before launching.

## Register a bot from this conversation

When asked to add the current task to nocap Bots, use the project folder and agreed recurring instructions from the conversation. Discuss feasibility and missing details when asked. A design question alone does not request registration. Do not copy the entire conversation, secrets or temporary debugging instructions into the recurring prompt.

Send one JSON object on stdin to `nocap bots create --dry-run --json` for a non-persisting gate and schedule preview. For example, a user who wants a check every 15 minutes around the clock can specify up to 96 runs per day.

```json
{"name":"Memo review","cwd":"/absolute/project/path","prompt":"Review new operator memos and report actionable issues.","permission_mode":"read_only","schedule":{"schedule":{"kind":"interval","every_mins":15},"timezone":"local","catch_up_missed":false},"gate":{"max_runs_per_day":96}}
```

- Use `{"kind":"cron","expr":"0 9 * * 1-5"}` for weekdays at 09:00 or `{"kind":"manual_only"}` in the inner schedule. The default daily maximum is 6, configurable from 1 to 96. A scheduled time is an opportunity, subject to quota and capacity.
- Omit provider and model for automatic routing. For a specific choice set `provider` to `codex`, `claude` or `antigravity` and optionally set `model`. Use `worktree_write` only for explicitly requested isolated edits. A worktree change still requires review. Registering a bot does not authorize merging or deploying.
- If the user has requested registration and the definition is settled, send the same JSON to `nocap bots create --json`. Report the returned ID, actual schedule and permission. A successful preview alone saves nothing. If submission is interrupted, check `nocap bots list --json` before retrying.
- For agents without the CLI, the loopback daemon accepts the same JSON at `POST /api/bots/dry-run` and `POST /api/bots` (default base `http://127.0.0.1:4747`). Check `GET /api/bots` for existing bots. Use the local daemon only.

## Other commands

- `nocap switch` lists switchable accounts. Use `nocap switch <provider>:<id>` for an explicit switch.
- `nocap api status` shows API credits and expiry. Keep `nocap api env` output private.
- `nocap vault status` checks the local vault. Use `nocap vault sync` only when requested.
- `nocap status` shows all quotas and upcoming deadlines. `nocap refresh` syncs quotas and updates Cook Order.
- `nocap perks [--country CODE] [--json]` lists regional subscription benefits. `nocap skill` prints a CLI command guide.

If the CLI is unavailable, request Cook Order from `http://127.0.0.1:4747/api/cook`. Never expose credentials or read the private account store.
