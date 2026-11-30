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

- **统管 9 大厂商 CLI**：零配置发现并同步本机与远端的 `Claude Code`、`OpenAI Codex`、`Antigravity`、`OpenCode`、`DeepSeek Harness`、`Gemini CLI`、`Cursor`、`Copilot`、`Aider`，原终端与桌面端双向实时续聊。
- **同窗跨引擎换脑不失忆**：同一条会话中途随时切换本地 CLI 与云端多协议 API（OpenAI、Anthropic、Gemini、DeepSeek 及自定义接口），自动桥接上下文并直通各引擎原生 `/compact`、`/review`、`/init`、`/goal`。
- **免装新 App 手机远控**：无需公网 IP 与内网穿透，一键接入 **飞书、微信、钉钉、企业微信、QQ**。打通「手机 ⇄ 本机 Pigu ⇄ 远程服务器」三跳控制与双向文件互传，支持拉群共享算力、`.access` 权限白名单与全程留痕。
- **Artifacts 实时沙盒**：桌面端右侧原生渲染 `HTML / CSS / JS`、`React (JSX / TSX + Tailwind + Recharts)` 与 `SVG`；通过内置 `pigu-builtin` MCP 桥接，外部 CLI 与云端模型均可直接驱动实时交互视图。
- **双栏 `.md` 可视化长期记忆**：输入框一键展开「全局记忆 / 项目记忆」双栏抽屉，支持单条记忆独立开关与在线编辑，自动同步写入 `CLAUDE.md`、`AGENTS.md` 与 `.gemini/GEMINI.md`。
- **任意 SSH 直连与一键热升级**：密码或密钥连接 AutoDL 与内网 Linux 服务器（无外网环境由本机自动流式中转部署），每台设备独立展示版本号并支持一键无感热升级；底层配备 100ms 增量补丁预览与 90 秒停滞自动续写，杜绝流式假死。

---

## 02 · 四大产品同台对比

| 核心维度 | **Pigu** | Alma | T3 Code | Agents Anywhere |
| :--- | :---: | :---: | :---: | :---: |
| **手机免装新 App** | **✓ 5 大日常 IM** | ✕ 需装 App | ✕ 需装 App | ✕ 需装 App |
| **三端文件高速互传** | **✓ 直通服务器** | ✕ 不支持 | ✕ 不支持 | ✕ 仅客户端内 |
| **拉群共享与留痕** | **✓ 权限 + 留痕** | ✕ 单人配对 | ✕ 个人绑定 | ✕ 无群聊协同 |
| **开源与原生引擎** | **✓ MIT + 内置引擎** | ✕ 闭源应用 | ✕ 无内置引擎 | ✕ 无内置引擎 |
| **本地与云端同窗热切** | **✓ 无缝混排** | ✕ 会话割裂 | ✕ 仅外部 CLI | ✕ 锁死单引擎 |
| **内置交互沙盒与双栏记忆** | **✓ 全引擎共享** | ✕ 无全引擎桥接 | ✕ 不支持 | ✕ 不支持 |
| **空白算力机 SSH 自装** | **✓ 86.5 MB 自动装** | ✕ 手动 215 MB | ✕ 免费限 3 台 | ✕ 需配重后端 |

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
