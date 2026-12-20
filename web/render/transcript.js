/**
 * Transcript view model for one assistant turn, following dsh's
 * `ui-chat` conversation-node rules (`process-groups.ts`, `step-process.ts`,
 * `presentation-policy.ts`).
 *
 * The plugin's persisted `Message` is already linear (`segments` in transcript
 * order), so this module does the same job as dsh's group builder in one pass:
 *
 *  - adjacent reasoning blocks and tool calls join one process group;
 *  - a reply ends the current group and stands outside it (all replies stay
 *    visible when the turn's process collapses, as dsh's default does);
 *  - every group carries a ranked activity summary and a closed/open state;
 *  - the turn-level control folds completed process groups and reports the
 *    duration or failure, while a running turn stays open.
 *
 * Pure module: no DOM; DOM rendering lives in app.js.
 */

import { processActivity, reasoningText, groupHeader } from "./activity.js";

function isEmptyReasoning(text) {
  return reasoningText(text).trim() === "";
}

/**
 * Build the ordered entries of one assistant message.
 * @param {object} message - plugin Message record.
 * @returns {{ entries: object[], groups: object[], replies: object[],
 *   streaming: boolean, runningReasoningKey: string | undefined }}
 */
export function buildTranscript(message) {
  const streaming = message?.status === "streaming";
  const segments = Array.isArray(message?.segments) ? message.segments : [];
  const allTools = Array.isArray(message?.tools) ? message.tools : [];
  const entries = [];
  const coveredTools = new Set();
  let group = null;
  let groupSeq = 0;
  let replySeq = 0;
  let lastReasoningMember = null;
  let lastSegmentKind = "";
  let lastReasoningSegment = -1;

  const openGroup = (key) => {
    if (!group) {
      group = {
        kind: "group",
        key: `group:${key}`,
        members: [],
        tools: [],
        reasoningTexts: [],
        memberSeq: 0,
        closed: false,
      };
      entries.push(group);
    }
    return group;
  };

  const flushGroup = (closed) => {
    if (!group) return;
    group.closed = closed;
    group = null;
  };

  const pushReasoning = (key, segmentIndex, text) => {
    if (isEmptyReasoning(text)) return null;
    const target = openGroup(`s${segmentIndex}`);
    const member = {
      kind: "reasoning",
      key: `think:${segmentIndex}:${target.memberSeq++}`,
      text,
      running: false,
    };
    target.members.push(member);
    target.reasoningTexts.push(text);
    lastReasoningMember = member;
    return member;
  };

  const pushTool = (segmentIndex, tool, index) => {
    const target = openGroup(`s${segmentIndex}`);
    const key = tool?.id ? `tool:${tool.id}` : `tool:i${segmentIndex}:${index}`;
    target.members.push({ kind: "tool", key, tool });
    target.tools.push(tool);
  };

  if (segments.length > 0) {
    // Index calls by their group once: a filter per tools segment was
    // O(segments × tools) on every streaming delta of a tool-heavy turn.
    const toolsByGroup = new Map();
    const looseTools = [];
    for (const tool of allTools) {
      const group = tool?.group;
      if (Number.isFinite(group)) {
        let list = toolsByGroup.get(group);
        if (!list) {
          list = [];
          toolsByGroup.set(group, list);
        }
        list.push(tool);
      } else {
        looseTools.push(tool);
      }
    }
    const seenToolGroups = new Set();
    for (let index = 0; index < segments.length; index += 1) {
      const segment = segments[index];
      const kind = segment?.kind;
      lastSegmentKind = kind;
      if (kind === "thinking") {
        if (pushReasoning(`think:${index}`, index, segment.text || "") !== null) {
          lastReasoningSegment = index;
        }
      } else if (kind === "tools") {
        const groupId = segment.group ?? null;
        if (seenToolGroups.has(groupId)) continue;
        seenToolGroups.add(groupId);
        const tools = groupId == null
          ? looseTools
          : Number.isFinite(groupId)
            ? toolsByGroup.get(groupId) || []
            : allTools.filter((tool) => tool?.group === groupId);
        for (let toolIndex = 0; toolIndex < tools.length; toolIndex += 1) {
          const tool = tools[toolIndex];
          pushTool(index, tool, toolIndex);
          coveredTools.add(tool);
        }
      } else if (kind === "text") {
        const text = segment.text || "";
        if (text.trim() === "") continue;
        flushGroup(true);
        entries.push({
          kind: "reply",
          key: `reply:${index}`,
          text,
          index: replySeq++,
        });
      }
    }
    flushGroup(!streaming);

    // Calls with no tools segment (a result whose call was never seen, or a
    // missing group): draw them as a trailing process group.
    const orphans = allTools.filter((tool) => !coveredTools.has(tool));
    if (orphans.length > 0) {
      const target = openGroup("orphans");
      for (let index = 0; index < orphans.length; index += 1) {
        const tool = orphans[index];
        target.members.push({
          kind: "tool",
          key: tool?.id ? `tool:${tool.id}` : `tool:o${index}`,
          tool,
        });
        target.tools.push(tool);
      }
      flushGroup(!streaming);
    }

    // A reply whose stretches lost their text segment keeps the answer visible.
    const hasTextEntry = entries.some((entry) => entry.kind === "reply" && entry.text.trim() !== "");
    if (message?.text && message.text.trim() !== "" && !hasTextEntry) {
      entries.push({ kind: "reply", key: "reply:fallback", text: message.text, index: replySeq++ });
    }
  } else {
    // Legacy transcripts saved before `segments` existed.
    if (message?.thinking && !isEmptyReasoning(message.thinking)) {
      pushReasoning("think:legacy", -1, message.thinking);
    }
    if (allTools.length > 0) {
      const target = openGroup("legacy");
      for (let index = 0; index < allTools.length; index += 1) {
        const tool = allTools[index];
        target.members.push({
          kind: "tool",
          key: tool?.id ? `tool:${tool.id}` : `tool:l${index}`,
          tool,
        });
        target.tools.push(tool);
      }
    }
    flushGroup(!streaming);
    if (message?.text && message.text.trim() !== "") {
      entries.push({ kind: "reply", key: "reply:legacy", text: message.text, index: replySeq++ });
    }
  }

  // Mark only the trailing reasoning block as running while the turn streams
  // and the model is still thinking (no tool/text after it).
  if (
    streaming
    && lastSegmentKind === "thinking"
    && lastReasoningSegment === segments.length - 1
    && lastReasoningMember
  ) {
    lastReasoningMember.running = true;
  }

  const groups = [];
  const replies = [];
  for (const entry of entries) {
    if (entry.kind === "group") {
      let effectiveTools = entry.tools;
      if (!streaming && entry.tools.some((tool) => tool?.status === "running")) {
        effectiveTools = entry.tools.map((tool) => (tool?.status === "running" ? { ...tool, status: "completed" } : tool));
      }
      entry.effectiveTools = effectiveTools;
      // A closed group's header never shows live detail; skipping its
      // reasoning scan keeps a long settled reasoning round from being
      // re-parsed on every later streaming delta.
      entry.summary = processActivity(effectiveTools, {
        reasoningTexts: entry.closed ? undefined : entry.reasoningTexts,
        streaming,
      });
      entry.hasRunning = entry.summary.running !== undefined;
      entry.hasError = effectiveTools.some((tool) => tool?.status === "error");
      groups.push(entry);
    } else {
      replies.push(entry);
    }
  }

  return {
    entries,
    groups,
    replies,
    streaming,
    runningReasoningKey: lastReasoningMember?.running ? lastReasoningMember.key : undefined,
  };
}

/**
 * Resolve the turn-level process control from the message and its groups.
 * @param {object} message - plugin Message record.
 * @param {object} model - result of {@link buildTranscript}.
 * @param {object} policy - result of `presentationPolicyFor`.
 * @param {function(string, object=): string} t - translator.
 * @param {function(number): string} formatDuration - adaptive duration format.
 * @returns {{ visible: boolean, foldable: boolean, open: boolean, live: boolean,
 *   label: string, detail: string, activity: string, workMs: number }}
 */
export function turnProcessState(message, model, policy, t, formatDuration) {
  const hasGroups = model.groups.length > 0;
  if (!hasGroups) {
    return { visible: false, foldable: false, open: true, live: false, label: "", detail: "", activity: "thinking", workMs: 0 };
  }
  const status = message?.status || "done";
  const streaming = status === "streaming";
  const stopped = status === "cancelled";
  const failed = status === "error";
  const foldable = policy.foldCompletedTurns && !streaming && !stopped && !failed;
  let open;
  if (streaming || stopped || failed) open = true;
  else if (typeof message.workOpen === "boolean") open = message.workOpen;
  else open = !policy.foldCompletedTurns;

  // The turn's total working time runs from the start of the turn to its
  // completion. `firstTextAt` only marks the first reply, so using it as the
  // end made a long tool-running turn report the second before its first text
  // arrived; it is a fallback for older records without `finishedAt`.
  const started = Number(message?.startedAt) || 0;
  const finished = Number(message?.finishedAt) || 0;
  const firstText = Number(message?.firstTextAt) || 0;
  let workMs = 0;
  if (started > 0) {
    if (finished > started) workMs = finished - started;
    else if (firstText > started) workMs = firstText - started;
    else if (message?.thinkingMs) workMs = message.thinkingMs;
  }

  // While the turn runs, a still-open trailing group names the live activity
  // and its concrete detail (dsh's group header). Once the answer has taken
  // over, the control reports elapsed time.
  const activeGroup = streaming ? [...model.groups].reverse().find((entry) => !entry.closed) : null;
  let label;
  let detail = "";
  let activity = "thinking";
  let live = false;
  if (streaming && activeGroup) {
    const header = groupHeader(activeGroup.summary, t, {
      closed: false,
      liveProcessDetail: policy.liveProcessDetail,
    });
    label = header.label;
    detail = header.detail;
    activity = header.activity;
    live = true;
  } else if (streaming) {
    const seconds = Math.max(1, Math.round((workMs || 0) / 1000));
    label = workMs > 0 ? t("msg.workedFor", { duration: formatDuration(seconds) }) : t("msg.worked");
    activity = "thinking";
  } else if (stopped) {
    label = t("msg.stopped");
  } else if (failed) {
    label = t("msg.failed");
  } else {
    const seconds = Math.max(1, Math.round((workMs || 0) / 1000));
    label = workMs > 0
      ? t("msg.workedFor", { duration: formatDuration(seconds) })
      : t("msg.worked");
  }

  // dsh renders TurnProcessNodeView only after the Turn closes. While the turn
  // is open the process-group header already names the live activity, so a
  // turn-level control here would repeat the same label and detail above and
  // below the groups.
  return {
    visible: !streaming,
    foldable,
    open,
    live,
    label,
    detail,
    activity,
    workMs,
  };
}

/**
 * Whether one process group's body starts open under the presentation policy.
 * A running trailing group opens when the policy exposes running bodies; every
 * closed group starts collapsed (dsh's Standard group table).
 * @param {object} group - transcript group.
 * @param {object} policy - presentation policy.
 * @returns {boolean}
 */
export function groupStartsOpen(group, policy) {
  return !group.closed && policy.runningGroupsOpen === true;
}
