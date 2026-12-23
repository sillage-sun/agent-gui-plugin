/**
 * Behaviour tests for the dsh-derived rendering model (`web/render/*`).
 *
 *   node --test tools/render.test.mjs
 *
 * The modules are pure, so these run under plain Node with no browser.
 */
import test from "node:test";
import assert from "node:assert/strict";
import { MESSAGES } from "../web/i18n.js";
import {
  groupHeader,
  liveReasoningDetail,
  liveToolDetail,
  presentationPolicyFor,
  processActivity,
  processTitle,
  reasoningPreview,
  reasoningText,
  thinkingTitle,
  toolActivity,
} from "../web/render/activity.js";
import {
  classifyTool,
  deriveToolView,
  formatToolBody,
} from "../web/render/tools.js";
import { buildTranscript, groupStartsOpen, turnProcessState } from "../web/render/transcript.js";
import {
  clearKnownPaths,
  findPathRefs,
  parsePathText,
  pathExists,
  pathIndexReady,
  resolveProjectPath,
  setKnownPaths,
  setProjectRoot,
  shortenPathLabels,
} from "../web/paths.js";

function translator(lang = "en") {
  const table = MESSAGES[lang];
  return (key, vars = {}) => {
    const template = table[key] ?? MESSAGES.en[key] ?? key;
    return template.replace(/\{(\w+)\}/g, (whole, name) =>
      Object.prototype.hasOwnProperty.call(vars, name) ? String(vars[name]) : whole);
  };
}

const en = translator("en");
const zh = translator("zh");

function tool(name, args, output = "", status = "completed", extra = {}) {
  return {
    id: extra.id ?? `${name}-1`,
    name,
    input: typeof args === "string" ? args : JSON.stringify(args),
    output,
    status,
    ...extra,
  };
}

test("activity classification follows dsh and folds CLI aliases", () => {
  assert.equal(toolActivity("read"), "read");
  assert.equal(toolActivity("Read"), "read");
  assert.equal(toolActivity("read_image"), "readImage");
  assert.equal(toolActivity("grep"), "search");
  assert.equal(toolActivity("glob"), "search");
  assert.equal(toolActivity("write"), "write");
  assert.equal(toolActivity("edit"), "edit");
  assert.equal(toolActivity("apply_patch"), "edit");
  assert.equal(toolActivity("bash"), "commands");
  assert.equal(toolActivity("exec_command"), "commands");
  assert.equal(toolActivity("terminal_send"), "commands");
  assert.equal(toolActivity("run_code"), "code");
  assert.equal(toolActivity("web_search"), "webSearch");
  assert.equal(toolActivity("WebFetch"), "webFetch");
  assert.equal(toolActivity("subagent_fork"), "subagents");
  assert.equal(toolActivity("Task"), "subagents");
  assert.equal(toolActivity("todo_write"), "plan");
  assert.equal(toolActivity("ask_user_question"), "questions");
  assert.equal(toolActivity("TodoWrite"), "plan");
  assert.equal(toolActivity("NotebookEdit"), "edit");
  assert.equal(toolActivity("NotebookRead"), "read");
  assert.equal(toolActivity("LS"), "read");
  assert.equal(toolActivity("something_else"), "tools");
});

test("processActivity ranks counts, dedupes call ids and reports live detail", () => {
  const tools = [
    tool("Read", { file_path: "a.ts" }, "", "done", { id: "1", startedAt: 10 }),
    tool("Bash", { command: "npm test" }, "", "running", { id: "2", startedAt: 20 }),
    tool("Read", { file_path: "b.ts" }, "", "done", { id: "3", startedAt: 30 }),
    tool("Read", { file_path: "c.ts" }, "", "done", { id: "1", startedAt: 40 }),
  ];
  const summary = processActivity(tools, { streaming: true });
  assert.deepEqual(summary.counts, [
    { kind: "read", count: 2 },
    { kind: "commands", count: 1 },
  ]);
  assert.equal(summary.running, "commands");
  assert.equal(summary.runningDetail, "npm test");
  assert.equal(summary.total, 3);

  // No running tool: the newest reasoning paragraph supplies the detail.
  const idle = processActivity(tools.slice(0, 1), {
    reasoningTexts: ["first paragraph\n\nlatest **paragraph**"],
    streaming: true,
  });
  assert.equal(idle.running, undefined);
  assert.equal(idle.runningDetail, "latest paragraph");
});

test("live detail prefers dsh's argument keys and bounds the text", () => {
  const detail = liveToolDetail({
    name: "bash",
    input: JSON.stringify({ command: "npm test", description: "Run  the\nunit tests" }),
  });
  assert.equal(detail, "Run the unit tests");
  assert.equal(liveDetailOf({ queries: ["alpha", "beta"] }), "alpha, beta");
  assert.equal(liveDetailOf({ questions: [{ question: "Pick one?" }] }), "Pick one?");
  assert.equal(liveDetailOf({ questions: ["Pick one?", "Two?"] }), "Pick one?, Two?");
  const long = liveToolDetail({ name: "bash", input: JSON.stringify({ command: "x".repeat(300) }) });
  assert.equal(long.length, 160);
  assert.ok(long.endsWith("…"));
  // Complete JSON with no usable detail falls back to the tool name, never raw braces.
  assert.equal(liveToolDetail({ name: "bash", input: JSON.stringify({ command: " \t\n " }) }), "bash");
  assert.equal(liveToolDetail({ name: "TodoWrite", input: JSON.stringify({ todos: [] }) }), "TodoWrite");
});

function liveDetailOf(args) {
  return liveToolDetail({ name: "tool", input: JSON.stringify(args) });
}

test("reasoning text strips signature envelopes and previews dsh-style", () => {
  assert.equal(reasoningText("<signature>secret</signature>\nvisible"), "visible");
  assert.equal(reasoningText("<signature>partial"), "");
  assert.equal(reasoningText("plain"), "plain");
  assert.equal(reasoningPreview("**first** line\nsecond", false), "first line");
  assert.equal(reasoningPreview("unfinished single line", true), "");
  assert.equal(reasoningPreview("done first line\nrest", true), "done first line");
  assert.equal(liveReasoningDetail("a\n\n**b** c"), "b c");
});

test("process titles compose the top three ranked categories", () => {
  const one = { counts: [{ kind: "read", count: 2 }] };
  assert.equal(processTitle(one, en), "Read files");
  const two = { counts: [{ kind: "read", count: 2 }, { kind: "commands", count: 1 }] };
  assert.equal(processTitle(two, en), "Read files and ran commands");
  assert.equal(processTitle(two, zh), "已读取文件并执行了命令");
  const three = {
    counts: [
      { kind: "read", count: 3 },
      { kind: "commands", count: 2 },
      { kind: "edit", count: 1 },
    ],
  };
  assert.equal(processTitle(three, en), "Read files, ran commands, edited files");
  const four = { counts: [...three.counts, { kind: "search", count: 1 }] };
  assert.equal(processTitle(four, en), "Read files, ran commands, edited files, etc.");
  assert.equal(processTitle({ counts: [] }, en), "Analysis completed");
  assert.equal(thinkingTitle({ counts: [] }, en), "Analyzing the request");
  assert.equal(
    thinkingTitle({ counts: [{ kind: "read", count: 1 }] }, en),
    "Read files, thinking about the next step",
  );
});

test("group headers use live activity and detail while open", () => {
  const summary = {
    counts: [{ kind: "commands", count: 1 }],
    running: "commands",
    runningDetail: "npm test",
    preparing: false,
  };
  assert.equal(groupHeader(summary, en, { closed: false, liveProcessDetail: true }).title, "Running commands · npm test");
  assert.equal(groupHeader(summary, en, { closed: false, liveProcessDetail: false }).title, "Running commands");
  const closed = groupHeader(summary, en, { closed: true, liveProcessDetail: true });
  assert.equal(closed.title, "Ran commands");
  assert.equal(closed.detail, "");
  assert.equal(
    groupHeader({ ...summary, preparing: true }, en, { closed: false }).title,
    "Preparing to run commands",
  );
});

test("presentation policies carry dsh's mode table", () => {
  assert.equal(presentationPolicyFor("standard").liveProcessDetail, true);
  assert.equal(presentationPolicyFor("standard").runningGroupsOpen, false);
  assert.equal(presentationPolicyFor("detailed").runningGroupsOpen, true);
  assert.equal(presentationPolicyFor("compact").liveProcessDetail, false);
  assert.equal(presentationPolicyFor("verbose").foldCompletedTurns, false);
  assert.equal(presentationPolicyFor("unknown").mode, "standard");
});

test("tool classification and titles cover the CLI aliases", () => {
  assert.equal(classifyTool("Bash"), "bash");
  assert.equal(classifyTool("exec_command"), "bash");
  assert.equal(classifyTool("Read"), "read");
  assert.equal(classifyTool("NotebookRead"), "read");
  assert.equal(classifyTool("NotebookEdit"), "edit");
  assert.equal(classifyTool("LS"), "read");
  assert.equal(classifyTool("web_fetch"), "read");
  assert.equal(classifyTool("grep"), "search");
  assert.equal(classifyTool("apply_patch"), "edit");
  assert.equal(classifyTool("Write"), "write");
  assert.equal(classifyTool("run_code"), "code");
  assert.equal(classifyTool("Mystery"), "others");
  assert.equal(deriveToolView(tool("Bash", { command: "ls" }), en).title, "Bash");
  assert.equal(deriveToolView(tool("apply_patch", { input: "" }), en).title, "Edit");
  assert.equal(deriveToolView(tool("Mystery", { x: "y" }), en).title, "Tool call");
  assert.equal(formatToolBody("code", JSON.stringify({ code: "let a = 1" })), "let a = 1");
});

test("terminal cards parse exit status and keep bare-string commands", () => {
  const ok = deriveToolView(tool("Bash", { command: "ls", description: "List" }, "a\nb\n[exit code: 0]"), en);
  assert.equal(ok.card.kind, "terminal");
  assert.equal(ok.card.command, "ls");
  assert.equal(ok.card.output, "a\nb");
  assert.equal(ok.card.exitCode, 0);
  assert.equal(ok.summary, "List");
  assert.equal(ok.exitLabel, null);

  const failed = deriveToolView(tool("Bash", { command: "false" }, "boom\n[exit code: 2]", "error"), en);
  assert.equal(failed.exitLabel, "exit code 2");
  assert.equal(failed.state, "error");

  const signal = deriveToolView(tool("bash", { command: "sleep 9" }, "out\n[killed by signal: SIGTERM]"), en);
  assert.equal(signal.card.signal, "SIGTERM");
  assert.equal(signal.exitLabel, "signal SIGTERM");

  // Codex sends the command as a bare string rather than a JSON object.
  const codex = deriveToolView(tool("command", "npm run build", "built"), en);
  assert.equal(codex.card.kind, "terminal");
  assert.equal(codex.card.command, "npm run build");
  assert.equal(codex.summary, "npm run build");
});

test("diff cards derive write, edit and apply_patch content", () => {
  const write = deriveToolView(tool("Write", { file_path: "a.ts", content: "one\ntwo" }), en);
  assert.equal(write.card.kind, "diff");
  assert.equal(write.filePath, "a.ts");
  assert.deepEqual(write.diffStat, { added: 2, removed: 0 });
  assert.deepEqual(write.card.files[0].lines.map((line) => line.type), ["add", "add"]);

  const edit = deriveToolView(tool("Edit", {
    file_path: "a.ts",
    old_string: "a\nb",
    new_string: "a\nc\nd",
  }), en);
  assert.equal(edit.card.kind, "diff");
  assert.deepEqual(edit.diffStat, { added: 2, removed: 1 });
  assert.deepEqual(
    edit.card.files[0].lines.map((line) => [line.type, line.text]),
    [["ctx", "a"], ["del", "b"], ["add", "c"], ["add", "d"]],
  );

  const patch = deriveToolView(tool("apply_patch", {
    input: "*** Begin Patch\n*** Update File: src/a.ts\n@@\n-old\n+new\n*** Add File: src/b.ts\n+hello\n*** End Patch",
  }), en);
  assert.equal(patch.card.kind, "diff");
  assert.equal(patch.summary, "src/a.ts, src/b.ts");
  // A multi-file patch has no single openable path link; let the summary stay plain.
  assert.equal(patch.filePath, "");
  assert.equal(patch.card.files.length, 2);
  assert.equal(patch.card.files[1].additions, 1);

  // Delete/move/empty patches keep their file entries, and the patch trailer
  // never becomes a diff row.
  const deletion = deriveToolView(tool("apply_patch", {
    input: "*** Begin Patch\n*** Delete File: old.ts\n*** End Patch",
  }), en);
  assert.equal(deletion.card.kind, "diff");
  assert.deepEqual(deletion.card.files.map((file) => file.path), ["old.ts"]);
  assert.equal(deletion.summary, "old.ts");

  const move = deriveToolView(tool("apply_patch", {
    input: "*** Begin Patch\n*** Update File: a.ts\n*** Move to: b.ts\n*** End of File\n*** End Patch",
  }), en);
  assert.equal(move.card.kind, "diff");
  assert.equal(move.card.files.length, 1);
  assert.equal(move.card.files[0].path, "a.ts → b.ts");
  assert.equal(move.card.files[0].lines.length, 0);

  const failed = deriveToolView(tool("Write", { file_path: "a.ts", content: "x" }, "denied", "error"), en);
  assert.equal(failed.card.kind, "generic");
  assert.equal(failed.summary, "denied");
  assert.equal(failed.filePath, "a.ts");
});

test("directory listing tools do not become single-file links", () => {
  for (const name of ["ls", "list_dir"]) {
    const view = deriveToolView(tool(name, { path: "src" }, "a.ts\nb.ts"), en);
    assert.equal(view.variant, "read");
    assert.equal(view.filePath, "");
  }
  const file = deriveToolView(tool("Read", { file_path: "src/a.ts" }, "1: alpha"), en);
  assert.equal(file.filePath, "src/a.ts");
});

test("read cards parse dsh envelopes and numbered outputs", () => {
  const dsh = deriveToolView(tool("Read", { file_path: "src/a.ts", offset: 10 },
    "<path>src/a.ts</path>\n<type>file</type>\n<content>\n10: alpha\n11: beta\n\n(End of file - total 11 lines)\n</content>"), en);
  assert.equal(dsh.card.kind, "read");
  assert.equal(dsh.card.path, "src/a.ts");
  assert.equal(dsh.filePath, "src/a.ts");
  assert.deepEqual(dsh.card.lines, [
    { number: 10, text: "alpha" },
    { number: 11, text: "beta" },
  ]);
  assert.equal(dsh.card.totalLines, 11);
  assert.equal(dsh.card.totalKnown, true);

  const arrow = deriveToolView(tool("read", { file_path: "a.ts" }, "     1→let a = 1;\n     2→let b = 2;"), en);
  assert.deepEqual(arrow.card.lines, [
    { number: 1, text: "let a = 1;" },
    { number: 2, text: "let b = 2;" },
  ]);
  assert.equal(arrow.card.totalKnown, false);

  const plain = deriveToolView(tool("read", { file_path: "a.ts", offset: 5 }, "alpha\nbeta"), en);
  assert.deepEqual(plain.card.lines, [
    { number: 5, text: "alpha" },
    { number: 6, text: "beta" },
  ]);
  assert.equal(plain.card.totalLines, 6);
  assert.equal(plain.card.totalKnown, false);
});

test("search cards parse dsh blocks, generic matches and glob paths", () => {
  const dsh = deriveToolView(tool("Grep", { pattern: "foo" },
    "Found 3 matches\n\nsrc/a.ts\nLine 3: foo bar\nLine 7: baz foo\n\nsrc/b.ts\nLine 1: foo"), en);
  assert.equal(dsh.card.kind, "search");
  assert.equal(dsh.card.shape, "matches");
  assert.equal(dsh.card.files.length, 2);
  assert.equal(dsh.card.files[0].matches[1].lineNumber, 7);
  assert.equal(dsh.card.total, 3);

  const generic = deriveToolView(tool("grep", { pattern: "x" }, "C:\\work\\a.ts:12:const x = 1\nC:\\work\\b.ts:3:x()"), en);
  assert.equal(generic.card.kind, "search");
  assert.equal(generic.card.files[0].path, "C:\\work\\a.ts");
  assert.equal(generic.card.files[0].matches[0].line, "const x = 1");

  const glob = deriveToolView(tool("Glob", { pattern: "**/*.ts" }, "src/a.ts\nsrc/b.ts\n"), en);
  assert.equal(glob.card.kind, "search");
  assert.equal(glob.card.shape, "paths");
  assert.deepEqual(glob.card.paths, ["src/a.ts", "src/b.ts"]);

  // Consecutive file blocks without a separating blank line stay distinct.
  const adjacent = deriveToolView(tool("Grep", { pattern: "foo" },
    "src/a.ts\nLine 1: foo\nsrc/b.ts\nLine 2: foo"), en);
  assert.deepEqual(adjacent.card.files.map((file) => file.path), ["src/a.ts", "src/b.ts"]);
  assert.deepEqual(adjacent.card.files.map((file) => file.matches[0].lineNumber), [1, 2]);

  // Error results fall back to the generic card instead of being parsed as results.
  const failed = deriveToolView(tool("Grep", { pattern: "foo" }, "Error: ripgrep failed", "error"), en);
  assert.equal(failed.card.kind, "generic");
});

test("web cards keep queries and safe links; unknown tools fall back to generic", () => {
  const search = deriveToolView(tool("web_search", { queries: ["a", "b"] }, "answer body"), en);
  assert.equal(search.card.kind, "web");
  assert.equal(search.card.query, "a, b");
  assert.equal(search.card.mode, "search");

  const fetch = deriveToolView(tool("web_fetch", { url: "https://example.com/x" }, "page text"), en);
  assert.equal(fetch.card.kind, "web");
  assert.equal(fetch.card.href, "https://example.com/x");

  const unsafe = deriveToolView(tool("web_fetch", { url: "javascript:alert(1)" }, "page"), en);
  assert.equal(unsafe.card.href, undefined);

  const generic = deriveToolView(tool("TodoWrite", { todos: [] }, "ok"), en);
  assert.equal(generic.card.kind, "todo");
  assert.equal(generic.title, "Update to-do list");
  assert.equal(generic.summary, "0/0 completed");

  // A settled search or fetch with no output still shows its no-results card.
  const emptyGrep = deriveToolView(tool("Grep", { pattern: "missing" }, ""), en);
  assert.equal(emptyGrep.card.kind, "search");
  assert.equal(emptyGrep.card.total, 0);
  const emptyFetch = deriveToolView(tool("web_fetch", { url: "https://example.com" }, ""), en);
  assert.equal(emptyFetch.card.kind, "web");
  const failedFetch = deriveToolView(tool("web_fetch", { url: "https://example.com" }, "Request failed 500", "error"), en);
  assert.equal(failedFetch.card.kind, "generic");

  const unknown = deriveToolView(tool("Mystery", { x: "y" }, "ok"), en);
  assert.equal(unknown.card.kind, "generic");
  assert.equal(unknown.card.outputText, "ok");
  const emptyUnknown = deriveToolView(tool("Mystery", { x: "y" }, ""), en);
  assert.equal(emptyUnknown.card.outputText, null);

  // Codex file_change input is a JSON array of {path, kind, diff}.
  const changes = deriveToolView(tool("edit", JSON.stringify([
    { path: "a.ts", kind: "update", diff: "@@ -1 +1 @@\n-old\n+new" },
    { path: "b.ts", kind: "add", diff: "+first\n+second" },
  ]), "ok"), en);
  assert.equal(changes.card.kind, "diff");
  assert.equal(changes.card.files.length, 2);
  assert.deepEqual(changes.diffStat, { added: 3, removed: 1 });
});

test("to-do cards derive Claude Code and Codex plan arguments", () => {
  const claude = deriveToolView(tool("TodoWrite", {
    todos: [
      { content: "Read code", status: "completed" },
      { content: "Fix bug", status: "in_progress" },
      { content: "Add tests", status: "in_progress" },
      { content: "Ship", status: "pending" },
    ],
  }, "ok"), en);
  assert.equal(claude.card.kind, "todo");
  assert.equal(claude.card.done, 1);
  assert.equal(claude.card.total, 4);
  assert.equal(claude.card.activeContent, "Fix bug");
  assert.equal(claude.card.activeExtra, 1);
  assert.equal(claude.summary, "1/4 completed · Fix bug +1");

  const codex = deriveToolView(tool("update_plan", {
    plan: [
      { step: "Inspect", status: "completed" },
      { step: "Patch", status: "pending" },
    ],
  }, "ok"), en);
  assert.equal(codex.card.kind, "todo");
  assert.deepEqual(codex.card.items, [
    { content: "Inspect", status: "completed" },
    { content: "Patch", status: "pending" },
  ]);
  assert.equal(codex.summary, "1/2 completed");

  const malformed = deriveToolView(tool("todo_write", { todos: [{ content: "", status: "pending" }] }, "ok"), en);
  assert.equal(malformed.card.kind, "generic");
});

function assistantMessage(overrides = {}) {
  return {
    id: "m1",
    role: "assistant",
    status: "done",
    startedAt: 1000,
    firstTextAt: 5000,
    thinkingMs: 0,
    segments: [],
    tools: [],
    text: "",
    ...overrides,
  };
}

test("transcript groups adjacent reasoning and calls, and replies split groups", () => {
  const tools = [
    tool("Read", { file_path: "a.ts" }, "1: a", "completed", { id: "t1", group: 0 }),
    tool("Bash", { command: "ls" }, "a", "completed", { id: "t2", group: 0 }),
    tool("Edit", { file_path: "b.ts", old_string: "a", new_string: "b" }, "ok", "completed", { id: "t3", group: 1 }),
  ];
  const message = assistantMessage({
    segments: [
      { kind: "thinking", text: "look first" },
      { kind: "tools", group: 0 },
      { kind: "text", text: "Working on it." },
      { kind: "tools", group: 1 },
      { kind: "text", text: "Done." },
    ],
    tools,
    text: "Working on it.Done.",
  });
  const model = buildTranscript(message);
  assert.deepEqual(model.entries.map((entry) => entry.kind), ["group", "reply", "group", "reply"]);
  assert.equal(model.groups.length, 2);
  assert.equal(model.replies.length, 2);
  assert.deepEqual(model.groups[0].members.map((member) => member.kind), ["reasoning", "tool", "tool"]);
  assert.deepEqual(model.groups[0].summary.counts, [
    { kind: "read", count: 1 },
    { kind: "commands", count: 1 },
  ]);
  assert.equal(model.groups[0].closed, true);
  assert.deepEqual(model.groups[1].members.map((member) => member.kind), ["tool"]);
  assert.equal(model.groups[1].summary.counts[0].kind, "edit");
  assert.equal(model.runningReasoningKey, undefined);
});

test("transcript marks a trailing reasoning round running while streaming", () => {
  const message = assistantMessage({
    status: "streaming",
    segments: [{ kind: "thinking", text: "first line\nstill going" }],
  });
  const model = buildTranscript(message);
  assert.equal(model.groups.length, 1);
  assert.equal(model.groups[0].closed, false);
  assert.equal(model.runningReasoningKey, "think:0:0");
  const policy = presentationPolicyFor("detailed");
  assert.equal(groupStartsOpen(model.groups[0], policy), true);
  assert.equal(groupStartsOpen(model.groups[0], presentationPolicyFor("standard")), false);
  const turn = turnProcessState(message, model, policy, en, (s) => `${s}s`);
  assert.equal(turn.visible, false);
  assert.equal(turn.open, true);
  assert.equal(turn.live, true);
  assert.equal(turn.label, "Analyzing the request");
  assert.equal(turn.detail, "first line still going");

  // An empty trailing thinking stretch never marks an earlier round as running.
  const trailingEmpty = buildTranscript(assistantMessage({
    status: "streaming",
    segments: [{ kind: "thinking", text: "first" }, { kind: "thinking", text: "  \n " }],
  }));
  assert.equal(trailingEmpty.runningReasoningKey, undefined);
});

test("transcript handles legacy messages, orphan tools and stale running status", () => {
  const legacy = buildTranscript(assistantMessage({
    thinking: "legacy thought",
    tools: [
      tool("Bash", { command: "ls" }, "a", "completed", { id: "x" }),
      tool("Read", { file_path: "a.ts" }, "1: a", "running", { id: "y" }),
    ],
    text: "answer",
  }));
  assert.deepEqual(legacy.entries.map((entry) => entry.kind), ["group", "reply"]);
  assert.equal(legacy.groups[0].members.length, 3);
  assert.equal(legacy.groups[0].summary.total, 2);
  // A settled message never reports a lingering running tool as live.
  assert.equal(legacy.groups[0].summary.counts.some((entry) => entry.kind === "read"), true);

  const orphan = buildTranscript(assistantMessage({
    segments: [{ kind: "text", text: "hello" }],
    tools: [tool("Bash", { command: "ls" }, "a", "completed", { id: "z" })],
    text: "hello",
  }));
  assert.deepEqual(orphan.entries.map((entry) => entry.kind), ["reply", "group"]);
  assert.equal(orphan.groups[0].members[0].tool.id, "z");
});

test("turn process folds completed turns and stays open for streams and errors", () => {
  const tools = [tool("Read", { file_path: "a.ts" }, "1: a", "completed", { id: "t1", group: 0 })];
  const base = assistantMessage({
    segments: [{ kind: "tools", group: 0 }, { kind: "text", text: "answer" }],
    tools,
    text: "answer",
  });
  const policy = presentationPolicyFor("standard");

  const streaming = buildTranscript({ ...base, status: "streaming" });
  const live = turnProcessState({ ...base, status: "streaming" }, streaming, policy, en, (s) => `${s}s`);
  assert.equal(live.visible, false);
  assert.equal(live.foldable, false);
  assert.equal(live.open, true);

  const doneModel = buildTranscript(base);
  const done = turnProcessState(base, doneModel, policy, en, (s) => `${s}s`);
  assert.equal(done.foldable, true);
  assert.equal(done.open, false);
  assert.equal(done.label, "Worked for 4s");

  const manual = turnProcessState({ ...base, workOpen: true }, doneModel, policy, en, (s) => `${s}s`);
  assert.equal(manual.open, true);

  const failed = turnProcessState({ ...base, status: "error" }, doneModel, policy, en, (s) => `${s}s`);
  assert.equal(failed.foldable, false);
  assert.equal(failed.open, true);
  assert.equal(failed.label, "Failed");

  const stopped = turnProcessState({ ...base, status: "cancelled" }, doneModel, policy, en, (s) => `${s}s`);
  assert.equal(stopped.open, true);
  assert.equal(stopped.label, "Stopped");

  // A reply-only turn has no process control.
  const replyOnly = buildTranscript(assistantMessage({ segments: [{ kind: "text", text: "hi" }], text: "hi" }));
  assert.equal(turnProcessState({ ...base, segments: [], tools: [] }, replyOnly, policy, en, (s) => `${s}s`).visible, false);
});

test("turn duration measures the whole turn, not just the wait for first text", () => {
  const tools = [tool("Read", { file_path: "a.ts" }, "1: a", "completed", { id: "t1", group: 0 })];
  const message = assistantMessage({
    segments: [{ kind: "tools", group: 0 }, { kind: "text", text: "answer" }],
    tools,
    text: "answer",
    startedAt: 1000,
    firstTextAt: 2000,
    finishedAt: 61000,
    thinkingMs: 1000,
  });
  const policy = presentationPolicyFor("standard");
  const done = turnProcessState(message, buildTranscript(message), policy, en, (s) => `${s}s`);
  assert.equal(done.label, "Worked for 60s");

  // History without a measured start/end must not invent a one-second turn.
  const unmeasured = assistantMessage({
    segments: [{ kind: "tools", group: 0 }, { kind: "text", text: "answer" }],
    tools,
    text: "answer",
    startedAt: 0,
    firstTextAt: 0,
    finishedAt: 0,
    thinkingMs: 0,
  });
  assert.equal(turnProcessState(unmeasured, buildTranscript(unmeasured), policy, en, (s) => `${s}s`).label, "Worked");
});

test("path references cover relative, absolute, code-span and line forms", () => {
  const refs = findPathRefs("See src/app.ts:42:5, ./lib/a_b.py#L10-L20 and D:\\repo\\src\\a.ts:7.");
  assert.deepEqual(refs.map((ref) => [ref.path, ref.line, ref.column]), [
    ["src/app.ts", 42, 5],
    ["./lib/a_b.py", 10, 0],
    ["D:\\repo\\src\\a.ts", 7, 0],
  ]);
  // Chinese prose directly around a path still isolates the ASCII path.
  assert.deepEqual(findPathRefs("修改src/a.ts文件，位置./lib/a.py").map((ref) => ref.path), [
    "src/a.ts",
    "./lib/a.py",
  ]);
  // Bracketed/parenthesised path segments and compiler line suffixes bind the
  // whole path, not a tail fragment such as `/page.tsx`.
  assert.deepEqual(
    findPathRefs("app/[locale]/page.tsx:12:3 and src/components/(auth)/login.tsx").map((ref) => [ref.path, ref.line, ref.column]),
    [
      ["app/[locale]/page.tsx", 12, 3],
      ["src/components/(auth)/login.tsx", 0, 0],
    ],
  );
  const compiler = findPathRefs("src/app.ts(12,5): error TS2304")[0];
  assert.deepEqual([compiler.path, compiler.line, compiler.column], ["src/app.ts", 12, 5]);
  // A path with spaces binds as a whole when quoted, and a quoted command is
  // not turned into one bogus path.
  const quoted = findPathRefs('File "C:\\Program Files\\app\\main.ts", line 10');
  assert.deepEqual(quoted.map((ref) => [ref.path, ref.line]), [["C:\\Program Files\\app\\main.ts", 10]]);
  assert.equal(findPathRefs('"cat src/a.ts"').length, 0);
  // A file:// URL resolves to the file path, not a tail `/project/...`.
  const fileUrl = findPathRefs("file:///D:/project/src/a.ts:12")[0];
  assert.deepEqual([fileUrl.path, fileUrl.line], ["D:/project/src/a.ts", 12]);
  // Whole code spans accept known bare filenames and spaces, but reject code
  // identifiers and ordinary phrases.
  assert.equal(parsePathText("package.json")?.path, "package.json");
  assert.equal(parsePathText("src/my file.ts:7")?.line, 7);
  assert.equal(parsePathText("console.log"), null);
  assert.equal(parsePathText("npm test"), null);
  // URLs and prose slashes are not file references.
  assert.equal(findPathRefs("https://example.com/src/a.ts and and/or").length, 0);
  assert.equal(findPathRefs("(src/a.ts) and src/a.ts").map((ref) => ref.path).join(","), "src/a.ts,src/a.ts");

  setProjectRoot("D:\\repo");
  assert.equal(resolveProjectPath("src/app.ts"), "D:\\repo\\src\\app.ts");
  assert.equal(resolveProjectPath("C:\\other\\a.ts"), "C:\\other\\a.ts");
  setProjectRoot("");
});

test("only existing project paths are clickable", () => {
  setProjectRoot("D:\\repo");
  // Before the project file list loads nothing is clickable.
  clearKnownPaths();
  assert.equal(pathIndexReady(), false);
  assert.equal(pathExists("src/app.ts"), false);
  setKnownPaths(["src/app.ts", "D:\\repo\\src\\lib\\util.ts"]);
  assert.equal(pathIndexReady(), true);
  assert.equal(pathExists("src/app.ts"), true);
  assert.equal(pathExists("./src/lib/util.ts"), true);
  assert.equal(pathExists("d:\\repo\\src\\app.ts"), true, "Windows paths compare case-insensitively");
  assert.equal(pathExists("src"), true, "parent directories exist");
  assert.equal(pathExists("src/lib"), true);
  assert.equal(pathExists("src/missing.ts"), false);
  assert.equal(pathExists("/api/users/1"), false, "API routes are not files");
  assert.equal(pathExists("C:\\outside\\file.ts"), false);
  // A project switch clears the old index.
  setProjectRoot("D:\\other");
  assert.equal(pathIndexReady(), false);
  assert.equal(pathExists("src/app.ts"), false);
  // A truncated/failed scan cannot prove absence: plausible paths stay
  // clickable and the plugin reports truly missing targets on click.
  clearKnownPaths();
  setKnownPaths([], { complete: false });
  assert.equal(pathExists("src/not-in-truncated-list.ts"), true);
  assert.equal(pathExists("package.json"), true);
  assert.equal(pathExists("https://example.com/a.ts"), false, "URLs are never file links");
  assert.equal(pathExists(""), false);
  // Index changes report what appeared/disappeared so only affected messages repaint.
  setProjectRoot("D:\\repo");
  clearKnownPaths();
  setKnownPaths(["src/app.ts"], { complete: true });
  const unchanged = setKnownPaths(["src/app.ts"], { complete: true });
  assert.deepEqual([unchanged.added.length, unchanged.removed.length], [0, 0]);
  const changed = setKnownPaths(["src/app.ts", "src/new.ts"], { complete: true });
  assert.ok(changed.added.some((key) => key.endsWith("/src/new.ts")));
  assert.equal(changed.removed.length, 0);
  const removed = setKnownPaths(["src/new.ts"], { complete: true });
  assert.ok(removed.removed.some((key) => key.endsWith("/src/app.ts")));
  assert.equal(removed.added.length, 0);
  // `../` is not a `./` prefix and must survive for normalizePath to resolve.
  assert.equal(resolveProjectPath("../src/a.ts"), "D:\\repo\\..\\src\\a.ts");
  setProjectRoot("");
});

test("changed-file labels use the shortest unique path suffix", () => {
  assert.deepEqual(
    shortenPathLabels(["README.md", "src/app.ts", "docs/guide.md"]),
    ["README.md", "app.ts", "guide.md"],
  );
  assert.deepEqual(
    shortenPathLabels(["src/a/index.ts", "src/b/index.ts", "README.md"]),
    ["a/index.ts", "b/index.ts", "README.md"],
  );
  assert.deepEqual(
    shortenPathLabels(["x/src/index.ts", "y/src/index.ts", "src/other.ts"]),
    ["x/src/index.ts", "y/src/index.ts", "other.ts"],
  );
  // Windows separators are preserved in labels; duplicates still differ.
  assert.deepEqual(
    shortenPathLabels(["a\\util.ts", "b\\util.ts"]),
    ["a\\util.ts", "b\\util.ts"],
  );
  // Identical paths cannot be disambiguated; they simply keep their full text.
  assert.deepEqual(shortenPathLabels(["src/a.ts", "src/a.ts"]), ["src/a.ts", "src/a.ts"]);
});
