<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-en-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-en-light.svg" />
  <img alt="Pigu — One native AI workbench for every CLI, P3 plugin, SDK, and device" src="docs/assets/hero-en-dark.svg" width="100%" />
</picture>

<br />

<p>
  <a href="https://antarcticlu.github.io/pigu/"><img src="docs/assets/btn-website-en.svg" height="40" alt="Website" /></a>&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html"><img src="docs/assets/btn-docs-en.svg" height="40" alt="User Guide" /></a>&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz"><img src="docs/assets/btn-macos-en.svg" height="40" alt="macOS Download" /></a>&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip"><img src="docs/assets/btn-windows-en.svg" height="40" alt="Windows Download" /></a>
</p>

<p>
  <a href="README.md">English</a> &nbsp;·&nbsp;
  <strong>简体中文</strong> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/">产品官网</a> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html">教程文档</a> &nbsp;·&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest">Releases</a>
</p>

<p>
  <a href="https://github.com/AntarcticLu/pigu/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/AntarcticLu/pigu?style=flat-square&label=release&color=ff6b2b" /></a>
  <a href="https://github.com/AntarcticLu/pigu/stargazers"><img alt="Stars" src="https://img.shields.io/github/stars/AntarcticLu/pigu?style=flat-square&color=eab308" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-MIT-52525b?style=flat-square" /></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux%20%7C%20Android-27272a?style=flat-square" />
</p>

</div>

---

## 快速安装

### 一行命令安装与升级（macOS / Linux）

```bash
curl -fsSL https://raw.githubusercontent.com/AntarcticLu/pigu/dev/install | bash
```

自动安装桌面端与 `pigu` CLI；再次执行同一命令即可无损原地升级。

### 直接下载安装包（[GitHub Releases](https://github.com/AntarcticLu/pigu/releases/latest)）

| 操作系统 | 下载包 | 体积 | 使用方式 |
| :--- | :--- | :---: | :--- |
| **macOS (Apple Silicon)** | [`pigu-darwin-arm64.tar.gz`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz) | ~42 MB | 解压后将 `Pigu.app` 拖入「应用程序」 |
| **macOS (Intel)** | [`pigu-darwin-x64.tar.gz`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-x64.tar.gz) | ~43 MB | 解压后将 `Pigu.app` 拖入「应用程序」 |
| **Windows (x64 便携版)** | [`pigu-windows-x64.zip`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip) | ~40 MB | 解压后直接运行 `Pigu.exe` |
| **Linux (x64 / ARM64)** | [`x64`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-x64.tar.gz) · [`arm64`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-arm64.tar.gz) | ~6 MB | 单文件服务端，或由桌面端 SSH 自动部署 |
| **Android (ARM64 平板 / 手机)** | [`pigu-android-arm64.apk`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-android-arm64.apk) | ~48 MB | 直接安装 APK（内置 Rust 内核、支持 P3 插件、原生 SSH 与 Pyodide Python） |
| **Pigu SDK 与独立 CLI** | [`TypeScript`](packages/pigu-sdk) · [`Python`](sdks/python) · [`Java 17`](sdks/java) · [`Releases`](https://github.com/AntarcticLu/pigu/releases/latest) | ~6 MB 内核 | 零依赖三语言 SDK 包 + 独立 `pigu-cli`（[入门示例](examples/README.md)） |

> **macOS 手动下载提示**：若通过浏览器手动解压拖入遇到系统拦截提示，执行一次 `xattr -cr /Applications/Pigu.app` 即可（使用上方一行安装命令会自动处理）。

---

## 核心能力

- **统管 9+ 主流 AI CLI 与云端 API**：零配置发现并双向实时同步 `Claude Code`、`OpenAI Codex`、`Antigravity`、`OpenCode`、`DeepSeek Harness`、`Gemini CLI`、`Cursor`、`Copilot`、`Aider`，同时兼容 OpenAI、Anthropic、Gemini、DeepSeek 及任意自定义接口。
- **同会话跨引擎热切不失忆**：对话中途随时切换本地 CLI 与云端模型，自动衔接上下文并隔离多会话思考过程，直通 `/compact`、`/review`、`/init`、`/goal` 原生指令。
- **P3（Pigu Plugin Protocol）跨系统插件生态**：一套轻量、热加载、支持原生宿主 API 与全面 AI 联动的跨平台插件协议（如 `Pigu Work`、`Pigu Cut`、`Pigu Clash`），桌面端与安卓端共享扩展能力（[P3 协议规范](specs/pigu-plugin-protocol.md)）。
- **零依赖 Pigu SDK（TypeScript · Python · Java 17）**：将仅约 `6 MB` 的纯 Rust Agent 内核直接嵌入任意网页、智能客服或企业业务系统，支持 `pigu serve` 与 stdio JSON-RPC、多租户 `namespace` 隔离、宿主回调工具、结构化 JSON 输出与审计钩子（[入门示例](examples/README.md)）。
- **原生桌面端与 Android 随身编程工作台**：基于 Rust + Tauri v2（桌面端约 `42 MB`，Android ARM64 APK 约 `48 MB`），安卓端 `0.6s` 冷启动、免装 Termux，原生支持 P3 插件、离线 Pyodide 运行 `.py` / `.ipynb` 及纯 Rust `russh` 远控算力。
- **多智能体协同（`Agent / SubAgent / Team`）**：支持跨模型 `SubAgent` 隔离分治，以及 `Leader + Worker` Team 群聊协作、独立 Git Worktree 改码合并与跨机 SSH Worker 并行交付。
- **内置文件树、轻量代码编辑器与 Jupyter Notebook（本机与 SSH）**：无需切出应用即可浏览、新建、重命名并编辑本机与远端 SSH 代码，内置 CodeMirror 6（默认只读、快捷键秒切编辑与 `⌘S` 保存）与原生 `.ipynb` 持久化 Python 内核执行（图表、表格与一键让 AI 修复报错）。
- **对话内交互 HTML、图片与零预装 SSH**：沙箱内直接渲染可交互 HTML/SVG 组件、Mermaid 图表与图片，搭配同步 `CLAUDE.md` / `AGENTS.md` / `GEMINI.md` 的可视化记忆，以及约 `6 MB` 单文件 SSH 后端自动部署（无外网环境支持本机中转）。

---

## Star History

<div align="center">
  <a href="https://star-history.com/#AntarcticLu/pigu&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date&theme=dark" />
      <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date" width="100%" />
    </picture>
  </a>
</div>
