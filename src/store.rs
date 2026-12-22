//! Conversations kept in the plugin's storage, one record per chat.
//!
//! Storage survives restarts and idle reclaim, so the panel reopens on the
//! same conversation. Values are JSON; the transcript is capped so one chat
//! cannot use up the 64 MiB budget on its own.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_CHATS_PER_PROJECT: usize = 40;
const MAX_MESSAGES: usize = 300;
const MAX_TOOL_OUTPUT: usize = 16 * 1024;
const TRUNCATION_SUFFIX: &str = "\n… (truncated)";
/// Default cap on one reply's text (and thinking), in bytes: the schema's
/// `maxOutputKb` default of 512 KiB. The live limit is configurable through
/// `set_max_message_text`.
pub const DEFAULT_MAX_MESSAGE_TEXT: usize = 512 * 1024;
static MAX_MESSAGE_TEXT_LIMIT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_MESSAGE_TEXT);

/// Sets the reply cap the plugin enforces (from the `maxOutputKb` setting).
pub fn set_max_message_text(bytes: usize) {
    MAX_MESSAGE_TEXT_LIMIT.store(bytes.max(1024), std::sync::atomic::Ordering::Relaxed);
}

/// The current reply cap, in bytes.
pub fn max_message_text() -> usize {
    MAX_MESSAGE_TEXT_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub input: String,
    #[serde(default)]
    pub output: String,
    /// `running`, `completed` or `error`.
    #[serde(default)]
    pub status: String,
    /// Which stretch of tool calls this call belongs to. Calls made with no
    /// reply text between them carry the same number and group under one
    /// heading in the panel, so a run of commands reads as one step. Each call
    /// keeps its own row inside that stretch (its own finish marker), so a
    /// finished command's ✓ is never replaced by the next command's spinner.
    /// When the reply moves, the next call opens a new stretch. `None` on a
    /// call stored before the field existed: it gets a row of its own rather
    /// than joining a stretch it never ran with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
}

/// One model a provider serves, with the details the panel needs to render it
/// and to know what the CLI can ask of it. The model's name is the only
/// required field; the rest may come from the API, a known-model preset, or
/// the user.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModel {
    pub name: String,
    /// Context window in tokens, when known.
    #[serde(default)]
    pub context_window: Option<u32>,
    /// Longest single output in tokens, when known.
    #[serde(default)]
    pub max_output: Option<u32>,
    /// Thinking levels this model supports (off, low, medium, high, max).
    /// Empty means the panel offers its default set.
    #[serde(default)]
    pub thinking: Vec<String>,
    /// Whether the model accepts image input. On by default, including for
    /// models saved before this flag existed.
    #[serde(default = "yes")]
    pub images: bool,
    /// Disabled models stay configured but are not offered in the picker.
    #[serde(default = "yes")]
    pub enabled: bool,
}

impl Default for ProviderModel {
    fn default() -> Self {
        Self {
            name: String::new(),
            context_window: None,
            max_output: None,
            thinking: Vec::new(),
            images: true,
            enabled: true,
        }
    }
}

fn yes() -> bool {
    true
}

/// Fills the context/output limits a saved or imported model left unset with
/// the panel's defaults, so every provider model carries a usable window.
fn model_with_defaults(mut model: ProviderModel) -> ProviderModel {
    if model.context_window.is_none() {
        model.context_window = Some(crate::models::DEFAULT_CONTEXT_WINDOW);
    }
    if model.max_output.is_none() {
        model.max_output = Some(crate::models::DEFAULT_MAX_OUTPUT);
    }
    model
}

/// Old providers stored models as plain strings; accept both shapes so a
/// saved configuration from an earlier version keeps working.
fn deserialize_models<'de, D>(deserializer: D) -> Result<Vec<ProviderModel>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|item| match item {
            serde_json::Value::String(name) if !name.trim().is_empty() => Some(ProviderModel {
                name,
                enabled: true,
                ..ProviderModel::default()
            }),
            serde_json::Value::String(_) => None,
            other => serde_json::from_value::<ProviderModel>(other).ok(),
        })
        .map(model_with_defaults)
        .filter(|model| !model.name.trim().is_empty())
        .collect())
}

fn default_api_format() -> String {
    "openai-chat-completions".into()
}

/// A shared endpoint configuration: one API base URL, one key, and the models
/// it serves. Agents select a provider instead of repeating the same values.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    /// The key itself is kept in plugin storage; it never reaches the page
    /// after being saved, and the page only shows whether it is set.
    #[serde(default)]
    pub api_key: String,
    /// The API dialect the endpoint speaks (openai-chat-completions,
    /// openai-responses, anthropic-messages, google-generative-ai,
    /// google-interactions).
    #[serde(default = "default_api_format")]
    pub api_format: String,
    /// Further dialects the same endpoint also serves. A local gateway or a
    /// proxy commonly speaks several at once — OpenAI Responses on
    /// `/v1/responses` and Anthropic Messages on `/v1/messages` — and without
    /// this an agent that only parses one of them could not use the provider at
    /// all, which is what made Claude Code unable to reach a router configured
    /// for OpenAI. The first entry stays the primary format used to fetch models.
    #[serde(default)]
    pub extra_formats: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_models")]
    pub models: Vec<ProviderModel>,
    /// Whether agents may select this configuration. Disabling keeps the key,
    /// the endpoint and the model list in place while taking it out of every
    /// picker, which is what "turn this off for now" means without deleting it.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl Provider {
    /// Every API dialect this endpoint serves: its primary format plus any
    /// extra ones the user marked.
    pub fn formats(&self) -> Vec<&str> {
        std::iter::once(self.api_format.as_str())
            .chain(self.extra_formats.iter().map(String::as_str))
            .collect()
    }

    /// Whether this configuration may be used at all: a disabled one keeps its
    /// settings but is offered nowhere, so turning it off is reversible without
    /// deleting the key.
    pub fn is_usable(&self) -> bool {
        self.enabled
    }

    /// Whether an agent that parses `agent_formats` can talk to this endpoint.
    ///
    /// An empty list means the CLI takes no provider at all — its auth is its
    /// own account login — so no endpoint is served for it.
    pub fn serves(&self, agent_formats: &[&str]) -> bool {
        self.is_usable()
            && !agent_formats.is_empty()
            && self
                .formats()
                .iter()
                .any(|format| agent_formats.contains(format))
    }

    /// The dialect this endpoint is used over for an agent that parses
    /// `agent_formats`, or `None` when the two share none.
    ///
    /// A gateway may speak more than one dialect, so the order is deliberate:
    /// the format the user picked for this agent wins while it is one the agent
    /// parses, then the provider's primary format, then any extra one. That
    /// keeps an untouched setup on the provider's own format while still
    /// letting a Codex tab talk over Responses and a ZCode tab over Anthropic
    /// Messages from the same entry.
    pub fn dialect_for(&self, agent_formats: &[&str], picked: Option<&str>) -> Option<String> {
        if !self.serves(agent_formats) {
            return None;
        }
        let compatible = |format: &str| agent_formats.contains(&format);
        if let Some(picked) = picked.filter(|picked| !picked.is_empty()) {
            if self.formats().contains(&picked) && compatible(picked) {
                return Some(picked.to_owned());
            }
        }
        if compatible(&self.api_format) {
            return Some(self.api_format.clone());
        }
        self.extra_formats
            .iter()
            .find(|format| compatible(format.as_str()))
            .cloned()
    }
}

/// One file a turn changed, for the chat's change card.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub path: String,
    /// `added`, `modified`, `deleted` or `renamed`.
    pub status: String,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    /// Whether this instance holds the file's pre-image, so the page may offer
    /// "compare" and "revert". The text itself is kept beside the chat (see
    /// `change_text`), not in the transcript, so a chat reopened in a fresh
    /// plugin instance still compares and reverts without carrying the files'
    /// contents into every snapshot.
    #[serde(default)]
    pub can_diff: bool,
    #[serde(default)]
    pub can_revert: bool,
}

/// What one turn consumed, as the agent reported it.
///
/// Kept on the message so the panel can show it after the fact and a reopened
/// chat still has it. The counts are the turn's own: a CLI that reports per
/// API call is summed by the plugin, one that reports whole-turn totals
/// replaces them (see `parsers::Usage::whole_turn`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsage {
    /// Prompt tokens billed at the full rate (no cache).
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    /// Reasoning tokens, already included in `output`.
    #[serde(default)]
    pub reasoning: u64,
    /// The whole prompt the latest request sent, as that dialect counts it.
    ///
    /// Not always `input + cache_read + cache_write`: Anthropic's `input`
    /// excludes the cache, ZCode's and the AI SDK's counts include it. The
    /// parser fills this in, so the panel never has to re-derive the total and
    /// risk counting the cache twice.
    #[serde(default)]
    pub prompt: u64,
    /// Prompt size of the latest request: the context this turn left behind.
    #[serde(default)]
    pub context: u64,
    /// The model's window, when the agent named it.
    #[serde(default)]
    pub context_window: Option<u64>,
    /// Wall-clock time the turn took, in milliseconds.
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Time spent actually generating output (first token to last token of each
    /// model step, with tool waits between steps excluded), in milliseconds.
    /// The speed figure is output tokens over this window, so waiting on tools
    /// does not drag it down.
    #[serde(default)]
    pub decode_ms: u64,
    /// Time from the turn starting to its first output token, in milliseconds.
    #[serde(default)]
    pub ttft_ms: u64,
}

impl TurnUsage {
    pub fn is_empty(&self) -> bool {
        self.input == 0
            && self.output == 0
            && self.cache_read == 0
            && self.cache_write == 0
            && self.prompt == 0
            && self.context == 0
    }
}

/// One stretch of a reply, in the order it happened: a reasoning round, a
/// stretch of reply text, or a group of tool calls. A turn that thinks, writes,
/// runs tools and thinks again keeps each stretch here, so the panel can draw
/// a separate fold or bubble per round instead of one fold above one bubble.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    /// `thinking`, `text` or `tools`.
    pub kind: String,
    /// The stretch's text; empty for `tools`.
    #[serde(default)]
    pub text: String,
    /// For `tools`: the `Tool::group` the calls in this stretch carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
}

/// One step of an agent's plan/todo list, normalized across the CLIs that
/// report one: Claude Code / CodeBuddy's TodoWrite and structured TaskCreate /
/// TaskUpdate, Codex's update_plan, and ZCode/OpenCode's todo tools all land in
/// this shape so the panel can draw one list for every agent.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    #[serde(default)]
    pub id: String,
    pub content: String,
    /// `pending`, `in_progress`, `completed`, `skipped` or `failed`.
    #[serde(default = "default_todo_status")]
    pub status: String,
    /// Task ids this step waits on, when the agent reports them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
}

fn default_todo_status() -> String {
    "pending".into()
}

/// One subagent a turn launched (Claude Code's Agent/Task tool, Codex's
/// spawn_agent/collab activity, OpenCode/Pi/ZCode's task tool). Kept on the
/// chat so the panel can list running and finished subagents, and so a
/// reopened conversation still shows them.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Subagent {
    /// The tool call id that launched it (the stable key of the row).
    pub id: String,
    /// The runtime agent/thread id, when the CLI names one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_id: String,
    /// Agent type (`Explore`, `Plan`, a Codex nickname…).
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub prompt: String,
    /// `running`, `completed` or `error`.
    #[serde(default = "default_subagent_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub result: String,
    #[serde(default)]
    pub started_at: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub tokens: u64,
    /// Output tokens this subagent produced so far (including any live estimate
    /// from its streamed text), for the live speed figure.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub output_tokens: u64,
    /// Time this subagent spent generating output, tool waits excluded, in ms.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub decode_ms: u64,
    /// True while `tokens`/`output_tokens` include output estimated from
    /// streamed text rather than only provider-reported counts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub live_estimated: bool,
    #[serde(default)]
    pub tools: u64,
    /// True for background agents whose launch result only acknowledges the
    /// start; they stay running until a task notification settles them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
}

fn default_subagent_status() -> String {
    "running".into()
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One file/image attached to a user message. The bytes live in the plugin's
/// private directory; the page resolves an image's `path` through the
/// `attachment-data` operation when it needs to draw it after a reload.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageAttachment {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub image: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    /// `user` or `assistant`.
    pub role: String,
    #[serde(default)]
    pub text: String,
    /// User-facing text for a user message whose `text` carries the generated
    /// attachment reference lines for the model. Absent on older messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
    /// Files/images attached to this user message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<MessageAttachment>,
    #[serde(default)]
    pub thinking: String,
    /// The reply as ordered stretches. `text` and `thinking` above stay the
    /// concatenation of their kinds, for prompts, usage checks and older
    /// readers; this list is what the panel draws block by block. Chats saved
    /// before the field existed read empty and the panel falls back to one
    /// fold above one bubble.
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default)]
    pub tools: Vec<Tool>,
    /// Files this turn changed, when the agent's tool calls name them.
    #[serde(default)]
    pub changes: Vec<Change>,
    /// Tokens this turn used, when the agent reported them.
    #[serde(default)]
    pub usage: Option<TurnUsage>,
    pub ts: u64,
    /// Unix time (ms) the turn started. Stored so a reopened chat can still
    /// report how long the turn worked, instead of relying on page-measured
    /// timestamps that vanish with the web view.
    #[serde(default)]
    pub started_at: u64,
    /// Unix time (ms) the turn settled (done, error or cancelled).
    #[serde(default)]
    pub finished_at: u64,
    /// `streaming`, `done`, `error` or `cancelled`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: String,
    /// The agent that produced this reply, recorded when the turn starts. A
    /// chat whose agent was switched keeps each earlier reply attributed to the
    /// agent that actually wrote it — without this the panel fell back to the
    /// chat's current agent and relabelled every past answer.
    #[serde(default)]
    pub agent: String,
}

impl Message {
    pub fn user(id: String, text: String) -> Self {
        Self {
            id,
            role: "user".into(),
            text,
            display_text: None,
            attachments: Vec::new(),
            thinking: String::new(),
            segments: Vec::new(),
            tools: Vec::new(),
            changes: Vec::new(),
            usage: None,
            ts: now(),
            started_at: 0,
            finished_at: 0,
            status: "done".into(),
            error: String::new(),
            agent: String::new(),
        }
    }

    pub fn assistant(id: String) -> Self {
        Self {
            id,
            role: "assistant".into(),
            text: String::new(),
            display_text: None,
            attachments: Vec::new(),
            thinking: String::new(),
            segments: Vec::new(),
            tools: Vec::new(),
            changes: Vec::new(),
            usage: None,
            ts: now(),
            started_at: now_ms(),
            finished_at: 0,
            status: "streaming".into(),
            error: String::new(),
            agent: String::new(),
        }
    }

    /// Keeps one message within its size caps.
    pub fn trim(&mut self) {
        let limit = max_message_text();
        if self.text.len() > limit {
            // Attachment reference lines live at the tail of a user message's
            // model-facing text. Keep them when the body is capped so the model
            // still receives the attached file paths.
            let (body, references) = split_attachment_references(&self.text);
            let body = body.to_owned();
            let references = references.to_owned();
            if !body.is_empty() && !references.is_empty() {
                let separator = "\n\n";
                let fixed = references.len() + separator.len();
                if fixed + TRUNCATION_SUFFIX.len() < limit {
                    let mut body = body;
                    truncate(&mut body, limit - fixed - TRUNCATION_SUFFIX.len());
                    self.text = format!("{body}{separator}{references}");
                } else {
                    truncate(&mut self.text, limit);
                }
            } else {
                // A reference spliced at the composer caret can sit mid-text
                // instead of on a trailing line; preserve those too.
                let (stripped, refs) = strip_attachment_references(&self.text);
                if !refs.is_empty() && !stripped.trim().is_empty() {
                    let references = refs.join("\n");
                    let separator = "\n\n";
                    let fixed = references.len() + separator.len();
                    if fixed + TRUNCATION_SUFFIX.len() < limit {
                        let mut body = stripped;
                        truncate(&mut body, limit - fixed - TRUNCATION_SUFFIX.len());
                        let body = body.trim_end();
                        self.text = format!("{body}{separator}{references}");
                    } else {
                        truncate(&mut self.text, limit);
                    }
                } else {
                    truncate(&mut self.text, limit);
                }
            }
        }
        if let Some(display) = self.display_text.as_mut() {
            truncate(display, limit);
        }
        truncate(&mut self.thinking, limit);
        trim_segments(&mut self.segments, limit);
        for tool in &mut self.tools {
            truncate(&mut tool.input, MAX_TOOL_OUTPUT);
            truncate(&mut tool.output, MAX_TOOL_OUTPUT);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub agent: String,
    pub permission: String,
    /// The model this conversation asks for, when the CLI takes one.
    #[serde(default)]
    pub model: Option<String>,
    /// The thinking effort this conversation asks for.
    #[serde(default)]
    pub thinking: Option<String>,
    /// The agent's own session id, to resume the conversation with it.
    #[serde(default)]
    pub native_session: Option<String>,
    /// The provider the native session was created under (`None`: the CLI's own
    /// login). A CLI pins a thread to the provider that made it — Codex refuses
    /// to resume one under a different provider ("Cannot change this thread's
    /// model provider from `openai` to `agent-gui`") — so a changed provider
    /// starts a new thread instead of resuming that one.
    #[serde(default)]
    pub native_provider: Option<String>,
    pub updated: u64,
    pub messages: Vec<Message>,
    /// The latest plan/todo list the agent reported in this chat.
    #[serde(default)]
    pub todos: Vec<TodoItem>,
    /// The subagents launched in this chat, newest last.
    #[serde(default)]
    pub subagents: Vec<Subagent>,
}

impl Chat {
    pub fn new(id: String, agent: &str, permission: &str) -> Self {
        Self {
            id,
            title: "New chat".into(),
            agent: agent.to_owned(),
            permission: permission.to_owned(),
            model: None,
            thinking: None,
            native_session: None,
            native_provider: None,
            updated: now(),
            messages: Vec::new(),
            todos: Vec::new(),
            subagents: Vec::new(),
        }
    }

    pub fn trim(&mut self) {
        if self.messages.len() > MAX_MESSAGES {
            let drop = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(..drop);
        }
        for message in &mut self.messages {
            message.trim();
        }
        // Keep the side lists bounded too: the panel shows recent tasks and
        // subagents, and an unbounded list would ride every snapshot and save.
        if self.todos.len() > 100 {
            let drop = self.todos.len() - 100;
            self.todos.drain(..drop);
        }
        if self.subagents.len() > 50 {
            let drop = self.subagents.len() - 50;
            self.subagents.drain(..drop);
        }
        for subagent in &mut self.subagents {
            truncate(&mut subagent.prompt, 4 * 1024);
            truncate(&mut subagent.result, 4 * 1024);
        }
        for todo in &mut self.todos {
            truncate(&mut todo.content, 4 * 1024);
        }
    }

    /// The title of the first user message, condensed to a short title.
    ///
    /// Modelled on DeepSeek Harness's deterministic fallback: the first
    /// eligible human message is cleaned of terminal/control sequences and
    /// Markdown framing, polite filler is dropped, and the result is capped to
    /// a handful of words and 40 UTF-8 bytes. A model-backed title may replace
    /// it later, but this fallback is always available and costs nothing.
    #[cfg(test)]
    pub fn auto_title(&mut self) {
        if self.title != "New chat" {
            return;
        }
        if let Some(first) = self.messages.iter().find(|m| m.role == "user") {
            let title = fallback_title(&first.text);
            if !title.is_empty() {
                self.title = title;
            }
        }
    }
}

/// The deterministic fallback title for a question, used only when the
/// AI-written title cannot be produced (no provider/CLI, timeout, empty reply).
pub fn fallback_title(question: &str) -> String {
    let title = derive_title(question);
    if !title.is_empty() {
        title
    } else if !question.trim().is_empty() {
        "Chat".into()
    } else {
        String::new()
    }
}

/// Accepted title cap, in UTF-8 bytes (DeepSeek's `maxTitleBytes`).
pub const TITLE_MAX_BYTES: usize = 80;
/// A first message at most this long already reads as a title, so it is used
/// verbatim instead of asking a model to name the conversation.
pub const SHORT_TITLE_MAX_CHARS: usize = 20;

/// Whether a first message is short enough to serve as its own title.
pub fn is_short_title_source(question: &str) -> bool {
    let clean = clean_title_text(question);
    !clean.is_empty() && clean.chars().count() <= SHORT_TITLE_MAX_CHARS
}

/// Uses the cleaned user text itself as the title for a short first message:
/// no filler stripping, Markdown rewriting or word-count shortening, only
/// control-character cleanup, whitespace collapsing and the same 80-byte
/// title ceiling as generated titles.
pub fn direct_title(question: &str) -> String {
    let clean = clean_title_text(question);
    truncate_title_utf8(&clean, TITLE_MAX_BYTES).trim_end().to_owned()
}
/// Deterministic fallback caps (DeepSeek's `fallbackMaxWords`/`fallbackMaxBytes`).
const TITLE_FALLBACK_MAX_WORDS: usize = 5;
const TITLE_FALLBACK_MAX_BYTES: usize = 40;

/// Removes terminal escape sequences, non-whitespace C0/C1 controls and
/// directional/invisible controls, keeping line structure for callers that
/// need it. Mirrors DeepSeek Harness's `normalizeSessionTitle` cleaning.
fn strip_control_sequences(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{001B}' => match chars.peek().copied() {
                Some(']') => {
                    // OSC: terminated by BEL, ESC backslash, or end of input.
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\u{0007}' {
                            break;
                        }
                        if next == '\u{001B}' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some('[') => {
                    // CSI: parameters/intermediates, then a final byte @-~.
                    chars.next();
                    for next in chars.by_ref() {
                        if ('\u{0040}'..='\u{007E}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(_) => {
                    // Two-byte ESC sequence.
                    chars.next();
                }
                None => {}
            },
            '\u{009D}' => {
                // C1 OSC.
                for next in chars.by_ref() {
                    if next == '\u{0007}' {
                        break;
                    }
                    if next == '\u{001B}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            '\u{009B}' => {
                // C1 CSI.
                for next in chars.by_ref() {
                    if ('\u{0040}'..='\u{007E}').contains(&next) {
                        break;
                    }
                }
            }
            c if is_stripped_control(c) || is_directional_control(c) => {}
            c => out.push(c),
        }
    }
    out
}

fn is_stripped_control(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{0008}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000E}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
    )
}

fn is_directional_control(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A terminal-safe, single-line title, cleaned and normalized like DeepSeek's
/// `normalizeSessionTitle` (without truncation).
pub fn clean_title_text(input: &str) -> String {
    collapse_whitespace(&strip_control_sequences(input))
}

/// Truncates to a UTF-8 byte budget without splitting a code point.
pub fn truncate_title_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

/// Removes the leading Markdown block marker from one line.
fn strip_markdown_prefix(line: &str) -> &str {
    let mut rest = line.trim_start();
    loop {
        let before = rest;
        rest = rest.trim_start_matches(|c: char| {
            matches!(c, '#' | '>' | '-' | '*' | '+') || c.is_whitespace()
        });
        // Ordered-list marker: "1. " / "1) ".
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 {
            let after = &rest[digits..];
            if let Some(tail) = after.strip_prefix('.').or_else(|| after.strip_prefix(')'))
                && (tail.starts_with(' ') || tail.is_empty())
            {
                rest = tail;
            }
        }
        if rest == before {
            break;
        }
    }
    rest
}

/// Drops polite / question-word filler at the start of a prompt so the title
/// starts with the task itself.
fn strip_leading_filler(input: &str) -> String {
    const EN: &[&str] = &[
        "please help me ",
        "please help ",
        "can you help me ",
        "could you help me ",
        "would you help me ",
        "help me ",
        "i would like you to ",
        "i want you to ",
        "can you ",
        "could you ",
        "would you ",
        "will you ",
        "i would like to ",
        "i want to ",
        "i need to ",
        "how do i ",
        "how can i ",
        "how to ",
        "what is ",
        "what are ",
        "why is ",
        "why does ",
        "why do ",
        "please ",
    ];
    const ZH: &[&str] = &[
        "麻烦帮我", "请帮我", "能不能帮我", "可以帮我", "我想让你", "麻烦", "请", "帮我",
        "能不能", "可以", "我想", "我需要", "如何", "怎么", "怎样", "为什么", "为啥",
    ];
    let mut text = input.trim().to_owned();
    for _ in 0..4 {
        let mut changed = false;
        let lower = text.to_ascii_lowercase();
        for &prefix in EN {
            if lower.starts_with(prefix) && text.len() > prefix.len() {
                text = text[prefix.len()..].trim_start().to_owned();
                changed = true;
                break;
            }
        }
        if changed {
            continue;
        }
        for &prefix in ZH {
            if let Some(rest) = text.strip_prefix(prefix) {
                let rest = rest.trim_start();
                if !rest.is_empty() {
                    text = rest.to_owned();
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    text
}

/// Keeps the first sentence/clause up to a sentence terminator.
fn first_sentence(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        match *ch {
            '。' | '！' | '？' | '；' | '\n' | '\r' => {
                return chars[..index].iter().collect::<String>().trim().to_owned();
            }
            '.' | '!' | '?' | ';' => {
                let next = chars.get(index + 1).copied();
                if next.is_none_or(|n| n.is_whitespace()) {
                    return chars[..index].iter().collect::<String>().trim().to_owned();
                }
            }
            _ => {}
        }
    }
    input.trim().to_owned()
}

fn strip_trailing_punctuation(input: &str) -> String {
    input
        .trim_end_matches(|c: char| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | ';' | ':' | '。' | '，' | '！' | '？' | '；' | '：' | '、' | '…'
            ) || c.is_whitespace()
        })
        .trim()
        .to_owned()
}

fn drop_trailing_connector(title: &str) -> String {
    const EN: &[&str] = &[
        "and", "or", "but", "to", "of", "in", "on", "for", "with", "the", "a", "an", "is",
        "are", "was", "were", "be", "that", "this", "it", "at", "by", "from", "as", "into",
        "about",
    ];
    let mut words: Vec<&str> = title.split_whitespace().collect();
    while words.len() > 1 {
        let last = words.last().copied().unwrap_or_default();
        if EN.iter().any(|word| last.eq_ignore_ascii_case(*word)) {
            words.pop();
        } else {
            break;
        }
    }
    let mut joined = words.join(" ");
    while joined.chars().count() > 1 {
        let last = joined.chars().last().unwrap_or_default();
        if matches!(
            last,
            '的' | '了' | '和' | '与' | '并' | '及' | '把' | '将' | '被' | '在' | '是'
        ) {
            joined.pop();
            joined = joined.trim_end().to_owned();
        } else {
            break;
        }
    }
    joined
}

/// Caps a title to a word budget and a UTF-8 byte budget, preferring a word
/// boundary for spaced languages and dropping a trailing connector word left by
/// the cut.
fn limit_title(input: &str, max_words: usize, max_bytes: usize) -> String {
    let spaced = input.contains(char::is_whitespace);
    let (mut title, truncated) = if spaced {
        let words: Vec<&str> = input.split_whitespace().collect();
        let cut = words.len() > max_words;
        let joined = words.into_iter().take(max_words).collect::<Vec<_>>().join(" ");
        (joined, cut)
    } else {
        (input.to_owned(), false)
    };
    let mut byte_truncated = false;
    if title.len() > max_bytes {
        byte_truncated = true;
        let cut = truncate_title_utf8(&title, max_bytes);
        // Back up to the last space so an English word is not cut in half.
        if spaced {
            title = match cut.rfind(' ') {
                Some(space) if space > 0 => cut[..space].to_owned(),
                _ => cut,
            };
        } else {
            title = cut;
        }
    }
    if truncated || byte_truncated {
        title = drop_trailing_connector(&title);
    }
    strip_trailing_punctuation(&title)
}

/// Derives a short, clean title from the first question. DeepSeek Harness's
/// deterministic fallback in spirit: control-safe, Markdown-framed input is
/// reduced to its first meaningful line, filler is dropped, and the result is
/// capped at 5 words / 40 UTF-8 bytes.
pub fn derive_title(question: &str) -> String {
    let clean = strip_control_sequences(question);
    let mut in_fence = false;
    let mut chosen = String::new();
    for raw in clean.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let line = strip_markdown_prefix(trimmed);
        if line.trim().is_empty() {
            continue;
        }
        chosen = line.trim().to_owned();
        break;
    }
    if chosen.is_empty() {
        chosen = clean_title_text(question);
    }
    let title = collapse_whitespace(&chosen)
        .trim_matches('`')
        .trim()
        .to_owned();
    let title = strip_leading_filler(&title);
    let title = first_sentence(&title);
    let title = strip_trailing_punctuation(&title);
    if title.is_empty() {
        return String::new();
    }
    limit_title(&title, TITLE_FALLBACK_MAX_WORDS, TITLE_FALLBACK_MAX_BYTES)
}

/// Takes a title from model output: the first non-empty line, without asterisk
/// emphasis that wraps the whole line, cleaned and capped to 80 bytes. Mirrors
/// DeepSeek Harness's `titleFromOutput` + `normalizeSessionTitle`.
pub fn normalize_title_output(text: &str) -> String {
    let cleaned = strip_control_sequences(text);
    let line = cleaned
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let line = strip_emphasis_wrapper(line);
    let title = clean_title_text(line);
    truncate_title_utf8(&title, TITLE_MAX_BYTES).trim_end().to_owned()
}

fn strip_emphasis_wrapper(line: &str) -> &str {
    let leading = line.chars().take_while(|c| *c == '*').count();
    if leading == 0 || leading > 3 {
        return line;
    }
    let trailing = line.chars().rev().take_while(|c| *c == '*').count();
    if trailing != leading || line.chars().count() <= leading * 2 {
        return line;
    }
    let inner_end = line.len() - trailing;
    if !line.is_char_boundary(leading) || !line.is_char_boundary(inner_end) {
        return line;
    }
    let inner = &line[leading..inner_end];
    let marker = &line[..leading];
    if inner.trim().is_empty() || inner.contains(marker) {
        return line;
    }
    inner
}

/// Per-project panel state: the chat list and which chat is open.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectState {
    pub chats: Vec<ChatMeta>,
    pub active: Option<String>,
    pub agent: String,
    pub permission: String,
    /// The model last chosen per agent, so switching back remembers it.
    #[serde(default)]
    pub models: std::collections::BTreeMap<String, String>,
    /// The provider id each agent uses.
    #[serde(default)]
    pub providers: std::collections::BTreeMap<String, String>,
    /// The API dialect each agent sends its provider over, when the user picked
    /// one by hand. A gateway may speak several dialects; an agent that can
    /// parse more than one of them keeps this choice, so the same provider can
    /// serve two CLIs over different wire formats. Missing or empty means the
    /// provider's primary format is used, which is what an untouched setup does.
    #[serde(default)]
    pub api_formats: std::collections::BTreeMap<String, String>,
    /// The thinking effort last chosen (low / medium / high).
    #[serde(default)]
    pub thinking: Option<String>,
    /// The panel's open conversation tabs in strip order, as chat ids. The
    /// first entry is the panel's own first tab; the rest are the extra tabs.
    /// Empty for a project saved before tabs were persisted.
    #[serde(default)]
    pub tabs: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMeta {
    pub id: String,
    pub title: String,
    pub agent: String,
    pub updated: u64,
    pub messages: usize,
}

impl Default for ProjectState {
    fn default() -> Self {
        Self {
            chats: Vec::new(),
            active: None,
            // Empty until the plugin picks the first installed agent (or the
            // user chooses one); a fresh install must not pretend "dsh" is
            // selected when it is not installed.
            agent: String::new(),
            permission: "workspace-write".into(),
            models: std::collections::BTreeMap::new(),
            providers: std::collections::BTreeMap::new(),
            api_formats: std::collections::BTreeMap::new(),
            thinking: None,
            tabs: Vec::new(),
        }
    }
}

impl ProjectState {
    /// Records a chat as the open one. The main panel's chat is the one this
    /// state remembers, so it is only for a chat that panel is showing.
    pub fn touch(&mut self, chat: &Chat) {
        self.touch_meta(chat);
        self.active = Some(chat.id.clone());
    }

    /// Records a chat's list entry — title, time, count — without making it the
    /// open one. A turn in the panel's second window updates the list this way:
    /// it must not move the main panel's open chat out from under it.
    pub fn touch_meta(&mut self, chat: &Chat) {
        self.upsert_meta(ChatMeta {
            id: chat.id.clone(),
            title: chat.title.clone(),
            agent: chat.agent.clone(),
            updated: chat.updated,
            messages: chat.messages.len(),
        });
    }

    /// Adds or replaces a list entry, newest first, capped at the project's
    /// chat count.
    fn upsert_meta(&mut self, meta: ChatMeta) {
        match self.chats.iter_mut().find(|c| c.id == meta.id) {
            Some(existing) => *existing = meta,
            None => self.chats.push(meta),
        }
        // Sort after replacing, so a chat that just received a turn moves to
        // the top and the cap always drops the genuinely oldest entry. A chat
        // still open in a tab is kept even past the cap: dropping its metadata
        // would make the tab look deleted on the next restore.
        self.chats.sort_by(|a, b| b.updated.cmp(&a.updated));
        if self.chats.len() > MAX_CHATS_PER_PROJECT {
            let tabs = &self.tabs;
            let mut kept = Vec::with_capacity(self.chats.len());
            for (index, meta) in self.chats.drain(..).enumerate() {
                if index < MAX_CHATS_PER_PROJECT || tabs.iter().any(|tab| tab == &meta.id) {
                    kept.push(meta);
                }
            }
            self.chats = kept;
        }
    }
}

/// A short, stable key for a project root: FNV-1a, hex.
#[allow(dead_code)]
pub fn project_key(root: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in root.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn state_key(project: &str) -> String {
    format!("agent-gui/state/{project}")
}

/// A chat/message id is generated by this plugin and never carries a path
/// separator or key delimiter. Checking it before building a storage key keeps
/// a page-supplied id from aliasing another project's or chat's record.
pub(crate) fn valid_storage_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn chat_key(project: &str, chat: &str) -> String {
    format!("agent-gui/chat/{project}/{chat}")
}

/// The host caps one plugin's key-value store at 64 MiB. Transcripts can grow
/// far past that across many projects and long chats, and a rejected write
/// silently lost the newest messages while the small project state still
/// recorded the old title and count — after a reinstall the history row opened
/// empty. Critical writes therefore reclaim space before giving up: change
/// diff texts first (auxiliary), then unreferenced chats, then the oldest
/// history entries (never the chat being written or an open tab).
const STORAGE_LIMIT_BYTES: usize = 64 << 20;
/// Extra room freed on reclaim so the next streamed save does not immediately
/// hit the limit again.
const STORAGE_HEADROOM_BYTES: usize = 4 << 20;
const STATE_PREFIX: &str = "agent-gui/state/";
const CHAT_PREFIX: &str = "agent-gui/chat/";
const CHANGE_TEXT_PREFIX: &str = "agent-gui/change-text/";

// Chats whose stored records were evicted to make room. The plugin keeps its
// own in-memory project states, so it drains this list before serializing
// state or a snapshot and drops the evicted entries there too; otherwise the
// next state save would list a history row whose transcript no longer exists.
// Thread-local keeps parallel tests from draining each other's entries (the
// wasm plugin itself runs on one thread).
thread_local! {
    static EVICTED_CHATS: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Drains the `(project, chat id)` pairs evicted since the last call.
pub fn take_evicted_chats() -> Vec<(String, String)> {
    EVICTED_CHATS.with(|list| std::mem::take(&mut *list.borrow_mut()))
}

fn record_evicted_chat(project: &str, chat: &str) {
    EVICTED_CHATS.with(|list| {
        list.borrow_mut()
            .push((project.to_owned(), chat.to_owned()));
    });
}

fn is_storage_full(error: &crate::Error) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("storage is limited") || text.contains("64 mib")
}

/// One pass over the plugin's storage: usage totals plus the reclaim
/// candidates sized as we go. The host has to read every stored file just to
/// list its key, so repeating `keys(prefix)` scans would read the whole 64 MiB
/// store several times on every quota rejection.
struct StorageSnapshot {
    total_usage: usize,
    old_size: usize,
    change_keys: Vec<(String, usize)>,
    chat_keys: Vec<(String, usize)>,
    chat_sizes: std::collections::HashMap<String, usize>,
    protected: std::collections::HashSet<String>,
    referenced: std::collections::HashSet<String>,
    chat_ages: std::collections::HashMap<String, u64>,
    /// `(updated, chat key, project, chat id)` for recorded history entries.
    history: Vec<(u64, String, String, String)>,
    unparsed_prefixes: Vec<String>,
}

fn scan_storage(protected_key: &str) -> StorageSnapshot {
    let mut snapshot = StorageSnapshot {
        total_usage: 0,
        old_size: 0,
        change_keys: Vec::new(),
        chat_keys: Vec::new(),
        chat_sizes: std::collections::HashMap::new(),
        protected: std::collections::HashSet::new(),
        referenced: std::collections::HashSet::new(),
        chat_ages: std::collections::HashMap::new(),
        history: Vec::new(),
        unparsed_prefixes: Vec::new(),
    };
    snapshot.protected.insert(protected_key.to_owned());
    for key in crate::host::storage::keys("").unwrap_or_default() {
        let Some(value) = crate::host::storage::get(&key).ok().flatten() else {
            continue;
        };
        let size = key.len().saturating_add(value.len());
        snapshot.total_usage = snapshot.total_usage.saturating_add(size);
        if key == protected_key {
            snapshot.old_size = size;
        }
        if key.starts_with(STATE_PREFIX) {
            snapshot.protected.insert(key.clone());
            let Ok(state) = serde_json::from_str::<ProjectState>(&value) else {
                if let Some(project) = key.strip_prefix(STATE_PREFIX) {
                    snapshot.unparsed_prefixes.push(format!("{CHAT_PREFIX}{project}/"));
                }
                continue;
            };
            let project = key.strip_prefix(STATE_PREFIX).unwrap_or_default().to_owned();
            for meta in &state.chats {
                let chat_store_key = chat_key(&project, &meta.id);
                snapshot.referenced.insert(chat_store_key.clone());
                snapshot.chat_ages.insert(format!("{project}/{}", meta.id), meta.updated);
                snapshot.history.push((
                    meta.updated,
                    chat_store_key,
                    project.clone(),
                    meta.id.clone(),
                ));
            }
            for id in state.tabs.iter().chain(state.active.iter()) {
                let chat_store_key = chat_key(&project, id);
                snapshot.referenced.insert(chat_store_key.clone());
                snapshot.protected.insert(chat_store_key);
            }
        } else if key.starts_with(CHANGE_TEXT_PREFIX) {
            snapshot.change_keys.push((key, size));
        } else if key.starts_with(CHAT_PREFIX) {
            snapshot.chat_sizes.insert(key.clone(), size);
            snapshot.chat_keys.push((key, size));
        }
    }
    snapshot
}

fn remove_chat_from_stored_state(project: &str, chat_id: &str) {
    let key = state_key(project);
    let Some(json) = crate::host::storage::get(&key).ok().flatten() else {
        return;
    };
    let Ok(mut state) = serde_json::from_str::<ProjectState>(&json) else {
        return;
    };
    state.chats.retain(|chat| chat.id != chat_id);
    state.tabs.retain(|tab| tab != chat_id);
    if state.active.as_deref() == Some(chat_id) {
        state.active = state
            .tabs
            .first()
            .cloned()
            .or_else(|| state.chats.first().map(|chat| chat.id.clone()));
    }
    if let Ok(json) = serde_json::to_string(&state) {
        let _ = crate::host::storage::set(&key, &json);
    }
}

fn remove_scanned_entry(key: &str, size: usize) -> usize {
    if size > 0 && crate::host::storage::delete(key).is_ok() {
        size
    } else {
        0
    }
}

/// Frees at least `bytes_to_free` from the plugin's storage, returning the
/// bytes actually removed and the history entries evicted. Only transcripts
/// and their diff texts are touched; settings, providers, project states and
/// the key being written stay put.
#[cfg(test)]
fn reclaim_storage(protected_key: &str, bytes_to_free: usize) -> (usize, Vec<(String, String)>) {
    if bytes_to_free == 0 {
        return (0, Vec::new());
    }
    let snapshot = scan_storage(protected_key);
    reclaim_from_snapshot(snapshot, bytes_to_free)
}

fn reclaim_from_snapshot(
    snapshot: StorageSnapshot,
    bytes_to_free: usize,
) -> (usize, Vec<(String, String)>) {
    if bytes_to_free == 0 {
        return (0, Vec::new());
    }
    let StorageSnapshot {
        change_keys,
        chat_keys,
        chat_sizes,
        protected,
        referenced,
        chat_ages,
        mut history,
        unparsed_prefixes,
        ..
    } = snapshot;
    let mut freed = 0usize;
    let mut evicted = Vec::new();

    // 1. Change diff texts: auxiliary data, oldest chats' first.
    let mut change_keys = change_keys;
    change_keys.sort_by(|a, b| {
        let age = |key: &str| -> u64 {
            key.strip_prefix(CHANGE_TEXT_PREFIX)
                .and_then(|rest| rest.split_once("::").map(|(chat_path, _)| chat_path))
                .and_then(|chat_path| chat_ages.get(chat_path).copied())
                .unwrap_or(0)
        };
        age(&a.0).cmp(&age(&b.0)).then_with(|| a.0.cmp(&b.0))
    });
    for (key, size) in change_keys {
        if freed >= bytes_to_free {
            break;
        }
        if protected.contains(&key) {
            continue;
        }
        freed = freed.saturating_add(remove_scanned_entry(&key, size));
    }

    // 2. Chat records no project state references (dropped from the capped
    //    history list, or left over from a deleted state).
    if freed < bytes_to_free {
        for (key, size) in chat_keys {
            if freed >= bytes_to_free {
                break;
            }
            if protected.contains(&key)
                || referenced.contains(&key)
                || unparsed_prefixes.iter().any(|prefix| key.starts_with(prefix))
            {
                continue;
            }
            freed = freed.saturating_add(remove_scanned_entry(&key, size));
        }
    }

    // 3. Oldest history entries. Their metadata leaves the stored project
    //    state with the record so history cannot show an empty chat.
    if freed < bytes_to_free {
        history.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, key, project, id) in history {
            if freed >= bytes_to_free {
                break;
            }
            if protected.contains(&key) {
                continue;
            }
            let size = chat_sizes.get(&key).copied().unwrap_or(0);
            if size == 0 {
                continue;
            }
            let removed = remove_scanned_entry(&key, size);
            if removed == 0 {
                continue;
            }
            remove_chat_from_stored_state(&project, &id);
            record_evicted_chat(&project, &id);
            evicted.push((project, id));
            freed = freed.saturating_add(removed);
        }
    }
    (freed, evicted)
}

/// Writes one critical storage entry, reclaiming auxiliary/old data when the
/// host rejects the write for exceeding its 64 MiB plugin budget. Returns the
/// history entries evicted for the write.
fn set_with_reclaim(key: &str, value: &str) -> Result<Vec<(String, String)>, crate::Error> {
    match crate::host::storage::set(key, value) {
        Ok(()) => return Ok(Vec::new()),
        Err(error) if !is_storage_full(&error) => return Err(error),
        Err(_) => {}
    }
    let value_size = key.len().saturating_add(value.len());
    // One scan gives both the current usage and every reclaim candidate.
    let snapshot = scan_storage(key);
    let base = snapshot.total_usage.saturating_sub(snapshot.old_size);
    let goal = STORAGE_LIMIT_BYTES
        .saturating_sub(STORAGE_HEADROOM_BYTES)
        .max(value_size);
    let to_free = base
        .saturating_add(value_size)
        .saturating_sub(goal)
        .max(1);
    let (_, evicted) = reclaim_from_snapshot(snapshot, to_free);
    match crate::host::storage::set(key, value) {
        Ok(()) => Ok(evicted),
        Err(error) => {
            crate::host::log(
                crate::LogLevel::Warn,
                &format!("agent-gui: could not save storage entry {key}: {error}"),
            );
            Err(error)
        }
    }
}

/// Permission modes the General preference accepts, least to most access.
pub const PERMISSION_MODES: [&str; 4] = ["chat", "ask", "workspace-write", "full"];

/// Work-details display modes the General preference accepts.
pub const WORK_DETAILS_MODES: [&str; 2] = ["standard", "detailed"];

/// The original rendering level, kept as the default unless the user picks
/// Standard in Settings › General.
pub const DEFAULT_WORK_DETAILS: &str = "detailed";

fn default_permission_from_setting() -> String {
    match crate::host::setting_string("permissionMode")
        .as_deref()
        .map(str::trim)
    {
        Some("chat") => "chat",
        Some("ask") => "ask",
        Some("full") => "full",
        _ => "workspace-write",
    }
    .to_owned()
}

pub fn load_state(project: &str) -> ProjectState {
    match crate::host::storage::get(&state_key(project))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
    {
        Some(state) => state,
        None => {
            let mut state = ProjectState::default();
            state.permission = default_permission();
            state
        }
    }
}

pub fn save_state(project: &str, state: &ProjectState) -> Result<(), crate::Error> {
    let key = state_key(project);
    // If reclaim had to evict a history entry of this project, the serialized
    // value still carries its metadata. Keep the state's cache consistent by
    // removing the evicted entries and writing again (the stored state was
    // already trimmed during reclamation).
    let mut current = state.clone();
    for _ in 0..2 {
        let json = serde_json::to_string(&current).map_err(|e| crate::Error::Failed(e.to_string()))?;
        let evicted = set_with_reclaim(&key, &json)?;
        let mut changed = false;
        for (evicted_project, id) in evicted {
            if evicted_project == project {
                current.chats.retain(|chat| chat.id != id);
                current.tabs.retain(|tab| tab != &id);
                if current.active.as_deref() == Some(id.as_str()) {
                    current.active = current
                        .tabs
                        .first()
                        .cloned()
                        .or_else(|| current.chats.first().map(|chat| chat.id.clone()));
                }
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
    }
    Ok(())
}

pub fn load_chat(project: &str, chat: &str) -> Option<Chat> {
    if !valid_storage_id(chat) {
        return None;
    }
    crate::host::storage::get(&chat_key(project, chat))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
}

/// Whether a chat record exists in storage, checked from the host's key list
/// without reading and deserializing the transcript itself.
pub fn chat_exists(project: &str, chat: &str) -> bool {
    if !valid_storage_id(chat) {
        return false;
    }
    let key = chat_key(project, chat);
    crate::host::storage::keys(&key)
        .ok()
        .is_some_and(|keys| keys.iter().any(|stored| stored == &key))
}

pub fn save_chat(project: &str, chat: &mut Chat) -> Result<(), crate::Error> {
    if !valid_storage_id(&chat.id) {
        return Err(crate::Error::Invalid("invalid chat id".into()));
    }
    let dropped: Vec<String> = if chat.messages.len() > MAX_MESSAGES {
        chat.messages[..chat.messages.len() - MAX_MESSAGES]
            .iter()
            .map(|message| message.id.clone())
            .collect()
    } else {
        Vec::new()
    };
    chat.trim();
    let json = serde_json::to_string(chat).map_err(|e| crate::Error::Failed(e.to_string()))?;
    let _ = set_with_reclaim(&chat_key(project, &chat.id), &json)?;
    // Transcripts trimmed to their cap no longer reference the dropped turns;
    // their before/after blobs must not keep occupying the storage budget.
    for message_id in dropped {
        if valid_storage_id(&message_id) {
            delete_message_change_texts(project, &chat.id, &message_id);
        }
    }
    Ok(())
}

pub fn delete_chat(project: &str, chat: &str) {
    if !valid_storage_id(chat) {
        return;
    }
    let _ = crate::host::storage::delete(&chat_key(project, chat));
    // The change texts kept beside the chat go with it.
    if let Ok(keys) = crate::host::storage::keys(&change_text_prefix(project, chat)) {
        for key in keys {
            let _ = crate::host::storage::delete(&key);
        }
    }
}

fn delete_message_change_texts(project: &str, chat: &str, message_id: &str) {
    let prefix = format!("{}{}::", change_text_prefix(project, chat), message_id);
    if let Ok(keys) = crate::host::storage::keys(&prefix) {
        for key in keys {
            let _ = crate::host::storage::delete(&key);
        }
    }
}

/// The before/after text of each changed file, stored beside the chat rather
/// than inside it: the transcript is sent to the page on every snapshot, and
/// a file's contents do not belong in that payload. `(message, path)` keys the
/// entry, matching the in-memory ledger.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChangeText {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// A side larger than this is not kept: one huge generated file must not bloat
/// the store. The live ledger still holds it for this instance; after a reload
/// only the text that fit is available.
pub const MAX_CHANGE_TEXT: usize = 64 * 1024;

fn change_text_prefix(project: &str, chat: &str) -> String {
    // `::` cannot occur in a message id (it is a JSON id) nor in a path's key
    // form, so a prefix match on the chat id is unambiguous.
    format!("agent-gui/change-text/{project}/{chat}::")
}

fn change_text_key(project: &str, chat: &str, key: &(String, String)) -> String {
    format!("{}{}::{}", change_text_prefix(project, chat), key.0, key.1)
}

/// Adds or replaces one change's text. A side over the cap is dropped, and the
/// entry removed when nothing is left to store.
#[allow(dead_code)]
pub fn save_change_text(project: &str, chat: &str, key: &(String, String), text: &ChangeText) {
    save_change_text_refs(project, chat, key, text.before.as_deref(), text.after.as_deref());
}

/// Borrowed form of [`save_change_text`]: callers holding the live ledger entry
/// avoid cloning both sides (up to 64 KB each) just to pass them in.
pub fn save_change_text_refs(
    project: &str,
    chat: &str,
    key: &(String, String),
    before: Option<&str>,
    after: Option<&str>,
) {
    if !valid_storage_id(chat) || !valid_storage_id(&key.0) {
        return;
    }
    fn fits(side: Option<&str>) -> Option<&str> {
        side.filter(|text| text.len() <= MAX_CHANGE_TEXT)
    }
    let before = fits(before);
    let after = fits(after);
    let storage_key = change_text_key(project, chat, key);
    if before.is_none() && after.is_none() {
        let _ = crate::host::storage::delete(&storage_key);
        return;
    }
    let entry = ChangeText {
        before: before.map(str::to_owned),
        after: after.map(str::to_owned),
    };
    if let Ok(json) = serde_json::to_string(&entry) {
        let _ = crate::host::storage::set(&storage_key, &json);
    }
}

/// One change's saved text, or `None` when this instance never stored any.
pub fn load_change_text(project: &str, chat: &str, key: &(String, String)) -> Option<ChangeText> {
    if !valid_storage_id(chat) || !valid_storage_id(&key.0) {
        return None;
    }
    crate::host::storage::get(&change_text_key(project, chat, key))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .filter(|entry: &ChangeText| entry.before.is_some() || entry.after.is_some())
}

pub fn forget_change_text(project: &str, chat: &str, key: &(String, String)) {
    if !valid_storage_id(chat) || !valid_storage_id(&key.0) {
        return;
    }
    let _ = crate::host::storage::delete(&change_text_key(project, chat, key));
}

/// `state` as the page sees it.
pub fn state_json(project: &str, state: &ProjectState) -> serde_json::Value {
    json!({
        "op": "state",
        "project": project,
        "agent": state.agent,
        "permission": state.permission,
        // The chosen thinking level is a stored preference too; without it here
        // the composer's choice silently reset to the default on every reopen.
        "thinking": state.thinking,
        "active": state.active,
        "models": state.models,
        "providers": state.providers,
        "apiFormats": state.api_formats,
        "chats": state.chats,
        // The open tabs in strip order, so a reopened panel (or a reinstalled
        // plugin instance) rebuilds every tab instead of only the first one.
        "tabs": state.tabs,
    })
}

/// Trims each text/thinking stretch so the concatenated segments never exceed
/// the message's own cap, mirroring `truncate` on `text` and `thinking`.
///
/// The common case — a message that already fits — returns without draining
/// and rebuilding the segment vector. `Message::trim` runs on every pump tick
/// and every chat save, so that scan used to reallocate every settled
/// message's segments several times a second.
fn trim_segments(segments: &mut Vec<Segment>, max: usize) {
    let mut totals = [0usize; 2];
    let mut needs_trim = false;
    for segment in segments.iter() {
        let slot = match segment.kind.as_str() {
            "text" => 0,
            "thinking" => 1,
            _ => continue,
        };
        // An empty text/thinking segment is dropped by the sweep below.
        if segment.text.is_empty() {
            needs_trim = true;
            break;
        }
        match totals[slot].checked_add(segment.text.len()) {
            Some(total) if total <= max => totals[slot] = total,
            _ => {
                needs_trim = true;
                break;
            }
        }
    }
    if !needs_trim {
        return;
    }
    let mut used = [0usize; 2];
    let mut kept = Vec::with_capacity(segments.len());
    for mut segment in segments.drain(..) {
        let slot = match segment.kind.as_str() {
            "text" => 0,
            "thinking" => 1,
            _ => {
                kept.push(segment);
                continue;
            }
        };
        if used[slot] >= max {
            continue;
        }
        let remaining = max - used[slot];
        if segment.text.len() > remaining {
            let mut cut = remaining;
            while cut > 0 && !segment.text.is_char_boundary(cut) {
                cut -= 1;
            }
            segment.text.truncate(cut);
            segment.text.push_str(TRUNCATION_SUFFIX);
            used[slot] = max;
        } else {
            used[slot] += segment.text.len();
        }
        if !segment.text.is_empty() {
            kept.push(segment);
        }
    }
    *segments = kept;
}

/// Whether one trailing line is an attachment reference generated for a user
/// turn: `[Image #N: `path`]` or `[File #N: `path`]`.
fn is_attachment_reference_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('[') else {
        return false;
    };
    let Some(rest) = rest
        .strip_prefix("Image #")
        .or_else(|| rest.strip_prefix("File #"))
    else {
        return false;
    };
    let digits = rest.bytes().take_while(|byte| byte.is_ascii_digit()).count();
    digits > 0 && rest[digits..].starts_with(": `") && rest.ends_with("`]")
}

/// Splits a message body from the trailing attachment reference lines appended
/// by `op_send`, so trimming the body never cuts the references off.
fn split_attachment_references(text: &str) -> (&str, &str) {
    let mut reference_start = text.len();
    let mut cursor = text.len();
    while cursor > 0 {
        let line_start = text[..cursor].rfind('\n').map(|index| index + 1).unwrap_or(0);
        let line = text[line_start..cursor].trim_end_matches('\r');
        if !is_attachment_reference_line(line) {
            break;
        }
        reference_start = line_start;
        if line_start == 0 {
            break;
        }
        cursor = line_start - 1;
    }
    if reference_start >= text.len() {
        return (text, "");
    }
    let references = &text[reference_start..];
    let body = text[..reference_start].trim_end_matches('\n');
    (body, references)
}

/// Length in bytes of one attachment reference at the start of `rest`, if it
/// is the `[Image #N: `path`]` / `[File #N: `path`]` shape generated by
/// `op_send`.
fn attachment_reference_len(rest: &str) -> Option<usize> {
    let after_bracket = rest.strip_prefix('[')?;
    let after_kind = after_bracket
        .strip_prefix("Image #")
        .or_else(|| after_bracket.strip_prefix("File #"))?;
    let digits = after_kind.bytes().take_while(|byte| byte.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let after_digits = after_kind[digits..].strip_prefix(": `")?;
    let close = after_digits.find("`]")?;
    if after_digits[..close].contains(['\n', '\r']) {
        return None;
    }
    Some(rest.len() - after_digits.len() + close + 2)
}

/// Removes attachment references wherever they sit in the text and returns the
/// remaining body plus the references in order. Used when a reference was
/// spliced into the middle of a message at the composer caret.
fn strip_attachment_references(text: &str) -> (String, Vec<String>) {
    let bytes = text.as_bytes();
    let mut body = String::with_capacity(text.len());
    let mut refs = Vec::new();
    let mut cursor = 0usize;
    let mut copied = 0usize;
    while cursor < bytes.len() {
        if bytes[cursor] == b'[' {
            if let Some(len) = attachment_reference_len(&text[cursor..]) {
                body.push_str(&text[copied..cursor]);
                refs.push(text[cursor..cursor + len].to_owned());
                cursor += len;
                copied = cursor;
                continue;
            }
        }
        cursor += 1;
    }
    if refs.is_empty() {
        return (text.to_owned(), refs);
    }
    body.push_str(&text[copied..]);
    (body, refs)
}

fn truncate(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str(TRUNCATION_SUFFIX);
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_keys_are_stable_and_short() {
        assert_eq!(project_key("/a/b"), project_key("/a/b"));
        assert_ne!(project_key("/a/b"), project_key("/a/c"));
        assert_eq!(project_key("/a/b").len(), 16);
    }

    #[test]
    fn titles_come_from_the_first_user_line() {
        let mut chat = Chat::new("c1".into(), "dsh", "ask");
        chat.messages.push(Message::user(
            "m1".into(),
            "\n  Fix the login bug\nmore".into(),
        ));
        chat.auto_title();
        assert_eq!(chat.title, "Fix the login bug");
    }

    #[test]
    fn titles_are_condensed_cleaned_and_bounded() {
        // Polite filler and question wording are dropped, trailing punctuation
        // goes, and a long question is capped at five words / 40 bytes.
        assert_eq!(derive_title("Please help me fix the login bug?"), "fix the login bug");
        assert_eq!(
            derive_title("How do I implement a parser that handles nested JSON and errors?"),
            "implement a parser that handles"
        );
        // A Markdown heading and a fenced code block are skipped; the first
        // real line names the task.
        assert_eq!(
            derive_title("```json\n{\"a\":1}\n```\n## Add a parser\nmore"),
            "Add a parser"
        );
        // Terminal colour codes and directional controls never reach the title.
        assert_eq!(derive_title("\u{1b}[31mFix bug\u{1b}[0m \u{202e}now"), "Fix bug now");
        // Chinese keeps its language; filler is dropped and the byte budget
        // keeps the result short without splitting a character.
        let zh = derive_title("帮我分析一下这个项目的结构，并说明主要模块");
        assert_eq!(zh, "分析一下这个项目的结构");
        assert!(zh.len() <= 40);
        assert_eq!(
            derive_title("帮我写一个函数用来解析JSON文件并处理错误"),
            "写一个函数用来解析JSON文件"
        );
        assert!(derive_title("   ").is_empty());
    }

    #[test]
    fn model_titles_take_the_first_line_without_emphasis() {
        assert_eq!(normalize_title_output("\n**Fix login bug**\nExtra commentary"), "Fix login bug");
        assert_eq!(normalize_title_output("Add parser\r\nmore"), "Add parser");
        assert_eq!(normalize_title_output("`Fix bug`"), "`Fix bug`");
        let long = "a".repeat(200);
        assert_eq!(normalize_title_output(&long).len(), TITLE_MAX_BYTES);
        // A partial asterisk line is kept as written.
        assert_eq!(normalize_title_output("a * b"), "a * b");
    }

    #[test]
    fn short_messages_keep_their_own_text_as_title() {
        assert!(is_short_title_source("你好"));
        assert!(is_short_title_source("Fix the login bug"));
        assert!(!is_short_title_source(
            "Please explain how the title generator request is scheduled for the first question"
        ));
        assert!(!is_short_title_source("   "));
        // Direct titles keep filler and wording verbatim (only cleanup applies).
        assert_eq!(direct_title("请帮我修一下"), "请帮我修一下");
        assert_eq!(direct_title("  help me fix it  "), "help me fix it");
    }

    #[test]
    fn trimming_keeps_the_newest_messages() {
        let mut chat = Chat::new("c1".into(), "dsh", "ask");
        for i in 0..(MAX_MESSAGES + 10) {
            chat.messages
                .push(Message::user(format!("m{i}"), format!("message {i}")));
        }
        chat.trim();
        assert_eq!(chat.messages.len(), MAX_MESSAGES);
        assert_eq!(chat.messages.first().unwrap().text, "message 10");
    }

    #[test]
    fn a_version_cache_keeps_unlisted_versions_and_can_record_a_failure() {
        let entry = VersionEntry {
            at: 10,
            versions: vec!["2.0.1".into(), "2.0.0".into()],
            error: None,
        };
        let json = serde_json::to_string(&entry).unwrap();
        let back: VersionEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.versions.len(), 2);
        assert!(back.error.is_none());
        // An error entry keeps its timestamp and reason.
        let failed = serde_json::from_str::<VersionEntry>(
            r#"{"at":5,"versions":[],"error":"HTTP 404: nope"}"#,
        )
        .unwrap();
        assert_eq!(failed.error.as_deref(), Some("HTTP 404: nope"));
        assert_eq!(failed.at, 5);
    }

    #[test]
    fn a_detection_cache_round_trips_and_ignores_unknown_fields() {
        let cache = DetectionCache {
            at: 42,
            agents: vec![AgentProbe {
                id: "dsh".into(),
                installed: true,
                version: Some("0.2.2-rc.5".into()),
                models: vec!["deepseek-chat".into()],
                program: None,
                denied: Some("permission denied".into()),
                denied_capability: Some("process:bash".into()),
                project_untrusted: false,
            }],
        };
        let json = serde_json::to_string(&cache).unwrap();
        let back: DetectionCache = serde_json::from_str(&json).unwrap();
        assert_eq!(back.at, 42);
        assert_eq!(back.agents[0].version.as_deref(), Some("0.2.2-rc.5"));
        assert_eq!(back.agents[0].denied_capability.as_deref(), Some("process:bash"));
        // A cache written before a field existed still loads.
        let old = serde_json::from_str::<DetectionCache>(
            r#"{"at":1,"agents":[{"id":"pi","installed":false}]}"#,
        )
        .unwrap();
        assert!(!old.agents[0].installed);
        assert!(old.agents[0].version.is_none());
        assert!(old.agents[0].denied.is_none());
        assert!(old.agents[0].denied_capability.is_none());
    }

    #[test]
    fn old_provider_json_with_plain_model_names_still_loads() {
        let json = r#"[{"id":"p1","name":"DeepSeek","baseUrl":"https://api.deepseek.com","apiKey":"sk","models":["deepseek-chat","deepseek-reasoner"]}]"#;
        let providers: Vec<Provider> = serde_json::from_str(json).unwrap();
        assert_eq!(providers[0].api_format, "openai-chat-completions");
        assert_eq!(providers[0].models.len(), 2);
        assert_eq!(providers[0].models[0].name, "deepseek-chat");
        assert!(providers[0].models[0].enabled);
        // A configuration saved before the field existed stays on.
        assert!(providers[0].enabled);
    }

    #[test]
    fn structured_models_round_trip() {
        let provider = Provider {
            id: "p1".into(),
            name: "P".into(),
            base_url: "https://api.example.com".into(),
            api_key: "sk".into(),
            api_format: "anthropic-messages".into(),
            extra_formats: Vec::new(),
            models: vec![ProviderModel {
                name: "claude-sonnet-4-5".into(),
                context_window: Some(200_000),
                max_output: Some(32_000),
                thinking: vec!["low".into(), "high".into()],
                images: true,
                enabled: false,
            }],
            enabled: true,
        };
        let json = serde_json::to_string(&[provider]).unwrap();
        let back: Vec<Provider> = serde_json::from_str(&json).unwrap();
        assert_eq!(back[0].api_format, "anthropic-messages");
        assert_eq!(back[0].models[0].context_window, Some(200_000));
        assert!(!back[0].models[0].enabled);
    }

    #[test]
    fn a_turns_prompt_survives_the_round_trip() {
        // The prompt total is dialect-specific (Anthropic excludes the cache,
        // ZCode includes it), so it must be stored rather than re-derived:
        // a reopened chat would otherwise fall back to summing the parts.
        let usage = TurnUsage {
            input: 1_000,
            output: 200,
            cache_read: 12_000,
            cache_write: 0,
            reasoning: 40,
            prompt: 12_000,
            context: 12_200,
            context_window: Some(131_072),
            elapsed_ms: 4_200,
            decode_ms: 2_600,
            ttft_ms: 450,
        };
        let json = serde_json::to_string(&usage).unwrap();
        assert!(json.contains("\"prompt\":12000"), "{json}");
        let back: TurnUsage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.prompt, 12_000);
        assert_eq!(back, usage);
    }

    #[test]
    fn an_old_turn_without_a_prompt_still_reads() {
        // Chats saved before the field existed: `prompt` defaults to zero and
        // the panel falls back to summing the parts.
        let json = r#"{"input":10,"output":2,"cacheRead":0,"cacheWrite":0,"reasoning":0,"context":12,"contextWindow":null,"elapsedMs":900}"#;
        let back: TurnUsage = serde_json::from_str(json).unwrap();
        assert_eq!(back.prompt, 0);
        assert_eq!(back.context, 12);
    }

    #[test]
    fn a_gateway_can_serve_more_than_one_api_dialect() {
        // The real case: a local router configured for OpenAI Responses that
        // also answers `/v1/messages`. Claude Code parses only Anthropic
        // Messages, so before `extra_formats` the configuration switch was
        // hidden for it and no custom model could be used at all.
        let mut provider = Provider {
            id: "router".into(),
            name: "router".into(),
            base_url: "http://127.0.0.1:3065/v1".into(),
            api_key: "sk".into(),
            api_format: "openai-responses".into(),
            extra_formats: Vec::new(),
            models: Vec::new(),
            enabled: true,
        };
        assert!(provider.serves(&["openai-responses"]));
        assert!(
            !provider.serves(&["anthropic-messages"]),
            "not offered to Claude Code until Anthropic is marked"
        );
        provider.extra_formats = vec!["anthropic-messages".into()];
        assert!(
            provider.serves(&["anthropic-messages"]),
            "Claude Code can use the gateway once it is marked"
        );
        assert_eq!(
            provider.formats(),
            ["openai-responses", "anthropic-messages"],
            "the primary format stays first"
        );
        // An agent with no declared formats takes no provider at all (its auth is
        // its own account login), so nothing is served.
        assert!(!provider.serves(&[]));
        // Extra formats survive a storage round trip.
        let json = serde_json::to_string(&provider).unwrap();
        let back: Provider = serde_json::from_str(&json).unwrap();
        assert_eq!(back.extra_formats, ["anthropic-messages"]);
        // A provider saved before this field existed reads as primary-only.
        let old: Provider =
            serde_json::from_str(r#"{"id":"p","name":"P","apiFormat":"openai-responses"}"#)
                .unwrap();
        assert!(old.extra_formats.is_empty());
    }

    #[test]
    fn the_dialect_a_turn_uses_follows_the_users_pick_then_the_primary_format() {
        // A gateway serving several dialects lets each agent talk over a
        // different one, which is the whole point of the per-agent format
        // choice: Codex over Responses, ZCode over Anthropic Messages, from one
        // entry.
        let provider = Provider {
            id: "router".into(),
            name: "router".into(),
            base_url: "http://127.0.0.1:3065/v1".into(),
            api_key: "sk".into(),
            api_format: "openai-responses".into(),
            extra_formats: vec!["anthropic-messages".into()],
            models: Vec::new(),
            enabled: true,
        };
        // No pick: the provider's primary format, as an untouched setup does.
        assert_eq!(
            provider.dialect_for(&["openai-responses", "anthropic-messages"], None),
            Some("openai-responses".into())
        );
        // A pick both sides speak wins over the primary format.
        assert_eq!(
            provider.dialect_for(
                &["openai-responses", "anthropic-messages"],
                Some("anthropic-messages")
            ),
            Some("anthropic-messages".into())
        );
        // An agent that parses only one dialect always gets that one, even when
        // a stale pick names another (a format the agent no longer accepts).
        assert_eq!(
            provider.dialect_for(&["anthropic-messages"], Some("openai-responses")),
            Some("anthropic-messages".into())
        );
        // A pick naming a format the provider does not serve is ignored rather
        // than written into a request it would fail.
        assert_eq!(
            provider.dialect_for(&["openai-responses"], Some("google-generative-ai")),
            Some("openai-responses".into())
        );
        // No shared dialect means no route at all.
        assert_eq!(provider.dialect_for(&["google-generative-ai"], None), None);
    }

    #[test]
    fn the_chosen_api_format_is_stored_per_agent() {
        // The map is keyed by agent, so two CLIs can use one gateway over two
        // dialects without either pick leaking into the other.
        let mut state = ProjectState::default();
        state.api_formats.insert("codex".into(), "openai-responses".into());
        state
            .api_formats
            .insert("zcode".into(), "anthropic-messages".into());
        let json = serde_json::to_string(&state).unwrap();
        let back: ProjectState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.api_formats.get("codex").map(String::as_str), Some("openai-responses"));
        assert_eq!(back.api_formats.get("zcode").map(String::as_str), Some("anthropic-messages"));
        // A state written before the field existed reads as no picks at all,
        // which keeps every agent on the provider's primary format.
        let old: ProjectState =
            serde_json::from_str(r#"{"chats":[],"active":null,"agent":"dsh","permission":"ask"}"#)
                .unwrap();
        assert!(old.api_formats.is_empty());
    }

    #[test]
    fn a_disabled_provider_is_offered_to_no_agent() {
        // Turning a configuration off is the reversible alternative to
        // deleting it: its endpoint, key and models stay, but no agent may
        // pick it — and an agent that had picked it falls back to its own
        // configuration until it is turned on again.
        let mut provider = Provider {
            id: "p".into(),
            name: "P".into(),
            base_url: "https://api.example.com".into(),
            api_key: "sk".into(),
            api_format: "openai-responses".into(),
            extra_formats: Vec::new(),
            models: Vec::new(),
            enabled: true,
        };
        assert!(provider.serves(&["openai-responses"]));
        provider.enabled = false;
        assert!(!provider.is_usable());
        assert!(!provider.serves(&["openai-responses"]));
        // The rest of the record is untouched: re-enabling serves it again.
        provider.enabled = true;
        assert!(provider.serves(&["openai-responses"]));
        assert_eq!(provider.api_key, "sk");
        // A provider saved before the field existed reads as enabled.
        let old: Provider = serde_json::from_str(r#"{"id":"p","name":"P"}"#).unwrap();
        assert!(old.enabled);
    }

    #[test]
    fn a_tool_stored_before_the_group_field_has_no_line_of_its_own() {
        // A transcript saved before calls were numbered must still load: the
        // call reads back with no group, which the panel shows as a line of its
        // own rather than folding it into a stretch it never ran with.
        let tool: Tool = serde_json::from_str(
            r#"{"id":"t","name":"Bash","input":"{}","output":"ok","status":"completed"}"#,
        )
        .unwrap();
        assert_eq!(tool.group, None);
        assert!(serde_json::to_string(&tool).unwrap().find("group").is_none());
    }

    #[test]
    fn turn_timestamps_survive_the_round_trip() {
        // The panel reads these back as `startedAt` / `finishedAt` to label a
        // reopened turn "Worked for Ns"; they must not be dropped by storage.
        let mut message = Message::assistant("a1".into());
        assert!(message.started_at > 0);
        message.finished_at = message.started_at + 65_000;
        let json = serde_json::to_string(&message).unwrap();
        assert!(json.contains("\"startedAt\""), "{json}");
        assert!(json.contains("\"finishedAt\""), "{json}");
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back.started_at, message.started_at);
        assert_eq!(back.finished_at, message.finished_at);
        // Records saved before the fields existed still deserialize.
        let old: Message = serde_json::from_str(
            r#"{"id":"a","role":"assistant","ts":5,"status":"done"}"#,
        )
        .unwrap();
        assert_eq!((old.started_at, old.finished_at), (0, 0));
    }

    #[test]
    fn trimming_keeps_attachment_references_and_caps_display_text() {
        let limit = max_message_text();
        let references = "[Image #1: `/plugin/pasted-1-0-shot.png`]\n[File #2: `/plugin/pasted-1-1-notes.txt`]";
        let mut message = Message::user(
            "u1".into(),
            format!("{}\n\n{references}", "x".repeat(limit + 200)),
        );
        message.display_text = Some("y".repeat(limit + 200));
        message.trim();
        assert!(message.text.ends_with(references), "references survive trimming");
        assert!(message.text.len() <= limit, "trimmed text stays within the cap");
        assert!(message.text.contains("(truncated)"));
        let display = message.display_text.unwrap();
        assert!(display.ends_with("(truncated)"));
        assert!(display.len() <= limit + TRUNCATION_SUFFIX.len());
        // A plain message without attachment references trims as before.
        let (body, refs) = split_attachment_references("plain text");
        assert_eq!((body, refs), ("plain text", ""));
    }

    #[test]
    fn trimming_keeps_attachment_references_spliced_mid_text() {
        let limit = max_message_text();
        let reference = "[Image #1: `/plugin/pasted-1-0-shot.png`]";
        let mut message = Message::user(
            "u1".into(),
            format!("look {reference} {}", "x".repeat(limit + 200)),
        );
        message.trim();
        assert!(
            message.text.ends_with(reference),
            "a mid-text reference is kept: {}",
            &message.text[message.text.len().saturating_sub(80)..]
        );
        assert!(message.text.len() <= limit);
        assert!(message.text.contains("(truncated)"));
        let (stripped, refs) = strip_attachment_references("看看 [Image #1: `/plugin/a.png`]这个");
        assert_eq!(stripped, "看看 这个");
        assert_eq!(refs, vec!["[Image #1: `/plugin/a.png`]".to_owned()]);
    }

    #[test]
    fn oversized_tool_output_is_cut_at_a_char_boundary() {
        let mut message = Message::assistant("a1".into());
        message.tools.push(Tool {
            id: "t".into(),
            name: "run".into(),
            input: String::new(),
            output: "é".repeat(MAX_TOOL_OUTPUT),
            status: "completed".into(),
            group: Some(0),
        });
        message.trim();
        assert!(message.tools[0].output.len() <= MAX_TOOL_OUTPUT + 32);
        assert!(message.tools[0].output.ends_with("(truncated)"));
    }

    #[test]
    fn config_round_trip_keeps_every_provider_field_and_commit_settings() {
        use openidea_plugin::mock::MockHost;
        let _mock = MockHost::install().with_capabilities(&["storage"]);
        let provider = Provider {
            id: "p1".into(),
            name: "Gateway".into(),
            base_url: "https://gateway.example.com/v1".into(),
            api_key: "sk-secret".into(),
            api_format: "anthropic-messages".into(),
            extra_formats: vec!["openai-responses".into()],
            models: vec![ProviderModel {
                name: "claude-x".into(),
                context_window: Some(200_000),
                max_output: Some(8_192),
                thinking: vec!["low".into(), "high".into()],
                images: false,
                enabled: false,
            }],
            enabled: false,
        };
        save_providers(&[provider]).unwrap();
        set_commit_config(
            "claude".into(),
            "p1".into(),
            "claude-x".into(),
            "Write in Chinese".into(),
        )
        .unwrap();
        // Non-default General preferences travel in the export too.
        set_notify_on_finish(false).unwrap();
        set_default_permission("ask").unwrap();
        set_work_details("standard").unwrap();

        let exported = export_config_json();
        assert_eq!(exported["format"], CONFIG_FORMAT);
        assert_eq!(exported["version"], CONFIG_VERSION);
        assert_eq!(exported["providers"][0]["apiKey"], "sk-secret");
        assert_eq!(exported["providers"][0]["models"][0]["thinking"][0], "low");
        assert_eq!(exported["commitConfig"]["prompt"], "Write in Chinese");
        assert_eq!(exported["generalConfig"]["notifyOnFinish"], false);
        assert_eq!(exported["generalConfig"]["defaultPermission"], "ask");
        assert_eq!(exported["generalConfig"]["workDetails"], "standard");

        // Wipe and import the exported text: every field comes back.
        save_providers(&[]).unwrap();
        set_commit_config(String::new(), String::new(), String::new(), String::new()).unwrap();
        set_notify_on_finish(true).unwrap();
        set_default_permission("full").unwrap();
        set_work_details("detailed").unwrap();
        let result = import_config_text(&exported.to_string()).unwrap();
        assert_eq!(
            result,
            ImportResult { providers: 1, models: 1, commit: true, general: true }
        );
        let providers = load_providers();
        assert_eq!(providers.len(), 1);
        let loaded = &providers[0];
        assert_eq!(loaded.id, "p1");
        assert_eq!(loaded.name, "Gateway");
        assert_eq!(loaded.base_url, "https://gateway.example.com/v1");
        assert_eq!(loaded.api_key, "sk-secret");
        assert_eq!(loaded.api_format, "anthropic-messages");
        assert_eq!(loaded.extra_formats, vec!["openai-responses".to_owned()]);
        assert!(!loaded.enabled);
        assert_eq!(loaded.models.len(), 1);
        assert_eq!(loaded.models[0].name, "claude-x");
        assert_eq!(loaded.models[0].context_window, Some(200_000));
        assert_eq!(loaded.models[0].max_output, Some(8_192));
        assert_eq!(loaded.models[0].thinking, vec!["low".to_owned(), "high".to_owned()]);
        assert!(!loaded.models[0].images);
        assert!(!loaded.models[0].enabled);
        let settings = load_panel_settings();
        assert_eq!(settings.commit_agent, "claude");
        assert_eq!(settings.commit_provider, "p1");
        assert_eq!(settings.commit_model, "claude-x");
        assert_eq!(settings.commit_prompt, "Write in Chinese");
        assert!(!settings.notify_on_finish);
        assert_eq!(settings.default_permission.as_deref(), Some("ask"));
        assert_eq!(settings.work_details, "standard");
    }

    #[test]
    fn a_bad_import_changes_nothing_and_duplicate_ids_are_renamed() {
        use openidea_plugin::mock::MockHost;
        let _mock = MockHost::install().with_capabilities(&["storage"]);
        let original = Provider {
            id: "keep".into(),
            name: "Keep".into(),
            base_url: "https://keep.example.com".into(),
            api_key: "sk-keep".into(),
            api_format: "openai-chat-completions".into(),
            extra_formats: Vec::new(),
            models: Vec::new(),
            enabled: true,
        };
        save_providers(&[original]).unwrap();

        assert!(import_config_text("{not json").is_err());
        assert!(import_config_value(&json!({ "format": "other", "providers": [] })).is_err());
        assert!(import_config_value(&json!({ "providers": "nope" })).is_err());
        assert!(import_config_value(&json!({ "commitConfig": 5 })).is_err());
        assert!(import_config_value(&json!({ "generalConfig": 5 })).is_err());
        assert!(import_config_value(&json!({
            "generalConfig": { "notifyOnFinish": "yes" }
        }))
        .is_err());
        assert!(import_config_value(&json!({
            "generalConfig": { "defaultPermission": "bogus" }
        }))
        .is_err());
        assert!(import_config_value(&json!({
            "generalConfig": { "workDetails": "bogus" }
        }))
        .is_err());
        // A bad General section rejects the whole document before providers change.
        assert!(import_config_value(&json!({
            "providers": [],
            "generalConfig": { "workDetails": "bogus" }
        }))
        .is_err());
        assert_eq!(load_providers().len(), 1);
        assert_eq!(load_providers()[0].id, "keep");

        // An export from before General settings existed leaves them untouched.
        set_default_permission("chat").unwrap();
        set_work_details("standard").unwrap();

        // A valid document with two providers sharing an id: the second gets a
        // fresh id, unknown formats fall back, old string models still load.
        let text = r#"{
            "providers": [
                { "id": "a", "name": " A ", "apiFormat": "bogus", "extraFormats": ["openai-responses", "openai-responses"], "models": ["m1", {"name": " m2 ", "thinking": ["low", "bogus"], "contextWindow": 131072}] },
                { "id": "a", "name": "B" }
            ],
            "commitConfig": { "agent": " codex ", "provider": "a", "model": "m2", "prompt": "Keep spacing" }
        }"#;
        let result = import_config_text(text).unwrap();
        assert_eq!(
            result,
            ImportResult { providers: 2, models: 2, commit: true, general: false }
        );
        let providers = load_providers();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0].id, "a");
        assert_eq!(providers[0].name, "A");
        assert_eq!(providers[0].api_format, "openai-chat-completions");
        assert_eq!(providers[0].extra_formats, vec!["openai-responses".to_owned()]);
        assert_eq!(providers[0].models[1].name, "m2");
        assert_eq!(providers[0].models[1].thinking, vec!["low".to_owned()]);
        assert_eq!(providers[0].models[1].context_window, Some(131072));
        assert_eq!(
            providers[0].models[1].max_output,
            Some(crate::models::DEFAULT_MAX_OUTPUT),
            "a missing limit is filled while importing"
        );
        assert_eq!(
            providers[0].models[0].context_window,
            Some(crate::models::DEFAULT_CONTEXT_WINDOW),
            "a legacy string model gets the defaults too"
        );
        assert_ne!(providers[1].id, "a", "duplicate ids are disambiguated");
        let settings = load_panel_settings();
        assert_eq!(settings.commit_agent, "codex");
        assert_eq!(settings.commit_prompt, "Keep spacing");
        assert_eq!(settings.default_permission.as_deref(), Some("chat"));
        assert_eq!(settings.work_details, "standard");

        // A General-only document applies the General settings on its own.
        let general_only = json!({
            "generalConfig": {
                "notifyOnFinish": false,
                "defaultPermission": "full",
                "workDetails": "detailed"
            }
        });
        let result = import_config_value(&general_only).unwrap();
        assert_eq!(
            result,
            ImportResult { providers: 0, models: 0, commit: false, general: true }
        );
        let settings = load_panel_settings();
        assert!(!settings.notify_on_finish);
        assert_eq!(settings.default_permission.as_deref(), Some("full"));
        assert_eq!(settings.work_details, "detailed");
    }
}

fn providers_key() -> &'static str {
    "agent-gui/providers"
}

/// Every provider the user configured, in display order.
pub fn load_providers() -> Vec<Provider> {
    crate::host::storage::get(providers_key())
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_providers(providers: &[Provider]) -> Result<(), crate::Error> {
    let json = serde_json::to_string(providers).map_err(|e| crate::Error::Failed(e.to_string()))?;
    set_with_reclaim(providers_key(), &json).map(|_| ())
}

/// The panel's global preferences — the ones that are not per project. Kept in
/// one record so a new toggle is a field here, not another storage key.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSettings {
    /// Whether a turn's end raises a host notification. On by default: a turn
    /// that finishes while the reader is elsewhere in the IDE is worth a nudge.
    #[serde(default = "yes")]
    pub notify_on_finish: bool,
    /// Commit-message generation: the agent that writes the message. Empty
    /// follows the project's current agent.
    #[serde(default)]
    pub commit_agent: String,
    /// The provider the commit agent runs through. Empty follows that agent's
    /// stored configuration (its own login, or the provider chosen for it).
    #[serde(default)]
    pub commit_provider: String,
    /// The model the commit agent uses. Empty follows the agent's stored model.
    #[serde(default)]
    pub commit_model: String,
    /// Extra instructions appended to the built-in commit-message prompt.
    #[serde(default)]
    pub commit_prompt: String,
    /// The permission mode new conversations start with, chosen in
    /// Settings › General. `None` keeps the plugin setting (`permissionMode`)
    /// as the fallback, so existing installations are unchanged.
    #[serde(default)]
    pub default_permission: Option<String>,
    /// How much detail the transcript shows for work steps: "detailed" keeps
    /// the panel's original rendering; "standard" folds a running group's
    /// rows behind its live header.
    #[serde(default = "default_work_details")]
    pub work_details: String,
}

impl Default for PanelSettings {
    fn default() -> Self {
        Self {
            notify_on_finish: yes(),
            commit_agent: String::new(),
            commit_provider: String::new(),
            commit_model: String::new(),
            commit_prompt: String::new(),
            default_permission: None,
            work_details: DEFAULT_WORK_DETAILS.to_owned(),
        }
    }
}

fn panel_settings_key() -> &'static str {
    "agent-gui/settings"
}

/// One project-scoped allow rule the user chose from the permission dialog.
/// `content` is the rule's own command/path restriction, when the CLI offered
/// one; `None` allows the whole tool in this project.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRule {
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

fn permission_rules_key(project: &str) -> String {
    format!("agent-gui/permissions/{project}")
}

pub fn load_permission_rules(project: &str) -> Vec<PermissionRule> {
    crate::host::storage::get(&permission_rules_key(project))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_permission_rules(
    project: &str,
    rules: &[PermissionRule],
) -> Result<(), crate::Error> {
    let json = serde_json::to_string(rules).map_err(|e| crate::Error::Failed(e.to_string()))?;
    set_with_reclaim(&permission_rules_key(project), &json).map(|_| ())
}

pub fn load_panel_settings() -> PanelSettings {
    crate::host::storage::get(panel_settings_key())
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_panel_settings(settings: &PanelSettings) -> Result<(), crate::Error> {
    let json = serde_json::to_string(settings).map_err(|e| crate::Error::Failed(e.to_string()))?;
    set_with_reclaim(panel_settings_key(), &json).map(|_| ())
}

/// Whether a finished turn should notify. A failure to read the record keeps
/// the default (notify), which is the pre-existing behaviour.
pub fn notify_on_finish() -> bool {
    load_panel_settings().notify_on_finish
}

pub fn set_notify_on_finish(enabled: bool) -> Result<(), crate::Error> {
    let mut settings = load_panel_settings();
    settings.notify_on_finish = enabled;
    save_panel_settings(&settings)
}

fn default_work_details() -> String {
    DEFAULT_WORK_DETAILS.to_owned()
}

/// The permission mode new conversations start with: the General preference
/// when the user picked one, else the plugin's `permissionMode` setting, else
/// the built-in workspace-write.
pub fn default_permission() -> String {
    if let Some(mode) = load_panel_settings().default_permission {
        let mode = mode.trim();
        if PERMISSION_MODES.contains(&mode) {
            return mode.to_owned();
        }
    }
    default_permission_from_setting()
}

pub fn set_default_permission(permission: &str) -> Result<(), crate::Error> {
    let permission = permission.trim();
    if !PERMISSION_MODES.contains(&permission) {
        return Err(crate::Error::Invalid(format!(
            "unknown permission mode: {permission}"
        )));
    }
    let mut settings = load_panel_settings();
    settings.default_permission = Some(permission.to_owned());
    save_panel_settings(&settings)
}

/// The work-details level: "detailed" or "standard". An unknown stored value
/// falls back to the original detailed rendering.
pub fn work_details() -> String {
    let mode = load_panel_settings().work_details;
    if WORK_DETAILS_MODES.contains(&mode.as_str()) {
        mode
    } else {
        DEFAULT_WORK_DETAILS.to_owned()
    }
}

pub fn set_work_details(mode: &str) -> Result<(), crate::Error> {
    let mode = mode.trim();
    if !WORK_DETAILS_MODES.contains(&mode) {
        return Err(crate::Error::Invalid(format!(
            "unknown work details mode: {mode}"
        )));
    }
    let mut settings = load_panel_settings();
    settings.work_details = mode.to_owned();
    save_panel_settings(&settings)
}

/// The commit-message configuration as the page sees it.
pub fn commit_config_json() -> serde_json::Value {
    let settings = load_panel_settings();
    serde_json::json!({
        "agent": settings.commit_agent,
        "provider": settings.commit_provider,
        "model": settings.commit_model,
        "prompt": settings.commit_prompt,
    })
}

/// Saves the commit-message configuration (the page's Settings › Commit form).
pub fn set_commit_config(
    agent: String,
    provider: String,
    model: String,
    prompt: String,
) -> Result<(), crate::Error> {
    let mut settings = load_panel_settings();
    settings.commit_agent = agent;
    settings.commit_provider = provider;
    settings.commit_model = model;
    settings.commit_prompt = prompt;
    save_panel_settings(&settings)
}

/// Identifier written into an exported configuration file. Import accepts a
/// file without it too, but rejects a file that names a different format.
pub const CONFIG_FORMAT: &str = "openidea-agent-gui-config";
/// The exported document's schema version; a newer version is refused rather
/// than silently misread.
pub const CONFIG_VERSION: u32 = 1;
const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMPORTED_PROVIDERS: usize = 500;
const MAX_IMPORTED_MODELS: usize = 5000;

/// What one import changed, so the page can report it in a toast.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub providers: usize,
    pub models: usize,
    pub commit: bool,
    pub general: bool,
}

/// The portable configuration: every API provider with its complete record
/// (including the API key and model list), the commit-message settings and
/// the General settings. API keys are included on purpose — an import on
/// another machine would otherwise restore endpoints that cannot authenticate.
pub fn export_config_json() -> Value {
    let providers = load_providers();
    let settings = load_panel_settings();
    json!({
        "format": CONFIG_FORMAT,
        "version": CONFIG_VERSION,
        "exportedAt": now(),
        "providers": providers,
        "commitConfig": {
            "agent": settings.commit_agent,
            "provider": settings.commit_provider,
            "model": settings.commit_model,
            "prompt": settings.commit_prompt,
        },
        "generalConfig": {
            "notifyOnFinish": settings.notify_on_finish,
            "defaultPermission": default_permission(),
            "workDetails": work_details(),
        },
    })
}

/// Parses an exported configuration and replaces the API/model,
/// commit-message and General configuration with it. A file without a
/// `providers`, `commitConfig` or `generalConfig` field changes nothing and
/// is an error; when one of them is present the corresponding configuration
/// is replaced whole. Older files without `generalConfig` leave the General
/// preferences untouched.
pub fn import_config_text(text: &str) -> Result<ImportResult, String> {
    if text.len() > MAX_CONFIG_BYTES {
        return Err("the configuration file is too large".into());
    }
    let value: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    import_config_value(&value)
}

pub fn import_config_value(value: &Value) -> Result<ImportResult, String> {
    let Some(object) = value.as_object() else {
        return Err("expected a JSON object".into());
    };
    if let Some(format_value) = object.get("format") {
        let Some(format) = format_value.as_str() else {
            return Err("format must be a string".into());
        };
        if format != CONFIG_FORMAT {
            return Err(format!("unrecognised format: {format}"));
        }
    }
    if let Some(version_value) = object.get("version") {
        let Some(version) = version_value.as_u64() else {
            return Err("version must be an integer".into());
        };
        if version > u64::from(CONFIG_VERSION) {
            return Err(format!("unsupported version: {version}"));
        }
    }
    let providers_present = object.contains_key("providers");
    let commit_present = object.contains_key("commitConfig");
    let general_present = object.contains_key("generalConfig");
    if !providers_present && !commit_present && !general_present {
        return Err("the configuration contains no providers, commitConfig or generalConfig".into());
    }

    // Parse and validate everything before writing, so a malformed file
    // cannot leave half of the configuration replaced.
    let mut result = ImportResult::default();
    let providers = if providers_present {
        let list = object
            .get("providers")
            .and_then(Value::as_array)
            .ok_or_else(|| "providers must be a list".to_owned())?;
        if list.len() > MAX_IMPORTED_PROVIDERS {
            return Err(format!("too many providers (limit {MAX_IMPORTED_PROVIDERS})"));
        }
        let mut providers = Vec::with_capacity(list.len());
        let mut seen = std::collections::HashSet::new();
        for (index, item) in list.iter().enumerate() {
            let provider = imported_provider(item, index, &mut seen)?;
            result.models += provider.models.len();
            providers.push(provider);
        }
        if result.models > MAX_IMPORTED_MODELS {
            return Err(format!("too many models (limit {MAX_IMPORTED_MODELS})"));
        }
        result.providers = providers.len();
        Some(providers)
    } else {
        None
    };
    let mut settings = if commit_present {
        match object.get("commitConfig") {
            Some(Value::Null) => None,
            Some(Value::Object(commit)) => {
                let text = |key: &str| commit.get(key).and_then(Value::as_str).unwrap_or_default();
                let mut settings = load_panel_settings();
                settings.commit_agent = text("agent").trim().to_owned();
                settings.commit_provider = text("provider").trim().to_owned();
                settings.commit_model = text("model").trim().to_owned();
                settings.commit_prompt = text("prompt").to_owned();
                result.commit = true;
                Some(settings)
            }
            _ => return Err("commitConfig must be an object".into()),
        }
    } else {
        None
    };
    if general_present {
        match object.get("generalConfig") {
            Some(Value::Null) => {}
            Some(Value::Object(general)) => {
                let settings = settings.get_or_insert_with(load_panel_settings);
                if let Some(value) = general.get("notifyOnFinish") {
                    settings.notify_on_finish = value
                        .as_bool()
                        .ok_or_else(|| "generalConfig.notifyOnFinish must be a boolean".to_owned())?;
                }
                if let Some(value) = general.get("defaultPermission") {
                    if value.is_null() {
                        settings.default_permission = None;
                    } else {
                        let mode = value
                            .as_str()
                            .ok_or_else(|| "generalConfig.defaultPermission must be a string".to_owned())?
                            .trim();
                        if !PERMISSION_MODES.contains(&mode) {
                            return Err(format!("unknown default permission: {mode}"));
                        }
                        settings.default_permission = Some(mode.to_owned());
                    }
                }
                if let Some(value) = general.get("workDetails") {
                    let mode = value
                        .as_str()
                        .ok_or_else(|| "generalConfig.workDetails must be a string".to_owned())?
                        .trim();
                    if !WORK_DETAILS_MODES.contains(&mode) {
                        return Err(format!("unknown work details mode: {mode}"));
                    }
                    settings.work_details = mode.to_owned();
                }
                result.general = true;
            }
            _ => return Err("generalConfig must be an object".into()),
        }
    }

    if let Some(providers) = &providers {
        save_providers(providers).map_err(|e| e.to_string())?;
    }
    if let Some(settings) = &settings {
        save_panel_settings(settings).map_err(|e| e.to_string())?;
    }
    Ok(result)
}

/// One imported provider, sanitised like the edit form does: unknown API
/// formats fall back to the default, extra formats are known dialects other
/// than the primary one, and a missing or duplicate id gets a fresh one so an
/// imported file cannot collide with an existing record.
fn imported_provider(
    item: &Value,
    index: usize,
    seen: &mut std::collections::HashSet<String>,
) -> Result<Provider, String> {
    let Some(map) = item.as_object() else {
        return Err(format!("providers[{index}] must be an object"));
    };
    let text = |key: &str| map.get(key).and_then(Value::as_str).unwrap_or_default();
    let raw_id = text("id").trim();
    let mut id = if !valid_provider_id(raw_id) {
        format!("provider-{}-{}", now(), index)
    } else {
        raw_id.to_owned()
    };
    if seen.contains(&id) {
        let base = id.clone();
        let mut suffix = 2;
        loop {
            let candidate = format!("{base}-{suffix}");
            if !seen.contains(&candidate) {
                id = candidate;
                break;
            }
            suffix += 1;
        }
    }
    seen.insert(id.clone());

    let name = match text("name").trim() {
        "" => "Provider".to_owned(),
        name => name.to_owned(),
    };
    let api_format = match text("apiFormat").trim() {
        format if crate::models::API_FORMATS.contains(&format) => format.to_owned(),
        _ => "openai-chat-completions".to_owned(),
    };
    let mut extra_formats = Vec::new();
    if let Some(list) = map.get("extraFormats").and_then(Value::as_array) {
        for format in list.iter().filter_map(Value::as_str) {
            if crate::models::API_FORMATS.contains(&format)
                && format != api_format
                && !extra_formats.iter().any(|entry| entry == format)
            {
                extra_formats.push(format.to_owned());
            }
        }
    }
    let models = map
        .get("models")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(imported_model).collect())
        .unwrap_or_default();
    Ok(Provider {
        id,
        name,
        base_url: text("baseUrl").trim().to_owned(),
        api_key: text("apiKey").to_owned(),
        api_format,
        extra_formats,
        models,
        enabled: map.get("enabled").and_then(Value::as_bool).unwrap_or(true),
    })
}

/// A provider id is used as a map key in the panel as well as in storage, so
/// imported ids are restricted to a small safe alphabet and cannot name an
/// object prototype member.
pub(crate) fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !matches!(id, "__proto__" | "prototype" | "constructor")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn imported_model(item: &Value) -> Option<ProviderModel> {
    match item {
        Value::String(name) => {
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(ProviderModel {
                name: name.to_owned(),
                enabled: true,
                ..ProviderModel::default()
            })
            .map(model_with_defaults)
        }
        Value::Object(map) => {
            let name = map.get("name").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let mut thinking = Vec::new();
            if let Some(levels) = map.get("thinking").and_then(Value::as_array) {
                for level in levels.iter().filter_map(Value::as_str) {
                    if crate::THINKING_LEVELS.contains(&level) && !thinking.iter().any(|e| e == level) {
                        thinking.push(level.to_owned());
                    }
                }
            }
            let token_limit = |key: &str| {
                map.get(key)
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
            };
            Some(ProviderModel {
                name: name.to_owned(),
                context_window: token_limit("contextWindow"),
                max_output: token_limit("maxOutput"),
                thinking,
                images: map.get("images").and_then(Value::as_bool).unwrap_or(true),
                enabled: map.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            })
            .map(model_with_defaults)
        }
        _ => None,
    }
}

/// The providers as the page sees them: everything except the key itself,
/// which only leaves through `provider_key` when the user asks to reveal it.
pub fn providers_json() -> serde_json::Value {
    json_of_providers(&load_providers())
}

fn json_of_providers(providers: &[Provider]) -> serde_json::Value {
    serde_json::json!(
        providers
            .iter()
            .map(|p| serde_json::json!({
                "id": p.id,
                "name": p.name,
                "baseUrl": p.base_url,
                "apiFormat": p.api_format,
                "extraFormats": p.extra_formats,
                "hasKey": !p.api_key.is_empty(),
                "enabled": p.enabled,
                "models": p.models,
            }))
            .collect::<Vec<_>>()
    )
}

/// The saved key for one provider, for the form's "Show" button.
pub fn provider_key(id: &str) -> String {
    load_providers()
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| p.api_key)
        .unwrap_or_default()
}

/// Flips one configuration's enabled flag, keeping everything else. Returns
/// whether anything changed, so the caller can answer the page with a fresh
/// snapshot instead of guessing.
pub fn set_provider_enabled(id: &str, enabled: bool) -> bool {
    let mut providers = load_providers();
    let Some(provider) = providers.iter_mut().find(|p| p.id == id) else {
        return false;
    };
    provider.enabled = enabled;
    save_providers(&providers).is_ok()
}

/// The published-version lists fetched for the install pickers, so opening
/// the panel does not hit the registry again. Only an explicit refresh (or a
/// first visit, when an agent has no list yet) asks for new data.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VersionEntry {
    /// Unix time of the fetch.
    pub at: u64,
    pub versions: Vec<String>,
    /// Why the last fetch failed, when it did. Kept so opening the panel
    /// again shows the reason instead of retrying the same request.
    #[serde(default)]
    pub error: Option<String>,
}

pub type VersionCache = std::collections::BTreeMap<String, VersionEntry>;

const VERSIONS_KEY: &str = "agent-gui/versions";

pub fn load_version_cache() -> VersionCache {
    let mut cache: VersionCache = crate::host::storage::get(VERSIONS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    // A list written before per-platform builds were filtered still holds the
    // other platforms' packages (codex's `0.177.1-win32-x64` and friends).
    // Sanitizing on read cleans it without waiting for a refresh.
    for entry in cache.values_mut() {
        entry.versions =
            crate::install::without_platform_variants(std::mem::take(&mut entry.versions));
    }
    cache
}

pub fn save_version_cache(cache: &VersionCache) {
    if let Ok(json) = serde_json::to_string(cache) {
        let _ = set_with_reclaim(VERSIONS_KEY, &json);
    }
}

pub fn cache_version_list(agent: &str, versions: &[String]) {
    let mut cache = load_version_cache();
    cache.insert(
        agent.to_owned(),
        VersionEntry {
            at: now(),
            versions: versions.to_vec(),
            error: None,
        },
    );
    save_version_cache(&cache);
}

/// Records a failed listing, so the next panel open does not repeat it
/// before the daily refresh.
pub fn cache_version_error(agent: &str, error: &str) {
    let mut cache = load_version_cache();
    cache.insert(
        agent.to_owned(),
        VersionEntry {
            at: now(),
            versions: Vec::new(),
            error: Some(error.to_owned()),
        },
    );
    save_version_cache(&cache);
}

/// The cached lists and failure reasons as the page consumes them, read once.
/// A snapshot wants both, and each accessor used to parse the same storage
/// record; this reads it a single time.
pub fn version_cache_jsons() -> (serde_json::Value, serde_json::Value) {
    let cache = load_version_cache();
    let lists = serde_json::json!(
        cache
            .iter()
            .map(|(id, entry)| (id.clone(), entry.versions.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
    );
    let errors = serde_json::json!(
        cache
            .iter()
            .filter_map(|(id, entry)| entry.error.clone().map(|error| (id.clone(), error)))
            .collect::<std::collections::BTreeMap<_, _>>()
    );
    (lists, errors)
}

/// One agent's cached probe result: whether its CLI is installed, the version
/// it printed, the models it knows and the launcher that was found.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProbe {
    pub id: String,
    pub installed: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub program: Option<String>,
    /// Why the host refused the probe's shell, when it did. Persisted so the
    /// permission hint survives a plugin reload while the cache is still fresh.
    #[serde(default)]
    pub denied: Option<String>,
    /// The `process:<program>` capability named by that refusal.
    #[serde(default)]
    pub denied_capability: Option<String>,
    /// The project was in Restricted Mode (untrusted), so the host refused
    /// every process launch before naming a capability. Persisted with the
    /// same cache so the panel explains the real fix after a reload.
    #[serde(default)]
    pub project_untrusted: bool,
}

/// The detection cache, so opening the panel does not re-run every agent's
/// `--version`. `at` is the Unix time of the last *complete* sweep; the panel
/// refreshes it at most once a day in the background.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DetectionCache {
    pub at: u64,
    #[serde(default)]
    pub agents: Vec<AgentProbe>,
}

const DETECTION_KEY: &str = "agent-gui/detection";

pub fn load_detection() -> DetectionCache {
    crate::host::storage::get(DETECTION_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_detection(cache: &DetectionCache) {
    if let Ok(json) = serde_json::to_string(cache) {
        let _ = set_with_reclaim(DETECTION_KEY, &json);
    }
}
#[cfg(test)]
mod regression_tests {
    use super::*;

    // `take_evicted_chats` drains process-wide state, so these two tests must
    // not run against each other.
    static RECLAIM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn reclaiming_storage_deletes_diff_texts_before_transcripts() {
        use openidea_plugin::mock::MockHost;
        let _guard = RECLAIM_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _mock = MockHost::install().with_capabilities(&["storage"]);
        let _ = take_evicted_chats();
        let mut state = ProjectState::default();
        let mut chat = Chat::new("recent".into(), "claude", "ask");
        chat.updated = 5;
        state.touch_meta(&chat);
        state.tabs = vec!["recent".into()];
        state.active = Some("recent".into());
        save_state("/project", &state).unwrap();
        save_chat("/project", &mut chat).unwrap();
        let diff_key = "agent-gui/change-text//project/recent::m1::/a.txt".to_owned();
        crate::host::storage::set(&diff_key, &"x".repeat(4096)).unwrap();

        let freed = reclaim_storage(&chat_key("/project", "recent"), 1);
        assert!(freed.0 > 0);
        assert!(
            crate::host::storage::get(&diff_key).unwrap().is_none(),
            "auxiliary diff text is reclaimed first"
        );
        assert!(
            load_chat("/project", "recent").is_some(),
            "the transcript stays"
        );
    }

    #[test]
    fn reclaiming_storage_drops_oldest_history_and_keeps_tabs_and_current_chat() {
        use openidea_plugin::mock::MockHost;
        let _guard = RECLAIM_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _mock = MockHost::install().with_capabilities(&["storage"]);
        let _ = take_evicted_chats();
        let mut state = ProjectState::default();
        for (id, updated) in [("tab", 1u64), ("old", 2), ("recent", 5)] {
            let mut chat = Chat::new(id.into(), "claude", "ask");
            chat.updated = updated;
            chat.messages.push(Message::user("m".into(), id.to_owned()));
            state.touch_meta(&chat);
            save_chat("/project", &mut chat).unwrap();
        }
        state.tabs = vec!["tab".into()];
        state.active = Some("tab".into());
        save_state("/project", &state).unwrap();
        let orphan_key = chat_key("/project", "orphan");
        crate::host::storage::set(&orphan_key, "{}").unwrap();

        reclaim_storage(&chat_key("/project", "recent"), 10_000);

        assert!(crate::host::storage::get(&orphan_key).unwrap().is_none());
        assert!(load_chat("/project", "old").is_none(), "oldest history goes first");
        assert!(load_chat("/project", "recent").is_some(), "the chat being saved stays");
        assert!(load_chat("/project", "tab").is_some(), "open tabs are never evicted");
        let stored = load_state("/project");
        assert!(stored.chats.iter().all(|chat| chat.id != "old"));
        assert!(stored.chats.iter().any(|chat| chat.id == "recent"));
        assert_eq!(stored.tabs, ["tab"]);
        assert!(take_evicted_chats().contains(&("/project".into(), "old".into())));
    }

    #[test]
    fn segments_are_trimmed_with_the_same_cap_as_the_text() {
        let mut segments = vec![
            Segment { kind: "thinking".into(), text: "abc".into(), group: None },
            Segment { kind: "text".into(), text: "0123456789".into(), group: None },
            Segment { kind: "text".into(), text: "more".into(), group: None },
        ];
        trim_segments(&mut segments, 6);
        let text: String = segments
            .iter()
            .filter(|segment| segment.kind == "text")
            .map(|segment| segment.text.as_str())
            .collect();
        assert!(text.starts_with("012345"));
        assert!(text.ends_with("(truncated)"));
        assert!(!text.contains("more"));
        assert_eq!(segments[0].text, "abc");
    }

    #[test]
    fn storage_ids_reject_path_separators_and_delimiters() {
        assert!(valid_storage_id("chat-abc-123"));
        assert!(!valid_storage_id("../providers"));
        assert!(!valid_storage_id("a/b"));
        assert!(!valid_storage_id("msg::x"));
        assert!(!valid_provider_id("__proto__"));
        assert!(valid_provider_id("provider-1"));
    }

    #[test]
    fn import_rejects_non_numeric_versions_and_sanitizes_provider_ids() {
        use openidea_plugin::mock::MockHost;
        let _mock = MockHost::install().with_capabilities(&["storage"]);
        assert!(import_config_value(&serde_json::json!({
            "version": "99",
            "providers": []
        }))
        .is_err());
        assert!(import_config_value(&serde_json::json!({
            "format": 5,
            "providers": []
        }))
        .is_err());
        let result = import_config_value(&serde_json::json!({
            "providers": [{
                "id": "../../evil",
                "name": "Evil",
                "models": ["m"]
            }]
        }))
        .unwrap();
        assert_eq!(result.providers, 1);
        let providers = load_providers();
        assert_ne!(providers[0].id, "../../evil");
        assert!(valid_provider_id(&providers[0].id));
    }

    #[test]
    fn upsert_meta_moves_an_updated_chat_to_the_top() {
        let mut state = ProjectState::default();
        state.upsert_meta(ChatMeta {
            id: "a".into(),
            title: "A".into(),
            agent: "dsh".into(),
            updated: 1,
            messages: 1,
        });
        state.upsert_meta(ChatMeta {
            id: "b".into(),
            title: "B".into(),
            agent: "dsh".into(),
            updated: 2,
            messages: 1,
        });
        state.upsert_meta(ChatMeta {
            id: "a".into(),
            title: "A2".into(),
            agent: "dsh".into(),
            updated: 3,
            messages: 2,
        });
        assert_eq!(state.chats[0].id, "a");
        assert_eq!(state.chats[0].title, "A2");
        assert_eq!(state.chats[1].id, "b");
    }
}
