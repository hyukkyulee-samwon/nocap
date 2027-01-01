pub mod evidence;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, btree_map::Entry};

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_GAP_BUFFER: usize = 512;

/// Declares wire structs deriving `Debug, Clone, PartialEq, Serialize, Deserialize`.
/// Bare `Option<T>` fields default to `None` and are omitted on the wire; fields carrying any
/// non-doc attribute are emitted as written.
macro_rules! wire {
    ($($(#[$m:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(wire!(@f [$(#[$m])* pub struct $name] [] $($body)*);)*
    };
    (@f [$($head:tt)*] [$($out:tt)*]) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        $($head)* { $($out)* }
    };
    (@f $head:tt [$($out:tt)*] $(#[doc = $d:literal])* pub $f:ident: Option<$t:ty>, $($rest:tt)*) => {
        wire!(@f $head [$($out)* $(#[doc = $d])*
            #[serde(default, skip_serializing_if = "Option::is_none")] pub $f: Option<$t>,] $($rest)*);
    };
    (@f $head:tt [$($out:tt)*] $(#[$a:meta])* pub $f:ident: $t:ty, $($rest:tt)*) => {
        wire!(@f $head [$($out)* $(#[$a])* pub $f: $t,] $($rest)*);
    };
}

macro_rules! wire_enum {
    ($($(#[$m:meta])* pub enum $name:ident { $($v:ident),* $(,)? })*) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        $(#[$m])* pub enum $name { $($v),* }
    )*};
}

wire_enum! {
    #[derive(Hash, PartialOrd, Ord)]
    pub enum Provider { Codex, Claude, Antigravity }
    pub enum HarnessSurface {
        CodexAppServer, ClaudeStreamJson, AgyStreamJson, AgyAcp, OpenAiResponsesApi, GeminiApi, NativeFocusOnly,
    }
    pub enum ThreadRunStatus { Idle, Running, Stopping, NeedsApproval, Error }
    pub enum ChatRole { User, Assistant, System, Tool }
    pub enum ChatItemKind { Message, Reasoning, Command, FileChange, ToolCall, Plan, Subagent, Diff, Artifact, Error }
    pub enum ApprovalKind { CommandExecution, FileChange, Permissions, ToolUse, UserInput, McpElicitation }
    pub enum MobileAlertCategory { SessionDone, ApprovalNeeded, QuotaReset }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSearchScope {
    #[default]
    All,
    Overview,
    Title,
    Project,
    User,
    Assistant,
}

impl SessionSearchScope {
    pub fn messages(self) -> bool { matches!(self, Self::All | Self::User | Self::Assistant) }
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self { Self::Codex => "codex", Self::Claude => "claude", Self::Antigravity => "antigravity" }
    }
    pub fn display_name(&self) -> &'static str {
        match self { Self::Codex => "OpenAI Codex", Self::Claude => "Claude Code", Self::Antigravity => "Google Antigravity" }
    }
}

/// The provider that owns a harness thread or a native session.
pub type HarnessProvider = Provider;

fn default_slash_trigger() -> String { "/".into() }
fn default_true() -> bool { true }
fn is_false(v: &bool) -> bool { !*v }
fn is_zero(v: &u64) -> bool { *v == 0 }

wire! {
    #[derive(Eq)]
    pub struct SlashCommandInfo {
        pub name: String, #[serde(default)] pub description: String, pub source: String,
        #[serde(default = "default_slash_trigger")] pub trigger: String,
        pub argument_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub aliases: Vec<String>,
        pub execution: Option<String>,
    }
    #[derive(Eq)] pub struct AttachmentRef { pub path: String, pub mime: Option<String>, }
    #[derive(Eq)] pub struct SideExchange { pub question: String, pub response: String, }
    #[derive(Eq)] pub struct SideQuestionRequest {
        pub question: String, #[serde(default)] pub history: Vec<SideExchange>,
        pub command_id: Option<String>,
    }
    #[derive(Eq)] pub struct SideQuestionResponse {
        pub response: String, #[serde(default)] pub synthetic: bool, pub fallback_notice: Option<String>,
    }
    #[derive(Eq)] pub struct ThreadCommandRequest { pub command: String, pub argument: Option<String>, pub command_id: Option<String>, }
    #[derive(Eq)] pub struct ThreadCommandResponse {
        pub ok: bool, pub kind: String, pub thread: Option<HarnessThreadSummary>, pub text: Option<String>,
    }
    #[derive(Eq)] pub struct WorkspaceFileEntry { pub path: String, #[serde(default)] pub is_dir: bool, }
    #[derive(Eq)] pub struct AttachmentUploadResponse {
        pub path: String, pub name: String, pub size: u64,
        pub id: Option<String>, pub mime: Option<String>, pub kind: Option<String>,
    }
    #[derive(Eq, Default)]
    pub struct CodexSettings {
        pub model: Option<String>, pub effort: Option<String>, pub service_tier: Option<String>,
        pub approval_policy: Option<String>, pub sandbox_mode: Option<String>,
        /// "auto" or a nocap account ID: run the OpenAI Responses API agent with Keychain `OPENAI_API_KEY`.
        pub api_credit_account_id: Option<String>,
    }
    #[derive(Eq, Default)]
    pub struct ClaudeSettings {
        pub model: Option<String>, pub effort: Option<String>, pub permission_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub allowed_tools: Vec<String>,
        /// "auto" or a nocap account ID: launch `claude -p` with Keychain `ANTHROPIC_API_KEY`.
        pub api_credit_account_id: Option<String>,
    }
    #[derive(Eq, Default)]
    pub struct AntigravitySettings {
        pub model: Option<String>, pub effort: Option<String>, pub mode: Option<String>,
        /// "auto" or a nocap account ID: run the Gemini API agent with Keychain `GEMINI_API_KEY`.
        pub api_credit_account_id: Option<String>,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum ProviderSettings {
    Codex(CodexSettings),
    Claude(ClaudeSettings),
    Antigravity(AntigravitySettings),
}

macro_rules! each_settings {
    ($self:ident, $s:ident => $e:expr) => {
        match $self { Self::Codex($s) => $e, Self::Claude($s) => $e, Self::Antigravity($s) => $e }
    };
}

impl ProviderSettings {
    pub fn default_for(provider: Provider) -> Self {
        match provider {
            Provider::Codex => Self::Codex(Default::default()),
            Provider::Claude => Self::Claude(Default::default()),
            Provider::Antigravity => Self::Antigravity(Default::default()),
        }
    }
    pub fn provider(&self) -> Provider {
        match self { Self::Codex(_) => Provider::Codex, Self::Claude(_) => Provider::Claude, Self::Antigravity(_) => Provider::Antigravity }
    }
    pub fn model(&self) -> Option<&str> { each_settings!(self, s => s.model.as_deref()) }
    pub fn api_credit_account_id(&self) -> Option<&str> { each_settings!(self, s => s.api_credit_account_id.as_deref()) }
    pub fn clear_api_credit_account(&mut self) { each_settings!(self, s => s.api_credit_account_id = None) }
}

wire! {
    #[derive(Eq)] pub struct ServiceTierOption { pub id: String, pub name: String, pub description: Option<String>, }
    #[derive(Eq)]
    pub struct ModelOption {
        pub id: String, pub display_name: String, pub description: Option<String>, pub default_effort: Option<String>,
        #[serde(default)] pub supported_efforts: Vec<String>,
        #[serde(default)] pub service_tiers: Vec<ServiceTierOption>,
        #[serde(default)] pub is_default: bool,
    }
    #[derive(Eq)]
    pub struct ProviderCapabilities {
        pub provider: Provider, pub available: bool, pub surface: HarnessSurface,
        pub cli_version: Option<String>, pub unavailable_reason: Option<String>, pub install_hint: Option<String>,
        pub supports_streaming: bool, pub supports_steer: bool, pub supports_interrupt: bool,
        pub supports_approvals: bool, pub supports_live_settings: bool,
        #[serde(default)] pub models: Vec<ModelOption>,
        #[serde(default, skip_serializing_if = "is_false")] pub models_stale: bool,
        #[serde(default)] pub permission_modes: Vec<String>,
        #[serde(default)] pub approval_policies: Vec<String>,
        #[serde(default)] pub sandbox_modes: Vec<String>,
        #[serde(default)] pub slash_commands: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub slash_command_entries: Vec<SlashCommandInfo>,
        pub observed_at: String,
    }
    #[derive(Eq)]
    pub struct ApiCreditRouteInfo {
        pub turn_id: String, pub account_id: String,
        #[serde(default)] pub account_label: String, #[serde(default)] pub failovers: usize,
    }
    /// The session one CLI keeps in a chat that several CLIs take turns on.
    #[derive(Eq)]
    pub struct CliSession {
        pub provider: Provider, pub native_resume_id: Option<String>, pub settings: ProviderSettings, pub model: Option<String>,
        /// The last chat item this CLI knows of. It is told what came after before its next turn.
        pub seen_item_id: Option<String>,
        /// RFC3339 timestamp of the native session when nocap last observed or left it.
        pub last_seen_at: Option<String>,
        /// Message count of the native session at `last_seen_at`, when known.
        pub last_seen_message_count: Option<u32>,
        /// True once unlinked from its native session due to external divergence or manual detach.
        #[serde(default, skip_serializing_if = "is_false")] pub detached: bool,
    }
    #[derive(Eq)]
    pub struct HarnessThreadSummary {
        pub thread_id: String, pub native_resume_id: Option<String>, pub provider: Provider, pub title: String,
        pub cwd: Option<String>, pub status: ThreadRunStatus, pub active_turn_id: Option<String>,
        /// Nearest checkout containing cwd. Linked worktrees have their own root even when their Git history is shared.
        #[serde(default, skip_serializing_if = "Option::is_none")] pub checkout_root: Option<String>,
        pub settings: ProviderSettings, #[serde(default)] pub pending_approval_count: usize,
        pub epoch: String, pub last_seq: u64, pub last_completed_seq: Option<u64>, pub updated_at: String,
        /// Identifies which successful completion advanced the sequence, including after missed events.
        #[serde(default, skip_serializing_if = "Option::is_none")] pub last_completed_turn_id: Option<String>,
        pub model: Option<String>, pub last_error: Option<String>, #[serde(default)] pub remote_shared: bool,
        pub api_credit_route: Option<ApiCreditRouteInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub parent_thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub interrupted_reason: Option<String>,
        /// RFC3339 timestamp of the current CLI's native session when nocap last synced via archive load or completed turn.
        pub native_synced_at: Option<String>,
        /// Message count of the current CLI's native session at `native_synced_at`, when loaded from archive.
        pub native_synced_message_count: Option<u32>,
        /// True once detached from its original native session.
        #[serde(default, skip_serializing_if = "is_false")] pub detached_from_native: bool,
        /// The CLIs that had this chat before. An entry for `provider` itself means it has not been told yet what it missed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub cli_sessions: Vec<CliSession>,
    }
    #[derive(Eq)] pub struct PlanStep { pub step: String, pub status: String, }
    pub struct ChatItem {
        pub id: String, pub turn_id: Option<String>, pub role: ChatRole, pub kind: ChatItemKind,
        #[serde(default)] pub text: String, pub title: Option<String>, pub status: Option<String>,
        pub tool_name: Option<String>, pub command: Option<String>, pub cwd: Option<String>,
        pub diff: Option<String>, pub parent_tool_use_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub plan_steps: Vec<PlanStep>,
        #[serde(default, skip_serializing_if = "Value::is_null")] pub metadata: Value,
        pub timestamp: String,
    }
    pub struct TurnTokenUsage {
        pub input_tokens: u64, #[serde(default)] pub cached_input_tokens: u64,
        pub output_tokens: u64, #[serde(default)] pub reasoning_tokens: u64, pub total_tokens: u64,
        pub model_context_window: Option<u64>, pub total_cost_usd: Option<f64>,
    }
    pub struct LiveRateLimit {
        pub status: String, pub window_label: Option<String>,
        pub utilization: Option<f64>, pub resets_at: Option<String>,
    }
    /// `style` is "primary" | "secondary" | "danger".
    #[derive(Eq)] pub struct ApprovalOption { pub id: String, pub label: String, pub style: String, }
    #[derive(Eq)] pub struct UserInputOption { pub label: String, pub description: Option<String>, }
    #[derive(Eq)]
    pub struct UserInputQuestion {
        pub id: String, pub header: String, pub question: String,
        #[serde(default)] pub is_secret: bool,
        #[serde(default, skip_serializing_if = "is_false")] pub multi_select: bool,
        #[serde(default)] pub options: Vec<UserInputOption>,
    }
    pub struct ApprovalRequest {
        pub approval_id: String, pub thread_id: String, pub turn_id: Option<String>, pub item_id: Option<String>,
        pub provider: Provider, pub kind: ApprovalKind, pub title: String, pub description: Option<String>,
        pub command: Option<String>, pub cwd: Option<String>, pub diff: Option<String>,
        pub tool_name: Option<String>, pub tool_input: Option<Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub questions: Vec<UserInputQuestion>,
        #[serde(default)] pub options: Vec<ApprovalOption>,
        #[serde(default, skip_serializing_if = "is_false")] pub suppress_always_allow_rule: bool,
        pub revision: u64, pub created_at: String,
    }
}

/// `decision` is "accept" | "accept_session" | "decline" | "cancel" | an option id.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResolution {
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

/// `answers` can hold replies to `UserInputQuestion::is_secret` prompts, and `updated_input` can hold
/// edited tool inputs or secrets, so `Debug` never prints either.
impl std::fmt::Debug for ApprovalResolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalResolution")
            .field("decision", &self.decision)
            .field_with("answers", |f| f.write_str(if self.answers.is_some() { r#"Some("<redacted>")"# } else { "None" }))
            .field_with("updated_input", |f| f.write_str(if self.updated_input.is_some() { r#"Some("<redacted>")"# } else { "None" }))
            .field("revision", &self.revision)
            .finish()
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessEventPayload {
    ThreadUpdated { thread: HarnessThreadSummary },
    TurnStarted { turn_id: String, #[serde(default, skip_serializing_if = "Option::is_none")] model: Option<String> },
    /// `status` is "completed" | "interrupted" | "failed".
    TurnCompleted { turn_id: String, status: String, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    ItemUpserted { item: ChatItem },
    TextDelta { item_id: String, delta: String },
    ReasoningDelta { item_id: String, delta: String },
    CommandOutputDelta { item_id: String, delta: String },
    PlanUpdated { #[serde(default, skip_serializing_if = "Option::is_none")] explanation: Option<String>, steps: Vec<PlanStep> },
    DiffUpdated { diff: String },
    TokenUsageUpdated { usage: TurnTokenUsage },
    RateLimitUpdated { rate_limit: LiveRateLimit },
    ApprovalOpened { approval: ApprovalRequest },
    ApprovalResolved { approval_id: String, decision: String },
    Error { code: String, message: String },
}

wire! {
    pub struct HarnessEvent {
        pub v: u32, pub epoch: String, pub seq: u64, pub thread_id: String, pub provider: Provider,
        pub turn_id: Option<String>, pub item_id: Option<String>, pub timestamp: String,
        pub payload: HarnessEventPayload,
    }
    pub struct ThreadSnapshot {
        pub thread: HarnessThreadSummary, pub items: Vec<ChatItem>, pub pending_approvals: Vec<ApprovalRequest>,
        pub latest_diff: Option<String>, #[serde(default)] pub latest_plan: Vec<PlanStep>,
        pub token_usage: Option<TurnTokenUsage>, pub rate_limit: Option<LiveRateLimit>,
        #[serde(default, skip_serializing_if = "is_false")] pub account_switched: bool,
        pub epoch: String, pub seq: u64,
    }
    pub struct CookOrderProjection {
        pub rank: usize, pub account_id: String, pub provider: Provider, pub label: String,
        pub tier_label: String, pub urgency: String, pub session_remaining: Option<f64>,
        pub session_5h_mode: Option<String>, pub weekly_remaining: Option<f64>,
        pub headline: String, #[serde(default)] pub is_active_local: bool,
    }
    pub struct RemoteDeviceInfo {
        pub device_id: String, pub name: String, pub created_at: String,
        #[serde(default)] pub connected: bool, pub last_seen_at: Option<String>,
        #[serde(default)] pub allow_write: bool, #[serde(default)] pub allow_approvals: bool,
    }
    pub struct RemoteStatus {
        pub enabled: bool, pub port: u16, pub bind_address: String, pub listening: bool,
        pub tailscale_ip: Option<String>, pub tailscale_dns: Option<String>,
        #[serde(default)] pub tailscale_https_enabled: bool,
        pub suggested_endpoint: Option<String>,
        pub tunnel_mode: Option<String>, pub tunnel_url: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub alternate_endpoints: Vec<String>,
        #[serde(default)] pub desired_enabled: bool,
        #[serde(default)] pub cloudflared_installed: bool, #[serde(default)] pub devices: Vec<RemoteDeviceInfo>,
        pub last_error: Option<String>,
    }
    #[derive(Eq)]
    pub struct GitWorktreeInfo {
        pub path: String, pub worktree_root: Option<String>,
        #[serde(default)] pub branch: Option<String>, #[serde(default)] pub is_nocap_managed: bool,
    }
    #[derive(Eq)]
    pub struct GitStatusInfo {
        pub is_git_repo: bool, #[serde(default)] pub repo_root: Option<String>,
        #[serde(default)] pub branch: Option<String>, #[serde(default)] pub is_worktree: bool,
        #[serde(default)] pub dirty_files: u32, pub dirty_files_known: Option<bool>,
        pub has_commits: Option<bool>, #[serde(default)] pub worktrees: Vec<GitWorktreeInfo>,
    }
    /// Native desktop session a paired device may resume (`resume_id`) or seed (`continue_from`).
    #[derive(Eq)]
    pub struct RemoteRecentSession {
        pub id: String, pub provider: HarnessProvider, pub title: String,
        #[serde(default)] pub cwd: Option<String>, #[serde(default)] pub project: Option<String>,
        #[serde(default)] pub model: Option<String>, #[serde(default)] pub updated_at: Option<String>,
        pub resume_id: String, #[serde(default = "default_true")] pub cli_resumable: bool,
        #[serde(default)] pub message_count: u32, pub preview: Option<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")] pub status: String,
        #[serde(default, skip_serializing_if = "is_false")] pub turn_completed: bool,
        pub live_activity: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero")] pub revision: u64,
    }
    #[derive(Eq)]
    pub struct RecentWorkspace { pub path: String, #[serde(default)] pub project: String, pub provider: HarnessProvider, }
    #[derive(Eq)]
    pub struct ContinueFrom { pub provider: HarnessProvider, pub session_id: String, }
    /// Read-only transcript preview returned by `GET /api/remote/sessions/{provider}/{id}` and `WsServerMsg::SessionSnapshot`.
    pub struct RemoteSessionTranscript {
        pub id: String, pub provider: HarnessProvider, pub title: String,
        #[serde(default)] pub cwd: Option<String>, #[serde(default)] pub project: Option<String>,
        #[serde(default = "default_true")] pub cli_resumable: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")] pub status: String,
        #[serde(default, skip_serializing_if = "is_false")] pub turn_completed: bool,
        #[serde(default, skip_serializing_if = "is_false")] pub active_run: bool,
        pub live_activity: Option<String>, pub updated_at: Option<String>,
        #[serde(default)] pub revision: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub latest_plan: Vec<PlanStep>,
        #[serde(default)] pub items: Vec<ChatItem>,
    }
    /// Incremental update to a watched Mac session transcript (`WsServerMsg::SessionDelta`).
    /// Client keeps `existing.items[drop_prefix .. drop_prefix + keep_len]` and appends `items`.
    pub struct RemoteSessionDelta {
        pub id: String, pub provider: HarnessProvider, pub title: String,
        #[serde(default)] pub cwd: Option<String>, #[serde(default)] pub project: Option<String>,
        #[serde(default = "default_true")] pub cli_resumable: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")] pub status: String,
        #[serde(default, skip_serializing_if = "is_false")] pub turn_completed: bool,
        #[serde(default, skip_serializing_if = "is_false")] pub active_run: bool,
        pub live_activity: Option<String>, pub updated_at: Option<String>,
        #[serde(default)] pub revision: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub latest_plan: Vec<PlanStep>,
        #[serde(default)] pub base_revision: u64,
        #[serde(default)] pub base_item_count: usize,
        #[serde(default)] pub drop_prefix: usize,
        #[serde(default)] pub keep_len: usize,
        #[serde(default)] pub items: Vec<ChatItem>,
    }
    #[derive(Eq)]
    pub struct RemoteSessionSearchQuery {
        #[serde(default)] pub scope: SessionSearchScope,
        pub q: String,
        #[serde(default)] pub provider: Option<HarnessProvider>,
        #[serde(default)] pub limit: Option<usize>,
    }
    #[derive(Eq)]
    pub struct RemoteSessionSearchHit {
        pub kind: String, // "thread" | "session"
        pub provider: HarnessProvider,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub session_id: Option<String>,
        pub title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub updated_at: Option<String>,
        pub match_role: String, // "user" | "assistant" | "title" | "project"
        pub match_snippet: String,
        #[serde(default)] pub match_count: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub session: Option<RemoteRecentSession>,
    }
    #[derive(Eq)]
    pub struct RemoteSessionSearchReply {
        pub query: String,
        #[serde(default)] pub hits: Vec<RemoteSessionSearchHit>,
        #[serde(default)] pub truncated: bool,
    }
    pub struct SubscribeTarget { pub thread_id: String, pub epoch: Option<String>, #[serde(default)] pub after_seq: u64, }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePairingInvite {
    pub invite_id: String,
    pub endpoint: String,
    pub code: String,
    pub pair_uri: String,
    pub expires_at: String,
}

impl std::fmt::Debug for RemotePairingInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemotePairingInvite")
            .field("invite_id", &self.invite_id)
            .field("endpoint", &self.endpoint)
            .field_with("code", |f| f.write_str("<redacted>"))
            .field_with("pair_uri", |f| f.write_str("<redacted>"))
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WsClientMsg {
    Subscribe { targets: Vec<SubscribeTarget> },
    Unsubscribe { thread_ids: Vec<String> },
    WatchSession {
        provider: Provider,
        session_id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        supports_delta: bool,
    },
    UnwatchSession { provider: Provider, session_id: String },
    CreateThread {
        command_id: String, provider: Provider,
        #[serde(default, skip_serializing_if = "Option::is_none")] cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] resume_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] continue_from: Option<ContinueFrom>,
        #[serde(default, skip_serializing_if = "is_false")] create_worktree: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")] settings: Option<ProviderSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")] initial_prompt: Option<String>,
    },
    CloseThread { command_id: String, thread_id: String },
    // A separate operation keeps older servers from silently ignoring the condition.
    CloseEmptyThread { command_id: String, thread_id: String, epoch: String },
    SendTurn {
        command_id: String, thread_id: String, prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] settings: Option<ProviderSettings>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] attachments: Vec<AttachmentRef>,
    },
    SteerTurn {
        command_id: String, thread_id: String, expected_turn_id: String, prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] attachments: Vec<AttachmentRef>,
    },
    InterruptTurn { command_id: String, thread_id: String, #[serde(default, skip_serializing_if = "Option::is_none")] turn_id: Option<String> },
    ResolveApproval { command_id: String, approval_id: String, resolution: ApprovalResolution },
    UpdateSettings { command_id: String, thread_id: String, settings: ProviderSettings },
    Ping { ts: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WsServerMsg {
    Hello {
        v: u32, epoch: String, capabilities: Vec<ProviderCapabilities>,
        cook_order: Vec<CookOrderProjection>, threads: Vec<HarnessThreadSummary>,
    },
    Snapshot { snapshot: ThreadSnapshot },
    Event { event: HarnessEvent },
    HistoryExpired { thread_id: String, epoch: String, earliest_seq: u64 },
    CommandAck {
        command_id: String, ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] turn_id: Option<String>,
    },
    CookOrderUpdated { cook_order: Vec<CookOrderProjection> },
    /// A shared chat was opened, closed or changed its state. A phone loads the list again. Older ones pass over it.
    ThreadsChanged,
    SessionSnapshot { transcript: RemoteSessionTranscript },
    SessionDelta { delta: RemoteSessionDelta },
    MobileAlert { alert: MobileAlert },
    Pong { ts: u64 },
    Error { #[serde(default, skip_serializing_if = "Option::is_none")] thread_id: Option<String>, code: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MobileAlertTarget {
    Thread {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] thread_epoch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] approval_id: Option<String>,
    },
    Inbox,
    Quotas,
    Bots {
        #[serde(default, skip_serializing_if = "Option::is_none")] bot_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] needs_you_id: Option<String>,
    },
}

wire! {
    #[derive(Eq)] pub struct AlertCursor { pub stream_id: String, pub seq: u64, }
    #[derive(Eq)]
    pub struct MobileAlert {
        pub stream_id: String, pub seq: u64, pub id: String, pub created_at_ms: i64,
        pub category: MobileAlertCategory, pub provider: Option<Provider>,
        pub title: String, pub body: String, pub target: MobileAlertTarget,
        /// Optional desktop archive identity. Older phones continue to handle this as an inbox alert.
        #[serde(default, skip_serializing_if = "Option::is_none")] pub session_id: Option<String>,
        /// Thread sequence of ApprovalOpened, independent of the alert stream sequence.
        pub approval_opened_seq: Option<u64>,
    }
    #[derive(Eq, Default)] pub struct RemoteQuotasQuery { pub lang: Option<String>, pub range: Option<String>, }
    #[derive(Eq, Default)] pub struct RemoteRefreshQuotasReq { pub account_id: Option<String>, pub lang: Option<String>, pub range: Option<String>, }
    #[derive(Eq)] pub struct RemoteStart5hReq { pub account_id: String, pub window_id: Option<String>, pub lang: Option<String>, pub range: Option<String>, }
    #[derive(Eq)] pub struct RemoteActivateAccountReq { pub provider: Provider, pub account_id: String, }
    #[derive(Eq)] pub struct RemoteToggleNotificationsReq { pub enabled: bool, }
    pub struct RemoteActionReply { pub ok: bool, pub message: Option<String>, pub quotas: Option<RemoteQuotas>, }
    pub struct RemoteDashboardSummary {
        pub total_accounts: usize, pub total_banked_resets: usize,
        pub expiring_banked_resets_72h: usize, pub expiring_banked_resets_7d: usize,
        pub upcoming_renewals_7d: usize, pub ending_subscriptions_7d: usize, pub ending_subscriptions_14d: usize,
        pub total_remaining_tokens: u64, pub total_banked_tokens: u64, pub total_available_tokens: u64,
        pub total_remaining_weekly_value_usd: f64, pub total_available_value_usd: f64,
        pub monthly_cost_krw: f64, pub monthly_cost_usd: f64,
    }
    pub struct RemoteBurnRecommendation {
        pub rank: usize, pub account_id: String, pub provider: Provider, pub provider_name: String,
        pub label: String, pub tier_label: String, pub score: f64, pub urgency: String,
        pub headline: String, pub action_tip: String, #[serde(default)] pub reasons: Vec<String>,
        pub session_remaining: Option<f64>, pub session_5h_mode: Option<String>, pub weekly_remaining: Option<f64>,
        pub remaining_weekly_tokens: Option<u64>, pub total_available_tokens: Option<u64>,
        pub remaining_weekly_value_usd: Option<f64>, pub total_available_value_usd: Option<f64>,
        pub banked_count: usize, pub earliest_banked_expiry_hours: Option<f64>,
        pub renewal_days_left: Option<i64>, pub auto_renew: bool,
        pub subscription_cutoff_risk: bool, pub surviving_banked_count: usize,
        #[serde(default)] pub protected_pct: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub eligible_remaining_pct: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub policy_note: Option<String>,
    }
    pub struct RemoteQuotaWindow {
        pub id: String, pub label: String, pub remaining_percent: Option<f64>,
        pub used_percent: Option<f64>, pub window_seconds: Option<u64>, pub resets_at: Option<String>,
    }
    pub struct RemoteBankedReset {
        pub id: String, pub label: String, pub expires_at: Option<String>, pub effective_expires_at: Option<String>,
        #[serde(default)] pub cutoff_by_subscription: bool, pub survival_policy: Option<String>,
        pub usable_now: Option<bool>, pub use_requires_limit: Option<bool>,
    }
    #[derive(Eq)] pub struct RemoteDailyTokenBucket { pub date: String, pub tokens: u64, }
    pub struct RemoteBurnPace {
        pub avg_daily_tokens: u64, pub required_daily_tokens: u64, pub projected_waste_tokens: u64,
        pub projected_days_to_empty: Option<f64>, pub status: String,
        #[serde(default)] pub daily_history: Vec<RemoteDailyTokenBucket>,
    }
    pub struct RemoteBurnPlan {
        pub deadline_at: Option<String>, pub must_burn_usd: f64, pub must_burn_tokens: u64,
        pub firm_usd: f64, pub conditional_usd: f64, pub banked_included: usize, pub pressure_usd_per_day: f64,
    }
    pub struct RemoteTokenEstimate {
        pub tier_label: String, pub effective_monthly_usd: f64, pub weekly_capacity_tokens: u64,
        pub remaining_weekly_tokens: Option<u64>, pub banked_reset_tokens: u64, pub total_available_tokens: Option<u64>,
        pub remaining_weekly_value_usd: Option<f64>, pub banked_reset_value_usd: f64,
        pub total_available_value_usd: Option<f64>, pub daily_burn_target_usd: Option<f64>,
        pub actual_7d_tokens: Option<u64>, pub burn_pace: Option<RemoteBurnPace>, pub burn_plan: Option<RemoteBurnPlan>,
    }
    pub struct RemoteAccountCard {
        pub id: String, pub provider: Provider, pub provider_name: String, pub label: String,
        pub plan: Option<String>, pub tier_label: String, pub has_credentials: bool,
        pub is_active_local: bool, pub enabled: bool, pub burn_score: f64,
        #[serde(default)] pub burn_reasons: Vec<String>, pub auto_renew: bool,
        pub monthly_cost: Option<f64>, pub currency: Option<String>,
        pub next_renewal_iso: Option<String>, pub renewal_days_left: Option<i64>,
        pub extra_credits_balance: Option<f64>, #[serde(default)] pub extra_credits_is_prepaid: bool,
        pub manual_promo_credits_usd: Option<f64>, pub manual_promo_credits_expires_at: Option<String>,
        #[serde(default)] pub windows: Vec<RemoteQuotaWindow>, pub session_5h_mode: Option<String>,
        #[serde(default)] pub startable_window_ids: Vec<String>,
        #[serde(default)] pub banked_resets: Vec<RemoteBankedReset>, pub token_estimate: RemoteTokenEstimate,
        pub last_synced_at: Option<String>, #[serde(default)] pub sync_failed: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub perks: Vec<RemotePerk>,
    }
    /// Read-only, identity-free subscription perk projection for remote clients.
    pub struct RemotePerk {
        pub id: String, pub title: String, pub summary: String, pub availability: String,
        #[serde(default)] pub resets_monthly: bool, #[serde(default)] pub requires_claim: bool,
        #[serde(default)] pub claimed: bool, pub estimated_monthly_usd: Option<f64>,
    }
    pub struct RemoteTimelineEvent {
        pub id: String, pub kind: String, pub at: String, pub nominal_at: Option<String>,
        pub days_from_now: f64, pub provider: Option<Provider>, pub account_id: Option<String>,
        pub account_label: String, pub title: String, pub detail: String, pub urgent: bool,
        pub value_usd: Option<f64>, pub tokens: Option<u64>, pub remaining_percent: Option<f64>,
        pub policy_tag: Option<String>, pub policy_note: Option<String>,
    }
    pub struct RemoteChartBucket { pub key: String, pub label: String, pub tokens: u64, pub api_usd: f64, pub granularity: String, }
    pub struct RemoteAccountEfficiency {
        pub account_id: String, pub label: String, pub provider: Provider, pub provider_name: String,
        pub tier_label: String, pub monthly_subscription_usd: f64, pub period_subscription_usd: f64,
        pub utilization_pct: Option<f64>, pub utilized_usd: f64, pub idle_usd: f64, pub status: String,
        pub tracked_days: u32, pub active_days: u32, pub full_burn_weeks: u32, pub is_estimated: bool,
    }
    pub struct RemoteProviderSpend {
        pub provider: Provider, pub provider_name: String, pub tokens: u64, pub local_tokens: u64,
        pub api_usd: f64, pub monthly_subscription_usd: f64, pub period_subscription_usd: f64,
        pub utilization_pct: Option<f64>, pub utilized_usd: f64, pub idle_usd: f64, pub active_days: u32,
        pub status: String, pub roi_multiplier: Option<f64>, pub sessions: usize, pub fast_tokens: u64,
    }
    pub struct RemoteModelSpend { pub model: String, pub provider: Provider, pub speed_tier: Option<String>, pub tokens: u64, pub api_usd: f64, }
    pub struct RemoteProjectSpend { pub project: String, pub provider: Provider, pub tokens: u64, pub api_usd: f64, pub sessions: usize, }
    pub struct RemoteUsageAnalytics {
        pub range: String, pub billed_months: f64, pub monthly_subscription_usd: f64, pub period_subscription_usd: f64,
        pub overall_utilization_pct: Option<f64>, pub total_utilized_usd: Option<f64>, pub total_idle_usd: Option<f64>,
        pub api_equivalent_usd_30d: f64, pub roi_multiplier: Option<f64>, pub total_tokens_30d: u64,
        pub total_sessions_30d: usize, pub archive_since: Option<String>, pub archive_days: Option<u32>,
        #[serde(default)] pub chart_buckets: Vec<RemoteChartBucket>,
        #[serde(default)] pub by_account: Vec<RemoteAccountEfficiency>,
        #[serde(default)] pub by_provider: Vec<RemoteProviderSpend>,
        #[serde(default)] pub top_models: Vec<RemoteModelSpend>,
        #[serde(default)] pub top_projects: Vec<RemoteProjectSpend>,
    }
    pub struct RemoteAutoRedeemStatus {
        pub armed_count: usize, pub keep_awake_active: bool,
        pub next_credit_label: Option<String>, pub next_account_label: Option<String>, pub next_provider: Option<Provider>,
        pub next_expires_at: Option<String>, pub next_trigger_at: Option<String>,
        pub next_usable_now: bool, pub next_has_usage: bool, pub next_skip_reason: Option<String>,
        pub last_attempt_at: Option<String>, pub last_attempt_outcome: Option<String>, pub last_attempt_error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_provider: Option<Provider>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_account_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_credit_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_detail: Option<String>,
    }
    pub struct RemoteProtectedCapacity {
        pub provider: Provider, pub protected_pct: f64,
        pub protected_until: Option<String>, pub note: Option<String>,
    }
    pub struct RemoteRelaySection {
        pub id: String, pub title: String, pub kind: String, pub content: String,
        pub included: bool, #[serde(default)] pub redacted_count: usize,
    }
    #[derive(Eq)]
    pub struct RemoteRelayPreviewReq {
        pub source_thread_id: Option<String>, pub source_provider: Option<Provider>,
        pub source_session_id: Option<String>, pub target_provider: Option<Provider>,
    }
    pub struct RemoteRelayPreview {
        pub source_provider: Provider, pub source_label: String,
        pub source_thread_id: Option<String>, pub source_session_id: Option<String>,
        pub cwd: Option<String>, pub git_branch: Option<String>, pub git_revision: Option<String>,
        #[serde(default)] pub changed_files: Vec<String>,
        pub recommended_target: Provider, #[serde(default)] pub target_candidates: Vec<Provider>,
        pub reason: String, #[serde(default)] pub sections: Vec<RemoteRelaySection>,
        pub suggested_prompt: String, #[serde(default)] pub total_redactions: usize,
        #[serde(default)] pub preserve_remote_shared: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub preview_id: Option<String>,
    }
    #[derive(Eq)]
    pub struct RemoteRelayExecuteReq {
        pub source_thread_id: Option<String>, pub source_provider: Option<Provider>,
        pub source_session_id: Option<String>, pub target_provider: Provider,
        pub cwd: Option<String>, #[serde(default)] pub included_section_ids: Vec<String>,
        pub custom_prompt: Option<String>, #[serde(default)] pub create_worktree: bool,
        pub preserve_remote_shared: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub preview_id: Option<String>,
    }
    #[derive(Eq)]
    pub struct RemoteRelayExecuteReply {
        pub ok: bool, pub thread_id: Option<String>, pub target_provider: Provider, pub message: Option<String>,
    }
    #[derive(Eq)]
    pub struct ThreadRecoveryWorkspace {
        pub git_branch: Option<String>,
        pub git_revision: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub git_status_short: Vec<String>,
        pub git_diff_stat: Option<String>,
        #[serde(default)] pub dirty_files: u32,
    }
    #[derive(Eq)]
    pub struct ThreadRecoveryContext {
        pub thread_id: String,
        pub provider: Provider,
        pub reason: String,
        pub interrupted_at: String,
        pub last_prompt_preview: Option<String>,
        pub last_turn_id: Option<String>,
        pub native_resume_id: Option<String>,
        pub cwd: Option<String>,
        pub workspace: Option<ThreadRecoveryWorkspace>,
        pub suggested_resume_prompt: String,
        #[serde(default)] pub stale_approvals_cleared: bool,
        #[serde(default)] pub can_resume_native: bool,
    }
    #[derive(Eq)]
    pub struct ThreadRecoverReq {
        pub prompt: Option<String>,
        #[serde(default)] pub command_id: String,
    }
    #[derive(Eq)]
    pub struct ThreadRecoverReply {
        pub ok: bool,
        pub thread_id: String,
        pub turn_id: Option<String>,
        pub message: Option<String>,
    }
    pub struct RemoteQuotas {
        pub generated_at: String, pub range: String, pub notifications_enabled: bool, pub auto_start_5h_enabled: bool,
        pub monthly_utilization_pct: Option<f64>, pub monthly_utilized_usd: Option<f64>,
        pub summary: RemoteDashboardSummary,
        #[serde(default)] pub recommendations: Vec<RemoteBurnRecommendation>,
        #[serde(default)] pub accounts: Vec<RemoteAccountCard>,
        #[serde(default)] pub timeline: Vec<RemoteTimelineEvent>,
        pub analytics: Option<RemoteUsageAnalytics>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub auto_redeem_status: Option<RemoteAutoRedeemStatus>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] pub protected_capacity: Vec<RemoteProtectedCapacity>,
    }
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
#[derive(Clone)]
pub struct OrderedThreadState {
    pub snapshot: ThreadSnapshot,
    gap_buffer: BTreeMap<u64, HarnessEvent>,
    item_index: ItemIndex,
}

impl std::fmt::Debug for OrderedThreadState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderedThreadState")
            .field("snapshot", &self.snapshot)
            .field_with("gap_buffer_seqs", |f| {
                f.debug_list().entries(self.gap_buffer.keys()).finish()
            })
            .finish()
    }
}

impl RemoteSessionTranscript {
    /// Computes an incremental delta from `self` to `next`, returning `None` when no prefix
    /// (with optional rolling-window front eviction) can be reused.
    #[optimize(speed)]
    pub fn diff_to(&self, next: &RemoteSessionTranscript) -> Option<RemoteSessionDelta> {
        if self.id != next.id || self.provider != next.provider {
            return None;
        }
        let k0 = self.items.iter().zip(&next.items).take_while(|(a, b)| a == b).count();
        let (mut best_drop, mut best_keep) = (0usize, k0);
        if k0 < next.items.len() && !next.items.is_empty() {
            let first = &next.items[0];
            let next_rest = &next.items[1..];
            let mut offset = 1usize;
            let mut remaining = self.items.get(1..).unwrap_or_default();
            while remaining.len() > best_keep
                && let Some((skipped, tail)) = remaining.split_once(|item| item == first)
            {
                let d = offset + skipped.len();
                // Including `first` at `self.items[d]`, at most `1 + tail.len()` items remain.
                if tail.len() < best_keep {
                    break;
                }
                let kd = 1 + tail.iter().zip(next_rest).take_while(|(a, b)| a == b).count();
                if kd > best_keep {
                    best_drop = d;
                    best_keep = kd;
                }
                offset = d + 1;
                remaining = tail;
            }
        }
        if best_keep == 0 {
            return None;
        }
        Some(RemoteSessionDelta {
            id: next.id.clone(),
            provider: next.provider,
            title: next.title.clone(),
            cwd: next.cwd.clone(),
            project: next.project.clone(),
            cli_resumable: next.cli_resumable,
            status: next.status.clone(),
            turn_completed: next.turn_completed,
            active_run: next.active_run,
            live_activity: next.live_activity.clone(),
            updated_at: next.updated_at.clone(),
            revision: next.revision,
            latest_plan: next.latest_plan.clone(),
            base_revision: self.revision,
            base_item_count: self.items.len(),
            drop_prefix: best_drop,
            keep_len: best_keep,
            items: next.items[best_keep..].to_vec(),
        })
    }

    /// The slice of `self.items` that `delta` retains, or `None` when it targets another baseline.
    fn delta_keep_range(&self, delta: &RemoteSessionDelta) -> Option<std::ops::Range<usize>> {
        if self.id != delta.id
            || self.provider != delta.provider
            || self.revision != delta.base_revision
            || self.items.len() != delta.base_item_count
        {
            return None;
        }
        let end = delta.drop_prefix.checked_add(delta.keep_len)?;
        (end <= self.items.len()).then_some(delta.drop_prefix..end)
    }

    /// Whether `delta` can be applied onto `self`.
    pub fn accepts_delta(&self, delta: &RemoteSessionDelta) -> bool {
        self.delta_keep_range(delta).is_some()
    }

    /// Applies `delta` without cloning retained items. Returns whether the transcript changed, or
    /// `None` (leaving `self` untouched) when `delta` targets another baseline.
    #[optimize(speed)]
    pub fn apply_delta_in_place(&mut self, delta: RemoteSessionDelta) -> Option<bool> {
        let keep = self.delta_keep_range(&delta)?;
        let unchanged = self.revision == delta.revision
            && self.title == delta.title
            && self.cwd == delta.cwd
            && self.project == delta.project
            && self.cli_resumable == delta.cli_resumable
            && self.status == delta.status
            && self.turn_completed == delta.turn_completed
            && self.active_run == delta.active_run
            && self.live_activity == delta.live_activity
            && self.updated_at == delta.updated_at
            && self.latest_plan == delta.latest_plan
            && keep.len() + delta.items.len() == self.items.len()
            && self.items[keep.clone()] == self.items[..keep.len()]
            && self.items[keep.len()..] == delta.items[..];
        self.items.truncate(keep.end);
        self.items.drain(..keep.start);
        self.items.extend(delta.items);
        self.title = delta.title;
        self.cwd = delta.cwd;
        self.project = delta.project;
        self.cli_resumable = delta.cli_resumable;
        self.status = delta.status;
        self.turn_completed = delta.turn_completed;
        self.active_run = delta.active_run;
        self.live_activity = delta.live_activity;
        self.updated_at = delta.updated_at;
        self.revision = delta.revision;
        self.latest_plan = delta.latest_plan;
        Some(!unchanged)
    }

    /// Applies `delta` onto `self`, verifying exact base revision, item count, and slice bounds.
    #[optimize(speed)]
    pub fn apply_delta(&self, delta: &RemoteSessionDelta) -> Option<RemoteSessionTranscript> {
        let keep = self.delta_keep_range(delta)?;
        let mut items = Vec::with_capacity(delta.keep_len + delta.items.len());
        items.extend_from_slice(&self.items[keep]);
        items.extend(delta.items.iter().cloned());
        Some(RemoteSessionTranscript {
            id: delta.id.clone(),
            provider: delta.provider,
            title: delta.title.clone(),
            cwd: delta.cwd.clone(),
            project: delta.project.clone(),
            cli_resumable: delta.cli_resumable,
            status: delta.status.clone(),
            turn_completed: delta.turn_completed,
            active_run: delta.active_run,
            live_activity: delta.live_activity.clone(),
            updated_at: delta.updated_at.clone(),
            revision: delta.revision,
            latest_plan: delta.latest_plan.clone(),
            items,
        })
    }
}

impl OrderedThreadState {
    pub fn from_snapshot(snapshot: ThreadSnapshot) -> Self {
        Self { snapshot, gap_buffer: BTreeMap::new(), item_index: ItemIndex::default() }
    }

    pub fn replace_snapshot(&mut self, snapshot: ThreadSnapshot) {
        *self = Self::from_snapshot(snapshot);
    }

    /// Refresh the same cursor without dropping events waiting behind a gap.
    pub fn refresh_snapshot(&mut self, snapshot: ThreadSnapshot) {
        if self.snapshot.thread.thread_id != snapshot.thread.thread_id || self.epoch() != snapshot.epoch || self.last_seq() != snapshot.seq {
            return self.replace_snapshot(snapshot);
        }
        self.snapshot = snapshot;
        self.item_index = ItemIndex::default();
    }

    pub fn last_seq(&self) -> u64 { self.snapshot.seq }
    pub fn account_switched(&self) -> bool { self.snapshot.account_switched }
    pub fn epoch(&self) -> &str { &self.snapshot.epoch }
    pub fn buffered_gap_len(&self) -> usize { self.gap_buffer.len() }

    #[optimize(speed)]
    pub fn apply_event(&mut self, event: HarnessEvent) -> ApplyOutcome {
        if event.thread_id != self.snapshot.thread.thread_id {
            return ApplyOutcome::DuplicateIgnored;
        }
        if event.epoch != self.snapshot.epoch {
            self.gap_buffer.clear();
            return ApplyOutcome::NeedsResync;
        }
        if event.seq <= self.snapshot.seq {
            return ApplyOutcome::DuplicateIgnored;
        }
        let expected = self.snapshot.seq.saturating_add(1);
        if event.seq > expected {
            if self.gap_buffer.len() >= MAX_GAP_BUFFER && !self.gap_buffer.contains_key(&event.seq) {
                self.gap_buffer.clear();
                return ApplyOutcome::NeedsResync;
            }
            return match self.gap_buffer.entry(event.seq) {
                Entry::Occupied(_) => ApplyOutcome::DuplicateIgnored,
                Entry::Vacant(slot) => {
                    slot.insert(event);
                    ApplyOutcome::BufferedOutOfOrder
                }
            };
        }
        self.apply_contiguous(event);
        let mut applied = 1;
        while !self.gap_buffer.is_empty() {
            let next_seq = self.snapshot.seq.saturating_add(1);
            if self.gap_buffer.first_key_value().map(|(&k, _)| k) != Some(next_seq) {
                break;
            }
            if let Some((_, next)) = self.gap_buffer.pop_first() {
                self.apply_contiguous(next);
                applied += 1;
            }
        }
        ApplyOutcome::Applied(applied)
    }

    /// [`Self::apply_event`] for an event the caller keeps, such as one in a replay ring.
    /// A contiguous delta to a known item is merged without cloning the event.
    #[optimize(speed)]
    pub fn apply_event_ref(&mut self, event: &HarnessEvent) -> ApplyOutcome {
        use HarnessEventPayload as P;
        let snap = &mut self.snapshot;
        if let P::TextDelta { item_id, delta } | P::ReasoningDelta { item_id, delta }
            | P::CommandOutputDelta { item_id, delta } = &event.payload
            && self.gap_buffer.is_empty()
            && snap.seq.checked_add(1) == Some(event.seq)
            && event.thread_id == snap.thread.thread_id
            && event.epoch == snap.epoch
            && let Some(item) = self.item_index.find(&mut snap.items, item_id)
        {
            item.text.push_str(delta);
            item.timestamp.clone_from(&event.timestamp);
            snap.seq = event.seq;
            snap.thread.last_seq = event.seq;
            snap.thread.updated_at.clone_from(&event.timestamp);
            return ApplyOutcome::Applied(1);
        }
        self.apply_event(event.clone())
    }

    #[optimize(speed)]
    fn apply_contiguous(&mut self, event: HarnessEvent) {
        use HarnessEventPayload as P;
        let HarnessEvent { seq, turn_id, timestamp, payload, .. } = event;
        let snap = &mut self.snapshot;
        let thread = &mut snap.thread;
        snap.seq = seq;
        thread.last_seq = seq;
        thread.updated_at.clone_from(&timestamp);
        match payload {
            P::ThreadUpdated { thread: next } => {
                if next.provider != thread.provider {
                    // These describe the CLI that had the chat before.
                    snap.account_switched = false;
                    snap.token_usage = None;
                    snap.rate_limit = None;
                    snap.latest_plan.clear();
                    snap.latest_diff = None;
                }
                *thread = next;
                thread.last_seq = seq;
            }
            P::TurnStarted { turn_id, model } => {
                snap.account_switched = false;
                snap.latest_diff = None;
                snap.latest_plan.clear();
                thread.status = ThreadRunStatus::Running;
                thread.active_turn_id = Some(turn_id);
                thread.last_error = None;
                thread.interrupted_reason = None;
                if model.is_some() {
                    thread.model = model;
                }
            }
            P::TurnCompleted { turn_id, status, error } => {
                let superseded = thread.active_turn_id.as_ref().is_some_and(|id| *id != turn_id);
                // Work no turn claimed ends with the running turn, but not on a late completion of an older one.
                let ends = |id: Option<&str>| id.map_or(!superseded, |id| id == turn_id);
                snap.pending_approvals.retain(|a| !ends(a.turn_id.as_deref()));
                thread.pending_approval_count = snap.pending_approvals.len();
                let failed = status == "failed";
                let terminal = if failed || status == "interrupted" { status.as_str() } else { "completed" };
                for item in &mut snap.items {
                    if ends(item.turn_id.as_deref()) {
                        if item.status.as_deref().is_some_and(is_in_progress) {
                            item.status = Some(terminal.into());
                        }
                        for step in &mut item.plan_steps {
                            if is_in_progress(&step.status) {
                                step.status = terminal.into();
                            }
                        }
                    }
                }
                if superseded {
                    if snap.pending_approvals.is_empty() && thread.status == ThreadRunStatus::NeedsApproval {
                        thread.status = ThreadRunStatus::Running;
                    }
                    return;
                }
                for step in &mut snap.latest_plan {
                    if is_in_progress(&step.status) {
                        step.status = terminal.into();
                    }
                }
                thread.active_turn_id = None;
                thread.status = if failed {
                    ThreadRunStatus::Error
                } else if !snap.pending_approvals.is_empty() {
                    ThreadRunStatus::NeedsApproval
                } else {
                    ThreadRunStatus::Idle
                };
                if terminal == "completed" {
                    thread.last_completed_seq = Some(seq);
                    thread.last_completed_turn_id = Some(turn_id);
                    if thread.settings.api_credit_account_id().is_none() {
                        thread.native_synced_at = Some(timestamp);
                        thread.native_synced_message_count = None;
                    }
                }
                if error.as_deref() == Some("transport_closed") {
                    thread.interrupted_reason = Some("transport_closed".into());
                }
                thread.last_error = error;
            }
            P::ItemUpserted { item } => self.item_index.upsert(&mut snap.items, item),
            P::TextDelta { item_id, delta } => append_delta(
                &mut self.item_index, &mut snap.items, item_id, delta, turn_id, timestamp,
                (ChatRole::Assistant, ChatItemKind::Message, None, None),
            ),
            P::ReasoningDelta { item_id, delta } => append_delta(
                &mut self.item_index, &mut snap.items, item_id, delta, turn_id, timestamp,
                (ChatRole::Assistant, ChatItemKind::Reasoning, Some("Thinking"), None),
            ),
            P::CommandOutputDelta { item_id, delta } => append_delta(
                &mut self.item_index, &mut snap.items, item_id, delta, turn_id, timestamp,
                (ChatRole::Tool, ChatItemKind::Command, Some("Command"), Some("shell")),
            ),
            P::PlanUpdated { explanation, steps } => {
                snap.latest_plan.clone_from(&steps);
                let id = format!("plan:{}", turn_id.as_deref().unwrap_or("current"));
                let mut item = new_item(id, turn_id, ChatRole::Assistant, ChatItemKind::Plan, explanation.unwrap_or_default(), timestamp);
                item.title = Some("Plan".into());
                item.plan_steps = steps;
                self.item_index.upsert(&mut snap.items, item);
            }
            P::DiffUpdated { diff } => snap.latest_diff = Some(diff),
            P::TokenUsageUpdated { usage } => snap.token_usage = Some(usage),
            P::RateLimitUpdated { rate_limit } => {
                // Until the next turn, late readings still belong to the outgoing login.
                if rate_limit.status == "account_switched" { snap.account_switched = true; }
                snap.rate_limit = (!snap.account_switched).then_some(rate_limit);
            }
            P::ApprovalOpened { approval } => {
                if !snap.pending_approvals.iter().any(|a| a.approval_id == approval.approval_id) {
                    snap.pending_approvals.push(approval);
                }
                thread.pending_approval_count = snap.pending_approvals.len();
                thread.status = ThreadRunStatus::NeedsApproval;
            }
            P::ApprovalResolved { approval_id, .. } => {
                snap.pending_approvals.retain(|a| a.approval_id != approval_id);
                thread.pending_approval_count = snap.pending_approvals.len();
                if snap.pending_approvals.is_empty() && thread.status == ThreadRunStatus::NeedsApproval {
                    thread.status =
                        if thread.active_turn_id.is_some() { ThreadRunStatus::Running } else { ThreadRunStatus::Idle };
                }
            }
            P::Error { code, message } => {
                thread.last_error = Some(format!("{code}: {message}"));
                let mut item = new_item(format!("err:{seq}"), turn_id, ChatRole::System, ChatItemKind::Error, message, timestamp);
                item.title = Some(code);
                item.status = Some("failed".into());
                snap.items.push(item);
            }
        }
    }
}

fn new_item(id: String, turn_id: Option<String>, role: ChatRole, kind: ChatItemKind, text: String, timestamp: String) -> ChatItem {
    ChatItem {
        id, turn_id, role, kind, text, timestamp,
        title: None, status: Some("in_progress".into()), tool_name: None, command: None, cwd: None, diff: None,
        parent_tool_use_id: None, plan_steps: Vec::new(), metadata: Value::Null,
    }
}

/// Items only append or change in place between snapshots. Index the new suffix on
/// demand so restoring a long history doesn't scan every earlier row for each insert.
#[derive(Clone, Default)]
struct ItemIndex {
    positions: HashMap<String, usize>,
    indexed: usize,
}

impl ItemIndex {
    #[optimize(speed)]
    fn find<'a>(&mut self, items: &'a mut [ChatItem], id: &str) -> Option<&'a mut ChatItem> {
        if items.last().is_some_and(|i| i.id == id) { return items.last_mut(); }
        if items.len() < 256 { return items.iter_mut().rev().find(|i| i.id == id); }
        for (at, item) in items.iter().enumerate().skip(self.indexed) {
            self.positions.insert(item.id.clone(), at);
        }
        self.indexed = items.len();
        items.get_mut(*self.positions.get(id)?)
    }

    #[optimize(speed)]
    fn upsert(&mut self, items: &mut Vec<ChatItem>, item: ChatItem) {
        match self.find(items, &item.id) {
            Some(existing) => *existing = item,
            None => items.push(item),
        }
    }
}

type DeltaShape = (ChatRole, ChatItemKind, Option<&'static str>, Option<&'static str>);

#[optimize(speed)]
fn append_delta(index: &mut ItemIndex, items: &mut Vec<ChatItem>, id: String, delta: String, turn_id: Option<String>, timestamp: String, shape: DeltaShape) {
    if let Some(item) = index.find(items, &id) {
        item.text.push_str(&delta);
        item.timestamp = timestamp;
        return;
    }
    let (role, kind, title, tool) = shape;
    let mut item = new_item(id, turn_id, role, kind, delta, timestamp);
    item.title = title.map(Into::into);
    item.tool_name = tool.map(Into::into);
    items.push(item);
}

fn is_in_progress(status: &str) -> bool {
    status.eq_ignore_ascii_case("in_progress")
        || status.eq_ignore_ascii_case("inprogress")
        || status.eq_ignore_ascii_case("running")
        || status.eq_ignore_ascii_case("active")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{from_value, json, to_value};

    fn empty_snapshot(thread_id: &str, epoch: &str) -> ThreadSnapshot {
        ThreadSnapshot {
            thread: HarnessThreadSummary {
                thread_id: thread_id.into(), native_resume_id: None, provider: Provider::Codex,
                title: "Test".into(), cwd: Some("/tmp".into()), status: ThreadRunStatus::Idle,
                active_turn_id: None, settings: ProviderSettings::default_for(Provider::Codex),
                pending_approval_count: 0, epoch: epoch.into(), last_seq: 0, last_completed_seq: None, last_completed_turn_id: None,
                updated_at: "2026-12-05T00:00:00Z".into(), model: None, last_error: None,
                remote_shared: false, api_credit_route: None, parent_thread_id: None,
                interrupted_reason: None, native_synced_at: None, native_synced_message_count: None,
                detached_from_native: false, cli_sessions: vec![], checkout_root: None,
            },
            items: Vec::new(), pending_approvals: Vec::new(), latest_diff: None,
            latest_plan: Vec::new(), token_usage: None, rate_limit: None, account_switched: false,
            epoch: epoch.into(), seq: 0,
        }
    }

    fn delta_event(thread_id: &str, epoch: &str, seq: u64, delta: &str) -> HarnessEvent {
        HarnessEvent {
            v: PROTOCOL_VERSION, epoch: epoch.into(), seq, thread_id: thread_id.into(),
            provider: Provider::Codex, turn_id: Some("turn-1".into()), item_id: Some("item-1".into()),
            timestamp: "2026-12-05T00:00:01Z".into(),
            payload: HarnessEventPayload::TextDelta { item_id: "item-1".into(), delta: delta.into() },
        }
    }

    #[test]
    fn discovery_defaults_and_attachment_wire_format() {
        let cmd: SlashCommandInfo = from_value(json!({"name": "fork", "source": "builtin"})).unwrap();
        assert_eq!((cmd.trigger.as_str(), cmd.description.as_str()), ("/", ""));
        assert!(to_value(&cmd).unwrap().get("argument_hint").is_none());
        let file: WorkspaceFileEntry = from_value(json!({"path": "src/lib.rs"})).unwrap();
        assert!(!file.is_dir);
        let raw = json!({"path": "/tmp/fixture.png", "name": "fixture.png", "size": 31});
        let upload: AttachmentUploadResponse = from_value(raw.clone()).unwrap();
        assert_eq!(to_value(upload).unwrap(), raw);
    }

    #[test]
    fn older_side_requests_and_saved_capabilities_keep_their_defaults() {
        let fork: ThreadCommandRequest = from_value(json!({"command":"fork"})).unwrap();
        assert!(fork.command_id.is_none());
        assert_eq!(to_value(fork).unwrap(), json!({"command":"fork"}));
        let review = json!({"command":"review", "argument":"한글", "command_id":"retry"});
        assert_eq!(to_value(from_value::<ThreadCommandRequest>(review.clone()).unwrap()).unwrap(), review);
        let legacy: SideQuestionRequest = from_value(json!({"question":"왜?"})).unwrap();
        assert!(legacy.history.is_empty() && legacy.command_id.is_none());
        let request: SideQuestionRequest = from_value(json!({"question":"왜?", "command_id":"retry"})).unwrap();
        assert_eq!(request.command_id.as_deref(), Some("retry"));
        let mut cap: ProviderCapabilities = from_value(json!({
            "provider":"claude", "available":true, "surface":"claude_stream_json",
            "supports_streaming":true, "supports_steer":true, "supports_interrupt":true,
            "supports_approvals":true, "supports_live_settings":true, "observed_at":"2026-12-05T00:00:00Z"
        })).unwrap();
        assert!(!cap.models_stale && to_value(&cap).unwrap().get("models_stale").is_none());
        cap.models_stale = true;
        assert_eq!(to_value(cap).unwrap()["models_stale"], true);
    }

    #[test]
    fn turn_completion_gives_its_running_items_a_terminal_status() {
        use HarnessEventPayload as P;
        for (turn_status, expected) in [("completed", "completed"), ("failed", "failed"), ("interrupted", "interrupted")] {
            let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
            let mut seq = 0;
            let mut apply = |state: &mut OrderedThreadState, turn: &str, payload| {
                seq += 1;
                let mut ev = delta_event("t", "epoch", seq, "");
                ev.turn_id = Some(turn.into());
                ev.payload = payload;
                assert_eq!(state.apply_event(ev), ApplyOutcome::Applied(1));
            };
            let delta = |id: &str| P::TextDelta { item_id: id.into(), delta: "x".into() };
            apply(&mut state, "old", P::TurnStarted { turn_id: "old".into(), model: None });
            apply(&mut state, "old", delta("old-item"));
            apply(&mut state, "new", P::TurnStarted { turn_id: "new".into(), model: None });
            apply(&mut state, "new", delta("new-item"));
            for (id, st) in [("native", "inProgress"), ("done", "declined")] {
                let mut item = state.snapshot.items[1].clone();
                item.id = id.into();
                item.status = Some(st.into());
                apply(&mut state, "new", P::ItemUpserted { item });
            }
            apply(&mut state, "new", P::TurnCompleted { turn_id: "new".into(), status: turn_status.into(), error: None });
            let st = |id: &str| state.snapshot.items.iter().find(|i| i.id == id).unwrap().status.as_deref().unwrap();
            assert_eq!((st("new-item"), st("native"), st("done"), st("old-item")), (expected, expected, "declined", "in_progress"));
        }
    }

    #[test]
    fn late_completion_still_closes_its_own_items() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        let mut ev = delta_event("t", "epoch", 1, "partial");
        ev.turn_id = Some("old".into());
        state.apply_event(ev.clone());
        ev.seq = 2;
        ev.turn_id = Some("new".into());
        ev.payload = HarnessEventPayload::TurnStarted { turn_id: "new".into(), model: None };
        state.apply_event(ev.clone());
        ev.seq = 3;
        ev.payload = HarnessEventPayload::TurnCompleted { turn_id: "old".into(), status: "interrupted".into(), error: None };
        state.apply_event(ev);
        assert_eq!(state.snapshot.items[0].status.as_deref(), Some("interrupted"));
        assert_eq!(state.snapshot.thread.active_turn_id.as_deref(), Some("new"));
    }

    #[test]
    fn unclaimed_items_end_with_the_running_turn_but_not_with_an_older_one() {
        use HarnessEventPayload as P;
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        let mut seq = 0;
        let mut apply = |state: &mut OrderedThreadState, payload| {
            seq += 1;
            let mut ev = delta_event("t", "epoch", seq, "");
            (ev.turn_id, ev.payload) = (None, payload);
            assert_eq!(state.apply_event(ev), ApplyOutcome::Applied(1));
        };
        let orphan = |state: &OrderedThreadState| state.snapshot.items[0].status.clone().unwrap();
        apply(&mut state, P::TurnStarted { turn_id: "new".into(), model: None });
        apply(&mut state, P::CommandOutputDelta { item_id: "orphan".into(), delta: "x".into() });
        assert_eq!((state.snapshot.items[0].turn_id.as_deref(), orphan(&state).as_str()), (None, "in_progress"));
        apply(&mut state, P::TurnCompleted { turn_id: "old".into(), status: "interrupted".into(), error: None });
        assert_eq!(orphan(&state), "in_progress");
        apply(&mut state, P::TurnCompleted { turn_id: "new".into(), status: "failed".into(), error: Some("codex_system_error".into()) });
        assert_eq!((orphan(&state).as_str(), state.snapshot.thread.active_turn_id.as_deref()), ("failed", None));
    }

    /// Applies `payload` as the next event in order, with no turn on the event itself.
    fn apply_next(state: &mut OrderedThreadState, payload: HarnessEventPayload) {
        let mut ev = delta_event("t", "epoch", state.last_seq() + 1, "");
        (ev.turn_id, ev.payload) = (None, payload);
        assert_eq!(state.apply_event(ev), ApplyOutcome::Applied(1));
    }

    #[test]
    fn switching_accounts_drops_late_limits_without_ending_the_turn() {
        use HarnessEventPayload as P;
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        let limit = |status: &str| P::RateLimitUpdated { rate_limit: LiveRateLimit {
            status: status.into(), window_label: Some("seven_day".into()), utilization: None, resets_at: None,
        }};
        apply_next(&mut state, P::TurnStarted { turn_id: "old".into(), model: None });
        apply_next(&mut state, limit("rejected"));
        apply_next(&mut state, limit("account_switched"));
        let wire = serde_json::to_value(&state.snapshot).unwrap();
        assert_eq!(wire["account_switched"], true);
        assert!(wire.get("rate_limit").is_none());
        state = OrderedThreadState::from_snapshot(serde_json::from_value(wire).unwrap());
        apply_next(&mut state, limit("rejected"));
        assert_eq!(state.snapshot.thread.active_turn_id.as_deref(), Some("old"));
        apply_next(&mut state, P::TurnCompleted { turn_id: "old".into(), status: "failed".into(), error: Some("usage limit".into()) });
        assert!(state.account_switched() && state.snapshot.rate_limit.is_none());
        apply_next(&mut state, P::TurnStarted { turn_id: "new".into(), model: None });
        apply_next(&mut state, limit("allowed"));
        let wire = serde_json::to_value(&state.snapshot).unwrap();
        assert!(wire.get("account_switched").is_none());
        assert_eq!(wire["rate_limit"]["status"], "allowed");
    }

    #[test]
    fn long_restore_indexes_rows_once_and_refresh_preserves_buffered_deltas() {
        use HarnessEventPayload::ItemUpserted;
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        for n in 0..20_000 {
            let item = new_item(format!("item-{n}"), None, ChatRole::Assistant, ChatItemKind::Message, String::new(), String::new());
            apply_next(&mut state, ItemUpserted { item });
        }
        assert_eq!(state.item_index.positions.len(), 19_999);
        let mut item = state.snapshot.items[1].clone();
        item.text = "answer".into();
        apply_next(&mut state, ItemUpserted { item });
        assert_eq!(state.snapshot.items.len(), 20_000);
        let seq = state.last_seq();
        assert_eq!(state.apply_event(delta_event("t", "epoch", seq + 2, "2")), ApplyOutcome::BufferedOutOfOrder);
        let mut refreshed = state.snapshot.clone();
        refreshed.items.swap(1, 3);
        state.refresh_snapshot(refreshed);
        assert_eq!(state.apply_event_ref(&delta_event("t", "epoch", seq + 1, "1")), ApplyOutcome::Applied(2));
        assert_eq!(state.snapshot.items[3].text, "answer12");
        assert!(state.snapshot.items[1].text.is_empty());
        assert_eq!(state.apply_event(delta_event("t", "epoch", seq + 4, "old")), ApplyOutcome::BufferedOutOfOrder);
        state.refresh_snapshot(empty_snapshot("t", "restarted"));
        assert_eq!(state.buffered_gap_len(), 0);
        assert!(state.item_index.positions.is_empty());
    }

    fn start(state: &mut OrderedThreadState, turn: &str) {
        apply_next(state, HarnessEventPayload::TurnStarted { turn_id: turn.into(), model: None });
    }

    fn complete(state: &mut OrderedThreadState, turn: &str, status: &str) {
        apply_next(state, HarnessEventPayload::TurnCompleted { turn_id: turn.into(), status: status.into(), error: None });
    }

    #[test]
    fn only_a_successful_current_turn_advances_the_completion_identity() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        start(&mut state, "a");
        complete(&mut state, "a", "completed");
        let seq = state.snapshot.thread.last_completed_seq;
        assert_eq!(state.snapshot.thread.last_completed_turn_id.as_deref(), Some("a"));
        start(&mut state, "b");
        complete(&mut state, "b", "interrupted");
        start(&mut state, "c");
        complete(&mut state, "late", "completed");
        assert_eq!(state.snapshot.thread.last_completed_seq, seq);
        assert_eq!(state.snapshot.thread.last_completed_turn_id.as_deref(), Some("a"));
        complete(&mut state, "c", "completed");
        assert!(state.snapshot.thread.last_completed_seq > seq);
        assert_eq!(state.snapshot.thread.last_completed_turn_id.as_deref(), Some("c"));
    }

    fn open_approval(state: &mut OrderedThreadState, id: &str, turn: Option<&str>) {
        let approval: ApprovalRequest = from_value(json!({
            "approval_id": id, "thread_id": "t", "turn_id": turn, "provider": "codex",
            "kind": "permissions", "title": "Approve", "revision": 1, "created_at": ""
        })).unwrap();
        assert_eq!(approval.turn_id.as_deref(), turn);
        apply_next(state, HarnessEventPayload::ApprovalOpened { approval });
    }

    /// Open approvals, the count the summary reports, thread status and active turn.
    fn approval_state(state: &OrderedThreadState) -> (usize, usize, ThreadRunStatus, Option<&str>) {
        let t = &state.snapshot.thread;
        (state.snapshot.pending_approvals.len(), t.pending_approval_count, t.status, t.active_turn_id.as_deref())
    }

    #[test]
    fn unclaimed_approvals_end_with_the_running_turn_but_not_with_an_older_one() {
        for (turn_status, expected) in [
            ("completed", ThreadRunStatus::Idle), ("interrupted", ThreadRunStatus::Idle), ("failed", ThreadRunStatus::Error),
        ] {
            let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
            start(&mut state, "new");
            open_approval(&mut state, "orphan", None);
            complete(&mut state, "old", turn_status);
            assert_eq!(approval_state(&state), (1, 1, ThreadRunStatus::NeedsApproval, Some("new")));
            complete(&mut state, "new", turn_status);
            assert_eq!(approval_state(&state), (0, 0, expected, None));
        }
    }

    #[test]
    fn late_completion_that_ends_the_last_approval_returns_the_thread_to_running() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        start(&mut state, "old");
        open_approval(&mut state, "old-ap", Some("old"));
        start(&mut state, "new");
        open_approval(&mut state, "new-ap", Some("new"));
        apply_next(&mut state, HarnessEventPayload::ApprovalResolved { approval_id: "new-ap".into(), decision: "accept".into() });
        assert_eq!(approval_state(&state), (1, 1, ThreadRunStatus::NeedsApproval, Some("new")));
        complete(&mut state, "old", "completed");
        assert_eq!(approval_state(&state), (0, 0, ThreadRunStatus::Running, Some("new")));
    }

    #[test]
    fn unclaimed_approval_opened_between_turns_stays_open_until_a_later_turn_completes() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t", "epoch"));
        start(&mut state, "first");
        complete(&mut state, "first", "completed");
        open_approval(&mut state, "orphan", None);
        assert_eq!(approval_state(&state), (1, 1, ThreadRunStatus::NeedsApproval, None));
        start(&mut state, "second");
        let (open, count, _, active) = approval_state(&state);
        assert_eq!((open, count, active), (1, 1, Some("second")));
        complete(&mut state, "second", "completed");
        assert_eq!(approval_state(&state), (0, 0, ThreadRunStatus::Idle, None));
    }

    #[test]
    fn apply_event_ref_matches_apply_event() {
        use ApplyOutcome::{Applied, BufferedOutOfOrder, DuplicateIgnored, NeedsResync};
        use HarnessEventPayload as P;
        // Applies `ev` both ways, and requires the same outcome, snapshot and gap buffer length.
        fn both(owned: &mut OrderedThreadState, by_ref: &mut OrderedThreadState, ev: HarnessEvent) -> ApplyOutcome {
            let outcome = by_ref.apply_event_ref(&ev);
            assert_eq!(outcome, owned.apply_event(ev));
            assert_eq!(by_ref.snapshot, owned.snapshot);
            assert_eq!(by_ref.buffered_gap_len(), owned.buffered_gap_len());
            outcome
        }
        let event = |seq: u64, payload: P| HarnessEvent {
            timestamp: format!("2026-12-05T00:01:{seq:02}Z"), payload, ..delta_event("t1", "ep1", seq, "")
        };
        let text = |delta: &str| P::TextDelta { item_id: "m".into(), delta: delta.into() };
        let reasoning = |delta: &str| P::ReasoningDelta { item_id: "r".into(), delta: delta.into() };
        let output = |delta: &str| P::CommandOutputDelta { item_id: "c".into(), delta: delta.into() };

        let mut owned = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        let mut by_ref = owned.clone();
        for (ev, expected, buffered) in [
            // The first delta of each kind creates its item, the second one extends it.
            (event(1, text("a")), Applied(1), 0),
            (event(2, text("b")), Applied(1), 0),
            (event(3, reasoning("x")), Applied(1), 0),
            (event(4, reasoning("y")), Applied(1), 0),
            (event(5, output("1")), Applied(1), 0),
            (event(6, output("2")), Applied(1), 0),
            (event(6, output("duplicate")), DuplicateIgnored, 0),
            (event(9, text("e")), BufferedOutOfOrder, 1),
            (event(9, text("duplicate")), DuplicateIgnored, 1),
            (event(8, text("d")), BufferedOutOfOrder, 2),
            (event(7, text("c")), Applied(3), 0),
            (event(10, P::DiffUpdated { diff: "diff".into() }), Applied(1), 0),
            (HarnessEvent { thread_id: "other".into(), ..event(11, text("foreign")) }, DuplicateIgnored, 0),
            (event(13, text("lost")), BufferedOutOfOrder, 1),
            (HarnessEvent { epoch: "ep2".into(), ..event(11, text("stale")) }, NeedsResync, 0),
            (HarnessEvent { epoch: "ep2".into(), ..event(11, text("stale, no gap")) }, NeedsResync, 0),
            (event(11, text("f")), Applied(1), 0),
        ] {
            let seq = ev.seq;
            assert_eq!((both(&mut owned, &mut by_ref, ev), by_ref.buffered_gap_len()), (expected, buffered), "event {seq}");
        }
        let snap = &by_ref.snapshot;
        let items: Vec<_> = snap.items.iter().map(|i| (i.id.as_str(), i.kind, i.text.as_str(), i.timestamp.as_str())).collect();
        assert_eq!(items, [
            ("m", ChatItemKind::Message, "abcdef", "2026-12-05T00:01:11Z"),
            ("r", ChatItemKind::Reasoning, "xy", "2026-12-05T00:01:04Z"),
            ("c", ChatItemKind::Command, "12", "2026-12-05T00:01:06Z"),
        ]);
        assert_eq!((snap.seq, snap.thread.last_seq, snap.thread.updated_at.as_str()), (11, 11, "2026-12-05T00:01:11Z"));
        assert_eq!(snap.latest_diff.as_deref(), Some("diff"));

        // No event can follow the last sequence number, not even one that wrapped to 0.
        for state in [&mut owned, &mut by_ref] {
            state.snapshot.seq = u64::MAX;
        }
        for seq in [u64::MAX, 0] {
            assert_eq!(both(&mut owned, &mut by_ref, event(seq, text("late"))), DuplicateIgnored);
        }
        assert_eq!((by_ref.last_seq(), by_ref.snapshot.items[0].text.as_str()), (u64::MAX, "abcdef"));
    }

    #[test]
    fn ws_error_round_trips_with_or_without_a_thread() {
        let mut error = json!({"op": "error", "code": "thread_not_found", "message": "gone"});
        for thread_id in [None, Some("closed-thread")] {
            if let Some(id) = thread_id {
                error["thread_id"] = id.into();
            }
            let msg: WsServerMsg = from_value(error.clone()).unwrap();
            assert!(matches!(&msg, WsServerMsg::Error { thread_id: found, .. } if found.as_deref() == thread_id));
            assert_eq!(to_value(msg).unwrap(), error);
        }
    }

    #[test]
    fn recent_session_and_legacy_remote_status_wire_shapes() {
        let min: RemoteRecentSession = from_value(json!({"id": "s", "provider": "claude", "title": "Fix", "resume_id": "abc-1"})).unwrap();
        assert_eq!((min.provider, min.cwd, min.model, min.updated_at, min.cli_resumable), (Provider::Claude, None, None, None, true));
        let full = RemoteRecentSession {
            id: "s".into(), provider: Provider::Codex, title: "Fix".into(),
            cwd: Some("/work".into()), project: Some("work".into()), model: Some("m".into()),
            updated_at: Some("2026-12-05T00:00:00Z".into()), resume_id: "abc-1".into(),
            cli_resumable: true, message_count: 12, preview: Some("Last reply".into()),
            status: "active".into(), turn_completed: false, live_activity: Some("Running cargo test".into()), revision: 0,
        };
        let wire = to_value(&full).unwrap();
        assert_eq!(wire["provider"], "codex");
        assert_eq!(from_value::<RemoteRecentSession>(wire).unwrap(), full);

        let status: RemoteStatus = from_value(json!({"enabled": true, "listening": true, "port": 4748, "bind_address": "127.0.0.1"})).unwrap();
        assert_eq!((status.tunnel_mode, status.tunnel_url, status.cloudflared_installed), (None, None, false));
    }

    #[test]
    fn new_turn_clears_artifacts_and_survives_a_late_completion() {
        let mut snap = empty_snapshot("t", "epoch");
        snap.latest_diff = Some("old diff".into());
        snap.latest_plan.push(PlanStep { step: "old plan".into(), status: "done".into() });
        let approval = |id| from_value(json!({
            "approval_id": id, "thread_id": "t", "turn_id": id, "provider": "codex",
            "kind": "permissions", "title": "Approve", "revision": 1, "created_at": ""
        })).unwrap();
        snap.pending_approvals = vec![approval("old"), approval("new")];
        let mut state = OrderedThreadState::from_snapshot(snap);
        let mut ev = delta_event("t", "epoch", 1, "");
        ev.payload = HarnessEventPayload::TurnStarted { turn_id: "new".into(), model: None };
        state.apply_event(ev.clone());
        assert!(state.snapshot.latest_diff.is_none() && state.snapshot.latest_plan.is_empty());
        ev.seq = 2;
        ev.payload = HarnessEventPayload::TurnCompleted { turn_id: "old".into(), status: "failed".into(), error: Some("old failure".into()) };
        state.apply_event(ev);
        let t = &state.snapshot.thread;
        assert_eq!((t.active_turn_id.as_deref(), t.status, t.last_error.is_none(), t.pending_approval_count), (Some("new"), ThreadRunStatus::Running, true, 1));
        assert_eq!(state.snapshot.pending_approvals[0].approval_id, "new");
    }

    #[test]
    fn epoch_change_and_gap_buffer_overflow_trigger_resync() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        assert_eq!(state.apply_event(delta_event("t1", "ep1", 2, "world")), ApplyOutcome::BufferedOutOfOrder);
        assert_eq!(state.buffered_gap_len(), 1);
        assert_eq!(state.apply_event(delta_event("t1", "ep2", 1, "fresh")), ApplyOutcome::NeedsResync);
        assert_eq!(state.buffered_gap_len(), 0);

        for seq in 2..=(MAX_GAP_BUFFER as u64 + 1) {
            assert_eq!(state.apply_event(delta_event("t1", "ep1", seq, "x")), ApplyOutcome::BufferedOutOfOrder);
        }
        assert_eq!(state.apply_event(delta_event("t1", "ep1", MAX_GAP_BUFFER as u64 + 2, "y")), ApplyOutcome::NeedsResync);
        assert_eq!(state.buffered_gap_len(), 0);
    }

    #[test]
    fn korean_multibyte_chunks_and_authoritative_reconciliation() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        let chunks = ["안", "녕", "하", "세", "요 ", "🚀", " 노캡!"];
        for (i, c) in chunks.iter().enumerate() {
            assert_eq!(state.apply_event(delta_event("t1", "ep1", i as u64 + 1, c)), ApplyOutcome::Applied(1));
        }
        assert_eq!((state.snapshot.items.len(), state.snapshot.items[0].text.as_str()), (1, "안녕하세요 🚀 노캡!"));
        let mut item = new_item("item-1".into(), Some("turn-1".into()), ChatRole::Assistant, ChatItemKind::Message, "안녕하세요 🚀 노캡!".into(), "2026-12-05T00:00:02Z".into());
        item.status = Some("completed".into());
        let mut final_ev = delta_event("t1", "ep1", chunks.len() as u64 + 1, "");
        final_ev.timestamp = "2026-12-05T00:00:02Z".into();
        final_ev.payload = HarnessEventPayload::ItemUpserted { item };
        assert_eq!(state.apply_event(final_ev), ApplyOutcome::Applied(1));
        assert_eq!((state.snapshot.items.len(), state.snapshot.items[0].text.as_str(), state.snapshot.items[0].status.as_deref()), (1, "안녕하세요 🚀 노캡!", Some("completed")));
    }

    #[test]
    fn interrupted_reason_tracks_transport_closed_and_clears_on_turn_started() {
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        let mut ev = delta_event("t1", "ep1", 1, "");
        ev.payload = HarnessEventPayload::TurnStarted { turn_id: "turn-1".into(), model: None };
        state.apply_event(ev.clone());
        assert_eq!(state.snapshot.thread.interrupted_reason, None);

        ev.seq = 2;
        ev.payload = HarnessEventPayload::TurnCompleted {
            turn_id: "turn-1".into(),
            status: "failed".into(),
            error: Some("transport_closed".into()),
        };
        state.apply_event(ev.clone());
        assert_eq!(state.snapshot.thread.interrupted_reason.as_deref(), Some("transport_closed"));
        assert_eq!(state.snapshot.thread.active_turn_id, None);

        ev.seq = 3;
        ev.payload = HarnessEventPayload::TurnStarted { turn_id: "turn-2".into(), model: None };
        state.apply_event(ev);
        assert_eq!(state.snapshot.thread.interrupted_reason, None);
        assert_eq!(state.snapshot.thread.active_turn_id.as_deref(), Some("turn-2"));
    }

    #[test]
    fn recovery_wire_types_round_trip_and_summary_is_backwards_compatible() {
        let legacy: HarnessThreadSummary = from_value(json!({
            "thread_id": "t1", "provider": "codex", "title": "Legacy",
            "status": "idle", "settings": { "provider": "codex" },
            "epoch": "ep1", "last_seq": 0, "updated_at": "2026-12-05T00:00:00Z"
        })).unwrap();
        assert_eq!(legacy.interrupted_reason, None);
        assert!(to_value(&legacy).unwrap().get("interrupted_reason").is_none());

        let ctx = ThreadRecoveryContext {
            thread_id: "t1".into(),
            provider: Provider::Claude,
            reason: "interrupted_by_restart".into(),
            interrupted_at: "2026-12-05T00:00:00Z".into(),
            last_prompt_preview: Some("Finish refactor".into()),
            last_turn_id: Some("turn-1".into()),
            native_resume_id: Some("native-1".into()),
            cwd: Some("/work/demo".into()),
            workspace: Some(ThreadRecoveryWorkspace {
                git_branch: Some("main".into()),
                git_revision: Some("abcdef123456".into()),
                git_status_short: vec![" M src/lib.rs".into()],
                git_diff_stat: Some(" src/lib.rs | 2 +-".into()),
                dirty_files: 1,
            }),
            suggested_resume_prompt: "Continue".into(),
            stale_approvals_cleared: true,
            can_resume_native: true,
        };
        let wire = to_value(&ctx).unwrap();
        assert_eq!(from_value::<ThreadRecoveryContext>(wire).unwrap(), ctx);

        let req: ThreadRecoverReq = from_value(json!({"prompt": "go", "command_id": "cmd-1"})).unwrap();
        assert_eq!(req, ThreadRecoverReq { prompt: Some("go".into()), command_id: "cmd-1".into() });
        let reply = ThreadRecoverReply {
            ok: true,
            thread_id: "t1".into(),
            turn_id: Some("turn-2".into()),
            message: Some("started".into()),
        };
        assert_eq!(from_value::<ThreadRecoverReply>(to_value(&reply).unwrap()).unwrap(), reply);
    }

    proptest! {
        #[test]
        fn permuted_and_duplicated_korean_deltas_match_canonical_fold(
            chunks in prop::collection::vec("[가-힣a-zA-Z0-9 ]{1,6}", 1..40),
            shuffle_seed in any::<u64>(),
            dup_stride in 1usize..5,
        ) {
            let events: Vec<_> = chunks.iter().enumerate().map(|(i, c)| delta_event("t1", "ep1", i as u64 + 1, c)).collect();
            let mut canonical = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
            for ev in &events {
                canonical.apply_event(ev.clone());
            }
            let mut scrambled = events;
            let mut rng = shuffle_seed;
            for i in (1..scrambled.len()).rev() {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                scrambled.swap(i, (rng as usize) % (i + 1));
            }
            let mut reordered = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
            for (i, ev) in scrambled.into_iter().enumerate() {
                if i % dup_stride == 0 {
                    prop_assert_ne!(reordered.apply_event(ev.clone()), ApplyOutcome::NeedsResync);
                }
                prop_assert_ne!(reordered.apply_event(ev), ApplyOutcome::NeedsResync);
            }
            prop_assert_eq!(reordered.last_seq(), canonical.last_seq());
            prop_assert_eq!(reordered.buffered_gap_len(), 0);
            prop_assert_eq!(reordered.snapshot.items.len(), 1);
            prop_assert_eq!(&reordered.snapshot.items[0].text, &canonical.snapshot.items[0].text);
        }
    }

    fn transcript_item(id: &str, text: &str) -> ChatItem {
        ChatItem {
            id: id.into(),
            turn_id: None,
            role: ChatRole::Assistant,
            kind: ChatItemKind::Message,
            text: text.into(),
            title: None,
            status: None,
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: Vec::new(),
            metadata: serde_json::Value::Null,
            timestamp: "2026-12-23T00:00:00Z".into(),
        }
    }

    fn sample_transcript(rev: u64, status: &str, items: Vec<ChatItem>) -> RemoteSessionTranscript {
        RemoteSessionTranscript {
            id: "sess-1".into(),
            provider: Provider::Claude,
            title: "Session".into(),
            cwd: None,
            project: None,
            cli_resumable: true,
            status: status.into(),
            turn_completed: status != "active",
            active_run: status == "active",
            live_activity: None,
            updated_at: Some("2026-12-23T00:00:00Z".into()),
            revision: rev,
            latest_plan: Vec::new(),
            items,
        }
    }

    #[test]
    fn in_place_delta_matches_the_cloning_path_and_reports_changes() {
        let items: Vec<ChatItem> = (0..4).map(|i| transcript_item(&format!("i{i}"), &format!("m{i}"))).collect();
        let base = sample_transcript(10, "active", items.clone());
        let mut rolled = items[2..].to_vec();
        rolled.push(transcript_item("i4", "m4"));
        let mut streamed = items.clone();
        streamed[3].text.push_str(" more");
        for (next, changed) in [
            (sample_transcript(11, "active", rolled.clone()), true),
            (sample_transcript(10, "active", rolled), true),
            (sample_transcript(11, "active", streamed), true),
            (sample_transcript(11, "recent", items[..2].to_vec()), true),
            (sample_transcript(11, "active", items.clone()), true),
            (sample_transcript(10, "active", items), false),
        ] {
            let delta = base.diff_to(&next).unwrap();
            assert!(base.accepts_delta(&delta));
            assert_eq!(base.apply_delta(&delta).unwrap(), next);
            let mut stale = delta.clone();
            stale.base_revision = 99;
            let mut current = base.clone();
            assert_eq!(current.apply_delta_in_place(stale), None);
            assert_eq!(current, base);
            assert_eq!(current.apply_delta_in_place(delta), Some(changed));
            assert_eq!(current, next);
        }
    }

    #[test]
    fn session_delta_round_trips_append_metadata_and_rolling_eviction() {
        let base_items: Vec<ChatItem> = (0..4).map(|i| transcript_item(&format!("i{i}"), &format!("m{i}"))).collect();
        let base = sample_transcript(10, "active", base_items.clone());

        // Append / tail streaming.
        let mut appended_items = base_items.clone();
        appended_items.push(transcript_item("i4", "m4"));
        let appended = sample_transcript(11, "active", appended_items);
        let d_append = base.diff_to(&appended).unwrap();
        assert_eq!((d_append.drop_prefix, d_append.keep_len, d_append.items.len()), (0, 4, 1));
        assert_eq!(base.apply_delta(&d_append).unwrap(), appended);

        // Metadata-only update (zero items retransmitted).
        let meta = sample_transcript(12, "recent", base_items.clone());
        let d_meta = base.diff_to(&meta).unwrap();
        assert_eq!((d_meta.drop_prefix, d_meta.keep_len, d_meta.items.len()), (0, 4, 0));
        assert_eq!(base.apply_delta(&d_meta).unwrap(), meta);

        // Rolling-window front eviction (drop 2 from front, append 2 at tail).
        let rolled_items = vec![
            base_items[2].clone(),
            base_items[3].clone(),
            transcript_item("i4", "m4"),
            transcript_item("i5", "m5"),
        ];
        let rolled = sample_transcript(13, "active", rolled_items);
        let d_roll = base.diff_to(&rolled).unwrap();
        assert_eq!((d_roll.drop_prefix, d_roll.keep_len, d_roll.items.len()), (2, 2, 2));
        assert_eq!(base.apply_delta(&d_roll).unwrap(), rolled);

        // Base mismatch and out-of-bounds return None.
        let wrong_rev = sample_transcript(99, "active", base_items.clone());
        assert!(wrong_rev.apply_delta(&d_append).is_none());
        let wrong_count = sample_transcript(10, "active", base_items[..2].to_vec());
        assert!(wrong_count.apply_delta(&d_append).is_none());
        let mut oob = d_append.clone();
        oob.drop_prefix = 3;
        oob.keep_len = 5;
        assert!(base.apply_delta(&oob).is_none());

        // Disjoint transcript returns None so caller falls back to full snapshot.
        let disjoint = sample_transcript(14, "active", vec![transcript_item("x0", "other")]);
        assert!(base.diff_to(&disjoint).is_none());

        // Backward-compatible WatchSession deserialization without supports_delta.
        let legacy: WsClientMsg = from_value(json!({
            "op": "watch_session",
            "provider": "claude",
            "session_id": "sess-1"
        })).unwrap();
        assert_eq!(legacy, WsClientMsg::WatchSession { provider: Provider::Claude, session_id: "sess-1".into(), supports_delta: false });
        assert!(to_value(&legacy).unwrap().get("supports_delta").is_none());

        // Backward-compatible SteerTurn deserialization without attachments and round-trip with attachments.
        let legacy_steer: WsClientMsg = from_value(json!({
            "op": "steer_turn",
            "command_id": "c1",
            "thread_id": "t1",
            "expected_turn_id": "turn-1",
            "prompt": "redirect"
        })).unwrap();
        assert_eq!(legacy_steer, WsClientMsg::SteerTurn {
            command_id: "c1".into(),
            thread_id: "t1".into(),
            expected_turn_id: "turn-1".into(),
            prompt: "redirect".into(),
            attachments: vec![],
        });
        assert!(to_value(&legacy_steer).unwrap().get("attachments").is_none());
        let att_steer = WsClientMsg::SteerTurn {
            command_id: "c2".into(),
            thread_id: "t1".into(),
            expected_turn_id: "turn-1".into(),
            prompt: "see screenshot".into(),
            attachments: vec![AttachmentRef { path: "/tmp/shot.png".into(), mime: Some("image/png".into()) }],
        };
        assert_eq!(from_value::<WsClientMsg>(to_value(&att_steer).unwrap()).unwrap(), att_steer);
    }

    #[test]
    fn approval_resolution_debug_redacts_answers_and_keeps_the_wire_shape() {
        let wire = json!({"decision": "accept", "answers": {"token": ["hunter2"]}, "revision": 3});
        let res: ApprovalResolution = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(&res).unwrap(), wire);
        assert_eq!(
            format!("{res:?}"),
            r#"ApprovalResolution { decision: "accept", answers: Some("<redacted>"), updated_input: None, revision: Some(3) }"#
        );
        let msg = WsClientMsg::ResolveApproval { command_id: "c".into(), approval_id: "a".into(), resolution: res };
        for dbg in [format!("{msg:?}"), format!("{msg:#?}")] {
            assert!(dbg.contains("<redacted>") && !dbg.contains("hunter2") && !dbg.contains("token"), "{dbg}");
        }
        let bare: ApprovalResolution = from_value(json!({"decision": "decline"})).unwrap();
        assert_eq!(to_value(&bare).unwrap(), json!({"decision": "decline"}));
        assert!(format!("{bare:?}").contains("answers: None"));

        let edited_wire = json!({"decision": "accept", "updated_input": {"api_key": "sk-secret-value"}, "revision": 4});
        let edited: ApprovalResolution = from_value(edited_wire.clone()).unwrap();
        assert_eq!(to_value(&edited).unwrap(), edited_wire);
        for dbg in [format!("{edited:?}"), format!("{edited:#?}")] {
            assert!(dbg.contains(r#"updated_input: Some("<redacted>")"#), "{dbg}");
            assert!(!dbg.contains("sk-secret-value") && !dbg.contains("api_key"), "{dbg}");
        }
    }

    #[test]
    fn rust_1_101_split_once_try_remove_and_debug_field_with() {
        // Repeated false-start anchor in `diff_to` exercises `<[ChatItem]>::split_once` across multiple hops.
        let base_items = vec![
            transcript_item("i0", "intro"),
            transcript_item("anchor", "same"),
            transcript_item("other", "short"),
            transcript_item("anchor", "same"),
            transcript_item("i4", "keep-a"),
            transcript_item("i5", "keep-b"),
        ];
        let next_items = vec![
            transcript_item("anchor", "same"),
            transcript_item("i4", "keep-a"),
            transcript_item("i5", "keep-b"),
            transcript_item("i6", "tail"),
        ];
        let base = sample_transcript(20, "active", base_items);
        let next = sample_transcript(21, "active", next_items);
        let delta = base.diff_to(&next).unwrap();
        assert_eq!((delta.drop_prefix, delta.keep_len, delta.items.len()), (3, 3, 1));
        assert_eq!(base.apply_delta(&delta).unwrap(), next);

        // `OrderedThreadState` custom `Debug` (`field_with`) and `ApprovalResolved` (`Vec::try_remove`).
        let mut state = OrderedThreadState::from_snapshot(empty_snapshot("t1", "ep1"));
        assert_eq!(state.apply_event(delta_event("t1", "ep1", 3, "later")), ApplyOutcome::BufferedOutOfOrder);
        let dbg = format!("{state:?}");
        assert!(dbg.contains("gap_buffer_seqs: [3]"), "unexpected debug output: {dbg}");

        let approval = |id: &str| -> ApprovalRequest {
            from_value(json!({
                "approval_id": id, "thread_id": "t1", "turn_id": "turn-1", "provider": "codex",
                "kind": "command_execution", "title": "Run", "revision": 1, "created_at": ""
            }))
            .unwrap()
        };
        let mut open1 = delta_event("t1", "ep1", 1, "");
        open1.payload = HarnessEventPayload::ApprovalOpened { approval: approval("ap-1") };
        assert_eq!(state.apply_event(open1), ApplyOutcome::Applied(1));
        let mut resolve1 = delta_event("t1", "ep1", 2, "");
        resolve1.payload = HarnessEventPayload::ApprovalResolved { approval_id: "ap-1".into(), decision: "accept".into() };
        assert_eq!(state.apply_event(resolve1), ApplyOutcome::Applied(2));
        assert!(state.snapshot.pending_approvals.is_empty());
        assert_eq!(state.snapshot.thread.pending_approval_count, 0);
        assert_eq!(state.snapshot.items[0].text, "later");

        let invite = RemotePairingInvite {
            invite_id: "inv-1".into(),
            endpoint: "https://example.trycloudflare.com".into(),
            code: "secret-invite-code".into(),
            pair_uri: "nocap://pair?code=secret-invite-code".into(),
            expires_at: "2026-12-25T00:00:00Z".into(),
        };
        let invite_dbg = format!("{invite:?}");
        assert!(invite_dbg.contains("code: <redacted>") && !invite_dbg.contains("secret-invite-code"));
    }
}
