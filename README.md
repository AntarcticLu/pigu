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
  <strong>English</strong> &nbsp;·&nbsp;
  <a href="README.zh.md">简体中文</a> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/">Website</a> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html">User Guide</a> &nbsp;·&nbsp;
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

## Install

### One-Line Install & Upgrade (macOS / Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/AntarcticLu/pigu/dev/install | bash
```

Installs both the desktop app and `pigu` CLI. Re-run the same command anytime for lossless in-place upgrades.

### Direct Downloads ([GitHub Releases](https://github.com/AntarcticLu/pigu/releases/latest))

| Platform | Package | Size | Setup |
| :--- | :--- | :---: | :--- |
| **macOS (Apple Silicon)** | [`pigu-darwin-arm64.tar.gz`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz) | ~42 MB | Extract and drag `Pigu.app` into `Applications` |
| **macOS (Intel)** | [`pigu-darwin-x64.tar.gz`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-x64.tar.gz) | ~43 MB | Extract and drag `Pigu.app` into `Applications` |
| **Windows (x64 Portable)** | [`pigu-windows-x64.zip`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip) | ~40 MB | Extract and run `Pigu.exe` |
| **Linux (x64 / ARM64)** | [`x64`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-x64.tar.gz) · [`arm64`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-arm64.tar.gz) | ~6 MB | Single binary, or auto-deployed via SSH |
| **Android (ARM64 Tablet & Phone)** | [`pigu-android-arm64.apk`](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-android-arm64.apk) | ~48 MB | Install APK (Rust core, P3 plugins, pure-Rust SSH & Pyodide Python) |
| **Pigu SDKs & CLI** | [`TypeScript`](packages/pigu-sdk) · [`Python`](sdks/python) · [`Java 17`](sdks/java) · [`Releases`](https://github.com/AntarcticLu/pigu/releases/latest) | ~6 MB core | Zero-dep SDK packages + standalone `pigu-cli` ([starter examples](examples/README.md)) |

> **macOS manual download tip**: If Gatekeeper blocks an app dragged manually from a browser download, run `xattr -cr /Applications/Pigu.app` once (the one-line installer handles this automatically).

---

## Capabilities

- **Unify 9+ AI Coding CLIs & Cloud APIs**: Zero-config discovery and live 2-way sync across `Claude Code`, `OpenAI Codex`, `Antigravity`, `OpenCode`, `DeepSeek Harness`, `Gemini CLI`, `Cursor`, `Copilot`, and `Aider`, alongside OpenAI, Anthropic, Gemini, DeepSeek, and custom endpoints.
- **Lossless Mid-Thread Model Switching**: Hot-swap between local CLIs and cloud models inside the same conversation without losing context, with isolated multi-session reasoning and native `/compact`, `/review`, `/init`, and `/goal` passthrough.
- **P3 (Pigu Plugin Protocol) Cross-OS Ecosystem**: Extend both Desktop and Android with lightweight, hot-reloading plugins (such as `Pigu Work`, `Pigu Cut`, and `Pigu Clash`) featuring native host APIs, MCP support, and full bidirectional AI collaboration ([P3 protocol spec](specs/pigu-plugin-protocol.md)).
- **Zero-Dependency Pigu SDK (TypeScript · Python · Java 17)**: Embed Pigu's `~6 MB` pure-Rust agent kernel into web apps, support bots, or enterprise systems via `pigu serve` or stdio JSON-RPC—complete with `namespace` tenant isolation, host callback tools, structured JSON output, and audit hooks ([starter examples](examples/README.md)).
- **Native Desktop & Android Workbench**: Built with Rust + Tauri v2 (`~42 MB` desktop, `~48 MB` Android ARM64 APK) with `0.6s` cold start, no Termux required, offline Pyodide `.py`/`.ipynb` execution, P3 plugin support, and pure-Rust `russh` remote compute.
- **Multi-Agent Collaboration (`Agent / SubAgent / Team`)**: Delegate isolated tasks to mixed-model SubAgents, or run a `Leader + Worker` Team chat with isolated Git Worktrees, diff merging, and cross-machine SSH workers.
- **Built-in Code Editor, File Tree & Jupyter Notebooks (Local & SSH)**: Browse, create, rename, and edit local or remote SSH files side-by-side in CodeMirror 6 (read-only by default, instant edit toggle & `⌘S` save) and run native `.ipynb` cells with persistent Python kernels, plots, and 1-click AI error fixing.
- **Inline Interactive HTML, Media & Zero-Preinstall SSH**: Render sandboxed interactive HTML/SVG widgets, Mermaid diagrams, and images inside chat with visual `CLAUDE.md` / `AGENTS.md` / `GEMINI.md` memory, plus 1-click `~6 MB` SSH backend auto-deployment (including air-gapped local relay).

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
