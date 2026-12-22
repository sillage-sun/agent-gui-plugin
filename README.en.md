# Agent GUI

[简体中文](README.md) · **English**

A chat panel for terminal coding agents inside OpenIDEA, built on OpenIDEA's WebAssembly plugin API.

Pick an installed agent CLI (Claude Code, CodeBuddy CLI, Codex, DeepSeek Harness, OpenCode, Pi CLI or ZCode), type a task, and talk to it in a real conversation — right in the IDE's right sidebar: streamed replies, tool calls with their live output, thinking, permission modes, per-project resumable sessions, and `@file` references taken from the project index. The panel also supports multiple conversation tabs, agent installation and version management, shared API providers and model configuration, and generating commit messages for the pending commit.

> **About ZCode**: the `zcode` entry installs the community npm package `zcode-app-cli` (binary `zcode`) — it is **not the official ZCode build**. The official ZCode agent CLI lives in `apps/zcode-cli` of github.com/zai-org/ZCode and is built from source. The panel labels it as a community package on the agent card, in the install confirmation, in the plugin description and in the permission reason.

## Contents

- [Supported agents](#supported-agents)
- [Features](#features)
- [Commands and shortcuts](#commands-and-shortcuts)
- [Install and build](#install-and-build)
- [Permissions and capabilities](#permissions-and-capabilities)
- [Project layout](#project-layout)
- [Page ⇄ plugin protocol](#page--plugin-protocol)
- [Development and testing](#development-and-testing)
- [License](#license)

## Supported agents

| ID | Name | Program | npm package | Notes |
| --- | --- | --- | --- | --- |
| `claude` | Claude Code | `claude` | `@anthropic-ai/claude-code` | Native session resume; shared providers speak Anthropic Messages |
| `codebuddy` | CodeBuddy CLI | `codebuddy` (alias `cbc`) | `@tencent-ai/codebuddy-code` | Native session resume; shared providers speak OpenAI Chat Completions |
| `codex` | Codex | `codex` | `@openai/codex` | Native session resume; shared providers speak OpenAI Responses / Chat Completions |
| `dsh` | DeepSeek Harness | `dsh` | `@deepseek-ai/dsh` | Native session resume; model and thinking effort go through a generated `--patch` overlay |
| `opencode` | OpenCode | `opencode` | `opencode-ai` | No native resume — recent turns are sent as context; OpenAI Chat Completions |
| `pi` | Pi CLI | `pi` | `@earendil-works/pi-coding-agent` | Native session resume; uses its own login; accepts a typed `provider/model` |
| `zcode` | ZCode (community) | `zcode` | `zcode-app-cli` | Community package, not the official build; uses its own login; accepts a typed `provider/model` |

**Models and thinking effort**

- Model: Claude Code, CodeBuddy, Codex, OpenCode, Pi and ZCode take `--model` or environment variables; Pi and ZCode have no fixed catalogue and accept a typed `provider/model`; DeepSeek Harness has no `--model` flag, so the model is written into the `agent-default-model` entry of the `--patch` overlay.
- Thinking effort: offered only within what each CLI actually accepts — Claude Code `disabled`/`low`/`medium`/`high`/`xhigh`/`max` (`--effort`); CodeBuddy adds `minimal`; Codex `low`/`medium`/`high`/`xhigh` (`-c model_reasoning_effort=…`); DeepSeek Harness `disabled`–`max` (overlay `reasoningEffort`); Pi `disabled`–`max` (`--thinking`); ZCode `disabled`/`low`/`high`/`max` (`--effort`); OpenCode has no thinking-effort setting.
- An agent with no usable effort setting hides the control instead of offering values it would ignore; once a model is selected, the list narrows to the levels that model advertises.

## Features

### Chat and rendering

- **Streamed replies and Markdown rendering**: replies are rendered as Markdown from the first character (paragraphs, lists, task lists, code blocks, tables, images, links). Streaming updates rebuild only the blocks that changed, so settled paragraphs, code blocks or tables are never re-rendered.
- **Code blocks and tables**: code blocks carry a language label, a wrap toggle and a copy button (which copies the exact source), with lightweight highlighting for common languages and diffs; tables get their own horizontal scroll frame with edge shadows.
- **Thinking and process groups**: the work transcript follows DeepSeek Harness's grouping rules: adjacent reasoning and tool calls join one process group whose header is composed from its activity categories (for example "Read files and ran commands"), and a running group names the live activity and detail (such as "Running commands · npm test" or "Analyzing the request · …"). CLIs that stream reasoning expand the active reasoning round live, and the reasoning body renders as Markdown; a collapsed round previews the first line of its latest completed paragraph as dsh does. Replies always stay open and separate process groups. A running turn keeps its process groups visible; once the turn ends normally the work control folds to "Worked for Ns" (failed or stopped turns stay open with their status). Opening it reveals each process group, reasoning row and tool call. Settings › General › Work details switches between **Detailed** (the default: a running group opens its reasoning and tool rows inline) and **Simple** (dsh's Standard mode: a running group stays folded to its header with live detail, and can be clicked open).
- **Tool calls and output cards**: each tool call in a process group renders through DeepSeek Harness's ToolRow and card models: terminal commands show the command line, working directory, output and an exit-status capsule; write/edit/`apply_patch` show a diff card with added/removed totals; reads show numbered lines and the window size; searches show per-file matches or a path list (with an empty-results note when nothing matches); web tools show the query/URL and content; to-do lists (`todo_write` / `update_plan`) show completion progress and per-item status; every other tool falls back to input/output. Diffs (first 9 lines), reads and searches (first 8 lines) offer "show more"; running calls keep their own clock and spinner and failures show the error summary in red. Every leftover running state settles when the turn ends.
- **Usage and speed**: input, output, cache read/write, reasoning tokens, context occupancy, time to first token, generation time and output speed. Click the token pill for the full breakdown and a context meter.
- **Message actions**: hover a user message to copy or edit it. Editing re-sends from that question, drops that question and every later turn, and resets the agent's native session branch.
- **Queue while running**: press Enter while a turn runs to queue the text; queued messages can be edited back into the field or deleted. The queue is per tab.
- **Scrolling and notifications**: new output follows only while the view is at the bottom; scrolling up pauses the follow and offers a "jump to latest" chip. **Notify when a task ends** can be toggled in Settings › General (on by default).

### Sessions and tabs

- **Multiple tabs**: the new-tab button in the header opens another conversation as a tab. Each tab keeps its own agent, configuration, model, thinking effort, permission mode, draft and attachments; background tabs keep streaming without disturbing the one on screen.
- **History**: conversations are stored per project in plugin storage and survive restarts and idle reclaim (up to 40 chats per project, 300 messages per chat). The history page supports rename, delete, batch-select delete and starting a new chat.
- **Native session resume**: CLIs with native sessions continue the same conversation (Claude Code `--resume`, Codex `resume`, DeepSeek Harness `--session-id`, Pi `--session-id`, ZCode `--resume`, CodeBuddy `--resume`); the rest receive recent turns as context.
- **Automatic titles**: a fresh conversation gets a short title derived from its first question as soon as the turn starts (terminal controls and Markdown framing cleaned, at most 5 words / 40 bytes). A short first message (up to 20 characters) becomes the title verbatim without calling a model. For longer questions running over a shared API provider, a parallel request asks the model for a title (up to 5 words / 10 CJK characters, in the question's language) with thinking explicitly disabled (or minimized where the provider cannot disable it); this runs alongside the agent turn. A failed request or a user rename is not overwritten.

### Permission modes

Four permission modes, mapped to each CLI's own flags:

| Mode | Meaning |
| --- | --- |
| **Chat mode** | Conversation and read-only analysis only — no files are changed |
| **Ask** | The agent asks before changing files or running commands |
| **Auto edit** (workspace-write) | Edits inside the project are approved automatically; wider actions still ask |
| **Full access** | Nothing asks — the agent can do anything (enabling it requires confirmation) |

- Chat mode disables tools where the CLI allows it and adds a conversation-only system instruction: Claude Code uses `--tools "" --strict-mcp-config --safe-mode` and also turns off MCP servers and customizations; CodeBuddy uses `--tools "" --strict-mcp-config --setting-sources none` and plan mode; Pi disables tools, MCP, extensions, skills, context files and project trust; ZCode denies built-in tools with `--disallowedTools`; Codex keeps its read-only sandbox and disables MCP, web search, AGENTS.md context and exec-policy rules; DeepSeek Harness keeps its read-only preset; OpenCode uses its plan agent. CLIs that cannot fully remove read-only tools additionally receive the conversation-only instruction.
- Every row of the permission picker has an info icon whose hover shows what that mode allows.
- Pre-execution permission requests offer **Allow once**, **Allow for this session**, **Allow for this project** and **Deny**; choosing a higher permission mode also approves the current request.

### Agent management

- **Detection and cache**: installed CLIs are probed with `--version` in parallel (up to four probe processes at once, polled together on a timer) and the result is cached in plugin storage; opening the panel reuses the cache and runs one quiet background refresh per day while idle. Refresh buttons live in the Settings › Agents toolbar, on every agent card and beside the version picker.
- **Install / update / uninstall**: for npm-managed agents you can pick a version and install, update or uninstall from the panel. Updates compare versions: the same version is disabled, a newer one updates, and an older one (downgrade) uninstalls the current version before installing the selected one. A running job can be cancelled and shows its current step and elapsed clock.
- **Version list**: the version picker lists published versions (the newest is the default), and platform-suffixed builds (such as `-win32-x64`, `-darwin-arm64`) are cleaned from cached lists. A list that cannot be fetched shows an error and a retry button on that agent's own card.
- **npm script policy aware**: npm 11+'s `allow-scripts` policy is handled automatically, allowing lifecycle scripts where needed and merging every blocked dependency script reported by npm with the user's existing config. If an install exits 0 but the launcher still does not run, `--version` verifies it and the install is retried once against `registry.npmjs.org`.
- **Approval and re-approval**: if a reinstall replaced the approved executable, or the CLI was not on `PATH` when the permission was confirmed, the host refuses to start it; the panel identifies both cases, explains why, and links to the permissions page instead of repeating an install.
- **Manual install and docs**: cards offer copying the install command, opening the docs, manual install instructions and the permissions entry; clicking an installed agent that is not current selects it as the current agent.

### API providers and models

- **Shared providers**: configure a name, base URL, API key and API format in Settings › API & models. Supported formats:
  - `openai-chat-completions`
  - `openai-responses`
  - `anthropic-messages`
  - `google-generative-ai`
  - `google-interactions`
- One gateway can be marked as serving several API formats, so different agents can share it.
- **Fetch models**: a model list can be fetched from the endpoint. Per model you can set the context window, max output (in `K`/`M`, e.g. `128K`, `1M`), supported thinking levels, image input support (on by default when models are fetched; sending images while it is off shows a warning), enabled state and order; unknown details are filled from presets for popular model families (DeepSeek, Qwen, Tencent Hunyuan, MiniMax, Zhipu GLM, Claude, GPT, Gemini, Kimi, Grok, Llama, …). When a model's limits are unavailable, it defaults to a 1M context window and 128K max output.
- **Key safety**: API keys stay in plugin storage; list and status responses only report saved/not-saved, and a saved key is sent back to the panel's sandboxed page only when you edit that provider's form (for the show/hide control). The key is used to reach the API host you configured (fetching model lists and generating chat titles) and is passed to the agent CLI using that shared provider.
- **Enable / disable**: disabling a provider only removes it from every picker while keeping its key, endpoint and models; re-enabling makes it selectable again.
- **Per-agent configuration switch**: the configuration picker in the composer lets an agent use its own login and settings (default) or a shared provider. Only API formats that CLI can parse are offered; when a provider serves several formats, you can expand it and pick the format that agent uses, remembered per agent.
- **Model selection**: switching configuration clears the selected model. Claude Code, CodeBuddy, Codex and OpenCode pick from known/custom models; Pi and ZCode accept a typed `provider/model`; DeepSeek Harness applies the model through the patch overlay. Agents with no shared-provider support (Pi, ZCode) hide the configuration picker.

### Tasks, subagents and changed files

- **Task list**: normalizes Claude Code / CodeBuddy's `TodoWrite` and structured `TaskCreate` / `TaskUpdate`, Codex's `update_plan` / `todo_list`, and ZCode / OpenCode todo tools. Above the composer it shows the current step and completed count; it expands and collapses, is saved with the conversation and updates live.
- **Subagent list**: recognizes subagents launched via `Agent` / `Task` / `spawn_agent` plus background notification/state events, showing type, description, running/completed/failed state, duration, tool and token counts and a result summary; rows still marked running are settled when the turn ends.
- **Changed-files card**: lists the files a turn changed below the reply, folded by default. Each row offers **Compare** (opens before/after in the IDE diff viewer), **Accept** (keeps the change and disables revert) and **Revert** (writes the pre-turn content back; if the file was edited again on disk the overwrite is refused with a conflict error; a newly created file can only be opened/compared because the plugin API has no delete call); the card header offers **Accept all** / **Revert all**. Before/after text (up to 64 KiB per side) is saved beside the chat in plugin storage, so compare/revert still work when the conversation is reopened in a fresh instance; entries over that cap or from older versions hide the buttons.

### Input and references

- **`@` file references**: typing `@` in the composer completes project files.
- **Send selection**: `Ctrl+Alt+G` (macOS `Meta+Alt+G`) inserts a compact file + line-range reference at the composer caret; the turn sent to the agent carries the exact selected code (including a partial-line selection). With no selection it sends the file reference.
- **Send file path**: right-click files in the Project tree, an editor tab or the editor and pick "Send File Path to Chat" to insert their references at the composer caret. Both path and selection references render styled inline at their position in the draft rather than in a bottom chip bar.
- **Attachments**: paste screenshots/files, drop files, or paste a `file://` URI list to create attachment chips (images show a thumbnail). On send, attachments are written to the plugin's private directory, their path references are spliced into the prompt at the composer cursor, and a read hint is appended to the end of the prompt; they can be removed or edited back out.
- **File links**: file references in replies (such as `src/app.ts:42`) open in the editor on click.
- **Composer toolbar**: agent, configuration, model, thinking effort and permission mode, in that order, using themed dropdown pickers rather than native `<select>` controls; the composer can expand to full screen.

### Generate commit message

- The **Agent GUI: Generate Commit Message** button in the commit toolbar reads the pending changes and diff, has the chosen agent write a Conventional Commits message and writes it into the Commit window or dialog.
- Configure it in Settings › Commit: agent (can follow the current agent), configuration (can follow the agent's configuration), model (can follow the agent's model) and additional instructions (appended to the built-in prompt).
- While generating, the button switches to a busy state (plugin context `commitBusy`) without start or completion popups; it returns when generation ends.

### Settings and UI

- Settings is split into six sections: **Agents**, **API & models**, **General**, **Commit**, **Import & export** and **About**.
- **General**: session preferences cover **Default session permission** (the permission mode new conversations start with, using the composer picker's four modes) and **Work details** (**Detailed** / **Simple**), and the **Notify when a task ends** toggle lives here too; the Permissions group offers **Allow this agent** to open OpenIDEA's plugin permissions page and manage agent program and shell grants.
- **Import & export**: export or import all API & model configuration (including API keys, enabled state and model lists), commit-message settings and General settings (default session permission, work details, notify when a task ends) in one click; export copies the JSON to the clipboard and shows it in a dialog, where it can also be saved as a JSON file, and import accepts pasted JSON or a chosen file, with the plugin validating the document before replacing anything (older exports without General settings leave them unchanged). When an import introduces API hosts the previous configuration did not use, a dialog lists every host that needs network access (each with a checkbox, plus select-all), and one click requests access for the ticked hosts so OpenIDEA shows its host permission prompt for each one.
- **About**: command and shortcut notes, and why agents need approval.
- **Theme**: uses theme variables and the expui icon set, working in Light, Dark and High Contrast themes.
- **Bilingual UI**: follows the IDE's language setting, offering Chinese and English. Panel text lives in `web/i18n.js`; manifest text (plugin description, change notes, permission reasons, setting fields) has Chinese translations in `locales/zh.json`.
- The page has no network access and no IDE API of its own; every privileged operation runs in the Rust side of the plugin.

## Commands and shortcuts

| Command ID | Title | Description |
| --- | --- | --- |
| `open` | Agent GUI: Open Chat | Opens and focuses the chat panel |
| `new-chat` | Agent GUI: New Chat | Starts a new chat in the current tab |
| `send-selection` | Agent GUI: Send Selection to Chat | Sends the editor selection as a file + line-range reference; with no selection, sends the file reference |
| `send-file-path` | Agent GUI: Send File Path to Chat | Sends the selected file paths as `@` references |
| `focus-input` | Agent GUI: Focus Chat Input | Focuses the chat input field |
| `generate-commit-message` | Agent GUI: Generate Commit Message | Generates a commit message for the pending changes |

- **Shortcut**: `send-selection` is bound to `Ctrl+Alt+G`, or `Meta+Alt+G` on macOS.
- **Menu contributions**: editor context menu (`send-selection`, `send-file-path`), Project tree context menu (`send-file-path`), editor-tab context menu (`send-file-path`), commit message menu (`generate-commit-message`).
- **View**: right-sidebar tool window `agent-gui`, titled "Agent GUI", with `web/index.html` as its page.

## Install and build

### Requirements

- OpenIDEA `^1.21` (matches the plugin API of OpenIDEA 0.1.58)
- Rust (`openidea-plugin build` installs the `wasm32-wasip2` target via rustup if missing)
- The `openidea-plugin` CLI (build, validate, link)
- Node.js (for the page checks and render-model tests)

### Build and link

```sh
cargo test                     # unit tests against the SDK's mock host
node tools/check-web.mjs       # page checks: module syntax, i18n key parity, no duplicate CSS blocks
node --test tools/render.test.mjs  # render-model unit tests (no browser required)
openidea-plugin build          # produces dist/plugin.wasm and validates it like an install
openidea-plugin link           # links this folder into the IDE (no install needed during development)
```

- The build artifact is `dist/plugin.wasm`.
- After changing the page or source, select the plugin in **Settings › Plugins** and click **Reload from Disk** (or run **Reload Plugins**).
- Use `openidea-plugin build --debug` for a debug build.
- With a real `dsh` installed, `cargo test --test real_dsh` runs an end-to-end parsing test against the local `dsh`; it is skipped when `dsh` is absent.

### Quick start

1. Open the panel from the right-sidebar **Agent GUI** tool window or the command **Agent GUI: Open Chat**.
2. Install the agent CLIs you need in **Settings › Agents** (or use ones already installed).
3. Pick agent, configuration, model, thinking effort and permission mode in the composer toolbar.
4. Type a task and press Enter; use `@` to reference project files, or paste/drop attachments.

## Permissions and capabilities

The plugin declares required and optional capabilities in `plugin.toml`. Required capabilities are confirmed when installing or linking; grant `clipboard` and `net:ask` on demand in **Settings › Plugins › Agent GUI → View Permissions…**.

**Required capabilities**

| Capability | Purpose |
| --- | --- |
| `storage` | Stores conversations and the selected agent per project |
| `project.read` | Lists project files for `@` references and reads the agent's working directory |
| `project.write` | Restores a modified file to its pre-turn content when you click Revert (refuses to overwrite a file edited again since) |
| `editor.read` | Reads the selection and the right-clicked file (Send Selection / Send File Path) |
| `vcs.read` | Reads the pending changes and diff for Generate Commit Message |
| `vcs.write` | Writes the generated commit message into the Commit window or dialog |
| `events` | Tells the panel when a project closes or switches, so it drops the old project's chats and loads the new one's |
| `process:zsh`, `process:bash` | Runs agent CLIs, npm and version checks through the chosen shell on macOS/Linux (bash preferred, zsh fallback) |
| `process:powershell`, `process:pwsh`, `process:cmd` | Runs the same commands through the chosen shell on Windows (powershell preferred, then pwsh, then cmd) |

**Optional capabilities**

| Capability | Purpose |
| --- | --- |
| `clipboard` | Copies a reply or pastes an image into the composer |
| `net:ask` | Asks before connecting to any API host you configure (any HTTPS host, or HTTP on loopback), to fetch its model list or send a new chat's first question (up to 3,600 bytes) to generate its title when using a shared API provider; each host is approved separately and can be removed in the permissions page at any time |

Because API addresses are configured freely by the user, the plugin declares no fixed hosts and does not request `127.0.0.1`, `localhost` or built-in vendor domains separately — it relies only on `net:ask` to ask per host at runtime. Plain HTTP to a host that is not loopback is not covered by `net:ask` and requires a static `net.http:<host>` declaration in the manifest, which the plugin cannot add at runtime.

The panel is a sandboxed web page, and OpenIDEA treats web-page messages as unattended: they cannot raise the host's `net:ask` dialog directly, which only a user-invoked event (a command or a plugin dialog's `closed` event) may open. Clicking **Fetch models** for an API host that has not been approved yet therefore opens a single-host permission dialog (**Allow and fetch**, or **Open permissions** when `net:ask` itself is not allowed yet); closing it with Allow retries the request as a user-invoked call, and OpenIDEA's own host permission dialog then appears (allow once or always allow). The notification and status-bar actions follow the same flow. Pending requests for the same API host (model lists, conversation titles) merge into one entry and resume together; a new chat's automatic title request still uses a notification with **Allow and generate title**, and the short fallback title stays until the host is approved. When an import adds enabled API hosts the old configuration did not use, a dialog lists every host and the providers using it, all ticked by default; hosts can be toggled individually or with select-all, and **Request selected** asks OpenIDEA for each selected host in turn (choose “Always allow this host” to remember it; “Allow once” only covers this check). When another permission such as a shell grant cannot be requested at runtime, the plugin shows a notification with an **Open permissions** button that opens the plugin's permissions page. In OpenIDEA's capability set `net:ask` is the only ask-style permission — there are no `process:ask`, `clipboard:ask` or `fs:ask` forms, so shell and clipboard grants are still changed in Settings › Plugins.

Agent CLIs and npm likewise no longer declare one `process:<program>` each; they all start through a shell: `bash` then `zsh` on macOS/Linux, and `powershell`, then `pwsh`, then `cmd` on Windows. The shell grants are required capabilities, so they are confirmed together with the plugin on install or update and a freshly installed plugin can detect and install agents without manually ticking high-risk optional boxes; any working shell grant on the platform enables every agent and any CLI added later. Any shell grant is equivalent to running arbitrary code (high risk, like any `process:` grant), so install this plugin only when you need it.

Optional capabilities are off until granted; agent processes are spawned in the project root and terminate with the plugin process. When OpenIDEA is in **Restricted Mode (the project is not trusted)**, the host refuses every process call from plugins regardless of shell grants: the agent card then shows “Project not trusted”. Trust the project in OpenIDEA first and click Refresh to probe again; re-approving permissions or opening the permissions page cannot fix it.

## Project layout

| Path | Purpose |
| --- | --- |
| `plugin.toml` | Manifest: right-sidebar view, commands and menus, keymap, settings page and capability declarations (including each `process:` grant) |
| `settings.schema.json` | Settings page field declarations (default agent, default permission mode, reply limit in KiB) |
| `src/agents.rs` | Agent registry: program, argv, stdin framing, permission mapping, how model/effort travel, dsh patch overlay |
| `src/install.rs` | npm-based install, update, downgrade, uninstall jobs and version lookup |
| `src/models.rs` | API format definitions, model-list URLs and parsing, model presets, commit-message prompt |
| `src/parsers.rs` | Event parsers per CLI dialect (Claude, Codex, Dsh, StreamJson, Pi, Zcode) |
| `src/activity.rs` | Normalizes task lists and subagent state from tool calls |
| `src/store.rs` | Persistence and size limits for chats, project state, API providers and panel settings |
| `src/shell.rs` | Runs agent CLIs and npm through an approved shell (bash/zsh/powershell/pwsh/cmd) with arguments preserved verbatim |
| `src/lib.rs` | Plugin and view implementation: spawns and polls agent processes, forwards events, saves chats, handles permissions/notifications, generates commit messages, talks to the page |
| `web/index.html` | Panel page skeleton |
| `web/app.js` | Panel interaction and page logic |
| `web/host-permission.html` | API host permission dialog page (new-host requests after import / single-host re-authorization) |
| `web/markdown.js` | Markdown renderer (incremental rendering, code blocks, tables, task lists, etc.) |
| `web/render/activity.js` | Process activity classification, live detail, group titles and presentation policy (ported from dsh `ui-chat`) |
| `web/render/tools.js` | Tool row and output card models: terminal, diff, read, search, web, to-do and generic fallback (ported from dsh `ui-tool`) |
| `web/render/transcript.js` | Per-turn message, process-group and reply model (ported from dsh `ui-chat`) |
| `web/i18n.js` | Chinese/English UI strings |
| `web/dialog.js` | In-page dialogs (replaces `confirm`/`prompt`, unavailable in the sandboxed iframe) |
| `web/icons.js`, `icons/` | Panel icons and plugin/command icons |
| `web/core/dom.js`, `web/core/list.js` | DOM builders and keyed list reconciler |
| `web/style.css` | Theme-variable-driven stylesheet |
| `locales/zh.json` | Chinese translations of manifest text |
| `tools/check-web.mjs` | Page static checks (module syntax, i18n key parity, duplicate CSS blocks) |
| `tools/render.test.mjs` | Render-model unit tests (`node --test tools/render.test.mjs`) |
| `tests/real_dsh.rs` | End-to-end test against a real local `dsh` (skipped when absent) |

## Page ⇄ plugin protocol

The page is a sandboxed web view that exchanges JSON messages with the plugin via `openidea.postMessage`; the Rust side owns the project, processes, storage and network.

**Page → plugin (main operations)**

`ready`, `send` (with `chatId`), `cancel`, `permission-response`, `new-chat`, `open-chat`, `delete-chat`, `delete-chats`, `rename-chat`, `tab-chat`, `tab-focus`, `tab-close`, `files`, `open`, `diff`, `revert`, `revert-many`, `prefs`, `set-notify`, `set-default-permission`, `set-work-details`, `set-commit-config`, `refresh-agents`, `install`, `update`, `downgrade`, `uninstall`, `cancel-job`, `versions`, `fetch-models`, `provider-key`, `save-provider`, `delete-provider`, `toggle-provider`, `permissions`, `open-url`, `setup`, `locale`, etc.

**Plugin → page (main events)**

`snapshot`, `agents`, `accepted`, `stream`, `tool`, `tool-result`, `done`, `permission-request`, `permission-cancel`, `changes`, `revert`, `reverted`, `files`, `title`, `tab-chat`, `job`, `versions`, `versions-loading`, `models-fetched`, `provider-key`, `toast`, `insert`, `selection`, `attach`, `focus`, `new-chat`, `locale`, etc.

- Every host call is bounded (5 s), and one plugin actor handles messages in order; slow work runs on timers: agent output is polled on a timer (about 250 ms by default), version detection runs up to four probe processes in parallel and polls them together on the timer, and model lists stream their response body.
- Agent output is parsed into panel events per CLI dialect; during streaming, chats are saved on a throttled interval and always saved when a turn ends.

## Development and testing

- `cargo test` — unit tests against the SDK's mock host, covering: argv and permission mapping per agent, every dialect's event parsing, version comparison, model-list parsing and presets, storage trimming, prompt building, base-URL normalization, install steps and script policy, approval-refusal cases, streaming delta reconciliation and retry rewind, etc.
- `cargo test --test real_dsh` — runs a real end-to-end test against a locally installed `dsh`.
- `node tools/check-web.mjs` — run after touching anything under `web/`: checks every module's syntax, that `i18n.js`'s `en`/`zh` keys match, and that no CSS blocks are duplicated.
- `node --test tools/render.test.mjs` — pure-module tests for the dsh-derived activity, group, transcript and tool-card models under `web/render/`.
- Adding an agent: add an entry to `AGENTS` in `src/agents.rs`; every agent shares the declared shell process permissions (`process:bash`, `process:zsh`, `process:powershell`, `process:pwsh`, `process:cmd`), so no per-CLI `process:<program>` declaration is needed (add a Chinese permission reason to `locales/zh.json` and any i18n strings as needed).
- This is not a conventional front-end project: `web/` uses plain ES modules with no build step.

## License

MIT (see the `license` field in `plugin.toml`).
