use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use commit_untangle_git::tempdir::TempDir;
use commit_untangle_llm::prompts::{
    build_auto_commit_message_request, AutoCommitContext, AutoCommitMessageDraft,
};
use commit_untangle_llm::{
    generate_typed, ChatMessage, ChatModel, ChatRequest, ChatRole, RecordingModel, ReplayModel,
    SemanticModel, ToolChatMessage, ToolChatRequest, ToolDefinition, UsageTracker,
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{broadcast, Mutex, RwLock};

use crate::chat::truncate_utf8_bytes;
use crate::config::{resolve_chat_defaults, MAX_CHAT_MAX_BYTES, MIN_CHAT_MAX_BYTES};
use crate::mcp_diff::{mcp_diff_tool_schemas, DiffScope};
use crate::mcp_log::{McpLogClient, McpToolCallResult, McpToolset};
use crate::mcp_mergetool::{build_conflict_summary, list_unmerged_files};
use crate::mcp_review::{
    build_review_initial_context, build_review_system_prompt, ReviewChatScope,
};
use crate::scope_config::ScopeConfigManager;

const MAX_MCP_TOOL_ROUNDS: usize = 12;
const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

// ---------------------------------------------------------------------------
// Public DTOs (JSON wire format for GitScope Chat UI)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatMode {
    General,
    Log,
    Diff,
    Mergetool,
    Commit,
    Review,
    Command,
}

impl ChatMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Log => "History / Log",
            Self::Diff => "Diff Review",
            Self::Mergetool => "Mergetool",
            Self::Commit => "Commit Draft",
            Self::Review => "Code Review",
            Self::Command => "Custom Command",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatusDto {
    pub id: String,
    pub label: String,
    pub env_var: String,
    pub configured: bool,
    pub example_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConfigDto {
    pub default_model: Option<String>,
    pub default_max_bytes: usize,
    pub min_max_bytes: usize,
    pub max_max_bytes: usize,
    pub providers: Vec<ProviderStatusDto>,
    pub unmerged_files: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateChatSessionRequest {
    pub mode: Option<ChatMode>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub max_bytes: Option<usize>,
    pub temperature: Option<f32>,
    pub initial_prompt: Option<String>,
    pub replay_llm: Option<String>,
    pub record_llm: Option<String>,

    // Mode-specific parameters:
    // Log mode
    pub rev_range: Option<String>,
    pub limit: Option<usize>,
    pub path: Option<String>,
    pub author: Option<String>,

    // Diff mode
    pub diff_target: Option<String>, // "working" | "staged" | "range"
    pub base_ref: Option<String>,
    pub compare_ref: Option<String>,
    pub cached: Option<bool>,
    pub merge_base: Option<bool>,
    pub ignore_whitespace: Option<bool>,

    // Commit mode
    pub all: Option<bool>,
    pub amend: Option<bool>,
    pub allow_empty: Option<bool>,

    // Review mode
    pub review_session: Option<String>,
    pub review_rev: Option<String>,

    // Shared / Command / Mergetool
    pub pathspecs: Option<Vec<String>>,
    pub extra_args: Option<String>,
    pub git_command: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendChatMessageRequest {
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteCommitRequest {
    pub message: String,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub amend: bool,
    #[serde(default)]
    pub allow_empty: bool,
    #[serde(default)]
    pub pathspecs: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteCommitResponse {
    pub ok: bool,
    pub oid: Option<String>,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatToolInfoDto {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiToolCallDto {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    pub is_error: bool,
    pub status: String, // "running" | "done" | "error"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDraftDto {
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub formatted: String,
    pub all: bool,
    pub amend: bool,
    pub allow_empty: bool,
    pub pathspecs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiChatMessageDto {
    pub id: String,
    pub role: String, // "user" | "assistant" | "system"
    pub content: String,
    pub timestamp: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<UiToolCallDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_draft: Option<CommitDraftDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSessionSummaryDto {
    pub id: String,
    pub title: String,
    pub mode: ChatMode,
    pub mode_label: String,
    pub model: String,
    pub command_display: String,
    pub status: String, // "idle" | "running" | "error"
    pub message_count: usize,
    pub tool_count: usize,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSessionDetailDto {
    pub id: String,
    pub title: String,
    pub mode: ChatMode,
    pub mode_label: String,
    pub model: String,
    pub max_bytes: usize,
    pub temperature: f32,
    pub command_display: String,
    pub context_summary: String,
    pub initial_context: String,
    pub truncated: bool,
    pub total_context_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_server_name: Option<String>,
    pub tools: Vec<ChatToolInfoDto>,
    pub status: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub messages: Vec<UiChatMessageDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum ChatStreamEvent {
    Snapshot(ChatSessionDetailDto),
    TurnStart {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "userMessage")]
        user_message: UiChatMessageDto,
        #[serde(rename = "assistantMessage")]
        assistant_message: Box<UiChatMessageDto>,
    },
    ToolCallStart {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "messageId")]
        message_id: String,
        #[serde(rename = "toolCall")]
        tool_call: UiToolCallDto,
    },
    ToolCallEnd {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "messageId")]
        message_id: String,
        #[serde(rename = "toolCall")]
        tool_call: UiToolCallDto,
    },
    AssistantMessage {
        #[serde(rename = "sessionId")]
        session_id: String,
        message: UiChatMessageDto,
    },
    TurnError {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "messageId")]
        message_id: String,
        error: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
    },
    TurnEnd {
        #[serde(rename = "sessionId")]
        session_id: String,
        status: String,
        #[serde(rename = "repoMayHaveChanged")]
        repo_may_have_changed: bool,
    },
}

impl ChatStreamEvent {
    fn event_name(&self) -> &'static str {
        match self {
            Self::Snapshot(_) => "snapshot",
            Self::TurnStart { .. } => "turn_start",
            Self::ToolCallStart { .. } => "tool_call_start",
            Self::ToolCallEnd { .. } => "tool_call_end",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::TurnError { .. } => "turn_error",
            Self::TurnEnd { .. } => "turn_end",
        }
    }
}

// ---------------------------------------------------------------------------
// Internal Session Engine
// ---------------------------------------------------------------------------

enum LlmHistory {
    Tool(Vec<ToolChatMessage>),
    Plain(Vec<ChatMessage>),
}

#[derive(Debug, Clone)]
struct CommitParams {
    all: bool,
    amend: bool,
    allow_empty: bool,
    pathspecs: Vec<String>,
    diff_stat: String,
    diff_text: String,
    diff_truncated: bool,
    total_diff_bytes: usize,
    branch: String,
    recent_subjects: Vec<String>,
    amend_previous: Option<String>,
}

struct SessionInner {
    id: String,
    title: String,
    mode: ChatMode,
    model_spec: String,
    max_bytes: usize,
    temperature: f32,
    command_display: String,
    context_summary: String,
    initial_context: String,
    truncated: bool,
    total_context_bytes: usize,
    mcp_server_name: Option<String>,
    tools: Vec<ToolDefinition>,
    status: String,
    created_at: u64,
    updated_at: u64,
    messages: Vec<UiChatMessageDto>,
    history: LlmHistory,
    commit_params: Option<CommitParams>,
}

impl SessionInner {
    fn summary(&self) -> ChatSessionSummaryDto {
        ChatSessionSummaryDto {
            id: self.id.clone(),
            title: self.title.clone(),
            mode: self.mode,
            mode_label: self.mode.label().to_owned(),
            model: self.model_spec.clone(),
            command_display: self.command_display.clone(),
            status: self.status.clone(),
            message_count: self.messages.len(),
            tool_count: self.tools.len(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    fn detail(&self) -> ChatSessionDetailDto {
        ChatSessionDetailDto {
            id: self.id.clone(),
            title: self.title.clone(),
            mode: self.mode,
            mode_label: self.mode.label().to_owned(),
            model: self.model_spec.clone(),
            max_bytes: self.max_bytes,
            temperature: self.temperature,
            command_display: self.command_display.clone(),
            context_summary: self.context_summary.clone(),
            initial_context: self.initial_context.clone(),
            truncated: self.truncated,
            total_context_bytes: self.total_context_bytes,
            mcp_server_name: self.mcp_server_name.clone(),
            tools: self
                .tools
                .iter()
                .map(|t| ChatToolInfoDto {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    parameters: t.input_schema.clone(),
                })
                .collect(),
            status: self.status.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            messages: self.messages.clone(),
        }
    }
}

pub struct ChatSession {
    inner: Mutex<SessionInner>,
    model: Arc<dyn ChatModel>,
    semantic_model: Option<Arc<dyn SemanticModel>>,
    mcp: Option<Arc<Mutex<McpLogClient>>>,
    events_tx: broadcast::Sender<ChatStreamEvent>,
    active_task: Mutex<Option<tokio::task::AbortHandle>>,
}

impl ChatSession {
    pub async fn detail(&self) -> ChatSessionDetailDto {
        self.inner.lock().await.detail()
    }

    pub async fn summary(&self) -> ChatSessionSummaryDto {
        self.inner.lock().await.summary()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ChatStreamEvent> {
        self.events_tx.subscribe()
    }

    pub async fn cancel(&self) -> bool {
        let mut guard = self.active_task.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
            drop(guard);
            let mut inner = self.inner.lock().await;
            let session_id = inner.id.clone();
            if inner.status == "running" {
                inner.status = "idle".to_owned();
                inner.updated_at = now_millis();
                if let Some(last) = inner.messages.last_mut() {
                    if last.role == "assistant" && last.content.is_empty() && last.error.is_none() {
                        last.error = Some("Generation cancelled by user.".to_owned());
                    }
                    for tc in &mut last.tool_calls {
                        if tc.status == "running" {
                            tc.status = "error".to_owned();
                            tc.is_error = true;
                            tc.result = Some("Cancelled".to_owned());
                        }
                    }
                }
            }
            let _ = self.events_tx.send(ChatStreamEvent::TurnEnd {
                session_id,
                status: "idle".to_owned(),
                repo_may_have_changed: false,
            });
            return true;
        }
        false
    }
}

pub struct ChatSessionManager {
    repo_dir: PathBuf,
    config: Arc<ScopeConfigManager>,
    sessions: RwLock<IndexMap<String, Arc<ChatSession>>>,
    counter: AtomicU64,
    usage_tracker: Arc<UsageTracker>,
}

impl ChatSessionManager {
    pub fn new(repo_dir: PathBuf, config: Arc<ScopeConfigManager>) -> Self {
        Self {
            repo_dir,
            config,
            sessions: RwLock::new(IndexMap::new()),
            counter: AtomicU64::new(1),
            usage_tracker: Arc::new(UsageTracker::new()),
        }
    }

    pub fn usage_tracker(&self) -> &Arc<UsageTracker> {
        &self.usage_tracker
    }

    pub fn config(&self) -> ChatConfigDto {
        let defaults = resolve_chat_defaults(&self.repo_dir).ok();
        let unmerged_files = list_unmerged_files(&self.repo_dir, &[]).unwrap_or_default();
        let providers = self
            .config
            .provider_statuses()
            .into_iter()
            .map(|p| ProviderStatusDto {
                id: p.id,
                label: p.label,
                env_var: p.env_var,
                configured: p.configured,
                example_models: p.example_models,
            })
            .collect();

        ChatConfigDto {
            default_model: defaults.as_ref().and_then(|d| d.model.clone()),
            default_max_bytes: defaults
                .as_ref()
                .map(|d| d.max_bytes)
                .unwrap_or(crate::config::DEFAULT_CHAT_MAX_BYTES),
            min_max_bytes: MIN_CHAT_MAX_BYTES,
            max_max_bytes: MAX_CHAT_MAX_BYTES,
            providers,
            unmerged_files,
        }
    }

    pub async fn list_sessions(&self) -> Vec<ChatSessionSummaryDto> {
        let sessions: Vec<Arc<ChatSession>> = {
            let guard = self.sessions.read().await;
            guard.values().cloned().collect()
        };
        let mut out = Vec::with_capacity(sessions.len());
        for s in sessions {
            out.push(s.summary().await);
        }
        out.reverse(); // Most recent first
        out
    }

    pub async fn get_session(&self, id: &str) -> Option<Arc<ChatSession>> {
        self.sessions.read().await.get(id).cloned()
    }

    pub async fn delete_session(&self, id: &str) -> bool {
        let removed = self.sessions.write().await.shift_remove(id);
        if let Some(session) = removed {
            session.cancel().await;
            true
        } else {
            false
        }
    }

    pub async fn create_session(
        &self,
        req: CreateChatSessionRequest,
    ) -> Result<ChatSessionDetailDto, String> {
        let defaults = resolve_chat_defaults(&self.repo_dir)?;
        let mode = req.mode.unwrap_or(ChatMode::General);
        let max_bytes = req
            .max_bytes
            .unwrap_or(defaults.max_bytes)
            .clamp(MIN_CHAT_MAX_BYTES, MAX_CHAT_MAX_BYTES);
        let temperature = req.temperature.unwrap_or(0.2).clamp(0.0, 1.0);

        let replay_path = req
            .replay_llm
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let record_path = req
            .record_llm
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let explicit_model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let (model_spec, chat_model, semantic_model) = build_models(
            &self.config,
            explicit_model.as_deref(),
            defaults.model.as_deref(),
            replay_path.as_deref(),
            record_path.as_deref(),
            &self.usage_tracker,
        )?;

        let id = format!("chat-{}", self.counter.fetch_add(1, Ordering::Relaxed));
        let now = now_millis();

        let (
            default_title,
            command_display,
            context_summary,
            initial_context,
            truncated,
            total_context_bytes,
            mcp,
            mcp_server_name,
            tools,
            history,
            commit_params,
        ) = match mode {
            ChatMode::General => {
                let status_snapshot =
                    run_git_text(&self.repo_dir, &["status", "--short", "--branch"])
                        .unwrap_or_else(|| {
                            format!("(working directory: {})", self.repo_dir.display())
                        });
                let total = status_snapshot.len();
                let (prefix, trunc) = truncate_utf8_bytes(&status_snapshot, max_bytes);
                let initial_ctx = format!(
                    "Repository working directory: {}\nInitial `git status --short --branch` ({} bytes{}):\n```\n{}\n```",
                    self.repo_dir.display(),
                    total,
                    if trunc {
                        format!(", truncated to {max_bytes} bytes")
                    } else {
                        String::new()
                    },
                    prefix
                );
                let system_prompt = "\
You are git-chat, a concise interactive Git assistant connected to an MCP Git-command dispatch server. \
Use the `git_run` MCP tool to execute Git commands directly (e.g. `[\"status\", \"-s\"]`, `[\"branch\", \"-a\"]`, \
`[\"diff\", \"--stat\"]`, `[\"switch\", \"-c\", \"...\"]`, `[\"stash\", \"list\"]`, `[\"add\", \"...\"]`, etc.) \
whenever the user asks to inspect, navigate, or operate on the repository. \
Always report exact command outcomes clearly and confirm before destructive operations like `reset --hard` or `push --force`."
                    .to_owned();
                let (client, srv_name, tools) =
                    connect_mcp(self.repo_dir.clone(), McpToolset::GitDispatch).await?;
                let messages = vec![
                    ToolChatMessage::System {
                        content: system_prompt,
                    },
                    ToolChatMessage::User {
                        content: initial_ctx.clone(),
                    },
                ];
                (
                    "General Git Chat".to_owned(),
                    "git chat".to_owned(),
                    format!(
                        "Working directory `{}` ({total} bytes status)",
                        self.repo_dir.display()
                    ),
                    initial_ctx,
                    trunc,
                    total,
                    Some(Arc::new(Mutex::new(client))),
                    Some(srv_name),
                    tools,
                    LlmHistory::Tool(messages),
                    None,
                )
            }
            ChatMode::Log => {
                let mut log_args: Vec<String> = vec!["log".to_owned()];
                let limit = req.limit.unwrap_or(20).clamp(1, 200);
                log_args.push("-n".to_owned());
                log_args.push(limit.to_string());
                log_args.push("--oneline".to_owned());
                log_args.push("--decorate".to_owned());
                if let Some(ref author) = req.author {
                    let a = author.trim();
                    if !a.is_empty() {
                        log_args.push(format!("--author={a}"));
                    }
                }
                if let Some(ref extra) = req.extra_args {
                    if !extra.trim().is_empty() {
                        log_args.extend(split_shell_args(extra)?);
                    }
                }
                if let Some(ref rev) = req.rev_range {
                    let r = rev.trim();
                    if !r.is_empty() {
                        log_args.push(r.to_owned());
                    }
                }
                let mut pathspecs: Vec<String> = req.pathspecs.clone().unwrap_or_default();
                if let Some(ref p) = req.path {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() {
                        pathspecs.push(trimmed.to_owned());
                    }
                }
                pathspecs.retain(|p| !p.trim().is_empty());
                if !pathspecs.is_empty() {
                    log_args.push("--".to_owned());
                    log_args.extend(pathspecs.clone());
                }

                let cap = capture_git_in_dir(&self.repo_dir, &log_args, max_bytes)?;
                let (client, srv_name, tools) =
                    connect_mcp(self.repo_dir.clone(), McpToolset::Log).await?;
                let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
                let system_prompt = format!(
                    "You are git-chat, an interactive Git revision-history assistant connected to an MCP tool server. \
                     You have access to these read-only Git history MCP tools: {}. \
                     Use these tools actively to navigate commit history, paginate logs, search messages or code changes (pickaxe -S/-G), \
                     inspect commits and diffs, follow file histories across renames, view blame or files at past revisions, check branch/tag ancestry, \
                     and inspect Git notes (including `refs/notes/commits`, `refs/notes/mcs`, and other workflow metadata via `git_list_notes` / `git_show_notes`). \
                     Ground your answers in actual tool results and cite commit hashes and file paths accurately.",
                    tool_names.join(", ")
                );
                let initial_ctx = format!(
                    "Initial command executed: `{}` (exit {})\nCaptured output ({} bytes{}):\n```\n{}\n```",
                    cap.command_display,
                    cap.exit_code,
                    cap.total_bytes,
                    if cap.truncated {
                        format!(", truncated to {max_bytes} bytes")
                    } else {
                        String::new()
                    },
                    cap.context_text
                );
                let default_title = match req
                    .rev_range
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(rev) => format!("Log: {rev}"),
                    None => format!("Log (last {limit})"),
                };
                let cmd_disp = format!("git chat {}", log_args.join(" "));
                let summary = format!(
                    "`{}` — {} bytes captured (limit: {} bytes, truncated: {})",
                    cap.command_display, cap.total_bytes, max_bytes, cap.truncated
                );
                let messages = vec![
                    ToolChatMessage::System {
                        content: system_prompt,
                    },
                    ToolChatMessage::User {
                        content: initial_ctx.clone(),
                    },
                ];
                (
                    default_title,
                    cmd_disp,
                    summary,
                    initial_ctx,
                    cap.truncated,
                    cap.total_bytes,
                    Some(Arc::new(Mutex::new(client))),
                    Some(srv_name),
                    tools,
                    LlmHistory::Tool(messages),
                    None,
                )
            }
            ChatMode::Diff => {
                let mut diff_args: Vec<String> = Vec::new();
                let diff_target = req.diff_target.as_deref().unwrap_or("working");
                let is_staged = req.cached.unwrap_or(false) || diff_target == "staged";
                if is_staged {
                    diff_args.push("--cached".to_owned());
                }
                if req.merge_base.unwrap_or(false) {
                    diff_args.push("--merge-base".to_owned());
                }
                if req.ignore_whitespace.unwrap_or(false) {
                    diff_args.push("-w".to_owned());
                }
                if let Some(ref extra) = req.extra_args {
                    if !extra.trim().is_empty() {
                        diff_args.extend(split_shell_args(extra)?);
                    }
                }
                if diff_target == "range" {
                    if let Some(range) = req
                        .rev_range
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        diff_args.push(range.to_owned());
                    } else {
                        let base = req.base_ref.as_deref().map(str::trim).unwrap_or("");
                        let cmp = req.compare_ref.as_deref().map(str::trim).unwrap_or("");
                        if !base.is_empty() && !cmp.is_empty() {
                            let sep = if req.merge_base.unwrap_or(false) {
                                "..."
                            } else {
                                ".."
                            };
                            diff_args.push(format!("{base}{sep}{cmp}"));
                        } else if !base.is_empty() {
                            diff_args.push(base.to_owned());
                        }
                    }
                } else if let Some(range) = req
                    .rev_range
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    diff_args.push(range.to_owned());
                }

                let mut pathspecs: Vec<String> = req.pathspecs.clone().unwrap_or_default();
                pathspecs.retain(|p| !p.trim().is_empty());
                if !pathspecs.is_empty() {
                    diff_args.push("--".to_owned());
                    diff_args.extend(pathspecs);
                }

                let os_diff_args: Vec<OsString> = diff_args.iter().map(OsString::from).collect();
                let scope = DiffScope::from_diff_args(&self.repo_dir, &os_diff_args);
                let cap =
                    capture_diff_overview_in_dir(&self.repo_dir, &scope, &diff_args, max_bytes)?;
                let scope_desc = scope.describe();

                let (client, srv_name, tools) =
                    connect_mcp(self.repo_dir.clone(), McpToolset::Diff(scope)).await?;
                let diff_schemas = mcp_diff_tool_schemas();
                let tool_names: Vec<&str> = diff_schemas
                    .iter()
                    .filter_map(|t| t.get("name").and_then(Value::as_str))
                    .collect();
                let system_prompt = format!(
                    "You are git-chat diff, an interactive Git diff review assistant connected to a scoped MCP tool server. \
                     This session is scoped to `{}` ({}). \
                     You have access to these read-only scoped diff and history MCP tools: {}. \
                     Use these tools actively to inspect file-level stats and patches within the diff, search added/removed code (-S/-G), \
                     read before/after file contents, list commits in the diff range, check blame or file history, and inspect Git notes \
                     (e.g. `refs/notes/commits`, `refs/notes/mcs`, or other workflow metadata via `git_list_notes` and `git_show_notes`). \
                     Ground your answers in actual tool results and cite file paths, line numbers, and commit hashes accurately.",
                    cap.command_display,
                    scope_desc,
                    tool_names.join(", ")
                );
                let initial_ctx = format!(
                    "Diff scope: {} (`{}`)\nInitial overview (exit {}, {} bytes{}):\n```\n{}\n```",
                    scope_desc,
                    cap.command_display,
                    cap.exit_code,
                    cap.total_bytes,
                    if cap.truncated {
                        format!(", truncated to {max_bytes} bytes")
                    } else {
                        String::new()
                    },
                    cap.context_text
                );
                let cmd_disp = if diff_args.is_empty() {
                    "git chat diff".to_owned()
                } else {
                    format!("git chat diff {}", diff_args.join(" "))
                };
                let default_title = format!("Diff: {scope_desc}");
                let summary = format!(
                    "`{}` ({}) — {} bytes captured (limit: {} bytes, truncated: {})",
                    cap.command_display, scope_desc, cap.total_bytes, max_bytes, cap.truncated
                );
                let messages = vec![
                    ToolChatMessage::System {
                        content: system_prompt,
                    },
                    ToolChatMessage::User {
                        content: initial_ctx.clone(),
                    },
                ];
                (
                    default_title,
                    cmd_disp,
                    summary,
                    initial_ctx,
                    cap.truncated,
                    cap.total_bytes,
                    Some(Arc::new(Mutex::new(client))),
                    Some(srv_name),
                    tools,
                    LlmHistory::Tool(messages),
                    None,
                )
            }
            ChatMode::Mergetool => {
                let mut pathspecs: Vec<String> = req.pathspecs.clone().unwrap_or_default();
                pathspecs.retain(|p| !p.trim().is_empty());
                let conflicts = list_unmerged_files(&self.repo_dir, &pathspecs)?;
                let conflict_summary = if conflicts.is_empty() {
                    "No unmerged files currently detected in this repository.".to_owned()
                } else {
                    build_conflict_summary(&self.repo_dir, &pathspecs)
                        .unwrap_or_else(|_| format!("{} unmerged file(s)", conflicts.len()))
                };
                let total = conflict_summary.len();
                let (prefix, trunc) = truncate_utf8_bytes(&conflict_summary, max_bytes);
                let initial_ctx = format!(
                    "Current merge conflict summary:\n```\n{}\n```",
                    prefix.trim()
                );
                let system_prompt = "\
You are git-chat mergetool, an interactive Git merge-conflict resolution assistant connected to an MCP tool server. \
Use the MCP tools (`git_list_conflicts`, `git_inspect_conflict`, `git_show_conflict_stage`, `git_conflict_diff`, \
`git_resolve_file`, `git_choose_side`, `git_mark_resolved`, `git_merge_status`) to inspect both sides and the common ancestor (base), \
explain the conflicting intent clearly, and resolve and stage conflicted files cleanly without leaving conflict markers. \
After resolving conflicts, check `git_merge_status` and tell the user how to finalize (e.g. `git commit` or `git rebase --continue`)."
                    .to_owned();
                let (client, srv_name, tools) =
                    connect_mcp(self.repo_dir.clone(), McpToolset::Mergetool).await?;
                let cmd_disp = if pathspecs.is_empty() {
                    "git chat mergetool".to_owned()
                } else {
                    format!("git chat mergetool -- {}", pathspecs.join(" "))
                };
                let default_title = format!(
                    "Mergetool ({} conflict{})",
                    conflicts.len(),
                    if conflicts.len() == 1 { "" } else { "s" }
                );
                let summary = format!("{} unmerged file(s)", conflicts.len());
                let messages = vec![
                    ToolChatMessage::System {
                        content: system_prompt,
                    },
                    ToolChatMessage::User {
                        content: initial_ctx.clone(),
                    },
                ];
                (
                    default_title,
                    cmd_disp,
                    summary,
                    initial_ctx,
                    trunc,
                    total,
                    Some(Arc::new(Mutex::new(client))),
                    Some(srv_name),
                    tools,
                    LlmHistory::Tool(messages),
                    None,
                )
            }
            ChatMode::Commit => {
                let all = req.all.unwrap_or(false);
                let amend = req.amend.unwrap_or(false);
                let allow_empty = req.allow_empty.unwrap_or(false);
                let mut pathspecs: Vec<String> = req.pathspecs.clone().unwrap_or_default();
                pathspecs.retain(|p| !p.trim().is_empty());

                let has_head =
                    run_git_text(&self.repo_dir, &["rev-parse", "--verify", "HEAD"]).is_some();
                let has_head_parent =
                    run_git_text(&self.repo_dir, &["rev-parse", "--verify", "HEAD~1"]).is_some();

                let mut diff_base_args: Vec<String> = vec!["diff".to_owned()];
                if amend {
                    if !has_head {
                        return Err("cannot use --amend on a repository with no commits".to_owned());
                    }
                    if !all {
                        diff_base_args.push("--cached".to_owned());
                    }
                    diff_base_args.push(if has_head_parent {
                        "HEAD~1".to_owned()
                    } else {
                        EMPTY_TREE_OID.to_owned()
                    });
                } else if all && has_head {
                    diff_base_args.push("HEAD".to_owned());
                } else {
                    diff_base_args.push("--cached".to_owned());
                }

                let mut stat_args = diff_base_args.clone();
                stat_args.push("--stat".to_owned());
                if !pathspecs.is_empty() {
                    stat_args.push("--".to_owned());
                    stat_args.extend(pathspecs.iter().cloned());
                    diff_base_args.push("--".to_owned());
                    diff_base_args.extend(pathspecs.iter().cloned());
                }

                let diff_stat = run_git_owned(&self.repo_dir, &stat_args)?;
                let full_diff = run_git_owned(&self.repo_dir, &diff_base_args)?;

                if full_diff.trim().is_empty() && !allow_empty && !amend {
                    return Err(
                        "nothing staged to commit (stage files first or enable 'Stage all modified tracked files (-a)')"
                            .to_owned(),
                    );
                }

                let branch = run_git_text(&self.repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let recent_subjects: Vec<String> =
                    run_git_text(&self.repo_dir, &["log", "-n", "8", "--format=%s"])
                        .map(|s| {
                            s.lines()
                                .map(str::trim)
                                .filter(|l| !l.is_empty())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                let amend_previous = if amend {
                    run_git_text(&self.repo_dir, &["log", "-1", "--format=%B", "HEAD"])
                } else {
                    None
                };

                let total_diff_bytes = full_diff.len();
                let (diff_prefix, diff_truncated) = truncate_utf8_bytes(&full_diff, max_bytes);

                let mut cmd_parts = vec!["git chat commit".to_owned()];
                if all {
                    cmd_parts.push("-a".to_owned());
                }
                if amend {
                    cmd_parts.push("--amend".to_owned());
                }
                if allow_empty {
                    cmd_parts.push("--allow-empty".to_owned());
                }
                if !pathspecs.is_empty() {
                    cmd_parts.push("--".to_owned());
                    cmd_parts.extend(pathspecs.iter().cloned());
                }

                let initial_ctx = format!(
                    "Branch: `{}`\nDiff stat:\n```\n{}\n```\nDiff ({} bytes{}):\n```\n{}\n```",
                    if branch.is_empty() { "HEAD" } else { &branch },
                    diff_stat.trim(),
                    total_diff_bytes,
                    if diff_truncated {
                        format!(", truncated to {max_bytes} bytes")
                    } else {
                        String::new()
                    },
                    diff_prefix
                );

                let system_prompt = "\
You are git-chat commit, a concise assistant that drafts and refines clear, accurate Git commit messages based on the diff provided. \
Follow conventional, imperative commit subject lines (<= 72 chars) and concise explanatory bodies when helpful. \
When asked to revise a commit message, return the revised commit message clearly."
                    .to_owned();
                let messages = vec![
                    ChatMessage {
                        role: ChatRole::System,
                        content: system_prompt,
                    },
                    ChatMessage {
                        role: ChatRole::User,
                        content: initial_ctx.clone(),
                    },
                ];

                let cparams = CommitParams {
                    all,
                    amend,
                    allow_empty,
                    pathspecs,
                    diff_stat,
                    diff_text: diff_prefix.to_owned(),
                    diff_truncated,
                    total_diff_bytes,
                    branch,
                    recent_subjects,
                    amend_previous,
                };

                (
                    if amend {
                        "Amend Commit Draft".to_owned()
                    } else {
                        "Commit Message Draft".to_owned()
                    },
                    cmd_parts.join(" "),
                    format!(
                        "{} bytes diff captured (limit: {} bytes, truncated: {})",
                        total_diff_bytes, max_bytes, diff_truncated
                    ),
                    initial_ctx,
                    diff_truncated,
                    total_diff_bytes,
                    None,
                    None,
                    Vec::new(),
                    LlmHistory::Plain(messages),
                    Some(cparams),
                )
            }
            ChatMode::Review => {
                let scope = ReviewChatScope {
                    session: req
                        .review_session
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    rev: req
                        .review_rev
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                };
                let (initial_ctx, summary, total, trunc) =
                    build_review_initial_context(&self.repo_dir, &scope, max_bytes)?;
                let system_prompt = build_review_system_prompt(&scope);
                let (client, srv_name, tools) =
                    connect_mcp(self.repo_dir.clone(), McpToolset::Review(scope.clone())).await?;
                let mut cmd_parts = vec!["git chat review".to_owned()];
                if let Some(ref s) = scope.session {
                    cmd_parts.push(s.clone());
                }
                if let Some(ref r) = scope.rev {
                    cmd_parts.push("--rev".to_owned());
                    cmd_parts.push(r.clone());
                }
                let default_title = match (&scope.session, &scope.rev) {
                    (Some(s), Some(r)) => format!("Review: {s} ({})", &r[..r.len().min(7)]),
                    (Some(s), None) => format!("Review: {s}"),
                    (None, Some(r)) => format!("Review ({})", &r[..r.len().min(7)]),
                    (None, None) => "Code Review Chat".to_owned(),
                };
                let messages = vec![
                    ToolChatMessage::System {
                        content: system_prompt,
                    },
                    ToolChatMessage::User {
                        content: initial_ctx.clone(),
                    },
                ];
                (
                    default_title,
                    cmd_parts.join(" "),
                    summary,
                    initial_ctx,
                    trunc,
                    total,
                    Some(Arc::new(Mutex::new(client))),
                    Some(srv_name),
                    tools,
                    LlmHistory::Tool(messages),
                    None,
                )
            }
            ChatMode::Command => {
                let raw_cmd = req
                    .git_command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("status --short --branch");
                let mut tokens = split_shell_args(raw_cmd)?;
                if tokens.first().map(|s| s.as_str()) == Some("git") {
                    tokens.remove(0);
                }
                if tokens.is_empty() {
                    return Err(
                        "Enter a Git command to run (e.g. `status --short --branch`).".to_owned(),
                    );
                }
                let cap = capture_git_in_dir(&self.repo_dir, &tokens, max_bytes)?;
                let system_prompt = format!(
                    "You are git-chat, a concise interactive Git assistant. \
                     The user just ran `{}` (exit code {}). \
                     Answer questions directly and accurately based on the captured output below (self-limited to {} bytes). \
                     If needed information was truncated or not present, say so clearly and suggest the exact git command to inspect it.",
                    cap.command_display, cap.exit_code, max_bytes
                );
                let initial_ctx = format!(
                    "Command executed: `{}` (exit {})\nCaptured output ({} bytes{}):\n```\n{}\n```",
                    cap.command_display,
                    cap.exit_code,
                    cap.total_bytes,
                    if cap.truncated {
                        format!(", truncated to {max_bytes} bytes")
                    } else {
                        String::new()
                    },
                    cap.context_text
                );
                let messages = vec![
                    ChatMessage {
                        role: ChatRole::System,
                        content: system_prompt,
                    },
                    ChatMessage {
                        role: ChatRole::User,
                        content: initial_ctx.clone(),
                    },
                ];
                let cmd_disp = format!("git chat {}", tokens.join(" "));
                let default_title = format!("git {}", tokens.join(" "));
                let summary = format!(
                    "`{}` (exit {}) — {} bytes captured (limit: {} bytes, truncated: {})",
                    cap.command_display, cap.exit_code, cap.total_bytes, max_bytes, cap.truncated
                );
                (
                    default_title,
                    cmd_disp,
                    summary,
                    initial_ctx,
                    cap.truncated,
                    cap.total_bytes,
                    None,
                    None,
                    Vec::new(),
                    LlmHistory::Plain(messages),
                    None,
                )
            }
        };

        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(default_title);

        let (events_tx, _) = broadcast::channel(256);
        let session = Arc::new(ChatSession {
            inner: Mutex::new(SessionInner {
                id: id.clone(),
                title,
                mode,
                model_spec,
                max_bytes,
                temperature,
                command_display,
                context_summary,
                initial_context,
                truncated,
                total_context_bytes,
                mcp_server_name,
                tools,
                status: "idle".to_owned(),
                created_at: now,
                updated_at: now,
                messages: Vec::new(),
                history,
                commit_params,
            }),
            model: chat_model,
            semantic_model,
            mcp,
            events_tx,
            active_task: Mutex::new(None),
        });

        self.sessions
            .write()
            .await
            .insert(id.clone(), Arc::clone(&session));

        // Kick off initial turn automatically if commit mode or initialPrompt is set.
        let initial_prompt = req
            .initial_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        if mode == ChatMode::Commit {
            self.start_commit_draft_turn(Arc::clone(&session), initial_prompt)
                .await?;
        } else if let Some(prompt) = initial_prompt {
            self.send_message(&id, prompt).await?;
        }

        Ok(session.detail().await)
    }

    async fn start_commit_draft_turn(
        &self,
        session: Arc<ChatSession>,
        hint: Option<String>,
    ) -> Result<(), String> {
        let user_msg = UiChatMessageDto {
            id: next_msg_id("u"),
            role: "user".to_owned(),
            content: match hint.as_deref() {
                Some(h) => format!("Generate a commit message for the current changes.\nHint: {h}"),
                None => "Generate a commit message for the current changes.".to_owned(),
            },
            timestamp: now_millis(),
            tool_calls: Vec::new(),
            commit_draft: None,
            error: None,
            hint: None,
        };
        let assistant_msg = UiChatMessageDto {
            id: next_msg_id("a"),
            role: "assistant".to_owned(),
            content: String::new(),
            timestamp: now_millis(),
            tool_calls: Vec::new(),
            commit_draft: None,
            error: None,
            hint: None,
        };
        let assistant_id = assistant_msg.id.clone();

        let (session_id, commit_params) = {
            let mut inner = session.inner.lock().await;
            inner.status = "running".to_owned();
            inner.updated_at = now_millis();
            inner.messages.push(user_msg.clone());
            inner.messages.push(assistant_msg.clone());
            (inner.id.clone(), inner.commit_params.clone())
        };

        let _ = session.events_tx.send(ChatStreamEvent::TurnStart {
            session_id: session_id.clone(),
            user_message: user_msg,
            assistant_message: Box::new(assistant_msg),
        });

        let session_clone = Arc::clone(&session);
        let handle = tokio::spawn(async move {
            let Some(cp) = commit_params else {
                finish_turn_with_error(
                    &session_clone,
                    &session_id,
                    &assistant_id,
                    "Missing commit context.".to_owned(),
                    None,
                )
                .await;
                return;
            };
            let Some(sem_model) = session_clone.semantic_model.as_ref() else {
                finish_turn_with_error(
                    &session_clone,
                    &session_id,
                    &assistant_id,
                    "Semantic model is not available for commit drafting.".to_owned(),
                    None,
                )
                .await;
                return;
            };

            let ctx = AutoCommitContext {
                branch: &cp.branch,
                recent_subjects: &cp.recent_subjects,
                diff_stat: cp.diff_stat.trim(),
                diff_text: &cp.diff_text,
                diff_truncated: cp.diff_truncated,
                total_diff_bytes: cp.total_diff_bytes,
                amend_previous_message: cp.amend_previous.as_deref(),
                user_hint: hint.as_deref(),
            };
            let req = build_auto_commit_message_request(&ctx);
            match generate_typed::<AutoCommitMessageDraft>(sem_model.as_ref(), req).await {
                Ok(draft) => {
                    let formatted = draft.format_commit_message();
                    let draft_dto = CommitDraftDto {
                        subject: draft.subject.clone(),
                        body: if draft.body.trim().is_empty() {
                            None
                        } else {
                            Some(draft.body.clone())
                        },
                        formatted: formatted.clone(),
                        all: cp.all,
                        amend: cp.amend,
                        allow_empty: cp.allow_empty,
                        pathspecs: cp.pathspecs.clone(),
                    };
                    let content = format!(
                        "Here is a drafted commit message based on the diff:\n\n```text\n{formatted}\n```\n\nYou can edit and commit it directly below, or ask me to revise the tone, detail level, or focus."
                    );
                    let updated_msg = {
                        let mut inner = session_clone.inner.lock().await;
                        inner.status = "idle".to_owned();
                        inner.updated_at = now_millis();
                        if let LlmHistory::Plain(ref mut hist) = inner.history {
                            hist.push(ChatMessage {
                                role: ChatRole::Assistant,
                                content: formatted,
                            });
                        }
                        if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
                            m.content = content;
                            m.commit_draft = Some(draft_dto);
                            m.timestamp = now_millis();
                            m.clone()
                        } else {
                            UiChatMessageDto {
                                id: assistant_id.clone(),
                                role: "assistant".to_owned(),
                                content,
                                timestamp: now_millis(),
                                tool_calls: Vec::new(),
                                commit_draft: Some(draft_dto),
                                error: None,
                                hint: None,
                            }
                        }
                    };
                    let _ = session_clone
                        .events_tx
                        .send(ChatStreamEvent::AssistantMessage {
                            session_id: session_id.clone(),
                            message: updated_msg,
                        });
                    let _ = session_clone.events_tx.send(ChatStreamEvent::TurnEnd {
                        session_id,
                        status: "idle".to_owned(),
                        repo_may_have_changed: false,
                    });
                }
                Err(err) => {
                    let hint = err.diagnostic_hint().map(ToOwned::to_owned);
                    finish_turn_with_error(
                        &session_clone,
                        &session_id,
                        &assistant_id,
                        format!("Failed to generate commit message: {err}"),
                        hint,
                    )
                    .await;
                }
            }
            *session_clone.active_task.lock().await = None;
        });

        *session.active_task.lock().await = Some(handle.abort_handle());
        Ok(())
    }

    pub async fn send_message(&self, session_id: &str, content: String) -> Result<Value, String> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err("Message cannot be empty.".to_owned());
        }
        let session = self
            .get_session(session_id)
            .await
            .ok_or_else(|| format!("Chat session `{session_id}` not found."))?;

        {
            let inner = session.inner.lock().await;
            if inner.status == "running" {
                return Err(
                    "This session is already processing a response. Wait or cancel first."
                        .to_owned(),
                );
            }
        }

        let user_msg = UiChatMessageDto {
            id: next_msg_id("u"),
            role: "user".to_owned(),
            content: trimmed.to_owned(),
            timestamp: now_millis(),
            tool_calls: Vec::new(),
            commit_draft: None,
            error: None,
            hint: None,
        };
        let assistant_msg = UiChatMessageDto {
            id: next_msg_id("a"),
            role: "assistant".to_owned(),
            content: String::new(),
            timestamp: now_millis(),
            tool_calls: Vec::new(),
            commit_draft: None,
            error: None,
            hint: None,
        };
        let assistant_id = assistant_msg.id.clone();
        let sid = session_id.to_owned();

        // Handle built-in slash commands (/tools, /context, /tool <name> [json])
        if trimmed == "/tools" {
            let reply = {
                let mut inner = session.inner.lock().await;
                inner.messages.push(user_msg.clone());
                let body = if inner.tools.is_empty() {
                    "No MCP tools are attached to this session mode.".to_owned()
                } else {
                    let mut lines = vec![format!("Connected MCP tools ({}):", inner.tools.len())];
                    for t in &inner.tools {
                        lines.push(format!("- `{}`: {}", t.name, t.description));
                    }
                    lines.join("\n")
                };
                let mut am = assistant_msg.clone();
                am.content = body;
                inner.messages.push(am.clone());
                inner.updated_at = now_millis();
                am
            };
            let _ = session.events_tx.send(ChatStreamEvent::TurnStart {
                session_id: sid.clone(),
                user_message: user_msg,
                assistant_message: Box::new(reply.clone()),
            });
            let _ = session.events_tx.send(ChatStreamEvent::AssistantMessage {
                session_id: sid.clone(),
                message: reply.clone(),
            });
            let _ = session.events_tx.send(ChatStreamEvent::TurnEnd {
                session_id: sid,
                status: "idle".to_owned(),
                repo_may_have_changed: false,
            });
            return Ok(json!({ "ok": true, "messageId": reply.id }));
        }

        if trimmed == "/context" {
            let reply = {
                let mut inner = session.inner.lock().await;
                inner.messages.push(user_msg.clone());
                let mut am = assistant_msg.clone();
                am.content = format!(
                    "**Session context**\n- Command: `{}`\n- Summary: {}\n- Model: `{}`\n- MCP server: {}",
                    inner.command_display,
                    inner.context_summary,
                    inner.model_spec,
                    inner.mcp_server_name.as_deref().unwrap_or("none")
                );
                inner.messages.push(am.clone());
                inner.updated_at = now_millis();
                am
            };
            let _ = session.events_tx.send(ChatStreamEvent::TurnStart {
                session_id: sid.clone(),
                user_message: user_msg,
                assistant_message: Box::new(reply.clone()),
            });
            let _ = session.events_tx.send(ChatStreamEvent::AssistantMessage {
                session_id: sid.clone(),
                message: reply.clone(),
            });
            let _ = session.events_tx.send(ChatStreamEvent::TurnEnd {
                session_id: sid,
                status: "idle".to_owned(),
                repo_may_have_changed: false,
            });
            return Ok(json!({ "ok": true, "messageId": reply.id }));
        }

        {
            let mut inner = session.inner.lock().await;
            inner.status = "running".to_owned();
            inner.updated_at = now_millis();
            inner.messages.push(user_msg.clone());
            inner.messages.push(assistant_msg.clone());
        }

        let _ = session.events_tx.send(ChatStreamEvent::TurnStart {
            session_id: sid.clone(),
            user_message: user_msg,
            assistant_message: Box::new(assistant_msg),
        });

        // Direct `/tool <name> [json]` invocation
        if let Some(rest) = trimmed.strip_prefix("/tool ") {
            let rest = rest.trim().to_owned();
            let session_clone = Arc::clone(&session);
            let aid = assistant_id.clone();
            let handle = tokio::spawn(async move {
                run_direct_tool_turn(&session_clone, &sid, &aid, &rest).await;
                *session_clone.active_task.lock().await = None;
            });
            *session.active_task.lock().await = Some(handle.abort_handle());
            return Ok(json!({ "ok": true, "messageId": assistant_id }));
        }

        let prompt_owned = trimmed.to_owned();
        let session_clone = Arc::clone(&session);
        let aid = assistant_id.clone();
        let handle = tokio::spawn(async move {
            run_chat_turn(&session_clone, &sid, &aid, prompt_owned).await;
            *session_clone.active_task.lock().await = None;
        });
        *session.active_task.lock().await = Some(handle.abort_handle());

        Ok(json!({ "ok": true, "messageId": assistant_id }))
    }

    pub async fn execute_commit(
        &self,
        session_id: &str,
        req: ExecuteCommitRequest,
    ) -> Result<ExecuteCommitResponse, String> {
        let _ = self
            .get_session(session_id)
            .await
            .ok_or_else(|| format!("Chat session `{session_id}` not found."))?;
        let msg = req.message.trim();
        if msg.is_empty() {
            return Err("Commit message cannot be empty.".to_owned());
        }

        let repo_dir = self.repo_dir.clone();
        let msg_owned = msg.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            let tmp_dir = TempDir::new("git-scope-chat-commit")
                .map_err(|e| format!("failed to create temp dir: {e}"))?;
            let msg_path = tmp_dir.path().join("COMMIT_MSG");
            std::fs::write(&msg_path, msg_owned.as_bytes())
                .map_err(|e| format!("failed to write commit message: {e}"))?;

            let mut args: Vec<OsString> = vec![
                OsString::from("commit"),
                OsString::from("-F"),
                msg_path.into_os_string(),
            ];
            if req.all {
                args.push(OsString::from("-a"));
            }
            if req.amend {
                args.push(OsString::from("--amend"));
            }
            if req.allow_empty {
                args.push(OsString::from("--allow-empty"));
            }
            let clean_paths: Vec<String> = req
                .pathspecs
                .into_iter()
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect();
            if !clean_paths.is_empty() {
                args.push(OsString::from("--"));
                args.extend(clean_paths.into_iter().map(OsString::from));
            }

            let out = Command::new("git")
                .current_dir(&repo_dir)
                .args(&args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_PAGER", "cat")
                .output()
                .map_err(|e| format!("failed to execute `git commit`: {e}"))?;

            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let combined = format!("{stdout}{stderr}").trim().to_owned();
            if !out.status.success() {
                return Err(if combined.is_empty() {
                    "git commit failed".to_owned()
                } else {
                    combined
                });
            }
            let oid = run_git_text(&repo_dir, &["rev-parse", "HEAD"])
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(ExecuteCommitResponse {
                ok: true,
                oid,
                output: combined,
            })
        })
        .await
        .map_err(|e| format!("commit task failed: {e}"))??;

        Ok(result)
    }
}

async fn run_direct_tool_turn(
    session: &Arc<ChatSession>,
    session_id: &str,
    assistant_id: &str,
    rest: &str,
) {
    let Some(mcp_arc) = session.mcp.as_ref() else {
        finish_turn_with_error(
            session,
            session_id,
            assistant_id,
            "This session mode does not have an MCP tool server attached.".to_owned(),
            None,
        )
        .await;
        return;
    };

    let (name, json_str) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n.trim(), a.trim()),
        None => (rest, "{}"),
    };
    let args_val: Value = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(e) => {
            finish_turn_with_error(
                session,
                session_id,
                assistant_id,
                format!("Invalid JSON arguments for `/tool {name}`: {e}"),
                None,
            )
            .await;
            return;
        }
    };

    let tc_id = next_msg_id("tc");
    let running_tc = UiToolCallDto {
        id: tc_id.clone(),
        name: name.to_owned(),
        arguments: args_val.clone(),
        result: None,
        is_error: false,
        status: "running".to_owned(),
        duration_ms: None,
    };
    {
        let mut inner = session.inner.lock().await;
        if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
            m.tool_calls.push(running_tc.clone());
        }
    }
    let _ = session.events_tx.send(ChatStreamEvent::ToolCallStart {
        session_id: session_id.to_owned(),
        message_id: assistant_id.to_owned(),
        tool_call: running_tc,
    });

    let started = Instant::now();
    let res = {
        let mut mcp = mcp_arc.lock().await;
        match mcp.call_tool(name, args_val.clone()).await {
            Ok(r) => r,
            Err(e) => McpToolCallResult {
                text: format!("MCP tool invocation error: {e}"),
                is_error: true,
            },
        }
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let done_tc = UiToolCallDto {
        id: tc_id.clone(),
        name: name.to_owned(),
        arguments: args_val,
        result: Some(res.text.clone()),
        is_error: res.is_error,
        status: if res.is_error {
            "error".to_owned()
        } else {
            "done".to_owned()
        },
        duration_ms: Some(elapsed_ms),
    };

    let content = format!("```text\n{}\n```", res.text);
    let (updated_msg, mode) = {
        let mut inner = session.inner.lock().await;
        inner.status = "idle".to_owned();
        inner.updated_at = now_millis();
        let mode = inner.mode;
        let msg = if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
            if let Some(slot) = m.tool_calls.iter_mut().find(|t| t.id == tc_id) {
                *slot = done_tc.clone();
            }
            m.content = content;
            m.timestamp = now_millis();
            m.clone()
        } else {
            UiChatMessageDto {
                id: assistant_id.to_owned(),
                role: "assistant".to_owned(),
                content,
                timestamp: now_millis(),
                tool_calls: vec![done_tc.clone()],
                commit_draft: None,
                error: None,
                hint: None,
            }
        };
        (msg, mode)
    };

    let _ = session.events_tx.send(ChatStreamEvent::ToolCallEnd {
        session_id: session_id.to_owned(),
        message_id: assistant_id.to_owned(),
        tool_call: done_tc,
    });
    let _ = session.events_tx.send(ChatStreamEvent::AssistantMessage {
        session_id: session_id.to_owned(),
        message: updated_msg,
    });
    let _ = session.events_tx.send(ChatStreamEvent::TurnEnd {
        session_id: session_id.to_owned(),
        status: "idle".to_owned(),
        repo_may_have_changed: matches!(
            mode,
            ChatMode::General | ChatMode::Mergetool | ChatMode::Review
        ),
    });
}

async fn run_chat_turn(
    session: &Arc<ChatSession>,
    session_id: &str,
    assistant_id: &str,
    user_prompt: String,
) {
    // Snapshot what we need without holding the lock across awaits.
    let (is_tool_mode, mode, temperature, max_bytes, tools, mut tool_msgs, mut plain_msgs) = {
        let mut inner = session.inner.lock().await;
        let max_bytes = inner.max_bytes;
        let mode = inner.mode;
        let temperature = inner.temperature;
        let tools_clone = inner.tools.clone();
        match inner.history {
            LlmHistory::Tool(ref mut msgs) => {
                msgs.push(ToolChatMessage::User {
                    content: user_prompt.clone(),
                });
                trim_tool_history(msgs, max_bytes.saturating_mul(2));
                (
                    true,
                    mode,
                    temperature,
                    max_bytes,
                    tools_clone,
                    msgs.clone(),
                    Vec::new(),
                )
            }
            LlmHistory::Plain(ref mut msgs) => {
                msgs.push(ChatMessage {
                    role: ChatRole::User,
                    content: user_prompt.clone(),
                });
                crate::chat::trim_chat_history(msgs, max_bytes);
                (
                    false,
                    mode,
                    temperature,
                    max_bytes,
                    Vec::new(),
                    Vec::new(),
                    msgs.clone(),
                )
            }
        }
    };

    if is_tool_mode {
        let Some(mcp_arc) = session.mcp.as_ref() else {
            finish_turn_with_error(
                session,
                session_id,
                assistant_id,
                "MCP tool server is not connected.".to_owned(),
                None,
            )
            .await;
            return;
        };

        let mut any_tool_called = false;
        for _round in 0..MAX_MCP_TOOL_ROUNDS {
            let resp = match session
                .model
                .chat_with_tools(ToolChatRequest {
                    messages: tool_msgs.clone(),
                    tools: tools.clone(),
                    temperature,
                })
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    let hint = e.diagnostic_hint().map(ToOwned::to_owned);
                    finish_turn_with_error(
                        session,
                        session_id,
                        assistant_id,
                        format!("Chat request failed: {e}"),
                        hint,
                    )
                    .await;
                    return;
                }
            };

            if resp.tool_calls.is_empty() {
                tool_msgs.push(ToolChatMessage::Assistant {
                    content: resp.content.clone(),
                    tool_calls: Vec::new(),
                });
                let updated_msg = {
                    let mut inner = session.inner.lock().await;
                    inner.status = "idle".to_owned();
                    inner.updated_at = now_millis();
                    inner.history = LlmHistory::Tool(tool_msgs);
                    if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
                        m.content = resp.content;
                        m.timestamp = now_millis();
                        m.clone()
                    } else {
                        UiChatMessageDto {
                            id: assistant_id.to_owned(),
                            role: "assistant".to_owned(),
                            content: resp.content,
                            timestamp: now_millis(),
                            tool_calls: Vec::new(),
                            commit_draft: None,
                            error: None,
                            hint: None,
                        }
                    }
                };
                let _ = session.events_tx.send(ChatStreamEvent::AssistantMessage {
                    session_id: session_id.to_owned(),
                    message: updated_msg,
                });
                let _ = session.events_tx.send(ChatStreamEvent::TurnEnd {
                    session_id: session_id.to_owned(),
                    status: "idle".to_owned(),
                    repo_may_have_changed: any_tool_called
                        && matches!(
                            mode,
                            ChatMode::General | ChatMode::Mergetool | ChatMode::Review
                        ),
                });
                return;
            }

            any_tool_called = true;
            let calls = resp.tool_calls.clone();
            tool_msgs.push(ToolChatMessage::Assistant {
                content: resp.content,
                tool_calls: calls.clone(),
            });

            for call in calls {
                let ui_tc_id = next_msg_id("tc");
                let running_tc = UiToolCallDto {
                    id: ui_tc_id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    result: None,
                    is_error: false,
                    status: "running".to_owned(),
                    duration_ms: None,
                };
                {
                    let mut inner = session.inner.lock().await;
                    inner.updated_at = now_millis();
                    if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
                        m.tool_calls.push(running_tc.clone());
                    }
                }
                let _ = session.events_tx.send(ChatStreamEvent::ToolCallStart {
                    session_id: session_id.to_owned(),
                    message_id: assistant_id.to_owned(),
                    tool_call: running_tc,
                });

                let started = Instant::now();
                let res = {
                    let mut mcp = mcp_arc.lock().await;
                    match mcp.call_tool(&call.name, call.arguments.clone()).await {
                        Ok(r) => r,
                        Err(err) => McpToolCallResult {
                            text: format!("MCP tool invocation error: {err}"),
                            is_error: true,
                        },
                    }
                };
                let elapsed_ms = started.elapsed().as_millis() as u64;

                let done_tc = UiToolCallDto {
                    id: ui_tc_id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments,
                    result: Some(res.text.clone()),
                    is_error: res.is_error,
                    status: if res.is_error {
                        "error".to_owned()
                    } else {
                        "done".to_owned()
                    },
                    duration_ms: Some(elapsed_ms),
                };
                {
                    let mut inner = session.inner.lock().await;
                    inner.updated_at = now_millis();
                    if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
                        if let Some(slot) = m.tool_calls.iter_mut().find(|t| t.id == ui_tc_id) {
                            *slot = done_tc.clone();
                        }
                    }
                }
                let _ = session.events_tx.send(ChatStreamEvent::ToolCallEnd {
                    session_id: session_id.to_owned(),
                    message_id: assistant_id.to_owned(),
                    tool_call: done_tc,
                });

                tool_msgs.push(ToolChatMessage::ToolResult {
                    tool_call_id: call.id,
                    tool_name: call.name,
                    content: res.text,
                    is_error: res.is_error,
                });
            }
        }

        finish_turn_with_error(
            session,
            session_id,
            assistant_id,
            format!(
                "Exceeded maximum MCP tool rounds ({MAX_MCP_TOOL_ROUNDS}) without a final answer."
            ),
            None,
        )
        .await;
    } else {
        match session
            .model
            .chat(ChatRequest {
                messages: plain_msgs.clone(),
                temperature,
            })
            .await
        {
            Ok(reply) => {
                plain_msgs.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: reply.clone(),
                });
                crate::chat::trim_chat_history(&mut plain_msgs, max_bytes);

                let updated_msg = {
                    let mut inner = session.inner.lock().await;
                    inner.status = "idle".to_owned();
                    inner.updated_at = now_millis();
                    inner.history = LlmHistory::Plain(plain_msgs);
                    let commit_draft = if inner.mode == ChatMode::Commit {
                        inner.commit_params.as_ref().map(|cp| {
                            let cleaned = extract_commit_message_candidate(&reply);
                            let mut lines = cleaned.lines();
                            let subject = lines.next().unwrap_or("").trim().to_owned();
                            let rest: String =
                                lines.collect::<Vec<_>>().join("\n").trim().to_owned();
                            CommitDraftDto {
                                subject,
                                body: if rest.is_empty() { None } else { Some(rest) },
                                formatted: cleaned,
                                all: cp.all,
                                amend: cp.amend,
                                allow_empty: cp.allow_empty,
                                pathspecs: cp.pathspecs.clone(),
                            }
                        })
                    } else {
                        None
                    };
                    if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
                        m.content = reply;
                        m.commit_draft = commit_draft;
                        m.timestamp = now_millis();
                        m.clone()
                    } else {
                        UiChatMessageDto {
                            id: assistant_id.to_owned(),
                            role: "assistant".to_owned(),
                            content: reply,
                            timestamp: now_millis(),
                            tool_calls: Vec::new(),
                            commit_draft,
                            error: None,
                            hint: None,
                        }
                    }
                };
                let _ = session.events_tx.send(ChatStreamEvent::AssistantMessage {
                    session_id: session_id.to_owned(),
                    message: updated_msg,
                });
                let _ = session.events_tx.send(ChatStreamEvent::TurnEnd {
                    session_id: session_id.to_owned(),
                    status: "idle".to_owned(),
                    repo_may_have_changed: false,
                });
            }
            Err(e) => {
                let hint = e.diagnostic_hint().map(ToOwned::to_owned);
                finish_turn_with_error(
                    session,
                    session_id,
                    assistant_id,
                    format!("Chat request failed: {e}"),
                    hint,
                )
                .await;
            }
        }
    }
}

async fn finish_turn_with_error(
    session: &Arc<ChatSession>,
    session_id: &str,
    assistant_id: &str,
    error: String,
    hint: Option<String>,
) {
    {
        let mut inner = session.inner.lock().await;
        inner.status = "error".to_owned();
        inner.updated_at = now_millis();
        if let Some(m) = inner.messages.iter_mut().find(|m| m.id == assistant_id) {
            m.error = Some(error.clone());
            m.hint = hint.clone();
            m.timestamp = now_millis();
        }
    }
    let _ = session.events_tx.send(ChatStreamEvent::TurnError {
        session_id: session_id.to_owned(),
        message_id: assistant_id.to_owned(),
        error,
        hint,
    });
    let _ = session.events_tx.send(ChatStreamEvent::TurnEnd {
        session_id: session_id.to_owned(),
        status: "error".to_owned(),
        repo_may_have_changed: false,
    });
}

// ---------------------------------------------------------------------------
// SSE HTTP Stream Handler
// ---------------------------------------------------------------------------

pub async fn write_chat_sse_stream(
    stream: &mut TcpStream,
    session: Arc<ChatSession>,
) -> std::io::Result<()> {
    let header = "HTTP/1.1 200 OK\r\n\
        Content-Type: text/event-stream; charset=utf-8\r\n\
        Cache-Control: no-store, no-transform\r\n\
        X-Content-Type-Options: nosniff\r\n\
        Referrer-Policy: no-referrer\r\n\
        Cross-Origin-Resource-Policy: same-origin\r\n\
        Connection: keep-alive\r\n\
        X-Accel-Buffering: no\r\n\r\n";
    stream.write_all(header.as_bytes()).await?;
    stream.flush().await?;

    // Subscribe before snapshotting so we never miss an event between snapshot and loop.
    let mut rx = session.subscribe();
    let snapshot = session.detail().await;
    write_sse_event(stream, &ChatStreamEvent::Snapshot(snapshot)).await?;

    loop {
        match tokio::time::timeout(Duration::from_secs(15), rx.recv()).await {
            Ok(Ok(ev)) => {
                if write_sse_event(stream, &ev).await.is_err() {
                    break;
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                let snap = session.detail().await;
                if write_sse_event(stream, &ChatStreamEvent::Snapshot(snap))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
            Err(_) => {
                if stream.write_all(b": keepalive\n\n").await.is_err() {
                    break;
                }
                if stream.flush().await.is_err() {
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn write_sse_event(stream: &mut TcpStream, event: &ChatStreamEvent) -> std::io::Result<()> {
    let name = event.event_name();
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_owned());
    let frame = format!("event: {name}\ndata: {data}\n\n");
    stream.write_all(frame.as_bytes()).await?;
    stream.flush().await
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn connect_mcp(
    repo_dir: PathBuf,
    toolset: McpToolset,
) -> Result<(McpLogClient, String, Vec<ToolDefinition>), String> {
    let mut client = McpLogClient::connect_toolset(repo_dir, toolset).await?;
    let tools = client.list_tools().await?;
    let server_label = {
        let (srv_name, srv_ver) = client.server_info();
        format!("{srv_name} v{srv_ver}")
    };
    Ok((client, server_label, tools))
}

type BuiltModels = (String, Arc<dyn ChatModel>, Option<Arc<dyn SemanticModel>>);

fn build_models(
    config: &ScopeConfigManager,
    explicit_model: Option<&str>,
    default_model: Option<&str>,
    replay_path: Option<&Path>,
    record_path: Option<&Path>,
    usage_tracker: &Arc<UsageTracker>,
) -> Result<BuiltModels, String> {
    if let Some(rp) = replay_path {
        let replay = ReplayModel::from_jsonl_file(rp)
            .map_err(|e| format!("failed to load replay cassette '{}': {e}", rp.display()))?
            .with_usage_tracker(Arc::clone(usage_tracker));
        let label = format!("replay::{}", rp.display());
        if let Some(rec) = record_path {
            let m = Arc::new(RecordingModel::new(replay, rec));
            return Ok((label, m.clone(), Some(m)));
        }
        let m = Arc::new(replay);
        return Ok((label, m.clone(), Some(m)));
    }

    let chosen = explicit_model.or(default_model).ok_or_else(|| {
        "No LLM model configured. Enter a model (e.g. `anthropic::claude-sonnet-4-5`, `openai::gpt-4.1`, `gemini::gemini-2.5-pro`, `ollama::qwen2.5-coder`) or set `untangle.model` in the Config tab."
            .to_owned()
    })?;

    let live = config
        .build_provider_model(chosen)
        .map_err(|e| e.to_string())?
        .with_usage_tracker(Arc::clone(usage_tracker));
    if let Some(rec) = record_path {
        let m = Arc::new(RecordingModel::new(live, rec));
        Ok((chosen.to_owned(), m.clone(), Some(m)))
    } else {
        let m = Arc::new(live);
        Ok((chosen.to_owned(), m.clone(), Some(m)))
    }
}

struct CapturedOutput {
    command_display: String,
    exit_code: i32,
    context_text: String,
    total_bytes: usize,
    truncated: bool,
}

fn capture_git_in_dir(
    repo_dir: &Path,
    args: &[String],
    max_bytes: usize,
) -> Result<CapturedOutput, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;

    let exit_code = out.status.code().unwrap_or(1);
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let stderr_str = String::from_utf8_lossy(&out.stderr);

    let mut combined = String::new();
    if !stdout_str.is_empty() {
        combined.push_str(&stdout_str);
    }
    if !stderr_str.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("--- stderr ---\n");
        combined.push_str(&stderr_str);
    }

    let total_bytes = combined.len();
    let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
    let mut context_text = prefix.to_owned();
    if truncated {
        context_text.push_str(&format!(
            "\n[... output truncated at {max_bytes} bytes; total {total_bytes} bytes ...]"
        ));
    }

    Ok(CapturedOutput {
        command_display: format!("git {}", args.join(" ")),
        exit_code,
        context_text,
        total_bytes,
        truncated,
    })
}

fn capture_diff_overview_in_dir(
    repo_dir: &Path,
    scope: &DiffScope,
    raw_diff_args: &[String],
    max_bytes: usize,
) -> Result<CapturedOutput, String> {
    if scope.user_requested_summary_only {
        let mut full = vec!["diff".to_owned()];
        full.extend(raw_diff_args.iter().cloned());
        return capture_git_in_dir(repo_dir, &full, max_bytes);
    }

    let mut stat_args = scope.diff_base_args();
    stat_args.insert(1, "--stat".to_owned());
    stat_args.insert(2, "--summary".to_owned());
    scope.append_scoped_path(&mut stat_args, None)?;

    let stat_out = Command::new("git")
        .current_dir(repo_dir)
        .args(&stat_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("failed to execute `git diff`: {e}"))?;

    let exit_code = stat_out.status.code().unwrap_or(1);
    let stat_stdout = String::from_utf8_lossy(&stat_out.stdout);
    let stat_stderr = String::from_utf8_lossy(&stat_out.stderr);

    if !stat_out.status.success() {
        let mut combined = String::new();
        if !stat_stdout.is_empty() {
            combined.push_str(&stat_stdout);
        }
        if !stat_stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str("--- stderr ---\n");
            combined.push_str(&stat_stderr);
        }
        let total_bytes = combined.len();
        let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
        let mut context_text = prefix.to_owned();
        if truncated {
            context_text.push_str(&format!(
                "\n[... output truncated at {max_bytes} bytes; total {total_bytes} bytes ...]"
            ));
        }
        return Ok(CapturedOutput {
            command_display: scope.command_display.clone(),
            exit_code,
            context_text,
            total_bytes,
            truncated,
        });
    }

    let mut patch_args = scope.diff_base_args();
    scope.append_scoped_path(&mut patch_args, None)?;
    let patch_text = Command::new("git")
        .current_dir(repo_dir)
        .args(&patch_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let mut combined = String::new();
    if !stat_stdout.trim().is_empty() {
        combined.push_str("=== Diff overview (--stat --summary) ===\n");
        combined.push_str(&stat_stdout);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !patch_text.trim().is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n=== Diff patch ===\n");
        }
        combined.push_str(&patch_text);
    } else if combined.trim().is_empty() {
        combined.push_str("(no differences)\n");
    }

    let total_bytes = combined.len();
    let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
    let mut context_text = prefix.to_owned();
    if truncated {
        context_text.push_str(&format!(
            "\n[... diff overview/patch truncated at {max_bytes} bytes; total {total_bytes} bytes — use MCP diff tools to inspect specific files/hunks ...]"
        ));
    }

    Ok(CapturedOutput {
        command_display: scope.command_display.clone(),
        exit_code,
        context_text,
        total_bytes,
        truncated,
    })
}

fn run_git_text(repo_dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_git_owned(repo_dir: &Path, args: &[String]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn trim_tool_history(messages: &mut Vec<ToolChatMessage>, max_history_bytes: usize) {
    while messages.len() > 6 {
        let conv_bytes: usize = messages[2..]
            .iter()
            .map(|m| match m {
                ToolChatMessage::System { content } | ToolChatMessage::User { content } => {
                    content.len()
                }
                ToolChatMessage::Assistant { content, .. } => content.len(),
                ToolChatMessage::ToolResult { content, .. } => content.len(),
            })
            .sum();
        if conv_bytes <= max_history_bytes {
            break;
        }
        messages.remove(2);
        while matches!(messages.get(2), Some(ToolChatMessage::ToolResult { .. })) {
            messages.remove(2);
        }
    }
}

fn extract_commit_message_candidate(reply: &str) -> String {
    // If the assistant wrapped the revised message in a fenced code block, extract it.
    if let Some(start) = reply.find("```") {
        let after = &reply[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
        if let Some(end) = after[body_start..].find("```") {
            let block = after[body_start..body_start + end].trim();
            if !block.is_empty() {
                return block.to_owned();
            }
        }
    }
    reply.trim().to_owned()
}

fn split_shell_args(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;

    for ch in input.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                c => {
                    cur.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("Unclosed quote in arguments.".to_owned());
    }
    if in_token {
        tokens.push(cur);
    }
    Ok(tokens)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_msg_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{seq}")
}
