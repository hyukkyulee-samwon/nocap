---
name: nocap
description: Check multi-account AI quotas (OpenAI Codex, Claude, Antigravity), expiring Banked Resets in the user's local timezone, and the live Cook Order (#1 account to burn first) directly inside chat. Use whenever the user asks "what should I cook?", "which account should I use first?", "check my quotas / tokens / banked resets", or "어느 계정부터 쓸까?".
metadata:
  version: "1.0.0"
  bootstrap: "true"
---

# nocap

Run the CLI directly (zero MCP overhead — instant local answer in the user's timezone):

```bash
nocap cook
# Or in Korean:
nocap cook --lang ko
```

Or filter by task (`coding`, `agent`, `refactoring`, `reasoning`, `writing`):

```bash
nocap cook --task coding
```

Other commands:
- `nocap status [--lang ko|en]` — full quota breakdown across every connected account + 30-day local-TZ deadline agenda (including non-renewing subscription cutoffs, Claude forfeit deadlines vs Codex surviving resets, and prepaid credits) + `codex-reset.com` odds
- `nocap perks [--country KR|US|JP|UK|DE|CA|AU|OTHER] [--json] [--lang ko|en]` — non-usage subscription benefits (monthly API credits, storage, YouTube/Home/Health/Colab/Flow) with country-specific availability and claim guidance
- `nocap refresh [--lang ko|en]` — force-sync live provider quotas first, then print updated Cook Order
- `nocap skill` — print the full CLI usage guide matching the installed version

If `nocap` is not on `PATH` yet, query the local daemon directly:
```bash
curl -s "http://127.0.0.1:4747/api/cook"
# Korean:
curl -s "http://127.0.0.1:4747/api/cook?lang=ko"
```
