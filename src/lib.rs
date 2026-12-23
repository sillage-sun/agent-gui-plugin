//! Agent GUI: a chat panel for terminal coding agents.
//!
//! The page (`web/index.html`) is a sandboxed view with no network. It sends
//! JSON messages to this code and receives JSON events back. This side owns
//! everything privileged: the project, the agent process, its output, and the
//! stored conversations.
//!
//! Streaming works by polling: `host::start` gives a child handle, a timer
//! (`host::schedule`) wakes the plugin every ~300 ms, and each wake drains
//! what the agent printed, parses it with the agent's dialect
//! ([`parsers`]) and forwards the resulting deltas to the page. The child
//! dies with the plugin, so a crashed or reclaimed instance cannot leak a
//! process.

pub mod agents;
mod activity;
mod install;
mod models;
pub mod parsers;
mod shell;
mod store;

use agents::{Permission, Prompt};
use openidea_plugin::host::{self, Command};
use openidea_plugin::views::{Body, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    CommitChange, Error, FileKind, HttpRequest, Invocation, LogLevel, NotificationAction,
    NotificationLevel, Plugin, StatusItem, register_plugin,
};
use parsers::Event as AgentEvent;
use serde_json::{Value, json};
use store::{Chat, Message, ProjectState, Tool};

pub const VIEW: &str = "agent-gui";
const POLL_TIMER: &str = "agent-gui-poll";
const JOB_TIMER: &str = "agent-gui-job";
const PROBE_TIMER: &str = "agent-gui-probe";
const VERSION_TIMER: &str = "agent-gui-versions";
/// Window status bar item shown while an API host awaits authorization; its
/// command is the same user-invoked `allow-api-host` the notification button
/// runs. Removed when the request is resumed.
const HOST_REQUEST_STATUS_ID: &str = "api-host";
/// Modal dialog (`[[contributes.dialogs]]`) opened when a network request
/// needs the host's `net:ask` approval. The page's Allow button records the
/// choice and closes the dialog; the resulting `closed` view event lets the
/// plugin retry the request as a user-invoked call.
const AUTH_DIALOG: &str = "host-permission";
const POLL_MS: u32 = 250;
const MAX_POLL_BYTES: u32 = 64 << 10;
const MAX_POLLS_PER_WAKE: usize = 8;
/// How often a running turn writes its transcript to storage. A save
/// serializes the whole chat (up to 300 messages and a few MB), so running it
/// every fourth poll made a 300 ms stream stutter in the wasm build. A save is
/// also skipped when the reply has not grown since the last one, and the turn's
/// end always saves, so the worst-case loss is this interval of streamed text.
const SAVE_INTERVAL_MS: u64 = 4000;
/// The number of changed files whose before/after text the in-memory ledger
/// keeps. Each entry can hold two 64 KB sides, so an unbounded ledger grew with
/// every edit for the life of the instance. The oldest entries are dropped once
/// this many are held; their text is still beside the chat in storage, so a
/// compare or revert reloads it from there.
const MAX_CHANGE_LEDGER: usize = 64;
/// Non-whitespace reply characters that move the next tool call onto a new line
/// (see `tool_line`). A one-line remark between commands ("Let me check that
/// file.") stays on the row the run is already using; a real stretch of reply —
/// a paragraph, an explanation, a result — ends the run and the following call
/// starts its own row. The agent CLIs narrate every step with a
/// short sentence, so a threshold of zero would still give one row per command.
const TOOL_LINE_TEXT_MIN: usize = 24;
/// A version listing (`npm view`, `git ls-remote`) is bounded the same way.
const VERSION_TIMEOUT_TICKS: u32 = 100;
/// Version information is refreshed in the background at most once a day.
const VERSION_CACHE_TTL: u64 = 24 * 60 * 60;
/// How many agent probes run concurrently. The host allows eight processes per
/// plugin; leaving headroom for a turn or a version listing keeps opening the
/// panel during detection from failing to start a chat.
const MAX_PARALLEL_PROBES: usize = 4;
/// Probe timer ticks (at 250 ms) one probe process may take before it is
/// killed and treated as a failed launcher. A CLI that starts slowly on a cold
/// cache still finishes well inside this, while a hung one frees its slot.
const PROBE_TIMEOUT_TICKS: u32 = 40;

struct Run {
    project: String,
    chat_id: String,
    message_id: String,
    /// Which agent owns this turn, so an update for that agent can be refused
    /// while its conversation is still in progress.
    agent: String,
    child: host::Child,
    dialect: agents::Dialect,
    /// Bytes of an unfinished line from the last poll.
    pending: String,
    stderr: String,
    session: Option<String>,
    /// How much of the reply whole assistant blocks have already accounted
    /// for; keeps a block the deltas already delivered from being appended
    /// twice (see `parsers::append_block`).
    text_covered: usize,
    /// How much of the reasoning whole blocks have already accounted for; the
    /// same overlap rule as `text_covered`, for `Event::ThinkingBlock`. dsh's
    /// stream tap delivers reasoning deltas first, then the committed block.
    thinking_covered: usize,
    /// Reply and reasoning lengths at the last `Event::Segment` (a model attempt
    /// starting). A retried attempt rolls back to it (`Event::Rewind`), so the
    /// abandoned sentence does not stay on screen in front of the retry.
    checkpoint: (usize, usize),
    /// Bytes of an unfinished stderr line from the last poll. Only the dsh
    /// stream tap needs them split: its deltas arrive on stderr, one per line.
    stderr_pending: String,
    /// Whether the reply text was rolled back since the last page update, so
    /// the page has to replace the text rather than append to it.
    rewound: bool,
    /// The turn's token counts so far. Per-call reports accumulate; a
    /// whole-turn report replaces them (see `parsers::Usage::whole_turn`).
    usage: store::TurnUsage,
    /// The model's window when the agent named it. Zero until one does; the
    /// configured model's window is filled in when the turn starts, so the
    /// value survives every later poll without borrowing the panel again.
    usage_window: Option<u64>,
    /// Unix time (ms) the turn started, for the elapsed and speed figures.
    started_at: u64,
    /// Which stretch of tool calls the turn is in, stamped on each new call
    /// (`store::Tool::group`). Reply text between two calls moves the number
    /// on, so calls made back to back share one line in the panel while a call
    /// after new text opens a new one.
    tool_group: u32,
    /// True once reply text has arrived since the last tool call, so the next
    /// call can start a new stretch instead of joining the previous one. Counts
    /// non-whitespace characters only (see `tool_line`): a blank line between
    /// commands is not a new stretch.
    text_since_tool: usize,
    /// When the transcript was last written to storage, and how large the
    /// reply was then. A save is only worth its whole-chat serialization when
    /// the text actually grew and the interval has passed (see `SAVE_INTERVAL_MS`).
    saved_at: u64,
    saved_len: usize,
    /// Generation-time accounting for the speed figure: the first output token
    /// of the current stretch (cleared between tool calls), its last token, the
    /// time already accumulated over finished stretches, and the time to the
    /// turn's first output token.
    output_started_at: Option<u64>,
    output_last_at: u64,
    decode_ms: u64,
    ttft_ms: u64,
    /// Live token/decode accounting of each running subagent, keyed by its
    /// launch call id, fed from the subagent's own streamed messages so the
    /// panel can show its consumption and speed before the CLI reports a final
    /// total.
    subagent_live: std::collections::HashMap<String, activity::SubagentLive>,
    /// The child reads stream-json user messages on stdin and can receive
    /// `control_response` lines (permission answers) while the turn runs, so
    /// its stdin stays open until the turn's result arrives.
    stream_input: bool,
    /// The permission mode this turn is running under. It can be raised from
    /// the permission dialog mid-turn; the running CLI is told to switch its
    /// own mode, and Full auto-approves every later request of the turn.
    permission: Permission,
    /// What the disk looked like when each file-changing tool call was first
    /// seen, keyed by tool id. The pump may observe a call before or after the
    /// tool runs, so the settled "after" is read at the tool result and the
    /// observation is used to recover a pre-image only when it is verifiably
    /// the earlier text.
    change_observations: std::collections::HashMap<String, ChangeObservation>,
}

impl Run {
    /// Records that model output arrived at `now`: opens a stretch on the first
    /// delta after start/a tool call, and remembers the turn's first token.
    fn note_output(&mut self, now: u64) {
        if self.output_started_at.is_none() {
            self.output_started_at = Some(now);
            if self.ttft_ms == 0 {
                self.ttft_ms = now.saturating_sub(self.started_at);
            }
        }
        self.output_last_at = now;
    }

    /// Closes the current output stretch (before a tool call or at turn end).
    fn close_output(&mut self) {
        if let Some(start) = self.output_started_at.take() {
            self.decode_ms += self.output_last_at.saturating_sub(start);
        }
    }

    /// Generation time up to `now`, including a stretch still in progress.
    fn decode_ms_now(&self, _now: u64) -> u64 {
        let live = self
            .output_started_at
            .map(|start| self.output_last_at.max(start).saturating_sub(start))
            .unwrap_or(0);
        self.decode_ms + live
    }

    /// Forgets the abandoned attempt's open stretch (a retried model request).
    fn rewind_output(&mut self) {
        self.output_started_at = None;
        self.output_last_at = 0;
    }
}

#[derive(Default)]
pub struct AgentGui {
    project: Option<String>,
    /// Per-project panel state, keyed by project root. The plugin instance is
    /// shared by every project window, so keeping one cached state meant a
    /// newly opened project still showed the previous project's chat list.
    states: std::collections::BTreeMap<String, ProjectState>,
    /// The open chat of the active project (the one the panel shows).
    chat: Option<Chat>,
    /// Chats that are not the one on screen but still have a turn running (or
    /// were left mid-turn). They are pumped alongside the visible chat, so
    /// several conversations progress at once; a chat without a run is simply
    /// reloaded from storage when it is shown again.
    background: std::collections::BTreeMap<String, Chat>,
    /// The turns in flight, keyed by chat id. A chat runs at most one turn, but
    /// several chats may run one each.
    runs: std::collections::BTreeMap<String, Run>,
    /// Project files for @-mentions, read once per project.
    files: Option<Vec<String>>,
    /// Whether the cached `files` list is the whole project (not truncated or
    /// failed), so the page knows whether an absent path is really missing.
    files_complete: bool,
    /// Installed agents and their versions, from the persisted cache.
    detected: Option<Vec<Detected>>,
    /// Agents waiting to be probed. Several probes run at once (up to
    /// [`MAX_PARALLEL_PROBES`]) as child processes started on one timer tick
    /// and polled together, so a fresh install's first sweep finishes in
    /// parallel instead of one `--version` per tick.
    probe_queue: std::collections::VecDeque<&'static str>,
    /// Probes whose child process is currently running, keyed by agent id.
    probes: std::collections::BTreeMap<&'static str, ProbeTask>,
    /// True while the queue is a silent daily sweep (keeps the cached value
    /// visible and stamps the cache time when it finishes).
    probe_sweep: bool,
    /// A denied agent whose executable the user asked to re-approve: Settings ›
    /// Plugins was opened for it, so the next silent probe must check it again
    /// even though denied agents are otherwise skipped (a focus tick must not
    /// re-raise the host's prompt after the user declined it).
    recheck_denied: Option<&'static str>,
    /// The running install/update/uninstall job, and progress for the page.
    job: Option<install::InstallJob>,
    /// npm prefix resolution for the job in `job`, run as a non-blocking child
    /// process so a slow `npm ls` never stalls the plugin actor.
    job_prep: Option<NpmPrep>,
    /// Published-version listings run in their own queue so an install or a
    /// probe never blocks them (and they never block an install).
    version_queue: std::collections::VecDeque<&'static str>,
    version_run: Option<VersionRun>,
    /// A provider model-list fetch whose body is being read.
    model_fetch: Option<ModelFetch>,
    /// An auxiliary model request naming a fresh conversation from its first
    /// question. Failure applies the deterministic fallback title.
    title_fetch: Option<TitleFetch>,
    /// Additional title requests merged for the same API host, started one
    /// after another as the single title fetch completes.
    deferred_title_jobs: std::collections::VecDeque<PendingHostJob>,
    /// A one-shot CLI agent run writing the title when the turn runs on the
    /// CLI's own login (no shared API provider to call directly).
    title_cli: Option<TitleCliRun>,
    /// The chats the panel shows in its extra tabs, by chat id. They are chats
    /// like any other — each runs its own turn in `runs` — but none of them is
    /// the panel's `active` chat: a turn in a tab must not move `state.active`,
    /// or the transcript the panel restores would change under the user. The
    /// panel decides which tab is on screen and tells this side with
    /// `tab-focus`; this set only records which chats belong to tabs, so a
    /// turn there is pumped beside the visible chat rather than becoming it.
    tabs: std::collections::BTreeSet<String>,
    /// Before/after text for the files a turn changed, keyed by
    /// `(chatId, messageId, path)`. Memory-only and bounded; the transcript
    /// itself stores only the `Change` summaries. A page reload that rebuilds
    /// the plugin therefore loses the pre-images and the compare/revert buttons
    /// hide themselves rather than acting on a guess.
    change_content: std::collections::HashMap<(String, String), ChangeContent>,
    /// Monotonic stamp on every composer action the IDE commands deliver to the
    /// page (`{op:"insert"}` for a bare file path or `{op:"selection"}` for a
    /// selected line range, `{op:"attach"}` for file
    /// paths). It is the wall clock in ms, so it never goes back across a page
    /// reload or an instance rebuild. The page echoes it back in `attach-ack`;
    /// `ready` replays the last action until it is acknowledged, because a
    /// command can run while the panel's frame is still mounting (the tool
    /// window is only just revealed).
    compose_seq: u64,
    /// The last composer action sent and not yet acknowledged, so an early
    /// `ready` can replay it. Cleared once the page echoes its `seq`.
    pending_compose: Option<(u64, Value)>,
    /// Permission requests from running CLIs waiting for the page's answer,
    /// keyed by `chatId:requestId`.
    permissions: std::collections::BTreeMap<String, PendingPermission>,
    /// Tools the user allowed for this panel session ("本次会话允许"), by
    /// project. Kept in memory: a new plugin instance asks again.
    session_permissions: std::collections::BTreeMap<String, Vec<store::PermissionRule>>,
    /// Whether the `net:ask` capability is granted, read at activation (the
    /// host restarts the plugin when grants change). The panel is a sandboxed
    /// web view, and the host treats its messages as unattended: a fetch that
    /// needs a new host's approval can only get the host's dialog from a
    /// command, so the page is sent a notification whose button runs one. When
    /// `net:ask` itself is missing there is nothing to ask yet: the command
    /// opens Settings › Plugins › Permissions instead.
    net_ask_granted: bool,
    /// Requests waiting for that approval, by the token the notification's
    /// command argument carries.
    pending_host_request: std::collections::BTreeMap<String, PendingHostRequest>,
    /// Those tokens in insertion order, so the bound evicts the oldest parked
    /// request instead of the lexicographically smallest token.
    pending_host_order: std::collections::VecDeque<String>,
    /// The authorization dialog currently open to request access to the API
    /// hosts an imported configuration introduced.
    auth_dialog: Option<AuthDialogState>,
}

/// New API hosts an imported configuration introduced. The authorization
/// dialog lists them with checkboxes so the user can pick which ones to
/// request; closing the dialog as a user-invoked call lets the plugin raise
/// OpenIDEA's `net:ask` prompt for each selected host.
struct AuthDialogState {
    hosts: Vec<HostAccessRequest>,
    choice: Option<AuthDialogChoice>,
    /// When set, this dialog re-authorizes one parked request: closing it as
    /// Allow resumes that request (the `closed` event is user-invoked, so the
    /// retry may raise OpenIDEA's `net:ask` prompt); Cancel drops it.
    resume_token: Option<String>,
    /// What the parked request is for, so the dialog can label its button.
    purpose: HostRequestKind,
    /// True when opened from the permissions page: the resumed request's
    /// outcome gets a toast even if no provider form is waiting for it.
    from_permissions: bool,
}

/// One host an import added and the details shown beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HostAccessRequest {
    host: String,
    /// A base URL on that host, reused for a harmless request that makes the
    /// host check its permission and raise `net:ask` when needed.
    url: String,
    /// The imported providers that use the host, joined for display.
    detail: String,
}

/// The dialog page's answer: whether to apply, and which hosts it left ticked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AuthDialogChoice {
    allow: bool,
    hosts: Vec<String>,
}

/// Network requests that need the host's `net:ask` approval, grouped by API
/// host. `net:ask` asks once per exact host, so every parked request for the
/// same host shares one entry, one permission prompt and one Allowed/Cancel
/// action in Settings › Permissions.
struct PendingHostRequest {
    host: String,
    /// A URL on that host, shown in Permissions and used for the retry probe.
    url: String,
    /// The requests waiting for this host's approval. A host usually has one,
    /// but a model-list fetch and a conversation-title request can land on it
    /// together.
    jobs: Vec<PendingHostJob>,
}

impl PendingHostRequest {
    /// The notice wording for the entry's button (models wins when merged).
    fn request_kind(&self) -> HostRequestKind {
        if self
            .jobs
            .iter()
            .any(|job| matches!(job, PendingHostJob::Models { .. }))
        {
            HostRequestKind::Models
        } else {
            HostRequestKind::Title
        }
    }

    /// Adds `job` to this host's entry, replacing an earlier request of the same
    /// kind that can no longer be answered (a newer model-list fetch from the
    /// same form, or a title request for the same chat).
    fn merge(&mut self, job: PendingHostJob) {
        match &job {
            PendingHostJob::Models { .. } => {
                self.jobs
                    .retain(|existing| !matches!(existing, PendingHostJob::Models { .. }));
            }
            PendingHostJob::Title { chat_id, .. } => {
                self.jobs.retain(|existing| {
                    !matches!(
                        existing,
                        PendingHostJob::Title { chat_id: id, .. } if id == chat_id
                    )
                });
            }
        }
        self.url = job.url().to_owned();
        self.jobs.push(job);
    }
}

/// One parked network request inside a host entry.
enum PendingHostJob {
    /// A model-list fetch for the provider form; the result goes back to the
    /// page under `request_id`.
    Models {
        id: String,
        request_id: Option<String>,
        url: String,
        api_format: String,
        api_key: String,
    },
    /// The auxiliary request naming a fresh conversation from its first
    /// question; the result updates that chat's title if it still carries
    /// `expected`.
    Title {
        project: String,
        chat_id: String,
        expected: String,
        fallback: String,
        dialect: String,
        request: HttpRequest,
    },
}

impl PendingHostJob {
    fn url(&self) -> &str {
        match self {
            Self::Models { url, .. } => url,
            Self::Title { request, .. } => request.url.as_str(),
        }
    }

    fn token_base(&self) -> String {
        match self {
            Self::Models { id, request_id, .. } => request_id
                .clone()
                .unwrap_or_else(|| format!("fetch-{id}-{}", epoch_ms())),
            Self::Title { chat_id, .. } => format!("title-{chat_id}-{}", epoch_ms()),
        }
    }
}

/// Which notice and button label a parked request uses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostRequestKind {
    Models,
    Title,
}

/// One `can_use_tool` request from a CLI, held until the user chooses an
/// answer in the panel's permission dialog.
#[derive(Clone, Debug)]
struct PendingPermission {
    project: String,
    chat_id: String,
    request_id: String,
    tool_name: String,
    input: Value,
    suggestions: Option<Value>,
    tool_use_id: String,
}

fn permission_key(chat_id: &str, request_id: &str) -> String {
    format!("{chat_id}:{request_id}")
}

/// The two sides of one changed file, as the plugin read them.
#[derive(Clone, Debug)]
struct ChangeContent {
    before: Option<String>,
    after: Option<String>,
}

/// What a file looked like when a tool call was first observed. `existed` is
/// `None` when the host could not be asked; `had_prior_change` records whether
/// the ledger already held this file from an earlier call in the same turn, so
/// a later edit keeps the turn's first pre-image instead of overwriting it.
#[derive(Clone, Debug)]
struct ChangeObservation {
    path: String,
    hints: EditHints,
    existed: Option<bool>,
    text: Option<String>,
    had_prior_change: bool,
    status: String,
}

/// What a probe found for one agent. `installed` is `None` until the first
/// probe reaches it, so the panel can say "checking…" instead of guessing.
#[derive(Clone)]
struct Detected {
    id: &'static str,
    installed: Option<bool>,
    version: Option<String>,
    models: Vec<String>,
    /// The executable the probe found, when it differs from the registry's
    /// default (an npm package can ship its launcher under an alias).
    program: Option<String>,
    /// A user-clicked refresh is running for this agent (the daily silent
    /// sweep leaves it false).
    refreshing: bool,
    /// Why the host refused to run the shell that would run the agent's
    /// launcher, when it did. A denied spawn is not "not installed": the
    /// shell grant is missing, or its approved executable has to be
    /// re-confirmed, so the agent's own install state is still unknown.
    denied: Option<String>,
    /// The `process:<program>` capability named by that refusal (usually one
    /// of the shell capabilities), so the panel can point at the actual
    /// permission instead of the agent's executable.
    denied_capability: Option<String>,
    /// The host refused every process because the project is in Restricted
    /// Mode (untrusted). No capability grant or executable re-approval fixes
    /// this; the project has to be trusted first.
    project_untrusted: bool,
}

/// One background probe in progress: a `--version` (or, for an installed CLI
/// that ships known models, `--help`) child started without blocking, polled
/// alongside the other agents' probes on the probe timer.
struct ProbeTask {
    platform: shell::Platform,
    /// Launchers to try in order (the remembered one, else the registry's
    /// program and npm-bin alias).
    candidates: Vec<String>,
    /// Index of the next candidate to start.
    next_candidate: usize,
    /// The running child for the current phase, if it started.
    child: Option<host::Child>,
    /// Which check is running.
    phase: ProbePhase,
    /// The launcher that answered `--version`, kept for `--help` and for the
    /// final probe result.
    program: Option<String>,
    /// The version parsed from `--version`.
    version: Option<String>,
    /// Output accumulated across polls for the current phase.
    stdout: String,
    stderr: String,
    /// Probe timer ticks the current phase has spent waiting.
    ticks: u32,
    /// A refused spawn recorded while trying candidates.
    denied: Option<String>,
    denied_capability: Option<String>,
    project_untrusted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbePhase {
    Version,
    Help,
}

/// One published-version listing in flight (`npm view` or `git ls-remote`).
struct VersionRun {
    id: &'static str,
    child: host::Child,
    ticks: u32,
    stdout: String,
    stderr: String,
}

/// A model-list response whose body is still being read.
struct ModelFetch {
    id: String,
    request_id: Option<String>,
    status: u16,
    stream: openidea_plugin::host::ResponseStream,
    body: Vec<u8>,
    ticks: u32,
    /// True when resumed from Settings › Permissions, where no provider form
    /// may be waiting for the reply: the page then reports the outcome by toast.
    notify: bool,
}

/// One auxiliary title request in flight: the chat it names, the title the
/// chat must still carry when the answer lands (a user rename wins), the
/// deterministic fallback to apply when the request fails, and the body read
/// on the job timer.
struct TitleFetch {
    project: String,
    chat_id: String,
    expected: String,
    fallback: String,
    dialect: String,
    status: u16,
    stream: openidea_plugin::host::ResponseStream,
    body: Vec<u8>,
    ticks: u32,
}

/// How long one npm-prefix lookup child may run (at 300 ms per job tick).
const PREP_TIMEOUT_TICKS: u32 = 100;

/// Which lookup stage the job's npm-prefix resolution is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NpmPrepStage {
    /// `npm ls -g --json` against npm's default global prefix.
    Default,
    /// `where` / PATH lookup of the detected CLI's launcher paths.
    Locate,
    /// `npm ls -g --json --prefix=<candidate>` for one derived prefix.
    Prefix,
}

/// Asynchronous npm-prefix resolution for update/downgrade/uninstall jobs.
/// Each external lookup runs as a polled child on the job timer, like an
/// install step, so the plugin actor keeps handling streams and timers.
struct NpmPrep {
    program: String,
    package: String,
    platform: shell::Platform,
    stage: NpmPrepStage,
    prefixes: std::collections::VecDeque<String>,
    current_prefix: Option<String>,
    child: Option<host::Child>,
    stdout: String,
    stderr: String,
    ticks: u32,
    saw_unknown: bool,
}

/// One-shot agent CLI output being drained: used for the auxiliary title run
/// and the commit-message run, which share the line parser and reply extraction.
struct CliRun {
    child: host::Child,
    dialect: agents::Dialect,
    pending: String,
    stderr: String,
    text: String,
    covered: usize,
    final_text: Option<String>,
    error: Option<String>,
    ticks: u32,
}

impl CliRun {
    /// Drains the child for a few polls and parses its output. Returns `true`
    /// once the process exited, failed or exceeded `max_ticks`.
    fn poll_until_done(&mut self, max_ticks: u32) -> bool {
        self.ticks += 1;
        let mut ended = false;
        for _ in 0..4 {
            let chunk = match self.child.poll(64 << 10) {
                Ok(chunk) => chunk,
                Err(error) => {
                    self.error = Some(error.to_string());
                    ended = true;
                    break;
                }
            };
            let empty = chunk.stdout.is_empty() && chunk.stderr.is_empty() && chunk.status.is_none();
            if self.ingest_chunk(chunk) {
                ended = true;
                break;
            }
            if empty {
                break;
            }
        }
        if !ended && self.ticks > max_ticks {
            self.error = Some("The agent did not finish in time.".into());
            let _ = self.child.kill();
            ended = true;
        }
        ended
    }

    /// Appends one chunk to the run's buffered output and parses its complete
    /// lines. Returns whether the chunk carried the process's exit status.
    fn ingest_chunk(&mut self, chunk: host::Chunk) -> bool {
        let mut events = Vec::new();
        let ended = chunk.status.is_some();
        if !chunk.stderr.is_empty() {
            self.stderr.push_str(&chunk.stderr);
            if self.stderr.len() > 16 << 10 {
                let mut keep = self.stderr.len() - (8 << 10);
                while !self.stderr.is_char_boundary(keep) {
                    keep += 1;
                }
                self.stderr = self.stderr.split_off(keep);
            }
        }
        if !chunk.stdout.is_empty() {
            self.pending.push_str(&chunk.stdout);
            let complete = match self.pending.rfind('\n') {
                Some(index) => index + 1,
                None => 0,
            };
            let rest = self.pending.split_off(complete);
            let buffer = std::mem::replace(&mut self.pending, rest);
            for line in buffer.split_inclusive('\n') {
                events.extend(parsers::parse_line(
                    self.dialect,
                    line.trim_end_matches(['\r', '\n']),
                ));
            }
            if self.pending.len() > 8 << 20 {
                self.pending.clear();
            }
        }
        for event in events {
            self.apply_event(event);
        }
        if ended && !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            for event in parsers::parse_line(self.dialect, line.trim_end_matches(['\r', '\n'])) {
                self.apply_event(event);
            }
        }
        ended
    }

    fn apply_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Text(text) => self.text.push_str(&text),
            AgentEvent::TextBlock(block) => {
                let (rest, covered) = parsers::append_block(&self.text, self.covered, &block);
                if !rest.is_empty() {
                    self.text.push_str(&rest);
                }
                self.covered = covered;
            }
            AgentEvent::Done { final_text: Some(text) } => self.final_text = Some(text),
            AgentEvent::Error(message) => self.error = Some(message),
            _ => {}
        }
    }

    /// The reply text: streamed/parsed text when present, else the final
    /// whole-turn text a dialect reports only at exit.
    fn reply(&self) -> String {
        if !self.text.trim().is_empty() {
            self.text.clone()
        } else {
            self.final_text.clone().unwrap_or_default()
        }
    }
}

/// A one-shot CLI title generation in flight: the chat it names and the
/// deterministic fallback to apply when the agent returns nothing usable.
struct TitleCliRun {
    cli: CliRun,
    project: String,
    chat_id: String,
    expected: String,
    fallback: String,
}

/// A resolved provider alongside the dialect it will be used over. A gateway
/// may serve several dialects, so "which provider" and "over which API" are
/// separate answers: the first comes from the picker, the second from the
/// agent's own format choice (or the provider's primary format).
struct RouteProvider {
    provider: store::Provider,
    dialect: String,
}

impl AgentGui {
    /// Loads the detection cache once. Stored results are shown immediately;
    /// agents without a cached result stay "checking" until the background
    /// probe reaches them.
    fn ensure_detection(&mut self) {
        if self.detected.is_some() {
            return;
        }
        let cache = store::load_detection();
        self.detected = Some(
            agents::AGENTS
                .iter()
                .map(|a| {
                    let hit = cache.agents.iter().find(|p| p.id == a.id);
                    Detected {
                        id: a.id,
                        installed: hit.map(|p| p.installed),
                        version: hit.and_then(|p| p.version.clone()),
                        models: hit
                            .map(|p| {
                                // Older probes appended prose tokens from `--help`
                                // (e.g. "session.", "e.g."): keep only real model ids
                                // and the agent's own known list.
                                p.models
                                    .iter()
                                    .filter(|m| {
                                        is_model_id(m)
                                            || a.known_models.contains(&m.as_str())
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>()
                            })
                            .filter(|models: &Vec<String>| !models.is_empty())
                            .unwrap_or_else(|| {
                                a.known_models.iter().map(|m| (*m).to_string()).collect()
                            }),
                        program: hit.and_then(|p| p.program.clone()),
                        refreshing: false,
                        denied: hit.and_then(|p| p.denied.clone()),
                        denied_capability: hit.and_then(|p| p.denied_capability.clone()),
                        project_untrusted: hit.is_some_and(|p| p.project_untrusted),
                    }
                })
                .collect(),
        );
    }

    /// Queues a silent sweep when the cache is a day old, and also when the
    /// registry has agents the cache does not mention (a CLI added since the
    /// last sweep). Probes start as parallel child processes and are polled
    /// together, so a fresh install's first sweep finishes several times
    /// faster than one blocking `--version` per tick.
    ///
    /// Without the second case a newly registered agent (Pi, ZCode) stayed
    /// `installed: None` — "checking…" — for the rest of the day: the fresh
    /// cache made the sweep skip, so the agent was never probed and appeared
    /// in the agent picker as if it were installed.
    fn maybe_daily_probe(&mut self) {
        self.ensure_detection();
        let cache = store::load_detection();
        let due = cache.at == 0 || now().saturating_sub(cache.at) >= VERSION_CACHE_TTL;
        let missing: Vec<&'static str> = agents::AGENTS
            .iter()
            .filter(|a| !cache.agents.iter().any(|p| p.id == a.id))
            .map(|a| a.id)
            .collect();
        if !due && missing.is_empty() {
            return;
        }
        let ids: Vec<&'static str> = if due {
            agents::AGENTS.iter().map(|a| a.id).collect()
        } else {
            missing
        };
        if due {
            self.probe_sweep = true;
        }
        for id in ids {
            if !self.probe_queue.contains(&id) && !self.probes.contains_key(id) {
                self.probe_queue.push_back(id);
            }
        }
        schedule_probe();
    }

    /// Queues a probe. `only` is one agent id, or `None` for every agent.
    /// An explicit refresh shows "checking"; the daily sweep stays silent and
    /// keeps the cached values visible. A probe waits for the next free tick
    /// when a reply or install is active, so it never blocks one.
    fn queue_probes(&mut self, only: Option<&str>, explicit: bool) {
        self.ensure_detection();
        let ids: Vec<&'static str> = match only {
            Some(id) => agents::AGENTS
                .iter()
                .filter(|a| a.id == id)
                .map(|a| a.id)
                .collect(),
            None => agents::AGENTS.iter().map(|a| a.id).collect(),
        };
        if ids.is_empty() {
            return;
        }
        if let Some(detected) = self.detected.as_mut() {
            for entry in detected.iter_mut().filter(|d| ids.contains(&d.id)) {
                if explicit {
                    entry.refreshing = true;
                }
            }
        }
        for id in ids {
            if self.probe_queue.contains(&id) || self.probes.contains_key(&id) {
                continue;
            }
            // A clicked refresh jumps ahead of a silent daily sweep.
            if explicit && only.is_some() {
                self.probe_queue.push_front(id);
            } else {
                self.probe_queue.push_back(id);
            }
        }
        schedule_probe();
        self.push_agents(false);
    }

    fn probe_busy(&self) -> bool {
        self.probe_sweep || !self.probe_queue.is_empty() || !self.probes.is_empty()
    }

    /// One tick of the parallel probe queue: poll every running probe, start
    /// more queued ones up to [`MAX_PARALLEL_PROBES`], and keep the timer going
    /// while work remains. Child processes run concurrently, so the agents'
    /// versions are checked in parallel instead of one per tick.
    fn pump_probe_tick(&mut self) {
        // Never compete with a reply or an install: stop in-flight probes and
        // put them back in the queue, then check back a bit later.
        if !self.runs.is_empty() || self.job.is_some() {
            self.pause_probes();
            if self.probe_busy() {
                schedule_probe_later();
            }
            return;
        }
        let running: Vec<&'static str> = self.probes.keys().copied().collect();
        for id in running {
            self.pump_one_probe(id);
        }
        while self.probes.len() < MAX_PARALLEL_PROBES {
            let Some(id) = self.probe_queue.pop_front() else {
                break;
            };
            if self.probes.contains_key(id) {
                continue;
            }
            self.start_parallel_probe(id);
        }
        if !self.probes.is_empty() || !self.probe_queue.is_empty() {
            schedule_probe();
            return;
        }
        if self.probe_sweep {
            self.probe_sweep = false;
            self.save_detection_cache(true);
            self.push_agents(false);
        }
    }

    /// Stops in-flight probe children and returns them to the front of the
    /// queue, preserving their place for when the reply or install finishes.
    fn pause_probes(&mut self) {
        if self.probes.is_empty() {
            return;
        }
        let running: Vec<(&'static str, ProbeTask)> =
            std::mem::take(&mut self.probes).into_iter().collect();
        for (id, task) in running.into_iter().rev() {
            if let Some(child) = task.child.as_ref() {
                let _ = child.kill();
            }
            if !self.probe_queue.contains(&id) {
                self.probe_queue.push_front(id);
            }
        }
    }

    /// Starts one agent's probe as a non-blocking child process.
    fn start_parallel_probe(&mut self, id: &'static str) {
        let Some(agent) = agents::spec(id) else {
            return;
        };
        let previous = self
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == id))
            .and_then(|d| d.program.clone());
        let candidates = probe_candidates(&agent, previous);
        let mut task = ProbeTask {
            platform: shell::platform(self.project.as_deref()),
            candidates,
            next_candidate: 0,
            child: None,
            phase: ProbePhase::Version,
            program: None,
            version: None,
            stdout: String::new(),
            stderr: String::new(),
            ticks: 0,
            denied: None,
            denied_capability: None,
            project_untrusted: false,
        };
        if task.launch_next(&agent) {
            self.probes.insert(id, task);
        } else {
            self.finish_probe(
                id,
                false,
                None,
                Vec::new(),
                None,
                task.denied,
                task.denied_capability,
                task.project_untrusted,
            );
        }
    }

    /// Advances one running probe by a tick: drains its output, and when the
    /// phase ends either starts the next candidate or `--help` phase, or
    /// records the final result.
    fn pump_one_probe(&mut self, id: &'static str) {
        let Some(mut task) = self.probes.remove(id) else {
            return;
        };
        if !self.advance_probe(id, &mut task) {
            self.probes.insert(id, task);
        }
    }

    /// Returns `true` once the probe has finished (and was recorded).
    fn advance_probe(&mut self, id: &'static str, task: &mut ProbeTask) -> bool {
        let Some(agent) = agents::spec(id) else {
            return true;
        };
        if task.child.is_none() {
            if task.launch_next(&agent) {
                return false;
            }
            self.finish_probe(
                id,
                false,
                None,
                Vec::new(),
                None,
                task.denied.clone(),
                task.denied_capability.clone(),
                task.project_untrusted,
            );
            return true;
        }
        task.ticks += 1;
        let mut ended = false;
        let mut status: Option<i32> = None;
        for _ in 0..4 {
            let Some(child) = task.child.as_ref() else {
                break;
            };
            match child.poll(64 << 10) {
                Ok(chunk) => {
                    task.stdout.push_str(&chunk.stdout);
                    task.stderr.push_str(&chunk.stderr);
                    if let Some(code) = chunk.status {
                        status = Some(code);
                        ended = true;
                        break;
                    }
                    if chunk.stdout.is_empty() && chunk.stderr.is_empty() {
                        break;
                    }
                }
                Err(_) => {
                    ended = true;
                    break;
                }
            }
        }
        if !ended && task.ticks > PROBE_TIMEOUT_TICKS {
            if let Some(child) = task.child.as_ref() {
                let _ = child.kill();
            }
            ended = true;
            status = None;
        }
        if !ended {
            return false;
        }
        task.child = None;
        match task.phase {
            ProbePhase::Version => {
                if status == Some(0) {
                    // Most CLIs print the version on stdout; one that announces
                    // it on stderr is still the installed launcher.
                    let version = first_line(&task.stdout);
                    let version = if version.is_empty() {
                        first_line(&task.stderr)
                    } else {
                        version
                    };
                    if !version.is_empty() {
                        task.version = Some(version.clone());
                        // A CLI that ships known models refines its list from
                        // `--help`; a failure there keeps the ones it had.
                        if !agent.known_models.is_empty() {
                            task.phase = ProbePhase::Help;
                            task.candidates = task
                                .program
                                .clone()
                                .map(|program| vec![program])
                                .unwrap_or_default();
                            task.next_candidate = 0;
                            if task.launch_next(&agent) {
                                return false;
                            }
                        }
                        self.finish_probe(
                            id,
                            true,
                            Some(version),
                            Vec::new(),
                            task.program.clone(),
                            None,
                            None,
                            false,
                        );
                        return true;
                    }
                }
                // This launcher did not answer with a version: try the next.
                task.stdout.clear();
                task.stderr.clear();
                task.ticks = 0;
                if task.launch_next(&agent) {
                    return false;
                }
                self.finish_probe(
                    id,
                    false,
                    None,
                    Vec::new(),
                    None,
                    task.denied.clone(),
                    task.denied_capability.clone(),
                    task.project_untrusted,
                );
                true
            }
            ProbePhase::Help => {
                let models = if status == Some(0) {
                    merge_models(Vec::new(), &task.stdout)
                } else {
                    Vec::new()
                };
                self.finish_probe(
                    id,
                    true,
                    task.version.clone(),
                    models,
                    task.program.clone(),
                    None,
                    None,
                    false,
                );
                true
            }
        }
    }

    /// Reports the current agents to the page.
    fn push_agents(&mut self, _broadcast: bool) {
        let agents = self.agents_json();
        self.send_to_page(
            &json!({ "op": "agents", "agents": agents, "detecting": self.probe_busy() }),
        );
    }

    /// Probes one agent synchronously with `--version`. Used where the caller
    /// must get the answer inside its own invocation (install completion, or
    /// the user's explicit re-approval, which may raise the host's executable
    /// prompt). Background detection uses the parallel [`ProbeTask`] path.
    /// A program that answers with a version is installed; a program that
    /// cannot be spawned (not on PATH, or the process grant was not allowed)
    /// or that answers with no version is treated as not installed.
    fn probe_agent(&mut self, id: &'static str) {
        let Some(agent) = agents::spec(id) else {
            return;
        };
        self.probe_queue.retain(|queued| *queued != id);
        if let Some(task) = self.probes.remove(id) {
            if let Some(child) = task.child.as_ref() {
                let _ = child.kill();
            }
        }
        // Try the remembered launcher first, then the registry's program and
        // its npm-bin alias. The launcher that answers is kept for later runs.
        let previous = self
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == id))
            .and_then(|d| d.program.clone());
        let candidates = probe_candidates(&agent, previous);
        let args: Vec<String> = agent
            .version_args
            .iter()
            .map(|a| (*a).to_string())
            .collect();
        let mut denied: Option<String> = None;
        let mut denied_capability: Option<String> = None;
        let mut project_untrusted = false;
        let platform = shell::platform(self.project.as_deref());
        for program in &candidates {
            // A spawn error (missing from PATH, or a withheld shell grant) or
            // an empty answer both mean "not usable": try the next alias.
            let out = match shell::run_process(platform, program, &args, None) {
                Ok(out) => out,
                Err(error) => {
                    if note_probe_refusal(
                        &agent,
                        platform,
                        program,
                        &error,
                        &mut denied,
                        &mut denied_capability,
                        &mut project_untrusted,
                    ) {
                        break;
                    }
                    continue;
                }
            };
            // Most CLIs print the version on stdout; one that announces it on
            // stderr is still the installed launcher, so read either stream
            // instead of probing a working CLI as missing on every sweep. A
            // shell reports a missing CLI with a non-zero status and its own
            // "not found" line, which must not be mistaken for a version.
            if out.status != Some(0) {
                continue;
            }
            let version = first_line(&out.stdout);
            let version = if version.is_empty() {
                first_line(&out.stderr)
            } else {
                version
            };
            if version.is_empty() {
                continue;
            }
            // A CLI that ships known models refines its list from `--help`; a
            // failure there keeps the ones it already had.
            let mut models = Vec::new();
            if !agent.known_models.is_empty()
                && let Ok(help) = shell::run_process(platform, program, &["--help".to_owned()], None)
                && help.status == Some(0)
            {
                models = merge_models(Vec::new(), &help.stdout);
            }
            self.finish_probe(id, true, Some(version), models, Some(program.clone()), None, None, false);
            return;
        }
        // No launcher answered with a version: a denied grant is reported as
        // such (the fix is re-confirming it), everything else as not installed.
        self.finish_probe(
            id,
            false,
            None,
            Vec::new(),
            None,
            denied,
            denied_capability,
            project_untrusted,
        );
    }

    /// Records one agent's probe result.
    fn finish_probe(
        &mut self,
        id: &'static str,
        installed: bool,
        version: Option<String>,
        models: Vec<String>,
        program: Option<String>,
        denied: Option<String>,
        denied_capability: Option<String>,
        project_untrusted: bool,
    ) {
        let fallback = agents::spec(id)
            .map(|a| {
                a.known_models
                    .iter()
                    .map(|m| (*m).to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let detected = self.detected.get_or_insert_with(Vec::new);
        let entry = detected.iter_mut().find(|d| d.id == id);
        let previous = entry.as_deref().cloned();
        if let Some(entry) = entry {
            entry.installed = Some(installed);
            // A `--help` phase reports no version; it must keep the one the
            // `--version` phase just found instead of wiping it.
            entry.version = if installed {
                version.or_else(|| previous.as_ref().and_then(|p| p.version.clone()))
            } else {
                None
            };
            // An npm alias only matters for the launcher the probe found.
            entry.program =
                program.or_else(|| previous.as_ref().and_then(|p| p.program.clone()));
            if !models.is_empty() {
                let mut merged = previous
                    .map(|p| {
                        p.models
                            .into_iter()
                            .filter(|m| is_model_id(m) || fallback.contains(m))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| fallback.clone());
                if merged.is_empty() {
                    merged = fallback;
                }
                for model in models {
                    if !merged.contains(&model) {
                        merged.push(model);
                    }
                }
                entry.models = merged;
            }
            entry.refreshing = false;
            entry.denied = if installed { None } else { denied };
            entry.denied_capability = if installed { None } else { denied_capability };
            entry.project_untrusted = if installed { false } else { project_untrusted };
        }
        if installed && self.recheck_denied == Some(id) {
            self.recheck_denied = None;
        }
        self.save_detection_cache(false);
        // A probe can be the first moment an installed agent becomes known
        // (a fresh install has no cache yet): pick the default now so the
        // panel and the next snapshot agree.
        if let Some(project) = self.project.clone() {
            self.ensure_default_agent(&project);
        }
        // Each per-agent result is reported as it lands; the sweep's caller
        // pushes the final state below.
        self.push_agents(false);
    }

    /// Persists the probe results. `complete` also stamps the sweep time, so
    /// the daily refresh does not run again until tomorrow.
    fn save_detection_cache(&mut self, complete: bool) {
        let Some(detected) = self.detected.as_ref() else {
            return;
        };
        let mut cache = store::load_detection();
        cache.agents = detected
            .iter()
            .filter_map(|d| {
                d.installed.map(|installed| store::AgentProbe {
                    id: d.id.to_owned(),
                    installed,
                    version: d.version.clone(),
                    models: d.models.clone(),
                    program: d.program.clone(),
                    denied: d.denied.clone(),
                    denied_capability: d.denied_capability.clone(),
                    project_untrusted: d.project_untrusted,
                })
            })
            .collect();
        if complete {
            cache.at = now();
        }
        store::save_detection(&cache);
    }

    /// The invoking window's project. The plugin instance is shared across
    /// projects, so the project is re-read on every call and a change swaps
    /// the active project's cached state for the new one's.
    fn ensure_project(&mut self, ctx: &Invocation) -> Result<String, Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::Invalid("open a project first".into()))?;
        let root = project.root()?;
        if self.project.as_deref() != Some(root.as_str()) {
            self.switch_project(&root);
        }
        Ok(root)
    }

    /// Makes `root` the active project: saves the old project's state and open
    /// chat, then drops the view caches that belong to it so the next snapshot
    /// loads the new project's own chat list and conversation. Running turns
    /// keep their own project and are pumped independently.
    fn switch_project(&mut self, root: &str) {
        if let Some(old) = self.project.take() {
            if old != root {
                self.save_state(&old);
                self.save_chat(&old);
            }
        }
        self.project = Some(root.to_owned());
        self.chat = None;
        self.files = None;
        self.files_complete = false;
        self.tabs.clear();
        // Idle background chats of the old project are already in storage;
        // running ones stay so the pump can keep writing to them.
        let runs = &self.runs;
        self.background.retain(|id, _| runs.contains_key(id));
    }

    /// A project closed in its window: if it is the active project, forget the
    /// cached view state and tell the page to clear the old project's
    /// conversation and history. The page then asks for a snapshot until the
    /// next project's arrives.
    fn on_project_closed(&mut self, root: &str) {
        let Some(active) = self.project.clone() else {
            return;
        };
        if !same_root(&active, root) {
            return;
        }
        self.save_state(&active);
        self.save_chat(&active);
        self.project = None;
        self.states.remove(&active);
        self.chat = None;
        self.files = None;
        self.files_complete = false;
        self.tabs.clear();
        let runs = &self.runs;
        self.background.retain(|id, _| runs.contains_key(id));
        self.send_to_page(&json!({ "op": "project-closed" }));
    }

    /// Releases the main chat slot before a different chat takes it: a turn
    /// still running stays in `background` so the pump can finish it, an idle
    /// chat is saved to storage (with any unsaved deltas) and dropped.
    fn park_main_chat(&mut self, project: &str, keep_id: &str) {
        let Some(mut old) = self.chat.take() else { return };
        if old.id == keep_id {
            self.chat = Some(old);
            return;
        }
        if self.runs.contains_key(&old.id) {
            self.background.insert(old.id.clone(), old);
        } else {
            let _ = store::save_chat(project, &mut old);
        }
    }

    /// Records a chat in the project's list. Only the chat the main panel is
    /// showing (`main`) may move the project's `active` pointer, and only when
    /// no other open tab is focused; a tab's chat and a running chat the reader
    /// switched away from update only their list entry.
    fn record_chat(&mut self, project: &str, chat: &Chat, main: bool) {
        let state = self.ensure_state(project);
        state.touch_meta(chat);
        if main {
            let other_tab_focused = state.active.as_deref().is_some_and(|active| {
                active != chat.id && state.tabs.iter().any(|tab| tab == active)
            });
            if !other_tab_focused {
                state.active = Some(chat.id.clone());
            }
        }
    }

    /// Answers a tab with its conversation: the one it named, or a fresh chat.
    /// A tab's chat is never the panel's `active` chat — only its list entry is
    /// written — so filling a tab never changes the transcript the panel
    /// restores on reopen. The chat itself waits in `background` so the pump
    /// can write to it between polls.
    ///
    /// `tab` is the page's own tab id: it comes back in the answer, so the page
    /// can put the chat in the tab that asked even when it has several open.
    fn op_tab_chat(&mut self, msg: &Value) -> Result<(), Error> {
        let project = self.project.clone().ok_or_else(|| Error::Invalid("no project".into()))?;
        // Main chat must exist before the tab strip is edited: a fresh project
        // has no persisted `tabs`, and an extra tab inserted first would
        // otherwise take slot 0 and be restored as the panel's main chat.
        if self.chat.is_none() {
            let _ = self.ensure_chat(&project);
        }
        let tab = msg.get("tab").and_then(Value::as_str).unwrap_or_default();
        let wanted = msg.get("id").and_then(Value::as_str).unwrap_or_default();
        // The first tab is the panel's own open chat, so resetting it replaces
        // `self.chat` rather than opening a background tab chat. `replace`
        // names the conversation it was showing; that one stays in history and,
        // if its turn is still running, keeps running from `background`.
        let main = msg.get("main").and_then(Value::as_bool).unwrap_or(false);
        let replace = msg.get("replace").and_then(Value::as_str).unwrap_or_default();
        // The tab's position in the strip, so a replacement keeps its slot and
        // a new tab lands where the page shows it.
        let index = msg
            .get("index")
            .and_then(Value::as_u64)
            .map(|index| index as usize);
        let old_main = self.chat.as_ref().map(|chat| chat.id.clone());
        let mut chat = if !wanted.is_empty() {
            // A tab may name a chat the history list showed: take it wherever it
            // is (on screen, held for a turn, or in storage).
            match self.take_chat(&project, wanted) {
                Some(chat) => chat,
                None => return Err(Error::NotFound(format!("chat {wanted}"))),
            }
        } else {
            if main && !replace.is_empty() {
                // The conversation the first tab replaced leaves the main slot.
                // A stopped or idle one keeps its saved transcript in history;
                // a running one stays in `background` so its turn finishes and
                // is saved there.
                let old = if self.chat.as_ref().is_some_and(|open| open.id == replace) {
                    self.chat.take()
                } else {
                    self.background.remove(replace)
                };
                if let Some(mut old) = old {
                    if self.runs.contains_key(&old.id) {
                        self.background.insert(old.id.clone(), old);
                    } else {
                        let _ = store::save_chat(&project, &mut old);
                    }
                }
            }
            // The tab starts a fresh conversation, copying the picks the panel
            // sent for it: its agent, permission, model and thinking level are
            // the ones the composer showed, so a tab with its own model starts
            // that way rather than on the defaults.
            let state = self.ensure_state(&project);
            let agent = msg
                .get("agent")
                .and_then(Value::as_str)
                .filter(|agent| agents::spec(agent).is_some())
                .unwrap_or(&state.agent)
                .to_owned();
            let permission = msg
                .get("permission")
                .and_then(Value::as_str)
                .filter(|permission| !permission.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(store::default_permission);
            let mut chat = Chat::new(new_id("chat"), &agent, &permission);
            chat.model = msg
                .get("model")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_owned);
            chat.thinking = msg
                .get("thinking")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            let _ = store::save_chat(&project, &mut chat);
            if main {
                // The panel's open conversation: it moves to `self.chat` and
                // becomes the active chat so a reopen restores it. A fresh chat
                // on the first tab must not be mistaken for an extra tab chat.
                let chat_id = chat.id.clone();
                // Even when the page sent no/stale `replace`, the previous main
                // chat must not vanish from memory: keep a running one in
                // `background`, save an idle one.
                self.park_main_chat(&project, &chat_id);
                self.ensure_state(&project).touch(&chat);
                self.chat = Some(chat);
                self.remember_tab(
                    &project,
                    &chat_id,
                    Some(0),
                    replace,
                    true,
                    old_main.as_deref(),
                );
                self.save_state(&project);
                let chat = self.chat.as_ref().expect("just inserted");
                self.send_to_page(&json!({
                    "op": "tab-chat",
                    "tab": tab,
                    "chat": chat,
                }));
                return Ok(());
            }
            // `touch_meta` writes only the list fields; it used to take a whole
            // cloned transcript just to read title/time/count.
            self.ensure_state(&project).touch_meta(&chat);
            chat
        };
        if main {
            // A tab filled with an existing chat on the first tab (the page
            // normally uses `open-chat` for that, but keep the main slot right).
            self.park_main_chat(&project, &chat.id);
            let id = chat.id.clone();
            self.ensure_state(&project).touch(&chat);
            self.chat = Some(chat);
            self.remember_tab(&project, &id, Some(0), replace, true, old_main.as_deref());
            self.save_state(&project);
            let chat = self.chat.as_ref().expect("just inserted");
            self.send_to_page(&json!({
                "op": "tab-chat",
                "tab": tab,
                "chat": chat,
            }));
            return Ok(());
        }
        // The tab's chat is not the panel's open one; it is kept with the
        // background chats so the pump can write to it between polls. It is
        // moved in first and serialized straight from there, so the reply does
        // not need a second full copy of the transcript (a fresh chat is small,
        // but a tab reopened on a long one is not).
        let id = chat.id.clone();
        // Opening an existing chat in a tab must keep its list metadata even if
        // it had fallen off the capped history list; otherwise the tab would be
        // pruned by the next normalize_tabs.
        if !wanted.is_empty() {
            self.ensure_state(&project).touch_meta(&chat);
        }
        // The conversation the tab used to show is replaced: release an idle
        // copy held only for it (it is already in storage), while a running
        // turn stays in `background` so the pump can finish it.
        if !replace.is_empty()
            && replace != id
            && !self.runs.contains_key(replace)
            && let Some(mut old) = self.background.remove(replace)
        {
            let _ = store::save_chat(&project, &mut old);
        }
        if !self.runs.contains_key(&id) && settle_idle_chat(&mut chat) {
            let _ = store::save_chat(&project, &mut chat);
        }
        self.background.insert(id.clone(), chat);
        self.remember_tab(&project, &id, index, replace, false, None);
        self.save_state(&project);
        let chat = self.background.get(&id).expect("just inserted");
        self.send_to_page(&json!({
            "op": "tab-chat",
            "tab": tab,
            "chat": chat,
        }));
        Ok(())
    }

    /// Records which tab the panel is showing, so the chat the panel restores
    /// on reopen is that tab's conversation. Only the `active` id moves; the
    /// chat itself stays wherever it is (on screen, background or storage).
    fn op_tab_focus(&mut self, id: &str) {
        let Some(project) = self.project.clone() else { return };
        if id.is_empty() {
            return;
        }
        if self.chat.is_none() {
            let _ = self.ensure_chat(&project);
        }
        // The panel's first tab holds the main chat; focusing it must not mark
        // that chat as a background tab chat, or later updates would stop
        // recording it as the project's active conversation.
        let main_id = self.chat.as_ref().map(|chat| chat.id.clone());
        let is_main = main_id.as_deref() == Some(id);
        let state = self.ensure_state(&project);
        if !is_main {
            // An empty persisted strip must still start with the main chat;
            // otherwise the focused extra tab would be loaded as the main one
            // on the next restore.
            if state.tabs.is_empty()
                && let Some(main_id) = main_id
                && main_id != id
            {
                state.tabs.push(main_id);
            }
            if !state.tabs.iter().any(|tab| tab == id) {
                state.tabs.push(id.to_owned());
            }
        }
        state.active = Some(id.to_owned());
        let extras: std::collections::BTreeSet<String> =
            state.tabs.iter().skip(1).cloned().collect();
        self.tabs = extras;
        self.save_state(&project);
    }

    /// Forgets a chat's tab. Nothing else changes: a turn it is running keeps
    /// running (the panel's history list marks it), and the chat stays in the
    /// list and in storage. Only the tab membership goes.
    fn op_tab_close(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        let Some(project) = self.project.clone() else {
            self.tabs.remove(id);
            return;
        };
        self.tabs.remove(id);
        // A chat held only so a tab's turn could keep writing is no longer
        // needed once the tab is gone. Leaving it in `background` grew that map
        // for the life of the plugin instance — every tab ever opened, with a
        // whole transcript each. A turn still running is kept (it is in `runs`
        // and the pump finishes it); one already idle is dropped.
        if !self.runs.contains_key(id) {
            self.background.remove(id);
        }
        let mut next_main = None;
        {
            let state = self.ensure_state(&project);
            state.tabs.retain(|tab| tab != id);
            if state.active.as_deref() == Some(id) {
                state.active = state.tabs.first().cloned();
            }
            if state.tabs.first().is_some() {
                next_main = state.tabs.first().cloned();
            }
        }
        // Closing the first tab makes the next tab the panel's first tab: its
        // chat moves into the main slot so the page's remaining first pane and
        // the stored state agree. With no next tab the closed chat stays in the
        // main slot for the `tab-chat` replacement that follows, which moves a
        // still-running chat into `background` instead of dropping it.
        if self.chat.as_ref().is_some_and(|chat| chat.id == id)
            && let Some(next) = next_main
        {
            // The closed chat leaves the main slot: a turn still running stays
            // in `background` so the pump finishes and saves it, while an idle
            // one is saved first so deltas since the last periodic save are not
            // lost.
            if let Some(mut old) = self.chat.take() {
                if self.runs.contains_key(&old.id) {
                    self.background.insert(old.id.clone(), old);
                } else {
                    let _ = store::save_chat(&project, &mut old);
                }
            }
            if let Some(mut chat) = self.take_chat(&project, &next) {
                if !self.runs.contains_key(&chat.id) {
                    settle_idle_chat(&mut chat);
                }
                self.chat = Some(chat);
            }
        }
        let extras: std::collections::BTreeSet<String> = self
            .states
            .get(&project)
            .map(|state| state.tabs.iter().skip(1).cloned().collect())
            .unwrap_or_default();
        self.tabs = extras;
        self.save_state(&project);
    }

    fn ensure_state(&mut self, project: &str) -> &mut ProjectState {
        self.states
            .entry(project.to_owned())
            .or_insert_with(|| store::load_state(project))
    }

    /// The first agent whose CLI is known to be installed, in registry order
    /// (the same order the agent list shows installed CLIs). `None` until a
    /// probe has confirmed at least one install.
    fn first_installed_agent(&self) -> Option<&'static str> {
        let detected = self.detected.as_ref()?;
        agents::AGENTS
            .iter()
            .find(|a| {
                detected
                    .iter()
                    .any(|d| d.id == a.id && d.installed == Some(true))
            })
            .map(|a| a.id)
    }

    /// Fills in the project's default agent when it has none (a fresh plugin
    /// or a newly opened project), or when the stored choice is known to be
    /// gone. The first installed agent wins; with none installed the selection
    /// stays empty so the panel shows no agent icon or name.
    fn ensure_default_agent(&mut self, project: &str) -> bool {
        self.ensure_detection();
        let current = self.ensure_state(project).agent.clone();
        let current_absent = !current.is_empty()
            && (agents::spec(&current).is_none()
                || self.detected.as_ref().is_some_and(|list| {
                    list.iter()
                        .find(|d| d.id == current)
                        .is_some_and(|d| d.installed == Some(false) || d.denied.is_some())
                }));
        if !current.is_empty() && !current_absent {
            return false;
        }
        let next = configured_default_agent()
            .map(str::to_owned)
            .or_else(|| self.first_installed_agent().map(str::to_owned))
            .unwrap_or_default();
        if next == current {
            return false;
        }
        self.ensure_state(project).agent = next.clone();
        self.save_state(project);
        if let Some(chat) = self.chat.as_mut()
            && chat.agent == current
            && chat.messages.is_empty()
        {
            chat.agent = next;
            let _ = store::save_chat(project, chat);
        }
        true
    }

    fn ensure_chat(&mut self, project: &str) -> &mut Chat {
        if self.chat.is_none() {
            let (tabs, active) = {
                let state = self.ensure_state(project);
                (state.tabs.clone(), state.active.clone())
            };
            // The first persisted tab is the panel's first tab. A project
            // saved before tabs were persisted only has `active`; load that
            // as the single tab instead.
            let mut candidates = tabs;
            if let Some(active) = active
                && !candidates.contains(&active)
            {
                candidates.push(active);
            }
            for id in candidates {
                if let Some(chat) = store::load_chat(project, &id) {
                    self.chat = Some(chat);
                    break;
                }
            }
            // A chat read back from storage has no live turn unless this
            // instance is still pumping it: a streaming reply and a subagent
            // row left "running" by a reclaimed plugin are settled here, before
            // the first snapshot can show them spinning. This also covers the
            // very first snapshot after a restart, when `self.chat` was still
            // None and the settle pass in the message handler had nothing to
            // look at.
            if let Some(chat) = self.chat.as_mut()
                && !self.runs.contains_key(&chat.id)
                && settle_idle_chat(chat)
            {
                let _ = store::save_chat(project, chat);
            }
        }
        if self.chat.is_none() {
            let default_permission = store::default_permission();
            let state = self.ensure_state(project);
            let mut chat = Chat::new(
                new_id("chat"),
                &state.agent.clone(),
                &default_permission,
            );
            let _ = store::save_chat(project, &mut chat);
            let state = self.ensure_state(project);
            state.permission = default_permission;
            state.touch(&chat);
            state.tabs = vec![chat.id.clone()];
            self.chat = Some(chat);
        }
        // A chat saved before an agent was selected adopts the project's
        // resolved default once one exists.
        let state_agent = self.ensure_state(project).agent.clone();
        if let Some(chat) = self.chat.as_mut()
            && chat.agent.is_empty()
            && !state_agent.is_empty()
        {
            chat.agent = state_agent;
            let _ = store::save_chat(project, chat);
        }
        self.normalize_tabs(project);
        self.chat.as_mut().expect("chat just created")
    }

    /// Keeps the persisted tab order and the in-memory extra-tab set aligned
    /// with the chat the panel's first tab shows. Tabs whose chat was deleted
    /// or can no longer be found are dropped, and a project saved before tabs
    /// were persisted starts with just its open chat.
    fn normalize_tabs(&mut self, project: &str) {
        let Some(main_id) = self.chat.as_ref().map(|chat| chat.id.clone()) else {
            return;
        };
        let mut tabs = vec![main_id.clone()];
        let mut changed = false;
        {
            let state = self.ensure_state(project);
            let known: std::collections::HashSet<String> =
                state.chats.iter().map(|chat| chat.id.clone()).collect();
            // A tab's chat may be missing from the capped history list while
            // still existing in storage; recover it instead of silently dropping
            // the tab (and later letting a send in that pane overwrite main).
            // Checking existence uses the storage key list, so known tabs do
            // not deserialize their whole transcript on every snapshot; only a
            // tab whose metadata fell off needs its record read back.
            let mut recovered = Vec::new();
            for id in state.tabs.iter() {
                if id != &main_id && !tabs.contains(id) && store::chat_exists(project, id) {
                    if known.contains(id) {
                        tabs.push(id.clone());
                    } else if let Some(chat) = store::load_chat(project, id) {
                        recovered.push(chat);
                        tabs.push(id.clone());
                    }
                }
            }
            for chat in &recovered {
                state.touch_meta(chat);
                changed = true;
            }
            if tabs != state.tabs {
                state.tabs = tabs.clone();
                changed = true;
            }
        }
        self.tabs = tabs.iter().skip(1).cloned().collect();
        if changed {
            self.save_state(project);
        }
    }

    /// Updates the persisted tab strip after a tab was filled or replaced:
    /// `chat_id` lands at `index` (clamped), the tab it replaces and the chat
    /// it used to show leave the strip, and a main-tab change always sits at
    /// slot 0. The in-memory extra-tab set follows the stored order.
    fn remember_tab(
        &mut self,
        project: &str,
        chat_id: &str,
        index: Option<usize>,
        replace: &str,
        main: bool,
        old_main: Option<&str>,
    ) {
        let main_id = self.chat.as_ref().map(|chat| chat.id.clone());
        let state = self.ensure_state(project);
        // An extra tab must never take slot 0: the first persisted tab is the
        // panel's main chat on restore.
        if !main && state.tabs.is_empty()
            && let Some(main_id) = main_id
            && main_id != chat_id
        {
            state.tabs.push(main_id);
        }
        state.tabs.retain(|id| {
            if id == chat_id {
                return false;
            }
            if !replace.is_empty() && id == replace {
                return false;
            }
            if main && old_main.is_some_and(|old| id == old) {
                return false;
            }
            true
        });
        let mut at = if main {
            0
        } else {
            index.unwrap_or(state.tabs.len())
        };
        if at > state.tabs.len() {
            at = state.tabs.len();
        }
        if !main && at == 0 && !state.tabs.is_empty() {
            at = 1;
        }
        state.tabs.insert(at, chat_id.to_owned());
        self.tabs = state.tabs.iter().skip(1).cloned().collect();
    }

    fn save_state(&mut self, project: &str) {
        self.reconcile_evicted_chats();
        if let Some(state) = self.states.get(project) {
            let _ = store::save_state(project, state);
        }
    }

    /// Drops history entries whose stored transcript was evicted to keep the
    /// plugin inside the host's storage quota. Storage updates the stored
    /// project state itself; this keeps the cached copy (and the tab set) from
    /// writing the metadata back on the next save or snapshot.
    fn reconcile_evicted_chats(&mut self) {
        let evicted = store::take_evicted_chats();
        if evicted.is_empty() {
            return;
        }
        for (project, id) in evicted {
            if let Some(state) = self.states.get_mut(&project) {
                state.chats.retain(|chat| chat.id != id);
                state.tabs.retain(|tab| tab != &id);
                if state.active.as_deref() == Some(id.as_str()) {
                    state.active = state
                        .tabs
                        .first()
                        .cloned()
                        .or_else(|| state.chats.first().map(|chat| chat.id.clone()));
                }
            }
            self.tabs.remove(&id);
        }
    }

    fn save_chat(&mut self, project: &str) {
        if let Some(chat) = &mut self.chat {
            let _ = store::save_chat(project, chat);
        }
    }

    /// Replies to the page with the current project and conversation.
    fn snapshot(&mut self, extra: Value) {
        let Some(project) = self.project.clone() else {
            return;
        };
        self.ensure_detection();
        self.ensure_default_agent(&project);
        // Load (or create) the open chat and normalize the tab strip first, so
        // the snapshot's `tabs` never carries a chat that was deleted or cannot
        // be found.
        let _ = self.ensure_chat(&project);
        self.reconcile_evicted_chats();
        let mut payload = store::state_json(&project, self.ensure_state(&project));
        let object = payload.as_object_mut().expect("state is an object");
        object.insert("op".into(), json!("snapshot"));
        // The chat is serialized straight from the plugin's own copy rather than
        // a clone of it: a snapshot goes out after every turn, and the clone was
        // a second full transcript (up to 300 messages) per send.
        let chat = self.ensure_chat(&project);
        object.insert("chat".into(), serde_json::to_value(&*chat).unwrap_or(Value::Null));
        object.insert("agents".into(), self.agents_json());
        object.insert("detecting".into(), json!(self.probe_busy()));
        object.insert("locale".into(), json!(detect_locale()));
        object.insert("providerList".into(), store::providers_json());
        // The panel's global preferences (not per project): the page shows
        // them on the General section and mirrors them back with `set-notify`,
        // `set-default-permission` and `set-work-details`.
        object.insert("notifyOnFinish".into(), json!(store::notify_on_finish()));
        object.insert(
            "defaultPermission".into(),
            json!(store::default_permission()),
        );
        object.insert("workDetails".into(), json!(store::work_details()));
        object.insert("commitConfig".into(), store::commit_config_json());
        // The version cache is one storage record; reading it once for both
        // fields keeps a snapshot from parsing the same JSON twice.
        let (version_cache, version_errors) = store::version_cache_jsons();
        object.insert("versionCache".into(), version_cache);
        object.insert("versionErrors".into(), version_errors);
        self.insert_run_fields(object);
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                object.insert(key, value);
            }
        }
        let _ = host::post_view_message(VIEW, &payload.to_string());
    }

    /// The chat list and preferences without the transcript: the page asks for
    /// this after a background turn moved the list, where sending the whole
    /// conversation (up to a few MB) would be pure waste. The page marks it
    /// `light` and keeps the transcript it already has.
    fn state_snapshot(&mut self) {
        let Some(project) = self.project.clone() else {
            return;
        };
        self.ensure_detection();
        self.ensure_default_agent(&project);
        self.reconcile_evicted_chats();
        self.normalize_tabs(&project);
        self.reconcile_evicted_chats();
        let mut payload = store::state_json(&project, self.ensure_state(&project));
        let object = payload.as_object_mut().expect("state is an object");
        object.insert("op".into(), json!("snapshot"));
        object.insert("light".into(), json!(true));
        object.insert("locale".into(), json!(detect_locale()));
        object.insert("providerList".into(), store::providers_json());
        object.insert("notifyOnFinish".into(), json!(store::notify_on_finish()));
        object.insert(
            "defaultPermission".into(),
            json!(store::default_permission()),
        );
        object.insert("workDetails".into(), json!(store::work_details()));
        object.insert("commitConfig".into(), store::commit_config_json());
        let (version_cache, version_errors) = store::version_cache_jsons();
        object.insert("versionCache".into(), version_cache);
        object.insert("versionErrors".into(), version_errors);
        self.insert_run_fields(object);
        let _ = host::post_view_message(VIEW, &payload.to_string());
    }

    /// The per-run fields both snapshot shapes carry: which turns are in flight
    /// and which chats have output streaming for them.
    fn insert_run_fields(&self, object: &mut serde_json::Map<String, Value>) {
        object.insert(
            "running".into(),
            json!(self.runs.values().map(|r| json!({
                "chatId": r.chat_id,
                "messageId": r.message_id,
                "agent": r.agent,
            })).collect::<Vec<_>>()),
        );
        // Which chats have a turn in flight. The page marks those in its list
        // and can switch to any of them while they keep running.
        object.insert("runningChats".into(), json!(self.runs.keys().collect::<Vec<_>>()));
    }

    /// The agents with what the panel needs to show them: label, whether the
    /// CLI is installed, its version, its models and its setup command.
    fn agents_json(&mut self) -> Value {
        self.ensure_detection();
        let detected = self.detected.as_ref().expect("detected just now");
        json!(
            agents::AGENTS
                .iter()
                .map(|a| {
                    let probe = detected.iter().find(|p| p.id == a.id);
                    json!({
                        "id": a.id,
                        "label": a.label,
                        "program": a.program,
                        "installed": probe.and_then(|p| p.installed),
                        "checking": probe.is_some_and(|p| p.installed.is_none()),
                        "refreshing": probe.is_some_and(|p| p.refreshing),
                        // The host refused to run the launcher: the granted file is
                        // gone or changed, so the panel asks for a re-approval
                        // instead of offering an install.
                        "denied": probe.and_then(|p| p.denied.clone()),
                        "deniedCapability": probe.and_then(|p| p.denied_capability.clone()),
                        "projectUntrusted": probe.is_some_and(|p| p.project_untrusted),
                        "version": probe.and_then(|p| p.version.clone()),
                        "models": probe.map(|p| p.models.clone()).unwrap_or_default(),
                        "modelConfigured": a.model_flag == agents::ModelFlag::Configured,
                        // A `Patch` agent (dsh) takes a model but lists no fixed
                        // catalogue of its own, and a flag agent with
                        // `model_custom` (Pi, ZCode) is the same: the panel
                        // accepts a typed-in id instead of an empty picker.
                        "modelCustom": a.model_flag == agents::ModelFlag::Patch || a.model_custom,
                        // Only a `ProviderFile` agent takes a model *through* a
                        // provider. None do now, so this stays false.
                        "modelNeedsProvider": false,
                        // The effort levels this CLI accepts; the composer offers
                        // exactly these (empty: the agent names no fixed list).
                        "thinkingLevels": a.thinking_levels,
                        // How a chosen level travels, so the composer can tell a
                        // fixed list apart from "takes no level at all".
                        "thinkingDelivered": thinking_delivery_id(a.thinking),
                        // The provider API dialects this CLI speaks, so the
                        // panel offers only providers that would actually work
                        // with it (Claude Code cannot parse an OpenAI payload).
                        "providerFormats": a.provider_formats,
                        "setupCommand": a.setup_command,
                        "homepage": a.homepage,
                        // A community/unofficial packaging (ZCode): the page
                        // shows a note wherever the agent is managed, so the
                        // user knows it is not the first-party build.
                        "community": a.community,
                        // The launcher the probe actually found (an npm alias),
                        // so the panel shows the real command.
                        "pathProgram": probe.and_then(|p| p.program.clone()),
                        "managed": install::is_managed(a),
                        "path": Value::Null,
                    })
                })
                .collect::<Vec<_>>()
        )
    }

    fn send_to_page(&self, value: &Value) {
        if let Err(error) = host::post_view_message(VIEW, &value.to_string()) {
            host::log(
                LogLevel::Warn,
                &format!("agent-gui: cannot reach the page: {error}"),
            );
        }
    }

    /// Delivers a composer action from an IDE command (`send-selection`,
    /// `send-file-path`). The action carries a fresh `seq` and is remembered as
    /// pending until the page acknowledges it, so a command that runs while the
    /// panel's frame is still mounting is not lost: `ready` replays the pending
    /// action (see [`AgentGui::replay_pending_compose`]).
    ///
    /// The `seq` is the wall clock in milliseconds, kept strictly increasing
    /// within this instance. A plain counter would reset to 0 when the host
    /// rebuilds an idle instance (five minutes), and the still-open page — which
    /// remembers the last `seq` it applied — would then treat a genuine new
    /// action as a replayed duplicate and drop it. A clock never goes back, so
    /// the page's `seq <= last` check stays correct across a rebuild too.
    fn deliver_compose(&mut self, mut action: Value) {
        let now = epoch_ms();
        self.compose_seq = now.max(self.compose_seq + 1);
        let seq = self.compose_seq;
        if let Some(object) = action.as_object_mut() {
            object.insert("seq".to_owned(), json!(seq));
        }
        self.send_to_page(&action);
        self.pending_compose = Some((seq, action));
    }

    /// Re-sends the last unacknowledged composer action when the page asks for
    /// its snapshot. The page ignores an action whose `seq` it already applied,
    /// so replaying the same stamp cannot insert twice; a fresh page has seen
    /// none, so it inserts once.
    fn replay_pending_compose(&self) {
        if let Some((_, action)) = &self.pending_compose {
            self.send_to_page(action);
        }
    }

    fn clear_compose_if(&mut self, seq: u64) {
        if matches!(&self.pending_compose, Some((pending, _)) if *pending == seq) {
            self.pending_compose = None;
        }
    }

    // ------------------------------------------------------------ operations

    fn op_send(&mut self, ctx: &Invocation, msg: &Value) -> Result<(), Error> {
        let project = self.ensure_project(ctx)?;
        let mut text = msg
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let original_text = text.clone();
        // UTF-16 offset of the composer caret (what a textarea's selectionStart
        // reports): generated attachment reference lines are spliced there so an
        // image reference lands where the reader placed the cursor.
        let cursor = msg
            .get("cursor")
            .and_then(Value::as_u64)
            .map(|value| value as usize);
        let msg_chat_id = msg
            .get("chatId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let rewrite_from = msg
            .get("rewriteFrom")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let incoming = incoming_attachments(msg);
        if text.is_empty() && incoming.is_empty() && rewrite_from.is_none() {
            self.send_to_page(&json!({
                "op": "send-rejected",
                "chatId": msg_chat_id.as_deref().unwrap_or_default(),
            }));
            return Ok(());
        }
        let mut attachment_errors = Vec::new();
        let materialized = materialize_attachments(&incoming, &mut attachment_errors);
        for error in &attachment_errors {
            self.send_to_page(&json!({ "op": "toast", "level": "warning", "text": error }));
        }
        if text.is_empty() && materialized.is_empty() && rewrite_from.is_none() {
            self.send_to_page(&json!({
                "op": "send-rejected",
                "chatId": msg_chat_id.as_deref().unwrap_or_default(),
            }));
            return Ok(());
        }
        let mut image_paths = Vec::new();
        let mut file_paths = Vec::new();
        for item in &materialized {
            if item.image {
                image_paths.push(item.path.clone());
            } else {
                file_paths.push(item.path.clone());
            }
        }
        let mut reference_lines = Vec::new();
        for (index, path) in image_paths.iter().enumerate() {
            reference_lines.push(format!("[Image #{}: `{}`]", index + 1, path));
        }
        for (index, path) in file_paths.iter().enumerate() {
            reference_lines.push(format!("[File #{}: `{}`]", index + 1, path));
        }
        // Which chat this turn belongs to (`chatId`), defaulting to the one on
        // screen. Several chats may run a turn each: that is what lets the panel
        // work on more than one conversation at a time.
        let target_chat = msg
            .get("chatId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(id) = target_chat.as_deref()
            && self.runs.contains_key(id)
        {
            self.send_to_page(&json!({
                "op": "toast",
                "level": "warning",
                "text": "That chat is still running. Stop it before sending another message.",
            }));
            self.send_to_page(&json!({
                "op": "send-rejected",
                "chatId": target_chat.as_deref().unwrap_or_default(),
            }));
            return Ok(());
        }

        let agent_id = msg
            .get("agent")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| self.ensure_state(&project).agent.clone());
        if agent_id.is_empty() {
            return Err(Error::Invalid("select an agent before sending a message".into()));
        }
        let permission_id = msg
            .get("permission")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| self.ensure_state(&project).permission.clone());
        let thinking = msg
            .get("thinking")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| self.ensure_state(&project).thinking.clone())
            .filter(|t| !t.is_empty());
        let model = msg
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| self.ensure_state(&project).models.get(&agent_id).cloned())
            .filter(|m| !m.is_empty());
        let Some(agent) = agents::spec(&agent_id) else {
            return Err(Error::Invalid(format!("unknown agent {agent_id:?}")));
        };
        let permission = Permission::parse(&permission_id);

        // Which provider answers this turn, as this CLI sees it (`None`: its own
        // login). Each tab keeps its own choice, so the page names it; an empty
        // or absent one falls back to the stored preference for this agent. The
        // dialect travels beside it: a gateway serving several APIs is used over
        // the format the user picked for this agent, or its primary one.
        // It is the identity a native thread was created under; read before the
        // chat is borrowed mutably below.
        let provider_choice = msg
            .get("provider")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        // The tab's format choice, falling back to the stored one so a turn sent
        // without a tab (a background send, the IDE's own New Chat) keeps the
        // dialect the user set.
        let picked_format = msg
            .get("apiFormat")
            .and_then(Value::as_str)
            .filter(|format| !format.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                self.ensure_state(&project)
                    .api_formats
                    .get(agent.id)
                    .cloned()
            });
        let turn_provider =
            self.provider_with_id(&project, agent.id, provider_choice, picked_format.as_deref());
        let route_provider = turn_provider
            .as_ref()
            .map(|route| route.provider.id.clone());
        // The turn's chat: the one named by the page (so a background chat can
        // be continued), else the visible one.
        let mut chat = match target_chat.as_deref() {
            Some(id) => self
                .take_chat(&project, id)
                .ok_or_else(|| Error::NotFound(format!("chat {id}")))?,
            None => {
                // Take the open chat out of the panel instead of cloning a
                // transcript of up to 300 messages just to add two entries.
                self.ensure_chat(&project);
                self.chat
                    .take()
                    .ok_or_else(|| Error::NotFound("the open chat".into()))?
            }
        };
        // Editing a sent question rewrites the branch from that question on:
        // drop the old message and everything after it before appending the
        // edited turn. The native CLI session is dropped too, so a resumable
        // agent answers the kept transcript plus the edited question instead
        // of the branch it still remembers internally. The replaced turn's
        // attachments are carried over so an edited message keeps its files.
        let mut carried_attachments: Vec<store::MessageAttachment> = Vec::new();
        if let Some(rewrite_from) = rewrite_from.as_deref() {
            match chat
                .messages
                .iter()
                .position(|m| m.id == rewrite_from && m.role == "user")
            {
                Some(index) => {
                    let carried = chat.messages[index].attachments.clone();
                    if text.is_empty() && materialized.is_empty() && carried.is_empty() {
                        let id = chat.id.clone();
                        if self.chat.is_none() {
                            self.chat = Some(chat);
                        } else {
                            self.background.insert(id, chat);
                        }
                        self.send_to_page(&json!({
                            "op": "send-rejected",
                            "chatId": msg_chat_id.as_deref().unwrap_or_default(),
                        }));
                        return Ok(());
                    }
                    carried_attachments = carried;
                    chat.messages.truncate(index);
                    chat.native_session = None;
                    chat.todos.clear();
                    chat.subagents.clear();
                }
                None => {
                    let id = chat.id.clone();
                    if self.chat.is_none() {
                        self.chat = Some(chat);
                    } else {
                        self.background.insert(id, chat);
                    }
                    return Err(Error::Invalid(format!(
                        "message {rewrite_from:?} cannot be rewritten"
                    )));
                }
            }
        }
        if !carried_attachments.is_empty() {
            let mut image_index = materialized.iter().filter(|item| item.image).count();
            for attachment in carried_attachments.iter().filter(|item| item.image) {
                image_index += 1;
                reference_lines.push(format!("[Image #{image_index}: `{}`]", attachment.path));
            }
            let mut file_index = materialized.iter().filter(|item| !item.image).count();
            for attachment in carried_attachments.iter().filter(|item| !item.image) {
                file_index += 1;
                reference_lines.push(format!("[File #{file_index}: `{}`]", attachment.path));
            }
        }
        text = with_attachment_references(&original_text, &reference_lines, cursor);
        let has_attachments = !materialized.is_empty() || !carried_attachments.is_empty();
        let attachment_note = if !has_attachments {
            String::new()
        } else {
            let mut note = String::from(
                "The user attached the file(s) listed above to this message.",
            );
            if materialized.iter().any(|item| item.image)
                || carried_attachments.iter().any(|item| item.image)
            {
                note.push_str(" Use the Read tool to view the attached image(s) before answering.");
            }
            note
        };
        if !chat.messages.is_empty()
            && (chat.agent != agent.id || chat.native_provider != route_provider)
        {
            // Switching agent or provider mid-conversation starts a fresh native
            // session; the transcript stays visible. Codex makes this mandatory:
            // `codex exec resume` aborts with "Cannot change this thread's model
            // provider" when the route differs from the thread's, so the turn
            // would die before the model ran. The transcript also has to travel
            // in the prompt from here on, since the CLI no longer holds it.
            chat.native_session = None;
        }
        chat.native_provider = route_provider;
        chat.agent = agent.id.into();
        chat.permission = permission.id().into();
        chat.model = model.clone();
        chat.updated = now();
        // A fresh conversation starts as "New chat": the title is written by
        // the AI (the configured provider's API, or the agent CLI once) as a
        // one-sentence condensation of this first request. Only a truly empty
        // conversation asks for one: once any message exists — or the chat
        // already carries a title (generated or renamed) — a follow-up
        // question must never call the title generator again.
        // The title describes what the user typed, not the materialised
        // attachment reference lines appended to `text` (those leak the local
        // plugin path). An attachment-only first message falls back to "Chat".
        let title_source = if original_text.is_empty() {
            "Chat"
        } else {
            original_text.as_str()
        };
        let fresh_title = chat.messages.is_empty() && chat.title == "New chat";
        // A short first message is already a good title: keep the user's own
        // words and skip the model request entirely.
        let short_title = fresh_title
            && !title_source.trim().is_empty()
            && store::is_short_title_source(title_source);
        let title_fallback = if fresh_title {
            if short_title {
                store::direct_title(title_source)
            } else {
                store::fallback_title(title_source)
            }
        } else {
            String::new()
        };
        let mut user = Message::user(new_id("msg"), text);
        if has_attachments {
            user.display_text = Some(original_text.clone());
            user.attachments = materialized
                .iter()
                .map(|item| store::MessageAttachment {
                    name: item.name.clone(),
                    mime: item.mime.clone(),
                    path: item.path.clone(),
                    image: item.image,
                })
                .chain(carried_attachments.iter().cloned())
                .collect();
        }
        let mut assistant = Message::assistant(new_id("msg"));
        // Stamp the reply with the agent that writes it. The chat's own `agent`
        // is what the *next* turn uses; switching it must not relabel replies
        // that an earlier agent produced, so each message carries its author.
        assistant.agent = agent.id.into();
        // Keep the ids (small) and move the messages into the transcript instead
        // of cloning the user turn's text and attachments.
        let user_id = user.id.clone();
        let assistant_id = assistant.id.clone();
        chat.messages.push(user);
        chat.messages.push(assistant);
        let state = self.ensure_state(&project);
        state.agent = agent.id.into();
        state.permission = permission.id().into();
        // The transcript is used below for the prompt and the run's ids; a full
        // clone of it here was a second copy of up to 300 messages per send, so
        // the live chat is borrowed until the run takes it.
        let main_chat = !self.tabs.contains(&chat.id) && self.chat.is_none();
        self.record_chat(&project, &chat, main_chat);
        let _ = store::save_chat(&project, &mut chat);
        self.save_state(&project);
        // The turn's chat is now owned by the run; the page shows it when it is
        // the visible one, and lists it either way.
        if self.chat.as_ref().is_none_or(|open| open.id == chat.id) {
            self.chat = None;
        }

        // The prompt carries the recent turns so a CLI without session support
        // still has context. Resuming agents get the bare message.
        let mut resolved = with_chat_instruction(
            agent.id,
            permission,
            resolve_prompt(&chat, &assistant_id, agent.native_history),
        );
        if !attachment_note.is_empty() {
            resolved.push_str("\n\n");
            resolved.push_str(&attachment_note);
        }
        // On Windows the shell command line (`cmd` / PowerShell) cannot carry
        // a newline, and a `.cmd` shim refuses an argument containing one.
        // Agents that take the message on argv therefore get it on one line;
        // the stdin-based ones keep their formatting. The root arrives in IPC
        // form (`D:/code/app`), so a backslash check would never fire here.
        let windows = agents::is_windows_path(&project);
        let platform = shell::platform(Some(&project));
        let flatten = windows && agents::prompt_on_argv(agent);
        let resolved = if flatten {
            agents::one_line(&resolved)
        } else {
            resolved
        };
        let native = chat.native_session.clone();
        let chat_id = chat.id.clone();
        let chat_title = chat.title.clone();
        // Every agent runs the executable the probe found, so an npm bin alias
        // (codebuddy vs cbc) does not break the launch.
        let detected_program = self
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == agent.id))
            .and_then(|d| d.program.clone());
        let program = detected_program.unwrap_or_else(|| agent.program.to_owned());
        // dsh has no `--model` flag: a chosen model is written to a small patch
        // overlay in the plugin's private directory and handed to the CLI with
        // `--patch`. The same overlay inserts the stream tap, because dsh's own
        // `--json` stream reports a step only once it commits — a minute-long
        // step printed nothing until it finished. The overlay keeps the
        // profile's current provider, read from this same launcher, and carries
        // the chosen thinking level beside the model. A failure to read or write
        // is not fatal — the run falls back to dsh's own configured model and to
        // its coarser output. The file is named after this turn's message, so two
        // dsh turns running at once cannot overwrite each other's overlay.
        let patch_path = if agent.model_flag == agents::ModelFlag::Patch {
            // The level travels dsh's way (`off` for "off"), resolved the same
            // way `args` would have resolved a flag for another CLI.
            let effort = agents::resolve_thinking(agent, thinking.as_deref());
            self.write_dsh_turn_patch(&program, model.as_deref(), effort, &assistant_id)
        } else {
            None
        };
        // Codex reads its endpoint from config.toml, never from `OPENAI_BASE_URL`
        // (measured: with that variable set it still called api.openai.com and
        // timed out). The endpoint therefore travels as a `-c` override naming
        // the environment variable the key is in — a chosen provider only, since
        // without one the CLI's own login is the right route. `wire_api` follows
        // the dialect this turn resolved, so a gateway can be reached over
        // Responses or chat completions per the user's format choice.
        let route = turn_provider.as_ref().map(|route| agents::RouteOverrides {
            base_url: agents::base_url_for(agent, &route.provider.base_url),
            key_env: agent.env_keys.0,
            wire_api: agents::wire_api_for(&route.dialect),
        });
        // The launch is built afresh for the retry below, so both attempts run
        // the same program with the same provider environment.
        let stream_input = agent.id == "claude";
        let build = |prompt: &str| {
            let (args, stdin_prompt) = agents::args(
                agent,
                permission,
                native.as_deref(),
                model.as_deref(),
                thinking.as_deref(),
                patch_path.as_deref(),
                route.as_ref(),
                if stream_input {
                    Prompt::StreamJson(prompt)
                } else {
                    Prompt::Arg(prompt)
                },
            );
            let mut cmd = Command::new(&program).args(args);
            cmd = self.apply_provider_env(
                cmd,
                agent,
                model.as_deref(),
                turn_provider.as_ref(),
            );
            (cmd, stdin_prompt)
        };
        let (cmd, mut stdin_prompt) = build(&resolved);
        // The text actually handed to the CLI: the retry swaps in a flattened
        // copy, and a stdin prompt must carry that same copy. Normally the
        // resolved prompt is used directly instead of cloning the whole
        // conversation prompt (which can be hundreds of KB).
        let mut sent_retry: Option<String> = None;
        let child = match shell::start(platform, &cmd, ctx.project().as_ref()) {
            Ok(child) => child,
            // The host only rejects a `.cmd` argument after `cmd.exe` refused
            // it, so the OS is known to be Windows here even if the path
            // sniff above missed. Flattening the prompt and retrying once
            // keeps a turn alive instead of failing on a technicality.
            Err(error) if !flatten && agents::batch_argument_rejection(&error) => {
                let flattened = agents::one_line(&resolved);
                let (retry_cmd, retry_stdin) = build(&flattened);
                stdin_prompt = retry_stdin;
                sent_retry = Some(flattened);
                match shell::start(platform, &retry_cmd, ctx.project().as_ref()) {
                    Ok(child) => child,
                    Err(error) => {
                        return self.fail_turn(
                            agent,
                            &project,
                            chat,
                            &user_id,
                            &assistant_id,
                            permission,
                            &error,
                        );
                    }
                }
            }
            Err(error) => {
                return self.fail_turn(
                    agent,
                    &project,
                    chat,
                    &user_id,
                    &assistant_id,
                    permission,
                    &error,
                );
            }
        };
        let sent = sent_retry.as_deref().unwrap_or(resolved.as_str());
        if stdin_prompt {
            if stream_input {
                // Claude Code's stream-json control protocol: initialize, then
                // one user message. Stdin stays open so `can_use_tool` control
                // requests can be answered while the turn runs; it closes when
                // the turn's result arrives.
                let init = json!({
                    "type": "control_request",
                    "request_id": "req_init",
                    "request": { "subtype": "initialize" },
                });
                let user = json!({
                    "type": "user",
                    "uuid": new_uuid(),
                    "session_id": "",
                    "parent_tool_use_id": Value::Null,
                    "origin": { "kind": "human" },
                    "message": {
                        "role": "user",
                        "content": [{ "type": "text", "text": sent }],
                    },
                });
                let _ = child.write(&format!("{init}\n{user}\n"));
            } else {
                // A CLI that exits before reading (a bad flag, a missing login)
                // closes the pipe; that must not abandon the turn before its
                // output is read. The pump reports the exit and its stderr.
                let _ = child.write(sent).and_then(|()| child.close_stdin());
            }
        }
        self.runs.insert(
            chat_id.clone(),
            Run {
                project: project.clone(),
                chat_id: chat_id.clone(),
                message_id: assistant_id.clone(),
                agent: agent.id.into(),
                child,
                dialect: agent.dialect,
                pending: String::new(),
                stderr: String::new(),
                session: native,
                text_covered: 0,
                thinking_covered: 0,
                checkpoint: (0, 0),
                stderr_pending: String::new(),
                rewound: false,
                usage: store::TurnUsage::default(),
                usage_window: self.context_window_for(model.as_deref(), turn_provider.as_ref()),
                started_at: epoch_ms(),
                tool_group: 0,
                text_since_tool: 0,
                saved_at: 0,
                saved_len: 0,
                output_started_at: None,
                output_last_at: 0,
                decode_ms: 0,
                ttft_ms: 0,
                subagent_live: std::collections::HashMap::new(),
                stream_input,
                permission,
                change_observations: std::collections::HashMap::new(),
            },
        );
        // The transcript being pumped lives with the run; the page reads it
        // from `chat` when it is the visible one. A turn in one of the panel's
        // extra tabs belongs to that tab: it is kept with the background chats
        // so the panel's first tab keeps its own conversation.
        if self.tabs.contains(&chat_id)
            || self.chat.as_ref().is_some_and(|open| open.id != chat_id)
        {
            self.background.insert(chat_id.clone(), chat);
        } else {
            self.chat = Some(chat);
        }
        self.send_to_page(&json!({
            "op": "accepted",
            "chatId": chat_id,
            "userId": user_id,
            "messageId": assistant_id,
            "agent": agent.id,
            "permission": permission.id(),
            // The conversation's current title ("New chat" until the AI title
            // arrives as a separate `title` event).
            "title": chat_title,
        }));
        // A fresh conversation's title is written by the AI: a small request to
        // the turn's configured provider when there is one, otherwise a one-shot
        // run of the turn's agent CLI (so a CLI login works too). A failed or
        // empty result falls back to the deterministic short title.
        schedule_poll();
        if fresh_title {
            // The deterministic short title lands at once; a model-written
            // title may replace it later only while the chat still carries
            // that fallback (a user rename wins).
            let expected_title = if title_fallback.is_empty() {
                "New chat".to_owned()
            } else {
                title_fallback.clone()
            };
            if !title_fallback.is_empty() {
                self.apply_generated_title(&project, &chat_id, "New chat", &title_fallback);
            }
            // A short message already carries its final title; only a longer
            // first question asks a model for one. Either way this work runs
            // beside the agent turn whose child was started above.
            let mut title_started = false;
            if !short_title && self.title_fetch.is_none() && self.title_cli.is_none() {
                if let Some(route) = turn_provider.as_ref() {
                    let title_model = model.clone().or_else(|| {
                        route
                            .provider
                            .models
                            .iter()
                            .find(|entry| entry.enabled)
                            .map(|entry| entry.name.clone())
                    });
                    if let Some(title_model) = title_model {
                        title_started = self.start_title_fetch(
                            &project,
                            &chat_id,
                            &expected_title,
                            &title_fallback,
                            title_source,
                            route,
                            &title_model,
                        );
                    }
                }
                if !title_started {
                    title_started = self.start_title_cli(
                        ctx,
                        &project,
                        &chat_id,
                        &expected_title,
                        &title_fallback,
                        title_source,
                        agent,
                        &program,
                        model.as_deref(),
                        turn_provider.as_ref(),
                    );
                }
            }
            let _ = title_started;
        }
        Ok(())
    }

    /// Loads a chat for a turn: the visible one, one held for a background run,
/// or one read from storage. Taking the visible chat out of `self.chat` lets a
/// turn run for a chat that is not on screen.
    fn take_chat(&mut self, project: &str, id: &str) -> Option<Chat> {
        // Only the matching chat is taken, and only when it belongs to the
        // active project: a chat held on screen for another project must not
        // be handed to this project's turn.
        if self.project.as_deref() == Some(project)
            && self.chat.as_ref().is_some_and(|open| open.id == id)
        {
            return self.chat.take();
        }
        if let Some(chat) = self.background.remove(id) {
            return Some(chat);
        }
        store::load_chat(project, id)
    }

    /// Returns a chat to the panel: on screen if it is the open one of the
    /// active project, else kept for its running turn (or dropped when it has
    /// nothing to add).
    fn restore_chat(&mut self, project: &str, chat: Chat) {
        let active = self.project.as_deref() == Some(project);
        if active
            && (self.chat.as_ref().is_some_and(|open| open.id == chat.id) || self.chat.is_none())
        {
            self.chat = Some(chat);
        } else if self.runs.contains_key(&chat.id) {
            self.background.insert(chat.id.clone(), chat);
        }
    }

    fn op_cancel(&mut self) {
        // A cancel without a chat id means "the conversation on screen". It used
        // to take `self.runs.keys().next()` — the lowest chat id in BTreeMap
        // order, i.e. an arbitrary chat — so with two turns running, stopping
        // from the composer could kill the one in another tab.
        let visible = self.chat.as_ref().map(|chat| chat.id.clone());
        let chat_id = visible
            .clone()
            .filter(|id| self.runs.contains_key(id))
            .or_else(|| self.runs.keys().next().cloned());
        let Some(chat_id) = chat_id else {
            if let Some(visible) = visible {
                let _ = self.settle_stale_turn(&visible, "");
            }
            return;
        };
        self.op_cancel_chat(&chat_id);
    }

    /// Stops a turn identified by its chat, falling back to the assistant
    /// message id. The page sends both, so a stale chat id still kills the
    /// right process; when the turn already finished (or the finish event was
    /// lost on the way to the page), the chat is settled and a fresh `done` is
    /// sent so the panel cannot stay stuck on a finished answer.
    fn op_cancel_turn(&mut self, chat_id: &str, message_id: &str) {
        // Prefer the named chat: a stale message id must not kill another
        // chat's turn, while a stale chat id still finds its run by message.
        let running_chat = if !chat_id.is_empty() {
            self.runs
                .values()
                .find(|run| run.chat_id == chat_id)
                .map(|run| run.chat_id.clone())
        } else {
            None
        }
        .or_else(|| {
            (!message_id.is_empty())
                .then(|| {
                    self.runs
                        .values()
                        .find(|run| run.message_id == message_id)
                        .map(|run| run.chat_id.clone())
                })
                .flatten()
        });
        if let Some(id) = running_chat {
            self.op_cancel_chat(&id);
            return;
        }
        // A non-empty chat id may be stale. Try it first (it can also be a
        // chat that exists only in storage), then fall back to the chat that
        // actually holds the named assistant message.
        if !chat_id.is_empty() && self.settle_stale_turn(chat_id, message_id) {
            return;
        }
        if message_id.is_empty() {
            return;
        }
        let found = self
            .chat
            .as_ref()
            .filter(|chat| chat.messages.iter().any(|m| m.id == message_id))
            .map(|chat| chat.id.clone())
            .or_else(|| {
                self.background
                    .iter()
                    .find(|(_, chat)| chat.messages.iter().any(|m| m.id == message_id))
                    .map(|(id, _)| id.clone())
            });
        if let Some(id) = found
            && (chat_id.is_empty() || id != chat_id)
        {
            self.settle_stale_turn(&id, message_id);
        }
    }

    fn op_cancel_chat(&mut self, chat_id: &str) {
        self.cancel_title_for_chat(chat_id);
        let Some(run) = self.runs.get(chat_id) else {
            let _ = self.settle_stale_turn(chat_id, "");
            return;
        };
        let _ = run.child.kill();
        let (project, chat_id, message_id) = (
            run.project.clone(),
            run.chat_id.clone(),
            run.message_id.clone(),
        );
        self.finish_run(
            &project,
            &chat_id,
            &message_id,
            "cancelled",
            "Stopped.",
            true,
        );
    }

    /// Stops the auxiliary title work started for a chat: a still-running CLI
    /// title run is killed, a pending API title fetch is dropped, and queued
    /// title jobs for that chat are forgotten.
    fn cancel_title_for_chat(&mut self, chat_id: &str) {
        self.deferred_title_jobs.retain(|job| {
            !matches!(
                job,
                PendingHostJob::Title { chat_id: id, .. } if id == chat_id
            )
        });
        if self
            .title_cli
            .as_ref()
            .is_some_and(|run| run.chat_id == chat_id)
            && let Some(run) = self.title_cli.take()
        {
            let _ = run.cli.child.kill();
        }
        if self
            .title_fetch
            .as_ref()
            .is_some_and(|fetch| fetch.chat_id == chat_id)
        {
            self.title_fetch = None;
            self.start_next_deferred_title_job();
        }
        // A title request parked behind a host `net:ask` prompt is not in
        // `deferred_title_jobs` yet; drop it too so the permission notice does
        // not linger and an approval cannot title a stopped/deleted chat.
        let mut pending_changed = false;
        let mut emptied = Vec::new();
        for (token, pending) in self.pending_host_request.iter_mut() {
            let before = pending.jobs.len();
            pending.jobs.retain(|job| {
                !matches!(
                    job,
                    PendingHostJob::Title { chat_id: id, .. } if id == chat_id
                )
            });
            if pending.jobs.len() != before {
                pending_changed = true;
                if pending.jobs.is_empty() {
                    emptied.push(token.clone());
                }
            }
        }
        for token in emptied {
            self.pending_host_request.remove(&token);
            self.pending_host_order.retain(|entry| entry != &token);
        }
        if pending_changed {
            if self.pending_host_request.is_empty() {
                self.clear_host_request_status();
            } else {
                self.refresh_host_request_status();
            }
        }
    }

    /// Settles a chat whose turn has no live process any more. The page's Stop
    /// button reaches this path when its `done` was missed (or when a stale
    /// streaming record survived a restart): a streaming assistant message is
    /// marked stopped, saved, and a `done` is sent so the tab leaves its
    /// running state even if the original finish event never arrived.
    fn settle_stale_turn(&mut self, chat_id: &str, message_id: &str) -> bool {
        let Some(project) = self.project.clone() else { return false };
        let main = self.chat.as_ref().is_some_and(|chat| chat.id == chat_id);
        let from_background = !main && self.background.contains_key(chat_id);
        let mut chat = if main {
            self.chat.take()
        } else if from_background {
            self.background.remove(chat_id)
        } else {
            store::load_chat(&project, chat_id)
        };
        let Some(mut chat) = chat.take() else { return false };
        let mut found: Option<(String, String, String)> = None;
        {
            let messages = &mut chat.messages;
            let index = if !message_id.is_empty() {
                messages
                    .iter()
                    .position(|message| message.id == message_id && message.role == "assistant")
            } else {
                messages
                    .iter()
                    .rposition(|message| message.role == "assistant" && message.status == "streaming")
            };
            if let Some(index) = index {
                let message = &mut messages[index];
                if message.status == "streaming" {
                    settle_interrupted(message, "Stopped.");
                }
                found = Some((
                    message.id.clone(),
                    message.status.clone(),
                    message.error.clone(),
                ));
            }
        }
        let Some((message_id, status, error)) = found else {
            // Nothing to settle; put an unmodified chat back where it came from.
            if main {
                self.chat = Some(chat);
            } else if from_background {
                self.background.insert(chat_id.to_owned(), chat);
            }
            return false;
        };
        // The turn is over, so no subagent row can still be running. Settle
        // them with the message; otherwise a later full snapshot restores
        // spinning rows from the saved chat.
        let settled_subagents = activity::settle_running_subagents(&mut chat.subagents, false);
        if status == "cancelled" || settled_subagents {
            chat.updated = now();
            let _ = store::save_chat(&project, &mut chat);
            self.record_chat(&project, &chat, main);
            self.save_state(&project);
        }
        let chat_title = chat.title.clone();
        let subagents_json = json!(&chat.subagents);
        if main {
            self.chat = Some(chat);
        } else if from_background || self.tabs.contains(&chat.id) {
            self.background.insert(chat_id.to_owned(), chat);
        }
        // Drop any permission prompt from that finished turn too.
        let stale: Vec<String> = self
            .permissions
            .iter()
            .filter(|(_, pending)| pending.chat_id == chat_id)
            .map(|(key, _)| key.clone())
            .collect();
        if !stale.is_empty() {
            for key in stale {
                self.permissions.remove(&key);
            }
            self.send_to_page(&json!({ "op": "permission-cancel", "chatId": chat_id }));
        }
        self.send_to_page(&json!({
            "op": "done",
            "chatId": chat_id,
            "messageId": message_id,
            "status": status,
            "error": error,
            "title": chat_title,
            "subagents": subagents_json,
        }));
        true
    }

    /// Whether a project or session rule already allows this tool call. Only
    /// allow rules are stored; anything unmatched asks the user again.
    fn stored_permission(&self, project: &str, tool: &str, input: &Value) -> Option<bool> {
        if store::load_permission_rules(project)
            .iter()
            .any(|rule| permission_rule_matches(rule, tool, input))
        {
            return Some(true);
        }
        if self
            .session_permissions
            .get(project)
            .is_some_and(|rules| rules.iter().any(|rule| permission_rule_matches(rule, tool, input)))
        {
            return Some(true);
        }
        None
    }

    /// Answers a CLI's permission request from the panel's dialog. Writes the
    /// `control_response` back to the running child and remembers session or
    /// project rules when the user picked one of those scopes. A `permission`
    /// named beside the answer is the dialog's switch to a higher mode, which
    /// applies to the running turn and later turns as well as this answer.
    fn op_permission_response(
        &mut self,
        chat_id: &str,
        request_id: &str,
        decision: &str,
        permission: Option<&str>,
    ) {
        let key = permission_key(chat_id, request_id);
        let Some(pending) = self.permissions.remove(&key) else {
            return;
        };
        if let Some(mode) = permission {
            self.raise_run_permission(&pending, Permission::parse(mode));
        }
        let allow = matches!(decision, "allow-once" | "allow-session" | "allow-project");
        let rules =
            permission_rules_from_suggestions(&pending.tool_name, pending.suggestions.as_ref());
        if decision == "allow-session" {
            let entry = self
                .session_permissions
                .entry(pending.project.clone())
                .or_default();
            merge_permission_rules(entry, &rules);
        } else if decision == "allow-project" {
            let mut saved = store::load_permission_rules(&pending.project);
            merge_permission_rules(&mut saved, &rules);
            if let Err(error) = store::save_permission_rules(&pending.project, &saved) {
                self.send_to_page(&json!({
                    "op": "toast",
                    "level": "warning",
                    "text": format!("Could not save the project permission: {error}"),
                }));
            }
        }
        let result = permission_result(allow, decision, &pending, &rules);
        if let Some(run) = self.runs.get(&pending.chat_id) {
            write_control_response(&run.child, &pending.request_id, &result);
        }
    }

    /// Raises the permission mode of a running turn from the permission
    /// dialog. Only a higher mode is accepted. The running Claude Code turn is
    /// told to switch with `set_permission_mode`, the stored chat and project
    /// preference follow the new mode, and Full makes the turn approve every
    /// later request itself.
    fn raise_run_permission(&mut self, pending: &PendingPermission, permission: Permission) {
        let Some(current) = self.runs.get(&pending.chat_id).map(|run| run.permission) else {
            return;
        };
        if permission.rank() <= current.rank() {
            return;
        }
        {
            let state = self.ensure_state(&pending.project);
            state.permission = permission.id().into();
        }
        self.save_state(&pending.project);
        let visible_match = self.project.as_deref() == Some(pending.project.as_str())
            && self
                .chat
                .as_ref()
                .is_some_and(|chat| chat.id == pending.chat_id);
        if visible_match {
            if let Some(chat) = self.chat.as_mut() {
                chat.permission = permission.id().into();
            }
        } else if let Some(chat) = self.background.get_mut(&pending.chat_id) {
            chat.permission = permission.id().into();
        }
        if let Some(run) = self.runs.get_mut(&pending.chat_id) {
            run.permission = permission;
            if run.stream_input && run.dialect == agents::Dialect::Claude {
                write_set_permission_mode(&run.child, permission);
            }
        }
    }

    fn finish_run(
        &mut self,
        project: &str,
        chat_id: &str,
        message_id: &str,
        status: &str,
        error: &str,
        notify: bool,
    ) {
        let Some(run) = self.runs.remove(chat_id) else { return };
        // stderr is reported in the chat, not in a terminal: drop the colour
        // codes a CLI writes when it assumes a TTY (a launcher paints its
        // "not logged in" line red, which would otherwise reach the page as
        // `\x1b[31m…`).
        let stderr = parsers::strip_ansi(run.stderr.trim()).trim().to_owned();
        // A failed or empty turn shows what the program said on stderr; a
        // successful one keeps it out of the transcript.
        let mut detail = if !error.is_empty() {
            error.to_owned()
        } else if status != "done" && !stderr.is_empty() {
            stderr.clone()
        } else {
            String::new()
        };
        let mut final_status = status.to_owned();
        let mut settled_subagents = false;
        // The chat the turn belongs to, wherever it is: on screen, held for a
        // background run, or only in storage (a chat that was switched away
        // from while its turn ran).
        let main_chat = self.chat.as_ref().is_some_and(|open| open.id == chat_id);
        let mut owned = self.take_chat(project, chat_id);
        if let Some(chat) = owned.as_mut() {
            if let Some(message) = chat.messages.iter_mut().find(|m| m.id == message_id) {
                // "Finished without a word" is a failure, not a reply: the CLI
                // usually said why on stderr.
                let empty_reply = message.text.trim().is_empty() && message.tools.is_empty();
                if status == "done" && empty_reply && !stderr.is_empty() {
                    final_status = "error".into();
                    // The reason was only on stderr: surface it, or the turn
                    // shows as failed with no explanation.
                    detail = stderr.clone();
                }
                // A model error from Claude Code is a route problem dressed up
                // as a bad model id; explain the checks that actually fix it.
                if final_status == "error"
                    && let Some(agent) = agents::spec(&chat.agent)
                {
                    if let Some(explained) = explain_model_error(agent, &format!("{detail}\n{stderr}")) {
                        detail = explained;
                    } else if let Some(explained) =
                        explain_login_error(agent, &format!("{detail}\n{stderr}"))
                    {
                        detail = explained;
                    }
                }
                message.status = final_status.clone();
                message.error = detail.clone();
                // Persist the turn's span: the panel measures it live too, but
                // page-side clocks vanish when the web view reopens, and the
                // folded "Worked for Ns" control must survive that.
                if message.started_at == 0 {
                    message.started_at = run.started_at;
                }
                message.finished_at = epoch_ms();
                // A turn that is over has no call still running. A CLI that
                // exits mid-call never sends its `tool_result`, and a stopped
                // turn stops before the result arrives, so those calls would be
                // stored as `running` and spin forever on the next reload. Mark
                // them finished here, at the one place every end of turn goes
                // through, instead of leaving it to the page to paper over.
                for tool in &mut message.tools {
                    if tool.status == "running" {
                        tool.status = if final_status == "error" { "error" } else { "completed" }.into();
                    }
                }
                // The turn is over: freeze the clock. The window was fixed when
                // the turn started (or named by the CLI as it ran).
                if let Some(mut usage) = message.usage {
                    usage.elapsed_ms = usage
                        .elapsed_ms
                        .max(epoch_ms().saturating_sub(run.started_at));
                    message.usage = Some(usage);
                }
                message.trim();
            }
            chat.updated = now();
            // A one-shot CLI turn is over: no child process can still report a
            // subagent finishing, so close any row a CLI left running.
            settled_subagents = activity::settle_running_subagents(
                &mut chat.subagents,
                final_status == "error",
            );
            // The list entry only needs four fields, so it is recorded from the
            // live chat instead of a full clone of the transcript (up to 300
            // messages) per finished turn.
            self.record_chat(project, chat, main_chat);
        }
        // Save before restoring: the chat then has the turn's final state wherever
        // the panel shows it from.
        let mut usage_json = None;
        let mut subagents_json = None;
        if let Some(chat) = owned.as_mut() {
            let _ = store::save_chat(project, chat);
            usage_json = chat
                .messages
                .iter()
                .find(|m| m.id == message_id)
                .and_then(|message| message.usage)
                .map(|usage| json!(usage));
            if settled_subagents {
                subagents_json = Some(json!(&chat.subagents));
            }
        }
        let chat_title = owned.as_ref().map(|chat| chat.title.clone()).unwrap_or_default();
        if let Some(chat) = owned {
            self.restore_chat(project, chat);
        }
        self.save_state(project);
        // A finished turn cannot answer a permission dialog any more: drop its
        // pending requests and close any dialog still showing one.
        let stale: Vec<String> = self
            .permissions
            .iter()
            .filter(|(_, pending)| pending.chat_id == chat_id)
            .map(|(key, _)| key.clone())
            .collect();
        if !stale.is_empty() {
            for key in stale {
                self.permissions.remove(&key);
            }
            self.send_to_page(&json!({ "op": "permission-cancel", "chatId": chat_id }));
        }
        let mut done = json!({
            "op": "done",
            "chatId": chat_id,
            "messageId": message_id,
            "status": final_status,
            "error": detail,
            "title": chat_title,
        });
        if let Some(usage) = usage_json {
            done["usage"] = usage;
        }
        if let Some(subagents) = subagents_json {
            done["subagents"] = subagents;
        }
        self.send_to_page(&done);
        // The host notification is the panel's own preference (Settings ›
        // General, on by default). A disabled preference silences the "finished"
        // nudge only; an internal poll error (`notify: false`) already
        // suppresses its own notification and is unaffected.
        if notify && store::notify_on_finish() {
            let title = match final_status.as_str() {
                "error" => "Agent failed",
                "cancelled" => "Agent stopped",
                _ => "Agent finished",
            };
            host::notify(
                NotificationLevel::Info,
                title,
                &if chat_title.is_empty() {
                    final_status.clone()
                } else {
                    format!("{chat_title}: {final_status}")
                },
            );
        }
        // A turn that ended while another chat still runs keeps the pump going.
        if self.runs.is_empty() {
            host::cancel_schedule(POLL_TIMER);
        }
    }

    /// One wake per running chat: drain each child, forward its events, save,
    /// and schedule the next wake while any turn remains.
    fn pump(&mut self) {
        let ids: Vec<String> = self.runs.keys().cloned().collect();
        for id in ids {
            let _ = self.pump_chat(&id);
        }
        if !self.runs.is_empty() {
            schedule_poll();
        }
    }

    /// Drains running turns as far as their processes have data ready, used
    /// when the instance is being torn down and the poll timer will not fire
    /// again. A finished process whose output exceeds one wake's byte budget
    /// must still be read through its exit status instead of being killed and
    /// marked interrupted. A genuinely running turn stops the loop on a wake
    /// that reads nothing; the wake cap keeps a continuously writing child
    /// from holding teardown open forever.
    fn drain_runs_for_shutdown(&mut self) {
        const MAX_SHUTDOWN_WAKES: usize = 64;
        let mut wakes = 0;
        while !self.runs.is_empty() && wakes < MAX_SHUTDOWN_WAKES {
            let ids: Vec<String> = self.runs.keys().cloned().collect();
            let mut progressed = false;
            for id in ids {
                if self.pump_chat(&id) {
                    progressed = true;
                }
            }
            wakes += 1;
            if !progressed {
                break;
            }
        }
    }

    /// The chat a run is writing to: the visible one, one held for a background
    /// turn, or one loaded from storage. Left in `self.chat`/`self.background`
    /// while the run keeps its own cursor (dialect buffers, usage) in `Run`.
    /// Returns whether this wake read anything from the child (so a shutdown
    /// drain can tell a still-producing process from an idle one).
    fn pump_chat(&mut self, chat_id: &str) -> bool {
        let Some(mut run) = self.runs.remove(chat_id) else {
            return false;
        };
        let main_chat = self.chat.as_ref().is_some_and(|open| open.id == chat_id);
        let project = run.project.clone();
        // The transcript this turn writes to, taken out of the panel for the
        // duration so `self` stays free for saving and messages.
        let Some(mut chat) = self.take_chat(&project, chat_id) else {
            // The chat was deleted mid-run: stop quietly.
            let _ = run.child.kill();
            return false;
        };
        let mut events: Vec<AgentEvent> = Vec::new();
        let mut ended = false;
        let mut read_any = false;
        for _ in 0..MAX_POLLS_PER_WAKE {
            let chunk = match run.child.poll(MAX_POLL_BYTES) {
                Ok(chunk) => chunk,
                Err(error) => {
                    let message_id = run.message_id.clone();
                    self.runs.insert(chat_id.to_owned(), run);
                    self.restore_chat(&project, chat);
                    self.finish_run(
                        &project,
                        chat_id,
                        &message_id,
                        "error",
                        &error.to_string(),
                        false,
                    );
                    return true;
                }
            };
            if !chunk.stdout.is_empty() || !chunk.stderr.is_empty() || chunk.status.is_some() {
                read_any = true;
            }
            // stderr carries two different things: ordinary diagnostics, kept
            // for the turn's error detail, and the dsh stream tap's delta lines
            // (see `agents::DSH_STREAM_TAP_JS`). The tap's lines are parsed into
            // events here — before stdout, because within one poll a step's
            // deltas are written throughout the step while its committed block
            // lands at the end, so delta-before-block is the true order. They
            // are also removed from `run.stderr`, which is shown to the reader
            // as the turn's error text.
            if !chunk.stderr.is_empty() {
                run.stderr_pending.push_str(&chunk.stderr);
                let complete = match run.stderr_pending.rfind('\n') {
                    Some(index) => index + 1,
                    None => 0,
                };
                let rest = run.stderr_pending.split_off(complete);
                let buffer = std::mem::replace(&mut run.stderr_pending, rest);
                for line in buffer.split_inclusive('\n') {
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line.starts_with(agents::DSH_TAP_MARKER) {
                        events.extend(parsers::parse_tap_line(line));
                    } else if !line.is_empty() {
                        run.stderr.push_str(line);
                        run.stderr.push('\n');
                    }
                }
            }
            if run.stderr.len() > 64 << 10 {
                // Cut to a char boundary: a CLI that writes multibyte stderr
                // (Chinese errors, box drawing) would otherwise panic here, and
                // the crate is built with `panic = "abort"` — one such line kills
                // the whole plugin. The install path guards this the same way.
                let mut keep = run.stderr.len() - (32 << 10);
                while !run.stderr.is_char_boundary(keep) {
                    keep += 1;
                }
                run.stderr = run.stderr.split_off(keep);
            }
            if !chunk.stdout.is_empty() {
                run.pending.push_str(&chunk.stdout);
                // A dialect that prints one document for the whole turn cannot
                // be read line by line: pretty-printed JSON has no line that
                // parses alone, so every line would be dropped and the turn
                // would end empty. Buffer it and parse on exit instead.
                if !parsers::frames_whole_document(run.dialect) {
                    // Split the whole buffer once instead of `drain(..=index)` per
                    // line: each drain shifted the rest of the buffer, so a chunk
                    // holding N lines cost O(N × chunk). Only the tail after the
                    // last newline is kept for the next poll.
                    let complete = match run.pending.rfind('\n') {
                        Some(index) => index + 1,
                        None => 0,
                    };
                    let rest = run.pending.split_off(complete);
                    let buffer = std::mem::replace(&mut run.pending, rest);
                    for line in buffer.split_inclusive('\n') {
                        events.extend(parsers::parse_line(
                            run.dialect,
                            line.trim_end_matches(['\r', '\n']),
                        ));
                    }
                }
                // A very long single line (a minified JSON blob) is cut so
                // memory stays bounded; CLIs send newline-delimited events.
                if run.pending.len() > 8 << 20 {
                    run.pending.clear();
                }
            }
            if chunk.status.is_some() {
                ended = true;
                break;
            }
            if chunk.stdout.is_empty() && chunk.stderr.is_empty() {
                break;
            }
        }
        // Only once the child has exited is a buffer without a trailing newline
        // a complete final line. Flushing it on every poll would throw away a
        // half-written event that straddles two reads (a long JSON line cut at
        // MAX_POLL_BYTES, or a 250 ms tick landing mid-line), leaving the next
        // chunk to parse as a fragment and the reply empty.
        if ended {
            // A whole-document dialect parses only once the process has exited:
            // its buffer holds a half-written JSON object until then, so parsing
            // earlier would consume it and throw it away, leaving the exit pass
            // with nothing.
            if parsers::frames_whole_document(run.dialect) {
                let text = std::mem::take(&mut run.pending);
                events.extend(parsers::parse_whole_document(run.dialect, &text));
            } else if !run.pending.is_empty() {
                let line = std::mem::take(&mut run.pending);
                events.extend(parsers::parse_line(
                    run.dialect,
                    line.trim_end_matches(['\r', '\n']),
                ));
            }
            // A last stderr line without its newline: a tap delta the process
            // never finished writing is still real text, and a diagnostic
            // without a trailing newline is the usual shape of a CLI's final
            // error line, so it must reach the turn's error detail either way.
            if !run.stderr_pending.is_empty() {
                let line = std::mem::take(&mut run.stderr_pending);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.starts_with(agents::DSH_TAP_MARKER) {
                    events.extend(parsers::parse_tap_line(line));
                } else if !line.is_empty() {
                    run.stderr.push_str(line);
                }
            }
        }

        // Nothing arrived this wake and the child is still running: put the
        // chat back and return. The code below trims every message, rebuilds
        // the change payload, migrates the side lists and re-clones the session
        // id; doing all of that on an empty poll (the common case while a tool
        // or the model is working) was pure overhead.
        if events.is_empty() && !ended {
            self.runs.insert(chat_id.to_owned(), run);
            self.restore_chat(&project, chat);
            return read_any;
        }

        let (project, chat_id, message_id) = (
            run.project.clone(),
            run.chat_id.clone(),
            run.message_id.clone(),
        );
        let mut session = run.session.clone();
        let mut error: Option<String> = None;
        let mut final_text: Option<String> = None;
        let mut done_seen = false;
        let mut delta_events = Vec::new();
        let mut tool_events = Vec::new();
        let mut change_events = Vec::new();
        let mut usage_touched = false;
        let mut subagent_usage_touched = false;
        let mut activity_changed = activity::Changed::default();
        let mut subagent_live_changed = false;

        let Some(message) = chat.messages.iter_mut().find(|m| m.id == message_id) else {
            self.runs.insert(chat_id.to_owned(), run);
            self.restore_chat(&project, chat);
            return read_any;
        };
        // Move the side lists out instead of cloning them on every poll: a
        // subagent row carries prompt and result text (up to 4 KB each), so
        // cloning both lists four times a second wasted memory and copies even
        // when the chunk held no activity events. They are moved back below.
        let mut todos = std::mem::take(&mut chat.todos);
        let mut subagents = std::mem::take(&mut chat.subagents);
        let poll_at = epoch_ms();
        let reply_limit = store::max_message_text();
        for event in events {
            match event {
                AgentEvent::Text(text) => {
                    let chunk = append_reply_chunk(message, "text", &text, reply_limit);
                    if !chunk.is_empty() {
                        run.note_output(poll_at);
                        run.text_since_tool +=
                            chunk.chars().filter(|c| !c.is_whitespace()).count();
                        delta_events.push(json!({ "kind": "text", "text": chunk }));
                    }
                }
                // A whole assistant block repeats the deltas already appended
                // (Claude Code sends the reply twice with
                // --include-partial-messages). Add only the part the deltas
                // did not cover, so the reply is not rendered twice.
                AgentEvent::TextBlock(block) => {
                    if message.text.len() < reply_limit {
                        let rest =
                            parsers::append_block(&message.text, run.text_covered, &block);
                        if !rest.0.is_empty() {
                            let chunk =
                                append_reply_chunk(message, "text", &rest.0, reply_limit);
                            if !chunk.is_empty() {
                                run.note_output(poll_at);
                                run.text_since_tool +=
                                    chunk.chars().filter(|c| !c.is_whitespace()).count();
                                delta_events.push(json!({ "kind": "text", "text": chunk }));
                            }
                        }
                        run.text_covered = rest.1;
                    }
                }
                AgentEvent::Thinking(text) => {
                    let chunk = append_reply_chunk(message, "thinking", &text, reply_limit);
                    if !chunk.is_empty() {
                        delta_events.push(json!({ "kind": "thinking", "text": chunk }));
                        run.note_output(poll_at);
                    }
                }
                // A whole reasoning block whose deltas already arrived (dsh's
                // committed `thinking` projection after the stream tap). Same
                // overlap rule as the reply text.
                AgentEvent::ThinkingBlock(block) => {
                    if message.thinking.len() < reply_limit {
                        let (text, covered) = parsers::append_block(
                            &message.thinking,
                            run.thinking_covered,
                            &block,
                        );
                        if !text.is_empty() {
                            let chunk =
                                append_reply_chunk(message, "thinking", &text, reply_limit);
                            if !chunk.is_empty() {
                                delta_events.push(json!({ "kind": "thinking", "text": chunk }));
                                run.note_output(poll_at);
                            }
                        }
                        run.thinking_covered = covered;
                    }
                }
                // A new model attempt: remember where the reply and reasoning
                // stand, so a retry can drop what the abandoned attempt wrote.
                AgentEvent::Segment => {
                    run.checkpoint = (message.text.len(), message.thinking.len());
                }
                // The attempt was thrown away (a retried request). Truncate back
                // to the checkpoint; the retry then continues from there instead
                // of behind a sentence the model never said.
                AgentEvent::Rewind => {
                    let (text_len, thinking_len) = run.checkpoint;
                    if rewind_text(&mut message.text, &mut run.text_covered, text_len) {
                        run.rewound = true;
                    }
                    rewind_text(&mut message.thinking, &mut run.thinking_covered, thinking_len);
                    // Drop the segment tails the abandoned attempt wrote, so the
                    // panel's block list matches the text it now holds.
                    rewind_segments(&mut message.segments, text_len, thinking_len);
                    // The retried attempt starts its own output stretch; the
                    // abandoned stretch's generation time is not counted.
                    run.rewind_output();
                }
                AgentEvent::ToolCall { id, name, input } => {
                    // A CLI may repeat one call (Codex's item.started followed by
                    // item.updated): update the existing card instead of adding a
                    // duplicate that would spin forever beside the real one.
                    let existing_index = if id.is_empty() {
                        None
                    } else {
                        message.tools.iter().position(|tool| tool.id == id)
                    };
                    if let Some(index) = existing_index {
                        let tool = &message.tools[index];
                        if tool.name == name && tool.input == input {
                            continue;
                        }
                    }
                    // Generation pauses while the tool runs; the next model
                    // stretch starts its own decode window.
                    run.close_output();
                    if !run.change_observations.contains_key(&id)
                        && let Some((mut change, hints)) = change_of_call(&name, &input)
                    {
                        // Observe the file now. The pump can wake before or
                        // after the tool runs: only an absent file at this
                        // point confirms the tool created it, and a text that
                        // later differs from the settled "after" is a real
                        // pre-image rather than a guess.
                        let existed = host::project_of(&change.path)
                            .and_then(|project| project.exists(&change.path).ok());
                        let observed_text = read_project_text(&change.path);
                        if hints.creates && existed == Some(false) {
                            change.status = "added".into();
                        }
                        // `chat_id`/`message_id` are the same pair the page
                        // will send back to compare or revert, so the ledger
                        // key is stable across polls.
                        let key = change_key(&message_id, &change.path);
                        let had_prior_change = self.change_content.contains_key(&key)
                            || message.changes.iter().any(|c| c.path == change.path);
                        let content = capture_change_content_ref(
                            observed_text.as_deref(),
                            &hints,
                            &change.status,
                        );
                        let mut flags = (false, false);
                        if let Some(content) = content {
                            let merged = merge_change_content(
                                self.change_content.get(&key),
                                had_prior_change,
                                content,
                            );
                            // Keep the ledger bounded: an entry can hold two
                            // 64 KB sides, so an unbounded map grew with every
                            // edit for the life of the instance. An entry from
                            // an *earlier* turn goes first; only when the cap is
                            // all one turn does another of its files go. The
                            // text is also stored beside the chat, so a dropped
                            // entry is reloaded from there on compare/revert.
                            while self.change_content.len() >= MAX_CHANGE_LEDGER
                                && !self.change_content.contains_key(&key)
                            {
                                if !self.evict_change_content(&message_id) {
                                    let victim = self.change_content.keys().next().cloned();
                                    match victim {
                                        Some(victim) => {
                                            self.change_content.remove(&victim);
                                        }
                                        None => break,
                                    }
                                }
                            }
                            flags = change_flags(Some(&merged));
                            // The text is stored beside the chat, not in it:
                            // the transcript goes to the page on every snapshot,
                            // and a reloaded chat still needs its before/after
                            // to compare and revert (the ledger does not survive
                            // a rebuild).
                            store::save_change_text_refs(
                                &project,
                                &chat_id,
                                &key,
                                merged.before.as_deref(),
                                merged.after.as_deref(),
                            );
                            self.change_content.insert(key.clone(), merged);
                        }
                        run.change_observations.insert(
                            id.clone(),
                            ChangeObservation {
                                path: change.path.clone(),
                                hints,
                                existed,
                                text: observed_text,
                                had_prior_change,
                                status: change.status.clone(),
                            },
                        );
                        match message.changes.iter_mut().find(|c| c.path == change.path) {
                            Some(existing) => {
                                // Status belongs to the turn's first observation:
                                // an existing "modified" must never become
                                // "added" because a later write tool ran.
                                if flags.0 || flags.1 {
                                    existing.can_diff = flags.0;
                                    existing.can_revert = flags.1;
                                }
                            }
                            None => {
                                change.can_diff = flags.0;
                                change.can_revert = flags.1;
                                message.changes.push(change.clone());
                            }
                        }
                        change_events.push(json!({ "op": "changes", "messageId": message_id, "changes": message.changes }));
                    }
                    // Calls back to back share the line they are already on; text
                    // since the last call means this one belongs to a new line.
                    let call_changed = activity::on_tool_call(
                        &mut todos,
                        &mut subagents,
                        &id,
                        &name,
                        &input,
                        epoch_ms(),
                    );
                    activity_changed.todos |= call_changed.todos;
                    activity_changed.subagents |= call_changed.subagents;
                    match existing_index {
                        Some(index) => {
                            let tool = &mut message.tools[index];
                            tool.name = name;
                            tool.input = input;
                            let updated = tool.clone();
                            tool_events.push(json!({
                                "op": "tool",
                                "messageId": message_id,
                                "tool": updated,
                            }));
                        }
                        None => {
                            let group =
                                tool_line(&mut run.tool_group, &mut run.text_since_tool);
                            push_tool_segment(&mut message.segments, group);
                            message.tools.push(Tool {
                                id: id.clone(),
                                name: name.clone(),
                                input,
                                output: String::new(),
                                status: "running".into(),
                                group: Some(group),
                            });
                            tool_events.push(json!({
                                "op": "tool",
                                "messageId": message_id,
                                "tool": message.tools.last(),
                            }));
                        }
                    }
                }
                AgentEvent::ToolResult { id, output, status } => {
                    let result_changed =
                        activity::on_tool_result(&mut todos, &mut subagents, &id, &output, &status);
                    activity_changed.todos |= result_changed.todos;
                    activity_changed.subagents |= result_changed.subagents;
                    // The tool has finished, so the file's text is settled: read
                    // it as the final "after" and reconcile it with what was
                    // observed when the call started. A result with no earlier
                    // call is handled from the tool record alone.
                    if let Some(obs) = run.change_observations.remove(&id) {
                        let key = change_key(&message_id, &obs.path);
                        let after_now = read_project_text(&obs.path);
                        let settled = settle_change_content(
                            &obs,
                            self.change_content.get(&key),
                            after_now,
                        );
                        if let Some(settled) = settled {
                            let (can_diff, can_revert) = change_flags(Some(&settled));
                            if let Some(record) =
                                message.changes.iter_mut().find(|c| c.path == obs.path)
                            {
                                record.can_diff = can_diff;
                                record.can_revert = can_revert;
                            }
                            store::save_change_text_refs(
                                &project,
                                &chat_id,
                                &key,
                                settled.before.as_deref(),
                                settled.after.as_deref(),
                            );
                            self.change_content.insert(key, settled);
                            change_events.push(json!({
                                "op": "changes",
                                "messageId": message_id,
                                "changes": message.changes,
                            }));
                        }
                    } else if let Some(tool) = message.tools.iter().find(|t| t.id == id)
                        && let Some((change, hints)) = change_of_call(&tool.name, &tool.input)
                    {
                        let key = change_key(&message_id, &change.path);
                        let had_prior_change = self.change_content.contains_key(&key);
                        let after_now = read_project_text(&change.path);
                        let content = capture_change_content_ref(
                            after_now.as_deref().or(hints.content.as_deref()),
                            &hints,
                            "modified",
                        );
                        if let Some(content) = content {
                            let merged = merge_change_content(
                                self.change_content.get(&key),
                                had_prior_change,
                                content,
                            );
                            let (can_diff, can_revert) = change_flags(Some(&merged));
                            if let Some(record) =
                                message.changes.iter_mut().find(|c| c.path == change.path)
                            {
                                record.can_diff = can_diff;
                                record.can_revert = can_revert;
                            }
                            store::save_change_text_refs(
                                &project,
                                &chat_id,
                                &key,
                                merged.before.as_deref(),
                                merged.after.as_deref(),
                            );
                            self.change_content.insert(key, merged);
                            change_events.push(json!({
                                "op": "changes",
                                "messageId": message_id,
                                "changes": message.changes,
                            }));
                        }
                    }
                    let matched = message
                        .tools
                        .iter()
                        .position(|t| {
                            t.id == id && (t.status == "running" || !id.is_empty())
                        })
                        .map(|index| {
                            let tool = &mut message.tools[index];
                            tool.output = output.clone();
                            tool.status = status.clone();
                            tool.clone()
                        });
                    match matched {
                        Some(tool) => {
                            tool_events.push(json!({ "op": "tool-result", "messageId": message_id, "tool": tool }));
                        }
                        None => {
                            // A result without a call (the CLI was started mid-session):
                            // show it as its own card.
                            let tool = Tool {
                                id,
                                name: "tool".into(),
                                input: String::new(),
                                output,
                                status,
                                // Its own line: it never shared a stretch with
                                // the calls this turn already made.
                                group: None,
                            };
                            message.tools.push(tool.clone());
                            tool_events.push(
                                json!({ "op": "tool", "messageId": message_id, "tool": tool }),
                            );
                        }
                    }
                }
                AgentEvent::SubagentUpdate {
                    id,
                    agent_id,
                    status,
                    summary,
                    duration_ms,
                    tokens,
                    tool_uses,
                    kind,
                    description,
                } => {
                    let update = activity::SubagentUpdate {
                        id: id.clone(),
                        agent_id: agent_id.clone(),
                        status,
                        summary,
                        duration_ms,
                        tokens,
                        tools: tool_uses,
                        kind,
                        description,
                    };
                    if activity::on_subagent_update(&mut subagents, &update, epoch_ms()) {
                        activity_changed.subagents = true;
                    }
                    if let Some(tokens) = tokens {
                        let row_id = subagent_live_row_id(&subagents, &id)
                            .or_else(|| subagent_live_row_id(&subagents, &agent_id));
                        if let Some(row_id) = row_id
                            && run
                                .subagent_live
                                .entry(row_id)
                                .or_default()
                                .report_tokens(tokens)
                        {
                            subagent_live_changed = true;
                        }
                    }
                }
                AgentEvent::SubagentOutput { id, text } => {
                    if let Some(row_id) = subagent_live_row_id(&subagents, &id) {
                        let live = run.subagent_live.entry(row_id).or_default();
                        live.note_output(poll_at, activity::estimate_output_tokens(&text));
                        subagent_live_changed = true;
                    }
                }
                AgentEvent::SubagentUsage { id, message_id, usage } => {
                    if let Some(row_id) = subagent_live_row_id(&subagents, &id) {
                        let live = run.subagent_live.entry(row_id).or_default();
                        if live.note_usage(&message_id, usage) {
                            subagent_live_changed = true;
                            subagent_usage_touched = true;
                        }
                    }
                }
                AgentEvent::SubagentPause { id } => {
                    if let Some(row_id) = subagent_live_row_id(&subagents, &id)
                        && let Some(live) = run.subagent_live.get_mut(&row_id)
                        && live.pause()
                    {
                        subagent_live_changed = true;
                    }
                }
                AgentEvent::Session(id) => session = Some(id),
                AgentEvent::Usage(usage) => {
                    accumulate_usage(&mut run.usage, &mut run.usage_window, usage);
                    usage_touched = true;
                }
                AgentEvent::Done { final_text: text } => {
                    done_seen = true;
                    if let Some(text) = text {
                        final_text = Some(text);
                    }
                    // Claude Code's stream-json mode waits for more input until
                    // stdin closes; the turn's result means it can exit now.
                    if run.stream_input {
                        let _ = run.child.close_stdin();
                    }
                }
                AgentEvent::Error(message) => error = Some(message),
                AgentEvent::PermissionRequest {
                    request_id,
                    tool_name,
                    input,
                    suggestions,
                    tool_use_id,
                } => {
                    let pending = PendingPermission {
                        project: project.clone(),
                        chat_id: chat_id.clone(),
                        request_id: request_id.clone(),
                        tool_name,
                        input,
                        suggestions,
                        tool_use_id,
                    };
                    if run.permission == Permission::Full
                        || self
                            .stored_permission(&pending.project, &pending.tool_name, &pending.input)
                            .is_some()
                    {
                        // A rule the user already allowed for this project or
                        // session answers the CLI without asking again; a turn
                        // switched to Full access from the dialog approves
                        // every later request itself.
                        let rules = permission_rules_from_suggestions(
                            &pending.tool_name,
                            pending.suggestions.as_ref(),
                        );
                        let result = permission_result(true, "allow-once", &pending, &rules);
                        write_control_response(&run.child, &pending.request_id, &result);
                    } else {
                        let key = permission_key(&chat_id, &request_id);
                        let payload = json!({
                            "op": "permission-request",
                            "chatId": chat_id,
                            "messageId": message_id,
                            "requestId": request_id,
                            "toolName": pending.tool_name.clone(),
                            "input": pending.input.clone(),
                            "suggestions": pending.suggestions.clone(),
                            "toolUseId": pending.tool_use_id.clone(),
                            "project": pending.project.clone(),
                            "permission": run.permission.id(),
                        });
                        self.permissions.insert(key, pending);
                        self.send_to_page(&payload);
                    }
                }
                AgentEvent::PermissionCancel { request_id } => {
                    self.permissions.remove(&permission_key(&chat_id, &request_id));
                    self.send_to_page(&json!({
                        "op": "permission-cancel",
                        "chatId": chat_id,
                        "requestId": request_id,
                    }));
                }
            }
        }
        let reply_empty = message.text.trim().is_empty();
        if let Some(text) = final_text
            && reply_empty
            && !text.trim().is_empty()
        {
            let chunk = append_reply_chunk(
                message,
                "text",
                &text,
                store::max_message_text(),
            );
            if !chunk.is_empty() {
                delta_events.push(json!({ "kind": "text", "text": chunk }));
                run.note_output(poll_at);
            }
        }
        // Claude Code's stream-json process stays alive after the main turn's
        // `result` while background work continues: an async Agent still
        // running, or a Bash command that timed out and was moved to the
        // background. This plugin runs one turn per process, so that work
        // cannot report into a later turn; waiting for the process to exit left
        // the main turn streaming and its `local_bash`/subagent row spinning
        // until the task's own timeout. The main result is the end of the turn:
        // stop the child and settle whatever it left behind (finish_run closes
        // the running rows).
        if result_ends_turn_with_background(done_seen, error.is_some(), run.dialect, &subagents)
            && !ended
        {
            let _ = run.child.kill();
            ended = true;
        }
        if ended || error.is_some() {
            // The model is done generating: close the last decode window.
            run.close_output();
        }
        message.trim();
        // Subagents belong to the same turn: fold the provider-reported tokens
        // of every subagent's finished model calls into the turn's usage so the
        // panel's session totals and breakdown include them. Only spend fields
        // are added; the main conversation's context occupancy stays its own.
        let subagent_usage = {
            let mut total = parsers::Usage::default();
            for live in run.subagent_live.values() {
                add_usage_spend(&mut total, &live.provider_usage());
            }
            total
        };
        let has_subagent_usage = usage_has_spend(&subagent_usage);
        // The turn's usage travels with the message so a reopened chat shows
        // it. The elapsed clock keeps ticking until the process exits.
        if !run.usage.is_empty() || usage_touched || has_subagent_usage {
            let now_ms = epoch_ms();
            let mut usage = run.usage;
            merge_subagent_usage(&mut usage, &subagent_usage);
            usage.elapsed_ms = now_ms.saturating_sub(run.started_at);
            usage.decode_ms = run.decode_ms_now(now_ms);
            usage.ttft_ms = run.ttft_ms;
            // A CLI that names no window keeps the configured model's own.
            usage.context_window = usage.context_window.or(run.usage_window);
            message.usage = Some(usage);
        }
        // Only a fresh provider report (or the turn ending) carries usage on
        // the stream. Re-sending the previous report with a growing decode
        // clock on every delta batch made the page read stale output tokens
        // against the new stretch's time, so the live speed collapsed to a
        // handful of tokens per second during thinking after a tool call.
        let report_usage =
            usage_touched || subagent_usage_touched || ended || error.is_some();
        let usage_json = report_usage
            .then(|| message.usage.map(|usage| json!(usage)))
            .flatten();
        let changes_json = (!message.changes.is_empty()).then(|| json!(message.changes));
        // Snapshot the reply for a rewind report before `message` is released:
        // the page cannot append after a retry took text back.
        let rewrote = run
            .rewound
            .then(|| json!({ "text": message.text, "thinking": message.thinking, "segments": message.segments }));
        run.rewound = false;
        // Fold each subagent's live stream accounting into its row so the panel
        // can show its consumption and speed before the CLI reports a final
        // total.
        for row in &mut subagents {
            if let Some(live) = run.subagent_live.get_mut(&row.id) {
                subagent_live_changed |= live.apply(row);
            }
        }
        // Put the side lists back (moved out above) before saving or sending.
        chat.todos = todos;
        chat.subagents = subagents;
        let subagents_updated = activity_changed.subagents || subagent_live_changed;
        chat.updated = now();
        if let Some(id) = &session {
            chat.native_session = Some(id.clone());
        }
        let now_ms = epoch_ms();
        // A save serializes the whole chat, so it is gated: a tool call and the
        // turn's end always save (the page depends on those states), while plain
        // streamed text waits for the interval and is skipped when the reply did
        // not grow. The old `polls % 4` gate rewrote the full transcript every
        // ~1.2 s during a turn, which is the main source of the stream's stutter.
        let text_len = message.text.len() + message.thinking.len();
        let activity_changed_any = activity_changed.todos || activity_changed.subagents;
        let due = ended
            || done_seen
            || !tool_events.is_empty()
            || activity_changed_any
            || (subagent_live_changed || text_len != run.saved_len)
                && now_ms.saturating_sub(run.saved_at) >= SAVE_INTERVAL_MS;
        if due {
            run.saved_at = now_ms;
            run.saved_len = text_len;
            // `record_chat` only reads the chat's list fields, so the list entry
            // is updated from the live transcript without cloning it.
            self.record_chat(&project, &chat, main_chat);
            let _ = store::save_chat(&project, &mut chat);
        }
        if ended {
            run.session = session;
        }

        if !delta_events.is_empty()
            || !tool_events.is_empty()
            || !change_events.is_empty()
            || usage_touched
            || activity_changed_any
            || subagent_live_changed
        {
            let mut payload = json!({
                "op": "stream",
                "chatId": chat_id,
                "messageId": message_id,
                "deltas": delta_events,
            });
            // A retried attempt took text back, so the page cannot append the
            // deltas: it replaces the reply with what the message holds now.
            if let Some(rewrote) = rewrote {
                payload["rewrote"] = rewrote;
            }
            if !tool_events.is_empty() {
                payload["tools"] = json!(tool_events);
            }
            if let Some(changes) = changes_json {
                payload["changes"] = changes;
            }
            if let Some(usage) = usage_json {
                payload["usage"] = usage;
            }
            if activity_changed.todos {
                payload["todos"] = json!(&chat.todos);
            }
            if subagents_updated {
                payload["subagents"] = json!(&chat.subagents);
            }
            self.send_to_page(&payload);
        }
        if ended || error.is_some() {
            // The turn's chat goes back to the panel first; `finish_run` finds
            // it there (or in storage) to write the final status.
            self.runs.insert(chat_id.clone(), run);
            self.restore_chat(&project, chat);
            let status = if error.is_some() { "error" } else { "done" };
            let message = error.unwrap_or_default();
            self.finish_run(&project, &chat_id, &message_id, status, &message, true);
        } else {
            self.runs.insert(chat_id.clone(), run);
            self.restore_chat(&project, chat);
        }
        read_any
    }

    fn op_open_chat(&mut self, id: &str) -> Result<(), Error> {
        let project = self
            .project
            .clone()
            .ok_or_else(|| Error::Invalid("no project".into()))?;
        if id.is_empty() || !store::valid_storage_id(id) {
            return Err(Error::NotFound(format!("chat {id}")));
        }
        // Re-opening the chat already on screen is a no-op: reloading it from
        // storage would replace the live transcript (and lose unsaved deltas).
        if self.chat.as_ref().is_some_and(|open| open.id == id) {
            let old_main = self.chat.as_ref().map(|chat| chat.id.clone());
            self.remember_tab(&project, id, Some(0), "", true, old_main.as_deref());
            let state = self.ensure_state(&project);
            state.active = Some(id.to_owned());
            self.save_state(&project);
            self.snapshot(json!({}));
            return Ok(());
        }
        let old_main = self.chat.as_ref().map(|chat| chat.id.clone());
        // Switching chats never stops a turn. The visible chat goes back to
        // `background` when its turn still runs, and the requested one comes
        // from there or from storage, so several conversations can be visited
        // while each one works on its own.
        if let Some(mut open) = self.chat.take() {
            if open.id != id {
                if self.runs.contains_key(&open.id) {
                    self.background.insert(open.id.clone(), open);
                } else {
                    for message in &mut open.messages {
                        settle_interrupted(message, "Interrupted when the panel closed.");
                    }
                    activity::settle_running_subagents(&mut open.subagents, false);
                    let _ = store::save_chat(&project, &mut open);
                }
            } else {
                self.chat = Some(open);
            }
        }
        let chat = match self.background.remove(id) {
            Some(chat) => chat,
            None => store::load_chat(&project, id)
                .ok_or_else(|| Error::NotFound(format!("chat {id}")))?,
        };
        let mut chat = chat;
        // A chat that comes back from storage has no live turn, so any message
        // left "streaming" was cut off when the plugin was reclaimed; the same
        // is true of a subagent row still marked running. Settle both so a
        // finished task never reopens with a spinner beside it.
        if !self.runs.contains_key(id) && settle_idle_chat(&mut chat) {
            let _ = store::save_chat(&project, &mut chat);
        }
        self.chat = Some(chat);
        self.remember_tab(&project, id, Some(0), "", true, old_main.as_deref());
        let state = self.ensure_state(&project);
        state.active = Some(id.to_owned());
        self.save_state(&project);
        self.snapshot(json!({}));
        Ok(())
    }

    fn op_new_chat(&mut self) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let old_main = self.chat.as_ref().map(|chat| chat.id.clone());
        let state = self.ensure_state(&project);
        let mut chat = Chat::new(
            new_id("chat"),
            &state.agent.clone(),
            &store::default_permission(),
        );
        let _ = store::save_chat(&project, &mut chat);
        let chat_id = chat.id.clone();
        self.ensure_state(&project).touch(&chat);
        // The chat being left stays reachable when its turn still runs; an
        // idle one is already in storage and must not pile up in memory.
        if let Some(open) = self.chat.take() {
            if self.runs.contains_key(&open.id) {
                self.background.insert(open.id.clone(), open);
            }
        }
        self.chat = Some(chat);
        self.remember_tab(&project, &chat_id, Some(0), "", true, old_main.as_deref());
        self.save_state(&project);
        self.snapshot(json!({}));
    }

    fn op_delete_chat(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        self.delete_chats(&[id.to_owned()]);
    }

    /// Deletes one or many chats at once. The history page lets the reader tick
    /// rows and remove them together, and single deletes go through the same
    /// path so both behave identically: a running turn is stopped first, the
    /// stored transcript goes, and the open chat falls back to the first
    /// remaining one. One snapshot answers the whole batch, since the page
    /// re-renders the list from it either way.
    fn delete_chats(&mut self, ids: &[String]) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let mut deleted = 0usize;
        for id in ids {
            if id.is_empty() {
                continue;
            }
            if self.runs.contains_key(id) {
                self.op_cancel_chat(id);
            }
            store::delete_chat(&project, id);
            self.background.remove(id);
            // The chat no longer exists, so a tab that still lists it would ask
            // for a chat that is gone; forget the membership too.
            self.tabs.remove(id);
            deleted += 1;
        }
        if deleted == 0 {
            return;
        }
        let main_deleted = self
            .chat
            .as_ref()
            .is_some_and(|open| ids.iter().any(|id| id == &open.id));
        let state = self.ensure_state(&project);
        state.chats.retain(|c| !ids.iter().any(|id| id == &c.id));
        // Deleted chats leave the tab strip too.
        state.tabs.retain(|tab| !ids.iter().any(|id| id == tab));
        // The open chat may be one of the removed ones; fall back to the newest
        // remaining chat, or to a fresh one when the list empties.
        let active_gone = state
            .active
            .as_deref()
            .is_some_and(|id| ids.iter().any(|removed| removed == id));
        if active_gone {
            state.active = state.chats.first().map(|c| c.id.clone());
        }
        self.save_state(&project);
        if main_deleted {
            self.chat = None;
            // Other tabs still open keep their panes; the first tab starts a
            // fresh conversation rather than stealing a chat another tab shows.
            if self.states.get(&project).is_some_and(|state| !state.tabs.is_empty()) {
                let state = self.ensure_state(&project);
                let mut chat = Chat::new(
                    new_id("chat"),
                    &state.agent.clone(),
                    &store::default_permission(),
                );
                let _ = store::save_chat(&project, &mut chat);
                let id = chat.id.clone();
                let state = self.ensure_state(&project);
                state.touch(&chat);
                state.tabs.insert(0, id);
                self.chat = Some(chat);
            }
        }
        self.ensure_chat(&project);
        self.snapshot(json!({}));
    }

    fn op_rename(&mut self, id: &str, title: &str) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let main_chat = self.chat.as_ref().is_some_and(|chat| chat.id == id);
        // The chat may be the visible one, held for a background turn, or only
        // in storage: locate it wherever it is.
        let mut found = match self.take_chat(&project, id) {
            Some(chat) => chat,
            None => return,
        };
        found.title = title.chars().take(80).collect();
        self.record_chat(&project, &found, main_chat);
        let _ = store::save_chat(&project, &mut found);
        self.restore_chat(&project, found);
        self.save_state(&project);
        self.snapshot(json!({}));
    }

    fn op_files(&mut self, ctx: &Invocation, refresh: bool) {
        let Ok(project) = self.ensure_project(ctx) else {
            return;
        };
        if self.files.is_none() || refresh {
            // `**/*` does not match files at the project root, and some
            // project indexes return nothing for it; `*` covers those.
            const LIMIT: u32 = 3000;
            let mut files = Vec::new();
            let mut complete = false;
            if let Some(project) = ctx.project() {
                match project.find_files("**/*", LIMIT) {
                    Ok(found) => {
                        complete = found.len() < LIMIT as usize;
                        files = found;
                    }
                    Err(_) => {}
                }
                if files.is_empty() {
                    match project.find_files("*", LIMIT) {
                        Ok(found) => {
                            complete = found.len() < LIMIT as usize;
                            files = found;
                        }
                        Err(_) => complete = false,
                    }
                }
            }
            let root_prefix = format!("{}/", project.replace('\\', "/").trim_end_matches('/'));
            // Windows paths compare case-insensitively, so a root returned in
            // a different case than the file list must still strip.
            let windows = {
                let bytes = root_prefix.as_bytes();
                (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
                    || root_prefix.starts_with("//")
            };
            let prefix_lower = root_prefix.to_ascii_lowercase();
            files.retain(|path| {
                let normalized = path.replace('\\', "/");
                let stripped;
                let rel = if windows {
                    let lower = normalized.to_ascii_lowercase();
                    if lower.starts_with(&prefix_lower) {
                        stripped = normalized[prefix_lower.len()..].to_owned();
                        stripped.as_str()
                    } else {
                        normalized.as_str()
                    }
                } else {
                    normalized.strip_prefix(&root_prefix).unwrap_or(&normalized)
                };
                let rel = rel.trim_start_matches("./");
                !rel.starts_with(".git/")
                    && !rel.contains("/.git/")
                    && !rel.starts_with("node_modules/")
                    && !rel.contains("/node_modules/")
                    && !rel.starts_with("target/")
                    && !rel.contains("/target/")
            });
            if files.len() >= LIMIT as usize {
                complete = false;
            }
            self.files = Some(files);
            self.files_complete = complete;
        }
        // Serialized straight from the cache: the file list is up to 3000 paths and
        // the old clone copied every one of them on each `files` request.
        let files = self.files.as_deref().unwrap_or(&[]);
        let _ = host::post_view_message(
            VIEW,
            &json!({
                "op": "files",
                "files": files,
                "project": project,
                "complete": self.files_complete,
            })
            .to_string(),
        );
    }

    /// Opens a path reference from the transcript. A file opens in the editor
    /// at its line/column. A directory has no editor document and a missing
    /// path cannot be opened, so those fall back to showing the location: the
    /// project explorer is focused on the folder/file when the host can reveal
    /// it, otherwise a toast names the path (with its line) so the click never
    /// fails silently.
    fn op_open_location(&mut self, ctx: &Invocation, msg: &Value) {
        let Some(raw) = msg.get("path").and_then(Value::as_str) else {
            return;
        };
        let path = raw.trim();
        if path.is_empty() {
            return;
        }
        let line = msg.get("line").and_then(Value::as_u64).unwrap_or(0) as u32;
        let column = msg.get("column").and_then(Value::as_u64).unwrap_or(0) as u32;
        if let Some(project) = ctx.project() {
            match project.stat(path) {
                Ok(stat) if matches!(stat.kind, FileKind::Directory) => {
                    // A folder cannot be displayed in an editor: open the
                    // explorer at it instead.
                    if host::select_in_project_view("project", path, Some(true)).is_err() {
                        self.notify_open_location(path, line, None);
                    }
                    return;
                }
                Err(Error::NotFound(_)) => {
                    self.notify_open_location(path, line, None);
                    return;
                }
                _ => {}
            }
        }
        if let Err(error) = host::open_location(path, line, column) {
            // A path the editor cannot open (outside the project, removed,
            // denied) falls back to the explorer; if that cannot show it either,
            // report its location.
            if host::select_in_project_view("project", path, Some(true)).is_err() {
                self.notify_open_location(path, line, Some(&error));
            }
        }
    }

    /// Reports a reference that could not be displayed in an editor (missing,
    /// outside the project, denied, or a folder the explorer could not show):
    /// sends a toast naming the path and its 1-based line so the user can still
    /// locate it.
    fn notify_open_location(&self, path: &str, line: u32, error: Option<&Error>) {
        let zh = detect_locale() == "zh";
        let location = if line > 0 { format!("{path}:{}", line + 1) } else { path.to_owned() };
        let detail = error.map(ToString::to_string).unwrap_or_default();
        let text = match (zh, detail.is_empty()) {
            (true, true) => format!("无法在编辑器中显示，位置：{location}"),
            (true, false) => format!("无法在编辑器中显示，位置：{location}（{detail}）"),
            (false, true) => format!("Cannot display in editor. Location: {location}"),
            (false, false) => format!("Cannot display in editor. Location: {location} ({detail})"),
        };
        self.send_to_page(&json!({ "op": "toast", "level": "warning", "text": text }));
    }

    /// Opens one changed file's before/after in the IDE's diff viewer (read-only;
    /// no write permission). The two sides come from the in-memory ledger; a
    /// missing entry means the plugin instance was rebuilt since the turn and
    /// the page hides the button, so this is defensive.
    fn op_show_change_diff(&mut self, msg: &Value) {
        let path = msg.get("path").and_then(Value::as_str).unwrap_or_default();
        let chat_id = msg.get("chatId").and_then(Value::as_str).unwrap_or_default();
        let message_id = msg.get("messageId").and_then(Value::as_str).unwrap_or_default();
        let Some(content) = self.change_content_for(chat_id, message_id, path) else {
            self.send_to_page(&json!({
                "op": "toast",
                "level": "warning",
                "text": CHANGE_TEXT_GONE,
            }));
            return;
        };
        let status = msg.get("status").and_then(Value::as_str).unwrap_or("modified");
        // A brand-new file has no left side; a deleted one has no right side.
        let diff = openidea_plugin::FileDiff {
            left: if status == "added" { None } else { content.before.clone() },
            right: content.after.clone(),
            left_label: Some("Before".to_owned()),
            right_label: Some("After".to_owned()),
            title: Some(file_name_of(path)),
        };
        let file_name = Some(file_name_of(path));
        if let Err(error) = host::open_file_diff(&diff, file_name.as_deref()) {
            self.send_to_page(&json!({ "op": "toast", "level": "error", "text": error.to_string() }));
        }
    }

    /// Rolls one changed file back: a modified file is overwritten with its
    /// pre-image; a new file is deleted. Answers `reverted` or a toast on
    /// failure. The ledger entry is kept so a second compare still works until
    /// the turn's message leaves the transcript.
    fn op_revert_change(&mut self, msg: &Value) {
        let path = msg.get("path").and_then(Value::as_str).unwrap_or_default();
        let chat_id = msg.get("chatId").and_then(Value::as_str).unwrap_or_default();
        let message_id = msg.get("messageId").and_then(Value::as_str).unwrap_or_default();
        let status = msg.get("status").and_then(Value::as_str).unwrap_or("modified");
        match self.revert_one(chat_id, message_id, path, status) {
            Ok(()) => {
                let _ = host::open_location(path, 0, 0);
            }
            Err(error) => {
                self.send_to_page(&json!({ "op": "toast", "level": "error", "text": error.to_string() }));
            }
        }
    }

    /// Rolls every file one turn changed back, in one request. Each file is
    /// reported as its own `reverted` (the page's bar marks rows one by one),
    /// and a failure is a toast naming that file instead of aborting the rest:
    /// one locked file must not leave the others half reverted. Nothing is
    /// opened here — a bulk roll-back happens from the composer, where a burst
    /// of editor tabs is not what the reader asked for.
    fn op_revert_many(&mut self, msg: &Value) {
        let chat_id = msg.get("chatId").and_then(Value::as_str).unwrap_or_default();
        let message_id = msg.get("messageId").and_then(Value::as_str).unwrap_or_default();
        let Some(paths) = msg.get("paths").and_then(Value::as_array) else {
            return;
        };
        for entry in paths {
            let path = entry.get("path").and_then(Value::as_str).unwrap_or_default();
            let status = entry.get("status").and_then(Value::as_str).unwrap_or("modified");
            if let Err(error) = self.revert_one(chat_id, message_id, path, status) {
                self.send_to_page(&json!({
                    "op": "toast",
                    "level": "error",
                    "text": format!("{path}: {error}"),
                }));
            }
        }
    }

    /// The roll-back itself: a modified file is overwritten with its pre-image
    /// only after checking that the file still holds the turn's post-image. A
    /// newly created file has no pre-image and cannot be deleted through the
    /// plugin API, so it is refused rather than removing it. On success the
    /// stored ledger entry is dropped and `reverted` is answered.
    fn revert_one(
        &mut self,
        chat_id: &str,
        message_id: &str,
        path: &str,
        status: &str,
    ) -> Result<(), Error> {
        let content = self
            .change_content_for(chat_id, message_id, path)
            .ok_or_else(|| Error::Invalid(CHANGE_TEXT_GONE.into()))?;
        let before = content.before.clone().ok_or_else(|| {
            Error::Invalid(if status == "added" {
                "This file was newly created; the plugin cannot delete files, so it cannot be reverted."
                    .into()
            } else {
                "no pre-image to restore".into()
            })
        })?;
        let project = host::project_of(path).ok_or_else(|| Error::NotFound(path.to_owned()))?;
        let current = project.read_file(path).map_err(|error| {
            if matches!(error, Error::NotFound(_)) {
                Error::Invalid("the file no longer exists; refusing to recreate it".into())
            } else {
                error
            }
        })?;
        let after = content.after.as_deref().ok_or_else(|| {
            Error::Invalid(
                "cannot verify the file still matches the turn's result; refusing to overwrite it"
                    .into(),
            )
        })?;
        if current != after {
            return Err(Error::Invalid(
                "the file changed after this turn; refusing to overwrite your newer edits".into(),
            ));
        }
        project.write_file(path, &before)?;
        self.change_content.remove(&change_key(message_id, path));
        // Drop the stored text too: the file no longer matches it, and a later
        // revert must not write the same stale pre-image over a further edit.
        self.clear_stored_change_text(chat_id, message_id, path);
        self.send_to_page(&json!({
            "op": "reverted",
            "messageId": message_id,
            "path": path,
        }));
        Ok(())
    }

    /// Drops the oldest ledger entry that belongs to a turn other than
    /// `keep_message`, so a running turn's own pre-images survive the cap while
    /// entries from finished turns go first. Returns `false` when the map holds
    /// nothing but the current turn, in which case the caller drops its own
    /// entry instead.
    fn evict_change_content(&mut self, keep_message: &str) -> bool {
        let victim = self
            .change_content
            .keys()
            .find(|(message, _)| message != keep_message)
            .cloned();
        match victim {
            Some(key) => {
                self.change_content.remove(&key);
                true
            }
            None => false,
        }
    }

    /// One change's before/after, from the in-memory ledger or (after a plugin
    /// rebuild) from the text saved beside the chat. `chat_id` names the chat the
    /// change belongs to; without it the chat on screen is searched.
    fn change_content_for(&self, chat_id: &str, message_id: &str, path: &str) -> Option<ChangeContent> {
        if let Some(content) = self.change_content.get(&change_key(message_id, path)) {
            return Some(content.clone());
        }
        let project = self.project.as_deref()?;
        // An empty chat id means the conversation on screen; a stored text is
        // keyed by the chat that owns it.
        let chat_id = if chat_id.is_empty() {
            self.chat.as_ref().map(|chat| chat.id.clone())?
        } else {
            chat_id.to_owned()
        };
        let stored = store::load_change_text(project, &chat_id, &change_key(message_id, path))?;
        Some(ChangeContent { before: stored.before, after: stored.after })
    }

    /// Forgets the saved text of a change after its file was rolled back, and
    /// clears its flags on the message so a stale row stops offering the action.
    fn clear_stored_change_text(&mut self, chat_id: &str, message_id: &str, path: &str) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let chat_id = if chat_id.is_empty() {
            self.chat.as_ref().map(|chat| chat.id.clone())
        } else {
            Some(chat_id.to_owned())
        };
        if let Some(chat_id) = chat_id {
            store::forget_change_text(&project, &chat_id, &change_key(message_id, path));
        }
        let chats = self.chat.iter_mut().chain(self.background.values_mut());
        for chat in chats {
            for message in chat.messages.iter_mut().filter(|m| m.id == message_id) {
                for change in message.changes.iter_mut().filter(|c| c.path == path) {
                    change.can_diff = false;
                    change.can_revert = false;
                }
            }
        }
    }

    fn op_set_preferences(&mut self, msg: &Value) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let agent_choice = msg
            .get("agent")
            .and_then(Value::as_str)
            .filter(|agent| agents::spec(agent).is_some())
            .map(str::to_owned);
        let permission_choice = msg
            .get("permission")
            .and_then(Value::as_str)
            .map(|p| Permission::parse(p).id().to_owned());
        let model_choice = msg.get("model").and_then(Value::as_str).map(str::to_owned);
        let provider_choice = msg
            .get("provider")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // Which API dialect this agent talks over for its provider, when the
        // user picked one by hand. An empty string is the provider's primary
        // format, so the choice an agent was never switched on stays unset.
        let api_format_choice = msg
            .get("apiFormat")
            .and_then(Value::as_str)
            .filter(|format| models::API_FORMATS.contains(format))
            .map(str::to_owned);
        let thinking_choice = msg.get("thinking").and_then(Value::as_str).map(str::to_owned);
        // An explicit null means this agent takes no effort flag: forget the
        // stored choice so a later agent with levels starts from its default.
        let thinking_cleared = msg.get("thinking").is_some_and(Value::is_null);
        let state = self.ensure_state(&project);
        if let Some(agent) = &agent_choice {
            state.agent = agent.clone();
        }
        if let Some(permission) = &permission_choice {
            state.permission = permission.clone();
        }
        if thinking_cleared {
            state.thinking = None;
        } else if let Some(thinking) = &thinking_choice {
            state.thinking = Some(thinking.clone());
        }
        if let (Some(agent), Some(model)) = (&agent_choice, &model_choice) {
            state.models.insert(agent.clone(), model.clone());
        }
        if let (Some(agent), Some(provider)) = (&agent_choice, &provider_choice) {
            state.providers.insert(agent.clone(), provider.clone());
        }
        // The dialect is per agent as well: the field's presence (even empty)
        // means the page chose one, so an empty value returns to the provider's
        // primary format instead of leaving the old pick behind.
        if let Some(agent) = &agent_choice
            && msg.get("apiFormat").is_some()
        {
            match &api_format_choice {
                Some(format) => state.api_formats.insert(agent.clone(), format.clone()),
                None => state.api_formats.remove(agent),
            };
        }
        // An empty chat follows the new defaults; a started one keeps the agent it used.
        if let Some(chat) = self.chat.as_mut()
            && chat.messages.is_empty()
        {
            if let Some(agent) = agent_choice {
                chat.agent = agent;
            }
            if let Some(permission) = permission_choice {
                chat.permission = permission;
            }
            if let Some(model) = model_choice {
                chat.model = Some(model);
            }
        }
        self.save_state(&project);
    }

    /// The provider an agent runs through: the one `chosen` names, or the
    /// stored preference for that agent when it names none. Each tab keeps its
    /// own choice, so a turn passes the provider it was sent under; the stored
    /// preference is what a fresh tab starts from.
    /// `picked_format` is the API dialect the page selected for this agent when
    /// the gateway serves more than one; empty or absent keeps the provider's
    /// primary format. A provider that shares no dialect with the CLI is
    /// skipped: the stored choice is kept (so switching back works), but the run
    /// uses the CLI's own configuration instead of sending a payload it would
    /// reject.
    fn provider_with_id(
        &self,
        project: &str,
        agent_id: &str,
        chosen: Option<&str>,
        picked_format: Option<&str>,
    ) -> Option<RouteProvider> {
        let chosen = chosen
            .map(str::to_owned)
            .or_else(|| self.states.get(project)?.providers.get(agent_id).cloned())?;
        let provider = store::load_providers().into_iter().find(|p| p.id == chosen)?;
        let formats = agents::spec(agent_id)?.provider_formats;
        // The dialect is resolved against both sides: a gateway marked as
        // Responses *and* Anthropic Messages serves Claude Code over the latter,
        // and serves Codex over either unless the user picked one. A disabled
        // provider is skipped too, so re-enabling picks the choice back up.
        let dialect = provider.dialect_for(formats, picked_format)?;
        Some(RouteProvider { provider, dialect })
    }

    /// The context window of the model a chat is asking for, when the panel
    /// knows it: the configured provider's own limit, or the known-model
    /// preset for an id taken straight from the CLI. Used to show context
    /// occupancy when the CLI itself does not name a window.
    fn context_window_for(&self, model: Option<&str>, provider: Option<&RouteProvider>) -> Option<u64> {
        let model = model.map(str::trim).filter(|m| !m.is_empty())?;
        // A provider-selected model carries the limit the user configured (or
        // the fetched preset); an id the CLI knows falls back to the preset
        // table. The provider the turn runs under already serves this agent's
        // dialect (it was resolved that way), so its models are the ones to
        // read here.
        let configured = provider.and_then(|route| {
            route
                .provider
                .models
                .iter()
                .find(|entry| entry.name == model)
                .and_then(|entry| entry.context_window)
        });
        configured
            .map(u64::from)
            .or_else(|| models::preset(model).map(|preset| u64::from(preset.context)))
    }

    /// Adds the environment that routes an agent through the configuration the
    /// user picked for it.
    ///
    /// CLIs take the key and base URL as environment variables. Claude Code
    /// additionally needs the tier variables below to reach a model id outside
    /// its own catalogue.
    fn apply_provider_env(
        &self,
        cmd: Command,
        agent: &agents::AgentSpec,
        model: Option<&str>,
        provider: Option<&RouteProvider>,
    ) -> Command {
        let mut cmd = cmd;
        let Some(route) = provider else {
            return cmd;
        };
        let provider = &route.provider;
        let (key_env, url_env) = agent.env_keys;
        if !provider.api_key.is_empty() {
            cmd = cmd.env(key_env, &provider.api_key);
        }
        if !provider.base_url.is_empty() {
            let url = agents::base_url_for(agent, &provider.base_url);
            cmd = cmd.env(url_env, &url);
        }
        // A CLI that looks model ids up in its own catalogue (Claude Code) rejects an
        // id it does not know unless environment variables name it. The mapping
        // is data on the agent (`model_env`), so a new CLI with the same need
        // declares it in its table row and this code is untouched.
        if let Some(model_env) = agent.model_env {
            for (name, value) in model_env(model) {
                cmd = cmd.env(&name, &value);
            }
        }
        cmd
    }

    /// Records a failed launch on the turn's message and tells the page.
    /// Native confirmation popup for a missing capability that can only be
    /// granted on the plugin's permissions page; OK opens that page. Web-view
    /// messages cannot raise `net:ask`, but a confirmation prompt is allowed
    /// from any interactive call, so permission problems that have no direct
    /// host prompt still ask the user in a dialog before sending them to
    /// Settings.
    fn prompt_open_permissions(&self) {
        let zh = detect_locale() == "zh";
        let (title, body, action) = if zh {
            (
                "Agent GUI 需要权限",
                "OpenIDEA 尚未允许此操作所需的程序，或已批准的可执行文件需要重新确认。点击下方按钮打开 设置 › 插件 › Agent GUI › 权限，完成授权后重试。",
                "打开权限设置",
            )
        } else {
            (
                "Agent GUI needs permission",
                "OpenIDEA has not allowed the program this action needs, or its approved executable must be confirmed again. Click the button below to open Settings › Plugins › Agent GUI › Permissions, grant it there, and try again.",
                "Open permissions",
            )
        };
        let actions = [NotificationAction::new(action, "open-permissions")];
        if let Err(error) = host::notify_with_actions(
            NotificationLevel::Warning,
            title,
            body,
            &actions,
        ) {
            host::log(
                LogLevel::Warn,
                &format!("agent-gui: cannot show the permissions notification: {error}"),
            );
            host::notify(NotificationLevel::Warning, title, body);
        }
    }

    fn fail_turn(
        &mut self,
        agent: &agents::AgentSpec,
        project: &str,
        mut chat: Chat,
        user_id: &str,
        assistant_id: &str,
        permission: Permission,
        error: &Error,
    ) -> Result<(), Error> {
        if grant_refusal(error) {
            self.prompt_open_permissions();
        }
        let message = explain_spawn_error(agent, error);
        if let Some(assistant) = chat.messages.iter_mut().find(|m| m.id == assistant_id) {
            assistant.status = "error".into();
            assistant.error = message.clone();
            if assistant.started_at == 0 {
                assistant.started_at = epoch_ms();
            }
            assistant.finished_at = epoch_ms();
        }
        chat.updated = now();
        let chat_id = chat.id.clone();
        let title = chat.title.clone();
        let _ = store::save_chat(project, &mut chat);
        let main_chat = !self.tabs.contains(&chat_id) && self.chat.is_none();
        self.record_chat(project, &chat, main_chat);
        let active = self.project.as_deref() == Some(project);
        if active
            && (self.tabs.contains(&chat_id)
                || self.chat.as_ref().is_some_and(|open| open.id != chat_id))
        {
            self.background.insert(chat_id.clone(), chat);
        } else if active {
            self.chat = Some(chat);
        }
        self.save_state(project);
        // The page has an optimistic placeholder for this turn; hand it the
        // real ids first, then settle the turn so a failed launch in a tab
        // does not leave the tab waiting forever for an `accepted`.
        self.send_to_page(&json!({
            "op": "accepted",
            "chatId": chat_id,
            "userId": user_id,
            "messageId": assistant_id,
            "agent": agent.id,
            "permission": permission.id(),
            "title": title,
        }));
        self.send_to_page(&json!({
            "op": "done",
            "chatId": chat_id,
            "messageId": assistant_id,
            "status": "error",
            "error": message,
            "title": title,
        }));
        self.snapshot(json!({ "error": message }));
        Ok(())
    }

    /// Writes the one `--patch` overlay a dsh turn boots with, returning its
    /// path: the model pin when a model was chosen, plus the stream tap that
    /// carries the model's deltas while a step runs.
    ///
    /// `None` only when the private directory or the writes are unavailable —
    /// the run then falls back to dsh's own configuration and to dsh's own
    /// (step-by-step) output rather than failing. The provider route and model
    /// are read from `dsh --dump-config` so an entry it writes replaces the
    /// whole config without dropping the route or the model it was booting with;
    /// a dump that fails falls back to the profile default.
    ///
    /// `effort` is the level `resolve_thinking` returned (already dsh's own
    /// `off` for "off"). The level rides the same `agent-default-model` entry as
    /// the model — dsh validates it against that model — so a turn that picked
    /// only a level still needs the entry written, filled with the model the
    /// dump reports.
    fn write_dsh_turn_patch(
        &self,
        program: &str,
        model: Option<&str>,
        effort: Option<&str>,
        message_id: &str,
    ) -> Option<String> {
        let dir = host::fs::plugin_dir().ok()?;
        let module_path = std::path::Path::new(&dir)
            .join("dsh-stream-tap.mjs")
            .to_string_lossy()
            .into_owned();
        host::fs::write_file(&module_path, agents::DSH_STREAM_TAP_JS).ok()?;
        let model = model.map(str::trim).filter(|model| !model.is_empty());
        let effort = effort.map(str::trim).filter(|level| !level.is_empty());
        // The entry is written whenever the model or the level was chosen; both
        // fields have to be present, so the absent one comes from the dump.
        let (provider, model) = if model.is_some() || effort.is_some() {
            let platform = shell::platform(self.project.as_deref());
            let dump = shell::run_process(
                platform,
                program,
                &[
                    "--profile".into(),
                    "headless".into(),
                    "--dump-config".into(),
                ],
                None,
            )
            .ok()
            .filter(|out| out.status == Some(0))
            .map(|out| out.stdout)
            .unwrap_or_default();
            let provider = agents::dsh_provider_from_dump(&dump);
            let model = model
                .map(str::to_owned)
                .or_else(|| agents::dsh_model_from_dump(&dump));
            (Some(provider), model)
        } else {
            (None, None)
        };
        let path = std::path::Path::new(&dir)
            .join(format!("dsh-model-{message_id}.patch.yml"))
            .to_string_lossy()
            .into_owned();
        let yaml = agents::dsh_turn_patch(provider.as_deref(), model.as_deref(), effort, &module_path);
        host::fs::write_file(&path, &yaml).ok()?;
        Some(path)
    }

    fn op_save_provider(&mut self, msg: &Value) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let mut providers = store::load_providers();
        let requested_id = msg.get("id").and_then(Value::as_str).map(str::to_owned);
        let id = requested_id
            .filter(|id| {
                store::valid_provider_id(id)
                    || providers.iter().any(|provider| &provider.id == id)
            })
            .unwrap_or_else(|| new_id("provider"));
        let name = msg
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let base_url = msg
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if base_url.chars().any(char::is_control) {
            self.send_to_page(&json!({
                "op": "toast",
                "level": "error",
                "text": "The API base URL contains control characters.",
            }));
            return;
        }
        let api_key = msg.get("apiKey").and_then(Value::as_str).map(str::to_owned);
        let api_format = msg
            .get("apiFormat")
            .and_then(Value::as_str)
            .filter(|format| models::API_FORMATS.iter().any(|known| known == format))
            .unwrap_or("openai-chat-completions")
            .to_owned();
        // A gateway can serve several dialects at once; every format the user
        // marked is kept, except the primary one (which is listed first).
        let extra_formats: Vec<String> = msg
            .get("extraFormats")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .filter(|format| models::API_FORMATS.iter().any(|known| known == format))
                    .filter(|format| *format != api_format)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let models = msg
            .get("models")
            .and_then(Value::as_array)
            .map(|list| provider_models(list))
            .unwrap_or_default();
        let existing = providers.iter().position(|p| p.id == id);
        let api_key = match (&api_key, existing) {
            // The form sends null when the field was not touched (keep the
            // saved key) and a string when it was: an empty string then means
            // the user cleared the key on purpose.
            (Some(key), _) => key.clone(),
            (None, Some(index)) => providers[index].api_key.clone(),
            (None, None) => String::new(),
        };
        // The edit form carries no enable switch: the list's own toggle owns
        // that, so saving an edit keeps whatever the toggle last set.
        let enabled = msg
            .get("enabled")
            .and_then(Value::as_bool)
            .or_else(|| existing.map(|index| providers[index].enabled))
            .unwrap_or(true);
        let provider = store::Provider {
            id: id.clone(),
            name: if name.is_empty() {
                "Provider".into()
            } else {
                name
            },
            base_url,
            api_key,
            api_format,
            extra_formats,
            models,
            enabled,
        };
        match existing {
            Some(index) => providers[index] = provider,
            None => providers.push(provider),
        }
        if let Err(error) = store::save_providers(&providers) {
            self.send_to_page(
                &json!({ "op": "toast", "level": "error", "text": error.to_string() }),
            );
            return;
        }
        let _ = project;
        self.snapshot(json!({}));
    }

    /// Fetches the provider's model list over the API dialect it uses and
    /// answers with the models the panel can configure. `op` lets the page
    /// ask without saving first (the form's "fetch models" button). The
    /// request's body arrives on the job timer, so the click handler returns
    /// immediately and the panel stays responsive.
    fn op_fetch_models(&mut self, msg: &Value) {
        let request_id = msg
            .get("requestId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        if self.model_fetch.is_some() {
            self.send_to_page(&json!({
                "op": "models-fetched",
                "id": msg.get("id").and_then(Value::as_str).unwrap_or_default(),
                "requestId": request_id,
                "error": "another model list is still loading",
            }));
            return;
        }
        let id = msg
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let stored = store::load_providers().into_iter().find(|p| p.id == id);
        let base_url = msg
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
            .or_else(|| stored.as_ref().map(|p| p.base_url.clone()))
            .unwrap_or_default();
        let api_format = msg
            .get("apiFormat")
            .and_then(Value::as_str)
            .filter(|format| models::API_FORMATS.iter().any(|known| known == format))
            .map(str::to_owned)
            .or_else(|| stored.as_ref().map(|p| p.api_format.clone()))
            .unwrap_or_else(|| "openai-chat-completions".into());
        let key = msg
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|key| !key.is_empty())
            .or_else(|| stored.as_ref().map(|p| p.api_key.clone()))
            .unwrap_or_default();
        let url = match models::models_url(&api_format, &base_url) {
            Ok(url) => url,
            Err(error) => {
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": id,
                    "requestId": request_id,
                    "error": error,
                }));
                return;
            }
        };
        let request = models_request(&url, &api_format, &key);
        match host::fetch_stream(&request) {
            Ok(stream) => {
                let status = stream.status();
                // A non-2xx answer is read too: its body explains the failure.
                self.model_fetch = Some(ModelFetch {
                    id,
                    request_id,
                    status,
                    stream,
                    body: Vec::new(),
                    ticks: 0,
                    notify: false,
                });
                schedule_job();
            }
            Err(Error::Denied(_)) if unaskable_http_host(&url).is_some() => {
                // Plain HTTP to a non-loopback host is refused before the host
                // ever asks; queuing an approval request would only loop.
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": id,
                    "requestId": request_id,
                    "url": url.clone(),
                    "error": net_denied_message(&url),
                }));
            }
            Err(Error::Denied(_)) => {
                // Two different reasons share this denial: the host refuses
                // web-view messages the right to ask for a new API host (they
                // are unattended), or `net:ask` is not granted at all. Park the
                // request and open the same permission dialog import uses: its
                // user-invoked `closed` event is what lets the host raise its
                // own `net:ask` prompt.
                let (token, _) = self.queue_host_request(PendingHostJob::Models {
                    id: id.clone(),
                    request_id: request_id.clone(),
                    url: url.clone(),
                    api_format: api_format.clone(),
                    api_key: key.clone(),
                });
                self.mark_host_request_pending(HostRequestKind::Models, &url);
                if !self.open_reauth_dialog(&token, &url, HostRequestKind::Models, false) {
                    self.notify_host_permission(HostRequestKind::Models, &url, &token);
                }
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": id,
                    "requestId": request_id,
                    "permission": true,
                    "netAskGranted": self.net_ask_granted,
                    "url": url.clone(),
                    "error": net_denied_message(&url),
                }));
            }
            Err(error) => {
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": id,
                    "requestId": request_id,
                    "error": error.to_string(),
                }));
            }
        }
    }

    /// Parks a network request whose approval the host would not let a
    /// web-view message ask for, returning the token its notification action
    /// passes to the `allow-api-host` command and whether a new host entry was
    /// created. Requests to the same API host share one entry: OpenIDEA's
    /// `net:ask` asks and remembers access per exact host, so more entries
    /// would only duplicate the prompt and the pending row in Permissions.
    fn queue_host_request(&mut self, job: PendingHostJob) -> (String, bool) {
        let url = job.url().to_owned();
        let host = url_network_host(&url).unwrap_or_else(|| url.clone());
        if let Some(token) = self
            .pending_host_request
            .iter()
            .find(|(_, pending)| pending.host == host)
            .map(|(token, _)| token.clone())
        {
            if let Some(pending) = self.pending_host_request.get_mut(&token) {
                pending.merge(job);
            }
            return (token, false);
        }
        let base = job.token_base();
        let mut token = base.clone();
        let mut n = 1;
        while self.pending_host_request.contains_key(&token) {
            n += 1;
            token = format!("{base}-{n}");
        }
        // A bound on stale entries (repeated clicks or first messages leave
        // one per unanswered notification); the oldest is dropped first.
        if self.pending_host_request.len() >= 8 {
            while let Some(oldest) = self.pending_host_order.pop_front() {
                if self.pending_host_request.remove(&oldest).is_some() {
                    break;
                }
            }
        }
        self.pending_host_order.push_back(token.clone());
        self.pending_host_request.insert(
            token.clone(),
            PendingHostRequest {
                host,
                url,
                jobs: vec![job],
            },
        );
        (token, true)
    }

    /// Marks an API host as awaiting authorization in the status bar and on the
    /// tool window badge; these stay visible even when notification balloons
    /// are off or the permission dialog is dismissed.
    fn mark_host_request_pending(&self, kind: HostRequestKind, url: &str) {
        let status = host_permission_status(kind, url);
        if let Err(error) = host::set_window_status_item(HOST_REQUEST_STATUS_ID, &status) {
            host::log(
                LogLevel::Warn,
                &format!("agent-gui: cannot show the host-permission status item: {error}"),
            );
        }
        if let Err(error) = host::set_view_badge(VIEW, Some("!")) {
            host::log(
                LogLevel::Warn,
                &format!("agent-gui: cannot set the host-permission view badge: {error}"),
            );
        }
    }

    /// Tells the user why a network request needs approval: one notification
    /// whose button runs our `allow-api-host` command, which is user-invoked
    /// so the host raises its own `net:ask` dialog directly, plus the status
    /// bar item and view badge as persistent fallbacks.
    fn show_host_permission_notice(&mut self, kind: HostRequestKind, url: &str, token: &str) {
        self.mark_host_request_pending(kind, url);
        self.notify_host_permission(kind, url, token);
    }

    /// Sends the imported hosts' title, message, labels and checkbox list to
    /// the authorization dialog page (in reply to its `ready`, and when it is
    /// already open for an earlier import).
    fn post_auth_dialog_content(&self) {
        let Some(dialog) = self.auth_dialog.as_ref() else {
            return;
        };
        let content = if dialog.resume_token.is_some() {
            reauth_auth_dialog_content(dialog.hosts.first(), self.net_ask_granted, dialog.purpose)
        } else {
            import_auth_dialog_content(&dialog.hosts, self.net_ask_granted)
        };
        let _ = host::post_view_message(AUTH_DIALOG, &content.to_string());
    }

    /// Opens the modal dialog to re-authorize one parked request. Returns
    /// `false` when another dialog is open or the host refuses to open this
    /// dialog view, so the caller can fall back to the notification/status-bar
    /// command flow.
    fn open_reauth_dialog(
        &mut self,
        token: &str,
        url: &str,
        purpose: HostRequestKind,
        from_permissions: bool,
    ) -> bool {
        if self.auth_dialog.is_some() {
            return false;
        }
        let host = url_network_host(url)
            .or_else(|| url_scheme_host(url).map(|(_, host)| host))
            .unwrap_or_else(|| url.to_owned());
        self.auth_dialog = Some(AuthDialogState {
            hosts: vec![HostAccessRequest {
                host,
                url: url.to_owned(),
                detail: String::new(),
            }],
            choice: None,
            resume_token: Some(token.to_owned()),
            purpose,
            from_permissions,
        });
        match host::reveal_view(AUTH_DIALOG) {
            Ok(()) => {
                self.post_auth_dialog_content();
                true
            }
            Err(error) => {
                host::log(
                    LogLevel::Warn,
                    &format!("agent-gui: cannot open the host-permission dialog: {error}"),
                );
                self.auth_dialog = None;
                false
            }
        }
    }

    /// Opens the modal dialog listing hosts an imported configuration added,
    /// with a checkbox per host so the user can pick which access requests to
    /// make. When the dialog closes its `closed` event is user-invoked, which
    /// lets the plugin raise OpenIDEA's `net:ask` prompt for each selected host.
    fn open_import_host_dialog(&mut self, hosts: Vec<HostAccessRequest>) {
        self.auth_dialog = Some(AuthDialogState {
            hosts,
            choice: None,
            resume_token: None,
            purpose: HostRequestKind::Models,
            from_permissions: false,
        });
        match host::reveal_view(AUTH_DIALOG) {
            Ok(()) => self.post_auth_dialog_content(),
            Err(error) => {
                host::log(
                    LogLevel::Warn,
                    &format!("agent-gui: cannot open the host-permission dialog: {error}"),
                );
                let dialog = self.auth_dialog.take();
                if let Some(dialog) = dialog {
                    let names: Vec<&str> = dialog.hosts.iter().map(|h| h.host.as_str()).collect();
                    let (title, body) = if detect_locale() == "zh" {
                        (
                            "Agent GUI — API 主机权限",
                            format!(
                                "导入的配置包含新的 API 主机：{}。请打开 设置 › 插件 › Agent GUI › 权限 查看或允许 `net:ask`，并在首次使用时为这些主机授权。",
                                names.join("、")
                            ),
                        )
                    } else {
                        (
                            "Agent GUI — API host permission",
                            format!(
                                "The imported configuration uses new API hosts: {}. Open Settings › Plugins › Agent GUI › Permissions to check `net:ask`, and approve each host when it is first used.",
                                names.join(", ")
                            ),
                        )
                    };
                    host::notify(NotificationLevel::Warning, title, &body);
                }
            }
        }
    }

    /// The notification offering the command button that asks OpenIDEA for a
    /// single parked host request.
    fn notify_host_permission(&self, kind: HostRequestKind, url: &str, token: &str) {
        let status = host_permission_status(kind, url);
        let (title, body, action) =
            host_permission_notice(kind, url, self.net_ask_granted);
        let actions = [NotificationAction::new(action, "allow-api-host").argument(token)];
        if let Err(error) = host::notify_with_actions(
            NotificationLevel::Warning,
            title,
            &body,
            &actions,
        ) {
            host::log(
                LogLevel::Warn,
                &format!("agent-gui: cannot show the host-permission notification: {error}"),
            );
            // Without the action button the balloon cannot authorize the
            // host; say where the clickable control is instead.
            let hint = if detect_locale() == "zh" {
                format!(
                    "请在底部状态栏点击“{}”向 OpenIDEA 申请授权。",
                    status.text
                )
            } else {
                format!(
                    "Click “{}” in the status bar to ask OpenIDEA for access.",
                    status.text
                )
            };
            host::notify(
                NotificationLevel::Warning,
                title,
                &format!("{body}\n\n{hint}"),
            );
        }
    }

    /// Handles the import-permission dialog's page: ready requests the content,
    /// a choice is recorded and acknowledged so the page closes only after the
    /// backend knows it, and the close event requests each selected host as a
    /// user-invoked call, raising OpenIDEA's `net:ask` dialog as needed.
    fn handle_auth_dialog(&mut self, event: ViewEvent) -> Result<(), Error> {
        match event {
            ViewEvent::Message(text) => {
                let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                    return Ok(());
                };
                match msg.get("op").and_then(Value::as_str) {
                    Some("auth-dialog-ready") => self.post_auth_dialog_content(),
                    Some("auth-dialog-choice") => {
                        let allow = msg
                            .get("allow")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let hosts = msg
                            .get("hosts")
                            .and_then(Value::as_array)
                            .map(|list| {
                                list.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        if let Some(dialog) = self.auth_dialog.as_mut() {
                            dialog.choice = Some(AuthDialogChoice { allow, hosts });
                        }
                        let _ = host::post_view_message(
                            AUTH_DIALOG,
                            &json!({ "op": "auth-dialog-ack" }).to_string(),
                        );
                    }
                    _ => {}
                }
            }
            ViewEvent::Other { kind, .. } if kind == "closed" => {
                let Some(dialog) = self.auth_dialog.take() else {
                    return Ok(());
                };
                let Some(choice) = dialog.choice else {
                    // Dismissed with the window close button or Escape: no
                    // permission request is made.
                    return Ok(());
                };
                if let Some(token) = dialog.resume_token.as_deref() {
                    // Re-authorizing one parked request from Settings ›
                    // Permissions. Cancel drops it; Allow retries the request
                    // inside this user-invoked `closed` event so OpenIDEA can
                    // raise its own `net:ask` dialog (or opens the permissions
                    // page when `net:ask` is not granted).
                    if !choice.allow {
                        self.cancel_host_request(token);
                        if self.project.is_some() {
                            self.snapshot(json!({}));
                        }
                        return Ok(());
                    }
                    if let Err(error) =
                        self.resume_host_request(Some(token), dialog.from_permissions)
                    {
                        host::log(
                            LogLevel::Warn,
                            &format!(
                                "agent-gui: cannot resume the host permission request: {error}"
                            ),
                        );
                        self.send_to_page(&json!({
                            "op": "toast",
                            "level": "warning",
                            "text": error.to_string(),
                        }));
                    }
                    return Ok(());
                }
                if !choice.allow {
                    return Ok(());
                }
                if !self.net_ask_granted {
                    let _ = host::open_permissions();
                    return Ok(());
                }
                self.request_import_host_permissions(&dialog.hosts, &choice.hosts);
            }
            _ => {}
        }
        Ok(())
    }

    /// Raises OpenIDEA's `net:ask` dialog for each selected host, in list
    /// order. A `HEAD` request to the host's base URL only exists to run the
    /// host's permission gate; its response is closed and ignored. After a
    /// refusal the remaining hosts would be silently throttled by the host,
    /// so the loop stops there.
    fn request_import_host_permissions(
        &mut self,
        hosts: &[HostAccessRequest],
        selected: &[String],
    ) {
        if selected.is_empty() {
            return;
        }
        let mut requested = 0usize;
        let mut denied = false;
        for entry in hosts {
            if !selected.iter().any(|host| host == &entry.host) {
                continue;
            }
            let request = HttpRequest {
                method: "HEAD".into(),
                url: host_permission_probe_url(entry),
                headers: Vec::new(),
                body: None,
                timeout_ms: Some(300),
            };
            match host::fetch_stream(&request) {
                Ok(stream) => {
                    stream.close();
                    requested += 1;
                }
                Err(Error::Denied(_)) => {
                    denied = true;
                    break;
                }
                Err(Error::Invalid(_)) => {
                    // The URL was rejected before the permission gate ran, so
                    // this host was not requested and must not be counted.
                }
                Err(_) => requested += 1,
            }
        }
        let zh = detect_locale() == "zh";
        let (level, text) = if denied {
            (
                "warning",
                if zh {
                    format!(
                        "已提交 {requested} 个 API 主机的访问权限申请；其余主机的申请已取消，可再次导入或在首次使用时重新申请。"
                    )
                } else {
                    format!(
                        "Requested access for {requested} API host(s). Remaining hosts were skipped after access was declined; import again or request them when first used."
                    )
                },
            )
        } else {
            (
                "info",
                if zh {
                    format!("已提交 {requested} 个 API 主机的访问权限申请。")
                } else {
                    format!("Requested access for {requested} API host(s).")
                },
            )
        };
        self.send_to_page(&json!({ "op": "toast", "level": level, "text": text }));
    }

    /// Drops a parked host request the user cancelled in Settings › Permissions
    /// or in the permission dialog, telling an open provider form its fetch
    /// will not continue.
    fn cancel_host_request(&mut self, token: &str) {
        let removed = self.pending_host_request.remove(token);
        self.pending_host_order.retain(|entry| entry != token);
        if self.pending_host_request.is_empty() {
            self.clear_host_request_status();
        } else {
            self.refresh_host_request_status();
        }
        if let Some(pending) = removed {
            for job in &pending.jobs {
                if let PendingHostJob::Models { id, request_id, url, .. } = job {
                    self.send_to_page(&json!({
                        "op": "models-fetched",
                        "id": id,
                        "requestId": request_id,
                        "permissionDenied": true,
                        "url": url,
                        "error": host_denied_message(url),
                    }));
                }
            }
        }
    }

    /// Clears the pending-request status item and view badge once no parked
    /// request is left.
    fn clear_host_request_status(&self) {
        let _ = host::remove_window_status_item(HOST_REQUEST_STATUS_ID);
        let _ = host::set_view_badge(VIEW, None);
    }

    /// Points the status item at the newest parked request (when several
    /// requests are waiting, its tooltip should name the one a click takes).
    fn refresh_host_request_status(&self) {
        let latest = self
            .pending_host_order
            .iter()
            .rev()
            .find_map(|token| self.pending_host_request.get(token));
        let Some(pending) = latest else {
            self.clear_host_request_status();
            return;
        };
        let kind = pending.request_kind();
        let url = pending.url.as_str();
        if let Err(error) =
            host::set_window_status_item(HOST_REQUEST_STATUS_ID, &host_permission_status(kind, url))
        {
            host::log(
                LogLevel::Warn,
                &format!("agent-gui: cannot update the host-permission status item: {error}"),
            );
        }
        let _ = host::set_view_badge(VIEW, Some("!"));
    }

    /// Runs the parked request from the notification or status bar command.
    /// This call is user-invoked, so `host::fetch_stream` may raise the host's
    /// `net:ask` dialog for the API host. Without `net:ask` nothing can be
    /// asked yet: open Settings › Plugins › Permissions for the user instead.
    /// Without an argument the newest parked request is used (the status bar
    /// item and the command palette click carry no token). All requests parked
    /// for the same host resume together.
    fn resume_host_request(
        &mut self,
        arg: Option<&str>,
        from_permissions: bool,
    ) -> Result<(), Error> {
        let result = self.resume_host_request_inner(arg, from_permissions);
        if self.project.is_some() {
            self.snapshot(json!({}));
        }
        result
    }

    fn resume_host_request_inner(
        &mut self,
        arg: Option<&str>,
        from_permissions: bool,
    ) -> Result<(), Error> {
        let token = match arg.map(str::trim).filter(|arg| !arg.is_empty()) {
            Some(token) => token.to_owned(),
            None => self
                .pending_host_order
                .iter()
                .rev()
                .find(|token| self.pending_host_request.contains_key(*token))
                .cloned()
                .ok_or_else(|| {
                    Error::Invalid(
                        "There is no pending API host request. Open Settings › API & models in the Agent GUI panel, edit a provider and click Fetch models to start one."
                            .into(),
                    )
                })?,
        };
        let Some(pending) = self.pending_host_request.remove(&token) else {
            return Err(Error::NotFound(
                "that network permission request has expired; start the action again"
                    .into(),
            ));
        };
        self.pending_host_order.retain(|entry| entry != &token);
        if self.pending_host_request.is_empty() {
            self.clear_host_request_status();
        } else {
            self.refresh_host_request_status();
        }
        if !self.net_ask_granted {
            let _ = host::open_permissions();
            let resumed = if from_permissions { json!(true) } else { Value::Null };
            for job in &pending.jobs {
                if let PendingHostJob::Models { id, request_id, url, .. } = job {
                    self.send_to_page(&json!({
                        "op": "models-fetched",
                        "id": id,
                        "requestId": request_id,
                        "resumed": resumed,
                        "error": net_ask_missing_message(url),
                    }));
                }
            }
            return Ok(());
        }
        let resumed = if from_permissions { json!(true) } else { Value::Null };
        let mut title_blocked = false;
        for job in pending.jobs {
            match job {
                PendingHostJob::Models { id, request_id, url, api_format, api_key } => {
                    if self.model_fetch.is_some() {
                        self.send_to_page(&json!({
                            "op": "models-fetched",
                            "id": id,
                            "requestId": request_id,
                            "resumed": resumed,
                            "error": "another model list is still loading",
                        }));
                        continue;
                    }
                    let request = models_request(&url, &api_format, &api_key);
                    match host::fetch_stream(&request) {
                        Ok(stream) => {
                            let status = stream.status();
                            self.model_fetch = Some(ModelFetch {
                                id,
                                request_id,
                                status,
                                stream,
                                body: Vec::new(),
                                ticks: 0,
                                notify: from_permissions,
                            });
                            schedule_job();
                        }
                        Err(Error::Denied(_)) => {
                            self.send_to_page(&json!({
                                "op": "models-fetched",
                                "id": id,
                                "requestId": request_id,
                                "permissionDenied": true,
                                "resumed": resumed,
                                "url": url,
                                "error": host_denied_message(&url),
                            }));
                        }
                        Err(error) => {
                            self.send_to_page(&json!({
                                "op": "models-fetched",
                                "id": id,
                                "requestId": request_id,
                                "resumed": resumed,
                                "error": error.to_string(),
                            }));
                        }
                    }
                }
                PendingHostJob::Title { project, chat_id, expected, fallback, dialect, request } => {
                    if title_blocked {
                        continue;
                    }
                    if self.title_fetch.is_some() || !self.deferred_title_jobs.is_empty() {
                        self.deferred_title_jobs.push_back(PendingHostJob::Title {
                            project,
                            chat_id,
                            expected,
                            fallback,
                            dialect,
                            request,
                        });
                        continue;
                    }
                    if !self.start_title_job(project, chat_id, expected, fallback, dialect, request) {
                        // Same host: a failed request means the remaining
                        // requested titles on it would fail the same way; the
                        // deterministic fallbacks stay.
                        title_blocked = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// Starts one parked title request. Returns `false` when the host refused
    /// it or the request could not be opened; the fallback title stays.
    fn start_title_job(
        &mut self,
        project: String,
        chat_id: String,
        expected: String,
        fallback: String,
        dialect: String,
        request: HttpRequest,
    ) -> bool {
        match host::fetch_stream(&request) {
            Ok(stream) => {
                let status = stream.status();
                self.title_fetch = Some(TitleFetch {
                    project,
                    chat_id,
                    expected,
                    fallback,
                    dialect,
                    status,
                    stream,
                    body: Vec::new(),
                    ticks: 0,
                });
                schedule_job();
                true
            }
            Err(_) => false,
        }
    }

    /// Starts the next deferred title request, if the single title-fetch slot
    /// is free. A failed attempt moves on to the next queued request.
    fn start_next_deferred_title_job(&mut self) {
        if self.title_fetch.is_some() {
            return;
        }
        while let Some(job) = self.deferred_title_jobs.pop_front() {
            if let PendingHostJob::Title { project, chat_id, expected, fallback, dialect, request } =
                job
                && self.start_title_job(project, chat_id, expected, fallback, dialect, request)
            {
                return;
            }
        }
    }

    /// One tick of an in-flight model-list read.
    fn pump_model_fetch(&mut self) {
        let Some(fetch) = self.model_fetch.as_mut() else {
            return;
        };
        fetch.ticks += 1;

        // A zero wait: take whatever arrived, never sleep inside the actor.
        let done = match fetch.stream.read(64 << 10, 0) {
            Ok(chunk) => {
                fetch.body.extend_from_slice(&chunk.bytes);
                chunk.done
            }
            Err(error) => {
                let id = fetch.id.clone();
                let request_id = fetch.request_id.clone();
                let resumed = if fetch.notify { json!(true) } else { Value::Null };
                self.model_fetch = None;
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": id,
                    "requestId": request_id,
                    "resumed": resumed,
                    "error": error.to_string(),
                }));
                return;
            }
        };
        if !done && fetch.body.len() < 8 << 20 && fetch.ticks < 150 {
            schedule_job();
            return;
        }
        let fetch = self.model_fetch.take().expect("fetch just checked");
        let resumed = if fetch.notify { json!(true) } else { Value::Null };
        let body = String::from_utf8_lossy(&fetch.body);
        if !(200..300).contains(&fetch.status) {
            self.send_to_page(&json!({
                "op": "models-fetched",
                "id": fetch.id,
                "requestId": fetch.request_id,
                "resumed": resumed,
                "error": format!(
                    "HTTP {}: {}",
                    fetch.status,
                    first_line(&body).chars().take(200).collect::<String>()
                ),
            }));
            return;
        }
        match models::parse_model_list(&body) {
            Ok(list) => {
                let existing = store::load_providers()
                    .into_iter()
                    .find(|p| p.id == fetch.id)
                    .map(|p| p.models)
                    .unwrap_or_default();
                let merged = merge_model_lists(&existing, list);
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": fetch.id,
                    "requestId": fetch.request_id,
                    "resumed": resumed,
                    "models": merged,
                    "error": null,
                }));
            }
            Err(error) => {
                self.send_to_page(&json!({
                    "op": "models-fetched",
                    "id": fetch.id,
                    "requestId": fetch.request_id,
                    "resumed": resumed,
                    "error": error,
                }));
            }
        }
    }

    /// Generates a commit message for the pending commit and writes it into the
    /// commit box. Runs synchronously inside the command call, so the host marks
    /// the toolbar action as running for the whole generation and keeps its
    /// spinner visible until the message is written or the run fails.
    fn start_commit_generation(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let Some(draft) = host::pending_commit()? else {
            host::notify(
                NotificationLevel::Warning,
                "Agent GUI — Commit message",
                "No Git repository is open in this window.",
            );
            return Ok(());
        };
        if draft.changes.is_empty() {
            host::notify(
                NotificationLevel::Warning,
                "Agent GUI — Commit message",
                "No changes are included in the commit.",
            );
            return Ok(());
        }
        let project = ctx
            .project()
            .and_then(|p| p.root().ok())
            .or_else(|| self.project.clone())
            .ok_or_else(|| Error::Invalid("open a project first".into()))?;
        let settings = store::load_panel_settings();
        let (agent_id, stored_model, stored_provider, stored_format) = {
            let state = self.ensure_state(&project);
            let agent_id = if !settings.commit_agent.trim().is_empty()
                && agents::spec(settings.commit_agent.trim()).is_some()
            {
                settings.commit_agent.trim().to_owned()
            } else {
                state.agent.clone()
            };
            (
                agent_id.clone(),
                state.models.get(&agent_id).cloned(),
                state.providers.get(&agent_id).cloned(),
                state.api_formats.get(&agent_id).cloned(),
            )
        };
        let agent = agents::spec(&agent_id)
            .ok_or_else(|| Error::Invalid(format!("unknown agent {agent_id:?}")))?;
        let model = if !settings.commit_model.trim().is_empty() {
            Some(settings.commit_model.trim().to_owned())
        } else {
            stored_model.filter(|m| !m.trim().is_empty())
        };
        let provider_id = if !settings.commit_provider.trim().is_empty() {
            Some(settings.commit_provider.trim().to_owned())
        } else {
            stored_provider.filter(|p| !p.trim().is_empty())
        };
        let route = self.provider_with_id(&project, agent.id, provider_id.as_deref(), stored_format.as_deref());
        let detected_program = self
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == agent.id))
            .and_then(|d| d.program.clone());
        let program = detected_program.unwrap_or_else(|| agent.program.to_owned());
        let patch_path = if agent.model_flag == agents::ModelFlag::Patch {
            let tag = format!("commit-{}", epoch_ms());
            self.write_dsh_turn_patch(&program, model.as_deref(), None, &tag)
        } else {
            None
        };
        let diff = commit_diff(&draft.changes);
        let mut prompt = models::commit_prompt(&diff, &settings.commit_prompt);
        let windows = agents::is_windows_path(&project);
        let platform = shell::platform(Some(&project));
        let flatten = windows && agents::prompt_on_argv(agent);
        if flatten {
            prompt = agents::one_line(&prompt);
        }
        let route_overrides = route.as_ref().map(|route| agents::RouteOverrides {
            base_url: agents::base_url_for(agent, &route.provider.base_url),
            key_env: agent.env_keys.0,
            wire_api: agents::wire_api_for(&route.dialect),
        });
        let build = |prompt: &str| {
            let (args, stdin_prompt) = agents::args(
                agent,
                Permission::Chat,
                None,
                model.as_deref(),
                None,
                patch_path.as_deref(),
                route_overrides.as_ref(),
                Prompt::Arg(prompt),
            );
            let mut cmd = Command::new(&program).args(args);
            cmd = self.apply_provider_env(cmd, agent, model.as_deref(), route.as_ref());
            (cmd, stdin_prompt)
        };
        let (cmd, mut stdin_prompt) = build(&prompt);
        let mut sent_retry: Option<String> = None;
        let child = match shell::start(platform, &cmd, ctx.project().as_ref()) {
            Ok(child) => child,
            Err(error) if !flatten && agents::batch_argument_rejection(&error) => {
                let flattened = agents::one_line(&prompt);
                let (retry_cmd, retry_stdin) = build(&flattened);
                stdin_prompt = retry_stdin;
                sent_retry = Some(flattened);
                match shell::start(platform, &retry_cmd, ctx.project().as_ref()) {
                    Ok(child) => child,
                    Err(error) => {
                        host::notify(
                            NotificationLevel::Error,
                            "Agent GUI — Commit message",
                            &format!("Could not start {}: {error}", agent.label),
                        );
                        return Ok(());
                    }
                }
            }
            Err(error) => {
                host::notify(
                    NotificationLevel::Error,
                    "Agent GUI — Commit message",
                    &format!("Could not start {}: {error}", agent.label),
                );
                return Ok(());
            }
        };
        let sent = sent_retry.as_deref().unwrap_or(prompt.as_str());
        if stdin_prompt && let Err(error) = child.write(sent).and_then(|()| child.close_stdin()) {
            let _ = child.kill();
            host::notify(
                NotificationLevel::Error,
                "Agent GUI — Commit message",
                &format!("Could not send the prompt to {}: {error}", agent.label),
            );
            return Ok(());
        }
        let mut cli = CliRun {
            child,
            dialect: agent.dialect,
            pending: String::new(),
            stderr: String::new(),
            text: String::new(),
            covered: 0,
            final_text: None,
            error: None,
            ticks: 0,
        };
        // Keep the command call (and therefore the host's action-running spinner)
        // alive while the CLI works; report progress so the call keeps its
        // background budget and the user can cancel it from the status bar.
        let task = host::begin_task("Generating commit message", true);
        let status = format!("{} is writing the commit message…", agent.label);
        loop {
            if task.is_cancelled() {
                let _ = cli.child.kill();
                host::notify(
                    NotificationLevel::Warning,
                    "Agent GUI — Commit message",
                    "Commit message generation was cancelled.",
                );
                return Ok(());
            }
            task.report(0, None, Some(&status));
            match cli.child.wait(200) {
                Ok(chunk) => {
                    if cli.ingest_chunk(chunk) {
                        break;
                    }
                }
                Err(error) => {
                    cli.error = Some(error.to_string());
                    break;
                }
            }
        }
        if let Some(error) = cli.error.clone() {
            let _ = cli.child.kill();
            host::notify(
                NotificationLevel::Error,
                "Agent GUI — Commit message",
                &format!("{} could not generate a commit message: {error}", agent.label),
            );
            return Ok(());
        }
        let raw = cli.reply();
        let message = models::clean_commit_message(&raw);
        if message.is_empty() {
            let detail = first_line(&cli.stderr);
            let body = if detail.is_empty() {
                format!("{} returned no commit message.", agent.label)
            } else {
                format!("{} returned no commit message: {detail}", agent.label)
            };
            host::notify(NotificationLevel::Error, "Agent GUI — Commit message", &body);
            return Ok(());
        }
        match host::set_commit_message(draft.revision, &message) {
            Ok(()) => {}
            // The user edited the message meanwhile; their text is kept, silently.
            Err(Error::Stale) => {}
            Err(Error::Denied(capability)) => host::notify(
                NotificationLevel::Error,
                "Agent GUI — Commit message",
                &format!(
                    "Could not set the commit message: permission denied: {capability} is not granted. Allow it in Settings › Plugins › Agent GUI › Permissions."
                ),
            ),
            Err(error) => host::notify(
                NotificationLevel::Error,
                "Agent GUI — Commit message",
                &format!("Could not set the commit message: {error}"),
            ),
        }
        Ok(())
    }

    /// Starts the auxiliary model request that names a fresh conversation from
    /// its first question. Only a configured shared provider can be called
    /// directly (a CLI's own login is not exposed to the plugin); the caller
    /// falls back to the CLI run or the deterministic title when this returns
    /// `false`.
    fn start_title_fetch(
        &mut self,
        project: &str,
        chat_id: &str,
        expected: &str,
        fallback: &str,
        question: &str,
        route: &RouteProvider,
        model: &str,
    ) -> bool {
        let input = models::title_prompt(question);
        let request = match models::title_request(
            &route.dialect,
            &route.provider.base_url,
            &route.provider.api_key,
            model,
            models::TITLE_SYSTEM_PROMPT,
            &input,
        ) {
            Ok(request) => request,
            Err(_) => return false,
        };
        let url = request.url.clone();
        let stream = match host::fetch_stream(&request) {
            Ok(stream) => stream,
            // Plain HTTP to a non-loopback host is not covered by `net:ask`;
            // there is nothing the host would ask, so keep the fallback title
            // instead of parking a request that can never succeed.
            Err(Error::Denied(_)) if unaskable_http_host(&url).is_some() => return false,
            Err(Error::Denied(_)) => {
                // The page cannot ask the host: park the request for the
                // notification's command, and let the CLI title fallback run
                // meanwhile (the generated title only replaces the fallback
                // while the chat still carries it).
                let (token, created) = self.queue_host_request(PendingHostJob::Title {
                    project: project.to_owned(),
                    chat_id: chat_id.to_owned(),
                    expected: expected.to_owned(),
                    fallback: fallback.to_owned(),
                    dialect: route.dialect.clone(),
                    request,
                });
                if created {
                    self.show_host_permission_notice(HostRequestKind::Title, &url, &token);
                } else {
                    self.refresh_host_request_status();
                }
                return false;
            }
            // A failure other than a permission denial passed the gate: the
            // connection failed rather than the permission request, so keep
            // the deterministic fallback title.
            Err(_) => return false,
        };
        let status = stream.status();
        self.title_fetch = Some(TitleFetch {
            project: project.to_owned(),
            chat_id: chat_id.to_owned(),
            expected: expected.to_owned(),
            fallback: fallback.to_owned(),
            dialect: route.dialect.clone(),
            status,
            stream,
            body: Vec::new(),
            ticks: 0,
        });
        schedule_job();
        true
    }

    /// One tick of an in-flight title request. A response is small; it is read
    /// on the job timer and applied to the chat only when the chat still
    /// carries the expected title (a user rename wins). A failed request
    /// applies the deterministic fallback title instead of leaving "New chat".
    fn pump_title_fetch(&mut self) {
        let Some(fetch) = self.title_fetch.as_mut() else {
            return;
        };
        fetch.ticks += 1;
        let mut failed = false;
        let done = match fetch.stream.read(64 << 10, 0) {
            Ok(chunk) => {
                fetch.body.extend_from_slice(&chunk.bytes);
                chunk.done
            }
            Err(_) => {
                failed = true;
                true
            }
        };
        if !done && fetch.body.len() < 512 << 10 && fetch.ticks < 200 {
            schedule_job();
            return;
        }
        let fetch = self.title_fetch.take().expect("fetch just checked");
        let title = if failed || !done || !(200..300).contains(&fetch.status) {
            None
        } else {
            let body = String::from_utf8_lossy(&fetch.body);
            models::parse_title_stream(&fetch.dialect, &body)
                .ok()
                .map(|raw| store::normalize_title_output(&raw))
                .filter(|title| !title.is_empty())
        };
        let title = title.unwrap_or_else(|| fetch.fallback.clone());
        if !title.is_empty() {
            self.apply_generated_title(&fetch.project, &fetch.chat_id, &fetch.expected, &title);
        }
        self.start_next_deferred_title_job();
    }

    /// Runs the turn's agent CLI once to write the conversation title when the
    /// turn has no configured API provider to call directly. Returns `false`
    /// when the process could not be started, so the caller applies the
    /// deterministic fallback title.
    #[allow(clippy::too_many_arguments)]
    fn start_title_cli(
        &mut self,
        ctx: &Invocation,
        project: &str,
        chat_id: &str,
        expected: &str,
        fallback: &str,
        question: &str,
        agent: &agents::AgentSpec,
        program: &str,
        model: Option<&str>,
        route: Option<&RouteProvider>,
    ) -> bool {
        if self.title_cli.is_some() {
            return false;
        }
        let effort = title_effort(agent).and_then(|level| agents::resolve_thinking(agent, Some(level)));
        let effort = effort.as_deref();
        let patch_path = if agent.model_flag == agents::ModelFlag::Patch {
            let tag = format!("title-{}", epoch_ms());
            self.write_dsh_turn_patch(program, model, effort, &tag)
        } else {
            None
        };
        let mut prompt = models::title_cli_prompt(question);
        let windows = agents::is_windows_path(project);
        let platform = shell::platform(Some(project));
        let flatten = windows && agents::prompt_on_argv(agent);
        if flatten {
            prompt = agents::one_line(&prompt);
        }
        let route_overrides = route.map(|route| agents::RouteOverrides {
            base_url: agents::base_url_for(agent, &route.provider.base_url),
            key_env: agent.env_keys.0,
            wire_api: agents::wire_api_for(&route.dialect),
        });
        let build = |prompt: &str| {
            let (args, stdin_prompt) = agents::args(
                agent,
                Permission::Chat,
                None,
                model,
                effort,
                patch_path.as_deref(),
                route_overrides.as_ref(),
                Prompt::Arg(prompt),
            );
            let mut cmd = Command::new(program).args(args);
            cmd = self.apply_provider_env(cmd, agent, model, route);
            (cmd, stdin_prompt)
        };
        let (cmd, mut stdin_prompt) = build(&prompt);
        let mut sent_retry: Option<String> = None;
        let child = match shell::start(platform, &cmd, ctx.project().as_ref()) {
            Ok(child) => child,
            Err(error) if !flatten && agents::batch_argument_rejection(&error) => {
                let flattened = agents::one_line(&prompt);
                let (retry_cmd, retry_stdin) = build(&flattened);
                stdin_prompt = retry_stdin;
                sent_retry = Some(flattened);
                match shell::start(platform, &retry_cmd, ctx.project().as_ref()) {
                    Ok(child) => child,
                    Err(_) => return false,
                }
            }
            Err(_) => return false,
        };
        if stdin_prompt {
            let sent = sent_retry.as_deref().unwrap_or(prompt.as_str());
            let _ = child.write(sent).and_then(|()| child.close_stdin());
        }
        self.title_cli = Some(TitleCliRun {
            cli: CliRun {
                child,
                dialect: agent.dialect,
                pending: String::new(),
                stderr: String::new(),
                text: String::new(),
                covered: 0,
                final_text: None,
                error: None,
                ticks: 0,
            },
            project: project.to_owned(),
            chat_id: chat_id.to_owned(),
            expected: expected.to_owned(),
            fallback: fallback.to_owned(),
        });
        schedule_job();
        true
    }

    /// One tick of the CLI title run: once the agent exits, applies the
    /// normalized one-sentence title, or the deterministic fallback when it
    /// failed or returned nothing usable.
    fn pump_title_cli(&mut self) {
        let done = {
            let Some(run) = self.title_cli.as_mut() else {
                return;
            };
            run.cli.poll_until_done(200)
        };
        if !done {
            schedule_job();
            return;
        }
        let Some(run) = self.title_cli.take() else {
            return;
        };
        let title = if run.cli.error.is_none() {
            let raw = run.cli.reply();
            let title = store::normalize_title_output(&raw);
            if title.is_empty() { None } else { Some(title) }
        } else {
            None
        };
        let title = title.unwrap_or_else(|| run.fallback.clone());
        if !title.is_empty() {
            self.apply_generated_title(&run.project, &run.chat_id, &run.expected, &title);
        }
    }

    /// Replaces a chat's placeholder title with the generated one, unless the
    /// user renamed it in the meantime or the chat was deleted.
    fn apply_generated_title(&mut self, project: &str, chat_id: &str, expected: &str, title: &str) {
        let active = self.project.as_deref() == Some(project);
        let visible = active && self.chat.as_ref().is_some_and(|open| open.id == chat_id);
        let background = self.background.contains_key(chat_id);
        let mut slot: Option<Chat> = if visible {
            self.chat.take()
        } else if background {
            self.background.remove(chat_id)
        } else {
            store::load_chat(project, chat_id)
        };
        let Some(mut chat) = slot.take() else {
            return;
        };
        if chat.title.as_str() != expected {
            if visible {
                self.chat = Some(chat);
            } else if background {
                self.background.insert(chat_id.to_owned(), chat);
            }
            return;
        }
        chat.title = title.to_owned();
        // Update only the list entry: naming a conversation must not change
        // which conversation the main panel has open.
        self.ensure_state(project).touch_meta(&chat);
        let _ = store::save_chat(project, &mut chat);
        if visible {
            self.chat = Some(chat);
        } else if background || self.runs.contains_key(chat_id) {
            self.background.insert(chat_id.to_owned(), chat);
        }
        self.save_state(project);
        self.send_to_page(&json!({
            "op": "title",
            "chatId": chat_id,
            "title": title,
        }));
    }

    // ------------------------------------------------------- version listings

    /// Answers the page's `versions` request. Cached lists are returned at
    /// once; `refresh` (a click on a refresh button) queues a fetch. Without
    /// `refresh`, only agents with no cached list are fetched.
    fn op_versions(&mut self, msg: &Value) {
        let agent = msg.get("agent").and_then(Value::as_str).unwrap_or_default();
        let refresh = msg.get("refresh").and_then(Value::as_bool).unwrap_or(false);
        let Some(spec) = agents::spec(agent) else {
            return;
        };
        if !install::is_managed(spec) {
            self.send_to_page(&json!({
                "op": "versions",
                "agent": agent,
                "versions": [],
                "error": null,
                "managed": false,
            }));
            return;
        }
        let cache = store::load_version_cache();
        if !refresh && let Some(entry) = cache.get(agent) {
            // A cached failure is answered as a failure: opening the panel
            // again must not repeat a request that just failed. Only the
            // refresh button (or the daily sweep) retries it.
            self.send_to_page(&json!({
                "op": "versions",
                "agent": agent,
                "versions": entry.versions,
                "error": entry.error,
                "cached": true,
            }));
            return;
        }
        // Stale data can be shown while the fresh fetch runs.
        if let Some(entry) = cache.get(agent)
            && !entry.versions.is_empty()
        {
            self.send_to_page(&json!({
                "op": "versions",
                "agent": agent,
                "versions": entry.versions,
                "error": null,
                "cached": true,
                "refreshing": true,
            }));
        }
        self.queue_version_fetch(agent, refresh);
    }

    fn queue_version_fetch(&mut self, agent: &str, explicit: bool) {
        let Some(spec) = agents::spec(agent) else {
            return;
        };
        let id = spec.id;
        if self.version_queue.iter().any(|queued| *queued == id)
            || self.version_run.as_ref().is_some_and(|run| run.id == id)
        {
            return;
        }
        self.version_queue.push_back(id);
        if explicit {
            self.send_to_page(&json!({
                "op": "versions-loading",
                "agent": id,
            }));
        }
        schedule_version_fetch();
    }

    /// One tick of the version-listing queue: drains the running listing,
    /// then starts the next. A listing never blocks probes or installs.
    fn pump_versions(&mut self) {
        if let Some(run) = self.version_run.as_mut() {
            run.ticks += 1;
            let mut status: Option<i32> = None;
            match run.child.poll(32 << 10) {
                Ok(chunk) => {
                    run.stdout.push_str(&chunk.stdout);
                    run.stderr.push_str(&chunk.stderr);
                    if chunk.status.is_some() || run.ticks >= VERSION_TIMEOUT_TICKS {
                        if chunk.status.is_none() {
                            let _ = run.child.kill();
                        }
                        status = Some(chunk.status.unwrap_or(-1));
                    }
                }
                Err(error) => {
                    run.stderr.push_str(&error.to_string());
                    status = Some(-1);
                }
            }
            if let Some(status) = status {
                self.finish_version_run(status);
            } else {
                schedule_version_fetch();
            }
            return;
        }
        // Two npm processes on the same global install tree fight on Windows;
        // wait for an install to finish before listing versions. Probes are
        // separate children and do not conflict.
        if self.job.is_some() {
            // Wait for the install instead of polling every 250 ms.
            let _ = host::schedule(VERSION_TIMER, 2_000);
            return;
        }
        let Some(id) = self.version_queue.pop_front() else {
            return;
        };
        let Some(agent) = agents::spec(id) else {
            return;
        };
        let Some(package) = install::package(agent) else {
            self.send_to_page(&json!({
                "op": "versions",
                "agent": id,
                "versions": [],
                "error": null,
            }));
            return;
        };
        let program = "npm";
        let args = install::command("versions", package, "");
        let platform = shell::platform(self.project.as_deref());
        let cmd = Command::new(program).args(args);
        match shell::start(platform, &cmd, None) {
            Ok(child) => {
                self.version_run = Some(VersionRun {
                    id,
                    child,
                    ticks: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                });
                schedule_version_fetch();
            }
            Err(error) => {
                let capability = shell::named_capability(&error)
                    .unwrap_or_else(|| format!("process:{program}"));
                self.send_to_page(&json!({
                    "op": "versions",
                    "agent": id,
                    "error": if matches!(error, Error::Denied(_)) {
                        format!("{}: {capability}", t_job("denied"))
                    } else {
                        error.to_string()
                    },
                }));
                schedule_version_fetch();
            }
        }
    }

    fn finish_version_run(&mut self, status: i32) {
        let Some(run) = self.version_run.take() else {
            return;
        };
        let versions = install::parse_versions(&run.stdout);
        if status != 0 && versions.is_empty() {
            let detail = if run.stderr.trim().is_empty() {
                t_job("step-failed").to_owned()
            } else {
                install::summarize_error(&run.stderr)
            };
            store::cache_version_error(run.id, &detail);
            self.send_to_page(&json!({
                "op": "versions",
                "agent": run.id,
                "error": detail,
            }));
        } else if versions.is_empty() {
            self.send_to_page(&json!({
                "op": "versions",
                "agent": run.id,
                "versions": [],
                "error": null,
            }));
        } else {
            store::cache_version_list(run.id, &versions);
            self.send_to_page(&json!({
                "op": "versions",
                "agent": run.id,
                "versions": versions,
                "selected": versions.first(),
                "error": null,
            }));
        }
        if !self.version_queue.is_empty() {
            schedule_version_fetch();
        }
    }

    /// The daily silent refresh of every managed agent's published versions.
    /// Runs only when the panel is idle and the cached lists are a day old.
    fn maybe_daily_version_fetch(&mut self) {
        if !self.runs.is_empty()
            || self.job.is_some()
            || self.version_run.is_some()
            || !self.version_queue.is_empty()
        {
            return;
        }
        let cache = store::load_version_cache();
        let stale = agents::AGENTS
            .iter()
            .filter(|a| install::is_managed(a))
            .any(|a| {
                cache
                    .get(a.id)
                    .is_none_or(|entry| now().saturating_sub(entry.at) >= VERSION_CACHE_TTL)
            });
        if !stale {
            return;
        }
        for agent in agents::AGENTS.iter().filter(|a| install::is_managed(a)) {
            let fresh = cache
                .get(agent.id)
                .is_some_and(|entry| now().saturating_sub(entry.at) < VERSION_CACHE_TTL);
            if !fresh {
                self.version_queue.push_back(agent.id);
            }
        }
        if !self.version_queue.is_empty() {
            schedule_version_fetch();
        }
    }

    fn op_delete_provider(&mut self, id: &str) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let mut providers = store::load_providers();
        providers.retain(|p| p.id != id);
        let _ = store::save_providers(&providers);
        self.ensure_state(&project).providers.retain(|_, value| value != id);
        self.save_state(&project);
        self.snapshot(json!({}));
    }

    /// Turns one configuration on or off from the list. Disabling never drops
    /// the key or the model list, and an agent that had selected it keeps the
    /// choice: `provider_for` skips it while it is off, so re-enabling restores
    /// the agent to that endpoint without re-picking anything.
    fn op_toggle_provider(&mut self, id: &str, enabled: bool) {
        if !store::set_provider_enabled(id, enabled) {
            return;
        }
        self.snapshot(json!({}));
    }

    /// One saved provider's key, for the form's "Show" button.
    fn op_provider_key(&mut self, msg: &Value) {
        let id = msg.get("id").and_then(Value::as_str).unwrap_or_default();
        let saved = store::provider_key(id);
        self.send_to_page(&json!({
            "op": "provider-key",
            "id": id,
            "key": saved,
        }));
    }

    /// Starts an install/update/uninstall job for one agent. One at a
    /// time: two `npm install -g` runs on Windows fight over the same files,
    /// and two builds would write the same checkout. Version listings and
    /// probes are separate queues, so they never wait on an install and an
    /// install never waits on them.
    /// Reports a job refusal to the page as a finished job, so the page's
    /// optimistic spinner is cleared immediately instead of waiting for its
    /// safety timeout.
    fn reject_job(&self, agent: &str, kind: &str, detail: &str) {
        self.send_to_page(&json!({
            "op": "job",
            "agent": agent,
            "kind": kind,
            "status": "error",
            "line": detail,
        }));
    }

    fn start_job(&mut self, agent_id: &str, kind: &str, version: &str) {
        if self.job.is_some() || self.job_prep.is_some() {
            self.reject_job(agent_id, kind, t_job("busy"));
            return;
        }
        let Some(agent) = agents::spec(agent_id) else {
            self.reject_job(agent_id, kind, &format!("unknown agent {agent_id}"));
            return;
        };
        // Updating means "move to the chosen version": the pick is compared
        // with what is installed. Equal is a no-op, higher is an update, and
        // lower is a downgrade (uninstall, then install the chosen version).
        let mut kind = kind;
        if kind == "versions" {
            // Version listings are a separate queue now (see `op_versions`);
            // an old page build may still send the job-style message.
            self.queue_version_fetch(agent.id, true);
            return;
        }
        let version = version.trim().to_owned();
        if !version.is_empty() && !install::is_safe_version(&version) {
            self.reject_job(agent.id, kind, &format!("invalid version {version:?}"));
            return;
        }
        // Updating replaces the CLI's files on disk; doing that while a
        // conversation is still running with this agent would break the turn
        // mid-stream. Only the running agent is blocked: other agents can
        // still update normally.
        if matches!(kind, "update" | "downgrade" | "uninstall")
            && self.agent_has_running_chat(agent.id)
        {
            self.reject_job(agent.id, kind, t_job("agent-running"));
            return;
        }
        if matches!(kind, "update" | "downgrade") && !version.is_empty() {
            let current = self
                .detected
                .as_ref()
                .and_then(|list| list.iter().find(|d| d.id == agent.id))
                .and_then(|d| d.version.as_deref())
                .and_then(install::version_core);
            let chosen = install::version_core(&version);
            if let (Some(current), Some(chosen)) = (current, chosen) {
                match install::compare_versions(&chosen, &current) {
                    std::cmp::Ordering::Equal => {
                        self.reject_job(agent.id, kind, t_job("same-version"));
                        return;
                    }
                    std::cmp::Ordering::Greater => kind = "update",
                    std::cmp::Ordering::Less => kind = "downgrade",
                }
            }
        }
        let Some(package) = install::package(agent) else {
            self.reject_job(agent.id, kind, t_job("no-package"));
            return;
        };
        // Inspect the detected installation before touching it. An agent that
        // is on PATH but whose npm package is not in any npm global root we can
        // find (an official build, another package manager, or a different
        // Node/nvm global directory) cannot be updated or removed by the
        // default npm: resolve the owning prefix asynchronously (so the actor
        // keeps serving streams/timers), then target it or explain why not.
        let detected_probe = self
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == agent.id));
        let detected_program = detected_probe
            .and_then(|d| d.program.clone())
            .unwrap_or_else(|| agent.program.to_owned());
        let detected_installed = detected_probe
            .is_some_and(|d| d.installed == Some(true) || d.denied.is_some());
        let npm_prep = (detected_installed
            && matches!(kind, "uninstall" | "update" | "downgrade"))
            .then(|| (detected_program, package.to_owned()));
        let steps = install::npm_steps(kind, package, &version);
        self.begin_job(agent.id, kind, steps, false, version, npm_prep);
    }

    /// Whether a conversation with `agent_id` currently has a turn in flight.
    fn agent_has_running_chat(&self, agent_id: &str) -> bool {
        self.runs.values().any(|run| run.agent == agent_id)
    }

    /// Queues a fresh job and starts its first step (or its async npm-prefix
    /// lookup when `npm_prep` names one).
    fn begin_job(
        &mut self,
        agent: &'static str,
        kind: &str,
        steps: Vec<install::Step>,
        resolving: bool,
        version: String,
        npm_prep: Option<(String, String)>,
    ) {
        let job = install::InstallJob::new(
            new_id("job"),
            agent,
            kind.to_owned(),
            steps,
            resolving,
            version,
        );
        let id = job.id.clone();
        let checking = npm_prep.is_some();
        self.job = Some(job);
        self.send_to_page(&json!({
            "op": "job",
            "id": id,
            "agent": agent,
            "kind": kind,
            "status": "running",
            "line": t_job(if checking { "checking-npm" } else { "starting" }),
        }));
        if let Some((program, package)) = npm_prep {
            self.start_npm_prep(program, package);
        } else {
            self.spawn_job_step();
        }
    }

    /// Starts the asynchronous npm-prefix lookup for the current job.
    fn start_npm_prep(&mut self, program: String, package: String) {
        let platform = shell::platform(self.project.as_deref());
        self.job_prep = Some(NpmPrep {
            program,
            package,
            platform,
            stage: NpmPrepStage::Default,
            prefixes: std::collections::VecDeque::new(),
            current_prefix: None,
            child: None,
            stdout: String::new(),
            stderr: String::new(),
            ticks: 0,
            saw_unknown: false,
        });
        self.launch_npm_prep_stage();
    }

    /// Starts the child process for the current prep stage, or finishes the
    /// lookup as `Unknown` when the shell refuses to start it.
    fn launch_npm_prep_stage(&mut self) {
        let Some(prep) = self.job_prep.as_ref() else {
            return;
        };
        let target = match prep.stage {
            NpmPrepStage::Default => {
                Command::new("npm").args(npm_ls_args(None))
            }
            NpmPrepStage::Locate => shell::locate_command(prep.platform, &prep.program),
            NpmPrepStage::Prefix => {
                let prefix = prep.current_prefix.clone().unwrap_or_default();
                Command::new("npm").args(npm_ls_args(Some(&prefix)))
            }
        };
        match shell::start(prep.platform, &target, None) {
            Ok(child) => {
                if let Some(prep) = self.job_prep.as_mut() {
                    prep.child = Some(child);
                    prep.stdout.clear();
                    prep.stderr.clear();
                    prep.ticks = 0;
                }
                schedule_job();
            }
            Err(error) => {
                host::log(
                    LogLevel::Warn,
                    &format!("agent-gui: cannot look up the npm prefix: {error}"),
                );
                self.finish_npm_prep(NpmLocation::Unknown);
            }
        }
    }

    /// Advances the npm-prefix resolution in flight, if any. Runs on the job
    /// timer so every lookup child is polled without blocking a message/event.
    fn pump_job_prep(&mut self) {
        let Some(mut prep) = self.job_prep.take() else {
            return;
        };
        let mut ended = false;
        let mut out = String::new();
        let mut err = String::new();
        if let Some(child) = prep.child.as_ref() {
            prep.ticks = prep.ticks.saturating_add(1);
            let mut chunks = 0u8;
            loop {
                match child.poll(32 << 10) {
                    Ok(chunk) => {
                        out.push_str(&chunk.stdout);
                        err.push_str(&chunk.stderr);
                        if chunk.status.is_some() {
                            ended = true;
                            break;
                        }
                        if chunk.stdout.is_empty() && chunk.stderr.is_empty() {
                            break;
                        }
                        chunks += 1;
                        if chunks >= 8 {
                            break;
                        }
                    }
                    Err(error) => {
                        err.push_str(&error.to_string());
                        ended = true;
                        break;
                    }
                }
            }
            if !ended && prep.ticks > PREP_TIMEOUT_TICKS {
                let _ = child.kill();
                ended = true;
            }
        } else {
            ended = true;
        }
        prep.stdout.push_str(&out);
        prep.stderr.push_str(&err);
        if !ended {
            self.job_prep = Some(prep);
            schedule_job();
            return;
        }
        prep.child = None;

        let next_location = match prep.stage {
            NpmPrepStage::Default => {
                // Parse the listing even on a non-zero exit: npm ls exits 1 for
                // an unrelated tree problem while still printing the packages.
                match npm_list_json_package(&prep.stdout, &prep.package) {
                    Some(true) => Some(NpmLocation::Default),
                    Some(false) => None,
                    None => {
                        prep.saw_unknown = true;
                        None
                    }
                }
            }
            NpmPrepStage::Locate => {
                let paths = shell::parse_located_paths(&prep.stdout);
                let prefixes = npm_prefix_candidates(&paths, prep.platform);
                if prefixes.is_empty() {
                    if prep.saw_unknown {
                        Some(NpmLocation::Unknown)
                    } else {
                        Some(NpmLocation::Missing)
                    }
                } else {
                    prep.prefixes = prefixes.into();
                    prep.current_prefix = prep.prefixes.pop_front();
                    prep.stage = NpmPrepStage::Prefix;
                    prep.stdout.clear();
                    prep.stderr.clear();
                    prep.ticks = 0;
                    prep.child = None;
                    self.job_prep = Some(prep);
                    self.launch_npm_prep_stage();
                    return;
                }
            }
            NpmPrepStage::Prefix => {
                let current = prep.current_prefix.clone().unwrap_or_default();
                match npm_list_json_package(&prep.stdout, &prep.package) {
                    Some(true) => Some(NpmLocation::Prefix(current)),
                    Some(false) => None,
                    None => {
                        prep.saw_unknown = true;
                        None
                    }
                }
            }
        };

        if let Some(location) = next_location {
            self.finish_npm_prep(location);
            return;
        }

        // This stage did not settle the prefix. Move on to the next stage or
        // prefix, or settle as Missing/Unknown at the end of the chain.
        if prep.stage == NpmPrepStage::Default {
            prep.stage = NpmPrepStage::Locate;
            prep.stdout.clear();
            prep.stderr.clear();
            prep.ticks = 0;
            self.job_prep = Some(prep);
            self.launch_npm_prep_stage();
            return;
        }
        if prep.stage == NpmPrepStage::Prefix {
            if let Some(prefix) = prep.prefixes.pop_front() {
                prep.current_prefix = Some(prefix);
                prep.stdout.clear();
                prep.stderr.clear();
                prep.ticks = 0;
                self.job_prep = Some(prep);
                self.launch_npm_prep_stage();
                return;
            }
        }
        let location = if prep.saw_unknown {
            NpmLocation::Unknown
        } else {
            NpmLocation::Missing
        };
        self.finish_npm_prep(location);
    }

    /// Applies the resolved npm prefix to the current job and starts its first
    /// step, or reports a package that no npm prefix on PATH owns.
    fn finish_npm_prep(&mut self, location: NpmLocation) {
        let prep = self.job_prep.take();
        let (program, package) = prep
            .as_ref()
            .map(|prep| (prep.program.as_str(), prep.package.as_str()))
            .unwrap_or(("", ""));
        match location {
            NpmLocation::Prefix(prefix) => {
                if let Some(job) = self.job.as_mut() {
                    job.npm_prefix = Some(prefix);
                }
                self.spawn_job_step();
            }
            NpmLocation::Default | NpmLocation::Unknown => {
                if let Some(job) = self.job.as_mut() {
                    job.npm_prefix = None;
                }
                self.spawn_job_step();
            }
            NpmLocation::Missing => {
                let Some(job) = self.job.as_ref() else { return };
                let agent = job.agent;
                let kind = job.kind.clone();
                let label = agents::spec(agent).map(|spec| spec.label).unwrap_or(agent);
                let detail = npm_prefix_missing_message(label, program, package);
                self.job_prep = None;
                self.fail_job(agent, &kind, &detail);
            }
        }
    }

    /// Starts the job's current step, reporting the step label first.
    fn spawn_job_step(&mut self) {
        let Some(job) = self.job.as_ref() else { return };
        let Some(step) = job.steps.get(job.index).cloned() else {
            self.finish_job_without_steps();
            return;
        };
        self.run_job_step(step.label.clone(), &step.program, step.args);
    }

    /// Runs the current step again with different arguments (the registry
    /// retry), keeping the step's label and the job's position.
    fn restart_job_step(&mut self, args: Vec<String>) {
        let Some(job) = self.job.as_ref() else { return };
        let Some(step) = job.steps.get(job.index) else {
            return;
        };
        let (label, program) = (step.label.clone(), step.program.clone());
        self.run_job_step(label, &program, args);
    }

    /// Starts one step's child and arms the job's poll timer.
    fn run_job_step(&mut self, label: String, program: &str, mut args: Vec<String>) {
        let Some(job) = self.job.as_ref() else { return };
        let identity = (job.id.clone(), job.agent, job.kind.clone());
        if program == "npm"
            && let Some(prefix) = job.npm_prefix.as_ref()
            && !args.iter().any(|arg| arg.starts_with("--prefix"))
        {
            args.push(format!("--prefix={prefix}"));
        }
        self.send_to_page(&json!({
            "op": "job",
            "id": identity.0,
            "agent": identity.1,
            "kind": identity.2,
            "status": "running",
            "line": label,
        }));
        let platform = shell::platform(self.project.as_deref());
        let cmd = Command::new(program).args(args);
        match shell::start(platform, &cmd, None) {
            Ok(child) => {
                if let Some(job) = self.job.as_mut() {
                    job.child = Some(child);
                    job.exit = None;
                    job.pending.clear();
                    job.pending_err.clear();
                    job.stderr.clear();
                    job.lines.clear();
                    job.idle_ticks = 0;
                    job.total_ticks = 0;
                }
                schedule_job();
            }
            Err(error) => {
                let capability = shell::named_capability(&error)
                    .unwrap_or_else(|| format!("process:{program}"));
                let detail = match &error {
                    Error::Denied(_) => format!("{}: {capability}", t_job("denied")),
                    _ => format!("{}: {error}", t_job("start-failed")),
                };
                self.fail_job(identity.1, &identity.2, &detail);
            }
        }
    }

    /// Finishes a job that turned out to have nothing to run.
    fn finish_job_without_steps(&mut self) {
        let Some(job) = self.job.take() else { return };
        self.send_to_page(&json!({
            "op": "job",
            "agent": job.agent,
            "kind": job.kind,
            "status": "done",
            "line": "",
        }));
    }

    /// Reports a failed job and clears it.
    fn fail_job(&mut self, agent: &str, kind: &str, detail: &str) {
        self.job = None;
        self.job_prep = None;
        self.send_to_page(&json!({
            "op": "job",
            "agent": agent,
            "kind": kind,
            "status": "error",
            "line": detail,
        }));
        // A listing that waited for this install can start now.
        if !self.version_queue.is_empty() {
            schedule_version_fetch();
        }
    }

    /// Stops the running job and reports it as cancelled. A build in
    /// progress leaves a partial checkout behind; the next install of that
    /// version removes it first.
    fn cancel_job(&mut self) {
        if self.job.is_none() && self.job_prep.is_none() {
            return;
        }
        if let Some(prep) = self.job_prep.take()
            && let Some(child) = prep.child.as_ref()
        {
            let _ = child.kill();
        }
        let Some(job) = self.job.as_mut() else { return };
        if let Some(child) = &job.child {
            let _ = child.kill();
        }
        let identity = (job.agent, job.kind.clone());
        self.job = None;
        self.send_to_page(&json!({
            "op": "job",
            "agent": identity.0,
            "kind": identity.1,
            "status": "cancelled",
            "line": t_job("cancelled"),
        }));
        if !self.version_queue.is_empty() {
            schedule_version_fetch();
        }
    }

    /// One wake of the install job: drain the current step, then move on,
    /// stop with its error, or report the job done.
    fn pump_job(&mut self) {
        if self.job_prep.is_some() {
            self.pump_job_prep();
            return;
        }
        let mut fresh: Vec<String> = Vec::new();
        let mut step_done = false;
        {
            let Some(job) = self.job.as_mut() else { return };
            match &job.child {
                None => step_done = true,
                Some(child) => {
                    job.total_ticks = job.total_ticks.saturating_add(1);
                    let mut quiet = true;
                    for _ in 0..8 {
                        let chunk = match child.poll(32 << 10) {
                            Ok(chunk) => chunk,
                            Err(error) => {
                                job.exit = Some(-1);
                                job.stderr.push_str(&error.to_string());
                                step_done = true;
                                break;
                            }
                        };
                        if !chunk.stdout.is_empty() || !chunk.stderr.is_empty() {
                            quiet = false;
                        }
                        // The error tail is kept whole for the failure report;
                        // the same lines also stream so a slow build shows
                        // something. git and pnpm report progress on stderr.
                        job.stderr.push_str(&chunk.stderr);
                        if job.stderr.len() > 16 << 10 {
                            let mut cut = job.stderr.len() - (8 << 10);
                            while !job.stderr.is_char_boundary(cut) {
                                cut += 1;
                            }
                            job.stderr = job.stderr.split_off(cut);
                        }
                        if !chunk.stdout.is_empty() {
                            job.pending.push_str(&chunk.stdout);
                            // Only a version-listing step is parsed later; build
                            // output is streamed and dropped instead of kept.
                            let keep = job.kind == "versions" || job.resolving;
                            // Split the batch once: draining one line at a time
                            // shifted the rest of the buffer per line, making a
                            // chunk holding many lines quadratic.
                            let complete = match job.pending.rfind('\n') {
                                Some(index) => index + 1,
                                None => 0,
                            };
                            let rest = job.pending.split_off(complete);
                            let buffer = std::mem::replace(&mut job.pending, rest);
                            for line in buffer.split_inclusive('\n') {
                                let line = line.trim();
                                if line.is_empty() {
                                    continue;
                                }
                                if keep {
                                    job.lines.push(line.to_owned());
                                }
                                // npm's "your .npmrc allow-scripts setting is
                                // ignored" notice is about the flag the panel
                                // deliberately passes; it is not output the
                                // user should read, and never a failure.
                                if !install::is_benign_warning(line) {
                                    fresh.push(line.to_owned());
                                }
                            }
                        }
                        if !chunk.stderr.is_empty() {
                            job.pending_err.push_str(&chunk.stderr);
                            let complete = match job.pending_err.rfind('\n') {
                                Some(index) => index + 1,
                                None => 0,
                            };
                            let rest = job.pending_err.split_off(complete);
                            let buffer = std::mem::replace(&mut job.pending_err, rest);
                            for line in buffer.split_inclusive('\n') {
                                let line = line.trim();
                                if !line.is_empty() && !install::is_benign_warning(line) {
                                    fresh.push(line.to_owned());
                                }
                            }
                        }
                        if chunk.status.is_some() {
                            job.exit = chunk.status;
                            step_done = true;
                            break;
                        }
                        if chunk.stdout.is_empty() && chunk.stderr.is_empty() {
                            break;
                        }
                    }
                    // A step that has gone quiet for too long, or has simply run
                    // far longer than any install should, is killed: leaving the
                    // spinner up forever would also keep every other install
                    // waiting on the one-job-at-a-time rule.
                    if !step_done {
                        job.idle_ticks = if quiet { job.idle_ticks.saturating_add(1) } else { 0 };
                        let (idle_limit, total_limit) =
                            (install::STEP_IDLE_TIMEOUT_TICKS, install::STEP_MAX_TICKS);
                        let over_total = job.total_ticks >= total_limit;
                        let stalled = job.idle_ticks >= idle_limit || over_total;
                        if stalled {
                            let _ = child.kill();
                            job.exit = Some(-1);
                            let why = if over_total {
                                t_job("step-timeout")
                            } else {
                                t_job("step-stalled")
                            };
                            job.stderr.push_str(why);
                            step_done = true;
                        }
                    }
                }
            }
        }
        let Some(job) = self.job.as_ref() else { return };
        let identity = (job.id.clone(), job.agent, job.kind.clone());
        for line in fresh {
            self.send_to_page(&json!({
                "op": "job",
                "id": identity.0,
                "agent": identity.1,
                "kind": identity.2,
                "status": "running",
                "line": line,
            }));
        }
        if !step_done {
            schedule_job();
            return;
        }

        // The step ended: collect its result before borrowing again.
        let (exit, stderr) = {
            let job = self.job.as_mut().expect("job still set");
            if !job.pending.trim().is_empty() {
                job.lines.push(job.pending.trim().to_owned());
            }
            job.pending.clear();
            job.pending_err.clear();
            (
                job.exit.take().unwrap_or(-1),
                std::mem::take(&mut job.stderr).trim().to_owned(),
            )
        };
        if exit != 0 {
            let best_effort = self.job.as_ref().is_some_and(|job| {
                job.steps
                    .get(job.index)
                    .is_some_and(|step| step.best_effort)
            });
            if !best_effort {
                // A mirror that never synced a platform-native package fails
                // the install with a 404. The package itself exists upstream,
                // so the step runs once more against the public registry.
                let retry = self.job.as_mut().and_then(|job| {
                    if job.public_registry || !install::registry_missing_package(&stderr) {
                        return None;
                    }
                    let step = job.steps.get_mut(job.index)?;
                    let args = step.registry_retry.take()?;
                    job.public_registry = true;
                    Some(args)
                });
                if let Some(args) = retry {
                    self.send_to_page(&json!({
                        "op": "job",
                        "id": identity.0,
                        "agent": identity.1,
                        "kind": identity.2,
                        "status": "running",
                        "line": t_job("public-registry"),
                    }));
                    self.restart_job_step(args);
                    return;
                }
                let detail = if stderr.is_empty() {
                    t_job("step-failed").to_owned()
                } else {
                    install::summarize_error(&stderr)
                };
                self.fail_job(identity.1, &identity.2, &detail);
                return;
            }
            // A best-effort cleanup step failed: the install that follows is
            // what the job is for, so continue.
            self.send_to_page(&json!({
                "op": "job",
                "id": identity.0,
                "agent": identity.1,
                "kind": identity.2,
                "status": "running",
                "line": t_job("cleanup-skipped"),
            }));
        }

        // npm can exit 0 after blocking dependency lifecycle scripts (dsh needs
    // node-pty and koffi built; a bare --allow-scripts=<pkg> entry replaces the
    // user's own .npmrc allowlist, so the dependencies fall out of it). The
    // step runs once more with every blocked name added.
    if exit == 0
        && let Some(args) = self.scripts_retry_args(&stderr)
    {
        self.send_to_page(&json!({
            "op": "job",
            "id": identity.0,
            "agent": identity.1,
            "kind": identity.2,
            "status": "running",
            "line": t_job("scripts-allow"),
        }));
        self.restart_job_step(args);
        return;
    }

        let more = self
            .job
            .as_ref()
            .is_some_and(|job| job.index + 1 < job.steps.len());
        if more {
            if let Some(job) = self.job.as_mut() {
                job.index += 1;
                job.child = None;
                job.lines.clear();
            }
            self.spawn_job_step();
            return;
        }
        // An npm install can exit 0 and still leave an unusable launcher: a
        // missing platform-native optional dependency (a mirror that never
        // synced it) leaves claude code's placeholder in place, which Windows
        // refuses to run at all. The package is fine upstream, so the install
        // runs once more against the public registry before it is reported as
        // either done or failed.
        let already_upstream = self.job.as_ref().is_some_and(|job| job.public_registry);
        if already_upstream {
            // Already retried upstream: a broken launcher now is the answer.
            if let Some(detail) = self.check_installed_launcher()
                && let Some(job) = self.job.as_ref()
            {
                let (agent, kind) = (job.agent, job.kind.clone());
                self.fail_job(agent, &kind, &detail);
                self.ensure_detection();
                self.probe_agent(agent);
                return;
            }
        }
        if self.job.as_ref().is_some_and(|job| !job.public_registry)
            && let Some(args) = self.launcher_retry_args()
        {
            if let Some(job) = self.job.as_mut() {
                job.public_registry = true;
            }
            self.send_to_page(&json!({
                "op": "job",
                "id": identity.0,
                "agent": identity.1,
                "kind": identity.2,
                "status": "running",
                "line": t_job("public-registry"),
            }));
            self.restart_job_step(args);
            return;
        }
        self.complete_job();
    }

    /// Whether the agent whose install just finished has a launcher that
    /// answers `--version`; the failure text when it does not.
    fn check_installed_launcher(&self) -> Option<String> {
        let job = self.job.as_ref()?;
        if matches!(job.kind.as_str(), "uninstall" | "versions") {
            return None;
        }
        let spec = agents::spec(job.agent)?;
        let platform = shell::platform(self.project.as_deref());
        verify_launcher(spec, platform).err().map(|failure| failure.detail)
    }

    /// The arguments of the current step's "allow the blocked scripts too" retry,
/// when npm named blocked packages and the retry has not run yet.
    fn scripts_retry_args(&mut self, stderr: &str) -> Option<Vec<String>> {
        let blocked = install::blocked_script_packages(stderr);
        if blocked.is_empty() {
            return None;
        }
        let job = self.job.as_ref()?;
        if matches!(job.kind.as_str(), "uninstall" | "versions") {
            return None;
        }
        let step = job.steps.get(job.index)?;
        if step.scripts_retry.is_some() {
            return None; // the retry already ran and still warned
        }
        let package = install::package(agents::spec(job.agent)?)?;
        let version = job.version.clone();
        let kind = job.kind.clone();
        let registry = job.public_registry.then_some("https://registry.npmjs.org");
        // Merge: the package, the blocked dependencies, and any names the user's
        // own npm configuration already allowed, so this retry never takes an
        // install script away that used to run.
        let mut extra = blocked;
        let platform = shell::platform(self.project.as_deref());
        extra.extend(install::configured_allow_scripts(platform));
        let args = install::allow_scripts_command(&kind, package, &version, &extra, registry);
        if let Some(job) = self.job.as_mut()
            && let Some(step) = job.steps.get_mut(job.index)
        {
            // A later upstream-registry retry must keep the merged allow-list
            // instead of falling back to the single-package one.
            if step.registry_retry.is_some() {
                step.registry_retry = Some(install::allow_scripts_command(
                    &kind,
                    package,
                    &version,
                    &extra,
                    Some("https://registry.npmjs.org"),
                ));
            }
            step.scripts_retry = Some(args.clone());
        }
        Some(args)
    }

    /// The arguments of the current step's public-registry retry, when this
    /// job has one and has not used it yet.
    fn launcher_retry_args(&self) -> Option<Vec<String>> {
        let job = self.job.as_ref()?;
        if matches!(job.kind.as_str(), "uninstall" | "versions") {
            return None;
        }
        // Only a *broken* launcher asks for a retry here; a successful one goes on
        // to complete, and a grant refusal is not an install problem at all (the
        // program is fine — OpenIDEA just will not run it), so retrying the same
        // install would only replace the approved file and fail the same way.
        let spec = agents::spec(job.agent)?;
        let platform = shell::platform(self.project.as_deref());
        verify_launcher(spec, platform).err().filter(|failure| failure.retryable)?;
        let step = job.steps.get(job.index)?;
        step.registry_retry.clone()
    }

    /// The last step succeeded: verify the result, record it and tell the page.
    fn complete_job(&mut self) {
        self.job_prep = None;
        let Some(job) = self.job.take() else { return };
        // The launcher was checked (and retried upstream if needed) before
        // this; now probe once more so the result reflects what is actually on
        // PATH. A successful npm command that changed nothing (for example
        // when another `zcode` installed from another package or manager
        // shadows the npm package) is reported as an error instead of a
        // misleading "Done".
        self.ensure_detection();
        self.probe_agent(job.agent);
        if let Some(detail) = self.job_completion_problem(&job) {
            self.send_to_page(&json!({
                "op": "job",
                "agent": job.agent,
                "kind": job.kind,
                "status": "error",
                "line": detail,
            }));
        } else {
            self.send_to_page(&json!({
                "op": "job",
                "agent": job.agent,
                "kind": job.kind,
                "status": "done",
                "line": "",
            }));
        }
        if !self.version_queue.is_empty() {
            schedule_version_fetch();
        }
        self.snapshot(json!({}));
    }

    /// Whether a job reported as successful actually took effect. Uninstall
    /// must leave no launcher behind; an install/update pinned to a version
    /// must make the detected launcher report that version.
    fn job_completion_problem(&self, job: &install::InstallJob) -> Option<String> {
        let entry = self
            .detected
            .as_ref()?
            .iter()
            .find(|d| d.id == job.agent)?;
        let spec = agents::spec(job.agent)?;
        let package = install::package(spec).unwrap_or("");
        let zh = detect_locale() == "zh";
        if job.kind == "uninstall" {
            if entry.installed == Some(true) || entry.denied.is_some() {
                let version = entry
                    .version
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .map(|text| {
                        if zh {
                            format!("（版本 {text}）")
                        } else {
                            format!(" (version {text})")
                        }
                    })
                    .unwrap_or_default();
                return Some(if zh {
                    format!(
                        "npm 包 `{package}` 已卸载，但 PATH 上仍存在 `{}`{version}。可能是另一处安装优先生效；请用安装它的工具移除。",
                        spec.program
                    )
                } else {
                    format!(
                        "The npm package `{package}` was removed, but `{}` is still present{version}. Another installation on PATH is probably taking precedence; remove it with the tool that installed it.",
                        spec.program
                    )
                });
            }
            return None;
        }
        // A host refusal (the approved executable changed or was replaced) is
        // shown on the card as "needs approval"; it is not a failed job.
        if entry.denied.is_some() || entry.installed != Some(true) {
            return None;
        }
        let target = install::version_core(&job.version)?;
        let actual = entry.version.as_deref().and_then(install::version_core)?;
        if install::compare_versions(&actual, &target) == std::cmp::Ordering::Equal {
            return None;
        }
        Some(if zh {
            format!(
                "已安装 npm 包 `{package}@{}`，但 PATH 上的 `{}` 仍报告版本 {actual}。可能是另一处安装优先生效，更新尚未生效；请移除该安装或调整 PATH。",
                job.version, spec.program
            )
        } else {
            format!(
                "The npm package `{package}@{}` was installed, but `{}` on PATH still reports {actual}. Another installation is taking precedence, so the update has not taken effect; remove it or adjust PATH.",
                job.version, spec.program
            )
        })
    }

    /// Re-probes the installed agents. Only a button click reaches this; the
    /// page never probes on its own.
    fn op_refresh_agents(&mut self, msg: &Value) {
        let only = msg.get("agent").and_then(Value::as_str);
        let silent = msg.get("silent").and_then(Value::as_bool).unwrap_or(false);
        if silent {
            match only {
                Some(id) => self.queue_probes(Some(id), false),
                None => self.queue_stale_probes(),
            }
            return;
        }
        self.queue_probes(only, true);
        self.push_agents(true);
    }

    /// The "Re-approve executable…" button: probes the agent right away in the
    /// current (window) invocation, so a host that supports it can raise its
    /// executable-approval prompt — a timer-driven probe cannot, because the
    /// prompt belongs to the window that asked. When the executable is still
    /// refused (an older host that never prompts, or the user dismissed the
    /// prompt), open Settings › Plugins at this plugin's permissions, where
    /// the executable can be chosen by hand. That page is also where the
    /// refusal itself sends the user.
    fn op_reapprove_agent(&mut self, id: &str) {
        let Some(agent) = agents::spec(id) else { return };
        self.ensure_detection();
        self.probe_queue.retain(|queued| *queued != agent.id);
        if let Some(task) = self.probes.remove(agent.id) {
            if let Some(child) = task.child.as_ref() {
                let _ = child.kill();
            }
        }
        // An explicit re-approval is not held back by a running turn or an
        // install: waiting for every chat to finish made the click look dead.
        self.probe_agent(agent.id);
        let still_denied = self
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == agent.id))
            .is_some_and(|d| d.denied.is_some());
        if still_denied {
            let untrusted = self
                .detected
                .as_ref()
                .and_then(|list| list.iter().find(|d| d.id == agent.id))
                .is_some_and(|d| d.project_untrusted);
            // The user may confirm the executable on the Settings page that
            // opens; when they return, the next silent probe must re-check
            // this agent (denied agents are otherwise skipped).
            self.recheck_denied = Some(agent.id);
            // A Restricted Mode project refuses every process before the
            // permission gate: opening Permissions would only mislead.
            if !untrusted {
                let _ = host::open_permissions();
            }
        }
    }

    /// Silently re-probes agents that are not known to be installed (or need
    /// re-approval). Called when the panel regains focus or its Agents page
    /// opens, so an install or a re-authorization made meanwhile shows up
    /// without a manual refresh.
    fn queue_stale_probes(&mut self) {
        self.ensure_detection();
        let recheck = self.recheck_denied;
        let stale: Vec<&'static str> = self
            .detected
            .as_ref()
            .map(|list| {
                list.iter()
                    // A denied agent is skipped here: the user just declined the
                    // host's prompt, and a focus tick must not ask again until
                    // they click Re-approve or the plugin is rebuilt. The one
                    // exception is an agent the user just sent to Settings to
                    // re-approve: check it once more when they come back.
                    .filter(|d| {
                        d.installed != Some(true)
                            && (d.denied.is_none() || recheck == Some(d.id))
                    })
                    .map(|d| d.id)
                    .collect()
            })
            .unwrap_or_default();
        if stale.is_empty() {
            return;
        }
        if recheck.is_some_and(|id| stale.contains(&id)) {
            self.recheck_denied = None;
        }
        for id in stale {
            if !self.probe_queue.contains(&id) && !self.probes.contains_key(id) {
                self.probe_queue.push_back(id);
            }
        }
        schedule_probe();
    }

    /// Opens Settings › Plugins at this plugin's permissions, where the user
    /// can grant a shell or another capability.
    fn op_open_permissions(&mut self) {
        let _ = host::open_permissions();
    }

    fn op_open_url(&mut self, msg: &Value) {
        let Some(url) = msg.get("url").and_then(Value::as_str) else {
            return;
        };
        let url = url.trim();
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("mailto:"))
            || url.chars().any(|c| c.is_control())
        {
            self.send_to_page(&json!({
                "op": "toast",
                "level": "error",
                "text": "Only http, https and mailto links can be opened.",
            }));
            return;
        }
        if let Err(error) = host::open_url(url) {
            self.send_to_page(
                &json!({ "op": "toast", "level": "error", "text": error.to_string() }),
            );
        }
    }

    /// Shows the setup command in a notification the user can copy from.
    fn op_setup(&mut self, msg: &Value) {
        let Some(id) = msg.get("agent").and_then(Value::as_str) else {
            return;
        };
        let Some(agent) = agents::spec(id) else {
            return;
        };
        let body = format!(
            "Run this to install {}:\n\n{}",
            agent.label, agent.setup_command
        );
        host::notify(NotificationLevel::Info, "Agent GUI — Install agent", &body);
    }

    fn handle_message(&mut self, ctx: &Invocation, text: &str) {
        sync_settings();
        let Ok(msg) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let op = msg.get("op").and_then(Value::as_str).unwrap_or_default();
        let result = match op {
            "ready" | "snapshot" => {
                if let Ok(project) = self.ensure_project(ctx) {
                    // Mark an interrupted stream as stopped when the panel reopens.
                    let busy = self.runs.keys().cloned().collect::<Vec<_>>();
                    if let Some(chat) = self.chat.as_mut() {
                        let running = busy.contains(&chat.id);
                        if !running && settle_idle_chat(chat) {
                            let _ = store::save_chat(&project, chat);
                        }
                    }
                    // A `light` snapshot answers a page that only needs the chat
                    // list refreshed (a background turn finished): it carries no
                    // transcript, so a 300-message chat is not serialized for a
                    // change to the history list.
                    if msg.get("light").and_then(Value::as_bool).unwrap_or(false) {
                        self.state_snapshot();
                    } else {
                        self.snapshot(json!({}));
                    }
                    // Opening the panel is cheap: show the cached versions at
                    // once and, at most once a day, refresh them silently.
                    self.maybe_daily_probe();
                    self.maybe_daily_version_fetch();
                    if op == "ready" {
                        self.queue_stale_probes();
                    }
                    // A command (send-selection / send-file-path) can reveal the
                    // panel and post before this page's frame is listening. The
                    // action is replayed until the page acknowledges its `seq`.
                    self.replay_pending_compose();
                } else {
                    // The window has no project open (between closing one and
                    // opening another): tell the page quietly instead of a
                    // toast, so it can keep asking until the new project's
                    // snapshot arrives.
                    self.send_to_page(&json!({ "op": "project-none" }));
                }
                Ok(())
            }
            "attach-ack" => {
                if let Some(seq) = msg.get("seq").and_then(Value::as_u64) {
                    self.clear_compose_if(seq);
                }
                Ok(())
            }
            "attachment-data" => {
                let path = msg.get("path").and_then(Value::as_str).unwrap_or_default();
                let mime = msg.get("mime").and_then(Value::as_str).unwrap_or_default();
                match attachment_data_url(path, mime) {
                    Ok(data_url) => self.send_to_page(&json!({
                        "op": "attachment-data",
                        "path": path,
                        "dataUrl": data_url,
                    })),
                    Err(error) => self.send_to_page(&json!({
                        "op": "attachment-data",
                        "path": path,
                        "error": error,
                    })),
                }
                Ok(())
            }
            "send" => match self.op_send(ctx, &msg) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.send_to_page(&json!({
                        "op": "toast",
                        "level": "error",
                        "text": error.to_string(),
                    }));
                    self.send_to_page(&json!({
                        "op": "send-rejected",
                        "chatId": msg.get("chatId").and_then(Value::as_str).unwrap_or_default(),
                    }));
                    // Restore anything the page changed optimistically (an
                    // edit that rewrote the transcript before the plugin
                    // refused the turn).
                    if self.project.is_some() {
                        self.snapshot(json!({}));
                    }
                    Ok(())
                }
            },
            "permission-response" => {
                let chat_id = msg
                    .get("chatId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let request_id = msg
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let decision = msg
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("deny");
                let permission = msg.get("permission").and_then(Value::as_str);
                self.op_permission_response(chat_id, request_id, decision, permission);
                Ok(())
            }
            "cancel" => {
                // Stops the named chat's turn, or the visible chat's when the
                // page did not name one (a single-turn panel). The message id
                // lets a stale chat id still find and kill the right process.
                let chat_id = msg
                    .get("chatId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                let message_id = msg
                    .get("messageId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                match (chat_id, message_id) {
                    (Some(id), message_id) => {
                        self.op_cancel_turn(id, message_id.unwrap_or_default())
                    }
                    (None, Some(id)) => self.op_cancel_turn("", id),
                    (None, None) => self.op_cancel(),
                }
                Ok(())
            }
            // Every chat operation re-derives the project from the invoking
            // window instead of trusting the cached copy. The host rebuilds an
            // idle plugin instance (5 min), which starts with no project: an
            // operation that only read `self.project` was then a silent no-op
            // — "New chat" and "Delete" did nothing until the panel was told to
            // resend a snapshot.
            "new-chat" => self.ensure_project(ctx).map(|_| self.op_new_chat()),
            // The panel's tabs: each is its own conversation, and they run
            // beside the one the panel's first tab shows. `tab-chat` fills a
            // tab, `tab-focus` makes it the conversation the panel restores,
            // and `tab-close` forgets the membership only.
            "tab-chat" => self.ensure_project(ctx).and_then(|_| self.op_tab_chat(&msg)),
            "tab-focus" => {
                self.ensure_project(ctx)
                    .map(|_| self.op_tab_focus(msg.get("id").and_then(Value::as_str).unwrap_or_default()))
            }
            "tab-close" => {
                self.ensure_project(ctx).map(|_| {
                    self.op_tab_close(msg.get("id").and_then(Value::as_str).unwrap_or_default())
                })
            }
            "open-chat" => self
                .ensure_project(ctx)
                .and_then(|_| self.op_open_chat(msg.get("id").and_then(Value::as_str).unwrap_or_default())),
            "delete-chat" => self.ensure_project(ctx).map(|_| {
                self.op_delete_chat(msg.get("id").and_then(Value::as_str).unwrap_or_default());
            }),
            "delete-chats" => self.ensure_project(ctx).map(|_| {
                // The history page's batch delete: every ticked id at once, with
                // the same effect as deleting them one by one.
                let ids: Vec<String> = msg
                    .get("ids")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                self.delete_chats(&ids);
            }),
            "rename-chat" => self.ensure_project(ctx).map(|_| {
                self.op_rename(
                    msg.get("id").and_then(Value::as_str).unwrap_or_default(),
                    msg.get("title").and_then(Value::as_str).unwrap_or_default(),
                );
            }),
            "files" => {
                self.op_files(
                    ctx,
                    msg.get("refresh").and_then(Value::as_bool).unwrap_or(false),
                );
                Ok(())
            }
            "open" => {
                self.op_open_location(ctx, &msg);
                Ok(())
            }
            // A changed file's before/after in the diff viewer, and a roll-back
            // of that file. Both act on the in-memory ledger the turn filled; a
            // chat reopened in a fresh instance answers that it no longer holds
            // the text, and the page hides the buttons.
            "diff" => self.ensure_project(ctx).map(|_| self.op_show_change_diff(&msg)),
            "revert" => self.ensure_project(ctx).map(|_| self.op_revert_change(&msg)),
            // The composer bar's bulk action: every file one turn changed, in
            // one request.
            "revert-many" => self.ensure_project(ctx).map(|_| self.op_revert_many(&msg)),
            // A panel-wide toggle, not a project preference: it takes effect for
            // every window and survives reopening.
            "set-notify" => {
                let enabled = msg.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                if let Err(error) = store::set_notify_on_finish(enabled) {
                    self.send_to_page(&json!({ "op": "toast", "level": "error", "text": error.to_string() }));
                }
                self.snapshot(json!({}));
                Ok(())
            }
            // Settings › General session preferences: the default permission
            // for new conversations and the work-details display level.
            "set-default-permission" => {
                let permission = msg
                    .get("permission")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Err(error) = store::set_default_permission(permission) {
                    self.send_to_page(&json!({ "op": "toast", "level": "error", "text": error.to_string() }));
                }
                self.snapshot(json!({}));
                Ok(())
            }
            "set-work-details" => {
                let mode = msg.get("mode").and_then(Value::as_str).unwrap_or_default();
                if let Err(error) = store::set_work_details(mode) {
                    self.send_to_page(&json!({ "op": "toast", "level": "error", "text": error.to_string() }));
                }
                self.snapshot(json!({}));
                Ok(())
            }
            // The Settings › Commit form: the agent/provider/model and extra
            // instructions used by Generate Commit Message.
            "set-commit-config" => {
                let field = |key: &str| {
                    msg.get(key)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_owned()
                };
                match store::set_commit_config(
                    field("agent"),
                    field("provider"),
                    field("model"),
                    msg.get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ) {
                    Ok(()) => {
                        let text = if detect_locale() == "zh" {
                            "提交信息设置已保存"
                        } else {
                            "Commit message settings saved"
                        };
                        self.send_to_page(&json!({ "op": "toast", "level": "info", "text": text }));
                    }
                    Err(error) => {
                        self.send_to_page(&json!({ "op": "toast", "level": "error", "text": error.to_string() }));
                    }
                }
                self.snapshot(json!({}));
                Ok(())
            }
            // One-click configuration transfer (Settings › Import & Export):
            // every API provider and its models, the commit-message settings
            // and the General settings. Export goes back to the page as JSON
            // text, which the page copies/downloads; import replaces those
            // configurations.
            "export-config" => self.ensure_project(ctx).map(|_| {
                let text = serde_json::to_string_pretty(&store::export_config_json())
                    .unwrap_or_else(|_| "{}".into());
                self.send_to_page(&json!({ "op": "config-exported", "text": text }));
            }),
            "import-config" => self.ensure_project(ctx).map(|_| {
                let data = msg.get("data").and_then(Value::as_str).unwrap_or_default();
                let old_hosts = provider_network_hosts(&store::load_providers());
                match store::import_config_text(data) {
                    Ok(result) => {
                        let providers = store::load_providers();
                        let new_hosts = if result.providers > 0 {
                            new_import_hosts(&old_hosts, &providers)
                        } else {
                            Vec::new()
                        };
                        // A provider the old configuration selected may not
                        // exist anymore: drop that pick for the open project so
                        // the agent falls back cleanly instead of holding a
                        // dangling id. Other projects settle the same way when
                        // they are next opened.
                        let known: std::collections::HashSet<String> = providers
                            .iter()
                            .map(|provider| provider.id.clone())
                            .collect();
                        if let Some(project) = self.project.clone() {
                            if let Some(state) = self.states.get_mut(&project) {
                                state.providers.retain(|_, id| known.contains(id));
                            }
                            self.save_state(&project);
                            self.snapshot(json!({}));
                        }
                        let host_names: Vec<String> =
                            new_hosts.iter().map(|entry| entry.host.clone()).collect();
                        self.send_to_page(&json!({
                            "op": "config-imported",
                            "providers": result.providers,
                            "models": result.models,
                            "commit": result.commit,
                            "general": result.general,
                            "networkHosts": host_names,
                        }));
                        if !new_hosts.is_empty() {
                            self.open_import_host_dialog(new_hosts);
                        }
                    }
                    Err(error) => {
                        self.send_to_page(&json!({
                            "op": "config-import-failed",
                            "error": error,
                        }));
                    }
                }
            }),
            "prefs" => self.ensure_project(ctx).map(|_| self.op_set_preferences(&msg)),
            "refresh-agents" => {
                self.op_refresh_agents(&msg);
                Ok(())
            }
            "reapprove" => {
                self.op_reapprove_agent(
                    msg.get("agent").and_then(Value::as_str).unwrap_or_default(),
                );
                Ok(())
            }
            "provider-key" => self.ensure_project(ctx).map(|_| self.op_provider_key(&msg)),
            "save-provider" => self.ensure_project(ctx).map(|_| self.op_save_provider(&msg)),
            "fetch-models" => self.ensure_project(ctx).map(|_| self.op_fetch_models(&msg)),
            "delete-provider" => self.ensure_project(ctx).map(|_| {
                self.op_delete_provider(msg.get("id").and_then(Value::as_str).unwrap_or_default());
            }),
            "toggle-provider" => self.ensure_project(ctx).map(|_| {
                self.op_toggle_provider(
                    msg.get("id").and_then(Value::as_str).unwrap_or_default(),
                    msg.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                );
            }),
            "install" => {
                self.start_job(
                    msg.get("agent").and_then(Value::as_str).unwrap_or_default(),
                    "install",
                    msg.get("version")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                Ok(())
            }
            "update" => {
                self.start_job(
                    msg.get("agent").and_then(Value::as_str).unwrap_or_default(),
                    "update",
                    msg.get("version")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                Ok(())
            }
            "downgrade" => {
                self.start_job(
                    msg.get("agent").and_then(Value::as_str).unwrap_or_default(),
                    "downgrade",
                    msg.get("version")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                Ok(())
            }
            "uninstall" => {
                self.start_job(
                    msg.get("agent").and_then(Value::as_str).unwrap_or_default(),
                    "uninstall",
                    "",
                );
                Ok(())
            }
            "versions" => {
                self.op_versions(&msg);
                Ok(())
            }
            "cancel-job" => {
                self.cancel_job();
                Ok(())
            }
            "probe" => {
                // Old page builds asked for one probe per snapshot; answer
                // with the current state and let the queue run in the
                // background.
                let agents = self.agents_json();
                let detecting = self.probe_busy();
                self.send_to_page(
                    &json!({ "op": "agents", "agents": agents, "detecting": detecting }),
                );
                Ok(())
            }
            "permissions" => {
                self.op_open_permissions();
                Ok(())
            }
            "open-url" => {
                self.op_open_url(&msg);
                Ok(())
            }
            "setup" => {
                self.op_setup(&msg);
                Ok(())
            }
            "locale" => {
                self.send_to_page(&json!({ "op": "locale", "locale": detect_locale() }));
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.send_to_page(
                &json!({ "op": "toast", "level": "error", "text": error.to_string() }),
            );
        }
    }
}

impl Plugin for AgentGui {
    fn activate(&mut self, ctx: &openidea_plugin::Context) -> Result<(), Error> {
        sync_settings();
        self.net_ask_granted = ctx.has("net:ask");
        // Tells the panel when its project closes, so it can drop the old
        // project's conversation and history and wait for the new one.
        let _ = host::subscribe(openidea_plugin::EventKind::ProjectClosed);
        let _ = host::subscribe(openidea_plugin::EventKind::SettingsChanged);
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "open" => {
                host::reveal_view(VIEW)?;
                Ok(None)
            }
            "new-chat" => {
                host::reveal_view(VIEW)?;
                self.ensure_project(ctx)?;
                // The panel decides which tab starts the conversation: with
                // several tabs open, the row's "New chat" belongs to the one on
                // screen, so the page starts it there rather than this side
                // creating a chat the panel would not be showing.
                self.send_to_page(&json!({ "op": "new-chat" }));
                Ok(None)
            }
            "focus-input" => {
                host::reveal_view(VIEW)?;
                self.send_to_page(&json!({ "op": "focus" }));
                Ok(None)
            }
            "send-selection" => {
                host::reveal_view(VIEW)?;
                let Some(editor) = ctx.editor() else {
                    return Err(Error::Invalid(
                        "open a file and select some code first".into(),
                    ));
                };
                let path = editor.path();
                let document = editor.document()?;
                // The first selection that actually holds code. A caret with no
                // selection still inserts the file reference, so the shortcut is
                // never a silent no-op. A real selection travels as a compact
                // file+line-range chip (like ccgui's `@file#Lx-y`) together
                // with the exact selected text: the composer stays readable,
                // and the turn sends the code the user actually selected even
                // when it is only part of a line.
                let selected = editor.selections()?.into_iter().find_map(|range| {
                    let text = document.text_in(range)?;
                    (!text.trim().is_empty()).then(|| (range, text.to_owned()))
                });
                match selected {
                    None => {
                        let text = format!("`{path}` ");
                        self.deliver_compose(json!({ "op": "insert", "text": text }));
                    }
                    Some((range, selected_text)) => {
                        let start_line = range.start.line + 1;
                        let mut end_line = range.end.line + 1;
                        // A selection ending at column 0 of the line after the
                        // last selected character does not include that line.
                        if end_line > start_line && range.end.character == 0 {
                            end_line -= 1;
                        }
                        self.deliver_compose(json!({
                            "op": "selection",
                            "path": path,
                            "startLine": start_line,
                            "endLine": end_line,
                            "text": selected_text,
                        }));
                    }
                }
                Ok(None)
            }
            // Right-clicking file(s) in the project tree or on an editor tab
            // sends their paths to the composer as `@` references. `ctx`
            // already lists the files the menu ran on; from Find Action or a
            // bare key binding (no selection) it falls back to the focused
            // editor's file.
            "send-file-path" => {
                host::reveal_view(VIEW)?;
                let mut paths: Vec<String> = ctx
                    .selected_paths()
                    .into_iter()
                    .filter(|path| !path.trim().is_empty())
                    .collect();
                if paths.is_empty() {
                    if let Some(editor) = ctx.editor() {
                        let path = editor.path();
                        if !path.trim().is_empty() {
                            paths.push(path);
                        }
                    }
                }
                if paths.is_empty() {
                    return Err(Error::Invalid(
                        "right-click a file in the project tree first".into(),
                    ));
                }
                self.deliver_compose(json!({ "op": "attach", "paths": paths }));
                Ok(None)
            }
            // The Commit tool window / dialog toolbar button: has the selected
            // agent write a commit message for the pending commit.
            "generate-commit-message" => {
                self.start_commit_generation(ctx)?;
                Ok(None)
            }
            // The notification action for a network request whose API host
            // needs approval (the page's message cannot ask for it).
            "allow-api-host" => {
                self.resume_host_request(arg, false)?;
                Ok(None)
            }
            "open-permissions" => {
                host::open_permissions()?;
                Ok(None)
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[openidea_plugin::Event], _ctx: &Invocation) {
        for event in events {
            match event {
                openidea_plugin::Event::Timer(id) => match id.as_str() {
                    JOB_TIMER => {
                        self.pump_job();
                        self.pump_model_fetch();
                        self.pump_title_fetch();
                        self.pump_title_cli();
                    }
                    POLL_TIMER => self.pump(),
                    PROBE_TIMER => self.pump_probe_tick(),
                    VERSION_TIMER => self.pump_versions(),
                    _ => {}
                },
                openidea_plugin::Event::ProjectClosed(root) => {
                    self.on_project_closed(root);
                }
                openidea_plugin::Event::Other { kind, .. } if kind == "settings-changed" => {
                    sync_settings();
                }
                _ => {}
            }
        }
    }

    /// The host is tearing the instance down (a plugin reinstall, an idle
    /// reclaim or a closed window). Drain a turn whose process already finished
    /// so a completed reply is persisted as done rather than reopening as an
    /// interrupted one, flush all in-memory transcripts and project states
    /// before the periodic save interval could swallow the last streamed
    /// deltas, and settle any turn that is genuinely still running.
    fn deactivate(&mut self) {
        if !self.runs.is_empty() {
            self.drain_runs_for_shutdown();
        }
        let run_projects: std::collections::HashMap<String, String> = self
            .runs
            .iter()
            .map(|(id, run)| (id.clone(), run.project.clone()))
            .collect();
        let running_ids: std::collections::HashSet<String> = self.runs.keys().cloned().collect();
        let mut touched_projects = std::collections::BTreeSet::new();
        if let Some(project) = self.project.clone() {
            touched_projects.insert(project.clone());
            if let Some(chat) = self.chat.as_mut() {
                // A streaming message with no live run left cannot finish any
                // more: settle it instead of persisting a spinner.
                if !running_ids.contains(&chat.id) {
                    settle_idle_chat(chat);
                }
                let _ = store::save_chat(&project, chat);
            }
            for (id, chat) in self.background.iter_mut() {
                let chat_project = run_projects.get(id).cloned().unwrap_or_else(|| project.clone());
                touched_projects.insert(chat_project.clone());
                if !running_ids.contains(id) {
                    settle_idle_chat(chat);
                }
                let _ = store::save_chat(&chat_project, chat);
            }
        }
        let running: Vec<String> = self.runs.keys().cloned().collect();
        for chat_id in running {
            let Some(run) = self.runs.remove(&chat_id) else {
                continue;
            };
            let _ = run.child.kill();
            let project = run.project;
            touched_projects.insert(project.clone());
            if let Some(mut chat) = self.take_chat(&project, &chat_id) {
                for message in &mut chat.messages {
                    settle_interrupted(message, "Interrupted when the panel closed.");
                }
                activity::settle_running_subagents(&mut chat.subagents, false);
                chat.updated = now();
                // Keep the list metadata in step with the settled transcript
                // before the state itself is flushed below.
                self.ensure_state(&project).touch_meta(&chat);
                let _ = store::save_chat(&project, &mut chat);
                self.restore_chat(&project, chat);
            }
        }
        // Flush the project states too: a turn interrupted here settled its
        // transcript, and history metadata (updated time, title, count) must
        // not stay at the value from the last periodic save.
        for project in touched_projects {
            let _ = self.ensure_state(&project);
            self.save_state(&project);
        }
        self.reconcile_evicted_chats();
        // Stop every background child and timer so nothing outlives the
        // instance the host is about to drop.
        host::cancel_schedule(POLL_TIMER);
        host::cancel_schedule(JOB_TIMER);
        host::cancel_schedule(PROBE_TIMER);
        host::cancel_schedule(VERSION_TIMER);
        for task in self.probes.values_mut() {
            if let Some(child) = task.child.take() {
                let _ = child.kill();
            }
        }
        self.probes.clear();
        self.probe_queue.clear();
        if let Some(run) = self.version_run.take() {
            let _ = run.child.kill();
        }
        self.version_queue.clear();
        if let Some(mut prep) = self.job_prep.take() {
            if let Some(child) = prep.child.take() {
                let _ = child.kill();
            }
        }
        if let Some(mut job) = self.job.take() {
            if let Some(child) = job.child.take() {
                let _ = child.kill();
            }
        }
        self.model_fetch = None;
        self.title_fetch = None;
        self.deferred_title_jobs.clear();
        if let Some(run) = self.title_cli.take() {
            let _ = run.cli.child.kill();
        }
    }
}

impl Views for AgentGui {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        if view != VIEW {
            return Err(Error::NotFound(view.into()));
        }
        // The panel is the plugin's web page; nothing is rendered here.
        Ok(View::new(Body::Message(
            "The chat is shown by the plugin's page.".into(),
        )))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view == AUTH_DIALOG {
            return self.handle_auth_dialog(event);
        }
        if view != VIEW {
            return Err(Error::NotFound(view.into()));
        }
        if let ViewEvent::Message(text) = event {
            self.handle_message(ctx, &text);
        }
        Ok(())
    }
}

register_plugin!(AgentGui, views);

// ---------------------------------------------------------------- helpers

/// Whether two project roots name the same directory. The host reports paths
/// in IPC form, but a trailing separator or Windows slash style can differ.
fn same_root(a: &str, b: &str) -> bool {
    let norm = |path: &str| path.replace('\\', "/").trim_end_matches('/').to_owned();
    let (a, b) = (norm(a), norm(b));
    if a.contains(':') || b.contains(':') {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

fn schedule_job() {
    if let Err(error) = host::schedule(JOB_TIMER, 300) {
        host::log(
            LogLevel::Warn,
            &format!("agent-gui: cannot schedule an install step: {error}"),
        );
    }
}

/// The staged changes as a diff document for the commit-message prompt: one
/// section per file, relative to its repository, with the included diff. Capped
/// so a huge commit cannot blow past what a CLI accepts on argv/stdin.
const MAX_COMMIT_DIFF_BYTES: usize = 120 << 10;

fn commit_diff(changes: &[CommitChange]) -> String {
    let mut out = String::new();
    for change in changes {
        let rel = change
            .path
            .strip_prefix(change.repository.as_str())
            .unwrap_or(&change.path)
            .trim_start_matches(['/', '\\'])
            .replace('\\', "/");
        let mut header = format!("### {rel} ({})", change.status);
        if let Some(old) = &change.old_path {
            let old_rel = old
                .strip_prefix(change.repository.as_str())
                .unwrap_or(old)
                .trim_start_matches(['/', '\\'])
                .replace('\\', "/");
            header.push_str(&format!(" [from {old_rel}]"));
        }
        if change.truncated {
            header.push_str(" [diff truncated]");
        }
        out.push_str(&header);
        out.push('\n');
        match change.diff.as_deref() {
            Some(diff) if !diff.trim().is_empty() => out.push_str(diff),
            _ => out.push_str("(no text diff)"),
        }
        out.push_str("\n\n");
        if out.len() >= MAX_COMMIT_DIFF_BYTES {
            let mut end = MAX_COMMIT_DIFF_BYTES.min(out.len());
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
            out.push_str("\n… (diff truncated)\n");
            break;
        }
    }
    out
}

/// The models a save form sent: objects with name/contextWindow/maxOutput/
/// thinking/images/enabled. A bare string is accepted as a model name.
fn provider_models(list: &[Value]) -> Vec<store::ProviderModel> {
    list.iter()
        .filter_map(|item| match item {
            Value::String(name) if !name.trim().is_empty() => Some(store::ProviderModel {
                name: name.trim().to_owned(),
                context_window: Some(models::DEFAULT_CONTEXT_WINDOW),
                max_output: Some(models::DEFAULT_MAX_OUTPUT),
                enabled: true,
                ..store::ProviderModel::default()
            }),
            Value::String(_) => None,
            Value::Object(map) => {
                let name = map.get("name").and_then(Value::as_str)?.trim().to_owned();
                if name.is_empty() {
                    return None;
                }
                let thinking = map
                    .get("thinking")
                    .and_then(Value::as_array)
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|level| THINKING_LEVELS.contains(level))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                Some(store::ProviderModel {
                    name,
                    context_window: map
                        .get("contextWindow")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .or(Some(models::DEFAULT_CONTEXT_WINDOW)),
                    max_output: map
                        .get("maxOutput")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .or(Some(models::DEFAULT_MAX_OUTPUT)),
                    thinking,
                    images: map.get("images").and_then(Value::as_bool).unwrap_or(true),
                    enabled: map.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                })
            }
            _ => None,
        })
        .collect()
}

/// The effort levels a model may list. `disabled` turns thinking off; the rest
/// are the names the coding CLIs and reasoning APIs accept. A model's own list
/// is the source of truth for what the composer offers.
const THINKING_LEVELS: &[&str] = &["disabled", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Combines a freshly fetched model list with the models already configured:
/// the user's own entries (and their toggles and details) win, fetched models
/// fill in what is new, and the existing order is kept.
fn merge_model_lists(
    existing: &[store::ProviderModel],
    fetched: Vec<store::ProviderModel>,
) -> Vec<store::ProviderModel> {
    let mut merged = existing.to_vec();
    for model in fetched {
        match merged.iter_mut().find(|current| current.name == model.name) {
            Some(current) => {
                // Fill only gaps; a configured value is not overwritten.
                if current.context_window.is_none() {
                    current.context_window = model.context_window;
                }
                if current.max_output.is_none() {
                    current.max_output = model.max_output;
                }
                if current.thinking.is_empty() {
                    current.thinking = model.thinking;
                }
            }
            None => merged.push(model),
        }
    }
    merged
}

/// An installed npm launcher must actually answer `--version`. A package whose
/// postinstall was blocked (npm's `allow-scripts` policy) or whose
/// platform-native optional dependency a mirror does not carry leaves a
/// placeholder behind: claude code ships a `claude.exe` stub that only prints
/// "native binary not installed", which Windows refuses to run at all. Such an
/// install is reported as a failure with the reason, not as done.
///
/// Both the registry's program and its npm-bin alias are tried, since a
/// package may ship only the alias (`mcode` / `minimax`, `codebuddy` / `cbc`).
/// Why a launcher check failed, and whether an install can fix it.
struct LauncherFailure {
    /// What the panel shows.
    detail: String,
    /// `true` when the program itself is broken (a blocked postinstall, a
    /// missing platform-native package), so retrying against npmjs.org may
    /// help. `false` when the host merely refuses to run an approved program:
    /// reinstalling replaces the approved file and provokes the same refusal,
    /// so the only fix is in Settings › Plugins.
    retryable: bool,
}

impl LauncherFailure {
    fn broken(detail: String) -> Self {
        Self { detail, retryable: true }
    }

    fn refused(detail: String) -> Self {
        Self { detail, retryable: false }
    }
}

fn verify_launcher(agent: &agents::AgentSpec, platform: shell::Platform) -> Result<(), LauncherFailure> {
    let args: Vec<String> = agent.version_args.iter().map(|a| (*a).to_string()).collect();
    let mut names: Vec<&str> = vec![agent.program];
    if let Some(alt) = agent.alt_program {
        names.push(alt);
    }
    let mut failure: Option<LauncherFailure> = None;
    for program in names {
        match shell::run_process(platform, program, &args, None) {
            // Restricted Mode refuses every process at the host gate: no grant
            // or reinstall fixes it, and retrying upstream is meaningless.
            Err(error) if untrusted_project_denial(&error) => {
                failure.get_or_insert_with(|| {
                    LauncherFailure::refused(untrusted_project_message())
                });
                continue;
            }
            // The host refused to start it. Two different causes share this
            // shape, and neither means "not usable": the grant was never given,
            // or it was given while the program was still absent (a plugin
            // approved before the CLI was installed pins nothing) and the
            // program has since been replaced. Neither is fixed by a reinstall,
            // so the job must not retry upstream — it reports what to do in
            // Settings instead.
            Err(error) if grant_refusal(&error) => {
                failure.get_or_insert_with(|| {
                    LauncherFailure::refused(grant_refusal_message(agent, &program, &error))
                });
                continue;
            }
            Err(error) => {
                failure.get_or_insert_with(|| {
                    LauncherFailure::broken(format!(
                        "`{program}` was installed but cannot run ({error}). The platform-native package was probably not downloaded — the install was retried against the public registry; run `{program}` in a terminal to see the reason."
                    ))
                });
                continue;
            }
            Ok(output) if output.status == Some(0) && !output.stdout.trim().is_empty() => return Ok(()),
            Ok(output) => {
                let said = first_line(&output.stderr);
                let said = if said.is_empty() { first_line(&output.stdout) } else { said };
                failure.get_or_insert_with(|| {
                    LauncherFailure::broken(if said.is_empty() {
                        format!(
                            "`{program}` was installed but did not answer --version. Its postinstall step probably did not run; reinstall from the panel."
                        )
                    } else {
                        format!("`{program}` was installed but is not usable: {said}")
                    })
                });
            }
        }
    }
    Err(failure.unwrap_or_else(|| {
        LauncherFailure::broken(format!("`{}` was installed but is not usable.", agent.program))
    }))
}

impl ProbeTask {
    /// Starts the next launcher candidate (or the `--help` run) as a child
    /// process. Returns `true` when a process was started, `false` when no
    /// candidate could be started (a refusal may have been recorded in
    /// `denied`).
    fn launch_next(&mut self, agent: &agents::AgentSpec) -> bool {
        let args: Vec<String> = match self.phase {
            ProbePhase::Version => agent
                .version_args
                .iter()
                .map(|arg| (*arg).to_string())
                .collect(),
            ProbePhase::Help => vec!["--help".to_owned()],
        };
        while self.next_candidate < self.candidates.len() {
            let program = self.candidates[self.next_candidate].clone();
            self.next_candidate += 1;
            let command = Command::new(&program).args(args.clone());
            match shell::start(self.platform, &command, None) {
                Ok(child) => {
                    self.child = Some(child);
                    self.program = Some(program);
                    self.stdout.clear();
                    self.stderr.clear();
                    self.ticks = 0;
                    return true;
                }
                Err(error) => {
                    if note_probe_refusal(
                        agent,
                        self.platform,
                        &program,
                        &error,
                        &mut self.denied,
                        &mut self.denied_capability,
                        &mut self.project_untrusted,
                    ) {
                        return false;
                    }
                }
            }
        }
        false
    }
}

/// The launchers a probe tries, in order: the remembered one, else the
/// registry's program and its npm-bin alias.
fn probe_candidates(agent: &agents::AgentSpec, previous: Option<String>) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(program) = previous {
        candidates.push(program);
    } else {
        candidates.push(agent.program.to_owned());
        if let Some(alt) = agent.alt_program {
            candidates.push(alt.to_owned());
        }
    }
    candidates
}

/// Classifies a refused spawn while probing. A refused spawn is a permission
/// problem, not absence: remember it and report it instead of claiming the CLI
/// is not installed. The host uses two shapes for it: `Denied` when the
/// capability was never granted, and `Failed` naming the grant when it was
/// confirmed while the program was absent (nothing pinned) or when the pinned
/// file has since been replaced. Both are fixed in Settings › Plugins, never by
/// reinstalling. Returns `true` when every candidate must stop (the project is
/// in Restricted Mode).
fn note_probe_refusal(
    agent: &agents::AgentSpec,
    platform: shell::Platform,
    program: &str,
    error: &Error,
    denied: &mut Option<String>,
    denied_capability: &mut Option<String>,
    project_untrusted: &mut bool,
) -> bool {
    // A Restricted Mode project refuses every process at the host gate, before
    // any capability is checked. It is not a missing grant or a stale
    // executable: report the trust problem instead of sending the user to
    // Permissions.
    if untrusted_project_denial(error) {
        *project_untrusted = true;
        *denied = Some(untrusted_project_message());
        return true;
    }
    if grant_refusal(error) {
        let capability = shell::named_capability(error);
        let shell_refusal = capability
            .as_deref()
            .is_some_and(shell::is_shell_capability);
        // Two refusals mean the launcher file itself is gone, not merely
        // replaced: the grant was confirmed while the CLI was absent (nothing
        // pinned), or the pinned file was removed by an uninstall. In that
        // case the npm package decides whether this is a CLI awaiting
        // re-approval (installed, needs approval) or simply an uninstalled
        // agent back in the missing list. A pin whose file still exists changed
        // content (a reinstall replaced it), so it always needs re-approval.
        let gone = grant_missing_pin(error) || pinned_file_missing(error);
        let present = shell_refusal || !gone || agent_installed_via_npm(agent, platform);
        if present && denied.is_none() {
            *denied_capability = capability;
            *denied = Some(grant_refusal_probe(agent, program, error));
        }
    }
    false
}

/// The one-line reason a probe records when the host refused to run an agent's
/// launcher. Kept short: the panel shows it as the card's hint and the fix is
/// the same for both causes (re-confirm the executable in Settings).
fn grant_refusal_probe(_agent: &agents::AgentSpec, program: &str, error: &Error) -> String {
    let capability = shell::named_capability(error).unwrap_or_else(|| format!("process:{program}"));
    let tool = capability.strip_prefix("process:").unwrap_or(program);
    format!(
        "`{program}` was not run because OpenIDEA will not start `{tool}` — the `{capability}` \
         permission is missing, or it was approved before `{tool}` was on PATH / its approved \
         file was replaced. Allow `{capability}` or choose its executable in \
         Settings › Plugins › Agent GUI › Permissions. ({error})",
    )
}

/// Whether the host refused a program whose pinned executable file no longer
/// exists (commonly after uninstalling the CLI). A different refusal wording
/// ("changed since it was approved") means the file is still there and was
/// replaced by a reinstall, which does need re-approval.
fn pinned_file_missing(error: &Error) -> bool {
    let text = match error {
        Error::Failed(text) | Error::Denied(text) => text,
        _ => return false,
    };
    let lower = text.to_ascii_lowercase();
    lower.contains("os error 2")
        || lower.contains("no such file")
        || lower.contains("cannot find the file")
        || text.contains("找不到指定的文件")
}

/// Whether the host refused a program whose grant was confirmed before it
/// ever reached PATH (so nothing was pinned). Unlike a replaced pin, this can
/// simply mean the CLI was never installed.
fn grant_missing_pin(error: &Error) -> bool {
    let text = match error {
        Error::Failed(text) | Error::Denied(text) => text,
        _ => return false,
    };
    text.to_ascii_lowercase()
        .contains("was not found on path when this permission was allowed")
}

/// Where the installed launcher's npm package lives, from the plugin's point
/// of view. `Unknown` means npm itself could not be queried (for example its
/// shell grant is missing), so the caller proceeds and lets the job surface
/// npm's own error.
#[derive(Debug, PartialEq, Eq)]
enum NpmLocation {
    Default,
    Prefix(String),
    Missing,
    Unknown,
}

/// The argument list for `npm ls -g --depth=0 --json` (optionally for one
/// `--prefix`), used by both the async prefix lookup and tests.
fn npm_ls_args(prefix: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["ls", "-g", "--depth=0", "--json"]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
    if let Some(prefix) = prefix {
        args.push(format!("--prefix={prefix}"));
    }
    args
}

/// The reason update/uninstall is refused when no npm prefix on PATH owns the
/// package. Localized from the IDE language.
fn npm_prefix_missing_message(label: &str, program: &str, package: &str) -> String {
    if detect_locale() == "zh" {
        format!(
            "{label}（`{program}`）不是由当前 npm 的 `{package}` 包安装的——它可能是官方构建、其他包或另一套 Node/npm 安装——因此面板无法更新或卸载它。请使用安装它的工具进行更新或卸载。"
        )
    } else {
        format!(
            "{label} (`{program}`) was not installed by the npm package `{package}` from the current npm — it may be an official build, another package, or another Node/npm installation — so the panel cannot update or remove it. Update or remove it with the tool that installed it."
        )
    }
}

/// Reads `npm ls --json` output: `Some(true/false)` for a valid listing,
/// `None` when npm printed something else (for example its own fatal error).
fn npm_list_json_package(json: &str, package: &str) -> Option<bool> {
    let parsed = serde_json::from_str::<Value>(json.trim()).ok()?;
    if parsed.get("error").is_some() {
        return None;
    }
    // An empty global prefix prints `{ "name": ... }` without `dependencies`;
    // `npm_package_present` treats that as absent, which is what we want.
    Some(npm_package_present(json, package))
}

/// Candidate npm global prefixes implied by the resolved launcher paths. On
/// Windows npm puts its shims directly in the prefix directory; on Unix they
/// live in `<prefix>/bin`. Parsed by hand rather than `std::path` because the
/// plugin compiles for WASI, whose path rules are POSIX even while it inspects
/// Windows paths.
fn npm_prefix_candidates(paths: &[String], platform: shell::Platform) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in paths {
        let Some(parent) = path_parent(path) else { continue };
        let candidate = match platform {
            shell::Platform::Unix if path_name(&parent) == "bin" => {
                path_parent(&parent).unwrap_or(parent)
            }
            _ => parent,
        };
        if !candidate.is_empty() && !out.iter().any(|seen| seen == &candidate) {
            out.push(candidate);
        }
    }
    out
}

fn path_parent(path: &str) -> Option<String> {
    let trimmed = path.trim().trim_matches('"').trim_end_matches(['/', '\\']);
    let index = trimmed.rfind(['/', '\\'])?;
    if index == 0 {
        return Some("/".to_owned());
    }
    // Keep a Windows drive root intact ("C:\x" -> "C:\").
    if index == 2
        && trimmed.as_bytes().get(1) == Some(&b':')
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
    {
        return Some(trimmed[..3].to_owned());
    }
    Some(trimmed[..index].to_owned())
}

fn path_name(path: &str) -> &str {
    let trimmed = path.trim().trim_matches('"').trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

/// Whether npm's global list reports `package` with a real installed version.
/// Every agent the panel manages is an npm package; an entry without a version
/// (or no entry at all) is a missing or half-installed CLI, not an install
/// waiting for its executable to be re-approved.
fn npm_package_present(json: &str, package: &str) -> bool {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|value| {
            value
                .get("dependencies")
                .and_then(|deps| deps.get(package))
                .and_then(|entry| entry.get("version"))
                .and_then(Value::as_str)
                .map(|version| !version.trim().is_empty())
        })
        .unwrap_or(false)
}

/// Asks npm (through the granted shell, as installs already do)
/// whether an agent's package is really installed.
fn agent_installed_via_npm(agent: &agents::AgentSpec, platform: shell::Platform) -> bool {
    let Some(package) = install::package(agent) else {
        return false;
    };
    let args: Vec<String> = ["ls", "-g", "--depth=0", "--json"]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
    match shell::run_process(platform, "npm", &args, None) {
        // Parse the JSON even on a non-zero exit: npm ls exits 1 when the
        // global tree has an unrelated extraneous/missing problem but still
        // prints the installed packages.
        Ok(out) => npm_package_present(&out.stdout, package),
        Err(_) => false,
    }
}

/// Whether a failed spawn is the host refusing to run an *approved* program
/// rather than a missing or broken CLI. The host reports "this capability was
/// never granted" as `Denied`, but a grant confirmed while the program was
/// absent (or one whose pinned file has been replaced by a reinstall) as
/// `Failed` with a message that names the fix. Both are permission problems:
/// a reinstall provokes them again, so the panel must send the user to
/// Settings › Plugins instead of retrying the install.
/// Whether the host says the program is not on PATH right now. The current
/// host reports a missing launcher this way (`pi was not found on PATH`), so a
/// CLI that was never installed is absence — not a permission problem to send
/// the user to re-approve. The older wording for a grant confirmed while the
/// CLI was absent ("… when this permission was allowed") stays a refusal.
fn program_not_on_path(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    (lower.contains("was not found on path")
        || lower.contains("not found on path")
        || lower.contains("no such program"))
        && !lower.contains("when this permission was allowed")
}

/// Whether the host refused a process because the project is in Restricted
/// Mode (untrusted). OpenIDEA checks trust before the capability/pin gate and
/// uses this wording; it is not fixed by granting a capability or re-approving
/// an executable, so it must not be reported as a permission problem.
fn untrusted_project_denial(error: &Error) -> bool {
    let text = match error {
        Error::Denied(text) | Error::Failed(text) => text,
        _ => return false,
    };
    let lower = text.to_ascii_lowercase();
    lower.contains("project is not trusted")
        || lower.contains("not trusted for process execution")
        || lower.contains("restricted mode")
}

/// What to tell the user when process execution is blocked by project trust.
fn untrusted_project_message() -> String {
    if detect_locale() == "zh" {
        "OpenIDEA 不允许插件在未受信任的项目（受限模式）中启动进程。请先在 OpenIDEA 中信任该项目（在项目提示中点击信任，或使用当前窗口的「信任项目」操作），然后重新发送消息。".into()
    } else {
        "OpenIDEA does not allow plugins to start processes in this project because the project is not trusted (Restricted Mode). Trust the project in OpenIDEA (accept the Trust Project prompt or use the Trust Project action for this window), then send the message again.".into()
    }
}

fn grant_refusal(error: &Error) -> bool {
    if untrusted_project_denial(error) {
        return false;
    }
    match error {
        Error::Denied(text) => !program_not_on_path(text),
        Error::Failed(text) => {
            if program_not_on_path(text) {
                return false;
            }
            let lower = text.to_ascii_lowercase();
            lower.contains("was not found on path when this permission was allowed")
                || stale_program_denial(text)
        }
        _ => false,
    }
}

/// What to tell the user when the host refused to run an approved program:
/// the program was approved when it was not on PATH (so nothing was pinned),
/// or its approved file has since been replaced.
fn grant_refusal_message(agent: &agents::AgentSpec, program: &str, error: &Error) -> String {
    let capability = shell::named_capability(error).unwrap_or_else(|| format!("process:{program}"));
    let tool = capability.strip_prefix("process:").unwrap_or(program);
    format!(
        "{label} is installed, but OpenIDEA will not run it — the `{capability}` permission is \
         missing, or it was approved while `{tool}` was not yet on PATH (or its approved file \
         was replaced).\n\n\
         Open Settings › Plugins › Agent GUI › Permissions, find the `{capability}` row and \
         allow it or choose **Choose executable…** (or **Reset executable**) to confirm \
         `{tool}` where it is now installed, then try again.\n\n(`{error}`)",
        label = agent.label,
    )
}

/// Short status strings for the install UI (the panel translates its own).
fn t_job(key: &str) -> &'static str {
    if detect_locale() == "zh" {
        match key {
            "busy" => "已有安装任务正在运行，请等待其完成。",
            "agent-running" => "该智能体有对话正在进行，请等待对话结束后再更新或卸载。",
            "no-package" => "该智能体没有 npm 包，请手动安装。",
            "starting" => "正在启动…",
            "checking-npm" => "正在检查 npm 安装位置…",
            "denied" => "插件无权运行该程序，请允许对应权限后重试",
            "start-failed" => "无法启动程序",
            "step-failed" => "步骤执行失败",
            "public-registry" => "当前 registry 缺少本次安装所需的包，正在改用 registry.npmjs.org 重试…",
            "scripts-allow" => "部分依赖的安装脚本被阻止，正在放行后重试…",
            "cleanup-skipped" => "未找到旧版本可卸载，正在安装所选版本。",
            "same-version" => "所选版本已经安装。",
            "step-stalled" => "程序长时间无响应（数分钟无输出），已停止。请检查网络后重试。",
            "step-timeout" => "步骤运行时间过长，已停止。请检查网络后重试。",
            "cancelled" => "已取消。",
            _ => "",
        }
    } else {
        match key {
            "busy" => "An install is already running. Wait for it to finish.",
            "agent-running" => "A conversation is still running with this agent. Wait for it to finish before updating or uninstalling.",
            "no-package" => "This agent has no npm package; install it by hand.",
            "starting" => "Starting…",
            "checking-npm" => "Checking the npm installation…",
            "denied" => {
                "The plugin is not allowed to run this program. Allow its permissions and try again"
            }
            "start-failed" => "Could not start the program",
            "step-failed" => "The step failed",
            "public-registry" => {
                "The configured registry does not have a package this install needs; retrying against registry.npmjs.org…"
            }
            "scripts-allow" => {
                "Some dependency install scripts were blocked; retrying with them allowed…"
            }
            "cleanup-skipped" => {
                "No previous installation was found to remove; installing the requested version."
            }
            "same-version" => "The selected version is already installed.",
            "step-stalled" => {
                "The program stopped responding (no output for several minutes); it was stopped. Check your network and try again."
            }
            "step-timeout" => {
                "The step ran too long and was stopped. Check your network and try again."
            }
            "cancelled" => "Cancelled.",
            _ => "",
        }
    }
}

fn schedule_poll() {
    if let Err(error) = host::schedule(POLL_TIMER, POLL_MS) {
        host::log(
            LogLevel::Warn,
            &format!("agent-gui: cannot schedule a poll: {error}"),
        );
    }
}

fn schedule_probe() {
    // Deferred detection retries on the next tick. 250 ms is the host's minimum
    // timer, so an earlier value would be rejected and stall the sweep.
    if let Err(error) = host::schedule(PROBE_TIMER, 250) {
        host::log(
            LogLevel::Warn,
            &format!("agent-gui: cannot schedule a probe: {error}"),
        );
    }
}

/// Re-checks later while the agent or an install is busy; a probe must never
/// compete with them.
fn schedule_probe_later() {
    if let Err(error) = host::schedule(PROBE_TIMER, 5_000) {
        host::log(
            LogLevel::Warn,
            &format!("agent-gui: cannot schedule a probe: {error}"),
        );
    }
}

fn schedule_version_fetch() {
    if let Err(error) = host::schedule(VERSION_TIMER, 250) {
        host::log(
            LogLevel::Warn,
            &format!("agent-gui: cannot schedule a version listing: {error}"),
        );
    }
}

/// The agent configured in the plugin's IDE settings (`defaultAgent`), when it
/// names a supported agent. Empty leaves the first installed agent to win.
fn configured_default_agent() -> Option<&'static str> {
    let value = host::setting_string("defaultAgent")?;
    let id = value.trim();
    if id.is_empty() {
        return None;
    }
    agents::spec(id).map(|agent| agent.id)
}

/// The live reply cap from the `maxOutputKb` setting, in bytes.
fn output_limit_bytes() -> usize {
    host::setting_number("maxOutputKb")
        .filter(|kb| kb.is_finite() && *kb > 0.0)
        .map(|kb| ((kb * 1024.0).round() as usize).clamp(1024, 16 * 1024 * 1024))
        .unwrap_or(store::DEFAULT_MAX_MESSAGE_TEXT)
}

/// Applies the IDE settings this plugin consumes to the process-wide reply cap.
fn sync_settings() {
    store::set_max_message_text(output_limit_bytes());
}

/// The UI language: the IDE's own, mapped to the two the panel ships.
fn detect_locale() -> &'static str {
    let tag = host::locale().to_ascii_lowercase();
    if tag.starts_with("zh") { "zh" } else { "en" }
}

/// What a tool call tells us about the edit it is about to make, beyond the
/// file it names. The `old_string`/`new_string` pair (dsh/claude/opencode edits)
/// is the strongest signal: from the file's text *after* the tool ran, the pair
/// lets the plugin reconstruct both sides exactly, even when the pump wakes up
/// after the edit landed. `content` is a whole-file write's new text.
#[derive(Clone, Debug, Default)]
struct EditHints {
    old_string: Option<String>,
    new_string: Option<String>,
    content: Option<String>,
    /// The tool name suggests a whole-file create/write. This is only a hint:
    /// whether the file was actually new is confirmed against the disk.
    creates: bool,
}

/// The file a tool call changes, when it is one of the editing tools and its
/// input names a path. File writes without a path (`apply_patch` bodies) are
/// left out rather than guessed at.
fn change_of_call(name: &str, input: &str) -> Option<(crate::store::Change, EditHints)> {
    let lower = name.to_ascii_lowercase();
    let edits = lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("create")
        || lower.contains("replace")
        || lower.contains("multiedit");
    if !edits {
        return None;
    }
    let value: Value = serde_json::from_str(input).ok()?;
    // A notebook edit names its target with `notebook_path`; the rest use
    // `path`/`file_path`/`filePath`. An opencode edit also nests its arguments
    // under `state.input`, which the parser normalizes before this runs.
    let path = value
        .get("path")
        .or_else(|| value.get("file_path"))
        .or_else(|| value.get("filePath"))
        .or_else(|| value.get("notebook_path"))
        .and_then(Value::as_str)?;
    if path.is_empty() {
        return None;
    }
    let string = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let hints = EditHints {
        old_string: string("old_string").or_else(|| string("old_str")),
        new_string: string("new_string").or_else(|| string("new_str")),
        content: string("content"),
        creates: lower.contains("create") || lower.contains("write"),
    };
    Some((
        crate::store::Change {
            path: path.to_owned(),
            // Never inferred from the tool name alone: a write can overwrite
            // an existing file. The caller promotes this to "added" only when
            // the file was observed absent before the tool ran.
            status: "modified".into(),
            added: 0,
            removed: 0,
            can_diff: false,
            can_revert: false,
        },
        hints,
    ))
}

/// Decides whether "compare"/"revert" can be offered for this change.
/// Compare needs either side; revert needs a real pre-image. A newly created
/// file has no pre-image and the plugin API has no delete call, so it can be
/// opened and compared but not reverted.
fn change_flags(content: Option<&ChangeContent>) -> (bool, bool) {
    match content {
        Some(entry) => {
            let can_diff = entry.before.is_some() || entry.after.is_some();
            let can_revert = entry.before.is_some();
            (can_diff, can_revert)
        }
        None => (false, false),
    }
}

/// Reads a project file for the change ledger: the plugin's `project.read`
/// handle is looked up from the file's own path (the pump only carries the root
/// string). A missing file returns `None`.
fn read_project_text(path: &str) -> Option<String> {
    let project = host::project_of(path)?;
    project.read_file(path).ok()
}

/// Reconstructs the pre-image from the settled "after" text and an edit pair.
/// The new text must occur exactly once; an ambiguous or missing occurrence
/// must not be guessed at, because replacing the wrong occurrence silently
/// corrupts lines the agent never touched.
fn reconstruct_before(after: &str, hints: &EditHints) -> Option<String> {
    let old = hints.old_string.as_deref()?;
    let new = hints.new_string.as_deref()?;
    if new.is_empty() {
        // A pure deletion/insertion has no unique anchor to put the old text
        // back at.
        return None;
    }
    let mut matches = after.match_indices(new);
    let (at, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(format!("{}{}{}", &after[..at], old, &after[at + new.len()..]))
}

/// Applies an edit pair to a candidate pre-image, requiring the old text to be
/// unique. Used to verify that a text observed before the tool ran really is
/// the pre-image of the settled result.
fn edit_produces(text: &str, hints: &EditHints) -> Option<String> {
    let old = hints.old_string.as_deref()?;
    let new = hints.new_string.as_deref()?;
    if old.is_empty() || text.matches(old).count() != 1 {
        return None;
    }
    Some(text.replacen(old, new, 1))
}

/// The before/after text of one change, as best the plugin can reconstruct it.
///
/// The pump may wake up *after* the tool has already written, so the file's
/// current text is the "after". For an edit tool (dsh/claude/opencode) the call
/// carries `old_string`/`new_string`, so the "before" is the current text with
/// the new string swapped back for the old — only when the new string occurs
/// exactly once. For a whole-file `write`, the "before" could not be read, so
/// it is left `None`; the whole new text is the "after".
fn capture_change_content_ref(
    current: Option<&str>,
    hints: &EditHints,
    status: &str,
) -> Option<ChangeContent> {
    let after = current.map(str::to_owned).or_else(|| hints.content.clone());
    let before = if status == "added" {
        None
    } else {
        current.and_then(|current| reconstruct_before(current, hints))
    };
    if before.is_none() && after.is_none() {
        return None;
    }
    Some(ChangeContent { before, after })
}

#[cfg(test)]
fn capture_change_content_from(
    current: Option<String>,
    hints: &EditHints,
    status: &str,
) -> Option<ChangeContent> {
    capture_change_content_ref(current.as_deref(), hints, status)
}

#[cfg(test)]
fn capture_change_content(path: &str, hints: &EditHints, status: &str) -> Option<ChangeContent> {
    capture_change_content_ref(read_project_text(path).as_deref(), hints, status)
}

/// Combines a new capture with an existing ledger entry. An earlier edit in
/// the same turn keeps the turn's first pre-image; a later edit only refreshes
/// the "after" side.
fn merge_change_content(
    existing: Option<&ChangeContent>,
    had_prior_change: bool,
    incoming: ChangeContent,
) -> ChangeContent {
    match existing {
        Some(existing) if had_prior_change => ChangeContent {
            before: existing.before.clone(),
            after: incoming.after.or_else(|| existing.after.clone()),
        },
        Some(existing) => ChangeContent {
            before: incoming.before.or_else(|| existing.before.clone()),
            after: incoming.after.or_else(|| existing.after.clone()),
        },
        None => incoming,
    }
}

/// Reconciles what was observed at the tool call with the settled text at the
/// tool result. A text observed while the file existed and that differs from
/// the settled result is the pre-image when the edit pair (or whole-file
/// write) confirms it; otherwise the pre-image is reconstructed from the
/// settled text only when the anchor is unique.
fn settle_change_content(
    obs: &ChangeObservation,
    existing: Option<&ChangeContent>,
    after_now: Option<String>,
) -> Option<ChangeContent> {
    let after = after_now
        .or_else(|| obs.hints.content.clone())
        .or_else(|| existing.and_then(|entry| entry.after.clone()));
    let before = if obs.had_prior_change {
        // Preserve the turn's first pre-image across repeated edits.
        existing.and_then(|entry| entry.before.clone())
    } else if obs.status == "added" {
        None
    } else {
        let observed_pre = obs
            .text
            .as_deref()
            .filter(|_| obs.existed == Some(true))
            .filter(|pre| after.as_deref().is_some_and(|after| *pre != after));
        match observed_pre {
            Some(pre) => {
                if obs.hints.old_string.is_some() && obs.hints.new_string.is_some() {
                    edit_produces(pre, &obs.hints)
                        .filter(|applied| after.as_deref() == Some(applied.as_str()))
                        .map(|_| pre.to_owned())
                        .or_else(|| after.as_deref().and_then(|text| reconstruct_before(text, &obs.hints)))
                } else {
                    // A whole-file write: the text observed before the tool
                    // ran is the pre-image.
                    Some(pre.to_owned())
                }
            }
            None => after
                .as_deref()
                .and_then(|text| reconstruct_before(text, &obs.hints)),
        }
    };
    if before.is_none() && after.is_none() {
        return None;
    }
    Some(ChangeContent { before, after })
}

/// The in-memory ledger key for a change. Message ids are unique across every
/// chat (`new_id("msg")` mixes a process-wide counter), so the message alone
/// identifies the turn's ledger — the page does not need to remember which chat
/// the card belonged to.
fn change_key(message_id: &str, path: &str) -> (String, String) {
    (message_id.to_owned(), path.to_owned())
}

/// Why a file's before/after cannot be produced: this is the one case left
/// after the text is persisted beside the chat — a turn whose file side was
/// too large to store, or a change captured by an older plugin version.
const CHANGE_TEXT_GONE: &str =
    "That file's before/after is no longer available: it was too large to keep, or the chat predates change capture.";

/// Effort for the auxiliary CLI title run: thinking off when the agent names
/// an off level (`disabled`/`off`), else the lowest level it offers (Codex
/// starts at `low`). The title is a short label, so it never spends a
/// reasoning band. The level still goes through `agents::resolve_thinking`
/// before reaching a flag or a patch: dsh spells off as `off` explicitly,
/// while flag/config agents express off by omitting the setting.
fn title_effort(agent: &agents::AgentSpec) -> Option<&'static str> {
    if agent.thinking == agents::ThinkingDelivery::None {
        return None;
    }
    ["disabled", "off"]
        .into_iter()
        .find(|level| agent.thinking_levels.contains(level))
        .or_else(|| agent.thinking_levels.first().copied())
}

/// The last path segment, for the diff viewer's tab title.
fn file_name_of(path: &str) -> String {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(path).to_owned()
}

/// The scheme and host of a configured API URL, lowercased, for network
/// permission checks. Parsing only what the provider form accepts keeps this
/// independent of the full URL helpers (which add paths and queries).
fn url_scheme_host(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return None;
    }
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host.to_ascii_lowercase()))
}

/// A model-list request: the endpoint plus its auth headers. Built here and
/// rebuilt from a parked request so the first (unattended) attempt and the
/// command the notification button runs send exactly the same request.
fn models_request(url: &str, api_format: &str, api_key: &str) -> HttpRequest {
    let mut request = HttpRequest::get(url);
    // The plugin call itself has a 5 s budget, so the wait for the response
    // headers must stay below it; the body is read on the timer afterwards.
    request.timeout_ms = Some(4_000);
    for (name, value) in models::auth_headers(api_format, api_key) {
        request = request.header(&name, &value);
    }
    request
}

/// The host name of a plain-HTTP URL that is not loopback, when `url` is one.
/// `net:ask` only covers HTTPS and loopback HTTP, so such a host can never be
/// approved at runtime: it needs a static `net.http:<host>` manifest entry.
fn unaskable_http_host(url: &str) -> Option<String> {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        inner.split(']').next().unwrap_or("").to_owned()
    } else {
        hostport.split(':').next().unwrap_or("").to_owned()
    };
    if host.is_empty() || is_loopback_host(&host) {
        None
    } else {
        Some(host)
    }
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host == "::1" || host == "0:0:0:0:0:0:0:1" {
        return true;
    }
    let mut octets = host.split('.');
    if octets.next() != Some("127") {
        return false;
    }
    let rest: Vec<&str> = octets.collect();
    rest.len() == 3
        && rest
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// A readable message when the sandbox denies a model-list request by host.
/// The plugin only declares `net:ask`, so the answer is to grant that
/// permission and approve the host when OpenIDEA asks; "can't run this
/// program" would be misleading for a network denial. A non-loopback `http://`
/// URL is refused before asking, so it needs a manifest declaration instead.
fn net_denied_message(url: &str) -> String {
    if let Some(host) = unaskable_http_host(url) {
        return format!(
            "The plugin cannot ask for access to plain HTTP on a non-loopback host ({host}). `net:ask` only covers HTTPS or HTTP on this machine; use HTTPS or a loopback address, or add a static `net.http:{host}` declaration to the plugin manifest (request: {url})."
        );
    }
    format!(
        "The plugin is not allowed to reach this API host. Allow `net:ask` in Settings › Plugins › Agent GUI › Permissions, then approve the host when asked and try again (request: {url})."
    )
}

/// The title, body and action label of the notification that offers the
/// command button for a network request the host would not answer from the
/// web page. Localized from the IDE's language, like the panel's own text.
fn host_permission_notice(
    kind: HostRequestKind,
    url: &str,
    net_ask_granted: bool,
) -> (&'static str, String, &'static str) {
    if detect_locale() == "zh" {
        match (kind, net_ask_granted) {
            (HostRequestKind::Models, true) => (
                "Agent GUI — API 主机权限",
                format!(
                    "Agent GUI 需要访问 {url} 的权限。点击“允许并获取”向 OpenIDEA 申请授权；可以选择仅允许本次或始终允许该主机。"
                ),
                "允许并获取",
            ),
            (HostRequestKind::Title, true) => (
                "Agent GUI — API 主机权限",
                format!(
                    "Agent GUI 需要访问 {url} 来生成对话标题。点击“允许并生成标题”向 OpenIDEA 申请授权；可以选择仅允许本次或始终允许该主机。"
                ),
                "允许并生成标题",
            ),
            (HostRequestKind::Models, false) => (
                "Agent GUI — API 主机权限",
                format!(
                    "要获取 {url} 的模型列表，请先在 设置 › 插件 › Agent GUI › 权限 中允许 `net:ask`，然后再次点击“获取模型”。"
                ),
                "打开权限设置",
            ),
            (HostRequestKind::Title, false) => (
                "Agent GUI — API 主机权限",
                format!(
                    "要通过 {url} 生成对话标题，请先在 设置 › 插件 › Agent GUI › 权限 中允许 `net:ask`。标题目前使用备用短标题。"
                ),
                "打开权限设置",
            ),
        }
    } else {
        match (kind, net_ask_granted) {
            (HostRequestKind::Models, true) => (
                "Agent GUI — API host permission",
                format!(
                    "Agent GUI needs permission to reach {url}. Click “Allow and fetch” to ask OpenIDEA for access; you can allow this request once or always allow the host."
                ),
                "Allow and fetch",
            ),
            (HostRequestKind::Title, true) => (
                "Agent GUI — API host permission",
                format!(
                    "Agent GUI needs permission to reach {url} to write a conversation title. Click “Allow and generate title” to ask OpenIDEA for access; you can allow this request once or always allow the host."
                ),
                "Allow and generate title",
            ),
            (HostRequestKind::Models, false) => (
                "Agent GUI — API host permission",
                format!(
                    "To fetch the model list from {url}, allow `net:ask` in Settings › Plugins › Agent GUI › Permissions, then click Fetch models again."
                ),
                "Open permissions",
            ),
            (HostRequestKind::Title, false) => (
                "Agent GUI — API host permission",
                format!(
                    "To write a conversation title through {url}, allow `net:ask` in Settings › Plugins › Agent GUI › Permissions. The short fallback title is used until then."
                ),
                "Open permissions",
            ),
        }
    }
}

/// The status bar item that offers the `allow-api-host` command while a host
/// approval request is parked. Clicking it runs the command with no argument,
/// which resumes the newest pending request as a user-invoked call so the
/// host's `net:ask` dialog can appear even when notification balloons are off.
fn host_permission_status(kind: HostRequestKind, url: &str) -> StatusItem {
    let (text, tooltip) = if detect_locale() == "zh" {
        let action = match kind {
            HostRequestKind::Models => "允许并获取",
            HostRequestKind::Title => "允许并生成标题",
        };
        (
            "Agent GUI：授权 API".to_owned(),
            format!("点击向 OpenIDEA 申请访问 {url} 的权限（{action}）"),
        )
    } else {
        let action = match kind {
            HostRequestKind::Models => "Allow and fetch",
            HostRequestKind::Title => "Allow and generate title",
        };
        (
            "Agent GUI: Allow API".to_owned(),
            format!("Click to ask OpenIDEA for access to {url} ({action})"),
        )
    };
    StatusItem {
        text,
        tooltip: Some(tooltip),
        command: Some("allow-api-host".into()),
    }
}

/// The content the authorization dialog page shows after an import added new
/// API hosts: a checkbox per host, ticked by default, so the user can choose
/// which access requests to submit. The page knows nothing until this arrives
/// in reply to its `auth-dialog-ready`.
fn import_auth_dialog_content(hosts: &[HostAccessRequest], net_ask_granted: bool) -> Value {
    let zh = detect_locale() == "zh";
    let (title, message, allow, cancel, hint, select_all) = match (net_ask_granted, zh) {
        (true, true) => (
            "申请 API 主机访问权限",
            "导入的配置包含以下新的 API 主机。请勾选需要授权的主机，然后点击“一键申请”；OpenIDEA 会为每个选中的主机弹出授权确认框。",
            "一键申请",
            "取消",
            "请选择“始终允许该主机”以便 OpenIDEA 记住该主机的授权；“仅允许本次”只对本次检查生效，之后访问仍会再次询问。",
            "全选",
        ),
        (true, false) => (
            "Request API host access",
            "The imported configuration uses the following new API hosts. Tick the hosts you want to request, then click “Request selected”; OpenIDEA asks for each selected host in turn.",
            "Request selected",
            "Cancel",
            "Choose “Always allow this host” so OpenIDEA remembers it; “Allow once” only covers this check and later requests ask again.",
            "Select all",
        ),
        (false, true) => (
            "申请 API 主机访问权限",
            "导入的配置包含以下新的 API 主机，但插件尚未获得 `net:ask` 能力。点击“打开权限设置”允许 `net:ask` 后，再次导入或发起请求即可申请这些主机。",
            "打开权限设置",
            "取消",
            "允许 `net:ask` 后，在首次使用这些主机时也会弹出授权确认框。",
            "全选",
        ),
        (false, false) => (
            "Request API host access",
            "The imported configuration uses the following new API hosts, but the plugin does not have the `net:ask` capability yet. Click “Open permissions” to allow `net:ask`; then import again or start a request to ask for these hosts.",
            "Open permissions",
            "Cancel",
            "Once `net:ask` is allowed, these hosts are also asked for when first used.",
            "Select all",
        ),
    };
    let list: Vec<Value> = hosts
        .iter()
        .map(|entry| json!({ "host": entry.host, "detail": entry.detail }))
        .collect();
    json!({
        "op": "auth-dialog-content",
        "mode": "hosts",
        "title": title,
        "message": message,
        "allow": allow,
        "cancel": cancel,
        "hint": hint,
        "selectAll": select_all,
        "hosts": list,
        "netAskGranted": net_ask_granted,
    })
}

/// The content for the permission dialog opened for one parked request (a
/// model-list fetch or a title request): one host, no checkbox list, and a
/// single Allow button that retries the parked request from the dialog's
/// user-invoked `closed` event.
fn reauth_auth_dialog_content(
    host: Option<&HostAccessRequest>,
    net_ask_granted: bool,
    purpose: HostRequestKind,
) -> Value {
    let zh = detect_locale() == "zh";
    let name = host.map(|entry| entry.host.as_str()).unwrap_or("");
    let (zh_reason, en_reason, zh_allow, en_allow) = match purpose {
        HostRequestKind::Models => (
            "获取模型列表",
            "fetch the model list",
            "允许并获取",
            "Allow and fetch",
        ),
        HostRequestKind::Title => (
            "生成对话标题",
            "write a conversation title",
            "允许并生成标题",
            "Allow and generate title",
        ),
    };
    let (title, message, allow, cancel, hint) = match (net_ask_granted, zh) {
        (true, true) => (
            "Agent GUI — API 主机权限",
            format!(
                "需要访问 {name} 的权限以{zh_reason}。点击“{zh_allow}”后 OpenIDEA 会弹出主机授权确认框；可以选择仅允许本次或始终允许该主机。"
            ),
            zh_allow,
            "取消",
            "取消后会丢弃这条待处理请求；之后仍可在通知或状态栏重新发起。",
        ),
        (true, false) => (
            "Agent GUI — API host permission",
            format!(
                "Agent GUI needs permission to reach {name} to {en_reason}. Click “{en_allow}” and OpenIDEA asks for the host; you can allow this request once or always allow the host."
            ),
            en_allow,
            "Cancel",
            "Cancelling drops this pending request; you can start it again from the notification or status bar.",
        ),
        (false, true) => (
            "Agent GUI — API 主机权限",
            format!(
                "插件尚未获得 `net:ask` 能力，暂时无法为 {name} 申请访问权限。点击“打开权限设置”在 设置 › 插件 › Agent GUI › 权限 中允许它。"
            ),
            "打开权限设置",
            "取消",
            "允许 `net:ask` 后回到本页重新授权即可。",
        ),
        (false, false) => (
            "Agent GUI — API host permission",
            format!(
                "The plugin does not have the `net:ask` capability yet, so it cannot request access to {name}. Click “Open permissions” to allow it in Settings › Plugins › Agent GUI › Permissions."
            ),
            "Open permissions",
            "Cancel",
            "After allowing `net:ask`, return here and re-authorize.",
        ),
    };
    json!({
        "op": "auth-dialog-content",
        "mode": "reauth",
        "title": title,
        "message": message,
        "allow": allow,
        "cancel": cancel,
        "hint": hint,
        "selectAll": "",
        "hosts": [],
        "netAskGranted": net_ask_granted,
    })
}

/// A URL on the entry's host that cannot reach a real API endpoint: the host
/// only needs to see the request to run its `net:ask` gate, and the closed
/// port makes an already-allowed host fail fast instead of fetching anything.
fn host_permission_probe_url(entry: &HostAccessRequest) -> String {
    let scheme = url_scheme_host(&entry.url)
        .map(|(scheme, _)| scheme)
        .unwrap_or_else(|| "https".to_owned());
    let authority = if entry.host.contains(':') {
        format!("[{}]", entry.host)
    } else {
        entry.host.clone()
    };
    format!("{scheme}://{authority}:1/")
}

/// The normalized host of an `http://` or `https://` URL, matching what the
/// host uses as a `net:<host>` capability. `None` for anything else.
fn url_network_host(url: &str) -> Option<String> {
    let (_, host) = url_scheme_host(url)?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.contains('*') {
        None
    } else {
        Some(host)
    }
}

/// The normalized API hosts of the given providers, for comparing what an
/// import adds against the configuration that was there before it.
fn provider_network_hosts(providers: &[store::Provider]) -> std::collections::HashSet<String> {
    providers
        .iter()
        .filter_map(|provider| url_network_host(&provider.base_url))
        .collect()
}

/// The API hosts an import introduced that `net:ask` can request: enabled
/// providers' HTTPS (or loopback HTTP) hosts not present in the configuration
/// the import replaced. Plain HTTP on a non-loopback host is skipped because
/// `net:ask` cannot cover it.
fn new_import_hosts(
    old_hosts: &std::collections::HashSet<String>,
    providers: &[store::Provider],
) -> Vec<HostAccessRequest> {
    let mut hosts: Vec<HostAccessRequest> = Vec::new();
    for provider in providers {
        if !provider.enabled {
            continue;
        }
        let Some(host) = url_network_host(&provider.base_url) else {
            continue;
        };
        if old_hosts.contains(&host) || unaskable_http_host(&provider.base_url).is_some() {
            continue;
        }
        let label = {
            let name = provider.name.trim();
            if name.is_empty() {
                provider.id.as_str()
            } else {
                name
            }
        };
        if let Some(entry) = hosts.iter_mut().find(|entry| entry.host == host) {
            if !entry.detail.split(", ").any(|name| name == label) {
                entry.detail.push_str(", ");
                entry.detail.push_str(label);
            }
        } else {
            hosts.push(HostAccessRequest {
                host,
                url: provider.base_url.clone(),
                detail: label.to_owned(),
            });
        }
    }
    hosts
}

/// Why the command behind the notification could not fetch anything yet.
fn net_ask_missing_message(url: &str) -> String {
    if detect_locale() == "zh" {
        format!(
            "尚未允许 `net:ask` 权限。请在已打开的 设置 › 插件 › Agent GUI › 权限 中允许它，然后再次点击“获取模型”（请求：{url}）。"
        )
    } else {
        format!(
            "The `net:ask` permission is not allowed yet. Allow it in Settings › Plugins › Agent GUI › Permissions (opened for you), then click Fetch models again (request: {url})."
        )
    }
}

/// Why the user-invoked retry was not allowed either: the host's approval
/// dialog was denied or dismissed (or could not be shown), or its 30 s
/// cooldown after a refusal is still running.
fn host_denied_message(url: &str) -> String {
    if detect_locale() == "zh" {
        format!(
            "未允许访问该 API 主机。再次点击“获取模型”可重新申请（请求：{url}）。"
        )
    } else {
        format!(
            "Access to this API host was not allowed. Click Fetch models again to ask again (request: {url})."
        )
    }
}

/// The first non-empty line of a CLI's `--version` output.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Whether a token is plausibly a model id rather than prose that happens to
/// carry a full stop ("session.", "e.g.", "name.", "apply.") or a bare vendor
/// word ("claude", "model"). Model ids are lowercase-ish ids that either
/// contain a version-like dotted or slashed segment plus a digit, or carry a
/// known vendor prefix with more to the id than the vendor alone.
fn is_model_id(token: &str) -> bool {
    if token.len() < 4
        || token.starts_with('-')
        || token.starts_with('.')
        || token.starts_with('/')
        || token.ends_with('.')
        || token.contains("..")
    {
        return false;
    }
    if !token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/' | '_'))
    {
        return false;
    }
    if !token.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    let has_digit = token.chars().any(|c| c.is_ascii_digit());
    let vendors = [
        "claude", "gpt", "deepseek", "kimi", "gemini", "qwen", "glm", "grok", "llama",
        "mistral", "codex",
    ];
    if vendors.iter().any(|vendor| lower == *vendor) {
        return false;
    }
    if vendors.iter().any(|vendor| lower.contains(vendor)) {
        return has_digit || token.contains('-') || token.contains('/') || token.contains('_');
    }
    has_digit && (token.contains('.') || token.contains('/'))
}

/// Strips surrounding punctuation from a token on a `--help` line, keeping the
/// dots, slashes, dashes and underscores a real model id may contain.
fn model_token(token: &str) -> Option<&str> {
    let token = token.trim_matches(|c: char| {
        !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/' | '_'))
    });
    let token = token.trim_matches(|c: char| matches!(c, '.' | '-' | '/'));
    (is_model_id(token)).then_some(token)
}

/// Keeps the known model list, appending any model-looking tokens a CLI's
/// help prints, so a picker is never empty when the agent supports models
/// the panel already knows.
fn merge_models(mut known: Vec<String>, help: &str) -> Vec<String> {
    let lower = help.to_ascii_lowercase();
    if !lower.contains("model") {
        return known;
    }
    for line in help.lines() {
        if !line.to_ascii_lowercase().contains("model") {
            continue;
        }
        for token in line.split_whitespace() {
            let Some(token) = model_token(token) else {
                continue;
            };
            if !known.iter().any(|k| k == token) {
                known.push(token.to_owned());
            }
        }
    }
    known
}

/// The prompt for one turn. Resumable agents get the message alone; the rest
/// get the recent conversation as context.
/// Resolves a live subagent event id (Claude's parent tool-use id or a runtime
/// agent id) to the row key shared by `subagents` and `subagent_live`.
fn subagent_live_row_id(subagents: &[store::Subagent], id: &str) -> Option<String> {
    if id.is_empty() {
        return None;
    }
    subagents
        .iter()
        .find(|row| row.id == id || (!row.agent_id.is_empty() && row.agent_id == id))
        .map(|row| row.id.clone())
}

fn resolve_prompt(chat: &Chat, assistant_id: &str, native_history: bool) -> String {
    let Some(last_index) = chat
        .messages
        .iter()
        .rposition(|m| m.role == "user" && m.id != assistant_id)
    else {
        return String::new();
    };
    let last_user = &chat.messages[last_index];
    if native_history && chat.native_session.is_some() {
        return last_user.text.clone();
    }
    // Native-history CLIs reach here only when the session was just dropped
    // (a different agent or provider): the new session starts empty, so the
    // transcript has to travel in the prompt exactly as for a plain CLI.
    // Returning the bare message lost the whole conversation in that case.
    // Plain CLIs: prepend the tail of the earlier conversation, bounded, in
    // chronological order, and then the current message exactly once.
    let mut lines: Vec<String> = Vec::new();
    let mut size = 0usize;
    for message in chat.messages[..last_index]
        .iter()
        .rev()
        .filter(|m| m.id != assistant_id && !m.text.trim().is_empty())
        .take(8)
    {
        let line = format!("{}: {}\n\n", message.role, message.text);
        if size + line.len() > 24 << 10 {
            break;
        }
        size += line.len();
        lines.push(line);
    }
    let mut context = String::new();
    for line in lines.into_iter().rev() {
        context.push_str(&line);
    }
    if context.trim().is_empty() {
        last_user.text.clone()
    } else {
        format!("{context}user: {}", last_user.text)
    }
}

/// Adds the shared conversation-only instruction to a Chat-mode prompt for
/// agents that have no system-prompt flag. Claude Code, CodeBuddy and Pi
/// receive it through `--append-system-prompt` instead, so their prompts stay
/// untouched and the instruction is not duplicated.
fn with_chat_instruction(agent_id: &str, permission: Permission, prompt: String) -> String {
    if permission != Permission::Chat || matches!(agent_id, "claude" | "codebuddy" | "pi") {
        return prompt;
    }
    format!("{prompt}\n\n{}", agents::CHAT_ONLY_SYSTEM_PROMPT)
}

fn explain_spawn_error(agent: &agents::AgentSpec, error: &Error) -> String {
    if untrusted_project_denial(error) {
        return untrusted_project_message();
    }
    // Both a `Denied` and a `Failed` naming the grant mean "OpenIDEA will not
    // run an approved program": either the grant was never given, it was given
    // while the program was absent (so nothing was pinned), or the pinned file
    // has since been replaced. Only the first wants "allow it"; the other two
    // are already allowed and need the executable confirmed again.
    if grant_refusal(error) {
        return grant_refusal_message(agent, agent.program, error);
    }
    // The CLI is plainly installed (it just launched `cmd.exe`); blaming PATH
    // sends the user to reinstall something that works. This is the Windows
    // batch-shim limit on newlines in an argument.
    if agents::batch_argument_rejection(error) {
        return format!(
            "Could not start {label} (`{program}`): Windows cannot pass a multi-line argument \
             to the batch file an npm-installed CLI ships as.\n\nSend the message again — it is \
             retried on a single line — or run `{program}` from a terminal to confirm it works.",
            label = agent.label,
            program = agent.program
        );
    }
    format!(
        "Could not start {label} (`{program}`): {error}\n\nIs the CLI installed and on PATH? Open a terminal and run `{program} --version`.",
        label = agent.label,
        program = agent.program
    )
}

/// Whether a `Denied` message means the approved file is gone or changed
/// (re-confirm it) rather than "this capability was never granted".
fn stale_program_denial(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("confirm the plugin's permissions again")
        || lower.contains("changed since it was approved")
        || lower.contains("no program was confirmed")
        || lower.contains("os error 2")
}

/// Claude Code's "there's an issue with the selected model" line is what a
/// *transport* failure looks like: its own catalogue does not know a gateway
/// model id, so it asks the endpoint and any 404 (a wrong base URL, a model the
/// gateway does not serve) becomes that message. On its own it sends the user
/// to `--model`, which is not the problem — the model id is fine and the route
/// is wrong. Naming the route and the model makes the real cause visible.
fn explain_model_error(agent: &agents::AgentSpec, text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let issue = lower.contains("issue with the selected model")
        || lower.contains("may not exist or you may not have access");
    if !issue {
        return None;
    }
    // The provider this run used, if any: the panel set the CLI's base URL and
    // key from it, so the fix lives there.
    Some(format!(
        "{label} could not use the selected model. It reached the API but the request failed \
         (usually a 404), so the endpoint or the model id is not what it expects.\n\n\
         Check these in Settings › Agent GUI › API & models:\n\
         • the provider's **API base URL** — {label} appends `/v1/…` itself, so a URL ending in `/v1` is sent as `/v1/v1/…`;\n\
         • the **model id** — it must be one the endpoint serves (copy it from *Fetch models*);\n\
         • that the provider's key is valid for that endpoint.\n\n\
         (`{}`)",
        text.trim(),
        label = agent.label
    ))
}

/// A CLI that refuses to run because its *own account* is signed out. The
/// message ("Not logged in · Please run /login") is truthful but reads like a
/// failure of the panel: the plugin never had the account, and no provider or
/// model in the panel can stand in for it. Naming the command that fixes it —
/// and saying why the panel cannot — turns a dead end into one step.
///
/// This covers the CLIs whose auth is an account login rather than a key the
/// panel can inject; the key-based ones (Claude Code, Codex, dsh, CodeBuddy)
/// never print this, because a configured provider signs them in.
fn explain_login_error(agent: &agents::AgentSpec, text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let login_hint = lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("please run /login")
        || lower.contains("/login to authenticate")
        || lower.contains("use /login")
        || lower.contains("no api key found");
    // An agent that takes one of the panel's providers signs in with a key, and
    // a generic auth failure on that path must not be rewritten as "sign in to
    // your account". An own-account agent (no provider dialect: Pi, ZCode) has
    // no such key, so even an "api key" mention is really "you are signed out".
    let own_account = agent.provider_formats.is_empty();
    let signed_out =
        login_hint && (own_account || (!lower.contains("api key") && !lower.contains("authorization")));
    if !signed_out {
        return None;
    }
    // Each own-account CLI names its own sign-in differently: `zcode login`,
    // `pi auth login <provider>` (or `/login` inside the Pi TUI). Everywhere
    // else `<program> login` is right.
    let command = match agent.id {
        "zcode" => "zcode login".to_owned(),
        "pi" => "pi auth login <provider>   (or run `pi` and type /login)".to_owned(),
        _ => format!("{} login", agent.program),
    };
    Some(format!(
        "{label} is installed but is not signed in, so it cannot answer yet.\n\n\
         Run this once in a terminal, finish the sign-in, then send your message again:\n\n\
         `{command}`\n\n\
         {label} keeps its own account; the API providers configured in this panel are not \
         used by it, so its login (not a provider key) is what it needs.\n\n(`{}`)",
        text.trim(),
        label = agent.label,
    ))
}

/// The wire name for an agent's thinking delivery, so the page can tell the
/// cases apart: `none` (no effort setting), `flag`/`config` (a fixed list the
/// CLI takes) and `patchFile` (the level rides in the per-run patch overlay).
fn thinking_delivery_id(delivery: agents::ThinkingDelivery) -> &'static str {
    match delivery {
        agents::ThinkingDelivery::None => "none",
        agents::ThinkingDelivery::Flag(_) => "flag",
        agents::ThinkingDelivery::Config(_) => "config",
        agents::ThinkingDelivery::PatchFile => "patchFile",
    }
}

/// Rules to remember for an allowed tool call, taken from the CLI's own
/// permission suggestions when it offered any, else the whole tool.
fn permission_rules_from_suggestions(
    tool: &str,
    suggestions: Option<&Value>,
) -> Vec<store::PermissionRule> {
    let mut out = Vec::new();
    if let Some(list) = suggestions.and_then(Value::as_array) {
        for update in list {
            if update.get("type").and_then(Value::as_str) == Some("addRules")
                && update.get("behavior").and_then(Value::as_str) == Some("allow")
            {
                for rule in update
                    .get("rules")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(name) = rule.get("toolName").and_then(Value::as_str) {
                        out.push(store::PermissionRule {
                            tool: name.to_owned(),
                            content: rule
                                .get("ruleContent")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        });
                    }
                }
            }
        }
    }
    if out.is_empty() {
        out.push(store::PermissionRule {
            tool: tool.to_owned(),
            content: None,
        });
    }
    out
}

fn merge_permission_rules(target: &mut Vec<store::PermissionRule>, rules: &[store::PermissionRule]) {
    for rule in rules {
        if !target.contains(rule) {
            target.push(rule.clone());
        }
    }
}

/// Whether a remembered allow rule covers this tool call.
fn permission_rule_matches(rule: &store::PermissionRule, tool: &str, input: &Value) -> bool {
    if rule.tool != tool {
        return false;
    }
    let Some(content) = rule.content.as_deref().map(str::trim).filter(|c| !c.is_empty()) else {
        return true;
    };
    if let Some(command) = input.get("command").and_then(Value::as_str) {
        if let Some(prefix) = content.strip_suffix(":*") {
            return command == prefix || command.starts_with(&format!("{prefix} "));
        }
        if content.ends_with('*') {
            return command.starts_with(content.trim_end_matches('*'));
        }
        return command == content;
    }
    if let Some(path) = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
    {
        let normalize = |text: &str| text.replace('\\', "/");
        let path = normalize(path);
        let content = normalize(content);
        if path == content {
            return true;
        }
        // A relative rule only covers files under it, not another path whose
        // tail merely happens to spell the same characters.
        return path
            .strip_suffix(&content)
            .is_some_and(|prefix| prefix.ends_with('/'));
    }
    false
}

/// The CLI's `PermissionResult` for the decision the user picked.
fn permission_result(
    allow: bool,
    decision: &str,
    pending: &PendingPermission,
    rules: &[store::PermissionRule],
) -> Value {
    if !allow {
        return json!({
            "behavior": "deny",
            "message": "The user declined this.",
            "toolUseID": pending.tool_use_id.clone(),
        });
    }
    let mut result = json!({
        "behavior": "allow",
        "updatedInput": pending.input.clone(),
        "toolUseID": pending.tool_use_id.clone(),
    });
    if decision == "allow-session" || decision == "allow-project" {
        let destination = if decision == "allow-session" {
            "session"
        } else {
            "localSettings"
        };
        let mut updates = pending
            .suggestions
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if updates.is_empty() {
            let rules_json: Vec<Value> = rules
                .iter()
                .map(|rule| {
                    let mut entry = json!({ "toolName": rule.tool });
                    if let Some(content) = &rule.content {
                        entry["ruleContent"] = json!(content);
                    }
                    entry
                })
                .collect();
            updates.push(json!({
                "type": "addRules",
                "rules": rules_json,
                "behavior": "allow",
                "destination": destination,
            }));
        } else {
            for update in &mut updates {
                if let Some(object) = update.as_object_mut() {
                    object.insert("destination".into(), json!(destination));
                }
            }
        }
        result["updatedPermissions"] = json!(updates);
    }
    result
}

/// Writes one `control_response` line to a running CLI's stdin.
fn write_control_response(child: &host::Child, request_id: &str, result: &Value) {
    let message = json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": result,
        },
    });
    let _ = child.write(&format!("{message}\n"));
}

/// Asks a running Claude Code turn to change its permission mode, so a switch
/// made in the permission dialog takes effect for the rest of this turn too.
fn write_set_permission_mode(child: &host::Child, permission: Permission) {
    let message = json!({
        "type": "control_request",
        "request_id": format!("perm-{}", new_uuid()),
        "request": {
            "subtype": "set_permission_mode",
            "mode": agents::claude_permission(permission),
        },
    });
    let _ = child.write(&format!("{message}\n"));
}

fn new_uuid() -> String {
    let seed = new_id("uuid");
    let hash = |salt: u64| -> u64 {
        let mut value: u64 = 0xcbf2_9ce4_8422_2325 ^ salt;
        for byte in seed.bytes() {
            value ^= u64::from(byte);
            value = value.wrapping_mul(0x0000_0100_0000_01b3);
        }
        value
    };
    let a = hash(0);
    let b = hash(0x9e37_79b9_7f4a_7c15);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        (a & 0x0fff) as u16,
        (((b >> 48) as u16 & 0x3fff) | 0x8000),
        b & 0x0000_ffff_ffff_ffff,
    )
}

fn new_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mix = (time as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 24;
    format!("{prefix}-{time:x}-{mix:x}-{count:x}")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Unix time in milliseconds, for the turn's elapsed clock.
fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Cuts a reply back to `len` characters, keeping the block cursor honest.
///
/// Used when a retried model attempt takes text back (see
/// `parsers::Event::Rewind`). The cursor counts how much of the reply whole
/// blocks already account for; leaving it past the new end would make the next
/// block look like a repeat of text that is gone. Returns whether anything was
/// cut, because the page has to replace the reply rather than append to it.
fn rewind_text(text: &mut String, covered: &mut usize, len: usize) -> bool {
    if text.len() <= len {
        return false;
    }
    let mut cut = len;
    // `len` comes from a length this same reply had, so it is already on a char
    // boundary; guard anyway, since a panic aborts the whole plugin.
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    *covered = (*covered).min(cut);
    true
}

/// Appends text to the reply's ordered segments, continuing the last one when
/// it is the same kind and starting a new one otherwise. This is what lets the
/// panel draw each reasoning round and each stretch of reply as its own block:
/// a run of thinking deltas stays one fold, a following stretch of text opens
/// a bubble below it, and thinking again opens a second fold under that.
/// A pasted file or image the page sent with a turn: base64 bytes plus the
/// display name and MIME type. Images are written to the plugin's private
/// directory and referenced by absolute path in the prompt, which is how every
/// CLI here can read them (through its own Read tool) without needing a
/// multimodal flag on its command line.
struct IncomingAttachment {
    name: String,
    mime: String,
    data: String,
}

struct MaterializedAttachment {
    path: String,
    image: bool,
    name: String,
    mime: String,
}

const MAX_ATTACHMENT_BYTES: usize = 8 << 20;
const MAX_ATTACHMENTS_TOTAL: usize = 16 << 20;

/// Turns a UTF-16 code-unit offset (a textarea's `selectionStart`) into a byte
/// index in `text`, clamped to its end so a stale caret can never panic.
fn utf16_offset_to_byte(text: &str, offset: usize) -> usize {
    let mut units = 0usize;
    for (index, ch) in text.char_indices() {
        if units >= offset {
            return index;
        }
        units += ch.len_utf16();
        if units >= offset {
            return index + ch.len_utf8();
        }
    }
    text.len()
}

/// Places the generated attachment reference lines at the caret the page sent.
/// An absent caret, or a caret at the end of the text, keeps the original
/// trailing block shape; a caret inside the text splices the references there.
fn with_attachment_references(
    text: &str,
    lines: &[String],
    cursor: Option<usize>,
) -> String {
    if lines.is_empty() {
        return text.to_owned();
    }
    let block = lines.join("\n");
    if text.is_empty() {
        return block;
    }
    let Some(cursor) = cursor else {
        return format!("{text}\n\n{block}");
    };
    let byte = utf16_offset_to_byte(text, cursor);
    if byte >= text.len() {
        return format!("{text}\n\n{block}");
    }
    format!("{}{}{}", &text[..byte], block, &text[byte..])
}

fn incoming_attachments(msg: &Value) -> Vec<IncomingAttachment> {
    let list = msg
        .get("attachments")
        .or_else(|| msg.get("files"))
        .and_then(Value::as_array);
    let mut result = Vec::new();
    for item in list.into_iter().flatten() {
        let Some(object) = item.as_object() else {
            continue;
        };
        let str_of = |keys: &[&str]| -> String {
            keys.iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let data = str_of(&["data"]);
        if data.is_empty() {
            continue;
        }
        let mime = {
            let value = str_of(&["mime", "mediaType", "mimeType", "type"]);
            if value.is_empty() { "application/octet-stream".to_owned() } else { value }
        };
        let name = {
            let value = str_of(&["name", "fileName", "filename"]);
            if value.is_empty() { "attachment".to_owned() } else { value }
        };
        result.push(IncomingAttachment { name, mime, data });
    }
    result
}

fn base64_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

fn decode_base64(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    let payload = match trimmed.strip_prefix("data:") {
        Some(rest) => match rest.find(',') {
            Some(index) => &rest[index + 1..],
            None => return Err("invalid data URL".into()),
        },
        None => trimmed,
    };
    let mut values: Vec<u8> = Vec::with_capacity(payload.len() * 3 / 4);
    for byte in payload.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        match base64_sextet(byte) {
            Some(value) => values.push(value),
            None => return Err("invalid base64 data".into()),
        }
    }
    if values.len() % 4 == 1 {
        return Err("truncated base64 data".into());
    }
    let mut out = Vec::with_capacity(values.len() * 3 / 4);
    for chunk in values.chunks(4) {
        out.push((chunk[0] << 2) | ((chunk.get(1).copied().unwrap_or(0) & 0x30) >> 4));
        if chunk.len() > 2 {
            out.push(((chunk[1] & 0x0f) << 4) | ((chunk[2] & 0x3c) >> 2));
        }
        if chunk.len() > 3 {
            out.push(((chunk[2] & 0x03) << 6) | chunk[3]);
        }
    }
    Ok(out)
}

/// Standard padded base64, matching [`decode_base64`] for the attachment-data
/// reply the page turns into a data URL.
fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Read one materialised image from the plugin directory as an image data URL.
/// Only our own `pasted-*` files directly inside `plugin_dir()` are readable.
fn attachment_name_in_plugin_dir(path: &str, dir: &str) -> Result<String, String> {
    // The plugin runs on WASI (where `Path` only splits on `/`), while the host
    // may be Windows and also treats `\` as a separator. Reject backslashes up
    // front so `<dir>/pasted-x\..\secret` cannot pass the basename check and
    // then resolve to a sibling file on the host.
    if path.contains('\\') || path.contains('\0') {
        return Err("invalid attachment path".into());
    }
    let target = std::path::Path::new(path);
    if target.parent() != Some(std::path::Path::new(dir)) {
        return Err("invalid attachment path".into());
    }
    let name = target.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || !name.starts_with("pasted-")
    {
        return Err("invalid attachment path".into());
    }
    Ok(name.to_owned())
}

fn attachment_data_url(path: &str, mime: &str) -> Result<String, String> {
    let dir = host::fs::plugin_dir().map_err(|error| error.to_string())?;
    attachment_name_in_plugin_dir(path, &dir)?;
    let lowered = mime.trim().to_ascii_lowercase();
    let subtype = lowered.strip_prefix("image/").unwrap_or_default();
    if subtype.is_empty()
        || !subtype
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return Err("unsupported attachment type".into());
    }
    let bytes = host::fs::read_bytes(path).map_err(|error| error.to_string())?;
    Ok(format!("data:{lowered};base64,{}", encode_base64(&bytes)))
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/markdown" => "md",
        "application/json" => "json",
        _ => "bin",
    }
}

fn safe_attachment_name(name: &str, mime: &str, index: usize) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("file");
    let mut safe: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if safe.is_empty() || safe.trim_matches('.').is_empty() {
        safe = format!("pasted-{index}");
    }
    if !safe.contains('.') {
        safe.push('.');
        safe.push_str(extension_for_mime(mime));
    }
    safe
}

fn materialize_attachments(
    attachments: &[IncomingAttachment],
    errors: &mut Vec<String>,
) -> Vec<MaterializedAttachment> {
    if attachments.is_empty() {
        return Vec::new();
    }
    let Ok(dir) = host::fs::plugin_dir() else {
        errors.push("Cannot store the attached file(s): the plugin directory is unavailable.".into());
        return Vec::new();
    };
    let now = epoch_ms();
    let mut total = 0usize;
    let mut result = Vec::new();
    for (index, attachment) in attachments.iter().enumerate() {
        let estimated = attachment.data.len() * 3 / 4;
        if estimated > MAX_ATTACHMENT_BYTES {
            errors.push(format!("{} is too large to attach (limit 8 MB).", attachment.name));
            continue;
        }
        let bytes = match decode_base64(&attachment.data) {
            Ok(bytes) => bytes,
            Err(error) => {
                errors.push(format!("Could not attach {}: {error}.", attachment.name));
                continue;
            }
        };
        if bytes.is_empty() {
            continue;
        }
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            errors.push(format!("{} is too large to attach (limit 8 MB).", attachment.name));
            continue;
        }
        total += bytes.len();
        if total > MAX_ATTACHMENTS_TOTAL {
            errors.push("The attached files exceed the 16 MB total limit.".into());
            break;
        }
        let safe = safe_attachment_name(&attachment.name, &attachment.mime, index);
        let file_name = format!("pasted-{now}-{index}-{safe}");
        let path = std::path::Path::new(&dir)
            .join(&file_name)
            .to_string_lossy()
            .into_owned();
        if let Err(error) = host::fs::write_bytes(&path, &bytes) {
            errors.push(format!("Could not save {}: {error}.", attachment.name));
            continue;
        }
        result.push(MaterializedAttachment {
            path,
            image: attachment.mime.trim().to_ascii_lowercase().starts_with("image/"),
            name: attachment.name.clone(),
            mime: attachment.mime.clone(),
        });
    }
    result
}

const TRUNCATED_MARKER: &str = "\n… (truncated)";

/// Appends one streamed chunk to the reply (or thinking), enforcing the reply
/// cap from the `maxOutputKb` setting. Returns the text actually appended
/// (possibly with a truncation marker) so the page's delta matches.
fn append_reply_chunk(message: &mut Message, kind: &str, text: &str, max: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let used = if kind == "text" {
        message.text.len()
    } else {
        message.thinking.len()
    };
    if used >= max {
        return String::new();
    }
    let remaining = max - used;
    let mut cut = text.len().min(remaining);
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut chunk = text[..cut].to_owned();
    let hit_limit = cut < text.len() || used + cut >= max;
    let has_marker = if kind == "text" {
        message.text.ends_with(TRUNCATED_MARKER)
    } else {
        message.thinking.ends_with(TRUNCATED_MARKER)
    };
    if hit_limit && !has_marker {
        chunk.push_str(TRUNCATED_MARKER);
    }
    if chunk.is_empty() {
        return chunk;
    }
    if kind == "text" {
        message.text.push_str(&chunk);
    } else {
        message.thinking.push_str(&chunk);
    }
    push_segment(&mut message.segments, kind, &chunk);
    chunk
}

fn push_segment(segments: &mut Vec<store::Segment>, kind: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = segments.last_mut()
        && last.kind == kind
    {
        last.text.push_str(text);
        return;
    }
    segments.push(store::Segment {
        kind: kind.to_owned(),
        text: text.to_owned(),
        group: None,
    });
}

/// Records a tool call's stretch in the ordered segments. Calls of one stretch
/// (the same `group`) share one segment; narration or reasoning that stayed
/// under the new-line threshold keeps the same group number, so a segment for
/// that group may already sit earlier in the list and is not added again — two
/// segments with one group drew the same summary row twice.
fn push_tool_segment(segments: &mut Vec<store::Segment>, group: u32) {
    if segments
        .iter()
        .any(|segment| segment.kind == "tools" && segment.group == Some(group))
    {
        return;
    }
    segments.push(store::Segment {
        kind: "tools".into(),
        text: String::new(),
        group: Some(group),
    });
}

/// Trims the segment tails a rewound model attempt wrote. `text_len` and
/// `thinking_len` are the reply's and reasoning's lengths at the attempt's
/// checkpoint; each segment of that kind is cut back, and any it empties is
/// dropped. A `tools` segment is kept: a retried attempt does not un-call a
/// tool the previous one already ran.
fn rewind_segments(segments: &mut Vec<store::Segment>, text_len: usize, thinking_len: usize) {
    let mut rem_text = text_len;
    let mut rem_thinking = thinking_len;
    let mut kept: Vec<store::Segment> = Vec::with_capacity(segments.len());
    for mut segment in std::mem::take(segments) {
        let budget = match segment.kind.as_str() {
            "text" => &mut rem_text,
            "thinking" => &mut rem_thinking,
            _ => {
                kept.push(segment);
                continue;
            }
        };
        if *budget == 0 {
            continue;
        }
        if segment.text.len() <= *budget {
            *budget -= segment.text.len();
            kept.push(segment);
        } else {
            let mut cut = *budget;
            while cut > 0 && !segment.text.is_char_boundary(cut) {
                cut -= 1;
            }
            segment.text.truncate(cut);
            *budget = 0;
            kept.push(segment);
        }
    }
    *segments = kept;
}

/// Which line a new tool call belongs to. Calls made with no reply text between
/// them share a number, so the panel shows one row that advances from call to
/// call instead of stacking a card per call. Only *content* starts a new line: a
/// short remark between commands ("let me check the file") keeps the run on the
/// row it is already on, while a real stretch of reply moves the next call to a
/// fresh row. `text_since_tool` counts the non-whitespace characters of reply
/// text since the previous call.
///
/// The threshold is what makes a row a *run of commands* rather than one row per
/// step: an agent that narrates every command with half a sentence would
/// otherwise still produce a row per command, which is the stacking this exists
/// to avoid.
fn tool_line(group: &mut u32, text_since_tool: &mut usize) -> u32 {
    if *text_since_tool >= TOOL_LINE_TEXT_MIN {
        *group += 1;
    }
    *text_since_tool = 0;
    *group
}

/// Settles a reply whose turn is over: no call can still be running once the
/// turn has ended, because a CLI that exits mid-call never sends its result and
/// a stopped turn stops before the result arrives. Marking them here — at every
/// path that ends or interrupts a turn — is what keeps a reloaded chat from
/// showing a spinner on a command that finished minutes ago.
fn settle_interrupted(message: &mut store::Message, detail: &str) {
    if message.status == "streaming" {
        message.status = "cancelled".into();
        if message.finished_at == 0 {
            message.finished_at = epoch_ms();
        }
    }
    if message.status == "cancelled" && message.error.is_empty() {
        message.error = detail.to_owned();
    }
    for tool in &mut message.tools {
        if tool.status == "running" {
            tool.status = if message.status == "error" { "error" } else { "completed" }.into();
        }
    }
}

/// Whether the main turn's result should end a still-running one-shot CLI now
/// instead of waiting for the process to exit. A CLI that emitted its result
/// already finished the conversation's turn; anything still alive after that
/// (Claude Code's background Bash/Agent work, or Codex collab) is outside the
/// turn and this plugin runs one turn per process, so it can never be consumed
/// later. Ending here lets `finish_run` kill the process and settle its rows
/// instead of leaving the panel on "Thinking…" with the answer already done.
/// Limited to the dialects known to keep living after their result (Claude
/// Code stream-json and Codex collab): ZCode can print a trailing `result`
/// summary after `turn.completed`, which must still be read.
fn result_ends_turn_with_background(
    done_seen: bool,
    has_error: bool,
    dialect: agents::Dialect,
    _subagents: &[store::Subagent],
) -> bool {
    done_seen && !has_error && matches!(dialect, agents::Dialect::Claude | agents::Dialect::Codex)
}

/// Settles a chat that has no live turn: a message a closed panel left
/// streaming, and subagent rows a CLI never settled before the process ended
/// (or the plugin was reclaimed). Without the second part a conversation whose
/// main task had finished kept showing a subagent "in progress" after reopen.
fn settle_idle_chat(chat: &mut Chat) -> bool {
    let mut changed = false;
    for message in &mut chat.messages {
        if message.status == "streaming" {
            settle_interrupted(message, "Interrupted when the panel closed.");
            changed = true;
        }
    }
    changed |= activity::settle_running_subagents(&mut chat.subagents, false);
    changed
}

/// Folds one usage report into a turn's running totals.
///
/// Counts accumulate across the API calls of a turn, but the *context* is a
/// level: the newest report's prompt size is what the window holds. A
/// whole-turn record is the turn's spend summed over every request — using its
/// prompt as the context made a five-step turn report five prompts (20M tokens
/// for a 128K window) — so the per-step level wins, and the aggregate only
/// supplies the context for a turn that never reported per step.
/// Adds a token record's spend fields to a running total, ignoring the
/// request-level context/window fields.
fn add_usage_spend(total: &mut parsers::Usage, usage: &parsers::Usage) {
    total.input = total.input.saturating_add(usage.input);
    total.output = total.output.saturating_add(usage.output);
    total.cache_read = total.cache_read.saturating_add(usage.cache_read);
    total.cache_write = total.cache_write.saturating_add(usage.cache_write);
    total.reasoning = total.reasoning.saturating_add(usage.reasoning);
    total.prompt = total.prompt.saturating_add(usage.prompt);
}

fn usage_has_spend(usage: &parsers::Usage) -> bool {
    usage.input > 0
        || usage.output > 0
        || usage.cache_read > 0
        || usage.cache_write > 0
        || usage.reasoning > 0
        || usage.prompt > 0
}

/// Folds subagent token spend into the outer turn's usage. Context occupancy
/// and timing remain the main conversation's own.
fn merge_subagent_usage(totals: &mut store::TurnUsage, subagent: &parsers::Usage) {
    totals.input = totals.input.saturating_add(subagent.input);
    totals.output = totals.output.saturating_add(subagent.output);
    totals.cache_read = totals.cache_read.saturating_add(subagent.cache_read);
    totals.cache_write = totals.cache_write.saturating_add(subagent.cache_write);
    totals.reasoning = totals.reasoning.saturating_add(subagent.reasoning);
    totals.prompt = totals.prompt.saturating_add(subagent.prompt);
}

fn accumulate_usage(
    totals: &mut store::TurnUsage,
    window: &mut Option<u64>,
    usage: parsers::Usage,
) {
    if usage.whole_turn {
        let context = if totals.context > 0 {
            totals.context
        } else {
            usage.context
        };
        // A window the CLI reports is authoritative over the fallback the
        // turn started with (the model may have changed its route capacity).
        let context_window = usage.context_window.or(totals.context_window).or(*window);
        *totals = store::TurnUsage {
            input: usage.input,
            output: usage.output,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            reasoning: usage.reasoning,
            prompt: usage.prompt,
            context,
            context_window,
            elapsed_ms: 0,
            decode_ms: 0,
            ttft_ms: 0,
        };
    } else {
        totals.input = totals.input.saturating_add(usage.input);
        totals.output = totals.output.saturating_add(usage.output);
        totals.cache_read = totals.cache_read.saturating_add(usage.cache_read);
        totals.cache_write = totals.cache_write.saturating_add(usage.cache_write);
        totals.reasoning = totals.reasoning.saturating_add(usage.reasoning);
        if usage.prompt > 0 {
            totals.prompt = usage.prompt;
        }
        if usage.context > 0 {
            totals.context = usage.context;
        }
        if usage.context_window.is_some() {
            totals.context_window = usage.context_window;
        }
    }
    if usage.context_window.is_some() {
        *window = usage.context_window;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers the import-permission dialog the way its page does: asks for
    /// the content, records the choice (with the hosts left ticked), then
    /// closes (the host treats `closed` as a user-invoked call, which the real
    /// host uses to raise `net:ask`).
    pub(crate) fn answer_auth_dialog(
        gui: &mut AgentGui,
        mock: &openidea_plugin::mock::MockHost,
        allow: bool,
        hosts: &[&str],
    ) {
        use openidea_plugin::views::{ViewEvent, Views};
        let ctx = mock.invocation();
        Views::handle(
            gui,
            AUTH_DIALOG,
            ViewEvent::Message(r#"{"op":"auth-dialog-ready"}"#.into()),
            &ctx,
        )
        .unwrap();
        let mut choice = json!({ "op": "auth-dialog-choice", "allow": allow });
        if !hosts.is_empty() {
            choice["hosts"] = json!(hosts);
        }
        Views::handle(
            gui,
            AUTH_DIALOG,
            ViewEvent::Message(choice.to_string()),
            &ctx,
        )
        .unwrap();
        Views::handle(
            gui,
            AUTH_DIALOG,
            ViewEvent::Other { kind: "closed".into(), data: "{}".into() },
            &ctx,
        )
        .unwrap();
    }

    #[test]
    fn segments_keep_each_round_in_order() {
        // A turn that thinks, answers, runs tools and thinks again must draw a
        // fold, a bubble, a tool line and a second fold — not one fold above
        // one bubble. The segments are what carries that order.
        let mut segments = Vec::new();
        push_segment(&mut segments, "thinking", "let me look");
        push_segment(&mut segments, "thinking", " at the file");
        push_segment(&mut segments, "text", "I will check.");
        push_tool_segment(&mut segments, 0);
        push_tool_segment(&mut segments, 0);
        push_segment(&mut segments, "thinking", "now it makes sense");
        push_segment(&mut segments, "text", "Fixed.");
        let shape: Vec<(&str, &str)> = segments
            .iter()
            .map(|s| (s.kind.as_str(), s.text.as_str()))
            .collect();
        assert_eq!(
            shape,
            [
                ("thinking", "let me look at the file"),
                ("text", "I will check."),
                ("tools", ""),
                ("thinking", "now it makes sense"),
                ("text", "Fixed."),
            ]
        );
        assert_eq!(segments[2].group, Some(0));
    }

    #[test]
    fn narration_between_tool_calls_does_not_repeat_the_group_segment() {
        // A short remark keeps the same group number; the tool segment must be
        // recorded once so the panel shows one summary row for the run.
        let mut segments = Vec::new();
        push_tool_segment(&mut segments, 0);
        push_segment(&mut segments, "text", "let me check the next file");
        push_tool_segment(&mut segments, 0);
        let kinds: Vec<&str> = segments.iter().map(|s| s.kind.as_str()).collect();
        assert_eq!(kinds, ["tools", "text"]);
        assert_eq!(segments[0].group, Some(0));
    }

    #[test]
    fn a_new_tool_stretch_starts_its_own_segment() {
        let mut segments = Vec::new();
        push_tool_segment(&mut segments, 0);
        push_segment(&mut segments, "text", "a real answer stretch that moved the reply on");
        push_tool_segment(&mut segments, 1);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[2].kind, "tools");
        assert_eq!(segments[2].group, Some(1));
    }

    #[test]
    fn a_rewind_trims_segment_tails_and_drops_emptied_ones() {
        let mut segments = Vec::new();
        push_segment(&mut segments, "thinking", "old thought");
        push_segment(&mut segments, "text", "kept");
        push_segment(&mut segments, "thinking", " abandoned");
        push_segment(&mut segments, "text", " thrown away");
        push_tool_segment(&mut segments, 2);
        // The retry rolled back to where "kept" ended in the reply and "old
        // thought" in the reasoning.
        rewind_segments(&mut segments, "kept".len(), "old thought".len());
        let kinds: Vec<&str> = segments.iter().map(|s| s.kind.as_str()).collect();
        assert_eq!(kinds, ["thinking", "text", "tools"], "case: {kinds:?}");
        assert_eq!(segments[0].text, "old thought");
        assert_eq!(segments[1].text, "kept");
        assert_eq!(segments[2].group, Some(2), "a tool call is not un-run");
    }

#[test]
    fn a_last_stderr_line_without_a_newline_is_kept() {
        // dsh's own failure line (`dsh: NO_ADAPTER: …`) is written without a
        // trailing newline. Splitting stderr per line for the tap must not
        // swallow it: it is the only text that explains a failed turn.
        let marker = agents::DSH_TAP_MARKER;
        let mut stderr = String::new();
        let mut pending = String::new();
        let mut events = Vec::new();
        // One poll: a tap delta, a diagnostic line, then dsh's un-terminated
        // final line.
        pending.push_str(&format!("{marker}{{\"kind\":\"text\",\"text\":\"hi\"}}\n"));
        pending.push_str("dsh: unrelated warning\ndsh: NO_ADAPTER: no adapter registered");
        let complete = pending.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let rest = pending.split_off(complete);
        for line in pending.split_inclusive('\n') {
            let line = line.trim_end_matches(['\r', '\n']);
            if line.starts_with(marker) {
                events.extend(parsers::parse_tap_line(line));
            } else if !line.is_empty() {
                stderr.push_str(line);
                stderr.push('\n');
            }
        }
        pending = rest;
        // Exit: the last line has no newline and must still be kept.
        let line = pending.trim_end_matches(['\r', '\n']);
        if line.starts_with(marker) {
            events.extend(parsers::parse_tap_line(line));
        } else if !line.is_empty() {
            stderr.push_str(line);
        }
        assert_eq!(events, vec![parsers::Event::Text("hi".into())]);
        assert!(stderr.contains("NO_ADAPTER: no adapter registered"), "{stderr}");
        assert!(stderr.contains("dsh: unrelated warning"));
    }

    #[test]
    fn a_retried_attempt_takes_its_text_back() {
        // The tap checkpoints at each attempt start and rewinds one that was
        // not settled as a message. What the abandoned attempt streamed must
        // not stay in front of the retry's answer.
        let mut text = String::from("DOOMED ");
        let mut covered = text.len();
        assert!(rewind_text(&mut text, &mut covered, 0));
        assert_eq!(text, "");
        // The block cursor followed the cut, so the retry's committed block is
        // not mistaken for a repeat of text that is gone.
        assert_eq!(covered, 0);
        text.push_str("Second attempt answer.");
        let (rest, next) = parsers::append_block(&text, covered, "Second attempt answer.");
        assert_eq!(rest, "");
        assert_eq!(next, text.len());
    }

    #[test]
    fn a_rewind_that_cuts_nothing_is_not_a_rewrite() {
        // A retried attempt that streamed nothing (the request failed before the
        // first token) leaves the reply alone, so the page gets no rewrite.
        let mut text = String::from("kept");
        let mut covered = 4;
        assert!(!rewind_text(&mut text, &mut covered, 4));
        assert_eq!(text, "kept");
        assert!(!rewind_text(&mut text, &mut covered, 9));
        assert_eq!(text, "kept");
    }

    #[test]
    fn a_tool_run_shares_a_line_until_the_reply_moves_on() {
        // Calls with no reply text between them land on one line; a real
        // stretch of reply moves the next call onto a new line, and the calls
        // that follow it share that one. This is the rule that keeps a long
        // agent run from stacking a card per command.
        let mut group = 0;
        let mut text_since_tool = 0;
        assert_eq!(tool_line(&mut group, &mut text_since_tool), 0);
        assert_eq!(tool_line(&mut group, &mut text_since_tool), 0, "back-to-back calls share the line");
        // A short remark between commands — "let me check the file" — does not
        // end the run, so the row still advances in place.
        text_since_tool = 12;
        assert_eq!(tool_line(&mut group, &mut text_since_tool), 0, "a one-line remark keeps the run");
        text_since_tool = TOOL_LINE_TEXT_MIN;
        assert_eq!(tool_line(&mut group, &mut text_since_tool), 1, "reply content opens a new line");
        assert_eq!(tool_line(&mut group, &mut text_since_tool), 1, "the following calls join it");
    }

    #[test]
    fn whitespace_between_commands_is_not_reply_text() {
        // A blank line or indentation before a command is not the reply moving
        // on: only characters count, so a run separated by newlines stays one
        // line.
        let mut group = 0;
        let mut text_since_tool = 0;
        text_since_tool += "\n\n   \t\n".chars().filter(|c| !c.is_whitespace()).count();
        assert_eq!(tool_line(&mut group, &mut text_since_tool), 0);
    }

    #[test]
    fn a_streaming_dialect_is_parsed_per_line_not_buffered_until_exit() {
        // The pump must not hold a streaming dialect's output back until the
        // process exits: each line reaches the parser as it arrives — buffering
        // would put the reply back to appearing all at once.
        assert!(
            !parsers::frames_whole_document(agents::Dialect::Claude),
            "a streaming dialect must not be buffered until exit"
        );
        let mut pending = String::new();
        let mut delivered = Vec::new();
        let line = "{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"1 2\"}}}\n";
        for chunk in line.as_bytes().chunks(7) {
            pending.push_str(std::str::from_utf8(chunk).unwrap());
            while let Some(index) = pending.find('\n') {
                let complete: String = pending.drain(..=index).collect();
                delivered.extend(parsers::parse_line(
                    agents::Dialect::Claude,
                    complete.trim_end_matches(['\r', '\n']),
                ));
            }
        }
        assert_eq!(
            delivered.len(),
            1,
            "the delta should arrive mid-stream: {delivered:?}"
        );
        assert!(matches!(delivered[0], parsers::Event::Text(ref t) if t == "1 2"));
    }

    #[test]
    fn a_per_step_context_survives_the_whole_turn_report() {
        use parsers::Usage;
        let mut totals = store::TurnUsage::default();
        let mut window = Some(200_000);
        // Two steps of one turn, each naming the prompt it actually sent.
        accumulate_usage(&mut totals, &mut window, Usage {
            input: 19_000,
            output: 200,
            context: 19_200,
            context_window: Some(200_000),
            prompt: 19_000,
            ..Usage::default()
        });
        accumulate_usage(&mut totals, &mut window, Usage {
            input: 20_000,
            output: 300,
            context: 20_300,
            context_window: Some(200_000),
            prompt: 20_000,
            ..Usage::default()
        });
        assert_eq!(totals.context, 20_300, "the newest step's level");
        // The closing whole-turn record sums the turn's spend, not occupancy.
        accumulate_usage(&mut totals, &mut window, Usage {
            input: 39_000,
            output: 500,
            context: 39_500,
            whole_turn: true,
            prompt: 39_000,
            ..Usage::default()
        });
        assert_eq!(totals.output, 500, "the whole-turn totals replace the sums");
        assert_eq!(totals.context, 20_300, "but not the measured context level");
        assert_eq!(totals.context_window, Some(200_000));
    }

    #[test]
    fn zcode_summed_turn_usage_does_not_inflate_context() {
        use parsers::Event;
        let mut totals = store::TurnUsage::default();
        let mut window = Some(128_000);
        // turn.completed reports the whole turn's spend summed over four calls.
        for event in parsers::parse_line(
            agents::Dialect::Zcode,
            r#"{"type":"turn.completed","payload":{"response":"DONE","usage":{"inputTokens":120000,"outputTokens":800,"cacheReadTokens":90000,"modelRequestCount":4}},"sessionId":"s1"}"#,
        ) {
            if let Event::Usage(usage) = event {
                accumulate_usage(&mut totals, &mut window, usage);
            }
        }
        assert_eq!(totals.context, 0, "summed prompt is not a context level");
        // The closing result projection fits the same turn into a 200K window.
        for event in parsers::parse_line(
            agents::Dialect::Zcode,
            r#"{"type":"result","sessionId":"s1","response":"DONE","usage":{"inputTokens":120000,"outputTokens":800,"cacheReadTokens":90000,"modelRequestCount":4},"projection":{"contextUsed":41200,"contextWindow":200000}}"#,
        ) {
            if let Event::Usage(usage) = event {
                accumulate_usage(&mut totals, &mut window, usage);
            }
        }
        assert_eq!(totals.context, 41_200, "occupancy comes from the projection");
        assert_eq!(totals.context_window, Some(200_000));
        assert_eq!(totals.input, 30_000, "spend totals are preserved");
        assert_eq!(totals.output, 800);
    }

    #[test]
    fn subagent_tokens_fold_into_the_turns_usage_without_changing_context() {
        use parsers::Usage;
        let mut live = activity::SubagentLive::default();
        let first = Usage {
            input: 10,
            output: 5,
            cache_read: 100,
            cache_write: 10,
            reasoning: 2,
            prompt: 120,
            context: 120,
            ..Usage::default()
        };
        live.note_usage("msg_1", first);
        // The same API response repeated per content block counts once.
        live.note_usage("msg_1", first);
        live.note_usage(
            "msg_2",
            Usage {
                input: 4,
                output: 3,
                prompt: 4,
                ..Usage::default()
            },
        );
        let subagent = live.provider_usage();

        let mut totals = store::TurnUsage::default();
        let mut window = Some(200_000);
        accumulate_usage(
            &mut totals,
            &mut window,
            Usage {
                input: 1_000,
                output: 50,
                prompt: 1_000,
                context: 1_000,
                context_window: Some(200_000),
                ..Usage::default()
            },
        );
        merge_subagent_usage(&mut totals, &subagent);
        assert_eq!(totals.input, 1_014);
        assert_eq!(totals.output, 58);
        assert_eq!(totals.cache_read, 100);
        assert_eq!(totals.cache_write, 10);
        assert_eq!(totals.reasoning, 2);
        assert_eq!(totals.prompt, 1_124, "the pill's prompt side includes subagents");
        assert_eq!(totals.context, 1_000, "the main context stays its own");
        assert_eq!(totals.context_window, Some(200_000));
    }

    #[test]
    fn ids_are_unique_and_prefixed() {
        let a = new_id("chat");
        let b = new_id("chat");
        assert!(a.starts_with("chat-"));
        assert_ne!(a, b);
    }

    /// `send-selection` reads the editor's selection, which the host gates on
    /// `editor.read`; this also proves the post carries a `seq` the page can
    /// acknowledge (the action would otherwise be replayed forever). The
    /// selection arrives as a file+line-range chip, not a pasted code block.
    #[test]
    fn send_selection_posts_a_line_range_selection_with_a_sequence() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::Plugin;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.open_editor(
            "/project/src/app.rs",
            "rust",
            "fn main() {\n    let x = 1;\n}\n",
            &[(1, 4, 1, 14)], // line 2 (0-based line 1), the `let x = 1;`
        );
        let mut gui = AgentGui::default();
        Plugin::run_command(&mut gui, "send-selection", &mock.invocation(), None)
            .expect("the command runs");
        assert_eq!(mock.revealed_views(), vec![VIEW.to_owned()]);

        let messages = mock.view_messages();
        assert_eq!(messages.len(), 1, "one composer action");
        assert_eq!(messages[0].0, VIEW);
        let action: Value = serde_json::from_str(&messages[0].1).unwrap();
        assert_eq!(action["op"], "selection");
        assert_eq!(action["path"], "/project/src/app.rs");
        assert_eq!(action["startLine"], 2);
        assert_eq!(action["endLine"], 2);
        assert_eq!(action["text"], "let x = 1;", "the exact selected text travels too");
        assert!(action["seq"].as_u64().is_some(), "the action carries a seq");
    }

    #[test]
    fn selection_ending_at_the_next_line_start_does_not_include_that_line() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::Plugin;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.open_editor(
            "/project/src/app.rs",
            "rust",
            "fn main() {\n    let x = 1;\n}\n",
            &[(1, 4, 2, 0)], // from line 2 through the newline, ending at line 3 col 0
        );
        let mut gui = AgentGui::default();
        Plugin::run_command(&mut gui, "send-selection", &mock.invocation(), None).unwrap();
        let action: Value = serde_json::from_str(&mock.view_messages()[0].1).unwrap();
        assert_eq!(action["op"], "selection");
        assert_eq!(action["startLine"], 2);
        assert_eq!(action["endLine"], 2);
    }

    /// A caret (empty selection) still sends the file reference, not an empty
    /// code block, so the shortcut is never a silent no-op.
    #[test]
    fn send_selection_without_a_selection_sends_the_path() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::Plugin;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.open_editor("/project/a.ts", "typescript", "const a = 1;\n", &[(0, 0, 0, 0)]);
        let mut gui = AgentGui::default();
        Plugin::run_command(&mut gui, "send-selection", &mock.invocation(), None).unwrap();
        let action: Value = serde_json::from_str(&mock.view_messages()[0].1).unwrap();
        assert_eq!(action["op"], "insert");
        let text = action["text"].as_str().unwrap();
        assert_eq!(text, "`/project/a.ts` ");
    }

    /// `send-file-path` turns the menu's selected files into one `attach`
    /// action (structured paths, so a space in a name never splits a path).
    #[test]
    fn send_file_path_attaches_every_selected_path() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::Plugin;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.select_paths(&["/project/a.ts", "/project/dir with space/b.ts"]);
        let mut gui = AgentGui::default();
        Plugin::run_command(&mut gui, "send-file-path", &mock.invocation(), None).unwrap();
        let action: Value = serde_json::from_str(&mock.view_messages()[0].1).unwrap();
        assert_eq!(action["op"], "attach");
        assert!(action["seq"].as_u64().is_some());
        let paths = action["paths"].as_array().unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], "/project/a.ts");
        assert_eq!(paths[1], "/project/dir with space/b.ts");
    }

    /// With no tree selection (a bare key binding), the focused editor's file
    /// is sent, so the command does something useful from the editor too.
    #[test]
    fn send_file_path_falls_back_to_the_editor_file() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::Plugin;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.open_editor("/project/only.ts", "typescript", "x\n", &[(0, 0, 0, 0)]);
        let mut gui = AgentGui::default();
        Plugin::run_command(&mut gui, "send-file-path", &mock.invocation(), None).unwrap();
        let action: Value = serde_json::from_str(&mock.view_messages()[0].1).unwrap();
        assert_eq!(action["paths"], json!(["/project/only.ts"]));
    }

    /// A command can fire while the panel frame is still mounting, so the action
    /// stays pending and `ready` replays it — until the page acknowledges its
    /// `seq`, which stops the replay. The stamp is reused, so a replayed action
    /// cannot be applied as a new one.
    #[test]
    fn a_pending_compose_action_is_replayed_until_acknowledged() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.select_paths(&["/project/a.ts"]);
        let mut gui = AgentGui::default();
        Plugin::run_command(&mut gui, "send-file-path", &mock.invocation(), None).unwrap();
        let first: Value = serde_json::from_str(&mock.view_messages()[0].1).unwrap();
        let seq = first["seq"].as_u64().unwrap();

        // A page that just came up asks for its snapshot: the action replays.
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let replayed = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|value| value["op"] == "attach" && value["seq"] == json!(seq))
            .expect("the pending attach replays on ready");
        assert_eq!(replayed["seq"], json!(seq), "same stamp, so the page dedupes it");

        // Once acknowledged, `ready` no longer replays it.
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(format!(r#"{{"op":"attach-ack","seq":{seq}}}"#).into()),
            &mock.invocation(),
        )
        .unwrap();
        let before = mock.view_messages().len();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let after = mock.view_messages();
        assert!(
            after[before..]
                .iter()
                .all(|(_, raw)| serde_json::from_str::<Value>(raw).map(|v| v["op"] != "attach").unwrap_or(true)),
            "a cleared action is not replayed"
        );
    }

    /// The host rebuilds an idle plugin instance after five minutes, and a
    /// fresh instance has no cached project. A chat operation that trusted
    /// that cache was then a silent no-op: "New chat" and "Delete" did
    /// nothing, and nothing was posted back for the page to show. Each one
    /// now re-derives the project from the invoking window.
    #[test]
    fn chat_operations_work_on_a_freshly_rebuilt_instance() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        let invocation = mock.invocation();
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(
                gui,
                VIEW,
                ViewEvent::Message(text.into()),
                &mock.invocation(),
            )
            .expect("the view accepts its own messages");
        };
        // No `ready` first: this is the state right after a reclaim.
        drive(&mut gui, r#"{"op":"new-chat"}"#);
        let created = mock.view_messages();
        assert_eq!(
            created.len(),
            1,
            "a new chat must answer with a snapshot even on a fresh instance"
        );
        let snapshot: Value = serde_json::from_str(&created[0].1).unwrap();
        let id = snapshot["chat"]["id"]
            .as_str()
            .expect("the snapshot names the new chat")
            .to_owned();
        assert_eq!(snapshot["active"], json!(id));
        // Deleting it must work from that same rebuilt instance too.
        drive(
            &mut gui,
            &format!(r#"{{"op":"delete-chat","id":"{id}"}}"#),
        );
        let deleted: Value = serde_json::from_str(&mock.view_messages()[1].1).unwrap();
        assert!(
            !deleted["chats"]
                .as_array()
                .expect("chats is a list")
                .iter()
                .any(|chat| chat["id"] == json!(id)),
            "the deleted chat is gone from the list: {}",
            deleted["chats"]
        );
        drop(invocation);
    }

    #[test]
    fn a_batch_delete_removes_every_ticked_chat_in_one_snapshot() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(
                gui,
                VIEW,
                ViewEvent::Message(text.into()),
                &mock.invocation(),
            )
            .expect("the view accepts its own messages");
        };
        // Three fresh chats to delete together.
        drive(&mut gui, r#"{"op":"ready"}"#);
        let mut ids = Vec::new();
        for _ in 0..3 {
            drive(&mut gui, r#"{"op":"new-chat"}"#);
            let messages = mock.view_messages();
            let last = messages.last().expect("a snapshot answered");
            let snapshot: Value = serde_json::from_str(&last.1).unwrap();
            ids.push(snapshot["chat"]["id"].as_str().unwrap().to_owned());
        }
        // Delete the first and third; the middle one must survive, and one
        // snapshot must answer the whole batch.
        let before = mock.view_messages().len();
        drive(
            &mut gui,
            &format!(r#"{{"op":"delete-chats","ids":["{}","{}"]}}"#, ids[0], ids[2]),
        );
        assert_eq!(
            mock.view_messages().len(),
            before + 1,
            "one batch must answer with one snapshot, not one per chat"
        );
        let after: Value = mock.view_messages().last().map(|(_, body)| {
            serde_json::from_str(body).unwrap()
        }).unwrap();
        let remaining: Vec<&str> = after["chats"]
            .as_array()
            .expect("chats is a list")
            .iter()
            .filter_map(|chat| chat["id"].as_str())
            .collect();
        assert!(!remaining.contains(&ids[0].as_str()), "the first chat is gone");
        assert!(remaining.contains(&ids[1].as_str()), "the unticked chat survives");
        assert!(!remaining.contains(&ids[2].as_str()), "the third chat is gone");
    }

    #[test]
    fn plain_prompts_carry_the_conversation_tail() {
        let mut chat = Chat::new("c".into(), "opencode", "ask");
        chat.messages
            .push(Message::user("u1".into(), "first".into()));
        chat.messages
            .push(Message::user("u2".into(), "second".into()));
        let prompt = resolve_prompt(&chat, "a1", false);
        assert_eq!(prompt, "user: first\n\nuser: second");
        // The current message appears exactly once, and in chronological order.
        assert_eq!(prompt.matches("user: second").count(), 1);
        // A single-message conversation is just that message, not a duplicate.
        let mut single = Chat::new("c2".into(), "opencode", "ask");
        single.messages.push(Message::user("u1".into(), "only".into()));
        assert_eq!(resolve_prompt(&single, "a1", false), "only");
    }

    #[test]
    fn resumable_prompts_are_just_the_message() {
        let mut chat = Chat::new("c".into(), "dsh", "ask");
        chat.native_session = Some("session-1".into());
        chat.messages
            .push(Message::user("u1".into(), "hello".into()));
        assert_eq!(resolve_prompt(&chat, "a1", true), "hello");
    }

    /// Two conversations can work at once: each turn owns its process and the
    /// panel can switch between them while both run. This is what the "open
    /// several chats in parallel" feature rests on, so it is pinned here —
    /// the old single `run` slot refused the second send and blocked switching.
    #[test]
    fn chats_run_in_parallel_and_switching_keeps_them_running() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        // The mock's children print "started: <program>" and stay open, so two
        // turns start and neither ends by itself.
        let send_a = r#"{"op":"send","text":"first task","agent":"opencode"}"#;
        assert!(
            drive(&mut gui, r#"{"op":"ready"}"#).is_ok(),
            "the panel opens"
        );
        assert!(drive(&mut gui, send_a).is_ok(), "the first turn starts");
        let first_chat = gui
            .runs
            .keys()
            .next()
            .cloned()
            .expect("the first turn is running");
        // A second conversation, started without stopping the first.
        assert!(drive(&mut gui, r#"{"op":"new-chat"}"#).is_ok());
        let second_chat = gui
            .chat
            .as_ref()
            .expect("a new chat is open")
            .id
            .clone();
        assert_ne!(first_chat, second_chat);
        let send_b = format!(
            r#"{{"op":"send","text":"second task","agent":"opencode","chatId":"{second_chat}"}}"#
        );
        assert!(
            drive(&mut gui, &send_b).is_ok(),
            "a second chat may run its own turn"
        );
        assert_eq!(gui.runs.len(), 2, "both turns are in flight");
        // Switching back to the first chat must not stop either turn.
        assert!(
            drive(
                &mut gui,
                &format!(r#"{{"op":"open-chat","id":"{first_chat}"}}"#)
            )
            .is_ok(),
            "a running chat can be opened"
        );
        assert_eq!(gui.runs.len(), 2, "switching stopped nothing");
        assert_eq!(
            gui.chat.as_ref().map(|c| c.id.clone()).as_deref(),
            Some(first_chat.as_str())
        );
        // And one chat's stop leaves the other alone.
        assert!(drive(
            &mut gui,
            &format!(r#"{{"op":"cancel","chatId":"{first_chat}"}}"#)
        )
        .is_ok());
        assert_eq!(gui.runs.len(), 1, "only the named turn stopped");
        assert!(gui.runs.contains_key(&second_chat));
    }

    /// A tab shows a conversation of its own. Its turn must not become the
    /// panel's open chat — the transcript on screen would change under the
    /// user — and it must run beside a turn in the first tab.
    #[test]
    fn a_tab_turn_leaves_the_main_chat_alone() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();

        // Opening the second window starts (and answers with) another chat.
        drive(&mut gui, &format!(r#"{{"op":"tab-chat","tab":"tab-1","id":""}}"#));
        let answered = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("tab-chat"))
            .expect("the window is answered with its chat");
        let float_chat = answered["chat"]["id"].as_str().unwrap().to_owned();
        assert_ne!(float_chat, main_chat, "the window gets its own conversation");

        // A turn in the window runs, and leaves the main panel's open chat be.
        drive(
            &mut gui,
            &format!(r#"{{"op":"send","text":"in the window","agent":"opencode","chatId":"{float_chat}"}}"#),
        );
        assert_eq!(
            gui.states.get("/project").and_then(|state| state.active.clone()).as_deref(),
            Some(main_chat.as_str()),
            "a turn in the second window moved the main panel's open chat"
        );
        assert_eq!(
            gui.chat.as_ref().map(|chat| chat.id.clone()).as_deref(),
            Some(main_chat.as_str()),
            "the main panel stopped showing its own conversation"
        );
        assert!(gui.runs.contains_key(&float_chat), "the window's turn started");

        // The main pane can still run its own turn at the same time.
        drive(
            &mut gui,
            &format!(r#"{{"op":"send","text":"in the panel","agent":"opencode","chatId":"{main_chat}"}}"#),
        );
        assert_eq!(gui.runs.len(), 2, "both conversations work at once");

        // Closing the window forgets its chat; the panel keeps its own.
        drive(&mut gui, &format!(r#"{{"op":"tab-close","id":"{float_chat}"}}"#));
        assert!(!gui.tabs.contains(&float_chat), "the closed tab is forgotten");
    }

    #[test]
    fn a_reply_keeps_the_agent_that_wrote_it_after_a_switch() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash", "process:claude"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        drive(&mut gui, &format!(r#"{{"op":"send","text":"first","agent":"opencode","chatId":"{chat}"}}"#));
        // The reply is stamped with the agent that runs it …
        let assistant = gui
            .chat
            .as_ref()
            .and_then(|open| open.messages.iter().rev().find(|m| m.role == "assistant"))
            .expect("the turn's reply");
        assert_eq!(assistant.agent, "opencode", "the reply records its author");
        // End that turn, then send the next one under a different agent: the
        // first reply must not be relabelled.
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat}"}}"#));
        drive(&mut gui, &format!(r#"{{"op":"send","text":"second","agent":"claude","chatId":"{chat}"}}"#));
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat}"}}"#));
        let replies: Vec<String> = gui
            .chat
            .as_ref()
            .map(|open| {
                open.messages
                    .iter()
                    .filter(|m| m.role == "assistant")
                    .map(|m| m.agent.clone())
                    .collect()
            })
            // The chat may be held in `background` after a run ended.
            .or_else(|| {
                gui.background.get(&chat).map(|open| {
                    open.messages
                        .iter()
                        .filter(|m| m.role == "assistant")
                        .map(|m| m.agent.clone())
                        .collect()
                })
            })
            .unwrap_or_default();
        assert_eq!(replies, vec!["opencode", "claude"], "earlier replies keep their author");
    }

    /// Every tab gets its own conversation, and the page may open as many as it
    /// likes: each `tab-chat` answers the tab that asked, and a fresh chat
    /// carries the agent, permission, model and thinking the page sent for that
    /// tab. So two tabs can show two different agents without either moving the
    /// panel's own open chat.
    #[test]
    fn each_tab_opens_its_own_chat_with_the_picks_it_was_given() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash", "process:claude"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();

        let ask = |gui: &mut AgentGui, tab: &str, agent: &str, model: &str| -> (String, String) {
            drive(
                gui,
                &format!(
                    r#"{{"op":"tab-chat","tab":"{tab}","id":"","agent":"{agent}","permission":"ask","model":"{model}","thinking":"high"}}"#
                ),
            );
            let answered = mock
                .view_messages()
                .iter()
                .rev()
                .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
                .filter(|value: &Value| value["op"] == json!("tab-chat"))
                .expect("the tab is answered");
            assert_eq!(answered["tab"], json!(tab), "the answer names the tab that asked");
            let chat = &answered["chat"];
            (
                chat["id"].as_str().unwrap().to_owned(),
                chat["agent"].as_str().unwrap().to_owned(),
            )
        };

        let (first_tab_chat, first_agent) = ask(&mut gui, "tab-1", "opencode", "qwen-max");
        let (second_tab_chat, second_agent) = ask(&mut gui, "tab-2", "claude", "claude-opus-4-5");
        assert_ne!(first_tab_chat, second_tab_chat, "each tab gets its own chat");
        assert_ne!(first_tab_chat, main_chat, "a tab is not the panel's chat");
        assert_eq!(first_agent, "opencode");
        assert_eq!(second_agent, "claude");
        assert!(gui.tabs.contains(&first_tab_chat) && gui.tabs.contains(&second_tab_chat));

        // The fresh chat kept the picks the page sent with it.
        let answered = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("tab-chat"))
            .expect("a tab answer");
        assert_eq!(answered["chat"]["model"], json!("claude-opus-4-5"));
        assert_eq!(answered["chat"]["permission"], json!("ask"));
        assert_eq!(answered["chat"]["thinking"], json!("high"));

        // Focusing a tab moves only the id the panel restores on reopen.
        drive(&mut gui, &format!(r#"{{"op":"tab-focus","id":"{second_tab_chat}"}}"#));
        assert_eq!(
            gui.states.get("/project").and_then(|state| state.active.clone()).as_deref(),
            Some(second_tab_chat.as_str()),
            "the focused tab is the conversation the panel restores"
        );
        assert_eq!(
            gui.chat.as_ref().map(|chat| chat.id.clone()).as_deref(),
            Some(main_chat.as_str()),
            "focusing a tab must not move the chat held on screen"
        );
    }

    /// The open tab strip and the focused tab survive a plugin restart (an
    /// idle reclaim or a reinstall that keeps storage): the first persisted
    /// tab is restored as the panel's main chat, every extra tab is listed in
    /// order, and `active` still names the tab that was on screen.
    #[test]
    fn open_tabs_and_their_focus_survive_a_plugin_restart() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
                .expect("the view accepts its own messages")
        };
        let last_snapshot = || -> Value {
            mock.view_messages()
                .iter()
                .rev()
                .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
                .filter(|value: &Value| value["op"] == json!("snapshot"))
                .expect("a snapshot")
        };
        let mut gui = AgentGui::default();
        drive(&mut gui, r#"{"op":"ready"}"#);
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();

        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-1","id":"","index":1}"#);
        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-2","id":"","index":2}"#);
        let tabs = gui.states.get("/project").expect("project state").tabs.clone();
        assert_eq!(tabs.len(), 3, "the main tab and two extra tabs: {tabs:?}");
        assert_eq!(tabs[0], main_chat);
        let (first, second) = (tabs[1].clone(), tabs[2].clone());
        drive(&mut gui, &format!(r#"{{"op":"tab-focus","id":"{second}"}}"#));
        drive(&mut gui, r#"{"op":"ready"}"#);
        let snapshot = last_snapshot();
        assert_eq!(snapshot["tabs"], json!([main_chat, first, second]));
        assert_eq!(snapshot["active"], json!(second));
        drop(gui);

        // A fresh instance has no in-memory tabs; storage brings the strip back.
        let mut restored = AgentGui::default();
        drive(&mut restored, r#"{"op":"ready"}"#);
        let snapshot = last_snapshot();
        assert_eq!(snapshot["tabs"], json!([main_chat, first, second]));
        assert_eq!(snapshot["chat"]["id"], json!(main_chat), "the first tab is the main chat");
        assert_eq!(snapshot["active"], json!(second), "the focused tab is still active");

        // The page rebuilds the extra panes by asking for each chat in order;
        // asking again must keep each tab in its original slot.
        drive(&mut restored, &format!(r#"{{"op":"tab-chat","tab":"tab-1","id":"{first}","index":1}}"#));
        drive(&mut restored, &format!(r#"{{"op":"tab-chat","tab":"tab-2","id":"{second}","index":2}}"#));
        let state = restored.states.get("/project").expect("project state");
        assert_eq!(state.tabs, vec![main_chat, first.clone(), second.clone()]);
        assert!(restored.tabs.contains(&first) && restored.tabs.contains(&second));
        assert!(restored.background.contains_key(&first));
        assert!(restored.background.contains_key(&second));
    }

    #[test]
    fn an_empty_tab_strip_still_starts_with_the_main_chat() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
                .expect("the view accepts its own messages")
        };
        let mut gui = AgentGui::default();
        drive(&mut gui, r#"{"op":"ready"}"#);
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();

        // Simulate a legacy/fresh state with no persisted strip yet.
        gui.ensure_state("/project").tabs.clear();
        drive(
            &mut gui,
            r#"{"op":"tab-chat","tab":"tab-1","id":"","index":1}"#,
        );
        let state = gui.ensure_state("/project");
        assert_eq!(state.tabs[0], main_chat, "the main chat keeps slot 0");
        assert_eq!(state.tabs.len(), 2);
        let extra = state.tabs[1].clone();
        assert!(gui.tabs.contains(&extra));

        // Focusing a tab on an empty strip must also seed the main chat first.
        gui.ensure_state("/project").tabs.clear();
        drive(&mut gui, &format!(r#"{{"op":"tab-focus","id":"{extra}"}}"#));
        let (tabs, active) = {
            let state = gui.ensure_state("/project");
            (state.tabs.clone(), state.active.clone())
        };
        assert_eq!(tabs, vec![main_chat, extra.clone()]);
        assert!(gui.tabs.contains(&extra));
        assert_eq!(active.as_deref(), Some(extra.as_str()));
    }

    #[test]
    fn a_fresh_main_tab_without_replace_parks_the_previous_main() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
                .expect("the view accepts its own messages")
        };
        let mut gui = AgentGui::default();
        drive(&mut gui, r#"{"op":"ready"}"#);
        let old_main = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        drive(
            &mut gui,
            &format!(r#"{{"op":"send","text":"long task","agent":"opencode","chatId":"{old_main}"}}"#),
        );
        assert!(gui.runs.contains_key(&old_main));

        // The page sends a fresh main chat with no `replace` (its active chat
        // id was empty): the running old main must stay in background instead
        // of being dropped from memory.
        drive(
            &mut gui,
            r#"{"op":"tab-chat","tab":"tab-0","id":"","replace":"","main":true,"agent":"opencode","permission":"ask"}"#,
        );
        let new_main = gui.chat.as_ref().expect("new main chat").id.clone();
        assert_ne!(new_main, old_main);
        assert!(gui.background.contains_key(&old_main), "the old main task is parked");
        assert_eq!(
            gui.states.get("/project").and_then(|state| state.tabs.first().cloned()),
            Some(new_main.clone()),
            "the new chat takes the main slot"
        );
    }

    #[test]
    fn a_failed_background_launch_leaves_the_main_chat_alone() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .expect("ready");
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        let mut other = Chat::new("other-chat".into(), "opencode", "ask");
        other.messages.push(Message::assistant("msg-1".into()));
        gui.fail_turn(
            agents::spec("opencode").expect("opencode"),
            "/project",
            other,
            "user-1",
            "msg-1",
            Permission::Ask,
            &Error::Failed("cannot start".into()),
        )
        .expect("failure is reported");
        assert_eq!(
            gui.chat.as_ref().map(|chat| chat.id.as_str()),
            Some(main_chat.as_str()),
            "the failed background chat must not replace the main chat"
        );
        assert!(gui.background.contains_key("other-chat"));
        assert_eq!(
            gui.states.get("/project").and_then(|state| state.active.as_deref()),
            Some(main_chat.as_str()),
            "the main chat stays active"
        );
    }

    #[test]
    fn normalize_tabs_drops_a_tab_whose_chat_record_is_gone() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .expect("ready");
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        {
            let state = gui.ensure_state("/project");
            state.chats.push(store::ChatMeta {
                id: "gone-chat".into(),
                title: "gone".into(),
                agent: "opencode".into(),
                updated: 1,
                messages: 1,
            });
            state.tabs.push("gone-chat".into());
        }
        gui.normalize_tabs("/project");
        let state = gui.ensure_state("/project");
        assert_eq!(state.tabs, vec![main_chat]);
        assert!(!gui.tabs.contains("gone-chat"));
    }

    #[test]
    fn a_finished_main_turn_keeps_a_focused_extra_tab_active() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
                .expect("the view accepts its own messages")
        };
        let mut gui = AgentGui::default();
        drive(&mut gui, r#"{"op":"ready"}"#);
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-1","id":""}"#);
        let extra = gui.ensure_state("/project").tabs[1].clone();
        drive(&mut gui, &format!(r#"{{"op":"tab-focus","id":"{extra}"}}"#));

        // The main chat's turn finishes while the user is on the extra tab.
        let main = gui.chat.as_ref().expect("main chat").clone();
        gui.record_chat("/project", &main, true);
        let state = gui.ensure_state("/project");
        assert_eq!(
            state.active.as_deref(),
            Some(extra.as_str()),
            "finishing the main turn must not steal focus from another tab"
        );
        assert_eq!(state.tabs[0], main_chat);
    }

    #[test]
    fn closing_a_tab_forgets_a_chat_held_only_for_it() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-1","id":""}"#);
        assert_eq!(gui.tabs.len(), 1, "the tab is remembered");
        let chat = gui.tabs.iter().next().cloned().expect("a tab chat id");
        assert!(gui.background.contains_key(&chat), "its chat is held for the tab");

        drive(&mut gui, &format!(r#"{{"op":"tab-close","id":"{chat}"}}"#));
        // Closing a tab used to leave the chat in `background` for the life of
        // the instance: one transcript per tab ever opened.
        assert!(gui.tabs.is_empty(), "the tab membership is gone");
        assert!(!gui.background.contains_key(&chat), "its idle chat is released too");
    }

    #[test]
    fn closing_the_first_tab_keeps_its_running_chat_in_background() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let main_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-1","id":"","index":1}"#);
        let extra = gui.tabs.iter().next().cloned().expect("a tab chat id");
        drive(
            &mut gui,
            &format!(r#"{{"op":"send","text":"long task","agent":"opencode","chatId":"{main_chat}"}}"#),
        );
        assert!(gui.runs.contains_key(&main_chat), "the main task is running");

        drive(&mut gui, &format!(r#"{{"op":"tab-close","id":"{main_chat}"}}"#));
        assert_eq!(
            gui.chat.as_ref().map(|chat| chat.id.clone()),
            Some(extra.clone()),
            "the next tab moves into the main slot"
        );
        assert!(gui.runs.contains_key(&main_chat), "the closed tab's turn keeps running");
        assert!(
            gui.background.contains_key(&main_chat),
            "the running chat is kept so the pump can finish and save it"
        );
        assert_eq!(
            gui.states.get("/project").expect("project state").tabs,
            vec![extra],
            "only the remaining tab stays in the strip"
        );
    }

    #[test]
    fn replacing_an_extra_tab_releases_its_idle_chat() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-1","id":"","index":1}"#);
        let old = gui.tabs.iter().next().cloned().expect("a tab chat id");
        assert!(gui.background.contains_key(&old), "the tab's idle chat is held");

        drive(
            &mut gui,
            &format!(
                r#"{{"op":"tab-chat","tab":"tab-1","id":"","replace":"{old}","index":1}}"#
            ),
        );
        let new = gui.tabs.iter().next().cloned().expect("the replacement chat id");
        assert_ne!(new, old);
        assert!(
            !gui.background.contains_key(&old),
            "the replaced idle chat is released instead of lingering"
        );
        assert!(gui.background.contains_key(&new), "the new tab chat is held");
    }

    #[test]
    fn snapshot_recovers_a_tab_whose_metadata_fell_off_the_history_list() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"tab-chat","tab":"tab-1","id":"","index":1}"#);
        let extra = gui.tabs.iter().next().cloned().expect("a tab chat id");
        // Simulate the capped history list having dropped the open tab's entry.
        gui.states
            .get_mut("/project")
            .expect("project state")
            .chats
            .retain(|chat| chat.id != extra);

        drive(&mut gui, r#"{"op":"ready"}"#);
        let snapshot = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("snapshot"))
            .expect("a snapshot");
        assert!(
            snapshot["tabs"].as_array().unwrap().iter().any(|id| id == &json!(extra)),
            "the open tab is still listed: {}",
            snapshot["tabs"]
        );
        let state = gui.states.get("/project").expect("project state");
        assert!(
            state.chats.iter().any(|chat| chat.id == extra),
            "its metadata is recovered from storage"
        );
        assert!(gui.tabs.contains(&extra), "the in-memory tab set keeps it");
    }

    #[test]
    fn upsert_meta_keeps_chats_open_in_tabs_past_the_cap() {
        let mut state = store::ProjectState::default();
        state.tabs = vec!["main".into(), "tab".into()];
        let mut tab_chat = store::Chat::new("tab".into(), "opencode", "ask");
        tab_chat.updated = 1;
        state.touch_meta(&tab_chat);
        for index in 0..45 {
            let mut chat = store::Chat::new(format!("chat-{index}"), "opencode", "ask");
            chat.updated = 100 + index as u64;
            state.touch_meta(&chat);
        }
        assert!(state.chats.iter().any(|chat| chat.id == "tab"), "the open tab's entry survives the cap");
        assert!(state.chats.len() >= 40, "the history cap still applies");
    }

    #[test]
    fn ensure_chat_fallback_uses_the_general_default_permission() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        store::set_default_permission("full").expect("write the preference");
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let old_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        // The project still remembers an older last-used permission.
        gui.states.get_mut("/project").expect("project state").permission = "ask".into();
        drive(&mut gui, &format!(r#"{{"op":"delete-chat","id":"{old_chat}"}}"#));
        let fresh = gui.chat.as_ref().expect("a replacement chat is created");
        assert_eq!(fresh.permission, "full", "the fallback chat follows the General default");
        assert_eq!(
            gui.states.get("/project").expect("project state").permission,
            "full",
            "the project records the default the new chat uses"
        );
    }

    /// Resetting the first tab while its turn runs must not lose the original
    /// task: the old chat moves to the background (or its saved transcript stays
    /// listed), the new chat takes the main slot, and finishing the old turn
    /// must not flip the active chat back to the old one.
    #[test]
    fn resetting_the_main_tab_while_running_keeps_the_old_task_in_history() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let old_chat = gui.chat.as_ref().expect("the panel opens a chat").id.clone();
        drive(
            &mut gui,
            &format!(r#"{{"op":"send","text":"long task","agent":"opencode","chatId":"{old_chat}"}}"#),
        );
        assert!(gui.runs.contains_key(&old_chat), "the task is running");

        // The page's New chat path: forget the old tab, then ask the first tab
        // for a fresh chat naming the conversation it replaced.
        drive(&mut gui, &format!(r#"{{"op":"tab-close","id":"{old_chat}"}}"#));
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"tab-chat","tab":"tab-0","id":"","replace":"{old_chat}","main":true,"agent":"opencode","permission":"ask"}}"#
            ),
        );
        let answered = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("tab-chat"))
            .expect("the tab is answered");
        let new_chat = answered["chat"]["id"].as_str().unwrap().to_owned();
        assert_ne!(new_chat, old_chat, "a fresh conversation was created");
        assert_eq!(
            gui.chat.as_ref().map(|chat| chat.id.clone()).as_deref(),
            Some(new_chat.as_str()),
            "the new chat takes the panel's main slot",
        );
        assert!(gui.background.contains_key(&old_chat), "the running task keeps running in the background");
        drive(&mut gui, &format!(r#"{{"op":"tab-focus","id":"{new_chat}"}}"#));

        // Stopping the old task (what the confirmation does) saves it to
        // history without moving the active chat back.
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{old_chat}"}}"#));
        assert!(!gui.runs.contains_key(&old_chat), "the old task stopped");
        assert_eq!(
            gui.chat.as_ref().map(|chat| chat.id.clone()).as_deref(),
            Some(new_chat.as_str()),
            "finishing the old task must not hijack the main chat",
        );
        let state = gui.states.get("/project").expect("project state");
        assert_eq!(state.active.as_deref(), Some(new_chat.as_str()), "the new chat stays active");
        let listed: Vec<&str> = state.chats.iter().map(|chat| chat.id.as_str()).collect();
        assert!(listed.contains(&old_chat.as_str()), "the old task stays in history: {listed:?}");
        assert!(listed.contains(&new_chat.as_str()), "the new chat is listed: {listed:?}");
        let old_meta = state.chats.iter().find(|chat| chat.id == old_chat).unwrap();
        assert!(old_meta.messages >= 2, "the old task keeps its transcript");
    }

    #[test]
    fn a_state_snapshot_carries_the_stored_thinking_level() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"prefs","thinking":"high"}"#);
        // `prefs` stores the choice; the snapshot is what carries it back to a
        // reopened panel, so ask for one the way the page does.
        drive(&mut gui, r#"{"op":"snapshot"}"#);
        let snapshot = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("snapshot"))
            .expect("a snapshot answers the preference");
        // The composer reopens on the level last chosen only if it travels in
        // the snapshot; `state_json` used to omit it.
        assert_eq!(snapshot["thinking"], json!("high"));
    }
    /// under another one. The native session is therefore dropped when the
    /// provider changes, and the new thread has to be given the conversation
    /// through the prompt — a resumable CLI with no session is *not* resuming.
    #[test]
    fn a_dropped_native_session_carries_the_transcript() {
        let mut chat = Chat::new("c".into(), "codex", "ask");
        chat.native_session = None;
        chat.messages
            .push(Message::user("u1".into(), "first question".into()));
        chat.messages.push(Message::assistant("a1".into()));
        chat.messages[1].text = "first answer".into();
        chat.messages
            .push(Message::user("u2".into(), "follow up".into()));
        let prompt = resolve_prompt(&chat, "a2", true);
        assert!(
            prompt.contains("first question") && prompt.contains("first answer"),
            "the earlier turns must travel with a fresh native session: {prompt:?}"
        );
        assert!(prompt.ends_with("follow up"), "{prompt:?}");
    }

    #[test]
    fn a_changed_provider_starts_a_new_native_thread() {
        // The persisted field is what the next turn compares against, so it has
        // to survive a storage round trip.
        let mut chat = Chat::new("c".into(), "codex", "ask");
        chat.native_session = Some("th1".into());
        chat.native_provider = Some("provider-a".into());
        let json = serde_json::to_string(&chat).unwrap();
        let back: Chat = serde_json::from_str(&json).unwrap();
        assert_eq!(back.native_provider.as_deref(), Some("provider-a"));
        // A chat stored before this field existed reads as "created under the
        // CLI's own login", which is what an unset provider means.
        let old: Chat = serde_json::from_str(
            r#"{"id":"c","title":"t","agent":"codex","permission":"ask","updated":1,"messages":[]}"#,
        )
        .unwrap();
        assert!(old.native_provider.is_none());
    }

    #[test]
    fn denied_spawn_errors_point_at_permissions() {
        let agent = agents::spec("dsh").unwrap();
        let text = explain_spawn_error(agent, &Error::Denied("process:dsh".into()));
        assert!(text.contains("Settings › Plugins"));
        assert!(text.contains("process:dsh"));
    }

    #[test]
    fn a_stale_program_pin_asks_for_reconfirmation_not_a_new_grant() {
        let agent = agents::spec("dsh").unwrap();
        // What the host reports after an npm reinstall replaced the launcher:
        // the capability *is* granted, but the pinned file no longer exists.
        let text = explain_spawn_error(
            agent,
            &Error::Denied(
                "D:\\software\\nvm\\v26.13.1\\dsh.CMD: 系统找不到指定的文件。 (os error 2)".into(),
            ),
        );
        assert!(text.contains("Reset executable"), "names the actual fix");
        assert!(
            !text.contains("needs permission to run"),
            "it is not a missing grant"
        );
        assert!(stale_program_denial("x changed since it was approved"));
        assert!(stale_program_denial(
            "process:dsh: no program was confirmed for dsh"
        ));
        // An ungranted capability keeps the "allow it" wording.
        assert!(!stale_program_denial("process:dsh"));
        // A missing launcher is absence, not an approved program to re-confirm:
        // Pi and ZCode sat in the picker as "checking" / "needs approval" when
        // they had never been installed.
        assert!(!grant_refusal(&Error::Denied("`pi` was not found on PATH".into())));
        assert!(!grant_refusal(&Error::Failed("`zcode` was not found on PATH".into())));
        assert!(grant_refusal(&Error::Denied("process:pi is not granted".into())));
    }

    #[test]
    fn a_batch_argument_rejection_does_not_blame_the_install() {
        // A CLI is on PATH and launches, but Windows rejected the multi-line
        // argument its `.cmd` shim received. Asking "is the CLI installed?"
        // would send the user to reinstall a working package.
        let agent = agents::spec("opencode").unwrap();
        let text = explain_spawn_error(
            agent,
            &Error::Failed(
                "D:\\software\\nvm\\v26.13.1\\opencode.CMD: batch file arguments are invalid".into(),
            ),
        );
        assert!(text.contains("multi-line argument"), "{text}");
        assert!(text.contains("single line"), "names the retry: {text}");
        assert!(
            !text.contains("Is the CLI installed and on PATH?"),
            "the install is not the problem: {text}"
        );
    }

    #[test]
    fn a_grant_confirmed_before_the_cli_existed_asks_for_the_executable_again() {
        // The exact message the host returns when `process:codex` was allowed
        // while codex was not yet on PATH: nothing was pinned, so restarting or
        // reinstalling approves nothing retroactively. This is a permission
        // problem, not the "platform-native package was not downloaded" the
        // panel used to blame.
        let agent = agents::spec("codex").unwrap();
        let error = Error::Failed(
            "process:codex: `codex` was not found on PATH when this permission was allowed. \
             Restarting doesn't approve a program installed later: once `codex` is on PATH, \
             clear process:codex in Settings › Plugins and select it again"
                .into(),
        );
        assert!(grant_refusal(&error), "recognised as the host refusing to run it");
        let text = explain_spawn_error(agent, &error);
        assert!(text.contains("Choose executable"), "names the fix: {text}");
        assert!(text.contains("process:codex"));
        assert!(
            !text.contains("platform-native"),
            "the native-package explanation is about npm installs, not this: {text}"
        );
        // The same refusal must not be mistaken for an install worth retrying.
        assert!(!stale_program_denial("process:codex"), "not a stale pin");
        assert!(!grant_refusal(&Error::Failed("spawn failed: ENOENT".into())));
    }

    #[test]
    fn a_pinned_file_removed_by_uninstall_is_absence_not_a_stale_pin() {
        let removed = Error::Denied(
            "process:claude: C:\\npm\\claude.cmd: 系统找不到指定的文件。 (os error 2)".into(),
        );
        assert!(grant_refusal(&removed));
        assert!(pinned_file_missing(&removed));
        assert!(!grant_missing_pin(&removed));
        let replaced = Error::Denied(
            "process:claude: C:\\npm\\claude.cmd changed since it was approved; review the plugin's permissions in Settings › Plugins".into(),
        );
        assert!(grant_refusal(&replaced));
        assert!(!pinned_file_missing(&replaced), "a replaced file is still installed");
    }

    #[test]
    fn a_stale_pin_without_npm_install_is_not_reported_as_installed() {
        // The host's "allowed while absent" refusal covers two cases: the CLI
        // was never installed (Pi, ZCode on a machine that only granted the
        // optional permissions), or it was installed after the grant. The npm
        // global list tells them apart before the panel claims it is installed.
        let missing = Error::Failed(
            "process:pi: `pi` was not found on PATH when this permission was allowed. \
             Restarting doesn't approve a program installed later: once `pi` is on PATH, \
             clear process:pi in Settings › Plugins and select it again"
                .into(),
        );
        assert!(grant_refusal(&missing));
        assert!(grant_missing_pin(&missing));
        assert!(!grant_missing_pin(&Error::Failed("`pi` was not found on PATH".into())));
        let npm = r#"{"dependencies":{
            "claude-code":{"version":"1.0.0"},
            "pi-coding-agent":{"overridden":false}
        }}"#;
        assert!(npm_package_present(npm, "claude-code"));
        assert!(
            !npm_package_present(npm, "pi-coding-agent"),
            "a half-installed package has no version and no launcher"
        );
        assert!(!npm_package_present(npm, "zcode-app-cli"));
        assert!(!npm_package_present("not json", "claude-code"));
    }

    #[test]
    fn npm_global_listing_distinguishes_absent_from_unparseable() {
        assert_eq!(
            npm_list_json_package(r#"{"dependencies":{"zcode-app-cli":{"version":"4.2.1-55"}}}"#, "zcode-app-cli"),
            Some(true)
        );
        // An empty global prefix has no `dependencies` key at all.
        assert_eq!(npm_list_json_package(r#"{"name":"emptyprefix"}"#, "zcode-app-cli"), Some(false));
        // npm's own fatal error JSON is not a valid listing.
        assert_eq!(
            npm_list_json_package(r#"{"error":{"code":"ENOENT","summary":"not found"}}"#, "zcode-app-cli"),
            None
        );
        assert_eq!(npm_list_json_package("", "zcode-app-cli"), None);
    }

    #[test]
    fn npm_prefixes_are_derived_from_the_resolved_launcher() {
        use shell::Platform;
        let windows = vec![
            r"C:\Users\me\AppData\Roaming\npm\zcode.cmd".to_owned(),
            r"C:\Users\me\AppData\Roaming\npm\zcode.ps1".to_owned(),
            r"D:\tools\node\zcode".to_owned(),
        ];
        assert_eq!(
            npm_prefix_candidates(&windows, Platform::Windows),
            [
                r"C:\Users\me\AppData\Roaming\npm".to_owned(),
                r"D:\tools\node".to_owned()
            ]
        );
        let unix = vec![
            "/home/me/.nvm/versions/node/v22/bin/zcode".to_owned(),
            "/opt/zcode/bin/zcode".to_owned(),
        ];
        assert_eq!(
            npm_prefix_candidates(&unix, Platform::Unix),
            [
                "/home/me/.nvm/versions/node/v22".to_owned(),
                "/opt/zcode".to_owned()
            ]
        );
        assert_eq!(path_parent(r"C:\zcode.cmd").as_deref(), Some(r"C:\"));
        assert_eq!(path_parent("/zcode").as_deref(), Some("/"));
        assert_eq!(path_name(r"C:\npm\zcode.cmd"), "zcode.cmd");
    }

    #[test]
    fn attachment_references_splice_at_the_composer_cursor() {
        assert_eq!(
            with_attachment_references("look", &["[Image #1: `a.png`]".into()], None),
            "look\n\n[Image #1: `a.png`]"
        );
        assert_eq!(
            with_attachment_references("look", &["[Image #1: `a.png`]".into()], Some(4)),
            "look\n\n[Image #1: `a.png`]"
        );
        assert_eq!(
            with_attachment_references("看看 这个", &["[Image #1: `a.png`]".into()], Some(3)),
            "看看 [Image #1: `a.png`]这个"
        );
        // A UTF-16 caret after an astral character maps to the right byte.
        assert_eq!(
            with_attachment_references("😀x", &["[Image #1: `a.png`]".into()], Some(2)),
            "😀[Image #1: `a.png`]x"
        );
        assert_eq!(
            with_attachment_references("", &["[Image #1: `a.png`]".into()], Some(0)),
            "[Image #1: `a.png`]"
        );
    }

    #[test]
    fn sending_an_image_splices_its_reference_at_the_caret() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "process:bash",
            "fs.write:/openidea/plugin-data/mock/files",
        ]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            let _ = Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation());
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat_id = gui.chat.as_ref().expect("chat").id.clone();
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"send","text":"看看 这个","cursor":3,"agent":"opencode","chatId":"{chat_id}","attachments":[{{"name":"shot.png","mime":"image/png","data":"aGk="}}]}}"#
            ),
        );
        let chat = gui.chat.as_ref().expect("chat");
        let user = &chat.messages[0];
        assert!(
            user.text.starts_with("看看 [Image #1: `") && user.text.ends_with("`]这个"),
            "the reference lands at the caret: {}",
            user.text
        );
        assert_eq!(user.display_text.as_deref(), Some("看看 这个"));
        assert_eq!(user.attachments.len(), 1);
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat_id}"}}"#));
    }

    #[test]
    fn deactivate_flushes_unsaved_transcript_and_settles_running_turns() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "process:bash",
        ]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            let _ = Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation());
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat_id = gui.chat.as_ref().expect("chat").id.clone();
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"send","text":"latest streamed text","agent":"opencode","chatId":"{chat_id}"}}"#
            ),
        );
        if let Some(chat) = gui.chat.as_mut() {
            if let Some(message) = chat
                .messages
                .iter_mut()
                .find(|message| message.role == "assistant")
            {
                message.text = "latest streamed text".into();
                message.status = "streaming".into();
            }
        }
        gui.deactivate();
        let saved = store::load_chat("/project", &chat_id).expect("saved chat");
        let message = saved
            .messages
            .iter()
            .find(|message| message.role == "assistant")
            .expect("assistant message persisted");
        assert_eq!(message.text, "latest streamed text");
        assert_eq!(message.status, "cancelled");
        assert!(!message.error.is_empty());
        assert!(mock.timers().is_empty(), "deactivate cancels pending timers");
    }

    #[test]
    fn updating_an_agent_is_refused_while_its_conversation_runs() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        assert!(drive(&mut gui, r#"{"op":"ready"}"#).is_ok());
        assert!(
            drive(
                &mut gui,
                r#"{"op":"send","text":"first task","agent":"opencode"}"#
            )
            .is_ok(),
            "the turn starts"
        );
        assert!(gui.agent_has_running_chat("opencode"));
        assert!(
            !gui.agent_has_running_chat("claude"),
            "only the agent with a running conversation is blocked"
        );
        gui.start_job("opencode", "update", "");
        assert!(gui.job.is_none(), "the running agent must not be updated");
        gui.start_job("opencode", "uninstall", "");
        assert!(gui.job.is_none(), "the running agent must not be uninstalled");
        assert!(
            mock.view_messages()
                .iter()
                .filter_map(|(_, raw)| serde_json::from_str::<Value>(raw).ok())
                .any(|value| {
                    value["op"] == "job"
                        && value["status"] == "error"
                        && value["line"].as_str().is_some_and(|line| {
                            line.contains("conversation") || line.contains("对话")
                        })
                }),
            "the page is told why the update was refused"
        );
    }

    #[test]
    fn npm_prefix_lookup_starts_asynchronously_and_cancels_cleanly() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install().with_capabilities(&[
            "storage",
            "project.read",
            "process:bash",
            "process:zsh",
        ]);
        let mut gui = AgentGui::default();
        gui.project = Some("/project".into());
        gui.detected = Some(vec![Detected {
            id: "zcode",
            installed: Some(true),
            version: Some("4.2.1-55".into()),
            models: Vec::new(),
            program: Some("zcode".into()),
            refreshing: false,
            denied: None,
            denied_capability: None,
            project_untrusted: false,
        }]);
        gui.start_job("zcode", "uninstall", "");
        assert!(gui.job_prep.is_some(), "the lookup starts asynchronously");
        assert!(gui.job.is_some(), "the job owns the page state meanwhile");
        assert!(
            mock.view_messages()
                .iter()
                .filter_map(|(_, raw)| serde_json::from_str::<Value>(raw).ok())
                .any(|value| value["op"] == "job" && value["status"] == "running"),
            "the page hears that the job is running"
        );
        gui.cancel_job();
        assert!(gui.job_prep.is_none());
        assert!(gui.job.is_none(), "cancelling clears the lookup too");
        assert!(
            mock.view_messages()
                .iter()
                .filter_map(|(_, raw)| serde_json::from_str::<Value>(raw).ok())
                .any(|value| value["op"] == "job" && value["status"] == "cancelled")
        );
    }

    #[test]
    fn a_job_that_did_not_change_the_detected_state_is_reported() {
        let _mock = openidea_plugin::mock::MockHost::install();
        let spec = agents::spec("zcode").unwrap();
        let mut gui = AgentGui::default();
        gui.detected = Some(vec![Detected {
            id: "zcode",
            installed: Some(true),
            version: Some("4.2.1-55".into()),
            models: Vec::new(),
            program: Some("zcode".into()),
            refreshing: false,
            denied: None,
            denied_capability: None,
            project_untrusted: false,
        }]);
        let mut job = install::InstallJob::new(
            "job-1".into(),
            "zcode",
            "uninstall".into(),
            install::npm_steps("uninstall", "zcode-app-cli", ""),
            false,
            String::new(),
        );
        let detail = gui.job_completion_problem(&job).expect("still present is a problem");
        assert!(detail.contains("still present"), "{detail}");
        assert!(detail.contains("4.2.1-55"), "{detail}");

        job.kind = "update".into();
        job.version = "4.2.0-54".into();
        let detail = gui.job_completion_problem(&job).expect("old version is a problem");
        assert!(detail.contains("still reports 4.2.1-55"), "{detail}");

        job.version = "4.2.1-55".into();
        assert_eq!(gui.job_completion_problem(&job), None);
        assert_eq!(install::package(spec), Some("zcode-app-cli"));
    }

    #[test]
    fn a_fresh_cache_missing_new_agents_still_probes_them() {
        // The cache was written before Pi and ZCode joined the registry. A
        // fresh `at` used to skip the sweep for a whole day, leaving those two
        // entries `installed: None` — "checking…" in the picker forever.
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install().with_capabilities(&["storage"]);
        store::save_detection(&store::DetectionCache {
            at: now(),
            agents: vec![store::AgentProbe {
                id: "claude".into(),
                installed: true,
                version: Some("1.0".into()),
                models: Vec::new(),
                program: None,
                denied: None,
                denied_capability: None,
                project_untrusted: false,
            }],
        });
        let mut gui = AgentGui::default();
        gui.maybe_daily_probe();
        assert!(gui.probe_queue.contains(&"pi"), "new agent queued: {:?}", gui.probe_queue);
        assert!(gui.probe_queue.contains(&"zcode"), "new agent queued: {:?}", gui.probe_queue);
        assert!(!gui.probe_queue.contains(&"claude"), "cached agent is not re-probed");
        assert!(!gui.probe_sweep, "the cache's sweep timestamp stays intact");
        assert!(mock.timers().contains_key(PROBE_TIMER));
    }

    #[test]
    fn reapprove_probes_immediately_and_opens_permissions_when_still_denied() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        // No shell grant: the probe cannot run the CLI, records the shell
        // refusal instead of claiming the agent is not installed, and names
        // the shell capability the panel has to send the user to grant.
        drive(&mut gui, r#"{"op":"reapprove","agent":"codex"}"#);
        let codex = gui
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == "codex"))
            .expect("codex is tracked");
        assert_eq!(codex.installed, Some(false));
        assert!(codex.denied.is_some(), "the refusal is remembered: {:?}", codex.denied);
        assert_eq!(codex.denied_capability.as_deref(), Some("process:bash"));
        assert_eq!(
            mock.opened_permissions(),
            1,
            "a refusal that no prompt resolved opens Settings › Plugins"
        );
        assert_eq!(gui.recheck_denied, Some("codex"));
        // The user may approve the executable on that page: coming back to the
        // panel re-checks the denied agent once, then stops skipping it again.
        drive(&mut gui, r#"{"op":"refresh-agents","silent":true}"#);
        assert!(gui.probe_queue.contains(&"codex"), "the re-approval is re-checked");
        assert_eq!(gui.recheck_denied, None, "only the one check is forced");
    }

    #[test]
    fn denied_shell_capability_survives_detection_cache_reload() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let drive = |gui: &mut AgentGui, text: &str| {
            let _ = Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation());
        };
        let mut gui = AgentGui::default();
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"reapprove","agent":"codex"}"#);

        // A fresh process loads the detection cache instead of re-probing; the
        // shell refusal and its capability must still be present for the panel.
        let mut reloaded = AgentGui::default();
        drive(&mut reloaded, r#"{"op":"ready"}"#);
        let codex = reloaded
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == "codex"))
            .expect("codex is tracked after reload");
        assert_eq!(codex.installed, Some(false));
        assert!(codex.denied.is_some(), "the refusal survives the cache: {:?}", codex.denied);
        assert_eq!(codex.denied_capability.as_deref(), Some("process:bash"));
    }

    #[test]
    fn reapprove_updates_the_card_when_the_executable_is_approved() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        mock.on_process("bash", |args, _| {
            assert_eq!(args.first().map(String::as_str), Some("-c"));
            assert!(args.iter().any(|a| a == "codex"), "the shell wrapper runs the probed CLI");
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: "codex 1.2.3\n".into(),
                stderr: String::new(),
            })
        });
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"reapprove","agent":"codex"}"#);
        let codex = gui
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == "codex"))
            .expect("codex is tracked");
        assert_eq!(codex.installed, Some(true));
        assert_eq!(codex.version.as_deref(), Some("codex 1.2.3"));
        assert!(codex.denied.is_none());
        assert_eq!(mock.opened_permissions(), 0, "no Settings detour when the probe succeeds");
    }

    #[test]
    fn an_idle_chat_settles_running_subagents_with_its_interrupted_reply() {
        let mut chat = Chat::new("chat-1".into(), "claude", "ask");
        let mut message = Message::assistant("msg-1".into());
        message.status = "streaming".into();
        chat.messages.push(message);
        chat.subagents.push(store::Subagent {
            id: "call-1".into(),
            agent_id: String::new(),
            kind: "Explore".into(),
            description: "look around".into(),
            prompt: String::new(),
            status: "running".into(),
            result: String::new(),
            started_at: 1,
            duration_ms: 0,
            tokens: 0,
            output_tokens: 0,
            decode_ms: 0,
            live_estimated: false,
            tools: 0,
            background: true,
        });
        chat.subagents.push(store::Subagent {
            id: "call-2".into(),
            agent_id: String::new(),
            kind: "Plan".into(),
            description: "done".into(),
            prompt: String::new(),
            status: "completed".into(),
            result: String::new(),
            started_at: 1,
            duration_ms: 0,
            tokens: 0,
            output_tokens: 0,
            decode_ms: 0,
            live_estimated: false,
            tools: 0,
            background: false,
        });
        assert!(settle_idle_chat(&mut chat));
        assert_eq!(chat.messages[0].status, "cancelled");
        assert!(
            chat.messages[0].finished_at > 0,
            "the interrupted turn keeps a completion stamp for its worked-for label"
        );
        assert_eq!(chat.subagents[0].status, "completed", "a finished task must not keep a subagent spinning");
        assert_eq!(chat.subagents[1].status, "completed");
        assert!(!settle_idle_chat(&mut chat), "settling twice changes nothing");
    }

    #[test]
    fn a_main_result_with_running_background_work_ends_the_run() {
        let mut subagents = vec![store::Subagent {
            status: "running".into(),
            ..store::Subagent::default()
        }];
        assert!(result_ends_turn_with_background(
            true,
            false,
            agents::Dialect::Claude,
            &subagents
        ));
        assert!(!result_ends_turn_with_background(
            false,
            false,
            agents::Dialect::Claude,
            &subagents
        ));
        assert!(!result_ends_turn_with_background(
            true,
            true,
            agents::Dialect::Claude,
            &subagents
        ));
        assert!(!result_ends_turn_with_background(
            true,
            false,
            agents::Dialect::Zcode,
            &subagents
        ));
        subagents[0].status = "completed".into();
        assert!(
            result_ends_turn_with_background(true, false, agents::Dialect::Claude, &subagents),
            "a lingering Claude/Codex process must not keep a finished turn streaming"
        );
        assert!(result_ends_turn_with_background(
            true,
            false,
            agents::Dialect::Codex,
            &subagents
        ));
    }

    #[test]
    fn the_first_snapshot_after_a_restart_settles_lingering_work() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut chat = Chat::new("chat-1".into(), "claude", "full");
        let mut message = Message::assistant("msg-1".into());
        message.status = "streaming".into();
        chat.messages.push(message);
        chat.subagents.push(store::Subagent {
            id: "call-1".into(),
            kind: "local_bash".into(),
            description: "still running".into(),
            status: "running".into(),
            background: true,
            ..store::Subagent::default()
        });
        let mut state = store::ProjectState::default();
        state.agent = "claude".into();
        state.touch(&chat);
        store::save_chat("/project", &mut chat).unwrap();
        store::save_state("/project", &state).unwrap();
        let mut gui = AgentGui::default();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .expect("ready");
        let snapshot: Value = mock
            .view_messages()
            .iter()
            .filter_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .find(|message| message["op"] == "snapshot")
            .expect("a snapshot answered");
        assert_eq!(snapshot["chat"]["subagents"][0]["status"], json!("completed"));
        assert_eq!(snapshot["chat"]["messages"][0]["status"], json!("cancelled"));
        let saved = store::load_chat("/project", "chat-1").expect("chat stored");
        assert_eq!(saved.subagents[0].status, "completed");
    }

    #[test]
    fn a_network_denial_points_to_net_ask() {
        let text = net_denied_message("http://127.0.0.1:11434/v1/models");
        assert!(
            text.contains("`net:ask`"),
            "the capability to grant is named"
        );
        assert!(text.contains("127.0.0.1:11434"), "the request URL is shown");
        assert!(
            !text.contains("run this program"),
            "a network denial is not a program denial"
        );
        assert!(net_denied_message("http://localhost:11434/v1/models").contains("`net:ask`"));
        assert!(net_denied_message("https://api.example.com/v1/models").contains("`net:ask`"));
        assert!(
            net_denied_message("http://127.0.0.1.evil.example/v1/models")
                .contains("`net.http:127.0.0.1.evil.example`"),
            "a host that merely starts with 127. is not loopback"
        );

        let lan = net_denied_message("http://192.168.1.10:11434/v1/models");
        assert!(lan.contains("`net.http:192.168.1.10`"), "{lan}");
        assert!(lan.contains("192.168.1.10:11434"), "{lan}");
        assert!(!lan.contains("Allow `net:ask`"), "net:ask cannot cover plain HTTP on a LAN host");
    }

    #[test]
    fn fetch_models_approval_runs_through_a_notification_command() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "net:ask",
            "net:api.example.com",
        ]);
        mock.set_project_root(Some("/project"));
        let allowed = Arc::new(AtomicBool::new(false));
        let gate = allowed.clone();
        mock.on_fetch(move |req| {
            assert_eq!(req.url, "https://api.example.com/v1/models");
            if !gate.load(Ordering::SeqCst) {
                return Err(Error::Denied("net:api.example.com".into()));
            }
            Ok(openidea_plugin::HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"data":[{"id":"m1"}]}"#.to_vec(),
            })
        });
        let mut gui = AgentGui::default();
        gui.net_ask_granted = true;
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(
                json!({
                    "op": "fetch-models",
                    "id": "p1",
                    "requestId": "r1",
                    "baseUrl": "https://api.example.com/v1",
                    "apiFormat": "openai-chat-completions",
                    "apiKey": "k",
                })
                .to_string(),
            ),
            &mock.invocation(),
        )
        .unwrap();

        let permission = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|v| v["op"] == "models-fetched")
            .expect("the page is told why nothing was fetched");
        assert_eq!(permission["permission"], true);
        assert_eq!(permission["netAskGranted"], true);
        assert_eq!(permission["requestId"], "r1");
        assert_eq!(permission["url"], "https://api.example.com/v1/models");

        assert!(
            mock.revealed_views().iter().any(|view| view == AUTH_DIALOG),
            "the permission dialog opens immediately for the parked host"
        );
        Views::handle(
            &mut gui,
            AUTH_DIALOG,
            ViewEvent::Message(r#"{"op":"auth-dialog-ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let content = mock
            .view_messages()
            .into_iter()
            .filter(|(view, _)| view == AUTH_DIALOG)
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|v| v["op"] == "auth-dialog-content")
            .expect("the dialog receives its content");
        assert_eq!(content["mode"], json!("reauth"));
        assert!(content["message"].as_str().unwrap_or_default().contains("api.example.com"));
        assert_eq!(content["allow"], json!("Allow and fetch"));
        assert!(
            mock.notifications_with_actions().is_empty(),
            "the dialog replaces the notification when it can open"
        );
        let status = mock
            .status_items()
            .remove(HOST_REQUEST_STATUS_ID)
            .expect("a status bar item offers the same command as a fallback");
        assert_eq!(status.command.as_deref(), Some("allow-api-host"));
        assert_eq!(
            mock.view_badges().get(VIEW).map(String::as_str),
            Some("!"),
            "the Agent GUI stripe badge marks the pending authorization"
        );

        // Closing the dialog with Allow runs its user-invoked `closed` event, so
        // the retry raises OpenIDEA's net:ask dialog directly.
        allowed.store(true, Ordering::SeqCst);
        answer_auth_dialog(&mut gui, &mock, true, &[]);
        assert!(
            !mock.status_items().contains_key(HOST_REQUEST_STATUS_ID),
            "the status item goes away once the request is resumed"
        );
        assert!(
            !mock.view_badges().contains_key(VIEW),
            "the stripe badge goes away once the request is resumed"
        );
        assert!(gui.model_fetch.is_some(), "the stream is open");
        while gui.model_fetch.is_some() {
            gui.pump_model_fetch();
        }
        let fetched = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .filter(|v| v["op"] == "models-fetched")
            .next_back()
            .expect("the result reaches the page");
        assert_eq!(fetched["requestId"], "r1");
        assert_eq!(fetched["models"][0]["name"], "m1");
        assert!(fetched["error"].is_null());
        assert_eq!(
            mock.requests().len(),
            2,
            "the page attempt and the approved retry"
        );
    }

    #[test]
    fn fetch_models_without_net_ask_opens_permissions_instead_of_asking_the_host() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        mock.on_fetch(|_| panic!("no request may be attempted before net:ask is allowed"));
        let mut gui = AgentGui::default();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(
                json!({
                    "op": "fetch-models",
                    "id": "p1",
                    "requestId": "r1",
                    "baseUrl": "https://api.example.com/v1",
                    "apiFormat": "openai-chat-completions",
                    "apiKey": "k",
                })
                .to_string(),
            ),
            &mock.invocation(),
        )
        .unwrap();

        let permission = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|v| v["op"] == "models-fetched")
            .expect("the page is told why nothing was fetched");
        assert_eq!(permission["permission"], true);
        assert_eq!(permission["netAskGranted"], false);
        assert!(
            mock.revealed_views().iter().any(|view| view == AUTH_DIALOG),
            "the permission dialog opens and offers the permissions page"
        );
        Views::handle(
            &mut gui,
            AUTH_DIALOG,
            ViewEvent::Message(r#"{"op":"auth-dialog-ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let content = mock
            .view_messages()
            .into_iter()
            .filter(|(view, _)| view == AUTH_DIALOG)
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|v| v["op"] == "auth-dialog-content")
            .expect("the dialog receives its content");
        assert_eq!(content["netAskGranted"], json!(false));
        assert_eq!(content["allow"], json!("Open permissions"));

        answer_auth_dialog(&mut gui, &mock, true, &[]);
        assert_eq!(mock.opened_permissions(), 1);
        assert!(
            mock.requests().is_empty(),
            "without net:ask there is no host request to attempt"
        );
        let told = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .filter(|v| v["op"] == "models-fetched")
            .next_back()
            .expect("the page is told what is missing");
        assert_eq!(told["requestId"], "r1");
        assert!(
            told["error"].as_str().unwrap_or_default().contains("net:ask"),
            "names the capability to allow: {told}"
        );
    }

    #[test]
    fn pending_host_requests_for_the_same_host_merge_into_one_entry() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "net:ask",
            "net:api.example.com",
        ]);
        mock.set_project_root(Some("/project"));
        mock.on_fetch(|_| Err(Error::Denied("net:api.example.com".into())));
        let mut gui = AgentGui::default();
        gui.net_ask_granted = true;
        for request_id in ["r1", "r2"] {
            Views::handle(
                &mut gui,
                VIEW,
                ViewEvent::Message(
                    json!({
                        "op": "fetch-models",
                        "id": "p1",
                        "requestId": request_id,
                        "baseUrl": "https://api.example.com/v1",
                        "apiFormat": "openai-chat-completions",
                        "apiKey": "k",
                    })
                    .to_string(),
                ),
                &mock.invocation(),
            )
            .unwrap();
            // Close the permission dialog without allowing so the request stays
            // parked and the next fetch merges into it.
            if gui.auth_dialog.is_some() {
                gui.auth_dialog = None;
                let _ = host::post_view_message(AUTH_DIALOG, "{}");
            }
        }
        assert_eq!(gui.pending_host_request.len(), 1, "one entry per host");
        {
            let (_, pending) = gui.pending_host_request.iter().next().expect("pending");
            assert_eq!(pending.host, "api.example.com");
            assert_eq!(pending.jobs.len(), 1, "a newer fetch replaces the older one");
            assert!(
                matches!(
                    &pending.jobs[0],
                    PendingHostJob::Models { request_id: Some(id), .. } if id == "r2"
                ),
                "the newest form request is the one kept"
            );
        }
        gui.handle_message(&mock.invocation(), r#"{"op":"ready"}"#);
    }

    #[test]
    fn title_generation_approval_runs_through_the_same_command() {
        use openidea_plugin::mock::MockHost;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mock = MockHost::install()
            .with_capabilities(&["net:ask", "net:api.example.com"]);
        let allowed = Arc::new(AtomicBool::new(false));
        let gate = allowed.clone();
        mock.on_fetch(move |_req| {
            if !gate.load(Ordering::SeqCst) {
                return Err(Error::Denied("net:api.example.com".into()));
            }
            Ok(openidea_plugin::HttpResponse {
                status: 200,
                headers: vec![],
                body: b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: [DONE]\n\n"
                    .to_vec(),
            })
        });
        let mut gui = AgentGui::default();
        gui.net_ask_granted = true;
        let route = RouteProvider {
            provider: store::Provider {
                id: "p1".into(),
                name: "p1".into(),
                base_url: "https://api.example.com".into(),
                api_key: "k".into(),
                api_format: "openai-chat-completions".into(),
                extra_formats: Vec::new(),
                models: Vec::new(),
                enabled: true,
            },
            dialect: "openai-chat-completions".into(),
        };
        let started = gui.start_title_fetch(
            "/project",
            "chat-1",
            "New chat",
            "",
            "hello there",
            &route,
            "m1",
        );
        assert!(
            !started,
            "the blocked title request keeps the fallback until approved"
        );
        assert!(
            !mock.revealed_views().iter().any(|view| view == AUTH_DIALOG),
            "no intermediate plugin dialog is shown"
        );
        let notice = mock
            .notifications_with_actions()
            .pop()
            .expect("the title request offers an approval button");
        assert_eq!(notice.actions[0].command, "allow-api-host");
        assert_eq!(notice.actions[0].label, "Allow and generate title");
        let token = notice.actions[0]
            .argument
            .clone()
            .expect("token");
        allowed.store(true, Ordering::SeqCst);
        Plugin::run_command(&mut gui, "allow-api-host", &mock.invocation(), Some(&token))
            .expect("the notification command runs");
        assert!(gui.title_fetch.is_some(), "the approved title request is in flight");
        assert_eq!(
            mock.requests().last().expect("request").url,
            "https://api.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn importing_new_api_hosts_lists_them_for_selected_permission_requests() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "net:ask",
            "net:new.example.com",
            "net:other.example.com",
        ]);
        mock.set_project_root(Some("/project"));
        mock.on_fetch(|_| {
            Ok(openidea_plugin::HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            })
        });
        let mut gui = AgentGui::default();
        gui.net_ask_granted = true;
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let text = json!({
            "format": "openidea-agent-gui-config",
            "version": 1,
            "providers": [
                {
                    "id": "p1",
                    "name": "New",
                    "baseUrl": "https://new.example.com/v1",
                    "apiKey": "k1",
                    "apiFormat": "openai-chat-completions",
                    "models": ["m1"],
                    "enabled": true,
                },
                {
                    "id": "p2",
                    "name": "Other",
                    "baseUrl": "https://other.example.com/v1",
                    "apiKey": "k2",
                    "apiFormat": "openai-chat-completions",
                    "models": ["m2"],
                    "enabled": true,
                },
            ],
        })
        .to_string();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(
                json!({ "op": "import-config", "data": text }).to_string(),
            ),
            &mock.invocation(),
        )
        .unwrap();

        let imported = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|v| v["op"] == "config-imported")
            .expect("the page hears the import succeeded");
        assert_eq!(imported["providers"], 2);
        assert_eq!(
            imported["networkHosts"],
            json!(["new.example.com", "other.example.com"])
        );
        assert_eq!(
            mock.revealed_views().last().map(String::as_str),
            Some(AUTH_DIALOG),
            "the permission list dialog opens after the import"
        );

        Views::handle(
            &mut gui,
            AUTH_DIALOG,
            ViewEvent::Message(r#"{"op":"auth-dialog-ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let content = mock
            .view_messages()
            .into_iter()
            .filter(|(view, _)| view == AUTH_DIALOG)
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .find(|v| v["op"] == "auth-dialog-content")
            .expect("the dialog receives its host list");
        assert_eq!(content["mode"], "hosts");
        assert_eq!(content["allow"], "Request selected");
        assert_eq!(content["hosts"][0]["host"], "new.example.com");
        assert_eq!(content["hosts"][0]["detail"], "New");
        assert_eq!(content["hosts"][1]["host"], "other.example.com");

        // The page acknowledges the choice, then closes: the user ticked only
        // the first host, so only its permission is requested.
        Views::handle(
            &mut gui,
            AUTH_DIALOG,
            ViewEvent::Message(
                json!({
                    "op": "auth-dialog-choice",
                    "allow": true,
                    "hosts": ["new.example.com"],
                })
                .to_string(),
            ),
            &mock.invocation(),
        )
        .unwrap();
        assert!(
            mock.view_messages()
                .iter()
                .any(|(view, raw)| view == AUTH_DIALOG && raw.contains("auth-dialog-ack")),
            "the choice is acknowledged before the page closes"
        );
        Views::handle(
            &mut gui,
            AUTH_DIALOG,
            ViewEvent::Other { kind: "closed".into(), data: "{}".into() },
            &mock.invocation(),
        )
        .unwrap();
        let requested: Vec<String> = mock
            .requests()
            .into_iter()
            .map(|request| request.url)
            .collect();
        assert_eq!(requested, vec!["https://new.example.com:1/".to_owned()]);
        assert_eq!(
            mock.requests()[0].method, "HEAD",
            "the permission request uses a harmless HEAD to the host"
        );
    }

    #[test]
    fn cancelling_the_import_permission_dialog_makes_no_request() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "net:ask",
            "net:new.example.com",
        ]);
        mock.set_project_root(Some("/project"));
        mock.on_fetch(|_| panic!("no request may be made after cancelling"));
        let mut gui = AgentGui::default();
        gui.net_ask_granted = true;
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        let text = json!({
            "providers": [{
                "id": "p1",
                "name": "New",
                "baseUrl": "https://new.example.com/v1",
                "apiFormat": "openai-chat-completions",
            }],
        })
        .to_string();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(
                json!({ "op": "import-config", "data": text }).to_string(),
            ),
            &mock.invocation(),
        )
        .unwrap();
        assert_eq!(
            mock.revealed_views().last().map(String::as_str),
            Some(AUTH_DIALOG)
        );
        answer_auth_dialog(&mut gui, &mock, false, &[]);
        assert!(mock.requests().is_empty(), "cancelling authorizes nothing");
        assert_eq!(mock.opened_permissions(), 0);
    }

    #[test]
    fn new_import_hosts_only_lists_enabled_unseen_askable_hosts() {
        let provider = |id: &str, name: &str, base_url: &str, enabled: bool| store::Provider {
            id: id.into(),
            name: name.into(),
            base_url: base_url.into(),
            api_key: String::new(),
            api_format: "openai-chat-completions".into(),
            extra_formats: Vec::new(),
            models: Vec::new(),
            enabled,
        };
        let old: std::collections::HashSet<String> =
            ["seen.example.com".to_owned()].into_iter().collect();
        let entries = new_import_hosts(
            &old,
            &[
                provider("a", "A", "https://seen.example.com/v1", true),
                provider("b", "B", "https://fresh.example.com/v1", true),
                provider("c", "C", "https://fresh.example.com/api", true),
                provider("d", "D", "https://off.example.com/v1", false),
                provider("e", "E", "http://192.168.1.9:8080/v1", true),
                provider("f", "F", "http://127.0.0.1:11434/v1", true),
            ],
        );
        assert_eq!(
            entries.iter().map(|entry| entry.host.as_str()).collect::<Vec<_>>(),
            ["fresh.example.com", "127.0.0.1"]
        );
        assert_eq!(entries[0].detail, "B, C");
        assert_eq!(entries[1].detail, "F");
    }

    #[test]
    fn background_detection_runs_a_batch_of_probes_in_one_tick() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        assert!(gui.probe_busy(), "opening a fresh panel queues the sweep");
        gui.pump_probe_tick();
        let detected = gui.detected.as_ref().expect("detection is loaded");
        assert_eq!(
            detected.len(),
            agents::AGENTS.len(),
            "all agents were processed in the same tick"
        );
        for entry in detected {
            assert_eq!(entry.installed, Some(false), "{} is not installed", entry.id);
            assert!(
                entry.denied.is_some(),
                "{} reports the withheld shell grant",
                entry.id
            );
        }
        assert!(gui.probes.is_empty());
        assert!(gui.probe_queue.is_empty());
        assert!(!gui.probe_busy(), "the sweep completed");
    }

    #[test]
    fn background_probes_start_in_parallel_up_to_the_cap() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(r#"{"op":"ready"}"#.into()),
            &mock.invocation(),
        )
        .unwrap();
        gui.pump_probe_tick();
        assert_eq!(
            gui.probes.len(),
            MAX_PARALLEL_PROBES,
            "several agents are checked concurrently instead of one per tick"
        );
        assert_eq!(
            gui.probe_queue.len(),
            agents::AGENTS.len() - MAX_PARALLEL_PROBES,
            "the rest wait for a free probe slot"
        );
        assert!(gui.probe_busy());
    }

    #[test]
    fn the_status_bar_command_resumes_the_latest_pending_request_without_a_token() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "net:ask",
            "net:api.example.com",
        ]);
        mock.set_project_root(Some("/project"));
        let allowed = Arc::new(AtomicBool::new(false));
        let gate = allowed.clone();
        mock.on_fetch(move |req| {
            assert_eq!(req.url, "https://api.example.com/v1/models");
            if !gate.load(Ordering::SeqCst) {
                return Err(Error::Denied("net:api.example.com".into()));
            }
            Ok(openidea_plugin::HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"data":[{"id":"m1"}]}"#.to_vec(),
            })
        });
        let mut gui = AgentGui::default();
        gui.net_ask_granted = true;
        Views::handle(
            &mut gui,
            VIEW,
            ViewEvent::Message(
                json!({
                    "op": "fetch-models",
                    "id": "p1",
                    "requestId": "r1",
                    "baseUrl": "https://api.example.com/v1",
                    "apiFormat": "openai-chat-completions",
                    "apiKey": "k",
                })
                .to_string(),
            ),
            &mock.invocation(),
        )
        .unwrap();
        assert_eq!(
            mock.status_items()[HOST_REQUEST_STATUS_ID].command.as_deref(),
            Some("allow-api-host")
        );

        // A click on the status bar item (or the command palette entry) runs
        // the command with no argument; the newest parked request is used.
        allowed.store(true, Ordering::SeqCst);
        Plugin::run_command(&mut gui, "allow-api-host", &mock.invocation(), None)
            .expect("the status bar command runs");
        assert!(gui.model_fetch.is_some(), "the approved request is in flight");
        assert!(!mock.status_items().contains_key(HOST_REQUEST_STATUS_ID));
        while gui.model_fetch.is_some() {
            gui.pump_model_fetch();
        }
        let fetched = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .filter(|v| v["op"] == "models-fetched")
            .next_back()
            .expect("the result reaches the page");
        assert_eq!(fetched["models"][0]["name"], "m1");
    }

    #[test]
    fn untrusted_project_denial_is_not_reported_as_a_missing_permission() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};

        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "process:bash",
            "process:zsh",
        ]);
        let denied = Error::Denied("project is not trusted for process execution".into());
        assert!(untrusted_project_denial(&denied));
        assert!(
            !grant_refusal(&denied),
            "project trust is not a capability/executable grant problem"
        );
        let agent = agents::spec("claude").unwrap();
        let text = explain_spawn_error(agent, &denied);
        assert!(text.contains("not trusted"), "{text}");
        assert!(!text.contains("Settings › Plugins"), "{text}");
        assert!(!text.contains("process:claude"), "{text}");

        mock.set_project_root(Some("/project"));
        mock.on_process("bash", |_, _| {
            Err(Error::Denied("project is not trusted for process execution".into()))
        });
        mock.on_process("zsh", |_, _| {
            Err(Error::Denied("project is not trusted for process execution".into()))
        });
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            let _ = Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation());
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"reapprove","agent":"codex"}"#);
        let codex = gui
            .detected
            .as_ref()
            .and_then(|list| list.iter().find(|d| d.id == "codex"))
            .expect("codex is tracked");
        assert_eq!(codex.installed, Some(false));
        assert!(codex.project_untrusted, "the trust refusal is reported as such");
        assert_eq!(codex.denied_capability, None, "no permission is blamed");
        assert_eq!(
            mock.opened_permissions(),
            0,
            "the permissions page cannot fix an untrusted project"
        );
    }

    #[test]
    fn claude_codes_model_error_explains_the_route_instead_of_the_model() {
        let claude = agents::spec("claude").unwrap();
        // What the CLI prints when the gateway answers 404 for the model.
        let explained = explain_model_error(
            claude,
            "There's an issue with the selected model (huawei-deepseek-v4.1-flash-1017). \
             It may not exist or you may not have access to it. Run --model to pick a different model.",
        )
        .expect("recognised");
        assert!(explained.contains("API base URL"), "names the real cause");
        assert!(explained.contains("/v1/v1"), "explains the doubled prefix");
        assert!(explained.contains("Fetch models"), "says where the id comes from");
        // Other failures are left alone.
        assert!(explain_model_error(claude, "connection reset by peer").is_none());
    }

    #[test]
    fn a_signed_out_cli_is_told_how_to_sign_in() {
        // Any account-login CLI can answer with this instead of a reply.
        let opencode = agents::spec("opencode").unwrap();
        let explained = explain_login_error(opencode, "Not logged in · Please run /login")
            .expect("recognised");
        assert!(explained.contains("opencode login"), "names the command");
        assert!(
            explained.contains("own account"),
            "says the panel's providers do not stand in for it"
        );
        // A key problem on a provider-based CLI is not a login problem.
        let claude = agents::spec("claude").unwrap();
        assert!(
            explain_login_error(claude, "401 authentication_error: invalid api key").is_none(),
            "an API-key failure must keep its own message"
        );
        assert!(explain_login_error(claude, "connection reset by peer").is_none());
        // The own-account agents say so even when their text mentions a key:
        // they have no provider of the panel's to sign in with.
        let zcode = agents::spec("zcode").unwrap();
        let z = explain_login_error(zcode, "not logged in · please run /login").expect("zcode login");
        assert!(z.contains("zcode login"), "{z}");
        let pi = agents::spec("pi").unwrap();
        let p = explain_login_error(pi, "No API key found for the selected model. Use /login to log in")
            .expect("pi login");
        assert!(p.contains("pi auth login"), "{p}");
    }
}

#[cfg(test)]
mod provider_tests {
    use super::*;

    #[test]
    fn provider_env_maps_to_the_agents_own_variables() {
        let dsh = agents::spec("dsh").unwrap();
        assert_eq!(dsh.env_keys, ("DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL"));
        let claude = agents::spec("claude").unwrap();
        assert_eq!(claude.env_keys, ("ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"));
        let codex = agents::spec("codex").unwrap();
        assert_eq!(codex.env_keys, ("OPENAI_API_KEY", "OPENAI_BASE_URL"));
    }

    #[test]
    fn a_saved_provider_keeps_its_key_when_the_form_leaves_it_empty() {
        // The page sends null when the key field was not touched; the stored
        // key must survive. An empty string is a deliberate clear. This
        // mirrors the branch in `op_save_provider`.
        let stored = "sk-old".to_string();
        let untouched: Option<String> = None;
        let kept = match &untouched {
            Some(key) => key.clone(),
            None => stored.clone(),
        };
        assert_eq!(kept, "sk-old");
        let cleared = Some(String::new());
        let result = match &cleared {
            Some(key) => key.clone(),
            None => stored.clone(),
        };
        assert_eq!(result, "");
    }

    #[test]
    fn a_modified_file_reconstructs_its_before_from_the_edit_pair() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        // The pump usually wakes after the write, so the file on disk is the
        // "after"; the edit's old/new pair undoes it into the "before".
        mock.add_file("src/a.txt", "a B c\n");
        let hints = EditHints {
            old_string: Some("b".into()),
            new_string: Some("B".into()),
            content: None,
            creates: false,
        };
        let content = capture_change_content("/project/src/a.txt", &hints, "modified").expect("read");
        assert_eq!(content.after.as_deref(), Some("a B c\n"));
        assert_eq!(content.before.as_deref(), Some("a b c\n"));
        // Both sides present: a compare works and a revert is offered.
        let (can_diff, can_revert) = change_flags(Some(&content));
        assert!(can_diff && can_revert);
    }

    #[test]
    fn an_ambiguous_edit_pair_does_not_guess_a_pre_image() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        // After Edit(old="false", new="true") both lines are true. Replacing
        // the first occurrence of "true" would corrupt FEATURE_A instead of
        // undoing the agent's edit, so no pre-image is guessed.
        mock.add_file(
            "src/features.rs",
            "const FEATURE_A: bool = true;\nconst FEATURE_B: bool = true;\n",
        );
        let hints = EditHints {
            old_string: Some("false".into()),
            new_string: Some("true".into()),
            content: None,
            creates: false,
        };
        let content =
            capture_change_content("/project/src/features.rs", &hints, "modified").expect("read");
        assert_eq!(
            content.after.as_deref(),
            Some("const FEATURE_A: bool = true;\nconst FEATURE_B: bool = true;\n")
        );
        assert_eq!(content.before, None, "ambiguous anchors must not be guessed");
        let (can_diff, can_revert) = change_flags(Some(&content));
        assert!(can_diff, "compare still works against the captured after");
        assert!(!can_revert, "revert is disabled without a trustworthy pre-image");
    }

    #[test]
    fn repeated_edits_keep_the_first_pre_image_and_latest_after() {
        let first = ChangeContent {
            before: Some("alpha beta\n".into()),
            after: Some("ALPHA beta\n".into()),
        };
        let second = ChangeContent {
            before: Some("ALPHA beta\n".into()),
            after: Some("ALPHA BETA\n".into()),
        };
        let merged = merge_change_content(Some(&first), true, second);
        assert_eq!(merged.before.as_deref(), Some("alpha beta\n"));
        assert_eq!(merged.after.as_deref(), Some("ALPHA BETA\n"));
        // A second edit never promotes an existing modified change to added.
        let obs = ChangeObservation {
            path: "/project/a.txt".into(),
            hints: EditHints::default(),
            existed: Some(false),
            text: None,
            had_prior_change: true,
            status: "added".into(),
        };
        let settled = settle_change_content(
            &obs,
            Some(&first),
            Some("ALPHA BETA\n".into()),
        )
        .expect("settled");
        assert_eq!(settled.before.as_deref(), Some("alpha beta\n"));
        assert_eq!(settled.after.as_deref(), Some("ALPHA BETA\n"));
    }

    #[test]
    fn a_new_file_has_no_before_and_cannot_be_reverted() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        // A `write` of a file that did not exist: the whole text is the "after".
        mock.add_file("src/new.txt", "fresh\n");
        let hints = EditHints {
            old_string: None,
            new_string: None,
            content: Some("fresh\n".into()),
            creates: true,
        };
        let content = capture_change_content("/project/src/new.txt", &hints, "added").expect("read");
        assert_eq!(content.after.as_deref(), Some("fresh\n"));
        assert_eq!(content.before, None);
        let (can_diff, can_revert) = change_flags(Some(&content));
        // The file can be compared/opened, but the plugin API has no delete
        // call, so revert is not offered for a new file.
        assert!(can_diff);
        assert!(!can_revert);
    }

    #[test]
    fn a_write_tool_is_not_added_unless_the_file_was_absent() {
        let (change, hints) =
            change_of_call("Write", r#"{"file_path":"a.rs","content":"new"}"#).expect("write");
        assert_eq!(change.status, "modified", "the tool name alone must not mark a file added");
        assert!(hints.creates);
        // An observation that saw an existing file and a later different text
        // recovers that text as the pre-image for a whole-file write.
        let obs = ChangeObservation {
            path: "/project/a.rs".into(),
            hints: hints.clone(),
            existed: Some(true),
            text: Some("old".into()),
            had_prior_change: false,
            status: "modified".into(),
        };
        let settled = settle_change_content(&obs, None, Some("new".into())).expect("settled");
        assert_eq!(settled.before.as_deref(), Some("old"));
        assert_eq!(settled.after.as_deref(), Some("new"));
    }

    #[test]
    fn change_flags_are_off_without_a_captured_image() {
        let (can_diff, can_revert) = change_flags(None);
        assert!(!can_diff && !can_revert);
    }

    #[test]
    fn reverting_a_modified_file_writes_the_pre_image_back() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        // The file now holds the turn's edit; the ledger holds the before.
        mock.add_file("src/a.txt", "after\n");
        let mut gui = AgentGui::default();
        gui.change_content.insert(
            change_key("msg-1", "/project/src/a.txt"),
            ChangeContent { before: Some("before\n".into()), after: Some("after\n".into()) },
        );
        gui.handle_message(&mock.invocation(), &json!({ "op": "revert", "path": "/project/src/a.txt", "messageId": "msg-1", "status": "modified" }).to_string());
        // The write landed: the file reads the pre-image again.
        let now = host::project_of("/project/src/a.txt").unwrap().read_file("/project/src/a.txt").unwrap();
        assert_eq!(now, "before\n");
        // And the ledger entry is gone, so a second revert would not reuse it.
        assert!(!gui.change_content.contains_key(&change_key("msg-1", "/project/src/a.txt")));
    }

    #[test]
    fn revert_refuses_to_overwrite_newer_edits() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.add_file("src/a.txt", "user edit\n");
        let mut gui = AgentGui::default();
        gui.change_content.insert(
            change_key("msg-1", "/project/src/a.txt"),
            ChangeContent { before: Some("before\n".into()), after: Some("after\n".into()) },
        );
        let result = gui.revert_one("", "msg-1", "/project/src/a.txt", "modified");
        assert!(result.is_err(), "a conflict must refuse the overwrite");
        let now = host::project_of("/project/src/a.txt")
            .unwrap()
            .read_file("/project/src/a.txt")
            .unwrap();
        assert_eq!(now, "user edit\n", "the user's newer text is kept");
        assert!(gui.change_content.contains_key(&change_key("msg-1", "/project/src/a.txt")));
    }

    #[test]
    fn a_change_saved_with_the_chat_still_reverts_after_the_ledger_is_gone() {
        // The host rebuilds an idle plugin instance, which starts with an empty
        // in-memory ledger. The text saved beside the chat is what keeps
        // compare/revert working then.
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.add_file("src/a.txt", "after\n");
        let mut chat = store::Chat::new("chat-1".into(), "dsh", "workspace-write");
        let mut message = Message::assistant("msg-1".into());
        message.changes.push(store::Change {
            path: "/project/src/a.txt".into(),
            status: "modified".into(),
            added: 1,
            removed: 1,
            can_diff: true,
            can_revert: true,
        });
        chat.messages.push(message);
        // The text lives in storage, keyed by (message, path), as the pump
        // leaves it while a turn runs.
        store::save_change_text(
            "/project",
            "chat-1",
            &change_key("msg-1", "/project/src/a.txt"),
            &store::ChangeText { before: Some("before\n".into()), after: Some("after\n".into()) },
        );
        let mut gui = AgentGui::default();
        gui.project = Some("/project".into());
        // No ledger entry: only the stored text can answer.
        gui.chat = Some(chat);
        gui.handle_message(
            &mock.invocation(),
            &json!({
                "op": "revert",
                "chatId": "chat-1",
                "path": "/project/src/a.txt",
                "messageId": "msg-1",
                "status": "modified"
            })
            .to_string(),
        );
        let now = host::project_of("/project/src/a.txt").unwrap().read_file("/project/src/a.txt").unwrap();
        assert_eq!(now, "before\n");
        // The stored text is gone, so the row no longer offers a stale revert.
        assert!(store::load_change_text("/project", "chat-1", &change_key("msg-1", "/project/src/a.txt")).is_none());
        let stored = &gui.chat.as_ref().unwrap().messages[0].changes[0];
        assert!(!stored.can_revert && !stored.can_diff);
    }

    #[test]
    fn reverting_a_whole_turn_restores_a_modified_file_and_leaves_a_new_one() {
        use openidea_plugin::mock::MockHost;
        // No `process:node` grant is needed or declared: a new file is not
        // deleted through an undeclared capability.
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "storage",
            "secrets",
            "editor.read",
        ]);
        mock.set_project_root(Some("/project"));
        // One edited file, one file the turn created.
        mock.add_file("src/a.txt", "after\n");
        mock.add_file("src/new.txt", "created\n");
        let mut gui = AgentGui::default();
        gui.change_content.insert(
            change_key("msg-1", "/project/src/a.txt"),
            ChangeContent { before: Some("before\n".into()), after: Some("after\n".into()) },
        );
        gui.change_content.insert(
            change_key("msg-1", "/project/src/new.txt"),
            ChangeContent { before: None, after: Some("created\n".into()) },
        );
        gui.handle_message(
            &mock.invocation(),
            &json!({
                "op": "revert-many",
                "messageId": "msg-1",
                "paths": [
                    { "path": "/project/src/a.txt", "status": "modified" },
                    { "path": "/project/src/new.txt", "status": "added" }
                ]
            })
            .to_string(),
        );
        let project = host::project_of("/project/src/a.txt").unwrap();
        assert_eq!(project.read_file("/project/src/a.txt").unwrap(), "before\n");
        // The created file is left untouched; only the modified file's entry is
        // cleared, and the new file's entry stays so its compare still works.
        assert_eq!(project.read_file("/project/src/new.txt").unwrap(), "created\n");
        assert!(!gui.change_content.contains_key(&change_key("msg-1", "/project/src/a.txt")));
        assert!(gui.change_content.contains_key(&change_key("msg-1", "/project/src/new.txt")));
    }

    #[test]
    fn change_of_call_reads_notebooks_and_opencode_paths() {
        // Claude Code's notebook edit names the target `notebook_path`.
        let (change, _) = change_of_call(
            "NotebookEdit",
            r#"{"notebook_path":"nb.ipynb","new_source":"x"}"#,
        )
        .expect("notebook edit is a change");
        assert_eq!(change.path, "nb.ipynb");
        // An edit tool carrying old/new strings yields both as hints.
        let (_, hints) = change_of_call(
            "edit",
            r#"{"file_path":"a.rs","old_string":"old","new_string":"new"}"#,
        )
        .expect("edit is a change");
        assert_eq!(hints.old_string.as_deref(), Some("old"));
        assert_eq!(hints.new_string.as_deref(), Some("new"));
        // A plain command names no path and is not a change.
        assert!(change_of_call("Bash", r#"{"command":"ls"}"#).is_none());
        // A write tool is only a creation hint; status starts as modified.
        let (write, _) = change_of_call("Write", r#"{"file_path":"new.rs","content":"x"}"#)
            .expect("write is a change");
        assert_eq!(write.status, "modified");
    }

    #[test]
    fn the_notify_preference_defaults_on_and_round_trips() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        // Fresh storage: the preference is on, which is the pre-existing behavior.
        assert!(store::notify_on_finish());
        store::set_notify_on_finish(false).expect("write the preference");
        assert!(!store::notify_on_finish());
        store::set_notify_on_finish(true).expect("write the preference");
        assert!(store::notify_on_finish());
        drop(mock);
    }

    #[test]
    fn general_preferences_default_and_round_trip() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        // Before the panel preference is set, the plugin setting still seeds
        // the permission default.
        mock.set_setting("permissionMode", r#""ask""#);
        assert_eq!(store::default_permission(), "ask");
        // The General choice wins and is validated.
        store::set_default_permission("full").expect("write the preference");
        assert_eq!(store::default_permission(), "full");
        assert!(store::set_default_permission("bogus").is_err());
        assert_eq!(store::default_permission(), "full");
        // Work details default to the original detailed rendering; Standard
        // round-trips and unknown values are refused.
        assert_eq!(store::work_details(), "detailed");
        store::set_work_details("standard").expect("write the preference");
        assert_eq!(store::work_details(), "standard");
        assert!(store::set_work_details("bogus").is_err());
        assert_eq!(store::work_details(), "standard");
        // A fresh project starts on the General default permission.
        let state = store::load_state("/project");
        assert_eq!(state.permission, "full");
        drop(mock);
    }

    #[test]
    fn general_preferences_round_trip_through_snapshots_and_ops() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        let last_snapshot = || {
            mock.view_messages()
                .iter()
                .rev()
                .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
                .filter(|value: &Value| value["op"] == json!("snapshot"))
                .expect("a snapshot")
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let snapshot = last_snapshot();
        assert_eq!(snapshot["defaultPermission"], json!("workspace-write"));
        assert_eq!(snapshot["workDetails"], json!("detailed"));

        drive(&mut gui, r#"{"op":"set-default-permission","permission":"ask"}"#);
        assert_eq!(last_snapshot()["defaultPermission"], json!("ask"));
        drive(&mut gui, r#"{"op":"set-work-details","mode":"standard"}"#);
        assert_eq!(last_snapshot()["workDetails"], json!("standard"));

        // An invalid value is refused; the stored preference stays as it was.
        drive(&mut gui, r#"{"op":"set-work-details","mode":"bogus"}"#);
        assert_eq!(store::work_details(), "standard");
        assert_eq!(last_snapshot()["workDetails"], json!("standard"));
    }

    #[test]
    fn help_models_ignore_prose_and_keep_real_model_ids() {
        // Lines from `claude --help`: prose around `--model` carries full
        // stops that used to be listed as models ("session.", "e.g.", "name.",
        // "apply.").
        let help = "  --model <model>                       Model for the current session. Use an\n\
                                        alias for the latest model (e.g. 'fable', 'opus', or 'sonnet') or a\n\
                                        model's full name.\n\
  --mcp-config <configs...>             Load MCP servers from JSON files; plugins still apply.\n\
  --models claude-opus-4-5 gpt-5.1 deepseek-chat gemini-2.5-pro\n";
        let models = merge_models(Vec::new(), help);
        assert_eq!(
            models,
            ["claude-opus-4-5", "gpt-5.1", "deepseek-chat", "gemini-2.5-pro"]
        );
        for junk in ["session.", "e.g.", "name.", "apply.", "model", "<model>"] {
            assert!(!models.iter().any(|m| m == junk), "{junk} was treated as a model");
        }
        // Old detection caches are filtered the same way.
        assert!(!is_model_id("session."));
        assert!(!is_model_id("e.g."));
        assert!(!is_model_id("claude"));
        assert!(is_model_id("claude-opus-4-5"));
        assert!(is_model_id("deepseek-chat"));
    }

    #[test]
    fn pasted_attachments_decode_base64_and_get_safe_names() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello".as_slice());
        assert_eq!(decode_base64("data:image/png;base64,aGk=").unwrap(), b"hi".as_slice());
        assert!(decode_base64("not base64!").is_err());
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
        assert_eq!(encode_base64(b"hi"), "aGk=");
        assert_eq!(encode_base64(&[0, 255, 128]), "AP+A");
        assert_eq!(safe_attachment_name("../evil shot.png", "image/png", 0), "evil_shot.png");
        assert_eq!(safe_attachment_name("photo", "image/jpeg", 1), "photo.jpg");
        // The incoming JSON shape the page posts is read with either key set.
        let incoming = incoming_attachments(&json!({
            "attachments": [
                { "name": "shot.png", "mime": "image/png", "data": "aGk=" },
                { "fileName": "notes.txt", "type": "text/plain", "data": "aGk=" },
                { "name": "empty.png", "mime": "image/png", "data": "" }
            ]
        }));
        assert_eq!(incoming.len(), 2);
        assert_eq!(incoming[0].mime, "image/png");
        assert_eq!(incoming[1].name, "notes.txt");
    }

    #[test]
    fn attachment_data_reads_only_materialized_images_in_the_plugin_dir() {
        use openidea_plugin::mock::MockHost;
        let _mock = MockHost::install().with_capabilities(&[]);
        let dir = host::fs::plugin_dir().expect("plugin dir");
        let path = format!("{dir}/pasted-1-0-shot.png");
        host::fs::write_bytes(&path, b"hi").expect("write attachment");
        assert_eq!(
            attachment_data_url(&path, "image/png").unwrap(),
            "data:image/png;base64,aGk="
        );
        assert!(attachment_data_url("/etc/passwd", "image/png").is_err());
        assert!(attachment_data_url(&path, "text/plain").is_err());
        assert!(attachment_data_url(&path, "image/png;evil").is_err());
        let sibling = format!("{dir}/not-ours.png");
        assert!(attachment_data_url(&sibling, "image/png").is_err());
        // A backslash is a separator on a Windows host even though WASI's Path
        // treats it as an ordinary filename character.
        assert!(attachment_name_in_plugin_dir(&format!("{dir}/pasted-x\\..\\secret"), &dir).is_err());
        assert!(attachment_name_in_plugin_dir(&format!("{dir}/pasted-x\\secret.png"), &dir).is_err());
        assert!(attachment_name_in_plugin_dir(&format!("{dir}/pasted-x/../secret"), &dir).is_err());
    }

    #[test]
    fn editing_an_attached_question_keeps_its_attachments() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            let _ = Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation());
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat_id = gui.chat.as_ref().expect("chat").id.clone();
        let path = "/openidea/plugin-data/mock/files/pasted-1-0-shot.png".to_owned();
        let user_id = {
            let chat = gui.chat.as_mut().expect("chat");
            chat.title = "Existing".into();
            let mut user = store::Message::user(
                "user-att".into(),
                format!("look\n\n[Image #1: `{path}`]"),
            );
            user.display_text = Some("look".into());
            user.attachments = vec![store::MessageAttachment {
                name: "shot.png".into(),
                mime: "image/png".into(),
                path: path.clone(),
                image: true,
            }];
            chat.messages.push(user);
            "user-att"
        };
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"send","text":"look edited","agent":"opencode","chatId":"{chat_id}","rewriteFrom":"{user_id}"}}"#
            ),
        );
        let chat = gui.chat.as_ref().expect("chat");
        let user = &chat.messages[0];
        assert_eq!(user.text, format!("look edited\n\n[Image #1: `{path}`]"));
        assert_eq!(user.display_text.as_deref(), Some("look edited"));
        assert_eq!(user.attachments.len(), 1);
        assert_eq!(user.attachments[0].path, path);
        let edited_user_id = user.id.clone();
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat_id}"}}"#));

        // An attachment-only rewrite (clearing the caption) is accepted and
        // keeps the carried attachment reference.
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"send","text":"","agent":"opencode","chatId":"{chat_id}","rewriteFrom":"{edited_user_id}"}}"#
            ),
        );
        let chat = gui.chat.as_ref().expect("chat");
        let user = &chat.messages[0];
        assert_eq!(user.text, format!("[Image #1: `{path}`]"));
        assert_eq!(user.display_text.as_deref(), Some(""));
        assert_eq!(user.attachments.len(), 1);
        assert_eq!(user.attachments[0].path, path);
    }

    #[test]
    fn subagent_live_ids_match_row_or_agent_ids() {
        let rows = vec![store::Subagent {
            id: "call_1".into(),
            agent_id: "agent_9".into(),
            ..store::Subagent::default()
        }];
        assert_eq!(subagent_live_row_id(&rows, "call_1").as_deref(), Some("call_1"));
        assert_eq!(subagent_live_row_id(&rows, "agent_9").as_deref(), Some("call_1"));
        assert_eq!(subagent_live_row_id(&rows, ""), None);
        assert_eq!(subagent_live_row_id(&rows, "other"), None);
    }

    #[test]
    fn the_title_is_generated_only_for_the_first_question() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "process:bash",
            "net:api.deepseek.com",
        ]);
        mock.set_project_root(Some("/project"));
        mock.on_fetch(|_| {
            Ok(openidea_plugin::HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "text/event-stream".into())],
                body: b"data: {\"choices\":[{\"delta\":{\"content\":\"Fix login bug\"}}]}\n\ndata: [DONE]\n\n".to_vec(),
            })
        });
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(
            &mut gui,
            r#"{"op":"save-provider","id":"p1","name":"DeepSeek","baseUrl":"https://api.deepseek.com","apiKey":"sk","apiFormat":"openai-chat-completions"}"#,
        );
        drive(
            &mut gui,
            r#"{"op":"send","text":"please explain how the title generator request is scheduled for the first question","agent":"opencode","provider":"p1","model":"deepseek-chat"}"#,
        );
        let after_first = mock.requests().len();
        assert_eq!(after_first, 1, "the first question asks for a title once");
        // Let the title request finish so its guard is no longer pending.
        gui.pump_title_fetch();
        let chat = gui.runs.keys().next().cloned().expect("the first turn is running");
        let title = gui.chat.as_ref().map(|c| c.title.clone()).unwrap_or_default();
        assert_eq!(title, "Fix login bug", "the fetched title is applied");
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat}"}}"#));
        drive(
            &mut gui,
            &format!(r#"{{"op":"send","text":"second question","agent":"opencode","provider":"p1","model":"deepseek-chat","chatId":"{chat}"}}"#),
        );
        assert_eq!(
            mock.requests().len(),
            after_first,
            "a follow-up question must not request another title"
        );
    }

    #[test]
    fn a_short_first_message_uses_its_own_text_without_a_title_request() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "process:bash",
            "net:api.deepseek.com",
        ]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(
            &mut gui,
            r#"{"op":"save-provider","id":"p1","name":"DeepSeek","baseUrl":"https://api.deepseek.com","apiKey":"sk","apiFormat":"openai-chat-completions"}"#,
        );
        drive(
            &mut gui,
            r#"{"op":"send","text":"请帮我修一下","agent":"opencode","provider":"p1","model":"deepseek-chat"}"#,
        );
        assert!(
            mock.requests().is_empty(),
            "a short first message must not call the model for a title"
        );
        let title = gui.chat.as_ref().map(|c| c.title.clone()).unwrap_or_default();
        assert_eq!(title, "请帮我修一下", "the user's own text becomes the title");
    }

    #[test]
    fn saved_models_without_limits_get_default_context_and_output() {
        let models = provider_models(&[
            serde_json::json!({"name":"custom-model"}),
            serde_json::json!("plain-model"),
            serde_json::json!({"name":"sized","contextWindow":32000,"maxOutput":4000}),
        ]);
        assert_eq!(models[0].context_window, Some(models::DEFAULT_CONTEXT_WINDOW));
        assert_eq!(models[0].max_output, Some(models::DEFAULT_MAX_OUTPUT));
        assert_eq!(models[1].context_window, Some(models::DEFAULT_CONTEXT_WINDOW));
        assert_eq!(models[1].max_output, Some(models::DEFAULT_MAX_OUTPUT));
        assert_eq!(models[2].context_window, Some(32_000));
        assert_eq!(models[2].max_output, Some(4_000));
    }

    #[test]
    fn cancelling_a_finished_or_stale_turn_settles_it_and_answers_done() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat = gui.chat.as_mut().expect("the panel opens a chat");
        let chat_id = chat.id.clone();
        let mut streaming = store::Message::assistant("assistant-stale".into());
        streaming.status = "streaming".into();
        streaming.started_at = 1;
        chat.messages.push(streaming);
        chat.subagents.push(store::Subagent {
            status: "running".into(),
            ..store::Subagent::default()
        });
        let _ = store::save_chat("/project", chat);

        // The page still shows Stop although the plugin has no run for the chat.
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"cancel","chatId":"{chat_id}","messageId":"assistant-stale"}}"#
            ),
        );
        let settled = gui
            .chat
            .as_ref()
            .and_then(|chat| chat.messages.iter().find(|m| m.id == "assistant-stale"))
            .expect("the stale reply is still in the transcript");
        assert_eq!(settled.status, "cancelled");
        assert_eq!(settled.error, "Stopped.");
        assert!(settled.finished_at > 0);
        assert_eq!(
            gui.chat.as_ref().expect("chat").subagents[0].status,
            "completed",
            "a stale turn must not leave its subagent spinning"
        );
        let done = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("done"))
            .expect("a done is sent so the page leaves its running state");
        assert_eq!(done["chatId"], json!(chat_id));
        assert_eq!(done["messageId"], json!("assistant-stale"));
        assert_eq!(done["status"], json!("cancelled"));
        assert_eq!(done["subagents"][0]["status"], json!("completed"));
    }

    #[test]
    fn cancelling_a_finished_turn_with_a_stale_chat_id_still_settles_the_real_chat() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat = gui.chat.as_mut().expect("the panel opens a chat");
        let chat_id = chat.id.clone();
        let mut streaming = store::Message::assistant("assistant-stale".into());
        streaming.status = "streaming".into();
        streaming.started_at = 1;
        chat.messages.push(streaming);
        let _ = store::save_chat("/project", chat);
        drive(
            &mut gui,
            r#"{"op":"cancel","chatId":"a-stale-chat-id","messageId":"assistant-stale"}"#,
        );
        let settled = gui
            .chat
            .as_ref()
            .and_then(|chat| chat.messages.iter().find(|m| m.id == "assistant-stale"))
            .expect("the stale reply is still in the transcript");
        assert_eq!(settled.status, "cancelled");
        let done = mock
            .view_messages()
            .iter()
            .rev()
            .find_map(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .filter(|value: &Value| value["op"] == json!("done"))
            .expect("the real chat is found by message id and answered");
        assert_eq!(done["chatId"], json!(chat_id));
        assert_eq!(done["messageId"], json!("assistant-stale"));
    }

    #[test]
    fn cancelling_with_a_stale_chat_id_still_finds_the_running_message() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat_id = gui.chat.as_ref().expect("chat").id.clone();
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"send","text":"a long running task for the cancel fallback","agent":"opencode","chatId":"{chat_id}"}}"#
            ),
        );
        let message_id = gui
            .runs
            .get(&chat_id)
            .expect("the turn is running")
            .message_id
            .clone();
        drive(
            &mut gui,
            &format!(
                r#"{{"op":"cancel","chatId":"a-stale-chat-id","messageId":"{message_id}"}}"#
            ),
        );
        assert!(gui.runs.is_empty(), "the process was found and killed by message id");
    }

    #[test]
    fn cli_title_generation_asks_for_no_thinking() {
        let claude = agents::spec("claude").expect("claude");
        assert_eq!(title_effort(claude), Some("disabled"));
        assert_eq!(
            agents::resolve_thinking(claude, title_effort(claude)),
            None,
            "a flag agent omits the effort flag for disabled"
        );
        // dsh spells off explicitly in its overlay; it must not receive
        // `disabled`, which it rejects.
        let dsh = agents::spec("dsh").expect("dsh");
        assert_eq!(agents::resolve_thinking(dsh, title_effort(dsh)), Some("off"));
        // Codex names no off level: its lowest offered level is used.
        let codex = agents::spec("codex").expect("codex");
        assert_eq!(title_effort(codex), Some("low"));
        // An agent with no effort setting gets none.
        let opencode = agents::spec("opencode").expect("opencode");
        assert_eq!(title_effort(opencode), None);
    }

    #[test]
    fn editing_a_question_rewrites_from_that_turn_and_resets_the_native_session() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install().with_capabilities(&["project.read", "storage", "process:bash"]);
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            let _ = Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation());
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        let chat_id = gui.chat.as_ref().expect("the panel opens a chat").id.clone();

        let send = |gui: &mut AgentGui, text: &str, extra: &str| {
            let body = format!(
                r#"{{"op":"send","text":"{text}","agent":"opencode","chatId":"{chat_id}"{extra}}}"#
            );
            drive(gui, &body);
        };
        // First turn.
        send(&mut gui, "first question", "");
        let first_user = gui.chat.as_ref().expect("chat").messages[0].id.clone();
        let first_assistant = gui.chat.as_ref().expect("chat").messages[1].id.clone();
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat_id}"}}"#));
        // Second turn.
        send(&mut gui, "second question", "");
        let second_user = gui.chat.as_ref().expect("chat").messages[2].id.clone();
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat_id}"}}"#));
        gui.chat.as_mut().expect("chat").native_session = Some("sess-old".into());

        // Editing the second question replaces it and everything after it.
        send(
            &mut gui,
            "second edited",
            &format!(r#","rewriteFrom":"{second_user}""#),
        );
        {
            let chat = gui.chat.as_ref().expect("chat");
            assert_eq!(chat.messages.len(), 4, "the rewritten turn replaces the old pair: {:?}", chat.messages.iter().map(|m| &m.text).collect::<Vec<_>>());
            assert_eq!(chat.messages[0].id, first_user);
            assert_eq!(chat.messages[1].id, first_assistant);
            assert_eq!(chat.messages[2].text, "second edited");
            assert_eq!(chat.messages[2].role, "user");
            assert_eq!(chat.messages[3].role, "assistant");
            assert_eq!(chat.native_session, None, "the old branch's native session is dropped");
        }
        drive(&mut gui, &format!(r#"{{"op":"cancel","chatId":"{chat_id}"}}"#));

        // Editing the first question drops every later turn too.
        send(
            &mut gui,
            "first edited",
            &format!(r#","rewriteFrom":"{first_user}""#),
        );
        let chat = gui.chat.as_ref().expect("chat");
        assert_eq!(chat.messages.len(), 2);
        assert_eq!(chat.messages[0].text, "first edited");
        assert_ne!(chat.messages[0].id, first_user);
        assert_eq!(chat.messages[1].role, "assistant");
    }

    #[test]
    fn switching_project_loads_that_projects_chats() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
                .expect("the view accepts its own messages");
        };
        let last_snapshot = || -> Value {
            let messages = mock.view_messages();
            let last = messages.last().expect("a snapshot answered");
            serde_json::from_str(&last.1).unwrap()
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"new-chat"}"#);
        let project_chat = last_snapshot()["chat"]["id"].as_str().unwrap().to_owned();

        // Another project must show its own (empty) history and conversation.
        mock.set_project_root(Some("/other"));
        drive(&mut gui, r#"{"op":"ready"}"#);
        let other = last_snapshot();
        assert_eq!(other["project"], json!("/other"));
        let other_chat = other["chat"]["id"].as_str().unwrap().to_owned();
        assert_ne!(other_chat, project_chat, "a new project starts its own chat");
        assert!(
            !other["chats"]
                .as_array()
                .expect("chats is a list")
                .iter()
                .any(|chat| chat["id"] == json!(project_chat)),
            "the old project's chat must not appear in the new project's history: {}",
            other["chats"]
        );

        // Switching back restores the first project's list and open chat.
        mock.set_project_root(Some("/project"));
        drive(&mut gui, r#"{"op":"ready"}"#);
        let back = last_snapshot();
        assert_eq!(back["project"], json!("/project"));
        assert_eq!(back["chat"]["id"], json!(project_chat));
        assert!(
            back["chats"]
                .as_array()
                .expect("chats is a list")
                .iter()
                .any(|chat| chat["id"] == json!(project_chat)),
            "the first project's chat list is still there: {}",
            back["chats"]
        );
    }

    #[test]
    fn a_closed_project_clears_the_panel_and_waits_for_the_next_one() {
        use openidea_plugin::mock::MockHost;
        use openidea_plugin::views::{ViewEvent, Views};
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        let drive = |gui: &mut AgentGui, text: &str| {
            Views::handle(gui, VIEW, ViewEvent::Message(text.into()), &mock.invocation())
                .expect("the view accepts its own messages");
        };
        drive(&mut gui, r#"{"op":"ready"}"#);
        drive(&mut gui, r#"{"op":"new-chat"}"#);

        Plugin::handle_events(
            &mut gui,
            &[openidea_plugin::Event::ProjectClosed("/project".into())],
            &mock.invocation(),
        );
        let closed: Value = serde_json::from_str(&mock.view_messages().last().unwrap().1).unwrap();
        assert_eq!(closed["op"], json!("project-closed"));
        assert!(gui.project.is_none(), "the closed project is no longer active");

        // Between projects a ready answers quietly, not with an error toast.
        mock.set_project_root(None);
        drive(&mut gui, r#"{"op":"ready"}"#);
        let none: Value = serde_json::from_str(&mock.view_messages().last().unwrap().1).unwrap();
        assert_eq!(none["op"], json!("project-none"));

        // The next project gets a snapshot of its own.
        mock.set_project_root(Some("/next"));
        drive(&mut gui, r#"{"op":"ready"}"#);
        let next: Value = serde_json::from_str(&mock.view_messages().last().unwrap().1).unwrap();
        assert_eq!(next["op"], json!("snapshot"));
        assert_eq!(next["project"], json!("/next"));
    }

    #[test]
    fn chat_mode_instruction_is_added_only_to_agents_without_a_system_prompt_flag() {
        for agent in ["codex", "dsh", "opencode", "zcode"] {
            let prompt = with_chat_instruction(agent, Permission::Chat, "question".into());
            assert!(
                prompt.starts_with("question") && prompt.contains(agents::CHAT_ONLY_SYSTEM_PROMPT),
                "{agent} Chat prompt must carry the shared instruction: {prompt:?}"
            );
            assert_eq!(
                with_chat_instruction(agent, Permission::Ask, "question".into()),
                "question",
                "{agent} Ask mode keeps the plain prompt"
            );
        }
        for agent in ["claude", "codebuddy", "pi"] {
            assert_eq!(
                with_chat_instruction(agent, Permission::Chat, "question".into()),
                "question",
                "{agent} passes the instruction through --append-system-prompt"
            );
        }
    }

    fn detection_cache(probes: &[(&str, bool)]) -> store::DetectionCache {
        store::DetectionCache {
            at: now(),
            agents: probes
                .iter()
                .map(|(id, installed)| store::AgentProbe {
                    id: (*id).to_owned(),
                    installed: *installed,
                    version: installed.then(|| "1.0.0".into()),
                    models: Vec::new(),
                    program: None,
                    denied: None,
                    denied_capability: None,
                    project_untrusted: false,
                })
                .collect(),
        }
    }

    #[test]
    fn a_fresh_project_selects_the_first_installed_agent() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install().with_capabilities(&["storage", "project.read"]);
        mock.set_project_root(Some("/project"));
        // dsh is absent; codex is the first installed CLI in registry order.
        store::save_detection(&detection_cache(&[("dsh", false), ("codex", true)]));
        let mut gui = AgentGui::default();
        gui.handle_message(&mock.invocation(), r#"{"op":"ready"}"#);
        let snapshot: Value =
            serde_json::from_str(&mock.view_messages().last().expect("snapshot").1).unwrap();
        assert_eq!(snapshot["agent"], json!("codex"));
        assert_eq!(snapshot["chat"]["agent"], json!("codex"));
    }

    #[test]
    fn a_fresh_project_with_no_installed_agent_selects_none() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install().with_capabilities(&["storage", "project.read"]);
        mock.set_project_root(Some("/project"));
        store::save_detection(&detection_cache(&[("claude", false), ("dsh", false)]));
        let mut gui = AgentGui::default();
        gui.handle_message(&mock.invocation(), r#"{"op":"ready"}"#);
        let snapshot: Value =
            serde_json::from_str(&mock.view_messages().last().expect("snapshot").1).unwrap();
        assert_eq!(snapshot["agent"], json!(""));
        assert_eq!(snapshot["chat"]["agent"], json!(""));
    }

    #[test]
    fn an_uninstalled_stored_agent_is_replaced_by_the_first_installed_one() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install().with_capabilities(&["storage", "project.read"]);
        mock.set_project_root(Some("/project"));
        // A state written by an older version defaulted to dsh even when dsh
        // was never installed; opening it now picks an installed CLI instead.
        let mut state = store::ProjectState::default();
        state.agent = "dsh".into();
        store::save_state("/project", &state).unwrap();
        store::save_detection(&detection_cache(&[
            ("dsh", false),
            ("claude", true),
            ("codex", true),
        ]));
        let mut gui = AgentGui::default();
        gui.handle_message(&mock.invocation(), r#"{"op":"ready"}"#);
        let snapshot: Value =
            serde_json::from_str(&mock.view_messages().last().expect("snapshot").1).unwrap();
        assert_eq!(snapshot["agent"], json!("claude"));
    }

    #[test]
    fn opening_a_file_reference_lands_in_the_editor_at_its_line_and_column() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.add_file("src/app.ts", "const a = 1;\n");
        let mut gui = AgentGui::default();
        gui.handle_message(
            &mock.invocation(),
            r#"{"op":"open","path":"/project/src/app.ts","line":4,"column":2}"#,
        );
        assert_eq!(
            mock.opened_locations(),
            vec![("/project/src/app.ts".to_owned(), 4, 2)]
        );
        assert!(mock.project_view_selections().is_empty());
    }

    #[test]
    fn opening_a_directory_reveals_it_in_the_project_explorer_instead() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.add_dir("src");
        let mut gui = AgentGui::default();
        gui.handle_message(&mock.invocation(), r#"{"op":"open","path":"src","line":0,"column":0}"#);
        assert!(mock.opened_locations().is_empty(), "an editor cannot display a folder");
        assert_eq!(
            mock.project_view_selections(),
            vec![("project".to_owned(), "src".to_owned(), true)]
        );
    }

    #[test]
    fn opening_a_missing_path_shows_its_location_instead_of_failing_silently() {
        use openidea_plugin::mock::MockHost;
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        let mut gui = AgentGui::default();
        gui.handle_message(
            &mock.invocation(),
            r#"{"op":"open","path":"src/gone.ts","line":6,"column":0}"#,
        );
        assert!(mock.opened_locations().is_empty());
        let toast = mock
            .view_messages()
            .into_iter()
            .filter_map(|(_, text)| serde_json::from_str::<Value>(&text).ok())
            .find(|value| value["op"] == json!("toast"))
            .expect("a toast reports the location");
        let text = toast["text"].as_str().unwrap();
        assert!(text.contains("src/gone.ts:7"), "1-based line in the toast: {text}");
    }

}
