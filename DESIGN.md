# DESIGN.md — nocap Field Instrument System (Teenage Engineering)

> **Aesthetic:** Teenage Engineering (OP-1 / TX-6 / TP-7) × Braun Industrial Precision  
> **Mandate:** **100% Feature Parity.** Never drop buttons, modals, shortcuts, or native bridges.

## 1. Single Source of Truth (`web/src/index.css`)

All theme, brand, tone, and graph colors live in **one file** (`web/src/index.css`). Never hardcode hex colors or inline `repeating-linear-gradient` strings inside TSX components.

### Brand Palette (edit once → updates badges, bar graphs, & chat skins everywhere)
| Token | Light (Anodized Stone) | Dark (Matte Gunmetal) | Company |
| :--- | :--- | :--- | :--- |
| `--provider-codex` | `#181816` | `#eae9e1` | OpenAI Monochrome |
| `--provider-claude` | `#d96638` | `#e67c52` | Anthropic Terracotta |
| `--provider-antigravity` | `#2362db` | `#5c94ff` | Google Cobalt Blue |

### Core Surfaces & Signals
- **Light:** `--bg #e7e6df` · `--surface #f3f2ec` · `--surface-subtle #e3e2da` · `--border #c8c7be` · `--ink #151513`
- **Dark:** `--bg #121211` · `--surface #1a1a18` · `--surface-subtle #111110` · `--border #2e2e2a` · `--ink #f1f0ea`
- **Signal Orange:** `--signal #ff4d00` (Light) / `#ff5500` (Dark) — strictly for `#1` priority badge, CTAs, active playhead, focus rings, and alert spikes (never clobbers provider bar graph colors).

## 2. Declarative Tag Registry (Fast Redesign Hooks)

| Tag / Class | Values | What It Controls |
| :--- | :--- | :--- |
| `data-graph` | `led-meter` · `spectrum` · `mini-spectrum` · `collapsed-spectrum` · `vu-bar` · `timeline-bar` · `timeline-refill` | Binds every bar graph to `--graph-*` tokens (`--graph-track`, `--graph-bar`, `--graph-bar-active`, `--graph-groove-v/h`) |
| `data-graph-provider` | `codex` · `claude` · `antigravity` | Auto-binds `--graph-fill` to `--provider-*` |
| `data-provider` + `.te-provider-chip` | `codex` · `claude` · `antigravity` | Auto-tints provider badges from `--provider-*` |
| `data-tone` + `.te-chip` / `.te-key` | `ok` · `warn` · `danger` · `signal` · `muted` | Unified semantic pills & tactile keycaps (derived from `--*-ink`) |
| `data-provider-skin` | `codex` · `claude` · `antigravity` | Harmonizes Sessions chat accents & send buttons from `--provider-*` |

### Every Bar Graph Component
| Surface | Component | `data-graph` | Provider-bound |
| :--- | :--- | :--- | :--- |
| Hero 7D Fuel Reserve | `AdvisorHero` → `LedMeter` | `led-meter` | Yes (`top.provider`) |
| Account Quota Rows (5h / 7D) | `AccountCard` → `LedMeter` | `led-meter` | Yes (`account.provider`) |
| Account 7D Usage Sparkline | `AccountCard` → `MiniSpectrumMeter` | `mini-spectrum` | Yes (`account.provider`) |
| Reset Timeline Tape & Refill | `TimelineStrip` → `LaneTrack` | `timeline-bar` / `timeline-refill` | Yes (`lane.provider`) |
| Codex Reset Radar (24h / 48h) | `NewsPanel` → `LedMeter` | `led-meter` | Yes (`codex`, `--signal` ≥ 50%) |
| 14D / 13W / Monthly Spectrum | `AnalyticsPanel` → `SpectrumBarChart` | `spectrum` | Neutral (`--graph-bar*`) |
| Collapsed Analytics Sparkline | `AnalyticsPanel` → `CollapsedSpectrumStrip` | `collapsed-spectrum` | Neutral (`--graph-bar*`) |
| Account / Service Utilization | `AnalyticsPanel` → `LedMeter` | `led-meter` | Yes (`provider`) |
| Model / Project & API Spend | `AnalyticsPanel` / `ApiStudioView` → `HorizontalVuBar` | `vu-bar` | Yes (`provider`, `--warn-ink` if exhausted) |

## 3. Hardware Primitives & Anti-Slop Rules
- **Surfaces:** `.te-chassis-bg` (14px dot grid), `.bento-card` / `.bento-hero` (`10px` radius, `1px` seam), `.te-well` (recessed display), `.te-key` / `.te-key-primary` / `.te-key-signal` (60ms press, 140ms release).
- **Typography:** System UI Sans + `.font-mono-num` (tabular numerals strictly for telemetry) + `.te-label` (`10px` uppercase silkscreen).
- **Banned:** Raw Unicode emojis as UI icons, `hover:opacity-80`, `transition: all`, one-sided colored stripes, hardcoded inline `repeating-linear-gradient` or duplicated tone objects in TSX.
