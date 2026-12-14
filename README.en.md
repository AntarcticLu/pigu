<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-en-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-en-light.svg" />
  <img alt="Pigu — Top-tier AI compute, right inside your daily chat and desktop workbench" src="docs/assets/hero-en-dark.svg" width="100%" />
</picture>

<br />

<p>
  <a href="https://antarcticlu.github.io/pigu/"><img src="docs/assets/btn-website-en.svg" height="40" alt="Website" /></a>&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html"><img src="docs/assets/btn-docs-en.svg" height="40" alt="User Guide" /></a>&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz"><img src="docs/assets/btn-macos-en.svg" height="40" alt="macOS Download" /></a>&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip"><img src="docs/assets/btn-windows-en.svg" height="40" alt="Windows Download" /></a>
</p>

<p>
  <a href="README.md">简体中文</a> &nbsp;·&nbsp;
  <strong>English</strong> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/">Website</a> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html">User Guide</a> &nbsp;·&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest">Releases</a>
</p>

<p>
  <a href="https://github.com/AntarcticLu/pigu/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/AntarcticLu/pigu?style=flat-square&label=release&color=ff6b2b" /></a>
  <a href="https://github.com/AntarcticLu/pigu/stargazers"><img alt="Stars" src="https://img.shields.io/github/stars/AntarcticLu/pigu?style=flat-square&color=eab308" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-MIT-52525b?style=flat-square" /></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-27272a?style=flat-square" />
</p>

</div>

---

## 01 · Core Capabilities

- **Multi-Agent Collaboration (`Agent / SubAgent / Team`)**: Switch seamlessly right from the composer—**SubAgent** hub-and-spoke delegation across mixed models and remote SSH hosts (with conversational `.opencode/agents/*.md` management and isolated sub-contexts), and **Team** full-mesh group chat (`Leader + Worker`) with direct `@member` routing, isolated local Git Worktrees with diff merge, and cross-device SSH workers.
- **Native Multi-Device Embedded VS Code (with 2-Way AI Sync & Files Browser)**: Edit local and remote SSH workspaces directly in the side panel without jumping out to a separate IDE—minimal single-editor focus when docked, adaptive right file tree + bottom terminal when popped out to another display, native `.ipynb` Notebook support, simultaneous Local + SSH side-by-side tabs (scoped tokens & `0600` isolation), 2-way AI editor/terminal awareness (strictly isolated from SubAgent/Team workers), plus a built-in project **Files** browser whenever VS Code isn't running.
- **Unify 9+ Local Coding CLIs**: Zero-config discovery and real-time 2-way sync across `Claude Code`, `OpenAI Codex`, `Antigravity`, `OpenCode`, `DeepSeek Harness`, `Gemini CLI`, `Cursor`, `Copilot`, and `Aider`.
- **Lossless Mid-Session Relay**: Switch freely between local CLI agents and cloud APIs (OpenAI, Anthropic, Gemini, DeepSeek, or custom endpoints) inside the same thread, with native `/compact`, `/review`, `/init`, and `/goal` passthrough.
- **Zero-App Mobile IM Control**: Connect **Feishu (Lark), WeChat, DingTalk, WeCom, and QQ** with no public IP or port forwarding. Full 3-hop `Phone ⇄ Local Pigu ⇄ Remote SSH` control, high-speed file delivery, group compute sharing, `.access` permissions, and full audit trails.
- **Live Artifacts Sandbox & Visual `.md` Memory**: Render `HTML / CSS / JS`, `React (JSX / TSX + Tailwind + Recharts)`, and `SVG` right in the side panel via the built-in `pigu-builtin` MCP bridge; toggle and edit Global and Project `.md` rules synced automatically to `CLAUDE.md`, `AGENTS.md`, and `.gemini/GEMINI.md`.
- **Zero-Preinstall SSH & 1-Click Hot Upgrade**: Connect to any Linux or GPU compute node (with local binary stream relay for air-gapped networks), inspect per-device versions, and hot-upgrade remote daemons in one click. Built-in 100ms live patch previews and 90s semantic stall recovery eliminate streaming hangs.

---

## 02 · Head-to-Head Comparison

| Dimension | **Pigu v1.1.0** | ORCH | T3 Code | Agents Anywhere | Alma |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **Multi-Agent** | **✓ SubAgent + Team Chat** | △ CLI Queue / Worktree | △ Subagents (No Team Chat) | ✕ Single-Session Mgmt | △ Native CLI Only |
| **Cross-Device SSH** | **✓ Cross-Host + 86.5MB Auto** | ✕ Local Worktree Only | ✓ SSH / Cross-Host | △ Connector + Backend | ✕ Local / LAN Relay |
| **Embedded VS Code** | **✓ Local/SSH + 2-Way AI** | ✕ Terminal Only | ✕ Diff Only / External IDE | △ Light File & Term View | ✕ No Embedded IDE |
| **Engines & Cloud** | **✓ Core + 9 CLIs + Cloud API** | △ External CLIs Only | △ External CLIs (w/ ACP) | △ 3 External CLIs Only | ✓ Cloud API + Ext. CLIs |
| **Mobile & Sharing** | **✓ 5 IMs Zero-App + Groups** | ✕ No Mobile | △ Separate App / Web | △ Separate App / Web | △ Separate App (LAN) |
| **Open Source Core** | **✓ MIT + Built-in Engine** | ✓ MIT (No Core Engine) | ✓ MIT (No Core Engine) | ✓ Apache-2.0 (No Core) | ✕ Closed Source |

> **Ultra-Slim Footprint**: macOS Desktop **243 MB** (vs OpenCode 288 MB / Codex 510 MB), Windows Portable **278 MB**, Linux single-file server **86.5 MB**.

---

## 03 · Download & Install

### One-Line Install & Upgrade (macOS / Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/AntarcticLu/pigu/dev/install | bash
```

### Direct Release Packages ([GitHub Releases](https://github.com/AntarcticLu/pigu/releases/latest))

| Platform | Architecture | Package | Setup |
| :--- | :--- | :--- | :--- |
| **macOS (Apple Silicon)** | `M1 / M2 / M3 / M4` | [**`pigu-darwin-arm64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz) | Drag `Pigu.app` into `Applications` |
| **macOS (Intel)** | `x86_64` | [**`pigu-darwin-x64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-x64.tar.gz) | Drag `Pigu.app` into `Applications` |
| **Windows (Portable)** | `Windows 10 / 11 (x64)` | [**`pigu-windows-x64.zip`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip) | Extract and launch **`Pigu.exe`** |
| **Linux / Compute Node** | `x86_64` | [**`pigu-linux-x64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-x64.tar.gz) | Single-binary daemon, or auto-deployed via SSH |
| **Linux (ARM64)** | `aarch64 / arm64` | [**`pigu-linux-arm64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-arm64.tar.gz) | Same as above |

---

## 04 · Star History

<div align="center">
  <a href="https://star-history.com/#AntarcticLu/pigu&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date&theme=dark" />
      <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date" width="100%" />
    </picture>
  </a>
</div>
