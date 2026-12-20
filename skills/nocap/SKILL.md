---
name: nocap
description: Check multi-account AI quotas (OpenAI Codex, Claude, Antigravity), expiring Banked Resets in the user's local timezone, and the live Cook Order (#1 account to burn first) directly inside chat. Use whenever the user asks "what should I cook?", "which account should I use first?", "check my quotas / tokens / banked resets", or "어느 계정부터 쓸까?".
metadata:
  version: "1.0.0"
  bootstrap: "true"
---

# nocap

Use the CLI to check local quotas and deadlines. Add `--lang ko` for Korean.

- `nocap cook [--task <t>] [--model <m>] [--duration <mins>]` ranks accounts and estimates interruption risk. Add `--bar` for a one-line summary.
- `nocap run [--dry-run] [--task <t>] [--model <m>] [--fallback]` previews or launches the selected client. Add `--duration <mins>` for the same estimate.
- `nocap sessions [--active] [--json]` lists session metadata without titles or message bodies. Filter with `--provider codex|claude|antigravity` and `--limit 1..50`.
- `nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <text>]] [--json]` inspects Quota-Gated Bots, simulates Quota Gate admission, triggers a bot run, views redacted run history, and resolves pending `Needs You` decisions via the local daemon.

Tasks include `coding`, `agent`, `refactoring`, `reasoning`, and `writing`. Cook and run require a task match unless the user explicitly requests `--fallback`. Model and provider constraints still apply. Report protected capacity, required Banked Reset redemption, and any ready alternative before launching.

## Other commands

- `nocap switch` lists switchable accounts. Use `nocap switch <provider>:<id>` for an explicit switch.
- `nocap api status` shows API credits and expiry. Keep `nocap api env` output private.
- `nocap vault status` checks the local vault. Use `nocap vault sync` only when requested.
- `nocap status` shows all quotas and upcoming deadlines. `nocap refresh` syncs quotas and updates Cook Order.
- `nocap perks [--country CODE] [--json]` lists regional subscription benefits. `nocap skill` prints the installed guide.

If the CLI is unavailable, request Cook Order from `http://127.0.0.1:4747/api/cook`. Never expose credentials or read the private account store.
