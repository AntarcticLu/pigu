<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-en-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-en-light.svg" />
  <img alt="Pigu — One native AI coding workbench for every CLI, cloud model, and remote machine" src="docs/assets/hero-en-dark.svg" width="100%" />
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
| **macOS (Apple Silicon)** | [`pigu-darwin-arm64.tar.gz`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz) | ~40 MB | 解压后将 `Pigu.app` 拖入「应用程序」 |
| **macOS (Intel)** | [`pigu-darwin-x64.tar.gz`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-x64.tar.gz) | ~41 MB | 解压后将 `Pigu.app` 拖入「应用程序」 |
| **Windows (x64 便携版)** | [`pigu-windows-x64.zip`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip) | ~38 MB | 解压后直接运行 `Pigu.exe` |
| **Linux (x64 / ARM64)** | [`x64`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-x64.tar.gz) · [`arm64`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-arm64.tar.gz) | ~5.9 MB | 单文件服务端，或由桌面端 SSH 自动部署 |
| **Android (ARM64 平板 / 手机)** | [`pigu-android-arm64.apk`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-android-arm64.apk) | ~20 MB | 直接安装 APK（内置纯 Rust 内核、原生 SSH 与 Pyodide Python） |

> **macOS 手动下载提示**：若通过浏览器手动解压拖入遇到系统拦截提示，执行一次 `xattr -cr /Applications/Pigu.app` 即可（使用上方一行安装命令会自动处理）。

---

## 核心能力

- **统管 9+ 主流 AI CLI 与云端 API**：零配置发现并双向实时同步 `Claude Code`、`OpenAI Codex`、`Antigravity`、`OpenCode`、`DeepSeek Harness`、`Gemini CLI`、`Cursor`、`Copilot`、`Aider`，同时兼容 OpenAI、Anthropic、Gemini、DeepSeek 及任意自定义接口。
- **同会话跨引擎热切不失忆**：对话中途随时切换本地 CLI 与云端模型，自动衔接上下文，并直通 `/compact`、`/review`、`/init`、`/goal` 原生指令。
- **多智能体协同（`Agent / SubAgent / Team`）**：支持跨模型 `SubAgent` 隔离分治，以及 `Leader + Worker` Team 群聊协作、独立 Git Worktree 改码合并与跨机 SSH Worker 并行交付。
- **内置文件树、轻量代码编辑器与 Jupyter Notebook（本机与 SSH）**：无需切出应用即可浏览、新建、重命名并编辑本机与远端 SSH 代码，内置 CodeMirror 6 语法高亮与原生 `.ipynb` 持久化 Python 内核执行（图表、表格与一键让 AI 修复报错）。
- **对话内交互 HTML、图片与 `.md` 记忆**：沙箱内直接渲染可交互 HTML/SVG 组件、Mermaid 图表与图片，搭配全局/项目双栏可视化记忆，自动同步至 `CLAUDE.md`、`AGENTS.md` 与 `.gemini/GEMINI.md`。
- **零预装 SSH 远控与一键热升级**：直连任意 Linux / GPU 算力节点，自动部署 `~5.9 MB` 单文件后端（无外网环境支持本机中转）并支持一键热更新。
- **纯 Rust 轻量内核 + 插件与多语言 SDK**：Rust + Tauri v2 原生桌面端仅约 `40 MB`，支持工作区插件扩展、内置 MCP Bridge，以及无头 `pigu serve` / stdio JSON-RPC 与 TypeScript / Python / Java SDK。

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
