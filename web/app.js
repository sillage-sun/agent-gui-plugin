/**
 * Agent GUI's page. It talks to the plugin's Rust code (`src/lib.rs`) only
 * through `openidea.postMessage` / `openidea.onMessage`; it has no network
 * and no IDE API of its own.
 *
 * A conversation is a tab. The page opens as many as it likes, each with its
 * own chat, agent, provider, model, permission, thinking level, draft and
 * attachments; only the tab on screen drives the shared composer.
 *
 * Protocol, page → plugin:
 *   {op:"ready"}                                    ask for the snapshot
 *   {op:"send", text, agent, provider?, permission, model, thinking, chatId?}
 *                                                   start a turn (chatId: that chat)
 *   {op:"cancel", chatId?}                          stop a turn (chatId: that chat)
 *   {op:"tab-chat", tab, id?, replace?, index?, agent?, permission?, model?, thinking?}
 *                                                   fill a tab (a named chat, or a fresh one)
 *   {op:"tab-focus", id}                            make that chat the one the panel restores
 *   {op:"tab-close", id}                            forget a tab's chat (the turn keeps running)
 *   {op:"open-chat", id} | {op:"delete-chat", id} | {op:"delete-chats", ids} | {op:"rename-chat", id, title}
 *   {op:"files"}                                    list project files for @-mentions
 *   {op:"open", path, line, column}                  open a file reference
 *   {op:"prefs", agent?, permission?, model?, provider?, thinking?}  remember the panel's choices
 *   {op:"set-notify", enabled} | {op:"set-default-permission", permission} | {op:"set-work-details", mode}
 *                                                   Settings › General preferences
 *   {op:"refresh-agents"}                           re-probe installed CLIs
 *   {op:"reapprove", agent}                         probe now to raise the host's executable-approval prompt; opens Settings › Plugins if still refused
 *   {op:"permissions"}                              open Settings › Plugins › permissions
 *   {op:"setup", agent}                             show an install command
 *   {op:"open-url", url}                            open documentation
 *   {op:"attach-ack", seq}                          a composer action was applied; stop replaying it
 *
 * plugin → page:
 *   {op:"snapshot", project, agent, permission, models, active, tabs, chats, chat, agents, locale, running, runningChats, notifyOnFinish, defaultPermission, workDetails}
 *   {op:"tab-chat", tab, chat}                      a tab's conversation
 *   {op:"accepted", chatId, userId, messageId, agent, permission}
 *   {op:"stream", chatId, messageId, deltas:[{kind,text}], tools?:[{op,tool}], changes?}
 *   {op:"done", chatId, messageId, status, error}
 *   {op:"title", chatId, title}                      a model-written title replaced the fallback
 *   {op:"files", files:[absolute paths]}
 *   {op:"toast", level, text}
 *   {op:"insert", text, seq}                         add text to the composer (a code selection)
 *   {op:"selection", path, startLine, endLine, seq}  attach a selected file line range as a chip
 *   {op:"attach", paths:[absolute], seq}             attach file paths as chips (project tree)
 *   {op:"focus"}                                     focus the composer
 *   {op:"new-chat"}                                  start a fresh chat in the tab on screen
 */
import {
  escapeHtml,
  createPathLink,
  fillPathLinks,
  MarkdownView,
  renderMarkdownInto,
  setProjectRoot,
} from "./markdown.js";
import { clearKnownPaths, pathExists, setKnownPaths, shortenPathLabels } from "./paths.js";
import { applyTranslations, getLocale, setLocale, t } from "./i18n.js";
import { agentIcon } from "./icons.js";
import { codeDialog, confirmDialog, promptDialog, textDialog } from "./dialog.js";
import { patchList, resetList } from "./core/list.js";
import {
  groupHeader,
  presentationPolicyFor,
  reasoningPreview,
  reasoningText,
  toolActivity,
} from "./render/activity.js";
import {
  DIFF_MAX_LINES,
  READ_MAX_LINES,
  SEARCH_MAX_LINES,
  deriveToolView,
} from "./render/tools.js";
import { buildTranscript, groupStartsOpen, turnProcessState } from "./render/transcript.js";

const $ = (id) => document.getElementById(id);

const els = {
  panes: $("panes"),
  paneTemplate: $("pane-template"),
  banner: $("banner"),
  bannerText: $("banner-text"),
  bannerClose: $("banner-close"),
  input: $("input"),
  inputMirror: $("input-mirror"),
  composer: document.querySelector("footer.composer"),
  expandBtn: $("expand-btn"),
  expandIcon: $("expand-icon"),
  collapseIcon: $("collapse-icon"),
  send: $("send"),
  sendIcon: $("send-icon"),
  stopIcon: $("stop-icon"),
  agentBtn: $("agent-btn"),
  agentIcon: $("agent-icon"),
  agentMenu: $("agent-menu"),
  agentPicker: $("agent-picker"),
  comboPicker: $("combo-picker"),
  permissionPicker: $("permission-picker"),
  thinkingPicker: $("thinking-picker"),
  usagePill: $("usage-pill"),
  usagePillText: $("usage-pill-text"),
  speedPill: $("speed-pill"),
  speedPillText: $("speed-pill-text"),
  usagePanel: $("usage-panel"),
  usageBody: $("usage-body"),
  usageClose: $("usage-close"),
  history: $("history"),
  historyList: $("history-list"),
  historySelect: $("history-select"),
  historyDeleteSelected: $("history-delete-selected"),
  historySelectedCount: $("history-selected-count"),
  settings: $("settings"),
  agentList: $("agent-list"),
  providerList: $("provider-list"),
  aboutList: $("about-list"),
  generalList: $("general-list"),
  providerForm: $("provider-form"),
  providerEdit: $("provider-edit"),
  providerEditTitle: $("provider-edit-title"),
  providerEditBack: $("provider-edit-back"),
  // The settings page's sidebar and its sections.
  navAgents: $("nav-agents"),
  navProviders: $("nav-providers"),
  navGeneral: $("nav-general"),
  navCommit: $("nav-commit"),
  navConfig: $("nav-config"),
  navAbout: $("nav-about"),
  paneAgents: $("pane-agents"),
  paneProviders: $("pane-providers"),
  paneGeneral: $("pane-general"),
  paneCommit: $("pane-commit"),
  paneConfig: $("pane-config"),
  paneAbout: $("pane-about"),
  configExport: $("config-export"),
  configImport: $("config-import"),
  configSummary: $("config-summary"),
  commitAgentPicker: $("commit-agent-picker"),
  commitProviderPicker: $("commit-provider-picker"),
  commitModelPicker: $("commit-model-picker"),
  commitPrompt: $("commit-prompt"),
  commitSave: $("commit-save"),
  providerAdd: $("provider-add"),
  providerName: $("provider-name"),
  providerFormatPicker: $("provider-format-picker"),
  providerExtraFormats: $("provider-extra-formats"),
  providerUrl: $("provider-url"),
  providerKey: $("provider-key"),
  providerKeyHint: $("provider-key-hint"),
  providerKeyToggle: $("provider-key-toggle"),
  providerFetch: $("provider-fetch"),
  providerFetchError: $("provider-fetch-error"),
  providerModels: $("provider-models"),
  providerModelsEmpty: $("provider-models-empty"),
  providerModelsCount: $("provider-models-count"),
  providerModelAdd: $("provider-model-add"),
  providerSave: $("provider-save"),
  toasts: $("toasts"),
  permissionDialog: $("permission-dialog"),
  permissionToolName: $("permission-tool-name"),
  permissionProject: $("permission-project"),
  permissionDetail: $("permission-detail"),
  permissionAllowOnce: $("permission-allow-once"),
  permissionAllowSession: $("permission-allow-session"),
  permissionAllowProject: $("permission-allow-project"),
  permissionDeny: $("permission-deny"),
  permissionSwitch: $("permission-switch"),
  permissionSwitchList: $("permission-switch-list"),
  mention: $("mention"),
  mentionList: $("mention-list"),
  filebar: $("filebar"),
  // The pre-execution queue: turns typed during a turn wait here (shown as a
  // tab of the status panel).
  statusPanel: $("status-panel"),
  statusTabs: $("status-tabs"),
  statusContent: $("status-content"),
  refreshAll: $("refresh-all"),
  agentListHint: $("agent-list-hint"),
  // The conversation tabs: one pane per tab, all mounted, one on screen.
  chatTabsRow: $("chat-tabs-row"),
  chatTabList: $("chat-tab-list"),
  appTitle: document.querySelector("header.page-head .page-title"),
};

/** Permission modes, least to most access: the order the composer picker and
 * the permission dialog's "switch to a higher mode" choices follow. */
const PERMISSION_MODES = ["chat", "ask", "workspace-write", "full"];

const state = {
  ready: false,
  project: "",
  agents: [],
  models: {},
  providerList: [],
  providers: {},
  /** The API format each agent sends its provider over, when the user picked
   * one by hand. Empty means the provider's primary format, which is what an
   * untouched setup does; only an agent whose CLI parses more than one format
   * can be switched. */
  apiFormats: {},
  chats: [],
  /** The chat list selection: the chat the *shown* tab is showing. */
  activeChatId: null,
  /** Whether the stored tab strip has been rebuilt for the current project. */
  tabsRestored: false,
  /** Defaults applied to a new tab: last agent, permission and thinking. */
  agent: "",
  permission: "workspace-write",
  model: "",
  thinking: "medium",
  files: null,
  /** Project whose file list was requested, so a snapshot does not ask again. */
  filesProject: "",
  /** Signature of the last loaded file list: unchanged refreshes skip a DOM repaint. */
  filesSignature: null,
  /** Whether the last file list is the whole project (not truncated/failed). */
  filesComplete: null,
  filesPending: false,
  /** Pending debounced refresh of the file list after a turn may have changed it. */
  filesRefreshTimer: 0,
  mention: { open: false, query: "", items: [], index: 0 },
  /** The last composer-action `seq` applied, so a replayed IDE command (the
   * plugin re-sends it on `ready` until acknowledged) is not inserted twice. */
  lastComposeSeq: 0,
  locale: "en",
  /** Versions offered per agent (from `versions`). */
  versionChoices: {},
  /** Published versions delivered by the snapshot (persisted on the plugin side). */
  versionCache: {},
  /** The agent with a job in flight, if any. */
  jobAgent: null,
  jobKind: null,
  jobLine: "",
  /** When the current job started (ms), so the card can show elapsed time. */
  jobStartedAt: 0,
  /** True once a job was sent but its first reply has not arrived yet; the
   * card shows the spinner immediately instead of waiting for the plugin. */
  jobStarting: false,
  /** Versions already requested this session, so opening settings does not refetch. */
  versionsRequested: {},
  /** Agents whose version list is being refreshed (a manual click). */
  versionRefreshing: {},
  /** Agents whose version list has come back (even when it is empty). */
  versionLoaded: {},
  /** Why an agent's version list could not be fetched, per agent. */
  versionErrors: {},
  /** Whether the agent menu is open. */
  agentMenuOpen: false,
  /** Whether the settings page is showing. */
  settingsOpen: false,
  /** Which rail section the settings page is on (`agents`, `providers`,
   * `general`, `commit`, `config`, `about`). The secondary provider form is
   * not a section: it replaces the content column while the rail stays on
   * `providers`. */
  settingsSection: "agents",
  /** The model rows of the form being edited (the source of truth while open). */
  editingModels: [],
  /** Whether a finished turn raises a host notification (Settings › General). */
  notifyOnFinish: true,
  /** Default permission for new conversations (Settings › General). */
  defaultPermission: "workspace-write",
  /** Transcript detail level for work steps: "detailed" (default) or "standard". */
  workDetails: "detailed",
  /** Commit-message generation settings (Settings › Commit). */
  commitConfig: { agent: "", provider: "", model: "", prompt: "" },
  /** The provider id whose models are being fetched, if any. */
  fetchingModels: null,
  fetchModelsRequest: 0,
  /** A request waiting for the user to approve its API host from the
   * notification button; its result carries this request id. */
  fetchModelsPending: 0,
  /** Bumped whenever the provider edit form is opened or closed, so a late
   * fetch reply can tell the form it belongs to is still the current one. */
  providerFormToken: 0,
  /** The form token of the fetch in flight; a reply is accepted when it still
   * equals `providerFormToken`. */
  fetchModelsToken: 0,
  /** Timer that unsticks the "fetch models" button if no answer arrives. */
  fetchModelsTimer: 0,
  /** Set when Show was clicked before the saved key arrived. */
  revealAfterLoad: false,
  /** True once the key field was edited, so Save may replace the stored key. */
  keyDirty: false,
  /** Whether the usage breakdown is open. */
  usageOpen: false,
  /** History page: whether rows are being ticked, and which ones. */
  historySelecting: false,
  historySelected: new Set(),
  /** Whether the header's "refresh everything" action is still running. */
  refreshAllRunning: false,
  /** Set when the agent list changed while the settings page was hidden. */
  agentsDirty: false,
  /** The signature of the agent list as last drawn, so an unchanged state skips
   * the rebuild. */
  agentListSignature: "",
  /** Set when the history list changed while the history page was hidden. */
  historyDirty: false,
  /** The running turn's usage and start time, for the live speed figure. */
  liveUsage: null,
  liveStartedAt: 0,
  /** The interval that repaints the pill while a turn runs. */
  speedTimer: 0,
};

const post = (message) => {
  if (window.openidea) window.openidea.postMessage(JSON.stringify(message));
};

/** Image bytes served by the plugin for stored message attachments, keyed by
 * their plugin-directory path. A failed load is remembered in
 * `attachmentDataErrors` so the bubble can show an error and retry instead of
 * requesting it forever in a render loop. */
const attachmentDataCache = new Map();
const attachmentDataPending = new Set();
const attachmentDataErrors = new Map();
/** Loaded attachment data URLs can hold megabytes of base64 each. Keeping an
 * unbounded cache for the life of the page pinned every image ever viewed,
 * even after its chat was closed or the project changed. A modest LRU window
 * is enough to serve snapshot merges and bubble repaints; older entries are
 * simply requested again if a closed chat is reopened. */
const ATTACHMENT_CACHE_LIMIT = 64;

function rememberAttachmentData(path, dataUrl) {
  if (!path || !dataUrl) return;
  // Re-inserting moves the entry to the newest position for LRU eviction.
  attachmentDataCache.delete(path);
  attachmentDataCache.set(path, dataUrl);
  while (attachmentDataCache.size > ATTACHMENT_CACHE_LIMIT) {
    const oldest = attachmentDataCache.keys().next().value;
    if (oldest === undefined) break;
    attachmentDataCache.delete(oldest);
  }
}

function rememberAttachmentError(path, error) {
  if (!path) return;
  attachmentDataErrors.delete(path);
  attachmentDataErrors.set(path, error || "");
  while (attachmentDataErrors.size > ATTACHMENT_CACHE_LIMIT) {
    const oldest = attachmentDataErrors.keys().next().value;
    if (oldest === undefined) break;
    attachmentDataErrors.delete(oldest);
  }
}

/** Normalize a stored or optimistic attachment into the shape the bubble uses. */
function normalizeMessageAttachments(rawList) {
  if (!Array.isArray(rawList)) return [];
  const out = [];
  for (const raw of rawList) {
    if (!raw || typeof raw !== "object") continue;
    const mime = typeof raw.mime === "string" ? raw.mime : "";
    const image = raw.image === true || raw.kind === "image" || mime.toLowerCase().startsWith("image/");
    const path = typeof raw.path === "string" ? raw.path : "";
    const name = typeof raw.name === "string" ? raw.name : "";
    let dataUrl = typeof raw.dataUrl === "string" ? raw.dataUrl : "";
    if (!dataUrl && path) dataUrl = attachmentDataCache.get(path) || "";
    if (!name && !path && !dataUrl) continue;
    const failed = !dataUrl && Boolean(path) && attachmentDataErrors.has(path);
    out.push({
      kind: image ? "image" : "file",
      name,
      mime,
      path,
      dataUrl,
      failed,
      error: failed ? attachmentDataErrors.get(path) || "" : "",
    });
  }
  return out;
}

/** Turn the composer's pending byte attachments into optimistic bubble items. */
function localMessageAttachments(attachments) {
  if (!Array.isArray(attachments)) return [];
  return attachments.map((item) => {
    const mime = String(item.mime || "application/octet-stream");
    const image = mime.toLowerCase().startsWith("image/");
    const data = String(item.data || "");
    const dataUrl =
      typeof item.dataUrl === "string" && item.dataUrl
        ? item.dataUrl
        : image && data
          ? `data:${mime};base64,${data}`
          : "";
    const path = typeof item.path === "string" ? item.path : "";
    return {
      kind: image ? "image" : "file",
      name: String(item.name || t(image ? "attachments.image" : "attachments.file")),
      mime,
      path,
      dataUrl,
      failed: item.failed === true,
      error: typeof item.error === "string" ? item.error : "",
    };
  });
}

/** The text a user bubble shows (never the generated attachment reference lines). */
function userDisplayText(message) {
  if (!message) return "";
  if (typeof message.displayText === "string") return message.displayText;
  return message.text || "";
}

/** Ask the plugin to load a stored image attachment's bytes on demand. */
function ensureAttachmentImage(attachment) {
  if (!attachment || attachment.kind !== "image" || attachment.dataUrl || attachment.failed) return;
  const path = attachment.path || "";
  if (!path) return;
  if (attachmentDataCache.has(path)) {
    const cached = attachmentDataCache.get(path);
    if (cached) attachment.dataUrl = cached;
    return;
  }
  if (attachmentDataPending.has(path)) return;
  attachmentDataPending.add(path);
  post({ op: "attachment-data", path, mime: attachment.mime || "" });
}

/** Marks an image attachment that the browser could not decode as failed, so
 * the bubble shows its retry placeholder instead of a broken image icon. */
function failAttachmentImage(node, message, attachment, error) {
  const path = attachment.path || "";
  attachment.dataUrl = "";
  attachment.failed = true;
  attachment.error = error || "";
  if (path) {
    attachmentDataCache.delete(path);
    rememberAttachmentError(path, attachment.error);
  }
  node.paintedAttachments = "";
  renderUserAttachments(node, message);
}

/** Clears a failed load so the bubble's placeholder can ask the plugin again. */
function retryAttachmentImage(node, message, attachment) {
  const path = attachment.path || "";
  if (!path) return;
  attachment.failed = false;
  attachment.error = "";
  attachmentDataErrors.delete(path);
  attachmentDataCache.delete(path);
  attachmentDataPending.delete(path);
  ensureAttachmentImage(attachment);
  node.paintedAttachments = "";
  renderUserAttachments(node, message);
}

// ------------------------------------------------------------- transcripts

/** One conversation tab. The page keeps as many as the user opens, each with
 * its own chat, transcript, DOM cache and reveal queue, so a tab behind
 * another keeps streaming, folding and scrolling while it is off screen.
 *
 * Every tab also carries the choices that shape its next turn — agent,
 * provider, model, permission, thinking — plus its unsent draft and attached
 * files. That is what keeps a tab's picks its own: switching between tabs
 * swaps both the transcript above the composer and the picks inside it.
 *
 * The composer itself is a single set of controls under the panes, not one per
 * tab: a tab is a conversation, and the controls always edit the one on
 * screen. `controller` is that binding — the functions that read and write the
 * shown tab's picks. */
function createPane(id) {
  const frag = els.paneTemplate.content.cloneNode(true);
  const root = frag.querySelector(".chat-pane");
  const pane = {
    id,
    /** The tab's mounted DOM: the pane, transcript, empty state and jump chip. */
    root,
    el: frag.querySelector(".messages"),
    jump: frag.querySelector(".jump-btn"),
    empty: frag.querySelector(".chat-empty"),
    emptyIcon: frag.querySelector(".chat-empty-icon"),
    emptyName: frag.querySelector(".chat-empty-name"),
    emptyAgentSignature: "",
    /** The tab's conversation, once the plugin answered for it. */
    chat: null,
    activeChatId: null,
    messages: [],
    runningMessageId: null,
    /** The turn the user just stopped: `accepted` must not flip the composer
     * back to Stop when it lands a moment later. */
    stopping: "",
    pending: null,
    stickToBottom: true,
    seq: 0,
    liveUsage: null,
    liveStartedAt: 0,
    liveRate: freshLiveRate(),
    nodes: new Map(),
    renderQueued: false,
    renderForce: false,
    renderScheduled: false,
    /** The picks that shape this tab's next turn. */
    agent: state.agent,
    provider: "",
    /** The API format this tab's agent talks over for its provider, when the
     * user picked one by hand (`""`: the provider's primary format). */
    apiFormat: "",
    model: "",
    permission: state.defaultPermission,
    thinking: state.thinking,
    /** Unsent text and attached files travel with their tab. Text references
     * (`path` and `path` (line N)) live inline in the draft at the caret they
     * were inserted at; `attached` holds only pasted/dropped image and file
     * bytes (`{kind:"image", …}` or `{kind:"file", …}`). */
    draft: "",
    attached: [],
    /** The exact code of each inline selection token in the draft, keyed by
     * the token text. The composer renders the compact file+line chip; the
     * turn sent to the agent carries this selected text as a code block. */
    selectionTexts: new Map(),
    /** Inline path/selection chips displayed with a short file name, keyed by
     * the token text, mapped to the absolute token the agent receives. */
    pathRefs: new Map(),
    /** Mappings of inline chips removed from the draft, keyed by token text so
     * a native undo (Ctrl+Z) that restores the token also restores its target
     * file and selected code. */
    refHistory: new Map(),
    /** The chat's latest task list and subagent list (from the snapshot and
     * live stream updates), and the combined status panel's open state. */
    todos: [],
    subagents: [],
    /** Which status-panel tab is selected (`todo`, `subagent`, `changes`) and
     * whether its content is open. Empty `statusTab` follows the first present
     * tab. */
    statusTab: "",
    statusOpen: false,
    /** Turns typed while this tab's own turn runs: sent one by one as it ends.
     * Each is `{ id, text, attachments }`, `text` already expanded with the
     * selected code and attachments to materialise. */
    queue: [],
    /** A queued branch rewrite restored to the composer by `editQueued`:
     * `{ rewriteFrom, carryAttachments }`. The next send/enqueue consumes it so
     * editing a queued rewrite still replaces its old branch and keeps its
     * attachments. */
    pendingRewrite: null,
    /** A turn typed before this tab got its chat, waiting for that answer. */
    queued: null,
    /** True while a `tab-chat` answer is still on its way for this pane. */
    expectChat: false,
    /** The chat id the newest in-flight `tab-chat` request targets; a newer
     * request replaces it rather than the still-displayed chat id. */
    pendingChatId: "",
    /** Tool-permission requests from this tab's running CLI, oldest first. */
    permissionRequests: [],
  };
  els.panes.appendChild(frag);
  // A <template>'s content is not part of the document, so `applyTranslations()`
  // never reached it: the new tab's empty state would show blank labels until
  // the next locale change. Translate this pane once it is mounted.
  applyTranslations(pane.root);
  mountPane(pane);
  return pane;
}

/** Wires one tab's own DOM: the transcript follows the reader, and the "jump to
 * latest" chip re-arms the follow. Every tab goes through here — the first tab
 * and every tab added later — because a tab wired only in `bootstrapPane` left
 * the second and later tabs with a jump button that did nothing and a scroll
 * position that never stopped the follow. */
function mountPane(pane) {
  installTranscriptClicks(pane);
  pane.el.addEventListener("scroll", () => {
    pane.stickToBottom = nearBottom(pane);
    updateJumpBtn(pane);
  });
  pane.jump.addEventListener("click", () => {
    pane.stickToBottom = true;
    scrollToBottom(true, pane);
  });
}

/** Which tab's conversation is on screen. Empty until the first tab is built
 * at startup. */
let shownPane = null;

/** The open tabs, in strip order. The first is always the panel's chat. */
const panes = [];

/** Counter for tab ids; unique for the lifetime of the page. */
let tabSeq = 0;

/** The pane a plugin message belongs to, by its chat id: the tab carrying that
 * chat, else the tab on screen (or the first). A turn therefore always lands in
 * its own transcript, and a chat no tab shows is reported as `null` so the
 * history list can mark it instead. */
function paneForChat(chatId) {
  if (!chatId) return shownPane || panes[0];
  return panes.find((pane) => pane.activeChatId === chatId) || null;
}

/** Kept for the call sites that read as "the pane this event belongs to"; it is
 * the same lookup, and one function keeps the rule in one place. */
const paneForEvent = paneForChat;

/** The tab a stream/done event belongs to. Prefer the chat id, then the
 * assistant message id: a `done` that raced a tab-chat answer or lost its
 * `accepted` still clears the tab showing that turn instead of leaving the
 * Stop button (and "Thinking…") stuck with no process behind it. */
function paneForTurnEvent(message) {
  if (message.chatId) {
    const pane = panes.find((tab) => tab.activeChatId === message.chatId);
    if (pane) return pane;
  }
  if (message.messageId) {
    const pane = panes.find((tab) => tab.messages.some((m) => m.id === message.messageId));
    if (pane) return pane;
  }
  if (!message.chatId) return shownPane || panes[0] || null;
  return null;
}

// ---------------------------------------------------------------- icons

/** Icons are OpenIDEA's own "expui" set (Apache-2.0; see OpenIDEA's
 * THIRD_PARTY_LICENSES.md), inlined in their monochrome form and drawn with
 * currentColor so the panel's glyphs match the IDE's toolbars exactly. */
const ICONS = {
  file: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="2" y="12" width="8" height="1" rx="0.5" fill="currentColor"/><rect x="2" y="6" width="8" height="1" rx="0.5" fill="currentColor"/><rect x="2" y="9" width="12" height="1" rx="0.5" fill="currentColor"/><rect x="2" y="3" width="12" height="1" rx="0.5" fill="currentColor"/></svg>',
  terminal: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="1.5" y="2.5" width="13" height="11" rx="1.5" stroke="currentColor"/><path d="M7.5 10.5L10.5 10.5" stroke="currentColor" stroke-linecap="round"/><path d="M4.5 9.5L6.5 7.5L4.5 5.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  search: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="7" cy="7" r="4.5" stroke="currentColor"/><path d="M10.1992 10.2002L13.4992 13.4961" stroke="currentColor" stroke-linecap="round"/></svg>',
  edit: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M11.5973 7.65471L13.6882 5.56049C14.1053 5.15406 14.1003 4.49602 13.6948 4.08627L12.0267 2.3136L12.0224 2.30932C11.6123 1.90004 10.942 1.89327 10.5331 2.31079L8.3867 4.44406M11.5973 7.65471L8.3867 4.44406M11.5973 7.65471L5.74041 13.5H2.50036L2.5 10.32L8.3867 4.44406" stroke="currentColor" stroke-miterlimit="10"/></svg>',
  tool: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M13.5 7.13397C14.1667 7.51888 14.1667 8.48112 13.5 8.86602L4.5 14.0622C3.83333 14.4471 3 13.966 3 13.1962L3 2.80385C3 2.03405 3.83333 1.55292 4.5 1.93782L13.5 7.13397Z" stroke="currentColor" stroke-linejoin="round"/></svg>',
  globe: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="5.75" stroke="currentColor"/><path d="M2.5 8H13.5M8 2.25C9.8 4 10.6 5.9 10.6 8C10.6 10.1 9.8 12 8 13.75C6.2 12 5.4 10.1 5.4 8C5.4 5.9 6.2 4 8 2.25Z" stroke="currentColor" stroke-linejoin="round"/></svg>',
  brain: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 3.2a2.1 2.1 0 0 0-4 .9c-.9.2-1.5 1-1.5 1.9 0 .5.2.9.5 1.3-.3.4-.5.8-.5 1.3 0 .9.6 1.7 1.5 1.9a2.1 2.1 0 0 0 4-.8V3.2Z" stroke="currentColor" stroke-linejoin="round"/><path d="M8 3.2a2.1 2.1 0 0 1 4 .9c.9.2 1.5 1 1.5 1.9 0 .5-.2.9-.5 1.3.3.4.5.8.5 1.3 0 .9-.6 1.7-1.5 1.9a2.1 2.1 0 0 1-4-.8V3.2Z" stroke="currentColor" stroke-linejoin="round"/><path d="M8 10.4V12" stroke="currentColor" stroke-linecap="round"/></svg>',
  // The orbiting-dots "agent is working" orb (ZCode's ChatLoadingOrbs): a ring
  // of circles that spin as a sphere and periodically morph into a "Z". Built
  // once as markup; the orbiting `cx`/`cy` are driven by the working clock CSS
  // animation so a running turn is unmistakably alive.
  orb: '<svg class="orb" viewBox="0 0 20 20" aria-hidden="true"><g class="orb-dots" fill="currentColor"></g></svg>',
  check: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.5 8.25L6 11.75L13.5 4.25" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  cross: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M3.5 12.5L12.5 3.5M12.5 12.5L3.5 3.5" stroke="currentColor" stroke-linecap="round"/></svg>',
  spinner: '<svg class="spin" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 1.8a6.2 6.2 0 0 1 6.2 6.2" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/></svg>',
  refresh: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.5 9V8C2.5 4.96243 4.96243 2.5 8 2.5C9.10679 2.5 10.1372 2.82692 11 3.38947" stroke="currentColor" stroke-linecap="round"/><path d="M5 12.6105C5.86278 13.1731 6.89321 13.5 8 13.5C11.0376 13.5 13.5 11.0376 13.5 8V7" stroke="currentColor" stroke-linecap="round"/><path d="M0.49997 7.50027L2.5 9.5L4.49998 7.50023" stroke="currentColor" stroke-linecap="round"/><path d="M11.5 8.49982L13.5 6.5L15.5 8.49982" stroke="currentColor" stroke-linecap="round"/></svg>',
  changes: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="2" y="5" width="7" height="1" rx="0.5" fill="currentColor"/><rect x="2" y="8" width="5" height="1" rx="0.5" fill="currentColor"/><rect x="2" y="2" width="12" height="1" rx="0.5" fill="currentColor"/><path fill-rule="evenodd" clip-rule="evenodd" d="M12.1464 6.14645C12.3417 5.95118 12.6583 5.95118 12.8536 6.14645C13.0488 6.34171 13.0488 6.65829 12.8536 6.85355L11.7071 8H15.5C15.7761 8 16 8.22386 16 8.5C16 8.77614 15.7761 9 15.5 9H11.7071L12.8536 10.1464C13.0488 10.3417 13.0488 10.6583 12.8536 10.8536C12.6583 11.0488 12.3417 11.0488 12.1464 10.8536L10.1464 8.85355L9.79289 8.5L10.1464 8.14645L12.1464 6.14645Z" fill="currentColor"/><path fill-rule="evenodd" clip-rule="evenodd" d="M8.85355 10.1464C8.65829 9.95118 8.34171 9.95118 8.14645 10.1464C7.95118 10.3417 7.95118 10.6583 8.14645 10.8536L9.29289 12H5.5C5.22386 12 5 12.2239 5 12.5C5 12.7761 5.22386 13 5.5 13H9.29289L8.14645 14.1464C7.95118 14.3417 7.95118 14.6583 8.14645 14.8536C8.34171 15.0488 8.65829 15.0488 8.85355 14.8536L10.8536 12.8536L11.2071 12.5L10.8536 12.1464L8.85355 10.1464Z" fill="currentColor"/></svg>',
  chevron: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M6 11.5L9.5 8L6 4.5" stroke="currentColor" stroke-linecap="round"/></svg>',
  chevronDown: '<svg viewBox="1 1 14 14" fill="none" aria-hidden="true"><path d="M4 6L7.29289 9.29289C7.68342 9.68342 8.31658 9.68342 8.70711 9.29289L12 6" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  // The process-row glyphs match dsh's activity set: the atom-like "think"
  // mark, the two-line browse document, the terminal prompt and the sparkle
  // used for generic tool calls.
  think: '<svg viewBox=".75 .75 14.5 14.5" fill="none" aria-hidden="true"><path d="M10.2854 5.71481C12.9673 8.39663 14.1182 11.5938 12.8562 12.8559C11.5942 14.1179 8.39706 12.9669 5.71518 10.2851C3.03333 7.60323 1.88236 4.40608 3.14441 3.14403C4.40644 1.882 7.6036 3.03297 10.2854 5.71481Z" stroke="currentColor" stroke-width="1"/><path d="M10.2854 10.2851C7.6036 12.9669 4.40644 14.1179 3.14441 12.8559C1.88236 11.5938 3.03333 8.39663 5.71518 5.71481C8.39706 3.03297 11.5942 1.882 12.8562 3.14403C14.1182 4.40608 12.9673 7.60323 10.2854 10.2851Z" stroke="currentColor" stroke-width="1"/><circle cx="8.00224" cy="8.0002" r=".86" fill="currentColor"/></svg>',
  browse: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M4.9375 5.90295H11.0625M4.9375 9.02991H8.27841" stroke="currentColor" stroke-width="1"/><path d="M12.5 1.32617C13.3039 1.32617 14 1.95171 14 2.77637V13.2246C13.9996 14.0489 13.3036 14.6738 12.5 14.6738H3.5C2.69637 14.6738 2.00042 14.0489 2 13.2246V2.77637C2 1.95171 2.69613 1.32617 3.5 1.32617H12.5ZM3.5 2.32617C3.1993 2.32617 3 2.55186 3 2.77637V13.2246C3.00044 13.4489 3.19963 13.6738 3.5 13.6738H12.5C12.8004 13.6738 12.9996 13.4489 13 13.2246V2.77637C13 2.55186 12.8007 2.32617 12.5 2.32617H3.5Z" fill="currentColor"/></svg>',
  command: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2 3L7 8L2 13M9 13H14" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  sparkle: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M5.875 3C5.875 6.33333 7.54167 8 10.875 8C7.54167 8 5.875 9.66667 5.875 13C5.875 9.66667 4.20833 8 0.875 8C4.20833 8 5.875 6.33333 5.875 3Z" stroke="currentColor" stroke-width="1"/><path d="M12.375 1.55823C12.375 3.39156 13.2917 4.30823 15.125 4.30823C13.2917 4.30823 12.375 5.22489 12.375 7.05823C12.375 5.22489 11.4583 4.30823 9.625 4.30823C11.4583 4.30823 12.375 3.39156 12.375 1.55823Z" stroke="currentColor" stroke-width="1"/><path d="M12.375 10.4418C12.375 11.7751 13.0417 12.4418 14.375 12.4418C13.0417 12.4418 12.375 13.1084 12.375 14.4418C12.375 13.1084 11.7083 12.4418 10.375 12.4418C11.7083 12.4418 12.375 11.7751 12.375 10.4418Z" stroke="currentColor" stroke-width="1"/></svg>',
  checklist: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="2.25" y="3.25" width="11.5" height="9.5" rx="1.8" stroke="currentColor"/><path d="M4.75 6.25L5.75 7.25L7.75 5.25M9.5 6.5H11.5M4.75 9.5L5.75 10.5L7.75 8.5M9.5 9.75H11.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  circle: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="4.25" stroke="currentColor" stroke-width="1.3"/></svg>',
  half: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="4.25" stroke="currentColor" stroke-width="1.3"/><path d="M8 3.75A4.25 4.25 0 0 1 8 12.25Z" fill="currentColor"/></svg>',
  dash: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M4.25 8H11.75" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>',
  agent: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="3.25" y="4.75" width="9.5" height="8" rx="2" stroke="currentColor"/><path d="M8 2.25V4.75M6 8.25V8.75M10 8.25V8.75M6.25 11H9.75" stroke="currentColor" stroke-linecap="round"/><path d="M1.75 7.75V10M14.25 7.75V10" stroke="currentColor" stroke-linecap="round"/></svg>',
  queue: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.75 4.25H13.25M2.75 8H9.75M2.75 11.75H7.25" stroke="currentColor" stroke-linecap="round"/><path d="M11.75 10.5L13.75 12.5L11.75 14.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  copy: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.3" stroke="currentColor"/><path d="M10.5 5.5V3.9C10.5 3.35 10.05 2.9 9.5 2.9H3.9C3.35 2.9 2.9 3.35 2.9 3.9V9.5C2.9 10.05 3.35 10.5 3.9 10.5H5.5" stroke="currentColor"/></svg>',
  more: '<svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><circle cx="3.2" cy="8" r="1.15"/><circle cx="8" cy="8" r="1.15"/><circle cx="12.8" cy="8" r="1.15"/></svg>',
  down: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M11.5 6.25L8 9.75L4.5 6.25" stroke="currentColor" stroke-linecap="round"/></svg>',
  checkSmall: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.5 8.25L6 11.75L13.5 4.25" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  plus: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 3V13M3 8H13" stroke="currentColor" stroke-linecap="round"/></svg>',
  // The trailing explanation glyph on a dropdown row: hovering it states what
  // the option allows.
  info: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="5.75" stroke="currentColor"/><path d="M8 7.25V11" stroke="currentColor" stroke-linecap="round"/><circle cx="8" cy="4.95" r="0.8" fill="currentColor"/></svg>',
  warning: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 2.25L14 13H2L8 2.25Z" stroke="currentColor" stroke-linejoin="round"/><path d="M8 6.5V9.5" stroke="currentColor" stroke-linecap="round"/><circle cx="8" cy="11.35" r="0.75" fill="currentColor"/></svg>',
  error: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="5.75" stroke="currentColor"/><path d="M5.75 5.75L10.25 10.25M10.25 5.75L5.75 10.25" stroke="currentColor" stroke-linecap="round"/></svg>',
  // The endpoint glyph the configuration picker already uses, so a provider row
  // in settings reads as the same thing as a provider entry in the composer.
  provider: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 1.5L13.5 4.25V11.75L8 14.5L2.5 11.75V4.25L8 1.5Z" stroke="currentColor" stroke-linejoin="round"/><path d="M2.5 4.25L8 7L13.5 4.25M8 7V14.5" stroke="currentColor" stroke-linejoin="round"/></svg>',
  // Changed-file actions, drawn as glyphs so a row stays one line of path plus
  // three quiet buttons. Compare is the two-column diff mark; accept a tick;
  // revert an arrow that turns back. The bulk buttons reuse the single-row
  // accept/revert glyphs so the head and the rows speak the same visual language.
  compare: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="1.75" y="2.75" width="5" height="10.5" rx="1.2" stroke="currentColor"/><rect x="9.25" y="2.75" width="5" height="10.5" rx="1.2" stroke="currentColor"/><path d="M3.25 5.5H5.25M3.25 8H5.25M10.75 5.5H12.75M10.75 8H12.75" stroke="currentColor" stroke-linecap="round"/></svg>',
  accept: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.5 8.25L6 11.75L13.5 4.25" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  revert: '<svg viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M3.5 5.5H9.75C11.55 5.5 13 6.95 13 8.75C13 10.55 11.55 12 9.75 12H6.5" stroke="currentColor" stroke-linecap="round"/><path d="M6 2.5L2.5 5.5L6 8.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/></svg>',
};

/** Process activity icons, keyed by dsh's activity vocabulary. */
const ACTIVITY_ICONS = {
  thinking: ICONS.think,
  read: ICONS.browse,
  readImage: ICONS.browse,
  search: ICONS.search,
  write: ICONS.edit,
  edit: ICONS.edit,
  commands: ICONS.command,
  code: ICONS.terminal,
  webSearch: ICONS.globe,
  webFetch: ICONS.browse,
  subagents: ICONS.agent,
  plan: ICONS.checklist,
  questions: ICONS.info,
  tools: ICONS.sparkle,
  context: ICONS.tool,
};

const toolIcon = (name) => ACTIVITY_ICONS[toolActivity(name)] || ICONS.tool;

// ---------------------------------------------------------------- scrolling

/** Scroll boxes that follow their newest line — ZCode's
 * `useBottomFollowingScroll`. While a reasoning round or a command's output
 * streams, the reader wants to watch the newest line arrive, but they must be
 * able to scroll up to re-read without the box yanking them back. Each box
 * remembers whether it is "following" (was at the bottom when last scrolled);
 * `followScroll` only pins to the bottom while following, and a soft top/bottom
 * fade mask (`updateScrollMask`) shows there is more above/below. */
const SCROLL_MASK_EDGE_PX = 24;
const SCROLL_MASK_THRESHOLD_PX = 1;

/** True when the box is (effectively) at its bottom. */
function scrollAtBottom(el) {
  return el.scrollHeight - el.clientHeight - el.scrollTop <= 2;
}

/** Pins a box to its bottom when `follow` is true. Called after content grows. */
function followScroll(el) {
  if (el && el.dataset.follow !== "0") el.scrollTop = el.scrollHeight;
}

/** Applies or clears the top/bottom fade mask so a clipped box reads as
 * "there is more this way", as ZCode's scroll mask does. */
function updateScrollMask(el) {
  if (!el) return;
  const max = Math.max(0, el.scrollHeight - el.clientHeight);
  const showTop = max > SCROLL_MASK_THRESHOLD_PX && el.scrollTop > SCROLL_MASK_THRESHOLD_PX;
  const showBottom = max > SCROLL_MASK_THRESHOLD_PX && el.scrollTop < max - SCROLL_MASK_THRESHOLD_PX;
  const state = showTop ? (showBottom ? "both" : "top") : showBottom ? "bottom" : "none";
  if (el.dataset.mask === state) return;
  el.dataset.mask = state;
  if (state === "none") {
    el.style.maskImage = "";
    el.style.webkitMaskImage = "";
    return;
  }
  const edge = `${SCROLL_MASK_EDGE_PX}px`;
  const top = showTop ? `transparent 0px, black ${edge}` : `black 0px, black ${edge}`;
  const bottom = showBottom
    ? `black calc(100% - ${edge}), transparent 100%`
    : `black calc(100% - ${edge}), black 100%`;
  const mask = `linear-gradient(to bottom, ${top}, ${bottom})`;
  el.style.maskImage = mask;
  el.style.webkitMaskImage = mask;
  el.style.maskRepeat = "no-repeat";
  el.style.webkitMaskRepeat = "no-repeat";
  el.style.maskSize = "100% 100%";
  el.style.webkitMaskSize = "100% 100%";
}

/** Wires a scroll box for bottom-following: a user scroll off the bottom stops
 * the follow (until they return to it), and every scroll refreshes the mask.
 * Idempotent — a box created once is wired once. */
function installFollowScroll(el) {
  if (!el || el.dataset.followWired === "1") return;
  el.dataset.followWired = "1";
  el.dataset.follow = "1";
  el.addEventListener("scroll", () => {
    el.dataset.follow = scrollAtBottom(el) ? "1" : "0";
    updateScrollMask(el);
  });
  updateScrollMask(el);
}

// ---------------------------------------------------------------- rendering

/** One persistent DOM tree per message and per tool, patched in place — per
 * pane (`pane.nodes`). The page used to rebuild the whole transcript on every
 * poll: that closed every tool fold the reader had opened, threw away their
 * text selection, restarted every animation and re-parsed Markdown that had not
 * changed. */

/** Coalesces render requests into one paint, guarded by a fallback timer.
 *
 * `requestAnimationFrame` is the right frame for a visible panel, but a plugin
 * web view can be hidden (another tool window takes focus, the tab is behind
 * another) and some hosts stop delivering frames while hidden. A render queued
 * then never ran and `renderQueued` stayed true, so every later request — the
 * streaming deltas this whole page exists for — was dropped: the reply froze
 * mid-turn and appeared only after the panel was shown again. A timer backs the
 * frame so a hidden pane still catches up, and whichever fires first wins. */
function scheduleRender(force = false, pane = shownPane) {
  if (force) pane.renderForce = true;
  // A hidden tab's stream marks `renderQueued` alone (its DOM is caught up when
  // shown). A forced request — a turn that ended in a tab behind the one on
  // screen — must still schedule a paint: returning early on `renderQueued`
  // left that tab's finished reply unrendered until the tab was shown, and
  // then the stale DOM looked like it was still running.
  if (pane.renderQueued && pane.renderScheduled) return;
  pane.renderQueued = true;
  pane.renderScheduled = true;
  const flush = () => {
    if (!pane.renderQueued) return;
    const forced = pane.renderForce;
    pane.renderQueued = false;
    pane.renderScheduled = false;
    pane.renderForce = false;
    if (pane.renderTimer) {
      clearTimeout(pane.renderTimer);
      pane.renderTimer = 0;
    }
    renderMessages(forced, pane);
  };
  pane.renderFlush = flush;
  requestAnimationFrame(() => {
    // A frame that arrived after the fallback already painted is a no-op.
    if (pane.renderQueued) flush();
  });
  if (pane.renderTimer) clearTimeout(pane.renderTimer);
  pane.renderTimer = setTimeout(() => {
    if (pane.renderQueued) flush();
  }, 120);
}

/** Paints a pending render *now*, without waiting for a frame or the fallback
 * timer. The plugin web view throttles `requestAnimationFrame` to nothing and
 * `setTimeout` to a couple of calls a second when it is not the focused window,
 * which made every streamed delta wait up to a second before it appeared — the
 * "thinking/output only updates after a long pause" symptom. A streaming poll
 * calls this so the new text lands the moment the delta arrives, whichever
 * throttling the host applies. */
function flushRenderNow(pane = shownPane) {
  if (!pane || !pane.renderQueued) return;
  if (pane.renderFlush) pane.renderFlush();
}

function nearBottom(pane = shownPane) {
  const el = pane.el;
  return el.scrollHeight - el.scrollTop - el.clientHeight < 48;
}

function scrollToBottom(force = false, pane = shownPane) {
  if (!force && !pane.stickToBottom) return;
  requestAnimationFrame(() => {
    if (force || pane.stickToBottom) pinBottom(pane);
    updateJumpBtn(pane);
  });
}

/** Pins the transcript to its last line without animating. A smooth scroll
 * restarts on every assignment, and a reply that grows several times a second
 * would never arrive at the bottom.
 *
 * Writing `scrollTop` unconditionally costs a layout flush, and the reveal loop
 * calls this once per frame per pinned tab. The last scrolled height is kept so
 * a frame where nothing grew writes nothing at all. */
function pinBottom(pane = shownPane) {
  const el = pane.el;
  const height = el.scrollHeight;
  // The bottom scroll position is scrollHeight - clientHeight (scrollTop
  // clamps to that; comparing it to scrollHeight never matched and rewrote
  // scrollTop on every batch).
  const top = Math.max(0, height - el.clientHeight);
  if (pane.pinnedHeight === height && el.scrollTop === top) return;
  pane.pinnedHeight = height;
  if (el.scrollTop !== top) el.scrollTop = top;
}

/** The "jump to latest" chip appears only while the reader is scrolled away
 * from the newest reply — the conversation never yanks itself down under
 * someone reading history, but the latest answer stays one click away. Only the
 * main pane has one. */
function updateJumpBtn(pane = shownPane) {
  if (!pane.jump) return;
  const scrolledUp = !nearBottom(pane) && pane.el.scrollHeight > pane.el.clientHeight + 40;
  pane.jump.hidden = !scrolledUp;
}

/** A cheap fingerprint of everything `updateMessageNode` draws for a message.
 * A stream poll re-renders the transcript every 300 ms, and only the message
 * being written changes; without this, every settled message was re-walked
 * (segments, tool rows — each re-parsing its JSON input — footer, error) for
 * nothing, which grew with the length of the conversation. */
function messageSignature(message) {
  const segments = message.segments || [];
  const tools = message.tools || [];
  const streaming = message.status === "streaming";
  let toolSig = String(tools.length);
  for (let i = 0; i < tools.length; i += 1) {
    const tool = tools[i];
    // Streaming tools grow by appending, so lengths detect progress cheaply;
    // settled snapshots hash content to also catch same-length corrections.
    const inputSig = streaming ? String((tool.input || "").length) : toolFieldHash(tool, "input");
    const outputSig = streaming ? String((tool.output || "").length) : toolFieldHash(tool, "output");
    toolSig += `${tool.id}:${tool.name || ""}:${inputSig}:${tool.status}:${outputSig}:${tool.startedAt || 0};`;
  }
  let changeSig = String((message.changes || []).length);
  for (const change of message.changes || []) {
    changeSig += `${change.path}:${change.status}:${change.canDiff ? 1 : 0}${change.canRevert ? 1 : 0};`;
  }
  let attachSig = String((message.attachments || []).length);
  for (const attachment of message.attachments || []) {
    attachSig += `${attachment.kind}:${attachment.name || ""}:${attachment.mime || ""}:${attachment.path || ""}:${attachment.dataUrl ? attachment.dataUrl.length : 0}:${attachment.failed ? "f" : ""}${attachment.error || ""};`;
  }
  const displaySig = typeof message.displayText === "string" ? contentHash(message.displayText) : "";
  const last = segments.length ? segments[segments.length - 1] : null;
  // While streaming, lengths catch growth cheaply; a settled message hashes its
  // content so a same-length rewrite from a snapshot still repaints. The
  // segment signature also catches re-split text when the readable total stays
  // the same. The reader's fold state is part of the drawn result too.
  const textSig = streaming
    ? String((message.text || "").length)
    : contentHash(message.text || "");
  const thinkingSig = streaming
    ? String((message.thinking || "").length)
    : contentHash(message.thinking || "");
  let segmentSig = String(segments.length);
  if (streaming) {
    segmentSig += `:${last ? (last.text || "").length : ""}:${last ? last.kind : ""}`;
  } else {
    for (const segment of segments) {
      segmentSig += `|${segment.kind || ""}:${segment.group ?? ""}:${(segment.text || "").length}`;
    }
  }
  return [
    message.id || "",
    message.role || "",
    message.agent || "",
    message.status || "",
    displaySig,
    textSig,
    thinkingSig,
    segmentSig,
    toolSig,
    changeSig,
    attachSig,
    (message.error || "").length,
    message.thinkingMs || 0,
    message.thinkingOpen === undefined ? "u" : message.thinkingOpen ? "1" : "0",
    message.workOpen === undefined ? "u" : message.workOpen ? "1" : "0",
    state.workDetails || "",
    state.locale || "",
  ].join("|");
}

/** The empty conversation's placeholder: the agent selected at the bottom of
 * the panel, its icon centred and its name underneath. Shown only while the
 * tab has neither a question nor an answer. */
function renderEmptyState(pane) {
  if (!pane || !pane.empty) return;
  const isEmpty = pane.messages.length === 0 && !pane.runningMessageId && !pane.pending;
  pane.empty.hidden = !isEmpty;
  if (!isEmpty) return;
  const id = pane.agent || state.agent;
  const info = id ? agentInfo(id) : null;
  // No agent selected (nothing installed yet): show neither an icon nor a name.
  if (!id || !info) {
    pane.emptyAgentSignature = "";
    pane.emptyIcon.innerHTML = "";
    pane.emptyName.textContent = "";
    pane.empty.hidden = true;
    return;
  }
  const label = info.label;
  const signature = `${id}|${label}`;
  if (pane.emptyAgentSignature === signature) return;
  pane.emptyAgentSignature = signature;
  pane.emptyIcon.innerHTML = agentIcon(id);
  pane.emptyName.textContent = label;
}

function renderMessages(force = false, pane = shownPane) {
  const messages = pane.messages;
  const hasMessages = messages.length > 0 || pane.runningMessageId;
  pane.el.hidden = !hasMessages;
  renderEmptyState(pane);
  if (!hasMessages) {
    pane.el.replaceChildren();
    pane.nodes.clear();
    updateJumpBtn(pane);
    return;
  }

  const atBottom = nearBottom(pane);
  const live = new Set();
  let cursor = pane.el.firstChild;
  // Only the newest turn's answer opens itself: earlier answers stay folded to
  // a one-line preview, which is what keeps a long conversation's DOM small.
  const newest = messages.length ? messages[messages.length - 1].id : null;
  for (const message of messages) {
    live.add(message.id);
    let node = pane.nodes.get(message.id);
    let created = false;
    if (!node) {
      node = createMessageNode(message, pane);
      pane.nodes.set(message.id, node);
      node.signature = "";
      node.latest = null;
      created = true;
    }
    const isLatest = message.id === newest;
    // Only re-draw a message that actually changed (or when the caller forces
    // one). A settled message keeps the same object across every stream delta,
    // so identity alone proves it unchanged — no signature string is built for
    // the dozens of finished replies behind the one being written. A snapshot
    // replaces the message objects; their signatures are compared so an
    // unchanged settled message still skips a full Markdown/segment repaint.
    let changed = force || created || node.latest !== isLatest;
    let signature = null;
    let signatureKnown = false;
    if (!changed) {
      if (node.messageRef === message && message.status === "streaming" && message._renderRev !== undefined) {
        // A live stream mutates the same message object; handleStream bumps a
        // revision only when a rendered field changed, so the 3×/s path skips
        // building a signature string over every tool and change.
        if (node.renderRev !== message._renderRev) changed = true;
        signatureKnown = true;
      } else if (node.messageRef !== message || message.status === "streaming") {
        signature = messageSignature(message);
        node.messageRef = message;
        signatureKnown = true;
        if (signature !== node.signature) changed = true;
      }
    } else {
      signature = messageSignature(message);
      signatureKnown = true;
    }
    if (changed) {
      if (!signatureKnown) signature = messageSignature(message);
      node.signature = signature;
      node.latest = isLatest;
      node.messageRef = message;
      node.renderRev = message._renderRev;
      updateMessageNode(message, node, force, pane, isLatest);
    } else {
      node.renderRev = message._renderRev;
    }
    // Order by moving only the trees that are out of place.
    if (cursor === node.wrap) cursor = cursor.nextSibling;
    else pane.el.insertBefore(node.wrap, cursor);
    // A first paint builds the message detached, so its tool strips could not
    // measure themselves; now that the tree is in the transcript, put each
    // following batch on its newest call.
    if (changed) settleToolsStrips(node);
  }
  // Remove every wrapper that no message owns. Keyed by id alone is not enough:
  // a placeholder renamed by `accepted` (local-assistant-N → the real message id)
  // can leave its old wrapper in the DOM while a new one is built for the same
  // id, and the transcript then shows one reply several times. The wrappers that
  // belong are the ones the live keyed nodes point at, whatever their id was.
  const owned = new Set([...pane.nodes.values()].map((node) => node.wrap));
  for (const child of [...pane.el.children]) {
    if (!owned.has(child)) child.remove();
  }
  for (const [id, node] of pane.nodes) {
    if (live.has(id)) continue;
    node.wrap.remove();
    pane.nodes.delete(id);
  }
  if (atBottom) pinBottom(pane);
  updateJumpBtn(pane);
}

// ------------------------------------------------------- streaming paint

/** A reply is Markdown from the first character, not just once it settles.
 *
 * The old path showed the *source* while streaming (`bubble.textContent = text`,
 * so the reader saw literal ``` fences, `**bold**` and `| a | b |`) and parsed
 * the whole reply once at the end, which is what made a long answer snap. Now
 * `MarkdownView` owns the bubble: it splits the reply into blocks, keeps every
 * block whose source did not change, and rebuilds only the tail. A 40 KB reply
 * therefore costs the same per 300 ms batch as a 4 KB one, and a settled
 * paragraph can never re-render (so no flicker, no lost selection, no re-run
 * code highlighter).
 *
 * New text lands immediately (no per-batch fade) so streaming reasoning and
 * replies never blink a piece at a time. The text is complete in the DOM on
 * the first frame — height, copy, selection and search are always right, and
 * only the tail block is rebuilt per batch. */
function paintReply(entry, message, text, complete) {
  const bubble = entry.block;
  const shownText = text || "";
  // An earlier reply segment of a streaming message is passed again on every
  // delta. Its text and settled state did not change, so leave its Markdown
  // alone instead of re-parsing the whole reply.
  if (entry.view && entry.lastText === shownText && entry.lastComplete === complete) {
    entry.lastMessage = message;
    return;
  }
  entry.lastMessage = message;
  entry.lastText = shownText;
  entry.lastComplete = complete;
  if (!entry.view) {
    entry.view = new MarkdownView();
    bubble.replaceChildren(entry.view.el);
  }
  if (!shownText) {
    entry.view.update("", { streaming: !complete });
    return;
  }
  entry.view.update(shownText, { streaming: !complete });
}

// ------------------------------------------------------------ message nodes

/** The ordered stretches a reply draws, one block each: every reasoning round
 * is its own fold, every stretch of reply its own bubble, and a run of tool
 * calls its own line — the shape mainstream agent panels use, where the second
 * round of thinking opens *below* the first answer instead of merging into one
 * fold above it.
 *
 * A chat stored before `segments` existed has none: its thinking, tools and
 * text fall back to the old single fold, lines and bubble, in transcript order.
 */
/** Appends a streamed delta to the reply's ordered segments, continuing the
 * last stretch of the same kind and opening a new one otherwise. Mirrors the
 * backend's `push_segment`, so deltas and the stored transcript agree. */
function appendSegment(message, kind, text) {
  if (!text) return;
  message.segments = message.segments || [];
  const last = message.segments[message.segments.length - 1];
  if (last && last.kind === kind) {
    last.text = (last.text || "") + text;
    return;
  }
  // A newly opened stretch is streamed from nothing.
  message.segments.push({ kind, text, group: null });
}

/** Records a tool call's stretch in the ordered segments, the same rule as the
 * backend's `push_tool_segment`: calls of one stretch share a segment. Narration
 * or reasoning between two calls keeps their group number (a short remark does
 * not open a new run), so a stretch already on the list must not be added
 * again — drawing a second tools step for the same group showed its summary row
 * twice. */
function appendToolSegment(message, group) {
  message.segments = message.segments || [];
  if (message.segments.some((seg) => seg.kind === "tools" && seg.group === group)) return;
  message.segments.push({ kind: "tools", text: "", group });
}

/** Builds the persistent tree for one message. A user message is one bubble; a
 * reply is a `msg-body` whose children are its segments, built and patched by
 * `updateSegments`. `pane` is the tab that owns this node: listeners hold it
 * directly rather than reading whichever tab was painted last. */
function createMessageNode(message, pane) {
  const wrap = document.createElement("div");
  wrap.dataset.id = message.id;

  // User messages have no author header; the block is only a bubble (and the
  // hover actions positioned outside the flow), so create only the bubble.
  const node = {
    wrap,
    head: null,
    who: null,
    block: null,
    // The source last painted into a user bubble's Markdown, so a repaint is
    // skipped when nothing changed (assistant nodes keep their own on `body`).
    paintedSource: "",
    body: null,
    segNodes: new Map(),
    error: null,
    foot: null,
    caret: null,
    /** The turn-tail working row is built lazily when a turn first streams:
     * creating one (orb, label, clock) for every settled message kept a hidden
     * row per reply in long conversations. */
    loading: null,
    loadingClock: null,
    /** The live message object this node currently paints. */
    message,
    /** Inline edit state of a user turn. */
    editing: false,
    editInput: null,
    originalText: "",
  };

  if (message.role === "user") {
    const bubble = document.createElement("div");
    bubble.className = "bubble";
    const textEl = document.createElement("div");
    textEl.className = "user-text";
    const imagesEl = document.createElement("div");
    imagesEl.className = "user-attachments";
    imagesEl.hidden = true;
    bubble.append(textEl, imagesEl);
    wrap.appendChild(bubble);
    node.block = textEl;
    node.userAttachments = imagesEl;
    node.paintedAttachments = "";
    // Edit and copy sit at the bubble's bottom-right, revealed on hover/ focus.
    const actions = document.createElement("div");
    actions.className = "user-actions";
    const makeAction = (className, icon, label, onClick) => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = `user-action${className ? ` ${className}` : ""}`;
      button.setAttribute("aria-label", label);
      button.innerHTML = icon;
      button.addEventListener("click", (event) => {
        event.stopPropagation();
        onClick(button);
      });
      actions.appendChild(button);
      return button;
    };
    node.editBtn = makeAction("", ICONS.edit, t("msg.editMessage"), () => startUserEdit(pane, node));
    node.copyBtn = makeAction("", ICONS.copy, t("msg.copyMessage"), (button) => {
      const text = userDisplayText(node.message);
      if (text) void copyText(text, button, true);
    });
    node.confirmBtn = makeAction("confirm", ICONS.check, t("msg.confirmEdit"), () => confirmUserEdit(pane, node));
    node.cancelBtn = makeAction("cancel", ICONS.cross, t("msg.cancelEdit"), () => cancelUserEdit(pane, node, true));
    wrap.appendChild(actions);
    node.actions = actions;
    return node;
  }

  const body = document.createElement("div");
  body.className = "msg-body";
  wrap.appendChild(body);
  node.body = body;

  const error = document.createElement("div");
  error.className = "m-error";
  wrap.appendChild(error);
  node.error = error;

  const foot = document.createElement("div");
  foot.className = "msg-foot";
  wrap.appendChild(foot);
  node.foot = foot;

  // Copying a whole reply is the one thing readers do after every turn; it
  // sits on the reply's own footer, revealed on hover like the IDE's inlay
  // actions, and never pushes the token figures around.
  const copy = document.createElement("button");
  copy.type = "button";
  copy.className = "msg-action";
  copy.dataset.copyMessage = message.id;
  copy.setAttribute("aria-label", t("msg.copyReply"));
  copy.innerHTML = ICONS.copy;
  node.copy = copy;

  return node;
}

/** One segment's nodes, built once and patched in place.
 *
 * `work` is the turn's working region — a single fold summarising everything
 * the turn did before its answer ("Worked for 12s"), whose body holds a
 * "Thought for Ns" fold per reasoning round and one flat summary row per tool
 * call, in the order they happened. `answer` is the turn's final text, drawn as
 * open Markdown that never folds — the shape ZCode uses, where the reply is
 * always visible and only the working stretch collapses above it. */
/** One reply block: open Markdown that never folds. dsh keeps every
 * assistant reply visible while the turn's process groups collapse; this is the
 * reply half of that model. */
function createSegmentNode() {
  const answer = document.createElement("div");
  answer.className = "answer bubble";
  const entry = { kind: "answer", el: answer, block: answer, view: null };
  answer.__entry = entry;
  return entry;
}

/** Paints the images/files attached to one user bubble. Images render as
 * thumbnails inside the bubble and open the shared zoom overlay on click. */
function renderUserAttachments(node, message) {
  const container = node.userAttachments;
  if (!container) return;
  const attachments = Array.isArray(message.attachments) ? message.attachments : [];
  for (const attachment of attachments) ensureAttachmentImage(attachment);
  const sig = attachments
    .map((attachment) => `${attachment.kind}:${attachment.name || ""}:${attachment.mime || ""}:${attachment.path || ""}:${attachment.dataUrl ? attachment.dataUrl.length : 0}:${attachment.failed ? "f" : ""}${attachment.error || ""}`)
    .join("|");
  if (node.paintedAttachments === sig) return;
  node.paintedAttachments = sig;
  container.replaceChildren();
  container.hidden = attachments.length === 0;
  for (const attachment of attachments) {
    if (attachment.kind === "image") {
      if (!attachment.dataUrl) {
        if (attachment.failed) {
          const failed = document.createElement("button");
          failed.type = "button";
          failed.className = "user-image-waiting user-image-failed";
          failed.textContent = t("attachments.loadFailed", {
            name: attachment.name || t("attachments.image"),
          });
          failed.setAttribute("aria-label", t("attachments.retry"));
          if (attachment.path) {
            failed.addEventListener("click", () => retryAttachmentImage(node, message, attachment));
          }
          container.appendChild(failed);
        } else {
          const waiting = document.createElement("span");
          waiting.className = "user-image-waiting";
          waiting.textContent = attachment.name || t("attachments.image");
          container.appendChild(waiting);
        }
        continue;
      }
      const button = document.createElement("button");
      button.type = "button";
      button.className = "user-image-btn";
      button.setAttribute("aria-label", t("attachments.preview"));
      const img = document.createElement("img");
      img.className = "user-image";
      img.src = attachment.dataUrl;
      img.alt = attachment.name || t("attachments.image");
      img.addEventListener("error", () => {
        failAttachmentImage(node, message, attachment, t("attachments.loadFailed", {
          name: attachment.name || t("attachments.image"),
        }));
      });
      button.appendChild(img);
      button.addEventListener("click", () => openImagePreview(attachment));
      container.appendChild(button);
      continue;
    }
    const chip = document.createElement("span");
    chip.className = "user-file-chip";
    chip.textContent = attachment.name || t("attachments.file");
    container.appendChild(chip);
  }
}

function updateMessageNode(message, node, force, pane, latest = true) {
  const { wrap } = node;
  node.message = message;
  const wrapClass = `msg ${message.role}${message.status === "error" ? " error" : ""}${node.editing ? " editing" : ""}`;
  if (wrap.className !== wrapClass) wrap.className = wrapClass;
  if (wrap.dataset.id !== message.id) wrap.dataset.id = message.id;
  if (node.copy && node.copy.dataset.copyMessage !== message.id) node.copy.dataset.copyMessage = message.id;
  node.running = message.status === "streaming";

  // A user message is just its bubble; a reply carries no author label either
  // — the agent is named in the composer, and the answer speaks for itself.
  if (message.role === "user") {
    // A repaint while the textarea is open keeps the reader's draft in place.
    if (node.editing) return;
    // Render the user's own turn as Markdown too, so the code block the
    // Send-Selection command inserts (a path then a fenced block) and any
    // pasted Markdown get their styling — a plain text node showed the fence
    // as literal backticks. Reparse only when the text changes.
    const text = userDisplayText(message);
    if (node.paintedSource !== text) {
      node.paintedSource = text;
      // A user's own line breaks are meaningful: keep every newline as a line
      // break instead of letting Markdown fold it into a space.
      renderMarkdownInto(node.block, text, { breaks: true });
    }
    node.block.hidden = text.trim() === "";
    renderUserAttachments(node, message);
    return;
  }

  updateSegments(message, node, force, pane, latest);
  updateError(message, node);
  updateFoot(message, node);
  updateLoading(message, node);
}

/** Opens inline editing for one user turn: the bubble becomes a live textarea
 * and its bottom-right action becomes a confirm check. Escape cancels;
 * Ctrl/Cmd+Enter confirms. */
function startUserEdit(pane, node) {
  if (!node || node.editing) return;
  const message = node.message;
  if (!message || message.role !== "user") return;
  for (const other of pane.nodes.values()) {
    if (other !== node && other.editing) cancelUserEdit(pane, other);
  }
  const input = document.createElement("textarea");
  input.className = "user-edit-input";
  input.value = userDisplayText(message);
  input.rows = 1;
  input.setAttribute("aria-label", t("msg.editMessage"));
  node.editing = true;
  node.editInput = input;
  node.originalText = userDisplayText(message);
  node.wrap.classList.add("editing");
  node.block.hidden = false;
  node.block.replaceChildren(input);
  const grow = () => {
    input.style.height = "auto";
    input.style.height = `${Math.min(input.scrollHeight, 280)}px`;
  };
  // An attachment-only message can be re-submitted with an empty textarea; the
  // plugin carries its attachments over from the replaced turn.
  const hasAttachments = (message.attachments || []).length > 0;
  const canSubmit = () => Boolean(input.value.trim()) || hasAttachments;
  input.addEventListener("input", () => {
    grow();
    node.confirmBtn.disabled = !canSubmit();
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelUserEdit(pane, node, true);
    } else if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      confirmUserEdit(pane, node);
    }
  });
  node.confirmBtn.disabled = !canSubmit();
  grow();
  input.focus();
  input.setSelectionRange(input.value.length, input.value.length);
}

/** Leaves inline editing and repaints the original user text in the bubble. */
function cancelUserEdit(pane, node, restoreFocus = false) {
  if (!node?.editing) return;
  const message = node.message;
  node.editing = false;
  node.editInput = null;
  node.wrap.classList.remove("editing");
  node.paintedSource = userDisplayText(message);
  renderMarkdownInto(node.block, node.paintedSource, { breaks: true });
  node.block.hidden = node.paintedSource.trim() === "";
  // Attachment data may have arrived while the textarea was open, when
  // `updateMessageNode` returned before repainting the bubble.
  node.paintedAttachments = "";
  renderUserAttachments(node, message);
  if (restoreFocus) node.editBtn?.focus();
}

/** Confirms an edited user turn and rewrites the conversation from there: the
 * edited text is sent as the new question and that old turn plus everything
 * after it is dropped, on the page and on the plugin side. While this tab is
 * still running, the rewrite waits in the queue and the running turn is stopped
 * so the next branch starts from a clean transcript. */
function confirmUserEdit(pane, node) {
  if (!node?.editing) return;
  const input = node.editInput;
  const next = (input?.value || "").trim();
  const hasAttachments = (node.message?.attachments || []).length > 0;
  if (!next && !hasAttachments) {
    input?.focus();
    return;
  }
  const rewriteFrom = node.message?.id || "";
  if (!rewriteFrom) return;
  // Editing rewrites the user turn in place: keep its attachments so the
  // rewritten message still references the same pasted files. The plugin
  // carries the stored attachments over from the replaced message; the copies
  // here only keep the optimistic bubble complete until its snapshot arrives.
  const carryAttachments = (node.message?.attachments || []).map((attachment) => ({
    kind: attachment.kind,
    name: attachment.name,
    mime: attachment.mime,
    path: attachment.path,
    dataUrl: attachment.dataUrl,
    failed: attachment.failed,
    error: attachment.error,
  }));
  const running = Boolean(pane.runningMessageId) || runningChats.has(pane.activeChatId);
  cancelUserEdit(pane, node);
  // The rewrite replaces every later turn; queued lines for the old branch go
  // with it.
  pane.queue = [];
  if (pane.statusTab === "queue") {
    pane.statusTab = "";
    pane.statusOpen = false;
  }
  if (running) {
    pane.queue.push({
      id: `${pane.id}-q${++pane.seq}`,
      text: next,
      display: next || attachmentDisplayText("", carryAttachments),
      attachments: [],
      carryAttachments,
      rewriteFrom,
    });
    if (pane === currentPane()) renderQueue();
    stopTurn(pane);
    return;
  }
  dispatchTurn(pane, next, [], next, rewriteFrom, carryAttachments);
  if (pane === shownPane) {
    updateComposerState();
    renderQueue();
  }
}

/** Builds the turn-tail "agent is working" row — ZCode's ChatLoading: an
 * orbiting-dot orb, a shimmering "Working" label and a live elapsed clock. It
 * sits below the answer and stays for the whole running turn, so "the agent is
 * alive" is unmistakable even before any text arrives. Built lazily on the
 * first streaming paint and reused for later turns in the same message node. */
function ensureLoadingRow(node) {
  if (node.loading) return;
  const loading = document.createElement("div");
  loading.className = "chat-loading";
  loading.setAttribute("role", "status");
  loading.hidden = true;
  const orb = document.createElement("span");
  orb.className = "chat-loading-icon";
  orb.innerHTML = ICONS.orb;
  fillOrbDots(orb);
  const loadingText = document.createElement("span");
  loadingText.className = "chat-loading-text";
  loadingText.textContent = t("msg.working");
  const loadingClock = document.createElement("span");
  loadingClock.className = "chat-loading-clock";
  loading.append(orb, loadingText, loadingClock);
  node.wrap.appendChild(loading);
  node.loading = loading;
  node.loadingClock = loadingClock;
}

/** Shows the turn-tail "agent is working" row while the message is streaming
 * and this pane still owns the running turn; hidden once the turn ends. The
 * elapsed clock is filled by `tickLoadingClocks`. */
function updateLoading(message, node) {
  const running = message.status === "streaming";
  if (!running) {
    if (!node.loading) return;
    node.loading.hidden = true;
    if (node.loadingClock.textContent) node.loadingClock.textContent = "";
    return;
  }
  ensureLoadingRow(node);
  node.loading.hidden = false;
  const clock = elapsedText(message.startedAt);
  if (node.loadingClock.textContent !== clock) node.loadingClock.textContent = clock;
  node.loading.dataset.started = String(message.startedAt || "");
}

/** Fills a ChatLoading orb with its ring of dots once. The dots are laid out
 * around a 10,10 centre; the CSS `orb-spin` rotation is what animates them, so
 * the markup is static and cheap. A hollow-centred "shell" of three rings
 * reads as a small rotating sphere at 20px. */
function fillOrbDots(orbEl) {
  const group = orbEl.querySelector(".orb-dots");
  if (!group || group.childElementCount) return;
  const centre = 10;
  const rings = [
    { radius: 7.2, count: 18, r: 0.6, opacity: 0.5 },
    { radius: 4.6, count: 12, r: 0.58, opacity: 0.75 },
    { radius: 2.0, count: 6, r: 0.55, opacity: 1 },
  ];
  let html = "";
  for (const ring of rings) {
    for (let i = 0; i < ring.count; i += 1) {
      const a = (i / ring.count) * Math.PI * 2;
      const x = (centre + Math.cos(a) * ring.radius).toFixed(2);
      const y = (centre + Math.sin(a) * ring.radius).toFixed(2);
      html += `<circle cx="${x}" cy="${y}" r="${ring.r}" opacity="${ring.opacity}"/>`;
    }
  }
  group.innerHTML = html;
}

/** The presentation policy for the current work-details level: "detailed"
 * keeps the panel's original rendering (the running group's reasoning and
 * tool rows open inline), while "standard" matches dsh's Standard mode: a
 * running group stays folded to its live header, like every completed group. */
function workDetailsPolicy() {
  return presentationPolicyFor(state.workDetails === "standard" ? "standard" : "detailed");
}

function renderEl(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Compact FNV-1a content signature for card-structure diffing. */
function contentHash(value) {
  const text = String(value ?? "");
  let hash = 2166136261;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return `${text.length}:${(hash >>> 0).toString(36)}`;
}

/** Hashes a tool field once per tool object: messageSignature runs again on
 * locale/work-details changes and after forced repaints, and re-hashing large
 * diff/read/terminal outputs on each pass was pure CPU. */
const toolHashCache = new WeakMap();
function toolFieldHash(tool, field) {
  const text = String(tool?.[field] ?? "");
  let cache = toolHashCache.get(tool);
  if (!cache) {
    cache = {};
    toolHashCache.set(tool, cache);
  }
  const previous = cache[field];
  if (previous && previous.text === text) return previous.hash;
  const hash = contentHash(text);
  cache[field] = { text, hash };
  return hash;
}

/** Shows or hides every process group of one message. Replies stay outside the
 * fold (dsh's All replies default). Closing the turn resets each group's and
 * inner disclosure's manual open state. */
function applyTurnOpen(node, open) {
  for (const entry of node.segNodes.values()) {
    if (entry.kind !== "group") continue;
    if (!open && !entry.el.hidden) entry.resetDisclosures();
    entry.hiddenByTurn = !open;
    entry.el.hidden = !open;
    if (open) {
      // Build a deferred group's body the moment the turn expands; until then
      // its reasoning Markdown and tool rows never entered the DOM.
      if (entry.materialize) {
        const materialize = entry.materialize;
        entry.materialize = null;
        materialize();
      }
      updateScrollMask(entry.body);
    }
  }
}

/** The turn-level process control: live activity while the turn works, then
 * "Worked for Ns" / Stopped / Failed. Clicking folds completed process groups. */
function createTurnControlNode() {
  const wrap = renderEl("div", "turn-control");
  wrap.hidden = true;
  const button = renderEl("button", "turn-control-btn");
  button.type = "button";
  const chev = renderEl("span", "fold-chev");
  chev.innerHTML = ICONS.chevronDown;
  const icon = renderEl("span", "turn-control-icon");
  const label = renderEl("span", "fold-label");
  const detail = renderEl("span", "work-detail");
  button.append(chev, icon, label, detail);
  wrap.appendChild(button);
  const entry = {
    kind: "turn",
    el: wrap,
    button,
    chev,
    icon,
    label,
    detail,
    lastTurn: null,
    lastModel: null,
    lastMessage: null,
    toggle: null,
    iconCache: "",
  };
  button.addEventListener("click", () => entry.toggle?.());
  return entry;
}

function paintTurnControl(entry, turn) {
  entry.el.hidden = !turn.visible;
  if (!turn.visible) return;
  const foldable = turn.foldable === true;
  entry.button.disabled = !foldable;
  entry.button.setAttribute("aria-expanded", String(turn.open));
  entry.chev.hidden = !foldable;
  entry.el.classList.toggle("live", turn.live === true);
  entry.el.dataset.open = turn.open ? "1" : "0";
  entry.el.dataset.activity = turn.activity || "thinking";
  const iconHtml = ACTIVITY_ICONS[turn.activity] || ICONS.tool;
  if (entry.iconCache !== iconHtml) {
    entry.iconCache = iconHtml;
    entry.icon.innerHTML = iconHtml;
  }
  if (entry.label.textContent !== turn.label) entry.label.textContent = turn.label;
  if (entry.detail.textContent !== turn.detail) entry.detail.textContent = turn.detail;
  entry.detail.hidden = !turn.detail;
}

/** One dsh-style process group: a category header ("Read files and ran
 * commands", or the live category plus detail while running) with a capped,
 * scrollable body holding its reasoning rows and tool calls. */
function createProcessGroupNode() {
  const details = document.createElement("details");
  details.className = "process-group";
  const summary = document.createElement("summary");
  // dsh's group header shows the activity icon at rest and swaps it for the
  // disclosure chevron on hover/focus or while the body is open, all from one
  // 16px leading box.
  const leading = renderEl("span", "pg-leading");
  const icon = renderEl("span", "pg-icon");
  const chev = renderEl("span", "fold-chev");
  chev.innerHTML = ICONS.chevronDown;
  leading.append(icon, chev);
  const label = renderEl("span", "fold-label pg-label");
  const sep = renderEl("span", "t-sep");
  sep.setAttribute("aria-hidden", "true");
  const detail = renderEl("span", "pg-detail");
  const status = renderEl("span", "pg-status");
  summary.append(leading, label, sep, detail, status);
  details.appendChild(summary);

  const body = renderEl("div", "process-group-body");
  body.dataset.stick = "1";
  details.appendChild(body);

  const entry = {
    kind: "group",
    el: details,
    details,
    icon,
    label,
    sep,
    detail,
    status,
    body,
    children: new Map(),
    lastGroup: null,
    iconCache: "",
    statusHtml: "",
    headerKey: "",
    hiddenByTurn: false,
    /** Rebuilds this group's header and members when a folded turn expands. */
    materialize: null,
  };
  body.addEventListener("scroll", () => {
    details.dataset.stick = scrollAtBottom(body) ? "1" : "0";
    updateScrollMask(body);
  });
  summary.addEventListener("click", (event) => {
    event.preventDefault();
    details.open = !details.open;
    details.dataset.userToggled = "1";
    if (details.open) {
      if (entry.lastGroup?.closed) body.scrollTop = 0;
      else followScroll(body);
      updateScrollMask(body);
    }
  });
  entry.resetDisclosures = () => {
    delete details.dataset.userToggled;
    details.open = false;
    for (const child of entry.children.values()) {
      delete child.el.dataset.userToggled;
      child.el.open = false;
    }
  };
  return entry;
}

function updateProcessGroup(entry, group, policy, streaming, pane) {
  entry.lastGroup = group;
  entry.el.hidden = false;
  const summary = group.summary;
  let headerKey = `${group.closed ? 1 : 0}|${group.hasRunning ? 1 : 0}|${group.hasError ? 1 : 0}|${policy.mode}|${state.locale || ""}|${summary.running || ""}|${summary.runningDetail || ""}|${summary.preparing ? 1 : 0}`;
  for (const item of summary.counts) headerKey += `|${item.kind}:${item.count}`;
  if (entry.headerKey !== headerKey) {
    entry.headerKey = headerKey;
    const header = groupHeader(summary, t, {
      closed: group.closed,
      liveProcessDetail: policy.liveProcessDetail,
    });
    if (entry.label.textContent !== header.label) entry.label.textContent = header.label;
    if (entry.detail.textContent !== header.detail) entry.detail.textContent = header.detail;
    entry.detail.hidden = !header.detail;
    entry.sep.hidden = !header.detail;
    entry.el.dataset.activity = header.activity;
    entry.el.classList.toggle("live", !group.closed);
    entry.el.dataset.status = group.hasRunning ? "running" : group.hasError ? "error" : "completed";
    const iconHtml = ACTIVITY_ICONS[header.activity] || ICONS.tool;
    if (entry.iconCache !== iconHtml) {
      entry.iconCache = iconHtml;
      entry.icon.innerHTML = iconHtml;
    }
    const statusHtml = group.hasRunning ? ICONS.spinner : group.hasError ? ICONS.cross : "";
    if (entry.statusHtml !== statusHtml) {
      entry.statusHtml = statusHtml;
      entry.status.innerHTML = statusHtml;
    }
  }
  if (!entry.details.dataset.userToggled) {
    const desired = groupStartsOpen(group, policy);
    if (entry.details.open !== desired) entry.details.open = desired;
  }

  const live = new Set();
  let cursor = entry.body.firstChild;
  for (const member of group.members) {
    live.add(member.key);
    let child = entry.children.get(member.key);
    if (!child) {
      child = member.kind === "reasoning" ? createReasoningNode() : createToolNode();
      entry.children.set(member.key, child);
    }
    if (member.kind === "reasoning") {
      updateReasoningNode(child, member, policy, pane);
    } else {
      const tool = streaming || member.tool?.status !== "running"
        ? member.tool
        : { ...member.tool, status: "completed" };
      updateToolNode(tool, child, !streaming);
    }
    if (cursor === child.el) cursor = cursor.nextSibling;
    else entry.body.insertBefore(child.el, cursor);
  }
  for (const [key, child] of entry.children) {
    if (live.has(key)) continue;
    child.el.remove();
    entry.children.delete(key);
  }
  if (entry.details.open) {
    if (!group.closed && entry.details.dataset.stick !== "0") entry.body.scrollTop = entry.body.scrollHeight;
    updateScrollMask(entry.body);
  }
}

/** One reasoning row inside a process group. Streaming rounds open themselves
 * so the reader watches the model think; a collapsed row previews the latest
 * completed paragraph's first line while streaming, or the settled first line
 * (dsh ReasoningRow rules). */
function createReasoningNode() {
  const details = document.createElement("details");
  details.className = "t-thought";
  const summary = document.createElement("summary");
  const leading = renderEl("span", "t-thought-leading");
  const chev = renderEl("span", "fold-chev");
  chev.innerHTML = ICONS.chevronDown;
  const icon = renderEl("span", "t-thought-icon");
  icon.innerHTML = ICONS.think;
  leading.append(icon, chev);
  const label = renderEl("span", "fold-label");
  const sep = renderEl("span", "t-sep");
  sep.setAttribute("aria-hidden", "true");
  const preview = renderEl("span", "t-thought-preview");
  const previewText = renderEl("span", "t-thought-preview-text");
  preview.appendChild(previewText);
  summary.append(leading, label, sep, preview);
  const body = renderEl("div", "t-thought-body");
  const text = renderEl("div", "t-thought-text bubble");
  const view = new MarkdownView();
  text.appendChild(view.el);
  body.appendChild(text);
  details.append(summary, body);
  installFollowScroll(body);
  summary.addEventListener("click", (event) => {
    event.preventDefault();
    details.open = !details.open;
    details.dataset.userToggled = "1";
    if (details.open) updateScrollMask(body);
  });
  return {
    kind: "reasoning",
    el: details,
    details,
    label,
    preview,
    previewText,
    body,
    text,
    view,
    lastText: null,
    lastLive: null,
    lastPreview: null,
    lastPreviewScrolled: "",
    lastRaw: null,
    lastLocale: "",
  };
}

function updateReasoningNode(fold, member, policy) {
  const raw = member.text || "";
  const live = member.running === true;
  const locale = state.locale || "";
  // A settled reasoning round behind the streaming tail is re-walked on every
  // delta by updateSegments; if its source did not change there is nothing to
  // repaint (and no preview to re-scan).
  if (fold.lastRaw === raw && fold.lastLive === live && fold.lastLocale === locale) return;
  fold.lastRaw = raw;
  fold.lastLocale = locale;
  const display = reasoningText(raw);
  fold.el.hidden = display.trim() === "";
  if (fold.el.hidden) {
    // Record the live flag too, so a whitespace-only round hits the cache
    // above instead of re-parsing on every streaming delta.
    fold.lastLive = live;
    return;
  }
  fold.el.classList.toggle("live", live);
  fold.el.classList.toggle("streaming", live);
  if (live && !fold.details.dataset.userToggled) fold.details.open = true;
  if (fold.lastText !== display || fold.lastLive !== live) {
    fold.lastText = display;
    fold.lastLive = live;
    // dsh's ReasoningRow renders the expanded body as Markdown (with secondary
    // typography), not as a pre-wrapped text blob.
    fold.view.update(display, { streaming: live, caret: false });
  }
  const labelText = live ? t("msg.thinkingNow") : t("msg.thought");
  if (fold.label.textContent !== labelText) fold.label.textContent = labelText;
  const preview = reasoningPreview(raw, live);
  const previewAllowed = live || policy.settledReasoningPreview !== false;
  const shown = previewAllowed ? preview : "";
  if (fold.lastPreview !== shown) {
    fold.lastPreview = shown;
    fold.previewText.textContent = shown;
  }
  fold.el.dataset.preview = shown !== "" ? "1" : "0";
  if (live) {
    if (fold.lastPreviewScrolled !== shown) {
      fold.lastPreviewScrolled = shown;
      fold.preview.scrollLeft = fold.preview.scrollWidth;
    }
  } else {
    fold.lastPreviewScrolled = "";
    if (fold.preview.scrollLeft) fold.preview.scrollLeft = 0;
  }
  if (fold.details.open) {
    if (live) followScroll(fold.body);
    updateScrollMask(fold.body);
  }
}

/** Draws a reply's ordered transcript entries (process groups and replies) and
 * the turn's process control, patching nodes by key so the reader's open folds,
 * text selection and a running tool's clock survive each poll. */
function updateSegments(message, node, force, pane, latest = true) {
  const policy = workDetailsPolicy();
  const model = buildTranscript(message);
  const turn = turnProcessState(message, model, policy, t, (seconds) => formatAdaptiveDuration(seconds));
  const container = node.body;
  // The dsh Standard flow gives process rows a tight 4px rhythm and replies a
  // 12px separation from their neighbours (ChatView.module.css). The stylesheet
  // keys off this attribute so Detailed keeps its own spacing.
  if (container.dataset.workDetails !== policy.mode) container.dataset.workDetails = policy.mode;
  if (!model.entries.length) {
    if (node.waiting) {
      node.waiting.remove();
      node.waiting = null;
    }
    for (const [, entry] of node.segNodes) entry.el.remove();
    node.segNodes.clear();
    if (container.firstChild) container.replaceChildren();
    return;
  }
  if (node.waiting) {
    node.waiting.remove();
    node.waiting = null;
  }
  const streaming = message.status === "streaming";
  const lastEntry = model.entries[model.entries.length - 1];
  const liveKeys = new Set();
  let cursor = container.firstChild;

  if (turn.visible) {
    const key = "turn";
    liveKeys.add(key);
    let entry = node.segNodes.get(key);
    if (!entry) {
      entry = createTurnControlNode();
      node.segNodes.set(key, entry);
    }
    entry.lastMessage = message;
    entry.lastTurn = turn;
    entry.lastModel = model;
    entry.toggle = () => {
      if (!entry.lastTurn?.foldable) return;
      const next = !entry.lastTurn.open;
      entry.lastMessage.workOpen = next;
      entry.lastTurn = { ...entry.lastTurn, open: next };
      paintTurnControl(entry, entry.lastTurn);
      applyTurnOpen(node, next);
    };
    paintTurnControl(entry, turn);
    if (cursor === entry.el) cursor = cursor.nextSibling;
    else container.insertBefore(entry.el, cursor);
  }

  for (const item of model.entries) {
    liveKeys.add(item.key);
    let entry = node.segNodes.get(item.key);
    if (!entry) {
      entry = item.kind === "group" ? createProcessGroupNode() : createSegmentNode();
      node.segNodes.set(item.key, entry);
    }
    if (item.kind === "group") {
      const hidden = !turn.open;
      if (hidden) {
        // A folded historical turn's process groups are not visible. Defer
        // their reasoning Markdown and tool rows until the reader expands the
        // turn: building them up front kept a large hidden DOM per past answer.
        if (!entry.hiddenByTurn) entry.resetDisclosures();
        entry.hiddenByTurn = true;
        entry.el.hidden = true;
        entry.materialize = () => updateProcessGroup(entry, item, policy, streaming, pane);
      } else {
        entry.materialize = null;
        entry.hiddenByTurn = false;
        updateProcessGroup(entry, item, policy, streaming, pane);
        entry.el.hidden = false;
      }
    } else {
      const isLast = item === lastEntry;
      const complete = !(streaming && isLast);
      updateReply(message, entry, force, pane, item, isLast, !streaming, complete);
    }
    if (cursor === entry.el) cursor = cursor.nextSibling;
    else container.insertBefore(entry.el, cursor);
  }

  for (const [key, entry] of node.segNodes) {
    if (liveKeys.has(key)) continue;
    entry.el.remove();
    node.segNodes.delete(key);
  }
}

/** Settles the process-group bodies a message owns, once the message is in the
 * transcript: an open body follows its newest line while its group runs. */
function settleToolsStrips(node) {
  if (!node.segNodes) return;
  for (const entry of node.segNodes.values()) {
    if (entry.kind !== "group" || entry.el.hidden || !entry.details.open) continue;
    if (entry.details.dataset.stick !== "0") {
      entry.body.scrollTop = entry.body.scrollHeight;
    }
    updateScrollMask(entry.body);
  }
}

/** Paints the turn's answer: always-open Markdown. ZCode shows the reply
 * itself, never a fold, so there is no summary and no open/closed state — the
 * answer is the transcript's body text.
 *
 * `MarkdownView` does the incremental work: blocks whose source did not change
 * keep their DOM, and only the tail is rebuilt per batch. `force` exists
 * because a retried attempt can leave a reply the same length as the abandoned
 * one, which the render memo's length signature cannot see. */
function updateReply(message, entry, force, pane, seg, isLastBlock, settled, complete = !settled) {
  const text = seg.text || "";
  const streaming = !complete;
  entry.el.hidden = !text && !streaming;
  entry.lastMessage = message;
  if (!text) {
    // A run that has not produced text yet still holds the answer's slot, so
    // the composer's "waiting" line is not mistaken for the whole reply.
    if (streaming || entry.view) paintReply(entry, message, "", complete);
    return;
  }
  // A finished reply carries no caret; the streaming tail does.
  paintReply(entry, message, text, complete);
}
function updateError(message, node) {
  const error = message.error || "";
  node.error.hidden = !error;
  if (node.error.textContent !== error) node.error.textContent = error;
}

function updateFoot(message, node) {
  const foot = node.foot;
  // The footer carries only the turn's outcome ("Stopped", "Failed") and the
  // copy action. Its duration, token split and cache ratio were a second
  // readout of figures the composer already shows above the field, and they
  // sat at the conversation's bottom-left where the eye expects nothing.
  const statusText =
    message.status === "cancelled" ? t("msg.stopped") : message.status === "error" ? t("msg.failed") : "";
  const withCopy = Boolean(message.text) && message.status !== "streaming";
  foot.hidden = !statusText && !withCopy;
  if (foot.hidden) {
    if (foot.childNodes.length) foot.replaceChildren();
    node.footSignature = "";
    return;
  }
  if (statusText && node.footSignature !== statusText) {
    node.footSignature = statusText;
    foot.replaceChildren(span("msg-state", statusText));
  }
  if (withCopy && !foot.contains(node.copy)) foot.appendChild(node.copy);
  if (!withCopy && foot.contains(node.copy)) node.copy.remove();
}

/** A duration as m:ss, or h:mm:ss for an hour or more. */
function formatDuration(ms) {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  const two = (value) => String(value).padStart(2, "0");
  return hours > 0 ? `${hours}:${two(minutes)}:${two(rest)}` : `${minutes}:${two(rest)}`;
}

/** An elapsed span in adaptive units: 45s, 2m 5s, 1h 2m 3s. Zero-valued
 * smaller units are omitted once a larger unit is shown. */
function formatAdaptiveDuration(totalSeconds) {
  const total = Math.max(0, Math.round(Number(totalSeconds) || 0));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const parts = [];
  if (hours > 0) parts.push(t("time.hours", { hours }));
  if (minutes > 0) parts.push(t("time.minutes", { minutes }));
  if (seconds > 0 || parts.length === 0) parts.push(t("time.seconds", { seconds }));
  return parts.join(" ");
}

/** A token count for the usage figures, in the vendors' decimal units: token
 * windows are published as 200K / 1M, so 200000 must read "200K" here (the
 * settings page's `formatTokens` uses binary units for K/M entry boxes).
 * Compact like DeepSeek Harness: 517 / 12.2K / 517K / 1.2M. */
function formatTokenCount(count) {
  const n = Math.max(0, Number(count) || 0);
  const scaled = (value) => (value >= 100 ? String(Math.round(value)) : String(Math.round(value * 10) / 10));
  if (n < 1_000) return String(Math.round(n));
  if (n < 1_000_000) return `${scaled(n / 1_000)}K`;
  return `${scaled(n / 1_000_000)}M`;
}

/** Exact token count with locale digit grouping, for the breakdown panel. */
function formatExactTokenCount(count) {
  const n = Math.max(0, Math.round(Number(count) || 0));
  try {
    return new Intl.NumberFormat(state.locale === "zh" ? "zh-CN" : "en-US").format(n);
  } catch {
    return String(n);
  }
}

/** Decode throughput figure, as DeepSeek Harness formats it: whole tokens
 * from ten up, one decimal below. */
function formatSpeed(value) {
  const clamped = Math.max(0, Number(value) || 0);
  return clamped >= 10 ? String(Math.round(clamped)) : String(Math.round(clamped * 10) / 10);
}

/** Honest cache-hit percentage: a partial hit never rounds up to 100. */
function cacheHitPercent(usage) {
  const prompt = usage.prompt || (usage.input || 0) + (usage.cacheRead || 0) + (usage.cacheWrite || 0);
  if (!prompt) return null;
  const read = Math.max(0, usage.cacheRead || 0);
  if (read >= prompt) return "100";
  const pct = (read / prompt) * 100;
  const rounded = Math.round(pct);
  if (rounded < 100) return String(rounded);
  return pct.toFixed(2).replace(/0+$/, "").replace(/\.$/, "");
}

/** Rough token count of streamed text while the CLI has not reported usage
 * yet. CJK characters are roughly one token each; other text averages about
 * four characters per token. Dividing every character by four undercounted
 * Chinese reasoning several times over during thinking. */
function estimateTokens(text) {
  if (!text) return 0;
  let cjk = 0;
  let other = 0;
  for (const ch of text) {
    const code = ch.codePointAt(0);
    if (
      (code >= 0x2e80 && code <= 0x9fff) ||
      (code >= 0xac00 && code <= 0xd7af) ||
      (code >= 0xf900 && code <= 0xfaff) ||
      (code >= 0xff00 && code <= 0xffef) ||
      (code >= 0x20000 && code <= 0x2fa1f)
    ) {
      cjk += 1;
    } else {
      other += 1;
    }
  }
  return cjk + other / 4;
}

/** The live-rate tracker of one tab: tokens and decode time streamed since
 * the last provider usage report, and the open output stretch's start. */
function freshLiveRate() {
  return { sinceTokens: 0, sinceMs: 0, stretchStart: 0 };
}

/** Forgets the live-rate tracker at the start of a turn, so the next turn's
 * rate is not mixed with the previous one's streamed text or clocks. */
function resetLiveRate(pane) {
  if (!pane) return;
  pane.liveRate = freshLiveRate();
}

/** Adds streamed output to a tab's live rate. The first delta after a turn
 * start or a tool wait opens a decode stretch; time spent waiting on tools is
 * banked on pause and never dilutes the tokens-per-second figure. */
function noteLiveOutput(pane, text) {
  if (!pane.liveRate) pane.liveRate = freshLiveRate();
  if (!text) return;
  const rate = pane.liveRate;
  const now = Date.now();
  if (!rate.stretchStart) rate.stretchStart = now;
  rate.sinceTokens += estimateTokens(text);
}

/** Closes the open output stretch (at a tool call or a usage report), banking
 * its elapsed time. The next delta opens a new stretch. */
function pauseLiveRate(pane, at = Date.now()) {
  const rate = pane.liveRate;
  if (!rate || !rate.stretchStart) return;
  rate.sinceMs += Math.max(0, at - rate.stretchStart);
  rate.stretchStart = 0;
}

/** Output tokens per second for the running turn, measured the way DeepSeek
 * Harness' decode figure is: provider output tokens over the decode span from
 * the first output delta to the last, with tool waits excluded.
 *
 * Provider usage arrives only when a step finishes, so while a step streams
 * (thinking or answering) the output after the last report is estimated from
 * the streamed text and added to that reported base. The earlier code divided
 * the last report's token count by the whole elapsed time since the turn's
 * first token: during the next thinking stretch — and with Chinese reasoning
 * counted at a quarter token per character — the pill dropped to single or
 * double digits until the next report arrived. */
function liveSpeed(pane = shownPane) {
  if (!pane) return { speed: 0, estimated: false };
  const running = pane.runningMessageId
    ? pane.messages.find((message) => message.id === pane.runningMessageId)
    : null;
  if (!running || running.status !== "streaming") return { speed: 0, estimated: false };
  const rate = pane.liveRate || (pane.liveRate = freshLiveRate());
  const now = Date.now();
  const activeMs = rate.stretchStart ? Math.max(0, now - rate.stretchStart) : 0;
  const usage = pane.liveUsage;
  // The last provider report is the exact base (its decodeMs already excludes
  // completed stretches' tool waits); only output streamed after it is added
  // from the estimate.
  const reported = usage && usage.output > 0 && usage.decodeMs > 0 ? usage : null;
  const tokens = (reported ? reported.output : 0) + rate.sinceTokens;
  const ms = (reported ? reported.decodeMs : 0) + rate.sinceMs + activeMs;
  const estimated = !reported || rate.sinceTokens > 0;
  if (tokens <= 0 || ms < 700) return { speed: 0, estimated };
  if (!reported && tokens < 6) return { speed: 0, estimated };
  return { speed: tokens / (ms / 1000), estimated };
}

/** Whole-session decode speed: output tokens over the time actually spent
 * generating them (first token to last token of each model step, tool waits
 * excluded). Turns saved before timing existed fall back to their wall clock. */
function sessionSpeed(pane = shownPane) {
  if (!pane) return { speed: 0, estimated: false };
  let tokens = 0;
  let ms = 0;
  for (const message of pane.messages) {
    const usage = message.usage;
    if (!usage || !usage.output) continue;
    const decode = usage.decodeMs > 0 ? usage.decodeMs : usage.elapsedMs;
    if (decode > 0) {
      tokens += usage.output;
      ms += decode;
    }
  }
  if (!ms) return { speed: 0, estimated: false };
  return { speed: tokens / (ms / 1000), estimated: false };
}

/** What the speed pill shows: the running turn's live rate when there is one,
 * otherwise the conversation's decode speed over its finished turns. */
function currentSpeed(pane = shownPane) {
  const live = liveSpeed(pane);
  if (live.speed > 0) return live;
  return sessionSpeed(pane);
}

/** Normalizes a usage record from either side: the plugin's camelCase turn
 * totals, or a delta that only carries a few of them.
 *
 * `prompt` is the whole prompt the request sent. The plugin computes it per
 * dialect (Anthropic's `input_tokens` excludes the cache, ZCode's includes it),
 * so it is preferred when present; the fallback sum is only for a record that
 * did not carry one. */
function normalizeUsage(usage) {
  if (!usage) return null;
  const number = (value) => (typeof value === "number" && Number.isFinite(value) && value > 0 ? value : 0);
  const prompt = number(usage.prompt) || number(usage.input) + number(usage.cacheRead) + number(usage.cacheWrite);
  return {
    input: number(usage.input),
    output: number(usage.output),
    cacheRead: number(usage.cacheRead),
    cacheWrite: number(usage.cacheWrite),
    reasoning: number(usage.reasoning),
    context: number(usage.context),
    contextWindow: number(usage.contextWindow) || 0,
    elapsedMs: number(usage.elapsedMs),
    decodeMs: number(usage.decodeMs),
    ttftMs: number(usage.ttftMs),
    prompt,
  };
}

function span(className, text) {
  const element = document.createElement("span");
  element.className = className;
  element.textContent = text;
  return element;
}

/** The turn whose changed files the composer shows: the tab's newest reply that
 * changed files.
 *
 * It is the newest such turn rather than strictly the last reply, because a
 * turn that changed nothing would otherwise take away the only place a
 * still-unresolved file can be accepted or reverted. The bar therefore keeps
 * the last list of changes until the next turn replaces it with its own. */
function latestChangesMessage(pane = shownPane) {
  if (!pane) return null;
  for (let i = pane.messages.length - 1; i >= 0; i--) {
    const message = pane.messages[i];
    if (message.role === "assistant" && message.changes?.length) return message;
  }
  return null;
}

/** One changed-file row: the path area opens the file, the actions sit at its
 * right end. A row is a div, not a button, because it nests its own buttons. */
function changeRow(change, message, label = change.path) {
  const status = change.status || "modified";
  const kept = new Set(message?.changesKept || []);
  const reverted = new Set(message?.changesReverted || []);
  const isReverted = reverted.has(change.path);
  const row = document.createElement("div");
  row.className = "change-row";
  if (kept.has(change.path)) row.dataset.kept = "1";
  if (isReverted) row.dataset.reverted = "1";

  const open = document.createElement("button");
  open.type = "button";
  open.className = "change-open";
  const badge = document.createElement("span");
  badge.className = `change-icon ${status}`;
  badge.textContent = status === "added" ? "A" : status === "deleted" ? "D" : status === "renamed" ? "R" : "M";
  const path = document.createElement("span");
  path.className = "change-path";
  path.title = change.path;
  const labelText = String(label ?? change.path);
  const cut = Math.max(labelText.lastIndexOf("/"), labelText.lastIndexOf("\\"));
  if (cut > 0) {
    const dir = document.createElement("span");
    dir.className = "change-dir";
    dir.textContent = labelText.slice(0, cut + 1);
    path.append(dir, document.createTextNode(labelText.slice(cut + 1)));
  } else {
    path.textContent = labelText;
  }
  open.append(badge, path);
  if (typeof change.added === "number" || typeof change.removed === "number") {
    const stat = document.createElement("span");
    stat.className = "change-stat";
    if (change.added) stat.innerHTML += `<span class="add">+${change.added}</span>`;
    if (change.removed) stat.innerHTML += `<span class="del">−${change.removed}</span>`;
    open.appendChild(stat);
  }
  open.addEventListener("click", () => {
    post({ op: "open", path: change.path, line: 0, column: 0 });
  });
  row.appendChild(open);

  const actions = document.createElement("div");
  actions.className = "change-actions";
  // A rolled-back file keeps its row for the record, but no longer offers
  // compare/revert: its "after" is gone and the buttons would act on a file
  // that no longer matters.
  if (isReverted) {
    const note = document.createElement("span");
    note.className = "change-reverted";
    note.textContent = t("changes.reverted");
    actions.appendChild(note);
  }
  // Compare needs a captured pre- or post-image; revert needs one too. Neither
  // is offered on a chat reloaded in a fresh instance, where the ledger no
  // longer holds the text (`canDiff`/`canRevert` are false then). Every action
  // here is an icon button: the row is a path with three quiet glyphs, and the
  // tooltip names the action.
  if (!isReverted && change.canDiff) {
    const diff = document.createElement("button");
    diff.type = "button";
    diff.className = "icon-btn small change-action";
    diff.innerHTML = ICONS.compare;
    diff.setAttribute("aria-label", t("changes.compare"));
    diff.addEventListener("click", () => {
      post({ op: "diff", path: change.path, messageId: message?.id || "", status, chatId: shownPane?.activeChatId || "" });
    });
    actions.appendChild(diff);
  }
  let revert = null;
  if (change.canRevert) {
    revert = document.createElement("button");
    revert.type = "button";
    revert.className = "icon-btn small change-action danger";
    revert.innerHTML = ICONS.revert;
    revert.setAttribute("aria-label", t("changes.revert"));
    revert.disabled = kept.has(change.path);
    revert.addEventListener("click", async () => {
      const ok = await confirmDialog({
        title: t("changes.revert"),
        body: t("changes.revertConfirm", { path: change.path }),
        confirm: t("changes.revert"),
        danger: true,
      });
      if (!ok) return;
      post({ op: "revert", path: change.path, messageId: message?.id || "", status, chatId: shownPane?.activeChatId || "" });
    });
    actions.appendChild(revert);
  }
  // "Accept" marks the row so its revert is disabled — the change is what the
  // user wants to hold. It is local UI state on the message, kept across
  // re-renders; only the two buttons flip here.
  const keep = document.createElement("button");
  keep.type = "button";
  keep.className = "icon-btn small change-action";
  keep.innerHTML = ICONS.accept;
  keep.setAttribute("aria-label", t("changes.keep"));
  keep.disabled = kept.has(change.path);
  keep.addEventListener("click", () => {
    if (!message) return;
    message.changesKept = [...new Set([...(message.changesKept || []), change.path])];
    keep.setAttribute("aria-label", t("changes.kept"));
    keep.disabled = true;
    row.dataset.kept = "1";
    if (revert) revert.disabled = true;
    refreshStatusPanel();
  });
  actions.appendChild(keep);
  row.appendChild(actions);
  return row;
}

/** The changed-files tab's content: a head with the file count and the two
 * bulk actions, then the rows. */
function renderChangesContent(message) {
  const changes = message.changes || [];
  const frag = document.createDocumentFragment();

  const head = document.createElement("div");
  head.className = "status-content-head";
  const title = document.createElement("span");
  title.className = "status-content-title";
  title.textContent = t("changes.files", { count: changes.length });
  head.appendChild(title);

  const reverted = new Set(message.changesReverted || []);
  const kept = new Set(message.changesKept || []);
  const bulk = document.createElement("span");
  bulk.className = "changes-bulk";
  const live = changes.filter((change) => !reverted.has(change.path));

  const acceptAll = document.createElement("button");
  acceptAll.type = "button";
  acceptAll.className = "icon-btn small change-action";
  acceptAll.innerHTML = ICONS.accept;
  acceptAll.setAttribute("aria-label", t("changes.acceptAll"));
  acceptAll.disabled = live.length === 0 || live.every((change) => kept.has(change.path));
  acceptAll.addEventListener("click", () => {
    message.changesKept = [...new Set([...(message.changesKept || []), ...live.map((c) => c.path)])];
    refreshStatusPanel();
  });
  bulk.appendChild(acceptAll);

  const revertAll = document.createElement("button");
  revertAll.type = "button";
  revertAll.className = "icon-btn small change-action danger";
  revertAll.innerHTML = ICONS.revert;
  revertAll.setAttribute("aria-label", t("changes.revertAll"));
  const revertable = live.filter((change) => change.canRevert && !kept.has(change.path));
  revertAll.disabled = revertable.length === 0;
  revertAll.addEventListener("click", async () => {
    const ok = await confirmDialog({
      title: t("changes.revertAll"),
      body: t("changes.revertAllConfirm", { count: revertable.length }),
      confirm: t("changes.revertAll"),
      danger: true,
    });
    if (!ok) return;
    // One request for the whole set: the plugin rolls each file back without
    // opening it, and answers one `reverted` per path.
    post({
      op: "revert-many",
      messageId: message.id || "",
      chatId: shownPane?.activeChatId || "",
      paths: revertable.map((change) => ({ path: change.path, status: change.status || "modified" })),
    });
  });
  bulk.appendChild(revertAll);
  head.appendChild(bulk);
  frag.appendChild(head);

  const list = document.createElement("div");
  list.className = "status-list";
  const labels = shortenPathLabels(changes.map((change) => change.path));
  changes.forEach((change, index) => list.appendChild(changeRow(change, message, labels[index])));
  frag.appendChild(list);
  return frag;
}

/** One tool call row, built once and patched in place. The row follows dsh's
 * ToolRow: an activity icon, a localized title, a one-line argument summary,
 * optional exit/diff badges, its own clock and status marker; opening it shows
 * the typed card derived by `render/tools.js` (terminal, diff, read, search,
 * web) or the generic IN/OUT card. */
function createToolNode() {
  const details = document.createElement("details");
  details.className = "tool";

  const summary = document.createElement("summary");
  const leading = renderEl("span", "t-leading");
  const chev = renderEl("span", "fold-chev");
  chev.innerHTML = ICONS.chevronDown;
  const icon = renderEl("span", "t-icon");
  leading.append(icon, chev);
  const name = renderEl("span", "t-name");
  const sep = renderEl("span", "t-sep");
  sep.setAttribute("aria-hidden", "true");
  // The argument summary is a button because file-tool paths open the file
  // (dsh's dotted-underline fileLink). Without a path it behaves as plain text
  // and the click falls through to the row's own disclosure toggle.
  const detail = renderEl("button", "t-detail");
  detail.type = "button";
  detail.tabIndex = -1;
  const suffix = renderEl("span", "t-suffix");
  suffix.hidden = true;
  const elapsed = renderEl("span", "t-elapsed");
  const status = renderEl("span", "t-status");
  summary.append(leading, name, sep, detail, suffix, elapsed, status);
  details.appendChild(summary);

  summary.addEventListener("click", (event) => {
    event.preventDefault();
    details.open = !details.open;
    details.dataset.userToggled = "1";
    if (details.open) paintToolCard(entry, entry.lastView);
  });
  detail.addEventListener("click", (event) => {
    const path = detail.dataset.filePath || "";
    if (!path) return;
    event.preventDefault();
    event.stopPropagation();
    post({ op: "open", path, line: 0, column: 0 });
  });
  detail.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") event.stopPropagation();
  });

  const body = renderEl("div", "t-body");
  body.hidden = true;
  details.appendChild(body);

  const entry = {
    kind: "tool",
    el: details,
    details,
    icon,
    name,
    sep,
    detail,
    suffix,
    elapsed,
    status,
    body,
    cardSig: "",
    cardKind: "",
    cardRefs: null,
    lightSig: "",
    lightInput: null,
    lightOutput: null,
    paintedState: "",
    statusHtml: "",
    iconCache: "",
    suffixCache: "",
    elapsedCache: null,
    ticking: false,
    tool: null,
    rawToolRef: null,
    rawStatus: "",
    lastSettled: null,
    lastLocale: "",
    lastView: null,
    errorOpenedFor: null,
  };
  // A card's expanded body is built the first time the row opens. Settled
  // history keeps hundreds of collapsed rows; constructing every diff/read/
  // terminal card (and its hidden "show more" rows) up front held a large
  // shadow DOM for content the reader may never open.
  details.addEventListener("toggle", () => {
    if (details.open) paintToolCard(entry, entry.lastView);
  });
  return entry;
}

/** Adds rows to a card, hiding everything after `maxLines` behind a "show
 * more" button (dsh's DiffBlock/ReadBlock/SearchBlock row caps). */
function appendLimitedRows(container, rows, maxLines, moreLabel) {
  if (rows.length <= maxLines) {
    for (const row of rows) container.appendChild(row);
    return;
  }
  const hidden = [];
  rows.forEach((row, index) => {
    if (index >= maxLines) {
      row.hidden = true;
      hidden.push(row);
    }
    container.appendChild(row);
  });
  const more = renderEl("button", "t-more", moreLabel);
  more.type = "button";
  more.addEventListener("click", (event) => {
    event.preventDefault();
    event.stopPropagation();
    for (const row of hidden) row.hidden = false;
    more.remove();
  });
  container.appendChild(more);
}

function buildTerminalCard(view, entry) {
  const card = renderEl("div", "t-card t-card-terminal");
  const head = renderEl("div", "term-head");
  head.append(renderEl("span", "term-prompt", "$"), renderEl("span", "term-cmd", view.card.command));
  if (view.card.cwd) {
    head.appendChild(createPathLink("term-cwd", view.card.cwd, 0, 0, view.card.cwd));
  }
  const out = renderEl("pre", "term-out");
  const foot = renderEl("div", "card-foot");
  const badge = renderEl("span", "card-badge");
  foot.appendChild(badge);
  card.append(head, out, foot);
  entry.cardRefs = { termOut: out, termBadge: badge, termText: null };
  return card;
}

function buildDiffCard(view) {
  const card = renderEl("div", "t-card t-card-diff");
  const rows = [];
  for (const file of view.card.files) {
    const head = renderEl("div", "diff-file");
    head.append(createPathLink("diff-path", file.path, 0, 0, file.path));
    const stat = renderEl("span", "diff-file-stat");
    stat.append(renderEl("span", "diff-add", `+${file.additions}`), document.createTextNode(" "));
    stat.append(renderEl("span", "diff-del", `-${file.deletions}`));
    head.appendChild(stat);
    rows.push(head);
    for (const line of file.lines) {
      let cls = "diff-line diff-ctx";
      let text = `  ${line.text}`;
      if (line.type === "add") {
        cls = "diff-line diff-add";
        text = `+ ${line.text}`;
      } else if (line.type === "del") {
        cls = "diff-line diff-del";
        text = `- ${line.text}`;
      } else if (line.type === "gap") {
        cls = "diff-line diff-gap";
        text = line.text;
      }
      rows.push(renderEl("div", cls, text));
    }
  }
  const extra = Math.max(0, rows.length - DIFF_MAX_LINES);
  appendLimitedRows(card, rows, DIFF_MAX_LINES, t("tool.diff.expandRest", { count: extra }));
  return card;
}

function buildReadCard(view) {
  const card = renderEl("div", "t-card t-card-read");
  const head = renderEl("div", "read-file");
  const firstLine = view.card.lines[0]?.number || 0;
  head.append(createPathLink("read-path", view.card.path, firstLine, 0, view.card.path));
  card.appendChild(head);
  const rows = view.card.lines.map((line) => createPathLink(
    "read-line",
    view.card.path,
    line.number,
    0,
    renderEl("span", "read-num", String(line.number)),
    renderEl("span", "read-text", line.text),
  ));
  const extra = Math.max(0, rows.length - READ_MAX_LINES);
  appendLimitedRows(card, rows, READ_MAX_LINES, t("tool.read.expandRest", { count: extra }));
  if (view.card.totalKnown === true && view.card.totalLines > view.card.lines.length) {
    card.appendChild(renderEl("div", "card-note", t("tool.read.window", {
      shown: view.card.lines.length,
      total: view.card.totalLines,
    })));
  }
  return card;
}

function buildSearchCard(view) {
  const card = renderEl("div", "t-card t-card-search");
  const rows = [];
  if (view.card.total === 0) {
    card.appendChild(renderEl("div", "card-note", t("tool.search.noResults")));
    return card;
  }
  if (view.card.shape === "matches") {
    card.appendChild(renderEl("div", "card-note", t("tool.search.matches", {
      shown: view.card.total,
      files: view.card.files.length,
    })));
    for (const file of view.card.files) {
      rows.push(createPathLink("search-file", file.path, 0, 0, file.path));
      for (const match of file.matches) {
        rows.push(createPathLink(
          "search-line",
          file.path,
          match.lineNumber,
          0,
          renderEl("span", "search-num", String(match.lineNumber)),
          renderEl("span", "search-text", match.line),
        ));
      }
    }
  } else {
    card.appendChild(renderEl("div", "card-note", t("tool.search.paths", { shown: view.card.paths.length })));
    for (const path of view.card.paths) {
      rows.push(createPathLink("search-path", path, 0, 0, path));
    }
  }
  const extra = Math.max(0, rows.length - SEARCH_MAX_LINES);
  appendLimitedRows(card, rows, SEARCH_MAX_LINES, t("tool.search.expandRest", { count: extra }));
  return card;
}

function buildWebCard(view) {
  const card = renderEl("div", "t-card t-card-web");
  const head = renderEl("div", "web-head");
  if (view.card.query) head.appendChild(renderEl("span", "web-query", view.card.query));
  if (view.card.url) {
    if (view.card.href) {
      const link = renderEl("a", "web-link", view.card.url);
      link.href = view.card.href;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      head.appendChild(link);
    } else {
      head.appendChild(renderEl("span", "web-url", view.card.url));
    }
  }
  if (head.childElementCount) card.appendChild(head);
  if (view.card.content.trim() === "") {
    card.appendChild(renderEl("div", "card-note", t("tool.web.noResults")));
  } else {
    card.appendChild(renderEl("pre", "web-content", view.card.content));
  }
  return card;
}

function buildTodoCard(view) {
  const card = renderEl("div", "t-card t-card-todo");
  if (view.card.items.length === 0) {
    card.appendChild(renderEl("div", "card-note", t("tool.todo.empty")));
    return card;
  }
  for (const item of view.card.items) {
    const row = renderEl("div", `todo-item todo-${item.status}`);
    const icon = renderEl("span", "todo-status");
    icon.innerHTML = item.status === "completed"
      ? ICONS.check
      : item.status === "in_progress" ? ICONS.half : ICONS.circle;
    icon.setAttribute("aria-label", t(`tool.todo.status.${item.status}`));
    row.append(icon, renderEl("span", "todo-text", item.content));
    card.appendChild(row);
  }
  return card;
}

function buildGenericCard(view, entry) {
  const card = renderEl("div", "t-card t-card-generic");
  const refs = {};
  const addSection = (key, label, text) => {
    if (text === null || text === undefined) return;
    const sec = renderEl("div", `t-section t-section-${key}`);
    sec.appendChild(renderEl("div", "t-label", label));
    const pre = renderEl("pre", `t-pre io-${key}-text`);
    sec.appendChild(pre);
    card.appendChild(sec);
    refs[key] = pre;
  };
  addSection("input", t("tool.input"), view.card.inputText);
  addSection("output", t("tool.output"), view.card.outputText);
  if (view.state === "error" && refs.output) refs.output.dataset.error = "1";
  entry.cardRefs = refs;
  return card;
}

function buildToolCard(view, entry) {
  entry.cardRefs = null;
  switch (view.card.kind) {
    case "terminal":
      return buildTerminalCard(view, entry);
    case "diff":
      return buildDiffCard(view);
    case "read":
      return buildReadCard(view);
    case "search":
      return buildSearchCard(view);
    case "web":
      return buildWebCard(view);
    case "todo":
      return buildTodoCard(view);
    default:
      return buildGenericCard(view, entry);
  }
}

function toolCardStructure(view) {
  const card = view.card;
  const parts = [state.locale || "", view.state, view.variant, card.kind];
  if (card.kind === "terminal") {
    parts.push(card.command, card.cwd || "");
  } else if (card.kind === "generic") {
    parts.push(String(card.inputText !== null && card.inputText !== undefined),
      String(card.outputText !== null && card.outputText !== undefined));
  } else if (card.kind === "diff") {
    parts.push(card.files.map((file) => `${file.path}:${file.additions}:${file.deletions}:${contentHash(
      file.lines.map((line) => `${line.type}:${line.text}`).join("\n"),
    )}`).join("|"));
  } else if (card.kind === "read") {
    parts.push(
      card.path,
      String(card.lines.length),
      String(card.totalLines),
      String(card.totalKnown === true),
      contentHash(card.lines.map((line) => `${line.number}:${line.text}`).join("\n")),
    );
  } else if (card.kind === "search") {
    const body = card.shape === "matches"
      ? card.files.map((file) => `${file.path}\n${file.matches.map((match) => `${match.lineNumber}:${match.line}`).join("\n")}`).join("\n\n")
      : (card.paths || []).join("\n");
    parts.push(card.shape, String(card.total), contentHash(body));
  } else if (card.kind === "web") {
    parts.push(card.mode, card.url || "", contentHash(card.content));
  } else if (card.kind === "todo") {
    parts.push(String(card.done), String(card.total), contentHash(
      card.items.map((item) => `${item.status}:${item.content}`).join("\n"),
    ));
  }
  return parts.join("\u0001");
}

/** Patches the parts of a structured card that change while its tool runs
 * (terminal output and status, generic IN/OUT text), keeping the DOM and the
 * reader's scroll position stable across stream deltas. */
function updateToolCard(entry, view) {
  const refs = entry.cardRefs;
  if (!refs) return;
  if (view.card.kind === "terminal") {
    if (refs.termOut) {
      const output = view.card.output || "";
      const text = output === "" ? t("tool.terminal.noOutput") : output;
      if (refs.termText !== text) {
        refs.termText = text;
        fillPathLinks(refs.termOut, text);
      }
    }
    if (refs.termBadge) {
      let label;
      let stateName = "done";
      if (view.state === "running") {
        label = t("tool.terminal.running");
        stateName = "running";
      } else if (view.exitLabel) {
        label = view.exitLabel;
        stateName = "failed";
      } else if (view.state === "error") {
        label = t("tool.terminal.failed");
        stateName = "failed";
      } else {
        label = t("tool.terminal.done");
      }
      if (refs.termBadge.textContent !== label) refs.termBadge.textContent = label;
      refs.termBadge.dataset.state = stateName;
    }
  } else if (view.card.kind === "generic") {
    if (refs.input) {
      const text = view.card.inputText || "";
      if (refs.inputText !== text) {
        refs.inputText = text;
        fillPathLinks(refs.input, text);
      }
    }
    if (refs.output) {
      const text = view.card.outputText || "";
      if (refs.outputText !== text) {
        refs.outputText = text;
        fillPathLinks(refs.output, text);
      }
      if (view.state === "error") refs.output.dataset.error = "1";
      else delete refs.output.dataset.error;
    }
  }
}

function updateToolNode(rawTool, entry, settled = false) {
  const locale = state.locale || "";
  // Most rows in a tool-heavy turn are settled and unchanged on each stream
  // delta. Comparing identity/status/settled/locale first skips the signature
  // string and view derivation for all of them.
  if (
    entry.rawToolRef === rawTool
    && entry.rawStatus === rawTool?.status
    && entry.lastSettled === settled
    && entry.lastLocale === locale
    && entry.el.dataset.status
  ) {
    return;
  }
  entry.rawToolRef = rawTool;
  entry.rawStatus = rawTool?.status;
  entry.lastSettled = settled;
  entry.lastLocale = locale;
  const tool = settled && rawTool.status === "running" ? { ...rawTool, status: "completed" } : rawTool;
  const input = String(tool.input || "");
  const output = String(tool.output || "");
  const light = [
    tool.id || "",
    tool.name || "",
    tool.status || "",
    input.length,
    output.length,
    tool.startedAt || 0,
    settled ? 1 : 0,
    locale,
  ].join("|");
  if (
    entry.lightSig === light
    && entry.lightInput === input
    && entry.lightOutput === output
    && entry.el.dataset.status
  ) {
    return;
  }
  entry.lightSig = light;
  entry.lightInput = input;
  entry.lightOutput = output;
  entry.tool = tool;

  const view = deriveToolView(tool, t);
  entry.lastView = view;
  const stateName = view.state === "completed" ? "completed" : view.state === "error" ? "error" : "running";
  entry.paintedState = stateName;
  entry.el.dataset.status = stateName;
  entry.el.dataset.variant = view.variant;
  entry.el.dataset.tool = view.name;
  if (view.state === "error" && entry.errorOpenedFor !== tool.id) {
    entry.errorOpenedFor = tool.id;
    entry.el.open = true;
  }
  const iconHtml = ACTIVITY_ICONS[view.activity] || ICONS.tool;
  if (entry.iconCache !== iconHtml) {
    entry.iconCache = iconHtml;
    entry.icon.innerHTML = iconHtml;
  }
  if (entry.name.textContent !== view.title) entry.name.textContent = view.title;
  if (entry.detail.textContent !== view.summary) entry.detail.textContent = view.summary;
  const filePath = view.filePath && view.state !== "error" && pathExists(view.filePath)
    ? view.filePath
    : "";
  if ((entry.detail.dataset.filePath || "") !== filePath) {
    if (filePath) {
      entry.detail.dataset.filePath = filePath;
      entry.detail.tabIndex = 0;
    } else {
      delete entry.detail.dataset.filePath;
      entry.detail.tabIndex = -1;
    }
    entry.detail.classList.toggle("t-detail-link", filePath !== "");
  }
  entry.sep.hidden = view.summary === "";

  let suffixKey = "";
  if (view.exitLabel) suffixKey = `exit:${view.exitLabel}`;
  else if (view.diffStat && (view.diffStat.added || view.diffStat.removed)) {
    suffixKey = `diff:${view.diffStat.added}:${view.diffStat.removed}`;
  }
  if (entry.suffixCache !== suffixKey) {
    entry.suffixCache = suffixKey;
    if (view.exitLabel) {
      entry.suffix.hidden = false;
      entry.suffix.dataset.kind = "exit";
      entry.suffix.textContent = view.exitLabel;
    } else if (view.diffStat && (view.diffStat.added || view.diffStat.removed)) {
      entry.suffix.hidden = false;
      entry.suffix.dataset.kind = "diff";
      entry.suffix.replaceChildren(
        renderEl("span", "diff-add", `+${view.diffStat.added}`),
        document.createTextNode(" "),
        renderEl("span", "diff-del", `-${view.diffStat.removed}`),
      );
    } else {
      entry.suffix.hidden = true;
      entry.suffix.textContent = "";
      delete entry.suffix.dataset.kind;
    }
  }

  // A running call shows its own clock, so a long build is visibly alive.
  const started = view.state === "running" ? tool.startedAt || 0 : 0;
  if (started) entry.el.dataset.started = String(started);
  else delete entry.el.dataset.started;
  const seconds = started ? (Date.now() - started) / 1000 : 0;
  entry.ticking = seconds > 0;
  const elapsedText = seconds > 0
    ? `${seconds < 60 ? seconds.toFixed(0) : formatDuration(seconds * 1000)}s`
    : "";
  if (entry.elapsed.textContent !== elapsedText) entry.elapsed.textContent = elapsedText;

  // dsh keeps settled rows quiet: only an in-flight spinner or a failed call's
  // cross appears at the trailing edge; a completed call shows no badge.
  const statusIconHtml = view.state === "running" ? ICONS.spinner : view.state === "error" ? ICONS.cross : "";
  if (entry.statusHtml !== statusIconHtml) {
    entry.statusHtml = statusIconHtml;
    entry.status.innerHTML = statusIconHtml;
  }

  if (entry.el.open) {
    paintToolCard(entry, view);
  } else if (entry.cardSig) {
    // The expanded body is not visible: skip deriving its structure signature
    // (which hashes large diff/read/search outputs) until the row is opened.
    // `lastView` already carries the newest state for the next paint.
    entry.cardSig = "";
  }
}

/** Builds or patches the expanded card body of one tool row. `structure` may
 * be passed when the caller already computed it. */
function paintToolCard(entry, view, structure) {
  if (!view) return;
  if (structure === undefined) structure = toolCardStructure(view);
  if (entry.cardSig !== structure) {
    entry.cardSig = structure;
    entry.cardKind = view.card.kind;
    entry.body.replaceChildren(buildToolCard(view, entry));
    // Builders create the card skeleton; patch its live text/status now so a
    // freshly built (or rebuilt) terminal/generic card is never left blank.
    updateToolCard(entry, view);
    const emptyGeneric = view.card.kind === "generic"
      && (view.card.inputText === null || view.card.inputText === undefined)
      && (view.card.outputText === null || view.card.outputText === undefined);
    entry.body.hidden = emptyGeneric || entry.body.childElementCount === 0;
  } else {
    updateToolCard(entry, view);
  }
}

function agentLabel(id) {
  return state.agents.find((a) => a.id === id)?.label || id || "Agent";
}

function agentInfo(id) {
  return state.agents.find((a) => a.id === id);
}

/** Shell permissions the plugin runs every agent CLI and npm through. */
const SHELL_CAPABILITIES = new Set([
  "process:bash",
  "process:zsh",
  "process:powershell",
  "process:pwsh",
  "process:cmd",
]);

/** An agent whose probe was refused by a missing/stale shell grant. Unlike a
 * refused agent launcher, this says nothing about whether the agent itself is
 * installed — the panel needs the shell permission before it can know. */
function shellDenied(agent) {
  return Boolean(agent?.denied && SHELL_CAPABILITIES.has(agent.deniedCapability || ""));
}

/** The project itself is in Restricted Mode (untrusted), so the host refuses
 * every process before checking any shell or executable grant. */
function projectUntrusted(agent) {
  return Boolean(agent?.projectUntrusted);
}

/** The order every agent list uses: installed agents first, each group
 * alphabetical by label. An agent whose probe has not answered yet keeps its
 * cached `installed` value, so the order does not jump when a refresh starts. */
function orderedAgents() {
  return [...state.agents].sort((a, b) => {
    // Usable agents lead; one that only needs re-approval still counts as
    // installed, since the CLI itself is there. A shell-permission refusal
    // says nothing about the agent, so those rows stay with the missing group.
    // `usable` is coerced to a boolean: `denied` is a message string, and
    // `Number("…")` is NaN — a NaN difference is falsy, so the comparator fell
    // through to the label and an installed-but-denied agent (ZCode) sorted
    // into the missing group.
    const usable = (agent) =>
      Boolean(agent.installed || (agent.denied && !shellDenied(agent) && !projectUntrusted(agent)));
    // Installed first, then agents that cannot be probed because the project
    // is untrusted, then genuinely missing ones.
    const rank = (agent) => (usable(agent) ? 0 : projectUntrusted(agent) ? 1 : 2);
    const diff = rank(a) - rank(b);
    if (diff) return diff;
    return a.label.localeCompare(b.label, undefined, { sensitivity: "base" });
  });
}

/** Picks the first installed agent when the project has no selection yet.
 * Called after a snapshot or an agents update (a fresh install has no cached
 * probe result at first, so the selection arrives with the probes). With no
 * installed agent nothing is selected, and the page shows no agent icon/name. */
function ensureDefaultAgent() {
  if (state.agent) return false;
  const first = orderedAgents().find((agent) => agent.installed && !agent.denied);
  if (!first) return false;
  state.agent = first.id;
  for (const pane of panes) {
    if (pane.agent) continue;
    pane.agent = first.id;
    pane.provider = state.providers[first.id] || "";
    pane.apiFormat = state.apiFormats[first.id] || "";
    pane.model = state.models[first.id] || "";
    pane.emptyAgentSignature = "";
    if (pane === shownPane) state.model = pane.model;
  }
  post({ op: "prefs", agent: first.id });
  return true;
}

// ---------------------------------------------------------------- snapshot

/** The chat's metadata without its transcript. A tab keeps `pane.messages` as
 * its normalized copy; keeping the raw `chat.messages` array from every
 * snapshot as well held a second full copy of the conversation in memory per
 * tab (each snapshot replaces the object, so the previous copy also lingered
 * until GC). */
function chatMeta(chat) {
  if (!chat) return null;
  const { messages: _messages, ...meta } = chat;
  return meta;
}

/** Drops every tab and the per-project view caches when the window's project
 * changes. The panel page survives a project switch, so without this the new
 * project's snapshot was merged into the old project's tabs and history. */
function resetForNewProject() {
  for (const pane of panes) pane.root.remove();
  panes.length = 0;
  shownPane = null;
  tabSeq = 0;
  // A new project starts without an agent until its snapshot/agent list says
  // which one is installed; never carry the previous project's selection.
  state.agent = "";
  state.model = "";
  const pane = createPane("tab-0");
  panes.push(pane);
  shownPane = pane;
  pane.root.hidden = false;
  state.chats = [];
  state.activeChatId = null;
  state.tabsRestored = false;
  state.files = null;
  state.filesProject = "";
  state.filesSignature = null;
  state.filesComplete = null;
  state.filesPending = false;
  if (state.filesRefreshTimer) clearTimeout(state.filesRefreshTimer);
  state.filesRefreshTimer = 0;
  clearKnownPaths();
  state.historySelecting = false;
  state.historySelected = new Set();
  state.historyDirty = true;
  state.mention = { open: false, query: "", items: [], index: 0 };
  if (els.mention) els.mention.hidden = true;
  state.runningChatIds = [];
  runningChats.clear();
  attachmentDataCache.clear();
  attachmentDataPending.clear();
  attachmentDataErrors.clear();
  state.liveUsage = null;
  state.liveStartedAt = 0;
  stopSpeedTimer();
  els.chatTabsRow.hidden = true;
  els.chatTabList.replaceChildren();
  els.chatTabSignature = "";
  els.input.value = "";
  syncInputMirror();
  if (els.permissionDialog) els.permissionDialog.hidden = true;
  renderPermissionDialog();
  renderMessages(true, pane);
  renderStatusPanel(pane);
  renderFilebar();
  renderQueue();
  updateComposerState();
  renderChatTabs();
}

/** Polls for a snapshot after the project closed: the plugin answers
 * `project-none` until the next project is open in this window, then sends
 * that project's snapshot. */
let projectPollTimer = 0;
function stopProjectPoll() {
  if (projectPollTimer) clearInterval(projectPollTimer);
  projectPollTimer = 0;
}
function startProjectPoll() {
  stopProjectPoll();
  projectPollTimer = setInterval(() => {
    if (state.project) {
      stopProjectPoll();
      return;
    }
    post({ op: "ready" });
  }, 700);
}

function applySnapshot(message) {
  // A snapshot for another project means the window switched projects without
  // a `project-closed` event reaching us first: start from a clean panel
  // before applying the new project's state.
  if (state.project && message.project && state.project !== message.project) {
    resetForNewProject();
  }
  const locale = message.locale || "en";
  if (locale !== state.locale) {
    state.locale = locale;
    setLocale(locale);
    applyTranslations();
  }
  // A `light` snapshot carries the list and preferences only (the page asked
  // after a background turn; the transcript it shows is already current).
  const light = message.light === true;
  state.project = message.project || "";
  setProjectRoot(state.project);
  if (state.project && state.filesProject !== state.project) {
    state.filesProject = state.project;
    state.files = null;
    state.filesSignature = null;
    state.filesComplete = null;
    requestProjectFiles(false);
  }
  state.chats = message.chats || [];
  state.agent = message.agent || "";
  state.permission = message.permission || "workspace-write";
  // The stored thinking level, so the composer opens on the choice last made
  // rather than always on "medium".
  state.thinking = message.thinking || state.thinking || "medium";
  const picks = {};
  for (const [id, choice] of Object.entries(state.versionChoices)) {
    if (choice?.selected) picks[id] = choice.selected;
  }
  // A light snapshot names no agent list; keep the one already loaded rather
  // than clearing every picker's source.
  if (Array.isArray(message.agents)) state.agents = message.agents;
  for (const [id, selected] of Object.entries(picks)) {
    if (state.versionChoices[id]) state.versionChoices[id].selected = selected;
  }
  state.versionErrors = { ...(message.versionErrors || {}) };
  const cache = message.versionCache || {};
  for (const [id, versions] of Object.entries(cache)) {
    if (!Array.isArray(versions) || !versions.length) continue;
    const previous = state.versionChoices[id]?.selected || "";
    state.versionChoices[id] = versions.slice();
    state.versionChoices[id].selected = previous && versions.includes(previous) ? previous : "";
    state.versionLoaded[id] = true;
  }
  state.models = message.models || {};
  state.providerList = message.providerList || [];
  // The panel-wide General preferences (defaults keep older plugin builds
  // and snapshots that predate the fields working).
  state.notifyOnFinish = message.notifyOnFinish !== false;
  state.defaultPermission = PERMISSION_MODES.includes(message.defaultPermission)
    ? message.defaultPermission
    : state.defaultPermission;
  const previousWorkDetails = state.workDetails;
  state.workDetails = message.workDetails === "standard" || message.workDetails === "detailed"
    ? message.workDetails
    : state.workDetails;
  const workDetailsChanged = state.workDetails !== previousWorkDetails;
  if (message.commitConfig && typeof message.commitConfig === "object") {
    state.commitConfig = {
      agent: message.commitConfig.agent || "",
      provider: message.commitConfig.provider || "",
      model: message.commitConfig.model || "",
      prompt: message.commitConfig.prompt || "",
    };
  }
  state.providers = message.providers || {};
  state.apiFormats = message.apiFormats || {};
  // First open (or a project whose selected agent is gone): take the first
  // installed agent, or stay unselected when none is installed.
  ensureDefaultAgent();
  // A tick on a chat that no longer exists (deleted here, or pruned by the
  // list's size limit) would keep the header's count and delete action alive
  // for nothing, so the set is narrowed to what the list still holds.
  const liveChats = new Set(state.chats.map((chat) => chat.id));
  for (const id of [...state.historySelected]) {
    if (!liveChats.has(id)) state.historySelected.delete(id);
  }
  if (!state.chats.length) state.historySelecting = false;
  // A tab with no conversation yet starts from the agent's stored route, the
  // same way `selectAgent` seeds it: the composer then shows the provider (and
  // the dialect picked for it) that the first turn will actually use.
  for (const pane of panes) {
    if (pane.activeChatId) continue;
    if (!pane.provider) pane.provider = state.providers[pane.agent] || "";
    if (!pane.apiFormat) pane.apiFormat = state.apiFormats[pane.agent] || "";
  }
  const chatId = message.chat?.id || message.active || null;
  // Which chats have a turn in flight: the list marks them, and switching to
  // one of them shows the turn that is already running.
  state.runningChatIds = Array.isArray(message.runningChats) ? message.runningChats : [];
  runningChats.clear();
  for (const id of state.runningChatIds) runningChats.set(id, true);
  // A snapshot carries the chat the panel is showing. It belongs to the tab
  // already showing that chat; when this page just asked for a different one
  // (a history row, the New chat action, the first reply at startup), it
  // belongs to the tab on screen that is waiting for it. A snapshot requested
  // only to refresh the list must not steal a tab's conversation.
  const target = light
    ? null
    : paneForChat(chatId) ||
      (shownPane?.expectChat ? shownPane : null) ||
      (shownPane && !shownPane.activeChatId ? shownPane : null) ||
      (panes[0] && !panes[0].activeChatId && !panes[0].expectChat ? panes[0] : null);
  if (target) {
    target.expectChat = false;
    target.chat = chatMeta(message.chat);
    target.activeChatId = chatId;
    target.todos = Array.isArray(message.chat?.todos) ? message.chat.todos : [];
    target.subagents = Array.isArray(message.chat?.subagents) ? message.chat.subagents : [];
    // Merge rather than replace: a snapshot arrives after every turn (and on a
    // background chat's finish), and the reader's own UI choices live on the
    // message objects — an open reasoning fold, a collapsed change card, the
    // measured "Thought for Ns". Rebuilding the array from the plugin's copy
    // dropped all of them back to their defaults.
    target.messages = mergeSnapshotMessages(
      target.messages,
      message.chat?.messages || [],
      // A reply with no recorded author belongs to the chat it is stored in.
      message.chat?.agent || "",
    );
    const previousAgent = target.agent;
    if (message.chat?.agent) target.agent = message.chat.agent;
    if (message.chat?.model) target.model = message.chat.model;
    if (message.chat?.permission) target.permission = message.chat.permission;
    if (message.chat?.thinking) target.thinking = message.chat.thinking;
    // The chat's own agent owns its configuration: a pane seeded before the
    // chat arrived (the restored first tab, or a chat loaded into a tab) must
    // not keep the provider picked for the agent it was showing instead.
    if (target.agent !== previousAgent) {
      target.provider = state.providers[target.agent] || "";
      target.apiFormat = state.apiFormats[target.agent] || "";
    }
    // A snapshot replaces the transcript; the live clock follows the turn the
    // backend says is running (a panel reload mid-turn keeps counting).
    target.runningMessageId =
      (message.running || []).find((run) => run.chatId === chatId)?.messageId || null;
    target.liveUsage = null;
    resetLiveRate(target);
    target.liveStartedAt = target.runningMessageId ? Date.now() : 0;
    if (target === panes[0]) {
      state.agent = message.agent || target.agent || state.agent;
      state.permission = message.permission || state.permission;
      state.model = message.chat?.model || state.models[state.agent] || "";
      state.thinking = message.chat?.thinking || state.thinking || "medium";
    }
    if (!target.runningMessageId) stopSpeedTimer();
    target.attached = [];
    renderMessages(false, target);
    // A snapshot that only refreshes the list must not yank a reader who is
    // scrolled up back to the bottom; only a fresh conversation (nothing on
    // screen yet) starts pinned.
    if (!target.stickToBottom) updateJumpBtn(target);
    else scrollToBottom(true, target);
  }
  // Reconcile every tab's running marker with the backend's live runs. A
  // missed `done` used to leave a tab on "Thinking…" with a Stop button that
  // had no process behind it; the snapshot is the authoritative list.
  const liveRuns = Array.isArray(message.running) ? message.running : [];
  let reconciled = false;
  for (const pane of panes) {
    if (pane.pending) continue;
    const run = pane.activeChatId
      ? liveRuns.find((item) => item.chatId === pane.activeChatId)
      : null;
    if (pane.runningMessageId && !run) {
      const wasLocal = String(pane.runningMessageId).startsWith("local-");
      const runningMessage = pane.messages.find((m) => m.id === pane.runningMessageId);
      if (runningMessage && runningMessage.status === "streaming") {
        runningMessage.status = "done";
        if (!runningMessage.finishedAt) runningMessage.finishedAt = Date.now();
        for (const tool of runningMessage.tools || []) {
          if (tool.status === "running") tool.status = "done";
        }
        runningMessage._renderRev = (runningMessage._renderRev || 0) + 1;
      }
      for (const subagent of pane.subagents || []) {
        if (subagent.status === "running") subagent.status = "completed";
      }
      if (pane.permissionRequests?.length) {
        pane.permissionRequests = [];
        if (pane === shownPane) renderPermissionDialog();
      }
      pane.runningMessageId = null;
      pane.liveUsage = null;
      pane.stopping = "";
      // A local placeholder id exists only on the page: a light snapshot
      // cannot rewrite it to the backend's real transcript, so ask for one.
      if (wasLocal) scheduleSnapshotRefresh(true);
      reconciled = true;
      scheduleRender(true, pane);
    } else if (run && pane.runningMessageId && run.messageId !== pane.runningMessageId) {
      // The tab still holds a placeholder id while the backend runs another
      // id for this chat (a missed `accepted`): pull the real transcript.
      scheduleSnapshotRefresh(true);
    } else if (!pane.runningMessageId && pane.stopping) {
      pane.stopping = "";
    }
  }
  if (reconciled) {
    updateComposerState();
    renderChatTabs();
  }
  // Restore the panel's open tabs once per page/project: the first snapshot
  // carries the stored strip. The first tab was just filled from `message.chat`;
  // the extra tabs are rebuilt in order and ask the plugin for their chats.
  if (!light && !state.tabsRestored) {
    state.tabsRestored = true;
    const storedTabs = Array.isArray(message.tabs)
      ? message.tabs.filter((id) => typeof id === "string" && id)
      : [];
    const mainChatId = message.chat?.id || chatId;
    const extraIds = storedTabs.filter((id) => id !== mainChatId);
    const source = panes[0];
    for (const id of extraIds) {
      const pane = createPane(`tab-${++tabSeq}`);
      if (source) {
        pane.agent = source.agent;
        pane.provider = source.provider;
        pane.apiFormat = source.apiFormat;
        pane.model = source.model;
        pane.permission = source.permission;
        pane.thinking = source.thinking;
      }
      const meta = state.chats.find((chat) => chat.id === id);
      if (meta?.agent) {
        pane.agent = meta.agent;
        pane.provider = state.providers[pane.agent] || "";
        pane.apiFormat = state.apiFormats[pane.agent] || "";
      }
      pane.chat = meta ? { ...meta } : { id, title: "" };
      pane.activeChatId = id;
      pane.expectChat = true;
      pane.root.hidden = true;
      panes.push(pane);
      post({
        op: "tab-chat",
        tab: pane.id,
        id,
        index: panes.length - 1,
      });
    }
    const activeId = message.active || mainChatId;
    const activePane = panes.find((pane) => pane.activeChatId === activeId) || panes[0];
    if (activePane && activePane !== shownPane) {
      shownPane.root.hidden = true;
      shownPane = activePane;
      shownPane.root.hidden = false;
    }
    if (shownPane?.activeChatId) {
      state.activeChatId = shownPane.activeChatId;
      if (shownPane.chat) {
        state.agent = shownPane.agent || state.agent;
        state.permission = shownPane.permission || state.permission;
        state.model = shownPane.model || state.model;
        state.thinking = shownPane.thinking || state.thinking;
      }
    }
    els.chatTabsRow.hidden = panes.length < 2;
    renderChatTabs();
  }
  // The history highlight follows the tab on screen, not the snapshot's main
  // chat: a background main turn finishing while another tab is focused must
  // not make the list point at the chat behind the tab.
  state.activeChatId = shownPane ? shownPane.activeChatId || null : chatId;
  if (workDetailsChanged) applyWorkDetails();
  renderFilebar();
  syncControls();
  renderHistory();
  renderAgentList();
  renderProviders();
  if (state.settingsOpen && state.settingsSection === "general") renderGeneral();
  if (state.settingsOpen) {
    for (const agent of state.agents) {
      if (agent.managed !== false && !state.versionChoices[agent.id]?.length) loadVersions(agent.id);
    }
  }
  renderChatTabs();
  updateComposerState();
  if (state.usageOpen) renderUsagePanel(sessionUsage());
}

function normalizeMessage(message, fallbackAgent = "") {
  const usage = normalizeUsage(message.usage);
  return {
    id: message.id,
    role: message.role,
    text: message.text || "",
    displayText: typeof message.displayText === "string" ? message.displayText : undefined,
    attachments: normalizeMessageAttachments(message.attachments),
    thinking: message.thinking || "",
    segments: message.segments || [],
    tools: message.tools || [],
    changes: message.changes || [],
    usage,
    usageIsEmpty: !usage || (!usage.input && !usage.output && !usage.cacheRead && !usage.cacheWrite && !usage.context),
    status: message.status || "done",
    error: message.error || "",
    // The agent that wrote this reply. Old stored chats predate the field: their
    // replies are attributed to the chat's own agent (the one saved with the
    // conversation), never to whichever agent is selected now — reading the
    // live selection here is what relabelled every past answer after a switch.
    agent: message.agent || fallbackAgent || "",
    // Turn timestamps are persisted by the plugin (ms), so a reopened chat keeps
    // its "Worked for Ns" duration. A live turn still carries the page's own
    // clock, which the snapshot merge below preserves. Older records without a
    // stored start fall back to the message's `ts` while streaming.
    startedAt: Number(message.startedAt)
      || (message.status === "streaming" && message.ts ? message.ts * 1000 : 0),
    // When the turn finished: `startedAt` -> `finishedAt` is the total working
    // time the folded control reports.
    finishedAt: Number(message.finishedAt) || 0,
    // The reader's open/closed choice for the thinking block, when they made one.
    thinkingOpen: undefined,
    // The reader's open/closed choice for the turn's work fold ("Worked for Ns").
    workOpen: undefined,
  };
}

/** The snapshot's messages, with the UI state the reader produced kept from the
 * ones already on screen.
 *
 * A snapshot is the plugin's copy of a chat: it carries text, tools and usage,
 * but not whether a reasoning fold is open, whether a change card was collapsed,
 * or how long a turn spent thinking (that figure is measured in the page). Those
 * live on the existing message objects, so the merge copies them over by id —
 * a snapshot after a finished turn used to fold every reasoning block shut and
 * reset "Thought for 12s" back to "Thinking". */
function sameUsageSnapshot(usage, previous) {
  if (!usage || !previous) return usage === previous || (!usage && !previous);
  return usage.input === previous.input
    && usage.output === previous.output
    && usage.cacheRead === previous.cacheRead
    && usage.cacheWrite === previous.cacheWrite
    && usage.reasoning === previous.reasoning
    && usage.context === previous.context
    && usage.contextWindow === previous.contextWindow
    && usage.elapsedMs === previous.elapsedMs
    && usage.decodeMs === previous.decodeMs
    && usage.ttftMs === previous.ttftMs
    && usage.prompt === previous.prompt;
}

/** Whether a snapshot's raw message would normalize to exactly the message
 * already on screen. When it does, the existing object is reused: keeping its
 * identity lets renderMessages skip the signature (and every tool's content
 * hash) and avoids allocating a second copy of an unchanged transcript on
 * every snapshot. UI fields on the old object (fold state, measured clocks)
 * also survive untouched. */
function sameMessageSnapshot(previous, raw, fallbackAgent) {
  if (!previous || !raw || previous.id !== raw.id) return false;
  if (previous.role !== raw.role) return false;
  if (previous.text !== (raw.text || "")) return false;
  if (previous.thinking !== (raw.thinking || "")) return false;
  const status = raw.status || "done";
  if (previous.status !== status) return false;
  if (previous.error !== (raw.error || "")) return false;
  if (previous.agent !== (raw.agent || fallbackAgent || "")) return false;
  // `finishedAt` is a page-measured stamp: when the old object already has one
  // the merge keeps it, so the raw value does not matter. Without one, a raw
  // stamp or a just-settled streaming turn would be dropped by reuse.
  if (!previous.finishedAt) {
    if ((Number(raw.finishedAt) || 0) !== 0) return false;
    if (previous.startedAt && previous.status === "streaming" && status !== "streaming") return false;
  }
  if (typeof raw.displayText === "string" && previous.displayText !== raw.displayText) return false;
  // A stored streaming turn starts its clock from `ts`; a page that has not
  // measured it yet must take the normalized value.
  if (status === "streaming" && !previous.startedAt && raw.ts) return false;

  const previousAttachments = previous.attachments || [];
  const rawAttachments = raw.attachments;
  if (rawAttachments?.length || previousAttachments.length) {
    const attachments = normalizeMessageAttachments(rawAttachments);
    if (attachments.length !== previousAttachments.length) return false;
    for (let index = 0; index < attachments.length; index += 1) {
      const next = attachments[index];
      const old = previousAttachments[index];
      if (
        next.kind !== old.kind || next.name !== old.name || next.mime !== old.mime
        || next.path !== old.path || next.dataUrl !== old.dataUrl
        || next.failed !== old.failed || next.error !== old.error
      ) return false;
    }
  }

  const previousSegments = previous.segments || [];
  const segments = Array.isArray(raw.segments) ? raw.segments : [];
  if (segments.length !== previousSegments.length) return false;
  for (let index = 0; index < segments.length; index += 1) {
    const next = segments[index];
    const old = previousSegments[index];
    if (
      (next?.kind || "") !== (old?.kind || "")
      || (next?.text || "") !== (old?.text || "")
      || (next?.group ?? null) !== (old?.group ?? null)
    ) return false;
  }

  const previousTools = previous.tools || [];
  const tools = Array.isArray(raw.tools) ? raw.tools : [];
  if (tools.length !== previousTools.length) return false;
  for (let index = 0; index < tools.length; index += 1) {
    const next = tools[index];
    const old = previousTools[index];
    if (
      (next?.id || "") !== (old?.id || "")
      || (next?.name || "") !== (old?.name || "")
      || (next?.input || "") !== (old?.input || "")
      || (next?.output || "") !== (old?.output || "")
      || (next?.status || "") !== (old?.status || "")
      || (next?.group ?? null) !== (old?.group ?? null)
    ) return false;
  }

  const previousChanges = previous.changes || [];
  const changes = Array.isArray(raw.changes) ? raw.changes : [];
  if (changes.length !== previousChanges.length) return false;
  for (let index = 0; index < changes.length; index += 1) {
    const next = changes[index];
    const old = previousChanges[index];
    if (
      (next?.path || "") !== (old?.path || "")
      || (next?.status || "") !== (old?.status || "")
      || (Number(next?.added) || 0) !== (Number(old?.added) || 0)
      || (Number(next?.removed) || 0) !== (Number(old?.removed) || 0)
      || (next?.canDiff === true) !== (old?.canDiff === true)
      || (next?.canRevert === true) !== (old?.canRevert === true)
    ) return false;
  }

  if (!raw.usage && !previous.usage) return true;
  return sameUsageSnapshot(normalizeUsage(raw.usage), previous.usage || null);
}

function mergeSnapshotMessages(previous, incoming, fallbackAgent = "") {
  const byId = new Map(previous.map((message) => [message.id, message]));
  return incoming.map((raw) => {
    const old = byId.get(raw.id);
    if (old && sameMessageSnapshot(old, raw, fallbackAgent)) return old;
    const next = normalizeMessage(raw, fallbackAgent);
    if (!old) return next;
    if (typeof old.displayText === "string" && typeof next.displayText !== "string") {
      next.displayText = old.displayText;
    }
    // A snapshot right after sending replaces the optimistic attachments with
    // stored metadata (path, no data URL); keep the preview already on screen
    // and remember it for future reloads of the same file.
    if (old.attachments?.length) {
      if (next.attachments.length === old.attachments.length) {
        next.attachments.forEach((attachment, index) => {
          const previous = old.attachments[index];
          if (!attachment.dataUrl && previous?.dataUrl) {
            attachment.dataUrl = previous.dataUrl;
            if (attachment.path) rememberAttachmentData(attachment.path, previous.dataUrl);
          }
        });
      }
      for (const attachment of old.attachments) {
        if (attachment.path && attachment.dataUrl) {
          rememberAttachmentData(attachment.path, attachment.dataUrl);
        }
      }
    }
    if (old.thinkingOpen !== undefined) next.thinkingOpen = old.thinkingOpen;
    if (old.thinkingMs) next.thinkingMs = old.thinkingMs;
    // Live timestamps are measured in the page while the turn runs; a snapshot
    // arriving mid-turn must keep them or the working clock would reset. Once
    // the page has measured both ends, keep that pair too so the settled
    // "Worked for Ns" value never shifts under the reader. A snapshot's stored
    // stamps fill in whenever the page has none of its own.
    const keepLiveSpan = old.startedAt && (old.finishedAt || next.status === "streaming");
    if (keepLiveSpan || (!next.startedAt && old.startedAt)) next.startedAt = old.startedAt;
    // The completion stamp survives a snapshot after the turn ends; if the
    // snapshot is the first place the page sees the turn settle (a background
    // tab, or a done that raced the local handler), stamp it now so the whole
    // turn's elapsed time is reported instead of falling back to first text.
    if (old.finishedAt) next.finishedAt = old.finishedAt;
    else if (!next.finishedAt && old.startedAt && old.status === "streaming" && next.status !== "streaming") {
      next.finishedAt = Date.now();
    }
    if (old.firstTextAt) next.firstTextAt = old.firstTextAt;
    if (old.firstThinkingAt) next.firstThinkingAt = old.firstThinkingAt;
    if (old.firstTokenAt) next.firstTokenAt = old.firstTokenAt;
    // The reader's own fold state on the work fold survives a snapshot, like the
    // reasoning fold above: opening/closing it is their choice.
    if (old.workOpen !== undefined) next.workOpen = old.workOpen;
    // The "kept" marks a reader put on changed files are theirs, not the
    // transcript's; a snapshot after the turn keeps them. The rolled-back
    // marks are the same kind of state, and the bar above the composer draws
    // both.
    if (old.changesKept?.length) next.changesKept = old.changesKept;
    if (old.changesReverted?.length) next.changesReverted = old.changesReverted;
    return next;
  });
}

/** Paints the composer's pickers from a tab's own choices. The composer is
 * shared, so it always shows the tab on screen; `pane` defaults to it. */
function syncControls(pane = shownPane) {
  if (!pane) return;
  const agent = agentInfo(pane.agent);

  // Agent picker: a button + menu, because a native <option> cannot draw an
  // icon. The button shows the icon alone — the name and version are what its
  // menu lists — and the tooltip names the agent in full for a quick read.
  // With no agent selected (none installed) no agent icon or name is shown.
  const current = agent;
  els.agentIcon.innerHTML = current ? agentIcon(current.id) : "";
  // The version lives in the tooltip, in full: the label is short, and a
  // prerelease suffix (dsh's `0.2.2-rc.5`) used to be cut off after the
  // first space.
  if (state.agentMenuOpen) renderAgentMenu();
  renderEmptyState(pane);

  // Configuration + model: one picker whose menu lists configurations on the
  // left and the hovered configuration's models on the right. The trigger
  // names the current route and model together, so the footer row keeps one
  // chip instead of two and never needs to wrap.
  els.comboPicker.paint(pane);

  // Permission options, translated, least to most access. Each carries its
  // permission explanation for the info icon trailing the row.
  els.permissionPicker.setOptions(
    PERMISSION_MODES.map((id) => ({
      value: id,
      text: t(`permission.${id}`),
      hint: t(`permission.${id}.hint`),
    })),
    pane.permission,
  );

  // The effort levels to offer, resolved by the same rule the backend applies
  // (`thinkingLevelsFor`): a model narrows the agent's list, never widens it.
  const levels = thinkingLevelsFor(pane.agent, pane.model, pane);
  // An agent with nothing to choose gets no control at all — a dead dropdown is
  // noise, and a value it holds would be dropped by the turn anyway.
  const hasLevels = levels.length > 0;
  els.thinkingPicker.el.hidden = !hasLevels;
  if (hasLevels) {
    if (!levels.includes(pane.thinking)) {
      // A level the agent or model no longer accepts falls back to the middle
      // of what it does accept, so the composer keeps a working choice.
      pane.thinking = levels.includes("medium")
        ? "medium"
        : levels[Math.floor(levels.length / 2)] || levels[0];
    }
    els.thinkingPicker.setOptions(
      levels.map((level) => ({ value: level, text: t(`thinking.${level}`) })),
      pane.thinking,
    );
  } else if (pane.thinking && pane.thinking !== "medium") {
    // The control is gone, so a leftover level would be invisible and unused;
    // clearing it keeps the tab's state honest (the backend would drop it too).
    pane.thinking = "";
  }
}

/** The enabled models a configuration can pick: its own enabled models plus
 * the agent's known models, in configuration order. `remembered` (the model
 * last used on this route) stays selectable even when it is not listed — a
 * typed-in id from a `Patch` agent's custom model. */
function modelsForConfig(agentId, providerId, remembered = "") {
  const provider = providerId
    ? state.providerList.find((entry) => entry.id === providerId && entry.enabled !== false)
    : null;
  const fromProvider = provider ? provider.models.filter((model) => model.enabled !== false) : [];
  const fromAgents = (agentInfo(agentId)?.models || []).map((name) => ({ name, enabled: true }));
  const seen = new Set();
  const list = [];
  for (const model of [...fromProvider, ...fromAgents]) {
    const name = typeof model === "string" ? model : model.name;
    if (!name || seen.has(name)) continue;
    seen.add(name);
    list.push(typeof model === "string" ? { name, enabled: true } : model);
  }
  if (remembered && !seen.has(remembered)) list.unshift({ name: remembered, enabled: true });
  return list;
}

/** The enabled models an agent can pick: a tab's chosen provider's models
 * (enabled only) plus the agent's own known models, in configuration order.
 * `pane` names the tab whose provider choice applies (the stored preference
 * for that agent when omitted). */
function modelsFor(agentId, pane = null) {
  const provider = providerFor(agentId, pane);
  const remembered = pane ? pane.model : state.models[agentId];
  return modelsForConfig(agentId, provider ? provider.id : "", remembered);
}

/** The choice rows for one configuration's model list: default, the enabled
 * models, and (for a `Patch` agent) the custom-model prompt. `remembered`
 * belongs to the active configuration only; previewing another configuration
 * in the menu shows its own list without the current route's pick. */
function modelChoicesFor(agentId, providerId, remembered = "") {
  const agent = agentInfo(agentId);
  if (agent?.modelConfigured) return { options: [], value: "" };
  const models = modelsForConfig(agentId, providerId, remembered);
  const custom = Boolean(agent?.modelCustom);
  const hasModels = models.length > 0 || custom;
  const options = [
    { value: "", text: hasModels ? t("agent.modelDefault") : t("agent.modelNone") },
  ];
  for (const model of models) options.push({ value: model.name, text: model.name });
  if (custom) options.push({ value: MODEL_CUSTOM_VALUE, text: t("agent.modelCustom") });
  const value = remembered && (models.some((model) => model.name === remembered) || custom) ? remembered : "";
  return { options, value };
}

/** The thinking levels the chosen agent and model support. The agent's own
 * list is the base — each CLI names the effort values it accepts — and a
 * configured model narrows it to the levels it advertises, so the composer
 * never offers a level either of them would reject. */
/** The effort levels to offer for a tab's agent and model.
 *
 * One rule mirrors the backend's `resolve_thinking`: a model may narrow what the
 * agent offers, but never widen it. A CLI that names no fixed list (ZCode carries
 * each level inside its model rule) offers whatever the chosen model declares —
 * and only then; an agent whose CLI takes no effort setting offers none at all,
 * so the composer hides the control instead of showing a value the turn drops. */
function thinkingLevelsFor(agentId, modelName, pane = null) {
  const info = agentInfo(agentId);
  const base = info?.thinkingLevels?.length ? info.thinkingLevels : [];
  const provider = providerFor(agentId, pane);
  const model = provider?.models?.find((entry) => entry.name === modelName);
  const modelLevels = model?.thinking?.length ? model.thinking : [];
  if (base.length) {
    // The CLI's own list is the outer bound: intersect with the model's, when it
    // declares one. A model level the CLI does not name is never offered.
    // `off` and `disabled` are the same choice in different spellings — a
    // provider's model rule may say `off` while the panel says `disabled` — so
    // a model naming either one keeps the panel's `disabled` entry.
    if (!modelLevels.length) return base;
    return base.filter((level) =>
      modelLevels.includes(level) ||
      ((level === "disabled" || level === "off") && (modelLevels.includes("off") || modelLevels.includes("disabled"))),
    );
  }
  // No fixed CLI list: an agent that takes no effort setting offers none.
  return [];
}

/** The provider a tab uses for its agent: the id it picked, or the stored
 * preference for that agent when the tab has not picked one yet. */
function providerFor(agentId, pane = null) {
  const id = pane ? pane.provider : state.providers[agentId];
  const provider = id ? state.providerList.find((p) => p.id === id) : null;
  // A disabled configuration is not in use: the agent falls back to its own
  // configuration until the entry is turned back on, which also restores this
  // choice — the stored id is kept on both sides.
  return provider && provider.enabled !== false ? provider : null;
}
/** The providers an agent can actually talk to. Each CLI parses one API
 * dialect (Claude Code only Anthropic Messages, Codex only the Responses API,
 * the rest OpenAI chat completions); offering a provider of another dialect
 * would only produce a 404 or a payload error. An agent whose formats are
 * unknown keeps every provider, since the panel cannot judge it. */
/** Every API dialect a provider serves: its primary format plus any extras
 * the user marked (a gateway often speaks several at once). */
function providerFormats(provider) {
  return [provider.apiFormat, ...(provider.extraFormats || [])].filter(Boolean);
}

/** The dialects both the agent's CLI and this provider can speak, in the
 * provider's own order (primary first). An empty list means the provider
 * cannot serve this agent at all. */
function sharedFormats(agentId, provider) {
  const formats = agentInfo(agentId)?.providerFormats || [];
  return providerFormats(provider).filter((format) => formats.includes(format));
}

/** Whether a provider serves more than one dialect for this agent, which is
 * the only case where the format is a choice worth showing. */
function formatSelectable(agentId, provider) {
  return sharedFormats(agentId, provider).length > 1;
}

/** The dialect an agent is sent over for a provider: the one the user picked
 * for that agent when both sides speak it, else the provider's primary format.
 * This mirrors the backend's `Provider::dialect_for`, so the menu and the run
 * agree on what a row means. */
function dialectFor(agentId, provider, pane = null) {
  const formats = sharedFormats(agentId, provider);
  if (!formats.length) return "";
  // A tab that has not picked one yet follows the agent's stored choice, the
  // same way it follows the stored provider id.
  const picked = pane && pane.apiFormat ? pane.apiFormat : state.apiFormats[agentId];
  if (picked && formats.includes(picked)) return picked;
  return formats[0];
}

function providersFor(agentId) {
  const formats = agentInfo(agentId)?.providerFormats || [];
  // Empty means the CLI takes no provider at all: its auth is its own account
  // login, and the plugin sets no key or base URL it would read. Returning
  // every provider there would offer a switch that changes nothing.
  if (!formats.length) return [];
  return state.providerList.filter(
    (provider) =>
      provider.enabled !== false && providerFormats(provider).some((format) => formats.includes(format)),
  );
}

/** Whether this agent offers a configuration choice at all: a configured-model
 * CLI (ZCode) keeps its own configuration, and an agent whose CLI takes no
 * provider at all signs in with its own account, so neither gets a provider
 * column. Every other agent shows it, even with no compatible provider, so the
 * fix (mark the gateway as also serving this CLI's dialect) is discoverable. */
function configSelectable(agent) {
  return agent?.modelConfigured !== true && (agent?.providerFormats || []).length > 0;
}

/** Records the format this agent talks over for a provider. The choice is per
 * agent (one gateway can serve two CLIs over different dialects), so it is
 * stored beside the provider id and travels with the next turn. Picking a
 * format also selects that provider: choosing a dialect only makes sense for
 * the configuration being used. */
function chooseFormat(pane, providerId, format, providerActive) {
  pane.apiFormat = format;
  state.apiFormats[pane.agent] = format;
  if (!providerActive) {
    // Picking a dialect on a provider that is not yet in use also selects it:
    // a format belongs to a configuration, so the two choices travel together.
    // The model belongs to the previous configuration, so it resets.
    pane.provider = providerId;
    pane.model = "";
    state.providers[pane.agent] = providerId;
    state.models[pane.agent] = "";
    post({ op: "prefs", agent: pane.agent, provider: providerId, apiFormat: format, model: "" });
  } else {
    post({ op: "prefs", agent: pane.agent, apiFormat: format });
  }
  // The menu stays open on the hovered provider: seeing the check move (and
  // the provider become the chosen one) is the confirmation the switch landed.
  syncControls(pane);
  if (state.settingsOpen) renderAgentList();
}

/** Switches this tab's agent between the CLI's own configuration (`id` empty)
 * and a shared provider, resetting the model and dialect because they belong
 * to the previous configuration. */
function chooseConfig(id) {
  const pane = currentPane();
  if (!pane) return;
  applyComboSelection(pane, id, "");
}

/** Commits one configuration + model choice from the merged picker. When the
 * configuration changes, the old dialect resets too: the new provider's
 * primary format applies until the user picks one of its others. */
function applyComboSelection(pane, configId, modelValue) {
  if (!pane) return;
  const agentId = pane.agent;
  const previousConfig = providerFor(agentId, pane)?.id || "";
  const configChanged = previousConfig !== configId;
  pane.provider = configId;
  pane.model = modelValue;
  if (configChanged) pane.apiFormat = "";
  state.providers[agentId] = configId;
  state.models[agentId] = modelValue;
  state.model = modelValue;
  if (configChanged) delete state.apiFormats[agentId];
  const prefs = { op: "prefs", agent: agentId, provider: configId, model: modelValue };
  if (configChanged) prefs.apiFormat = "";
  post(prefs);
  syncControls(pane);
  if (state.settingsOpen) renderAgentList();
}

/** "Custom model…" opens a prompt for the configuration the user is pointing
 * at; the typed id (or cancelling) is what gets remembered. */
async function chooseCustomModel(configId) {
  const pane = currentPane();
  if (!pane) return;
  const previousConfig = providerFor(pane.agent, pane)?.id || "";
  const value = await promptDialog({
    title: t("agent.modelCustom"),
    body: t("agent.customModelPrompt"),
    value: configId === previousConfig ? pane.model : "",
    confirm: t("agent.modelCustom"),
  });
  if (value === null) {
    // Cancelled: put the picker back on the remembered model.
    syncControls(pane);
    return;
  }
  applyComboSelection(pane, configId, value.trim());
}

/** Chats with a turn in flight, and the assistant message it writes. */
const runningChats = new Map();

/** Records a background chat's turn, so the list can mark it as working. */
function markRunningChat(chatId, messageId) {
  runningChats.set(chatId, messageId || true);
  renderHistory();
}

function clearRunningChat(chatId) {
  runningChats.delete(chatId);
  renderHistory();
}

/** Whether any tab or background chat currently running a turn belongs to
 * `agentId`. Updating that agent is refused while its conversation is live. */
function agentHasRunningTurn(agentId) {
  if (!agentId) return false;
  for (const pane of panes) {
    if ((pane.chat?.agent || pane.agent) !== agentId) continue;
    if (pane.runningMessageId || pane.pending) return true;
    if (pane.activeChatId && runningChats.has(pane.activeChatId)) return true;
  }
  for (const chat of state.chats) {
    if (chat.agent === agentId && runningChats.has(chat.id)) return true;
  }
  return false;
}

/** Asks for a fresh snapshot once a background turn has changed the chat list,
 * coalescing several that finish together. Marked `light`: the page already
 * holds the transcript it is showing, and a background turn only moved the
 * list — sending a whole 300-message chat for that was a few MB of JSON per
 * finished background turn. */
let snapshotTimer = 0;
let snapshotFull = false;
function scheduleSnapshotRefresh(full = false) {
  if (full) snapshotFull = true;
  if (snapshotTimer) return;
  snapshotTimer = setTimeout(() => {
    snapshotTimer = 0;
    const wantFull = snapshotFull;
    snapshotFull = false;
    post(wantFull ? { op: "snapshot" } : { op: "snapshot", light: true });
  }, 400);
}

/** Asks for a new title and sends it. window.prompt cannot be used in this
 * frame (no allow-modals: it answers null), so the question is drawn in the
 * page. */
async function askRename(chat) {
  const next = await promptDialog({
    title: t("chat.rename"),
    value: chat.title,
    confirm: t("chat.rename"),
  });
  if (next === null || next === chat.title) return;
  post({ op: "rename-chat", id: chat.id, title: next });
}

/** Draws the history page's chat list.
 *
 * Rows are keyed by chat id and patched, not rebuilt: a background turn calls
 * this several times a second (`markRunningChat`), and replacing the list threw
 * away the scroll position — browsing history while another tab streamed jumped
 * back to the top three times a second. While the history page is not on screen
 * the DOM work is skipped entirely and flagged, so opening the page paints it
 * once from the current state. */
function renderHistory(force = false) {
  // Selection is offered only where there is something to select; the header
  // pieces are cheap and always kept right.
  if (els.historySelect) els.historySelect.hidden = !state.chats.length;
  renderHistorySelectionBar();
  if (els.history.hidden && !force) {
    state.historyDirty = true;
    return;
  }
  state.historyDirty = false;
  if (!state.chats.length) {
    resetList(els.historyList);
    els.historyList.replaceChildren();
    const empty = document.createElement("div");
    empty.className = "history-empty";
    empty.textContent = t("chat.empty");
    els.historyList.appendChild(empty);
    return;
  }
  patchList(els.historyList, state.chats, {
    key: (chat) => chat.id,
    create: () => {
      const row = document.createElement("div");
      row.className = "history-item";
      return row;
    },
    signature: (chat) =>
      [
        chat.title,
        chat.id === state.activeChatId ? "a" : "",
        state.historySelecting ? (state.historySelected.has(chat.id) ? "s1" : "s0") : "",
        runningChats.has(chat.id) || (state.runningChatIds || []).includes(chat.id) ? "w" : "",
        chat.messages,
        chat.updated,
        chat.agent,
        state.locale || "",
      ].join("|"),
    update: (item, chat) => paintHistoryRow(item, chat),
  });
}

/** Fills one history row. Called for a new row and whenever the row's signature
 * changed, so the listeners are attached to the row's own children each time
 * its anatomy changes (selection mode swaps them out). */
function paintHistoryRow(item, chat) {
  const selected = state.historySelected.has(chat.id);
  item.dataset.chatId = chat.id;
  item.className = `history-item${chat.id === state.activeChatId ? " active" : ""}${
    state.historySelecting ? " selecting" : ""
  }${selected ? " selected" : ""}`;
  item.replaceChildren();
  // One click handler on the row itself; its children never add their own for
  // the row's click, so re-painting the contents cannot stack handlers.
  item.onclick = () => {
    if (state.historySelecting) {
      toggleHistorySelection(chat.id);
      return;
    }
    closePages();
    if (chat.id === state.activeChatId) return;
    // A conversation belongs to one tab at a time: a chat already open in
    // another tab comes forward there instead of being shown twice.
    const open = panes.find((tab) => tab.activeChatId === chat.id);
    if (open) {
      showPane(open);
      return;
    }
    const pane = currentPane();
    // The panel's first tab is the plugin's own open chat, so it is opened with
    // `open-chat`; an extra tab holds any chat, so it asks for that chat
    // directly. Either way the tab on screen is marked as waiting for it.
    if (pane && pane !== panes[0]) {
      // A fresh tab's first request has no chat id until its answer arrives;
      // wait for that answer rather than sending a second request it cannot
      // replace yet. Rapid picks against an existing chat chain through
      // `pendingChatId` so the backend replaces the last requested chat.
      if (pane.expectChat && !pane.pendingChatId) return;
      if (pane.expectChat && pane.pendingChatId === chat.id) return;
      const replace = pane.pendingChatId || pane.activeChatId || "";
      pane.expectChat = true;
      pane.pendingChatId = chat.id;
      post({
        op: "tab-chat",
        tab: pane.id,
        id: chat.id,
        replace,
        index: panes.indexOf(pane),
      });
      return;
    }
    if (pane) pane.expectChat = true;
    post({ op: "open-chat", id: chat.id });
  };
  item.oncontextmenu = (event) => {
    event.preventDefault();
    // Right-click renames outside selection mode; inside it, renaming is not the
    // gesture the reader is making, so it is ignored.
    if (!state.historySelecting) void askRename(chat);
  };

  // In selection mode a row is a toggle, not a link to the chat.
  if (state.historySelecting) {
    const box = document.createElement("input");
    box.type = "checkbox";
    box.className = "history-check";
    box.checked = selected;
    box.setAttribute("aria-label", chat.title);
    box.addEventListener("click", (event) => {
      event.stopPropagation();
      toggleHistorySelection(chat.id, box.checked);
    });
    item.appendChild(box);
  }
  const title = document.createElement("div");
  title.className = "history-title";
  const label = document.createElement("span");
  label.className = "t-label";
  label.textContent = chat.title;
  // A chat whose turn is still running says so whether or not it is the one on
  // screen: that is what running several at once looks like.
  if (runningChats.has(chat.id) || (state.runningChatIds || []).includes(chat.id)) {
    item.classList.add("working");
    const dot = document.createElement("span");
    dot.className = "history-working";
    dot.setAttribute("aria-label", t("chat.working"));
    dot.innerHTML = ICONS.spinner;
    title.appendChild(dot);
  }
  title.appendChild(label);
  // Rename/delete sit on the row, revealed on hover; a row in selection mode
  // carries no per-row actions, so the checkboxes are not competing with them.
  if (!state.historySelecting) {
    const rename = document.createElement("button");
    rename.className = "icon-btn small";
    rename.setAttribute("aria-label", t("chat.rename"));
    rename.innerHTML = ICONS.edit;
    rename.addEventListener("click", (event) => {
      event.stopPropagation();
      void askRename(chat);
    });
    const remove = document.createElement("button");
    remove.className = "icon-btn small";
    remove.setAttribute("aria-label", t("chat.delete"));
    remove.innerHTML = ICONS.cross;
    remove.addEventListener("click", (event) => {
      event.stopPropagation();
      void confirmDialog({
        title: t("chat.delete"),
        body: t("chat.deleteConfirm", { title: chat.title }),
        confirm: t("chat.delete"),
        danger: true,
      }).then((yes) => {
        if (!yes) return;
        post({ op: "delete-chat", id: chat.id });
        // Empty the tab that was showing it, so it does not keep a transcript
        // the backend has just deleted; an extra tab immediately asks for a
        // fresh conversation so it never stays without a chat to send into.
        const pane = panes.find((tab) => tab.activeChatId === chat.id);
        if (pane) {
          unloadPaneChat(pane);
          requestFreshTabChat(pane);
        }
      });
    });
    title.append(rename, remove);
  }
  const meta = document.createElement("div");
  meta.className = "history-meta";
  for (const part of [agentLabel(chat.agent), t("chat.messages", { count: chat.messages }), timeAgo(chat.updated)]) {
    const entry = document.createElement("span");
    entry.textContent = part;
    meta.appendChild(entry);
  }
  item.append(title, meta);
}

/** Enters or leaves selection mode. Leaving clears the ticks, so a later visit
 * starts from an empty set rather than from a stale one. */
function setHistorySelecting(on) {
  state.historySelecting = on;
  if (!on) state.historySelected.clear();
  if (els.historySelect) {
    els.historySelect.classList.toggle("active", on);
    els.historySelect.setAttribute("aria-pressed", String(on));
  }
  renderHistory();
}

function toggleHistorySelection(id, checked = null) {
  const next = checked === null ? !state.historySelected.has(id) : checked;
  if (next) state.historySelected.add(id);
  else state.historySelected.delete(id);
  // Re-render so the row's tick and the header's count agree; the list is
  // small (one project's chats) so rebuilding it is cheap.
  renderHistory();
}

/** Paints the selection count and shows/hides the delete action, which is only
 * meaningful with at least one row ticked. */
function renderHistorySelectionBar() {
  const count = state.historySelected.size;
  if (els.historySelectedCount) {
    els.historySelectedCount.hidden = !state.historySelecting;
    els.historySelectedCount.textContent = t("chat.selectedCount", { count });
  }
  if (els.historyDeleteSelected) {
    els.historyDeleteSelected.hidden = !state.historySelecting || count === 0;
  }
}

/** Deletes every ticked chat, asking once. Leaving selection mode afterwards
 * keeps the state clean for the next visit. */
function deleteSelectedChats() {
  const ids = [...state.historySelected];
  if (!ids.length) return;
  void confirmDialog({
    title: t("chat.deleteSelected"),
    body: t("chat.deleteSelectedConfirm", { count: ids.length }),
    confirm: t("chat.delete"),
    danger: true,
  }).then((yes) => {
    if (!yes) return;
    for (const id of ids) {
      // A chat open in a tab is unloaded there too: the backend has removed it,
      // so the tab must not keep showing a transcript that no longer exists.
      const pane = panes.find((tab) => tab.activeChatId === id);
      if (pane) {
        // The first tab's deletion is handled by `delete-chats`, which creates
        // its fresh main chat. Closing it first would let `tab-close` promote
        // another tab into the main slot while this pane stays empty.
        if (pane !== panes[0]) post({ op: "tab-close", id });
        unloadPaneChat(pane);
        requestFreshTabChat(pane);
      }
    }
    post({ op: "delete-chats", ids });
    state.historySelected.clear();
    state.historySelecting = false;
    if (els.historySelect) {
      els.historySelect.classList.remove("active");
      els.historySelect.setAttribute("aria-pressed", "false");
    }
    renderHistory();
  });
}

/** A row's "⋯" menu. It lives in a fixed layer on `body`, positioned from the
 * button that opened it: settings lists re-render whenever a background fetch
 * answers, and a menu nested in the row would vanish mid-click. Rows carry a
 * stable `data-row-more` key so the open menu can re-anchor after a re-render
 * instead of closing itself. */
let rowMenu = null;

function closeRowMenu() {
  if (!rowMenu) return;
  rowMenu.button?.setAttribute("aria-expanded", "false");
  rowMenu.element.remove();
  rowMenu = null;
}

/** Places the open menu below its button (or above, when it would overflow). */
function placeRowMenu(element, button) {
  const anchor = button.getBoundingClientRect();
  const size = element.getBoundingClientRect();
  element.style.right = `${Math.max(8, window.innerWidth - anchor.right)}px`;
  let top = anchor.bottom + 4;
  if (top + size.height > window.innerHeight - 8) top = Math.max(8, anchor.top - size.height - 4);
  element.style.top = `${top}px`;
}

/** After a list re-render: re-attach the open menu to the new button, or close
 * it when its row is gone. */
function reanchorRowMenu() {
  if (!rowMenu) return;
  const button = document.querySelector(`[data-row-more="${rowMenu.key}"]`);
  if (!button) {
    closeRowMenu();
    return;
  }
  rowMenu.button?.setAttribute("aria-expanded", "false");
  button.setAttribute("aria-expanded", "true");
  rowMenu.button = button;
  placeRowMenu(rowMenu.element, button);
}

/** Opens the button's menu with `items`: [{label, onClick, danger}]. */
function openRowMenu(button, items, key) {
  const alreadyOpen = rowMenu?.key === key;
  closeRowMenu();
  if (alreadyOpen) return;

  const element = document.createElement("div");
  element.className = "popover-menu row-menu-layer";
  element.setAttribute("role", "menu");
  for (const entry of items) {
    const item = document.createElement("button");
    item.type = "button";
    item.className = `popover-item${entry.danger ? " danger" : ""}`;
    item.setAttribute("role", "menuitem");
    item.textContent = entry.label;
    item.addEventListener("click", () => {
      closeRowMenu();
      entry.onClick();
    });
    element.appendChild(item);
  }
  document.body.appendChild(element);

  button.setAttribute("aria-expanded", "true");
  placeRowMenu(element, button);
  rowMenu = { key, button, element };
}

/** How many published versions a card's menu lists. Release lists run to
 * hundreds of entries (Claude Code, Codex); the menu is for picking a recent
 * one, and the panel's own cache keeps the rest. */
const VERSION_MENU_LIMIT = 20;

/** The configuration picker of one card: the CLI's own login/settings, or a
 * provider it can speak to. The panel's shared dropdown keeps the row compact
 * and gives the list the same look as the composer's pickers. */
function providerSelect(agent, compatible) {
  const dropdown = createDropdown({ triggerClass: "dropdown-card" });
  const options = [{ value: "", text: t("config.own") }];
  for (const provider of compatible) options.push({ value: provider.id, text: provider.name });
  // The stored choice is used only while that configuration is enabled; a
  // disabled one leaves the agent on its own configuration, so the trigger
  // shows "own" rather than a value with no matching entry.
  dropdown.setOptions(options, providerFor(agent.id)?.id || "");
  dropdown.el.classList.add("agent-config-picker");
  dropdown.onChange = (next) => {
    state.providers[agent.id] = next;
    // A model and a dialect chosen under the previous configuration belong to
    // it, so both reset: the new provider's primary format applies.
    state.models[agent.id] = "";
    delete state.apiFormats[agent.id];
    post({ op: "prefs", agent: agent.id, provider: next, model: "", apiFormat: "" });
    if (agent.id === state.agent) {
      state.model = "";
      syncControls();
    }
  };
  return dropdown.el;
}

/** The published-version picker of one card, plus its refresh button.
 *
 * A native `<select>` was the obvious control and could not say the one thing
 * the menu has to say: which version is the installed one. It now opens a
 * popover (`.version-menu`) whose list carries the installed version as a
 * highlighted row, so "the version you have" and "the version you would
 * install" are never confused. The trigger names the picked version, and the
 * row marks the installed one. */
function versionPicker(agent, versions, selected, busy, managed) {
  const wrap = document.createElement("div");
  wrap.className = "version-picker agent-version-picker";
  const refreshing = Boolean(state.versionRefreshing[agent.id]);
  const installed = agentVersionText(agent);
  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = "version-trigger";
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  // Without a list there is nothing to pick, and one disabled row explains
  // why (loading, unavailable, or none published).
  const placeholder = !managed
    ? t("install.manualVersions")
    : state.versionErrors[agent.id]
      ? t("install.versionsUnavailable")
      : state.versionLoaded[agent.id]
        ? t("install.noVersions")
        : t("install.loadingVersions");
  const latest = versions.length ? versions[0] : "";
  // Default: the installed version when there is one, otherwise the newest
  // published release; an explicit pick overrides either.
  const label = selected || installed || latest || placeholder;
  const text = document.createElement("span");
  text.className = "version-label";
  text.textContent = label;
  trigger.append(text);
  const chev = document.createElement("span");
  chev.className = "chev-inline";
  chev.innerHTML = ICONS.down;
  trigger.append(chev);
  trigger.disabled = busy || !managed || !versions.length;
  if (versions.length) {
    trigger.addEventListener("click", (event) => {
      event.stopPropagation();
      openVersionMenu(trigger, agent, versions, selected || label, installed);
    });
  }
  wrap.appendChild(trigger);
  // The update hint sits just outside the dropdown, between it and refresh.
  if (managed && installed && latest && compareVersions(versionCore(latest), versionCore(installed)) > 0) {
    const hint = document.createElement("span");
    hint.className = "agent-update-hint";
    hint.textContent = t("agent.updateAvailable");
    wrap.appendChild(hint);
  }

  if (managed) {
    // One refresh covers the row: it re-probes the installed version and
    // re-fetches the published list. The two used to be separate buttons on
    // separate lines; a row that owns both facts owns one way to renew them.
    const versionsRefresh = document.createElement("button");
    versionsRefresh.type = "button";
    versionsRefresh.className = `icon-btn small version-refresh${refreshing || agent.refreshing || agent.checking ? " spinning" : ""}`;
    versionsRefresh.setAttribute("aria-label", t("agent.refreshRow"));
    versionsRefresh.innerHTML = ICONS.refresh;
    versionsRefresh.disabled = busy || refreshing || Boolean(agent.refreshing || agent.checking);
    versionsRefresh.addEventListener("click", () => refreshAgent(agent));
    wrap.appendChild(versionsRefresh);
  }
  return wrap;
}

/** The open version popover, kept on `body` like the row menu: the settings
 * list re-renders whenever a version fetch answers, and a menu nested in the
 * card would be destroyed mid-click. */
let versionMenu = null;

function closeVersionMenu() {
  if (!versionMenu) return;
  versionMenu.trigger.setAttribute("aria-expanded", "false");
  versionMenu.element.remove();
  versionMenu = null;
}

function openVersionMenu(trigger, agent, versions, selected, installed) {
  const reopened = versionMenu?.key === agent.id;
  closeVersionMenu();
  if (reopened) return;

  const element = document.createElement("div");
  element.className = "popover-menu row-menu-layer version-menu";
  element.setAttribute("role", "listbox");
  element.setAttribute("aria-label", t("install.version"));
  const installedCore = versionCore(installed);
  for (const version of versions) {
    const row = document.createElement("button");
    row.type = "button";
    row.className = `popover-item${version === selected ? " active" : ""}`;
    row.setAttribute("role", "option");
    row.setAttribute("aria-selected", String(version === selected));
    const label = document.createElement("span");
    label.className = "popover-label";
    label.textContent = version;
    row.appendChild(label);
    // The installed version is the one row the reader looks for: it keeps a
    // check mark and a highlighted background whatever is picked.
    if (installedCore && versionCore(version) === installedCore) {
      row.classList.add("installed");
      const badge = document.createElement("span");
      badge.className = "popover-meta";
      badge.textContent = t("install.installed");
      row.appendChild(badge);
      const check = document.createElement("span");
      check.className = "version-check";
      check.innerHTML = ICONS.checkSmall;
      row.appendChild(check);
    }
    row.addEventListener("click", () => {
      closeVersionMenu();
      if (!state.versionChoices[agent.id]) state.versionChoices[agent.id] = [];
      state.versionChoices[agent.id].selected = version;
      renderAgentList();
    });
    element.appendChild(row);
  }
  document.body.appendChild(element);
  placePopover(element, trigger);
  trigger.setAttribute("aria-expanded", "true");
  versionMenu = { key: agent.id, trigger, element };
  element.querySelector(".popover-item.installed")?.scrollIntoView({ block: "nearest" });
}

/** Places the open popover under its trigger, flipping above when it would
 * overflow the window (the settings list scrolls, the popover does not). */
function placePopover(element, trigger) {
  const anchor = trigger.getBoundingClientRect();
  const size = element.getBoundingClientRect();
  element.style.left = `${Math.max(8, Math.min(anchor.left, window.innerWidth - size.width - 8))}px`;
  let top = anchor.bottom + 4;
  if (top + size.height > window.innerHeight - 8) top = Math.max(8, anchor.top - size.height - 4);
  element.style.top = `${top}px`;
}

/** The explanation tooltip shared by dropdown rows. A native `title` waits
 * about a second before appearing, which made an info glyph feel dead; this
 * one opens on the first hover frame, clamped to the viewport. */
let optionTip = null;

function hideOptionTip() {
  if (!optionTip) return;
  optionTip.remove();
  optionTip = null;
}

/** Hides only the conversation-tab tooltip, leaving other option hints alone
 * (single-pane stream updates call `renderChatTabs` several times a second). */
function hideChatTabTip() {
  if (optionTip?.classList.contains("chat-tab-tip")) hideOptionTip();
}

function showOptionTip(anchor, text, extraClass = "") {
  if (!text) return;
  hideOptionTip();
  const tip = document.createElement("div");
  tip.className = extraClass ? `option-tip ${extraClass}` : "option-tip";
  tip.setAttribute("role", "tooltip");
  tip.textContent = text;
  document.body.appendChild(tip);
  const box = anchor.getBoundingClientRect();
  const size = tip.getBoundingClientRect();
  const left = Math.max(8, Math.min(box.left + box.width / 2 - size.width / 2, window.innerWidth - size.width - 8));
  let top = box.top - size.height - 6;
  if (top < 8) top = box.bottom + 6;
  tip.style.left = `${left}px`;
  tip.style.top = `${top}px`;
  optionTip = tip;
}

/** The composer's merged configuration + model picker.
 *
 * The trigger shows the current route and model on one chip, so a narrow
 * footer row keeps a single control instead of wrapping two pickers onto a
 * second line. Clicking opens a two-column menu: the configurations on the
 * left, the hovered configuration's models on the right. Hovering a route
 * previews its models without switching anything; picking a model commits
 * both the route and the model in one step. */
function createComboPicker() {
  const wrap = document.createElement("div");
  wrap.className = "dropdown combo-picker";
  wrap.id = "combo-picker";
  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = "version-trigger dropdown-trigger combo-trigger";
  trigger.setAttribute("aria-haspopup", "menu");
  trigger.setAttribute("aria-expanded", "false");
  const configLabel = document.createElement("span");
  configLabel.className = "version-label dropdown-label combo-config-label";
  const sep = document.createElement("span");
  sep.className = "combo-sep";
  sep.textContent = "·";
  const modelLabel = document.createElement("span");
  modelLabel.className = "version-label dropdown-label combo-model-label";
  const chev = document.createElement("span");
  chev.className = "chev-inline";
  chev.innerHTML = ICONS.down;
  trigger.append(configLabel, sep, modelLabel, chev);
  wrap.appendChild(trigger);

  let menu = null;
  let current = null;
  let pane = null;
  let previewId = "";

  function close(restoreFocus = false) {
    if (!menu) return;
    menu.remove();
    menu = null;
    previewId = "";
    trigger.setAttribute("aria-expanded", "false");
    if (restoreFocus) trigger.focus();
  }

  function entriesFor(d) {
    if (!d.showConfig) return [{ id: d.configId, name: t("config.own"), provider: null }];
    const entries = [{ id: "", name: t("config.own"), provider: null }];
    for (const provider of d.providers) entries.push({ id: provider.id, name: provider.name, provider });
    return entries;
  }

  function paintTrigger() {
    const d = current;
    if (!d) return;
    configLabel.hidden = !d.showConfig;
    sep.hidden = !d.showConfig;
    configLabel.textContent = d.showConfig ? d.configName : "";
    const modelText = d.modelConfigured
      ? t("agent.modelOwn")
      : d.modelOptions.find((option) => option.value === d.modelValue)?.text || t("agent.modelDefault");
    modelLabel.textContent = modelText;
    modelLabel.classList.toggle("is-placeholder", !d.modelConfigured && !d.modelValue);
    trigger.disabled = d.modelConfigured;
    trigger.setAttribute(
      "aria-label",
      [d.showConfig ? `${t("config.label")}: ${d.configName}` : "", `${t("agent.model")}: ${modelText}`]
        .filter(Boolean)
        .join(" · "),
    );
    fitLabels();
    scheduleFit();
  }

  /** Fits the two names in priority order: the configuration title is shown
   * only while it fits in full beside the model name; if it does not, it is
   * dropped whole so the model name keeps its room. Only once the title is
   * gone does the model label shrink (ellipsis) with the trigger. While the
   * title is shown the CSS keeps the model label at its full width, so a
   * clipped title means there is no room for both. */
  function fitLabels() {
    if (!current || !current.showConfig) {
      trigger.classList.remove("is-config-hidden");
      return;
    }
    trigger.classList.remove("is-config-hidden");
    if (configLabel.scrollWidth > configLabel.clientWidth + 1) {
      trigger.classList.add("is-config-hidden");
    }
  }

  let fitFrame = 0;
  function scheduleFit() {
    if (fitFrame) return;
    fitFrame = requestAnimationFrame(() => {
      fitFrame = 0;
      fitLabels();
    });
  }
  // The picker's own width follows its labels, so watch the row instead: a
  // window resize or a sibling picker appearing changes the room available.
  if (typeof ResizeObserver !== "undefined") {
    new ResizeObserver(() => fitLabels()).observe(trigger.closest(".bar-left") || wrap);
  } else {
    window.addEventListener("resize", fitLabels);
  }

  /** Refreshes this composer picker from a tab's own choices. Called by
   * `syncControls` on every tab switch, snapshot and preference change. */
  function paint(nextPane = shownPane) {
    if (!nextPane) return;
    pane = nextPane;
    const agent = agentInfo(pane.agent);
    const showConfig = configSelectable(agent);
    const providers = showConfig ? providersFor(pane.agent) : [];
    const chosen = showConfig ? providerFor(pane.agent, pane) : null;
    const configId = chosen ? chosen.id : "";
    const modelConfigured = agent?.modelConfigured === true;
    const modelChoice = modelConfigured
      ? { options: [], value: "" }
      : modelChoicesFor(pane.agent, configId, pane.model);
    let title = "";
    if (showConfig) {
      if (chosen) {
        // The tooltip states the route and, when the gateway serves more than
        // one dialect for this CLI, the one the turn will actually travel over.
        title = `${chosen.name}${chosen.baseUrl ? ` · ${chosen.baseUrl}` : ""}${
          formatSelectable(pane.agent, chosen)
            ? ` · ${formatLabel(dialectFor(pane.agent, chosen, pane))}`
            : ""
        }`;
      } else if (!providers.length) {
        title = t("config.noCompatible", {
          label: agent?.label || "",
          formats: (agent?.providerFormats || []).join(", "),
        });
      } else {
        title = t("config.ownHint", { label: agent?.label || "" });
      }
    }
    if (modelConfigured) title = title ? `${title} · ${t("agent.modelNote")}` : t("agent.modelNote");
    else if (!showConfig) title = t("agent.model");
    current = {
      agent,
      agentId: pane.agent,
      showConfig,
      providers,
      chosen,
      configId,
      configName: chosen ? chosen.name : t("config.own"),
      modelConfigured,
      modelOptions: modelChoice.options,
      modelValue: modelChoice.value,
      title,
    };
    if (!showConfig) previewId = "";
    else if (menu && previewId && !providers.some((provider) => provider.id === previewId)) previewId = configId;
    paintTrigger();
    if (menu) renderMenu();
  }

  function buildFoot() {
    const manage = document.createElement("button");
    manage.type = "button";
    manage.className = "popover-foot combo-foot";
    manage.textContent = t("welcome.configure");
    manage.addEventListener("click", (event) => {
      event.stopPropagation();
      close();
      openSettings();
      switchSettingsTab("providers");
    });
    return manage;
  }

  function buildConfigColumn(entries) {
    const d = current;
    const col = document.createElement("div");
    col.className = "combo-col combo-col-config";
    const head = document.createElement("div");
    head.className = "combo-col-head";
    head.textContent = t("config.label");
    col.appendChild(head);
    // With no compatible provider the menu explains why, so the fix (mark the
    // gateway as also serving this CLI's dialect) is readable where the user
    // looked for the switch.
    if (!d.providers.length && state.providerList.length) {
      const why = document.createElement("div");
      why.className = "popover-note";
      why.textContent = t("config.noCompatible", {
        label: d.agent?.label || "",
        formats: (d.agent?.providerFormats || []).join(", "),
      });
      col.appendChild(why);
    }
    for (const entry of entries) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = `popover-item combo-config-item${entry.id === d.configId ? " active" : ""}${
        entry.id === previewId ? " preview" : ""
      }`;
      button.dataset.configId = entry.id;
      button.setAttribute("role", "option");
      button.setAttribute("aria-selected", String(entry.id === d.configId));
      const label = document.createElement("span");
      label.className = "popover-label";
      label.textContent = entry.name;
      button.appendChild(label);
      if (entry.id === d.configId) {
        const check = document.createElement("span");
        check.className = "version-check";
        check.innerHTML = ICONS.checkSmall;
        button.appendChild(check);
      }
      button.addEventListener("mouseenter", () => setPreview(entry.id));
      button.addEventListener("focus", () => setPreview(entry.id));
      button.addEventListener("click", (event) => {
        event.stopPropagation();
        previewId = entry.id;
        if (entry.id !== d.configId) chooseConfig(entry.id);
        else setPreview(entry.id);
      });
      col.appendChild(button);
    }
    return col;
  }

  function buildFormatRow(entry) {
    const d = current;
    const provider = entry.provider;
    const row = document.createElement("div");
    row.className = "combo-formats";
    const label = document.createElement("span");
    label.className = "combo-formats-label";
    label.textContent = t("config.formatSwitch");
    row.appendChild(label);
    const active = dialectFor(d.agentId, provider, pane);
    for (const format of sharedFormats(d.agentId, provider)) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = `combo-format-option${format === active ? " active" : ""}`;
      button.setAttribute("aria-pressed", String(format === active));
      button.textContent = formatLabel(format);
      button.addEventListener("click", (event) => {
        event.stopPropagation();
        previewId = provider.id;
        chooseFormat(pane, provider.id, format, entry.id === d.configId);
      });
      row.appendChild(button);
    }
    return row;
  }

  function buildModelsColumn(entries) {
    const d = current;
    const entry = entries.find((item) => item.id === previewId) || entries[0];
    const col = document.createElement("div");
    col.className = "combo-col combo-col-models";
    const head = document.createElement("div");
    head.className = "combo-col-head";
    const title = document.createElement("span");
    title.textContent = t("agent.model");
    head.appendChild(title);
    if (d.showConfig && entry) {
      const meta = document.createElement("span");
      meta.className = "combo-col-meta";
      meta.textContent = entry.name;
      head.appendChild(meta);
    }
    col.appendChild(head);
    if (entry?.provider && formatSelectable(d.agentId, entry.provider)) {
      col.appendChild(buildFormatRow(entry));
    }
    const sameConfig = !entry || entry.id === d.configId;
    const choices = modelChoicesFor(d.agentId, entry ? entry.id : d.configId, sameConfig ? pane.model : "");
    const activeValue = sameConfig ? choices.value : null;
    for (const option of choices.options) {
      const row = document.createElement("button");
      row.type = "button";
      row.className = `popover-item combo-model-item${option.value === activeValue ? " active" : ""}${
        option.value === MODEL_CUSTOM_VALUE ? " combo-model-custom" : ""
      }`;
      row.setAttribute("role", "option");
      row.setAttribute("aria-selected", String(option.value === activeValue));
      const label = document.createElement("span");
      label.className = "popover-label dropdown-option-label";
      label.textContent = option.text;
      row.appendChild(label);
      if (option.value === activeValue) {
        const check = document.createElement("span");
        check.className = "version-check";
        check.innerHTML = ICONS.checkSmall;
        row.appendChild(check);
      }
      row.addEventListener("click", (event) => {
        event.stopPropagation();
        const configId = entry ? entry.id : d.configId;
        const modelValue = option.value;
        close(true);
        if (modelValue === MODEL_CUSTOM_VALUE) chooseCustomModel(configId);
        else applyComboSelection(pane || currentPane(), configId, modelValue);
      });
      col.appendChild(row);
    }
    return col;
  }

  function setPreview(id) {
    if (!menu || previewId === id) return;
    previewId = id;
    menu.querySelectorAll(".combo-config-item").forEach((button) => {
      button.classList.toggle("preview", button.dataset.configId === id);
    });
    const old = menu.querySelector(".combo-col-models");
    if (old) {
      old.replaceWith(buildModelsColumn(entriesFor(current)));
      placePopover(menu, trigger);
    }
  }

  function onMenuKeydown(event) {
    if (!menu) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close(true);
      return;
    }
    const active = document.activeElement;
    if (!active || !menu.contains(active)) return;
    const inConfig = Boolean(active.closest(".combo-col-config"));
    const leftRows = () => [...menu.querySelectorAll(".combo-col-config .combo-config-item")];
    const rightRows = () => [
      ...menu.querySelectorAll(".combo-col-models .combo-model-item, .combo-col-models .combo-format-option"),
    ];
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const list = inConfig ? leftRows() : rightRows();
      if (!list.length) return;
      const index = list.indexOf(active);
      const step = event.key === "ArrowDown" ? 1 : -1;
      const from = index < 0 ? (step > 0 ? -1 : 0) : index;
      list[(from + step + list.length) % list.length]?.focus();
    } else if (event.key === "Home" || event.key === "End") {
      event.preventDefault();
      const list = inConfig ? leftRows() : rightRows();
      list[event.key === "Home" ? 0 : list.length - 1]?.focus();
    } else if (event.key === "ArrowRight" && inConfig) {
      event.preventDefault();
      rightRows()[0]?.focus();
    } else if (event.key === "ArrowLeft" && !inConfig) {
      event.preventDefault();
      const rows = leftRows();
      const target = rows.find((row) => row.dataset.configId === previewId);
      (target || rows[0])?.focus();
    }
  }

  function renderMenu() {
    if (!menu || !current) return;
    const d = current;
    const entries = entriesFor(d);
    if (d.showConfig && !entries.some((entry) => entry.id === previewId)) previewId = d.configId;
    const focusedConfig = document.activeElement?.classList?.contains("combo-config-item")
      ? document.activeElement.dataset.configId
      : null;
    menu.replaceChildren();
    // Fixed-height columns wrapper: hovering a configuration swaps only the
    // right column's contents, and the menu keeps its height and position so
    // the pointer never slips out from under the card.
    const columns = document.createElement("div");
    columns.className = "combo-cols";
    if (d.showConfig) columns.appendChild(buildConfigColumn(entries));
    columns.appendChild(buildModelsColumn(entries));
    menu.appendChild(columns);
    if (d.showConfig) menu.appendChild(buildFoot());
    placePopover(menu, trigger);
    if (focusedConfig !== null) {
      [...menu.querySelectorAll(".combo-config-item")].find((row) => row.dataset.configId === focusedConfig)?.focus();
    }
  }

  function open() {
    if (!current || current.modelConfigured) return;
    if (openDropdown) openDropdown.close();
    if (state.agentMenuOpen) closeAgentMenu();
    close();
    previewId = current.configId;
    menu = document.createElement("div");
    menu.className = "popover-menu row-menu-layer combo-menu";
    menu.setAttribute("role", "dialog");
    menu.setAttribute("aria-label", t("config.label"));
    menu.addEventListener("click", (event) => event.stopPropagation());
    menu.addEventListener("keydown", onMenuKeydown);
    document.body.appendChild(menu);
    trigger.setAttribute("aria-expanded", "true");
    renderMenu();
  }

  trigger.addEventListener("click", (event) => {
    event.stopPropagation();
    if (menu) close();
    else open();
  });
  trigger.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (!menu) open();
      if (!menu) return;
      const configRows = [...menu.querySelectorAll(".combo-config-item")];
      const config = configRows.find((row) => row.dataset.configId === previewId) || configRows[0];
      (config || menu.querySelector(".combo-model-item, .combo-format-option"))?.focus();
    } else if (event.key === "Escape" && menu) {
      event.preventDefault();
      event.stopPropagation();
      close();
    }
  });

  return {
    el: wrap,
    trigger,
    paint,
    close,
    isOpen: () => Boolean(menu),
    owns: (node) => Boolean(menu && menu.contains(node)),
  };
}

/** The one dropdown the panel draws itself.
 *
 * A native `<select>` was the last control that ignored the panel's look: the
 * OS paints its list, so its rows cannot carry a highlight or an icon the way
 * the version picker's do. Everything that picks one of a few values — the
 * composer's model, permission and thinking, the provider form's API format,
 * an agent card's configuration — is built from this, so they share the
 * trigger's shape, the popover's frame and the menu's row states.
 *
 * The returned handle lets a caller repaint it from a fresh set of options
 * without rebuilding the button, which is what a tab switch does to the
 * composer's pickers. */
function createDropdown({ triggerClass = "", id = "" } = {}) {
  const wrap = document.createElement("div");
  wrap.className = "dropdown";
  if (id) wrap.id = id;
  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = `version-trigger dropdown-trigger${triggerClass ? ` ${triggerClass}` : ""}`;
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  const label = document.createElement("span");
  label.className = "version-label dropdown-label";
  const chev = document.createElement("span");
  chev.className = "chev-inline";
  chev.innerHTML = ICONS.down;
  trigger.append(label, chev);
  wrap.appendChild(trigger);

  let options = [];
  let value = "";
  let disabled = false;
  let empty = false;
  let onChange = () => {};
  let menu = null;
  let placeholder = "";

  const chosen = () => options.find((option) => option.value === value) || null;

  function paint() {
    const current = chosen();
    label.textContent = current ? current.text : placeholder;
    trigger.disabled = disabled;
    trigger.classList.toggle("is-placeholder", !current);
  }

  function close(restoreFocus = false) {
    if (!menu) return;
    hideOptionTip();
    menu.remove();
    menu = null;
    trigger.setAttribute("aria-expanded", "false");
    if (openDropdown?.trigger === trigger) openDropdown = null;
    // A popover's row is removed while focused, which drops focus to <body> and
    // leaves the keyboard wandering the page. Hand it back to the trigger —
    // except when the caller is closing a form the trigger lives in.
    if (restoreFocus) trigger.focus();
  }

  function open() {
    if (disabled || !options.length) return;
    if (openDropdown && openDropdown.trigger !== trigger) openDropdown.close();
    els.comboPicker?.close?.();
    close();
    const element = document.createElement("div");
    element.className = "popover-menu row-menu-layer dropdown-menu";
    element.setAttribute("role", "listbox");
    // A menu is a roving listbox: arrow keys move between rows, Home/End jump
    // to the ends, Escape hands focus back to the trigger.
    const rows = [];
    for (const option of options) {
      const row = document.createElement("button");
      row.type = "button";
      row.className = `popover-item${option.value === value ? " active" : ""}`;
      row.setAttribute("role", "option");
      row.setAttribute("aria-selected", String(option.value === value));
      const text = document.createElement("span");
      text.className = "popover-label dropdown-option-label";
      text.textContent = option.text;
      row.appendChild(text);
      if (option.value === value) {
        const check = document.createElement("span");
        check.className = "version-check";
        check.innerHTML = ICONS.checkSmall;
        row.appendChild(check);
      }
      // The option's explanation sits after the row's label (and check), kept
      // last so every row's glyph lines up at the right edge. Hovering it
      // opens the note at once; the row itself stays one click target.
      if (option.hint) {
        const info = document.createElement("span");
        info.className = "option-info";
        info.setAttribute("role", "img");
        info.setAttribute("aria-label", option.hint);
        info.innerHTML = ICONS.info;
        info.addEventListener("mouseenter", () => showOptionTip(info, option.hint));
        info.addEventListener("mouseleave", hideOptionTip);
        row.appendChild(info);
      }
      row.addEventListener("click", (event) => {
        event.stopPropagation();
        const next = option.value;
        close(true);
        value = next;
        paint();
        onChange(next);
      });
      rows.push(row);
      element.appendChild(row);
    }
    document.body.appendChild(element);
    element.addEventListener("scroll", hideOptionTip, { passive: true });
    placePopover(element, trigger);
    trigger.setAttribute("aria-expanded", "true");
    menu = element;
    openDropdown = { trigger, close };
    // Keyboard: ArrowDown/Up walk the rows, Home/End jump, Escape returns focus
    // to the trigger. Without this the only way through a menu was the mouse.
    element.addEventListener("keydown", (event) => {
      const index = rows.indexOf(document.activeElement);
      if (event.key === "Escape") {
        event.preventDefault();
        close(true);
      } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const step = event.key === "ArrowDown" ? 1 : -1;
        const from = index < 0 ? (step > 0 ? -1 : 0) : index;
        rows[(from + step + rows.length) % rows.length]?.focus();
      } else if (event.key === "Home" || event.key === "End") {
        event.preventDefault();
        rows[event.key === "Home" ? 0 : rows.length - 1]?.focus();
      }
    });
    // The chosen row is scrolled into view: a long permission list or a model
    // list reaching past the popover's height otherwise opens at the top.
    element.querySelector(".popover-item.active")?.scrollIntoView({ block: "nearest" });
  }

  trigger.addEventListener("click", (event) => {
    event.stopPropagation();
    if (menu) close();
    else open();
  });
  trigger.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      open();
      menu?.querySelector(".popover-item")?.focus();
    } else if (event.key === "Escape") {
      close();
    }
  });

  return {
    el: wrap,
    trigger,
    get value() {
      return value;
    },
    set value(next) {
      value = next ?? "";
      paint();
    },
    /** Replaces the list. A value the new list does not hold is dropped so the
     * trigger can never name something that is not on offer. */
    setOptions(next, selected = value) {
      options = next.slice();
      value = options.some((option) => option.value === selected) ? selected : "";
      paint();
    },
    setDisabled(next) {
      disabled = Boolean(next);
      paint();
    },
    setPlaceholder(text) {
      placeholder = text || "";
      paint();
    },
    set onChange(fn) {
      onChange = fn;
    },
    close,
    /** Paints without touching the options, for a caller that changed only the
     * current value. */
    paint,
  };
}

/** The dropdown whose popover is open, if any. Like the version picker's, a
 * click outside it or Escape closes it; one menu at a time, since two open
 * popovers over one panel is never what a reader meant. */
let openDropdown = null;

function closeOpenDropdown() {
  openDropdown?.close();
}

/** A token that changes whenever anything an agent row shows changes: the probe
 * result, the current agent, the version lists, the job, and the providers the
 * row can offer. Two identical tokens mean the list would be drawn exactly as
 * it already is. */
function agentListSignature() {
  return JSON.stringify([
    state.agent,
    state.locale,
    state.jobAgent,
    state.jobStarting,
    state.jobKind,
    state.jobLine,
    state.refreshAllRunning,
    state.providerList.map((p) => [p.id, p.name, p.enabled, p.apiFormat, (p.extraFormats || []).join(",")]),
    orderedAgents().map((a) => [
      a.id,
      a.installed,
      a.denied,
      a.deniedCapability,
      a.projectUntrusted,
      a.checking,
      a.version,
      a.modelConfigured,
      state.versionErrors[a.id] || "",
      (state.versionChoices[a.id] || []).join(","),
      state.versionChoices[a.id]?.selected || "",
      state.versionRefreshing[a.id] || false,
    ]),
  ]);
}

/** Opens the manual-install dialog: what to run, in a terminal, and how the
 * panel notices afterwards. Copy uses the same clipboard path as the row menu
 * and reports failure with the panel's toast instead of staying silent. */
/** The unofficial-build notice shared by the install confirmation and the
 * manual-install dialog of a community package (ZCode / zcode-app-cli). */
function communityWarning(agent) {
  return t("agent.communityNote", {
    product: "ZCode",
    command: agent.setupCommand,
    program: agent.program,
  });
}

/** Community packages install an unofficial client: ask before running the
 * install/update job and remember the same notice in the manual-install dialog. */
async function confirmCommunityInstall(agent) {
  if (!agent.community) return true;
  const warning = communityWarning(agent);
  return confirmDialog({
    title: t("agent.communityDialogTitle", { product: "ZCode" }),
    body: `${warning}\n\n${t("agent.communityInstallPrompt")}`,
    confirm: t("agent.communityContinue"),
  });
}

function openManualInstallDialog(agent) {
  void codeDialog({
    title: t("agent.manualInstallTitle", { label: agent.label }),
    body: t("agent.manualInstallDesc", { label: agent.label }),
    warning: agent.community ? communityWarning(agent) : "",
    code: agent.setupCommand || "",
    note: t("agent.manualInstallNote"),
    onCopy: async (text) => {
      const ok = await writeClipboard(text);
      if (!ok) toast("error", t("msg.copyFailed"));
      return ok;
    },
  });
}

function renderAgentList(force = false) {
  if (!els.agentList) return;
  // The list is rebuilt wholesale (its rows carry dropdowns and menus that are
  // rebuilt with them), so a cheap signature gates the work: version events,
  // probe answers and job ticks arrive several times a second, and most leave
  // everything on this page unchanged. While the page is hidden nothing is
  // drawn at all — opening settings calls this with `force`.
  if (els.settings.hidden && !force) {
    state.agentsDirty = true;
    return;
  }
  const signature = agentListSignature();
  if (!force && signature === state.agentListSignature) return;
  state.agentListSignature = signature;
  state.agentsDirty = false;
  if (els.agentListHint) els.agentListHint.textContent = t("agent.versionCached");
  els.agentList.replaceChildren();
  const jobLocked = Boolean(state.jobAgent || state.jobStarting);
  if (els.refreshAll) els.refreshAll.disabled = jobLocked || state.refreshAllRunning;
  // Installed agents first, then agents whose probe is blocked by an
  // untrusted project, then the missing ones: one flat list made "already set
  // up" and "not installed yet" look alike, distinguished only by a badge.
  let group = "";
  for (const agent of orderedAgents()) {
    const usable = Boolean(agent.installed || (agent.denied && !shellDenied(agent) && !projectUntrusted(agent)));
    const nextGroup = usable ? "installed" : projectUntrusted(agent) ? "untrusted" : "missing";
    if (nextGroup !== group) {
      group = nextGroup;
      const head = document.createElement("div");
      head.className = "setting-group-head";
      head.textContent = t(
        nextGroup === "installed"
          ? "agent.groupInstalled"
          : nextGroup === "untrusted"
            ? "agent.groupUntrusted"
            : "agent.groupMissing",
      );
      els.agentList.appendChild(head);
    }
    const card = document.createElement("div");
    card.className = "setting-row agent-row";

    const head_row = document.createElement("div");
    head_row.className = "setting-row-head";
    const icon = document.createElement("span");
    icon.className = `setting-row-icon${usable ? "" : " missing"}`;
    icon.innerHTML = agentIcon(agent.id);
    const main = document.createElement("div");
    main.className = "setting-row-main";
    const nameRow = document.createElement("div");
    nameRow.className = "setting-row-title";
    const name = document.createElement("span");
    name.className = "setting-row-name";
    name.textContent = agent.label;
    nameRow.appendChild(name);
    main.append(nameRow);
    head_row.append(icon, main);

    // Only states that need the reader's attention keep a badge: the current
    // agent and plain installed/uninstalled rows are already told by the group
    // heading and the version picker, so they stay quiet.
    const statusText = agent.checking
      ? t("agent.checking")
      : projectUntrusted(agent)
        ? t("agent.projectNotTrusted")
        : shellDenied(agent)
          ? t("agent.permissionNeeded")
          : agent.denied
            ? t("agent.needsApproval")
            : "";
    if (statusText) {
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.textContent = statusText;
      head_row.appendChild(badge);
    }
    card.appendChild(head_row);

    // Notes and progress blocks sit under the row line, never beside the
    // controls, so the name and actions keep one clean line above them.
    const extras = [];

    if (agent.checking) {
      // The probe has not reached this agent yet.
    } else if (projectUntrusted(agent)) {
      // Restricted Mode refuses every process before checking permissions or
      // approved executables: point at project trust, not the permission page.
      const hint = document.createElement("div");
      hint.className = "agent-warn-hint";
      hint.textContent = t("agent.projectNotTrustedHint");
      extras.push(hint);
    } else if (shellDenied(agent)) {
      // Every probe runs through a shell: without a usable shell grant
      // OpenIDEA exposes neither versions nor installs. Point at the shell
      // permission instead of blaming this agent's executable.
      const hint = document.createElement("div");
      hint.className = "agent-warn-hint";
      hint.textContent = t("agent.shellNeededHint", {
        capability: agent.deniedCapability || "",
      });
      extras.push(hint);
    } else if (agent.denied) {
      // OpenIDEA has no approved executable to start: the permission was
      // confirmed before the CLI was on PATH, or a reinstall replaced the file
      // it pinned. The Install block below carries the one action that helps
      // (choose the executable again), so this hint only explains it.
      const hint = document.createElement("div");
      hint.className = "agent-warn-hint";
      hint.textContent = t("agent.needsApprovalHint", { label: agent.label, program: agent.program });
      extras.push(hint);
    } else if (agent.modelConfigured) {
      const note = document.createElement("div");
      note.className = "setting-row-note";
      note.textContent = t("agent.modelNote");
      extras.push(note);
    }

    // Version picker on the left, lifecycle actions pinned to the far right of
    // the same line; notes, errors and progress blocks sit underneath.
    const install = document.createElement("div");
    install.className = "setting-row-actions agent-actions";
    // Agents the plugin can install: npm packages.
    const managed = agent.managed !== false;
    // Newest first, at most `VERSION_MENU_LIMIT` entries: a package with
    // hundreds of releases would otherwise turn the menu into a scrollbar with
    // a version in it. The list arrives newest-first; sorting here keeps a
    // cached or older list in the same order.
    const versions = managed
      ? [...(state.versionChoices[agent.id] || [])].sort((a, b) => compareVersions(b, a)).slice(0, VERSION_MENU_LIMIT)
      : [];
    // A job covers this agent from the click, not from the plugin's first
    // reply: `beginJobUi` sets `jobAgent` before posting, so the controls turn
    // into a spinner without a beat of lag. While any job runs, the other
    // cards' lifecycle controls are locked and greyed; manual install and the
    // running job's Cancel stay available.
    const busy = state.jobAgent === agent.id;
    const locked = jobLocked;
    // A user pick is only a target while it differs from what is installed;
    // once that same version is installed the picker falls back to its default
    // (the installed version when present, the newest release otherwise).
    const picked = state.versionChoices[agent.id]?.selected || "";
    const installedCore = versionCore(agent.version);
    const selected = picked && !(installedCore && versionCore(picked) === installedCore) ? picked : "";
    const latest = versions.length ? versions[0] : "";

    install.appendChild(versionPicker(agent, versions, selected, locked, managed));

    const buttons = document.createElement("div");
    buttons.className = "agent-action-buttons";
    install.appendChild(buttons);

    if (managed) {
      if (state.versionErrors[agent.id]) {
        // A failed listing is explained here, in the card, and never as a
        // global banner: opening the page fetches several lists in the
        // background, and one bad package must not take the panel over.
        const error = document.createElement("div");
        error.className = "agent-version-error";
        error.textContent = t("install.versionsFailed", { error: state.versionErrors[agent.id] });
        const retry = document.createElement("button");
        retry.className = "mini-btn";
        retry.textContent = t("install.retryVersions");
        retry.disabled = locked;
        retry.addEventListener("click", () => {
          delete state.versionErrors[agent.id];
          delete state.versionLoaded[agent.id];
          delete state.versionsRequested[agent.id];
          loadVersions(agent.id, true);
          watchVersionRefresh(agent.id);
        });
        const row = document.createElement("div");
        row.className = "agent-version-error-row";
        row.append(error, retry);
        extras.push(row);
      }
      if (agent.installed) {
        const upd = document.createElement("button");
        upd.className = "mini-btn primary";
        upd.textContent = t("install.update");
        // With no explicit pick the default target is the newest release, so
        // "Update" acts on the "Update available" hint. An explicit pick is
        // compared against the installed version: same is a no-op, lower asks
        // before downgrading, higher updates.
        const target = selected || latest;
        const targetCore = target ? versionCore(target) : "";
        const upToDate = selected
          ? Boolean(installedCore && targetCore && compareVersions(targetCore, installedCore) === 0)
          : !target || !installedCore || !targetCore || compareVersions(targetCore, installedCore) <= 0;
        const downgrade = Boolean(selected && installedCore && targetCore && compareVersions(targetCore, installedCore) < 0);
        const updating = busy && (state.jobKind === "update" || state.jobKind === "downgrade");
        upd.disabled = locked || upToDate;
        if (downgrade) {
          upd.textContent = t("install.downgrade");
        }
        if (updating) {
          markBusyButton(
            upd,
            jobButtonLabel(state.jobKind, downgrade ? "install.downgrade" : "install.update"),
          );
        }
        upd.addEventListener("click", async () => {
          if (agentHasRunningTurn(agent.id)) {
            toast("warning", t("install.agentRunning", { label: agent.label }));
            return;
          }
          if (!(await confirmCommunityInstall(agent))) return;
          if (downgrade) {
            const yes = await confirmDialog({
              title: t("install.downgrade"),
              body: t("install.downgradeConfirm", { label: agent.label, version: target }),
              confirm: t("install.downgrade"),
              danger: true,
            });
            if (!yes) return;
            post({ op: "downgrade", agent: agent.id, version: target });
            beginJobUi(agent.id, "downgrade");
          } else {
            post({ op: "update", agent: agent.id, version: target });
            beginJobUi(agent.id, "update");
          }
        });
        buttons.appendChild(upd);
      } else if (projectUntrusted(agent)) {
        // Trusting the project happens in OpenIDEA, not in the plugin's
        // permissions page; offer a re-probe once the user has trusted it.
        const retry = document.createElement("button");
        retry.className = "mini-btn primary";
        retry.textContent = t("agent.refreshDetect");
        retry.disabled = locked;
        retry.addEventListener("click", () => refreshAgent(agent));
        buttons.appendChild(retry);
      } else if (shellDenied(agent)) {
        // The probe could not run any shell at all, so there is nothing to
        // re-approve for this agent: grant the named shell permission (or
        // confirm its executable) on the plugin's permissions page.
        const fix = document.createElement("button");
        fix.className = "mini-btn primary";
        fix.textContent = t("agent.openPermissions");
        fix.disabled = locked;
        fix.addEventListener("click", () => post({ op: "permissions" }));
        buttons.appendChild(fix);
      } else if (agent.denied) {
        // The CLI is installed; only the approval is unusable. Reinstalling
        // would replace the file and *provoke the same refusal* (or, when the
        // permission was confirmed before the CLI existed, approve nothing at
        // all), so there is deliberately no install button here — only the fix.
        const fix = document.createElement("button");
        fix.className = "mini-btn primary";
        fix.textContent = t("agent.fixApproval");
        fix.disabled = locked;
        fix.addEventListener("click", () => {
          // Probe immediately in this window: a host that supports it raises
          // its executable-approval prompt here. When the executable is still
          // refused the plugin opens Settings › Plugins at the permissions
          // page, where the executable can be chosen again.
          post({ op: "reapprove", agent: agent.id });
        });
        buttons.appendChild(fix);
        const note = document.createElement("div");
        note.className = "form-hint muted";
        note.textContent = t("agent.reinstallWontHelp");
        extras.push(note);
      } else {
        const ins = document.createElement("button");
        ins.className = "mini-btn primary";
        ins.textContent = t("install.install");
        ins.disabled = locked;
        if (busy && state.jobKind === "install") markBusyButton(ins, jobButtonLabel("install", "install.install"));
        ins.addEventListener("click", async () => {
          if (!(await confirmCommunityInstall(agent))) return;
          const version = await installVersion(agent);
          if (version === null) return;
          post({ op: "install", agent: agent.id, version });
          beginJobUi(agent.id, "install");
        });
        buttons.appendChild(ins);
      }
      // Manual install: the same setup command the plugin would run, shown in
      // a dialog for someone who prefers to run it (or lacks npm grants)
      // themselves. It sits beside Install rather than replacing it.
      if (!agent.checking && !agent.installed && !agent.denied && !projectUntrusted(agent)) {
        const manual = document.createElement("button");
        manual.type = "button";
        manual.className = "mini-btn manual-install-btn";
        manual.textContent = t("agent.manualInstall");
        manual.addEventListener("click", () => openManualInstallDialog(agent));
        buttons.appendChild(manual);
      }
      // Uninstall sits on the row itself, not folded into the "⋯" menu: it is
      // the counterpart of Install/Update, so the row states both ends of an
      // agent's lifecycle in one line. It stays quiet (danger tint, hairline)
      // because it is destructive, and it asks before running.
      if (agent.installed) {
        const uninstall = document.createElement("button");
        uninstall.className = "mini-btn danger";
        uninstall.textContent = t("install.uninstall");
        uninstall.disabled = locked;
        if (busy && state.jobKind === "uninstall") {
          markBusyButton(uninstall, jobButtonLabel("uninstall", "install.uninstall"));
        }
        uninstall.addEventListener("click", async () => {
          if (agentHasRunningTurn(agent.id)) {
            toast("warning", t("install.agentRunning", { label: agent.label }));
            return;
          }
          const question = t("install.uninstallConfirm", { label: agent.label });
          const yes = await confirmDialog({
            title: t("install.uninstall"),
            body: question,
            confirm: t("install.uninstall"),
            danger: true,
          });
          if (!yes) return;
          post({ op: "uninstall", agent: agent.id });
          beginJobUi(agent.id, "uninstall");
        });
        buttons.appendChild(uninstall);
      }
      if (busy) {
        const cancel = document.createElement("button");
        cancel.className = "mini-btn";
        cancel.textContent = t("install.cancel");
        cancel.addEventListener("click", () => post({ op: "cancel-job" }));
        buttons.appendChild(cancel);
        extras.push(jobProgress(agent));
      }
    }
    // One line per agent: name, version picker, then the lifecycle actions
    // pinned right, with notes and progress blocks below.
    if (install.childElementCount) card.appendChild(install);
    if (extras.length) {
      const detail = document.createElement("div");
      detail.className = "agent-detail";
      detail.append(...extras);
      card.appendChild(detail);
    }
    // Mark the install state on the row so the grouping pass below can place it.
    card.dataset.installed = usable ? "1" : "0";
    els.agentList.appendChild(card);
  }
  // A re-render removes the triggers the body-level popovers were anchored to;
  // close them rather than leave orphaned layers on `body` whose rows would
  // still call handlers for rows that no longer exist.
  if (versionMenu) closeVersionMenu();
  closeOpenDropdown();
}

/** A button that shows a spinning glyph while its operation is the one in
 * flight. The button stays disabled so the only live control on the card is
 * Cancel, but it no longer reads as a plain greyed button. */
function markBusyButton(button, label) {
  button.classList.add("busy");
  button.setAttribute("aria-busy", "true");
  const spin = document.createElement("span");
  spin.className = "btn-spinner";
  spin.innerHTML = ICONS.spinner;
  spin.setAttribute("aria-hidden", "true");
  button.replaceChildren(spin, document.createTextNode(label));
}

/** The label of the operation in flight, for its own button. */
function jobButtonLabel(kind, fallback) {
  switch (kind) {
    case "update":
      return t("install.updating");
    case "downgrade":
      return t("install.downgrading");
    case "uninstall":
      return t("install.removing");
    case "install":
      return t("install.running");
    default:
      return t(fallback);
  }
}

/** The in-card progress block for a running job: a spinner that says which
 * kind of operation is in flight, the step the plugin last reported, and how
 * long it has been running. Without it a slow npm install looked like a
 * disabled button and nothing else — the panel appeared frozen. */
function jobProgress(agent) {
  const wrap = document.createElement("div");
  wrap.className = "job-progress";
  const head = document.createElement("div");
  head.className = "job-progress-head";
  const spinner = document.createElement("span");
  spinner.className = "job-spinner";
  spinner.innerHTML = ICONS.spinner;
  spinner.setAttribute("aria-hidden", "true");
  const title = document.createElement("span");
  title.textContent = jobTitle(state.jobKind);
  head.append(spinner, title);
  const elapsed = elapsedText(state.jobStartedAt);
  if (elapsed) {
    const time = document.createElement("span");
    time.className = "job-elapsed";
    time.textContent = elapsed;
    head.appendChild(time);
  }
  wrap.appendChild(head);
  // The step line only appears once the plugin names one; before that the
  // heading already says what is happening, and repeating it below reads as a
  // glitch.
  const line = document.createElement("div");
  line.className = "job-line";
  line.textContent = state.jobLine;
  line.hidden = !state.jobLine;
  wrap.appendChild(line);
  return wrap;
}

/** The heading of a job card: what the plugin is doing right now. */
function jobTitle(kind) {
  switch (kind) {
    case "update":
      return t("install.updating");
    case "uninstall":
      return t("install.removing");
    case "downgrade":
      return t("install.downgrading");
    default:
      return t("install.running");
  }
}

/** "12s" / "3m 5s" for a job that started at `startedAt`. Empty under a second. */
function elapsedText(startedAt) {
  if (!startedAt) return "";
  const seconds = Math.max(0, Math.floor((Date.now() - startedAt) / 1000));
  if (seconds < 1) return "";
  if (seconds < 60) return `${seconds}s`;
  return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

/** Keeps the elapsed clock ticking while a job runs (the plugin only reports
 * when it has a new line, and a silent install would otherwise look stuck).
 *
 * It rewrites the one `.job-elapsed` node, not the whole agent list: rebuilding
 * every card once a second dropped keyboard focus, closed any open menu and
 * re-ran a dozen listeners per card, all to change a handful of digits. */
let jobClock = 0;
function startJobClock() {
  if (jobClock) return;
  jobClock = setInterval(() => {
    if (!state.jobAgent && !state.jobStarting) {
      clearInterval(jobClock);
      jobClock = 0;
      return;
    }
    const elapsed = els.agentList?.querySelector(".job-elapsed");
    if (!elapsed) {
      if (state.settingsOpen) renderAgentList();
      return;
    }
    const next = elapsedText(state.jobStartedAt);
    if (next !== elapsed.textContent) elapsed.textContent = next;
  }, 1000);
}

/** Marks a job as in flight before the plugin's first reply, so the button
 * that was just clicked turns into a spinner immediately. */
function beginJobUi(agentId, kind) {
  state.jobAgent = agentId;
  state.jobKind = kind;
  state.jobLine = "";
  state.jobStarting = true;
  state.jobStartedAt = Date.now();
  const startedStamp = state.jobStartedAt;
  // If the plugin refused the job (for example another job is still running),
  // no job message follows; release the lock instead of stranding the page.
  setTimeout(() => {
    if (!state.jobStarting || state.jobStartedAt !== startedStamp) return;
    state.jobStarting = false;
    state.jobAgent = null;
    state.jobKind = null;
    state.jobLine = "";
    state.jobStartedAt = 0;
    renderAgentList();
  }, 15000);
  startJobClock();
  renderAgentList();
}

/** The version to install: the picked one, or the newest release after the
 * user confirms. Returns false when there is no selection and the user
 * declined the "install the newest" prompt. */
async function installVersion(agent) {
  const choice = state.versionChoices[agent.id]?.selected || "";
  if (choice) return choice;
  // The picker already shows the newest release by default when nothing is
  // installed, so Install acts on that shown version; without a loaded list
  // fall back to the explicit newest-release confirmation.
  const versions = state.versionChoices[agent.id] || [];
  if (versions.length) return [...versions].sort((a, b) => compareVersions(b, a))[0];
  return (await confirmLatest(agent)) ? "" : null;
}

/** The complete version string: the user needs to see a prerelease suffix
 * too (`0.2.2-rc.5`, not `0.2.2`). */
function agentVersionText(agent) {
  return agent.version || "";
}

/** The first dotted numeric version in a text, keeping a prerelease suffix
 * (`"dsh 0.2.2-rc.5"` -> `"0.2.2-rc.5"`). */
function versionCore(text) {
  const match = /(\d+(?:\.\d+)+(?:-[0-9A-Za-z.-]+)?)/.exec(String(text || ""));
  return match ? match[1] : "";
}

/** Comparison of two dotted versions: <0, 0, >0. A prerelease (`0.2.2-rc.5`)
 * sorts below its release (`0.2.2`). */
function compareVersions(a, b) {
  const split = (v) => {
    const text = String(v || "");
    const dash = text.indexOf("-");
    const core = dash >= 0 ? text.slice(0, dash) : text;
    return { nums: core.split(".").map((n) => parseInt(n, 10) || 0), suffix: dash >= 0 ? text.slice(dash + 1) : "" };
  };
  const left = split(a);
  const right = split(b);
  for (let i = 0; i < Math.max(left.nums.length, right.nums.length); i += 1) {
    const diff = (left.nums[i] || 0) - (right.nums[i] || 0);
    if (diff) return diff;
  }
  if (!left.suffix && right.suffix) return 1;
  if (left.suffix && !right.suffix) return -1;
  return left.suffix.localeCompare(right.suffix, undefined, { numeric: true });
}

/** Installing without a chosen version means "the newest release". */
function confirmLatest(agent) {
  return confirmDialog({
    title: t("install.update"),
    body: t("install.latestConfirm", { label: agent.label }),
    confirm: t("install.update"),
  });
}

/** Asks for an agent's published versions once per page session unless a
 * list is already cached. A `refresh` asks the plugin to fetch a fresh list
 * (only the refresh buttons do that); otherwise the plugin answers from its
 * persisted cache or queues a first fetch in the background. */
function loadVersions(agentId, refresh = false) {
  if (!refresh && (state.versionChoices[agentId]?.length || state.versionsRequested[agentId])) return;
  if (!refresh) state.versionsRequested[agentId] = true;
  if (refresh) {
    delete state.versionErrors[agentId];
    state.versionRefreshing[agentId] = true;
  }
  renderAgentList();
  post({ op: "versions", agent: agentId, refresh });
}

/** Refreshes one agent everywhere: its installed version (re-probe) and its
 * published version list. Used by the per-agent refresh button. */
function refreshAgent(agent) {
  post({ op: "refresh-agents", agent: agent.id });
  if (agent.managed !== false) {
    delete state.versionErrors[agent.id];
    delete state.versionLoaded[agent.id];
    delete state.versionsRequested[agent.id];
    loadVersions(agent.id, true);
    watchVersionRefresh(agent.id);
  }
}

/** A safety net: if a refresh never answers, stop showing its spinner. The
 * plugin has its own timeout, so this is only for a lost message. */
function watchVersionRefresh(agentId) {
  setTimeout(() => {
    if (!state.versionRefreshing[agentId]) return;
    delete state.versionRefreshing[agentId];
    renderAgentList();
  }, 30000);
}

function renderProviders() {
  if (!els.providerList) return;
  // Rebuilding every provider row is only worth it while the settings page is
  // showing it; a snapshot calls this on any change, and `openSettingsSection`
  // repaints when the page opens (the same pattern as `renderHistory`).
  if (els.providerList.closest("[hidden]")) {
    els.providerList.dataset.dirty = "1";
    return;
  }
  els.providerList.dataset.dirty = "";
  els.providerList.replaceChildren();
  if (!state.providerList.length) {
    els.providerList.innerHTML = `<div class="history-empty">${escapeHtml(t("provider.empty"))}</div>`;
  }
  for (const provider of state.providerList) {
    const enabled = provider.enabled !== false;
    // Provider cards read top to bottom: icon + name, endpoint, supported
    // protocols, then the actions. A provider has no logo, so its icon is the
    // endpoint glyph the configuration picker uses.
    const row = document.createElement("div");
    row.className = `setting-row provider-row${enabled ? "" : " current-off"}`;

    const head = document.createElement("div");
    head.className = "provider-row-head";
    const glyph = document.createElement("span");
    glyph.className = "setting-row-icon";
    glyph.innerHTML = ICONS.provider;
    const name = document.createElement("span");
    name.className = "setting-row-name";
    name.textContent = provider.name;
    const badges = document.createElement("span");
    badges.className = "provider-row-badges";
    const keyState = document.createElement("span");
    keyState.className = `provider-key-state ${provider.hasKey ? "ok" : "missing"}`;
    keyState.textContent = provider.hasKey ? t("provider.hasKey") : t("provider.noKey");
    badges.appendChild(keyState);
    if (!enabled) {
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.textContent = t("provider.disabled");
      badges.appendChild(badge);
    }
    head.append(glyph, name, badges);
    row.appendChild(head);

    const url = document.createElement("div");
    url.className = "provider-row-line provider-row-url";
    url.textContent = provider.baseUrl || t("provider.noUrl");
    row.appendChild(url);

    const formats = document.createElement("div");
    formats.className = "provider-row-line provider-row-formats";
    formats.textContent = providerFormats(provider).map(formatLabel).join(" · ");
    row.appendChild(formats);

    const actions = document.createElement("div");
    actions.className = "setting-row-actions";
    const edit = document.createElement("button");
    edit.className = "mini-btn";
    edit.textContent = t("provider.edit");
    edit.addEventListener("click", () => openProviderForm(provider));
    actions.appendChild(edit);
    const toggle = document.createElement("button");
    toggle.className = "mini-btn";
    toggle.textContent = enabled ? t("provider.disable") : t("provider.enable");
    toggle.addEventListener("click", () => post({ op: "toggle-provider", id: provider.id, enabled: !enabled }));
    actions.appendChild(toggle);
    const remove = document.createElement("button");
    remove.className = "mini-btn danger";
    remove.textContent = t("provider.delete");
    remove.addEventListener("click", () => {
      void confirmDialog({
        title: t("provider.delete"),
        body: t("provider.deleteConfirm", { name: provider.name }),
        confirm: t("provider.delete"),
        danger: true,
      }).then((yes) => {
        if (yes) post({ op: "delete-provider", id: provider.id });
      });
    });
    actions.appendChild(remove);
    row.appendChild(actions);
    els.providerList.appendChild(row);
  }
  // "Add provider" is the section's toolbar action now; the dashed row at the
  // end of the list would be a second way to do the same thing.
  reanchorRowMenu();
}

/** "openai-chat-completions" -> "OpenAI Chat Completions". */
function formatLabel(id) {
  const known = {
    "openai-chat-completions": "OpenAI Chat Completions",
    "openai-responses": "OpenAI Responses",
    "anthropic-messages": "Anthropic Messages",
    "google-generative-ai": "Google Generative AI",
    "google-interactions": "Google Interactions",
  };
  return known[id] || id;
}

let editingProvider = null;

function openProviderForm(provider) {
  editingProvider = provider;
  // A new form instance invalidates any fetch still in flight for the previous
  // one (see `fetchProviderModels`).
  state.providerFormToken += 1;
  state.fetchModelsToken = 0;
  state.fetchModelsRequest = 0;
  state.fetchModelsPending = 0;
  // The form is a secondary page in the content column: it replaces the section
  // on screen while the icon rail keeps its `providers` selection, so the way
  // back is visible (the rail's item stays lit, and the header has a back arrow).
  for (const section of SETTINGS_SECTIONS) {
    const pane = section.pane();
    if (pane) pane.hidden = true;
  }
  state.settingsSection = "providers";
  // The title names the mode; `data-i18n` keeps it in the current language if
  // the panel switches locale while the form stays open (the sub-page heading is
  // an `[data-i18n]` node, so `applyTranslations` refills it).
  els.providerEditTitle.dataset.i18n = provider ? "provider.editTitle" : "provider.addTitle";
  applyTranslations(els.providerEdit);
  els.providerEdit.hidden = false;
  els.providerName.value = provider?.name || "";
  els.providerUrl.value = provider?.baseUrl || "";
  els.providerKey.value = "";
  state.keyDirty = false;
  els.providerKey.type = "password";
  els.providerKeyToggle.textContent = t("provider.show");
  els.providerKeyHint.hidden = !provider?.hasKey;
  clearProviderFetchError();
  if (state.fetchModelsTimer) {
    clearTimeout(state.fetchModelsTimer);
    state.fetchModelsTimer = 0;
  }
  state.fetchingModels = null;
  els.providerFetch.disabled = false;
  els.providerFetch.textContent = t("provider.fetchModels");
  // A saved key is loaded into the (password) field so Show/Hide has
  // something to reveal, and saving without touching it keeps it.
  state.revealAfterLoad = false;
  if (provider?.hasKey) post({ op: "provider-key", id: provider.id });
  // The API format selector, in a stable order. The form's picker is the same
  // dropdown the composer uses, so the provider page reads like the rest of
  // the panel rather than like a native form.
  els.providerFormatPicker.setOptions(
    API_FORMATS.map((format) => ({ value: format, text: formatLabel(format) })),
    provider?.apiFormat || API_FORMATS[0],
  );
  // Model rows are edited in place; the form keeps its own copy until Save.
  state.editingModels = (provider?.models || []).map((model) => ({
    name: model.name,
    contextWindow: model.contextWindow ?? null,
    maxOutput: model.maxOutput ?? null,
    thinking: [...(model.thinking || [])],
    images: model.images !== false,
    enabled: model.enabled !== false,
  }));
  els.providerExtraFormats.replaceChildren();
  // The toggles were just cleared, so the saved extras are the starting point.
  renderExtraFormatToggles(provider, { reseed: true });
  renderModelRows();
  els.providerName.focus();
}

/** The other API dialects this endpoint also serves. A gateway often speaks
 * several at once; without this an agent that only parses one of them (Claude
 * Code: Anthropic Messages) is never offered the provider at all. The primary
 * format is shown as a plain label here — it is chosen above. */
function renderExtraFormatToggles(provider, { reseed = false } = {}) {
  const primary = els.providerFormatPicker.value;
  // `reseed` reads the provider's saved extras (opening the form); otherwise the
  // boxes already on screen win, including the ones the user just unticked.
  // The old code only re-added checked boxes, so every unticked dialect came
  // back ticked as soon as the primary format changed.
  const chosen = new Set(reseed ? provider?.extraFormats || [] : []);
  if (!reseed) {
    for (const box of els.providerExtraFormats.querySelectorAll("input")) {
      if (box.checked) chosen.add(box.value);
      else chosen.delete(box.value);
    }
  }
  chosen.delete(primary);
  els.providerExtraFormats.innerHTML = "";
  for (const format of API_FORMATS) {
    const toggle = document.createElement("label");
    toggle.className = `format-toggle${format === primary ? " primary" : ""}`;
    const box = document.createElement("input");
    box.type = "checkbox";
    box.value = format;
    box.checked = format === primary || chosen.has(format);
    // The primary format is always served; it is not removable here.
    box.disabled = format === primary;
    // Changing a box re-derives the set straight away, so toggling the primary
    // later cannot resurrect a dialect the user had cleared.
    box.addEventListener("change", () => {
      if (box.checked) chosen.add(format);
      else chosen.delete(format);
    });
    const text = document.createElement("span");
    text.textContent = formatLabel(format);
    toggle.append(box, text);
    els.providerExtraFormats.appendChild(toggle);
  }
}

/** The extra dialects the toggles mark, minus the primary one. */
function extraFormatsFromForm() {
  const primary = els.providerFormatPicker.value;
  return [...els.providerExtraFormats.querySelectorAll("input:checked")]
    .map((box) => box.value)
    .filter((format) => format !== primary);
}

function closeProviderForm({ restore = false } = {}) {
  const wasOpen = !els.providerEdit.hidden;
  editingProvider = null;
  state.editingModels = [];
  els.providerEdit.hidden = true;
  // Leaving the form invalidates its in-flight fetch: the reply must not land
  // in whatever form is opened next.
  state.providerFormToken += 1;
  state.fetchModelsToken = 0;
  state.fetchModelsRequest = 0;
  state.fetchModelsPending = 0;
  if (state.fetchModelsTimer) {
    clearTimeout(state.fetchModelsTimer);
    state.fetchModelsTimer = 0;
  }
  state.fetchingModels = null;
  els.providerFetch.disabled = false;
  els.providerFetch.textContent = t("provider.fetchModels");
  clearProviderFetchError();
  // The API-format picker's popover lives on `body`; it must not outlive the
  // page it was opened from.
  if (typeof els.providerFormatPicker.close === "function") els.providerFormatPicker.close();
  // The back button returns to the list it came from; a section switch has
  // already chosen what to show and must not be overridden here.
  if (restore && wasOpen && state.settingsOpen) switchSettingsTab(state.settingsSection || "providers");
}

function clearProviderFetchError() {
  if (!els.providerFetchError) return;
  els.providerFetchError.hidden = true;
  els.providerFetchError.textContent = "";
}

function showProviderFetchError(text) {
  if (!els.providerFetchError) {
    toast("error", text);
    return;
  }
  els.providerFetchError.hidden = false;
  els.providerFetchError.textContent = text;
}

/** Draws the editable model rows: name, context, output, image input,
 * thinking, enabled, delete, and a drag handle for ordering.
 *
 * Rows are keyed and patched, never rebuilt: the table used to be replaced on
 * every thinking-chip click, every enable toggle and every add/remove, which
 * threw away the caret in whichever field the user was typing in and re-ran
 * eight listeners per row. Now a row keeps its DOM for as long as its model is
 * in the list, and a chip click only repaints that row's chips. */
function renderModelRows() {
  const rows = state.editingModels;
  for (const row of rows) if (!row.uid) row.uid = `model-${++modelRowSeq}`;
  const list = els.providerModels;
  els.providerModelsEmpty.hidden = rows.length > 0;
  const enabled = rows.filter((row) => row.enabled).length;
  els.providerModelsCount.textContent = rows.length
    ? t("provider.modelSummary", { total: rows.length, enabled })
    : "";
  patchList(list, rows, {
    key: (row) => row.uid,
    signature: (row) => `${row.enabled}|${row.thinking.join(",")}`,
    create: buildModelRow,
    update: refreshModelRow,
  });
}

/** One editable model row. Built once per model; its listeners mutate the row
 * object in place, so nothing has to be rebuilt when a value changes. */
function buildModelRow(row) {
  const item = document.createElement("div");
  item.className = `model-row${row.enabled ? "" : " off"}`;
  item.setAttribute("role", "listitem");
  item.dataset.uid = row.uid || "";

  const handle = document.createElement("span");
  handle.className = "model-drag";
  handle.textContent = "⋮⋮";
  handle.title = t("provider.drag");
  item.appendChild(handle);

  const fields = document.createElement("div");
  fields.className = "model-fields";

  const fieldsLine = document.createElement("div");
  fieldsLine.className = "model-fields-line";

  const nameField = document.createElement("input");
  nameField.className = "form-input model-name";
  nameField.value = row.name;
  nameField.placeholder = t("provider.modelName");
  nameField.spellcheck = false;
  nameField.addEventListener("input", () => {
    row.name = nameField.value;
  });
  fieldsLine.appendChild(nameField);

  // Context and output are typed in K/M units (128K, 1M): the token count is
  // what matters, and a trailing unit keeps the field short. A bare number
  // is read as tokens, so a pasted "131072" still works.
  const ctxField = document.createElement("input");
  ctxField.className = "form-input model-num";
  ctxField.type = "text";
  ctxField.inputMode = "decimal";
  ctxField.value = row.contextWindow ? formatTokens(row.contextWindow) : "";
  ctxField.placeholder = t("provider.contextPlaceholder");
  ctxField.setAttribute("aria-label", t("provider.maxContext"));
  ctxField.addEventListener("input", () => {
    row.contextWindow = parseTokens(ctxField.value);
  });
  fieldsLine.appendChild(ctxField);

  const outField = document.createElement("input");
  outField.className = "form-input model-num";
  outField.type = "text";
  outField.inputMode = "decimal";
  outField.value = row.maxOutput ? formatTokens(row.maxOutput) : "";
  outField.placeholder = t("provider.outputPlaceholder");
  outField.setAttribute("aria-label", t("provider.maxOutput"));
  outField.addEventListener("input", () => {
    row.maxOutput = parseTokens(outField.value);
  });
  fieldsLine.appendChild(outField);
  fields.appendChild(fieldsLine);

  // The image toggle and thinking levels share a second line: image support
  // sits to the left of the thinking chips so a narrow tool window keeps every
  // control visible instead of scrolling sideways.
  const optionsLine = document.createElement("div");
  optionsLine.className = "model-options-line";

  const imagesLabel = document.createElement("label");
  imagesLabel.className = "model-images";
  imagesLabel.title = t("provider.modelImagesHint");
  const imagesBox = document.createElement("input");
  imagesBox.type = "checkbox";
  imagesBox.checked = row.images !== false;
  imagesBox.addEventListener("change", () => {
    row.images = imagesBox.checked;
  });
  const imagesText = document.createElement("span");
  imagesText.textContent = t("provider.modelImages");
  imagesLabel.append(imagesBox, imagesText);
  optionsLine.appendChild(imagesLabel);

  const thinkingWrap = document.createElement("div");
  thinkingWrap.className = "model-thinking";
  const chips = new Map();
  for (const level of THINKING_LEVELS) {
    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = `thinking-chip${row.thinking.includes(level) ? " on" : ""}`;
    toggle.textContent = t(`thinking.${level}`);
    toggle.setAttribute("aria-pressed", String(row.thinking.includes(level)));
    toggle.addEventListener("click", () => {
      if (row.thinking.includes(level)) row.thinking = row.thinking.filter((entry) => entry !== level);
      else row.thinking = THINKING_LEVELS.filter((entry) => entry === level || row.thinking.includes(entry));
      refreshModelRow(item, row);
    });
    chips.set(level, toggle);
    thinkingWrap.appendChild(toggle);
  }
  const thinkingLine = document.createElement("div");
  thinkingLine.className = "model-thinking-line";
  thinkingLine.dataset.label = t("provider.thinkingLabel");
  thinkingLine.appendChild(thinkingWrap);
  optionsLine.appendChild(thinkingLine);
  fields.appendChild(optionsLine);
  item.appendChild(fields);

  const enabledLabel = document.createElement("label");
  enabledLabel.className = "model-enabled";
  enabledLabel.title = t("provider.enableModel");
  const enabledBox = document.createElement("input");
  enabledBox.type = "checkbox";
  enabledBox.checked = row.enabled;
  enabledBox.setAttribute("aria-label", t("provider.enableModel"));
  enabledBox.addEventListener("change", () => {
    row.enabled = enabledBox.checked;
    item.classList.toggle("off", !row.enabled);
  });
  enabledLabel.appendChild(enabledBox);

  const remove = document.createElement("button");
  remove.type = "button";
  remove.className = "icon-btn small model-remove";
  remove.setAttribute("aria-label", t("provider.removeModel"));
  remove.innerHTML = ICONS.cross;
  remove.addEventListener("click", () => {
    const index = state.editingModels.indexOf(row);
    if (index >= 0) state.editingModels.splice(index, 1);
    renderModelRows();
  });

  const actions = document.createElement("div");
  actions.className = "model-actions";
  actions.append(enabledLabel, remove);
  item.appendChild(actions);

  // Reorder by dragging the handle. Pointer events keep the gesture reliable
  // inside the web view (native HTML5 drag-and-drop was unreliable there).
  // The row itself stays in the list as an empty slot: as the lifted card
  // crosses another slot's centre the slot swaps places, and the rows in
  // between glide over with a FLIP transition so the landing spot opens up
  // before the drop.
  handle.addEventListener("pointerdown", (event) => {
    if (event.pointerType === "mouse" && event.button !== 0) return;
    event.preventDefault();
    const pointerId = event.pointerId;
    const startY = event.clientY;
    let dragging = false;
    let captured = false;
    let finished = false;
    let ghost = null;
    let grabX = 0;
    let grabY = 0;
    let cardHeight = 0;
    const list = els.providerModels;
    const rowsInDom = () => [...list.querySelectorAll(".model-row")];
    const clearRowMotion = (nodes) => {
      for (const node of nodes) {
        node.style.transition = "";
        node.style.transform = "";
        node.style.willChange = "";
      }
    };
    const liftCard = (startEvent) => {
      const rect = item.getBoundingClientRect();
      cardHeight = rect.height;
      grabX = startEvent.clientX - rect.left;
      grabY = startEvent.clientY - rect.top;
      ghost = item.cloneNode(true);
      ghost.classList.remove("dragging");
      ghost.classList.add("model-row-ghost");
      for (const control of ghost.querySelectorAll("input, button, select, textarea")) {
        control.tabIndex = -1;
      }
      const liveInputs = item.querySelectorAll("input");
      const ghostInputs = ghost.querySelectorAll("input");
      for (let i = 0; i < liveInputs.length; i += 1) {
        if (!ghostInputs[i]) break;
        ghostInputs[i].value = liveInputs[i].value;
        ghostInputs[i].checked = liveInputs[i].checked;
      }
      ghost.style.width = `${rect.width}px`;
      ghost.style.height = `${rect.height}px`;
      ghost.style.transform = `translate3d(${rect.left}px, ${rect.top}px, 0)`;
      document.body.appendChild(ghost);
      document.body.classList.add("model-drag-active");
      item.classList.add("dragging");
    };
    const moveGhost = (moveEvent) => {
      if (!ghost) return;
      const x = moveEvent.clientX - grabX;
      const y = moveEvent.clientY - grabY;
      ghost.style.transform = `translate3d(${x}px, ${y}px, 0)`;
    };
    const moveSlot = (centerY) => {
      const nodes = rowsInDom();
      if (nodes.length < 2) return;
      const style = getComputedStyle(list);
      const gap = parseFloat(style.rowGap || style.gap) || 0;
      let top = list.getBoundingClientRect().top +
        (parseFloat(style.borderTopWidth) || 0) + (parseFloat(style.paddingTop) || 0);
      let nearest = 0;
      let best = Infinity;
      for (let i = 0; i < nodes.length; i += 1) {
        const height = nodes[i].getBoundingClientRect().height;
        const distance = Math.abs(centerY - (top + height / 2));
        if (distance < best) {
          best = distance;
          nearest = i;
        }
        top += height + gap;
      }
      const current = nodes.indexOf(item);
      if (current < 0 || nearest === current) return;

      // Record where each row is right now (including any glide still in
      // flight), then settle inline transforms so the new layout can be
      // measured cleanly.
      const beforeTop = new Map();
      for (const node of nodes) beforeTop.set(node, node.getBoundingClientRect().top);
      clearRowMotion(nodes);

      const others = nodes.filter((node) => node !== item);
      const reference = others[nearest] || null;
      if (reference) list.insertBefore(item, reference);
      else list.appendChild(item);

      // Invert the layout jump: pin every row where it just was, then release
      // the transform so the rows between old and new slot slide over.
      for (const node of nodes) {
        if (node === item) continue;
        const delta = beforeTop.get(node) - node.getBoundingClientRect().top;
        if (Math.abs(delta) < 0.5) continue;
        node.style.transition = "none";
        node.style.transform = `translateY(${delta}px)`;
      }
      void list.offsetHeight;
      for (const node of nodes) {
        if (node === item || !node.style.transform) continue;
        node.style.willChange = "transform";
        node.style.transition = "transform 180ms cubic-bezier(0.2, 0.8, 0.2, 1)";
        node.style.transform = "";
      }
    };
    const move = (moveEvent) => {
      if (moveEvent.pointerId !== pointerId) return;
      if (!dragging) {
        if (Math.abs(moveEvent.clientY - startY) < 4) return;
        dragging = true;
        liftCard(moveEvent);
        if (!captured) {
          try {
            handle.setPointerCapture(pointerId);
            captured = true;
          } catch {
            // Window listeners below still receive the gesture inside the window.
          }
        }
      }
      moveEvent.preventDefault();
      moveGhost(moveEvent);
      // Aim the slot with the card's own centre, so a grab near the handle's
      // top edge still lands where the card visually sits.
      moveSlot(moveEvent.clientY - grabY + cardHeight / 2);
    };
    const cleanup = (commit) => {
      if (finished) return;
      finished = true;
      window.removeEventListener("pointermove", move, true);
      window.removeEventListener("pointerup", onPointerUp, true);
      window.removeEventListener("pointercancel", onPointerCancel, true);
      window.removeEventListener("blur", onBlur, true);
      handle.removeEventListener("lostpointercapture", onLostCapture);
      if (captured) {
        captured = false;
        try {
          handle.releasePointerCapture(pointerId);
        } catch {
          // Already released.
        }
      }
      if (ghost) {
        ghost.remove();
        ghost = null;
      }
      document.body.classList.remove("model-drag-active");
      if (!dragging) return;
      const nodes = rowsInDom();
      clearRowMotion(nodes);
      item.classList.remove("dragging");
      if (!commit) {
        renderModelRows();
        return;
      }
      const order = nodes.map((node) => node.dataset.uid || "");
      const byUid = new Map(state.editingModels.map((row) => [row.uid, row]));
      const next = [];
      for (const uid of order) {
        const movedRow = byUid.get(uid);
        if (!movedRow) continue;
        byUid.delete(uid);
        next.push(movedRow);
      }
      for (const remaining of state.editingModels) {
        if (byUid.has(remaining.uid)) next.push(remaining);
      }
      state.editingModels = next;
      renderModelRows();
    };
    const onPointerUp = (upEvent) => {
      if (upEvent.pointerId === pointerId) cleanup(true);
    };
    const onPointerCancel = (cancelEvent) => {
      if (cancelEvent.pointerId === pointerId) cleanup(false);
    };
    const onBlur = () => cleanup(false);
    const onLostCapture = (lostEvent) => {
      if (lostEvent.pointerId === pointerId) cleanup(false);
    };
    // Capture immediately so pointerup/pointermove still reach us when the
    // pointer leaves the window (a missed pointerup used to leave the ghost
    // card and a hidden row behind).
    try {
      handle.setPointerCapture(pointerId);
      captured = true;
    } catch {
      // Window listeners still cover gestures inside the window.
    }
    window.addEventListener("pointermove", move, true);
    window.addEventListener("pointerup", onPointerUp, true);
    window.addEventListener("pointercancel", onPointerCancel, true);
    window.addEventListener("blur", onBlur, true);
    handle.addEventListener("lostpointercapture", onLostCapture);
  });

  // What `refreshModelRow` needs to repaint without rebuilding inputs.
  item._modelChips = chips;
  item._modelImages = imagesBox;
  return item;
}

/** Repaints a row's derived state (its dimmed class, its thinking chips) in
 * place. Inputs, listeners and the caret are untouched. */
function refreshModelRow(item, row) {
  item.classList.toggle("off", !row.enabled);
  if (item._modelImages) item._modelImages.checked = row.images !== false;
  const chips = item._modelChips;
  if (!chips) return;
  for (const [level, chip] of chips) {
    const on = row.thinking.includes(level);
    chip.classList.toggle("on", on);
    chip.setAttribute("aria-pressed", String(on));
  }
}

/** Adds an empty model row at the top of the list, or brings back one the API
 * listed but the user removed, so a fetch result is never lost to a click. */
function addModelRow(name = "") {
  state.editingModels.unshift({
    uid: `model-${++modelRowSeq}`,
    name,
    contextWindow: 1048576,
    maxOutput: 131072,
    thinking: [],
    images: true,
    enabled: true,
  });
  renderModelRows();
  const inputs = els.providerModels.querySelectorAll(".model-name");
  inputs[0]?.focus();
}

/** Counter for model-row identities, so a row keeps its DOM while the list is
 * reordered or a neighbour is removed. */
let modelRowSeq = 0;

function saveProvider() {
  const models = state.editingModels
    .map((model) => ({
      name: model.name.trim(),
      contextWindow: model.contextWindow,
      maxOutput: model.maxOutput,
      thinking: model.thinking,
      images: model.images !== false,
      enabled: model.enabled,
    }))
    .filter((model) => model.name);
  // `apiKey` is only sent when it changed: an edit that leaves the field
  // untouched must not blank the stored key. A field holding the revealed
  // old key therefore sends the same key back — harmless — while erasing it
  // sends an empty string, which clears the key on purpose.
  post({
    op: "save-provider",
    id: editingProvider?.id || "",
    name: els.providerName.value.trim(),
    baseUrl: els.providerUrl.value.trim(),
    apiFormat: els.providerFormatPicker.value,
    extraFormats: extraFormatsFromForm(),
    // Only an edited field replaces the stored key; an untouched form sends
    // null, which the plugin reads as "keep the saved key".
    apiKey: state.keyDirty ? els.providerKey.value : null,
    models,
  });
  // Saving lands back on the list, with the saved row in it.
  closeProviderForm({ restore: true });
}

/** Asks the backend to list the provider's models over its API format. The
 * request runs on the plugin's timer, so the page stays responsive; a timeout
 * here only guards against a lost answer. */
function fetchProviderModels() {
  if (state.fetchingModels) return;
  state.fetchingModels = "form";
  clearProviderFetchError();
  els.providerFetch.disabled = true;
  els.providerFetch.textContent = t("provider.fetching");
  if (state.fetchModelsTimer) clearTimeout(state.fetchModelsTimer);
  // The form this request belongs to. A reply is accepted only while the token
  // still matches, so closing the form or opening another provider drops it.
  const token = state.providerFormToken;
  state.fetchModelsToken = token;
  const requestId = `${token}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  state.fetchModelsRequest = requestId;
  state.fetchModelsPending = 0;
  state.fetchModelsTimer = setTimeout(() => {
    if (!state.fetchingModels || state.providerFormToken !== token) return;
    state.fetchingModels = null;
    state.fetchModelsRequest = 0;
    els.providerFetch.disabled = false;
    els.providerFetch.textContent = t("provider.fetchModels");
    showProviderFetchError(t("provider.fetchTimeout"));
  }, 40000);
  post({
    op: "fetch-models",
    id: editingProvider?.id || "",
    requestId,
    baseUrl: els.providerUrl.value.trim(),
    apiFormat: els.providerFormatPicker.value,
    apiKey: els.providerKey.value,
  });
}

/** Merges a fetched list into the rows being edited: new names are appended
 * and known names keep the user's own settings. */
function mergeFetchedModels(fetched) {
  for (const model of fetched) {
    const existing = state.editingModels.find((row) => row.name === model.name);
    if (existing) {
      if (existing.contextWindow == null) existing.contextWindow = model.contextWindow ?? null;
      if (existing.maxOutput == null) existing.maxOutput = model.maxOutput ?? null;
      if (!existing.thinking.length) existing.thinking = [...(model.thinking || [])];
      if (existing.images === undefined) existing.images = model.images !== false;
    } else {
      state.editingModels.push({
        name: model.name,
        contextWindow: model.contextWindow ?? null,
        maxOutput: model.maxOutput ?? null,
        thinking: [...(model.thinking || [])],
        images: model.images !== false,
        enabled: model.enabled !== false,
      });
    }
  }
  renderModelRows();
}

/** The built-in API formats, in display order. */
const API_FORMATS = [
  "openai-chat-completions",
  "openai-responses",
  "anthropic-messages",
  "google-generative-ai",
  "google-interactions",
];

/** The thinking levels the panel understands, in display order. Used only when
 * an agent names no levels of its own. */
const THINKING_LEVELS = ["disabled", "minimal", "low", "medium", "high", "xhigh", "max"];

/** A context/output limit in the binary K/M units the editor round-trips:
 * 131072 → "128K", 1048576 → "1M". `parseTokens` reads the same units back, so
 * an untouched field saves the exact number it was given. */
function formatTokens(count) {
  if (!count) return "";
  if (count >= 1_000_000) {
    const m = count / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  const k = count / 1024;
  return `${Number.isInteger(k) ? k : k.toFixed(1)}K`;
}

/** A K/M string ("128K", "1.5M", "200000") as a token count, or null. */
function parseTokens(text) {
  const raw = String(text ?? "").trim().replace(/,/g, "");
  if (!raw) return null;
  const match = /^(\d+(?:\.\d+)?)\s*([km]?)$/i.exec(raw);
  if (!match) return null;
  const value = Number(match[1]);
  if (!Number.isFinite(value) || value <= 0) return null;
  const unit = match[2].toLowerCase();
  const scale = unit === "m" ? 1_000_000 : unit === "k" ? 1024 : 1;
  return Math.round(value * scale);
}

/** The sentinel option value that opens the "custom model" prompt; no model id
 * uses a leading double underscore, so it never collides with a real one. */
const MODEL_CUSTOM_VALUE = "__custom__";

/** The settings page's sections. Each entry names the sidebar row, the pane it
 * shows and the render function that fills it. Adding a section is one entry
 * here plus its markup — the old page hard-coded two tabs across the markup,
 * the `els` map, this switch and both open paths. */
const SETTINGS_SECTIONS = [
  { id: "agents", nav: () => els.navAgents, pane: () => els.paneAgents, render: () => renderAgentList(true) },
  { id: "providers", nav: () => els.navProviders, pane: () => els.paneProviders, render: () => renderProviders() },
  { id: "general", nav: () => els.navGeneral, pane: () => els.paneGeneral, render: () => renderGeneral() },
  { id: "commit", nav: () => els.navCommit, pane: () => els.paneCommit, render: () => renderCommitSettings() },
  { id: "config", nav: () => els.navConfig, pane: () => els.paneConfig, render: () => renderConfigTransfer() },
  { id: "about", nav: () => els.navAbout, pane: () => els.paneAbout, render: () => renderAbout() },
];

function switchSettingsTab(which) {
  // The provider form is a secondary page inside the content column, so picking
  // any rail section dismisses it (its draft is not kept — the back button is
  // the way to leave deliberately, and a section click means the reader moved
  // on). `closeProviderForm` also invalidates any model fetch in flight.
  if (!els.providerEdit.hidden) closeProviderForm();
  for (const section of SETTINGS_SECTIONS) {
    const active = section.id === which;
    const nav = section.nav();
    const pane = section.pane();
    if (nav) {
      nav.classList.toggle("active", active);
      nav.setAttribute("aria-selected", String(active));
      // A roving tabindex: the rail is a tablist, so Tab enters it once and the
      // arrow keys walk it — the usual pattern, and it keeps the rail out of the
      // Tab order between the page header and the content.
      nav.tabIndex = active ? 0 : -1;
    }
    if (pane) pane.hidden = !active;
  }
  state.settingsSection = which;
  // Only the chosen section is rendered: opening settings must not build the
  // provider list (and its form machinery) just because the page is open.
  const chosen = SETTINGS_SECTIONS.find((section) => section.id === which);
  chosen?.render();
}

/** Arrow-key navigation for the rail (a tablist with one tab stop). */
function stepSettingsSection(delta) {
  const index = SETTINGS_SECTIONS.findIndex((section) => section.id === state.settingsSection);
  const next = (index + delta + SETTINGS_SECTIONS.length) % SETTINGS_SECTIONS.length;
  const section = SETTINGS_SECTIONS[next];
  switchSettingsTab(section.id);
  section.nav()?.focus();
}

/** A labelled checkbox in the settings row shell, for a boolean preference. */
function settingsToggleRow(title, body, checked, onChange) {
  const item = document.createElement("div");
  item.className = "setting-row toggle-row";
  const main = document.createElement("div");
  main.className = "setting-row-main";
  const titleRow = document.createElement("div");
  titleRow.className = "setting-row-title";
  const name = document.createElement("span");
  name.className = "setting-row-name";
  name.textContent = title;
  titleRow.appendChild(name);
  main.appendChild(titleRow);
  if (body) {
    const note = document.createElement("div");
    note.className = "setting-row-note";
    note.textContent = body;
    main.appendChild(note);
  }
  const actions = document.createElement("div");
  actions.className = "setting-row-actions";
  const label = document.createElement("label");
  label.className = "setting-toggle";
  const box = document.createElement("input");
  box.type = "checkbox";
  box.setAttribute("role", "switch");
  box.setAttribute("aria-checked", String(Boolean(checked)));
  box.checked = Boolean(checked);
  box.addEventListener("change", () => {
    box.setAttribute("aria-checked", String(box.checked));
    onChange(box.checked);
  });
  label.appendChild(box);
  actions.appendChild(label);
  item.append(main, actions);
  return item;
}

/** A two-column preference row: label and description on the left, the
 * selector (a dropdown handle or an element) at the right. */
function settingsPreferenceRow(title, body, control) {
  const item = document.createElement("div");
  item.className = "setting-row preference-row";
  const main = document.createElement("div");
  main.className = "setting-row-main";
  const titleRow = document.createElement("div");
  titleRow.className = "setting-row-title";
  const name = document.createElement("span");
  name.className = "setting-row-name";
  name.textContent = title;
  titleRow.appendChild(name);
  main.appendChild(titleRow);
  if (body) {
    const note = document.createElement("div");
    note.className = "setting-row-note";
    note.textContent = body;
    main.appendChild(note);
  }
  const actions = document.createElement("div");
  actions.className = "setting-row-actions";
  actions.appendChild(control?.el || control);
  item.append(main, actions);
  return item;
}

/** A settings row whose action is a button rather than a selector. */
function settingsActionRow(title, body, buttonLabel, onClick) {
  const item = document.createElement("div");
  item.className = "setting-row";
  const main = document.createElement("div");
  main.className = "setting-row-main";
  const titleRow = document.createElement("div");
  titleRow.className = "setting-row-title";
  const name = document.createElement("span");
  name.className = "setting-row-name";
  name.textContent = title;
  titleRow.appendChild(name);
  main.appendChild(titleRow);
  if (body) {
    const note = document.createElement("div");
    note.className = "setting-row-note";
    note.textContent = body;
    main.appendChild(note);
  }
  const actions = document.createElement("div");
  actions.className = "setting-row-actions";
  const button = document.createElement("button");
  button.className = "mini-btn";
  button.type = "button";
  button.textContent = buttonLabel;
  button.addEventListener("click", onClick);
  actions.appendChild(button);
  item.append(main, actions);
  return item;
}

/** Settings › General: the session preferences (default permission mode and
 * work-details rendering level), the panel-wide notification toggle and the
 * entry to OpenIDEA's plugin permissions page. */
function renderGeneral() {
  if (!els.generalList || !els.generalPermissionPicker || !els.generalWorkDetailsPicker) return;
  els.generalList.replaceChildren();
  const groupHead = (key) => {
    const head = document.createElement("div");
    head.className = "setting-group-head";
    head.textContent = t(key);
    return head;
  };
  els.generalList.appendChild(groupHead("settings.groupSessionPreferences"));
  els.generalPermissionPicker.setOptions(
    PERMISSION_MODES.map((id) => ({
      value: id,
      text: t(`permission.${id}`),
      hint: t(`permission.${id}.hint`),
    })),
    state.defaultPermission,
  );
  els.generalList.appendChild(settingsPreferenceRow(
    t("settings.defaultPermission"),
    t("settings.defaultPermissionDesc"),
    els.generalPermissionPicker,
  ));
  els.generalWorkDetailsPicker.setOptions(
    [
      { value: "standard", text: t("settings.workDetailsStandard") },
      { value: "detailed", text: t("settings.workDetailsDetailed") },
    ],
    state.workDetails,
  );
  els.generalList.appendChild(settingsPreferenceRow(
    t("settings.workDetails"),
    t("settings.workDetailsDesc"),
    els.generalWorkDetailsPicker,
  ));
  els.generalList.appendChild(groupHead("settings.groupNotifications"));
  els.generalList.appendChild(settingsToggleRow(
    t("about.notifications"),
    t("about.notificationsText"),
    state.notifyOnFinish,
    (checked) => {
      state.notifyOnFinish = checked;
      post({ op: "set-notify", enabled: checked });
    },
  ));
  els.generalList.appendChild(groupHead("settings.groupPermissions"));
  els.generalList.appendChild(settingsActionRow(
    t("agent.permissions"),
    t("settings.permissionsDesc"),
    t("agent.openPermissions"),
    () => post({ op: "permissions" }),
  ));
}

/** Repaints every transcript after the work-details level changes: the policy
 * changes which groups start open and whether reasoning previews show. Hidden
 * tabs defer their repaint until they are shown. */
function applyWorkDetails() {
  for (const pane of panes) {
    if (!pane.messages?.length) continue;
    if (pane === shownPane) {
      renderMessages(true, pane);
    } else {
      pane.renderQueued = true;
      pane.renderForce = true;
    }
  }
}

/** The "About" section: what the plugin is, which commands and shortcut it
 * adds, and why an agent can need re-approval. */
function renderAbout() {
  if (!els.aboutList) return;
  els.aboutList.replaceChildren();
  const row = (title, body) => {
    const item = document.createElement("div");
    item.className = "setting-row";
    const main = document.createElement("div");
    main.className = "setting-row-main";
    const titleRow = document.createElement("div");
    titleRow.className = "setting-row-title";
    const name = document.createElement("span");
    name.className = "setting-row-name";
    name.textContent = title;
    titleRow.appendChild(name);
    main.appendChild(titleRow);
    if (body) {
      const note = document.createElement("div");
      note.className = "setting-row-note";
      note.textContent = body;
      main.appendChild(note);
    }
    item.appendChild(main);
    return item;
  };
  els.aboutList.appendChild(row(t("about.title"), t("about.description")));
  els.aboutList.appendChild(row(t("about.commands"), t("about.commandsText")));
  els.aboutList.appendChild(row(t("about.shortcut"), t("about.shortcutText")));
  els.aboutList.appendChild(row(t("about.approval"), t("about.approvalText")));
}

/** Settings › Commit: the agent/provider/model and extra instructions used by
 * Generate Commit Message in the Commit tool window's toolbar. */
function renderCommitSettings() {
  if (!els.commitAgentPicker) return;
  const config = state.commitConfig;
  const agentOptions = [
    { value: "", text: t("commit.followCurrentAgent") },
    ...orderedAgents().map((agent) => ({ value: agent.id, text: agent.label })),
  ];
  els.commitAgentPicker.setOptions(agentOptions, config.agent || "");

  const effectiveAgent = els.commitAgentPicker.value || state.agent || "";
  const providerOptions = [
    { value: "", text: t("commit.followAgentConfig") },
    ...providersFor(effectiveAgent).map((provider) => ({ value: provider.id, text: provider.name })),
  ];
  els.commitProviderPicker.setOptions(providerOptions, config.provider || "");

  const selectedProvider = els.commitProviderPicker.value
    ? state.providerList.find((provider) => provider.id === els.commitProviderPicker.value)
    : null;
  const modelNames = selectedProvider
    ? (selectedProvider.models || []).filter((model) => model.enabled !== false).map((model) => model.name)
    : [
        ...(agentInfo(effectiveAgent)?.models || []),
        ...(state.models[effectiveAgent] ? [state.models[effectiveAgent]] : []),
      ];
  const seenModels = new Set();
  const modelOptions = [{ value: "", text: t("commit.followAgentModel") }];
  for (const name of modelNames) {
    if (!name || seenModels.has(name)) continue;
    seenModels.add(name);
    modelOptions.push({ value: name, text: name });
  }
  if (config.model && !seenModels.has(config.model)) {
    modelOptions.push({ value: config.model, text: config.model });
  }
  els.commitModelPicker.setOptions(modelOptions, config.model || "");
  els.commitPrompt.value = config.prompt || "";
}

function saveCommitSettings() {
  post({
    op: "set-commit-config",
    agent: els.commitAgentPicker.value || "",
    provider: els.commitProviderPicker.value || "",
    model: els.commitModelPicker.value || "",
    prompt: els.commitPrompt.value || "",
  });
}

/** Settings › Import & Export: moves the global configuration — every API
 * provider with its models and saved keys, the commit-message settings and
 * the General settings — between installations. Export copies the JSON to the
 * clipboard and shows it; import takes pasted JSON or a chosen file and lets
 * the plugin validate and replace those configurations. */
function renderConfigTransfer() {
  if (!els.configSummary) return;
  const providers = state.providerList || [];
  const models = providers.reduce((total, provider) => total + (provider.models || []).length, 0);
  els.configSummary.textContent = t("config.summary", { providers: providers.length, models });
}

function exportConfig() {
  post({ op: "export-config" });
}

async function saveExportedConfig(text) {
  const saveFile = window.openidea?.saveFile;
  if (typeof saveFile !== "function") {
    toast("error", t("config.exportSaveUnsupported"));
    return false;
  }
  try {
    const path = await saveFile({
      name: "agent-gui-config.json",
      data: text,
      filters: [{ name: t("config.jsonFilter"), extensions: ["json"] }],
    });
    if (!path) return false;
    toast("info", t("config.exportedSaved", { path }));
    return true;
  } catch (error) {
    toast("error", t("config.exportFailed", { error: error?.message || String(error) }));
    return false;
  }
}

/** Shows the exported JSON (with Copy and Save-to-file actions) and copies it
 * right away, so the one click both saves it to the clipboard and gives it a
 * visible place to select from when the clipboard is unavailable. */
async function showExportedConfig(text) {
  let providers = 0;
  let models = 0;
  try {
    const doc = JSON.parse(text);
    providers = Array.isArray(doc.providers) ? doc.providers.length : 0;
    models = (doc.providers || []).reduce(
      (total, provider) => total + (Array.isArray(provider.models) ? provider.models.length : 0),
      0,
    );
  } catch {
    // The plugin always sends valid JSON; an empty preview is enough if not.
  }
  const copied = await writeClipboard(text);
  toast(
    copied ? "info" : "warning",
    copied
      ? t("config.exportedCopied", { providers, models })
      : t("config.exportedNotCopied"),
  );
  void codeDialog({
    title: t("config.exportedTitle"),
    body: t("config.exportedBody", { providers, models }),
    warning: t("config.exportWarning"),
    code: text,
    confirm: t("dialog.close"),
    copyLabel: t("msg.copy"),
    onCopy: writeClipboard,
    saveLabel: t("config.saveFile"),
    onSave: saveExportedConfig,
    wide: true,
  });
}

async function importConfig() {
  const text = await textDialog({
    title: t("config.importTitle"),
    body: t("config.importBody"),
    warning: t("config.importWarning"),
    placeholder: t("config.importPlaceholder"),
    confirm: t("config.importConfirm"),
    cancel: t("dialog.cancel"),
    fileLabel: t("config.chooseFile"),
    fileAccept: ".json,application/json",
    note: t("config.importNote"),
  });
  if (!text) return;
  post({ op: "import-config", data: text });
}

function timeAgo(seconds) {
  if (!seconds) return "";
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - seconds);
  const zh = getLocale() === "zh";
  if (diff < 60) return zh ? "刚刚" : "now";
  if (diff < 3600) return `${Math.floor(diff / 60)}${zh ? "分" : "m"}`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}${zh ? "时" : "h"}`;
  return `${Math.floor(diff / 86400)}${zh ? "天" : "d"}`;
}

// ---------------------------------------------------------------- streaming

function handleStream(message) {
  // A turn belongs to the tab showing its chat (or holding its message id).
  // A turn in a chat no tab is showing (one closed while its turn ran) only
  // marks that chat as working in the history list.
  const pane = paneForTurnEvent(message);
  if (!pane) {
    markRunningChat(message.chatId, message.messageId);
    return;
  }
  if (message.chatId && message.chatId !== pane.activeChatId) {
    markRunningChat(message.chatId, message.messageId);
  }
  // A stopped turn may still have one poll's output in flight; ignore it so
  // the bubble does not flip back to "Thinking…" before its `done`.
  if (message.messageId && pane.stopping === message.messageId) return;
  let target = pane.messages.find((m) => m.id === message.messageId);
  const createdTarget = !target;
  if (createdTarget) {
    target = {
      id: message.messageId,
      role: "assistant",
      text: "",
      thinking: "",
      tools: [],
      segments: [],
      changes: [],
      usage: null,
      usageIsEmpty: true,
      status: "streaming",
      error: "",
      agent: pane.agent,
      thinkingOpen: undefined,
      startedAt: Date.now(),
    };
    pane.messages.push(target);
  }
  // A stretch opened by this batch and not yet on screen is typed from nothing.
  // A restored chat's stretches carry no flag and are painted whole.
  // A retried model attempt took text back, so this batch carries the reply as
  // it stands instead of more to append. The backend built `rewrote` from the
  // message *after* applying this batch's own deltas, so adopting it and then
  // appending them would add the same characters twice — the deltas are
  // already in the text and must be skipped. The reveal is pulled back to the
  // shorter reply for the same reason: it would otherwise keep typing out
  // characters that are no longer there.
  if (message.rewrote) {
    // The reply was replaced in place, and a retried attempt can leave it the
    // same length as the abandoned one — which the render memo's length-based
    // signature cannot see. A forced repaint makes the replacement show even
    // when the character counts match.
    pane.renderForce = true;
    if (typeof message.rewrote.text === "string") target.text = message.rewrote.text;
    if (typeof message.rewrote.thinking === "string") target.thinking = message.rewrote.thinking;
    if (Array.isArray(message.rewrote.segments)) target.segments = message.rewrote.segments;
    // The abandoned attempt's streamed characters are no longer in the reply.
    resetLiveRate(pane);
  }
  for (const delta of message.rewrote ? [] : message.deltas || []) {
    noteLiveOutput(pane, delta.text);
    if (delta.kind === "thinking") {
      target.thinking += delta.text;
      appendSegment(target, "thinking", delta.text);
      if (!target.firstThinkingAt) target.firstThinkingAt = Date.now();
      if (!target.firstTokenAt) target.firstTokenAt = Date.now();
    } else {
      target.text += delta.text;
      appendSegment(target, "text", delta.text);
      // The moment the reply itself began, so the turn's reasoning time can be
      // measured once it folds away.
      if (!target.firstTextAt) target.firstTextAt = Date.now();
      if (!target.firstTokenAt) target.firstTokenAt = Date.now();
    }
  }
  // A tool call ends the current output stretch; the wait for its result
  // belongs neither to generation time nor to the token rate.
  if ((message.tools || []).length) pauseLiveRate(pane);
  for (const item of message.tools || []) {
    const index = target.tools.findIndex((tool) => tool.id === item.tool.id);
    if (index >= 0) {
      // Tool call events and results are separate messages for the same id;
      // keep the clock the call started on, and the fields the update does not
      // carry were already filled in.
      const previous = target.tools[index];
      target.tools[index] = {
        ...previous,
        ...item.tool,
        startedAt: previous.startedAt || item.tool.startedAt || Date.now(),
      };
    } else {
      target.tools.push({ ...item.tool, startedAt: item.tool.startedAt || Date.now() });
      if (Number.isFinite(item.tool.group)) appendToolSegment(target, item.tool.group);
    }
  }
  if (Array.isArray(message.changes)) {
    target.changes = message.changes;
  }
  if (Array.isArray(message.todos)) pane.todos = message.todos;
  if (Array.isArray(message.subagents)) pane.subagents = message.subagents;
  if (message.usage) {
    target.usage = normalizeUsage(message.usage);
    target.usageIsEmpty = false;
    pane.liveUsage = target.usage;
    // The backend attaches usage to a stream batch only when the provider
    // reported fresh counts (or the turn ended), so this report replaces the
    // estimate base. Anything streamed after it opens the next stretch.
    pane.liveRate = freshLiveRate();
  }
  const statusChanged = target.status !== "streaming";
  if (statusChanged) {
    target.status = "streaming";
    target.startedAt = target.startedAt || Date.now();
  }
  // Bump only for fields the message node draws. A stream event that carries
  // just usage/todos/subagents must not repaint the transcript.
  if (
    createdTarget
    || statusChanged
    || message.rewrote
    || (message.deltas || []).length > 0
    || (message.tools || []).length > 0
    || Array.isArray(message.changes)
  ) {
    target._renderRev = (target._renderRev || 0) + 1;
  }
  if (pane === shownPane) {
    scheduleRender(false, pane);
    // Paint the delta now rather than waiting for a frame/timer: the web view
    // can throttle both to a fraction of a second, which made streaming text
    // arrive in visible jumps. Rendering synchronously here lands each batch
    // as it comes.
    flushRenderNow(pane);
    // updateComposerState already refreshes usage, the status panel and the
    // tab strip; calling them again here repeated the whole pass per delta.
    // Plain text deltas do not touch any of those, so only run it when the
    // batch changed something the composer or status panel shows.
    if (
      createdTarget
      || message.usage
      || Array.isArray(message.changes)
      || Array.isArray(message.todos)
      || Array.isArray(message.subagents)
    ) {
      updateComposerState();
    }
  } else {
    // A tab behind another keeps streaming into its message objects; its DOM
    // is painted when the reader switches to it, not on every hidden batch.
    pane.renderQueued = true;
    renderChatTabs();
  }
}

function handleDone(message) {
  const pane = paneForTurnEvent(message);
  if (!pane) {
    // No tab owns the chat any more, but a tab may still be waiting on this
    // exact message. Clear that marker so the Stop button cannot stay stuck.
    let cleared = false;
    for (const tab of panes) {
      if (message.messageId && tab.runningMessageId === message.messageId) {
        tab.runningMessageId = null;
        cleared = true;
      }
      if (message.messageId && tab.stopping === message.messageId) tab.stopping = "";
    }
    clearRunningChat(message.chatId);
    scheduleSnapshotRefresh();
    if (cleared) {
      updateComposerState();
      renderChatTabs();
    }
    return;
  }
  if (message.chatId && message.chatId !== pane.activeChatId) {
    clearRunningChat(message.chatId);
    scheduleSnapshotRefresh();
  }
  const target = pane.messages.find((m) => m.id === message.messageId);
  if (!target && message.messageId && !String(message.messageId).startsWith("local-")) {
    // The finish event named a message this tab does not hold (its `accepted`
    // raced the stream, or a snapshot rewrote ids). Pull the full transcript
    // once so the finished reply replaces any placeholder left spinning.
    scheduleSnapshotRefresh(true);
  }
  if (target) {
    target.status = message.status || "done";
    // Stamp the turn's completion before the next snapshot replaces the live
    // object: the folded control reports `finishedAt - startedAt`, the whole
    // turn, not just the time until the first reply text.
    if (!target.finishedAt) target.finishedAt = Date.now();
    if (message.error) target.error = message.error;
    else if (target.status !== "error" && target.status !== "cancelled") target.error = "";
    if (message.usage) {
      target.usage = normalizeUsage(message.usage);
      target.usageIsEmpty = false;
    }
    // How long the agent spent reasoning, so the folded summary can say
    // "Thought for 12s" instead of a bare label.
    if (target.thinking && target.startedAt) {
      // Reasoning ends where the reply begins; a turn that never produced a
      // reply measured the whole turn instead.
      const end = target.firstTextAt || Date.now();
      const span = end - target.startedAt;
      if (span >= 1000) target.thinkingMs = span;
    }
    // Any tool still marked running when the turn ends will never report.
    for (const tool of target.tools || []) {
      if (tool.status === "running") tool.status = "done";
    }
  }
  if (Array.isArray(message.subagents)) {
    pane.subagents = message.subagents;
  } else {
    // Fallback for a plugin that settled its rows without sending them back:
    // the turn is over, so no row may keep spinning.
    for (const subagent of pane.subagents || []) {
      if (subagent.status === "running") {
        subagent.status = message.status === "error" ? "error" : "completed";
      }
    }
  }
  // The backend answers the finished turn's title (the first user line): adopt
  // it so the tab and history list name the conversation while it is still open,
  // instead of waiting for the next snapshot.
  if (message.title && pane.chat && pane.chat.title !== message.title) {
    pane.chat.title = message.title;
  }
  if (pane.runningMessageId === message.messageId) {
    pane.runningMessageId = null;
  } else if (pane.runningMessageId) {
    // A placeholder id left behind by a missed `accepted` is not a live turn.
    const running = pane.messages.find((m) => m.id === pane.runningMessageId);
    if (!running || running.status !== "streaming") pane.runningMessageId = null;
  }
  if (pane.stopping && (!pane.runningMessageId || pane.stopping === message.messageId)) {
    pane.stopping = "";
  }
  clearRunningChat(message.chatId);
  pane.liveUsage = null;
  if (pane.permissionRequests?.length) {
    pane.permissionRequests = [];
    if (pane === shownPane) renderPermissionDialog();
  }
  // That tab's list entry moved with its turn.
  scheduleSnapshotRefresh();
  // The ticker is page-wide: a turn that finished in a tab behind the one on
  // screen must still let the interval stop once no tab is running.
  // `updateComposerState` also repaints the usage pill.
  updateComposerState();
  scheduleRender(true, pane);
  // Paint the finished turn settled before a queued turn appends its own
  // placeholders: the answer must be on screen (and its reveal spans
  // unwrapped) before the next turn's streaming repaints begin.
  if (pane === shownPane) flushRenderNow(pane);
  renderChatTabs();
  // A queued turn waits for its own tab, whichever tab is on screen now: the
  // queue drains one line per finished turn.
  drainQueue(pane);
}

/** Paints the shared composer for the tab on screen: Stop while that tab's own
 * turn runs, Send otherwise. */
function updateComposerState() {
  const pane = currentPane();
  if (!pane) return;
  const running = Boolean(pane.runningMessageId);
  els.send.classList.toggle("stop", running);
  // The icons are `<svg>`, not HTMLElement: `element.hidden` is undefined on
  // SVGElement, so assigning it only parks an expando on the node and the
  // markup's `hidden` attribute never changes. Toggle the attribute itself.
  els.sendIcon.toggleAttribute("hidden", running);
  els.stopIcon.toggleAttribute("hidden", !running);
  els.send.setAttribute("aria-label", running ? t("composer.stop") : t("composer.send"));
  // While this tab's turn runs, Enter queues the draft instead of sending it;
  // the field's hint says so so the reader knows they can keep editing.
  const placeholder = t(running ? "composer.placeholderRunning" : "composer.placeholder");
  if (els.input.placeholder !== placeholder) els.input.placeholder = placeholder;
  // One ticker for the whole page, driven by whether *any* tab still has a turn
  // in flight: the speed pill reads the tab on screen, but a running tool clock
  // in a tab behind another keeps ticking too. Stopping only when the shown tab
  // was the one that finished is what left the interval running forever after a
  // turn ended in a tab the reader had switched away from — two repaints a
  // second for the rest of the session.
  if (panes.some((tab) => Boolean(tab.runningMessageId))) startSpeedTimer();
  else stopSpeedTimer();
  updateUsage();
  // The task list, subagents and changed files of the tab on screen sit in
  // one tabbed panel above the token readout; signature-guarded, so an idle
  // poll costs nothing.
  renderStatusPanel(pane);
  // The header spinner and the strip's marks follow the same running state; it
  // is signature-guarded, so this costs nothing on an idle poll.
  renderChatTabs();
}

// ---------------------------------------------------------------- usage

/** Sums the turns of the tab on screen: what that conversation has spent. Each
 * tab's pill therefore reports its own chat, and switching tabs swaps it. */
function sessionUsage(pane = shownPane) {
  const total = {
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheWrite: 0,
    reasoning: 0,
    prompt: 0,
    context: 0,
    contextWindow: 0,
    elapsedMs: 0,
    decodeMs: 0,
    ttftMs: 0,
  };
  for (const message of pane.messages) {
    const usage = message.usage;
    if (!usage) continue;
    total.input += usage.input;
    total.output += usage.output;
    total.cacheRead += usage.cacheRead;
    total.cacheWrite += usage.cacheWrite;
    total.reasoning += usage.reasoning;
    total.prompt += usage.prompt;
    total.elapsedMs += usage.elapsedMs;
    total.decodeMs += usage.decodeMs;
    // Time to first token is a per-turn reading; the newest one is shown.
    if (usage.ttftMs) total.ttftMs = usage.ttftMs;
    // The context is a level, not a sum: the newest turn that reported one
    // is the size the window currently holds.
    if (usage.context) {
      total.context = usage.context;
      total.contextWindow = usage.contextWindow || total.contextWindow;
    }
  }
  // A running turn reports a growing figure; its context is the newest one.
  if (pane.liveUsage && pane.liveUsage.context) {
    total.context = pane.liveUsage.context;
    total.contextWindow = pane.liveUsage.contextWindow || total.contextWindow;
  }
  return total;
}

function contextLevel(usage) {
  if (!usage.contextWindow) return "";
  const ratio = usage.context / usage.contextWindow;
  if (ratio >= 0.9) return "danger";
  if (ratio >= 0.7) return "warn";
  return "";
}

/** Paints the composer's speed pill (left) and token-consumption pill (right)
 * and, when open, the breakdown panel. */
function updateUsage() {
  const total = sessionUsage();
  const hasUsage = total.prompt > 0 || total.output > 0;
  els.usagePill.hidden = !hasUsage;
  if (hasUsage) {
    const level = contextLevel(total);
    if (level) els.usagePill.dataset.level = level;
    else delete els.usagePill.dataset.level;
    const parts = [t("usage.pill", {
      input: formatTokenCount(total.prompt),
      output: formatTokenCount(total.output),
    })];
    if (total.context && total.contextWindow) {
      parts.push(t("usage.contextShort", {
        percent: Math.min(100, Math.round((total.context / total.contextWindow) * 100)),
      }));
    }
    els.usagePillText.textContent = parts.join(" · ");
  }
  const { speed, estimated } = currentSpeed();
  const showSpeed = speed > 0;
  if (els.speedPill) {
    els.speedPill.hidden = !showSpeed;
    if (showSpeed) {
      els.speedPillText.textContent = t(estimated ? "usage.speedEstimate" : "usage.speed", {
        speed: formatSpeed(speed),
      });
      els.speedPill.dataset.estimated = estimated ? "1" : "";
    } else {
      els.speedPill.dataset.estimated = "";
    }
  }
  if (state.usageOpen) renderUsagePanel(total);
}

function renderUsagePanel(total) {
  els.usageBody.replaceChildren();
  if (!total.prompt && !total.output) {
    const empty = document.createElement("div");
    empty.className = "usage-empty";
    empty.textContent = t("usage.none");
    els.usageBody.appendChild(empty);
    return;
  }
  const row = (label, value, className) => {
    const line = document.createElement("div");
    line.className = `usage-row${className ? ` ${className}` : ""}`;
    line.append(span("", label), span("", value));
    return line;
  };
  const exact = (value) => t("usage.tokenCount", { count: formatExactTokenCount(value) });
  els.usageBody.appendChild(row(t("usage.input"), exact(total.input)));
  if (total.cacheWrite) els.usageBody.appendChild(row(t("usage.cacheWrite"), exact(total.cacheWrite)));
  els.usageBody.appendChild(row(t("usage.cacheRead"), t("usage.cacheReadValue", {
    tokens: exact(total.cacheRead),
    ratio: cacheHitPercent(total) ?? "0",
  })));
  els.usageBody.appendChild(row(t("usage.output"), exact(total.output)));
  if (total.reasoning) els.usageBody.appendChild(row(t("usage.reasoning"), exact(total.reasoning)));
  els.usageBody.appendChild(row(t("usage.total"), t("usage.totalValue", {
    prompt: formatTokenCount(total.prompt),
    output: formatTokenCount(total.output),
  }), "total"));
  const { speed, estimated } = currentSpeed();
  if (speed > 0) {
    els.usageBody.appendChild(row(
      t(estimated ? "usage.speedEstimateLabel" : "usage.speedLabel"),
      t("usage.speedValue", { speed: `${estimated ? "~" : ""}${formatSpeed(speed)}` }),
    ));
  }
  if (total.decodeMs) {
    els.usageBody.appendChild(row(t("usage.decodeTime"), formatDuration(total.decodeMs)));
  }
  if (total.ttftMs) {
    els.usageBody.appendChild(row(t("usage.ttft"), formatDuration(total.ttftMs)));
  }
  if (total.elapsedMs) {
    els.usageBody.appendChild(row(t("usage.elapsed"), formatDuration(total.elapsedMs)));
  }
  // Context occupancy against the model's window, with the meter.
  const context = document.createElement("div");
  context.className = "usage-sub";
  if (total.context && total.contextWindow) {
    const percent = Math.min(100, Math.max(0, Math.round((total.context / total.contextWindow) * 100)));
    const meter = document.createElement("div");
    meter.className = "usage-meter";
    const level = contextLevel(total);
    if (level) meter.dataset.level = level;
    const fill = document.createElement("i");
    fill.style.width = `${percent}%`;
    meter.appendChild(fill);
    context.append(
      span("", t("usage.contextLabel")),
      meter,
      span("", t("usage.contextValue", {
        used: formatTokenCount(total.context),
        window: formatTokenCount(total.contextWindow),
        percent,
      })),
    );
  } else if (total.context) {
    context.textContent = t("usage.contextOnly", { used: formatTokenCount(total.context) });
  } else {
    context.textContent = t("usage.contextUnknown");
  }
  els.usageBody.appendChild(context);
}

function startSpeedTimer() {
  if (state.speedTimer) return;
  state.speedTimer = setInterval(() => {
    // Each sub-tick is isolated: one stale node (a node removed mid-frame, a
    // shape change) must never throw here and kill the interval, which would
    // freeze every clock on the page — the "clock stopped refreshing" symptom.
    try { updateUsage(); } catch { /* stale node: the next poll repaints */ }
    // The running tool rows' clocks tick in every tab, not just the one on
    // screen: a turn behind another tab is still running.
    try { tickToolClocks(); } catch { /* see above */ }
    // The turn-tail "Working Ns" clock advances the same way.
    try { tickLoadingClocks(); } catch { /* see above */ }
  }, 500);
}

/** Advances the "Working Ns" elapsed clock on every running turn's ChatLoading
 * row, in every tab (a turn behind another tab keeps counting). */
function tickLoadingClocks() {
  const now = Date.now();
  for (const pane of panes) {
    for (const node of pane.nodes.values()) {
      if (!node.loading || node.loading.hidden) continue;
      const started = Number(node.loading.dataset.started || 0);
      if (!started) continue;
      const text = elapsedText(started);
      if (node.loadingClock.textContent !== text) node.loadingClock.textContent = text;
    }
  }
}

/** Advances the clock on running tool rows in both transcripts between polls,
 * without touching the rest of the page. A work fold keeps a tool-run group per
 * tools step; its call rows live on the group element's `__entry.lines` map. */
function tickToolClocks() {
  const now = Date.now();
  for (const pane of panes) {
    for (const node of pane.nodes.values()) {
      if (!node.running || !node.segNodes) continue;
      for (const seg of node.segNodes.values()) {
        if (seg.kind !== "group" || !seg.children) continue;
        for (const entry of seg.children.values()) {
          if (entry.kind !== "tool") continue;
          const started = Number(entry.el.dataset.started || 0);
          if (!entry.ticking || !started) continue;
          const seconds = (now - started) / 1000;
          const text = `${seconds < 60 ? seconds.toFixed(0) : formatDuration(seconds * 1000)}s`;
          if (entry.elapsed.textContent !== text) entry.elapsed.textContent = text;
        }
      }
    }
  }
}

function stopSpeedTimer() {
  if (!state.speedTimer) return;
  clearInterval(state.speedTimer);
  state.speedTimer = 0;
}

function toggleUsagePanel(open = !state.usageOpen) {
  state.usageOpen = open;
  els.usagePanel.hidden = !open;
  els.usagePill.setAttribute("aria-expanded", String(open));
  if (open) renderUsagePanel(sessionUsage());
}

// ---------------------------------------------------------------- composer

/** The small status glyph for one task or subagent row. */
function activityStatusIcon(kind, status, streaming) {
  const wrap = document.createElement("span");
  wrap.className = `activity-status ${status || "pending"}${kind === "subagent" ? " subagent" : ""}`;
  wrap.setAttribute("aria-hidden", "true");
  if (kind === "todo") {
    if (status === "completed") wrap.innerHTML = ICONS.check;
    else if (status === "failed") wrap.innerHTML = ICONS.cross;
    else if (status === "skipped") wrap.innerHTML = ICONS.dash;
    else if (status === "in_progress") wrap.innerHTML = streaming ? ICONS.spinner : ICONS.half;
    else wrap.innerHTML = ICONS.circle;
  } else if (status === "completed") {
    wrap.innerHTML = ICONS.check;
  } else if (status === "error") {
    wrap.innerHTML = ICONS.cross;
  } else {
    wrap.innerHTML = streaming ? ICONS.spinner : ICONS.half;
  }
  return wrap;
}

/** The combined status panel above the composer: one tab per list that has
 * content (tasks, subagents, changed files), with the chosen tab's list below.
 * Diffed by a signature so a 3×/s stream poll costs nothing unless something
 * shown actually changed. */
function renderStatusPanel(pane = shownPane) {
  const panel = els.statusPanel;
  if (!panel) return;
  const todos = pane?.todos || [];
  const subagents = pane?.subagents || [];
  const queue = pane?.queue || [];
  const changesMessage = latestChangesMessage(pane);
  const changes = changesMessage?.changes || [];
  const streaming = Boolean(pane?.runningMessageId);
  // A compact change token rather than JSON of every subagent: prompts and
  // results can be several KB each, and this runs on every stream delta.
  const todoSig = todos
    .map((todo) => `${todo.id}:${todo.content}:${todo.status}:${(todo.blockedBy || []).join(",")}`)
    .join("|");
  const subSig = subagents
    .map((item) => `${item.id}:${item.agentId || ""}:${item.kind}:${item.description}:${item.status}:${(item.result || "").length}:${item.durationMs || 0}:${item.tokens || 0}:${item.outputTokens || 0}:${item.decodeMs || 0}:${item.liveEstimated ? 1 : 0}:${item.tools || 0}`)
    .join("|");
  const queueSig = queue
    .map((item) => `${item.id}:${(item.display || item.text || "").length}`)
    .join("|");
  const changeSig = changesMessage
    ? JSON.stringify([
        changesMessage.id,
        changes,
        changesMessage.changesKept || [],
        changesMessage.changesReverted || [],
      ])
    : "";
  const signature = JSON.stringify([
    pane?.activeChatId || "",
    state.locale,
    streaming,
    pane?.statusTab || "",
    pane?.statusOpen === true,
    queueSig,
    todoSig,
    subSig,
    changeSig,
  ]);
  if (panel.dataset.signature === signature) return;
  panel.dataset.signature = signature;

  const tabs = [];
  if (queue.length) {
    const first = queue[0];
    tabs.push({
      id: "queue",
      label: t("queue.title"),
      icon: ICONS.queue,
      meta: String(queue.length),
      live: false,
      title: (first.display || first.text || t("queue.title")).slice(0, 200),
    });
  }
  if (todos.length) {
    const done = todos.filter((todo) => todo.status === "completed").length;
    const active =
      todos.find((todo) => todo.status === "in_progress") ||
      todos.find((todo) => todo.status !== "completed" && todo.status !== "skipped" && todo.status !== "failed") ||
      todos[todos.length - 1];
    tabs.push({
      id: "todo",
      label: t("todo.title"),
      icon: ICONS.checklist,
      meta: `${done}/${todos.length}`,
      live: streaming && active?.status === "in_progress",
      title: active?.content || t("todo.title"),
    });
  }
  if (subagents.length) {
    const settled = subagents.filter((item) => item.status !== "running").length;
    const active = subagents.find((item) => item.status === "running") || subagents[subagents.length - 1];
    const current = active
      ? `${active.kind || "subagent"}${active.description ? ` · ${active.description}` : ""}`
      : "";
    tabs.push({
      id: "subagent",
      label: t("subagents.title"),
      icon: ICONS.agent,
      meta: `${settled}/${subagents.length}`,
      live: streaming && active?.status === "running",
      title: current || t("subagents.title"),
    });
  }
  if (changes.length) {
    const additions = changes.reduce((sum, change) => sum + (change.added || 0), 0);
    const deletions = changes.reduce((sum, change) => sum + (change.removed || 0), 0);
    tabs.push({
      id: "changes",
      label: t("changes.title"),
      icon: ICONS.changes,
      meta: additions || deletions ? null : t("changes.files", { count: changes.length }),
      stats: additions || deletions ? { additions, deletions } : null,
      live: false,
      title: t("changes.files", { count: changes.length }),
    });
  }

  if (!tabs.length) {
    panel.hidden = true;
    els.statusTabs.replaceChildren();
    els.statusContent.hidden = true;
    els.statusContent.replaceChildren();
    return;
  }
  panel.hidden = false;
  const present = new Set(tabs.map((tab) => tab.id));
  const statusTabPresent = present.has(pane?.statusTab);
  const activeId = statusTabPresent ? pane.statusTab : tabs[0].id;
  const open = pane?.statusOpen === true && statusTabPresent;

  els.statusTabs.replaceChildren(
    ...tabs.map((tab) => {
      const button = document.createElement("button");
      button.type = "button";
      const selected = open && activeId === tab.id;
      button.className = `status-tab${selected ? " active" : ""}`;
      button.setAttribute("role", "tab");
      button.setAttribute("aria-selected", String(selected));
      const icon = document.createElement("span");
      icon.className = "status-tab-icon";
      icon.setAttribute("aria-hidden", "true");
      icon.innerHTML = tab.icon;
      const label = document.createElement("span");
      label.className = "status-tab-label";
      label.textContent = tab.label;
      button.append(icon, label);
      const meta = document.createElement("span");
      meta.className = "status-tab-meta";
      if (tab.stats) {
        if (tab.stats.additions) meta.appendChild(span("add", `+${tab.stats.additions}`));
        if (tab.stats.deletions) meta.appendChild(span("del", `−${tab.stats.deletions}`));
      } else if (tab.meta) {
        meta.textContent = tab.meta;
      }
      if (meta.childNodes.length) button.appendChild(meta);
      if (tab.live) {
        const live = document.createElement("span");
        live.className = "status-tab-live";
        live.setAttribute("aria-hidden", "true");
        live.innerHTML = ICONS.spinner;
        button.appendChild(live);
      }
      button.addEventListener("click", () => {
        if (!pane) return;
        if (pane.statusTab === tab.id && pane.statusOpen) {
          pane.statusOpen = false;
        } else {
          pane.statusTab = tab.id;
          pane.statusOpen = true;
        }
        refreshStatusPanel();
      });
      return button;
    }),
  );

  if (!open) {
    els.statusContent.hidden = true;
    els.statusContent.replaceChildren();
    return;
  }
  els.statusContent.hidden = false;
  if (activeId === "queue") {
    els.statusContent.replaceChildren(renderQueueList(queue, pane));
  } else if (activeId === "todo") {
    els.statusContent.replaceChildren(renderTodoList(todos, streaming));
  } else if (activeId === "subagent") {
    els.statusContent.replaceChildren(renderSubagentList(subagents, streaming));
  } else {
    els.statusContent.replaceChildren(renderChangesContent(changesMessage));
  }
}

/** The queued-next tab's rows: each queued line with edit and delete actions. */
function renderQueueList(queue, pane) {
  const list = document.createElement("div");
  list.className = "status-list";
  list.setAttribute("role", "list");
  queue.forEach((item, index) => {
    const row = document.createElement("div");
    row.className = "queue-row";
    row.setAttribute("role", "listitem");
    const text = document.createElement("span");
    text.className = "queue-text";
    text.textContent = item.display || item.text;
    const actions = document.createElement("div");
    actions.className = "queue-actions";

    const edit = document.createElement("button");
    edit.type = "button";
    edit.className = "icon-btn";
    edit.setAttribute("aria-label", t("queue.edit"));
    edit.innerHTML = ICONS.edit;
    edit.addEventListener("click", () => editQueued(pane, index));
    actions.appendChild(edit);

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "icon-btn";
    remove.setAttribute("aria-label", t("queue.delete"));
    remove.innerHTML = ICONS.cross;
    remove.addEventListener("click", () => deleteQueued(pane, index));
    actions.appendChild(remove);

    row.append(text, actions);
    list.appendChild(row);
  });
  return list;
}

/** Repaints the status panel for the tab on screen. */
function refreshStatusPanel() {
  if (els.statusPanel) els.statusPanel.dataset.signature = "";
  renderStatusPanel(shownPane);
}

/** The task list tab's rows. */
function renderTodoList(todos, streaming) {
  const list = document.createElement("div");
  list.className = "status-list";
  list.setAttribute("role", "list");
  for (const todo of todos) {
    const row = document.createElement("div");
    row.className = `todo-row status-${todo.status || "pending"}`;
    row.setAttribute("role", "listitem");
    row.appendChild(activityStatusIcon("todo", todo.status, streaming));
    const text = document.createElement("span");
    text.className = "todo-text";
    text.textContent = todo.content || "";
    row.appendChild(text);
    if (Array.isArray(todo.blockedBy) && todo.blockedBy.length) {
      const blocked = document.createElement("span");
      blocked.className = "todo-blocked";
      blocked.textContent = `#${todo.blockedBy.join(", #")}`;
      row.appendChild(blocked);
    }
    list.appendChild(row);
  }
  return list;
}

/** Live output speed of one subagent row, in tokens/s. A row shows it only
 * once enough decode time has been measured, matching the main speed pill. */
function subagentSpeed(subagent) {
  if (!subagent) return 0;
  const output = Number(subagent.outputTokens) || 0;
  const ms = Number(subagent.decodeMs) || 0;
  if (output <= 0 || ms < 700) return 0;
  if (subagent.liveEstimated && output < 6) return 0;
  return output / (ms / 1000);
}

/** The subagents tab's rows. */
function renderSubagentList(subagents, streaming) {
  const list = document.createElement("div");
  list.className = "status-list";
  list.setAttribute("role", "list");
  for (const subagent of subagents) {
    const row = document.createElement("div");
    const status = subagent.status || "running";
    row.className = `subagent-row status-${status}`;
    row.setAttribute("role", "listitem");
    row.appendChild(activityStatusIcon("subagent", status, streaming && status === "running"));
    const main = document.createElement("div");
    main.className = "subagent-main";
    const head = document.createElement("div");
    head.className = "subagent-head";
    const kind = document.createElement("span");
    kind.className = "subagent-kind";
    kind.textContent = subagent.kind || "subagent";
    const desc = document.createElement("span");
    desc.className = "subagent-desc";
    desc.textContent = subagent.description || ((subagent.prompt || "").split("\n").find((line) => line.trim()) || "").slice(0, 120);
    const state = document.createElement("span");
    state.className = `subagent-state ${status}`;
    state.textContent =
      status === "running"
        ? t("subagents.running")
        : status === "error"
          ? t("subagents.error")
          : t("subagents.completed");
    head.append(kind, desc, state);
    main.appendChild(head);
    const metaParts = [];
    if (subagent.durationMs) metaParts.push(`${(subagent.durationMs / 1000).toFixed(1)}s`);
    if (subagent.tools) metaParts.push(t("subagents.toolCount", { count: subagent.tools }));
    if (subagent.tokens) {
      metaParts.push(`${subagent.liveEstimated ? "~" : ""}${formatTokenCount(subagent.tokens)} tok`);
    }
    const speed = subagentSpeed(subagent);
    if (speed > 0) {
      metaParts.push(t(subagent.liveEstimated ? "usage.speedEstimate" : "usage.speed", {
        speed: formatSpeed(speed),
      }));
    }
    const resultLine = (subagent.result || "").trim().split("\n").find((line) => line.trim());
    if (resultLine) metaParts.push(resultLine.slice(0, 160));
    if (metaParts.length) {
      const meta = document.createElement("div");
      meta.className = "subagent-meta";
      meta.textContent = metaParts.join(" · ");
      main.appendChild(meta);
    }
    row.appendChild(main);
    list.appendChild(row);
  }
  return list;
}

/** The permission mode a request is asking under, or the tab's choice when
 * the backend did not name one. */
function requestPermissionMode(request, pane) {
  const modes = [request?.permission, pane?.permission].filter((id) =>
    PERMISSION_MODES.includes(id),
  );
  return modes.sort((a, b) => PERMISSION_MODES.indexOf(b) - PERMISSION_MODES.indexOf(a))[0] || "";
}

/** Paints the dialog's higher-permission choices for a request. Choosing one
 * switches the mode and is itself the authorization for the pending call, so
 * only modes above the current one are offered. */
function renderPermissionSwitch(request, pane) {
  const container = els.permissionSwitch;
  const list = els.permissionSwitchList;
  if (!container || !list) return;
  const current = requestPermissionMode(request, pane);
  const index = PERMISSION_MODES.indexOf(current);
  const higher = index >= 0 ? PERMISSION_MODES.slice(index + 1) : [];
  if (!higher.length) {
    container.hidden = true;
    list.replaceChildren();
    return;
  }
  const buttons = higher.map((id) => {
    const button = document.createElement("button");
    button.type = "button";
    button.className = `permission-mode-btn${id === "full" ? " danger" : ""}`;
    button.dataset.mode = id;
    const name = document.createElement("span");
    name.className = "permission-mode-name";
    name.textContent = t(`permission.${id}`);
    const hint = document.createElement("span");
    hint.className = "permission-mode-hint";
    hint.textContent = t(`permission.${id}.hint`);
    button.append(name, hint);
    button.addEventListener("click", () => switchPermissionFromDialog(id));
    return button;
  });
  list.replaceChildren(...buttons);
  container.hidden = false;
}

/** Switches the shown tab to a higher permission mode from inside the
 * permission dialog, which also approves the pending request, then answers it.
 * The composer's bottom mode picker is synced to the new mode. */
function switchPermissionFromDialog(next) {
  const pane = shownPane;
  const request = pane?.permissionRequests?.[0];
  if (!request) return;
  const current = requestPermissionMode(request, pane);
  const from = PERMISSION_MODES.indexOf(current);
  const to = PERMISSION_MODES.indexOf(next);
  if (from < 0 || to <= from) return;
  pane.permissionRequests.shift();
  pane.permission = next;
  if (pane.chat) pane.chat.permission = next;
  state.permission = next;
  post({ op: "prefs", permission: next });
  post({
    op: "permission-response",
    chatId: request.chatId || pane.activeChatId || "",
    requestId: request.requestId,
    decision: "allow-once",
    permission: next,
  });
  syncControls(pane);
  renderPermissionDialog();
  els.input.focus();
}

/** Paints the permission dialog for the shown tab's oldest pending request.
 * Requests from background tabs wait until their tab is on screen. */
function renderPermissionDialog() {
  const dialog = els.permissionDialog;
  if (!dialog) return;
  const request = shownPane?.permissionRequests?.[0];
  if (!request) {
    dialog.hidden = true;
    return;
  }
  els.permissionToolName.textContent = request.toolName || "";
  els.permissionProject.textContent = request.project || "";
  els.permissionProject.hidden = !request.project;
  const detail = els.permissionDetail;
  detail.replaceChildren();
  const input = request.input ?? {};
  const command = typeof input.command === "string" ? input.command : "";
  const label = document.createElement("div");
  label.className = "permission-label";
  label.textContent = t(command ? "permission.command" : "permission.input");
  const pre = document.createElement("pre");
  pre.className = "permission-code";
  pre.textContent = command || JSON.stringify(input, null, 2);
  detail.append(label, pre);
  renderPermissionSwitch(request, shownPane);
  dialog.hidden = false;
}

/** Sends the user's answer for the shown tab's oldest permission request. */
function answerPermission(decision) {
  const pane = shownPane;
  const request = pane?.permissionRequests?.[0];
  if (!request) return;
  pane.permissionRequests.shift();
  post({
    op: "permission-response",
    chatId: request.chatId || pane.activeChatId || "",
    requestId: request.requestId,
    decision,
  });
  renderPermissionDialog();
  els.input.focus();
}

/** The tab on screen — the one the composer edits. */
function currentPane() {
  return shownPane || panes[0];
}

function autoGrow() {
  // In full-screen mode the field fills the panel through flexbox; a pixel
  // height would pin it back to the short resting size.
  if (els.composer?.classList.contains("expanded")) {
    els.input.style.height = "";
    syncInputMirror();
    return;
  }
  els.input.style.height = "auto";
  els.input.style.height = `${Math.min(els.input.scrollHeight, 390)}px`;
  syncInputMirror();
}

/** Matches one inline reference token: a backtick path or a backtick path
 * followed by `(line N)` / `(lines A-B)`, optionally followed by the remove
 * button marker (` ×`) every reference inserted by the composer carries. */
const INLINE_REF_PATTERN = "`([^`\\n]+)`(?: \\((?:line|lines) \\d+(?:-\\d+)?\\))?(?: ×)?";
const INLINE_REMOVE_MARK = " ×";

/** Splits a matched token into its optional line suffix and remove marker. */
function parseInlineRefToken(full, inner) {
  let rest = full.slice(inner.length + 2);
  let removable = false;
  if (rest.endsWith(INLINE_REMOVE_MARK)) {
    removable = true;
    rest = rest.slice(0, -INLINE_REMOVE_MARK.length);
  }
  let startLine = 0;
  let endLine = 0;
  const range = /^ \((?:line|lines) (\d+)(?:-(\d+))?\)$/.exec(rest);
  if (range) {
    startLine = Number(range[1]);
    endLine = range[2] ? Number(range[2]) : startLine;
  }
  return { suffix: rest, removable, startLine, endLine };
}

/** Parses a plain or composer token (`path` / `path` (lines A-B) [×]) for its
 * target path and line range. Returns null when the text is not a reference. */
function parseRefSource(source) {
  const match = /^`([^`\n]+)`(?: \((?:line|lines) (\d+)(?:-(\d+))?\))?(?: ×)?$/.exec(String(source || ""));
  if (!match) return null;
  const startLine = match[2] ? Number(match[2]) : 0;
  return {
    path: match[1],
    startLine,
    endLine: match[3] ? Number(match[3]) : startLine,
  };
}

/** Whether a backtick span in the composer is a reference chip rather than
 * ordinary Markdown inline code (`npm test`). A selection suffix or a token
 * this draft registered is always a reference; otherwise the content must
 * look like a file path. */
function isInlineRefToken(full, inner, suffix, pane) {
  if (suffix) return true;
  if (pane?.selectionTexts?.has(full) || pane?.pathRefs?.has(full)) return true;
  return looksLikePath(inner);
}

function looksLikePath(text) {
  if (!text) return false;
  if (/^[A-Za-z]:[\\/]/.test(text)) return true;
  if (/^(?:\\\\|\/\/|\\|\/)/.test(text)) return true;
  if (text.includes("/") || text.includes("\\")) return true;
  return /^[^\s`]+?\.[A-Za-z][A-Za-z0-9]{0,7}$/.test(text);
}

/** Paints the composer mirror with the same text as the field, styling every
 * backtick reference (`path` / `path` (line N)) as an inline chip. The spans
 * keep the exact token text (only the backtick ticks are transparent), so
 * wrapping and the caret keep matching the textarea byte for byte. Each chip
 * also carries its click target and, when the composer inserted it, the ×
 * remove control after the rendered label. */
function syncInputMirror() {
  const mirror = els.inputMirror;
  if (!mirror) return;
  const value = els.input.value;
  const pane = currentPane();
  const frag = document.createDocumentFragment();
  const ref = new RegExp(INLINE_REF_PATTERN, "g");
  let last = 0;
  let match;
  while ((match = ref.exec(value))) {
    const full = match[0];
    const inner = match[1];
    const info = parseInlineRefToken(full, inner);
    if (!isInlineRefToken(full, inner, info.suffix, pane)) continue;
    if (match.index > last) frag.appendChild(document.createTextNode(value.slice(last, match.index)));
    frag.appendChild(createInlineRefChip(full, inner, info, match.index, pane));
    last = match.index + full.length;
  }
  if (last < value.length) frag.appendChild(document.createTextNode(value.slice(last)));
  // A trailing newline produces no line box on its own; the zero-width space
  // keeps the mirror's scroll height aligned with the field's.
  if (value.endsWith("\n")) frag.appendChild(document.createTextNode("\u200b"));
  mirror.replaceChildren(frag);
  // Match the field's inner width (a visible scrollbar narrows it) and scroll.
  mirror.style.width = `${els.input.clientWidth}px`;
  mirror.style.height = `${els.input.clientHeight}px`;
  mirror.scrollTop = els.input.scrollTop;
}

/** One rendered inline reference chip. Its glyphs match the token characters
 * one for one (ticks hidden, × visible), so the mirror keeps the field's
 * wrapping and caret geometry; the chip itself is an atomic, clickable unit. */
function createInlineRefChip(full, inner, info, start, pane) {
  const chip = document.createElement("span");
  chip.className = "input-ref";
  const tickOpen = document.createElement("span");
  tickOpen.className = "input-ref-tick";
  tickOpen.textContent = "`";
  const body = document.createElement("span");
  body.className = "input-ref-body";
  body.textContent = inner;
  const tickClose = document.createElement("span");
  tickClose.className = "input-ref-tick";
  tickClose.textContent = "`";
  chip.append(tickOpen, body, tickClose);
  if (info.suffix) {
    const lines = document.createElement("span");
    lines.className = "input-ref-line";
    lines.textContent = info.suffix;
    chip.appendChild(lines);
  }
  const target = inlineRefTarget(pane, full);
  if (target) {
    chip.classList.add("clickable");
    chip.title = target.path;
    chip.addEventListener("mousedown", (event) => {
      event.preventDefault();
      event.stopPropagation();
    });
    chip.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      post({ op: "open", path: target.path, line: target.startLine || 0, column: 0 });
    });
  }
  if (info.removable) {
    const gap = document.createTextNode(" ");
    const remove = document.createElement("span");
    remove.className = "input-ref-remove";
    remove.setAttribute("role", "button");
    remove.setAttribute("aria-label", t("attachments.remove"));
    remove.textContent = "×";
    remove.addEventListener("mousedown", (event) => {
      event.preventDefault();
      event.stopPropagation();
    });
    remove.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      removeInlineChip(start, start + full.length, full);
    });
    chip.append(gap, remove);
  }
  return chip;
}

/** Resolves a relative reference path against the open project so the hover
 * path and open action always use an absolute location. */
function resolveRefPath(path) {
  if (!path) return path;
  if (/^[A-Za-z]:[\\/]/.test(path) || /^(?:\\\\|\/\/|\/)/.test(path)) return path;
  const project = String(state.project || "").replace(/[\\/]+$/, "");
  if (!project) return path;
  if (state.project.includes("\\")) return `${project}\\${path.replace(/\//g, "\\")}`;
  return `${project}/${path.replace(/\\/g, "/")}`;
}

/** The absolute target of one inline chip: the outgoing token registered by
 * the composer when present, otherwise the displayed path itself. */
function inlineRefTarget(pane, token) {
  const outgoing = pane?.pathRefs?.get(token);
  const parsed = parseRefSource(outgoing || token);
  if (!parsed) return null;
  return { ...parsed, path: resolveRefPath(parsed.path) };
}

/** Deletes a draft range through the browser's editing command stack when
 * available, so Ctrl+Z can restore the removed chip text (and the archived
 * reference mapping with it); falls back to assigning `value` directly. */
function deleteComposerRange(start, end) {
  const input = els.input;
  const value = input.value;
  input.focus();
  input.setSelectionRange(start, end);
  try {
    document.execCommand("delete", false);
  } catch {
    // Older or restricted web views: fall back to a direct value edit.
  }
  if (input.value !== value) return true;
  input.value = value.slice(0, start) + value.slice(end);
  const caret = Math.min(start, input.value.length);
  input.selectionStart = input.selectionEnd = caret;
  return false;
}

/** Removes one inline chip from the draft by its value range (falling back to
 * its token text if the offsets have gone stale), archiving its registered
 * metadata and leaving the caret where the chip was. */
function removeInlineChip(start, end, token) {
  const input = els.input;
  const value = input.value;
  let from = start;
  let to = end;
  if (value.slice(from, to) !== token) {
    const at = value.indexOf(token);
    if (at < 0) return;
    from = at;
    to = at + token.length;
  }
  const pane = currentPane();
  archiveInlineRef(pane, token);
  deleteComposerRange(from, to);
  restoreArchivedInlineRefs(pane, input.value);
  input.selectionStart = input.selectionEnd = Math.min(from, input.value.length);
  autoGrow();
  updateMention();
  input.focus();
}

function pathRefToken(path) {
  return `\`${path}\``;
}

function selectionRefToken(path, startLine, endLine) {
  const lines = startLine === endLine ? `line ${startLine}` : `lines ${startLine}-${endLine}`;
  return `\`${path}\` (${lines})`;
}

/** The token the composer holds: the plain reference plus the visible ×
 * marker the mirror renders as its remove button (kept in the token so the
 * textarea keeps matching the mirror width). */
function composerRefToken(token) {
  return `${token}${INLINE_REMOVE_MARK}`;
}

/** The shortest project-relative display name for a file that does not clash
 * with another file already referenced in the draft: its basename, growing to
 * the parent path only when two attached files share a filename. */
function refDisplayName(pane, absolute) {
  const rel = relativePath(absolute).replace(/\\/g, "/");
  const parts = rel.split("/").filter(Boolean);
  if (!parts.length) return rel || absolute;
  for (let take = 1; take <= parts.length; take++) {
    const candidate = parts.slice(parts.length - take).join("/");
    let clash = false;
    for (const token of pane?.pathRefs?.keys() || []) {
      const displayed = parseRefSource(token);
      if (!displayed || displayed.path !== candidate) continue;
      const outgoing = parseRefSource(pane.pathRefs.get(token));
      if (outgoing && outgoing.path !== absolute) {
        clash = true;
        break;
      }
    }
    if (!clash) return candidate;
  }
  return rel || absolute;
}

/** Registers a path chip whose displayed token uses the file name (or a
 * disambiguated relative name) while the outgoing turn carries the absolute
 * path. */
function registerPathRef(pane, absolute) {
  const token = composerRefToken(pathRefToken(refDisplayName(pane, absolute)));
  pane.pathRefs.set(token, pathRefToken(absolute));
  return token;
}

/** Registers a selection chip like `registerPathRef`, including its line
 * suffix, and keeps the selected code under the displayed token. */
function registerSelectionRef(pane, absolute, startLine, endLine) {
  const token = composerRefToken(
    selectionRefToken(refDisplayName(pane, absolute), startLine, endLine),
  );
  pane.pathRefs.set(token, selectionRefToken(absolute, startLine, endLine));
  return token;
}

function escapeRegExp(text) {
  return String(text).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Expands each inline chip present in `text`: path chips become the absolute
 * path reference the agent expects, and selection chips also carry the code
 * the user actually selected (including part of a line) while the composer
 * only showed the compact file + line chip. `caret` (UTF-16 offset in the
 * composer value) is mapped through the same replacements so the attachment
 * references the plugin splices in land at the reader's cursor. */
function expandSelectionRefsWithCursor(text, pane, caret) {
  const selections = pane?.selectionTexts;
  const paths = pane?.pathRefs;
  if (!text) return { text, cursor: caret ?? 0 };
  const tokens = new Set();
  for (const token of paths?.keys() || []) tokens.add(token);
  for (const token of selections?.keys() || []) tokens.add(token);
  const ordered = [...tokens]
    .filter((token) => token && (paths?.get(token) || selections?.get(token)))
    .sort((a, b) => b.length - a.length);
  if (!ordered.length) return { text, cursor: caret ?? text.length };
  const pattern = new RegExp(ordered.map(escapeRegExp).join("|"), "g");
  let delta = 0;
  let cursor = caret ?? text.length;
  let cursorInside = false;
  const expanded = text.replace(pattern, (token, offset, whole) => {
    const outgoing = paths?.get(token) || token;
    const selected = selections?.get(token);
    let replacement = outgoing;
    if (selected) {
      const longest = (selected.match(/`+/g) || []).reduce((n, run) => Math.max(n, run.length), 0);
      const fence = "`".repeat(Math.max(3, longest + 1));
      // The closing fence must stand on its own line, or text following the chip
      // would be swallowed into (or break) the code block.
      const after = whole[offset + token.length] ?? "";
      const tail = after === "" || after === "\n" ? "" : "\n";
      replacement = `${outgoing}\n\n${fence}\n${selected}\n${fence}${tail}`;
    }
    if (caret !== null && caret !== undefined && !cursorInside) {
      if (offset + token.length <= caret) {
        cursor += replacement.length - token.length;
      } else if (offset < caret) {
        cursor = offset + delta + replacement.length;
        cursorInside = true;
      }
    }
    delta += replacement.length - token.length;
    return replacement;
  });
  return { text: expanded, cursor };
}

/** The composer's current text plus the caret mapped into the trimmed text the
 * turn is built from. */
function composerDraftCaret() {
  const value = els.input.value;
  const rawText = value.trim();
  const leading = value.length - value.trimStart().length;
  const caret = Math.max(
    0,
    Math.min(rawText.length, (els.input.selectionStart ?? value.length) - leading),
  );
  return { rawText, caret };
}

/** The ranges of the inline reference chips rendered inside `value` (the same
 * tokens the mirror paints as `.input-ref`). The Delete / Backspace handler
 * uses these so a chip is cleared as one unit instead of character by
 * character. */
function inlineChipRanges(value, pane) {
  const ranges = [];
  const ref = new RegExp(INLINE_REF_PATTERN, "g");
  let match;
  while ((match = ref.exec(value))) {
    const full = match[0];
    const inner = match[1];
    const info = parseInlineRefToken(full, inner);
    if (!isInlineRefToken(full, inner, info.suffix, pane)) continue;
    ranges.push({ start: match.index, end: match.index + full.length, token: full });
  }
  return ranges;
}

/** Removes an inline chip's mapping from the draft maps, keeping it in the
 * tab's history so a native undo that restores the token re-attaches it. */
function archiveInlineRef(pane, token) {
  if (!pane || !token) return;
  const outgoing = pane.pathRefs?.get(token);
  const selected = pane.selectionTexts?.get(token);
  if (outgoing === undefined && selected === undefined) return;
  const history = pane.refHistory instanceof Map ? pane.refHistory : (pane.refHistory = new Map());
  history.delete(token);
  history.set(token, { outgoing, selected });
  if (history.size > 200) {
    history.delete(history.keys().next().value);
  }
  pane.pathRefs?.delete(token);
  pane.selectionTexts?.delete(token);
}

/** Re-attaches archived mappings for tokens that are back in the draft value
 * (native undo/redo restored them). Active mappings win over archived ones. */
function restoreArchivedInlineRefs(pane, value) {
  const history = pane?.refHistory;
  if (!(history instanceof Map) || !history.size || !value) return;
  for (const [token, entry] of [...history]) {
    if (!value.includes(token)) continue;
    if (entry.outgoing !== undefined && pane.pathRefs && !pane.pathRefs.has(token)) {
      pane.pathRefs.set(token, entry.outgoing);
    }
    if (entry.selected !== undefined && pane.selectionTexts && !pane.selectionTexts.has(token)) {
      pane.selectionTexts.set(token, entry.selected);
    }
    history.delete(token);
  }
}

/** Drops registered chip metadata whose token is no longer in the draft (for
 * example after a selection containing whole chips was replaced by typing),
 * while remembering it for a possible undo; also re-attaches metadata for
 * chips that an undo just brought back. */
function pruneStaleInlineRefs(pane, value) {
  if (!pane) return;
  const tokens = new Set();
  for (const token of pane.pathRefs?.keys() || []) tokens.add(token);
  for (const token of pane.selectionTexts?.keys() || []) tokens.add(token);
  for (const token of tokens) {
    if (!value.includes(token)) archiveInlineRef(pane, token);
  }
  restoreArchivedInlineRefs(pane, value);
}

let composerComposing = false;

/** Moves the caret over a whole inline chip on Left / Right, so a chip reads
 * as one button-like unit and the caret only rests before or after it. */
function moveCaretAcrossInlineChip(event) {
  if (event.isComposing || event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) {
    return false;
  }
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return false;
  const input = els.input;
  if (input.selectionStart !== input.selectionEnd) return false;
  const value = input.value;
  if (!value || !value.includes("`")) return false;
  const chips = inlineChipRanges(value, currentPane());
  if (!chips.length) return false;
  const pos = input.selectionStart ?? 0;
  if (event.key === "ArrowLeft") {
    const chip = chips.find((item) => item.start < pos && pos <= item.end);
    if (!chip) return false;
    event.preventDefault();
    input.selectionStart = input.selectionEnd = chip.start;
    return true;
  }
  const chip = chips.find((item) => item.start <= pos && pos < item.end);
  if (!chip) return false;
  event.preventDefault();
  input.selectionStart = input.selectionEnd = chip.end;
  return true;
}

/** Snaps a collapsed caret out of an inline chip after mouse / vertical
 * navigation, and widens a range boundary that cuts into a chip, so the caret
 * can never sit in the middle of a rendered reference. */
function snapCaretOutOfInlineChip() {
  const input = els.input;
  if (!input || composerComposing) return;
  if (document.activeElement !== input) return;
  const value = input.value;
  if (!value || !value.includes("`")) return;
  const start = input.selectionStart ?? 0;
  const end = input.selectionEnd ?? start;
  const chips = inlineChipRanges(value, currentPane());
  if (!chips.length) return;
  if (start !== end) {
    let nextStart = start;
    let nextEnd = end;
    for (const chip of chips) {
      if (chip.end <= nextStart || chip.start >= nextEnd) continue;
      if (chip.start < nextStart) nextStart = chip.start;
      if (chip.end > nextEnd) nextEnd = chip.end;
    }
    if (nextStart !== start || nextEnd !== end) input.setSelectionRange(nextStart, nextEnd);
    return;
  }
  const chip = chips.find((item) => item.start < start && start < item.end);
  if (!chip) return;
  const target = start - chip.start <= chip.end - start ? chip.start : chip.end;
  input.setSelectionRange(target, target);
}

/** Handles Delete / Backspace over a rendered inline chip (a selected file
 * range or a file path reference). A collapsed caret inside or at the far edge
 * of a chip removes the whole chip; a selection that cuts into a chip expands
 * to the whole chip. Returns true when the key was handled. */
function deleteInlineChip(event) {
  if (event.key !== "Backspace" && event.key !== "Delete") return false;
  if (event.isComposing) return false;
  const input = els.input;
  const value = input.value;
  if (!value) return false;
  const pane = currentPane();
  const chips = inlineChipRanges(value, pane);
  if (!chips.length) return false;
  let start = input.selectionStart ?? value.length;
  let end = input.selectionEnd ?? start;
  if (start !== end) {
    // Leave a selection that merely surrounds whole chips to the browser; only
    // a selection cutting into a chip is widened to swallow it entirely.
    let widened = false;
    for (const chip of chips) {
      if (chip.end <= start || chip.start >= end) continue;
      if (chip.start < start) {
        start = chip.start;
        widened = true;
      }
      if (chip.end > end) {
        end = chip.end;
        widened = true;
      }
    }
    if (!widened) return false;
  } else if (event.key === "Backspace") {
    const chip = chips.find((item) => item.start < start && start <= item.end);
    if (!chip) return false;
    start = chip.start;
    end = chip.end;
  } else {
    const chip = chips.find((item) => item.start <= start && start < item.end);
    if (!chip) return false;
    start = chip.start;
    end = chip.end;
  }
  event.preventDefault();
  for (const chip of chips) {
    if (chip.end <= start || chip.start >= end) continue;
    const token = value.slice(chip.start, chip.end);
    archiveInlineRef(pane, token);
  }
  deleteComposerRange(start, end);
  restoreArchivedInlineRefs(pane, input.value);
  input.selectionStart = input.selectionEnd = Math.min(start, input.value.length);
  autoGrow();
  updateMention();
  return true;
}

/** Whether `value` already holds `token` as a complete inline reference.
 * A plain substring test would treat the path token as present inside a
 * selection token for the same file (`path` (line N)). */
function hasInlineRefToken(value, token) {
  const re = new RegExp(INLINE_REF_PATTERN, "g");
  let match;
  while ((match = re.exec(value))) {
    if (match[0] === token) return true;
  }
  return false;
}

/** Inserts one inline reference token at the composer caret (or replaces the
 * selected text), so a file/selection reference renders where the cursor is
 * instead of being appended to a bottom chip bar. Returns whether it was
 * added; a token already present is not duplicated. */
function insertInlineRef(pane, token, selectionText = "") {
  const value = els.input.value;
  if (selectionText && pane) pane.selectionTexts.set(token, selectionText);
  if (hasInlineRefToken(value, token)) {
    els.input.focus();
    return false;
  }
  const start = els.input.selectionStart ?? value.length;
  const end = els.input.selectionEnd ?? start;
  const before = value.slice(0, start);
  const after = value.slice(end);
  const lead = before && !/\s$/.test(before) ? " " : "";
  const tail = after && !/^\s/.test(after) ? " " : "";
  const inserted = lead + token + tail;
  els.input.value = before + inserted + after;
  els.input.selectionStart = els.input.selectionEnd = start + inserted.length;
  autoGrow();
  updateComposerState();
  els.input.focus();
  return true;
}

/** Expands the composer over the whole panel, or restores its resting size.
 * Sending a message always collapses it again. */
function setComposerExpanded(expanded) {
  if (!els.composer) return;
  els.composer.classList.toggle("expanded", expanded);
  els.expandBtn.setAttribute("aria-expanded", String(expanded));
  const label = expanded ? t("composer.collapse") : t("composer.expand");
  els.expandBtn.setAttribute("aria-label", label);
  // SVG elements have no `hidden` property; toggle the attribute itself.
  els.expandIcon.toggleAttribute("hidden", expanded);
  els.collapseIcon.toggleAttribute("hidden", !expanded);
  autoGrow();
  if (expanded) els.input.focus();
}

/** Sends from the composer into the tab on screen: that tab's chat, that tab's
 * agent, its provider, model and thinking level. The other tabs are untouched,
 * and a turn they run keeps running. */
/** Stops the tab's running turn. The page settles the bubble at once (Stop
 * must never look dead, even when the backend already finished and its `done`
 * was missed) and sends both ids so the plugin can still find and kill the
 * right process. */
function stopTurn(pane = currentPane()) {
  if (!pane) return;
  const messageId = pane.runningMessageId || "";
  const pendingId = pane.pending?.tempAssistantId || "";
  post({
    op: "cancel",
    chatId: pane.activeChatId || "",
    messageId: messageId || pendingId,
  });
  const targetId = messageId || pendingId;
  if (targetId) pane.stopping = targetId;
  if (messageId) {
    const target = pane.messages.find((m) => m.id === messageId);
    if (target && target.status === "streaming") {
      target.status = "cancelled";
      if (!target.finishedAt) target.finishedAt = Date.now();
      if (!target.error) target.error = "Stopped.";
      for (const tool of target.tools || []) {
        if (tool.status === "running") tool.status = "done";
      }
      if (target.thinking && target.startedAt) {
        const end = target.firstTextAt || Date.now();
        const span = end - target.startedAt;
        if (span >= 1000) target.thinkingMs = span;
      }
      target._renderRev = (target._renderRev || 0) + 1;
    }
  }
  pane.runningMessageId = null;
  pane.liveUsage = null;
  for (const subagent of pane.subagents || []) {
    if (subagent.status === "running") subagent.status = "completed";
  }
  if (pane.permissionRequests?.length) {
    pane.permissionRequests = [];
    if (pane === shownPane) renderPermissionDialog();
  }
  clearRunningChat(pane.activeChatId || "");
  updateComposerState();
  scheduleRender(true, pane);
  if (pane === shownPane) flushRenderNow(pane);
  renderChatTabs();
  scheduleSnapshotRefresh();
}

/** Sends the composer's text as a turn in the tab on screen. A tab the plugin
 * has not answered for yet has no chat to send into: its turn waits a moment
 * for that answer (`pane.queued`) rather than falling back to another tab's
 * chat. */
function sendMessage() {
  const pane = currentPane();
  if (!pane) return;
  // While this tab's own turn runs, this button is Stop: sending another
  // message would put two turns in one chat.
  if (pane.runningMessageId) {
    stopTurn(pane);
    return;
  }
  const pendingRewrite = pane.pendingRewrite;
  const rewriteFrom = pendingRewrite?.rewriteFrom || "";
  const carryAttachments = pendingRewrite?.carryAttachments || [];
  const { rawText, caret } = composerDraftCaret();
  const attachments = pendingAttachments(pane);
  if (!rawText && !attachments.length && !carryAttachments.length) return;
  if (!pane.agent) {
    toast("warning", t("agent.noneSelected"));
    return;
  }
  // Inline selection chips carry their exact selected code; expand them into
  // the turn the agent receives while the composer showed the compact chip.
  const { text: body, cursor } = expandSelectionRefsWithCursor(rawText, pane, caret);
  const displayBody = attachmentDisplayText(body, attachments);
  // The composer empties at once either way: the text is now the tab's turn.
  closeMention();
  els.input.value = "";
  pane.draft = "";
  pane.attached = [];
  pane.selectionTexts = new Map();
  pane.pathRefs = new Map();
  pane.refHistory = new Map();
  pane.pendingRewrite = null;
  renderFilebar();
  setComposerExpanded(false);
  autoGrow();
  if (!pane.activeChatId || pane.expectChat) {
    // The tab's chat is still on its way (a tab opened a moment ago, or a
    // restored tab whose `tab-chat` answer has not arrived yet). Keep the turn
    // until that answer fills the chat and its own picks; `applyTabChat` sends
    // it then. Sending now would use the placeholder picks and chat id.
    pane.queued = {
      body,
      display: displayBody,
      attachments,
      rewriteFrom,
      carryAttachments,
      cursor,
    };
    return;
  }
  dispatchTurn(pane, body, attachments, displayBody, rewriteFrom, carryAttachments, cursor);
}

/** Whether a turn's attachments (pasted or carried over by an edit) include an
 * image. */
function turnHasImage(attachments, carryAttachments = []) {
  return [...(attachments || []), ...(carryAttachments || [])].some((item) => {
    const kind = String(item?.kind || "");
    const mime = String(item?.mime || "").toLowerCase();
    return kind === "image" || mime.startsWith("image/") || item?.image === true;
  });
}

/** Warns when the chosen model has image input switched off and the content
 * being sent contains images. The turn still goes out; the hint says why the
 * model may not understand the attachments. */
function warnIfImagesUnsupported(pane, attachments, carryAttachments = []) {
  if (!turnHasImage(attachments, carryAttachments)) return;
  const provider = providerFor(pane.agent, pane);
  const model = provider?.models?.find((entry) => entry.name === pane.model);
  if (model && model.images === false) {
    toast("warning", t("composer.imagesUnsupported", { model: model.name }));
  }
}

/** Posts a ready turn and paints it optimistically. `body` already carries the
 * attached file references; `attachments` are pasted image/file bytes for the
 * plugin to materialise and reference by path. */
function dispatchTurn(pane, body, attachments = [], displayBody = body, rewriteFrom = "", carryAttachments = [], cursor = null) {
  warnIfImagesUnsupported(pane, attachments, carryAttachments);
  const message = {
    op: "send",
    text: body,
    // The chat this turn belongs to. Another chat may be mid-turn, so the
    // backend has to know which transcript to write.
    chatId: pane.activeChatId || "",
    agent: pane.agent,
    permission: pane.permission,
    model: pane.model,
    thinking: pane.thinking,
    provider: pane.provider || "",
    apiFormat: pane.apiFormat || "",
  };
  if (typeof cursor === "number") message.cursor = cursor;
  if (attachments.length) message.attachments = attachments;
  if (rewriteFrom) {
    // Editing a question rewrites the branch from that turn: everything from
    // the old question onward disappears in both the page and the backend.
    const index = pane.messages.findIndex((item) => item.id === rewriteFrom && item.role === "user");
    if (index >= 0) pane.messages.splice(index);
    pane.todos = [];
    pane.subagents = [];
    pane.statusTab = "";
    pane.statusOpen = false;
    message.rewriteFrom = rewriteFrom;
    if (pane === shownPane) renderStatusPanel(pane);
  }
  post(message);
  // Show the user's message immediately; `accepted` swaps in the real ids.
  beginLocalTurn(pane, body, attachments, carryAttachments);
  updateComposerState();
  pane.stickToBottom = true;
  renderMessages(false, pane);
  scrollToBottom(true, pane);
}

/** Shows a turn the instant Send is pressed, before the plugin answers: the
 * user's message and an assistant bubble waiting for the first delta. Returns
 * nothing; `accepted` later hands the real ids to these two placeholder
 * entries in the same pane. */
function beginLocalTurn(pane, body, attachments = [], carryAttachments = []) {
  const tempUserId = `local-user-${++pane.seq}`;
  const tempAssistantId = `local-assistant-${pane.seq}`;
  pane.messages.push({
    id: tempUserId,
    role: "user",
    text: body,
    displayText: body,
    attachments: [
      ...localMessageAttachments(attachments),
      ...localMessageAttachments(carryAttachments),
    ],
    status: "done",
  });
  const startedAt = Date.now();
  pane.messages.push({
    id: tempAssistantId,
    role: "assistant",
    text: "",
    thinking: "",
    tools: [],
    segments: [],
    changes: [],
    status: "streaming",
    error: "",
    agent: pane.agent,
    startedAt,
  });
  pane.runningMessageId = tempAssistantId;
  pane.pending = { tempUserId, tempAssistantId };
  // A new turn starts its own clock; the pill keeps the chat's earlier totals.
  pane.liveUsage = null;
  resetLiveRate(pane);
  pane.liveStartedAt = Date.now();
}

// ----------------------------------------------------------- conversation tabs

/** Opens another conversation as another tab. `chatId` names one to show;
 * without it the plugin starts a fresh chat. The new tab copies the picks of
 * the tab on screen, so it opens with the same agent, provider, model,
 * permission and thinking level — and keeps every picker, exactly like the
 * first tab. */
function addTab(chatId = "") {
  const pane = createPane(`tab-${++tabSeq}`);
  const source = shownPane;
  if (source) {
    pane.agent = source.agent;
    pane.provider = source.provider;
    pane.apiFormat = source.apiFormat;
    pane.model = source.model;
    // A fresh conversation starts on the General default permission; a chat
    // opened from history brings its own stored permission in applyTabChat.
    pane.permission = chatId ? source.permission : state.defaultPermission;
    pane.thinking = source.thinking;
  }
  panes.push(pane);
  // A chat this tab was handed already has an id; a fresh one waits for the
  // plugin's answer, exactly as the panel's first tab does.
  if (chatId) {
    pane.chat = { id: chatId, title: "" };
    pane.activeChatId = chatId;
  }
  pane.expectChat = true;
  pane.pendingChatId = chatId || "";
  els.chatTabsRow.hidden = panes.length < 2;
  showPane(pane);
  renderChatTabs();
  // Ask the plugin for the chat; the answer fills the transcript. Asking every
  // time keeps the tab right after the plugin was reclaimed. The picks travel
  // with the request so the fresh chat starts on them instead of the panel's
  // stored defaults, which may be the last change made in another tab.
  post({
    op: "tab-chat",
    tab: pane.id,
    id: chatId,
    replace: "",
    index: panes.indexOf(pane),
    agent: pane.agent,
    permission: pane.permission,
    model: pane.model || "",
    thinking: pane.thinking || "",
  });
  return pane;
}

/** Keeps the history page's list current for a chat the panel is showing or
 * replacing, without waiting for the next snapshot. A chat created by a tab
 * (`tab-chat` with an empty id) only reached the plugin's list, so resetting
 * the tab before a snapshot dropped it from the page's own history. */
function rememberChatMeta(chat, messageCount, updated) {
  if (!chat?.id) return;
  const previous = state.chats.find((item) => item.id === chat.id);
  const meta = {
    id: chat.id,
    title: chat.title || previous?.title || t("chat.new"),
    agent: chat.agent || previous?.agent || "",
    updated: updated || chat.updated || previous?.updated || Math.floor(Date.now() / 1000),
    messages: messageCount ?? previous?.messages ?? 0,
  };
  state.chats = state.chats.filter((item) => item.id !== meta.id);
  state.chats.unshift(meta);
  state.chats.sort((a, b) => (b.updated || 0) - (a.updated || 0));
}

/** Starts a fresh conversation in a tab, in place: the chat it was showing
 * stays in the history list, and the tab's transcript, draft and attachments
 * are cleared for the new one. This is what the header's New chat does — it
 * adds no tab and removes none, so it behaves the same with one tab open or
 * several.
 *
 * When a turn is still running in this tab, ask first: replacing the view
 * would hide the work under way. Confirming stops that turn and starts a new
 * conversation; the stopped turn is saved and stays reachable in history.
 *
 * The tab keeps its picks (agent, model, thinking), because they are the tab's,
 * not the chat's; the fresh conversation's permission starts on the General
 * default. */
async function resetTab(pane) {
  if (!pane) return;
  const running = paneIsRunning(pane);
  if (running) {
    const title = pane.messages.length ? pane.chat?.title?.trim() || t("chat.new") : t("chat.new");
    const ok = await confirmDialog({
      title: t("chat.newRunningTitle"),
      body: t("chat.newRunningBody", { title }),
      confirm: t("chat.newRunningConfirm"),
      cancel: t("dialog.cancel"),
      danger: true,
    });
    if (!ok) return;
  }
  const oldChatId = pane.activeChatId || "";
  // Snapshot the outgoing chat into the list before the tab drops it. A
  // running chat is stopped first so its transcript is final and saved; it is
  // still kept in history either way.
  if (oldChatId && pane.chat) {
    rememberChatMeta(
      { ...pane.chat, agent: pane.agent, updated: Math.floor(Date.now() / 1000) },
      pane.messages.length,
    );
  }
  if (running && oldChatId) post({ op: "cancel", chatId: oldChatId });
  // The first tab's old chat is handled by the `tab-chat` replacement below
  // (`main: true, replace: oldChatId`), which moves it to the background or
  // saves it. Closing it first would promote the next tab into the main slot
  // and then drop that promoted chat from the strip.
  if (oldChatId && pane !== panes[0]) post({ op: "tab-close", id: oldChatId });
  unloadPaneChat(pane);
  // A fresh conversation starts on the General default permission; the tab's
  // other picks (agent, model, thinking) stay as they were.
  pane.permission = state.defaultPermission;
  // The queue belongs to the conversation the tab was showing; a fresh chat
  // starts with an empty one, so a queued turn does not land in a brand-new
  // conversation the reader did not queue it for.
  pane.queue = [];
  if (pane.statusTab === "queue") {
    pane.statusTab = "";
    pane.statusOpen = false;
  }
  // The plugin starts the chat and answers with it; naming the tab keeps the
  // answer here even if the user switches tabs before it arrives. The tab's
  // picks travel with the request, so a fresh chat keeps the agent, provider,
  // model, thinking and permission the tab was showing. The first tab is the
  // panel's own open chat, so a fresh conversation there replaces the main
  // chat instead of waiting in the background.
  post({
    op: "tab-chat",
    tab: pane.id,
    id: "",
    replace: oldChatId,
    main: pane === panes[0],
    index: panes.indexOf(pane),
    agent: pane.agent,
    permission: pane.permission,
    model: pane.model || "",
    thinking: pane.thinking || "",
  });
  pane.expectChat = true;
  pane.pendingChatId = "";
  renderMessages(true, pane);
  if (pane === shownPane) {
    syncControls(pane);
    renderFilebar();
    renderQueue();
    updateComposerState();
    renderHistory();
  }
  renderChatTabs();
}

/** Empties a tab's transcript and conversation without asking the plugin for a
 * new chat.
 *
 * Both "start fresh" and "the chat was deleted" need exactly this: the chat id,
 * the message list, the per-message DOM, the reveal queue and the turn's clock
 * all belong to a conversation that is gone. The old delete paths only sent
 * `tab-close` and left the tab showing the deleted transcript until the next
 * snapshot happened to prune it. */
/** Asks the plugin for a fresh conversation in an extra tab that lost its chat
 * (a deleted chat, or a tab that needs a replacement). The first tab's fresh
 * chat is created by the backend's delete path and arrives in its snapshot. */
function requestFreshTabChat(pane) {
  if (!pane || pane === panes[0] || !panes.includes(pane)) return;
  pane.expectChat = true;
  pane.pendingChatId = "";
  post({
    op: "tab-chat",
    tab: pane.id,
    id: "",
    replace: "",
    index: panes.indexOf(pane),
    agent: pane.agent,
    permission: pane.permission,
    model: pane.model || "",
    thinking: pane.thinking || "",
  });
}

function unloadPaneChat(pane) {
  pane.chat = null;
  pane.activeChatId = null;
  pane.messages = [];
  pane.todos = [];
  pane.subagents = [];
  pane.statusTab = "";
  pane.statusOpen = false;
  pane.pending = null;
  pane.runningMessageId = null;
  pane.liveUsage = null;
  pane.liveStartedAt = 0;
  resetLiveRate(pane);
  pane.nodes.clear();
  pane.draft = "";
  pane.attached = [];
  pane.selectionTexts = new Map();
  pane.pathRefs = new Map();
  pane.refHistory = new Map();
  pane.queued = null;
  pane.queue = [];
  pane.pendingRewrite = null;
  pane.permissionRequests = [];
  pane.expectChat = false;
  pane.pendingChatId = "";
  if (pane === shownPane) {
    els.input.value = "";
    syncInputMirror();
    state.activeChatId = null;
    closeMention();
    renderStatusPanel(pane);
    renderQueue();
    renderPermissionDialog();
  }
  renderMessages(true, pane);
}

/** Whether a turn is running in this tab right now: the one the page started
 * optimistically (`runningMessageId`) or one the plugin reported for the tab's
 * chat (`runningChats`). One definition for the strip, the header spinner and
 * the close warning, so they never disagree about "is this tab working". */
function paneIsRunning(pane) {
  return Boolean(pane.runningMessageId) || runningChats.has(pane.activeChatId);
}

/** Closes a tab. Its turn, if any, keeps running in the background — the
 * history list marks it — and a neighbouring tab comes forward. The last tab
 * is never removed: closing it starts a fresh chat in its place, so there is
 * always one conversation to return to.
 *
 * Closing a tab whose turn still runs asks first: the work is not thrown away
 * (it keeps going behind the history list), but a tab vanishing under a
 * spinner reads as "lost", so the user gets to say whether that is what they
 * meant. Cancel leaves the tab and its turn untouched. */
async function closeTab(pane) {
  if (panes.length === 1) {
    resetTab(pane);
    return;
  }
  if (paneIsRunning(pane)) {
    const title = pane.messages.length ? pane.chat?.title?.trim() || t("chat.new") : t("chat.new");
    const ok = await confirmDialog({
      title: t("chat.closeRunningTitle"),
      body: t("chat.closeRunningBody", { title }),
      confirm: t("chat.closeRunningConfirm"),
    });
    if (!ok) return;
  }
  const index = panes.indexOf(pane);
  pane.root.remove();
  panes.splice(index, 1);
  // The conversation stays reachable in the history list, and a turn it is
  // running keeps running; the plugin keeps it with the background chats.
  if (pane.activeChatId) post({ op: "tab-close", id: pane.activeChatId });
  if (shownPane === pane) {
    shownPane = null;
    showPane(panes[Math.min(index, panes.length - 1)]);
  } else {
    renderChatTabs();
  }
  els.chatTabsRow.hidden = panes.length < 2;
}

/** Selects a tab: its conversation and its picks come on screen. Every pane is
 * mounted all along; only the hidden ones are not shown, so their transcripts
 * keep streaming and folding behind their tabs. Nothing above them changes. */
function showPane(pane) {
  if (!pane) return;
  if (shownPane === pane) {
    renderChatTabs();
    return;
  }
  if (shownPane) {
    // The text being typed belongs to the tab it was typed in.
    shownPane.draft = els.input.value;
    shownPane.root.hidden = true;
  }
  shownPane = pane;
  closeMention();
  // The history list marks the chat that is on screen.
  state.activeChatId = pane.activeChatId;
  pane.root.hidden = false;
  // A background tab defers transcript paints while it is hidden; catch up the
  // DOM the moment it comes on screen.
  if (pane.renderQueued) {
    const forced = pane.renderForce;
    pane.renderQueued = false;
    pane.renderScheduled = false;
    pane.renderForce = false;
    if (pane.renderTimer) {
      clearTimeout(pane.renderTimer);
      pane.renderTimer = 0;
    }
    renderMessages(forced, pane);
  }
  els.input.value = pane.draft || "";
  autoGrow();
  renderFilebar();
  // The queue above the field is this tab's own: a tab behind another keeps
  // its queued turns and shows them again when it comes back on screen.
  renderQueue();
  // The composer's pickers show this tab's choices, not the neighbour's.
  syncControls(pane);
  updateComposerState();
  renderPermissionDialog();
  renderChatTabs();
  scrollToBottom(false, pane);
  updateJumpBtn(pane);
  // Remember which conversation the panel was last showing, so reopening the
  // panel brings this one back.
  post({ op: "tab-focus", id: pane.activeChatId || "" });
  els.input.focus();
}

/** Draws the conversation strip: one entry per open tab, then the "+" that
 * opens another. It appears only with two or more tabs, so one conversation
 * keeps the plain header. A tab names its chat, marks a turn still running
 * behind it, and closes on its own ×. */
function renderChatTabs() {
  // A single conversation keeps the plain header, but its title still belongs
  // in that header — the tab strip is the only other place a conversation is
  // named, and one-tab panels do not show it. An empty conversation leaves the
  // top bar with the icon alone (no generic "Agent GUI" label beside it).
  if (els.appTitle) {
    const single = panes.length === 1 ? panes[0] : null;
    const title = single?.messages.length ? single.chat?.title?.trim() || "" : "";
    els.appTitle.hidden = !title;
    if (els.appTitle.textContent !== title) els.appTitle.textContent = title;
  }
  if (panes.length < 2) {
    hideChatTabTip();
    els.chatTabsRow.hidden = true;
    els.chatTabList.replaceChildren();
    els.chatTabSignature = "";
    return;
  }
  els.chatTabsRow.hidden = false;
  // Every stream poll ends with a render here; rebuilding the strip three times
  // a second would drop keyboard focus off a tab the user is on. Draw it only
  // when something it shows actually changed.
  const signature = JSON.stringify(
    panes.map((pane) => [
      pane.id,
      pane === shownPane,
      pane.messages.length ? pane.chat?.title || "" : "",
      Boolean(pane.runningMessageId || runningChats.has(pane.activeChatId)),
      state.locale || "",
    ]),
  );
  if (signature === els.chatTabSignature) return;
  // The anchor tab is about to be rebuilt; do not leave a stale floating tip
  // orphaned on the body.
  hideChatTabTip();
  els.chatTabSignature = signature;
  els.chatTabList.replaceChildren();
  for (const pane of panes) {
    // A conversation without a message yet shows the current language's
    // "New chat" rather than the English title the plugin stores with it.
    const label = pane.messages.length ? pane.chat?.title?.trim() || t("chat.new") : t("chat.new");
    const tab = document.createElement("div");
    tab.className = `chat-tab${pane === shownPane ? " active" : ""}`;
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-selected", String(pane === shownPane));
    // The whole tab is the switch, not just the text inside it: the padding
    // around the label is part of the target.
    tab.addEventListener("click", () => showPane(pane));
    const button = document.createElement("button");
    button.type = "button";
    button.className = "chat-tab-label";
    button.textContent = label;
    // The strip ellipsizes long conversation names: hovering or focusing the
    // tab opens a floating tip with the complete title instead of waiting for
    // a native title tooltip (which the sandboxed page never shows promptly).
    tab.addEventListener("mouseenter", () => showOptionTip(button, label, "chat-tab-tip"));
    tab.addEventListener("mouseleave", hideOptionTip);
    tab.addEventListener("focusin", () => showOptionTip(button, label, "chat-tab-tip"));
    tab.addEventListener("focusout", hideOptionTip);
    tab.appendChild(button);
    // A turn still running in the conversation behind its tab says so here.
    if (pane.runningMessageId || runningChats.has(pane.activeChatId)) {
      const dot = document.createElement("span");
      dot.className = "history-working";
      dot.setAttribute("aria-label", t("chat.working"));
      dot.innerHTML = ICONS.spinner;
      tab.insertBefore(dot, button);
    }
    const close = document.createElement("button");
    close.type = "button";
    close.className = "chat-tab-close";
    close.setAttribute("aria-label", t("chat.closeTab"));
    close.innerHTML = ICONS.cross;
    close.addEventListener("click", (event) => {
      event.stopPropagation();
      closeTab(pane);
    });
    tab.appendChild(close);
    els.chatTabList.appendChild(tab);
  }
  const add = document.createElement("button");
  add.type = "button";
  add.className = "chat-tab chat-tab-add";
  add.setAttribute("aria-label", t("chat.newTab"));
  add.innerHTML = ICONS.plus;
  add.addEventListener("click", () => addTab());
  els.chatTabList.appendChild(add);
}

/** Shows the chat the plugin answered for a tab, with its transcript. */
function applyTabChat(pane, chat) {
  // A rapid sequence of picks keeps only the newest request's expectation;
  // a stale earlier answer still paints, but must not clear the pending state
  // or dispatch a turn queued for the newer chat.
  const pendingId = pane.pendingChatId || "";
  const matchesPending = !pendingId || pendingId === (chat?.id || "");
  if (matchesPending) {
    pane.expectChat = false;
    pane.pendingChatId = "";
  }
  pane.chat = chatMeta(chat);
  pane.activeChatId = chat?.id || null;
  // A chat opened in a tab joins the history list immediately: the plugin added
  // it on its side, but the page only hears about it on the next snapshot.
  rememberChatMeta(pane.chat, (chat?.messages || []).length, chat?.updated);
  pane.todos = Array.isArray(chat?.todos) ? chat.todos : [];
  pane.subagents = Array.isArray(chat?.subagents) ? chat.subagents : [];
  pane.messages = (chat?.messages || []).map(normalizeMessage);
  pane.pending = null;
  pane.nodes.clear();
  pane.queue = [];
  pane.pendingRewrite = null;
  pane.permissionRequests = [];
  // A restored conversation may still have its turn running; the plugin answers
  // `stream` for it, and the tab's clock follows it.
  const streaming = pane.messages.find((message) => message.status === "streaming");
  pane.runningMessageId = streaming ? streaming.id : null;
  if (streaming && pane.activeChatId) markRunningChat(pane.activeChatId, streaming.id);
  pane.liveUsage = null;
  resetLiveRate(pane);
  pane.liveStartedAt = 0;
  pane.stickToBottom = true;
  // A restored chat brings the picks it was started with; the tab's own are
  // kept for the next turn when the chat names none. Its agent also selects
  // the configuration stored for that agent rather than the previous one's.
  const previousAgent = pane.agent;
  if (chat?.agent) pane.agent = chat.agent;
  if (chat?.permission) pane.permission = chat.permission;
  if (chat?.model) pane.model = chat.model;
  if (chat?.thinking) pane.thinking = chat.thinking;
  if (pane.agent !== previousAgent) {
    pane.provider = state.providers[pane.agent] || "";
    pane.apiFormat = state.apiFormats[pane.agent] || "";
  }
  renderMessages(true, pane);
  scrollToBottom(true, pane);
  if (pane === shownPane) {
    state.activeChatId = pane.activeChatId;
    // The conversation the panel restores on reopen is the one on screen: a tab
    // that just replaced its chat in place (New chat) records the new one, since
    // the previous one is no longer the panel's open chat.
    post({ op: "tab-focus", id: pane.activeChatId || "" });
    closeMention();
    syncControls(pane);
    updateComposerState();
    renderQueue();
    renderPermissionDialog();
    renderHistory();
  }
  renderChatTabs();
  // A send pressed before this answer arrived now has a chat to go into.
  if (pane.queued && pane.activeChatId && !pane.expectChat) {
    const queued = pane.queued;
    pane.queued = null;
    if (typeof queued === "string") dispatchTurn(pane, queued);
    else {
      dispatchTurn(
        pane,
        queued.body,
        queued.attachments || [],
        queued.display || queued.body,
        queued.rewriteFrom || "",
        queued.carryAttachments || [],
        queued.cursor ?? null,
      );
    }
  }
}

/** Inserts text at the caret of the composer (a selection replaces it), used by
 * the editor-selection command and the `@` completion. */
function insertText(text) {
  const start = els.input.selectionStart ?? els.input.value.length;
  const end = els.input.selectionEnd ?? start;
  els.input.value = els.input.value.slice(0, start) + text + els.input.value.slice(end);
  els.input.selectionStart = els.input.selectionEnd = start + text.length;
  els.input.focus();
  autoGrow();
}

/** Inserts composer text from an IDE action. A single path token is shown with
 * the project-relative path (like the other inline chips) while the outgoing
 * turn keeps the absolute path the plugin sent. */
function insertComposeText(text) {
  const pane = currentPane();
  const raw = String(text || "");
  const match = /^`([^`\n]+)`(\s*)$/.exec(raw);
  if (pane && match) {
    const token = registerPathRef(pane, match[1]);
    insertText(token + match[2]);
    return;
  }
  insertText(raw);
}

/** Records a composer-action `seq` and reports whether it is a replay the page
 * has already applied. The plugin re-sends the last action on `ready` until it
 * is acknowledged, so the same stamp can arrive more than once; a stamp at or
 * below the last applied one is a duplicate. Returns `true` to skip it. */
function applyComposeSeq(seq) {
  if (typeof seq !== "number") return false; // unstamped actions (older host) apply once
  if (seq <= state.lastComposeSeq) return true;
  state.lastComposeSeq = seq;
  return false;
}

/** Tells the plugin a composer action was applied, so it stops replaying it. */
function ackCompose(seq) {
  if (typeof seq === "number") post({ op: "attach-ack", seq });
}

/** Inserts the right-clicked file path(s) as inline reference chips at the
 * composer caret; mirrors the `@` completion's route, so a tree "send path"
 * and an `@file` both land as the same styled reference in the draft. */
function attachPaths(paths) {
  const pane = currentPane();
  if (!pane) return;
  let added = false;
  for (const raw of paths) {
    if (typeof raw !== "string") continue;
    const absolute = raw.trim();
    if (!absolute) continue;
    if (insertInlineRef(pane, registerPathRef(pane, absolute))) added = true;
  }
  if (added) renderFilebar();
}

/** Inserts a selected editor range as an inline chip at the composer caret.
 * The chip reads as "file + lines"; the exact selected code travels with it
 * (kept in `pane.selectionTexts`) and is expanded into the outgoing turn. */
function attachSelection(raw) {
  const pane = currentPane();
  if (!pane || !raw || typeof raw.path !== "string") return;
  const path = raw.path.trim();
  const start = Math.trunc(Number(raw.startLine));
  const endRaw = Math.trunc(Number(raw.endLine));
  if (!path || !Number.isFinite(start) || start < 1) return;
  const end = Number.isFinite(endRaw) && endRaw >= start ? endRaw : start;
  const token = registerSelectionRef(pane, path, start, end);
  const selectedText = typeof raw.text === "string" ? raw.text : "";
  insertInlineRef(pane, token, selectedText);
  renderFilebar();
}

const MAX_PASTE_BYTES = 8 * 1024 * 1024;
let attachmentSeq = 0;

/** The pasted image/file entries that need to travel to the plugin as base64. */
function pendingAttachments(pane) {
  return (pane?.attached || [])
    .filter((item) => item.kind === "image" || item.kind === "file")
    .map((item) => {
      let data = item.data || "";
      if (item.kind === "image" && item.dataUrl) {
        const comma = item.dataUrl.indexOf(",");
        data = comma >= 0 ? item.dataUrl.slice(comma + 1) : "";
      }
      return { name: item.name, mime: item.mime, data };
    })
    .filter((item) => item.data);
}

/** A readable line for the optimistic user bubble before the plugin answers. */
function attachmentDisplayText(body, attachments) {
  if (!attachments.length) return body;
  const lines = attachments.map((item) => {
    const label = item.mime.startsWith("image/") ? t("attachments.image") : t("attachments.file");
    return `[${label}: ${item.name}]`;
  });
  return body ? `${body}\n\n${lines.join("\n")}` : lines.join("\n");
}

function attachmentExtension(mime) {
  const type = String(mime || "").toLowerCase();
  if (type.includes("jpeg") || type.includes("jpg")) return "jpg";
  if (type.includes("gif")) return "gif";
  if (type.includes("webp")) return "webp";
  if (type.includes("bmp")) return "bmp";
  if (type.includes("svg")) return "svg";
  return "png";
}

function readAttachmentFile(file) {
  return new Promise((resolve, reject) => {
    if (!file) {
      reject(new Error("empty file"));
      return;
    }
    // Electron/JCEF file objects can carry the real disk path (a copied file
    // from the OS file manager); use it directly as an @-style path chip.
    if (typeof file.path === "string" && file.path.trim()) {
      resolve({ kind: "path", path: file.path.trim() });
      return;
    }
    if (file.size > MAX_PASTE_BYTES) {
      reject(Object.assign(new Error("too large"), { code: "too_large", file }));
      return;
    }
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("read failed"));
    reader.onabort = () => reject(new Error("read aborted"));
    reader.onload = () => {
      const result = String(reader.result || "");
      const mime = file.type || (String(file.name || "").match(/\.png$/i) ? "image/png" : "application/octet-stream");
      if (mime.startsWith("image/")) {
        const comma = result.indexOf(",");
        if (comma < 0 || comma === result.length - 1) {
          reject(new Error("read failed"));
          return;
        }
        resolve({
          kind: "image",
          id: `att-${++attachmentSeq}`,
          name: file.name || `pasted-image-${Date.now()}.${attachmentExtension(mime)}`,
          mime,
          dataUrl: result,
          size: file.size,
        });
        return;
      }
      const comma = result.indexOf(",");
      const data = comma >= 0 ? result.slice(comma + 1) : result;
      if (!data) {
        reject(new Error("read failed"));
        return;
      }
      resolve({
        kind: "file",
        id: `att-${++attachmentSeq}`,
        name: file.name || `pasted-file-${Date.now()}`,
        mime,
        data,
        size: file.size,
      });
    };
    reader.readAsDataURL(file);
  });
}

/** Reads pasted/dropped browser files into attachments on the tab on screen. */
async function attachFiles(files) {
  const pane = currentPane();
  if (!pane) return;
  const list = Array.from(files || []).filter(Boolean);
  for (const file of list) {
    try {
      const attachment = await readAttachmentFile(file);
      if (currentPane() !== pane) break;
      if (attachment.kind === "path") {
        insertInlineRef(pane, registerPathRef(pane, attachment.path));
        continue;
      }
      // A pasted image/file is not a project path: keep it only while its bytes
      // stay in the draft; sending clears the list like any other attachment.
      pane.attached.push(attachment);
    } catch (error) {
      if (error?.code === "too_large") {
        toast("error", t("attachments.tooLarge", { name: error.file?.name || "file" }));
      } else {
        toast("error", t("attachments.readFailed", { name: file.name || "file" }));
      }
    }
  }
  if (currentPane() === pane) {
    renderFilebar();
    updateComposerState();
    els.input.focus();
  }
}

/** Turns `file:///C:/x` URIs into local paths; returns [] unless every token
 * is such a URI, so ordinary pasted text is never hijacked. */
function fileUrisToPaths(text) {
  const trimmed = String(text || "").trim();
  if (!trimmed || !/^file:\/\//i.test(trimmed)) return [];
  const tokens = trimmed.split(/\s+/).filter(Boolean);
  const paths = [];
  for (const token of tokens) {
    if (!/^file:\/\//i.test(token)) return [];
    try {
      const url = new URL(token);
      let path = decodeURIComponent(url.pathname || "");
      if (/^\/[A-Za-z]:/.test(path)) {
        path = path.slice(1).replace(/\//g, "\\");
      }
      if (!path) return [];
      paths.push(path);
    } catch {
      return [];
    }
  }
  return paths;
}

/** Composer paste: images and files from the clipboard become attachments,
 * file:// URI lists become path chips, and ordinary text pastes normally. */
function handleComposerPaste(event) {
  const clipboard = event.clipboardData;
  let files = [];
  if (clipboard) {
    if (clipboard.files && clipboard.files.length) files = Array.from(clipboard.files);
    else if (clipboard.items) {
      for (const item of clipboard.items) {
        if (item.kind === "file") {
          const file = item.getAsFile();
          if (file) files.push(file);
        }
      }
    }
  }
  if (files.length) {
    event.preventDefault();
    void attachFiles(files);
    return;
  }
  if (clipboard) {
    const text = clipboard.getData("text/plain") || clipboard.getData("text/uri-list") || "";
    const paths = fileUrisToPaths(text);
    if (paths.length) {
      event.preventDefault();
      attachPaths(paths);
      return;
    }
    if (text) return; // ordinary text: let the textarea handle it
  }
  // A sandboxed web view can expose an empty clipboardData for an image paste;
  // the async Clipboard API is the fallback when the host grants `clipboard`.
  if (navigator.clipboard && typeof navigator.clipboard.read === "function") {
    event.preventDefault();
    navigator.clipboard
      .read()
      .then(async (items) => {
        for (const item of items || []) {
          for (const type of item.types || []) {
            if (!type.startsWith("image/")) continue;
            const blob = await item.getType(type);
            const file = new File(
              [blob],
              `pasted-image-${Date.now()}.${attachmentExtension(type)}`,
              { type },
            );
            await attachFiles([file]);
          }
        }
      })
      .catch(() => {});
  }
}

/** The open image-preview overlay, if any (one at a time). */
let imagePreview = null;

/** Shows a pasted image from the composer large on a dimmed backdrop. Escape,
 * the close button or a click on the backdrop dismisses it. */
function openImagePreview(item) {
  if (!item?.dataUrl) return;
  closeImagePreview();
  const overlay = document.createElement("div");
  overlay.className = "image-preview-overlay";
  overlay.setAttribute("role", "dialog");
  overlay.setAttribute("aria-modal", "true");
  overlay.setAttribute("aria-label", item.name || t("attachments.image"));
  const img = document.createElement("img");
  img.className = "image-preview-img";
  img.src = item.dataUrl;
  img.alt = item.name || t("attachments.image");
  const close = document.createElement("button");
  close.type = "button";
  close.className = "image-preview-close";
  close.setAttribute("aria-label", t("attachments.closePreview"));
  close.innerHTML = ICONS.cross;
  overlay.append(img, close);
  const onKey = (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeImagePreview();
    }
  };
  overlay.addEventListener("mousedown", (event) => {
    if (event.target === overlay) closeImagePreview();
  });
  close.addEventListener("click", closeImagePreview);
  document.addEventListener("keydown", onKey, true);
  document.body.appendChild(overlay);
  imagePreview = { overlay, onKey };
  close.focus();
}

function closeImagePreview() {
  if (!imagePreview) return;
  const { overlay, onKey } = imagePreview;
  imagePreview = null;
  document.removeEventListener("keydown", onKey, true);
  overlay.remove();
}

/** Paints the pasted/dropped image and file attachments of the tab on screen.
 * File and selection references are inline chips in the field itself, so they
 * are not repeated here; only byte attachments need a bar above the toolbar. */
function renderFilebar() {
  const pane = currentPane();
  const attached = pane?.attached || [];
  els.filebar.replaceChildren();
  els.filebar.hidden = attached.length === 0;
  attached.forEach((item, index) => {
    const chip = document.createElement("span");
    chip.className = "file-chip";
    if (item.kind === "image") {
      chip.classList.add("image");
      const preview = document.createElement("button");
      preview.type = "button";
      preview.className = "file-chip-preview";
      preview.setAttribute("aria-label", t("attachments.preview"));
      const thumb = document.createElement("img");
      thumb.className = "file-chip-thumb";
      thumb.src = item.dataUrl || "";
      thumb.alt = item.name || "";
      preview.appendChild(thumb);
      preview.addEventListener("click", () => openImagePreview(item));
      chip.appendChild(preview);
      const label = document.createElement("span");
      label.textContent = item.name || t("attachments.image");
      chip.appendChild(label);
    } else {
      chip.classList.add("file");
      const label = document.createElement("span");
      label.textContent = item.name || t("attachments.file");
      chip.appendChild(label);
    }
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = "×";
    remove.setAttribute("aria-label", t("attachments.remove"));
    remove.addEventListener("click", () => {
      attached.splice(index, 1);
      renderFilebar();
    });
    chip.appendChild(remove);
    els.filebar.appendChild(chip);
  });
}

/** Repaints the status panel when the queue changes: the queued-next list is
 * one of its tabs now, with the same edit/delete actions per row. */
function renderQueue() {
  renderStatusPanel(currentPane());
}

/** Puts a queued turn back in the field for editing and drops it from the queue.
 * If the tab's turn has since ended, the edited text is sent when the reader
 * presses Enter — the field is the ordinary composer at that point. */
function editQueued(pane, index) {
  const item = pane.queue[index];
  if (!item) return;
  pane.queue.splice(index, 1);
  // Editing a queued branch rewrite keeps its rewrite target and carried
  // attachments with the draft so the next send/enqueue still replaces the old
  // branch instead of becoming a new turn and dropping its files.
  pane.pendingRewrite = item.rewriteFrom
    ? {
        rewriteFrom: item.rewriteFrom,
        carryAttachments: (item.carryAttachments || []).map((attachment) => ({ ...attachment })),
      }
    : null;
  // Restore the compact draft (with inline chips) and the selected text the
  // chips expand to, so editing a queued turn does not turn it into raw code.
  // Merge rather than replace: the composer may already hold chips of its own.
  if (item.selectionTexts instanceof Map) {
    for (const [token, text] of item.selectionTexts) pane.selectionTexts.set(token, text);
  }
  if (item.pathRefs instanceof Map) {
    for (const [token, outgoing] of item.pathRefs) pane.pathRefs.set(token, outgoing);
  }
  insertText(item.raw ?? item.text);
  // Put any pasted image/file back in the draft too, so editing a queued
  // message does not drop its attachments.
  for (const attachment of item.attachments || []) {
    if (attachment.mime && attachment.mime.startsWith("image/")) {
      pane.attached.push({
        kind: "image",
        id: `att-${++attachmentSeq}`,
        name: attachment.name,
        mime: attachment.mime,
        dataUrl: `data:${attachment.mime};base64,${attachment.data}`,
      });
    } else if (attachment.data) {
      pane.attached.push({
        kind: "file",
        id: `att-${++attachmentSeq}`,
        name: attachment.name,
        mime: attachment.mime || "application/octet-stream",
        data: attachment.data,
      });
    }
  }
  renderFilebar();
  autoGrow();
  renderQueue();
  els.input.focus();
}

/** Deletes one queued turn, after one confirmation. */
async function deleteQueued(pane, index) {
  const item = pane.queue[index];
  if (!item) return;
  const ok = await confirmDialog({
    title: t("queue.delete"),
    body: t("queue.deleteConfirm", { text: item.text }),
    confirm: t("queue.delete"),
    danger: true,
  });
  if (!ok) return;
  // The queue may have drained while the dialog was open: remove the entry by
  // its own id, not the index it had before awaiting.
  const at = pane.queue.findIndex((entry) => entry.id === item.id);
  if (at >= 0) pane.queue.splice(at, 1);
  if (pane === currentPane()) renderQueue();
}

/** Queues the composer's text for this tab instead of sending it: used while the
 * tab's own turn still runs. The composer empties; the queue shows the line with
 * its edit/delete actions. */
function enqueueMessage(pane) {
  const pendingRewrite = pane.pendingRewrite;
  const rewriteFrom = pendingRewrite?.rewriteFrom || "";
  const carryAttachments = pendingRewrite?.carryAttachments || [];
  const { rawText, caret } = composerDraftCaret();
  const attachments = pendingAttachments(pane);
  if (!rawText && !attachments.length && !carryAttachments.length) return;
  if (!pane.agent) {
    toast("warning", t("agent.noneSelected"));
    return;
  }
  const { text: body, cursor } = expandSelectionRefsWithCursor(rawText, pane, caret);
  const display = attachmentDisplayText(body, attachments);
  pane.queue.push({
    id: `${pane.id}-q${++pane.seq}`,
    text: body,
    raw: rawText,
    cursor,
    selectionTexts: new Map(pane.selectionTexts),
    pathRefs: new Map(pane.pathRefs),
    display: display || attachmentDisplayText("", carryAttachments),
    attachments,
    ...(rewriteFrom ? { rewriteFrom, carryAttachments } : {}),
  });
  els.input.value = "";
  pane.draft = "";
  pane.attached = [];
  pane.selectionTexts = new Map();
  pane.pathRefs = new Map();
  pane.refHistory = new Map();
  pane.pendingRewrite = null;
  renderFilebar();
  setComposerExpanded(false);
  autoGrow();
  if (pane === currentPane()) renderQueue();
}

/** Sends the next queued turn once a tab's own turn has finished. Called from
 * `handleDone` (and `accepted`, when a placeholder turn has no chat yet): as each
 * queued turn ends, the next is sent, so the queue drains one at a time. A turn
 * only fires when the tab has a chat and is not running. */
function drainQueue(pane) {
  if (!pane || pane.runningMessageId || !pane.activeChatId) return;
  const next = pane.queue.shift();
  if (!next) return;
  if (pane === currentPane()) renderQueue();
  dispatchTurn(pane, next.text, next.attachments || [], next.display || next.text, next.rewriteFrom || "", next.carryAttachments || [], next.cursor ?? null);
}

function relativePath(path) {
  if (state.project && path.startsWith(state.project)) {
    return path.slice(state.project.length).replace(/^[\\/]/, "");
  }
  return path;
}

/** Loads the project file list used both by @-mentions and by path-link
 * verification. `refresh` re-scans the project after a turn may have created
 * or deleted files. */
function requestProjectFiles(refresh = false) {
  if (!state.project) return;
  if (!refresh && state.filesPending) return;
  state.filesPending = true;
  post({ op: "files", refresh: refresh === true });
}

/** Coalesces refresh requests after a burst of finished turns/reverts into one
 * project scan instead of one scan per event. */
function scheduleProjectFilesRefresh(delay = 350) {
  if (!state.project) return;
  if (state.filesRefreshTimer) clearTimeout(state.filesRefreshTimer);
  state.filesRefreshTimer = setTimeout(() => {
    state.filesRefreshTimer = 0;
    requestProjectFiles(true);
  }, delay);
}

/** Whether a finished turn could have created or deleted files. A text-only
 * answer touched nothing on disk, so the file list need not be rescanned. */
function turnMayChangeFiles(message) {
  if (!message.messageId) return true;
  for (const pane of panes) {
    const target = pane.messages.find((m) => m.id === message.messageId);
    if (!target) continue;
    return (target.changes || []).length > 0 || (target.tools || []).length > 0;
  }
  return true;
}

/** Lower-case basenames of changed paths: a rendered reference can only change
 * clickability if its text mentions one of the path's own segments. */
function changedPathNeedles(added, removed) {
  const needles = new Set();
  for (const key of [...(added || []), ...(removed || [])]) {
    const base = String(key || "").split("/").filter(Boolean).pop() || "";
    if (base) needles.add(base.toLowerCase());
  }
  return [...needles];
}

function messageMentionsAnyPath(message, needles) {
  const parts = [message.text, message.thinking, message.error];
  for (const seg of message.segments || []) parts.push(seg.text);
  for (const tool of message.tools || []) parts.push(tool.name, tool.input, tool.output);
  for (const change of message.changes || []) parts.push(change.path);
  for (const attachment of message.attachments || []) parts.push(attachment.path, attachment.name);
  const haystack = parts.filter(Boolean).join("\n").toLowerCase();
  return needles.some((needle) => mentionsPathNeedle(haystack, needle));
}

/** Whether `needle` appears as a path segment rather than inside a longer word
 * (`repo` must not match `repository`). False positives only repaint an
 * unchanged message; false negatives would leave a stale link. */
function mentionsPathNeedle(haystack, needle) {
  const join = /[A-Za-z0-9_-]/;
  let from = 0;
  while (true) {
    const at = haystack.indexOf(needle, from);
    if (at < 0) return false;
    const before = haystack[at - 1] || "";
    const after = haystack[at + needle.length] || "";
    if (!join.test(before) && !join.test(after)) return true;
    from = at + 1;
  }
}

/** Rebuilds only the message nodes whose rendered references may have changed
 * with the file list, so untouched messages keep their folds, selections and
 * any in-progress edit. */
function rebuildPathDependentRendering(added, removed) {
  const needles = changedPathNeedles(added, removed);
  if (!needles.length) return;
  for (const pane of panes) {
    let removedAny = false;
    for (const message of pane.messages) {
      const node = pane.nodes.get(message.id);
      if (!node || node.editing) continue;
      if (!messageMentionsAnyPath(message, needles)) continue;
      node.wrap.remove();
      pane.nodes.delete(message.id);
      removedAny = true;
    }
    if (removedAny) renderMessages(false, pane);
  }
}

/** Degraded mode (file list truncated or failed) flips every plausible path
 * between plain text and a link at once, so the transcript is rebuilt whole;
 * in-progress edits are kept alive. */
function rebuildAllPathRendering() {
  for (const pane of panes) {
    for (const [id, node] of [...pane.nodes]) {
      if (node.editing) continue;
      node.wrap.remove();
      pane.nodes.delete(id);
    }
    renderMessages(true, pane);
  }
}

// ---------------------------------------------------------------- @mentions

function updateMention() {
  const value = els.input.value;
  const caret = els.input.selectionStart ?? value.length;
  const before = value.slice(0, caret);
  const match = /(^|\s)@([^\s@]*)$/.exec(before);
  if (!match) {
    closeMention();
    return;
  }
  const query = match[2].toLowerCase();
  if (!state.files) {
    state.files = [];
    requestProjectFiles(false);
  }
  const all = state.files || [];
  const matches = [];
  for (const file of all) {
    const rel = relativePath(file);
    if (rel.toLowerCase().includes(query)) matches.push(rel);
    if (matches.length >= 60) break;
  }
  state.mention = { open: true, query, items: matches, index: 0 };
  renderMention();
}

function renderMention() {
  const { open, items, index } = state.mention;
  els.mention.hidden = !open;
  if (!open) return;
  els.mentionList.innerHTML = "";
  if (!items.length) {
    els.mentionList.innerHTML = '<div class="mention-empty">No matching files.</div>';
    return;
  }
  items.slice(0, 60).forEach((rel, n) => {
    const item = document.createElement("div");
    item.className = `mention-item${n === index ? " active" : ""}`;
    item.setAttribute("role", "option");
    const slash = rel.lastIndexOf("/");
    if (slash > 0) {
      item.innerHTML = `<span class="m-dir">${escapeHtml(rel.slice(0, slash + 1))}</span>${escapeHtml(rel.slice(slash + 1))}`;
    } else {
      item.textContent = rel;
    }
    item.addEventListener("mousedown", (event) => {
      event.preventDefault();
      chooseMention(n);
    });
    els.mentionList.appendChild(item);
  });
  els.mentionList.children[index]?.scrollIntoView({ block: "nearest" });
}

function chooseMention(index) {
  const rel = state.mention.items[index];
  if (!rel) return;
  const value = els.input.value;
  const caret = els.input.selectionStart ?? value.length;
  const at = value.slice(0, caret).lastIndexOf("@");
  if (at < 0) {
    closeMention();
    return;
  }
  const absolute = state.project ? `${state.project.replace(/[\\/]$/, "")}/${rel}` : rel;
  const pane = currentPane();
  const token = pane ? registerPathRef(pane, absolute) : pathRefToken(absolute);
  const after = value.slice(caret);
  const inserted = token + (after && !/^\s/.test(after) ? " " : "");
  els.input.value = value.slice(0, at) + inserted + after;
  const pos = at + inserted.length;
  els.input.selectionStart = els.input.selectionEnd = pos;
  closeMention();
  autoGrow();
  els.input.focus();
}

function closeMention() {
  if (!state.mention.open) return;
  state.mention = { open: false, query: "", items: [], index: 0 };
  els.mention.hidden = true;
}

// ---------------------------------------------------------------- misc UI

/** Every transient message — info, warning or error — uses the same card:
 * a level-tinted icon and border, the text, and a dismiss button. The card
 * pauses its own timer while hovered so long messages can be read. */
function toast(level, text) {
  const kind = level === "warning" || level === "error" ? level : "info";
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.setAttribute("role", kind === "error" ? "alert" : "status");
  const icon = document.createElement("span");
  icon.className = "toast-icon";
  icon.setAttribute("aria-hidden", "true");
  icon.innerHTML = ICONS[kind];
  el.appendChild(icon);
  const body = document.createElement("span");
  body.className = "toast-text";
  body.textContent = text;
  el.appendChild(body);
  // Every toast can be dismissed: a long error (a package that does not
  // exist, a failed install) otherwise sits on screen until its timer runs.
  const close = document.createElement("button");
  close.className = "toast-close";
  close.type = "button";
  close.setAttribute("aria-label", t("banner.close"));
  close.innerHTML = ICONS.cross;
  el.appendChild(close);
  let timer = 0;
  const remove = () => {
    if (!el.isConnected) return;
    clearTimeout(timer);
    el.classList.add("leaving");
    setTimeout(() => el.remove(), 180);
  };
  const arm = (delay) => {
    clearTimeout(timer);
    timer = setTimeout(remove, delay);
  };
  close.addEventListener("click", remove);
  el.addEventListener("mouseenter", () => clearTimeout(timer));
  el.addEventListener("mouseleave", () => arm(kind === "error" ? 4000 : 2500));
  els.toasts.appendChild(el);
  arm(kind === "error" ? 9000 : 4200);
}

function showBanner(text, isError) {
  if (!text) {
    els.banner.hidden = true;
    els.bannerText.textContent = "";
    return;
  }
  els.banner.hidden = false;
  els.banner.className = `banner${isError ? " error" : ""}`;
  els.bannerText.textContent = text;
}

// History and settings are pages of their own, with the same header as the
// chat; one full page covers the panel at a time.
function openPage(which) {
  closePages();
  if (which === "history") {
    // Draw the list on open, so a chat deleted or renamed since the last
    // render is not carried over. Selection starts off: entering it is a
    // deliberate gesture, not the state a visit lands in.
    state.historySelecting = false;
    state.historySelected.clear();
    if (els.historySelect) {
      els.historySelect.classList.remove("active");
      els.historySelect.setAttribute("aria-pressed", "false");
    }
    // Show the page first: the list skips its own DOM work while the page is
    // hidden, so it must be visible before the paint is asked for.
    els.history.hidden = false;
    renderHistory(true);
  }
  if (which === "settings") openSettings();
}

function closePages() {
  els.history.hidden = true;
  // Leaving the page leaves selection mode too, so returning to the history
  // never shows a half-made selection the reader had moved on from.
  state.historySelecting = false;
  state.historySelected.clear();
  closeSettings();
}

// ------------------------------------------------------------- agent menu

function openAgentMenu() {
  state.agentMenuOpen = true;
  els.comboPicker?.close?.();
  closeOpenDropdown();
  renderAgentMenu();
  // Pick up an agent installed after the panel opened.
  probeAgentsSilently();
}

/** Asks the plugin to re-probe agents whose state may be stale, without
 * showing a refresh spinner; the answer arrives as an `agents` message. */
function probeAgentsSilently(agent = "") {
  if (!state.ready) return;
  const message = { op: "refresh-agents", silent: true };
  if (agent) message.agent = agent;
  post(message);
}

function closeAgentMenu() {
  state.agentMenuOpen = false;
  els.agentMenu.hidden = true;
}

function renderAgentMenu() {
  if (!state.agentMenuOpen) return;
  els.agentMenu.innerHTML = "";
  els.agentMenu.hidden = false;
  // The menu's top row refreshes the probes. Versions are cached, so this is
  // the only place the picker re-checks them.
  const head = document.createElement("div");
  head.className = "popover-head";
  const headLabel = document.createElement("span");
  headLabel.className = "popover-head-label";
  headLabel.textContent = t("agent.manageShort");
  const refresh = document.createElement("button");
  refresh.type = "button";
  refresh.className = "mini-btn";
  refresh.textContent = t("agent.refresh");
  refresh.addEventListener("click", (event) => {
    event.stopPropagation();
    post({ op: "refresh-agents" });
  });
  head.append(headLabel, refresh);
  els.agentMenu.appendChild(head);
  // Only agents that are actually installed are offered here. The picker is
  // where you choose who answers the next message, so a CLI that is not
  // installed — or whose probe has not confirmed an install — has no place in
  // it; the management page is where those are installed and re-approved, and
  // a link at the bottom opens it. (An earlier filter kept `checking` and
  // `denied` rows, so an agent missing from a fresh detection cache, such as
  // a newly registered Pi or ZCode, sat in the picker as "Checking…" forever.)
  const usable = orderedAgents().filter((entry) => entry.installed && !entry.denied);
  if (!usable.length) {
    const empty = document.createElement("div");
    empty.className = "popover-empty";
    empty.textContent = t("agent.noInstalled");
    els.agentMenu.appendChild(empty);
  }
  for (const entry of usable) {
    const item = document.createElement("button");
    item.type = "button";
    item.className = `popover-item${entry.id === state.agent ? " active" : ""}`;
    item.setAttribute("role", "option");
    item.setAttribute("aria-selected", String(entry.id === state.agent));
    const icon = document.createElement("span");
    icon.className = `agent-icon${entry.installed || entry.denied ? "" : " missing"}`;
    icon.innerHTML = agentIcon(entry.id);
    const label = document.createElement("span");
    label.className = "popover-label";
    label.textContent = entry.label;
    const meta = document.createElement("span");
    meta.className = "popover-meta";
    meta.textContent = entry.checking
      ? t("agent.checking")
      : entry.installed
        ? agentVersionText(entry)
        : t("agent.needsApproval");
    item.append(icon, label, meta);
    item.addEventListener("click", () => {
      closeAgentMenu();
      selectAgent(entry.id);
    });
    els.agentMenu.appendChild(item);
  }
  // Missing agents stay reachable in one click: this is the path to install
  // one, without hunting for the settings button.
  const manage = document.createElement("button");
  manage.type = "button";
  manage.className = "popover-foot";
  manage.textContent = t("agent.manage");
  manage.addEventListener("click", () => {
    closeAgentMenu();
    openSettings();
  });
  els.agentMenu.appendChild(manage);
}

// ------------------------------------------------------------- settings page

function openSettings() {
  state.settingsOpen = true;
  // Show the page before painting its lists: both skip their DOM work while the
  // page is hidden. Only the section on screen is drawn (see
  // `switchSettingsTab`), so opening settings builds just the agents list.
  els.settings.hidden = false;
  switchSettingsTab("agents");
  // The agent states may have changed while the panel was covered (an install
  // or a permission granted in Settings › Plugins): re-probe the ones not
  // known to be installed silently, so the list catches up by itself.
  probeAgentsSilently();
  // Versions come from the plugin's persisted cache (delivered with the
  // snapshot). Only agents that have no cached list at all ask the backend
  // for one, and that fetch happens in the background.
  for (const agent of state.agents) {
    if (agent.managed !== false && !state.versionChoices[agent.id]?.length) loadVersions(agent.id);
  }
}

function closeSettings() {
  if (!state.settingsOpen) return;
  state.settingsOpen = false;
  els.settings.hidden = true;
  // The edit page lives one level under settings, so leaving settings leaves
  // it too: a later visit starts from the list, not a half-edited draft.
  closeProviderForm();
}

/** Writes text to the clipboard. The async Clipboard API needs the document
 * focused and an IDE grant; when either is missing (a webview that has just
 * been re-shown, a host without the permission) the old execCommand path still
 * works for a user click, so copying never silently fails. */
async function writeClipboard(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return legacyCopy(text);
  }
}

function legacyCopy(text) {
  const area = document.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.select();
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  }
  area.remove();
  return ok;
}

async function copyText(text, button, iconOnly = false) {
  try {
    const ok = await writeClipboard(text);
    if (!ok) throw new Error("copy failed");
    if (iconOnly) {
      // An icon-only affordance can't swap its label: flash a check instead.
      const original = button.innerHTML;
      button.innerHTML = ICONS.check;
      button.classList.add("copied");
      setTimeout(() => {
        button.innerHTML = original;
        button.classList.remove("copied");
      }, 1200);
      return;
    }
    const label = button.textContent;
    button.textContent = t("msg.copied");
    setTimeout(() => (button.textContent = label), 1200);
  } catch {
    toast("error", t("msg.copyFailed"));
  }
}

// ---------------------------------------------------------------- wiring

els.input.addEventListener("input", () => {
  pruneStaleInlineRefs(currentPane(), els.input.value);
  autoGrow();
  updateMention();
});
els.input.addEventListener("scroll", syncInputMirror);
els.input.addEventListener("compositionstart", () => {
  composerComposing = true;
});
els.input.addEventListener("compositionend", () => {
  composerComposing = false;
  snapCaretOutOfInlineChip();
});
els.input.addEventListener("keyup", snapCaretOutOfInlineChip);
els.input.addEventListener("mouseup", snapCaretOutOfInlineChip);
document.addEventListener("selectionchange", snapCaretOutOfInlineChip);
els.input.addEventListener("paste", handleComposerPaste);
els.input.addEventListener("dragover", (event) => {
  if (event.dataTransfer && Array.from(event.dataTransfer.types || []).includes("Files")) {
    event.preventDefault();
    event.dataTransfer.dropEffect = "copy";
  }
});
els.input.addEventListener("drop", (event) => {
  const files = event.dataTransfer?.files;
  if (files && files.length) {
    event.preventDefault();
    void attachFiles(Array.from(files));
  }
});

els.input.addEventListener("keydown", (event) => {
  if (state.mention.open && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
    event.preventDefault();
    const count = Math.min(state.mention.items.length, 60);
    if (!count) return;
    const delta = event.key === "ArrowDown" ? 1 : -1;
    state.mention.index = (state.mention.index + delta + count) % count;
    renderMention();
    return;
  }
  if (state.mention.open && (event.key === "Enter" || event.key === "Tab")) {
    event.preventDefault();
    chooseMention(state.mention.index);
    return;
  }
  if (state.mention.open && event.key === "Escape") {
    event.preventDefault();
    closeMention();
    return;
  }
  if (moveCaretAcrossInlineChip(event)) return;
  if (deleteInlineChip(event)) return;
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    // While this tab's own turn runs, Enter queues the text instead of sending
    // it (the button is Stop then, and Stop is a deliberate click). The queue
    // sends each line on its own as the turn ends, so nothing typed is lost.
    const pane = currentPane();
    if (pane?.runningMessageId) {
      enqueueMessage(pane);
      return;
    }
    sendMessage();
  }
});

els.send.addEventListener("click", sendMessage);
// Scrolling the conversation strip moves its tabs out from under the floating
// title tip; hide it rather than leave it pointing at an old position.
els.chatTabsRow?.addEventListener("scroll", hideChatTabTip, { passive: true });
els.expandBtn?.addEventListener("click", () => {
  setComposerExpanded(!els.composer.classList.contains("expanded"));
});
els.permissionAllowOnce?.addEventListener("click", () => answerPermission("allow-once"));
els.permissionAllowSession?.addEventListener("click", () => answerPermission("allow-session"));
els.permissionAllowProject?.addEventListener("click", () => answerPermission("allow-project"));
els.permissionDeny?.addEventListener("click", () => answerPermission("deny"));
// New chat replaces the conversation in the tab on screen with a fresh one
// (the plugin starts it and answers with a snapshot), leaving other tabs as
// they are. Another tab is the + in the strip, or the header's tab button.
$("new-btn").addEventListener("click", () => {
  const pane = currentPane();
  if (pane) resetTab(pane);
});
// Another conversation, as another tab beside this one (the shape the settings
// page switches between its tabs with). Every press adds a tab: the strip and
// the header button both stay a way to open more.
$("new-tab-btn").addEventListener("click", () => addTab());
$("history-btn").addEventListener("click", () => openPage("history"));
$("settings-btn").addEventListener("click", () => openPage("settings"));
// "Refresh everything" lives in the settings header: it re-probes the CLIs and
// re-fetches every published version list in one click.
els.refreshAll?.addEventListener("click", () => {
  const button = els.refreshAll;
  if (state.jobAgent || state.jobStarting || state.refreshAllRunning) return;
  state.refreshAllRunning = true;
  button.disabled = true;
  post({ op: "refresh-agents" });
  for (const agent of state.agents) {
    if (agent.managed !== false) {
      delete state.versionErrors[agent.id];
      delete state.versionLoaded[agent.id];
      delete state.versionsRequested[agent.id];
      state.versionRefreshing[agent.id] = true;
    }
  }
  renderAgentList();
  for (const agent of state.agents) {
    if (agent.managed !== false) {
      post({ op: "versions", agent: agent.id, refresh: true });
      watchVersionRefresh(agent.id);
    }
  }
  // The spinner on the header button ends when the last list answers.
  if (state.agents.some((agent) => agent.managed !== false)) watchAllRefreshes(button);
  else {
    state.refreshAllRunning = false;
    button.disabled = Boolean(state.jobAgent || state.jobStarting);
  }
});

/** Re-enables the header's refresh button once every version list has
 * answered (or the fallback window closes), without polling the DOM. */
function watchAllRefreshes(button) {
  const started = Date.now();
  const timer = setInterval(() => {
    const stillRunning = Object.keys(state.versionRefreshing).filter((id) => state.versionRefreshing[id]).length;
    const done = stillRunning === 0 || Date.now() - started > 20000;
    if (!done) return;
    clearInterval(timer);
    state.refreshAllRunning = false;
    button.disabled = Boolean(state.jobAgent || state.jobStarting);
  }, 400);
}
// The history page repeats the panel's "new chat" action in its own toolbar,
// so starting a chat does not first mean going back.
$("history-new").addEventListener("click", () => {
  closePages();
  // Same rule as the header's New chat: the tab on screen starts a fresh
  // conversation in place, so opening it from the history page does not
  // strand the user on a different tab.
  const pane = currentPane();
  if (pane) resetTab(pane);
});
$("history-close").addEventListener("click", closePages);
// The history page's batch actions: the select toggle enters selection mode,
// and the delete acts on every ticked row (asking once).
els.historySelect?.addEventListener("click", () => setHistorySelecting(!state.historySelecting));
els.historyDeleteSelected?.addEventListener("click", deleteSelectedChats);
$("settings-back").addEventListener("click", closePages);
els.bannerClose.addEventListener("click", () => showBanner(""));
// The icon rail selects a section. It is a tablist with one tab stop: Tab
// reaches the lit item, the arrow keys walk the rail, Enter/Space activate.
for (const section of SETTINGS_SECTIONS) {
  const nav = section.nav();
  nav?.addEventListener("click", () => switchSettingsTab(section.id));
  nav?.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowRight") {
      event.preventDefault();
      stepSettingsSection(1);
    } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
      event.preventDefault();
      stepSettingsSection(-1);
    } else if (event.key === "Home") {
      event.preventDefault();
      switchSettingsTab(SETTINGS_SECTIONS[0].id);
      SETTINGS_SECTIONS[0].nav()?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      const last = SETTINGS_SECTIONS[SETTINGS_SECTIONS.length - 1];
      switchSettingsTab(last.id);
      last.nav()?.focus();
    }
  });
  // The tips are labels, and a tablist reports its selected tab only; the
  // accessible name comes from `aria-label`, set from `data-i18n-aria`.
  nav?.setAttribute("role", "tab");
}
// Start with the saved section as the rail's only tab stop, without drawing a
// list the (hidden) settings page does not need yet.
function initSettingsRail(section = state.settingsSection) {
  state.settingsSection = section;
  for (const entry of SETTINGS_SECTIONS) {
    const nav = entry.nav();
    const active = entry.id === section;
    nav?.classList.toggle("active", active);
    nav?.setAttribute("aria-selected", String(active));
    if (nav) nav.tabIndex = active ? 0 : -1;
  }
}
initSettingsRail();
els.providerAdd?.addEventListener("click", () => openProviderForm(null));
els.providerSave.addEventListener("click", saveProvider);
els.commitSave?.addEventListener("click", saveCommitSettings);
els.configExport?.addEventListener("click", exportConfig);
els.configImport?.addEventListener("click", importConfig);
// The back button discards the draft and returns to the list it came from.
els.providerEditBack.addEventListener("click", () => closeProviderForm({ restore: true }));
els.providerFetch.addEventListener("click", fetchProviderModels);
els.providerKey.addEventListener("input", () => {
  state.keyDirty = true;
});
els.providerModelAdd.addEventListener("click", () => addModelRow());
els.providerKeyToggle.addEventListener("click", () => {
  const showing = els.providerKey.type === "text";
  // A saved key that has not arrived yet: ask for it, then show it. The
  // reveal itself is not an edit; only typing marks the field dirty.
  if (!showing && !state.keyDirty && !els.providerKey.value && editingProvider?.hasKey) {
    state.revealAfterLoad = true;
    post({ op: "provider-key", id: editingProvider.id });
  }
  els.providerKey.type = showing ? "password" : "text";
  els.providerKeyToggle.textContent = showing ? t("provider.show") : t("provider.hide");
});

// Agent picker: the button toggles a menu of icons + labels; a click outside
// or Escape closes it.
els.agentBtn.addEventListener("click", (event) => {
  event.stopPropagation();
  if (state.agentMenuOpen) closeAgentMenu();
  else openAgentMenu();
});
els.agentBtn.addEventListener("keydown", (event) => {
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    openAgentMenu();
    els.agentMenu.querySelector(".popover-item")?.focus();
  } else if (event.key === "Escape") {
    closeAgentMenu();
  }
});
document.addEventListener("click", (event) => {
  if (state.agentMenuOpen && !els.agentPicker.contains(event.target)) closeAgentMenu();
  if (els.comboPicker?.isOpen?.() && !els.comboPicker.el.contains(event.target) && !els.comboPicker.owns(event.target)) {
    els.comboPicker.close();
  }
  if (rowMenu && !event.target.closest(".row-more") && !rowMenu.element.contains(event.target)) closeRowMenu();
  if (versionMenu && !versionMenu.trigger.contains(event.target) && !versionMenu.element.contains(event.target)) {
    closeVersionMenu();
  }
  // A dropdown's popover lives on `body`, so the check is against the whole
  // popover rather than the trigger: clicking a row inside it must not close
  // the menu before the row's own handler runs.
  if (openDropdown) {
    const { trigger, menu } = openDropdown;
    if (!trigger.contains(event.target) && !menu?.contains(event.target)) closeOpenDropdown();
  }
  if (state.usageOpen && !els.usagePanel.contains(event.target) && !els.usagePill.contains(event.target)) {
    toggleUsagePanel(false);
  }
});

// Session usage: the pill opens the breakdown; a click outside, Escape or
// the panel's close button dismisses it.
els.usagePill.addEventListener("click", (event) => {
  event.stopPropagation();
  toggleUsagePanel();
});
els.usageClose.addEventListener("click", () => toggleUsagePanel(false));

document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  if (state.agentMenuOpen) closeAgentMenu();
  if (els.comboPicker?.isOpen?.()) els.comboPicker.close(true);
  if (rowMenu) closeRowMenu();
  if (versionMenu) closeVersionMenu();
  if (openDropdown) closeOpenDropdown();
  if (state.usageOpen) toggleUsagePanel(false);
  // The provider form is a secondary page inside settings, so Escape leaves it
  // first (back to the list it came from) instead of closing settings from
  // under it.
  if (state.settingsOpen && !els.providerEdit.hidden) {
    closeProviderForm({ restore: true });
    return;
  }
  // The history and settings pages close back to the chat, as their back
  // button does; the panel's own header never needs a close button.
  if (!els.history.hidden || state.settingsOpen) closePages();
});

/** Makes an agent the on-screen tab's agent. The tab keeps its own provider,
 * model, permission and thinking choices with it; the panel's stored
 * preferences are updated too, so a later tab opens on the same agent, and the
 * empty chat the tab shows follows the new default. */
function selectAgent(id) {
  const pane = currentPane();
  if (!pane) return;
  pane.agent = id;
  // A provider is per agent: the tab starts from the one saved for this agent,
  // over the dialect that agent was last switched to.
  pane.provider = state.providers[id] || "";
  pane.apiFormat = state.apiFormats[id] || "";
  pane.model = state.models[id] || "";
  state.agent = id;
  state.model = pane.model;
  post({ op: "prefs", agent: id });
  syncControls(pane);
  renderAgentList();
  // The model list is per agent: a provider's models change with the CLI, so
  // a picked model that no longer exists falls back to the agent's default.
  if (pane.model && !modelsFor(id, pane).some((model) => model.name === pane.model)) {
    if (!agentInfo(id)?.modelCustom) {
      pane.model = "";
      state.model = "";
      state.models[id] = "";
      post({ op: "prefs", agent: id, model: "" });
      syncControls(pane);
    }
  }
}

// The composer's remaining value pickers share one dropdown implementation
// (the settings page's, so every list in the panel looks and behaves the
// same). The configuration + model picker has its own two-column menu and is
// built beside them. All are built once at startup and repainted from
// syncControls, which is what a tab switch does to the composer's picks.
const pickers = {
  permission: createDropdown({ id: "permission" }),
  thinking: createDropdown({ id: "thinking" }),
};
const comboPicker = createComboPicker();
els.comboPicker.replaceWith(comboPicker.el);
els.comboPicker = comboPicker;
els.permissionPicker.replaceWith(pickers.permission.el);
els.thinkingPicker.replaceWith(pickers.thinking.el);
// The provider form's API-format picker, built once with the others so the
// edit page shares the same dropdown (its options are painted on open).
const providerFormatPicker = createDropdown({ id: "provider-format-picker", triggerClass: "dropdown-block" });
els.providerFormatPicker.replaceWith(providerFormatPicker.el);
providerFormatPicker.onChange = () => {
  // Changing the primary dialect moves it out of the extras and disables its
  // toggle, so the two lists never disagree.
  renderExtraFormatToggles(editingProvider);
};
els.providerFormatPicker = providerFormatPicker;
// Settings › Commit pickers: the same dropdown as the composer's, so the
// section looks and behaves like the rest of the panel.
const commitAgentPicker = createDropdown({ id: "commit-agent-picker", triggerClass: "dropdown-block" });
const commitProviderPicker = createDropdown({ id: "commit-provider-picker", triggerClass: "dropdown-block" });
const commitModelPicker = createDropdown({ id: "commit-model-picker", triggerClass: "dropdown-block" });
els.commitAgentPicker.replaceWith(commitAgentPicker.el);
els.commitProviderPicker.replaceWith(commitProviderPicker.el);
els.commitModelPicker.replaceWith(commitModelPicker.el);
els.commitAgentPicker = commitAgentPicker;
els.commitProviderPicker = commitProviderPicker;
els.commitModelPicker = commitModelPicker;
// Settings › General pickers: the default permission for new sessions and the
// work-details rendering level.
const generalPermissionPicker = createDropdown({ id: "general-permission-picker" });
const generalWorkDetailsPicker = createDropdown({ id: "general-work-details-picker" });
els.generalPermissionPicker = generalPermissionPicker;
els.generalWorkDetailsPicker = generalWorkDetailsPicker;
generalPermissionPicker.onChange = async (next) => {
  // Full access bypasses every approval: choosing it as the default asks
  // first, exactly like the composer's permission picker. Cancelling keeps
  // the previous default selected.
  if (next === "full" && state.defaultPermission !== "full") {
    const ok = await confirmDialog({
      title: t("permission.fullConfirmTitle"),
      body: t("permission.fullConfirmBody"),
      confirm: t("permission.fullConfirm"),
      danger: true,
    });
    if (!ok) {
      generalPermissionPicker.value = state.defaultPermission;
      return;
    }
  }
  state.defaultPermission = next;
  post({ op: "set-default-permission", permission: next });
};
generalWorkDetailsPicker.onChange = (next) => {
  if (next !== "standard" && next !== "detailed") return;
  if (state.workDetails === next) return;
  state.workDetails = next;
  post({ op: "set-work-details", mode: next });
  applyWorkDetails();
};
commitAgentPicker.onChange = (next) => {
  state.commitConfig.agent = next;
  state.commitConfig.provider = "";
  state.commitConfig.model = "";
  renderCommitSettings();
};
commitProviderPicker.onChange = (next) => {
  state.commitConfig.provider = next;
  state.commitConfig.model = "";
  renderCommitSettings();
};
commitModelPicker.onChange = (next) => {
  state.commitConfig.model = next;
};
// `syncControls` paints the composer from these, so the element refs become
// the live handles rather than the placeholder divs the markup carried.
els.permissionPicker = pickers.permission;
els.thinkingPicker = pickers.thinking;
pickers.permission.onChange = async (next) => {
  const pane = currentPane();
  if (!pane) return;
  // Full access bypasses every approval: choosing it asks first, and only a
  // confirmed choice is applied. Cancelling restores the picker to the mode
  // the tab already had.
  if (next === "full" && pane.permission !== "full") {
    const ok = await confirmDialog({
      title: t("permission.fullConfirmTitle"),
      body: t("permission.fullConfirmBody"),
      confirm: t("permission.fullConfirm"),
      danger: true,
    });
    if (!ok) {
      syncControls(pane);
      return;
    }
  }
  pane.permission = next;
  state.permission = pane.permission;
  post({ op: "prefs", permission: pane.permission });
  syncControls(pane);
};
pickers.thinking.onChange = (next) => {
  const pane = currentPane();
  if (!pane) return;
  pane.thinking = next;
  state.thinking = pane.thinking;
  // An empty value is the "not configurable" placeholder, not a choice.
  post({ op: "prefs", thinking: pane.thinking || null });
};



// Code copy buttons and file links. Every tab's transcript answers them; the
// pane is found from the element's owner, so a reply copied in one tab copies
// that tab's text. A new tab installs these as it is built (see addTab).
function installTranscriptClicks(pane) {
  pane.el.addEventListener("click", async (event) => {
    const copyMessage = event.target.closest("[data-copy-message]");
    if (copyMessage) {
      const message = pane.messages.find((m) => m.id === copyMessage.dataset.copyMessage);
      if (message) await copyText(message.text, copyMessage, true);
      return;
    }

    // A code block's wrap toggle: scroll ⇄ wrap. It is delegated like copy so
    // a re-render of the block never strands a listener.
    const wrapToggle = event.target.closest("[data-wrap-toggle]");
    if (wrapToggle) {
      const block = wrapToggle.closest(".md-code-block");
      if (block) {
        const on = block.dataset.wrap !== "1";
        block.dataset.wrap = on ? "1" : "0";
        wrapToggle.classList.toggle("on", on);
        wrapToggle.setAttribute("aria-pressed", on ? "true" : "false");
      }
      return;
    }

    const copy = event.target.closest("[data-copy]");
    if (copy) {
      // The highlighter splits the body into spans, so read the block's stored
      // source (exact, never re-serialised through the DOM) and fall back to
      // the text for a block painted before that attribute existed.
      const body = copy.closest(".md-code-block")?.querySelector("pre code");
      const code = body?.dataset.code ?? body?.textContent ?? "";
      if (await writeClipboard(code)) {
        copy.textContent = t("msg.copied");
        setTimeout(() => (copy.textContent = t("msg.copy")), 1200);
      } else {
        copy.textContent = t("msg.copyFailed");
      }
      return;
    }

    const link = event.target.closest(".md-file-link, .file-link");
    if (link) {
      event.preventDefault();
      const path = link.dataset.path || "";
      if (!path) return;
      post({
        op: "open",
        path,
        line: Math.max(0, Number(link.dataset.line || 0) - 1),
        column: Math.max(0, Number(link.dataset.column || 0) - 1),
      });
      return;
    }

    // A markdown link cannot navigate the sandboxed frame itself; the host
    // opens the URL in the system browser (http/https/mailto only).
    const external = event.target.closest("a.md-link, a.web-link");
    if (external) {
      event.preventDefault();
      const url = external.getAttribute("href") || "";
      if (/^(https?:\/\/|mailto:)/i.test(url)) post({ op: "open-url", url });
    }
  });
}


// Quick prompts were removed with the empty state: an empty conversation now
// draws nothing, and the composer's placeholder carries the hint instead.

// Messages from the plugin.
if (window.openidea) {
  window.openidea.onMessage((text) => {
    let message;
    try {
      message = JSON.parse(text);
    } catch {
      return;
    }
    switch (message.op) {
      case "snapshot":
        state.ready = true;
        stopReadyRetry();
        stopProjectPoll();
        applySnapshot(message);
        showBanner("");
        break;
      case "project-closed":
        // The window's project closed: drop the old project's conversation and
        // history, then wait for the next project's snapshot.
        stopProjectPoll();
        resetForNewProject();
        state.project = "";
        setProjectRoot("");
        startProjectPoll();
        break;
      case "project-none":
        // No project is open in this window yet; the poll keeps asking.
        break;
      case "accepted": {
        // The turn started in one of the tabs: prefer the tab that already
        // owns this chat, then the placeholder pair, then the chat lookup.
        const pane =
          (message.chatId && panes.find((p) => p.pending && p.activeChatId === message.chatId)) ||
          panes.find((p) => p.pending && p.messages.some((m) => m.id === p.pending.tempAssistantId)) ||
          paneForEvent(message.chatId);
        if (!pane) break;
        const pending = pane.pending || {};
        const user = pane.messages.find((m) => m.id === pending.tempUserId);
        const assistant = pane.messages.find((m) => m.id === pending.tempAssistantId);
        if (user) user.id = message.userId;
        let stopped = false;
        if (assistant) {
          // The keyed tree is indexed by id: hand the placeholder's node to the
          // real id, or the turn would start in a freshly built node while the
          // old one lingers.
          const previousId = assistant.id;
          assistant.id = message.messageId;
          assistant.agent = message.agent;
          if (pane.nodes.has(previousId)) {
            pane.nodes.set(message.messageId, pane.nodes.get(previousId));
            pane.nodes.delete(previousId);
          }
          if (pane.runningMessageId === previousId) pane.runningMessageId = message.messageId;
          // The user pressed Stop before `accepted` landed: keep the bubble
          // settled and do not turn the composer back into Stop.
          stopped = pane.stopping === previousId || pane.stopping === message.messageId;
          if (stopped) {
            // Keep the real id marked until `done` arrives so an in-flight
            // stream batch for the stopped turn is ignored.
            pane.stopping = message.messageId;
            assistant.status = "cancelled";
            if (!assistant.finishedAt) assistant.finishedAt = Date.now();
            if (!assistant.error) assistant.error = "Stopped.";
            assistant._renderRev = (assistant._renderRev || 0) + 1;
          }
        }
        pane.pending = null;
        pane.activeChatId = message.chatId;
        if (!stopped) {
          pane.stopping = "";
          pane.runningMessageId = message.messageId;
          markRunningChat(message.chatId, message.messageId);
        } else {
          pane.runningMessageId = null;
          clearRunningChat(message.chatId);
        }
        // The title settled from the first user line, so the tab names the
        // conversation as soon as it starts rather than staying "New chat".
        if (message.title && pane.chat) pane.chat.title = message.title;
        // The speed figure is output tokens over this turn's own clock.
        pane.liveStartedAt = Date.now();
        pane.liveUsage = null;
        resetLiveRate(pane);
        // The turn was accepted under the agent and permission it was sent
        // with; the tab keeps both for the conversation that follows.
        pane.agent = message.agent || pane.agent;
        pane.permission = message.permission || pane.permission;
        if (pane.chat) pane.chat.agent = pane.agent;
        if (pane === shownPane) state.activeChatId = pane.activeChatId;
        if (pane === shownPane) {
          state.agent = pane.agent;
          state.permission = pane.permission;
          syncControls(pane);
          updateComposerState();
        }
        renderChatTabs();
        renderMessages(false, pane);
        scrollToBottom(false, pane);
        break;
      }
      case "send-rejected": {
        // The plugin refused the turn before accepting it (still running, all
        // attachments failed, unknown agent): remove the optimistic placeholder
        // so the tab does not spin forever waiting for an `accepted`.
        const pane =
          (message.chatId && paneForEvent(message.chatId)) ||
          panes.find((tab) => tab.pending);
        if (!pane) break;
        const pending = pane.pending;
        if (pending) {
          pane.messages = pane.messages.filter(
            (item) => item.id !== pending.tempUserId && item.id !== pending.tempAssistantId,
          );
          if (pane.runningMessageId === pending.tempAssistantId) pane.runningMessageId = null;
          pane.pending = null;
        }
        renderMessages(false, pane);
        if (pane === shownPane) updateComposerState();
        renderChatTabs();
        break;
      }
      case "stream":
        handleStream(message);
        break;
      case "done":
        handleDone(message);
        if (turnMayChangeFiles(message)) scheduleProjectFilesRefresh();
        break;
      case "permission-request": {
        const pane = paneForChat(message.chatId) || shownPane;
        if (!pane) break;
        pane.permissionRequests ||= [];
        if (!pane.permissionRequests.some((item) => item.requestId === message.requestId)) {
          pane.permissionRequests.push(message);
        }
        if (pane === shownPane) renderPermissionDialog();
        break;
      }
      case "permission-cancel": {
        for (const pane of panes) {
          if (!pane.permissionRequests?.length) continue;
          if (message.requestId) {
            pane.permissionRequests = pane.permissionRequests.filter(
              (item) => item.requestId !== message.requestId,
            );
          } else if (!message.chatId || pane.activeChatId === message.chatId) {
            pane.permissionRequests = [];
          }
        }
        renderPermissionDialog();
        break;
      }
      case "title": {
        // A model-written title replaced the deterministic fallback: update the
        // chat's list entry and whichever tab shows it.
        if (message.title) {
          const meta = state.chats.find((chat) => chat.id === message.chatId);
          if (meta) meta.title = message.title;
          const pane = panes.find((tab) => tab.activeChatId === message.chatId);
          if (pane?.chat) pane.chat.title = message.title;
          renderChatTabs();
          if (!els.history.hidden) renderHistory();
        }
        break;
      }
      case "agents":
        if (Array.isArray(message.agents)) {
          state.agents = message.agents;
          ensureDefaultAgent();
          syncControls();
          renderAgentList();
        }
        break;
      case "job":
        // Version listings have their own messages (`versions`,
        // `versions-loading`); a job is always an install/update/uninstall.
        state.jobStarting = false;
        if (message.status === "running") {
          // Keep the start time across the many "running" lines of one job;
          // only a fresh job (or the first line of one) resets it.
          if (state.jobAgent !== message.agent || !state.jobStartedAt) state.jobStartedAt = Date.now();
          state.jobAgent = message.agent;
          state.jobKind = message.kind || null;
          state.jobLine = message.line || "";
          startJobClock();
        } else {
          state.jobAgent = null;
          state.jobKind = null;
          state.jobLine = "";
          state.jobStartedAt = 0;
        }
        if (message.status === "error") {
          toast("error", message.line || t("install.failed"));
        } else if (message.status === "done") {
          // The snapshot that follows refreshes the card; a brief toast explains it.
          toast("info", message.line || t("install.done"));
        } else if (message.status === "cancelled") {
          toast("info", message.line || t("install.cancelled"));
        }
        renderAgentList();
        break;
      case "versions":
        // A cached answer (shown while a fresh fetch runs) must not stop the
        // refresh spinner; only the final answer does.
        if (!message.cached) delete state.versionRefreshing[message.agent];
        if (message.error) {
          state.versionErrors[message.agent] = message.error;
          state.versionLoaded[message.agent] = true;
          renderAgentList();
        } else {
          const previous = state.versionChoices[message.agent]?.selected || "";
          delete state.versionErrors[message.agent];
          state.versionChoices[message.agent] = message.versions || [];
          // Keep a version the user already picked; otherwise leave the pick
          // empty so the picker shows its default (installed, or latest when
          // the agent is not installed yet).
          state.versionChoices[message.agent].selected =
            previous && state.versionChoices[message.agent].includes(previous) ? previous : "";
          state.versionLoaded[message.agent] = true;
          renderAgentList();
        }
        break;
      case "versions-loading":
        state.versionRefreshing[message.agent] = true;
        renderAgentList();
        break;
      case "models-fetched": {
        // A reply for a form that has since been closed (or handed to another
        // provider) is dropped: merging it would pollute the list now on screen
        // with names from an endpoint the user already left. A request resumed
        // A resumed request reports its outcome by toast when its provider
        // form is no longer open.
        const requestId = message.requestId;
        const resumed = message.resumed === true;
        const formMatches = state.fetchModelsToken === state.providerFormToken;
        const pending = formMatches && !!requestId && requestId === state.fetchModelsPending;
        const requestMatches =
          formMatches && (!requestId || requestId === state.fetchModelsRequest || pending);
        if (!requestMatches) {
          if (resumed) {
            if (message.error) {
              const text = message.permissionDenied
                ? t("provider.fetchHostDenied", { url: message.url || "" })
                : message.error;
              toast("warning", text);
            } else {
              toast("info", t("provider.fetchResumedDone", { count: (message.models || []).length }));
            }
          }
          break;
        }
        if (pending) state.fetchModelsPending = 0;
        if (state.fetchModelsTimer) {
          clearTimeout(state.fetchModelsTimer);
          state.fetchModelsTimer = 0;
        }
        if (state.fetchingModels) {
          state.fetchingModels = null;
          state.fetchModelsRequest = 0;
          els.providerFetch.disabled = false;
          els.providerFetch.textContent = t("provider.fetchModels");
        }
        if (message.error) {
          if (message.permission && requestId) {
            // The host only asks about an API host from a user-invoked call:
            // the plugin's permission dialog closes into one and then raises
            // OpenIDEA's own host dialog; the answer comes back under this id.
            state.fetchModelsPending = requestId;
            showProviderFetchError(
              t(message.netAskGranted ? "provider.fetchAskHost" : "provider.fetchAllowNetAsk", {
                url: message.url || "",
              }),
            );
          } else if (message.permissionDenied) {
            showProviderFetchError(t("provider.fetchHostDenied", { url: message.url || "" }));
          } else {
            showProviderFetchError(t("provider.fetchFailed", { error: message.error }));
          }
        } else {
          clearProviderFetchError();
          const models = message.models || [];
          mergeFetchedModels(models);
          if (!models.length) showProviderFetchError(t("provider.fetchEmpty"));
        }
        break;
      }
      case "provider-key":
        if (editingProvider?.id === message.id && !state.keyDirty) {
          els.providerKey.value = message.key || "";
          if (state.revealAfterLoad) {
            state.revealAfterLoad = false;
            els.providerKey.type = "text";
            els.providerKeyToggle.textContent = t("provider.hide");
          }
        }
        break;
      case "files": {
        if (!state.project || (message.project && message.project !== state.project)) break;
        const files = Array.isArray(message.files) ? message.files : [];
        const complete = message.complete !== false;
        state.filesPending = false;
        state.files = files;
        const signature = `${complete ? "1" : "0"}\n${files.join("\n")}`;
        if (state.filesSignature !== signature) {
          state.filesSignature = signature;
          const previousComplete = state.filesComplete;
          state.filesComplete = complete;
          if (!complete || previousComplete === false) {
            setKnownPaths(files, { complete });
            // In degraded mode linkability is not index membership, so a
            // truncated/failed scan changes every plausible path at once.
            if (complete || previousComplete !== false) rebuildAllPathRendering();
          } else {
            const { added, removed } = setKnownPaths(files, { complete: true });
            rebuildPathDependentRendering(added, removed);
          }
        }
        if (state.mention.open) renderMention();
        break;
      }
      case "reverted": {
        // A file rolled back: mark its row reverted (buttons gone, badge dimmed)
        // and repaint the composer's bar when this tab's latest turn changed it.
        for (const pane of panes) {
          const target = pane.messages.find((m) => m.id === message.messageId);
          if (!target) continue;
          target.changesReverted = [...new Set([...(target.changesReverted || []), message.path])];
        }
        refreshStatusPanel();
        scheduleProjectFilesRefresh();
        toast("info", t("changes.revertedToast", { path: message.path }));
        break;
      }
      case "tab-chat": {
        // The plugin answered for a tab. Apply it to the tab that asked: the
        // one it named, else the tab on screen still waiting for a chat.
        const pane = panes.find((p) => p.id === message.tab) || shownPane;
        if (pane && message.chat) applyTabChat(pane, message.chat);
        break;
      }
      case "config-exported":
        void showExportedConfig(message.text || "{}");
        break;
      case "config-imported":
        // The snapshot sent just before this message has already refreshed the
        // provider list, commit config and General preferences; repaint
        // whichever settings section is on screen, then report what the import
        // changed.
        if (state.settingsOpen && state.settingsSection === "general") renderGeneral();
        if (state.settingsOpen && state.settingsSection === "commit") renderCommitSettings();
        if (state.settingsOpen && state.settingsSection === "config") renderConfigTransfer();
        toast("info", t(message.general ? "config.importedGeneral" : "config.imported", {
          providers: message.providers ?? 0,
          models: message.models ?? 0,
        }));
        break;
      case "config-import-failed":
        toast("error", t("config.importFailed", { error: message.error || "" }));
        break;
      case "attachment-data": {
        const path = typeof message.path === "string" ? message.path : "";
        if (!path) break;
        attachmentDataPending.delete(path);
        const dataUrl = typeof message.dataUrl === "string" ? message.dataUrl : "";
        const error = typeof message.error === "string" ? message.error : "";
        if (!dataUrl) {
          attachmentDataCache.delete(path);
          rememberAttachmentError(path, error);
        } else {
          attachmentDataErrors.delete(path);
          rememberAttachmentData(path, dataUrl);
        }
        for (const pane of panes) {
          let changed = false;
          for (const item of pane.messages) {
            let itemChanged = false;
            for (const attachment of item.attachments || []) {
              if (attachment.path !== path) continue;
              if (!dataUrl) {
                if (!attachment.dataUrl) {
                  attachment.failed = true;
                  attachment.error = error;
                  itemChanged = true;
                }
              } else if (!attachment.dataUrl) {
                attachment.dataUrl = dataUrl;
                attachment.failed = false;
                attachment.error = "";
                itemChanged = true;
              }
            }
            if (itemChanged) {
              changed = true;
              // The message object was mutated in place; force renderMessages
              // to recompute its signature instead of skipping it as unchanged.
              const node = pane.nodes.get(item.id);
              if (node) {
                node.messageRef = null;
                node.signature = "";
              }
            }
          }
          if (changed) renderMessages(false, pane);
        }
        break;
      }
      case "toast":
        // A toast is already visible and dismissible; a banner on top would
        // show the same error twice and outlive it. The banner is reserved
        // for errors that are not transient messages.
        toast(message.level, message.text);
        break;
      case "insert":
        // An IDE command's composer action carries a `seq` and is replayed by
        // `ready` until acknowledged. Applying the same stamp twice (a command
        // fired just as the panel mounted) would insert the text twice, so a
        // stamp at or below the last applied one is a duplicate and is dropped.
        if (applyComposeSeq(message.seq)) break;
        insertComposeText(message.text);
        ackCompose(message.seq);
        break;
      case "attach":
        // File paths from the project tree / editor tab become attached chips.
        // Paths already attached are not duplicated, so a replayed action is
        // harmless even before its ack reaches the plugin.
        if (applyComposeSeq(message.seq)) break;
        attachPaths(Array.isArray(message.paths) ? message.paths : []);
        ackCompose(message.seq);
        break;
      case "selection":
        if (applyComposeSeq(message.seq)) break;
        attachSelection(message);
        ackCompose(message.seq);
        break;
      case "focus":
        els.input.focus();
        break;
      case "new-chat": {
        // The IDE's New Chat command: the tab on screen starts a fresh
        // conversation in place, so the panel keeps as many tabs open as the
        // user had.
        const pane = currentPane();
        if (pane) resetTab(pane);
        els.input.focus();
        break;
      }
      case "locale":
        if (message.locale && message.locale !== state.locale) {
          state.locale = message.locale;
          setLocale(message.locale);
          applyTranslations();
          setComposerExpanded(els.composer?.classList.contains("expanded"));
          syncControls();
          renderHistory();
          renderAgentList();
          if (state.settingsOpen && state.settingsSection === "commit") renderCommitSettings();
          if (state.settingsOpen && state.settingsSection === "config") renderConfigTransfer();
          if (state.settingsOpen && state.settingsSection === "providers") renderProviders();
          if (state.settingsOpen && state.settingsSection === "general") renderGeneral();
          // The panel's tab labels (and bulk actions) are built from `t()` in
          // the signature-guarded renderer, so its cached signature is stale now.
          els.statusPanel.dataset.signature = "";
          updateComposerState();
          renderQueue();
          // The strip's labels are the chats' own titles; re-drawing it keeps
          // the close/new-tab affordances in the current language.
          renderChatTabs();
          renderFilebar();
        }
        break;
      default:
        break;
    }
  });
  // The panel can open before this page is listening: ask again until the
  // first snapshot arrives, then stop.
  let readyTimer = 0;
  const stopReadyRetry = () => {
    if (readyTimer) clearInterval(readyTimer);
    readyTimer = 0;
  };
  let attempts = 0;
  const askReady = () => {
    post({ op: "ready" });
    if (++attempts >= 20) stopReadyRetry();
  };
  askReady();
  readyTimer = setInterval(askReady, 500);
} else {
  showBanner("This page must be opened inside OpenIDEA.", true);
}

// Keep the composer's height right when the panel is resized.
new ResizeObserver(() => autoGrow()).observe(els.input.parentElement);

/** Builds the first tab: the panel's own chat. Its picks start from the stored
 * preferences the first snapshot brings, so it is filled in when that lands. */
function bootstrapPane() {
  const pane = createPane("tab-0");
  panes.push(pane);
  shownPane = pane;
  pane.root.hidden = false;
  return pane;
}

bootstrapPane();
applyTranslations();
// Returning to the panel from Settings or another window is a good moment to
// catch up on agent installs and executable approvals made meanwhile.
window.addEventListener("focus", () => {
  probeAgentsSilently();
  if (!state.project) post({ op: "ready" });
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) probeAgentsSilently();
});
autoGrow();
renderQueue();
updateComposerState();
