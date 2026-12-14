<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.svg" />
  <img alt="Pigu — 把顶级 AI 算力，装进日常聊天框与桌面工作台" src="docs/assets/hero-dark.svg" width="100%" />
</picture>

<br />

<p>
  <a href="https://antarcticlu.github.io/pigu/"><img src="docs/assets/btn-website.svg" height="40" alt="产品官网" /></a>&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html"><img src="docs/assets/btn-docs.svg" height="40" alt="教程文档" /></a>&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz"><img src="docs/assets/btn-macos.svg" height="40" alt="下载 macOS" /></a>&nbsp;
  <a href="https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip"><img src="docs/assets/btn-windows.svg" height="40" alt="下载 Windows" /></a>
</p>

<p>
  <strong>简体中文</strong> &nbsp;·&nbsp;
  <a href="README.en.md">English</a> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/">产品官网</a> &nbsp;·&nbsp;
  <a href="https://antarcticlu.github.io/pigu/guide.html">教程文档</a> &nbsp;·&nbsp;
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

## 01 · 核心能力

- **Multi-Agent 三形态协同（`Agent / SubAgent / Team`）**：输入框一键切换单代理与多智能体协作——`SubAgent` 主从分治（支持跨厂商混搭模型与对话式管理 `.opencode/agents/*.md`，隔离上下文节省主会话 Token）；`Team` 网状群聊（`Leader + Worker` 全互联，支持 `@成员` 直达唤醒任意成员、本机隔离 Git Worktree 并行改码与差异合并，以及跨设备 SSH Worker 联合交付）。
- **右侧原生联动多设备 VS Code（含 AI 双向控制与文件浏览器）**：无需切去外部独立 IDE，右侧栏直接联动本机与远程 SSH 设备的 VS Code——停靠时极简聚焦单编辑器，拖出独立弹窗后自适应展开右侧文件树与底部终端，原生支持 `.ipynb` Notebook 与多设备同屏双开（独立作用域 Token + `0600` 隔离）；AI 可实时感知当前聚焦文件/选区/终端输出并辅助定位（对 SubAgent/Team Worker 严格隔离），未启动 VS Code 时内置右侧「文件」目录浏览器随时看码。
- **统管 9 大厂商 CLI**：零配置发现并同步本机与远端的 `Claude Code`、`OpenAI Codex`、`Antigravity`、`OpenCode`、`DeepSeek Harness`、`Gemini CLI`、`Cursor`、`Copilot`、`Aider`，原终端与桌面端双向实时续聊。
- **同窗跨引擎换脑不失忆**：同一条会话中途随时切换本地 CLI 与云端多协议 API（OpenAI、Anthropic、Gemini、DeepSeek 及自定义接口），自动桥接上下文并直通各引擎原生 `/compact`、`/review`、`/init`、`/goal`。
- **免装新 App 手机远控**：无需公网 IP 与内网穿透，一键接入 **飞书、微信、钉钉、企业微信、QQ**。打通「手机 ⇄ 本机 Pigu ⇄ 远程服务器」三跳控制与双向文件互传，支持拉群共享算力、`.access` 权限白名单与全程留痕。
- **Artifacts 实时沙盒与双栏 `.md` 长期记忆**：桌面端右侧原生渲染 `HTML / CSS / JS`、`React (JSX / TSX + Tailwind + Recharts)` 与 `SVG`（通过内置 `pigu-builtin` MCP 全引擎共享）；输入框一键展开「全局记忆 / 项目记忆」双栏抽屉，自动同步写入 `CLAUDE.md`、`AGENTS.md` 与 `.gemini/GEMINI.md`。
- **任意 SSH 直连与一键热升级**：密码或密钥连接 AutoDL 与内网 Linux 服务器（无外网环境由本机自动流式中转部署），每台设备独立展示版本号并支持一键无感热升级；底层配备 100ms 增量补丁预览与 90 秒停滞自动续写，杜绝流式假死。

---

## 02 · 五大产品同台对比

| 核心维度 | **Pigu v1.1.0** | ORCH | T3 Code | Agents Anywhere | Alma |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **多智能体协同** | **✓ SubAgent + Team 群聊** | △ CLI 队列 / Worktree | △ 子代理（无 Team 群聊） | ✕ 单会话管理 | △ 依赖 CLI 原生 |
| **跨设备 SSH 协同** | **✓ 跨机委派 + 86.5 MB 自装** | ✕ 仅本机 Worktree | ✓ SSH / 跨机委派 | △ 需 Connector + 后端 | ✕ 本机 / LAN 中继 |
| **右侧联动 VS Code** | **✓ 本机/SSH 联动 + 双向控** | ✕ 纯终端无编辑器 | ✕ 仅 Diff / 跳外部 IDE | △ 轻量文件与终端查看 | ✕ 无内嵌 IDE |
| **引擎与云端混排** | **✓ 内置引擎 + 9 CLI + 云端 API** | △ 仅外部 CLI 适配 | △ 仅外部 CLI（含 ACP） | △ 仅 3 款外部 CLI | ✓ 云端 API + 外部 CLI |
| **手机远程 & 共享** | **✓ 5 大 IM 免装 + 群共享** | ✕ 无移动端 | △ 需装独立 App / Web | △ 需装独立 App / Web | △ 需装独立 App（LAN） |
| **开源与内置核心** | **✓ MIT + 内置核心引擎** | ✓ MIT（无内置引擎） | ✓ MIT（无内置引擎） | ✓ Apache-2.0（无内置） | ✕ 闭源应用 |

> **全平台轻量体积**：macOS 桌面端 **243 MB**（同类 OpenCode 288 MB / Codex 510 MB），Windows 便携版 **278 MB**，Linux 服务端单文件 **86.5 MB**。

---

## 03 · 下载与安装

### 一行命令安装与升级（macOS / Linux）

```bash
curl -fsSL https://raw.githubusercontent.com/AntarcticLu/pigu/dev/install | bash
```

- **无损升级**：再次执行同一命令（或在客户端「设置 → 模型」设备行点击升级）即可原地更新，全部配置、记忆、机器人绑定与历史会话自动保留。
- **SSH 服务器免手动安装**：远控 Linux / AutoDL 服务器无需登录执行命令，直接在桌面端添加 SSH 连接即可自动完成远端部署与后续一键热升级。

### 安装包直接下载（[GitHub Releases](https://github.com/AntarcticLu/pigu/releases/latest)）

| 操作系统 | 架构 | 下载链接 | 使用方式 |
| :--- | :--- | :--- | :--- |
| **macOS (Apple Silicon)** | `M1 / M2 / M3 / M4` | [**`pigu-darwin-arm64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-arm64.tar.gz) | 解压后将 `Pigu.app` 拖入「应用程序」 |
| **macOS (Intel)** | `x86_64` | [**`pigu-darwin-x64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-darwin-x64.tar.gz) | 解压后将 `Pigu.app` 拖入「应用程序」 |
| **Windows (便携版)** | `Windows 10 / 11 (x64)` | [**`pigu-windows-x64.zip`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-windows-x64.zip) | 解压至任意目录，双击 **`Pigu.exe`** 启动 |
| **Linux / 算力服务器** | `x86_64` | [**`pigu-linux-x64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-x64.tar.gz) | 单文件服务端，或由桌面端 SSH 自动部署 |
| **Linux (ARM64)** | `aarch64 / arm64` | [**`pigu-linux-arm64.tar.gz`**](https://github.com/AntarcticLu/pigu/releases/latest/download/pigu-linux-arm64.tar.gz) | 同上 |

---

## 04 · 手机端快捷指令速查

完整图文使用说明请见 [**Pigu 教程文档**](https://antarcticlu.github.io/pigu/guide.html)。

| 指令 | 作用 | 示例 |
| :--- | :--- | :--- |
| `.p` / `.project` | 查看本机与 SSH 服务器（含版本号）及活跃项目，二级编号直切 | `.p 2 1` |
| `.c` / `.chat` | 切换会话、分页浏览（`p2`）、关键词搜索（`? 词`）或新建对话 | `.c 1` / `.c new` |
| `.m` / `.model` | 按当前设备切换本地 CLI 或云端 API 模型 | `.m 1 2` |
| `.compact` | 远程触发当前会话上下文窗口压缩 | `.compact` |
| `.sh <cmd>` | 在本机或远端 SSH 服务器执行终端命令 | `.sh nvidia-smi` |
| `.send <path>` | 将本机或远端服务器上的文件直接发回手机聊天窗 | `.send report.pdf` |
| `.access` | 工作群成员白名单授权与回收 | `.access` |

---

## 05 · Star History

<div align="center">
  <a href="https://star-history.com/#AntarcticLu/pigu&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date&theme=dark" />
      <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AntarcticLu/pigu&type=Date" width="100%" />
    </picture>
  </a>
</div>
