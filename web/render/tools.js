/**
 * Tool-call presentation models, ported and adapted from dsh's
 * `ui-tool` card models (`tool-call-model.ts`, `terminal-card-model.ts`,
 * `diff-card-model.ts`, `read-card-model.ts`, `search-card-model.ts`,
 * `web-card-model.ts`).
 *
 * The reference implementation derives its cards from structured tool result
 * metadata. The plugin receives the raw wire arguments and result text from
 * every supported CLI, so each derivation below validates what it can and
 * falls back to the generic IN/OUT card whenever the payload is malformed,
 * still running, or shape-unrecognized.
 *
 * Pure module: no DOM.
 */

import { toolActivity } from "./activity.js";

/** dsh's chat card row limits. */
export const DIFF_MAX_LINES = 9;
export const READ_MAX_LINES = 8;
export const SEARCH_MAX_LINES = 8;
export const TERMINAL_MAX_LINES = 12;

/** Known tool name -> row variant (dsh `TOOL_VARIANTS` plus CLI aliases). */
const TOOL_VARIANTS = {
  bash: "bash",
  pwsh: "bash",
  shell: "bash",
  exec: "bash",
  exec_command: "bash",
  shell_command: "bash",
  run_command: "bash",
  command: "bash",
  cmd: "bash",
  powershell: "bash",
  write_stdin: "bash",
  terminal_send: "bash",
  read: "read",
  read_file: "read",
  view_file: "read",
  view: "read",
  cat: "read",
  open_file: "read",
  file_read: "read",
  read_image: "read",
  view_image: "read",
  notebookread: "read",
  ls: "read",
  list_dir: "read",
  web_fetch: "read",
  webfetch: "read",
  fetch: "read",
  fetch_url: "read",
  http_get: "read",
  web_search: "search",
  websearch: "search",
  grep: "search",
  glob: "search",
  search: "search",
  find: "search",
  find_files: "search",
  file_search: "search",
  ripgrep: "search",
  rg: "search",
  codebase_search: "search",
  write: "write",
  write_file: "write",
  create_file: "write",
  save_file: "write",
  edit: "edit",
  edit_file: "edit",
  multi_edit: "edit",
  multiedit: "edit",
  notebookedit: "edit",
  apply_patch: "edit",
  patch: "edit",
  str_replace: "edit",
  str_replace_editor: "edit",
  replace_in_file: "edit",
  run_code: "code",
  cua_run_code: "code",
  todo_write: "others",
  todowrite: "others",
  update_plan: "others",
  todo_list: "others",
  task: "others",
  agent: "others",
  ask_user_question: "others",
  ask_question: "others",
};

/** Tool-owned title keys refining a variant title (dsh `TOOL_TITLE_KEYS`). */
const TOOL_TITLE_KEYS = {
  apply_patch: "tool.title.applyPatch",
  pwsh: "tool.title.pwsh",
  read_image: "tool.title.readImage",
  view_image: "tool.title.readImage",
  web_search: "tool.title.webSearch",
  websearch: "tool.title.webSearch",
  web_fetch: "tool.title.webFetch",
  webfetch: "tool.title.webFetch",
  fetch: "tool.title.webFetch",
  grep: "tool.title.grep",
  glob: "tool.title.glob",
  run_code: "tool.title.code",
  cua_run_code: "tool.title.code",
  todo_write: "tool.title.todo",
  todowrite: "tool.title.todo",
  update_plan: "tool.title.todo",
  write_todo: "tool.title.todo",
  set_todos: "tool.title.todo",
  todo_list: "tool.title.todo",
};

const VARIANT_TITLE_KEYS = {
  bash: "tool.title.bash",
  read: "tool.title.read",
  search: "tool.title.search",
  write: "tool.title.write",
  edit: "tool.title.edit",
  code: "tool.title.code",
  others: "tool.title.generic",
};

const SUMMARY_KEYS = {
  bash: ["description", "command", "cmd", "script"],
  read: ["path", "file_path", "filePath", "url", "uri"],
  search: ["query", "pattern", "queries", "url"],
  write: ["path", "file_path", "filePath"],
  edit: ["path", "file_path", "filePath"],
  code: ["description", "title"],
  others: [],
};

const SHELL_NAMES = new Set([
  "bash", "pwsh", "shell", "exec", "exec_command", "shell_command",
  "run_command", "command", "cmd", "powershell", "terminal_send",
]);

const READ_NAMES = new Set([
  "read", "read_file", "view_file", "view", "cat", "open_file", "file_read",
  "notebookread", "ls", "list_dir",
]);

/** Directory-listing tools share the `read` variant but their path argument is
 * a folder, so it must not become an "open file" link on the row. */
const DIRECTORY_LIST_NAMES = new Set([
  "ls", "list_dir", "list_directory", "listdir", "list_files",
]);

const WRITE_NAMES = new Set(["write", "write_file", "create_file", "save_file"]);

const EDIT_NAMES = new Set([
  "edit", "edit_file", "multi_edit", "multiedit", "str_replace",
  "str_replace_editor", "replace_in_file", "notebookedit",
]);

const PATCH_NAMES = new Set(["apply_patch", "patch"]);

const WEB_SEARCH_NAMES = new Set(["web_search", "websearch", "search_web", "web_search_query"]);
const WEB_FETCH_NAMES = new Set(["web_fetch", "webfetch", "fetch", "fetch_url", "http_get"]);

const SEARCH_NAMES = new Set([
  "grep", "glob", "search", "find", "find_files", "file_search", "ripgrep", "rg", "codebase_search",
]);

const TODO_NAMES = new Set([
  "todo_write", "todowrite", "update_plan", "write_todo", "set_todos", "todo_list",
]);

/**
 * Parse a tool's raw argument string.
 * @param {string} raw - raw JSON (or incomplete text).
 * @returns {Record<string, unknown> | null} object arguments, or null.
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
 * First line of a text value.
 * @param {string} text
 * @returns {string}
 */
export function firstLine(text) {
  const value = String(text ?? "");
  const newline = value.indexOf("\n");
  return (newline === -1 ? value : value.slice(0, newline)).trimEnd();
}

/**
 * Classify a wire tool name into its row variant.
 * @param {string} toolName
 * @returns {"search"|"read"|"bash"|"write"|"edit"|"code"|"others"}
 */
export function classifyTool(toolName) {
  const n = String(toolName || "").toLowerCase();
  if (TOOL_VARIANTS[n]) return TOOL_VARIANTS[n];
  if (n.startsWith("terminal_")) return "bash";
  if (n === "write_file" || n === "create_file") return "write";
  if (n.endsWith("_edit") || n.endsWith("_patch")) return "edit";
  if (n.endsWith("_search") || n.endsWith("_grep") || n.endsWith("_glob")) return "search";
  if (n.endsWith("_read") || n.startsWith("read_")) return "read";
  return "others";
}

/**
 * Localized title for a tool row.
 * @param {string} toolName
 * @param {function(string, object=): string} t - translator.
 * @returns {string}
 */
export function toolTitle(toolName, t) {
  const n = String(toolName || "").toLowerCase();
  const key = TOOL_TITLE_KEYS[n] || VARIANT_TITLE_KEYS[classifyTool(toolName)];
  return t(key);
}

function pickString(args, keys) {
  for (const key of keys) {
    const value = args?.[key];
    if (typeof value === "string" && value !== "") return value;
  }
  return undefined;
}

function pickAnyString(args) {
  if (!args) return undefined;
  for (const value of Object.values(args)) {
    if (typeof value === "string" && value.trim() !== "") return value;
  }
  return undefined;
}

function deriveSummary(variant, input) {
  const args = parseToolArgs(input);
  if (!args) return firstLine(input);
  if (variant === "search" && Array.isArray(args.queries)) {
    const queries = args.queries.filter((query) => typeof query === "string" && query !== "");
    if (queries.length > 0) return queries.map(firstLine).join(", ");
  }
  const picked = pickString(args, SUMMARY_KEYS[variant] || []);
  if (picked !== undefined) return firstLine(picked);
  const any = pickAnyString(args);
  if (any !== undefined) return firstLine(any);
  return firstLine(input);
}

/** Format a tool's raw arguments for the generic expanded IN section. */
export function formatToolBody(variant, argsRaw) {
  if (typeof argsRaw !== "string" || argsRaw === "") return null;
  const parsed = parseToolArgs(argsRaw);
  if (parsed === null) return argsRaw;
  if (variant === "code" && typeof parsed.code === "string" && parsed.code !== "") return parsed.code;
  try {
    return JSON.stringify(parsed, null, 2);
  } catch {
    return argsRaw;
  }
}

/**
 * Split text into lines, dropping one trailing newline's empty remainder.
 * @param {string} text
 * @returns {string[]}
 */
function textLines(text) {
  const normalized = String(text ?? "").replace(/\r\n?/g, "\n");
  if (normalized === "") return [];
  const lines = normalized.split("\n");
  if (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  return lines;
}

/** Compute a compact line diff (LCS with a size guard). */
function diffLines(oldText, newText) {
  const before = textLines(oldText);
  const after = textLines(newText);
  if (before.length === 0) return after.map((text) => ({ type: "add", text }));
  if (after.length === 0) return before.map((text) => ({ type: "del", text }));

  let prefix = 0;
  while (prefix < before.length && prefix < after.length && before[prefix] === after[prefix]) prefix += 1;
  let suffix = 0;
  while (
    suffix < before.length - prefix
    && suffix < after.length - prefix
    && before[before.length - 1 - suffix] === after[after.length - 1 - suffix]
  ) {
    suffix += 1;
  }
  const a = before.slice(prefix, before.length - suffix);
  const b = after.slice(prefix, after.length - suffix);
  const rows = [];
  for (let i = 0; i < prefix; i += 1) rows.push({ type: "ctx", text: before[i] });

  // Guard against quadratic work on huge files: show the replaced block whole.
  if (a.length * b.length > 250000) {
    for (const text of a) rows.push({ type: "del", text });
    for (const text of b) rows.push({ type: "add", text });
  } else if (a.length === 0) {
    for (const text of b) rows.push({ type: "add", text });
  } else if (b.length === 0) {
    for (const text of a) rows.push({ type: "del", text });
  } else {
    const width = b.length + 1;
    const table = new Uint32Array((a.length + 1) * width);
    for (let i = a.length - 1; i >= 0; i -= 1) {
      for (let j = b.length - 1; j >= 0; j -= 1) {
        table[i * width + j] = a[i] === b[j]
          ? table[(i + 1) * width + j + 1] + 1
          : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < a.length && j < b.length) {
      if (a[i] === b[j]) {
        rows.push({ type: "ctx", text: a[i] });
        i += 1;
        j += 1;
      } else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) {
        rows.push({ type: "del", text: a[i] });
        i += 1;
      } else {
        rows.push({ type: "add", text: b[j] });
        j += 1;
      }
    }
    while (i < a.length) {
      rows.push({ type: "del", text: a[i] });
      i += 1;
    }
    while (j < b.length) {
      rows.push({ type: "add", text: b[j] });
      j += 1;
    }
  }
  for (let index = before.length - suffix; index < before.length; index += 1) {
    rows.push({ type: "ctx", text: before[index] });
  }
  return rows;
}

function finalizeDiffFile(path, oldText, newText) {
  const lines = diffLines(oldText, newText);
  let additions = 0;
  let deletions = 0;
  for (const line of lines) {
    if (line.type === "add") additions += 1;
    else if (line.type === "del") deletions += 1;
  }
  return { path, lines, additions, deletions };
}

/** Parse an OpenAI-style `apply_patch` body into per-file diff cards. */
function parsePatchFiles(patch) {
  const files = [];
  let current = null;
  for (const rawLine of String(patch).replace(/\r\n?/g, "\n").split("\n")) {
    const line = rawLine;
    const add = /^\*\*\* Add File:\s*(.+)$/.exec(line);
    const update = /^\*\*\* Update File:\s*(.+)$/.exec(line);
    const del = /^\*\*\* Delete File:\s*(.+)$/.exec(line);
    const move = /^\*\*\* Move to:\s*(.+)$/.exec(line);
    if (add || update || del) {
      current = {
        path: (add || update || del)[1].trim(),
        lines: [],
        additions: 0,
        deletions: 0,
      };
      files.push(current);
      continue;
    }
    if (!current) continue;
    if (move) {
      current.path = `${current.path} → ${move[1].trim()}`;
      continue;
    }
    if (/^\*\*\* (Begin Patch|End Patch|End of File)/.test(line)) continue;
    if (line.startsWith("@@")) {
      current.lines.push({ type: "gap", text: "⋯" });
      continue;
    }
    if (line.startsWith("+")) {
      current.lines.push({ type: "add", text: line.slice(1) });
      current.additions += 1;
    } else if (line.startsWith("-")) {
      current.lines.push({ type: "del", text: line.slice(1) });
      current.deletions += 1;
    } else if (line.startsWith(" ")) {
      current.lines.push({ type: "ctx", text: line.slice(1) });
    } else if (line.trim() === "") {
      current.lines.push({ type: "ctx", text: "" });
    } else {
      current.lines.push({ type: "ctx", text: line });
    }
  }
  return files;
}

function ensureFile(files, path, oldText, newText) {
  files.push(finalizeDiffFile(path, oldText, newText));
}

/**
 * Derive the dsh-style diff card for file-mutating calls.
 * @param {string} name - normalized tool name.
 * @param {object} args - parsed arguments.
 * @param {string} state - row state.
 * @returns {object | null}
 */
function parseToolArgsArray(raw) {
  if (typeof raw !== "string" || raw.trim() === "") return null;
  try {
    const value = JSON.parse(raw);
    return Array.isArray(value) ? value : null;
  } catch {
    return null;
  }
}

/** Classify a unified-diff body (`+`, `-`, context, `@@`) into card rows. */
function unifiedDiffLines(diff) {
  const lines = [];
  let additions = 0;
  let deletions = 0;
  for (const raw of String(diff).replace(/\r\n?/g, "\n").split("\n")) {
    if (/^(diff --git |index |--- |\+\+\+ |new file mode |deleted file mode |similarity index |rename )/.test(raw)) {
      continue;
    }
    if (raw.startsWith("@@")) {
      lines.push({ type: "gap", text: "⋯" });
    } else if (raw.startsWith("+")) {
      lines.push({ type: "add", text: raw.slice(1) });
      additions += 1;
    } else if (raw.startsWith("-")) {
      lines.push({ type: "del", text: raw.slice(1) });
      deletions += 1;
    } else if (raw.startsWith(" ")) {
      lines.push({ type: "ctx", text: raw.slice(1) });
    } else if (raw.trim() !== "") {
      lines.push({ type: "ctx", text: raw });
    }
  }
  return { lines, additions, deletions };
}

/** Codex reports file mutations as a change array ({path, kind, diff}); turn it
 * into the same diff card shape when no object arguments were available. */
function changesCard(input, state) {
  if (state === "error") return null;
  const list = parseToolArgsArray(input);
  if (!list) return null;
  const files = [];
  for (const item of list) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const path = pickString(item, ["path", "file_path", "filePath"]);
    if (!path) continue;
    if (typeof item.diff === "string" && item.diff.trim() !== "") {
      const parsed = unifiedDiffLines(item.diff);
      if (parsed.lines.length > 0) files.push({ path, ...parsed });
    } else if (typeof item.oldText === "string" || typeof item.newText === "string") {
      files.push(finalizeDiffFile(
        path,
        typeof item.oldText === "string" ? item.oldText : null,
        typeof item.newText === "string" ? item.newText : "",
      ));
    } else if (typeof item.content === "string") {
      files.push(finalizeDiffFile(path, null, item.content));
    }
  }
  return files.length > 0 ? { kind: "diff", files } : null;
}

function diffCard(name, args, state) {
  if (state === "error") return null;
  const files = [];
  if (PATCH_NAMES.has(name)) {
    const patch = pickString(args, ["input", "patch", "diff"]);
    if (patch === undefined) return null;
    const parsed = parsePatchFiles(patch);
    return parsed.length > 0 ? { kind: "diff", files: parsed } : null;
  }
  if (name === "str_replace_editor") {
    const command = pickString(args, ["command"]);
    const path = pickString(args, ["path", "file_path"]);
    if (!path) return null;
    if (command === "create") {
      const text = typeof args.file_text === "string" ? args.file_text : "";
      ensureFile(files, path, null, text);
    } else if (command === "str_replace") {
      const oldText = typeof args.old_str === "string" ? args.old_str : null;
      const newText = typeof args.new_str === "string" ? args.new_str : "";
      if (oldText === null && args.old_str === undefined) return null;
      ensureFile(files, path, oldText, newText);
    } else {
      return null;
    }
    return { kind: "diff", files };
  }
  if (WRITE_NAMES.has(name)) {
    const path = pickString(args, ["file_path", "path", "filePath"]);
    const content = pickString(args, ["content", "file_text", "text", "data"]);
    if (!path || content === undefined) return null;
    ensureFile(files, path, null, content);
    return { kind: "diff", files };
  }
  if (EDIT_NAMES.has(name)) {
    const path = pickString(args, ["file_path", "path", "filePath"]);
    if (!path) return null;
    if (Array.isArray(args.edits)) {
      for (const edit of args.edits) {
        if (!edit || typeof edit !== "object") continue;
        const oldText = typeof edit.old_string === "string"
          ? edit.old_string
          : typeof edit.oldText === "string" ? edit.oldText : null;
        const newText = typeof edit.new_string === "string"
          ? edit.new_string
          : typeof edit.newText === "string" ? edit.newText : "";
        if (oldText === null && typeof edit.old_string !== "string" && typeof edit.oldText !== "string") continue;
        ensureFile(files, path, oldText, newText);
      }
      return files.length > 0 ? { kind: "diff", files } : null;
    }
    const oldRaw = args.old_string ?? args.old_str ?? args.oldText ?? args.search ?? args.old;
    const newRaw = args.new_string ?? args.new_str ?? args.newText ?? args.replace ?? args.new;
    if (typeof oldRaw !== "string" && typeof newRaw !== "string") return null;
    const oldText = typeof oldRaw === "string" && oldRaw !== "" ? oldRaw : null;
    const newText = typeof newRaw === "string" ? newRaw : "";
    ensureFile(files, path, oldText, newText);
    return { kind: "diff", files };
  }
  return null;
}

/** Parse a shell result's trailing exit-status marker, as dsh's shell render does. */
function parseExitStatus(output) {
  const text = String(output ?? "");
  const signal = /\n?\[killed by signal: ([^\]\n]+)\]\s*$/i.exec(text);
  if (signal) return { output: text.slice(0, signal.index), signal: signal[1], exitCode: undefined };
  const exit = /\n?\[exit code: (-?\d+|null)\]\s*$/i.exec(text);
  if (exit) {
    return {
      output: text.slice(0, exit.index),
      exitCode: exit[1].toLowerCase() === "null" ? null : Number(exit[1]),
      signal: undefined,
    };
  }
  const common = /\n?(?:(?:process|command)\s+)?exited with (?:exit )?code (-?\d+)\s*$/i.exec(text)
    || /\n?exit code:\s*(-?\d+)\s*$/i.exec(text);
  if (common) {
    return { output: text.slice(0, common.index), exitCode: Number(common[1]), signal: undefined };
  }
  return { output: text, exitCode: undefined, signal: undefined };
}

function terminalCard(name, args, tool, state) {
  if (!SHELL_NAMES.has(name) && !name.startsWith("terminal_")) return null;
  if (!args) return null;
  const command = pickString(args, ["command", "cmd", "script", "input", "text"]);
  if (command === undefined || command.trim() === "") return null;
  const description = pickString(args, ["description"]);
  const cwd = pickString(args, ["workdir", "cwd", "directory", "work_dir"]);
  const background = args.run_in_background === true || args.background === true;
  const running = state === "running";
  if (running) {
    return {
      kind: "terminal",
      command,
      description,
      cwd,
      output: String(tool.output || ""),
      exitCode: undefined,
      signal: undefined,
      running: true,
      failed: false,
      background,
    };
  }
  if (background && !String(tool.output || "").trim()) {
    return {
      kind: "terminal",
      command,
      description,
      cwd,
      output: "",
      exitCode: undefined,
      signal: undefined,
      running: false,
      failed: false,
      background: true,
    };
  }
  const status = parseExitStatus(tool.output || "");
  return {
    kind: "terminal",
    command,
    description,
    cwd,
    output: status.output,
    exitCode: status.exitCode,
    signal: status.signal,
    running: false,
    failed: state === "error",
    background,
  };
}

/** Parse a read result envelope or line-numbered body into numbered lines. */
function parseReadLines(output) {
  let text = String(output ?? "").replace(/\r\n?/g, "\n");
  const envelope = /<content>\n?([\s\S]*?)\n?<\/content>/.exec(text);
  if (envelope) text = envelope[1];
  let totalLines = undefined;
  const total = /(?:total|of)\s+(\d+)\s+lines?/i.exec(text);
  if (total) totalLines = Number(total[1]);
  const rawLines = text.split("\n");
  const numbered = [];
  const footer = /^\s*\((?:End of file|Showing lines|Output capped|Use offset=)/;
  const dshLine = /^\s*Line\s+(\d+):\s?(.*)$/;
  const colonLine = /^\s*(\d+):\s?(.*)$/;
  const arrowLine = /^\s*(\d+)(?:→|\t|\|)\s?(.*)$/;
  let matched = 0;
  let checked = 0;
  for (const line of rawLines) {
    if (line.trim() === "" || footer.test(line)) continue;
    checked += 1;
    const match = dshLine.exec(line) || colonLine.exec(line) || arrowLine.exec(line);
    if (match) {
      matched += 1;
      numbered.push({ number: Number(match[1]), text: match[2] });
    }
  }
  if (checked > 0 && matched === checked) {
    return { lines: numbered, totalLines };
  }
  // Not line-numbered: number sequentially from the requested offset.
  const lines = [];
  for (const line of rawLines) {
    if (footer.test(line)) continue;
    if (line === "" && lines.length === rawLines.length - 1) continue;
    lines.push(line);
  }
  if (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  return { lines, totalLines, unnumbered: true };
}

function readCard(name, args, tool, state) {
  if (state !== "completed" && state !== "running") return null;
  if (!READ_NAMES.has(name)) return null;
  if (!args) return null;
  const path = pickString(args, ["file_path", "path", "filePath"]);
  if (!path) return null;
  const output = String(tool.output || "");
  if (output.trim() === "") return null;
  const parsed = parseReadLines(output);
  if (parsed.lines.length === 0) return null;
  let offset = 1;
  const requested = args.offset ?? args.start_line ?? args.startLine;
  if (Number.isInteger(requested) && requested >= 1) offset = requested;
  const lines = parsed.unnumbered
    ? parsed.lines.map((text, index) => ({ number: offset + index, text }))
    : parsed.lines;
  const lastNumber = lines[lines.length - 1]?.number ?? 0;
  const explicitTotal = parsed.totalLines;
  return {
    kind: "read",
    path,
    lines,
    // `totalLines` is still a usable display bound; `totalKnown` distinguishes
    // a real reported total from the last shown line number (which must not
    // produce a bogus "Showing X of Y lines" note when the read starts late).
    totalLines: Math.max(explicitTotal ?? lastNumber, lastNumber),
    totalKnown: explicitTotal !== undefined,
  };
}

/** Parse grep/glob result text into grouped matches or a path list. */
function parseSearchOutput(output) {
  const lines = String(output ?? "").replace(/\r\n?/g, "\n").split("\n");
  const files = [];
  const byPath = new Map();
  const addMatch = (path, lineNumber, lineText) => {
    let entry = byPath.get(path);
    if (!entry) {
      entry = { path, matches: [] };
      byPath.set(path, entry);
      files.push(entry);
    }
    entry.matches.push({ lineNumber, line: lineText });
  };

  let blockPath = null;
  let sawBlock = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed === "") {
      blockPath = null;
      continue;
    }
    if (/^Found \d+/.test(trimmed) || /^No matches found/i.test(trimmed) || /^No files found/i.test(trimmed)) {
      continue;
    }
    if (/^\s*\(/.test(trimmed)) continue;
    // dsh grep format: a path line followed by `Line N: text` rows.
    const lineMatch = /^\s*Line\s+(\d+):\s?(.*)$/.exec(line);
    if (lineMatch) {
      if (blockPath !== null) addMatch(blockPath, Number(lineMatch[1]), lineMatch[2]);
      sawBlock = true;
      continue;
    }
    // Generic `path:line: text` / `path:line` formats (Claude Code, ripgrep).
    const generic = /^(.+?):(\d+)(?::\s?(.*))?$/.exec(line);
    if (generic) {
      addMatch(generic[1].trim(), Number(generic[2]), generic[3] ?? "");
      sawBlock = true;
      continue;
    }
    // A bare path starts a block (or is one path-list entry for glob).
    blockPath = trimmed;
  }
  if (sawBlock && files.length > 0) {
    return { shape: "matches", files };
  }


  // No match shape: treat non-empty, non-footer lines as a path list (glob).
  const paths = [];
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed === "" || /^Found \d+/.test(trimmed) || /^No files? found/i.test(trimmed) || /^No matches/i.test(trimmed)) {
      continue;
    }
    if (/^\(/.test(trimmed)) continue;
    paths.push(trimmed);
  }
  if (paths.length > 0) return { shape: "paths", paths };
  return null;
}

function searchCard(name, args, tool, state) {
  if (state === "running" || state === "error") return null;
  if (!SEARCH_NAMES.has(name) && toolActivity(name) !== "search") return null;
  if (!args) return null;
  if (WEB_SEARCH_NAMES.has(name)) return null;
  const output = String(tool.output || "");
  const pathsOnly = /glob|find|file|list/.test(name);
  if (output.trim() === "") {
    // A settled search with no output still has a card: it says "No results"
    // instead of falling back to an empty generic input/output card.
    return pathsOnly
      ? { kind: "search", shape: "paths", paths: [], total: 0 }
      : { kind: "search", shape: "matches", files: [], total: 0 };
  }
  const parsed = parseSearchOutput(output);
  if (!parsed) {
    return pathsOnly
      ? { kind: "search", shape: "paths", paths: [], total: 0 }
      : { kind: "search", shape: "matches", files: [], total: 0 };
  }
  const total = parsed.shape === "matches"
    ? parsed.files.reduce((sum, file) => sum + file.matches.length, 0)
    : parsed.paths.length;
  return { kind: "search", ...parsed, total };
}

function webCard(name, args, tool, state) {
  if (state === "running" || state === "error") return null;
  if (!WEB_SEARCH_NAMES.has(name) && !WEB_FETCH_NAMES.has(name)) return null;
  if (!args) return null;
  const query = pickString(args, ["query", "queries", "q"])
    ?? (Array.isArray(args.queries)
      ? args.queries.filter((item) => typeof item === "string" && item !== "").join(", ")
      : undefined)
    ?? undefined;
  const url = pickString(args, ["url", "uri"]);
  let href;
  if (url) {
    try {
      const parsed = new URL(url);
      if (parsed.protocol === "http:" || parsed.protocol === "https:") href = url;
    } catch {
      // Not a URL: keep it as plain text.
    }
  }
  const content = String(tool.output || "");
  if (content.trim() === "") {
    return {
      kind: "web",
      mode: WEB_SEARCH_NAMES.has(name) ? "search" : "fetch",
      query,
      url,
      href,
      content: "",
      lines: [],
    };
  }
  const lines = textLines(content);
  return {
    kind: "web",
    mode: WEB_SEARCH_NAMES.has(name) ? "search" : "fetch",
    query,
    url,
    href,
    content,
    lines,
  };
}

/** Derive a to-do card from todo_write/update_plan arguments (dsh `TodoRow`). */
function todoCard(args) {
  const list = Array.isArray(args.todos) ? args.todos : Array.isArray(args.plan) ? args.plan : null;
  if (!list) return null;
  const items = [];
  for (const todo of list) {
    if (!todo || typeof todo !== "object" || Array.isArray(todo)) return null;
    const rawContent = todo.content ?? todo.step ?? todo.title;
    const content = typeof rawContent === "string" ? rawContent.trim() : "";
    const status = todo.status;
    if (content === "") return null;
    if (status !== "completed" && status !== "in_progress" && status !== "pending") return null;
    items.push({ content, status });
  }
  let done = 0;
  let activeContent = null;
  let activeExtra = 0;
  for (const item of items) {
    if (item.status === "completed") done += 1;
  }
  const active = items.filter((item) => item.status === "in_progress");
  if (active.length > 0) {
    activeContent = active[0].content;
    activeExtra = active.length - 1;
  }
  return { kind: "todo", items, done, total: items.length, activeContent, activeExtra };
}

function terminalExitLabel(card, state, t) {
  if (!card || card.kind !== "terminal" || card.running) return null;
  if (card.signal) return t("tool.terminal.signal", { signal: card.signal });
  if (card.exitCode !== undefined && card.exitCode !== null) {
    return card.exitCode === 0 ? null : t("tool.terminal.exitCode", { code: card.exitCode });
  }
  if (card.exitCode === null) return t("tool.terminal.noExitCode");
  if (card.failed) return t("tool.terminal.failed");
  return null;
}

/**
 * Derive a tool row's complete display model from the plugin's raw Tool record.
 * @param {{ id?: string, name?: string, input?: string, output?: string, status?: string }} tool
 * @param {function(string, object=): string} t - translator.
 * @returns {object} row model consumed by the DOM renderer.
 */
export function deriveToolView(tool, t) {
  const name = String(tool?.name || "tool");
  const lower = name.toLowerCase();
  const variant = classifyTool(name);
  const state = tool?.status === "running" ? "running" : tool?.status === "error" ? "error" : "completed";
  const input = String(tool?.input || "");
  const output = String(tool?.output || "");
  let args = parseToolArgs(input);
  // Codex reports command_execution's command as a bare string rather than a
  // JSON argument object; other CLIs wrap apply_patch's patch text in `input`.
  if (!args && variant === "bash" && input.trim() !== "") args = { command: input };
  if (!args && PATCH_NAMES.has(lower) && input.trim().startsWith("*** Begin Patch")) {
    args = { input };
  }

  let card = null;
  if (args) {
    if (variant === "bash") card = terminalCard(lower, args, tool, state);
    if (!card && (variant === "write" || variant === "edit" || PATCH_NAMES.has(lower))) {
      card = diffCard(lower, args, state);
    }
    if (!card && variant === "read") card = readCard(lower, args, tool, state);
    if (!card && variant === "search") card = searchCard(lower, args, tool, state);
    if (!card && (WEB_SEARCH_NAMES.has(lower) || WEB_FETCH_NAMES.has(lower))) {
      card = webCard(lower, args, tool, state);
    }
    if (!card && TODO_NAMES.has(lower) && state !== "error") card = todoCard(args);
  } else {
    card = changesCard(input, state);
  }
  if (!card) {
    card = {
      kind: "generic",
      inputText: formatToolBody(variant, input),
      outputText: output === "" ? null : output,
    };
  }

  let summary = deriveSummary(variant, input);
  if (PATCH_NAMES.has(lower) && args) {
    const patchText = pickString(args, ["input", "patch", "diff"]);
    if (patchText !== undefined) {
      const files = parsePatchFiles(patchText);
      if (files.length > 0) summary = files.map((file) => file.path).join(", ");
    }
  }
  if (variant === "others") {
    summary = [name, summary].filter((part) => part !== "").join(t("proc.separator"));
  }
  if (card.kind === "todo") {
    const head = t("tool.todo.completed", { done: card.done, total: card.total });
    const active = card.activeContent === null ? "" : firstLine(card.activeContent);
    summary = [head, active].filter((part) => part !== "").join(t("proc.separator"));
    if (card.activeExtra > 0) summary += ` +${card.activeExtra}`;
  }
  // A settled shell row keeps its description when it has one; the command is
  // the expanded terminal header.
  if (card.kind === "terminal" && card.description) summary = firstLine(card.description);

  const exitLabel = terminalExitLabel(card, state, t);
  let diffStat = null;
  if (card.kind === "diff") {
    diffStat = card.files.reduce(
      (total, file) => ({
        added: total.added + file.additions,
        removed: total.removed + file.deletions,
      }),
      { added: 0, removed: 0 },
    );
  }
  const errorSummary = state === "error" ? firstLine(output) : null;
  const summaryText = state === "error" && exitLabel === null && errorSummary
    ? errorSummary
    : summary;

  // File-tool rows make their single-file summary an openable path link
  // (dsh's ToolRow.filePath). Multi-file patches stay plain comma-joined text.
  let filePath = "";
  if (
    (variant === "read" && !DIRECTORY_LIST_NAMES.has(lower)) ||
    variant === "write" ||
    variant === "edit"
  ) {
    filePath = (args && pickString(args, ["file_path", "path", "filePath"])) || "";
    if (!filePath && card.kind === "read") filePath = card.path;
    if (!filePath && card.kind === "diff" && card.files.length === 1) filePath = card.files[0].path;
  }

  return {
    id: String(tool?.id || ""),
    name,
    lowerName: lower,
    activity: toolActivity(name),
    variant,
    title: toolTitle(name, t),
    summary: summaryText,
    baseSummary: summary,
    filePath,
    state,
    errorSummary,
    exitLabel,
    diffStat,
    card,
    input,
    output,
  };
}

/**
 * Count added/removed lines across a diff card.
 * @param {{ files: { additions: number, deletions: number }[] }} card
 * @returns {{ added: number, removed: number }}
 */
export function diffTotals(card) {
  return (card?.files || []).reduce(
    (total, file) => ({
      added: total.added + file.additions,
      removed: total.removed + file.deletions,
    }),
    { added: 0, removed: 0 },
  );
}
