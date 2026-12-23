## 0.3.2 (OpenIDEA API 1.21)

**Improvements**

- File references in replies, tool cards and terminal output are clickable and open at the referenced line and column; directories are revealed in the project explorer and missing paths show a location toast.
- Recognized path forms include inline code paths, quoted paths with spaces, `file://` URLs, Windows paths, `line:column` suffixes and compiler diagnostics.
- The project file list refreshes after turns that may have changed files, repainting only the affected messages.

**Fixes**

- Removed the per-batch streaming fade that made replies and reasoning blink.
- Fixed stale file links after files are created or deleted, and kept references clickable when the file list is truncated or unavailable.

## 0.3.1 (OpenIDEA API 1.21)

**Improvements**

- Added a model image toggle that shows a prompt when sending an image while disabled.
- Attachment references can now be inserted at the cursor position, with UTF-16 offset support.
- Plugin storage older than 64 MiB is automatically cleaned up to avoid write failures.
- Exit now saves conversations, settles running turns, and cleans up timers and child processes.
- Improved model drag-and-drop sorting; new models can be inserted at the top of the list.
- Turn start/end times are persisted so interrupted turns retain their duration display.
- Improved the message action bar layout to reduce hover flicker.

**Fixes**

- Fixed lingering turns that could not end after abort.
- Improved streaming message state synchronization to prevent abnormal state from lost or out-of-order events.
- Prevented updating, downgrading, or uninstalling agents while they are running.
- Improved title generation: short messages are used directly as titles, and existing titles are not overwritten on failed requests or after renaming.
- Added default context and output limits for unknown models.
- Improved the streaming animation to reduce Chinese rendering overhead.
- Fixed bottom scroll positioning and tab title tooltip issues.

## 0.3.0

- Added Settings › General: default session permission, work-details display level, task-end notifications and a shortcut to the plugin permissions page.
- Included General settings in configuration import/export.
- Persisted open conversation tabs across restarts.
- Folded subagent token usage into turn totals with duplicate-response deduplication.
- Measured turn duration to completion.
- Improved streaming, Markdown and tool-card performance.

## 0.2.2

- Added a modal dialog flow for API host permissions, including selecting hosts added by a configuration import.
- Added parallel agent version probing.
- Added clearer Restricted Mode guidance.
- Made npm install/update/uninstall handling more reliable with asynchronous npm prefix resolution and post-install verification.
- Fixed assorted UI and localization issues.

## 0.2.1

- Republished under the `sillage-sun` plugin id (previously `alice.agent-gui`).
- Includes the 0.2.0 configuration import & export feature.

## 0.2.0

- Added configuration import & export: one-click export and import of all API & model configuration (providers, API keys, enabled state, API formats and model lists) plus commit-message settings under Settings › Import & export.
- Validates imported configuration before replacing anything.

## 0.1.0

- Initial release: a chat panel for terminal coding agents in OpenIDEA with streamed replies and Markdown rendering, tool calls and live output, thinking folds, selectable permission modes (including Chat), per-project resumable sessions, `@file` references, multiple conversation tabs, task/subagent/changed-file panels, agent installation and version management, API provider and model configuration, and Generate Commit Message for the pending commit.
