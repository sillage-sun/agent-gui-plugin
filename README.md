# Agent GUI

**简体中文** · [English](README.en.md)

OpenIDEA 中的终端编程智能体对话面板，基于 OpenIDEA 的 WebAssembly 插件 API 实现。

选择一个已安装的智能体 CLI（Claude Code、CodeBuddy CLI、Codex、DeepSeek Harness、OpenCode、Pi CLI 或 ZCode），输入任务，即可在 IDE 右侧栏与它进行真实对话：流式回复、工具调用及其实时输出、思考过程、权限模式、可按项目恢复的会话，以及来自项目索引的 `@文件` 引用。面板还支持多标签页对话、智能体的安装与版本管理、共享 API 提供方与模型配置，以及为待提交变更生成提交信息。

> **关于 ZCode**：`zcode` 条目安装的是社区 npm 包 `zcode-app-cli`（可执行文件 `zcode`），**并非官方 ZCode 构建**。官方 ZCode 智能体 CLI 位于 github.com/zai-org/ZCode 的 `apps/zcode-cli`，需要从源码构建。面板会在智能体卡片、安装确认、插件描述与权限说明中明确标注其为社区包。

## 目录

- [支持的智能体](#支持的智能体)
- [功能特性](#功能特性)
- [命令与快捷键](#命令与快捷键)
- [安装与构建](#安装与构建)
- [权限与能力](#权限与能力)
- [项目结构](#项目结构)
- [页面与插件协议](#页面与插件协议)
- [开发与测试](#开发与测试)
- [许可证](#许可证)

## 支持的智能体

| ID | 名称 | 可执行文件 | npm 安装包 | 说明 |
| --- | --- | --- | --- | --- |
| `claude` | Claude Code | `claude` | `@anthropic-ai/claude-code` | 原生会话恢复；共享提供方走 Anthropic Messages |
| `codebuddy` | CodeBuddy CLI | `codebuddy`（别名 `cbc`） | `@tencent-ai/codebuddy-code` | 原生会话恢复；共享提供方走 OpenAI Chat Completions |
| `codex` | Codex | `codex` | `@openai/codex` | 原生会话恢复；共享提供方走 OpenAI Responses / Chat Completions |
| `dsh` | DeepSeek Harness | `dsh` | `@deepseek-ai/dsh` | 原生会话恢复；模型与思考强度通过生成的 `--patch` 覆盖层设置 |
| `opencode` | OpenCode | `opencode` | `opencode-ai` | 无原生会话恢复，以最近回合作为上下文；共享提供方走 OpenAI Chat Completions |
| `pi` | Pi CLI | `pi` | `@earendil-works/pi-coding-agent` | 原生会话恢复；使用自身登录配置，可手动输入 `provider/model` |
| `zcode` | ZCode（社区版） | `zcode` | `zcode-app-cli` | 社区包，非官方构建；使用自身登录配置，可手动输入 `provider/model` |

**模型与思考强度**

- 模型：Claude Code、CodeBuddy、Codex、OpenCode、Pi、ZCode 通过 `--model` 或环境变量指定；Pi 与 ZCode 无固定模型目录，支持手动输入 `provider/model`；DeepSeek Harness 没有 `--model` 参数，模型写入 `--patch` 覆盖层的 `agent-default-model`。
- 思考强度：按各 CLI 实际接受的范围提供——Claude Code `disabled`/`low`/`medium`/`high`/`xhigh`/`max`（`--effort`）；CodeBuddy 额外支持 `minimal`；Codex `low`/`medium`/`high`/`xhigh`（`-c model_reasoning_effort=…`）；DeepSeek Harness `disabled`–`max`（覆盖层 `reasoningEffort`）；Pi `disabled`–`max`（`--thinking`）；ZCode `disabled`/`low`/`high`/`max`（`--effort`）；OpenCode 不提供思考强度。
- 没有可用思考强度设置的智能体会隐藏该控件，而不是展示不生效的选项；配置了模型时，可选强度还会收窄为该模型声明的范围。

## 功能特性

### 对话与渲染

- **流式回复与 Markdown 渲染**：回复从第一个字符起即按 Markdown 呈现（段落、列表、任务列表、代码块、表格、图片、链接）。流式更新只重建发生变化的块，已稳定的段落、代码块或表格不会重复渲染。
- **代码块与表格**：代码块带语言标识、自动换行开关与复制按钮（复制的是原始源码），常见语言与 diff 提供轻量高亮；表格拥有独立横向滚动区域与边缘阴影。
- **思考与过程分组**：工作过程借鉴 DeepSeek Harness 的分组规则：相邻的思考与工具调用归入同一个过程组，组标题按活动类别组成（如“已读取文件并执行了命令”），运行中显示实时活动与详情（如“正在运行命令 · npm test”“正在分析请求 · ……”）。支持思考输出的 CLI 在流式生成时直接展开当前思考，思考正文同样按 Markdown 呈现，折叠时按 dsh 规则预览已完成段落的首行；回复正文始终展开，彼此分隔过程组。回合运行期间过程组保持可见，结束后“工作记录”收起为“工作了 N 秒”（失败或停止时保持展开并显示状态），展开后仍可逐个查看过程组、思考与工具行。可在 设置 › 通用设置 › 工作步骤展示 中选择“详细”（默认，运行中直接展开过程组内容与思考）或“简单”（按 dsh 标准模式将运行中的过程组折叠为带实时详情的标题行，点击可展开）。
- **工具调用与输出卡片**：过程组内的每次工具调用按 DeepSeek Harness 的 ToolRow／卡片模型渲染：终端命令显示命令行、工作目录、输出与退出码胶囊；写入／编辑／`apply_patch` 显示带增删统计的差异卡片；读取显示行号与行数窗口；搜索显示按文件分组的匹配或路径列表（无结果时显示空结果提示）；网页工具显示查询／链接与内容；待办清单（`todo_write` / `update_plan`）显示完成进度与逐项状态；其他工具回退到输入／输出。差异（前 9 行）、读取与搜索（前 8 行）超出时提供“展开更多”；运行中显示各自的计时与旋转状态，失败时标红并显示原因摘要。回合结束后统一收敛所有遗留的运行状态。
- **用量与速度**：统计输入、输出、缓存读写、推理 token、上下文占用、首 token 延迟、生成时间与输出速度；点击 token 胶囊可查看完整明细与上下文进度条。
- **消息操作**：悬停用户消息可复制或编辑。编辑会从该问题重新发送，丢弃该问题及之后的所有回合，并重置对应智能体会话分支。
- **运行中队列**：回合运行期间按 Enter 将消息排入队列；队列消息可编辑回输入框或删除。队列按标签页独立。
- **滚动与通知**：新输出仅在视图位于底部时自动跟随；向上滚动会暂停跟随并提供“回到最新”按钮。可在 设置 › 通用设置 中开关“任务结束发送通知”（默认开启）。

### 会话与标签页

- **多标签页**：标题栏的新建标签按钮可打开另一段对话；每个标签独立保存智能体、配置、模型、思考强度、权限模式、草稿与附件。后台标签继续流式运行，彼此互不干扰。
- **历史记录**：对话按项目保存在插件存储中，重启或空闲回收后仍然保留（每个项目最多 40 个会话、每个会话最多 300 条消息）。历史页支持重命名、删除、批量选择删除，以及新建对话。
- **原生会话恢复**：支持原生会话的 CLI 会继续同一会话（如 Claude Code `--resume`、Codex `resume`、DeepSeek Harness `--session-id`、Pi `--session-id`、ZCode `--resume`、CodeBuddy `--resume`）；其余 CLI 则回传最近回合作为上下文。
- **自动标题**：新会话在首轮提问时立即获得一个根据问题生成的短标题（清理终端控制符与 Markdown 标记，最多 5 个词 / 40 字节）。首条消息很短（不超过 20 个字符）时直接使用用户输入作为标题，不再请求模型；较长的问题若该回合使用共享 API 提供方，还会在智能体回合运行的同时并行请求模型生成标题（5 个词或 10 个汉字以内，使用提问语言），并显式关闭思考（提供方不支持关闭时降到最低档）；请求失败或用户已重命名时不覆盖。

### 权限模式

提供四种权限模式，并映射到各 CLI 的原生参数：

| 模式 | 含义 |
| --- | --- |
| **对话模式**（Chat mode） | 仅对话与只读分析，不修改文件 |
| **询问**（Ask） | 修改文件或执行命令前由智能体询问 |
| **自动编辑**（Auto edit / workspace-write） | 自动允许编辑项目内文件，更大范围操作仍会询问 |
| **完全访问**（Full access） | 不再询问，智能体可执行任意操作（启用前会二次确认） |

- 对话模式在各 CLI 上尽量禁用工具并附加“仅对话”系统指令：Claude Code 使用 `--tools "" --strict-mcp-config --safe-mode` 并关闭 MCP 与自定义配置；CodeBuddy 使用 `--tools "" --strict-mcp-config --setting-sources none` 与 plan 模式；Pi 禁用工具、MCP、扩展、技能、上下文文件与项目信任；ZCode 使用 `--disallowedTools` 屏蔽内置工具；Codex 保留只读沙箱并禁用 MCP、网页搜索、AGENTS.md 上下文与 exec 策略；DeepSeek Harness 保留只读预设；OpenCode 使用 plan 代理。无法完全关闭只读工具的 CLI 会额外收到仅对话指令。
- 权限选择器每行都带信息图标，悬停即显示该模式允许的操作。
- 工具执行前的权限请求支持：**允许一次**、**本次会话允许**、**本项目允许**、**拒绝**；选择更高权限模式时会同时批准当前请求。

### 智能体管理

- **探测与缓存**：通过 `--version` 并行探测本机已安装的 CLI（同时最多运行 4 个探测进程并按定时器轮询结果），结果缓存在插件存储中；打开面板直接复用缓存，并在空闲时每天后台刷新一次。设置 › 智能体 的工具栏、每个智能体卡片与版本选择器均提供刷新按钮。
- **安装 / 更新 / 卸载**：对由 npm 管理的智能体，可在面板中选择版本并执行安装、更新或卸载。更新会比较版本：相同版本禁用、较新版本直接更新、较旧版本（降级）会先卸载当前版本再安装所选版本。任务进行中可取消，并显示当前步骤与运行计时。
- **版本列表**：版本选择器列出已发布版本（默认选择最新版），缓存读写前会清理按平台后缀区分的构建（如 `-win32-x64`、`-darwin-arm64`）。无法获取版本列表时，会在对应智能体卡片上显示错误与重试入口。
- **兼容 npm 脚本策略**：自动处理 npm 11+ 的 `allow-scripts` 策略，为需要生命周期脚本的包放行，并合并 npm 报告的受阻依赖脚本与用户已有配置；若安装退出码为 0 但仍不可用，会运行 `--version` 校验并尝试公共 registry `registry.npmjs.org` 重试一次。
- **授权与重新授权**：若重装替换了用户已批准的可执行文件，或授权时 CLI 尚不在 `PATH` 上，宿主会拒绝启动；面板会识别这两种情况，说明原因并提供前往权限设置的入口，而不是重复安装。
- **手动安装与文档**：卡片提供复制安装命令、打开文档、手动安装指引与权限设置入口；已安装且非当前的智能体可点击整行切换为当前智能体。

### API 提供方与模型

- **共享提供方**：在 设置 › API 与模型 中配置名称、API 地址、API Key 与 API 格式；支持以下格式：
  - `openai-chat-completions`
  - `openai-responses`
  - `anthropic-messages`
  - `google-generative-ai`
  - `google-interactions`
- 一个网关可标记同时支持多种 API 格式，从而被不同智能体共用。
- **获取模型**：支持从接口拉取模型列表。每个模型可单独配置上下文窗口、最大输出（用 `K`/`M` 表示，如 `128K`、`1M`）、支持的思考强度、是否支持图片（获取模型时默认勾选；取消后发送含图片的内容会提示）、启用状态与排序；未知信息会尝试按热门模型家族预设补全（DeepSeek、Qwen、腾讯混元、MiniMax、智谱 GLM、Claude、GPT、Gemini、Kimi、Grok、Llama 等），仍获取不到时默认上下文 1M、最大输出 128K。
- **密钥安全**：API Key 保存在插件存储中；列表与状态接口只返回“已保存/未保存”状态，仅在编辑提供方表单时按需回传给面板沙箱页面以支持显示/隐藏。该 Key 会用于访问你配置的 API 主机（拉取模型列表、生成对话标题）以及传给使用该共享提供方的智能体 CLI。
- **启用 / 禁用**：禁用提供方只会将其从所有选择器中移除，保留 Key、地址与模型配置；重新启用后恢复可选。
- **按智能体切换配置**：输入框工具栏的配置选择器可让智能体使用自身登录与配置（默认），或使用某个共享提供方。仅展示该 CLI 能解析的 API 格式；提供方支持多种格式时，可展开选择该智能体使用的具体格式，选择按智能体分别记住。
- **模型选择**：切换配置会清空已选模型。Claude Code、CodeBuddy、Codex、OpenCode 从已知模型/自定义模型中选择；Pi 与 ZCode 支持手动输入 `provider/model`；DeepSeek Harness 通过补丁覆盖层应用模型。没有共享提供方能力的智能体（Pi、ZCode）会隐藏配置选择器。

### 任务、子智能体与变更文件

- **任务列表**：归一化 Claude Code / CodeBuddy 的 `TodoWrite` 与结构化 `TaskCreate` / `TaskUpdate`、Codex 的 `update_plan` / `todo_list`、ZCode / OpenCode 的 todo 工具。输入框上方显示当前步骤与完成数，可折叠展开，随会话保存并实时更新。
- **子智能体列表**：识别 `Agent` / `Task` / `spawn_agent` 启动的子智能体及相关后台通知/状态事件，展示类型、描述、运行/完成/失败状态、耗时、工具与 token 统计及结果摘要；回合结束时自动结算仍显示运行中的条目。
- **变更文件卡片**：回复下方展示本回合修改过的文件，默认折叠。每行支持**对比**（在 IDE 的 diff 查看器中打开修改前后内容）、**接受**（保留改动并禁用还原）、**还原**（写回回合前内容；若磁盘内容已被后续编辑改动则拒绝覆盖并提示冲突；新建文件因插件 API 无删除能力仅支持打开/对比，不提供还原）；卡片头部支持**全部接受 / 全部还原**。修改前后文本（单侧不超过 64 KiB）会随对话保存在插件存储中，因此全新实例打开历史会话时仍可对比与还原；超过上限或旧版本记录则按钮隐藏。

### 输入与引用

- **`@` 文件引用**：在输入框中输入 `@` 会补全项目文件。
- **发送选中内容**：快捷键 `Ctrl+Alt+G`（macOS 为 `Meta+Alt+G`）在输入框光标处插入一个紧凑的“文件 + 行范围”行内引用，实际发送时附上用户选中的原始代码（只选中某行的一部分时也只发送该部分）；没有选区时发送文件引用。
- **发送文件路径**：在项目树、编辑器标签页或编辑器中右键文件，选择“发送文件路径到对话”，在输入框光标处插入行内文件引用；路径与选区引用都随输入文字在同位置渲染样式，不堆在输入框底部。
- **附件**：可粘贴截图/文件、拖放文件或粘贴 `file://` URI 列表，生成附件条目（图片带缩略图）。发送时附件写入插件私有目录，并在提示词中按输入光标位置插入附件路径引用、在提示末尾附加读取提示；可移除或重新编辑。
- **文件链接**：回复中的文件引用（如 `src/app.ts:42`）可点击在编辑器中打开。
- **输入框工具栏**：依次为智能体、配置、模型、思考强度、权限模式，使用主题化的下拉选择器而非原生 `<select>`；输入框支持展开为全屏。

### 生成提交信息

- 提交工具栏上的 **Agent GUI: Generate Commit Message** 按钮读取待提交的变更与 diff，由配置的智能体生成符合 Conventional Commits 规范的提交信息，并写入提交窗口或对话框。
- 在 设置 › 提交信息 中配置：智能体（可跟随当前智能体）、配置（可跟随智能体配置）、模型（可跟随智能体模型）以及附加要求（追加在内置提示词之后）。
- 生成期间按钮切换为忙碌状态（插件上下文 `commitBusy`），不弹出开始或完成提示；生成结束或任务结束后恢复。

### 设置与界面

- 设置页分为六个分区：**智能体**、**API 与模型**、**通用设置**、**提交信息**、**导入与导出**、**关于**。
- **通用设置**：会话偏好包括“会话默认权限”（新对话的默认权限模式，沿用输入框权限选择器的四种模式）与“工作步骤展示”（“详细”/“简单”），并集中放置“任务结束发送通知”开关；权限分组中提供“允许此智能体”入口，可打开 OpenIDEA 的插件权限页管理智能体程序与 Shell 授权。
- **导入与导出**：一键导出/导入全部 API 与模型配置（含 API Key、启用状态与模型列表）、提交信息配置与通用设置（会话默认权限、工作步骤展示、任务结束发送通知）；导出会把 JSON 复制到剪贴板并显示在弹窗中，可继续复制或使用「保存为文件」导出为 JSON 文件；导入支持粘贴或选择 JSON 文件，替换前由插件校验格式，校验失败不会改动任何配置（不含通用设置的旧导出文件不会改动当前通用设置）。导入后若引入了此前配置中没有的新 API 主机，会直接弹窗列出所有需要申请访问权限的主机（支持逐项勾选、全选与取消），点击「一键申请」后按所选主机逐个拉起 OpenIDEA 的主机授权确认框。
- **关于**：命令与快捷键说明以及授权原因说明。
- **主题**：使用主题变量与 expui 图标集，适配浅色、深色与高对比度主题。
- **双语界面**：界面语言跟随 IDE 设置，提供中文与英文。面板内文案由 `web/i18n.js` 维护；插件清单文本（描述、更新说明、权限原因、设置字段）由 `locales/zh.json` 提供中文翻译。
- 页面本身无网络、无 IDE API；所有特权操作由 Rust 侧插件完成。

## 命令与快捷键

| 命令 ID | 命令标题 | 说明 |
| --- | --- | --- |
| `open` | Agent GUI: Open Chat | 打开并聚焦对话面板 |
| `new-chat` | Agent GUI: New Chat | 在当前标签页新建对话 |
| `send-selection` | Agent GUI: Send Selection to Chat | 将编辑器选区作为文件+行范围引用发送到输入框；无选区时发送文件引用 |
| `send-file-path` | Agent GUI: Send File Path to Chat | 将选中的文件路径作为 `@` 引用发送 |
| `focus-input` | Agent GUI: Focus Chat Input | 聚焦对话输入框 |
| `generate-commit-message` | Agent GUI: Generate Commit Message | 为待提交变更生成提交信息 |

- **快捷键**：`send-selection` 绑定 `Ctrl+Alt+G`，macOS 为 `Meta+Alt+G`。
- **菜单贡献**：编辑器右键菜单（`send-selection`、`send-file-path`）、项目树右键菜单（`send-file-path`）、编辑器标签页右键菜单（`send-file-path`）、提交信息菜单（`generate-commit-message`）。
- **视图**：右侧栏工具窗口 `agent-gui`，标题“Agent GUI”，页面入口 `web/index.html`。

## 安装与构建

### 环境要求

- OpenIDEA `^1.21`（与 OpenIDEA 0.1.58 的插件 API 对应）
- Rust（`openidea-plugin build` 在缺少 `wasm32-wasip2` 目标时会通过 rustup 自动安装）
- `openidea-plugin` 命令行工具（构建、校验、链接）
- Node.js（运行页面检查与渲染模型测试时需要）

### 构建与链接

```sh
cargo test                     # 单元测试（基于 SDK 的模拟宿主）
node tools/check-web.mjs       # 页面检查：模块语法、i18n 键一致、无重复 CSS 块
node --test tools/render.test.mjs  # 渲染模型单元测试（无需浏览器）
openidea-plugin build          # 生成 dist/plugin.wasm，并按安装规则校验
openidea-plugin link           # 将当前目录链接到 IDE（开发时免安装）
```

- 构建产物为 `dist/plugin.wasm`。
- 修改页面或源码后，在 **设置 › 插件** 中选中该插件并点击 **从磁盘重新加载**（或运行 **重新加载插件**）。
- 调试构建可使用 `openidea-plugin build --debug`。
- 在真实的 `dsh` 已安装时，`cargo test --test real_dsh` 会针对本机 `dsh` 运行端到端解析测试；未安装时自动跳过。

### 快速开始

1. 通过右侧栏的 **Agent GUI** 工具窗口或命令 **Agent GUI: Open Chat** 打开面板。
2. 在 **设置 › 智能体** 中安装需要的智能体 CLI（或使用本机已安装的）。
3. 在输入框工具栏选择智能体、配置、模型、思考强度与权限模式。
4. 输入任务并按 Enter 发送；`@` 引用项目文件，可粘贴或拖放附件。

## 权限与能力

插件在 `plugin.toml` 中声明所需与可选能力。安装或链接时确认所需能力；`clipboard` 与 `net:ask` 可在 **设置 › 插件 › Agent GUI → 查看权限…** 中按需授予。

**必需能力**

| 能力 | 用途 |
| --- | --- |
| `storage` | 按项目保存对话与所选智能体 |
| `project.read` | 列出项目文件用于 `@` 引用，读取智能体工作目录 |
| `project.write` | 点击“还原”时将修改过的文件恢复为回合前内容（若文件已被再次修改则拒绝覆盖） |
| `editor.read` | 读取选中代码与右键文件（发送选中内容 / 发送文件路径） |
| `vcs.read` | 读取待提交变更与 diff，用于生成提交信息 |
| `vcs.write` | 将生成的提交信息写入提交窗口或对话框 |
| `events` | 在项目关闭/切换时通知面板，丢弃旧项目的会话与历史并加载新项目的 |
| `process:zsh`、`process:bash` | 在 macOS/Linux 上通过所选 shell 运行智能体 CLI、npm 与版本检查（优先 bash，回退 zsh） |
| `process:powershell`、`process:pwsh`、`process:cmd` | 在 Windows 上通过所选 shell 运行上述命令（优先 powershell，其次 pwsh，最后回退 cmd） |

**可选能力**

| 能力 | 用途 |
| --- | --- |
| `clipboard` | 复制回复或粘贴图片到输入框 |
| `net:ask` | 首次连接你配置的任意 API 主机前询问（HTTPS 任意主机，或本机回环地址的 HTTP），用于拉取模型列表，以及使用共享 API 提供方时发送新对话首条问题（最多 3,600 字节）生成标题；每个主机单独授权，可在权限页随时移除 |

API 地址由用户自由配置，因此插件不预声明具体主机，也不单独申请 `127.0.0.1`、`localhost` 或内置厂商域名，只通过 `net:ask` 按主机动态询问。非本机回环地址的明文 HTTP 不在 `net:ask` 覆盖范围内，必须在清单中静态声明 `net.http:<host>`，插件无法在运行时自行添加。

面板是沙箱化的网页，OpenIDEA 将网页消息视为非交互调用，因此网页本身无法直接弹出宿主的 `net:ask` 授权弹窗，必须经由用户主动发起的事件（命令或插件弹窗的关闭事件）才能弹出。对尚未获授权的 API 主机点击 **获取模型** 时，插件会弹出单主机权限弹窗（按钮为 **允许并获取**；若尚未允许 `net:ask` 本身，按钮为 **打开权限设置**）；点击后弹窗关闭事件会以用户主动发起的调用重试请求，随后弹出 OpenIDEA 自己的主机授权对话框（可选择仅允许本次或始终允许该主机）。通知或状态栏的 **允许并获取** 也走同一流程。同一 API 主机的待处理请求（模型列表、对话标题等）会合并为一条，点击一次即可一并重试；新对话自动触发的标题生成仍通过带 **允许并生成标题** 按钮的通知发起，在此之前对话保留备用短标题。导入配置若新增了启用的 API 主机，会直接弹出权限列表弹窗，逐项展示主机与使用它的配置并默认勾选；可手动勾选指定主机后点击 **一键申请**，按所选主机依次弹出 OpenIDEA 的主机授权确认框（若尚未允许 `net:ask`，按钮为 **打开权限设置**；需要长期生效请选择“始终允许该主机”，“仅允许本次”只对本次检查生效）。其他缺少 shell 等无法在运行时直接询问的权限时，插件会显示带 **打开权限设置** 按钮的通知，点击即可打开插件权限页完成授权。OpenIDEA 的能力中只有 `net:ask` 是 ask 形式，不存在 `process:ask`、`clipboard:ask` 或 `fs:ask`，shell 与剪贴板权限仍通过 设置 › 插件 授权。

智能体 CLI 与 npm 也不再逐个声明 `process:<program>`，而是统一通过 shell 启动：macOS/Linux 优先 `bash`、回退 `zsh`；Windows 优先 `powershell`、其次 `pwsh`、最后回退 `cmd`。shell 权限声明为必需能力，安装或更新时会随插件一并确认，因此新安装的插件无需再手动勾选即可检测与安装智能体；在对应平台任一可用的 shell 权限即可使用全部智能体及后续新增的 CLI。任一 shell 权限都等同于运行任意代码（与单个 `process:` 权限同级的高风险），请只在需要时安装本插件。

可选能力默认未授予；智能体进程在项目根目录中启动，并随插件进程结束而终止。OpenIDEA 处于 **受限模式（项目未受信任）** 时会拒绝插件的所有进程调用，这与 shell 权限无关：此时智能体卡片会显示“项目未受信任”，请先在 OpenIDEA 中信任该项目，再点击“刷新”重新检测；在受限模式下重新授权或打开权限页无法解决。

## 项目结构

| 路径 | 作用 |
| --- | --- |
| `plugin.toml` | 清单：右侧栏视图、命令与菜单、快捷键、设置页与能力声明（含各 `process:` 授权） |
| `settings.schema.json` | 插件设置页字段声明（默认智能体、默认权限模式、单条回复上限 KiB） |
| `src/agents.rs` | 智能体注册表：程序名、参数、stdin 帧格式、权限映射、模型/思考强度传递方式、dsh 补丁覆盖层 |
| `src/install.rs` | 基于 npm 的安装、更新、降级、卸载任务与版本查询 |
| `src/models.rs` | API 格式定义、模型列表 URL 与解析、热门模型预设、提交信息提示词 |
| `src/parsers.rs` | 按 CLI 方言（Claude、Codex、Dsh、StreamJson、Pi、Zcode）解析事件 |
| `src/activity.rs` | 从工具调用中归一化任务列表与子智能体状态 |
| `src/store.rs` | 对话、项目状态、API 提供方与面板设置的持久化及容量限制 |
| `src/shell.rs` | 通过已授权的 shell（bash/zsh/powershell/pwsh/cmd）运行智能体 CLI 与 npm，并保持参数原样传递 |
| `src/lib.rs` | 插件与视图实现：启动和轮询智能体进程、转发事件、保存会话、权限/通知、提交信息生成、与页面通信 |
| `web/index.html` | 面板页面骨架 |
| `web/app.js` | 面板交互与页面逻辑 |
| `web/host-permission.html` | API 主机授权弹窗页面（导入配置新增主机后的权限申请 / 单主机重新授权） |
| `web/markdown.js` | Markdown 渲染器（增量渲染、代码块、表格、任务列表等） |
| `web/render/activity.js` | 过程活动归类、实时详情、分组标题与展示策略（移植自 dsh `ui-chat`） |
| `web/render/tools.js` | 工具行与输出卡片模型：终端、差异、读取、搜索、网页、待办及通用回退（移植自 dsh `ui-tool`） |
| `web/render/transcript.js` | 单回合的消息、过程组与回复建模（移植自 dsh `ui-chat`） |
| `web/i18n.js` | 中英文界面文案 |
| `web/dialog.js` | 页面内对话框（替代沙箱 iframe 中不可用的 `confirm`/`prompt`） |
| `web/icons.js`、`icons/` | 面板图标与插件/命令图标 |
| `web/core/dom.js`、`web/core/list.js` | DOM 构建工具与键控列表协调器 |
| `web/style.css` | 基于主题变量的样式表 |
| `locales/zh.json` | 插件清单文本的中文翻译 |
| `tools/check-web.mjs` | 页面静态检查（模块语法、i18n 键对齐、CSS 重复块） |
| `tools/render.test.mjs` | 渲染模型单元测试（`node --test tools/render.test.mjs`） |
| `tests/real_dsh.rs` | 针对本机真实 `dsh` 的端到端测试（未安装时跳过） |

## 页面与插件协议

页面是沙箱化的 Web 视图，通过 `openidea.postMessage` 与插件通信 JSON 消息；Rust 侧负责项目、进程、存储与网络。

**页面 → 插件（主要操作）**

`ready`、`send`（携带 `chatId`）、`cancel`、`permission-response`、`new-chat`、`open-chat`、`delete-chat`、`delete-chats`、`rename-chat`、`tab-chat`、`tab-focus`、`tab-close`、`files`、`open`、`diff`、`revert`、`revert-many`、`prefs`、`set-notify`、`set-default-permission`、`set-work-details`、`set-commit-config`、`refresh-agents`、`install`、`update`、`downgrade`、`uninstall`、`cancel-job`、`versions`、`fetch-models`、`provider-key`、`save-provider`、`delete-provider`、`toggle-provider`、`permissions`、`open-url`、`setup`、`locale` 等。

**插件 → 页面（主要事件）**

`snapshot`、`agents`、`accepted`、`stream`、`tool`、`tool-result`、`done`、`permission-request`、`permission-cancel`、`changes`、`revert`、`reverted`、`files`、`title`、`tab-chat`、`job`、`versions`、`versions-loading`、`models-fetched`、`provider-key`、`toast`、`insert`、`selection`、`attach`、`focus`、`new-chat`、`locale` 等。

- 每次宿主调用都有 5 秒上限，插件 actor 按顺序处理消息；耗时操作在定时器上异步进行：智能体进程输出按定时器轮询（默认约 250 ms）、版本探测同时并行运行最多 4 个探测进程并在定时器上统一轮询、模型列表流式读取响应体。
- 智能体输出按 CLI 方言解析为面板事件；流式期间按间隔节流保存会话，回合结束时强制保存。

## 开发与测试

- `cargo test` — 单元测试，基于 SDK 的模拟宿主，覆盖：各智能体参数与权限映射、各协议的解析、版本比较、模型列表解析与预设、存储裁剪、提示词构建、基础 URL 规范化、安装步骤与脚本策略、授权拒绝场景、流式增量解析与重试回滚等。
- `cargo test --test real_dsh` — 在本机已安装 `dsh` 时对其运行真实端到端测试。
- `node tools/check-web.mjs` — 修改 `web/` 下任何文件后运行：检查每个模块语法、`i18n.js` 的 `en`/`zh` 键一致、无重复 CSS 块。
- `node --test tools/render.test.mjs` — 覆盖 `web/render/` 下移植自 dsh 的活动归类、过程分组、回合展示与工具卡片模型。
- 新增智能体：在 `src/agents.rs` 的 `AGENTS` 中增加条目即可；所有智能体共用已声明的 shell 进程权限（`process:bash` / `process:zsh` / `process:powershell` / `process:pwsh` / `process:cmd`），无需再为单个 CLI 增加 `process:<program>`（按需添加中文权限说明到 `locales/zh.json` 和 i18n 文案）。
- 本项目不是传统前端工程：`web/` 使用原生 ES 模块，无构建步骤。

## 许可证

MIT（见 `plugin.toml` 的 `license` 字段）。
