//! Task-list and subagent tracking derived from agent tool activity.
//!
//! The panel shows one task list and one subagent list for a conversation,
//! whatever CLI produced them. The shapes differ between agents — Claude Code
//! / CodeBuddy use `TodoWrite` (a full snapshot) and the structured
//! `TaskCreate` / `TaskUpdate` pair, Codex uses `update_plan`, ZCode/OpenCode
//! use a todo tool, and every one of them launches subagents through an
//! `Agent` / `Task` / `spawn_agent` tool — so this module normalizes all of
//! them into [`TodoItem`] and [`Subagent`].
//!
//! It is pure state manipulation over JSON strings so it can be unit-tested
//! without a host or a process. The pump calls it as tool events arrive and
//! stores the result on the chat.

use crate::store::{Subagent, TodoItem};
use serde_json::Value;

/// Which side changed after applying an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub todos: bool,
    pub subagents: bool,
}

/// Lowercase and drop punctuation so the same tool named `TodoWrite`,
/// `todo_write` or `todo-write` matches one rule.
fn compact(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The last dotted/namespaced segment of a tool name (`collaboration.spawn_agent`
/// → `spawn_agent`), so prefixed tool names still match.
fn tail(name: &str) -> &str {
    name.rsplit(['.', '/', ':', '>', '_'])
        .find(|part| !part.is_empty())
        .unwrap_or(name)
}

fn todo_collection<'a>(value: &'a Value) -> Option<&'a Vec<Value>> {
    for key in ["todos", "plan", "steps", "items", "entries"] {
        if let Some(list) = value.get(key).and_then(Value::as_array) {
            return Some(list);
        }
    }
    None
}

fn first_string(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

fn string_or_number(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// Maps the status words the CLIs use onto the panel's five states.
pub fn normalize_todo_status(raw: &str) -> String {
    let status = raw.trim().to_ascii_lowercase().replace('-', "_");
    match status.as_str() {
        "completed" | "complete" | "done" | "success" => "completed",
        "in_progress" | "inprogress" | "running" | "active" | "doing" => "in_progress",
        "skipped" | "skip" | "cancelled" | "canceled" | "aborted" => "skipped",
        "failed" | "fail" | "error" => "failed",
        _ => "pending",
    }
    .to_owned()
}

fn parse_todo_item(value: &Value, index: usize) -> Option<TodoItem> {
    if let Some(text) = value.as_str() {
        let content = text.trim();
        if content.is_empty() {
            return None;
        }
        return Some(TodoItem {
            id: format!("step-{index}"),
            content: content.to_owned(),
            // A bare string list has no status of its own: the first step is
            // the current one, as ZCode's plan parser treats it.
            status: if index == 0 { "in_progress".into() } else { "pending".into() },
            blocked_by: Vec::new(),
        });
    }
    let object = value.as_object()?;
    let content = first_string(
        value,
        &["content", "step", "title", "text", "subject", "activeForm", "active_form"],
    );
    if content.is_empty() {
        return None;
    }
    let status = normalize_todo_status(
        object.get("status").and_then(Value::as_str).unwrap_or("pending"),
    );
    let id = string_or_number(object.get("id"));
    let id = if id.is_empty() { format!("step-{index}") } else { id };
    let mut blocked_by = Vec::new();
    for key in ["blockedBy", "blocked_by"] {
        if let Some(list) = object.get(key).and_then(Value::as_array) {
            for entry in list {
                let id = string_or_number(Some(entry));
                if !id.is_empty() && !blocked_by.contains(&id) {
                    blocked_by.push(id);
                }
            }
        }
    }
    Some(TodoItem { id, content, status, blocked_by })
}

/// Replaces the list from a TodoWrite / update_plan / update_steps snapshot.
/// An empty snapshot clears the list.
fn apply_todo_snapshot(todos: &mut Vec<TodoItem>, list: &[Value]) -> bool {
    if list.is_empty() {
        if todos.is_empty() {
            return false;
        }
        todos.clear();
        return true;
    }
    let parsed: Vec<TodoItem> = list
        .iter()
        .enumerate()
        .filter_map(|(index, item)| parse_todo_item(item, index))
        .collect();
    if parsed.is_empty() {
        return false;
    }
    if *todos == parsed {
        return false;
    }
    *todos = parsed;
    true
}

fn todo_id_of(value: &Value) -> String {
    for key in ["taskId", "task_id", "id"] {
        let id = string_or_number(value.get(key));
        if !id.is_empty() {
            return id;
        }
    }
    String::new()
}

fn apply_task_create(todos: &mut Vec<TodoItem>, call_id: &str, input: &Value) -> bool {
    let subject = first_string(input, &["subject", "title", "content", "step"]);
    let description = first_string(input, &["description"]);
    let content = if !subject.is_empty() {
        subject
    } else if !description.is_empty() {
        description
    } else {
        return false;
    };
    let id = if call_id.trim().is_empty() {
        format!("task-{}", todos.len() + 1)
    } else {
        call_id.trim().to_owned()
    };
    if todos.iter().any(|todo| todo.id == id) {
        return false;
    }
    todos.push(TodoItem {
        id,
        content,
        status: "pending".into(),
        blocked_by: Vec::new(),
    });
    true
}

fn apply_task_update(todos: &mut Vec<TodoItem>, input: &Value) -> bool {
    let task_id = todo_id_of(input);
    if task_id.is_empty() {
        return false;
    }
    let Some(index) = todos.iter().position(|todo| todo.id == task_id) else {
        return false;
    };
    let raw_status = input.get("status").and_then(Value::as_str).unwrap_or("");
    if raw_status.trim().eq_ignore_ascii_case("deleted") {
        todos.remove(index);
        return true;
    }
    let mut changed = false;
    if !raw_status.trim().is_empty() {
        let status = normalize_todo_status(raw_status);
        if todos[index].status != status {
            todos[index].status = status;
            changed = true;
        }
    }
    let subject = first_string(input, &["subject", "title", "content"]);
    if !subject.is_empty() && todos[index].content != subject {
        todos[index].content = subject;
        changed = true;
    }
    let mut add_blocked = Vec::new();
    if let Some(list) = input.get("addBlockedBy").and_then(Value::as_array) {
        for entry in list {
            let id = string_or_number(Some(entry));
            if !id.is_empty() {
                add_blocked.push(id);
            }
        }
    }
    if !add_blocked.is_empty() {
        for id in add_blocked {
            if !todos[index].blocked_by.contains(&id) {
                todos[index].blocked_by.push(id);
                changed = true;
            }
        }
    }
    if let Some(list) = input.get("addBlocks").and_then(Value::as_array) {
        let blockers: Vec<String> = list
            .iter()
            .map(|entry| string_or_number(Some(entry)))
            .filter(|id| !id.is_empty())
            .collect();
        for blocker in blockers {
            if let Some(blocked) = todos.iter_mut().find(|todo| todo.id == blocker)
                && !blocked.blocked_by.contains(&task_id)
            {
                blocked.blocked_by.push(task_id.clone());
                changed = true;
            }
        }
    }
    changed
}

fn notify_changed(result: &mut Changed, todo: bool) {
    if todo {
        result.todos = true;
    }
}

/// Applies a tool call: plan snapshots and structured task updates change the
/// task list; an Agent/Task/spawn_agent call appends a subagent row.
pub fn on_tool_call(
    todos: &mut Vec<TodoItem>,
    subagents: &mut Vec<Subagent>,
    call_id: &str,
    name: &str,
    input: &str,
    now_ms: u64,
) -> Changed {
    let mut changed = Changed::default();
    let tool = compact(name);
    let node = compact(tail(name));
    let parsed: Option<Value> = serde_json::from_str::<Value>(input).ok().or_else(|| {
        // Some CLIs pass the input as a JSON string nested in a string.
        serde_json::from_str::<Value>(input.trim().trim_matches('"')).ok()
    });

    if tool == "taskcreate" || node == "taskcreate" {
        if let Some(value) = parsed.as_ref().filter(|value| value.is_object())
            && apply_task_create(todos, call_id, value)
        {
            changed.todos = true;
        }
        return changed;
    }
    if tool == "taskupdate" || node == "taskupdate" {
        if let Some(value) = parsed.as_ref().filter(|value| value.is_object())
            && apply_task_update(todos, value)
        {
            changed.todos = true;
        }
        return changed;
    }

    let snapshot_tool = tool == "todowrite"
        || tool == "updateplan"
        || tool == "updatesteps"
        || node == "todowrite"
        || node == "updateplan"
        || node == "updatesteps";
    if snapshot_tool {
        if let Some(value) = parsed.as_ref()
            && let Some(list) = todo_collection(value)
        {
            notify_changed(&mut changed, apply_todo_snapshot(todos, list));
        }
        return changed;
    }

    if is_subagent_tool(name) {
        let subagent = parse_subagent_input(call_id, name, input, parsed.as_ref(), now_ms, subagents.len());
        if let Some(subagent) = subagent {
            match subagents.iter_mut().find(|row| row.id == subagent.id) {
                Some(existing) => {
                    // A repeated call event (Codex item.started then updated)
                    // updates the same row instead of duplicating it.
                    let before = existing.clone();
                    if existing.description.is_empty() {
                        existing.description = subagent.description;
                    }
                    if existing.kind.is_empty() {
                        existing.kind = subagent.kind;
                    }
                    if existing.prompt.is_empty() {
                        existing.prompt = subagent.prompt;
                    }
                    if existing.agent_id.is_empty() {
                        existing.agent_id = subagent.agent_id;
                    }
                    existing.background |= subagent.background;
                    if *existing != before {
                        changed.subagents = true;
                    }
                }
                None => {
                    subagents.push(subagent);
                    changed.subagents = true;
                }
            }
        }
    }
    changed
}

/// Tool names that launch a subagent, across the supported CLIs.
pub fn is_subagent_tool(name: &str) -> bool {
    let full = compact(name);
    let node = compact(tail(name));
    if matches!(
        full.as_str(),
        "taskcreate" | "taskupdate" | "tasklist" | "taskget" | "taskoutput" | "taskstop" | "taskdelete"
    ) {
        return false;
    }
    matches!(
        node.as_str(),
        "agent" | "task" | "spawnagent" | "invokesubagent" | "subagent" | "launchagent" | "runsubagent"
    ) || matches!(full.as_str(), "spawnagent" | "invokesubagent" | "launchagent" | "runsubagent")
}

fn parse_subagent_input(
    call_id: &str,
    name: &str,
    raw_input: &str,
    parsed: Option<&Value>,
    now_ms: u64,
    index: usize,
) -> Option<Subagent> {
    let object = parsed.and_then(Value::as_object);
    let prompt = parsed
        .map(|value| first_string(value, &["prompt", "message", "instructions", "task", "description"]))
        .unwrap_or_default();
    let prompt = if prompt.is_empty() && parsed.is_none() {
        raw_input.trim().chars().take(4000).collect::<String>()
    } else {
        prompt
    };
    let kind = parsed
        .map(|value| {
            first_string(
                value,
                &[
                    "subagent_type",
                    "subagentType",
                    "agent_type",
                    "agentType",
                    "agent",
                    "type",
                    "role",
                    "nickname",
                    "name",
                ],
            )
        })
        .unwrap_or_default();
    let mut description = parsed
        .map(|value| {
            first_string(
                value,
                &["description", "summary", "task_name", "taskName", "title", "tool_summary", "toolSummary"],
            )
        })
        .unwrap_or_default();
    if description.is_empty() {
        description = prompt
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .chars()
            .take(100)
            .collect();
    }
    let mut agent_id = parsed
        .map(|value| {
            first_string(value, &["agent_id", "agentId", "thread_id", "threadId", "task_name"])
        })
        .unwrap_or_default();
    if agent_id.is_empty()
        && let Some(list) = object.and_then(|value| {
            value
                .get("receiverThreadIds")
                .or_else(|| value.get("receiver_thread_ids"))
                .and_then(Value::as_array)
        })
    {
        agent_id = list
            .iter()
            .filter_map(Value::as_str)
            .find(|id| !id.is_empty())
            .unwrap_or("")
            .to_owned();
    }
    let background = object.is_some_and(|value| {
        ["run_in_background", "runInBackground", "background"]
            .iter()
            .any(|key| value.get(*key).and_then(Value::as_bool) == Some(true))
    });
    let id = if call_id.trim().is_empty() {
        format!("sub-{index}-{now_ms}")
    } else {
        call_id.trim().to_owned()
    };
    let fallback_kind = if kind.is_empty() {
        let trimmed = name.trim();
        if trimmed.is_empty() { "subagent".to_owned() } else { trimmed.to_owned() }
    } else {
        kind
    };
    Some(Subagent {
        id,
        agent_id,
        kind: fallback_kind,
        description,
        prompt,
        status: "running".into(),
        result: String::new(),
        started_at: now_ms,
        duration_ms: 0,
        tokens: 0,
        output_tokens: 0,
        decode_ms: 0,
        live_estimated: false,
        tools: 0,
        background,
    })
}

/// Parses `Task #12 created successfully` or `{"task":{"id":"12"}}` from a
/// TaskCreate tool result.
fn parse_created_task_id(output: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<Value>(output) {
        let candidate = value
            .get("task")
            .and_then(|task| task.get("id"))
            .or_else(|| value.get("taskId"))
            .or_else(|| value.get("task_id"));
        let id = string_or_number(candidate);
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Some(id);
        }
    }
    let lower = output.to_ascii_lowercase();
    let at = lower.find("task #").or_else(|| lower.find("task#"))?;
    let rest = lower[at + "task".len()..].trim_start_matches(|c: char| c == ' ' || c == '#');
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { Some(digits) }
}

fn compact_result(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.chars().count() <= 600 {
        trimmed.to_owned()
    } else {
        let mut text: String = trimmed.chars().take(600).collect();
        text.push('…');
        text
    }
}

/// Applies a tool result: resolves a created task's real id, and settles the
/// subagent row for a finished launch call.
pub fn on_tool_result(
    todos: &mut Vec<TodoItem>,
    subagents: &mut Vec<Subagent>,
    call_id: &str,
    output: &str,
    status: &str,
) -> Changed {
    let mut changed = Changed::default();
    let is_error = status.eq_ignore_ascii_case("error") || status.eq_ignore_ascii_case("failed");
    if !call_id.is_empty() {
        if let Some(task_id) = parse_created_task_id(output)
            && !todos.iter().any(|todo| todo.id == task_id)
            && let Some(todo) = todos.iter_mut().find(|todo| todo.id == call_id)
            && todo.id != task_id
        {
            todo.id = task_id;
            changed.todos = true;
        }
        if let Some(subagent) = subagents
            .iter_mut()
            .find(|row| row.id == call_id || (!row.agent_id.is_empty() && row.agent_id == call_id))
        {
            let before = subagent.clone();
            if !is_error
                && let Some(agent_id) = parse_created_task_id(output)
                && subagent.agent_id.is_empty()
            {
                subagent.agent_id = agent_id;
            }
            if is_error {
                subagent.status = "error".into();
            } else if !subagent.background {
                subagent.status = "completed".into();
            }
            // A background launch's tool result only acknowledges the start;
            // task_notification settles it later, so keep its result empty.
            if !subagent.background && !output.trim().is_empty() {
                let result = compact_result(output);
                if !result.is_empty() && subagent.result != result {
                    subagent.result = result;
                }
            }
            if *subagent != before {
                changed.subagents = true;
            }
        }
    }
    changed
}

/// Data a CLI reports about a subagent outside the launch tool result (Claude
/// Code's `task_notification` system event, Codex's collab agent state).
#[derive(Clone, Debug, Default)]
pub struct SubagentUpdate {
    pub id: String,
    pub agent_id: String,
    pub status: String,
    pub summary: Option<String>,
    pub duration_ms: Option<u64>,
    pub tokens: Option<u64>,
    pub tools: Option<u64>,
    pub kind: Option<String>,
    pub description: Option<String>,
}

/// Applies a live subagent status update, matching by tool call id or runtime
/// agent id, and creating a row when the CLI started reporting a child this
/// panel never saw launch (a history page or resumed session).
pub fn on_subagent_update(
    subagents: &mut Vec<Subagent>,
    update: &SubagentUpdate,
    now_ms: u64,
) -> bool {
    let status = match update.status.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" | "success" | "idle" => "completed",
        "error" | "errored" | "failed" | "fail" | "interrupted" | "shutdown" | "stopped"
        | "declined" | "cancelled" | "canceled" | "aborted" => "error",
        _ => "running",
    };
    let position = subagents.iter().position(|row| {
        (!update.id.is_empty() && row.id == update.id)
            || (!update.agent_id.is_empty() && row.agent_id == update.agent_id)
    });
    let index = match position {
        Some(index) => {
            let row = &mut subagents[index];
            let before = row.clone();
            if !update.id.is_empty() && row.id.is_empty() {
                row.id = update.id.clone();
            }
            if !update.agent_id.is_empty() && row.agent_id.is_empty() {
                row.agent_id = update.agent_id.clone();
            }
            // A late progress/updated event must not flip a settled row back
            // to running, and an error stays an error when a stale completion
            // arrives after it.
            let keep_terminal = (status == "running" && row.status != "running")
                || (row.status == "error" && status == "completed");
            if !keep_terminal {
                row.status = status.to_owned();
            }
            if let Some(summary) = update.summary.as_ref().filter(|text| !text.trim().is_empty()) {
                row.result = compact_result(summary);
            }
            if let Some(duration) = update.duration_ms.filter(|value| *value > 0) {
                row.duration_ms = duration;
            }
            if let Some(tokens) = update.tokens.filter(|value| *value > 0) {
                row.tokens = tokens;
            }
            if let Some(tools) = update.tools.filter(|value| *value > 0) {
                row.tools = tools;
            }
            if let Some(kind) = update.kind.as_ref().filter(|text| !text.trim().is_empty())
                && (row.kind.is_empty() || row.kind == "subagent")
            {
                row.kind = kind.clone();
            }
            if let Some(description) = update.description.as_ref().filter(|text| !text.trim().is_empty())
                && row.description.is_empty()
            {
                row.description = description.clone();
            }
            *row != before
        }
        None => {
            let id = if !update.id.trim().is_empty() {
                update.id.clone()
            } else if !update.agent_id.trim().is_empty() {
                update.agent_id.clone()
            } else {
                format!("sub-unknown-{now_ms}")
            };
            subagents.push(Subagent {
                id,
                agent_id: update.agent_id.clone(),
                kind: update.kind.clone().unwrap_or_else(|| "subagent".into()),
                description: update.description.clone().unwrap_or_default(),
                prompt: String::new(),
                status: status.to_owned(),
                result: update.summary.clone().map(|text| compact_result(&text)).unwrap_or_default(),
                started_at: now_ms,
                duration_ms: update.duration_ms.unwrap_or(0),
                tokens: update.tokens.unwrap_or(0),
                output_tokens: 0,
                decode_ms: 0,
                live_estimated: false,
                tools: update.tools.unwrap_or(0),
                background: true,
            });
            true
        }
    };
    index
}

/// Rough token count of streamed subagent output, matching the page's own
/// estimator: CJK characters count as roughly one token each and other text
/// as about four characters per token.
pub fn estimate_output_tokens(text: &str) -> f64 {
    let mut cjk = 0u64;
    let mut other = 0u64;
    for ch in text.chars() {
        let code = ch as u32;
        if (0x2e80..=0x9fff).contains(&code)
            || (0xac00..=0xd7af).contains(&code)
            || (0xf900..=0xfaff).contains(&code)
            || (0xff00..=0xffef).contains(&code)
            || (0x20000..=0x2fa1f).contains(&code)
        {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    cjk as f64 + other as f64 / 4.0
}

/// Live token and decode-speed accounting for one running subagent, fed by
/// messages from the subagent's own stream (Claude Code's parented
/// `assistant`/`stream_event` records) so the panel can show its consumption
/// and speed before the CLI reports a final total.
///
/// Provider usage arrives only when a model step finishes; while a step
/// streams, its output is estimated from the streamed text and added to the
/// reported base. Generate time runs from the first delta of a stretch to the
/// last, and tool waits between stretches are excluded.
#[derive(Clone, Debug, Default)]
pub struct SubagentLive {
    /// Provider-reported usage of each finished model call, keyed by the
    /// assistant message id. Claude Code can emit the same API response more
    /// than once (one record per content block) with identical usage; keeping
    /// it by id replaces that call instead of summing the duplicates.
    calls: std::collections::HashMap<String, crate::parsers::Usage>,
    /// Reports that carried no message id cannot be matched; they accumulate.
    anonymous: crate::parsers::Usage,
    /// Estimated output tokens streamed since the last provider report.
    since_tokens: f64,
    /// Decode time banked over finished stretches, in ms.
    decode_ms: u64,
    /// The open output stretch's first and last delta timestamps.
    stretch_start: Option<u64>,
    stretch_last: u64,
    /// Largest total token count the CLI itself reported for this row.
    reported_tokens: u64,
}

impl SubagentLive {
    /// Records streamed output text of this subagent.
    pub fn note_output(&mut self, now_ms: u64, estimated_tokens: f64) {
        if self.stretch_start.is_none() {
            self.stretch_start = Some(now_ms);
        }
        self.stretch_last = now_ms;
        self.since_tokens += estimated_tokens;
    }

    /// Closes the open output stretch (a model step ended or a tool call
    /// started) and banks its elapsed decode time. Returns whether a stretch
    /// was open.
    pub fn pause(&mut self) -> bool {
        match self.stretch_start.take() {
            Some(start) => {
                self.decode_ms = self
                    .decode_ms
                    .saturating_add(self.stretch_last.saturating_sub(start));
                true
            }
            None => false,
        }
    }

    /// Applies one finished model call's usage report: the provider's counts
    /// replace the estimate for this step, and the decode stretch closes.
    /// Repeated reports for the same `message_id` replace that call rather than
    /// adding to it. Returns whether the provider totals changed.
    pub fn note_usage(&mut self, message_id: &str, usage: crate::parsers::Usage) -> bool {
        self.pause();
        self.since_tokens = 0.0;
        let before = self.provider_usage();
        if message_id.trim().is_empty() {
            add_usage(&mut self.anonymous, &usage);
        } else {
            self.calls.insert(message_id.to_owned(), usage);
        }
        self.provider_usage() != before
    }

    /// Provider-reported token counts over this subagent's finished model
    /// calls, summed across distinct API responses.
    pub fn provider_usage(&self) -> crate::parsers::Usage {
        let mut total = self.anonymous;
        for usage in self.calls.values() {
            add_usage(&mut total, usage);
        }
        total
    }

    /// Remembers a total token count the CLI itself reported for this row
    /// (Claude Code's `task_progress` / `task_notification` usage).
    pub fn report_tokens(&mut self, tokens: u64) -> bool {
        if tokens > self.reported_tokens {
            self.reported_tokens = tokens;
            true
        } else {
            false
        }
    }

    fn live_decode_ms(&self) -> u64 {
        let open = self
            .stretch_start
            .map(|start| self.stretch_last.saturating_sub(start))
            .unwrap_or(0);
        self.decode_ms.saturating_add(open)
    }

    /// Folds the live figures into a subagent row. The provider's counts are
    /// authoritative: a streamed estimate is only shown until the matching
    /// provider report arrives, then replaced (so an over-estimate is
    /// corrected instead of sticking). A CLI-reported total is never exceeded
    /// by a smaller local figure. Once the row has settled, any open estimate
    /// is discarded and the row is no longer marked as estimated.
    pub fn apply(&mut self, row: &mut Subagent) -> bool {
        if row.status != "running" {
            self.pause();
            self.since_tokens = 0.0;
        }
        let provider = self.provider_usage();
        let estimated = self.since_tokens.round() as u64;
        let live_total = provider
            .prompt
            .saturating_add(provider.output)
            .saturating_add(estimated);
        let total = live_total.max(self.reported_tokens);
        let output = provider.output.saturating_add(estimated);
        // Provider reports are authoritative and may correct an earlier
        // estimate. Without any provider or CLI report, an existing row's
        // persisted counts must not shrink just because this live entry only
        // knows a fresh estimate.
        let has_provider = !self.calls.is_empty()
            || self.anonymous.input > 0
            || self.anonymous.output > 0
            || self.anonymous.cache_read > 0
            || self.anonymous.cache_write > 0
            || self.anonymous.reasoning > 0
            || self.anonymous.prompt > 0;
        let authoritative = has_provider || self.reported_tokens > 0;
        let decode = self.live_decode_ms();
        let tokens = if authoritative { total } else { row.tokens.max(total) };
        let output_tokens = if authoritative { output } else { row.output_tokens.max(output) };
        let decode_ms = row.decode_ms.max(decode);
        let live_estimated = row.status == "running" && self.since_tokens > 0.0;
        let changed = row.tokens != tokens
            || row.output_tokens != output_tokens
            || row.decode_ms != decode_ms
            || row.live_estimated != live_estimated;
        row.tokens = tokens;
        row.output_tokens = output_tokens;
        row.decode_ms = decode_ms;
        row.live_estimated = live_estimated;
        changed
    }
}

/// Adds one call's spend fields into a running subagent total. Context and
/// window describe one request's occupancy, not a spend, so they are left out.
fn add_usage(total: &mut crate::parsers::Usage, usage: &crate::parsers::Usage) {
    total.input = total.input.saturating_add(usage.input);
    total.output = total.output.saturating_add(usage.output);
    total.cache_read = total.cache_read.saturating_add(usage.cache_read);
    total.cache_write = total.cache_write.saturating_add(usage.cache_write);
    total.reasoning = total.reasoning.saturating_add(usage.reasoning);
    total.prompt = total.prompt.saturating_add(usage.prompt);
}

/// At the end of a one-shot CLI turn no subagent is still running in this
/// process: any row a CLI never settled is closed so the panel does not spin
/// for the rest of the session.
pub fn settle_running_subagents(subagents: &mut [Subagent], failed: bool) -> bool {
    let mut changed = false;
    for row in subagents.iter_mut() {
        if row.status == "running" {
            row.status = if failed { "error".into() } else { "completed".into() };
            row.live_estimated = false;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(todos: &mut Vec<TodoItem>, subagents: &mut Vec<Subagent>, id: &str, name: &str, input: &str) -> Changed {
        on_tool_call(todos, subagents, id, name, input, 1000)
    }

    #[test]
    fn todowrite_snapshots_replace_the_list_and_empty_clears_it() {
        let mut todos = Vec::new();
        let mut subs = Vec::new();
        let changed = call(
            &mut todos,
            &mut subs,
            "c1",
            "TodoWrite",
            r#"{"todos":[{"id":"1","content":"Read code","status":"in_progress"},{"content":"Write tests","status":"pending"}]}"#,
        );
        assert!(changed.todos);
        assert_eq!(todos.len(), 2);
        assert_eq!(todos[0].content, "Read code");
        assert_eq!(todos[0].status, "in_progress");
        assert_eq!(todos[1].id, "step-1");

        call(
            &mut todos,
            &mut subs,
            "c2",
            "todo_write",
            r#"{"todos":[{"content":"Read code","status":"completed"},{"content":"Write tests","status":"in_progress"}]}"#,
        );
        assert_eq!(todos[0].status, "completed");
        assert_eq!(todos[1].status, "in_progress");

        call(&mut todos, &mut subs, "c3", "TodoWrite", r#"{"todos":[]}"#);
        assert!(todos.is_empty());
    }

    #[test]
    fn update_plan_and_update_steps_are_read() {
        let mut todos = Vec::new();
        let mut subs = Vec::new();
        call(
            &mut todos,
            &mut subs,
            "p1",
            "update_plan",
            r#"{"plan":[{"step":"Inspect","status":"completed"},{"step":"Fix","status":"in_progress"}]}"#,
        );
        assert_eq!(todos.len(), 2);
        assert_eq!(todos[0].content, "Inspect");
        assert_eq!(todos[1].content, "Fix");
        assert_eq!(todos[1].status, "in_progress");

        call(
            &mut todos,
            &mut subs,
            "p2",
            "update_steps",
            r#"{"steps":["First","Second"]}"#,
        );
        assert_eq!(todos.len(), 2);
        assert_eq!(todos[0].status, "in_progress");
        assert_eq!(todos[1].status, "pending");
    }

    #[test]
    fn task_create_result_resolves_the_real_id_and_task_update_changes_it() {
        let mut todos = Vec::new();
        let mut subs = Vec::new();
        call(
            &mut todos,
            &mut subs,
            "tu_1",
            "TaskCreate",
            r#"{"subject":"Build widget","description":"make it"}"#,
        );
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].id, "tu_1");
        on_tool_result(&mut todos, &mut subs, "tu_1", r#"{"task":{"id":"7"}}"#, "completed");
        assert_eq!(todos[0].id, "7");

        call(
            &mut todos,
            &mut subs,
            "tu_2",
            "TaskUpdate",
            r#"{"taskId":"7","status":"in_progress"}"#,
        );
        assert_eq!(todos[0].status, "in_progress");
        call(
            &mut todos,
            &mut subs,
            "tu_3",
            "TaskUpdate",
            r#"{"taskId":"7","status":"deleted"}"#,
        );
        assert!(todos.is_empty());
    }

    #[test]
    fn task_create_result_also_parses_prose_ids() {
        assert_eq!(parse_created_task_id("Task #12 created successfully").as_deref(), Some("12"));
        assert_eq!(parse_created_task_id("Created task #3.").as_deref(), Some("3"));
        assert_eq!(parse_created_task_id("no id here"), None);
    }

    #[test]
    fn a_task_tool_call_launches_a_subagent_row_and_its_result_completes_it() {
        let mut todos = Vec::new();
        let mut subs = Vec::new();
        let changed = call(
            &mut todos,
            &mut subs,
            "toolu_agent",
            "Agent",
            r#"{"description":"Explore tests","prompt":"Find the tests","subagent_type":"Explore"}"#,
        );
        assert!(changed.subagents);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].id, "toolu_agent");
        assert_eq!(subs[0].kind, "Explore");
        assert_eq!(subs[0].description, "Explore tests");
        assert_eq!(subs[0].prompt, "Find the tests");
        assert_eq!(subs[0].status, "running");

        on_tool_result(&mut todos, &mut subs, "toolu_agent", "done: found 12 tests", "completed");
        assert_eq!(subs[0].status, "completed");
        assert!(subs[0].result.contains("found 12 tests"));

        call(
            &mut todos,
            &mut subs,
            "toolu_fail",
            "Task",
            r#"{"description":"Bad task","prompt":"Run","subagent_type":"general"}"#,
        );
        on_tool_result(&mut todos, &mut subs, "toolu_fail", "boom", "error");
        assert_eq!(subs[1].status, "error");
    }

    #[test]
    fn background_agents_wait_for_a_task_notification() {
        let mut todos = Vec::new();
        let mut subs = Vec::new();
        call(
            &mut todos,
            &mut subs,
            "tu_bg",
            "Agent",
            r#"{"description":"Background","prompt":"Work","subagent_type":"Explore","run_in_background":true}"#,
        );
        on_tool_result(&mut todos, &mut subs, "tu_bg", "Agent launched", "completed");
        assert_eq!(subs[0].status, "running");
        assert!(subs[0].background);

        let changed = on_subagent_update(
            &mut subs,
            &SubagentUpdate {
                id: "tu_bg".into(),
                status: "completed".into(),
                summary: Some("all done".into()),
                duration_ms: Some(1500),
                tokens: Some(400),
                tools: Some(3),
                ..SubagentUpdate::default()
            },
            2000,
        );
        assert!(changed);
        assert_eq!(subs[0].status, "completed");
        assert_eq!(subs[0].duration_ms, 1500);
        assert_eq!(subs[0].tokens, 400);
        assert_eq!(subs[0].result, "all done");
    }

    #[test]
    fn codex_spawn_and_activity_link_by_agent_id() {
        let mut todos = Vec::new();
        let mut subs = Vec::new();
        call(
            &mut todos,
            &mut subs,
            "spawn-1",
            "spawn_agent",
            r#"{"prompt":"Inspect renderer","agent_id":"child-a"}"#,
        );
        assert_eq!(subs[0].agent_id, "child-a");
        on_subagent_update(
            &mut subs,
            &SubagentUpdate {
                agent_id: "child-a".into(),
                status: "completed".into(),
                summary: Some("ok".into()),
                ..SubagentUpdate::default()
            },
            2000,
        );
        assert_eq!(subs[0].status, "completed");

        let created = on_subagent_update(
            &mut subs,
            &SubagentUpdate {
                id: "activity-2".into(),
                agent_id: "child-b".into(),
                status: "running".into(),
                description: Some("Other".into()),
                ..SubagentUpdate::default()
            },
            3000,
        );
        assert!(created);
        assert_eq!(subs.len(), 2);
    }

    #[test]
    fn live_subagent_tracks_streamed_tokens_and_decode_speed() {
        assert_eq!(estimate_output_tokens("hello"), 1.25);
        assert_eq!(estimate_output_tokens("你好世界"), 4.0);
        let mut live = SubagentLive::default();
        let mut row = Subagent {
            id: "s1".into(),
            status: "running".into(),
            ..Subagent::default()
        };
        live.note_output(1_000, 4.0);
        live.note_output(1_600, 6.0);
        assert!(live.apply(&mut row));
        assert_eq!(row.tokens, 10);
        assert_eq!(row.output_tokens, 10);
        assert_eq!(row.decode_ms, 600);
        assert!(row.live_estimated);

        // A CLI-reported total never makes the figure go backwards.
        assert!(live.report_tokens(50));
        assert!(!live.report_tokens(40));
        assert!(live.apply(&mut row));
        assert_eq!(row.tokens, 50);

        // A finished model call replaces this step's estimate with its counts.
        live.note_usage(
            "msg_1",
            crate::parsers::Usage {
                prompt: 100,
                output: 20,
                ..Default::default()
            },
        );
        assert!(live.apply(&mut row));
        assert_eq!(row.tokens, 120);
        assert_eq!(row.output_tokens, 20);
        assert_eq!(row.decode_ms, 600);
        assert!(!row.live_estimated);

        // The next stretch's time opens at its first delta and closes on pause,
        // while the reported counts stay the base.
        live.note_output(3_000, 5.0);
        live.note_output(4_000, 5.0);
        assert!(live.apply(&mut row));
        assert_eq!(row.output_tokens, 30);
        assert_eq!(row.decode_ms, 1_600);
        assert!(row.live_estimated);
        assert!(live.pause());
        assert!(!live.pause());
        live.apply(&mut row);
        assert_eq!(row.decode_ms, 1_600);

        // A settled row keeps the CLI's larger token total.
        row.status = "completed".into();
        live.report_tokens(900);
        live.note_output(5_000, 5.0);
        assert!(live.apply(&mut row));
        assert_eq!(row.tokens, 900);
        assert!(!row.live_estimated, "a settled row drops the live estimate flag");
    }

    #[test]
    fn live_subagent_keeps_existing_row_tokens_until_a_provider_report_arrives() {
        let mut live = SubagentLive::default();
        let mut row = Subagent {
            id: "s1".into(),
            status: "running".into(),
            tokens: 500,
            output_tokens: 120,
            ..Subagent::default()
        };
        // Only a streamed estimate so far: the row's existing counts must not
        // be replaced with that smaller local figure.
        live.note_output(1_000, 10.0);
        assert!(live.apply(&mut row));
        assert_eq!(row.tokens, 500);
        assert_eq!(row.output_tokens, 120);
        assert!(row.live_estimated);

        // A real provider report is authoritative and corrects the row.
        assert!(live.note_usage(
            "msg_1",
            crate::parsers::Usage {
                prompt: 100,
                output: 20,
                ..Default::default()
            }
        ));
        assert!(live.apply(&mut row));
        assert_eq!(row.tokens, 120);
        assert_eq!(row.output_tokens, 20);
        assert!(!row.live_estimated);
    }

    #[test]
    fn live_subagent_corrects_estimates_and_dedupes_one_response() {
        let mut live = SubagentLive::default();
        let mut row = Subagent {
            id: "s1".into(),
            status: "running".into(),
            ..Subagent::default()
        };
        live.note_output(1_000, 10.0);
        live.apply(&mut row);
        assert_eq!(row.output_tokens, 10);
        assert!(row.live_estimated);
        // The provider's count for the step is smaller than the rough estimate:
        // the displayed figure is corrected to the provider's count rather than
        // sticking at the estimate.
        let first = crate::parsers::Usage {
            input: 7,
            cache_read: 90,
            prompt: 97,
            output: 3,
            ..Default::default()
        };
        assert!(live.note_usage("msg_1", first));
        live.apply(&mut row);
        assert_eq!(row.tokens, 100);
        assert_eq!(row.output_tokens, 3);
        assert!(!row.live_estimated);

        // Claude Code can repeat the same API response once per content block:
        // an identical report for the same message id is ignored.
        assert!(!live.note_usage("msg_1", first));
        live.apply(&mut row);
        assert_eq!(row.tokens, 100);

        // A later report for the same response replaces its contribution.
        let updated = crate::parsers::Usage { output: 10, ..first };
        assert!(live.note_usage("msg_1", updated));
        live.apply(&mut row);
        assert_eq!(row.tokens, 107);
        assert_eq!(row.output_tokens, 10);

        // A different response adds to it.
        assert!(live.note_usage(
            "msg_2",
            crate::parsers::Usage {
                input: 5,
                prompt: 5,
                output: 2,
                ..Default::default()
            }
        ));
        live.apply(&mut row);
        assert_eq!(row.tokens, 114);
        assert_eq!(row.output_tokens, 12);
        let provider = live.provider_usage();
        assert_eq!(provider.prompt, 102);
        assert_eq!(provider.input, 12);
        assert_eq!(provider.cache_read, 90);
        assert_eq!(provider.output, 12);
    }

    #[test]
    fn settling_closes_lingering_background_rows() {
        let mut subs = vec![Subagent {
            id: "a".into(),
            status: "running".into(),
            ..Subagent::default()
        }];
        assert!(settle_running_subagents(&mut subs, false));
        assert_eq!(subs[0].status, "completed");
        assert!(!settle_running_subagents(&mut subs, false));
    }

    #[test]
    fn todo_tool_names_do_not_masquerade_as_subagents() {
        assert!(!is_subagent_tool("TaskCreate"));
        assert!(!is_subagent_tool("TaskUpdate"));
        assert!(is_subagent_tool("Agent"));
        assert!(is_subagent_tool("Task"));
        assert!(is_subagent_tool("collaboration.spawn_agent"));
        assert!(is_subagent_tool("spawn_agent"));
        assert!(!is_subagent_tool("TodoWrite"));
    }
}
