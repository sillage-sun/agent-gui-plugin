//! Supported agent CLIs: how each is launched, how its output is read, what
//! its permission modes are called, and how a model is selected.
//!
//! The panel speaks one protocol with its page; each agent's dialect is
//! translated into that protocol here. Agents whose CLI only prints text get
//! a plain-text reader, so an unknown-but-installed CLI still works.
//!
//! The registry is kept in alphabetical order by label: the panel shows the
//! same order everywhere (agent picker, agent management).

/// How an agent's stdout is framed and parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// DeepSeek Harness: newline-delimited JSON (`dsh --profile headless --json`).
    Dsh,
    /// Claude Code: `--output-format stream-json` events.
    Claude,
    /// Codex: `codex exec --json` thread/item events.
    Codex,
    /// Pi: `pi --mode json` session/agent/turn events (JSONL).
    Pi,
    /// ZCode (community `zcode-app-cli`): `zcode --output-format stream-json`
    /// session events, one enveloped record per line.
    Zcode,
    /// OpenCode style stream-json (`type`/`role`/`content` records).
    StreamJson,
    /// Line-oriented plain text.
    Plain,
}

/// How an agent takes a model choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelFlag {
    /// `--model <id>`; an empty choice omits the flag and the CLI picks.
    Flag,
    /// The CLI takes the model through a generated config overlay rather
    /// than the command line (DeepSeek Harness reads it from
    /// `agent-default-model`, applied with `--patch`).
    Patch,
    /// The CLI reads models from its own configuration; the panel says so
    /// instead of passing a flag it would reject.
    Configured,
}

/// How a CLI expects `…_BASE_URL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseUrlStyle {
    /// The CLI appends only the endpoint path to the value, so the version
    /// prefix is part of the value the user configures: OpenAI-compatible
    /// CLIs take `https://api.openai.com/v1` and append `/responses`.
    Verbatim,
    /// The CLI appends `/v1/…` itself, so a trailing `/v1` in the value is
    /// doubled and lands on a 404. Claude Code does this: given
    /// `http://host/v1` it requests `http://host/v1/v1/messages`.
    Root,
}

/// How a CLI accepts a thinking-effort level.
///
/// This is the single switch that decides where a chosen level travels. An
/// agent declares one variant here and nothing else in the code has to know
/// which CLI it is: `args` (argv) and `resolve_thinking` (the level actually
/// sent) both read this field, so adding an agent is a table entry plus, at
/// most, one new variant if it invents a fourth way to pass the level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThinkingDelivery {
    /// The CLI takes no effort setting at all — its model or its own config
    /// decides. The composer hides the control for such an agent.
    None,
    /// A dedicated flag whose value is the level: `claude --effort high`.
    Flag(&'static str),
    /// A config override, as `key=value` after `-c`: `codex -c
    /// model_reasoning_effort=high`. `codex exec` has no `--reasoning-effort`
    /// option — passing one fails the turn with "unexpected argument" — so the
    /// level has to travel as a config override even though the CLI accepts it.
    Config(&'static str),
    /// The level travels inside the YAML patch overlay an agent is launched
    /// with (dsh's `--patch` file, written per run). The overlay replaces the
    /// whole `agent-default-model` entry, so it must carry `provider`, `model`
    /// and `reasoningEffort` together — dsh validates the effort against the
    /// model and refuses to boot an entry missing either of the first two.
    PatchFile,
}

/// One launchable agent.
#[derive(Clone, Copy, Debug)]
pub struct AgentSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub program: &'static str,
    /// A second executable name for the same CLI (an npm bin alias), probed
    /// after `program`.
    pub alt_program: Option<&'static str>,
    pub dialect: Dialect,
    /// The CLI resumes a recorded session itself (`--resume`, `--session-id`),
    /// so only the new message has to be sent.
    pub native_history: bool,
    pub model_flag: ModelFlag,
    /// The CLI takes a model id it is not given a catalogue for, so the panel
    /// offers a "custom model…" entry to type one in (Pi's `provider/id`, or
    /// ZCode's `provider/model`). `dsh` gets this through `ModelFlag::Patch`;
    /// the flag-valued CLIs that still have no fixed list set it here.
    pub model_custom: bool,
    /// Suggested models when the CLI cannot list its own.
    pub known_models: &'static [&'static str],
    /// Argument that prints the CLI's version.
    pub version_args: &'static [&'static str],
    /// Environment variables a provider sets: (key env, base-url env).
    pub env_keys: (&'static str, &'static str),
    /// The provider API dialects this CLI can actually talk to. A provider
    /// configured for another dialect would be sent requests it cannot parse
    /// (Claude Code only speaks Anthropic's Messages API, Codex only the
    /// Responses API, and so on), so the panel offers just these. **Empty**
    /// means the CLI does not take a provider at all: it signs in to its own
    /// account and never reads the key/base-URL variables, so the panel must
    /// not offer a switch that would change nothing.
    pub provider_formats: &'static [&'static str],
    /// How the CLI wants the base URL: `Verbatim` when it appends only the
    /// endpoint path (`/v1/messages`), `Root` when it appends `/v1/...` itself
    /// and a `/v1` suffix in the user's URL would be doubled.
    pub base_url_style: BaseUrlStyle,
    /// How a thinking-effort choice reaches this CLI (see `ThinkingDelivery`).
    pub thinking: ThinkingDelivery,
    /// The effort levels the CLI accepts, in increasing order (`disabled`
    /// first when the CLI can turn thinking off). Empty when the agent takes no
    /// effort setting.
    pub thinking_levels: &'static [&'static str],
    /// Sends the chosen model through environment variables instead of a flag,
    /// for a CLI that looks model ids up in its own catalogue and refuses an id
    /// it does not know. `None` for the ordinary case.
    pub model_env: Option<fn(Option<&str>) -> Vec<(String, String)>>,
    /// The command that installs or signs in to this agent.
    pub setup_command: &'static str,
    /// Where the agent is documented, for the "learn more" link.
    pub homepage: &'static str,
    /// This CLI is a community/unofficial packaging of another product, not its
    /// official build. The panel shows a note saying so wherever the agent is
    /// managed, so a user is never left thinking they installed the first-party
    /// tool. Only `zcode` sets it: the official ZCode agent CLI is built from
    /// source in github.com/zai-org/ZCode, while this entry runs the community
    /// npm client `zcode-app-cli`.
    pub community: bool,
}

const VERSION: &[&str] = &["--version"];

/// Appended system instruction for Claude Code's conversation-only (Chat)
/// mode. Built-in tools are disabled by `--tools ""`, MCP servers and user
/// customizations are skipped too, but a model that wants to inspect a
/// referenced file can still try to print pseudo tool-call markup (e.g.
/// `<bash>…</bash>`) as plain text. Telling it plainly that no tools exist
/// keeps the turn a discussion instead of raw command tags.
pub const CHAT_ONLY_SYSTEM_PROMPT: &str = "Conversation-only mode: answer the user's question directly in plain text for discussion. \
Do not call or use any tools, do not read or change files or run commands, and do not emit tool-call \
markup such as <bash>, <tool_call>, or <invoke> tags.";

/// Tools denied in ZCode's Chat mode. The community CLI's `--disallowedTools`
/// removes named tools from the model's tool set; MCP tools are named per
/// server, so the conversation-only instruction also tells the model not to
/// call them.
pub const ZCODE_CHAT_DISALLOWED_TOOLS: &str = "Bash,Read,Write,Edit,Glob,Grep,WebFetch,WebSearch,TodoWrite,Task,\
ToolSearch,DeferredToolCall,NotebookEdit,KillShell,BashOutput,Agent,Skill,AskUserQuestion,EnterPlanMode,ExitPlanMode";

/// Claude Code's `--effort`, as its CLI reference lists it. Thinking is turned
/// off by omitting the flag (`--effort none` is not a level), so `disabled`
/// leads the list the panel offers.
const CLAUDE_EFFORTS: &[&str] = &["disabled", "low", "medium", "high", "xhigh", "max"];
/// Codex's `model_reasoning_effort`; its models advertise up to `xhigh` and
/// none of them accepts a fuller level, and there is no "off". `codex exec`
/// exposes no flag for it, so the level is passed as a config override.
const CODEX_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];
/// CodeBuddy's `--effort`, from its own `--help`. It names no "off" level, so
/// `disabled` is the panel's word for omitting the flag.
const CODEBUDDY_EFFORTS: &[&str] = &[
    "disabled", "minimal", "low", "medium", "high", "xhigh", "max",
];
/// dsh's `agent-default-model.reasoningEffort`: the whole `ModelThinkingLevel`
/// set its model catalogue uses (`off` through `max`). Whether a given model
/// accepts a level is dsh's own check, made against the model the entry names;
/// a model that does not take the level fails the turn with
/// `UNSUPPORTED_REASONING_EFFORT`, which the panel reports like any other
/// agent error. `disabled`/`off` reach dsh as its own `off` spelling (see
/// `resolve_thinking`), since omitting the field would leave the provider's
/// default in place rather than turning reasoning off.
const DSH_EFFORTS: &[&str] = &[
    "disabled", "minimal", "low", "medium", "high", "xhigh", "max",
];
/// Pi's `--thinking`, from `pi --help`: it names `off` explicitly, and the
/// panel's `disabled` is how it spells "omit the flag" (Pi then uses the
/// model's own default level). The remaining names are Pi's own.
const PI_EFFORTS: &[&str] = &[
    "disabled", "minimal", "low", "medium", "high", "xhigh", "max",
];
/// ZCode's `--effort`. Its own error names the accepted set exactly:
/// "Available: disabled, low, high, max". `disabled` omits the flag, which
/// ZCode treats as the model's default (its `--effort auto`). No `medium`:
/// ZCode rejects it. Verified against `zcode --effort medium` → "Unsupported
/// reasoning effort: medium. Available: disabled, low, high, max."
const ZCODE_EFFORTS: &[&str] = &["disabled", "low", "high", "max"];

/// Every supported agent, alphabetically by label.
///
/// **Adding an agent is a table entry here** (plus its `[[contributes]]`
/// capabilities). The pieces that vary between CLIs are all data on this struct:
///
///   * `dialect` picks the output parser (one function per dialect in
///     `parsers.rs`);
///   * `args` in this file has one `match` arm for argv order, but every agent
///     shares the effort handling below it — `thinking` says *how* the level
///     travels (`Flag`, `Config`, `PatchFile`, or `None`) and
///     `thinking_levels` says *which* levels it accepts, so a new CLI that takes
///     an effort flag needs no code beyond its own table row;
///   * `model_flag` says how a model reaches the CLI; a `Patch` agent reuses the
///     shared writer path.
///
/// So a new agent with an existing dialect and an ordinary `--effort`-style flag
/// is one `AgentSpec` literal. A genuinely new protocol adds a `Dialect` variant
/// and its parser; a genuinely new way to pass a level adds a `ThinkingDelivery`
/// variant. Nothing else in the plugin names an agent id for these decisions.
pub const AGENTS: &[AgentSpec] = &[
    AgentSpec {
        id: "claude",
        label: "Claude Code",
        program: "claude",
        alt_program: None,
        dialect: Dialect::Claude,
        native_history: true,
        model_flag: ModelFlag::Flag,
        model_custom: false,
        known_models: &["claude-opus-4-5", "claude-sonnet-4-5", "claude-haiku-4-5"],
        version_args: VERSION,
        env_keys: ("ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"),
        provider_formats: &["anthropic-messages"],
        base_url_style: BaseUrlStyle::Root,
        thinking: ThinkingDelivery::Flag("--effort"),
        thinking_levels: CLAUDE_EFFORTS,
        model_env: Some(claude_model_env),
        setup_command: "npm install -g @anthropic-ai/claude-code",
        homepage: "https://docs.anthropic.com/en/docs/claude-code",
        community: false,
    },
    AgentSpec {
        id: "codebuddy",
        label: "CodeBuddy CLI",
        program: "codebuddy",
        // The package also installs `cbc` and `codebuddy-code`; `codebuddy` is
        // the name its own help documents ("codebuddy|cbc").
        alt_program: Some("cbc"),
        dialect: Dialect::Claude,
        native_history: true,
        model_flag: ModelFlag::Flag,
        model_custom: false,
        known_models: &[
            "default-model",
            "fast-model",
            "balanced-model",
            "primary-model",
            "deep-model",
        ],
        version_args: VERSION,
        // Verified against the running CLI with a local request-logging
        // server: the value is used verbatim, only `/chat/completions` is
        // appended. A base of `http://host/v1` therefore reaches
        // `/v1/chat/completions`, and one without the prefix reaches
        // `/chat/completions` (a 404 from any OpenAI-compatible gateway). The
        // `/v2/chat/completions` seen in the bundle belongs to the vendor's own
        // hosted route, not to this variable.
        env_keys: ("CODEBUDDY_API_KEY", "CODEBUDDY_BASE_URL"),
        provider_formats: &["openai-chat-completions"],
        base_url_style: BaseUrlStyle::Verbatim,
        thinking: ThinkingDelivery::Flag("--effort"),
        thinking_levels: CODEBUDDY_EFFORTS,
        model_env: None,
        setup_command: "npm install -g @tencent-ai/codebuddy-code",
        homepage: "https://cnb.cool/codebuddy/codebuddy-code",
        community: false,
    },
    AgentSpec {
        id: "codex",
        label: "Codex",
        program: "codex",
        alt_program: None,
        dialect: Dialect::Codex,
        native_history: true,
        model_flag: ModelFlag::Flag,
        model_custom: false,
        known_models: &["gpt-5.1-codex", "gpt-5.1", "gpt-5-codex"],
        version_args: VERSION,
        env_keys: ("OPENAI_API_KEY", "OPENAI_BASE_URL"),
        provider_formats: &["openai-responses", "openai-chat-completions"],
        base_url_style: BaseUrlStyle::Verbatim,
        thinking: ThinkingDelivery::Config("model_reasoning_effort"),
        thinking_levels: CODEX_EFFORTS,
        model_env: None,
        setup_command: "npm install -g @openai/codex",
        homepage: "https://github.com/openai/codex",
        community: false,
    },
    AgentSpec {
        id: "dsh",
        label: "DeepSeek Harness",
        program: "dsh",
        alt_program: None,
        dialect: Dialect::Dsh,
        native_history: true,
        // dsh has no `--model` flag; the chosen model is written into a patch
        // overlay that overrides `agent-default-model` (see `dsh_model_patch`).
        model_flag: ModelFlag::Patch,
        model_custom: false,
        known_models: &[],
        version_args: VERSION,
        env_keys: ("DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL"),
        provider_formats: &["openai-chat-completions"],
        base_url_style: BaseUrlStyle::Verbatim,
        // dsh has no `--effort` flag either: the level rides the same patch
        // overlay as the model (`agent-default-model.reasoningEffort`).
        thinking: ThinkingDelivery::PatchFile,
        thinking_levels: DSH_EFFORTS,
        model_env: None,
        setup_command: "npm install -g @deepseek-ai/dsh",
        homepage: "https://github.com/deepseek-ai/deepseek-harness",
        community: false,
    },
    AgentSpec {
        id: "opencode",
        label: "OpenCode",
        program: "opencode",
        alt_program: None,
        dialect: Dialect::StreamJson,
        native_history: false,
        model_flag: ModelFlag::Flag,
        model_custom: false,
        known_models: &[],
        version_args: VERSION,
        env_keys: ("OPENCODE_API_KEY", "OPENCODE_BASE_URL"),
        provider_formats: &["openai-chat-completions"],
        base_url_style: BaseUrlStyle::Verbatim,
        thinking: ThinkingDelivery::None,
        thinking_levels: &[],
        model_env: None,
        setup_command: "npm install -g opencode-ai",
        homepage: "https://opencode.ai",
        community: false,
    },
    AgentSpec {
        id: "pi",
        label: "Pi CLI",
        program: "pi",
        alt_program: None,
        dialect: Dialect::Pi,
        // `pi --session-id <id>` opens or creates a session with that id; a
        // fresh call without one would start a new conversation, so the panel
        // keeps and replays the id the stream reported.
        native_history: true,
        // `pi --model <provider/id>` selects the model; a plain id or a fuzzy
        // match is resolved against Pi's own catalogue, which is why an empty
        // choice omits the flag and Pi uses its configured default.
        model_flag: ModelFlag::Flag,
        // Pi has no fixed model list of its own (its catalogue is the user's
        // providers), so the panel lets the user type one in — `provider/model`.
        model_custom: true,
        known_models: &[],
        version_args: VERSION,
        // Pi's own catalogue, providers and credentials live in `~/.pi`
        // (`settings.json`, `auth.json`, `models.json`, or `/login`). A model is
        // typed in as `provider/model` against those; the panel does not inject
        // a provider, because Pi resolves a `provider/model` through its own
        // registry and a single env pair cannot stand in for that. Empty
        // `provider_formats` hides the shared-provider switch, which is right:
        // there is no provider of the panel's to give it.
        env_keys: ("ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"),
        provider_formats: &[],
        base_url_style: BaseUrlStyle::Root,
        // `pi --thinking <level>` is a dedicated flag, exactly like Claude Code's
        // `--effort`; `disabled` omits it and Pi uses the model's default.
        thinking: ThinkingDelivery::Flag("--thinking"),
        thinking_levels: PI_EFFORTS,
        model_env: None,
        setup_command: "npm install -g @earendil-works/pi-coding-agent",
        homepage: "https://pi.dev/",
        community: false,
    },
    AgentSpec {
        id: "zcode",
        label: "ZCode (community)",
        // The community package `zcode-app-cli` ships its launcher as `zcode`.
        // This is NOT the official ZCode build: the official agent CLI lives in
        // `apps/zcode-cli` of github.com/zai-org/ZCode and is built from source.
        // This entry runs the unofficial npm terminal client that packages the
        // pinned Desktop runtime, for users who want a one-line npm install.
        program: "zcode",
        alt_program: None,
        dialect: Dialect::Zcode,
        // `zcode --resume <sessionId>` reopens a persisted session; the stream
        // reports the id as `sessionId` on every event, so the panel keeps it.
        native_history: true,
        // `zcode --model <provider/model>` overrides the model for that prompt
        // (it requires `--prompt`); no choice omits the flag and ZCode uses its
        // saved default. It has no catalogue the panel can list, so a typed-in
        // `provider/model` id is offered.
        model_flag: ModelFlag::Flag,
        model_custom: true,
        known_models: &[],
        version_args: VERSION,
        // The community client takes its credentials from ZCode's own config
        // (`~/.zcode/v2/provider_config.json`) and login; it does not read a
        // `ZCODE_API_KEY`/base-URL environment pair the panel injects, so it is
        // offered as an account-login agent with no shared-provider switch.
        env_keys: ("ZCODE_API_KEY", "ZCODE_BASE_URL"),
        provider_formats: &[],
        base_url_style: BaseUrlStyle::Verbatim,
        // `zcode --effort <level>` for one prompt; `disabled` omits the flag.
        thinking: ThinkingDelivery::Flag("--effort"),
        thinking_levels: ZCODE_EFFORTS,
        model_env: None,
        setup_command: "npm install -g zcode-app-cli",
        homepage: "https://github.com/kingsword09/zcode-cli",
        community: true,
    },
];

pub fn spec(id: &str) -> Option<&'static AgentSpec> {
    AGENTS.iter().find(|a| a.id == id)
}

/// Environment variables that make Claude Code use exactly `model`.
///
/// The CLI resolves `--model` through its own catalogue: an id it does not
/// recognise (any non-Anthropic model behind a gateway) falls back to a
/// built-in name the gateway does not serve, which comes back as a 404 —
/// reported as "there's an issue with the selected model". Naming the id in
/// `ANTHROPIC_MODEL` *and* in the tier variable the request belongs to makes
/// the CLI send it verbatim, and the provider-managed flag keeps a
/// `~/.claude/settings.json` env block from redirecting the turn back to a
/// stale route. No model chosen means no overrides: the CLI's own login and
/// settings stay in charge.
pub fn claude_model_env(model: Option<&str>) -> Vec<(String, String)> {
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Vec::new();
    };
    let lower = model.to_ascii_lowercase();
    // Which tier owns the request. An unknown id maps to the sonnet tier, the
    // same default the CLI itself uses when it cannot classify a model.
    let tier = if lower.contains("opus") {
        "ANTHROPIC_DEFAULT_OPUS_MODEL"
    } else if lower.contains("haiku") {
        "ANTHROPIC_DEFAULT_HAIKU_MODEL"
    } else if lower.contains("fable") {
        "ANTHROPIC_DEFAULT_FABLE_MODEL"
    } else {
        "ANTHROPIC_DEFAULT_SONNET_MODEL"
    };
    vec![
        ("ANTHROPIC_MODEL".into(), model.to_owned()),
        (tier.into(), model.to_owned()),
        // The plugin owns the key and the base URL, so the child's env is the
        // source of truth for this turn.
        ("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST".into(), "1".into()),
    ]
}

/// The base URL to hand a CLI, adjusted to how it joins the endpoint path.
///
/// A provider is configured once and shared by every agent, so its URL can
/// carry whatever prefix the user's other tools need (`…/v1` is the norm for
/// OpenAI-compatible endpoints). Claude Code appends `/v1/messages` itself, so
/// a value ending in `/v1` would be requested as `/v1/v1/messages` — a 404,
/// which the CLI reports as "there's an issue with the selected model (…)".
/// Stripping the version prefix for a `Root` CLI is the difference between a
/// working turn and that misleading error.
pub fn base_url_for(agent: &AgentSpec, url: &str) -> String {
    let url = url.trim();
    if agent.base_url_style != BaseUrlStyle::Root {
        return url.trim_end_matches('/').to_owned();
    }
    if let Ok((mut base, query)) = crate::models::split_base_url(url) {
        // Strip only the version suffix: a gateway mounted under /api/v1 must
        // keep its /api prefix, because Claude Code appends /v1/messages itself.
        for suffix in ["/v1beta", "/v1"] {
            if let Some(rest) = base.strip_suffix(suffix) {
                base = rest.to_owned();
                break;
            }
        }
        return match query {
            Some(query) => format!("{base}?{query}"),
            None => base,
        };
    }
    url.trim_end_matches('/').to_owned()
}

/// The permission presets the panel offers, in increasing order of trust.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Permission {
    /// Conversation and read-only analysis: nothing in the workspace changes.
    Chat,
    /// Ask before the agent changes or runs anything.
    Ask,
    /// Edits and commands inside the project are allowed.
    #[default]
    WorkspaceWrite,
    /// Nothing asks; full access. Dangerous.
    Full,
}

impl Permission {
    pub fn parse(s: &str) -> Permission {
        match s {
            "chat" | "chat-only" | "conversation" => Permission::Chat,
            "ask" | "read-only" | "default" | "plan" => Permission::Ask,
            "full" | "danger-full-access" | "bypassPermissions" => Permission::Full,
            _ => Permission::WorkspaceWrite,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Permission::Chat => "chat",
            Permission::Ask => "ask",
            Permission::WorkspaceWrite => "workspace-write",
            Permission::Full => "full",
        }
    }

    /// Position in the trust ladder (`chat` < `ask` < `workspace-write` <
    /// `full`). The permission dialog only offers switching to a higher one.
    pub fn rank(self) -> u8 {
        match self {
            Permission::Chat => 0,
            Permission::Ask => 1,
            Permission::WorkspaceWrite => 2,
            Permission::Full => 3,
        }
    }
}

/// How a run's prompt is handed to the agent.
#[derive(Clone, Copy)]
pub enum Prompt<'a> {
    Arg(&'a str),
    /// The chat turn runs Claude Code's stream-json control protocol, so
    /// permission requests can be answered while the turn is in flight.
    StreamJson(&'a str),
}

/// Where a `RouteViaConfig` agent should send its requests.
///
/// Codex has no base-URL environment variable: it resolves a provider from its
/// own `config.toml`, and the only per-run way to point it elsewhere is a `-c`
/// override. Passing the endpoint this way was verified against the real CLI —
/// the request then arrives at that host instead of api.openai.com.
pub struct RouteOverrides {
    /// Base URL, with whatever version prefix the endpoint expects.
    pub base_url: String,
    /// Environment variable holding the key, so the argv carries no secret.
    pub key_env: &'static str,
    /// Codex's `wire_api` value for the dialect this turn speaks: `responses`
    /// or `chat`. A gateway commonly serves both, so the same configuration
    /// can answer Codex over either one the user selected.
    pub wire_api: &'static str,
}

/// Codex's name for an API dialect: its `wire_api` accepts `responses` and
/// `chat`, the latter being the OpenAI chat-completions shape. Anything else
/// (a gateway's chat-completions entry) is that same chat shape.
pub fn wire_api_for(dialect: &str) -> &'static str {
    if dialect == "openai-responses" {
        "responses"
    } else {
        "chat"
    }
}

/// The argv for one turn. `native_session` resumes a recorded agent session;
/// `model` is the chosen model id, if any. `patch_path` is the generated
/// overlay a `Patch`-mode agent (dsh) reads its model from; `tap_patch` is the
/// second overlay that inserts the stream tap. dsh applies repeated `--patch`
/// overlays in argv order, so both ride the same launcher.
///
/// `route` is the provider a `RouteViaConfig` agent must be told about: Codex
/// ignores `OPENAI_BASE_URL`/`OPENAI_API_KEY` (measured: with both set it still
/// called api.openai.com and timed out), so its endpoint travels as `-c`
/// overrides instead.
pub fn args(
    agent: &AgentSpec,
    permission: Permission,
    native_session: Option<&str>,
    model: Option<&str>,
    thinking: Option<&str>,
    patch_path: Option<&str>,
    route: Option<&RouteOverrides>,
    prompt: Prompt<'_>,
) -> (Vec<String>, bool) {
    let mut args: Vec<String> = Vec::new();
    let mut stdin_prompt = false;
    let model = model.filter(|m| !m.is_empty());
    match agent.id {
        "dsh" => {
            // dsh's launcher consumes its own flags first (`--profile`,
            // `--patch`) and then hands everything after the first flag it does
            // not recognize to the headless app (`--json`, `--permission-mode`,
            // `--session-id`, the task). So all launcher flags must precede the
            // app flags, or `--patch` is misread as an app option.
            args.extend(["--profile".into(), "headless".into()]);
            if let Some(path) = patch_path {
                args.extend(["--patch".into(), path.to_owned()]);
            }
            args.extend(["--json".into()]);
            args.extend([
                "--permission-mode".into(),
                dsh_permission(permission).into(),
            ]);
            if let Some(id) = native_session {
                args.extend(["--session-id".into(), id.to_owned()]);
            }
            // `-` reads the task from stdin.
            args.push("-".into());
            stdin_prompt = true;
        }
        "codebuddy" => {
            // The CLI mirrors Claude Code's dialect: `-p` prints one answer,
            // `--output-format stream-json` emits the same event records, and
            // `--include-partial-messages` adds the text deltas. Its
            // `--resume <id>` is the same flag too. The prompt rides stdin so a
            // multi-line task survives the npm `.cmd` shim on Windows.
            args.extend([
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--include-partial-messages".into(),
            ]);
            if matches!(permission, Permission::Chat) {
                // CodeBuddy mirrors Claude Code's CLI, so Chat uses the same
                // isolation: no built-in tools, no MCP servers, no user or
                // project settings, and a conversation-only system note.
                args.extend([
                    "--tools".into(),
                    String::new(),
                    "--strict-mcp-config".into(),
                    "--setting-sources".into(),
                    "none".into(),
                    "--append-system-prompt".into(),
                    CHAT_ONLY_SYSTEM_PROMPT.into(),
                ]);
            }
            args.extend([
                "--permission-mode".into(),
                codebuddy_permission(permission).into(),
            ]);
            if let Some(id) = native_session {
                args.extend(["--resume".into(), id.to_owned()]);
            }
            stdin_prompt = true;
        }
        "claude" => {
            args.extend([
                "--print".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--include-partial-messages".into(),
            ]);
            if matches!(prompt, Prompt::StreamJson(_)) {
                args.extend([
                    "--input-format".into(),
                    "stream-json".into(),
                    "--permission-prompt-tool".into(),
                    "stdio".into(),
                ]);
            }
            if matches!(permission, Permission::Chat) {
                // An empty built-in tool list removes every built-in tool from
                // a Chat turn (the CLI documents `""` as "none"), but MCP
                // servers still contribute tools and project/user settings can
                // inject CLAUDE.md, hooks and plugins. Strict MCP config and
                // safe mode strip those too, and the appended instruction keeps
                // the model discussing instead of emitting raw tool-call
                // markup like `<bash>…</bash>`.
                args.extend([
                    "--tools".into(),
                    String::new(),
                    "--strict-mcp-config".into(),
                    "--safe-mode".into(),
                    "--append-system-prompt".into(),
                    CHAT_ONLY_SYSTEM_PROMPT.into(),
                ]);
            }
            args.extend([
                "--permission-mode".into(),
                claude_permission(permission).into(),
            ]);
            if let Some(id) = native_session {
                args.extend(["--resume".into(), id.to_owned()]);
            }
            stdin_prompt = true;
        }
        "codex" => {
            args.push("exec".into());
            if let Some(id) = native_session {
                args.push("resume".into());
                args.push(id.to_owned());
            }
            args.extend(["--json".into(), "--skip-git-repo-check".into()]);
            // Codex resolves its provider from config.toml and ignores
            // OPENAI_BASE_URL/OPENAI_API_KEY. A per-run `-c` override is the
            // documented way in, and it also names the environment variable the
            // key travels in, so no secret reaches argv.
            if let Some(route) = route {
                args.extend([
                    "-c".into(),
                    format!(
                        "model_providers.agent-gui={{name=\"agent-gui\",base_url=\"{}\",wire_api=\"{}\",env_key=\"{}\"}}",
                        toml_escape(&route.base_url),
                        route.wire_api,
                        route.key_env
                    ),
                ]);
                args.extend(["-c".into(), "model_provider=\"agent-gui\"".into()]);
            }
            // `codex exec resume` does not accept `--sandbox` (only the fresh
            // `exec` does), so the sandbox travels as a config override, which
            // both forms read. The bypass flag is accepted by both. Chat and
            // Ask both keep the sandbox read-only: exec has no approval channel,
            // so read-only is the most restricted mode it can run under.
            match permission {
                Permission::Chat | Permission::Ask => {
                    args.extend(["-c".into(), "sandbox_mode=read-only".into()])
                }
                Permission::WorkspaceWrite => {
                    args.extend(["-c".into(), "sandbox_mode=workspace-write".into()])
                }
                Permission::Full => args.push("--dangerously-bypass-approvals-and-sandbox".into()),
            }
            // `codex exec` runs non-interactively: a turn that needs approval
            // instead aborts with a warning, so never ask. The permission mode
            // above still bounds what the sandbox allows.
            args.extend(["-c".into(), "approval_policy=\"never\"".into()]);
            if matches!(permission, Permission::Chat) {
                // Codex's built-in tools cannot be removed by a flag, so Chat
                // keeps the read-only sandbox above and also turns off every
                // external tool source and project rules it can: MCP servers,
                // web search, AGENTS.md context and exec-policy rules.
                args.extend([
                    "--ignore-rules".into(),
                    "-c".into(),
                    "mcp_servers={}".into(),
                    "-c".into(),
                    "tools.web_search=false".into(),
                    "-c".into(),
                    "project_doc_max_bytes=0".into(),
                ]);
            }
            stdin_prompt = true;
        }
        "opencode" => {
            args.extend(["run".into(), "--format".into(), "json".into()]);
            if matches!(permission, Permission::Chat) {
                // OpenCode's built-in plan agent is read-only: it explores and
                // answers without editing or running commands.
                args.extend(["--agent".into(), "plan".into()]);
            }
            if let Some(id) = native_session {
                args.extend(["--session".into(), id.to_owned()]);
            }
        }
        "pi" => {
            // `pi --print --mode json` runs once and writes JSONL events. The
            // prompt is a positional message; `--` stops option parsing so a
            // task beginning with `-` is not read as a flag (Pi's own docs show
            // `pi -p -- "…"`). The model and thinking flags come before it.
            args.extend(["--print".into(), "--mode".into(), "json".into()]);
            if matches!(permission, Permission::Chat) {
                // Disable every tool source Pi knows (built-in, extension, MCP),
                // skip skills/context/templates and project-local trust, and
                // tell the model this turn is conversation only.
                args.extend([
                    "--no-tools".into(),
                    "--no-mcp".into(),
                    "--no-extensions".into(),
                    "--no-skills".into(),
                    "--no-prompt-templates".into(),
                    "--no-context-files".into(),
                    "--no-approve".into(),
                    "--append-system-prompt".into(),
                    CHAT_ONLY_SYSTEM_PROMPT.into(),
                ]);
            }
            if let Some(id) = native_session {
                // `--session-id` opens the id or creates it. `--session` errors
                // on a missing id ("No session found matching …"), which would
                // break a continued turn whose session file was cleaned up; the
                // panel always pins the id it wants to continue, so create-or-
                // open is the right behavior. Pi accepts letters, digits, `.`,
                // `_` and `-` — the ids Pi itself reports.
                args.extend(["--session-id".into(), id.to_owned()]);
            }
        }
        "zcode" => {
            // The community `zcode-app-cli` prints one enveloped JSON record per
            // line with `--output-format stream-json`; its `result` record ends
            // the stream. `--mode` is the permission mode (build/edit/guarded/
            // yolo) and `--no-color` keeps ANSI out of the parsed lines. Prompt
            // rides `--prompt`, so it stays on argv (flattened on Windows).
            args.extend([
                "--output-format".into(),
                "stream-json".into(),
                "--mode".into(),
                zcode_permission(permission).into(),
                "--no-color".into(),
            ]);
            if matches!(permission, Permission::Chat) {
                // ZCode has no no-tools flag, but its CLI accepts Claude-style
                // `--disallowedTools`; deny every built-in tool name so Chat is
                // conversation/read-only discussion instead of full build mode.
                args.extend([
                    "--disallowedTools".into(),
                    ZCODE_CHAT_DISALLOWED_TOOLS.into(),
                ]);
            }
            if let Some(id) = native_session {
                args.extend(["--resume".into(), id.to_owned()]);
            }
        }
        _ => {}
    }
    // The effort choice goes before the prompt argument too. `disabled` turns
    // thinking off, which every CLI expresses by *not* receiving the setting;
    // the level list each agent declares is what the panel offers, so a level
    // the CLI does not name never reaches argv. A CLI that names a config key
    // instead of a flag (codex) takes it as `-c key=value`; one that carries the
    // level in a patch overlay (dsh) adds nothing here — that writer reads the
    // same `resolve_thinking` result.
    if let Some(effort) = resolve_thinking(agent, thinking) {
        match agent.thinking {
            ThinkingDelivery::Flag(flag) => args.extend([flag.into(), effort.to_owned()]),
            ThinkingDelivery::Config(key) => {
                args.extend(["-c".into(), format!("{key}={effort}")])
            }
            // The level travels in the patch overlay, not on argv.
            ThinkingDelivery::PatchFile | ThinkingDelivery::None => {}
        }
    }
    // A model flag goes before the prompt argument, where the CLI parses it.
    // A `Patch` agent (dsh) carries the model in `patch_path` instead; it has no
    // `--model` flag, so nothing is added to argv.
    if let Some(model) = model {
        match agent.model_flag {
            ModelFlag::Flag => args.extend(["--model".into(), model.to_owned()]),
            ModelFlag::Patch | ModelFlag::Configured => {}
        }
    }
    // The prompt itself comes last for CLIs that take it on argv. A `zcode`
    // turn passes it as `--prompt <text>` (the community CLI has no positional
    // prompt), so the flag goes immediately before the text — after the model
    // and effort flags the shared code above just added. `pi` takes the prompt
    // as a positional; a leading `--` keeps a task that begins with `-` from
    // being parsed as a flag.
    if !stdin_prompt {
        match agent.id {
            "zcode" => args.extend(["--prompt".into(), prompt_text(prompt)]),
            "pi" | "opencode" => {
                // A leading `--` stops option parsing, so a task beginning with
                // `-` is a message rather than a flag.
                args.push("--".into());
                args.push(prompt_text(prompt));
            }
            _ => args.push(prompt_text(prompt)),
        }
    }
    (args, stdin_prompt)
}

fn prompt_text(prompt: Prompt<'_>) -> String {
    match prompt {
        Prompt::Arg(text) | Prompt::StreamJson(text) => text.to_owned(),
    }
}

/// The effort level this turn actually uses, or `None` when the setting does
/// not apply.
///
/// One rule for every agent, whatever its delivery:
///
///   * an agent with no thinking delivery never gets one (the level the page
///     sent is dropped rather than passed to a CLI that has no such setting);
///   * `disabled`/`off` means "omit the setting", because every CLI expresses
///     "no thinking" by not being told; it never reaches a flag or a config key.
///     The one exception is a `PatchFile` agent (dsh): its overlay states the
///     level explicitly, and dsh's own word for "off" is `off`, so
///     `disabled`/`off` are sent as `off` there;
///   * a level the CLI does not name is dropped as well (the composer only
///     offers `thinking_levels`, but a stored or snapshot-restored value can be
///     stale), so no CLI ever receives a value it would reject.
pub fn resolve_thinking<'a>(agent: &AgentSpec, thinking: Option<&'a str>) -> Option<&'a str> {
    let level = thinking?;
    if agent.thinking == ThinkingDelivery::None {
        return None;
    }
    // dsh spells "no reasoning" as its own `off` level, and the level only has
    // an effect when the patch names it (omitting the field leaves the
    // provider's default in place). So `disabled`/`off` travel as `off` here,
    // unlike every other CLI, which expresses "off" by not being told.
    if agent.thinking == ThinkingDelivery::PatchFile && matches!(level, "disabled" | "off") {
        return Some("off");
    }
    if matches!(level, "disabled" | "off") {
        return None;
    }
    // A CLI that names a fixed list is the outer bound: anything it does not
    // name is not sent.
    if !agent.thinking_levels.is_empty() && !agent.thinking_levels.contains(&level) {
        return None;
    }
    Some(level)
}

/// Whether the prompt reaches the CLI as an argument (rather than on stdin).
pub fn prompt_on_argv(agent: &AgentSpec) -> bool {
    !matches!(
        agent.id,
        "codebuddy" | "dsh" | "claude" | "codex"
    )
}

/// Whether Windows starts this CLI through a batch shim that refuses arguments
/// carrying a newline. Every npm `bin` is a `.cmd` there, so the check is
/// "comes from npm, takes the prompt on argv".
pub fn windows_batch_launcher(agent: &AgentSpec) -> bool {
    crate::install::package(agent).is_some() && prompt_on_argv(agent)
}

/// Whether a host-reported spawn failure is Windows refusing an argv value
/// that contains a newline to a batch shim (`cmd.exe` cannot carry one).
pub fn batch_argument_rejection(error: &crate::Error) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("batch file arguments are invalid")
}

/// Whether an absolute path is a Windows one.
///
/// The host hands project roots to plugins in IPC form — `D:/code/app`, never
/// `D:\code\app` — so a check for a backslash never fires on Windows. A drive
/// letter (`D:`), a UNC share (`//server/share`) or a backslash-rooted path is
/// the shape that survives: no POSIX path carries a colon in its second byte
/// or starts with a backslash, and `//server/share` is a UNC root on Windows.
pub fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    path.starts_with("//") || path.starts_with("\\\\") || path.starts_with('\\')
}

/// The YAML overlay that makes dsh's `agent-default-model` use `model` and,
/// when chosen, `effort`.
///
/// dsh has no `--model` flag and no `--effort` flag: it boots a profile built
/// from patch layers, and `--patch <file>` applies one more layer after the
/// profile's own. Overriding the `agent-default-model` entry is how a fresh
/// agent picks the chosen model and reasoning effort. A dsh patch replaces the
/// whole entry config, and `provider` is a required field, so `provider` (the
/// profile's current route, read from `dsh --dump-config`) must be emitted
/// alongside `model` or dsh refuses to boot. `reasoningEffort` is dsh's own
/// word for the thinking level; `None` (no choice, or "off") omits the key and
/// leaves the provider's default in place.
pub fn dsh_model_patch(provider: &str, model: &str, effort: Option<&str>) -> String {
    let provider = yaml_scalar(provider, "deepseek-official");
    let model = yaml_scalar(model, "");
    // `provider`/`model`/`reasoningEffort` all sit four spaces in, under the
    // entry's `config:` key. The effort line must match that indent exactly or
    // the overlay is not valid YAML.
    let effort = effort
        .map(str::trim)
        .filter(|level| !level.is_empty())
        .map(|level| format!("    reasoningEffort: {}\n", yaml_scalar(level, "off")))
        .unwrap_or_default();
    format!(
        "# Generated by Agent GUI: pins the model for a fresh dsh agent.\n\
         # A dsh patch replaces the whole entry config, so the provider is kept.\n\
         - id: agent-default-model\n\
         \x20 config:\n\
         \x20   provider: {provider}\n\
         \x20   model: {model}\n\
         {effort}"
    )
}

/// The overlay body for one turn: the model pin (and thinking level) when one
/// was chosen, and the stream tap that makes the reply arrive while the step
/// runs.
///
/// One file rather than two `--patch` arguments: a turn may or may not have a
/// model to pin, and the tap is always wanted, so composing the entries here
/// keeps `args` with a single overlay to name.
pub fn dsh_turn_patch(
    provider: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    tap_module: &str,
) -> String {
    let mut yaml = String::from("# Generated by Agent GUI for one dsh turn.\n");
    // A pin is needed whenever the model or the effort was chosen. The entry
    // replaces the whole config, so a level can only be sent with the model it
    // is validated against — `write_dsh_turn_patch` fills both from the dump.
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        // The entry replaces the whole config and dsh validates the effort
        // against the model, so never emit it with an empty model: if the
        // dump did not supply one, only the stream tap is added.
        yaml.push_str(&dsh_model_patch(
            provider.unwrap_or("deepseek-official"),
            model,
            effort,
        ));
    }
    yaml.push_str(&dsh_stream_patch(tap_module));
    yaml
}

/// The marker that starts one line the dsh stream tap writes on stderr.
///
/// `\x01` is not part of any diagnostic dsh prints, so a line carrying it is
/// ours and can be removed from the stderr text before it is shown to the
/// reader as the turn's error detail.
pub const DSH_TAP_MARKER: &str = "\u{1}agui\u{1}";

/// The Cordis plugin the dsh stream tap runs as.
///
/// `dsh --json` projects `text` and `thinking` only when a step's assistant
/// message *commits*, so a step that runs for a minute prints nothing until it
/// finishes — the panel sat still for the whole turn. The deltas themselves
/// exist: the agent loop publishes `agent/assistant-stream` frames while the
/// provider streams. This module subscribes to them and forwards each delta on
/// stderr (stdout belongs to the JSON projection), one marker line per delta.
///
/// Two frames carry more than text:
/// - `start` opens a new attempt. Whatever the previous attempt streamed may
///   still be on screen, so the reader records a checkpoint here (`seg`).
/// - `end` reports what happened to the attempt. Only a settlement of
///   `assistant/message` keeps the attempt's output; everything else — an
///   `assistant/attempt` (a request that failed and will be retried), or an
///   abandoned attempt — threw the content away, so the reader drops the text
///   back to the checkpoint (`rewind`) instead of letting the retry continue
///   the abandoned sentence. The durable message that does settle is delivered
///   again by the JSON projection, and the reader reconciles that overlap.
///
/// Subagent agents stream too. Their output is not this conversation's answer,
/// so frames from a session whose header marks it a subagent (or names a parent)
/// are skipped.
pub const DSH_STREAM_TAP_JS: &str = r#"// Generated by Agent GUI: forwards dsh's live model deltas to stderr.
// Regenerated on every dsh turn; edits here are overwritten.
export const name = 'agent-gui-stream-tap'

export function apply(ctx) {
  const MARK = '\u0001agui\u0001'
  const write = (value) => {
    try {
      process.stderr.write(MARK + JSON.stringify(value) + '\n')
    } catch {
      // A closed stderr must not break the run.
    }
  }
  ctx.on('agent/assistant-stream', ({ agent, frame }) => {
    if (!frame) return
    const header = agent && agent.session ? agent.session.header : undefined
    if (header && (header.origin === 'subagent' || header.parentSession !== undefined)) return
    switch (frame.type) {
      case 'start':
        write({ kind: 'seg' })
        return
      case 'end': {
        // Only a settled assistant message is durable content. A retried
        // request settles as `assistant/attempt` (its provider stream is kept
        // for billing, not for the transcript), so its text must go.
        const outcome = frame.outcome
        if (!outcome || outcome.kind !== 'committed' || outcome.eventType !== 'assistant/message') {
          write({ kind: 'rewind' })
        }
        return
      }
      case 'chunk': {
        const chunk = frame.chunk
        if (!chunk) return
        if (chunk.type === 'text-delta' && chunk.text) write({ kind: 'text', text: chunk.text })
        else if (chunk.type === 'reasoning-delta' && chunk.text) write({ kind: 'thinking', text: chunk.text })
        return
      }
      default:
        return
    }
  })
}
"#;

/// The `--patch` overlay that inserts the stream tap, naming the module file
/// the plugin wrote beside the overlay.
///
/// The loader imports a bare or relative specifier through the profile's own
/// package scope, which has no such module; an absolute Windows path is turned
/// into a file URL by the loader itself, so the written path travels verbatim.
pub fn dsh_stream_patch(module_path: &str) -> String {
    let path = yaml_scalar(module_path, "");
    format!(
        "# Generated by Agent GUI: streams dsh's model deltas on stderr while a\n\
         # step runs. dsh's own --json stream only reports a step once it commits.\n\
         - insert:\n\
         \x20   - id: agent-gui-stream-tap\n\
         \x20     name: {path}\n"
    )
}

/// A value safe to place inside a double-quoted TOML string in a `-c` override.
///
/// Codex parses each `-c` value as TOML, so a `"` or `\` in a URL would break
/// the parse or end the string early. Backslashes are escaped first so the
/// quotes added afterwards stay literal.
fn toml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A YAML plain scalar for `value`, quoted if it carries characters a plain
/// scalar cannot, with `fallback` used when the value is empty.
fn yaml_scalar(value: &str, fallback: &str) -> String {
    let safe = if value.trim().is_empty() {
        fallback
    } else {
        value.trim()
    };
    let typed_scalar = {
        let lower = safe.to_ascii_lowercase();
        (safe.chars().all(|c| c.is_ascii_digit() || c == '.')
            && safe.chars().any(|c| c.is_ascii_digit()))
            || matches!(lower.as_str(), "true" | "false" | "null" | "~" | "yes" | "no" | "on")
    };
    let plain = !safe.is_empty()
        && !safe.starts_with('-')
        && !safe.starts_with('.')
        && !typed_scalar
        && safe
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/' | '+'));
    if safe.is_empty() {
        "''".to_owned()
    } else if plain {
        safe.to_owned()
    } else {
        format!("'{}'", safe.replace('\'', "''"))
    }
}

/// One field of dsh's composed `agent-default-model` entry, read from a
/// `dsh --profile headless --dump-config` dump. The entry's own lines are those
/// between `- id: agent-default-model` and the next top-level `- id:`; a
/// `key:` line inside it carries the value. `None` when the field is absent.
fn dsh_default_model_field(dump: &str, key: &str) -> Option<String> {
    let mut in_default_model = false;
    for line in dump.lines() {
        if line.contains("id: agent-default-model") {
            in_default_model = true;
            continue;
        }
        if in_default_model {
            // The entry ends at the next top-level `- id:` line.
            if line.trim_start().starts_with("- id:") {
                break;
            }
            if let Some(rest) = line.trim().strip_prefix(key).and_then(|rest| rest.strip_prefix(':')) {
                let value = rest.trim().trim_matches(['"', '\'']);
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

/// The provider route dsh's `agent-default-model` currently uses, read from a
/// `dsh --profile headless --dump-config` dump. Falls back to
/// `deepseek-official` (the profile default) when the line is absent.
pub fn dsh_provider_from_dump(dump: &str) -> String {
    dsh_default_model_field(dump, "provider").unwrap_or_else(|| "deepseek-official".to_owned())
}

/// The model dsh's `agent-default-model` currently uses, read from a
/// `dsh --profile headless --dump-config` dump. `None` when the entry names no
/// model (the profile's own default then applies).
pub fn dsh_model_from_dump(dump: &str) -> Option<String> {
    dsh_default_model_field(dump, "model")
}

/// Collapses newlines in an argv prompt, for a launcher Windows starts
/// through `cmd.exe` (an npm `.cmd` shim refuses arguments with newlines).
pub fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

fn dsh_permission(p: Permission) -> &'static str {
    match p {
        // dsh's read-only sandbox lets the agent chat and inspect without
        // changing the workspace; it is the preset closest to a chat turn.
        Permission::Chat => "read-only",
        // `workspace-write` ships as a preset with approval "ask"; it is the
        // safe middle ground. Read-only is the fail-safe start.
        Permission::Ask => "workspace-write",
        Permission::WorkspaceWrite => "workspace-write",
        Permission::Full => "danger-full-access",
    }
}

pub fn claude_permission(p: Permission) -> &'static str {
    match p {
        // Chat removes every built-in tool separately (`--tools ""`), so the
        // permission mode keeps the safe default.
        Permission::Chat | Permission::Ask => "default",
        Permission::WorkspaceWrite => "acceptEdits",
        Permission::Full => "bypassPermissions",
    }
}

/// CodeBuddy's `--permission-mode` names the same modes Claude Code uses
/// (verified in its `--help`: default/acceptEdits/plan/bypassPermissions), so
/// the mapping is nearly the same; the flag is spelled the same way too.
/// Chat runs under `plan`, whose read-only exploration never edits files. */
fn codebuddy_permission(p: Permission) -> &'static str {
    match p {
        Permission::Chat => "plan",
        _ => claude_permission(p),
    }
}

/// ZCode's `--mode` names four permission modes (`build`, `edit`, `guarded`,
/// `yolo`; `plan` is a separate `/plan` toggle, not a `--mode` value — passing
/// `--mode plan` is rejected). `build` asks before changes, `edit` edits
/// automatically, `yolo` is full access. `guarded` (autonomous but confirms
/// risky commands) has no panel preset, so `Chat` and `Ask` both map to
/// `build`, the most restrictive mode it accepts.
fn zcode_permission(p: Permission) -> &'static str {
    match p {
        Permission::Chat | Permission::Ask => "build",
        Permission::WorkspaceWrite => "edit",
        Permission::Full => "yolo",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(agent: &str, p: Permission, session: Option<&str>) -> (Vec<String>, bool) {
        let spec = spec(agent).unwrap();
        args(spec, p, session, None, None, None, None, Prompt::Arg("hi"))
    }

    #[test]
    fn the_registry_is_alphabetical_by_label() {
        let labels: Vec<&str> = AGENTS.iter().map(|a| a.label).collect();
        let mut sorted = labels.clone();
        sorted.sort_by_key(|label| label.to_ascii_lowercase());
        assert_eq!(labels, sorted, "the agent list must stay sorted by label");
    }

    #[test]
    fn the_listed_agents_are_exactly_the_seven_supported() {
        let ids: Vec<&str> = AGENTS.iter().map(|a| a.id).collect();
        assert_eq!(
            ids,
            ["claude", "codebuddy", "codex", "dsh", "opencode", "pi", "zcode"]
        );
    }

    #[test]
    fn pi_takes_the_prompt_on_argv_behind_a_double_dash() {
        let spec = spec("pi").unwrap();
        let (a, stdin) = args(
            spec,
            Permission::WorkspaceWrite,
            None,
            Some("anthropic/claude-sonnet-5"),
            Some("high"),
            None,
            None,
            Prompt::Arg("-summarize this"),
        );
        assert!(!stdin, "pi takes the prompt on argv");
        // `--print --mode json` is the headless JSON shape.
        assert!(a.windows(2).any(|w| w == ["--print", "--mode"] || w == ["--mode", "json"]));
        assert!(a.contains(&"--print".to_string()));
        assert!(a.windows(2).any(|w| w == ["--mode", "json"]));
        // The model and effort travel as flags.
        assert!(a.windows(2).any(|w| w == ["--model", "anthropic/claude-sonnet-5"]));
        assert!(a.windows(2).any(|w| w == ["--thinking", "high"]));
        // `--` precedes the prompt so a leading dash is not parsed as a flag.
        let dashdash = a.iter().position(|v| v == "--").expect("--");
        assert_eq!(a[dashdash + 1], "-summarize this");
        assert_eq!(a.last().unwrap(), "-summarize this");
    }

    #[test]
    fn pi_resumes_a_session_by_id() {
        let (a, _) = argv("pi", Permission::Ask, Some("sess-123"));
        // `--session-id` (create-or-open), not `--session` (which errors on a
        // missing id and would break a continued turn).
        assert!(a.windows(2).any(|w| w == ["--session-id", "sess-123"]), "{a:?}");
        assert!(!a.contains(&"--session".to_string()), "{a:?}");
    }

    #[test]
    fn zcode_uses_stream_json_and_the_prompt_flag() {
        let spec = spec("zcode").unwrap();
        let (a, stdin) = args(
            spec,
            Permission::WorkspaceWrite,
            None,
            Some("account:plan/GLM-5.3"),
            Some("high"),
            None,
            None,
            Prompt::Arg("fix the bug"),
        );
        assert!(!stdin, "zcode takes the prompt on argv as --prompt");
        assert!(a.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        assert!(a.contains(&"--no-color".to_string()));
        // Permission asks map to ZCode's own mode names.
        assert!(a.windows(2).any(|w| w == ["--mode", "edit"]), "{a:?}");
        assert!(a.windows(2).any(|w| w == ["--model", "account:plan/GLM-5.3"]));
        assert!(a.windows(2).any(|w| w == ["--effort", "high"]));
        // The prompt follows `--prompt` and is last.
        let p = a.iter().position(|v| v == "--prompt").expect("--prompt");
        assert_eq!(a[p + 1], "fix the bug");
        assert_eq!(a.last().unwrap(), "fix the bug");
    }

    #[test]
    fn permission_ranks_rise_from_chat_to_full() {
        let ranks: Vec<u8> = [
            Permission::Chat,
            Permission::Ask,
            Permission::WorkspaceWrite,
            Permission::Full,
        ]
        .into_iter()
        .map(Permission::rank)
        .collect();
        assert!(ranks.windows(2).all(|pair| pair[0] < pair[1]), "{ranks:?}");
    }

    #[test]
    fn zcode_permission_presets_map_to_its_four_modes() {
        for (permission, mode) in [
            (Permission::Ask, "build"),
            (Permission::WorkspaceWrite, "edit"),
            (Permission::Full, "yolo"),
        ] {
            let (a, _) = argv("zcode", permission, None);
            assert!(
                a.windows(2).any(|w| w == ["--mode", mode]),
                "{permission:?} must map to {mode}: {a:?}"
            );
        }
    }

    #[test]
    fn zcode_resumes_a_session_by_id() {
        let (a, _) = argv("zcode", Permission::Ask, Some("sess_abc"));
        assert!(a.windows(2).any(|w| w == ["--resume", "sess_abc"]), "{a:?}");
    }

    #[test]
    fn the_two_new_agents_offer_a_typed_in_model() {
        // Neither has a fixed catalogue the panel can list, so both must accept
        // a typed-in id rather than showing an empty, unusable picker.
        assert!(spec("pi").unwrap().model_custom);
        assert!(spec("zcode").unwrap().model_custom);
        // ZCode is the community npm client (zcode-app-cli), not the official
        // source build, and it declares no provider dialect (own-account login).
        assert_eq!(spec("zcode").unwrap().program, "zcode");
        assert!(spec("zcode").unwrap().provider_formats.is_empty());
    }

    #[test]
    fn dsh_reads_the_task_from_stdin_and_resumes_by_id() {
        let (a, stdin) = argv("dsh", Permission::WorkspaceWrite, Some("session-1"));
        assert!(stdin);
        assert!(a.contains(&"--json".to_string()));
        assert!(a.contains(&"headless".to_string()));
        assert!(a.windows(2).any(|w| w == ["--session-id", "session-1"]));
        assert_eq!(a.last().unwrap(), "-");
    }

    #[test]
    fn full_access_maps_to_each_cli() {
        assert!(
            argv("dsh", Permission::Full, None)
                .0
                .contains(&"danger-full-access".to_string())
        );
        assert!(
            argv("claude", Permission::Full, None)
                .0
                .contains(&"bypassPermissions".to_string())
        );
        assert!(
            argv("codex", Permission::Full, None)
                .0
                .contains(&"--dangerously-bypass-approvals-and-sandbox".to_string())
        );
    }

    #[test]
    fn chat_mode_maps_to_each_clis_most_restrictive_mode() {
        let chat = |id: &str| argv(id, Permission::Chat, None).0;
        // Claude Code: no built-in tools at all, under the default permission.
        let claude = chat("claude");
        let tools = claude
            .iter()
            .position(|v| v == "--tools")
            .unwrap_or_else(|| panic!("claude chat removes tools: {claude:?}"));
        assert_eq!(claude[tools + 1], "");
        assert!(claude.contains(&"--strict-mcp-config".to_string()), "{claude:?}");
        assert!(claude.contains(&"--safe-mode".to_string()), "{claude:?}");
        let prompt = claude
            .iter()
            .position(|v| v == "--append-system-prompt")
            .unwrap_or_else(|| panic!("claude chat appends a chat-only prompt: {claude:?}"));
        assert!(claude[prompt + 1].contains("Conversation-only mode"));
        assert!(claude[prompt + 1].contains("tool-call markup"));
        assert!(claude.windows(2).any(|w| w == ["--permission-mode", "default"]));
        // CodeBuddy mirrors Claude Code's CLI: plan mode plus the same
        // no-built-in-tools / no-MCP / no-settings / chat-prompt isolation.
        let buddy = chat("codebuddy");
        let buddy_tools = buddy
            .iter()
            .position(|v| v == "--tools")
            .unwrap_or_else(|| panic!("codebuddy chat removes tools: {buddy:?}"));
        assert_eq!(buddy[buddy_tools + 1], "");
        assert!(buddy.contains(&"--strict-mcp-config".to_string()), "{buddy:?}");
        assert!(buddy.windows(2).any(|w| w == ["--setting-sources", "none"]), "{buddy:?}");
        let buddy_prompt = buddy
            .iter()
            .position(|v| v == "--append-system-prompt")
            .unwrap_or_else(|| panic!("codebuddy chat appends a chat-only prompt: {buddy:?}"));
        assert!(buddy[buddy_prompt + 1].contains("Conversation-only mode"));
        assert!(buddy.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        // Codex: the read-only sandbox plus every removable external tool
        // source (MCP, web search, AGENTS.md context, exec-policy rules).
        let codex = chat("codex");
        assert!(codex.windows(2).any(|w| w == ["-c", "sandbox_mode=read-only"]));
        assert!(codex.contains(&"--ignore-rules".to_string()), "{codex:?}");
        assert!(codex.windows(2).any(|w| w == ["-c", "mcp_servers={}"]), "{codex:?}");
        assert!(codex.windows(2).any(|w| w == ["-c", "tools.web_search=false"]), "{codex:?}");
        assert!(codex.windows(2).any(|w| w == ["-c", "project_doc_max_bytes=0"]), "{codex:?}");
        // dsh: its read-only permission preset.
        assert!(chat("dsh").windows(2).any(|w| w == ["--permission-mode", "read-only"]));
        // OpenCode: its read-only plan agent.
        assert!(chat("opencode").windows(2).any(|w| w == ["--agent", "plan"]));
        // Pi: every tool source disabled (built-in, extension, MCP), skills and
        // project context skipped, and the chat-only system note appended.
        let pi = chat("pi");
        for flag in [
            "--no-tools",
            "--no-mcp",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-approve",
        ] {
            assert!(pi.contains(&flag.to_string()), "pi chat needs {flag}: {pi:?}");
        }
        let pi_prompt = pi
            .iter()
            .position(|v| v == "--append-system-prompt")
            .unwrap_or_else(|| panic!("pi chat appends a chat-only prompt: {pi:?}"));
        assert!(pi[pi_prompt + 1].contains("Conversation-only mode"));
        // ZCode: build's permission mode plus every built-in tool denied.
        let zcode = chat("zcode");
        assert!(zcode.windows(2).any(|w| w == ["--mode", "build"]));
        let ztools = zcode
            .iter()
            .position(|v| v == "--disallowedTools")
            .unwrap_or_else(|| panic!("zcode chat denies tools: {zcode:?}"));
        assert!(zcode[ztools + 1].contains("Bash"));
        assert!(zcode[ztools + 1].contains("Edit"));
        assert!(zcode[ztools + 1].contains("WebFetch"));
        assert_eq!(Permission::parse("chat"), Permission::Chat);
        assert_eq!(Permission::Chat.id(), "chat");
    }

    #[test]
    fn prompt_reaches_argv_for_flag_taking_clis() {
        let spec = spec("opencode").unwrap();
        let (a, stdin) = args(
            spec,
            Permission::Ask,
            None,
            None,
            None,
            None,
            None,
            Prompt::Arg("fix the bug"),
        );
        assert!(!stdin);
        assert_eq!(a.last().unwrap(), "fix the bug");
    }

    #[test]
    fn every_agent_that_takes_the_prompt_on_argv_never_passes_it_bare() {
        // A bare positional is parsed as a subcommand by CLIs with a command
        // table, so a prompt must either follow a flag or go on stdin — unless
        // the CLI's documented shape really is `<subcommand> <message>`
        // (opencode's `run`), where the positional is unambiguous.
        let positional_message_agents = ["opencode"];
        for agent in AGENTS {
            let prompt = "fix the bug";
            let (a, stdin) = args(
                agent,
                Permission::WorkspaceWrite,
                None,
                None,
                None,
                None,
                None,
                Prompt::Arg(prompt),
            );
            if stdin {
                assert!(
                    !a.iter().any(|v| v == prompt),
                    "{} sends the prompt on stdin but also on argv: {a:?}",
                    agent.id
                );
                continue;
            }
            assert_eq!(
                a.last().map(String::as_str),
                Some(prompt),
                "{} must end with its prompt",
                agent.id
            );
            if positional_message_agents.contains(&agent.id) {
                continue;
            }
            let before = a.get(a.len().wrapping_sub(2)).map(String::as_str);
            assert!(
                before.is_some_and(|flag| flag.starts_with('-')),
                "{} passes its prompt as a bare positional (parsed as a subcommand): {a:?}",
                agent.id
            );
        }
    }

    #[test]
    fn argv_prompts_are_flattened_for_windows_batch_launchers() {
        assert_eq!(one_line("line1\nline2\r\nline3"), "line1 line2 line3");
        assert!(prompt_on_argv(spec("opencode").unwrap()));
        // The stdin prompt keeps its line breaks.
        assert!(!prompt_on_argv(spec("claude").unwrap()));
    }

    #[test]
    fn windows_is_detected_from_an_ipc_path_not_a_backslash() {
        // The host normalizes project roots to `D:/code/app`, so sniffing for
        // a backslash never fires on Windows and the `.cmd` prompt was never
        // flattened — an npm launcher failed with "batch file arguments are
        // invalid".
        assert!(is_windows_path("D:/code/app"));
        assert!(is_windows_path("C:/"));
        assert!(is_windows_path("//server/share/app"));
        assert!(is_windows_path("\\\\server\\share\\app"));
        assert!(is_windows_path("\\rooted\\path"));
        assert!(!is_windows_path("/home/me/app"));
        assert!(!is_windows_path("app"));
        // Every npm launcher that takes the prompt on argv is one.
        assert!(windows_batch_launcher(spec("opencode").unwrap()));
        assert!(
            !windows_batch_launcher(spec("claude").unwrap()),
            "takes the prompt on stdin"
        );
    }

    #[test]
    fn a_batch_argument_rejection_is_recognised() {
        // What Rust returns from spawning a `.cmd` with a newline in argv.
        let error = crate::Error::Failed(
            "D:/software/nvm/v26.13.1/kimi.CMD: batch file arguments are invalid".into(),
        );
        assert!(batch_argument_rejection(&error));
        assert!(!batch_argument_rejection(&crate::Error::Failed(
            "spawn failed: ENOENT".into()
        )));
    }

    #[test]
    fn disabled_thinking_omits_the_flag() {
        let claude = spec("claude").unwrap();
        // `disabled` is the panel's "no thinking" choice; both it and the old
        // `off` spelling omit the flag, since no CLI takes it as a value.
        for word in ["disabled", "off"] {
            let (a, _) = args(
                claude,
                Permission::Ask,
                None,
                None,
                Some(word),
                None,
                None,
                Prompt::Arg("hi"),
            );
            assert!(!a.contains(&"--effort".to_string()), "{word} omits --effort");
        }
        let (a, _) = args(
            claude,
            Permission::Ask,
            None,
            None,
            Some("xhigh"),
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(a.windows(2).any(|w| w == ["--effort", "xhigh"]));
        let (a, _) = args(
            claude,
            Permission::Ask,
            None,
            None,
            Some("max"),
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(a.windows(2).any(|w| w == ["--effort", "max"]));
    }

    #[test]
    fn each_cli_declares_only_levels_it_accepts() {
        // Every agent that delivers a level names its levels; one that takes
        // none has none. The two always agree, whichever way the level travels.
        for agent in AGENTS {
            let delivers = agent.thinking != ThinkingDelivery::None;
            assert_eq!(
                delivers,
                !agent.thinking_levels.is_empty(),
                "{} declares a delivery exactly when it declares levels",
                agent.id
            );
        }
        assert_eq!(CLAUDE_EFFORTS.first(), Some(&"disabled"));
        assert!(CLAUDE_EFFORTS.contains(&"xhigh"), "claude accepts xhigh");
        assert!(!CODEX_EFFORTS.contains(&"disabled"), "codex has no off level");
        // Codex reaches its level through a config key, not a flag; the panel
        // must offer those levels regardless of how they are passed.
        assert_eq!(
            spec("codex").unwrap().thinking,
            ThinkingDelivery::Config("model_reasoning_effort")
        );
        assert_eq!(spec("claude").unwrap().thinking, ThinkingDelivery::Flag("--effort"));
        // CodeBuddy names its own levels on the same `--effort` flag.
        assert_eq!(spec("codebuddy").unwrap().thinking, ThinkingDelivery::Flag("--effort"));
        assert_eq!(CODEBUDDY_EFFORTS.first(), Some(&"disabled"));
        assert!(CODEBUDDY_EFFORTS.contains(&"max"), "codebuddy names max");
        // dsh carries it in the same patch overlay as its model.
        assert_eq!(spec("dsh").unwrap().thinking, ThinkingDelivery::PatchFile);
        assert_eq!(DSH_EFFORTS.first(), Some(&"disabled"));
        assert!(DSH_EFFORTS.contains(&"max"), "dsh names max");
        // opencode takes no effort setting at all.
        for id in ["opencode"] {
            let agent = spec(id).unwrap();
            assert_eq!(agent.thinking, ThinkingDelivery::None, "{id} has no delivery");
            assert!(agent.thinking_levels.is_empty(), "{id} names no levels");
            // And a stale level from the page never reaches the CLI.
            assert_eq!(resolve_thinking(agent, Some("high")), None, "{id} drops a level");
        }
    }

    #[test]
    fn one_resolver_decides_the_level_for_every_delivery() {
        // A level the CLI names passes through for a flag and a config key alike …
        for id in ["claude", "codex"] {
            let agent = spec(id).unwrap();
            assert_eq!(resolve_thinking(agent, Some("high")), Some("high"), "{id} passes high");
        }
        // … "no thinking" is expressed by omitting the setting, never by a value.
        for id in ["claude", "codex"] {
            let agent = spec(id).unwrap();
            assert_eq!(resolve_thinking(agent, Some("disabled")), None, "{id} omits disabled");
            assert_eq!(resolve_thinking(agent, Some("off")), None, "{id} omits off");
        }
        // A level the CLI does not name is dropped, not forwarded.
        assert_eq!(resolve_thinking(spec("codex").unwrap(), Some("minimal")), None);
        // Nothing chosen: nothing sent.
        assert_eq!(resolve_thinking(spec("claude").unwrap(), None), None);
    }

    #[test]
    fn a_new_agent_is_a_table_row_not_new_code() {
        // The whole point of `ThinkingDelivery`/`model_env`/`thinking_levels`
        // living on `AgentSpec`: every supported agent's thinking path is
        // described by its own row, so a new CLI with an existing dialect needs
        // no code beyond that literal. This asserts the table really is the only
        // source of truth — a row that declares a delivery must resolve through
        // the same function as every other row, with no id-based special case.
        for agent in AGENTS {
            let some_level = agent.thinking_levels.last().copied();
            match agent.thinking {
                ThinkingDelivery::None => assert_eq!(resolve_thinking(agent, some_level), None),
                ThinkingDelivery::Flag(_) | ThinkingDelivery::Config(_) => {
                    assert!(some_level.is_some(), "{} names its fixed levels", agent.id);
                    assert_eq!(resolve_thinking(agent, some_level), some_level);
                }
                ThinkingDelivery::PatchFile => {
                    // dsh names a fixed list too; "off" is its own spelling.
                    assert!(some_level.is_some(), "{} names its fixed levels", agent.id);
                    assert_eq!(resolve_thinking(agent, some_level), some_level);
                    assert_eq!(resolve_thinking(agent, Some("disabled")), Some("off"));
                }
            }
        }
        // Only Claude Code sends its model through environment variables; the
        // field exists so another CLI with that need is a table row too.
        let with_env: Vec<&str> = AGENTS.iter().filter(|a| a.model_env.is_some()).map(|a| a.id).collect();
        assert_eq!(with_env, vec!["claude"]);
    }

    #[test]
    fn codex_gets_its_endpoint_as_a_config_override_not_an_env_variable() {
        // Measured against the real CLI: with OPENAI_BASE_URL and OPENAI_API_KEY
        // both set, `codex exec` still called api.openai.com and failed with
        // "Reconnecting... (request timed out)". Only a model_providers override
        // moves the request, so that is what the panel emits.
        let codex = spec("codex").unwrap();
        let route = RouteOverrides {
            base_url: "http://127.0.0.1:3065/v1".into(),
            key_env: "OPENAI_API_KEY",
            wire_api: wire_api_for("openai-responses"),
        };
        let (a, _) = args(
            codex,
            Permission::WorkspaceWrite,
            None,
            Some("wb-glm-5.4"),
            None,
            None,
            Some(&route),
            Prompt::Arg("hi"),
        );

        let joined = a.join(" ");
        assert!(joined.contains("model_providers.agent-gui="), "{a:?}");
        assert!(
            joined.contains("base_url=\"http://127.0.0.1:3065/v1\""),
            "{a:?}"
        );
        assert!(
            joined.contains("wire_api=\"responses\""),
            "the Responses API is what this CLI speaks: {a:?}"
        );
        assert!(
            joined.contains("env_key=\"OPENAI_API_KEY\""),
            "the key must travel by name, never on argv: {a:?}"
        );
        assert!(joined.contains("model_provider=\"agent-gui\""), "{a:?}");
        // No secret in argv, ever.
        assert!(!joined.contains("sk-"), "{a:?}");
    }

    #[test]
    fn a_turn_without_a_provider_leaves_codex_on_its_own_login() {
        // No route means the CLI's own account, which is the right route when the
        // user picked no provider. Adding overrides then would break it.
        let codex = spec("codex").unwrap();
        let (a, _) = args(
            codex,
            Permission::WorkspaceWrite,
            None,
            None,
            None,
            None,
            None,
            Prompt::Arg("hi"),
        );
        let joined = a.join(" ");
        assert!(!joined.contains("model_providers"), "{a:?}");
        assert!(!joined.contains("model_provider="), "{a:?}");
    }

    #[test]
    fn codex_never_asks_for_approval_it_cannot_receive() {
        // `codex exec` is non-interactive: a turn that needs approval aborts with
        // a warning instead of running, so the reviewer is pinned to "never".
        for permission in [Permission::Ask, Permission::WorkspaceWrite, Permission::Full] {
            let codex = spec("codex").unwrap();
            let (a, _) = args(
                codex,
                permission,
                None,
                None,
                None,
                None,
                None,
                Prompt::Arg("hi"),
            );
            assert!(
                a.windows(2).any(|w| w == ["-c", "approval_policy=\"never\""]),
                "{permission:?}: {a:?}"
            );
        }
    }

    #[test]
    fn a_codex_base_url_with_quotes_cannot_break_the_config_override() {
        // Each -c value is parsed as TOML, so a stray quote would end the string
        // early and make the CLI reject the whole turn.
        assert_eq!(toml_escape("http://h/v1"), "http://h/v1");
        assert_eq!(toml_escape("http://h/a\"b"), "http://h/a\\\"b");
        assert_eq!(toml_escape("C:\\path"), "C:\\\\path");
    }

    #[test]
    fn codex_takes_effort_as_a_config_override_and_never_as_a_flag() {
        // `codex exec` has no `--reasoning-effort`: passing one fails the turn
        // with "unexpected argument '--reasoning-effort' found". The level
        // travels as the config override the CLI documents.
        let codex = spec("codex").unwrap();
        let (a, _) = args(
            codex,
            Permission::WorkspaceWrite,
            None,
            None,
            Some("xhigh"),
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(
            !a.iter().any(|v| v == "--reasoning-effort"),
            "codex rejects that flag: {a:?}"
        );
        assert!(
            a.windows(2)
                .any(|w| w == ["-c", "model_reasoning_effort=xhigh"]),
            "{a:?}"
        );
        // The resume form accepts the same override, so the level survives a
        // continued session.
        let (a, _) = args(
            codex,
            Permission::WorkspaceWrite,
            Some("thread-1"),
            None,
            Some("low"),
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(
            a.windows(2)
                .any(|w| w == ["-c", "model_reasoning_effort=low"]),
            "{a:?}"
        );
    }

    #[test]
    fn codex_sandbox_travels_as_a_config_the_resume_form_also_accepts() {
        // `codex exec resume` rejects `--sandbox` ("unexpected argument"),
        // which broke every continued Codex conversation; the config override
        // is read by both forms.
        for (permission, mode) in [
            (Permission::Ask, "read-only"),
            (Permission::WorkspaceWrite, "workspace-write"),
        ] {
            for session in [None, Some("thread-1")] {
                let (a, _) = argv("codex", permission, session);
                assert!(
                    !a.iter().any(|v| v == "--sandbox"),
                    "codex exec resume rejects --sandbox: {a:?}"
                );
                let want = format!("sandbox_mode={mode}");
                assert!(a.windows(2).any(|w| w == ["-c", want.as_str()]), "{a:?}");
            }
        }
        // Full access keeps the flag both forms accept.
        assert!(
            argv("codex", Permission::Full, Some("thread-1"))
                .0
                .contains(&"--dangerously-bypass-approvals-and-sandbox".to_string())
        );
    }

    #[test]
    fn codebuddy_is_launched_like_claude_with_its_own_permission_flag() {
        let (a, stdin) = argv("codebuddy", Permission::Ask, None);
        assert!(stdin, "the prompt rides stdin so a long task survives Windows");
        assert!(a.contains(&"-p".to_string()));
        assert!(a.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "default"]));
        // Its three presets, from its own --help choices.
        assert!(
            argv("codebuddy", Permission::WorkspaceWrite, None)
                .0
                .windows(2)
                .any(|w| w == ["--permission-mode", "acceptEdits"])
        );
        assert!(
            argv("codebuddy", Permission::Full, None)
                .0
                .windows(2)
                .any(|w| w == ["--permission-mode", "bypassPermissions"])
        );
        // Resuming uses the same `--resume <id>` flag as Claude Code.
        let (a, _) = argv("codebuddy", Permission::Ask, Some("sess-1"));
        assert!(a.windows(2).any(|w| w == ["--resume", "sess-1"]), "{a:?}");
    }

    #[test]
    fn codebuddy_effort_uses_its_own_effort_flag() {
        let (a, _) = args(
            spec("codebuddy").unwrap(),
            Permission::Ask,
            None,
            None,
            Some("xhigh"),
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(a.windows(2).any(|w| w == ["--effort", "xhigh"]), "{a:?}");
        // `disabled` omits the flag rather than passing a level it lacks.
        let (a, _) = args(
            spec("codebuddy").unwrap(),
            Permission::Ask,
            None,
            None,
            Some("disabled"),
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(!a.contains(&"--effort".to_string()), "{a:?}");
    }

    #[test]
    fn a_model_flag_precedes_the_prompt() {
        let claude = spec("claude").unwrap();
        let (a, _) = args(
            claude,
            Permission::Ask,
            None,
            Some("claude-opus-4-5"),
            None,
            None,
            None,
            Prompt::Arg("hi"),
        );
        let model_at = a.iter().position(|v| v == "--model").expect("--model");
        assert_eq!(a[model_at + 1], "claude-opus-4-5");

        let opencode = spec("opencode").unwrap();
        let (a, _) = args(
            opencode,
            Permission::Ask,
            None,
            Some("anthropic/x"),
            None,
            None,
            None,
            Prompt::Arg("hi"),
        );
        let model_at = a.iter().position(|v| v == "--model").expect("--model");
        assert!(model_at < a.len() - 1, "the prompt stays last");
        assert_eq!(a.last().unwrap(), "hi");
    }

    #[test]
    fn dsh_carries_the_model_in_a_patch_overlay_not_on_argv() {
        let spec = spec("dsh").unwrap();
        let (a, _) = args(
            spec,
            Permission::Ask,
            None,
            Some("deepseek-chat"),
            None,
            Some("/p/dsh.yml"),
            None,
            Prompt::Arg("hi"),
        );
        // No `--model` flag (dsh rejects it); the model rides the overlay.
        assert!(!a.contains(&"--model".to_string()));
        assert_eq!(spec.model_flag, ModelFlag::Patch);
        // `--patch` comes before the stdin marker; the task stays last.
        let patch_at = a.iter().position(|v| v == "--patch").expect("--patch");
        assert_eq!(a[patch_at + 1], "/p/dsh.yml");
        // Launcher flags precede app flags, or `--patch` is misread: `--patch`
        // must come before `--json`.
        let json_at = a.iter().position(|v| v == "--json").expect("--json");
        assert!(patch_at < json_at, "--patch must precede the app's --json");
        assert_eq!(a.last().unwrap(), "-");
        // Without a chosen model there is no overlay file and no `--patch`.
        let (plain, _) = args(
            spec,
            Permission::Ask,
            None,
            None,
            None,
            None,
            None,
            Prompt::Arg("hi"),
        );
        assert!(!plain.contains(&"--patch".to_string()));
    }

    #[test]
    fn dsh_model_patch_overrides_the_default_model() {
        let yaml = dsh_model_patch("deepseek-official", "deepseek-v4-pro", None);
        assert!(yaml.contains("id: agent-default-model"));
        assert!(yaml.contains("provider: deepseek-official"));
        assert!(yaml.contains("model: deepseek-v4-pro"));
        // No level chosen: the field is omitted, leaving dsh's own default.
        assert!(!yaml.contains("reasoningEffort"));
        // A model id with characters a plain YAML scalar cannot carry is quoted.
        let quoted = dsh_model_patch("deepseek-official", "a b", None);
        assert!(quoted.contains("model: 'a b'"));
        // An empty provider keeps the profile default rather than an empty field.
        let fallback = dsh_model_patch("", "m", None);
        assert!(fallback.contains("provider: deepseek-official"));
    }

    #[test]
    fn the_dsh_model_patch_carries_the_reasoning_effort() {
        let yaml = dsh_model_patch("deepseek-official", "deepseek-v4-pro", Some("high"));
        // The level is dsh's own field on the entry it validates against the
        // model, so it must sit beside provider and model.
        assert!(yaml.contains("provider: deepseek-official"));
        assert!(yaml.contains("model: deepseek-v4-pro"));
        assert!(yaml.contains("reasoningEffort: high"));
        // The effort shares the entry's four-space indent under `config:`; a
        // different indent is invalid YAML and dsh refuses to boot it. Assert the
        // exact line, leading four spaces included.
        assert!(
            yaml.lines().any(|line| line == "    reasoningEffort: high"),
            "reasoningEffort must sit under config's four-space indent: {yaml:?}"
        );
        // "off" is a level dsh accepts; it is written explicitly.
        assert!(dsh_model_patch("p", "m", Some("off")).contains("    reasoningEffort: off"));
        // A blank level is the same as none.
        assert!(!dsh_model_patch("p", "m", Some("  ")).contains("reasoningEffort"));
    }

    #[test]
    fn dsh_reasoning_resolves_the_way_its_models_expect() {
        let spec = spec("dsh").unwrap();
        // A concrete level is sent verbatim.
        assert_eq!(resolve_thinking(&spec, Some("high")), Some("high"));
        // "off" is dsh's own spelling: the field must be present, so a panel
        // "disabled" travels as dsh's "off" rather than being dropped.
        assert_eq!(resolve_thinking(&spec, Some("disabled")), Some("off"));
        assert_eq!(resolve_thinking(&spec, Some("off")), Some("off"));
        // Only a level dsh's own list names is sent (the composer offers these).
        assert_eq!(resolve_thinking(&spec, Some("medium")), Some("medium"));
        assert_eq!(resolve_thinking(&spec, Some("bogus")), None);
        assert_eq!(resolve_thinking(&spec, None), None);
    }

    #[test]
    fn the_dsh_turn_patch_pins_the_model_and_inserts_the_tap() {
        let path = r"D:\plugins\dsh-stream-tap.mjs";
        let both = dsh_turn_patch(Some("deepseek-official"), Some("deepseek-v4-pro"), None, path);
        assert!(both.contains("id: agent-default-model"));
        assert!(both.contains("model: deepseek-v4-pro"));
        assert!(both.contains("id: agent-gui-stream-tap"));
        // The loader imports the tap by path; a Windows path is quoted, since a
        // plain YAML scalar cannot start with a drive letter.
        assert!(both.contains(path), "the module path must travel verbatim: {both}");

        // No model chosen: dsh keeps its own default, so only the tap is inserted.
        let tap_only = dsh_turn_patch(None, None, None, path);
        assert!(!tap_only.contains("agent-default-model"));
        assert!(tap_only.contains("id: agent-gui-stream-tap"));
        assert!(
            tap_only.lines().any(|line| line == "- insert:"),
            "the tap must be inserted at the root list: {tap_only}"
        );

        // A level chosen with no model still writes the entry (dsh validates the
        // level against a model), carrying the model `write_dsh_turn_patch` read
        // from the dump.
        let level_only = dsh_turn_patch(Some("deepseek-official"), Some("deepseek-v4-pro"), Some("off"), path);
        assert!(level_only.contains("reasoningEffort: off"));
    }

    #[test]
    fn the_dsh_stream_tap_forwards_deltas_and_skips_subagents() {
        let js = DSH_STREAM_TAP_JS;
        // The deltas the headless projection never reports while a step runs.
        assert!(js.contains("agent/assistant-stream"));
        assert!(js.contains("text-delta"));
        assert!(js.contains("reasoning-delta"));
        // The marker travels as a JS escape, so no control byte sits in the
        // generated file; the runtime string is `DSH_TAP_MARKER`.
        assert!(js.contains(r"\u0001agui\u0001"), "the tap must write the marker");
        // A retried attempt is announced, so the reader can drop its text: only a
        // settled `assistant/message` keeps what the attempt streamed.
        assert!(js.contains("rewind"));
        assert!(js.contains("'assistant/message'"));
        // A subagent's stream is not this conversation's answer.
        assert!(js.contains("subagent"));
        assert!(js.contains("parentSession"));
    }

    #[test]
    fn the_dsh_provider_is_read_from_the_dump() {
        let dump = "- id: llm\n  name: '@deepseek-ai/dsh-llm'\n\
                    - id: agent-default-model\n  name: '@deepseek-ai/dsh-agent-default-model'\n  \
                    config:\n    provider: my-gateway\n    model: deepseek-flash\n- id: jobs\n";
        assert_eq!(dsh_provider_from_dump(dump), "my-gateway");
        // No entry: the profile default is used.
        assert_eq!(dsh_provider_from_dump("- id: other\n"), "deepseek-official");
    }

    #[test]
    fn the_dsh_model_is_read_from_the_dump() {
        let dump = "- id: agent-default-model\n  config:\n    provider: my-gateway\n    \
                    model: deepseek-flash\n- id: jobs\n";
        // The model sits beside the provider, so a turn that pins only a level
        // can still write a complete entry.
        assert_eq!(dsh_model_from_dump(dump).as_deref(), Some("deepseek-flash"));
        assert_eq!(dsh_model_from_dump("- id: other\n"), None);
    }

    #[test]
    fn unknown_agent_id_is_none() {
        assert!(spec("nope").is_none());
    }

    #[test]
    fn a_root_cli_gets_the_version_prefix_stripped_from_the_base_url() {
        // Claude Code appends `/v1/messages` itself. A provider URL copied from
        // an OpenAI-style config ends in `/v1`, so it used to be requested as
        // `/v1/v1/messages` — a 404 the CLI reported as a bad model.
        let claude = spec("claude").unwrap();
        assert_eq!(
            base_url_for(claude, "http://127.0.0.1:3065/v1"),
            "http://127.0.0.1:3065"
        );
        assert_eq!(
            base_url_for(claude, "https://gateway.example.com/v1/"),
            "https://gateway.example.com"
        );
        assert_eq!(
            base_url_for(claude, "https://gateway.example.com"),
            "https://gateway.example.com",
            "a URL with no version prefix is unchanged"
        );
        // OpenAI-compatible CLIs append only `/responses` or `/chat/completions`,
        // so they must keep the `/v1` the user configured.
        let codex = spec("codex").unwrap();
        assert_eq!(
            base_url_for(codex, "http://127.0.0.1:3065/v1"),
            "http://127.0.0.1:3065/v1"
        );
        // CodeBuddy was checked with a local server that logged the request
        // line: given `/v1` it calls `POST /v1/chat/completions`, and given a
        // bare host it calls `POST /chat/completions` (404 on every
        // OpenAI-compatible gateway). It must keep the prefix.
        let codebuddy = spec("codebuddy").unwrap();
        assert_eq!(
            base_url_for(codebuddy, "http://127.0.0.1:3065/v1"),
            "http://127.0.0.1:3065/v1",
            "stripping /v1 made CodeBuddy request /chat/completions and 404"
        );
    }

    #[test]
    fn a_custom_model_is_named_in_the_tier_variable_claude_code_reads() {
        // An id the CLI does not know falls back to a built-in name the gateway
        // does not serve unless a tier variable carries it.
        let env = claude_model_env(Some("huawei-deepseek-v4.1-flash-1017"));
        let get = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(get("ANTHROPIC_MODEL"), Some("huawei-deepseek-v4.1-flash-1017"));
        assert_eq!(
            get("ANTHROPIC_DEFAULT_SONNET_MODEL"),
            Some("huawei-deepseek-v4.1-flash-1017"),
            "an unclassifiable id belongs to the sonnet tier"
        );
        assert_eq!(get("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST"), Some("1"));
        // A model whose family is recognisable keeps that tier.
        let env = claude_model_env(Some("claude-opus-4-5"));
        assert!(
            env.iter()
                .any(|(key, _)| key == "ANTHROPIC_DEFAULT_OPUS_MODEL"),
            "the opus tier is used for an opus model"
        );
        // Nothing chosen: the CLI's own configuration stays in charge.
        assert!(claude_model_env(None).is_empty());
        assert!(claude_model_env(Some("  ")).is_empty());
    }

    #[test]
    fn root_base_urls_keep_their_api_prefix_and_queries() {
        let claude = spec("claude").unwrap();
        assert_eq!(
            base_url_for(claude, "https://gateway.example.com/api/v1"),
            "https://gateway.example.com/api"
        );
        assert_eq!(
            base_url_for(claude, "https://gateway.example.com/v1/?x=1"),
            "https://gateway.example.com?x=1"
        );
    }

    #[test]
    fn generated_config_escapes_control_characters_and_typed_scalars() {
        assert_eq!(toml_escape("a\nb\"c"), "a\\nb\\\"c");
        let patch = dsh_model_patch("p", "foo:", None);
        assert!(patch.contains("model: 'foo:'"), "{patch}");
        let patch = dsh_model_patch("p", "true", None);
        assert!(patch.contains("model: 'true'"), "{patch}");
        // No model means no pin entry (never `model: ''`).
        let yaml = dsh_turn_patch(Some("p"), None, Some("off"), "tap.mjs");
        assert!(!yaml.contains("agent-default-model"), "{yaml}");
    }

    #[test]
    fn opencode_prompt_is_separated_from_options() {
        let (args, _) = args(
            spec("opencode").unwrap(),
            Permission::Ask,
            None,
            None,
            None,
            None,
            None,
            Prompt::Arg("--help"),
        );
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args.last().unwrap(), "--help");
    }
}
