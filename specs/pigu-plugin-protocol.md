# Pigu Plugin Protocol (P3) 开发者指南与协议规范

> **协议版本**：P3 v1（对应 Pigu Desktop `v1.2.1+`）
> **适用对象**：为 Pigu Desktop 开发全屏工作区应用（Workspace）、AI 协同卡片（InlineCard）、统一认证提供方（AuthProvider）以及原生桌面能力集成的插件开发者。

---

## 1. 协议定位与分层架构

**Pigu Plugin Protocol（简称 `P3`）** 是 Pigu Desktop 的桌面应用宿主扩展协议。它把 Pigu 从单一的 AI 对话客户端抽象为**零业务耦合的桌面插件工作台底座**，让第三方和第一方业务插件（如 IM、音视频会议、文档协作、Ontology 工作台、监控控制台等）以原生体验运行在 Pigu 中，并自动获得右侧**伴随 AI 协同栏**、**统一账号中心（SSO）**与**跨平台原生桌面能力**。

### 1.1 双轨扩展原则：P3 与 MCP / Skills 的分工

Pigu 刻意将“面向人的桌面应用宿主”和“面向 AI 的工具与知识协议”拆成两层共存，开发者应按需组合：

| 扩展层 | 协议 / 标准 | 解决什么问题 | 典型形态 |
| :--- | :--- | :--- | :--- |
| **桌面应用与宿主层** | **P3 (`@pigu/plugin/gui`)** | 为**人**提供重交互桌面界面、系统原生能力、跨插件 SSO 与伴随 AI 双向联动 | 全屏 Workspace、聊天气泡 InlineCard、录屏/透明悬浮层、OAuth/钥匙串 |
| **AI 能力与生态层** | **MCP + Skills + Rules** | 为 **AI 引擎**（Antigravity / Claude Code / Codex / Pigu 原生模型）提供工具调用、知识流程与行为规范 | MCP Server、`SKILL.md`、`AGENTS.md` |

> **最佳实践**：复杂业务套件推荐采用 **「P3 GUI 插件（给人用） + 标准 MCP Server / Skills（给 AI 用）」** 的组合——UI 层通过 P3 获得桌面级融合体验，AI 层通过标准 MCP/Skills 让 Pigu 调度的所有底层模型和 CLI 都能直接调用你的业务能力。

### 1.2 协议四层组成

```mermaid
flowchart TB
  subgraph P3["Pigu Plugin Protocol (P3 v1)"]
    direction TB
    M["1. P3 Package & Manifest<br/>目录发现 · plugin.json · SHA-256 校验 · 热重载 · 在线目录源"]
    S["2. P3 Shell & UI Runtime<br/>Workspace · InlineCard · AuthProvider · Context Bridge · Contract"]
    N["3. P3 Native Host APIs (ctx.desktop)<br/>Capture · Overlay · Media Surface · OAuth · Recording · Secrets · Badge"]
    A["4. P3 Agent Bridge<br/>Workspace Context Chips · Deep Links · pigu-card / mcp-app · MCP 配套"]
  end
  M --> S
  S --> N
  S --> A
```

---

## 2. 快速开始：5 分钟跑通第一个 P3 插件

### 2.1 插件目录结构

一个最小可运行的 P3 外部插件目录只需要两个文件：

```text
~/.config/pigu/plugins/acme.notes/
├── plugin.json    # 插件清单（Manifest）
└── gui.js         # 单文件 CommonJS 运行时包（由 Vite / esbuild / Bun 编译产出）
```

### 2.2 编写 `plugin.json`

```json
{
  "id": "acme.notes",
  "name": "Acme Notes",
  "version": "0.1.0",
  "description": "带伴随 AI 联动的轻量笔记工作区",
  "author": "Acme",
  "entry": "gui.js",
  "options": {
    "defaultFolder": "inbox"
  }
}
```

### 2.3 编写插件入口 `src/gui.tsx`

```tsx
import { createSignal } from "solid-js"
import { Plugin, Workspace, InlineCard } from "@pigu/plugin/gui"

export default Plugin.define({
  setup(ctx) {
    const [note, setNote] = createSignal("# 会议记录\n\n- 确认 P3 协议规范")

    // 1. 注册全屏 Workspace（自动出现在左上角应用切换器，路由为 /workspace/acme.notes）
    ctx.add(Workspace, {
      id: "main",
      title: "Acme Notes",
      icon: "workspace",
      renderSidebar(props) {
        return (
          <div style={{ padding: "12px", display: "flex", "flex-direction": "column", gap: "8px" }}>
            <div style={{ "font-weight": 600 }}>文档列表</div>
            <button type="button" onClick={() => props.navigate("doc/welcome")}>
              欢迎文档
            </button>
          </div>
        )
      },
      renderMain(props) {
        const publishContext = () => {
          ctx.workspace.setContext({
            id: "active-note",
            kind: "document",
            label: `笔记 · ${props.subpath || "首页"}`,
            promptContext: note(),
            subpath: props.subpath,
          })
        }

        return (
          <div style={{ padding: "20px", display: "flex", "flex-direction": "column", gap: "12px" }}>
            <div style={{ display: "flex", gap: "8px", "align-items": "center" }}>
              <ctx.ui.Button variant="contrast" onClick={publishContext}>
                附加到伴随 AI 上下文
              </ctx.ui.Button>
              <ctx.ui.Button
                onClick={() =>
                  void ctx.workspace.sendToChat("请基于当前笔记提取 3 条待办事项", {
                    openCompanion: true,
                    context: [
                      {
                        id: "active-note",
                        kind: "document",
                        label: "当前笔记",
                        promptContext: note(),
                        subpath: props.subpath,
                      },
                    ],
                  })
                }
              >
                让 AI 提取待办
              </ctx.ui.Button>
            </div>
            <textarea
              value={note()}
              onInput={(e) => setNote(e.currentTarget.value)}
              style={{ width: "100%", height: "360px", padding: "12px", "font-family": "monospace" }}
            />
          </div>
        )
      },
    })

    // 2. 注册聊天内嵌自定义卡片（拦截 ```acme-todo 代码块）
    ctx.add(InlineCard, {
      id: "todo-card",
      kinds: ["acme-todo"],
      render(props) {
        const data = props.data as { title?: string; items?: string[] } | undefined
        if (!data?.title) return null

        return (
          <div style={{ padding: "12px", border: "1px solid currentColor", "border-radius": "8px" }}>
            <div style={{ "font-weight": 600 }}>{data.title}</div>
            <ul>
              {(data.items ?? []).map((item) => (
                <li>{item}</li>
              ))}
            </ul>
            <ctx.ui.Button size="small" onClick={() => props.openWorkspace("acme.notes", "doc/welcome")}>
              在 Acme Notes 中打开
            </ctx.ui.Button>
          </div>
        )
      },
    })

    // 3. 返回清理函数（插件卸载、禁用或热重载时自动执行）
    return () => {
      ctx.workspace.setContext(null)
      ctx.workspace.setBadge(null)
    }
  },
})
```

### 2.4 构建为单文件 CommonJS Bundle

P3 插件运行在 Pigu 的 SolidJS 宿主进程中。**必须将宿主共享模块设为 `external`**，将插件自己的三方依赖打包进单个 `gui.js` 文件中（不允许拆分多 chunk）。

#### 方式 A：使用 Vite（推荐，支持完整 Solid JSX 编译）

```ts
// vite.config.ts
import { defineConfig } from "vite"
import solid from "vite-plugin-solid"

const HOST_EXTERNALS = [
  "@pigu/plugin/gui",
  "@pigu/plugin/gui/main",
  "@opencode/plugin/gui",
  "@opencode/plugin/gui/main",
  "@opencode/plugin/gui/file",
  "@opencode/plugin/gui/review",
  "@opencode/plugin/gui/browser",
  "@opencode/plugin/rpc",
  "@opencode/schema/rpc",
  "@opencode/client",
  "@opencode/client/effect",
  "@opencode/client/solid",
  "solid-js",
  "solid-js/web",
  "solid-js/store",
  "effect",
]

export default defineConfig({
  plugins: [solid()],
  build: {
    outDir: "dist",
    emptyOutDir: false,
    lib: {
      entry: "src/gui.tsx",
      formats: ["cjs"],
      fileName: () => "gui.js",
    },
    rollupOptions: {
      external: HOST_EXTERNALS,
      output: {
        exports: "named",
        inlineDynamicImports: true,
      },
    },
  },
})
```

> 若你在本仓库 Monorepo 内开发，也可以直接复用 [`@opencode/plugin/gui/vite`](../packages/plugin/src/gui/vite.ts) 提供的 `gui()` Vite 插件。

### 2.5 本地热加载调试

将产物复制（或软链接目录）到 `~/.config/pigu/plugins/acme.notes/` 后：

- Pigu 桌面端内置每 **2 秒**一次的目录指纹监听，修改 `plugin.json` 或重新覆盖 `gui.js` 会自动触发热重载，**无需重启 Pigu**；
- 也可以在 **「设置 → 拓展 → 插件」** 中通过 **本地目录导入**、**HTTPS 清单链接安装** 或直接开关/卸载插件；
- 开发期可设置环境变量 `PIGU_PLUGINS_DIR=/path/to/dev-plugins` 将扫描与安装根目录切到开发目录。

---

## 3. P3 Package & Manifest 规范

对应宿主实现：[`packages/desktop-tauri/src-tauri/src/plugins.rs`](../packages/desktop-tauri/src-tauri/src/plugins.rs)。

### 3.1 插件扫描目录与优先级

Pigu 按以下顺序扫描外部插件根目录（同 ID 首次发现生效，每个根目录下子目录按字典序扫描）：

1. `$PIGU_PLUGINS_DIR`（若已设置且非空，同时作为安装写入的主目录）
2. `~/.config/pigu/plugins/`（优先遵循 `$XDG_CONFIG_HOME`；Windows 回退 `%USERPROFILE%\.config\pigu\plugins\`）
3. `~/.config/opencode/plugins/`（历史兼容目录）

每个插件必须位于根目录的**一级子目录**中，且目录内包含 `plugin.json` 或 `manifest.json`（优先读取 `plugin.json`）。

### 3.2 `plugin.json` 字段规范

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `id` | `string` | 远程必填 / 本地可选 | 插件唯一标识。本地省略时默认取目录名。必须为 1–256 位 ASCII 字符，仅允许 `[a-zA-Z0-9._-]`，不能以 `.` 开头/结尾，不能包含 `..` |
| `name` | `string` | 否 | 在「设置 → 拓展 → 插件」展示的人类可读名称 |
| `version` | `string` | 否 | 语义化版本号（如 `"1.2.0"`），用于在线目录和更新检查比对 |
| `description` | `string` | 否 | 插件简介 |
| `author` | `string` | 否 | 作者或团队名称 |
| `homepage` | `string` | 否 | 文档或仓库主页 URL |
| `entry` | `string` | 否 | CommonJS 入口相对路径。省略时按 `gui.js` → `dist/gui.js` → `index.js` 依次查找（严禁路径穿越） |
| `gui` | `string` | 否 | `entry` 的别名（兼容 `package.json` 习惯） |
| `manifestUrl` | `string` | 否 | 远程清单 URL，用于一键在线检查更新（远程安装时宿主会自动写入） |
| `bundleUrl` | `string` | 否 | 远程 bundle 下载 URL；省略时相对于 `manifestUrl` 解析 `entry`/`gui`（默认 `gui.js`） |
| `sha256` | `string` | 否 | 小写十六进制 SHA-256 摘要。设置后安装/更新将强制校验，不匹配则拒绝写入且不破坏已安装版本 |
| `os` | `("macos" \| "windows" \| "linux")[]` | 否 | 允许运行的操作系统白名单；省略表示全平台支持 |
| `options` | `Record<string, Json>` | 否 | 任意 JSON 对象，运行时透传给插件的 `ctx.options` |
| `mcp` | `Json` | 否 | 声明插件附带的 MCP 服务端元数据（当前版本用于标识 `server: true`；MCP 进程仍通过 Pigu MCP 配置接入） |

### 3.3 保留 ID 与安全约束

- **保留命名空间**：外部插件 ID **不得等于或嵌套在**以下内置插件 ID 下（例如 `vscode.extra` 会被拒绝）：
  `opencode`、`pigu`、`context`、`btw`、`debug`、`terminal`、`file`、`review`、`details`、`browser`、`pairing`、`updater`、`ssh`、`wsl`、`microsoft-office`、`sources`、`goal`、`sandbox`、`subagent`、`swarm`、`vscode`。
- **体积上限**：
  - 远程 `plugin.json` ≤ **256 KiB**
  - `gui.js` bundle ≤ **16 MiB**（必须是合法 UTF-8 JavaScript）
  - 远程目录源 `catalog.json` ≤ **1 MiB**
- **下载 URL 约束**：仅允许 `https://`；本地联调允许回环 `http://127.0.0.1`、`http://localhost`、`http://[::1]`。禁止明文公网 HTTP 与 `file://`。
- **原子安装与替换**：安装与更新先写入临时目录 `.staging-<id>-<uuid>`，校验通过后通过备份目录原子交换到 `<root>/<id>/{plugin.json, gui.js}`，失败时自动回滚，绝不损坏旧版本。

### 3.4 在线插件目录源（Catalog JSON）规范

团队或企业可以托管一个 `catalog.json`，用户在「设置 → 拓展 → 插件」配置目录源 URL（或通过环境变量 `PIGU_PLUGIN_CATALOG_URL` 预设）后即可浏览列表并一键安装/升级：

```json
{
  "plugins": [
    {
      "id": "pq.workspace",
      "name": "PQ Workspace",
      "version": "1.0.0",
      "description": "团队协作、文档与 Ontology 工作台",
      "author": "PQ Team",
      "homepage": "https://example.com/pq",
      "manifestUrl": "./pq-workspace/plugin.json",
      "sha256": "<64-char-hex-optional>",
      "os": ["macos", "windows", "linux"]
    }
  ]
}
```

> `manifestUrl` 支持相对路径（相对于 `catalog.json` URL 解析）或完整 `https://` URL。更新检测优先比对 `version`，未填 `version` 时回退比对 `sha256`。

---

## 4. P3 Runtime 与模块共享约定

对应宿主实现：[`packages/app/src/runtime/plugin/module.ts`](../packages/app/src/runtime/plugin/module.ts)、[`packages/plugin/src/gui/host.ts`](../packages/plugin/src/gui/host.ts)。

### 4.1 宿主共享模块清单

外部 CommonJS 包执行时，宿主通过受控 `require()` 注入以下共享模块实例（确保 Solid 响应式 Owner、Registry Token 与 Effect Schema 对象与宿主保持同一引用）：

- **插件 SDK**：`@pigu/plugin/gui`（运行时自动映射到 `@opencode/plugin/gui`）、`@pigu/plugin/gui/main`、`@opencode/plugin/gui`、`@opencode/plugin/gui/main`、`@opencode/plugin/gui/file`、`@opencode/plugin/gui/review`、`@opencode/plugin/gui/browser`
- **响应式框架**：`solid-js`、`solid-js/web`、`solid-js/store`
- **基础库与协议**：`effect`、`@opencode/plugin/rpc`、`@opencode/schema/rpc`、`@opencode/client`、`@opencode/client/effect`、`@opencode/client/solid`

**注意**：
- 上述模块以外的 `require(...)`（非 Node 内置模块）在运行时会直接报错 `Plugin GUI bundle requires a module the app does not share`，因此插件的第三方 npm 依赖必须打进 `gui.js`。
- Node 内置模块（`fs`、`path`、`node:*` 等）在窗口进程会返回无害的惰性占位对象（inert proxy），不应在渲染进程直接调用。

### 4.2 生命周期与同步 `setup` 约束

```ts
export default Plugin.define({
  os: ["macos", "windows", "linux"], // 可选
  stores: { /* Store.global / Store.session */ }, // 可选
  i18n: { en: { title: "Demo" }, zh: { title: "示例" } }, // 可选
  setup(ctx) {
    // 必须是同步函数！禁止 async setup(ctx)
    return () => {
      // 插件被禁用、重载或窗口关闭时自动触发
    }
  },
})
```

- **`setup(ctx)` 必须同步返回 `Cleanup | void`**；宿主会显式拒绝返回 Promise / thenable 的 `setup`。异步初始化请放到 `createEffect`、`createKeyed`、`createLatest` 或事件回调中，并监听 `ctx.signal.aborted`。
- 所有通过 `ctx.add(...)`、`ctx.provide(...)`、`ctx.dialogs.open(...)` 注册的资源都会在插件卸载/重载/禁用时由宿主自动回收；插件渲染异常由 `ErrorBoundary` 隔离，不会拖垮 Pigu 主界面。
- `Plugin.define` **不要**硬编码插件 ID，宿主会通过 `ctx.id` 注入来自 `plugin.json` 的真实 ID，并自动为命令、存储键、Contract ID 施加命名空间隔离。

---

## 5. P3 Shell & UI 扩展点

完整 TypeScript 定义见：
- Registries：[`packages/plugin/src/gui/registries.ts`](../packages/plugin/src/gui/registries.ts)
- Context：[`packages/plugin/src/gui/context.ts`](../packages/plugin/src/gui/context.ts)
- Host APIs：[`packages/plugin/src/gui/host-apis.ts`](../packages/plugin/src/gui/host-apis.ts)

### 5.1 全屏工作区：`Workspace`

注册 `Workspace` 后，左上角应用切换器会自动出现你的应用入口，路由映射规则为：
- `id` 为 `"main"`、`"default"` 或与 `ctx.id` 相同时 → `/workspace/<pluginId>/*`
- 同一插件注册多个次级工作区（如 `id: "board"`）→ `/workspace/<pluginId>:board/*`

```ts
ctx.add(Workspace, {
  id: "main",
  title: "My App",
  icon: "workspace",        // 可选，使用宿主图标名
  description: "工作区说明", // 可选，悬停提示
  badge: "Beta",            // 可选，静态角标（动态未读数请用 ctx.workspace.setBadge）
  order: 10,                // 可选，升序排列
  showTitle: true,          // 可选，默认 true；false 时隐藏默认标题与底边框
  floatingAiBar: true,      // 可选，默认 true；右侧伴随 AI 收起时是否在底部显示悬浮 AI 输入条
  authProvider: "acme-sso", // 可选，关联共享 AuthProvider.id 以启用跨插件 SSO
  renderHeader(props) {     // 可选，自定义顶栏内容（位于右侧伴随 AI 开关左侧）
    return <Header subpath={props.subpath} />
  },
  renderSidebar(props) {    // 可选，激活此工作区时接管左侧栏目录区
    return <Sidebar navigate={props.navigate} />
  },
  renderMain(props) {       // 必填，全幅主画布
    return <Main actor={props.actor} subpath={props.subpath} context={props.context} />
  },
})
```

> **响应式 Getter 约定**：`props.subpath`、`props.actor`、`props.context` 均为响应式 getter，**请直接在 JSX 或计算函数内通过 `props.subpath` 读取，不要在组件顶层解构**。

### 5.2 伴随 AI 双向联动：`ctx.workspace`

每个 `Workspace` 自动配备 Pigu 右侧可拖拽的**伴随 AI 协同栏**（宽屏并排，窄屏 `< 1024px` 自动切换抽屉）与底部**悬浮 AI 输入条**。插件通过 `ctx.workspace` 与之双向联动：

| 方法 | 说明 |
| :--- | :--- |
| `ctx.workspace.active()` | 响应式获取当前激活的工作区 `{ id, plugin, subpath }`（在普通对话页时为 `undefined`） |
| `ctx.workspace.open(id, subpath?)` | 跳转到任意已注册的 Workspace 及其子路径 |
| `ctx.workspace.openChat()` | 返回原生对话视图 |
| `ctx.workspace.setContext(items \| null)` | 发布或替换当前插件的上下文 Chip（显示在输入框上方，可被用户手动移除，发送时自动序列化为 `<workspace_context>` 注入给 AI）；传 `null` 清空 |
| `ctx.workspace.removeContext(id)` | 移除指定 ID 的上下文 Chip |
| `ctx.workspace.context()` | 响应式读取全部已激活的跨插件上下文 Chip |
| `ctx.workspace.sendToChat(prompt, options?)` | 主动向伴随 AI 发送指令（支持 `openCompanion?: boolean`、`newSession?: boolean`、`context?: WorkspaceContextItem[]`） |
| `ctx.workspace.companionOpen()` / `toggleCompanion(open?)` | 读取或控制右侧伴随 AI 栏展开/收起 |
| `ctx.workspace.setBadge(badge)` | 设置左侧切换器动态角标（数字或短文本；数字值在桌面端自动汇总同步到 OS Dock / 任务栏角标；传 `0` / `""` / `null` 清除） |

**Workspace Deep Link**：在任何聊天 Markdown 或卡片链接中使用 `pigu://workspace/<workspaceId>/<subpath>`，宿主会自动识别为有效本地深链，点击直接打开对应工作区与子路由。

### 5.3 聊天内嵌卡片：`InlineCard`

AI 回复中的围栏代码块支持两种卡片渲染方式（见 [`packages/app/src/runtime/plugin/inline-card.tsx`](../packages/app/src/runtime/plugin/inline-card.tsx)）：

1. **零代码通用卡片（宿主内置）**：当 AI 输出 ```` ```pigu-card ```` 或 ```` ```mcp-app ```` 且 JSON 符合通用结构时，即使没有自定义渲染器，Pigu 也会直接渲染带状态点、字段网格、工作区跳转按钮和快捷回复动作的交互卡片：

   ````markdown
   ```pigu-card
   {
     "kind": "approval",
     "title": "发布申请 · v2.1.0",
     "subtitle": "发起人：Alice",
     "badge": "待审批",
     "status": "warning",
     "description": "包含 Ontology 同步服务与文档插件更新。",
     "fields": [
       { "label": "环境", "value": "Production" },
       { "label": "影响服务", "value": "3 个" }
     ],
     "workspace": { "id": "pq.console", "subpath": "deploys/42", "label": "查看详情" },
     "actions": [
       { "label": "批准发布", "variant": "primary", "prompt": "批准发布单 #42" },
       { "label": "驳回", "variant": "danger", "prompt": "驳回发布单 #42" }
     ]
   }
   ```
   ````

2. **自定义 `InlineCard` 渲染器**：插件通过 `ctx.add(InlineCard, { id, kinds, order?, match?, render })` 接管特定 `kind` 或代码块语言。`render(props)` 收到 `{ kind, raw, data, session, openWorkspace, sendReply }`；若返回 `null` / `undefined` 则优雅回退到默认渲染或代码块。

### 5.4 统一账号中心与跨插件 SSO：`AuthProvider` & `ctx.actor`

- 仅当用户进入 `Workspace` 路由且存在已注册的 `AuthProvider` 时，左下角才会按需显示**统一账号中心**（默认 AI 对话界面完全隐藏不打扰）。
- 多个插件的 `Workspace` 只需配置相同的 `authProvider: "<shared-provider-id>"`，即可共享同一个登录入口，并自动按 ID 去重。

```ts
ctx.add(AuthProvider, {
  id: "acme-sso",
  title: "Acme Cloud",
  description: "企业单点登录",
  actor: () => currentActor(),   // 响应式返回脱敏的 CurrentActor，未登录返回 undefined
  spaces: () => spaces(),        // 可选，多租户/空间切换列表
  async signIn() { /* 弹出登录弹窗或调用 ctx.desktop?.auth.startOAuthLoopback() */ },
  async signOut() { /* 清理 ctx.desktop?.secrets 中的凭据 */ },
  async switchSpace(spaceId) { /* 切换租户 */ },
  async getToken(request) {      // 可选，向其他插件安全签发作用域 Token
    return { token: "...", tokenType: "Bearer", expiresAt: 1766500000 }
  },
})
```

其他插件读取身份或获取跨插件 SSO 凭据：

```ts
const actor = ctx.actor.current() // 脱敏信息：id / displayName / email / workspaceId / roles / authenticated / mode
const grant = await ctx.actor.getToken("acme-sso", { scopes: ["docs:read"], interactive: false })
```

> **安全红线**：原始 `access_token` / `refresh_token` / API Secret **严禁**放入 `CurrentActor` 对象，必须保存在 `ctx.desktop.secrets`（系统钥匙串）或插件自有后端中，仅通过受控的 `getToken()` 按需发放。

### 5.5 其他扩展注册表与插件间契约

除上述核心能力外，`@pigu/plugin/gui` 还提供完整的宿主扩展点：

- **UI 与命令扩展**：`Command`（命令面板与快捷键）、`MenuItem`、`Panel`（侧边标签页）、`SettingsPage`（设置页）、`TitlebarItem`、`ComposerPill`、`CodeBlock` / `CodeBlockAction`、`LinkHandler`、`Slot`、`Style`（注入 CSS）、`Theme`（自定义配色主题）、`Server`。
- **插件间强类型契约**：使用 `Contract.define<T>("<pluginId>.<name>")` 定义接口，提供方通过 `ctx.provide(token, impl)` 发布，消费方通过 `ctx.use(token)` 获得响应式 `Accessor<Live<T>>`（自动处理 `pending` / `active` / `inactive` 状态切换）。
- **宿主内置组件与服务**：`ctx.ui.*`（按钮、对话框、输入框、下拉框、开关、Markdown、代码高亮、设置页布局，自动跟随明暗主题与国际化）、`ctx.stores`（持久化状态）、`ctx.storage`、`ctx.dialogs`、`ctx.toast`、`ctx.attention.notify`、`ctx.system`、`ctx.locale`、`ctx.appearance`。

---

## 6. P3 Native Host APIs（`ctx.desktop`）

在桌面端，`ctx.desktop` 向插件暴露标准桌面操作（`os`、`zoom()`、`launch()`、`reveal()`、`installed()`、`pick()`）以及 **8 大原生系统能力**（Web 环境下 `ctx.desktop` 为 `undefined`，调用前请做空值检查）。

### 6.1 屏幕与窗口采集：`ctx.desktop.capture`

底层基于 macOS ScreenCaptureKit / Windows DXGI 原生实现，直接输出 WebRTC 兼容的 `MediaStream`。

```ts
const sources = await ctx.desktop?.capture?.listSources({
  types: ["screen", "window"],
  thumbnailWidth: 320,
})
const captured = await ctx.desktop?.capture?.startStream({
  sourceId: sources[0].id,
  fps: 15,
  maxWidth: 1600,
  quality: 78,
  includeCursor: true,
})
// captured.stream 可直接绑定 <video> 或发布到 WebRTC PeerConnection
// 结束时调用 await captured.stop()
```

也可调用 `startSession()` / `stopSession()` 直接消费回环 WebSocket 的二进制 JPEG 帧流。

### 6.2 透明穿透悬浮层：`ctx.desktop.overlay`

用于会议全屏批注、字幕条、屏幕 HUD 等置顶透明窗口场景：

```ts
const displays = await ctx.desktop?.overlay?.listDisplays()
const overlay = await ctx.desktop?.overlay?.open({
  html: `<!doctype html><html><body><canvas id="c"></canvas></body></html>`,
  displayId: displays?.[0]?.id,
  ignoreMouse: true,            // 初始鼠标穿透
  alwaysOnTop: true,
  visibleOnAllWorkspaces: true, // macOS 全桌面空间可见
})

await overlay?.setIgnoreMouse(false) // 切换为可绘制交互
await overlay?.send({ type: "tool", name: "pen" })
const off = overlay?.onMessage((msg) => console.log("from overlay:", msg))
```

宿主会自动向悬浮层 HTML 注入透明样式及全局桥接对象 **`window.piguOverlay`**：
- `window.piguOverlay.id: string`
- `window.piguOverlay.send(payload: unknown): void`
- `window.piguOverlay.onMessage(fn: (payload: unknown) => void): () => void`
- `window.piguOverlay.setIgnoreMouse(ignore: boolean): void`
- `window.piguOverlay.close(): void`

### 6.3 安全域原生子 WebView：`ctx.desktop.media`

在主窗口指定区域挂载隔离的 `http://127.0.0.1` 或 `https://` 子 WebView，用于完整摄像头/硬件回声消除（AEC）会议画面或独立隔离画布：

```ts
const caps = await ctx.desktop?.media?.capabilities()
const surface = await ctx.desktop?.media?.openSurface({
  html: `<!doctype html><html><body>...</body></html>`, // 或 url: "https://..."
  shown: true,
  layout: { visible: true, bounds: { x: 260, y: 64, width: 800, height: 500 } },
})
await surface?.send({ action: "join" })
surface?.onMessage((msg) => console.log("from surface:", msg))
// 随容器缩放更新：await surface?.setLayout({ visible: true, bounds })
// 销毁：await surface?.close()
```

通过 `html` 创建的承载面会自动注入全局桥接对象 **`window.piguSurface`**：
- `window.piguSurface.id: string`
- `window.piguSurface.origin: string`
- `window.piguSurface.send(payload: unknown): void`
- `window.piguSurface.onMessage(fn: (payload: unknown) => void): () => void`

### 6.4 浏览器安全授权：`ctx.desktop.auth`（RFC 8252 OAuth 2.0 + PKCE）

由 Rust 宿主生成 CSPRNG `state` 与 `S256` PKCE 参数，并拉起一次性本地回环回调监听（`http://127.0.0.1:<port>/oauth/callback`）：

```ts
const flow = await ctx.desktop?.auth?.startOAuthLoopback({ timeoutMs: 180_000 })
if (flow) {
  const authUrl = new URL("https://auth.example.com/authorize")
  authUrl.searchParams.set("redirect_uri", flow.redirectUri)
  authUrl.searchParams.set("state", flow.state)
  authUrl.searchParams.set("code_challenge", flow.codeChallenge)
  authUrl.searchParams.set("code_challenge_method", flow.codeChallengeMethod) // "S256"

  await ctx.system.open(authUrl.toString())
  const callback = await flow.waitForCallback()
  if (callback.code) {
    // 使用 callback.code + flow.codeVerifier 换取 Token，并存入 ctx.desktop.secrets
  }
}
```

### 6.5 受控本地流式录制：`ctx.desktop.recording`

路径严格限制在用户主目录相对子路径下（防目录穿越），适合会议音视频分片与关键帧落盘：

```ts
const rec = await ctx.desktop?.recording?.startSession({
  rootDir: "AcmeMeet/Recordings",
  folderName: "2026-12-23-standup",
  subdirs: ["snapshots"],
  initialFiles: { "manifest.json": JSON.stringify({ status: "recording" }) },
})
await rec?.appendChunk("audio.webm", base64Chunk)
await rec?.writeFile("snapshots/snap_0001.webp", { dataBase64: frameBase64 })
const finalized = await rec?.finalize({
  "manifest.json": JSON.stringify({ status: "done" }),
  "notes.md": "# 会议纪要",
})
// 历史列表：await ctx.desktop?.recording?.listBundles({ rootDir: "AcmeMeet/Recordings", limit: 20 })
```

### 6.6 系统钥匙串密钥存储：`ctx.desktop.secrets`

按插件 ID 严格隔离的系统级安全存储（macOS 登录钥匙串 / Windows DPAPI `CurrentUser` / Linux Secret Service）：

```ts
const backend = await ctx.desktop?.secrets?.backend() // "keychain" | "dpapi" | "secret-service" | "local-file"
await ctx.desktop?.secrets?.set("oauth.refresh_token", token)
const saved = await ctx.desktop?.secrets?.get("oauth.refresh_token")
await ctx.desktop?.secrets?.delete("oauth.refresh_token")
```

- 键名约束：1–128 位字符，仅允许 `[a-zA-Z0-9._:/-]`。
- 单条密钥值上限：**64 KiB** UTF-8 字符串。
- 插件 A 无法读取插件 B 命名空间下的密钥；跨插件认证请走 `AuthProvider.getToken` + `ctx.actor.getToken`。

### 6.7 系统通知直达工作区与 OS 角标聚合：`ctx.attention.notify` & `ctx.desktop.badge`

```ts
// 1. 发送系统通知，用户点击后直接唤醒窗口并跳转到目标 Workspace 子路由
await ctx.attention.notify({
  id: "msg-9981", // 跨窗口去重 ID
  title: "Alice 发来一条消息",
  message: "P3 协议文档已就绪",
  workspace: {
    id: ctx.id,               // 可省略，默认当前插件
    subpath: "channel/dev",   // 跳转到 /workspace/<id>/channel/dev
  },
})

// 2. 更新未读数（同时更新左栏红点与跨插件聚合后的 OS Dock / 任务栏角标）
ctx.workspace.setBadge(3)
// 或仅操作底层 OS 角标计数：
await ctx.desktop?.badge?.setCount(3)
await ctx.desktop?.badge?.clear()
```

### 6.8 插件安装器与在线更新：`desktop.plugins`

宿主内置了 `desktop.plugins` 原生 RPC（通过 **「设置 → 拓展 → 插件」** 暴露给用户）：
- 支持 **HTTPS `manifestUrl` 安装**、**本地目录导入**、**自定义 `catalogUrl` 订阅浏览**、**一键检查更新**、**一键重载**与**磁盘彻底卸载**；
- 内置插件受保护，不可通过外部接口卸载。

---

## 7. 发布与质量自检清单

在将 P3 插件交付给团队或发布到插件目录源之前，请逐项核对：

1. **ID 合规**：未与保留内置插件 ID 冲突或嵌套，使用反向域名或团队前缀（如 `acme.docs`、`pq.meet`）。
2. **依赖边界正确**：`@pigu/plugin/gui`、`@opencode/plugin/gui`、`solid-js*`、`effect` 均设为 `external`；其余三方包全部打进单文件 `gui.js`，且总大小 ≤ 16 MiB。
3. **`setup` 同步且可逆**：`setup(ctx)` 非 `async`，不抛出未捕获异常；所有定时器、WebSocket、事件监听、Overlay、MediaSurface 都在返回的 `Cleanup` 或 `onCleanup` 中释放。
4. **响应式写法正确**：不解构 `WorkspaceProps` / `InlineCardProps` 的响应式 getter。
5. **凭据安全**：原始 Token 仅存入 `ctx.desktop.secrets`，`CurrentActor` 只包含脱敏展示信息。
6. **平台降级**：对 `ctx.desktop` 及各可选子能力（如 `ctx.desktop?.capture`、`ctx.desktop?.overlay`）做空值判断或提前调用 `ctx.desktop?.media?.capabilities()` 检测。
7. **完整性校验**：发布远程版本时，为 `gui.js` 计算 SHA-256（`shasum -a 256 gui.js`）并填入 `plugin.json` 与 `catalog.json` 的 `sha256` 字段。
8. **热重载验证**：修改 `gui.js` 覆盖安装目录后，确认 2 秒内自动生效且无重复事件监听或状态泄漏。

---

## 8. 源码参考索引

- 外部插件发现、校验、热监听与安装更新（Rust）：[`packages/desktop-tauri/src-tauri/src/plugins.rs`](../packages/desktop-tauri/src-tauri/src/plugins.rs)
- 原生能力桥接与 Overlay / Surface 注入脚本（Rust）：[`packages/desktop-tauri/src-tauri/src/native_hub.rs`](../packages/desktop-tauri/src-tauri/src/native_hub.rs)
- CommonJS 插件加载与模块映射（Frontend）：[`packages/app/src/runtime/plugin/module.ts`](../packages/app/src/runtime/plugin/module.ts)
- Workspace 路由、伴随 AI 上下文桥接与深链解析：[`packages/app/src/runtime/plugin/workspace-host.ts`](../packages/app/src/runtime/plugin/workspace-host.ts)、[`packages/app/src/shell/workspace/workspace-route.tsx`](../packages/app/src/shell/workspace/workspace-route.tsx)
- InlineCard 解析与内置通用卡片：[`packages/app/src/runtime/plugin/inline-card.tsx`](../packages/app/src/runtime/plugin/inline-card.tsx)
- 统一账号中心（SSO 去重与按需展示）：[`packages/app/src/shell/titlebar/account-center.tsx`](../packages/app/src/shell/titlebar/account-center.tsx)
- 完整 TypeScript SDK 定义：[`packages/plugin/src/gui/registries.ts`](../packages/plugin/src/gui/registries.ts)、[`packages/plugin/src/gui/context.ts`](../packages/plugin/src/gui/context.ts)、[`packages/plugin/src/gui/host-apis.ts`](../packages/plugin/src/gui/host-apis.ts)
- 内置 GUI 插件编写范式参考：[`packages/gui-plugins/README.md`](../packages/gui-plugins/README.md)
