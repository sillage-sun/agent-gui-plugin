/**
 * Process-activity model derived from dsh's `ui-chat` conversation nodes
 * (`process-activity.ts`, `step-process.ts`, `reasoning-text.ts`).
 *
 * Pure module: no DOM and no mutable state. It answers three questions for one
 * process group: which activity categories its calls belong to, how those
 * categories rank, and which localized title or live detail names the group.
 *
 * The tool-name classification follows dsh's rules first and then folds in the
 * aliases other agent CLIs use (Claude Code's capitalized names, Codex's
 * `exec_command`/`apply_patch`, OpenCode's `webfetch`, …), so the panel renders
 * every supported agent through one vocabulary.
 */

/** dsh's category vocabulary, in the order the reference implementation uses. */
export const ACTIVITY_KINDS = [
  "read",
  "readImage",
  "search",
  "write",
  "edit",
  "commands",
  "code",
  "webSearch",
  "webFetch",
  "subagents",
  "plan",
  "questions",
  "tools",
];

/** dsh's live-detail key priority (`process-activity.ts`). */
const LIVE_TOOL_DETAIL_KEYS = [
  "title",
  "description",
  "objective",
  "task",
  "task_name",
  "name",
  "question",
  "questions",
  "prompt",
  "message",
  "command",
  "cmd",
  "queries",
  "query",
  "pattern",
  "url",
  "uri",
  "file_path",
  "path",
  "target",
  "action",
  "status",
];

const LIVE_TOOL_DETAIL_MAX_CHARS = 160;
const LIVE_TOOL_DETAIL_SEGMENTER =
  typeof Intl !== "undefined" && typeof Intl.Segmenter === "function"
    ? new Intl.Segmenter(undefined, { granularity: "grapheme" })
    : null;

/**
 * One tool name's process activity.
 * @param {string} name - wire tool name from the agent CLI.
 * @returns {string} one of {@link ACTIVITY_KINDS}.
 */
export function toolActivity(name) {
  const raw = String(name || "").trim();
  const n = raw.toLowerCase();
  // dsh's exact names first.
  if (n === "read") return "read";
  if (n === "read_image") return "readImage";
  if (n === "grep" || n === "glob" || n.endsWith("_inspect")) return "search";
  if (n === "write") return "write";
  if (n === "edit" || n === "apply_patch") return "edit";
  if (["bash", "pwsh", "exec_command", "write_stdin"].includes(n) || n.startsWith("terminal_")) {
    return "commands";
  }
  if (n === "run_code" || n === "cua_run_code") return "code";
  if (n === "web_search") return "webSearch";
  if (n === "web_fetch") return "webFetch";
  if (n === "subagent" || n.startsWith("subagent_")) return "subagents";
  if (["todo_write", "create_goal", "update_goal", "get_goal"].includes(n)) return "plan";
  if (n === "ask_user_question" || n === "request_user_input") return "questions";

  // Cross-CLI aliases (Claude Code, CodeBuddy, Codex, OpenCode, Pi, ZCode).
  if (n === "view_image" || n === "readimage") return "readImage";
  if (["read_file", "view_file", "view", "cat", "open_file", "file_read", "notebookread", "ls", "list_dir"].includes(n)) return "read";
  if (["search", "find", "find_files", "file_search", "ripgrep", "rg", "codebase_search"].includes(n)) {
    return "search";
  }
  if (["write_file", "create_file", "save_file", "file_write"].includes(n)) return "write";
  if (["multiedit", "multi_edit", "str_replace", "str_replace_editor", "edit_file", "replace_in_file", "patch", "notebookedit"].includes(n)) {
    return "edit";
  }
  if (["shell", "exec", "command", "cmd", "powershell", "shell_command", "run_command", "bash_command"].includes(n)) {
    return "commands";
  }
  if (["websearch", "search_web", "web_search_query"].includes(n)) return "webSearch";
  if (["webfetch", "fetch", "fetch_url", "http_get", "browser_fetch"].includes(n)) return "webFetch";
  if (["task", "agent", "spawn_agent", "send_message", "wait_agent", "list_agents", "task_output", "collab_agent"].includes(n)) {
    return "subagents";
  }
  if (["todowrite", "todo_list", "update_plan", "plan", "write_todo", "set_todos"].includes(n)) return "plan";
  if (["ask_question", "ask_user", "user_input"].includes(n)) return "questions";
  return "tools";
}

/**
 * The icon/activity family of one tool call, matching dsh's group icon table.
 * @param {string} name - wire tool name.
 * @returns {string} one of {@link ACTIVITY_KINDS}.
 */
export function toolIconActivity(name) {
  return toolActivity(name);
}

/**
 * Prepare raw reasoning for display by dropping a leading signature envelope,
 * exactly as dsh's `reasoningText` does.
 * @param {string} text - original reasoning text.
 * @returns {string} display-ready reasoning text.
 */
export function reasoningText(text) {
  const raw = String(text ?? "");
  if (raw[0] !== "<") return raw;
  const opening = "<signature>";
  if (opening.startsWith(raw)) return "";
  if (!raw.startsWith(opening)) return raw;
  const closing = "</signature>";
  const end = raw.indexOf(closing, opening.length);
  if (end === -1) return "";
  let start = end + closing.length;
  while (start < raw.length) {
    if (raw[start] === "\n") start += 1;
    else if (raw[start] === "\r" && raw[start + 1] === "\n") start += 2;
    else break;
  }
  return raw.slice(start);
}

/**
 * Normalize one live-detail string: collapse whitespace and bound it to 160
 * graphemes (trailing ellipsis included in the budget), like dsh.
 * @param {string} value - candidate detail.
 * @returns {{ text: string, truncated: boolean }} bounded detail.
 */
export function normalizeLiveText(value) {
  const normalized = String(value ?? "").replace(/\s+/g, " ").trim();
  if (normalized.length <= LIVE_TOOL_DETAIL_MAX_CHARS) {
    return { text: normalized, truncated: false };
  }
  if (LIVE_TOOL_DETAIL_SEGMENTER) {
    const chars = [];
    for (const { segment } of LIVE_TOOL_DETAIL_SEGMENTER.segment(normalized)) {
      if (chars.length === LIVE_TOOL_DETAIL_MAX_CHARS) {
        return {
          text: `${chars.slice(0, LIVE_TOOL_DETAIL_MAX_CHARS - 1).join("").trimEnd()}…`,
          truncated: true,
        };
      }
      chars.push(segment);
    }
  }
  const chars = Array.from(normalized);
  if (chars.length <= LIVE_TOOL_DETAIL_MAX_CHARS) {
    return { text: normalized, truncated: false };
  }
  return {
    text: `${chars.slice(0, LIVE_TOOL_DETAIL_MAX_CHARS - 1).join("").trimEnd()}…`,
    truncated: true,
  };
}

function normalizeLiveDetailValue(value) {
  if (typeof value === "string") return normalizeLiveText(value).text;
  if (Array.isArray(value) && value.every((item) => typeof item === "string")) {
    return normalizeLiveText(value.join(", ")).text;
  }
  return "";
}

function questionDetail(value) {
  if (!Array.isArray(value)) return "";
  for (const item of value) {
    if (item === null || typeof item !== "object") continue;
    const detail = normalizeLiveDetailValue(item.question);
    if (detail !== "") return detail;
  }
  return "";
}

/**
 * Parse a tool's raw argument string into an object, or null when it is not a
 * JSON object (mid-stream or a rejected call kept verbatim).
 * @param {string} raw - `tool.input`.
 * @returns {Record<string, unknown> | null} parsed arguments.
 */
export function parseToolArgs(raw) {
  if (typeof raw !== "string" || raw.trim() === "") return null;
  try {
    const value = JSON.parse(raw);
    return typeof value === "object" && value !== null && !Array.isArray(value) ? value : null;
  } catch {
    return null;
  }
}

/**
 * One-line live detail for a running tool: the first populated key from dsh's
 * priority list, bounded and whitespace-normalized. Falls back to the raw
 * argument text (or the tool name) when no key carries text.
 * @param {{ name?: string, input?: string }} tool - running call.
 * @returns {string} live detail, possibly empty.
 */
export function liveToolDetail(tool) {
  const args = parseToolArgs(tool?.input);
  if (args) {
    for (const key of LIVE_TOOL_DETAIL_KEYS) {
      if (!Object.prototype.hasOwnProperty.call(args, key)) continue;
      const value = args[key];
      const detail = key === "questions"
        ? questionDetail(value) || normalizeLiveDetailValue(value)
        : normalizeLiveDetailValue(value) || normalizeLiveDetailValue(value?.question);
      if (detail !== "") return detail;
    }
    // Complete JSON arguments with no usable detail fall back to the tool name,
    // as dsh does once the argument view is closed (never to raw JSON braces).
    return normalizeLiveText(tool?.name || "").text;
  }
  const raw = String(tool?.input || "").replace(/\s+/g, " ").trim();
  if (raw !== "" && raw !== "{}") return normalizeLiveText(raw).text;
  return normalizeLiveText(tool?.name || "").text;
}

/**
 * The latest paragraph's first line from a reasoning text, used when a group
 * has no running tool but its model is still thinking (dsh `process-activity`).
 * @param {string} text - raw reasoning.
 * @returns {string} normalized detail, possibly empty.
 */
export function liveReasoningDetail(text) {
  const source = reasoningText(text);
  if (!source) return "";
  // Most reasoning is one paragraph: skip splitting the whole text (and
  // allocating a paragraph array) on every streaming delta.
  const separator = /\r?\n[\t ]*\r?\n/;
  if (!separator.test(source)) {
    return normalizeLiveText(source.replaceAll("**", "")).text;
  }
  const paragraphs = source.split(separator);
  for (let index = paragraphs.length - 1; index >= 0; index -= 1) {
    const detail = normalizeLiveText(paragraphs[index].replaceAll("**", "")).text;
    if (detail !== "") return detail;
  }
  return "";
}

/**
 * Collapsed reasoning preview, following dsh's two regimes:
 * - running: the first line of the latest paragraph that has already ended;
 *   an unfinished single line has no preview.
 * - settled: the first line of the whole reasoning text.
 * Double-asterisk markers are dropped.
 * @param {string} text - raw or display-ready reasoning text.
 * @param {boolean} running - whether this reasoning block is still streaming.
 * @returns {string} one-line preview, possibly empty.
 */
export function reasoningPreview(text, running) {
  const source = reasoningText(text);
  let summary = "";
  if (running) {
    // An unfinished single line has no preview; skip the paragraph scan.
    if (source.indexOf("\n") === -1) return "";
    const separator = /\r?\n(?:[\t ]*\r?\n)+/g;
    let paragraphStart = 0;
    while (true) {
      const next = separator.exec(source);
      const paragraphEnd = next === null
        ? source.length
        : next.index + next[0].indexOf("\n");
      const newline = source.indexOf("\n", paragraphStart);
      if (newline !== -1 && newline <= paragraphEnd) {
        const candidate = source.slice(paragraphStart, newline).trim();
        if (candidate !== "") summary = candidate;
      }
      if (next === null) break;
      paragraphStart = next.index + next[0].length;
    }
  } else {
    const newline = source.indexOf("\n");
    summary = (newline === -1 ? source : source.slice(0, newline)).trim();
  }
  return summary.replaceAll("**", "");
}

/**
 * Summarize the activity of one process group. Calls are deduplicated by
 * `callId`; categories rank by descending count with ties kept in first-seen
 * order. Also reports the latest running tool (by `startedAt`, then order) and
 * its live detail, or a reasoning detail when no tool is running.
 * @param {readonly object[]} tools - tool calls in this group.
 * @param {{ reasoningTexts?: readonly string[], streaming?: boolean }} [options]
 * @returns {{ counts: { kind: string, count: number }[], running: string | undefined,
 *   runningDetail: string, preparing: boolean, total: number }}
 */
export function processActivity(tools, options = {}) {
  const counts = new Map();
  const seen = new Set();
  let running;
  let runningDetail = "";
  let runningTime = -Infinity;
  let preparing = false;
  let order = 0;

  for (const tool of tools || []) {
    order += 1;
    const callId = tool?.id ? String(tool.id) : "";
    if (callId !== "") {
      if (seen.has(callId)) continue;
      seen.add(callId);
    }
    if (!tool || typeof tool !== "object") continue;
    const kind = toolActivity(tool.name);
    counts.set(kind, (counts.get(kind) || 0) + 1);
    if (tool.status === "running") {
      const started = Number.isFinite(tool.startedAt) ? tool.startedAt : order;
      if (running === undefined || started >= runningTime) {
        running = kind;
        runningTime = started;
        runningDetail = liveToolDetail(tool);
        preparing = Boolean(tool.name) && !String(tool.input || "").trim();
      }
    }
  }

  const reasoningTexts = options.reasoningTexts || [];
  if (running === undefined) {
    for (let index = reasoningTexts.length - 1; index >= 0; index -= 1) {
      const detail = liveReasoningDetail(reasoningTexts[index]);
      if (detail !== "") {
        runningDetail = detail;
        break;
      }
    }
  }

  const ranked = [...counts]
    .map(([kind, count]) => ({ kind, count }))
    .sort((left, right) => right.count - left.count);
  return {
    counts: ranked,
    running,
    runningDetail,
    preparing,
    total: ranked.reduce((sum, item) => sum + item.count, 0),
  };
}

/** Close label for one activity category. */
function doneLabel(kind, t) {
  return t(`proc.done.${kind}`);
}

/** Running label for one activity category. */
function runningLabel(kind, t) {
  return t(`proc.running.${kind}`);
}

/** Preparation label for one activity category. */
function prepareLabel(kind, t) {
  return t(`proc.prepare.${kind}`);
}

/**
 * Compose a closed group's title from its top three ranked categories, using
 * dsh's joining rules (no counts): one label alone, two joined with "and"
 * (dropping a shared leading prefix such as Chinese 已), three comma-joined,
 * and a trailing "etc." beyond three.
 * @param {{ counts: { kind: string, count: number }[] }} summary - activity summary.
 * @param {function(string, object=): string} t - translator.
 * @returns {string} localized title.
 */
export function processTitle(summary, t) {
  const labels = (summary?.counts || []).slice(0, 3).map(({ kind }) => doneLabel(kind, t));
  const first = labels[0];
  if (first === undefined) return doneLabel("thinking", t);
  const continuation = (label) => label.charAt(0).toLowerCase() + label.slice(1);
  const second = labels[1];
  if (second === undefined) return first;
  if (labels.length === 2) {
    const prefix = t("proc.sharedPrefix");
    const shared = prefix !== "" && first.startsWith(prefix) && second.startsWith(prefix);
    return t("proc.joinTwo", {
      first,
      second: continuation(shared ? second.slice(prefix.length) : second),
    });
  }
  const title = [first, ...labels.slice(1).map(continuation)].join(t("proc.comma"));
  return (summary?.counts?.length || 0) > 3 ? t("proc.more", { title }) : title;
}

/**
 * Title an open group while no tool runs: the analysis label before any
 * counted work, then the completed-work title followed by the next-step phrase.
 * @param {{ counts: { kind: string, count: number }[] }} summary - activity summary.
 * @param {function(string, object=): string} t - translator.
 * @returns {string} localized title.
 */
export function thinkingTitle(summary, t) {
  const first = summary?.counts?.[0];
  if (first === undefined || first.kind === "context") return t("proc.thinking");
  return t("proc.thinkingNext", { title: processTitle(summary, t) });
}

/**
 * Resolve a process group's header: closed groups use the ranked category
 * title; open groups name the live category (or the preparing/thinking label)
 * and, when the presentation policy allows it, append the live detail.
 * @param {{ counts: object[], running?: string, runningDetail?: string, preparing?: boolean }} summary
 * @param {function(string, object=): string} t - translator.
 * @param {{ closed?: boolean, liveProcessDetail?: boolean }} [options]
 * @returns {{ label: string, detail: string, activity: string, title: string }}
 */
export function groupHeader(summary, t, options = {}) {
  const closed = options.closed === true;
  const liveProcessDetail = options.liveProcessDetail !== false;
  if (closed) {
    const activity = summary?.counts?.[0]?.kind || "thinking";
    const label = processTitle(summary, t);
    return { label, detail: "", activity, title: label };
  }
  let label;
  let activity;
  if (summary?.preparing) {
    activity = summary.running && summary.running !== "tools" ? summary.running : "tools";
    label = prepareLabel(activity, t);
  } else if (summary?.running) {
    activity = summary.running;
    label = runningLabel(activity, t);
  } else {
    activity = "thinking";
    label = thinkingTitle(summary, t);
  }
  const rawDetail = summary?.preparing ? "" : String(summary?.runningDetail || "");
  const detail = liveProcessDetail ? rawDetail : "";
  const separator = t("proc.separator");
  return { label, detail, activity, title: detail === "" ? label : `${label}${separator}${detail}` };
}

/**
 * Presentation policy table, ported from dsh's `presentation-policy.ts` with
 * one plugin extension (`runningGroupsOpen`): Standard keeps a running group
 * folded to its live header (dsh's grouped-running view), while Detailed opens
 * the running group's rows so an in-flight group exposes its reasoning and
 * tool cards.
 */
const POLICIES = {
  compact: {
    mode: "compact",
    foldCompletedTurns: true,
    stepGrouping: "collapsed",
    liveProcessDetail: false,
    settledReasoningPreview: false,
    programCallsOpen: false,
    runningGroupsOpen: false,
  },
  standard: {
    mode: "standard",
    foldCompletedTurns: true,
    stepGrouping: "collapsed",
    liveProcessDetail: true,
    settledReasoningPreview: true,
    programCallsOpen: false,
    runningGroupsOpen: false,
  },
  detailed: {
    mode: "detailed",
    foldCompletedTurns: true,
    stepGrouping: "history",
    liveProcessDetail: true,
    settledReasoningPreview: true,
    programCallsOpen: false,
    runningGroupsOpen: true,
  },
  verbose: {
    mode: "verbose",
    foldCompletedTurns: false,
    stepGrouping: "none",
    liveProcessDetail: false,
    settledReasoningPreview: true,
    programCallsOpen: true,
    runningGroupsOpen: true,
  },
};

/**
 * Resolve the presentation policy for one work-details mode.
 * @param {string} [mode] - compact, standard, detailed or verbose.
 * @returns {Readonly<object>} the policy object.
 */
export function presentationPolicyFor(mode = "standard") {
  return POLICIES[mode] || POLICIES.standard;
}
