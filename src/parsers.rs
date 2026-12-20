//! Translates each agent CLI's output into the events the chat panel uses.
//!
//! One parser per dialect. A parser receives one line at a time and returns
//! zero or more [`Event`]s. Malformed lines are ignored rather than failing
//! the turn: CLIs print warnings, progress bars and banners on the same
//! stream, and losing a line must never lose the reply.

use crate::agents::Dialect;
use serde_json::Value;

/// Token counts an agent reported, normalized across the schemas in use.
///
/// Two families exist in the wild. Anthropic counts the cache separately
/// (`input_tokens` excludes the cache it read and wrote); the OpenAI-shaped
/// APIs fold the cache into the prompt count and report it again as
/// `cached_tokens`. [`Usage::context`] is the prompt size either way — what
/// the model held in context for that request — so occupancy can be measured
/// against the model's window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Prompt tokens billed at the full rate (no cache).
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Reasoning tokens, when the backend reports them; they are already part
    /// of `output` and are not added to it again.
    pub reasoning: u64,
    /// Prompt size of the request that reported these counts.
    pub context: u64,
    /// The model's context window, when the CLI names it.
    pub context_window: Option<u64>,
    /// The whole prompt the request sent, as the dialect counts it.
    ///
    /// This is *not* always `input + cache_read + cache_write`: Anthropic's
    /// `input_tokens` excludes the cache, while the OpenAI-shaped and AI SDK
    /// counts already include it. Each reader fills this in, so the panel never
    /// has to guess which family a record came from.
    pub prompt: u64,
    /// The numbers aggregate the whole turn rather than one API call, so the
    /// caller replaces its totals instead of adding to them.
    pub whole_turn: bool,
}

impl Usage {
    /// Whether the record carried no counts at all (a bare `usage: {}`).
    pub fn is_empty(&self) -> bool {
        self.input == 0
            && self.output == 0
            && self.cache_read == 0
            && self.cache_write == 0
            && self.context == 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Assistant reply text (a delta, or a whole committed block).
    Text(String),
    /// A whole assistant text block that may repeat deltas already sent.
    ///
    /// Claude Code with `--include-partial-messages` sends the reply twice:
    /// once as `content_block_delta` events, then again as the complete
    /// `assistant` message. Appending both renders the reply twice, and a
    /// line-by-line parser cannot tell them apart, so whole blocks travel as
    /// this variant and the pump reconciles them against the text it already
    /// has (see `append_block`).
    TextBlock(String),
    /// A whole reasoning block that may repeat thinking deltas already sent.
    ///
    /// dsh's `--json` projection reports `thinking` once per committed message,
    /// after the stream tap has already forwarded the model's reasoning deltas.
    /// Same reconciliation as [`Event::TextBlock`], against the reasoning text.
    ThinkingBlock(String),
    /// Reasoning the agent chose to expose.
    Thinking(String),
    /// A model attempt of the turn just started: record where the reply and
    /// reasoning stand, so a retried attempt can roll back to that point.
    Segment,
    /// The attempt that just ended threw its output away (a retried request):
    /// drop the reply and reasoning back to the last [`Event::Segment`].
    Rewind,
    /// A tool call the agent started.
    ToolCall {
        id: String,
        name: String,
        input: String,
    },
    /// The result of a tool call.
    ToolResult {
        id: String,
        output: String,
        status: String,
    },
    /// A live update about a subagent, outside its launch tool result: Claude
    /// Code's background `task_notification` / `task_started` system events and
    /// Codex's collab agent state / subagent activity items.
    SubagentUpdate {
        id: String,
        agent_id: String,
        status: String,
        summary: Option<String>,
        duration_ms: Option<u64>,
        tokens: Option<u64>,
        tool_uses: Option<u64>,
        kind: Option<String>,
        description: Option<String>,
    },
    /// Streamed output text of one subagent (Claude Code's parented
    /// `stream_event` deltas). It stays off the main reply; the pump uses it
    /// to estimate the subagent's live token consumption and speed.
    SubagentOutput {
        id: String,
        text: String,
    },
    /// Token counts of one model call of a running subagent (Claude Code's
    /// parented `assistant` message). `message_id` identifies the API response
    /// so repeated records for the same response are counted once.
    SubagentUsage {
        id: String,
        message_id: String,
        usage: Usage,
    },
    /// A running subagent's model step ended or is waiting on a tool, so its
    /// decode stretch closes before tool-wait time gets counted as generation.
    SubagentPause {
        id: String,
    },
    /// The agent's own session id, for resuming later.
    Session(String),
    /// Token counts for the turn so far. Emitted as the CLI reports them —
    /// some once per API call, some only at the end.
    Usage(Usage),
    /// The turn is over. `final_text` is the whole answer when the CLI only
    /// reports it at the end.
    Done { final_text: Option<String> },
    /// The turn failed with this message.
    Error(String),
    /// The CLI is asking the user whether a tool may run (Claude Code's
    /// stream-json `can_use_tool` control request). The host answers it with a
    /// `control_response` written back to the CLI's stdin.
    PermissionRequest {
        request_id: String,
        tool_name: String,
        input: Value,
        suggestions: Option<Value>,
        tool_use_id: String,
    },
    /// The CLI withdrew a permission request it had sent.
    PermissionCancel { request_id: String },
}

/// Parses one line. Empty and whitespace-only lines produce nothing.
///
/// Terminal colour codes are removed first. A CLI that writes its errors to
/// stderr as if a human were watching a TTY (painting "not logged in" red)
/// would otherwise leave `\x1b[31m…\x1b[0m` inside a panel message.
pub fn parse_line(dialect: Dialect, line: &str) -> Vec<Event> {
    // Most lines carry no terminal escape; avoid allocating a copy for them.
    let stripped;
    let line = if line.contains('\u{1b}') {
        stripped = strip_ansi(line);
        stripped.as_str()
    } else {
        line
    };
    let line = line.trim();
    if line.is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<Value>(line) {
        Ok(value) => parse_value(dialect, &value),
        // A plain line is the whole record for that dialect; the JSON ones
        // ignore it (a banner, a warning, a progress bar).
        Err(_) => match dialect {
            Dialect::Plain => vec![Event::Text(format!("{line}\n"))],
            _ => Vec::new(),
        },
    }
}

fn parse_value(dialect: Dialect, value: &Value) -> Vec<Event> {
    match dialect {
        Dialect::Plain => Vec::new(),
        Dialect::Dsh => parse_dsh(value),
        Dialect::Claude => parse_claude(value),
        Dialect::Codex => parse_codex(value),
        Dialect::Pi => parse_pi(value),
        Dialect::Zcode => parse_zcode(value),
        Dialect::StreamJson => parse_stream_json(value),
    }
}

/// Whether this dialect prints ONE pretty-printed document for the whole turn
/// rather than one JSON record per line.
///
/// Nothing does now. The hook stays so a dialect that needs it can say so in
/// one place — buffering a streaming reply until exit would hide it.
pub fn frames_whole_document(_dialect: Dialect) -> bool {
    false
}

/// Parses output that is one document for the whole turn.
///
/// Falls back to the line reader when the document does not parse as a single
/// value, so a build that switches to newline-delimited records still works.
pub fn parse_whole_document(dialect: Dialect, text: &str) -> Vec<Event> {
    let text = strip_ansi(text);
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return parse_value(dialect, &value);
    }
    text.lines().flat_map(|line| parse_line(dialect, line)).collect()
}

/// Removes terminal escape sequences (CSI colour/style codes, and the other
/// two-byte escapes) so text captured from a CLI is plain. Only the sequences a
/// CLI uses for colouring are handled; a stray ESC is dropped.
pub fn strip_ansi(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: ESC [ params… final byte in @–~
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: ESC ] … terminated by BEL or ST (ESC \)
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // A two-byte escape (ESC 7, ESC =, …): drop the introducer and its
            // second byte, which `chars.next()` already consumed.
            _ => {}
        }
    }
    out
}

/// What to append when a whole assistant text block arrives.
///
/// The block repeats the deltas when `--include-partial-messages` delivered
/// them, and supplies the text when it did not (an older CLI, or a buffered
/// pipe that dropped the partial events). Telling the two apart needs the
/// text accumulated so far, which the stateless parser does not have.
///
/// `already` is the reply text so far and `covered` how many of its bytes
/// whole blocks have already accounted for. Blocks correspond to consecutive
/// stretches of the reply, so this walks forward: a block that matches the
/// uncovered tail is a repeat and is dropped, anything else is new text. The
/// new cursor is returned so the caller can carry it to the next block.
pub fn append_block(already: &str, covered: usize, block: &str) -> (String, usize) {
    if block.is_empty() {
        return (String::new(), covered);
    }
    let mut covered = covered.min(already.len());
    while covered > 0 && !already.is_char_boundary(covered) {
        covered -= 1;
    }
    // The deltas already spelled this block out: drop it, walk past it.
    if already[covered..].starts_with(block) {
        return (String::new(), covered + block.len());
    }
    // An identical block right behind the cursor is the same message sent
    // twice, not a new paragraph. The start may sit inside a multibyte
    // character when the lengths differ, so check the boundary before slicing;
    // a panic here would abort the whole plugin.
    if let Some(start) = covered.checked_sub(block.len())
        && already.is_char_boundary(start)
        && &already[start..covered] == block
    {
        return (String::new(), covered);
    }
    // Otherwise nothing has delivered it: append it whole.
    (block.to_owned(), already.len() + block.len())
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(text_of).collect::<Vec<_>>().join(""),
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                return text.to_owned();
            }
            if let Some(content) = map.get("content") {
                return text_of(content);
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn input_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------- usage

fn num(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|n| n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)))
        .unwrap_or(0)
}

fn first_num(v: &Value, keys: &[&str]) -> u64 {
    keys.iter().map(|key| num(v, key)).find(|n| *n > 0).unwrap_or(0)
}

fn first_optional_num(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().map(|key| num(v, key)).find(|n| *n > 0)
}

/// Anthropic's `usage` object, also used by Claude Code's `result` event and
/// by the OpenAI-shaped APIs (which spell the cache `prompt_tokens_details.cached_tokens`).
fn anthropic_usage(v: &Value, whole_turn: bool) -> Usage {
    let details = v.get("prompt_tokens_details").unwrap_or(v);
    let cache_read = first_num(
        v,
        &["cache_read_input_tokens", "cacheReadInputTokens", "cached_tokens"],
    )
    .max(num(details, "cached_tokens"));
    let cache_write = first_num(
        v,
        &[
            "cache_creation_input_tokens",
            "cacheWriteInputTokens",
            "cache_write_tokens",
        ],
    );
    let input = first_num(v, &["input_tokens", "inputTokens"]);
    let output = first_num(v, &["output_tokens", "outputTokens"]);
    // Claude Code nests thinking tokens under `output_tokens_details`
    // (`{"thinking_tokens": N}`), and they are already inside `output`.
    let reasoning = first_num(
        v,
        &[
            "reasoning_tokens",
            "reasoningTokens",
            "reasoning_output_tokens",
        ],
    )
    .max(num(v.get("completion_tokens_details").unwrap_or(v), "reasoning_tokens"))
    .max(num(v.get("output_tokens_details").unwrap_or(v), "thinking_tokens"));
    let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
    Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        context: prompt,
        context_window: None,
        // Anthropic's `input_tokens` is the uncached part only; the prompt is
        // the three parts together.
        prompt,
        whole_turn,
    }
}

/// The OpenAI-shaped `usage` object, where `prompt_tokens` already includes
/// the cached part: the cache is a subset, so the context is the prompt
/// itself rather than a sum.
fn openai_usage(v: &Value, whole_turn: bool) -> Usage {
    let prompt = first_num(v, &["prompt_tokens", "promptTokens"]);
    let cache_read = num(v.get("prompt_tokens_details").unwrap_or(v), "cached_tokens");
    let output = first_num(v, &["completion_tokens", "completionTokens"]);
    let reasoning = num(
        v.get("completion_tokens_details").unwrap_or(v),
        "reasoning_tokens",
    );
    Usage {
        input: prompt.saturating_sub(cache_read),
        output,
        cache_read,
        cache_write: 0,
        reasoning,
        context: prompt.max(cache_read),
        context_window: None,
        // The prompt already holds the cache: the cached part is a subset.
        prompt: prompt.max(cache_read),
        whole_turn,
    }
}

/// `{inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens}` as the AI
/// SDK-style CLIs spell it, or `{input, output, cacheRead, cacheWrite}` as
/// OpenCode does. `totalTokens` is the prompt-side total.
fn camel_usage(v: &Value, whole_turn: bool) -> Usage {
    let input_tokens = first_num(v, &["inputTokens", "input_tokens", "input"]);
    let cache_read = first_num(
        v,
        &["cacheReadTokens", "cachedInputTokens", "cacheRead", "cache_read"],
    );
    let cache_write = first_num(
        v,
        &[
            "cacheWriteTokens",
            "cachedWriteInputTokens",
            "cacheWrite",
            "cache_write",
        ],
    );
    let output = first_num(v, &["outputTokens", "output_tokens", "output"]);
    let reasoning = first_num(v, &["reasoningTokens", "reasoning_tokens", "reasoning"]);
    // `totalTokens` is the prompt side; some runtimes also report a separate
    // spend total, which is the whole run and not the context.
    let total = first_num(v, &["totalTokens", "total_tokens"]);
    // This AI-SDK-style family reports `inputTokens` as the *whole* prompt,
    // cache included. Reading the cache out of it keeps "Input (uncached)"
    // honest and stops the pill from counting the cache twice.
    let cache_total = cache_read.saturating_add(cache_write);
    let input = input_tokens.saturating_sub(cache_total);
    let prompt = if input_tokens > 0 {
        input_tokens
    } else {
        cache_total
    };
    // Occupancy is everything the request held: the prompt plus what the model
    // wrote back.
    let context = if prompt > 0 {
        prompt.saturating_add(output)
    } else {
        total
    };
    let context_window = v
        .get("contextWindow")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0);
    Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        context,
        context_window,
        prompt,
        whole_turn,
    }
}

/// OpenCode's `step_finish` token object: `{input, output, reasoning,
/// cache: {read, write}, total}`. Its `input` is cache-exclusive, and the
/// reference ccgui reader takes `total` (input + cache + output + reasoning)
/// as the context occupancy when present.
fn opencode_tokens_usage(v: &Value) -> Option<Usage> {
    if !v.is_object() {
        return None;
    }
    let cache = v.get("cache");
    let raw_input = num(v, "input");
    let output = num(v, "output");
    let reasoning = num(v, "reasoning");
    let cache_read = cache
        .map(|c| num(c, "read"))
        .unwrap_or(0)
        .max(num(v, "cache_read"))
        .max(num(v, "cached"));
    let cache_write = cache
        .map(|c| num(c, "write"))
        .unwrap_or(0)
        .max(num(v, "cache_write"));
    let raw_total = num(v, "total");
    // Some compatible backends fold cache reads into `input`; detect that
    // from a self-consistent total so the cache is not counted twice.
    let input_includes_cache = raw_total > 0
        && cache_read > 0
        && raw_input >= cache_read
        && raw_input
            .saturating_add(cache_write)
            .saturating_add(output)
            .saturating_add(reasoning)
            == raw_total;
    let input = if input_includes_cache {
        raw_input.saturating_sub(cache_read)
    } else {
        raw_input
    };
    let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
    let total = if raw_total > 0 {
        raw_total
    } else {
        prompt.saturating_add(output).saturating_add(reasoning)
    };
    let usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        context: total,
        context_window: None,
        prompt,
        whole_turn: false,
    };
    if usage.is_empty() { None } else { Some(usage) }
}

/// Codex's `{input_tokens, cached_input_tokens, output_tokens,
/// reasoning_output_tokens}`. Its `input_tokens` is the whole prompt with the
/// cached part inside it, so the cache is a subset like the OpenAI shape.
fn codex_usage(v: &Value, whole_turn: bool) -> Usage {
    let prompt = num(v, "input_tokens");
    let cache_read = num(v, "cached_input_tokens");
    Usage {
        input: prompt.saturating_sub(cache_read),
        output: num(v, "output_tokens"),
        cache_read,
        cache_write: 0,
        reasoning: num(v, "reasoning_output_tokens"),
        context: prompt,
        context_window: None,
        prompt,
        whole_turn,
    }
}

/// Reads a usage object in whichever shape it arrives.
///
/// The readers are not interchangeable: Anthropic's `inputTokens` *excludes*
/// the cache, the AI SDK's *include* it. Picking whichever reader produced the
/// biggest sum therefore picked the one that double-counted the cache (a
/// camel-case record read as Anthropic has `input + cacheRead` twice the
/// truth). The shape is decided from the keys actually present instead.
fn read_usage(object: &Value, whole_turn: bool) -> Option<Usage> {
    if !object.is_object() {
        return None;
    }
    let has = |key: &str| object.get(key).is_some();
    let anthropic = has("cache_read_input_tokens") || has("cache_creation_input_tokens");
    let openai = has("prompt_tokens") || has("promptTokens");
    let codex = has("cached_input_tokens");
    let camel = has("cacheReadTokens")
        || has("cacheWriteTokens")
        || has("inputTokens")
        || has("totalTokens")
        || has("reasoningTokens");
    let best = if openai {
        openai_usage(object, whole_turn)
    } else if codex {
        codex_usage(object, whole_turn)
    } else if anthropic {
        anthropic_usage(object, whole_turn)
    } else if camel {
        camel_usage(object, whole_turn)
    } else {
        // No key named a family (a bare `{input: n, output: n}`): the camel
        // reader knows those short names too.
        camel_usage(object, whole_turn)
    };
    if best.is_empty() && best.context_window.is_none() {
        None
    } else {
        Some(best)
    }
}

/// The usage inside a line: `usage`, or OpenCode's `tokens` (its `message`
/// records spell the same counts under a different key).
fn usage_of(v: &Value, whole_turn: bool) -> Option<Usage> {
    v.get("usage")
        .and_then(|usage| read_usage(usage, whole_turn))
        .or_else(|| v.get("tokens").and_then(|tokens| read_usage(tokens, whole_turn)))
}

// ---------------------------------------------------------------- dsh

/// DSH's own token accounting: counts are DISJOINT, so `inputTokens` is the
/// uncached input only and cache traffic is reported separately. Context
/// occupancy is the prompt side — input + cache read + cache write — with no
/// output (the reference DSH token-meter computes pressure the same way).
fn dsh_usage(v: &Value, whole_turn: bool) -> Option<Usage> {
    if !v.is_object() {
        return None;
    }
    let input = num(v, "inputTokens");
    let output = num(v, "outputTokens");
    let cache_read = num(v, "cacheReadTokens");
    let cache_write = num(v, "cacheWriteTokens");
    let reasoning = num(v, "reasoningTokens");
    let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
    let usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        context: prompt,
        context_window: v
            .get("contextWindow")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0),
        prompt,
        whole_turn,
    };
    if usage.is_empty() && usage.context_window.is_none() {
        None
    } else {
        Some(usage)
    }
}

/// The usage inside a DSH event: `usage`, or `tokens` for a wrapped record.
fn dsh_usage_of(v: &Value, whole_turn: bool) -> Option<Usage> {
    v.get("usage")
        .and_then(|usage| dsh_usage(usage, whole_turn))
        .or_else(|| v.get("tokens").and_then(|tokens| dsh_usage(tokens, whole_turn)))
}

fn parse_dsh(v: &Value) -> Vec<Event> {
    match v.get("type").and_then(Value::as_str) {
        Some("session") => s(v, "sessionId").map(Event::Session).into_iter().collect(),
        // A committed block, not a delta: when the stream tap is active the
        // same text already arrived as deltas, and appending the block again
        // would render the step twice. `TextBlock`/`ThinkingBlock` let the pump
        // drop the overlap.
        Some("thinking") => s(v, "text")
            .filter(|t| !t.is_empty())
            .map(Event::ThinkingBlock)
            .into_iter()
            .collect(),
        Some("text") => s(v, "text")
            .filter(|t| !t.is_empty())
            .map(Event::TextBlock)
            .into_iter()
            .collect(),
        Some("tool_call") => {
            let id = s(v, "callId").unwrap_or_default();
            let name = s(v, "tool").unwrap_or_else(|| "tool".into());
            vec![Event::ToolCall {
                id,
                name,
                input: input_string(v.get("input")),
            }]
        }
        Some("tool_result") => {
            let id = s(v, "callId").unwrap_or_default();
            let status = s(v, "status").unwrap_or_else(|| "completed".into());
            let mut output = s(v, "result").unwrap_or_default();
            if output.is_empty()
                && let Some(error) = v.get("error")
            {
                output = text_of(error);
            }
            let status = if status == "error" {
                "error".to_owned()
            } else {
                status
            };
            vec![Event::ToolResult { id, output, status }]
        }
        Some("final") => {
            let mut events = Vec::new();
            if let Some(id) = s(v, "sessionId") {
                events.push(Event::Session(id));
            }
            // `final` carries the turn's usage as a whole, not per call.
            if let Some(usage) = v
                .get("usage")
                .and_then(|usage| dsh_usage(usage, true))
                .or_else(|| {
                    v.get("stats")
                        .and_then(|stats| stats.get("usage"))
                        .and_then(|usage| dsh_usage(usage, true))
                })
            {
                events.push(Event::Usage(usage));
            }
            let text = s(v, "text").unwrap_or_default();
            let failed = v.get("reason").and_then(reason_error);
            if let Some(message) = failed {
                events.push(Event::Error(message));
            }
            events.push(Event::Done {
                final_text: (!text.is_empty()).then_some(text),
            });
            events
        }
        Some("status") => {
            if let Some(usage) = dsh_usage_of(v, false) {
                return vec![Event::Usage(usage)];
            }
            if v.get("phase").and_then(Value::as_str) == Some("turn_end")
                && let Some(message) = v.get("reason").and_then(reason_error)
            {
                return vec![Event::Error(message)];
            }
            Vec::new()
        }
        _ => dsh_usage_of(v, false)
            .map(Event::Usage)
            .into_iter()
            .collect(),
    }
}

/// `{"kind":"error","error":{"message":"…"}}` → the message.
fn reason_error(reason: &Value) -> Option<String> {
    if reason.get("kind").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let message = reason
        .get("error")
        .map(|e| match e.get("message").and_then(Value::as_str) {
            Some(text) => text.to_owned(),
            None => text_of(e),
        })
        .filter(|m| !m.is_empty());
    message.or_else(|| Some("the agent reported an error".into()))
}

// ---------------------------------------------------------------- dsh tap

/// One line the dsh stream tap wrote on stderr, as events.
///
/// The tap (see `agents::DSH_STREAM_TAP_JS`) prefixes each line with
/// [`crate::agents::DSH_TAP_MARKER`] and a small JSON object. A line without the
/// marker is ordinary diagnostics and yields nothing.
pub fn parse_tap_line(line: &str) -> Vec<Event> {
    let Some(rest) = line.strip_prefix(crate::agents::DSH_TAP_MARKER) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(rest.trim()) else {
        return Vec::new();
    };
    match value.get("kind").and_then(Value::as_str) {
        Some("text") => s(&value, "text")
            .filter(|t| !t.is_empty())
            .map(Event::Text)
            .into_iter()
            .collect(),
        Some("thinking") => s(&value, "text")
            .filter(|t| !t.is_empty())
            .map(Event::Thinking)
            .into_iter()
            .collect(),
        Some("seg") => vec![Event::Segment],
        Some("rewind") => vec![Event::Rewind],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- claude

fn parse_claude(v: &Value) -> Vec<Event> {
    // Messages a subagent produces carry the launching Task/Agent call's id in
    // `parent_tool_use_id`. They belong to the subagent's own transcript, not
    // the main reply: when a background subagent finished after the main turn,
    // its late text or tool events were appended to the main message, and a
    // stretch after the final answer turned that answer into mid-turn narration
    // inside the collapsed work fold. Permission prompts and background task
    // notifications are main-level and stay.
    let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
    let parented = v
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    if let Some(parent) = parented
        && matches!(kind, "assistant" | "user" | "stream_event" | "result")
    {
        // Messages a subagent produces carry the launching Task/Agent call's id
        // in `parent_tool_use_id`. They belong to the subagent's own transcript,
        // not the main reply: when a background subagent finished after the main
        // turn, its late text or tool events were appended to the main message,
        // and a stretch after the final answer turned that answer into mid-turn
        // narration inside the collapsed work fold. Only its streamed output and
        // per-call usage are forwarded, as subagent-only events.
        return match kind {
            "stream_event" => {
                let Some(event) = v.get("event") else {
                    return Vec::new();
                };
                if event.get("type").and_then(Value::as_str) != Some("content_block_delta") {
                    return Vec::new();
                }
                let delta = event.get("delta");
                let text = match delta.and_then(|d| d.get("type")).and_then(Value::as_str) {
                    Some("text_delta") => delta.and_then(|d| s(d, "text")),
                    Some("thinking_delta") => delta.and_then(|d| s(d, "thinking")),
                    _ => None,
                };
                text.filter(|text| !text.is_empty())
                    .map(|text| {
                        vec![Event::SubagentOutput {
                            id: parent.to_owned(),
                            text,
                        }]
                    })
                    .unwrap_or_default()
            }
            "assistant" => {
                let message = v.get("message");
                let mut events = Vec::new();
                if let Some(usage) = message
                    .and_then(|message| message.get("usage"))
                    .and_then(|usage| read_usage(usage, false))
                {
                    let message_id = message
                        .and_then(|message| s(message, "id"))
                        .or_else(|| s(v, "requestId"))
                        .or_else(|| s(v, "request_id"))
                        .unwrap_or_default();
                    events.push(Event::SubagentUsage {
                        id: parent.to_owned(),
                        message_id,
                        usage,
                    });
                }
                // A tool call ends this model step's decode stretch; waiting on
                // the tool result is not generation time.
                let has_tool = message
                    .and_then(|message| message.get("content"))
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks.iter().any(|block| {
                            block.get("type").and_then(Value::as_str) == Some("tool_use")
                        })
                    });
                if has_tool {
                    events.push(Event::SubagentPause {
                        id: parent.to_owned(),
                    });
                }
                events
            }
            "user" | "result" => Vec::new(),
            _ => Vec::new(),
        };
    }
    match v.get("type").and_then(Value::as_str) {
        // Stream-json control protocol: the CLI asks whether a tool may run
        // (`can_use_tool`) and the host answers with a `control_response`.
        Some("control_request") => {
            let request_id = s(v, "request_id").unwrap_or_default();
            let request = v.get("request").cloned().unwrap_or_default();
            match request.get("subtype").and_then(Value::as_str) {
                Some("can_use_tool") => vec![Event::PermissionRequest {
                    request_id,
                    tool_name: s(&request, "tool_name").unwrap_or_default(),
                    input: request.get("input").cloned().unwrap_or_else(|| serde_json::json!({})),
                    suggestions: request.get("permission_suggestions").cloned(),
                    tool_use_id: s(&request, "tool_use_id").unwrap_or_default(),
                }],
                _ => Vec::new(),
            }
        }
        Some("control_cancel_request") => s(v, "request_id")
            .map(|request_id| Event::PermissionCancel { request_id })
            .into_iter()
            .collect(),
        Some("system") => {
            let mut events = Vec::new();
            if let Some(id) = s(v, "session_id") {
                events.push(Event::Session(id));
            }
            match v.get("subtype").and_then(Value::as_str) {
                Some("error") => events.push(Event::Error(
                    s(v, "error").unwrap_or_else(|| "the agent reported an error".into()),
                )),
                // Background subagents: task_started / task_progress keep the
                // row running, task_notification settles it with its terminal
                // status and usage figures.
                Some("task_started") | Some("task_progress") | Some("task_notification") => {
                    let id = s(v, "tool_use_id").or_else(|| s(v, "task_id")).unwrap_or_default();
                    if !id.is_empty() {
                        let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or_default();
                        let raw_status = s(v, "status").unwrap_or_else(|| "completed".into());
                        let status = if subtype == "task_notification" {
                            match raw_status.to_ascii_lowercase().as_str() {
                                "failed" | "stopped" | "cancelled" | "canceled" | "aborted"
                                | "interrupted" | "error" | "declined" => "error",
                                _ => "completed",
                            }
                        } else {
                            "running"
                        };
                        let usage = v.get("usage");
                        let number = |keys: &[&str]| -> Option<u64> {
                            usage.and_then(|u| first_optional_num(u, keys))
                        };
                        events.push(Event::SubagentUpdate {
                            id,
                            agent_id: s(v, "task_id").unwrap_or_default(),
                            status: status.into(),
                            summary: s(v, "summary"),
                            duration_ms: number(&["duration_ms", "totalDurationMs"]),
                            tokens: number(&["total_tokens", "totalTokens"]),
                            tool_uses: number(&["tool_uses", "totalToolUseCount"]),
                            kind: s(v, "subagent_type").or_else(|| s(v, "task_type")),
                            description: s(v, "description"),
                        });
                    }
                }
                _ => {}
            }
            events
        }
        // Incremental deltas from --include-partial-messages.
        Some("stream_event") => {
            let Some(event) = v.get("event") else {
                return Vec::new();
            };
            let delta = event.get("delta");
            match event.get("type").and_then(Value::as_str) {
                Some("content_block_delta") => {
                    match delta.and_then(|d| d.get("type")).and_then(Value::as_str) {
                        Some("text_delta") => delta
                            .and_then(|d| s(d, "text"))
                            .filter(|t| !t.is_empty())
                            .map(Event::Text)
                            .into_iter()
                            .collect(),
                        Some("thinking_delta") => delta
                            .and_then(|d| s(d, "thinking"))
                            .filter(|t| !t.is_empty())
                            .map(Event::Thinking)
                            .into_iter()
                            .collect(),
                        _ => Vec::new(),
                    }
                }
                // Usage is read from the whole `assistant` message and the
                // final `result`, not from these per-delta events: with
                // --include-partial-messages the same counts would arrive
                // twice and be summed twice.
                _ => Vec::new(),
            }
        }
        Some("assistant") => {
            let mut events = Vec::new();
            let message = v.get("message");
            // A normal turn reports its prompt size per API call here.
            if let Some(usage) = message
                .and_then(|message| message.get("usage"))
                .and_then(|usage| read_usage(usage, false))
            {
                events.push(Event::Usage(usage));
            }
            let content = message
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array);
            for block in content.into_iter().flatten() {
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => events.push(Event::ToolCall {
                        id: s(block, "id").unwrap_or_default(),
                        name: s(block, "name").unwrap_or_else(|| "tool".into()),
                        input: input_string(block.get("input")),
                    }),
                    // Text blocks arrive here too; they repeat what the deltas already
                    // delivered when --include-partial-messages was on. Report
                    // them as a block so the pump can drop the overlap instead
                    // of appending the reply a second time.
                    Some("text") => {
                        if let Some(text) = s(block, "text").filter(|t| !t.is_empty()) {
                            events.push(Event::TextBlock(text));
                        }
                    }
                    _ => {}
                }
            }
            events
        }
        Some("user") => {
            let mut events = Vec::new();
            let content = v
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array);
            for block in content.into_iter().flatten() {
                if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                    let status = if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                        "error".to_owned()
                    } else {
                        "completed".to_owned()
                    };
                    events.push(Event::ToolResult {
                        id: s(block, "tool_use_id").unwrap_or_default(),
                        output: text_of(block.get("content").unwrap_or(&Value::Null)),
                        status,
                    });
                }
            }
            events
        }
        Some("result") => {
            let mut events = Vec::new();
            if let Some(id) = s(v, "session_id") {
                events.push(Event::Session(id));
            }
            // The `result` object aggregates every API call of the turn, which
            // is what the turn's own token figures should show.
            if let Some(usage) = usage_of(v, true) {
                events.push(Event::Usage(usage));
            }
            let is_error = v.get("is_error").and_then(Value::as_bool) == Some(true)
                || v.get("subtype")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s != "success");
            if is_error {
                events.push(Event::Error(
                    s(v, "result")
                        .or_else(|| s(v, "error"))
                        .unwrap_or_else(|| "the agent reported an error".into()),
                ));
            }
            events.push(Event::Done { final_text: None });
            events
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- codex

fn parse_codex(v: &Value) -> Vec<Event> {
    match v.get("type").and_then(Value::as_str) {
        Some("thread.started") => s(v, "thread_id").map(Event::Session).into_iter().collect(),
        Some("item.completed") | Some("item.started") | Some("item.updated") => {
            let Some(item) = v.get("item") else {
                return Vec::new();
            };
            let completed = v.get("type").and_then(Value::as_str) == Some("item.completed");
            let id = s(item, "id").unwrap_or_default();
            match item.get("type").and_then(Value::as_str) {
                Some("agent_message") => s(item, "text")
                    .filter(|t| !t.is_empty())
                    .map(Event::Text)
                    .into_iter()
                    .collect(),
                Some("reasoning") | Some("reasoning_summary") => s(item, "text")
                    .filter(|t| !t.is_empty())
                    .map(Event::Thinking)
                    .into_iter()
                    .collect(),
                Some("command_execution") => {
                    let command = s(item, "command").unwrap_or_default();
                    if completed {
                        let output = s(item, "aggregated_output")
                            .filter(|o| !o.is_empty())
                            .unwrap_or(command);
                        let status =
                            if item.get("exit_code").and_then(Value::as_i64).unwrap_or(0) == 0 {
                                "completed".to_owned()
                            } else {
                                "error".to_owned()
                            };
                        vec![Event::ToolResult { id, output, status }]
                    } else {
                        vec![Event::ToolCall {
                            id,
                            name: "command".into(),
                            input: command,
                        }]
                    }
                }
                Some("file_change") | Some("patch_apply") => {
                    if completed {
                        vec![Event::ToolResult {
                            id,
                            output: input_string(item.get("changes")),
                            status: "completed".into(),
                        }]
                    } else {
                        vec![Event::ToolCall {
                            id,
                            name: "edit".into(),
                            input: input_string(item.get("changes")),
                        }]
                    }
                }
                Some("mcp_tool_call") => {
                    let name = s(item, "tool").unwrap_or_else(|| "mcp".into());
                    if completed {
                        vec![Event::ToolResult {
                            id,
                            output: input_string(item.get("result")),
                            status: "completed".into(),
                        }]
                    } else {
                        vec![Event::ToolCall {
                            id,
                            name,
                            input: input_string(item.get("arguments")),
                        }]
                    }
                }
                // Subagent launches and collab state from the Codex app-server
                // / exec stream. `spawn_agent` opens a visible tool call and
                // every `agentsStates` entry updates the subagent list.
                Some("collab_tool_call") | Some("collab_agent_tool_call")
                | Some("collabAgentToolCall") => {
                    let mut out = Vec::new();
                    let tool = s(item, "tool").unwrap_or_default();
                    let is_spawn = tool == "spawn_agent" || tool == "spawnAgent";
                    if is_spawn && !completed {
                        let mut input = serde_json::Map::new();
                        if let Some(prompt) = s(item, "prompt") {
                            input.insert("prompt".into(), Value::String(prompt));
                        }
                        if let Some(description) = s(item, "description") {
                            input.insert("description".into(), Value::String(description));
                        }
                        if let Some(kind) = s(item, "subagent_type") {
                            input.insert("subagent_type".into(), Value::String(kind));
                        }
                        let receivers = item
                            .get("receiverThreadIds")
                            .or_else(|| item.get("receiver_thread_ids"))
                            .and_then(Value::as_array);
                        if let Some(list) = receivers {
                            if let Some(first) = list.iter().filter_map(Value::as_str).find(|id| !id.is_empty()) {
                                input.insert("agent_id".into(), Value::String(first.to_owned()));
                            }
                            input.insert("receiverThreadIds".into(), Value::Array(list.clone()));
                        }
                        input.insert("run_in_background".into(), Value::Bool(true));
                        out.push(Event::ToolCall {
                            id: id.clone(),
                            name: "spawn_agent".into(),
                            input: Value::Object(input).to_string(),
                        });
                    }
                    if is_spawn && completed {
                        let failed = matches!(
                            s(item, "status").as_deref(),
                            Some("failed" | "declined" | "interrupted" | "cancelled" | "canceled" | "aborted" | "error")
                        );
                        out.push(Event::ToolResult {
                            id: id.clone(),
                            output: input_string(item.get("error").or_else(|| item.get("result"))),
                            status: if failed { "error".into() } else { "completed".into() },
                        });
                    }
                    let states = item
                        .get("agentsStates")
                        .or_else(|| item.get("agents_states"))
                        .and_then(Value::as_object);
                    for (agent_id, state) in states.into_iter().flatten() {
                        let state_status = s(state, "status")
                            .or_else(|| s(state, "state"))
                            .unwrap_or_else(|| "running".into());
                        let summary = s(state, "message").or_else(|| s(state, "summary"));
                        out.push(Event::SubagentUpdate {
                            id: if is_spawn { id.clone() } else { String::new() },
                            agent_id: agent_id.clone(),
                            status: state_status,
                            summary,
                            duration_ms: None,
                            tokens: None,
                            tool_uses: None,
                            kind: None,
                            description: None,
                        });
                    }
                    if is_spawn && completed {
                        let receivers = item
                            .get("receiverThreadIds")
                            .or_else(|| item.get("receiver_thread_ids"))
                            .and_then(Value::as_array);
                        if let Some(first) = receivers
                            .and_then(|list| list.iter().filter_map(Value::as_str).find(|id| !id.is_empty()))
                        {
                            let failed = matches!(
                                s(item, "status").as_deref(),
                                Some("failed" | "declined" | "interrupted" | "cancelled" | "canceled" | "aborted" | "error")
                            );
                            out.push(Event::SubagentUpdate {
                                id: id.clone(),
                                agent_id: first.to_owned(),
                                status: if failed { "error".into() } else { "completed".into() },
                                summary: s(item, "prompt").map(|prompt| prompt.chars().take(200).collect()),
                                duration_ms: None,
                                tokens: None,
                                tool_uses: None,
                                kind: None,
                                description: None,
                            });
                        }
                    }
                    out
                }
                Some("sub_agent_activity") | Some("subAgentActivity")
                | Some("SubAgentActivity") => {
                    let agent_id = s(item, "agent_thread_id")
                        .or_else(|| s(item, "agentThreadId"))
                        .or_else(|| s(item, "agent_id"))
                        .unwrap_or_default();
                    let id = s(item, "tool_use_id")
                        .or_else(|| s(item, "toolUseId"))
                        .unwrap_or_default();
                    let kind = s(item, "kind").unwrap_or_default();
                    let status = match kind.as_str() {
                        "completed" | "complete" | "done" | "success" => "completed",
                        "interrupted" | "failed" | "errored" | "error" | "cancelled"
                        | "canceled" | "aborted" | "stopped" | "declined" => "error",
                        _ => "running",
                    };
                    if agent_id.is_empty() && id.is_empty() {
                        Vec::new()
                    } else {
                        vec![Event::SubagentUpdate {
                            id,
                            agent_id,
                            status: status.into(),
                            summary: s(item, "message").or_else(|| s(item, "summary")),
                            duration_ms: None,
                            tokens: None,
                            tool_uses: None,
                            kind: None,
                            description: s(item, "agent_path").or_else(|| s(item, "agentPath")),
                        }]
                    }
                }
                // Codex's plan item (`todo_list` in the exec JSON stream): its
                // completed booleans become an update_plan snapshot the task
                // list already understands.
                Some("todo_list") | Some("plan_update") => {
                    let items = item
                        .get("items")
                        .or_else(|| item.get("plan"))
                        .or_else(|| item.get("steps"))
                        .and_then(Value::as_array);
                    let Some(items) = items else {
                        return Vec::new();
                    };
                    let plan: Vec<Value> = items
                        .iter()
                        .filter_map(|entry| {
                            if let Some(text) = entry.as_str() {
                                return Some(serde_json::json!({ "step": text, "status": "pending" }));
                            }
                            let text = s(entry, "text")
                                .or_else(|| s(entry, "step"))
                                .or_else(|| s(entry, "content"))?;
                            let status = s(entry, "status").unwrap_or_else(|| {
                                if entry.get("completed").and_then(Value::as_bool) == Some(true)
                                    || entry.get("done").and_then(Value::as_bool) == Some(true)
                                {
                                    "completed".into()
                                } else if entry.get("in_progress").and_then(Value::as_bool) == Some(true) {
                                    "in_progress".into()
                                } else {
                                    "pending".into()
                                }
                            });
                            Some(serde_json::json!({ "step": text, "status": status }))
                        })
                        .collect();
                    if plan.is_empty() {
                        return Vec::new();
                    }
                    let call_id = if id.is_empty() {
                        "plan".to_owned()
                    } else {
                        id
                    };
                    let mut out = vec![Event::ToolCall {
                        id: call_id.clone(),
                        name: "update_plan".into(),
                        input: serde_json::json!({ "plan": plan }).to_string(),
                    }];
                    // A plan snapshot is not a real tool call: close the card
                    // in the same batch so it never spins as a running tool.
                    if completed {
                        out.push(Event::ToolResult {
                            id: call_id,
                            output: String::new(),
                            status: "completed".into(),
                        });
                    }
                    out
                }
                // Codex function/custom tool calls (plan or subagent tools in
                // newer builds) are surfaced as ordinary tool cards.
                Some("function_call") | Some("custom_tool_call") => {
                    let name = s(item, "name").or_else(|| s(item, "tool")).unwrap_or_default();
                    let lower = name.to_ascii_lowercase();
                    let interesting = lower.contains("plan")
                        || lower.contains("todo")
                        || lower.contains("agent")
                        || lower.contains("task");
                    if !interesting {
                        return Vec::new();
                    }
                    let input = item
                        .get("arguments")
                        .or_else(|| item.get("input"))
                        .map(|value| input_string(Some(value)))
                        .unwrap_or_default();
                    if completed {
                        vec![Event::ToolResult {
                            id,
                            output: s(item, "output")
                                .or_else(|| s(item, "result"))
                                .unwrap_or_default(),
                            status: s(item, "status")
                                .map(|status| {
                                    if status == "failed" || status == "error" {
                                        "error".to_owned()
                                    } else {
                                        "completed".to_owned()
                                    }
                                })
                                .unwrap_or_else(|| "completed".into()),
                        }]
                    } else {
                        vec![Event::ToolCall { id, name, input }]
                    }
                }
                _ => Vec::new(),
            }
        }
        Some("turn.completed") => {
            // `usage` here is the whole turn's totals.
            let mut events = Vec::new();
            if let Some(usage) = usage_of(v, true) {
                events.push(Event::Usage(usage));
            }
            events.push(Event::Done { final_text: None });
            events
        }
        Some("turn.failed") => vec![Event::Error(
            v.get("error")
                .and_then(|e| s(e, "message"))
                .unwrap_or_else(|| "the turn failed".into()),
        )],
        Some("error") => vec![Event::Error(
            s(v, "message").unwrap_or_else(|| "the agent reported an error".into()),
        )],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- pi

/// Pi's own `Usage` object, whose `input` already excludes the cache (it names
/// `cacheRead`/`cacheWrite` separately, like Anthropic's counts). The generic
/// camel reader assumes the AI-SDK shape where `input` *includes* the cache and
/// would subtract it a second time, so Pi is read with its exact schema here.
fn pi_usage(v: &Value) -> Option<Usage> {
    if !v.is_object() {
        return None;
    }
    let input = num(v, "input");
    let output = num(v, "output");
    let cache_read = num(v, "cacheRead");
    let cache_write = num(v, "cacheWrite");
    // `reasoning` is already inside `output` when present.
    let reasoning = num(v, "reasoning");
    let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
    let usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        context: prompt,
        context_window: None,
        prompt,
        whole_turn: false,
    };
    if usage.is_empty() { None } else { Some(usage) }
}

/// Pi's `--mode json` JSONL stream (`@earendil-works/pi-coding-agent`).
///
/// Records, from the CLI's own docs and a measured run:
///   {"type":"session","id":"…","cwd":"…"}
///   {"type":"agent_start"} / {"type":"turn_start"} / {"type":"agent_settled"}
///   {"type":"message_update","usage":{…},"assistantMessageEvent":{
///       "type":"text_delta"|"thinking_delta","delta":"…"}}
///   {"type":"message_end","message":{"role":"assistant","content":[…],
///       "usage":{…}}}
///   {"type":"tool_execution_start","toolCallId","toolName","args":{…}}
///   {"type":"tool_execution_end","toolCallId","toolName","result":{…},
///       "isError":false}
///
/// `message_update` carries delta-only text/thinking. `message_end` carries the
/// authoritative assistant message; its text blocks repeat the deltas (so they
/// go through `TextBlock`, whose overlap rule drops the repeat) and its `usage`
/// is the response's cumulative count.
fn parse_pi(v: &Value) -> Vec<Event> {
    match v.get("type").and_then(Value::as_str) {
        Some("session") => s(v, "id").map(Event::Session).into_iter().collect(),
        Some("message_update") => {
            let Some(update) = v.get("assistantMessageEvent") else {
                return Vec::new();
            };
            // `message_update.usage` is the provider's *cumulative* count for the
            // response so far; reading it here as a per-call figure would sum
            // repeated snapshots and over-count badly. The authoritative total
            // arrives once in `message_end`, so usage is read there only.
            match update.get("type").and_then(Value::as_str) {
                Some("text_delta") => s(update, "delta")
                    .filter(|t| !t.is_empty())
                    .map(Event::Text)
                    .into_iter()
                    .collect(),
                Some("thinking_delta") => s(update, "delta")
                    .filter(|t| !t.is_empty())
                    .map(Event::Thinking)
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            }
        }
        Some("message_end") => {
            let Some(message) = v.get("message") else {
                return Vec::new();
            };
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                return Vec::new();
            }
            let mut events = Vec::new();
            // Each `message_end` is ONE assistant response's totals. A turn with
            // tool calls is several responses, so these accumulate into the turn
            // figure (per-call, not whole-turn) rather than replacing.
            if let Some(usage) = message.get("usage").and_then(pi_usage) {
                events.push(Event::Usage(usage));
            }
            if let Some(content) = message.get("content").and_then(Value::as_array) {
                for block in content {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = s(block, "text").filter(|t| !t.is_empty()) {
                                events.push(Event::TextBlock(text));
                            }
                        }
                        Some("thinking") => {
                            if let Some(text) = s(block, "text")
                                .or_else(|| s(block, "thinking"))
                                .filter(|t| !t.is_empty())
                            {
                                events.push(Event::ThinkingBlock(text));
                            }
                        }
                        // Tool calls are delivered by the separate
                        // `tool_execution_start`/`_end` events, which carry the
                        // call's id, name and args and its result. A toolCall
                        // block here would only duplicate that card, so it is
                        // left to those events.
                        _ => {}
                    }
                }
            }
            events
        }
        Some("tool_execution_start") => {
            let id = s(v, "toolCallId").unwrap_or_default();
            let name = s(v, "toolName").unwrap_or_else(|| "tool".into());
            vec![Event::ToolCall {
                id,
                name,
                input: input_string(v.get("args")),
            }]
        }
        Some("tool_execution_end") => {
            let id = s(v, "toolCallId").unwrap_or_default();
            let is_error = v.get("isError").and_then(Value::as_bool) == Some(true);
            // The result is `{content:[{type:"text",text:"…"}],…}`; `text_of`
            // flattens that to the readable output.
            let output = v
                .get("result")
                .map(text_of)
                .filter(|t| !t.is_empty())
                .unwrap_or_default();
            vec![Event::ToolResult {
                id,
                output,
                status: if is_error { "error".into() } else { "completed".into() },
            }]
        }
        // A run that ends because of an abort or a provider error. `agent_end`
        // carries `willRetry`; a settled, non-aborted run is not an error.
        Some("agent_end") => {
            if v.get("willRetry").and_then(Value::as_bool) == Some(true) {
                return Vec::new();
            }
            Vec::new()
        }
        Some("error") => vec![Event::Error(
            s(v, "message")
                .or_else(|| v.get("error").map(text_of))
                .unwrap_or_else(|| "the agent reported an error".into()),
        )],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- zcode

/// The community `zcode-app-cli` `--output-format stream-json` stream.
///
/// Each line is an envelope: `{type, payload, sessionId, turnId, seq, …}`.
/// The types that matter, measured against the real CLI:
///   "turn.started"        – a turn began
///   "model.streaming"     – payload.kind text_delta / reasoning_delta / …
///   "tool.updated"        – payload.kind scheduled / started / result / error,
///                           with toolCallId, toolName, input, result.content
///   "turn.completed"      – payload.response (the answer) + payload.usage
///   "turn.failed"         – payload.error.message
/// Anything else (`session.updated`, `session.titleUpdated`,
/// `model_request_*`, `streamRecovery.updated`, `permission.*`, …) is
/// diagnostic and ignored. A trailing `{"type":"result",…}` line repeats the
/// answer and usage; it is read as the turn's end when `turn.completed` was
/// not seen (or ignored when it was — both carry the same figures, and the
/// `Done` event is idempotent downstream).
fn parse_zcode(v: &Value) -> Vec<Event> {
    // The session id rides every envelope; it is the resume handle.
    let mut events = Vec::new();
    if let Some(id) = s(v, "sessionId").filter(|id| !id.is_empty()) {
        events.push(Event::Session(id));
    }
    match v.get("type").and_then(Value::as_str) {
        Some("turn.started") => events,
        Some("model.streaming") => {
            let Some(payload) = v.get("payload") else {
                return events;
            };
            match payload.get("kind").and_then(Value::as_str) {
                Some("text_delta") => {
                    if let Some(text) = s(payload, "delta").filter(|t| !t.is_empty()) {
                        events.push(Event::Text(text));
                    }
                }
                Some("reasoning_delta") => {
                    if let Some(text) = s(payload, "delta").filter(|t| !t.is_empty()) {
                        events.push(Event::Thinking(text));
                    }
                }
                _ => {}
            }
            events
        }
        Some("tool.updated") => {
            let Some(payload) = v.get("payload") else {
                return events;
            };
            let id = s(payload, "toolCallId").unwrap_or_default();
            let name = s(payload, "toolName").unwrap_or_else(|| "tool".into());
            match payload.get("kind").and_then(Value::as_str) {
                // `scheduled` carries the full input already, so it is the one
                // frame that opens the card with its arguments visible before
                // the tool runs. `started` carries no input (measured against
                // the real CLI: `{toolCallId, toolName, startedAt, kind}`), so
                // emitting a card for it too would duplicate the same call.
                Some("scheduled") => {
                    if let Some(input) = payload.get("input").or_else(|| payload.get("args")) {
                        events.push(Event::ToolCall {
                            id,
                            name,
                            input: input_string(Some(input)),
                        });
                    }
                }
                Some("result") => {
                    let result = payload.get("result");
                    let output = result
                        .and_then(|r| r.get("content").map(text_of))
                        .filter(|t| !t.is_empty())
                        .or_else(|| result.filter(|r| r.is_string()).map(text_of))
                        .unwrap_or_default();
                    let is_error = result
                        .and_then(|r| r.get("success"))
                        .and_then(Value::as_bool)
                        == Some(false);
                    events.push(Event::ToolResult {
                        id,
                        output,
                        status: if is_error { "error".into() } else { "completed".into() },
                    });
                }
                Some("error") => {
                    let err = payload.get("error");
                    let message = err
                        .and_then(|e| s(e, "message"))
                        .or_else(|| err.map(text_of))
                        .unwrap_or_else(|| "tool failed".into());
                    events.push(Event::ToolResult {
                        id,
                        output: message,
                        status: "error".into(),
                    });
                }
                // `batch` / `progress` / other lifecycle frames: no UI change.
                _ => {}
            }
            events
        }
        Some("turn.completed") => {
            let Some(payload) = v.get("payload") else {
                events.push(Event::Done { final_text: None });
                return events;
            };
            // The whole turn's usage is SUMMED across every model call in the
            // turn (ZCode's createModelUsageSummaryFromEvents), so its prompt is
            // total spend and can exceed the window. It is kept for the token
            // totals, but never used as the current context level: the closing
            // `result` line's `projection.contextUsed` supplies that.
            if let Some(mut usage) = payload.get("usage").and_then(|u| read_usage(u, true)) {
                usage.context = 0;
                events.push(Event::Usage(usage));
            }
            // `response` is the final answer; when the deltas already delivered
            // it, the pump's `final_text` path only fills an empty reply.
            let final_text = s(payload, "response").filter(|t| !t.trim().is_empty());
            events.push(Event::Done { final_text });
            events
        }
        Some("turn.failed") => {
            let message = v
                .get("payload")
                .and_then(|p| p.get("error"))
                .and_then(|e| s(e, "message").or_else(|| e.get("data").and_then(|d| s(d, "message"))))
                .or_else(|| v.get("payload").and_then(|p| s(p, "error")))
                .unwrap_or_else(|| "the turn failed".into());
            events.push(Event::Error(message));
            events
        }
        // The trailing `{"type":"result",…}` summary repeats the answer. Treat
        // it as the turn's end only if nothing else did; if `turn.completed`
        // already emitted `Done`, this additionally settles any tool still
        // marked running (the pump applies `Done` idempotently).
        Some("result") => {
            // The stream-json result line carries the CLI's own projection:
            // `contextUsed` is the latest assistant's input + output and
            // `contextWindow` the route's capacity. That pair, not the summed
            // turn usage, is the context occupancy to show.
            let projection = v.get("projection");
            let reported_context = projection
                .and_then(|p| p.get("contextUsed"))
                .and_then(Value::as_u64)
                .filter(|n| *n > 0);
            let reported_window = projection
                .and_then(|p| p.get("contextWindow"))
                .and_then(Value::as_u64)
                .filter(|n| *n > 0);
            let mut usage = v.get("usage").and_then(|u| read_usage(u, true));
            if let Some(context) = reported_context {
                if let Some(usage) = usage.as_mut() {
                    usage.context = context;
                    usage.context_window = reported_window;
                } else {
                    // No spend summary on this line: report only the occupancy
                    // level so the turn's accumulated token totals stay intact.
                    usage = Some(Usage {
                        context,
                        context_window: reported_window,
                        ..Usage::default()
                    });
                }
            } else if let Some(usage) = usage.as_mut() {
                // Without the projection the summed usage cannot stand in for
                // the window level; leave context unknown rather than inflated.
                usage.context = 0;
                if let Some(window) = reported_window {
                    usage.context_window = Some(window);
                }
            }
            if let Some(usage) = usage {
                events.push(Event::Usage(usage));
            }
            let final_text = s(v, "response").filter(|t| !t.trim().is_empty());
            events.push(Event::Done { final_text });
            events
        }
        Some("error") => {
            let message = s(v, "message")
                .or_else(|| v.get("error").map(text_of))
                .unwrap_or_else(|| "the agent reported an error".into());
            events.push(Event::Error(message));
            events
        }
        _ => events,
    }
}

// ------------------------------------------------- opencode / gemini / qwen

/// A common shape for CLIs that stream JSON: `{type:"text"|"message"|…}` with
/// the text under `text`, `delta`, `content` or `part.text`.
fn parse_stream_json(v: &Value) -> Vec<Event> {
    let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "init" | "system" => s(v, "session_id")
            .or_else(|| s(v, "sessionId"))
            .map(Event::Session)
            .into_iter()
            .collect(),
        "result" => {
            let mut events = Vec::new();
            // A `result` line ends a turn, so its usage is the turn's totals
            // when the CLI reports them there.
            if let Some(usage) = usage_of(v, true) {
                events.push(Event::Usage(usage));
            }
            let status = s(v, "status").unwrap_or_default();
            if status == "error" || v.get("error").is_some() {
                let message = v
                    .get("error")
                    .map(text_of)
                    .filter(|m| !m.is_empty())
                    .or_else(|| s(v, "result"))
                    .unwrap_or_else(|| "the agent reported an error".into());
                events.push(Event::Error(message));
            }
            events.push(Event::Done { final_text: None });
            events
        }
        "error" => {
            let message = v
                .get("error")
                .map(|e| {
                    s(e, "message")
                        .or_else(|| e.get("data").and_then(|d| s(d, "message")))
                        .unwrap_or_else(|| text_of(e))
                })
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| {
                    s(v, "message").unwrap_or_else(|| "the agent reported an error".into())
                });
            vec![Event::Error(message)]
        }
        "tool_use" | "tool_call" => {
            let id = s(v, "tool_use_id")
                .or_else(|| s(v, "callID"))
                .or_else(|| s(v, "id"))
                .unwrap_or_default();
            let name = s(v, "tool_name")
                .or_else(|| s(v, "tool"))
                .or_else(|| s(v, "name"))
                .unwrap_or_else(|| "tool".into());
            vec![Event::ToolCall {
                id,
                name,
                input: input_string(v.get("input").or_else(|| v.get("parameters"))),
            }]
        }
        "tool_result" => {
            let id = s(v, "tool_use_id")
                .or_else(|| s(v, "callID"))
                .or_else(|| s(v, "id"))
                .unwrap_or_default();
            let output = s(v, "output")
                .or_else(|| s(v, "result"))
                .or_else(|| v.get("content").map(text_of))
                .unwrap_or_default();
            let status = s(v, "status").unwrap_or_else(|| "completed".into());
            vec![Event::ToolResult { id, output, status }]
        }
        // opencode 1.x tool part: one event carries the terminal state. The
        // real CLI nests it one level deeper as `part.state` (see the sample in
        // other/jetbrains-cc-gui), while a flattened form puts `state` at the
        // top; read both so the edit's path reaches the change card.
        "tool" => {
            let id = s(v, "callID").or_else(|| s(v, "id")).unwrap_or_default();
            let name = s(v, "tool").unwrap_or_else(|| "tool".into());
            let state = v.get("state").or_else(|| v.get("part").and_then(|p| p.get("state")));
            let status = state
                .and_then(|s| s.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("running");
            let input = state
                .and_then(|s| s.get("input"))
                .map(|i| input_string(Some(i)))
                .unwrap_or_default();
            let mut events = vec![Event::ToolCall {
                id: id.clone(),
                name,
                input,
            }];
            if status != "running" && status != "pending" {
                let output = state
                    .and_then(|s| s.get("output").or_else(|| s.get("error")))
                    .map(text_of)
                    .unwrap_or_default();
                events.push(Event::ToolResult {
                    id,
                    output,
                    status: if status == "error" {
                        "error".into()
                    } else {
                        "completed".into()
                    },
                });
            }
            events
        }
        "thinking" | "reasoning" => s(v, "text")
            .or_else(|| s(v, "delta"))
            .filter(|t| !t.is_empty())
            .map(Event::Thinking)
            .into_iter()
            .collect(),
        "text" | "message" | "content_block_delta" | "assistant" => {
            // `role` tells a user echo from the reply.
            if v.get("role").and_then(Value::as_str) == Some("user") {
                return Vec::new();
            }
            let text = s(v, "text")
                .or_else(|| s(v, "delta"))
                .or_else(|| s(v, "output_text"))
                .or_else(|| {
                    v.get("part")
                        .and_then(|p| s(p, "text").or_else(|| s(p, "delta")))
                })
                .or_else(|| v.get("message").and_then(|m| s(m, "content")))
                .or_else(|| v.get("content").map(text_of))
                .unwrap_or_default();
            let mut events = Vec::new();
            if let Some(usage) = usage_of(v, false)
                .or_else(|| v.get("message").and_then(|m| usage_of(m, false)))
            {
                events.push(Event::Usage(usage));
            }
            if !text.is_empty() {
                events.push(Event::Text(text));
            }
            events
        }
        _ => usage_of(v, false)
            .or_else(|| {
                v.get("part")
                    .and_then(|p| p.get("tokens"))
                    .and_then(opencode_tokens_usage)
            })
            .or_else(|| v.get("part").and_then(|p| usage_of(p, false)))
            .map(Event::Usage)
            .into_iter()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsh_session_text_tool_and_final() {
        let lines = [
            r#"{"type":"session","sessionId":"session-1","cwd":"D:\\p"}"#,
            r#"{"type":"status","phase":"turn_start","turn":1}"#,
            r#"{"type":"thinking","text":"let me look"}"#,
            r#"{"type":"tool_call","callId":"c1","tool":"read","input":{"path":"a.rs"}}"#,
            r#"{"type":"tool_result","callId":"c1","status":"completed","result":"fn main() {}"}"#,
            r#"{"type":"text","text":"Done."}"#,
            r#"{"type":"final","sessionId":"session-1","reason":{"kind":"completed"},"text":"Done."}"#,
        ];
        let mut events = Vec::new();
        for line in lines {
            events.extend(parse_line(Dialect::Dsh, line));
        }
        assert!(events.contains(&Event::Session("session-1".into())));
        // dsh's committed blocks: the stream tap already delivered the deltas,
        // so these reconcile against what the message holds.
        assert!(events.contains(&Event::ThinkingBlock("let me look".into())));
        assert!(events.contains(&Event::ToolCall {
            id: "c1".into(),
            name: "read".into(),
            input: r#"{"path":"a.rs"}"#.into()
        }));
        assert!(events.contains(&Event::ToolResult {
            id: "c1".into(),
            output: "fn main() {}".into(),
            status: "completed".into()
        }));
        assert!(events.contains(&Event::TextBlock("Done.".into())));
        assert!(events.contains(&Event::Done {
            final_text: Some("Done.".into())
        }));
        assert!(!events.iter().any(|e| matches!(e, Event::Error(_))));
    }

    #[test]
    fn dsh_tap_lines_carry_the_live_deltas_and_the_rewind() {
        let marker = crate::agents::DSH_TAP_MARKER;
        // The three things the tap reports while a step runs.
        assert_eq!(
            parse_tap_line(&format!(r#"{marker}{{"kind":"text","text":"Hel"}}"#)),
            vec![Event::Text("Hel".into())]
        );
        assert_eq!(
            parse_tap_line(&format!(r#"{marker}{{"kind":"thinking","text":"hm"}}"#)),
            vec![Event::Thinking("hm".into())]
        );
        assert_eq!(
            parse_tap_line(&format!(r#"{marker}{{"kind":"seg"}}"#)),
            vec![Event::Segment]
        );
        assert_eq!(
            parse_tap_line(&format!(r#"{marker}{{"kind":"rewind"}}"#)),
            vec![Event::Rewind]
        );
        // An ordinary diagnostic is not ours, and a malformed delta is dropped
        // rather than shown as an error — the turn's own stderr still reports.
        assert!(parse_tap_line("dsh: reasoning: hello").is_empty());
        assert!(parse_tap_line(&format!(r#"{marker}not json"#)).is_empty());
        assert!(parse_tap_line(&format!(r#"{marker}{{"kind":"text","text":""}}"#)).is_empty());
    }

    #[test]
    fn dsh_committed_blocks_do_not_repeat_the_taps_deltas() {
        // What one step looks like with the tap active: the deltas arrive on
        // stderr during the step, then the projection reports the committed
        // block. Appending both would render the reply twice.
        let marker = crate::agents::DSH_TAP_MARKER;
        let mut text = String::new();
        let mut thinking = String::new();
        let mut covered = 0;
        let mut thinking_covered = 0;
        for line in [
            format!(r#"{marker}{{"kind":"text","text":"Hello"}}"#).as_str(),
            format!(r#"{marker}{{"kind":"text","text":" there"}}"#).as_str(),
            format!(r#"{marker}{{"kind":"thinking","text":"hm"}}"#).as_str(),
            r#"{"type":"text","text":"Hello there"}"#,
            r#"{"type":"thinking","text":"hm"}"#,
        ] {
            let events = if line.starts_with(marker) {
                parse_tap_line(line)
            } else {
                parse_line(Dialect::Dsh, line)
            };
            for event in events {
                match event {
                    Event::Text(t) => text.push_str(&t),
                    Event::Thinking(t) => thinking.push_str(&t),
                    Event::TextBlock(block) => {
                        let (rest, next) = append_block(&text, covered, &block);
                        text.push_str(&rest);
                        covered = next;
                    }
                    Event::ThinkingBlock(block) => {
                        let (rest, next) = append_block(&thinking, thinking_covered, &block);
                        thinking.push_str(&rest);
                        thinking_covered = next;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(text, "Hello there");
        assert_eq!(thinking, "hm");
    }

    #[test]
    fn claude_partial_deltas_then_the_full_message_does_not_duplicate() {
        // What claude 2.1.x actually sends with --include-partial-messages:
        // the text arrives as deltas, then the whole assistant message is
        // emitted again. The parser is line-by-line and stateless, so it
        // cannot know the deltas already carried the block; appending both
        // renders the reply twice.
        let lines = [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":" there"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello there"}]}}"#,
        ];
        let mut text = String::new();
        let mut covered = 0;
        for line in lines {
            for event in parse_line(Dialect::Claude, line) {
                match event {
                    Event::Text(t) => text.push_str(&t),
                    Event::TextBlock(block) => {
                        let (rest, next) = append_block(&text, covered, &block);
                        text.push_str(&rest);
                        covered = next;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(text, "Hello there", "the reply must appear once");
    }

    #[test]
    fn a_whole_block_adds_only_the_part_no_delta_covered() {
        // Deltas spelled the block out: dropped, cursor walks past it.
        assert_eq!(append_block("Hello there", 0, "Hello there"), (String::new(), 11));
        // Deltas lost (a buffered pipe dropped the partial events): the block
        // is the reply, cursor moves past the appended text.
        assert_eq!(append_block("", 0, "Hello there"), ("Hello there".into(), 11));
        // The block follows a short delta: only its tail is new... but a whole
        // block never continues a delta, so an uncovered block is appended.
        assert_eq!(append_block("Hel", 0, "Hello there"), ("Hello there".into(), 14));
        // A second block after a first one adds its own text, not a repeat.
        let (first, cursor) = append_block("", 0, "One.");
        let text = first.clone();
        assert_eq!((first.as_str(), cursor), ("One.", 4));
        assert_eq!(
            append_block(&format!("{text}Two."), cursor, "Two."),
            (String::new(), 8),
            "the second block repeats nothing"
        );
        // The same block arriving twice (the CLI echoing the finished
        // message) must not append it again: the cursor already covers it.
        assert_eq!(append_block("One.", 4, "One."), (String::new(), 4));
        assert_eq!(append_block("anything", 0, ""), (String::new(), 0));
    }

    #[test]
    fn dsh_turn_error_becomes_an_error_event() {
        let line = r#"{"type":"status","phase":"turn_end","turn":1,"reason":{"kind":"error","error":{"message":"no API key","code":"MISSING_CREDENTIAL"}}}"#;
        assert_eq!(
            parse_line(Dialect::Dsh, line),
            vec![Event::Error("no API key".into())]
        );
    }

    #[test]
    fn claude_streams_deltas_and_tool_blocks() {
        let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hel"}}}"#;
        assert_eq!(
            parse_line(Dialect::Claude, delta),
            vec![Event::Text("Hel".into())]
        );
        let thinking = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hmm"}}}"#;
        assert_eq!(
            parse_line(Dialect::Claude, thinking),
            vec![Event::Thinking("hmm".into())]
        );
        let tool = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#;
        assert_eq!(
            parse_line(Dialect::Claude, tool),
            vec![Event::ToolCall {
                id: "t1".into(),
                name: "Bash".into(),
                input: r#"{"command":"ls"}"#.into()
            }]
        );
        let result = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s1","result":"ok"}"#;
        let events = parse_line(Dialect::Claude, result);
        assert!(events.contains(&Event::Session("s1".into())));
        assert!(events.contains(&Event::Done { final_text: None }));
    }

    #[test]
    fn codex_maps_items() {
        let started = r#"{"type":"thread.started","thread_id":"th1"}"#;
        assert_eq!(
            parse_line(Dialect::Codex, started),
            vec![Event::Session("th1".into())]
        );
        let msg =
            r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"hi"}}"#;
        assert_eq!(
            parse_line(Dialect::Codex, msg),
            vec![Event::Text("hi".into())]
        );
        let cmd = r#"{"type":"item.completed","item":{"id":"c1","type":"command_execution","command":"ls","aggregated_output":"a.rs","exit_code":0}}"#;
        assert_eq!(
            parse_line(Dialect::Codex, cmd),
            vec![Event::ToolResult {
                id: "c1".into(),
                output: "a.rs".into(),
                status: "completed".into()
            }]
        );
        let done = r#"{"type":"turn.completed","usage":{"input_tokens":1}}"#;
        assert_eq!(
            parse_line(Dialect::Codex, done),
            vec![
                Event::Usage(Usage {
                    input: 1,
                    context: 1,
                    prompt: 1,
                    whole_turn: true,
                    ..Usage::default()
                }),
                Event::Done { final_text: None },
            ]
        );
    }

    #[test]
    fn claude_reports_per_call_prompt_size_and_cache() {
        // With --include-partial-messages the assistant message carries the
        // API call's usage: input excludes the cache it read and wrote.
        let assistant = r#"{"type":"assistant","message":{"content":[],"usage":{"input_tokens":37,"cache_creation_input_tokens":0,"cache_read_input_tokens":36310,"output_tokens":5}}}"#;
        assert_eq!(
            parse_line(Dialect::Claude, assistant),
            vec![Event::Usage(Usage {
                input: 37,
                output: 5,
                cache_read: 36310,
                cache_write: 0,
                reasoning: 0,
                context: 36_347,
                context_window: None,
                prompt: 36_347,
                whole_turn: false,
            })]
        );
        // stream_event deltas never carry usage: counting them would double
        // every figure the assistant message already reported.
        let delta = r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"input_tokens":10,"output_tokens":3}}}"#;
        assert!(parse_line(Dialect::Claude, delta).is_empty());
    }

    #[test]
    fn claude_result_carries_the_whole_turn_totals() {
        // Shape taken from a real `claude --print --output-format stream-json`
        // run: the result object aggregates the turn's calls, and thinking
        // tokens arrive nested under `output_tokens_details`.
        let result = r#"{"type":"result","subtype":"success","is_error":false,"duration_api_ms":0,"stop_reason":"end_turn","session_id":"s1","total_cost_usd":0.42,"usage":{"output_tokens_details":{"thinking_tokens":640},"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":40,"server_tool_use":{"web_search_requests":0},"service_tier":"standard"},"modelUsage":{},"permission_denials":[],"terminal_reason":"success"}"#;
        let events = parse_line(Dialect::Claude, result);
        assert!(events.contains(&Event::Usage(Usage {
            input: 10,
            output: 40,
            cache_read: 30,
            cache_write: 20,
            reasoning: 640,
            context: 60,
            context_window: None,
            prompt: 60,
            whole_turn: true,
        })));
        assert!(events.contains(&Event::Done { final_text: None }));
    }

    #[test]
    fn openairesponses_and_chat_completion_usage_both_read() {
        // The OpenAI shapes fold the cache into the prompt count.
        let chat = r#"{"type":"text","text":"hi","usage":{"prompt_tokens":1200,"completion_tokens":80,"prompt_tokens_details":{"cached_tokens":1000},"completion_tokens_details":{"reasoning_tokens":12}}}"#;
        let events = parse_line(Dialect::StreamJson, chat);
        let usage = events
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("usage is reported");
        assert_eq!(usage.input, 200, "the cached part is not billed twice");
        assert_eq!(usage.cache_read, 1000);
        assert_eq!(usage.output, 80);
        assert_eq!(usage.reasoning, 12);
        assert_eq!(usage.context, 1200, "context is the whole prompt");
    }

    #[test]
    fn codex_usage_keeps_the_cache_inside_the_prompt() {
        let line = r#"{"type":"turn.completed","usage":{"input_tokens":1200,"cached_input_tokens":1100,"output_tokens":50,"reasoning_output_tokens":9}}"#;
        let events = parse_line(Dialect::Codex, line);
        let usage = events
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("usage is reported");
        assert_eq!(usage.input, 100);
        assert_eq!(usage.cache_read, 1100);
        assert_eq!(usage.output, 50);
        assert_eq!(usage.reasoning, 9);
        assert_eq!(usage.context, 1200);
        assert!(usage.whole_turn);
    }

    #[test]
    fn a_usage_object_with_no_counts_is_not_reported() {
        let line = r#"{"type":"turn.completed","usage":{}}"#;
        assert_eq!(
            parse_line(Dialect::Codex, line),
            vec![Event::Done { final_text: None }]
        );
    }

    #[test]
    fn opencode_tool_part_reports_call_and_result() {
        let line = r#"{"type":"tool","tool":"bash","callID":"p1","state":{"status":"completed","input":{"cmd":"ls"},"output":"a.rs"}}"#;
        let events = parse_line(Dialect::StreamJson, line);
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0], Event::ToolCall { id, name, .. } if id == "p1" && name == "bash")
        );
        assert!(
            matches!(&events[1], Event::ToolResult { id, status, .. } if id == "p1" && status == "completed")
        );
    }

    #[test]
    fn gemini_style_message_and_result() {
        let msg = r#"{"type":"message","role":"assistant","content":"answer","delta":true}"#;
        assert_eq!(
            parse_line(Dialect::StreamJson, msg),
            vec![Event::Text("answer".into())]
        );
        let user = r#"{"type":"message","role":"user","content":"prompt"}"#;
        assert!(parse_line(Dialect::StreamJson, user).is_empty());
        let result = r#"{"type":"result","status":"success"}"#;
        assert_eq!(
            parse_line(Dialect::StreamJson, result),
            vec![Event::Done { final_text: None }]
        );
    }






    #[test]
    fn only_dialects_that_really_buffer_a_whole_document_claim_to() {
        // Nothing buffers: every dialect streams one record per line, so
        // buffering a reply until exit would hide it. The hook stays so a
        // dialect can opt in in one place.
        for dialect in [
            Dialect::Plain,
            Dialect::Dsh,
            Dialect::Claude,
            Dialect::Codex,
            Dialect::Pi,
            Dialect::Zcode,
            Dialect::StreamJson,
        ] {
            assert!(!frames_whole_document(dialect), "{dialect:?}");
        }
    }

    #[test]
    fn plain_lines_are_text_and_garbage_is_ignored() {
        assert_eq!(
            parse_line(Dialect::Plain, "hello"),
            vec![Event::Text("hello\n".into())]
        );
        assert!(parse_line(Dialect::Dsh, "not json").is_empty());
        assert!(parse_line(Dialect::Claude, "").is_empty());
        assert!(parse_line(Dialect::Codex, "not json").is_empty());
        assert!(parse_line(Dialect::Pi, "not json").is_empty());
        assert!(parse_line(Dialect::Zcode, "not json").is_empty());
        assert!(parse_line(Dialect::StreamJson, "").is_empty());
    }

    #[test]
    fn pi_maps_its_json_stream() {
        // Session header.
        assert_eq!(
            parse_line(Dialect::Pi, r#"{"type":"session","version":3,"id":"s-1","cwd":"/p"}"#),
            vec![Event::Session("s-1".into())]
        );
        // A text delta and a thinking delta under assistantMessageEvent.
        assert_eq!(
            parse_line(Dialect::Pi, r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hello"}}"#),
            vec![Event::Text("Hello".into())]
        );
        assert_eq!(
            parse_line(Dialect::Pi, r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"mm"}}"#),
            vec![Event::Thinking("mm".into())]
        );
        // A tool starts and ends.
        assert_eq!(
            parse_line(Dialect::Pi, r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls"}}"#),
            vec![Event::ToolCall { id: "c1".into(), name: "bash".into(), input: r#"{"command":"ls"}"#.into() }]
        );
        let end = parse_line(Dialect::Pi, r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"a.txt"}]}}"#);
        assert_eq!(
            end,
            vec![Event::ToolResult { id: "c1".into(), output: "a.txt".into(), status: "completed".into() }]
        );
        // The authoritative assistant message repeats the text as a block and
        // carries the response's usage (whole-turn).
        let msg = parse_line(Dialect::Pi, r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Hello"}],"usage":{"input":10,"output":2,"cacheRead":3,"cacheWrite":0,"totalTokens":15}}}"#);
        assert!(msg.iter().any(|e| matches!(e, Event::TextBlock(t) if t == "Hello")), "{msg:?}");
        let usage = msg.iter().find_map(|e| match e { Event::Usage(u) => Some(*u), _ => None }).expect("usage");
        // One response's totals; a turn's responses accumulate (per-call).
        assert!(!usage.whole_turn);
        assert_eq!(usage.output, 2);
        // The user echo is not the reply.
        assert!(parse_line(Dialect::Pi, r#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#).is_empty());
    }

    #[test]
    fn zcode_maps_its_stream_json_envelopes() {
        // The envelope's sessionId is the resume handle, on every record.
        let started = parse_line(Dialect::Zcode, r#"{"type":"turn.started","payload":{},"sessionId":"sess_1","turnId":"t1","seq":1}"#);
        assert_eq!(started, vec![Event::Session("sess_1".into())]);
        // Text and reasoning deltas under payload.kind.
        assert_eq!(
            parse_line(Dialect::Zcode, r#"{"type":"model.streaming","payload":{"kind":"text_delta","delta":"ok"},"sessionId":"sess_1"}"#),
            vec![Event::Session("sess_1".into()), Event::Text("ok".into())]
        );
        assert_eq!(
            parse_line(Dialect::Zcode, r#"{"type":"model.streaming","payload":{"kind":"reasoning_delta","delta":"think"},"sessionId":"sess_1"}"#),
            vec![Event::Session("sess_1".into()), Event::Thinking("think".into())]
        );
        // A scheduled tool call carries the full input already.
        let sched = parse_line(Dialect::Zcode, r#"{"type":"tool.updated","payload":{"kind":"scheduled","toolCallId":"c1","toolName":"Bash","input":{"command":"echo hi"}},"sessionId":"sess_1"}"#);
        assert!(sched.contains(&Event::ToolCall { id: "c1".into(), name: "Bash".into(), input: r#"{"command":"echo hi"}"#.into() }), "{sched:?}");
        // A result frame settles the call with its content.
        let result = parse_line(Dialect::Zcode, r#"{"type":"tool.updated","payload":{"kind":"result","toolCallId":"c1","result":{"success":true,"content":"hi"}},"sessionId":"sess_1"}"#);
        assert!(result.contains(&Event::ToolResult { id: "c1".into(), output: "hi".into(), status: "completed".into() }), "{result:?}");
        // turn.completed carries the answer and the whole-turn usage.
        let done = parse_line(Dialect::Zcode, r#"{"type":"turn.completed","payload":{"response":"DONE","usage":{"inputTokens":100,"outputTokens":5,"cacheReadTokens":20,"totalTokens":125}},"sessionId":"sess_1"}"#);
        assert!(done.contains(&Event::Done { final_text: Some("DONE".into()) }), "{done:?}");
        let u = done.iter().find_map(|e| match e { Event::Usage(u) => Some(*u), _ => None }).expect("usage");
        assert!(u.whole_turn && u.output == 5);
        // turn.failed names the error.
        let failed = parse_line(Dialect::Zcode, r#"{"type":"turn.failed","payload":{"error":{"message":"boom"}},"sessionId":"sess_1"}"#);
        assert!(failed.contains(&Event::Error("boom".into())), "{failed:?}");
        // Diagnostic records are ignored (no UI change).
        assert_eq!(
            parse_line(Dialect::Zcode, r#"{"type":"session.updated","payload":{},"sessionId":"sess_1"}"#),
            vec![Event::Session("sess_1".into())]
        );
    }

    #[test]
    fn dsh_context_is_prompt_side_with_the_cache_included() {
        // DSH counts are disjoint: inputTokens is uncached input, cache traffic
        // sits beside it, and output must not enter the context level.
        let step = parse_line(
            Dialect::Dsh,
            r#"{"type":"status","phase":"step_end","turn":1,"step":2,"usage":{"inputTokens":120,"outputTokens":80,"cacheReadTokens":4000,"cacheWriteTokens":300,"reasoningTokens":20}}"#,
        );
        let usage = step
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("step_end usage");
        assert_eq!(usage.input, 120);
        assert_eq!(usage.output, 80);
        assert_eq!(usage.cache_read, 4000);
        assert_eq!(usage.cache_write, 300);
        assert_eq!(usage.context, 4420, "uncached input + cache traffic");
        assert_eq!(usage.prompt, 4420);
        assert!(!usage.whole_turn);
    }

    #[test]
    fn zcode_context_comes_from_the_result_projection_not_the_turn_sum() {
        // turn.completed's usage is summed over every model call of the turn;
        // it must not masquerade as the current context level.
        let done = parse_line(
            Dialect::Zcode,
            r#"{"type":"turn.completed","payload":{"response":"DONE","usage":{"inputTokens":120000,"outputTokens":800,"cacheReadTokens":90000,"totalTokens":120800,"modelRequestCount":4}},"sessionId":"sess_1"}"#,
        );
        let summed = done
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("turn usage");
        assert_eq!(summed.output, 800, "spend totals are kept");
        assert_eq!(summed.context, 0, "the summed usage is not a context level");
        assert!(summed.whole_turn);

        // The closing result line's projection carries the real occupancy and
        // route capacity.
        let result = parse_line(
            Dialect::Zcode,
            r#"{"type":"result","sessionId":"sess_1","response":"DONE","usage":{"inputTokens":120000,"outputTokens":800,"cacheReadTokens":90000,"modelRequestCount":4},"projection":{"status":"completed","turnCount":1,"totalTokenCount":120800,"contextUsed":41200,"contextWindow":200000}}"#,
        );
        let usage = result
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("result usage");
        assert_eq!(usage.context, 41_200);
        assert_eq!(usage.context_window, Some(200_000));
        assert_eq!(usage.output, 800);
        assert!(usage.whole_turn);
        assert!(result.contains(&Event::Done { final_text: Some("DONE".into()) }));

        // A result without a usage summary still reports occupancy alone, as a
        // level update that leaves the turn's spend totals intact.
        let bare = parse_line(
            Dialect::Zcode,
            r#"{"type":"result","sessionId":"sess_1","response":"DONE","projection":{"contextUsed":30000,"contextWindow":128000}}"#,
        );
        let usage = bare
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("projection-only usage");
        assert_eq!(usage.context, 30_000);
        assert_eq!(usage.context_window, Some(128_000));
        assert!(!usage.whole_turn);
        assert_eq!(usage.output, 0);
    }

    #[test]
    fn opencode_step_finish_tokens_report_the_step_context() {
        // Shape from ccgui's OpenCode 2.x sample: cache-exclusive input, nested
        // cache, and a total that includes output and reasoning.
        let step = parse_line(
            Dialect::StreamJson,
            r#"{"type":"step_finish","part":{"type":"step-finish","cost":0.0123,"tokens":{"input":116,"output":1368,"reasoning":212,"cache":{"read":7844,"write":0}}}}"#,
        );
        let usage = step
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("step_finish usage");
        assert_eq!(usage.input, 116);
        assert_eq!(usage.cache_read, 7844);
        assert_eq!(usage.output, 1368);
        assert_eq!(usage.reasoning, 212);
        assert_eq!(usage.context, 9540, "the reference total_tokens for this step");
        assert_eq!(usage.prompt, 7960);
        assert!(!usage.whole_turn);
    }

    #[test]
    fn claude_subagent_messages_do_not_leak_into_the_main_reply() {
        // A subagent's own stream repeats the main one with parent_tool_use_id
        // naming the launch call. Those lines must not append to the main
        // reply: a late background subagent's text or tool call after the main
        // answer folded that answer into the work fold. Only subagent-scoped
        // live events are emitted.
        let child_delta = parse_line(
            Dialect::Claude,
            r#"{"type":"stream_event","parent_tool_use_id":"task_1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"child"}}}"#,
        );
        assert_eq!(
            child_delta,
            vec![Event::SubagentOutput {
                id: "task_1".into(),
                text: "child".into(),
            }]
        );
        let child_assistant = parse_line(
            Dialect::Claude,
            r#"{"type":"assistant","parent_tool_use_id":"task_1","message":{"id":"msg_sub_1","content":[{"type":"text","text":"child done"},{"type":"tool_use","id":"t9","name":"Bash","input":{"command":"ls"}}],"usage":{"input_tokens":7,"output_tokens":3}}}"#,
        );
        assert_eq!(
            child_assistant,
            vec![
                Event::SubagentUsage {
                    id: "task_1".into(),
                    message_id: "msg_sub_1".into(),
                    usage: Usage {
                        input: 7,
                        output: 3,
                        prompt: 7,
                        context: 10,
                        ..Usage::default()
                    },
                },
                Event::SubagentPause {
                    id: "task_1".into(),
                },
            ]
        );
        let child_result = parse_line(
            Dialect::Claude,
            r#"{"type":"user","parent_tool_use_id":"task_1","message":{"content":[{"type":"tool_result","tool_use_id":"t9","content":"ok"}]}}"#,
        );
        assert!(child_result.is_empty());
        // Main-level messages keep parsing (parent null or absent).
        let main = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"main"}]}}"#;
        assert!(matches!(
            parse_line(Dialect::Claude, main).as_slice(),
            [Event::TextBlock(text)] if text == "main"
        ));
        let note = r#"{"type":"system","subtype":"task_notification","tool_use_id":"tu_1","status":"completed"}"#;
        assert!(matches!(
            parse_line(Dialect::Claude, note).as_slice(),
            [Event::SubagentUpdate { .. }]
        ));
        // A parented control/system record is not subagent transcript output;
        // permission prompts and task notifications must still reach the main
        // parser.
        let parented_control = parse_line(
            Dialect::Claude,
            r#"{"type":"control_request","parent_tool_use_id":"task_1","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#,
        );
        assert!(matches!(
            parented_control.as_slice(),
            [Event::PermissionRequest { request_id, tool_name, .. }]
                if request_id == "r1" && tool_name == "Bash"
        ));
        let parented_system = parse_line(
            Dialect::Claude,
            r#"{"type":"system","parent_tool_use_id":"task_1","subtype":"task_notification","tool_use_id":"tu_2","status":"completed"}"#,
        );
        assert!(matches!(
            parented_system.as_slice(),
            [Event::SubagentUpdate { id, .. }] if id == "tu_2"
        ));
    }

    #[test]
    fn claude_task_notification_and_codex_subagent_events_are_parsed() {
        let event = parse_line(
            Dialect::Claude,
            r#"{"type":"system","subtype":"task_notification","tool_use_id":"tu_1","task_id":"agent-9","status":"completed","summary":"done","usage":{"total_tokens":900,"tool_uses":4,"duration_ms":2500}}"#,
        );
        assert_eq!(
            event,
            vec![Event::SubagentUpdate {
                id: "tu_1".into(),
                agent_id: "agent-9".into(),
                status: "completed".into(),
                summary: Some("done".into()),
                duration_ms: Some(2500),
                tokens: Some(900),
                tool_uses: Some(4),
                kind: None,
                description: None,
            }]
        );
        let failed = parse_line(
            Dialect::Claude,
            r#"{"type":"system","subtype":"task_notification","tool_use_id":"tu_2","status":"failed"}"#,
        );
        assert!(matches!(
            failed.as_slice(),
            [Event::SubagentUpdate { status, .. }] if status == "error"
        ));

        let spawn = parse_line(
            Dialect::Codex,
            r#"{"type":"item.started","item":{"id":"sp1","type":"collab_agent_tool_call","tool":"spawnAgent","prompt":"inspect","receiverThreadIds":["child-a"]}}"#,
        );
        assert!(spawn.iter().any(|e| matches!(e, Event::ToolCall { name, input, .. }
            if name == "spawn_agent" && input.contains("child-a"))), "{spawn:?}");
        let activity = parse_line(
            Dialect::Codex,
            r#"{"type":"item.completed","item":{"id":"act1","type":"sub_agent_activity","kind":"completed","agent_thread_id":"child-a","message":"all done"}}"#,
        );
        assert!(activity.iter().any(|e| matches!(e, Event::SubagentUpdate { agent_id, status, .. }
            if agent_id == "child-a" && status == "completed")), "{activity:?}");
        let plan = parse_line(
            Dialect::Codex,
            r#"{"type":"item.completed","item":{"id":"todo1","type":"todo_list","items":[{"text":"one","completed":true},{"text":"two","completed":false}]}}"#,
        );
        assert!(plan.iter().any(|e| matches!(e, Event::ToolCall { name, input, .. }
            if name == "update_plan" && input.contains("\"completed\"") && input.contains("\"pending\""))), "{plan:?}");
    }

    #[test]
    fn terminal_colour_codes_are_stripped() {
        // A CLI that assumes a TTY paints its stderr red; the codes must not
        // reach the panel.
        let raw = "\u{1b}[31mNot logged in · Please run /login\u{1b}[0m";
        assert_eq!(strip_ansi(raw), "Not logged in · Please run /login");
        // The plain dialect delivers the cleaned line, not the escape codes.
        let events = parse_line(Dialect::Plain, raw);
        assert_eq!(events, vec![Event::Text("Not logged in · Please run /login\n".into())]);
        // A JSON line with codes inside a string value is still parsed.
        let json = "\u{1b}[32m{\"type\":\"x\"}\u{1b}[0m";
        assert_eq!(strip_ansi(json), "{\"type\":\"x\"}");
        // Text without escapes comes back unchanged.
        assert_eq!(strip_ansi("plain"), "plain");
        // A truncated escape at the end of a chunk does not panic.
        assert_eq!(strip_ansi("ok\u{1b}["), "ok");
    }

    #[test]
    fn append_block_does_not_slice_inside_a_multibyte_char() {
        // A shorter block after a multibyte reply must not compute a byte index
        // inside the last character.
        let already = "好的";
        let (added, covered) = append_block(already, already.len(), "OK");
        assert_eq!(added, "OK");
        assert_eq!(covered, already.len() + 2);
        // The same block right behind the cursor still counts as a repeat.
        let (added, covered) = append_block("hello world", 11, "world");
        assert_eq!(added, "");
        assert_eq!(covered, 11);
    }

    #[test]
    fn usage_totals_saturate_instead_of_overflowing() {
        let huge = u64::MAX;
        let usage = anthropic_usage(
            &serde_json::json!({
                "input_tokens": huge,
                "cache_read_input_tokens": 10,
                "cache_creation_input_tokens": 10
            }),
            false,
        );
        assert_eq!(usage.prompt, u64::MAX);
        assert_eq!(usage.context, u64::MAX);
    }
}
