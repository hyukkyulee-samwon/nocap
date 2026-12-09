use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_GAP_BUFFER: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
    Antigravity,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Codex => "OpenAI Codex",
            Self::Claude => "Claude Code",
            Self::Antigravity => "Google Antigravity",
        }
    }
}

/// The provider that owns a harness thread or a native session.
pub type HarnessProvider = Provider;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub source: String,
    #[serde(default = "default_slash_trigger")]
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<String>,
}

fn default_slash_trigger() -> String {
    "/".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideExchange {
    pub question: String,
    pub response: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideQuestionRequest {
    pub question: String,
    #[serde(default)]
    pub history: Vec<SideExchange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideQuestionResponse {
    pub response: String,
    #[serde(default)]
    pub synthetic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadCommandRequest {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadCommandResponse {
    pub ok: bool,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<HarnessThreadSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileEntry {
    pub path: String,
    #[serde(default)]
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentUploadResponse {
    pub path: String,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessSurface {
    CodexAppServer,
    ClaudeStreamJson,
    AgyStreamJson,
    AgyAcp,
    OpenAiResponsesApi,
    GeminiApi,
    NativeFocusOnly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_mode: Option<String>,
    /// When set ("auto" or a specific nocap account ID), runs the official OpenAI Responses API
    /// coding agent using Keychain `OPENAI_API_KEY` (never invokes `codex` CLI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_credit_account_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// When set ("auto" or a specific nocap account ID), launches `claude -p` using
    /// the account's Keychain `ANTHROPIC_API_KEY` so turns draw from monthly API credits
    /// instead of Claude subscription quota.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_credit_account_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravitySettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// When set ("auto" or a specific nocap account ID), runs the official Gemini API
    /// coding agent using Keychain `GEMINI_API_KEY` (never invokes `agy` CLI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_credit_account_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum ProviderSettings {
    Codex(CodexSettings),
    Claude(ClaudeSettings),
    Antigravity(AntigravitySettings),
}

impl ProviderSettings {
    pub fn default_for(provider: Provider) -> Self {
        match provider {
            Provider::Codex => Self::Codex(CodexSettings::default()),
            Provider::Claude => Self::Claude(ClaudeSettings::default()),
            Provider::Antigravity => Self::Antigravity(AntigravitySettings::default()),
        }
    }

    pub fn provider(&self) -> Provider {
        match self {
            Self::Codex(_) => Provider::Codex,
            Self::Claude(_) => Provider::Claude,
            Self::Antigravity(_) => Provider::Antigravity,
        }
    }

    pub fn model(&self) -> Option<&str> {
        match self {
            Self::Codex(s) => s.model.as_deref(),
            Self::Claude(s) => s.model.as_deref(),
            Self::Antigravity(s) => s.model.as_deref(),
        }
    }

    pub fn api_credit_account_id(&self) -> Option<&str> {
        match self {
            Self::Codex(s) => s.api_credit_account_id.as_deref(),
            Self::Claude(s) => s.api_credit_account_id.as_deref(),
            Self::Antigravity(s) => s.api_credit_account_id.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceTierOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default)]
    pub supported_efforts: Vec<String>,
    #[serde(default)]
    pub service_tiers: Vec<ServiceTierOption>,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub provider: Provider,
    pub available: bool,
    pub surface: HarnessSurface,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
    pub supports_streaming: bool,
    pub supports_steer: bool,
    pub supports_interrupt: bool,
    pub supports_approvals: bool,
    pub supports_live_settings: bool,
    #[serde(default)]
    pub models: Vec<ModelOption>,
    #[serde(default)]
    pub permission_modes: Vec<String>,
    #[serde(default)]
    pub approval_policies: Vec<String>,
    #[serde(default)]
    pub sandbox_modes: Vec<String>,
    #[serde(default)]
    pub slash_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slash_command_entries: Vec<SlashCommandInfo>,
    pub observed_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadRunStatus {
    Idle,
    Running,
    Stopping,
    NeedsApproval,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiCreditRouteInfo {
    pub turn_id: String,
    pub account_id: String,
    #[serde(default)]
    pub account_label: String,
    #[serde(default)]
    pub failovers: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessThreadSummary {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_resume_id: Option<String>,
    pub provider: Provider,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status: ThreadRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    pub settings: ProviderSettings,
    #[serde(default)]
    pub pending_approval_count: usize,
    pub epoch: String,
    pub last_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_completed_seq: Option<u64>,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub remote_shared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_credit_route: Option<ApiCreditRouteInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatItemKind {
    Message,
    Reasoning,
    Command,
    FileChange,
    ToolCall,
    Plan,
    Subagent,
    Diff,
    Artifact,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub step: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub role: ChatRole,
    pub kind: ChatItemKind,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan_steps: Vec<PlanStep>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
    pub timestamp: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnTokenUsage {
    pub input_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveRateLimit {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    CommandExecution,
    FileChange,
    Permissions,
    ToolUse,
    UserInput,
    McpElicitation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub style: String, // "primary" | "secondary" | "danger"
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub is_secret: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
    #[serde(default)]
    pub options: Vec<UserInputOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub approval_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    pub provider: Provider,
    pub kind: ApprovalKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<UserInputQuestion>,
    #[serde(default)]
    pub options: Vec<ApprovalOption>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub suppress_always_allow_rule: bool,
    pub revision: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResolution {
    pub decision: String, // "accept" | "accept_session" | "decline" | "cancel" | option_id
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessEventPayload {
    ThreadUpdated {
        thread: HarnessThreadSummary,
    },
    TurnStarted {
        turn_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    TurnCompleted {
        turn_id: String,
        status: String, // "completed" | "interrupted" | "failed"
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ItemUpserted {
        item: ChatItem,
    },
    TextDelta {
        item_id: String,
        delta: String,
    },
    ReasoningDelta {
        item_id: String,
        delta: String,
    },
    CommandOutputDelta {
        item_id: String,
        delta: String,
    },
    PlanUpdated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explanation: Option<String>,
        steps: Vec<PlanStep>,
    },
    DiffUpdated {
        diff: String,
    },
    TokenUsageUpdated {
        usage: TurnTokenUsage,
    },
    RateLimitUpdated {
        rate_limit: LiveRateLimit,
    },
    ApprovalOpened {
        approval: ApprovalRequest,
    },
    ApprovalResolved {
        approval_id: String,
        decision: String,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessEvent {
    pub v: u32,
    pub epoch: String,
    pub seq: u64,
    pub thread_id: String,
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    pub timestamp: String,
    pub payload: HarnessEventPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadSnapshot {
    pub thread: HarnessThreadSummary,
    pub items: Vec<ChatItem>,
    pub pending_approvals: Vec<ApprovalRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_diff: Option<String>,
    #[serde(default)]
    pub latest_plan: Vec<PlanStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<LiveRateLimit>,
    pub epoch: String,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CookOrderProjection {
    pub rank: usize,
    pub account_id: String,
    pub provider: Provider,
    pub label: String,
    pub tier_label: String,
    pub urgency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_5h_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_remaining: Option<f64>,
    pub headline: String,
    #[serde(default)]
    pub is_active_local: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteDeviceInfo {
    pub device_id: String,
    pub name: String,
    pub created_at: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub allow_write: bool,
    #[serde(default)]
    pub allow_approvals: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteStatus {
    pub enabled: bool,
    pub port: u16,
    pub bind_address: String,
    pub listening: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_dns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_url: Option<String>,
    #[serde(default)]
    pub cloudflared_installed: bool,
    #[serde(default)]
    pub devices: Vec<RemoteDeviceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn default_true() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitWorktreeInfo {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub is_nocap_managed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitStatusInfo {
    pub is_git_repo: bool,
    #[serde(default)]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub is_worktree: bool,
    #[serde(default)]
    pub dirty_files: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_files_known: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_commits: Option<bool>,
    #[serde(default)]
    pub worktrees: Vec<GitWorktreeInfo>,
}

/// A native desktop session a paired device may resume with `CreateThread.resume_id`
/// or continue in a fresh CLI chat via `CreateThread.continue_from`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteRecentSession {
    pub id: String,
    pub provider: HarnessProvider,
    pub title: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    pub resume_id: String,
    #[serde(default = "default_true")]
    pub cli_resumable: bool,
    #[serde(default)]
    pub message_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_activity: Option<String>,
}

/// A Mac workspace folder offered in the mobile new-chat picker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentWorkspace {
    pub path: String,
    #[serde(default)]
    pub project: String,
    pub provider: HarnessProvider,
}

/// Reference to a desktop session whose recent turns should seed a fresh CLI thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContinueFrom {
    pub provider: HarnessProvider,
    pub session_id: String,
}

/// Read-only transcript preview returned by `GET /api/remote/sessions/{provider}/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteSessionTranscript {
    pub id: String,
    pub provider: HarnessProvider,
    pub title: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default = "default_true")]
    pub cli_resumable: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub items: Vec<ChatItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemotePairingInvite {
    pub invite_id: String,
    pub endpoint: String,
    pub code: String,
    pub pair_uri: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscribeTarget {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    #[serde(default)]
    pub after_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WsClientMsg {
    Subscribe {
        targets: Vec<SubscribeTarget>,
    },
    Unsubscribe {
        thread_ids: Vec<String>,
    },
    CreateThread {
        command_id: String,
        provider: Provider,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continue_from: Option<ContinueFrom>,
        #[serde(default, skip_serializing_if = "is_false")]
        create_worktree: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<ProviderSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial_prompt: Option<String>,
    },
    CloseThread {
        command_id: String,
        thread_id: String,
    },
    SendTurn {
        command_id: String,
        thread_id: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<ProviderSettings>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentRef>,
    },
    SteerTurn {
        command_id: String,
        thread_id: String,
        expected_turn_id: String,
        prompt: String,
    },
    InterruptTurn {
        command_id: String,
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    ResolveApproval {
        command_id: String,
        approval_id: String,
        resolution: ApprovalResolution,
    },
    UpdateSettings {
        command_id: String,
        thread_id: String,
        settings: ProviderSettings,
    },
    Ping {
        ts: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WsServerMsg {
    Hello {
        v: u32,
        epoch: String,
        capabilities: Vec<ProviderCapabilities>,
        cook_order: Vec<CookOrderProjection>,
        threads: Vec<HarnessThreadSummary>,
    },
    Snapshot {
        snapshot: ThreadSnapshot,
    },
    Event {
        event: HarnessEvent,
    },
    HistoryExpired {
        thread_id: String,
        epoch: String,
        earliest_seq: u64,
    },
    CommandAck {
        command_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    CookOrderUpdated {
        cook_order: Vec<CookOrderProjection>,
    },
    MobileAlert {
        alert: MobileAlert,
    },
    Pong {
        ts: u64,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertCursor {
    pub stream_id: String,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MobileAlertCategory {
    SessionDone,
    ApprovalNeeded,
    QuotaReset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MobileAlertTarget {
    Thread {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_epoch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_id: Option<String>,
    },
    Inbox,
    Quotas,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileAlert {
    pub stream_id: String,
    pub seq: u64,
    pub id: String,
    pub created_at_ms: i64,
    pub category: MobileAlertCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    pub title: String,
    pub body: String,
    pub target: MobileAlertTarget,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteQuotasQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRefreshQuotasReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStart5hReq {
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteActivateAccountReq {
    pub provider: Provider,
    pub account_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteToggleNotificationsReq {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteActionReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quotas: Option<RemoteQuotas>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteDashboardSummary {
    pub total_accounts: usize,
    pub total_banked_resets: usize,
    pub expiring_banked_resets_72h: usize,
    pub expiring_banked_resets_7d: usize,
    pub upcoming_renewals_7d: usize,
    pub ending_subscriptions_7d: usize,
    pub ending_subscriptions_14d: usize,
    pub total_remaining_tokens: u64,
    pub total_banked_tokens: u64,
    pub total_available_tokens: u64,
    pub total_remaining_weekly_value_usd: f64,
    pub total_available_value_usd: f64,
    pub monthly_cost_krw: f64,
    pub monthly_cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteBurnRecommendation {
    pub rank: usize,
    pub account_id: String,
    pub provider: Provider,
    pub provider_name: String,
    pub label: String,
    pub tier_label: String,
    pub score: f64,
    pub urgency: String,
    pub headline: String,
    pub action_tip: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_5h_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_weekly_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_available_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_weekly_value_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_available_value_usd: Option<f64>,
    pub banked_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earliest_banked_expiry_hours: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal_days_left: Option<i64>,
    pub auto_renew: bool,
    pub subscription_cutoff_risk: bool,
    pub surviving_banked_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteQuotaWindow {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteBankedReset {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_expires_at: Option<String>,
    #[serde(default)]
    pub cutoff_by_subscription: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survival_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_now: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_requires_limit: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDailyTokenBucket {
    pub date: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteBurnPace {
    pub avg_daily_tokens: u64,
    pub required_daily_tokens: u64,
    pub projected_waste_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_days_to_empty: Option<f64>,
    pub status: String,
    #[serde(default)]
    pub daily_history: Vec<RemoteDailyTokenBucket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteBurnPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<String>,
    pub must_burn_usd: f64,
    pub must_burn_tokens: u64,
    pub firm_usd: f64,
    pub conditional_usd: f64,
    pub banked_included: usize,
    pub pressure_usd_per_day: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteTokenEstimate {
    pub tier_label: String,
    pub effective_monthly_usd: f64,
    pub weekly_capacity_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_weekly_tokens: Option<u64>,
    pub banked_reset_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_available_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_weekly_value_usd: Option<f64>,
    pub banked_reset_value_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_available_value_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_burn_target_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_7d_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_pace: Option<RemoteBurnPace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_plan: Option<RemoteBurnPlan>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteAccountCard {
    pub id: String,
    pub provider: Provider,
    pub provider_name: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub tier_label: String,
    pub has_credentials: bool,
    pub is_active_local: bool,
    pub enabled: bool,
    pub burn_score: f64,
    #[serde(default)]
    pub burn_reasons: Vec<String>,
    pub auto_renew: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_renewal_iso: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal_days_left: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_credits_balance: Option<f64>,
    #[serde(default)]
    pub extra_credits_is_prepaid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_promo_credits_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_promo_credits_expires_at: Option<String>,
    #[serde(default)]
    pub windows: Vec<RemoteQuotaWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_5h_mode: Option<String>,
    #[serde(default)]
    pub startable_window_ids: Vec<String>,
    #[serde(default)]
    pub banked_resets: Vec<RemoteBankedReset>,
    pub token_estimate: RemoteTokenEstimate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(default)]
    pub sync_failed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perks: Vec<RemotePerk>,
}

/// Read-only, identity-free subscription perk projection for remote clients.
/// Deliberately omits action URLs, browser hints, country, and any account identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemotePerk {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub availability: String,
    #[serde(default)]
    pub resets_monthly: bool,
    #[serde(default)]
    pub requires_claim: bool,
    #[serde(default)]
    pub claimed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteTimelineEvent {
    pub id: String,
    pub kind: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nominal_at: Option<String>,
    pub days_from_now: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub account_label: String,
    pub title: String,
    pub detail: String,
    pub urgent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteChartBucket {
    pub key: String,
    pub label: String,
    pub tokens: u64,
    pub api_usd: f64,
    pub granularity: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteAccountEfficiency {
    pub account_id: String,
    pub label: String,
    pub provider: Provider,
    pub provider_name: String,
    pub tier_label: String,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization_pct: Option<f64>,
    pub utilized_usd: f64,
    pub idle_usd: f64,
    pub status: String,
    pub tracked_days: u32,
    pub active_days: u32,
    pub full_burn_weeks: u32,
    pub is_estimated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteProviderSpend {
    pub provider: Provider,
    pub provider_name: String,
    pub tokens: u64,
    pub local_tokens: u64,
    pub api_usd: f64,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization_pct: Option<f64>,
    pub utilized_usd: f64,
    pub idle_usd: f64,
    pub active_days: u32,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roi_multiplier: Option<f64>,
    pub sessions: usize,
    pub fast_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteModelSpend {
    pub model: String,
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_tier: Option<String>,
    pub tokens: u64,
    pub api_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteProjectSpend {
    pub project: String,
    pub provider: Provider,
    pub tokens: u64,
    pub api_usd: f64,
    pub sessions: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteUsageAnalytics {
    pub range: String,
    pub billed_months: f64,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall_utilization_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_utilized_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_idle_usd: Option<f64>,
    pub api_equivalent_usd_30d: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roi_multiplier: Option<f64>,
    pub total_tokens_30d: u64,
    pub total_sessions_30d: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_days: Option<u32>,
    #[serde(default)]
    pub chart_buckets: Vec<RemoteChartBucket>,
    #[serde(default)]
    pub by_account: Vec<RemoteAccountEfficiency>,
    #[serde(default)]
    pub by_provider: Vec<RemoteProviderSpend>,
    #[serde(default)]
    pub top_models: Vec<RemoteModelSpend>,
    #[serde(default)]
    pub top_projects: Vec<RemoteProjectSpend>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteQuotas {
    pub generated_at: String,
    pub range: String,
    pub notifications_enabled: bool,
    pub auto_start_5h_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_utilization_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_utilized_usd: Option<f64>,
    pub summary: RemoteDashboardSummary,
    #[serde(default)]
    pub recommendations: Vec<RemoteBurnRecommendation>,
    #[serde(default)]
    pub accounts: Vec<RemoteAccountCard>,
    #[serde(default)]
    pub timeline: Vec<RemoteTimelineEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analytics: Option<RemoteUsageAnalytics>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied(usize),
    DuplicateIgnored,
    BufferedOutOfOrder,
    NeedsResync,
}

/// Deterministic ordered event reducer shared between the Mac daemon and Android Rust core.
/// Guarantees exact-once, contiguous application per `(epoch, seq)` with bounded out-of-order buffering.
#[derive(Debug, Clone)]
pub struct OrderedThreadState {
    pub snapshot: ThreadSnapshot,
    gap_buffer: BTreeMap<u64, HarnessEvent>,
}

impl OrderedThreadState {
    pub fn from_snapshot(snapshot: ThreadSnapshot) -> Self {
        Self {
            snapshot,
            gap_buffer: BTreeMap::new(),
        }
    }

    pub fn replace_snapshot(&mut self, snapshot: ThreadSnapshot) {
        self.snapshot = snapshot;
        self.gap_buffer.clear();
    }

    pub fn last_seq(&self) -> u64 {
        self.snapshot.seq
    }

    pub fn epoch(&self) -> &str {
        &self.snapshot.epoch
    }

    pub fn buffered_gap_len(&self) -> usize {
        self.gap_buffer.len()
    }

    pub fn apply_event(&mut self, event: HarnessEvent) -> ApplyOutcome {
        if event.thread_id != self.snapshot.thread.thread_id {
            return ApplyOutcome::DuplicateIgnored;
        }
        if event.epoch != self.snapshot.epoch {
            self.gap_buffer.clear();
            return ApplyOutcome::NeedsResync;
        }
        let expected = self.snapshot.seq.saturating_add(1);
        if event.seq <= self.snapshot.seq {
            return ApplyOutcome::DuplicateIgnored;
        }
        if event.seq > expected {
            if self.gap_buffer.contains_key(&event.seq) {
                return ApplyOutcome::DuplicateIgnored;
            }
            if self.gap_buffer.len() >= MAX_GAP_BUFFER {
                self.gap_buffer.clear();
                return ApplyOutcome::NeedsResync;
            }
            self.gap_buffer.insert(event.seq, event);
            return ApplyOutcome::BufferedOutOfOrder;
        }

        let mut applied = 0usize;
        self.apply_contiguous(event);
        applied += 1;

        while let Some(next_ev) = self.gap_buffer.remove(&self.snapshot.seq.saturating_add(1)) {
            self.apply_contiguous(next_ev);
            applied += 1;
        }

        ApplyOutcome::Applied(applied)
    }

    fn apply_contiguous(&mut self, event: HarnessEvent) {
        self.snapshot.seq = event.seq;
        self.snapshot.thread.last_seq = event.seq;
        self.snapshot.thread.updated_at = event.timestamp.clone();

        match event.payload {
            HarnessEventPayload::ThreadUpdated { thread } => {
                let seq = self.snapshot.seq;
                self.snapshot.thread = thread;
                self.snapshot.thread.last_seq = seq;
            }
            HarnessEventPayload::TurnStarted { turn_id, model } => {
                self.snapshot.latest_diff = None;
                self.snapshot.latest_plan.clear();
                self.snapshot.thread.status = ThreadRunStatus::Running;
                self.snapshot.thread.active_turn_id = Some(turn_id);
                self.snapshot.thread.last_error = None;
                if let Some(m) = model {
                    self.snapshot.thread.model = Some(m);
                }
            }
            HarnessEventPayload::TurnCompleted {
                turn_id,
                status,
                error,
            } => {
                self.snapshot.pending_approvals.retain(|a| {
                    a.turn_id.as_deref() != Some(turn_id.as_str())
                });
                self.snapshot.thread.pending_approval_count = self.snapshot.pending_approvals.len();
                // No more events will arrive for this turn, so nothing in it is still running.
                let terminal = match status.as_str() {
                    "failed" | "interrupted" => status.as_str(),
                    _ => "completed",
                };
                for item in &mut self.snapshot.items {
                    if item.turn_id.as_deref() == Some(turn_id.as_str())
                        && item.status.as_deref().is_some_and(is_in_progress)
                    {
                        item.status = Some(terminal.into());
                    }
                }
                if self
                    .snapshot
                    .thread
                    .active_turn_id
                    .as_ref()
                    .is_some_and(|id| id != &turn_id)
                {
                    return;
                }
                self.snapshot.thread.active_turn_id = None;
                self.snapshot.thread.status = if status == "failed" {
                    ThreadRunStatus::Error
                } else if !self.snapshot.pending_approvals.is_empty() {
                    ThreadRunStatus::NeedsApproval
                } else {
                    ThreadRunStatus::Idle
                };
                if status != "failed" && status != "interrupted" {
                    self.snapshot.thread.last_completed_seq = Some(event.seq);
                }
                self.snapshot.thread.last_error = error;
            }
            HarnessEventPayload::ItemUpserted { item } => {
                if let Some(existing) = self.snapshot.items.iter_mut().find(|i| i.id == item.id) {
                    *existing = item;
                } else {
                    self.snapshot.items.push(item);
                }
            }
            HarnessEventPayload::TextDelta { item_id, delta } => {
                if let Some(existing) = self.snapshot.items.iter_mut().find(|i| i.id == item_id) {
                    existing.text.push_str(&delta);
                    existing.timestamp = event.timestamp;
                } else {
                    self.snapshot.items.push(ChatItem {
                        id: item_id,
                        turn_id: event.turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::Message,
                        text: delta,
                        title: None,
                        status: Some("in_progress".into()),
                        tool_name: None,
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: Value::Null,
                        timestamp: event.timestamp,
                    });
                }
            }
            HarnessEventPayload::ReasoningDelta { item_id, delta } => {
                if let Some(existing) = self.snapshot.items.iter_mut().find(|i| i.id == item_id) {
                    existing.text.push_str(&delta);
                    existing.timestamp = event.timestamp;
                } else {
                    self.snapshot.items.push(ChatItem {
                        id: item_id,
                        turn_id: event.turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::Reasoning,
                        text: delta,
                        title: Some("Thinking".into()),
                        status: Some("in_progress".into()),
                        tool_name: None,
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: Value::Null,
                        timestamp: event.timestamp,
                    });
                }
            }
            HarnessEventPayload::CommandOutputDelta { item_id, delta } => {
                if let Some(existing) = self.snapshot.items.iter_mut().find(|i| i.id == item_id) {
                    existing.text.push_str(&delta);
                    existing.timestamp = event.timestamp;
                } else {
                    self.snapshot.items.push(ChatItem {
                        id: item_id,
                        turn_id: event.turn_id,
                        role: ChatRole::Tool,
                        kind: ChatItemKind::Command,
                        text: delta,
                        title: Some("Command".into()),
                        status: Some("in_progress".into()),
                        tool_name: Some("shell".into()),
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: Value::Null,
                        timestamp: event.timestamp,
                    });
                }
            }
            HarnessEventPayload::PlanUpdated { explanation, steps } => {
                self.snapshot.latest_plan = steps.clone();
                let plan_id = format!(
                    "plan:{}",
                    event.turn_id.as_deref().unwrap_or("current")
                );
                let item = ChatItem {
                    id: plan_id,
                    turn_id: event.turn_id,
                    role: ChatRole::Assistant,
                    kind: ChatItemKind::Plan,
                    text: explanation.unwrap_or_default(),
                    title: Some("Plan".into()),
                    status: Some("in_progress".into()),
                    tool_name: None,
                    command: None,
                    cwd: None,
                    diff: None,
                    parent_tool_use_id: None,
                    plan_steps: steps,
                    metadata: Value::Null,
                    timestamp: event.timestamp,
                };
                if let Some(existing) = self.snapshot.items.iter_mut().find(|i| i.id == item.id) {
                    *existing = item;
                } else {
                    self.snapshot.items.push(item);
                }
            }
            HarnessEventPayload::DiffUpdated { diff } => {
                self.snapshot.latest_diff = Some(diff);
            }
            HarnessEventPayload::TokenUsageUpdated { usage } => {
                self.snapshot.token_usage = Some(usage);
            }
            HarnessEventPayload::RateLimitUpdated { rate_limit } => {
                self.snapshot.rate_limit = Some(rate_limit);
            }
            HarnessEventPayload::ApprovalOpened { approval } => {
                if !self
                    .snapshot
                    .pending_approvals
                    .iter()
                    .any(|a| a.approval_id == approval.approval_id)
                {
                    self.snapshot.pending_approvals.push(approval);
                }
                self.snapshot.thread.pending_approval_count = self.snapshot.pending_approvals.len();
                self.snapshot.thread.status = ThreadRunStatus::NeedsApproval;
            }
            HarnessEventPayload::ApprovalResolved { approval_id, .. } => {
                self.snapshot
                    .pending_approvals
                    .retain(|a| a.approval_id != approval_id);
                self.snapshot.thread.pending_approval_count = self.snapshot.pending_approvals.len();
                if self.snapshot.pending_approvals.is_empty()
                    && self.snapshot.thread.status == ThreadRunStatus::NeedsApproval
                {
                    self.snapshot.thread.status = if self.snapshot.thread.active_turn_id.is_some() {
                        ThreadRunStatus::Running
                    } else {
                        ThreadRunStatus::Idle
                    };
                }
            }
            HarnessEventPayload::Error { code, message } => {
                self.snapshot.thread.last_error = Some(format!("{code}: {message}"));
                self.snapshot.items.push(ChatItem {
                    id: format!("err:{}", event.seq),
                    turn_id: event.turn_id,
                    role: ChatRole::System,
                    kind: ChatItemKind::Error,
                    text: message,
                    title: Some(code),
                    status: Some("failed".into()),
                    tool_name: None,
                    command: None,
                    cwd: None,
                    diff: None,
                    parent_tool_use_id: None,
                    plan_steps: Vec::new(),
                    metadata: Value::Null,
                    timestamp: event.timestamp,
                });
            }
        }
    }
}

/// Providers spell a running item differently (`in_progress`, `inProgress`, `ACTIVE`).
fn is_in_progress(status: &str) -> bool {
    ["in_progress", "inprogress", "running", "active"]
        .iter()
        .any(|running| status.eq_ignore_ascii_case(running))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn discovery_defaults_and_attachment_wire_format() {
        let command: SlashCommandInfo = serde_json::from_value(serde_json::json!({
            "name":"fork", "source":"builtin"
        })).unwrap();
        assert_eq!((command.trigger.as_str(), command.description.as_str()), ("/", ""));
        let file: WorkspaceFileEntry = serde_json::from_value(serde_json::json!({"path":"src/lib.rs"})).unwrap();
        assert!(!file.is_dir);
        let json = serde_json::json!({"path":"/tmp/fixture.png","name":"fixture.png","size":31});
        let upload: AttachmentUploadResponse = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(upload).unwrap(), json);
    }

    #[test]
    fn turn_completion_gives_its_running_items_a_terminal_status() {
        for (turn_status, expected) in [
            ("completed", "completed"),
            ("failed", "failed"),
            ("interrupted", "interrupted"),
        ] {
            let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
            let mut seq = 0;
            let mut apply = |state: &mut OrderedThreadState, turn: &str, payload| {
                seq += 1;
                let mut event = delta_event("t", "epoch", seq, "");
                event.turn_id = Some(turn.into());
                event.payload = payload;
                assert_eq!(state.apply_event(event), ApplyOutcome::Applied(1));
            };
            let delta = |item: &str| HarnessEventPayload::TextDelta {
                item_id: item.into(),
                delta: "x".into(),
            };
            let started = |turn: &str| HarnessEventPayload::TurnStarted {
                turn_id: turn.into(),
                model: None,
            };
            apply(&mut state, "old", started("old"));
            apply(&mut state, "old", delta("old-item"));
            apply(&mut state, "new", started("new"));
            apply(&mut state, "new", delta("new-item"));
            let mut native: ChatItem = state.snapshot.items[1].clone();
            native.id = "native".into();
            native.status = Some("inProgress".into());
            apply(
                &mut state,
                "new",
                HarnessEventPayload::ItemUpserted { item: native },
            );
            let mut done = state.snapshot.items[1].clone();
            done.id = "done".into();
            done.status = Some("declined".into());
            apply(
                &mut state,
                "new",
                HarnessEventPayload::ItemUpserted { item: done },
            );
            apply(
                &mut state,
                "new",
                HarnessEventPayload::TurnCompleted {
                    turn_id: "new".into(),
                    status: turn_status.into(),
                    error: None,
                },
            );
            let status = |id: &str| {
                let item = state.snapshot.items.iter().find(|i| i.id == id).unwrap();
                item.status.clone().unwrap()
            };
            assert_eq!(status("new-item"), expected);
            assert_eq!(status("native"), expected);
            assert_eq!(status("done"), "declined");
            // Another turn's items are not this completion's to close.
            assert_eq!(status("old-item"), "in_progress");
        }
    }

    #[test]
    fn late_completion_still_closes_its_own_items() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        let mut event = delta_event("t", "epoch", 1, "partial");
        event.turn_id = Some("old".into());
        state.apply_event(event.clone());
        event.seq = 2;
        event.turn_id = Some("new".into());
        event.payload = HarnessEventPayload::TurnStarted {
            turn_id: "new".into(),
            model: None,
        };
        state.apply_event(event.clone());
        event.seq = 3;
        event.payload = HarnessEventPayload::TurnCompleted {
            turn_id: "old".into(),
            status: "interrupted".into(),
            error: None,
        };
        state.apply_event(event);
        assert_eq!(state.snapshot.items[0].status.as_deref(), Some("interrupted"));
        assert_eq!(state.snapshot.thread.active_turn_id.as_deref(), Some("new"));
    }

    #[test]
    fn ws_error_round_trips_with_or_without_a_thread() {
        let mut error =
            serde_json::json!({"op":"error","code":"thread_not_found","message":"gone"});
        for thread_id in [None, Some("closed-thread")] {
            if let Some(id) = thread_id {
                error["thread_id"] = id.into();
            }
            let msg: WsServerMsg = serde_json::from_value(error.clone()).unwrap();
            assert!(
                matches!(&msg, WsServerMsg::Error { thread_id: found, .. } if found.as_deref() == thread_id)
            );
            assert_eq!(serde_json::to_value(msg).unwrap(), error);
        }
    }

    #[test]
    fn recent_session_wire_shape_tolerates_missing_optionals() {
        let session: RemoteRecentSession = serde_json::from_value(serde_json::json!({
            "id": "s", "provider": "claude", "title": "Fix", "resume_id": "abc-1"
        }))
        .unwrap();
        assert_eq!(session.provider, Provider::Claude);
        assert_eq!((session.cwd, session.model, session.updated_at), (None, None, None));
        let full = RemoteRecentSession {
            id: "s".into(),
            provider: Provider::Codex,
            title: "Fix".into(),
            cwd: Some("/work".into()),
            project: Some("work".into()),
            model: Some("m".into()),
            updated_at: Some("2026-12-05T00:00:00Z".into()),
            resume_id: "abc-1".into(),
            cli_resumable: true,
            message_count: 12,
            preview: Some("Last reply".into()),
            status: "active".into(),
            live_activity: Some("Running cargo test".into()),
        };
        let wire = serde_json::to_value(&full).unwrap();
        assert_eq!(wire["provider"], "codex");
        assert_eq!(serde_json::from_value::<RemoteRecentSession>(wire).unwrap(), full);
    }

    #[test]
    fn legacy_remote_status_has_no_managed_tunnel() {
        let status: RemoteStatus = serde_json::from_value(serde_json::json!({
            "enabled": true, "listening": true, "port": 4748, "bind_address": "127.0.0.1"
        }))
        .unwrap();
        assert_eq!(status.tunnel_mode, None);
        assert_eq!(status.tunnel_url, None);
        assert!(!status.cloudflared_installed);
    }

    fn empty_snapshot(thread_id: &str, epoch: &str) -> ThreadSnapshot {
        ThreadSnapshot {
            thread: HarnessThreadSummary {
                thread_id: thread_id.into(),
                native_resume_id: None,
                provider: Provider::Codex,
                title: "Test".into(),
                cwd: Some("/tmp".into()),
                status: ThreadRunStatus::Idle,
                active_turn_id: None,
                settings: ProviderSettings::default_for(Provider::Codex),
                pending_approval_count: 0,
                epoch: epoch.into(),
                last_seq: 0,
                last_completed_seq: None,
                updated_at: "2026-12-05T00:00:00Z".into(),
                model: None,
                last_error: None,
                remote_shared: false,
                api_credit_route: None,
            },
            items: Vec::new(),
            pending_approvals: Vec::new(),
            latest_diff: None,
            latest_plan: Vec::new(),
            token_usage: None,
            rate_limit: None,
            epoch: epoch.into(),
            seq: 0,
        }
    }

    fn delta_event(thread_id: &str, epoch: &str, seq: u64, delta: &str) -> HarnessEvent {
        HarnessEvent {
            v: PROTOCOL_VERSION,
            epoch: epoch.into(),
            seq,
            thread_id: thread_id.into(),
            provider: Provider::Codex,
            turn_id: Some("turn-1".into()),
            item_id: Some("item-1".into()),
            timestamp: "2026-12-05T00:00:01Z".into(),
            payload: HarnessEventPayload::TextDelta {
                item_id: "item-1".into(),
                delta: delta.into(),
            },
        }
    }

    #[test]
    fn new_turn_clears_artifacts_and_survives_a_late_completion() {
        let mut snapshot = empty_snapshot("t", "epoch");
        snapshot.latest_diff = Some("old diff".into());
        snapshot.latest_plan.push(PlanStep {
            step: "old plan".into(),
            status: "done".into(),
        });
        let approval = |id| {
            serde_json::from_value(serde_json::json!({
                "approval_id": id, "thread_id": "t", "turn_id": id, "provider": "codex",
                "kind": "permissions", "title": "Approve", "revision": 1, "created_at": ""
            }))
            .unwrap()
        };
        snapshot.pending_approvals = vec![approval("old"), approval("new")];
        let mut state = OrderedThreadState::from_snapshot(snapshot);
        let mut event = delta_event("t", "epoch", 1, "");
        event.payload = HarnessEventPayload::TurnStarted {
            turn_id: "new".into(),
            model: None,
        };
        state.apply_event(event.clone());
        assert!(state.snapshot.latest_diff.is_none());
        assert!(state.snapshot.latest_plan.is_empty());
        event.seq = 2;
        event.payload = HarnessEventPayload::TurnCompleted {
            turn_id: "old".into(),
            status: "failed".into(),
            error: Some("old failure".into()),
        };
        state.apply_event(event);
        let t = &state.snapshot.thread;
        assert_eq!(t.active_turn_id.as_deref(), Some("new"));
        assert_eq!(t.status, ThreadRunStatus::Running);
        assert!(t.last_error.is_none());
        assert_eq!(t.pending_approval_count, 1);
        assert_eq!(state.snapshot.pending_approvals[0].approval_id, "new");
    }

    #[test]
    fn epoch_change_triggers_resync_and_clears_gap_buffer() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        assert_eq!(
            state.apply_event(delta_event("t1", "ep1", 2, "world")),
            ApplyOutcome::BufferedOutOfOrder
        );
        assert_eq!(state.buffered_gap_len(), 1);
        assert_eq!(
            state.apply_event(delta_event("t1", "ep2", 1, "fresh")),
            ApplyOutcome::NeedsResync
        );
        assert_eq!(state.buffered_gap_len(), 0);
    }

    #[test]
    fn gap_buffer_overflow_requests_resync() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        for seq in 2..=(MAX_GAP_BUFFER as u64 + 1) {
            assert_eq!(
                state.apply_event(delta_event("t1", "ep1", seq, "x")),
                ApplyOutcome::BufferedOutOfOrder
            );
        }
        assert_eq!(
            state.apply_event(delta_event("t1", "ep1", MAX_GAP_BUFFER as u64 + 2, "y")),
            ApplyOutcome::NeedsResync
        );
        assert_eq!(state.buffered_gap_len(), 0);
    }

    #[test]
    fn korean_multibyte_chunks_and_authoritative_reconciliation() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        let chunks = ["안", "녕", "하", "세", "요 ", "🚀", " 노캡!"];
        for (idx, chunk) in chunks.iter().enumerate() {
            let outcome = state.apply_event(delta_event("t1", "ep1", idx as u64 + 1, chunk));
            assert_eq!(outcome, ApplyOutcome::Applied(1));
        }
        assert_eq!(state.snapshot.items.len(), 1);
        assert_eq!(state.snapshot.items[0].text, "안녕하세요 🚀 노캡!");

        // Authoritative final ItemUpserted replaces without double-appending
        let final_ev = HarnessEvent {
            v: PROTOCOL_VERSION,
            epoch: "ep1".into(),
            seq: chunks.len() as u64 + 1,
            thread_id: "t1".into(),
            provider: Provider::Codex,
            turn_id: Some("turn-1".into()),
            item_id: Some("item-1".into()),
            timestamp: "2026-12-05T00:00:02Z".into(),
            payload: HarnessEventPayload::ItemUpserted {
                item: ChatItem {
                    id: "item-1".into(),
                    turn_id: Some("turn-1".into()),
                    role: ChatRole::Assistant,
                    kind: ChatItemKind::Message,
                    text: "안녕하세요 🚀 노캡!".into(),
                    title: None,
                    status: Some("completed".into()),
                    tool_name: None,
                    command: None,
                    cwd: None,
                    diff: None,
                    parent_tool_use_id: None,
                    plan_steps: Vec::new(),
                    metadata: Value::Null,
                    timestamp: "2026-12-05T00:00:02Z".into(),
                },
            },
        };
        assert_eq!(state.apply_event(final_ev), ApplyOutcome::Applied(1));
        assert_eq!(state.snapshot.items.len(), 1);
        assert_eq!(state.snapshot.items[0].text, "안녕하세요 🚀 노캡!");
        assert_eq!(state.snapshot.items[0].status.as_deref(), Some("completed"));
    }

    proptest! {
        #[test]
        fn permuted_and_duplicated_korean_deltas_match_canonical_fold(
            chunks in prop::collection::vec("[가-힣a-zA-Z0-9 ]{1,6}", 1..40),
            shuffle_seed in any::<u64>(),
            dup_stride in 1usize..5,
        ) {
            let events: Vec<HarnessEvent> = chunks
                .iter()
                .enumerate()
                .map(|(i, c)| delta_event("t1", "ep1", i as u64 + 1, c))
                .collect();

            // Canonical fold
            let mut canonical = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
            for ev in &events {
                canonical.apply_event(ev.clone());
            }

            // Deterministic permutation + duplicates
            let mut scrambled = events.clone();
            let mut rng = shuffle_seed;
            for i in (1..scrambled.len()).rev() {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let j = (rng as usize) % (i + 1);
                scrambled.swap(i, j);
            }
            let mut with_dups = Vec::with_capacity(scrambled.len() * 2);
            for (i, ev) in scrambled.into_iter().enumerate() {
                with_dups.push(ev.clone());
                if i % dup_stride == 0 {
                    with_dups.push(ev);
                }
            }

            let mut reordered = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
            for ev in with_dups {
                let out = reordered.apply_event(ev);
                prop_assert_ne!(out, ApplyOutcome::NeedsResync);
            }

            prop_assert_eq!(reordered.last_seq(), canonical.last_seq());
            prop_assert_eq!(reordered.buffered_gap_len(), 0);
            prop_assert_eq!(reordered.snapshot.items.len(), 1);
            prop_assert_eq!(&reordered.snapshot.items[0].text, &canonical.snapshot.items[0].text);
        }
    }
}
