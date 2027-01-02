# Changelog

## v1.2.8 (2027-01-02)

### 📱 首发 Android 原生版（ARM64 APK）、内置 CodeMirror 6 代码编辑与 Jupyter Notebook、多语言 SDK 正式打包发布

- **📱 首发 Pigu Desktop Android ARM64 原生应用（`pigu-android-arm64.apk`）**：
  - 基于 Tauri v2 + 进程内纯 Rust `pigu-server` 内核，零外部依赖冷启动，自带独立本地工作区与快速上手示例（`welcome.ipynb`、`hello.py`）。
  - 内置纯 Rust `russh` SSH 隧道引擎（支持密码 / 私钥 / 加密私钥口令 / PAM 交互认证与 TOFU 主机指纹校验），安卓平板与手机可直接连接远端 Linux / GPU 服务器运行 AI、浏览与编辑远端代码。
  - 内置按需加载的 Pyodide WebAssembly（Python 3.12）离线内核，支持在 Android 端直接运行 `.ipynb` 与 `.py` 文件；新增触控代码快捷输入栏（`Tab`、`()`、`{}`、`[]`、`""`、`:`、`=`）、Android 15 全面屏状态栏/输入法避让适配，以及旧版 Android System WebView ES2024/2025 兼容垫片。
- **📝 内置 CodeMirror 6 代码编辑器与完整 Jupyter Notebook（取代内嵌 VS Code）**：
  - 移除重量级内嵌 VS Code 与远程桥接模块，全面升级为轻量原生文件树 + CodeMirror 6 代码编辑器（默认只读、一键/快捷键切换编辑与保存、自动换行，本机与远端 SSH 文件统一浏览/新建/重命名/编辑）。
  - 完整支持 `.ipynb` 交互式 Notebook：桌面端自动拉起持久化 Python 内核执行代码单元格并渲染图表、表格与标准流输出，一键让 AI 诊断修复报错；优化外部会话增量同步策略，大幅降低后台磁盘占用。
- **🧩 Pigu SDK（TS / Python / Java）正式发布与开箱示例**：
  - 随 Release 同步发布三语言零依赖官方 SDK 产物（`pigu-sdk-ts-1.2.8.tgz`、`pigu-sdk-python-1.2.8.tar.gz`、`pigu-sdk-java-1.2.8.jar`）以及全平台 `< 6 MB` 独立 `pigu-cli-*` 压缩包与 `SHA256SUMS.txt` 自动校验下载能力。
  - 补齐 `namespace` 租户隔离、`toolProfile: "chat"` 宿主沙箱、`beforePrompt` / `afterTurn` 钩子、结构化输出（`response_format`）、多模态附件助手及三语言开箱应用示例（`examples/`）。
- **🎨 对话内交互 HTML / 图片渲染与全链路稳定性修复**：
  - 支持在对话气泡中安全渲染沙箱交互式 HTML/SVG 组件与图片预览。
  - 修复多会话并发时思考过程串流、切换模型上下文衔接及多项核心引擎、SSE 事件同步与前端交互问题。

---

## v1.2.7 (2026-12-27)

### 🚀 多语言零依赖 Agent Harness SDK（TS / Python / Java）、API 与订阅全自动扫描及纯 Rust 内核全量回归清零

- **🧩 零依赖多语言 Agent Harness SDK 与零端口 `pigu rpc`**：
  - 纯 Rust 内核新增开放 SDK 协议层：动态 Agent 增删查（`/api/agent`）、外部回调工具注册与实时 SSE / JSON-RPC 执行桥接（`/api/sdk/tool`）、OpenAPI 3.1 文档（`/api/openapi.json`）、单轮/多轮无头 CLI（`pigu run --json --session`）及零端口全双工 stdio JSON-RPC 2.0 引擎（`pigu rpc`）。
  - 同步提供三套零第三方依赖官方 SDK：**TypeScript**（`packages/pigu-sdk`）、**Python 3.9+**（`sdks/python`）、**Java 17+**（`sdks/java`），完整暴露 `agents`、`tools` 回调、`sessions`（流式 / 问答 / fork / revert / compact / generate）、`memory`、`skills`、`mcp`、`swarm`、`subagent`、`permissions`、`forms`、`fs`、`vcs`、`mobile`、`websearch` 等全套 Harness 原语。
- **🌐 API / 订阅双通道模型扫描、系统代理自适应与 9 大原生引擎对齐**：
  - 新增跨平台系统代理自动感知（环境变量、macOS `scutil --proxy`、Windows 注册表 `Internet Settings`，15s 动态缓存 + loopback / `NO_PROXY` 绕过 + 代理异常直连回退），并为全部 9 大原生 CLI 子进程自动注入系统代理与登录 Shell 完整 `PATH`（解决桌面 GUI 环境下找不到自定义 Node/npm 目录中 `codex`/`claude` 的问题）。
  - 全面升级 API 与订阅模型发现：新增无 `/v1` 中转站 `/v1/models` 探测、只读识别本机 `~/.codex/auth.json` / `~/.claude/settings*.json` / `~/.gemini/.env`、动态补齐 Codex（`CODEX_HOME`、`profiles`、`model_migrations`、`models_cache.json` 含思考档位）及 Claude / Antigravity / Pi / DSH / Cursor / OpenCode / Grok / WorkBuddy 模型与思考深度显示，修复部分机器不显示思考程度或新配置 API 扫描不到模型的问题。
  - 增强中转站与协议兼容性：OpenAI Responses 遇未认证组织 `reasoning.summary` 400 报错时自动去 summary 保留 effort 重试；非官方中转站不支持 `/responses`（404/405/501）时自动回退 `/chat/completions`；HTTP 503 无可用渠道/模型不存在快速失败避免无效重试。
- **🛠️ 纯 Rust 内核、Tauri 桌面壳与 Windows 兼容性全量还清**：
  - 修复 Windows 外部会话路径规范化（`\\?\` 前缀、盘符大小写与分隔符统一）及会话扫描截断问题，彻底解决 Windows 端历史会话不全或仅显示单句的问题。
  - 补齐并实测打通全部迁移回归能力：内联 `data:` 附件落盘为 `media:<sha256>`、`@file` 磁盘读取、多轮对话与文件撤回（`revert/stage+commit`）、`/btw`（`generate`）、`/skill` 挂载、`/move` 会话迁移、MCP 资源模板查询、WebSearch 供应商路由、移动端五平台（飞书 / 钉钉 / 企微 / QQ / 微信）交互闭环及桌面音视频/录屏/P3 插件稳定性。

---

## v1.2.6 (2026-12-25)

### 🤖 修复 Antigravity / Claude 流式回复丢失，补齐厂商原生 `/compact` 与 9 大引擎统一斜杠命令路由

- **🔧 修复 Antigravity (`agy`) 与 Claude Code 流式回复解析**：
  - `pigu-providers` 完整解析 Antigravity `--output-format stream-json` 的 `init`、`step_update`（`text_delta`、`thinking_delta`、原生工具进度、`usage`）及 `result` 兜底与错误上报，彻底解决本机与远端 Antigravity 执行完成但对话界面无回复、数据库写入空消息的问题。
  - 补齐 Claude Code `--include-partial-messages` 的 `stream_event`（`content_block_start` / `content_block_delta` / `thinking_delta`）增量解析与 `assistant / result` 防重复输出，并支持超 16 KB 长提示词通过 stdin（`agy` stream-json / `claude` text）安全传递。
- **🗜️ 恢复并升级厂商原生 `/compact` 与协议对齐**：
  - `pigu-core` 与 `pigu-providers` 针对原生 CLI 会话优先委托各家原生压缩：**Antigravity**（`agy --conversation <id> -p /compact` 提取 checkpoint 摘要）、**Claude Code**（`claude --resume <id> /compact` 提取 `compact_boundary` 摘要）、**Codex**（`codex app-server` `thread/resume` → `thread/compact/start`）；云端模型或无原生会话时自动回退 Pigu 通用交接摘要压缩。
  - 修复 `POST /api/session/{id}/command` 协议字段（兼容 `name/text` 与 `command/arguments`、返回 `204 No Content`）与 `POST /api/session/{id}/compact`（以及 `/prompt`、`/synthetic`）返回标准 `SessionInbox` 对象，并补齐 `session.compaction.started` / `failed` 的 `inputID`。
- **⚡ 9 大引擎统一斜杠命令路由与技能补全**：
  - 统一提供 `/compact`、`/review`、`/init`、`/plan`、`/goal`、`/help` 入口，按当前引擎自动「原生优先委托 + 通用模板兜底」，并将各家特色命令原样透传。
  - 前端 `resolveLocalCliEngine` 兼容纯 Rust 引擎 `providerID`，去除重复 `/compact` 补全项，并将 `/<skill>` 补全放开至全部 9 大本地引擎。

---

## v1.2.5 (2026-12-25)

### 🖥️ 通用桌面悬浮层交互热区、系统防录制、HTTP 回环屏幕帧流与完整本地录制包 API

- **🛡️ 透明桌面悬浮层（`desktop.overlay`）全面升级**：
  - 默认启用系统级防录制保护 `content_protected(true)`（macOS `NSWindowSharingNone` / Windows `WDA_EXCLUDEFROMCAPTURE`），彻底杜绝共享屏幕叠加批注层时的「双线错位」与工具栏误入画面。
  - 新增 `accept_first_mouse(true)` 与 40Hz 光标交互热区 `setInteractiveRects`（支持 macOS 混合 DPI 与 Windows 虚拟坐标系）：桌面点击穿透模式下，悬浮胶囊/工具栏区域始终可直接悬停点击与拖拽，其余区域原生穿透给底层应用。
  - 新增 `targetBounds` 几何坐标多屏精准匹配；`NativeHub` 在悬浮层 WebSocket 建连前自动 FIFO 排队缓冲消息，彻底消除冷启动丢消息。
- **🎬 原生屏幕采集（`desktop.capture`）彻底适配 macOS WKWebView**：
  - `NativeHub` 新增带 CORS 与帧序号 `X-Frame-Seq` 的 HTTP Keep-Alive 长轮询帧通道 `/capture-frame/{id}`，彻底绕过 macOS `WKWebView` 拦截 `tauri://localhost` 发起 `ws://127.0.0.1` WebSocket 导致的黑屏问题。
  - 开启共享瞬间即抓推首帧、2 秒无帧自动降级定时整屏采集、输出分辨率统一对齐偶数像素适配 VideoToolbox 编码；前端采集画布增加显式 `image/jpeg` Blob 标注、`HTMLImageElement` 解码兜底、视口内 1×1 隐藏挂载与静止帧保活。
- **📼 沙箱本地录制包（`desktop.recording`）补全读/开/删闭环**：
  - `listBundles` 附带顶层 `files` 文件清单，便于插件感知已生成的纪要与脚本产物。
  - 新增严格沙箱化的 `readBundleFile`（UTF-8 文本读取，防软链接/路径穿越）、`openBundleFile`（系统默认应用打开产物文件）与 `deleteBundle`（删除已结束录制包）。
- **🔑 本地开发构建自动代码签名支持**：
  - `packages/desktop-tauri/script/tauri.ts` 的 `build:fast` 自动识别 `PIGU_MACOS_SIGN_IDENTITY` 或本机钥匙串代码签名证书（如 `Pigu Local Dev`），跨重编保留 macOS 录屏与音视频权限。

---

## v1.2.4 (2026-12-25)

### 🧩 P3 插件拖拽安装、极简拓展页、窄屏手机模式重构与顶栏像素级对齐

- **📦 浏览器扩展式 P3 插件拖拽安装与内置开发 Skill**：
  - 在 Rust 桌面壳（`plugins.rs`）中原生支持 `.zip` / `.p3` 压缩包与插件文件夹安装（自动兼容 macOS 访达单层嵌套目录、忽略 `__MACOSX`、防路径穿越与体积/SHA-256 校验，并自动保留插件附带的 `skills/` 目录）。
  - 「设置 → 拓展」彻底精简：移除 9 大内置 CLI 伪插件条目（底层默认原生内置启用）及 MCP / 插件 / 技能手动新增按钮与冗余二级工具栏，搜索栏并入标签同行右侧；「插件」页平时仅展示干净的 P3 插件列表，拖入 `.zip` / `.p3` 或文件夹时自动弹出 Chrome 式悬浮遮罩松手即热加载。
  - 在 `pigu-pty` 中内置官方 `p3-plugin-dev` 开发技能（归入「技能」栏并标记为 `Pigu 内置`，支持一键复制），并自动扫描 `~/.config/pigu/plugins/*/skills` 挂载 P3 插件自带技能。
- **🧩 插件宿主动态标签与极简侧栏**：
  - 移除宿主强制渲染的左下角用户卡片（保留无界面 `AuthProvider` / `ctx.actor` 供跨插件静默共享登录态）。
  - `Workspace.title` / `description` 支持响应式函数，新增 `ctx.workspace.setTitle(title, workspaceId?)` 动态更新左侧工作区 Tab 文字。
- **📱 恢复窄屏手机样式并全面重构为单顶栏 + 全屏抽屉**：
  - 窗口最小尺寸恢复为 `420 × 360`，重新支持缩放至窄屏手机布局。
  - 窄屏桌面合并为单行 `44px` 顶栏（`[三色点] [项目/会话或工作区 ⌄]      [设置] [右侧栏图标]`），移除多余二级标题栏与左侧栏底部重复设置项；点击项目/会话或右侧栏图标（含工作区伴随 AI 栏）均直接全屏铺满展开，顶部自带「← 返回」一键切回。
- **✨ 桌面顶栏与侧栏交互精修**：
  - 校准 macOS 三色信号灯位置（`x: 16, y: 26`）与右侧搜索/设置/收起图标垂直中心 0px 对齐，收紧顶栏比例。
  - 关闭左侧栏收起后的鼠标悬停自动弹出（hover peek），彻底消除展开按钮错位，仅由点击或快捷键显式切换。

---

## v1.2.3 (2026-12-24)

### ⚡ 桌面端真正的一键原地静默自动更新（macOS / Windows / Linux）

- **🔄 彻底替换打开网页的占位更新逻辑**：
  - 在 Tauri 原生桌面壳（`updater.rs`）中完整实现纯 Rust 原地自更新：点击「升级至 vX.Y.Z」直接流式下载目标平台安装包并在按钮上实时展示 `下载中 0%–99%` → `升级中…` 进度（自动识别 macOS / Windows 系统代理并在代理异常时自动直连回退）。
  - 校验包体大小与主程序结构后，后台独立脚本自动等待当前进程退出、同步更新随包 `pigu` CLI、原子替换 `Pigu.app`（带备份失败自动回滚与 `xattr -cr` 解除隔离）或 `Pigu.exe`（支持 SHA-256 校验、锁定进程清理、临时目录迁移与按需 UAC 提权），替换完成后自动重启进入新版本。
  - 前端按钮明确区分「网络不通，重试」与「更新失败，重试」并在悬停提示中展示具体错误原因。

---

## v1.2.2 (2026-12-24)

### 🌉 纯 Rust 内置 MCP Bridge（全面打通本机 CLI 的 SubAgent 与 Team 多智能体协同）、历史会话 100% 无损恢复与远端 SSH 一键升级

- **🤖 纯 Rust 内置 Streamable-HTTP MCP Bridge 与自然语言多智能体**：
  - 在 `pigu-core` 内置纯 Rust 回环 Streamable-HTTP MCP Bridge（及 `pigu mcp-bridge` stdio 桥接子命令），自动为 **Codex / Claude Code / Antigravity / OpenCode / DSH** 等本机 CLI 注入 Pigu 内置工具链（Codex 自动注入 `-c mcp_servers.pigu.url` 与 `600s` 长任务超时、Claude 自动注入临时 `--mcp-config`、OpenCode 自动注入 `OPENCODE_CONFIG_CONTENT`、Antigravity 自动接通 `mcp_config.json`）。
  - 全面打通 **SubAgent 模式** 与 **Team（Swarm）模式**：无论是云端模型还是 Codex / Claude / Antigravity 本机 CLI，均可通过自然语言直接创建并持久化自定义 SubAgent 角色（`subagent_create`）、查询角色与远端节点（`subagent_list`）、派发本地/跨 SSH 子任务（`subagent`）以及拉起并行 Worktree / 跨设备 Team 协作（`swarm_manage`、`swarm_post`、`swarm_task`）。
- **📜 历史会话 100% 无损解码、自动恢复与远端 `opencode-local.db` 迁移**：
  - 补齐 `ToolCallState`、`ToolTime`、内联 `FileAttachment`、`location-switched` / `skill` / `compaction` 等完整协议字段，实测旧库 71,000+ 条历史消息 100% 零丢弃解码；修复消息接口默认 `desc` 倒序与 base64url 游标分页，彻底消除加载转圈与翻页错乱。
  - 保护外部会话完整工具调用记录不被扫描器截断，并在启动时自动从只读旧库无损恢复被截断的会话历史；新增 Linux 远端 `opencode-local.db` 与 `OPENCODE_DB` 自动识别迁移，并将首次大库迁移启动健康检查超时放宽至 60s。
- **🧩 本机 CLI 多子模型、全路径 Skill 发现、桌面插件置顶与左上角排版精修**：
  - 所有本机 CLI 统一归入 `"local"` 分组（修复 `provider not found: local` 与远端误标为「云端 API」的问题），自动读取 `pigu-models-cache.json`、`~/.codex/config.toml` & `models_cache.json`、`~/.claude/settings.json` 等缓存展示完整子模型列表与思考档位。
  - 补齐 `~/.gemini/antigravity-cli/{skills,builtin/skills}`、`~/.gemini/config/skills`、`~/.gemini/config/plugins/*/skills`、`~/.cursor/skills`、`~/.pi/{skills,agent/skills}` 全部 Skill 扫描目录。
  - 「设置 → 拓展 → 插件」中外部桌面插件与「安装桌面插件」按钮不再随切换远程服务器而隐藏，且桌面插件置顶展示。
  - 精修左上角顶栏与 macOS 三色信号灯对齐：搜索、设置、侧栏折叠按钮同行居右，移除下方冗余独立设置行。
- **🚀 修复远程 SSH 服务器一键升级**：
  - 补齐 Tauri SSH 后端对 `target_version` 的版本比对、自动拉取目标版本 Release 压缩包（支持远端直连或本机中转 SSH 管道传输兜底）、原子替换 `~/.pigu/libexec/pigu-bin` 与自动重启验证。

---

## v1.2.1 (2026-12-23)

### 🧩 通用桌面插件工作台底座、8 大原生系统能力与 Pi 历史会话标题修复

- **🛠️ 修复 Pi Session 历史会话标题与内容恢复**：
  - 修复升级后旧版 Pi Session 历史对话全部显示为默认 `Pi Session` 的问题，完整还原真实会话标题、相对路径标识与消息内容，兼容已有本地历史数据无损升级。
- **🧩 通用外部插件工作台与伴随 AI 协同架构（零业务耦合）**：
  - 完整支持外部全屏 `Workspace` 桌面插件（自动监听 `~/.config/pigu/plugins/` 目录变化实现热安装、热重载与卸载，支持自定义左栏 `renderSidebar`、顶栏合并槽位 `renderHeader`、全屏主画布 `renderMain`、聊天内嵌 `InlineCard` 卡片以及与右侧伴随 AI 栏双向上下文联动）。
  - 新增按需展示的左下角统一账号中心（默认 AI 对话视图完全隐藏不打扰，仅在需要账号的插件工作区显示），支持 `Workspace.authProvider` 与 `AuthProvider.getToken` / `ctx.actor.getToken` 跨插件单点登录（SSO）凭据复用与自动去重。
  - 左侧导航支持工作区动态未读红点（`ctx.workspace.setBadge`），优化左栏收起时的窗口控制区避让与简洁导航布局。
- **⚡ 扩展 8 大通用桌面原生能力（支撑音视频会议、聊天 IM、控制台、文档与嵌入式画布插件）**：
  - **屏幕与窗口采集（`desktop.capture`）**：原生 macOS ScreenCaptureKit / Windows DXGI 屏幕与窗口枚举及实时采集流。
  - **透明穿透悬浮层（`desktop.overlay`）**：全屏置顶、支持鼠标穿透与交互切换的桌面批注/悬浮 HUD 窗口。
  - **安全域原生子 WebView（`desktop.media`）**：支持加载本机 `http://127.0.0.1:*` 或 `https://` 隔离承载面（硬件回声消除摄像头及嵌入式画布）。
  - **浏览器安全授权（`desktop.auth`）**：通用 RFC 8252 回环 OAuth 2.0 + PKCE 回调服务，告别手贴高权限密钥。
  - **受控本地流式录制（`desktop.recording`）**：路径隔离防穿越的本地音视频分片与关键帧目录落盘服务。
  - **系统钥匙串密钥存储（`desktop.secrets`）**：按插件 ID 严格隔离的原生凭据存储（macOS 登录钥匙串 stdin 写入、Windows DPAPI `CurrentUser`、Linux Secret Service）。
  - **系统通知直达与 OS 角标聚合（`NotifyOptions.workspace` + `desktop.badge`）**：点击系统通知直达目标插件子路由，并跨插件聚合未读数同步至 macOS/Linux Dock 与 Windows 任务栏叠加角标。
  - **桌面插件一键安装与在线更新（`desktop.plugins` +「设置 → 拓展 → 插件」）**：支持 HTTPS 清单链接与本地目录导入、SHA-256 校验与原子替换、自定义目录源订阅检查更新、一键重载与磁盘彻底卸载。

---

## v1.2.0 (2026-12-22)

### 🦀 全面纯 Rust 化重构（Tauri v2 桌面壳 + 纯 Rust 后端引擎与 CLI）与工业级流式网络容错

- **🚀 桌面壳全面从 Electron 迁移至 Rust + Tauri v2，体积与冷启动双双跃升**：
  - 彻底移除 Electron 运行时与外部 Bun Sidecar，将纯 Rust 后端引擎（`pigu-server`）静态内嵌进桌面主进程，并随包附带纯 Rust 单文件 `pigu` CLI（仅 ~11 MB，稳态冷启动 ~40 ms）；macOS 安装包压缩体积降至 ~38 MB，Windows 便携包大幅瘦身。
  - 原生实现窗口控制、系统通知、文件选择器、SSH 隧道与 Askpass 认证、Windows WSL 发行版管理、本机与远程多设备内嵌 VS Code（含独立弹窗与 AI 双向桥接）及 macOS / Windows 跨平台原生麦克风录音输入。
  - 完整兼容 v1.1.0 老版本客户端平滑升级（保持 `Pigu.app/Contents/MacOS/Pigu`、`Contents/Resources/opencode-cli` 与 Windows `Pigu.exe` 升级校验路径），自动只读迁移旧版 `~/.local/share/opencode` 与 `~/.config/opencode/mobile-robots.json`（飞书 / QQ / 微信机器人配置无缝继承）。
- **⚙️ 10-Crate 纯 Rust 后端引擎与 `pigu` CLI 全能力落地**：
  - 完整重写并交付 `pigu-schema`、`pigu-db`、`pigu-pty`、`pigu-providers`、`pigu-tools`、`pigu-core`、`pigu-swarm`、`pigu-mobile`、`pigu-server`、`pigu-cli` 全栈 Rust 后端，所有数据与服务彻底品牌化为 `pigu`。
  - 原生支持 9 大模型厂商协议（OpenAI Chat / Responses、Anthropic、Gemini 及各大兼容端点）、4 大原生 CLI 引擎（Antigravity、Claude Code、Codex、DSH）与外部历史会话自动发现同步；原生提供文件/Git/PTY 终端、MCP 客户端、可视化 `.md` 长期记忆、Skills、Artifacts 沙盒、SubAgent / Team 多智能体编排与 Worktree 隔离合并、飞书/QQ/微信三端机器人以及 `pigu service` 后台守护管理。
- **🛡️ 工业级网络流式容错与断连自愈（对齐 Codex / Claude Code / OpenCode）**：
  - 显式收紧 LLM HTTP 连接池空闲回收（15s）与 TCP Keepalive（15s），从根源避免长耗时 Shell 任务后复用半开连接引发的 `ECONNRESET` 断流。
  - 升级为最多 5 次带 ±20% 随机 Jitter 的指数退避重试（超时类单独限 3 次），严格尊重 `Retry-After` / `retry-after-ms` / `x-should-retry` 响应头，并对账单/额度硬封顶型 429 快速失败；采用**分层提示策略**（前 2 次 ≤ 3s 瞬断完全静默消除红框闪烁，第 3 次起或长等待温和提示并在重试发出时自动清除）。
  - 为四大云协议统一加上 180s SSE 读流空闲超时（支持 `PIGU_STREAM_IDLE_TIMEOUT_SECS` 调节）防止中转站假死转圈；支持流中途断开时完整保留已输出内容并自动注入续写提示无缝续接（单轮最多 2 次）。
- **✨ 极简对话框与体验打磨**：
  - 将记忆、技能与引导等辅助入口收纳至输入框左下角 `+` 菜单，界面更干净聚焦；统一 SubAgent / Team 模式标识与交互体验。

---

## v1.1.0 (2026-12-14)

### ✨ Team 多智能体协同群聊、内嵌多设备 VS Code（含 SSH 远程与 AI 双向联动）与项目文件浏览器

- **🤝 新增 Team（多代理群聊协作）模式与跨设备 SSH 协同**：
  - 对话框协作模式统一命名为 **Agent / SubAgent / Team**，选择 Team 模式后左侧自动切换为群聊式消息流（明确区分用户与各成员发言、`@成员` / `@all` 精准路由唤醒，并隐藏不适用的搜索栏与单模型选择器），右侧自动弹出 Team 协同面板（`Leader` + `Worker` 成员、共享任务进度、工具调用轨迹与成员详情）。
  - 支持本机多 Worker 并行使用隔离 Git Worktree 编码（支持差异预览、串行安全合并与一键清理）及跨设备 SSH Worker 协同：直接复用已连接的 SSH 隧道在远程服务器目录执行并实时回传工具活动与结果，委派子会话在左侧项目列表中自动隐藏不重复刷屏。
  - 加固 Team 权限与生命周期：移除 Worker 通配符授权、对并发创建做去重与回滚、删除主会话时自动清理关联 worktree 与远端会话，并隔离远端 Worker 与本机 Swarm 工具。
- **💻 新增右侧内嵌 VS Code（本机 + 远程 SSH 多设备、独立弹窗与 AI 双向控制）**：
  - 在右侧面板内置极简 VS Code（自动信任工作区、收起冗余顶栏/通知/布局按钮，支持代码、Markdown 与 `.ipynb` Jupyter Notebook 原生编辑及集成终端），右侧停靠时默认极致聚焦单编辑器，拖出或点击独立弹窗时自适应展开右侧文件树与底部终端，并支持多屏并排查看与一键收回。
  - **🌐 完整支持远程 SSH 多设备 VS Code 与同屏双标签**：通过 SSH 反向隧道与自动部署脚本一键打开远端服务器 VS Code（兼容合并远端已有插件与配置，强制 `0700`/`0600` 权限与按设备隔离的独立 Bridge Token），本机与多台 SSH 设备可分别停靠或弹出，互不干扰。
  - **🤖 双向 AI 联动（Layer 1 实时感知 + Layer 2 辅助控制）**：本机/远程顶层会话（含原生 Claude / Codex / Antigravity / DSH CLI）实时感知当前打开文件、光标选区、标签页、LSP 诊断与终端状态，AI 可按需辅助定位代码行、展示 Git/双文件 Diff、开关文件树或在托管终端执行命令；同时对 SubAgent 与 Team Worker 严格隔离，确保辅助控制不干扰后台并行编码。
- **📂 重构右侧「文件」项目目录浏览器与沙盒联动**：
  - 将右侧原「打开文件」升级为直观的项目目录浏览器，点击文件支持即时预览，已开启 VS Code 时自动路由到 VS Code 标签页编辑（Strategy A）；右键菜单同步支持 SSH 远程会话的「在 VS Code 面板编辑」与「复制路径」，并支持在 SubAgent / Team 面板一键打开对应目录的本机或 SSH VS Code。
  - 移除沙盒标签的主动空点入口，保持未触发沙盒预览时的极简右侧栏体验，并随系统明暗主题实时同步内嵌 VS Code 配色。

---

## v1.0.9 (2026-12-13)

### ✨ Subagent 多代理与跨设备 SSH 协作、LaTeX 公式原生复制、自定义界面背景与模型模态标注

- **🧩 新增 Subagent 协作模式、可视化编排面板与跨设备 SSH 调度**：
  - 对话框新增协作模式入口（单模型 / Subagent 模式），开始对话后锁定当前会话模式；切换至 Subagent 模式后自动隐藏对话框模型选择器并在右侧展开极简可视化 Subagent 面板（上层 Main Agent 居中，虚线分隔下层 Subagent 卡片，底部无框检视器）。
  - 支持主代理与各个 Subagent 分别绑定跨厂商模型与思考档位（如 Codex 主代理调度 Claude CLI、Antigravity CLI、PiguToken 云端模型及继承主模型的自定义子代理），直接复用桌面端标准模型选择弹窗。
  - **🌐 支持跨设备 SSH Subagent 协作**：直接复用 Pigu 已连接的 SSH 隧道，每个 Subagent 可独立绑定到本机或指定 SSH 远程服务器及其远端工作目录（支持从远端已有项目一键选择或自定义 `~/...` 路径），模型选择器自动联动展示目标 SSH 设备上的云端模型与远端本地 CLI；支持跨设备前台执行、多轮 `sessionID` 续聊、后台运行通知、主会话中断联动取消，以及在运行记录中一键打开对应的远端 SSH 会话标签页。
  - 支持通过与主代理对话生成规范 V2 YAML 的 `.opencode/agents/<名称>.md` 自定义子代理并实时热加载，支持卡片右上角极简确认移除与按项目启停。
  - 修复 Claude CLI 只读子代理因 `--disallowedTools` 可变参数吞掉提示词导致的启动报错；修复删除原生 Pigu 会话后底层 CLI 日志复活为单 Agent 外部会话的问题，并为外部导入中包含 Pigu `subagent` 调用的历史对话自动恢复 Subagent 模式标识。
- **📐 LaTeX 公式原样复制与引用优化**：
  - 选中行内或块级 KaTeX 公式复制（或选中公式局部文本、引用回复）时自动还原干净的 `$...$` / `$$...$$` LaTeX 源码，并新增块级公式悬浮一键复制与流式渲染稳定性修复；同时优化 Mermaid 图表与图片预览体验。
- **🖼️ 外观新增自定义界面背景**：
  - 在「设置 → 外观」中新增背景图片自定义项，支持上传本地图片并调节透明度与模糊度，自动适配明暗主题。
- **🏷️ 模型列表模态标注与默认多模态模型**：
  - 在「模型」管理页为各模型补充文本 / 图片 / 视频 / 音频模态标注，并整合默认多模态模型选择，移除冗余的独立多模态弹窗。
- **🔧 本地服务、代理与 Windows 构建稳定性修复**：
  - 修正本地服务探活和 PTY 交接对 `0.0.0.0` 监听地址的回环重写与 `NO_PROXY` 补全；修复 Windows CI 构建 CLI 时在无 `unzip` 环境下改用系统内置 `tar.exe` 解压的问题。

---

## v1.0.7 (2026-12-02)

### 🛠️ 修复 Windows 桌面端原地升级循环与全平台自更新可靠性加固

- **🪟 根治 Windows 桌面端在线升级后回退旧版本死循环问题**：
  - 升级脚本等待主进程退出后，主动停止后台 `opencode-cli.exe` 服务，并等待与清理应用目录及 `%APPDATA%\ai.opencode.desktop\cli` 下所有残留的 `Pigu.exe`（`crashpad-handler`、`gpu-process` 等）与 `opencode-cli.exe` 子进程，消除 Windows 文件独占锁导致的覆盖失败。
  - 解压优先调用系统内置 `tar.exe` 提速，并采用带重试的 `robocopy` + 占用文件先重命名 `.pigu-old` 的兜底替换策略，脚本携带 UTF-8 BOM 并通过独立 UTF-8 JSON 配置传参，完整兼容中文路径及含 `[]`/空格目录。
  - 若检测到在压缩包预览临时目录（WinRAR / 7-Zip / Bandizip / 资源管理器）内直接运行，自动迁移安装至 `%LOCALAPPDATA%\Programs\Pigu` 并创建桌面快捷方式；若位于 `C:\Program Files` 等受保护目录则自动请求一次 UAC 提权更新并以普通桌面用户身份重启。
  - 重启前严格校验 `resources\app.asar` SHA-256 与 `opencode-cli.version`，若被第三方安全软件拦截则明确弹窗提示，杜绝静默重启旧版陷入循环。
- **🍎 / 🐧 加固 macOS、Linux 与下载阶段代理回退稳定性**：
  - macOS 只读 `.dmg` 挂载卷或 Gatekeeper `AppTranslocation` 路径下触发自更新时，自动落盘至 `/Applications/Pigu.app`（无写权限时回退 `~/Applications/Pigu.app`）。
  - Linux 自更新改用临时文件写入 + `chmod` + `rename` 原子替换，消除后台服务运行时的 `ETXTBSY (Text file busy)` 报错；更新包下载阶段补齐失效系统代理自动回退直连机制。

---

## v1.0.6 (2026-12-02)

### ✨ LaTeX 数学公式渲染补全、Markdown 表格一键复制、小窗口与界面缩放体验升级

- **📐 补全全链路 LaTeX 数学公式解析与流式渲染**：
  - 在 `@opencode/ui` 与 `@opencode/patchmark`（块级、行内与流式尾部自愈解析器）完整支持标准 `\[ ... \]` 块级公式、跨多行 `$$ ... $$` 以及紧贴段落的数学块定界符，修复公式退化显示原始 LaTeX 源码的问题，同时保持转义链接 `\[text\](url)` 与货币符号 `$5`、环境变量 `$HOME` 零误判。
- **📋 新增对话回复 Markdown 表格一键复制**：
  - 为每张 Markdown 表格右上角新增悬浮「复制表格」按钮，支持同时写入语义化 HTML `<table>`（可直接粘贴至飞书文档 / Notion / Excel / Word 并保留结构）与制表符分隔纯文本（TSV），并自动从 KaTeX 注释节点还原单元格内的原始公式文本。
- **📱 重构桌面小窗口与手机端顶栏及视图导航**：
  - 修复窄窗口（`< 768px`）下顶栏无法拖动窗口的问题，将「项目 / 会话」选择器与「会话 · 更多…」整合在同一层，抽屉内置完整「项目 → 会话」树与新建/搜索入口，并将「更改」收纳进「更多」菜单，界面更紧凑清晰。
- **🔍 修复「设置 → 通用」界面缩放高于 100% 档位展示并新增步进调节**：
  - 放宽下拉菜单最大高度并启用视口自适应，完整显示 `50%`–`200%`（含 `110%`、`125%`、`150%`、`175%`、`200%`）全部缩放比例，同时新增 `-` / `+` 快捷放大缩小按钮及悬停滚动条提示。

---

## v1.0.5 (2026-11-30)

### 🛠️ 沙盒预览全高修复、远程大上下文压缩防 `E2BIG` 与会话同步稳定性增强

- **🧪 修复桌面端右侧「沙盒预览（Sandbox Preview）」高度被截断为 150px 问题**：
  - 补齐分组标签面板（`tabpanel`）到沙盒根节点及预览容器的完整 `size-full` / `flex-1 min-h-0` 高度继承链，并将预览 `<iframe>` 改为 `absolute inset-0` 全幅填充，彻底消除回退到浏览器默认固有高度 `150px` 导致下方留白的问题。
  - 超长 `HTML` 与 `React TSX` 页面均支持铺满右侧面板剩余空间、内部丝滑滚动及随窗口缩放实时自适应，并同步改善代码源码模式的滚动体验。
- **⚡ 根治远程 Linux 服务器压缩或长提示词报 `E2BIG: argument list too long` 错误**：
  - 当提示词超过 `16 KB` 时，`Antigravity (agy)` 自动切换为 `--input-format stream-json` 流式标准输入管道，`Claude Code (claude)` 自动改走 `-p --input-format text` 标准输入传输，命令行参数零大文本，彻底避开 Linux 内核单参数 `128 KB`（`MAX_ARG_STRLEN`）硬上限。
  - 新增 UTF-8 码点级安全截断保护（`clampPromptToUtf8Bytes`），兜底其余仅支持命令行传参的外部 CLI 引擎；移除 `agy` 原生 `/compact` 对 `--effort low` 的硬编码限制，确保无 `low` 档位的子模型（如 `gemini-pro-orchestrator`、`gpt-oss-120b`）正常执行原生压缩。
- **🔗 修复外部 CLI 提前结束、子会话分裂与侧边栏已收纳会话展示问题**：
  - 在 `Antigravity` / `Claude` / `Codex` 工具调用轮次仅输出思考与空白字符即提前退出时自动原位续写汇报结果，并在流式初始化阶段提前认领子会话 ID，杜绝同一对话产生幽灵分裂会话。
  - 自动剥离标题生成包装词污染并保留纯思考/工具消息的轮次边界；侧边栏完善已收纳会话（Archived Sessions）分组计数、跨设备会话展示与右键收纳交互。
- **🌐 上线中英双语官方交互式网站与 1:1 桌面端操作教程**：
  - 发布双语官网（默认英文、右上角中英实时切换），内置系统架构智能识别下载与 6 步 1:1 交互式工作台及设置教程。

---

## v1.0.4 (2026-11-21)

### ✨ 交互式沙盒、跨引擎可视长期记忆、设备独立热升级与全协议流式防卡死

- **🧪 右侧内置交互式 Artifacts 沙盒（`sandbox_preview`）与 `pigu-builtin` MCP 桥接**：
  - 桌面端右侧新增实时交互式沙盒面板，原生支持独立 HTML/CSS/JS、React（JSX/TSX + Tailwind CSS + Lucide + Recharts）与 SVG 的即时预览与热更新。
  - 内置 `pigu-builtin` MCP 桥接服务，让本地及远程外部 CLI（`Antigravity`、`Claude Code`、`Codex`、`OpenCode`）与各家 API 模型均可直接调用沙盒预览、长期记忆与内置浏览器工具。
- **🧠 双栏 `.md` 可视化长期记忆（全局偏好 / 项目记忆）**：
  - 输入框底部新增「记忆」可视化管理抽屉，支持按全局（`global`）与项目（`project`）双栏管理 `.md` 记忆文件、单条启用/停用开关、手动编辑及跨引擎自动同步（兼容 `CLAUDE.md`、`AGENTS.md`、`.gemini/GEMINI.md`）。
- **🖥️ 本机与远程 SSH 服务器独立版本显示与一键热升级**：
  - 在「设置 → 模型」设备列表中为本机与每台 SSH 远程服务器分别展示当前 Pigu 版本号，并提供独立的「检查升级 / 升级到 vX.Y.Z / 已是最新 / 网络不通，重试」状态按钮，移除「设置 → 通用」中的冗余版本入口。
  - 修复 Linux 远程服务器运行中二进制热更新的 `Text file busy` 报错及缓存降级问题，升级后无感重连新守护进程。
- **📂 项目与会话动态上浮、远程 `$HOME` 外部会话自愈与手机端全面对齐**：
  - 侧边栏项目与会话按最新活跃时间动态上浮，支持会话置顶（Pin）与新消息自动解档；修复远程用户主目录（如 `/home/<user>`）下外部 CLI 历史会话漏同步与被误清理的问题。
  - 飞书 / 微信 / QQ 手机端同步对齐 `.p`（展示各设备版本号与真实活跃项目排序）、`.c`、`.compact`（显示原生 CLI 压缩来源徽标），并在本地服务重启或升级后自动恢复 SSH 远端设备映射。
- **⚡ 根治 API 模型大补丁/长文本流式「假死」与第三方网关断流死锁**：
  - 开启后端 `session.tool.input.delta` 100ms 批量流式推送与前端半截 JSON 线性解码，为 `patch`（补丁）、`write`、`edit` 及通用工具提供首帧文件名展示、实时跳动 `+行数` 徽标与 `O(N)` 零掉帧流式代码预览，并为底部「工作中」增加秒级计时反馈。
  - AI 协议层新增语义级流式活性检测：忽略 SSE `ping` 空心跳续命，对工具参数与正文流式输出实施 **90 秒**无语义进展自动熔断续写；对 Claude `message_stop` 挂起连接（5 秒）及 OpenAI Chat 兼容网关漏发 `[DONE]`（15 秒）执行平滑收敛正常落盘，彻底杜绝卡死。

---

## v1.0.3 (2026-11-18)

### 🛠️ 外部 CLI 自动压缩误判修复与微信多图稳定增强

- **⚡ 修复本地 / 远程外部 CLI 多步调用误触发外层自动压缩与上下文虚高问题**：
  - 对 `local/*` 外部引擎（`Antigravity`、`Claude Code`、`Codex`、`OpenCode`、`DeepSeek Harness` 等）关闭 Pigu 外层的自动压缩（`auto` / `overflow` / `precompute`），交由各 CLI 自身原生上下文机制管理；手动输入 `/compact` 仍正常调用对应 CLI 的原生压缩。
  - 修正外部 CLI 上下文窗口 Token 统计口径，统一记录该轮最后一步的真实窗口占用（忽略多步工具循环的累加计费 Token 与子代理消息），消除进度环上下文百分比虚高。
- **📱 修复微信控制连续发送多张图片报「执行出错」问题**：
  - 微信通道新增同用户多图与紧随文字的防抖自动合并（`900ms` 聚合窗口），将微信相册多选拆包推送的多张图片合并为单次 AI 请求，同时保持纯文字消息零延迟响应。
  - 支持微信原图 `hd_media` / `media` / `thumb_media` 自动兜底及多候选 AES 密钥校验解密，避免解密异常时误标为 `image/png` 触发图片解码报错。
  - 新增会话级串行准入锁、同名图片自动编号去重、远程带图请求 `120s` 超时放宽，以及超长截图内联超限自动回退至 `mobile-inbox` 磁盘路径读取机制；本地 CLI 同步支持合并连续穿插的多条图片消息。

---

## v1.0.2 (2026-11-18)

### ✨ 原生 CLI 命令直通、Windows 无感调用与 SSH 自动部署修复

- **⚡ 本地 / 远程 CLI 原生 `/compact`、`/review`、`/init`、`/goal` 分流与 `/` 补全**：
  - 选中 `Antigravity (agy)`、`Claude Code (claude)`、`OpenAI Codex (codex)` 时，`/compact` 自动调用各引擎原生原地压缩（保留原会话 ID、附件与子代理状态，并将原生检查点摘要同步回 Pigu 时间线）；API 模型继续使用 Pigu 自身压缩。
  - `/review` 在 Codex 下自动调用原生 `codex exec review` 审查管线，在 Claude Code 下直通原生 `/review`；`/init` 在 Claude Code 下直通生成 `CLAUDE.md`；`/goal` 在 Antigravity 与 Claude Code 下直通原生自主目标模式。
  - 输入框 `/` 补全菜单根据当前所选本地引擎动态提示原生斜杠命令（如 `/boost`、`/plan`、`/teamwork`、`/security-review`、`/simplify` 等）及本地/远端自定义 Skills。
- **🪟 修复 Windows 调用外部 CLI（如 Codex）每次弹出 `cmd` 黑框问题**：
  - 为全部本地引擎调用与移动端命令执行补齐 `windowsHide: true`（`CREATE_NO_WINDOW`），并在 Windows 下自动穿透 `codex.cmd` 直接启动底层原生 `codex.exe`（兼容 npm / pnpm / Scoop），彻底消除控制台弹窗与额外包装进程开销。
- **🖥️ 修复全新 SSH 服务器自动安装 Pigu CLI 时的软链接覆盖失败问题**：
  - 修复远端首次自动部署时 `~/.pigu/bin/pigu` 软链接在同步 shim 过程中产生断链导致误报未安装的问题，并优化自动安装失败提示文案。

---

## v1.0.1 (2026-11-17)

### 🛠️ 应用内一键更新、全端版本对齐与体验修复

- **🔄 应用内网络检测与一键原地更新（「设置 → 通用 → 版本」）**：
  - 自动读取系统代理（支持 Clash / FlClash 系统代理与直连回退），探测 GitHub Release 与安装包下载源连通性，支持显示实时进度并一键原地替换重启更新。
- **🔗 本机与远程 SSH 服务端三向版本自动对齐**：
  - 远端或本机服务版本低于客户端时自动升级（远端无法直连 GitHub 时由本机按精确版本号缓存并流式推送）；服务端版本高于客户端时自动保留高版本运行并提示更新本机客户端，杜绝多端混用反向降级。
- **⚡ 修复 macOS 静置高 CPU 占用问题**：
  - 修复侧边栏存在已收纳项目或外部 CLI 目录会话时触发 `/api/project` 高频刷新死循环的问题，静置 CPU 降至 `0%`。
- **🪟 弹窗与表单界面修复**：
  - 修复「新增 / 编辑供应商」等弹窗固定高度截断、密码框掩码及模型选择器连接入口不一致问题；修复「手机端」与「拓展」内表单输入框宽度未撑满问题。
- **🏪 新增 Microsoft Store 官方商店包构建支持**：
  - 新增 Windows 商店 MSIX/AppX 构建流水线、全尺寸 Pigu 品牌图标与商店托管更新适配。

---

## v1.0.0 (2026-11-16)

### 🚀 Pigu v1.0.0 正式版发布

- **📱 手机端远程办公中枢（飞书 / 个人微信 / 钉钉 / 企业微信 / QQ）**：
  - 支持零公网 IP 长连接接入手机端机器人，支持一句话迁移码跨设备迁移配置与防休眠守护；桌面端「设置 → 手机端」界面极简化重构。
  - 打通 **手机端 ↔ 本机 Pigu ↔ 远程 SSH 服务器 ↔ 远程 AI 引擎** 完整三跳控制链路，支持 `.project`、`.chat`、`.model`、`.history`、`.log`、`.sh`、`.send`、`.access` 团队权限控制及自然语言管家调度。
  - `.p`（设备 → 项目）、`.m`（随当前项目设备自动对齐厂家 → 模型）、`.c`（全量顶层会话）、`.send`（项目文件）全面支持二级编号联动、完整分页（`p2`…）、关键词搜索（`? <词>`）与飞书卡片按钮点选，彻底消除移动端信息截断。
  - 支持手机端直接发现远程非 Git 目录与未打开的外部 CLI 会话，并支持手机与远程 SSH 服务器双向互传文件。
- **🔌 多引擎本地 CLI 深度双向同步与 `/compact` 压缩**：
  - 全面强化 `Antigravity (agy)`、`OpenAI Codex (codex)`、`Claude Code (claude)` 与 `DeepSeek Harness (dsh)`（含 v4 Zstandard 压缩存储）的历史按需加载、跨模型上下文桥接、终端续聊实时同步及会话压缩（`/compact`）。
- **🌐 多厂商云端模型与多模态能力升级**：
  - 扩展多供应商协议兼容路由（OpenAI `/v1/responses`、Chat Completions、Anthropic `/v1/messages`、Gemini 等），修复压缩 SSE 流偶发挂起问题。
  - 支持图片、音频、视频与 Office 文档等多模态输入路由与模型能力自动匹配。
- **🖥️ 任意 SSH 服务器自动部署与离线中转升级**：
  - 支持密码（Askpass）与密钥登录任意 Linux / AutoDL 服务器；远端无法直连 GitHub 时自动由本机下载并流式中转安装，支持按安装包 SHA-256 哈希自动升级远端服务与识别 `nvm` 环境下的 CLI。
- **🪶 全平台安装包大幅瘦身**：
  - 去除桌面端构建包内重复 CLI 二进制与前端 SourceMap，macOS 安装包缩减约 `80 MB`，Windows 便携包缩减约 `200 MB`。

---

## v0.0.1 (2026-11-09)

### 🎉 Pigu 首个预览版本发布

- **一端统管本地全生态 AI 编程 CLI**：
  - 零配置自动识别并集成 `Claude Code (claude)`、`OpenAI Codex (codex)`、`OpenCode (opencode)`、`DeepSeek Harness (dsh)`、`Antigravity (agy)`、`Gemini CLI`、`GitHub Copilot`、`Cursor Agent` 与 `Aider`。
  - 全平台（macOS / Windows / Linux）深度识别各客户端真实在用模型，支持直接发现并接管本机及远端 CLI 会话。
- **同一会话跨引擎丝滑切换（Multi-Engine Model Relay）**：
  - 支持在同一会话中自由切换云端 API（如 `PiguToken`）与本地 CLI 智能体，内置跨引擎上下文自动桥接。
- **满血兼容 DeepSeek Harness (`dsh`) 与「大肥鱼」生态**：
  - 零配置自动识别并同步 `~/.dsh` 下的第三方扩展（`dsh-dafeiyu` 与 `dsh-persona-dafeiyu`）。
- **SSH 远程算力直连与开箱即用 PiguToken**：
  - 内置 `PiguToken` 官方模型通道及全界面中英双语实时切换。
