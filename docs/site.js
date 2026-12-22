const RELEASE_BASE = "https://github.com/AntarcticLu/pigu/releases/latest/download"

const SPEAKER_NOTES = {
  en: {
    "v1.2.0": [
      "Slide 1 (Cover): Pigu v1.2.0 centers on one milestone — Pure Rust. Both the desktop shell and the backend engine & CLI are now written in pure Rust, shedding the dual Electron + Bun sidecar runtime overhead.",
      "Slide 2 (8× Slimdown): Look at the verified release numbers. Moving from Electron + Bun to native system WebView + an embedded pure-Rust engine shrinks the installed macOS Pigu.app from 420+ MB down to 55 MB (~8× smaller). Distribution archives drop to 37.9 MB on macOS and 36.1 MB on Windows, while the Linux SSH CLI shrinks 18× from 86 MB down to 4.7 MB with a 40 ms cold start.",
      "Slide 3 (All Modules Slimmed, Zero Feature Loss): Shrinking 8× came from rewriting all six core subsystems in native Rust, not cutting features — Tauri v2 desktop shell (-200 MB, SSH/WSL, Mac/Win native voice, clean + menu), static in-process Rust core engine (9 providers + 4 CLIs plus industrial-grade stream self-healing: 15s pool keepalive, silent retry guard, 180s idle timeout, and mid-stream auto-resume), 4.7 MB standalone CLI, native pigu-swarm Multi-Agent & Git worktrees, local/SSH embedded VS Code + PTY/MCP/sandbox/memory, and Rust mobile bot gateways (Feishu/QQ/WeChat) with zero-loss in-place upgrade from v1.1.0. Zero unsafe code and 90/90 tests passing.",
      "Slide 4 (Closing): Pigu v1.2.0 is live across macOS, Windows, and Linux on GitHub Releases, with one-click in-place upgrades from v1.1.0. Explore the interactive guide on the official website or check out the MIT-licensed Rust codebase on GitHub!",
    ],
    "v1.1.0": [
      "Slide 1 (Cover): Pigu v1.1.0 centers on one theme — Multi-Agent. With Pigu as the hub, Claude, Codex, Gemini, Antigravity, DeepSeek, and remote SSH compute nodes weave into a single collaborative network.",
      "Slide 2 (Three Modes): Left is today's Agent mode (1-to-1 with a single model). Center is SubAgent mode: User talks only to Main Agent, which dispatches isolated SubAgents that report back without talking to each other. Right is Team mode: a full mesh of Leader and Workers where User can address Leader or directly @mention any Worker in the shared group chat.",
      "Slide 3 (Cross-Vendor & Cross-Device SSH): On the left is Pigu's compute roster — local CLIs and cloud APIs alongside remote SSH servers with auto-discovered directories and models. On the right, those agents populate real SubAgent and Team graphs: run Codex locally as the brain, delegate backend to Claude and frontend to Gemini in isolated Git worktrees, and dispatch remote GPU regression tests over SSH — routing directly via @claude, @gemini, and @ssh.",
      "Slide 4 (Why Integrate VS Code): Standalone agent apps like Antigravity 2.0 and Codex Desktop separate chat from the editor, leaving only a read-only Files Changed / Diff pane — forcing constant window-switching to external VS Code for inline edits, Notebooks, or terminals. Pigu embeds your local and remote SSH VS Code right in the side panel: ultra-clean single editor when docked, adaptive right file tree + bottom terminal when popped out, plus 2-way AI context sync strictly isolated from SubAgent/Team workers.",
      "Slide 5 (5-Way Comparison · Verified Dec 2026): ORCH (MIT CLI) excels at local CLI task queues and worktrees, but is terminal-only with no SSH or mobile. T3 Code (MIT) added cross-host subagents and ACP, yet still lacks Team mesh chat, embedded VS Code, built-in core/cloud API, and zero-app mobile IM. Agents Anywhere (Apache-2.0) supports 3 CLIs with lightweight file/terminal viewing, but lacks multi-agent orchestration and embedded IDE and needs a Connector/backend. Alma (closed-source) offers cloud API + CLI GUI + memory, without multi-host orchestration or embedded IDE. Only Pigu v1.1.0 unites SubAgent + Team chat, cross-SSH auto-deploy, 2-way multi-device VS Code, built-in core + 9 CLIs + cloud API, and 5 zero-app IMs.",
      "Slide 6 (Closing): Visit the official website for the 1:1 interactive guide, or explore the MIT-licensed GitHub repository. Thank you!",
    ],
    "v1.0.0": [
      "Welcome to Pigu v1.0.0: put frontier AI compute inside your everyday chat apps, unifying phone, desktop, and remote SSH servers.",
      "Four v1.0 foundations: 9 AI engines in one workbench, zero-amnesia model hot-swapping, one-line SSH to bare servers, and unified MCP / Plugins / Skills.",
      "Zero extra mobile apps: connect Feishu/Lark, WeChat, DingTalk, WeCom, and QQ via outbound long-connections — no public IP required.",
      "Switch projects with .p, switch models with .m, and transfer files bidirectionally across Phone ⇄ Local Pigu ⇄ Remote SSH Server.",
      "Collaborate in group chats with .access allowlist controls and full audit trails.",
      "Slimmer binaries across all platforms: Windows down 42% to 278 MB, macOS 243 MB, Linux single-file CLI 86.5 MB.",
      "Side-by-side comparison of Pigu against single-vendor and traditional AI IDEs.",
      "Pigu v1.0.0 is live — click Guide at top-right to explore the 1:1 interactive desktop walkthrough.",
    ],
    "v0.0.1": [
      "Looking back at Pigu v0.0.1: the origin of our multi-engine AI coding workbench.",
      "Orchestrate Claude Code, Codex, Antigravity, DeepSeek Harness, Cursor, Grok, OpenCode, Pi, WorkBuddy, plus cloud APIs.",
      "Hot-swap models inside one session: prior edits and diff context bridge automatically to the next model.",
      "Manage third-party plugins, MCP servers, and SKILL.md directories from one control plane.",
      "Connect remote SSH hosts in one command with automatic environment bootstrap and credential sync.",
      "One-line shell install on macOS & Linux, plus zero-install portable zip on Windows.",
      "Architecture comparison from the initial v0.0.1 release.",
      "Every mobile workflow previewed in v0.0.1 is now shipped in v1.0.0.",
    ],
  },
  zh: {
    "v1.2.0": [
      "第 1 页（封面）：今天 Pigu v1.2.0 正式发布，主题非常纯粹——Pure Rust。我们完成了从桌面壳到后端引擎与 CLI 的全面纯 Rust 化，彻底告别 Electron 与外部 Bun Sidecar 的双运行时包袱。",
      "第 2 页（瘦身 8 倍实测对比）：直接看结果。过去 v1.1.0 打包了完整 Chromium 和独立 Bun Sidecar，macOS 装完要 420 MB 以上；v1.2.0 切到系统原生 WebView + 静态内嵌纯 Rust 引擎后，本机 Pigu.app 直接降到 55 MB（主程序 44 MB + 独立 CLI 11 MB），直接瘦身约 8 倍！全平台分发包全面进入 30 MB 时代：macOS 37.9 MB、Windows 便携包 36.1 MB；最夸张的是 Linux SSH 远端 CLI，从 86 MB 砍到 4.7 MB（瘦身 18 倍），冷启动只要 40 毫秒，连新服务器几乎秒装秒起。",
      "第 3 页（哪些模块瘦身了，零缩水）：瘦身 8 倍绝不是靠砍功能换来的，而是把六大核心模块全部用 Rust 原生重写并收拢进单进程——1）桌面壳从 Electron 换成 Tauri v2，省下 200+ MB，保留并补齐 SSH/WSL、Mac/Win 跨平台原生录音和更干净的 + 菜单；2）核心对话引擎告别独立 Bun Sidecar，静态内嵌进主进程，完整保留 9 大厂商 + 4 大原生 CLI，还顺手根治了老版 ECONNRESET 红框闪烁（15s 连接池淘汰与保活、前 2 次静默重试、180s 读流防假死与半截断流自动续写）；3）CLI、SubAgent/Team 多智能体与 Worktree、本机/SSH 多设备内嵌 VS Code 及 MCP/记忆/沙盒、飞书/QQ/微信三端手机机器人全部用 Rust 重铸，全仓 unsafe_code = forbid 且 90 项单测全过，v1.1.0 老用户原地一键升级即可自动继承所有历史会话与机器人配置。",
      "第 4 页（收尾）：Pigu v1.2.0 全平台纯 Rust 版本现已在 GitHub Releases 正式上线，支持 macOS、Windows 与 Linux，老版客户端在设置页点一下即可原地无缝升级。欢迎访问官网查看教程，或到 GitHub 仓库体验源码、点亮 Star，谢谢大家！",
    ],
    "v1.1.0": [
      "第 1 页（封面）：今天 Pigu v1.1.0 发布的核心主题只有一个词——Multi-Agent。图中以 Pigu 为中枢，把 Claude、Codex、Gemini、Antigravity、DeepSeek 与远程 SSH 算力机真正织成一张协作网络。",
      "第 2 页（三种模式）：最左边是我们当前熟悉的 Agent 模式：User 直接和单个 Agent 往返；中间是 SubAgent 模式：User 只跟 Main Agent 沟通，由 Main Agent 拆任务分发给多个 SubAgent，子代理各自独立上下文、彼此不通信，只向 Main Agent 汇报；最右边是 Team 模式：不仅 Leader 和所有 Worker 之间网状全互联，User 在共享群聊里既可以吩咐 Leader，也可以用 @ 直接给任意 Worker 下命令。",
      "第 3 页（跨模型 + 跨设备 SSH）：左半边是 Pigu 已经接通的算力版图——本机囊括 Claude、Codex、Gemini、Antigravity、DeepSeek 与云端 API；蓝色区域则是通过 SSH 隧道直接纳管的远程算力服务器，自动识别远端目录与远端模型。右半边把它们直接装进第二页的 SubAgent 和 Team 图里：本机 Codex 当大脑，派本机 Claude 写后端、Gemini 改前端（隔离 Git Worktree 互不踩踏），再把蓝色 SSH 节点派去远端 GPU 跑回归测试；群聊里直接 @claude、@gemini、@ssh 即可精准唤醒。",
      "第 4 页（为什么集成 VS Code）：很多开发者用 Antigravity 2.0 独立客户端或 Codex 桌面端时都会遇到割裂感——右侧只有只读的 Files Changed / Diff 面板，不能顺手改代码、看完整项目目录树、编辑 .ipynb Notebook 或在同屏终端跑命令，每次都要切去外部独立 VS Code。Pigu 直接在右侧栏联动本机与远程 SSH 的 VS Code：停靠时极致聚焦单编辑器，拖出独立弹窗自动展开右侧文件树与底部终端，并支持 AI 双向感知与辅助定位（对 SubAgent/Team Worker 严格隔离不抢焦点）。",
      "第 5 页（五大产品对比 · 2026 年 12 月最新核实）：ORCH（MIT 开源 CLI）擅长终端任务队列和本机 Worktree 编排，但纯终端无编辑器、无跨 SSH；T3 Code（MIT）已补齐 delegate_task 跨机子代理和 ACP，但仍无 Team 群聊、无右侧内嵌 VS Code、无内置引擎/直连云端 API、手机需装独立 App；Agents Anywhere（Apache-2.0）支持 3 款外部 CLI 并带轻量文件终端查看，但缺多智能体编排与内嵌 IDE，远程需 Connector 与后端；Alma（闭源）主打记忆、云端 API 与桌面聚合，但无多机多代理编排与内嵌 IDE。只有 Pigu v1.1.0 同时打通 SubAgent + Team 群聊、跨 SSH 自装委派、右侧多设备 VS Code 双向联动、内置核心引擎与云端/CLI 混排，以及 5 大日常 IM 免装 App。",
      "第 6 页（收尾）：欢迎访问官方网站体验 1:1 交互式上手教程，或直接前往 GitHub 仓库查看源码、提 Issue、点亮 Star。谢谢大家！",
    ],
    "v1.0.0": [
      "欢迎来到 Pigu v1.0.0 正式版：把顶级 AI 算力装进日常聊天框，打通手机、电脑与远程服务器三端协同。",
      "v1.0 四大底座：统管 9 大厂商、同会话换脑不失忆、空白机 SSH 直连、插件/MCP/Skill 统一聚合。",
      "手机端免装新 App，直接通过出站长连接接入日常使用的飞书、微信、钉钉、企业微信和 QQ，无需公网 IP。",
      "支持 .p 切项目、.m 换模型与「手机 ⇄ 本机 Pigu ⇄ 远程服务器」三端文件高速互传。",
      "支持拉工作群共享算力、.access 白名单权限控制与全链路留痕。",
      "全平台体积瘦身：Windows 直降 42% 至 278 MB，macOS 243 MB，Linux 单文件 86.5 MB。",
      "四大产品核心能力横向对比。",
      "v1.0.0 正式发布；点击右上角「教程」可按步骤体验真实桌面操作界面。",
    ],
    "v0.0.1": [
      "回顾 Pigu v0.0.1 首发版：多引擎 AI 编程工作台起点。",
      "统管 Claude Code、Codex、Antigravity、DeepSeek Harness、Cursor、Grok、OpenCode、Pi、WorkBuddy 9 大引擎及兼容云端 API。",
      "同一会话跨模型切换：前序修改与补丁上下文自动桥接至下一模型。",
      "统一管理第三方插件、MCP 服务与 Skill 技能目录。",
      "一行 SSH 直连远程服务器，自动拉起远端环境并同步 API 密钥。",
      "macOS 与 Linux 支持一行脚本安装，Windows 提供免安装便携包。",
      "首发版核心架构对比。",
      "v0.0.1 规划的移动端能力已在 v1.0.0 全面落地。",
    ],
  },
}

const langSubscribers = []

function currentLang() {
  return document.documentElement.getAttribute("data-lang") === "zh" ? "zh" : "en"
}

function onLangChange(fn) {
  langSubscribers.push(fn)
}

function applyStaticLangDom(lang) {
  const isZh = lang === "zh"
  document.documentElement.setAttribute("data-lang", lang)
  document.documentElement.setAttribute("lang", isZh ? "zh-CN" : "en")

  if (document.getElementById("ppt-viewport")) {
    document.title = isZh ? "Pigu — Pure Rust 多引擎 AI 编程工作台" : "Pigu — Pure Rust AI Coding Workbench"
  } else if (document.getElementById("guide-viewport")) {
    document.title = isZh ? "教程 — Pigu" : "Guide — Pigu"
  }

  const toggleBtn = document.getElementById("lang-toggle")
  const toggleLabel = document.getElementById("lang-toggle-label")
  if (toggleLabel) toggleLabel.textContent = isZh ? "EN" : "中文"
  if (toggleBtn) toggleBtn.setAttribute("aria-label", isZh ? "Switch to English" : "切换为中文")

  document.querySelectorAll("[data-zh]").forEach((el) => {
    if (el.dataset.en === undefined) {
      el.dataset.en = el.innerHTML
    }
    el.innerHTML = isZh ? el.dataset.zh : el.dataset.en
  })

  document.querySelectorAll("[data-zh-title]").forEach((el) => {
    if (el.dataset.enTitle === undefined) {
      el.dataset.enTitle = el.getAttribute("title") || ""
    }
    el.setAttribute("title", isZh ? el.dataset.zhTitle : el.dataset.enTitle)
  })

  document.querySelectorAll("[data-zh-aria]").forEach((el) => {
    if (el.dataset.enAria === undefined) {
      el.dataset.enAria = el.getAttribute("aria-label") || ""
    }
    el.setAttribute("aria-label", isZh ? el.dataset.zhAria : el.dataset.enAria)
  })
}

function setLang(lang) {
  const normalized = lang === "zh" ? "zh" : "en"
  localStorage.setItem("pigu-site-lang", normalized)
  applyStaticLangDom(normalized)
  langSubscribers.forEach((fn) => fn(normalized))
  requestAnimationFrame(drawAllStageArrows)
}

function initLang() {
  const saved = localStorage.getItem("pigu-site-lang") === "zh" ? "zh" : "en"
  applyStaticLangDom(saved)

  const btn = document.getElementById("lang-toggle")
  if (!btn) return
  btn.addEventListener("click", () => {
    setLang(currentLang() === "en" ? "zh" : "en")
  })
}

function initTheme() {
  const saved = localStorage.getItem("pigu-site-theme") || "dark"
  document.documentElement.setAttribute("data-theme", saved)
  syncThemeUI(saved)

  onLangChange(() => {
    syncThemeUI(document.documentElement.getAttribute("data-theme") || "dark")
  })

  const btn = document.getElementById("theme-toggle")
  if (!btn) return
  btn.addEventListener("click", () => {
    const next = document.documentElement.getAttribute("data-theme") === "light" ? "dark" : "light"
    document.documentElement.setAttribute("data-theme", next)
    localStorage.setItem("pigu-site-theme", next)
    syncThemeUI(next)
    requestAnimationFrame(drawAllStageArrows)
  })
}

function syncThemeUI(theme) {
  const label = document.getElementById("theme-toggle-label")
  const sun = document.getElementById("theme-icon-sun")
  const moon = document.getElementById("theme-icon-moon")
  const genSchemeVal = document.getElementById("gen-scheme-val")
  const isDark = theme === "dark"
  const isZh = currentLang() === "zh"

  if (label) {
    label.textContent = isZh ? (isDark ? "浅色" : "深色") : isDark ? "Light" : "Dark"
  }
  if (genSchemeVal) {
    genSchemeVal.textContent = isZh ? (isDark ? "深色" : "浅色") : isDark ? "Dark" : "Light"
  }
  if (sun) sun.toggleAttribute("hidden", !isDark)
  if (moon) moon.toggleAttribute("hidden", isDark)
}

function initSmartDownload() {
  const btn = document.getElementById("smart-download-btn")
  const label = document.getElementById("smart-download-label")
  if (!btn || !label) return

  const ua = navigator.userAgent.toLowerCase()
  const platform = (navigator.platform || "").toLowerCase()
  let targetKind = "mac-arm64"

  const renderDownloadTarget = () => {
    const isZh = currentLang() === "zh"
    if (targetKind === "mobile") {
      btn.setAttribute("href", "https://github.com/AntarcticLu/pigu/releases/latest")
      label.textContent = isZh ? "查看桌面端安装包" : "View Desktop Releases"
      return
    }
    if (targetKind === "win-x64") {
      btn.setAttribute("href", `${RELEASE_BASE}/pigu-windows-x64.zip`)
      label.textContent = isZh ? "下载 Windows 版" : "Download for Windows"
      return
    }
    if (targetKind === "linux-arm64") {
      btn.setAttribute("href", `${RELEASE_BASE}/pigu-linux-arm64.tar.gz`)
      label.textContent = isZh ? "下载 Linux (ARM64) 版" : "Download for Linux (ARM64)"
      return
    }
    if (targetKind === "linux-x64") {
      btn.setAttribute("href", `${RELEASE_BASE}/pigu-linux-x64.tar.gz`)
      label.textContent = isZh ? "下载 Linux 版" : "Download for Linux"
      return
    }
    if (targetKind === "mac-intel") {
      btn.setAttribute("href", `${RELEASE_BASE}/pigu-darwin-x64.tar.gz`)
      label.textContent = isZh ? "下载 macOS (Intel) 版" : "Download for macOS (Intel)"
      return
    }
    btn.setAttribute("href", `${RELEASE_BASE}/pigu-darwin-arm64.tar.gz`)
    label.textContent = isZh ? "下载 macOS 版" : "Download for macOS"
  }

  onLangChange(renderDownloadTarget)

  if (/iphone|ipad|ipod|android/.test(ua)) {
    targetKind = "mobile"
    renderDownloadTarget()
    return
  }

  if (ua.includes("win") || platform.includes("win")) {
    targetKind = "win-x64"
    renderDownloadTarget()
    return
  }

  if (ua.includes("linux") || platform.includes("linux")) {
    const isArm = /aarch64|arm64/.test(ua) || /aarch64|arm64/.test(platform)
    targetKind = isArm ? "linux-arm64" : "linux-x64"
    renderDownloadTarget()
    return
  }

  let detectedIntel = false
  try {
    const canvas = document.createElement("canvas")
    const gl = canvas.getContext("webgl") || canvas.getContext("experimental-webgl")
    const dbg = gl && gl.getExtension("WEBGL_debug_renderer_info")
    const renderer = dbg ? String(gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL)).toLowerCase() : ""
    if (renderer && (renderer.includes("intel") || renderer.includes("amd") || renderer.includes("radeon"))) {
      detectedIntel = true
    }
  } catch {}
  targetKind = detectedIntel ? "mac-intel" : "mac-arm64"
  renderDownloadTarget()

  if (navigator.userAgentData && typeof navigator.userAgentData.getHighEntropyValues === "function") {
    navigator.userAgentData
      .getHighEntropyValues(["architecture"])
      .then((info) => {
        if (info && info.architecture) {
          targetKind = String(info.architecture).toLowerCase().includes("x86") ? "mac-intel" : "mac-arm64"
          renderDownloadTarget()
        }
      })
      .catch(() => {})
  }
}

function initCopyButtons() {
  document.querySelectorAll("[data-copy]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const text = btn.getAttribute("data-copy") || ""
      await navigator.clipboard.writeText(text)
      btn.textContent = currentLang() === "zh" ? "已复制" : "Copied"
      setTimeout(() => {
        const isZh = currentLang() === "zh"
        btn.textContent = isZh ? btn.dataset.zh || "复制" : btn.dataset.en || "Copy"
      }, 1500)
    })
  })
}

function initGitHubStars() {
  const el = document.getElementById("gh-stars")
  if (!el) return
  fetch("https://api.github.com/repos/AntarcticLu/pigu")
    .then((res) => (res.ok ? res.json() : null))
    .then((data) => {
      if (data && typeof data.stargazers_count === "number") {
        el.textContent = String(data.stargazers_count)
      }
    })
    .catch(() => {})
}

/* =========================================================
   DYNAMIC SVG POINTER ARROWS FOR AUTHENTIC CENTERED STAGES
   ========================================================= */
function drawStageArrows(stage) {
  const svg = stage.querySelector("svg.arrow-layer")
  if (!svg) return

  const stageRect = stage.getBoundingClientRect()
  if (stageRect.width < 880) {
    svg.innerHTML = ""
    return
  }

  const hasOpenModal = Boolean(stage.querySelector(".v2-modal-backdrop:not([hidden])"))
  const notes = Array.from(stage.querySelectorAll(".callout-note[data-arrow-to]"))
  const parts = []

  const sorted = notes
    .slice()
    .sort((a, b) => Number(a.classList.contains("active")) - Number(b.classList.contains("active")))

  sorted.forEach((note) => {
    const isActive = note.classList.contains("active")
    if (hasOpenModal && !isActive) return

    const targetId = note.getAttribute("data-arrow-to")
    const target = targetId ? document.getElementById(targetId) : null
    if (!target) return

    const nr = note.getBoundingClientRect()
    const tr = target.getBoundingClientRect()
    if (nr.width === 0 || tr.width === 0) return
    const fromLeft = nr.left + nr.width / 2 < tr.left + tr.width / 2
    const anchor = note.getAttribute("data-arrow-anchor")
    const arcMode = note.getAttribute("data-arrow-arc")

    const stroke = isActive ? "var(--primary)" : "var(--arrow-idle)"
    const width = isActive ? "2" : "1.2"
    const dash = isActive ? "" : 'stroke-dasharray="3 3"'

    const sx = fromLeft ? nr.right - stageRect.left + 4 : nr.left - stageRect.left - 4
    const sy = nr.top - stageRect.top + nr.height / 2

    if (anchor === "bottom") {
      const tx = tr.left - stageRect.left + tr.width / 2
      const ty = tr.bottom - stageRect.top + 6
      const cx1 = fromLeft ? sx + 44 : sx - 32
      const cy = Math.max(sy, ty) + 18
      parts.push(
        `<circle cx="${sx.toFixed(1)}" cy="${sy.toFixed(1)}" r="${isActive ? 3 : 2}" fill="${stroke}" />`,
        `<path d="M ${sx.toFixed(1)} ${sy.toFixed(1)} C ${cx1.toFixed(1)} ${cy.toFixed(1)}, ${tx.toFixed(1)} ${cy.toFixed(1)}, ${tx.toFixed(1)} ${ty.toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" ${dash} />`,
        `<path d="M ${(tx - 4.5).toFixed(1)} ${(ty + 6.5).toFixed(1)} L ${tx.toFixed(1)} ${ty.toFixed(1)} L ${(tx + 4.5).toFixed(1)} ${(ty + 6.5).toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round" />`,
      )
      return
    }

    if (arcMode === "top") {
      const tx = tr.left - stageRect.left + tr.width / 2
      const ty = tr.top - stageRect.top - 5
      const span = Math.abs(tx - sx)
      const lift = Math.min(sy, ty) - 34
      parts.push(
        `<circle cx="${sx.toFixed(1)}" cy="${sy.toFixed(1)}" r="${isActive ? 3 : 2}" fill="${stroke}" />`,
        `<path d="M ${sx.toFixed(1)} ${sy.toFixed(1)} C ${(fromLeft ? sx + span * 0.35 : sx - span * 0.35).toFixed(1)} ${lift.toFixed(1)}, ${tx.toFixed(1)} ${lift.toFixed(1)}, ${tx.toFixed(1)} ${ty.toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" ${dash} />`,
        `<path d="M ${(tx - 4.5).toFixed(1)} ${(ty - 6.5).toFixed(1)} L ${tx.toFixed(1)} ${ty.toFixed(1)} L ${(tx + 4.5).toFixed(1)} ${(ty - 6.5).toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round" />`,
      )
      return
    }

    const tx = fromLeft ? tr.left - stageRect.left - 6 : tr.right - stageRect.left + 6
    const ty = tr.top - stageRect.top + tr.height / 2
    const span = Math.abs(tx - sx)

    const cx1 = fromLeft ? sx + span * 0.46 : sx - span * 0.46
    const cx2 = fromLeft ? tx - span * 0.36 : tx + span * 0.36
    const headX = fromLeft ? tx - 6.5 : tx + 6.5

    parts.push(
      `<circle cx="${sx.toFixed(1)}" cy="${sy.toFixed(1)}" r="${isActive ? 3 : 2}" fill="${stroke}" />`,
      `<path d="M ${sx.toFixed(1)} ${sy.toFixed(1)} C ${cx1.toFixed(1)} ${sy.toFixed(1)}, ${cx2.toFixed(1)} ${ty.toFixed(1)}, ${tx.toFixed(1)} ${ty.toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" ${dash} />`,
      `<path d="M ${headX.toFixed(1)} ${(ty - 4.2).toFixed(1)} L ${tx.toFixed(1)} ${ty.toFixed(1)} L ${headX.toFixed(1)} ${(ty + 4.2).toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round" />`,
    )

    const nextHopId = note.getAttribute("data-arrow-hop")
    const nextEl = nextHopId ? document.getElementById(nextHopId) : null
    if (nextEl) {
      const hr = nextEl.getBoundingClientRect()
      if (hr.width > 0) {
        const hx1 = tr.right - stageRect.left + 3
        const hy1 = tr.top - stageRect.top + tr.height / 2
        const hx2 = hr.left - stageRect.left - 5
        const hy2 = hr.top - stageRect.top + hr.height / 2
        const hSpan = Math.max(12, Math.abs(hx2 - hx1))
        parts.push(
          `<path d="M ${hx1.toFixed(1)} ${hy1.toFixed(1)} C ${(hx1 + hSpan * 0.55).toFixed(1)} ${hy1.toFixed(1)}, ${(hx2 - hSpan * 0.55).toFixed(1)} ${hy2.toFixed(1)}, ${hx2.toFixed(1)} ${hy2.toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" ${dash} />`,
          `<path d="M ${(hx2 - 5.5).toFixed(1)} ${(hy2 - 3.8).toFixed(1)} L ${hx2.toFixed(1)} ${hy2.toFixed(1)} L ${(hx2 - 5.5).toFixed(1)} ${(hy2 + 3.8).toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round" />`,
        )
      }
    }
  })

  svg.innerHTML = parts.join("")
}

function drawAllStageArrows() {
  document.querySelectorAll(".annotated-stage").forEach(drawStageArrows)
}

function bindHorizontalGestures(viewport, getPaneEl, onStep) {
  if (!viewport) return
  let wheelLock = false
  let touchStartX = 0
  let touchStartY = 0

  viewport.addEventListener(
    "wheel",
    (e) => {
      if (wheelLock) return
      const absX = Math.abs(e.deltaX)
      const absY = Math.abs(e.deltaY)

      if (absX > absY && absX > 22) {
        e.preventDefault()
        wheelLock = true
        onStep(e.deltaX > 0 ? 1 : -1)
        setTimeout(() => {
          wheelLock = false
        }, 420)
        return
      }

      if (absY < 28) return
      const pane = getPaneEl()
      if (pane) {
        const canDown = pane.scrollTop + pane.clientHeight < pane.scrollHeight - 4
        const canUp = pane.scrollTop > 4
        if ((e.deltaY > 0 && canDown) || (e.deltaY < 0 && canUp)) return
      }

      e.preventDefault()
      wheelLock = true
      onStep(e.deltaY > 0 ? 1 : -1)
      setTimeout(() => {
        wheelLock = false
      }, 420)
    },
    { passive: false },
  )

  viewport.addEventListener(
    "touchstart",
    (e) => {
      if (e.touches.length !== 1) return
      touchStartX = e.touches[0].clientX
      touchStartY = e.touches[0].clientY
    },
    { passive: true },
  )

  viewport.addEventListener(
    "touchend",
    (e) => {
      if (e.changedTouches.length !== 1) return
      const dx = e.changedTouches[0].clientX - touchStartX
      const dy = e.changedTouches[0].clientY - touchStartY
      if (Math.abs(dx) > 44 && Math.abs(dx) > Math.abs(dy) * 1.2) {
        onStep(dx < 0 ? 1 : -1)
      }
    },
    { passive: true },
  )
}

/* Home Multi-Version PPT Horizontal Controller (index.html) */
function initSlideDeck() {
  const decks = Array.from(document.querySelectorAll(".ppt-deck"))
  if (decks.length === 0) return

  const viewport = document.getElementById("ppt-viewport")
  const dotsWrap = document.getElementById("ppt-dots")
  const counter = document.getElementById("ppt-counter")
  const prevBtn = document.getElementById("ppt-prev")
  const nextBtn = document.getElementById("ppt-next")
  const noteBtn = document.getElementById("teleprompter-btn")
  const noteBar = document.getElementById("teleprompter-bar")
  const noteVer = document.getElementById("teleprompter-version")
  const noteText = document.getElementById("teleprompter-text")

  let activeDeckName = "v1.2.0"
  let current = 0
  let showNotes = false

  const getActiveDeck = () => document.querySelector(`.ppt-deck[data-deck="${activeDeckName}"]`)
  const getActiveSlides = () => {
    const deck = getActiveDeck()
    return deck ? Array.from(deck.querySelectorAll(".ppt-slide")) : []
  }

  const render = () => {
    const deck = getActiveDeck()
    const slides = getActiveSlides()
    const total = slides.length
    const isZh = currentLang() === "zh"
    if (!deck || total === 0) return

    deck.style.transform = `translate3d(-${current * 100}%, 0, 0)`
    slides.forEach((s, i) => s.classList.toggle("active", i === current))

    if (counter) {
      counter.textContent = `${String(current + 1).padStart(2, "0")} / ${String(total).padStart(2, "0")}`
    }
    if (dotsWrap) {
      dotsWrap.innerHTML = ""
      slides.forEach((_, i) => {
        const dot = document.createElement("button")
        dot.type = "button"
        dot.className = i === current ? "slide-dot active" : "slide-dot"
        dot.setAttribute("aria-label", isZh ? `第 ${i + 1} 页` : `Slide ${i + 1}`)
        dot.addEventListener("click", () => {
          current = i
          render()
        })
        dotsWrap.appendChild(dot)
      })
    }
    if (prevBtn) prevBtn.disabled = current === 0
    if (nextBtn) {
      if (current === total - 1) {
        nextBtn.textContent =
          activeDeckName === "v1.2.0"
            ? isZh
              ? "进入上手教程 →"
              : "Open Guide →"
            : isZh
              ? "回到 v1.2.0 →"
              : "Back to v1.2.0 →"
      } else {
        nextBtn.textContent = isZh ? "下一页 →" : "Next →"
      }
    }
    if (noteVer) {
      noteVer.textContent = isZh
        ? `${activeDeckName} 提词 · 第 ${current + 1} 页`
        : `${activeDeckName} Notes · Slide ${current + 1}`
    }
    if (noteText) {
      const langNotes = SPEAKER_NOTES[isZh ? "zh" : "en"] || SPEAKER_NOTES.en
      const notes = langNotes[activeDeckName] || []
      noteText.textContent = notes[current] || ""
    }
  }

  onLangChange(render)

  const switchDeck = (deckName) => {
    activeDeckName = deckName
    current = 0
    decks.forEach((d) => {
      const match = d.getAttribute("data-deck") === deckName
      d.hidden = !match
      if (match) d.style.transform = "translate3d(0, 0, 0)"
    })
    document.querySelectorAll(".ghost-tab[data-switch-deck]").forEach((tab) => {
      tab.classList.toggle("active", tab.getAttribute("data-switch-deck") === deckName)
    })
    render()
  }

  document.querySelectorAll("[data-switch-deck]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.getAttribute("data-switch-deck")
      if (target) switchDeck(target)
    })
  })

  const goTo = (index) => {
    const slides = getActiveSlides()
    if (index < 0 || index >= slides.length) return
    current = index
    render()
  }

  if (prevBtn) prevBtn.addEventListener("click", () => goTo(current - 1))
  if (nextBtn) {
    nextBtn.addEventListener("click", () => {
      const slides = getActiveSlides()
      if (current === slides.length - 1) {
        if (activeDeckName === "v1.2.0") {
          window.location.href = "guide.html"
          return
        }
        switchDeck("v1.2.0")
        return
      }
      goTo(current + 1)
    })
  }

  const toggleNotes = () => {
    showNotes = !showNotes
    if (noteBar) noteBar.hidden = !showNotes
    if (noteBtn) noteBtn.classList.toggle("active-note", showNotes)
  }
  if (noteBtn) noteBtn.addEventListener("click", toggleNotes)

  document.querySelectorAll("[data-goto-slide]").forEach((trigger) => {
    trigger.addEventListener("click", () => {
      const target = Number(trigger.getAttribute("data-goto-slide"))
      if (!Number.isNaN(target)) goTo(target)
    })
  })

  document.addEventListener("keydown", (e) => {
    if (e.target && (e.target.tagName === "INPUT" || e.target.tagName === "TEXTAREA")) return
    if (e.key === "ArrowRight" || e.key === "PageDown" || e.key === " ") {
      e.preventDefault()
      goTo(current + 1)
      return
    }
    if (e.key === "ArrowLeft" || e.key === "PageUp") {
      e.preventDefault()
      goTo(current - 1)
      return
    }
    if (e.key === "Home") {
      goTo(0)
      return
    }
    if (e.key === "End") {
      goTo(getActiveSlides().length - 1)
      return
    }
    if (e.key === "s" || e.key === "S") {
      toggleNotes()
      return
    }
    const slides = getActiveSlides()
    if (e.key >= "1" && e.key <= String(slides.length)) {
      goTo(Number(e.key) - 1)
    }
  })

  bindHorizontalGestures(
    viewport,
    () => getActiveSlides()[current],
    (dir) => goTo(current + dir),
  )

  render()
}

/* Guide 6-Step Horizontal Deck Controller (guide.html) */
let jumpToGuideStep = null

function initGuideDeck() {
  const track = document.getElementById("guide-track")
  if (!track) return

  const viewport = document.getElementById("guide-viewport")
  const panes = Array.from(track.querySelectorAll(".h-pane"))
  const tabs = Array.from(document.querySelectorAll("[data-guide-step]"))
  const counter = document.getElementById("guide-counter")
  const dotsWrap = document.getElementById("guide-dots")
  const prevBtn = document.getElementById("guide-prev")
  const nextBtn = document.getElementById("guide-next")

  const hashMap = {
    "#1": 0,
    "#install-lab": 0,
    "#2": 1,
    "#workbench-lab": 1,
    "#3": 2,
    "#multi-agent-lab": 2,
    "#4": 3,
    "#vscode-lab": 3,
    "#5": 4,
    "#ssh-lab": 4,
    "#6": 5,
    "#ext-lab": 5,
    "#7": 6,
    "#mobile-lab": 6,
    "#8": 7,
    "#general-lab": 7,
  }

  let current = hashMap[window.location.hash] ?? 0

  const render = () => {
    const total = panes.length
    const isZh = currentLang() === "zh"
    track.style.transform = `translate3d(-${current * 100}%, 0, 0)`

    tabs.forEach((tab) => {
      tab.classList.toggle("active", Number(tab.getAttribute("data-guide-step")) === current)
    })

    if (counter) {
      counter.textContent = `${String(current + 1).padStart(2, "0")} / ${String(total).padStart(2, "0")}`
    }

    if (dotsWrap) {
      dotsWrap.innerHTML = ""
      panes.forEach((_, i) => {
        const dot = document.createElement("button")
        dot.type = "button"
        dot.className = i === current ? "slide-dot active" : "slide-dot"
        dot.setAttribute("aria-label", isZh ? `第 ${i + 1} 步` : `Step ${i + 1}`)
        dot.addEventListener("click", () => goTo(i))
        dotsWrap.appendChild(dot)
      })
    }

    if (prevBtn) prevBtn.disabled = current === 0
    if (nextBtn) nextBtn.disabled = current === total - 1
    requestAnimationFrame(drawAllStageArrows)
  }

  onLangChange(render)

  const goTo = (index) => {
    if (index < 0 || index >= panes.length) return
    current = index
    if (panes[current]) panes[current].scrollTop = 0
    render()
  }

  jumpToGuideStep = goTo

  tabs.forEach((tab) => {
    tab.addEventListener("click", () => {
      goTo(Number(tab.getAttribute("data-guide-step")))
    })
  })

  if (prevBtn) prevBtn.addEventListener("click", () => goTo(current - 1))
  if (nextBtn) nextBtn.addEventListener("click", () => goTo(current + 1))

  track.addEventListener("transitionend", () => {
    drawAllStageArrows()
  })

  document.addEventListener("keydown", (e) => {
    if (e.key === "ArrowRight" || e.key === "PageDown") {
      e.preventDefault()
      goTo(current + 1)
      return
    }
    if (e.key === "ArrowLeft" || e.key === "PageUp") {
      e.preventDefault()
      goTo(current - 1)
      return
    }
    if (e.key >= "1" && e.key <= String(panes.length)) {
      goTo(Number(e.key) - 1)
    }
  })

  bindHorizontalGestures(
    viewport,
    () => panes[current],
    (dir) => goTo(current + dir),
  )

  render()
}

/* Interactive 1:1 Pigu Desktop Replicas */
function initGuideLab() {
  // Step 2: 1:1 Workbench
  const wbShell = document.getElementById("wb-shell")
  const wbMain = document.getElementById("wb-main")
  if (wbShell && wbMain) {
    const modelModal = document.getElementById("wb-model-modal")
    const memModal = document.getElementById("wb-mem-modal")
    const pop5 = document.getElementById("wb-pop-5")
    const effortPop = document.getElementById("wb-effort-pop")
    const modelBtn = document.getElementById("wb-model-btn")
    const effortBtn = document.getElementById("wb-effort-btn")
    const wbModeBtn = document.getElementById("wb-mode-btn")
    const wbModePop = document.getElementById("wb-mode-pop")
    const archSesBtn = document.getElementById("wb-hs-2")
    const archSesList = document.getElementById("wb-archived-ses-list")
    const archProjBtn = document.getElementById("wb-archived-proj-btn")
    const archProjList = document.getElementById("wb-archived-proj-list")
    const sesCtxMenu = document.getElementById("wb-ses-ctx")
    const ctxArchItem = document.getElementById("wb-ctx-archive-item")
    const sbPane = document.getElementById("wb-sandbox-pane")
    const sideToggle = document.getElementById("wb-side-toggle")
    const closeSb = document.getElementById("wb-close-sandbox")
    const bellBtn = document.getElementById("wb-bell-btn")
    const followBtn = document.getElementById("wb-followup-btn")

    let ctxTargetRow = null
    let activeProjKey = "local"
    let selectedEffort = "High"
    let activeSbRange = "7"
    let bellEnabled = true

    const closeCtxMenu = () => {
      if (sesCtxMenu) sesCtxMenu.hidden = true
      ctxTargetRow = null
    }

    const positionEffortPop = () => {
      if (!effortPop || !effortBtn) return
      const dock = effortPop.parentElement
      if (!dock) return
      const btnRect = effortBtn.getBoundingClientRect()
      const dockRect = dock.getBoundingClientRect()
      if (btnRect.width > 0 && dockRect.width > 0) {
        const left = Math.max(8, Math.min(dockRect.width - 156, btnRect.left - dockRect.left))
        effortPop.style.left = `${left.toFixed(0)}px`
      }
    }

    const toggleArchSessions = (forceOpen) => {
      if (!archSesBtn || !archSesList) return
      const next = typeof forceOpen === "boolean" ? forceOpen : archSesList.hidden
      archSesList.hidden = !next
      archSesBtn.setAttribute("aria-expanded", next ? "true" : "false")
      requestAnimationFrame(drawAllStageArrows)
    }

    const updateArchiveCounts = () => {
      const activeWrap = document.getElementById("wb-active-ses-list")
      const shownCountEl = document.getElementById("wb-shown-count")
      const archLabelEl = document.getElementById("wb-archived-ses-label")
      const isZh = currentLang() === "zh"
      if (activeWrap && shownCountEl) {
        shownCountEl.textContent = String(activeWrap.querySelectorAll(".v2-ses-row").length)
      }
      if (archSesList && archLabelEl) {
        const count = archSesList.querySelectorAll(".v2-ses-row").length
        archLabelEl.textContent = isZh ? `已收纳会话 (${count})` : `Archived sessions (${count})`
      }
    }

    const syncBellVisual = () => {
      if (!bellBtn) return
      const fillPath = document.getElementById("wb-bell-fill")
      const tip = document.getElementById("wb-bell-tip")
      const isZh = currentLang() === "zh"
      bellBtn.style.opacity = bellEnabled ? "1" : "0.45"
      bellBtn.style.color = bellEnabled ? "var(--v2-text)" : "var(--v2-icon-muted)"
      if (fillPath) fillPath.setAttribute("fill", bellEnabled ? "currentColor" : "none")
      const msg = bellEnabled
        ? isZh
          ? "会话通知：已开启（任务完成或需要关注时提醒，点击关闭）"
          : "Session notifications: On (alert when task completes or needs attention; click to turn off)"
        : isZh
          ? "会话通知：已关闭（点击开启任务完成或需要关注时的提醒）"
          : "Session notifications: Off (click to enable task completion and permission alerts)"
      bellBtn.setAttribute("title", msg)
      if (tip) tip.textContent = msg
    }

    const syncWbSessionText = () => {
      const userMsg = document.getElementById("wb-user-msg")
      const userMetaModel = document.getElementById("wb-user-meta-model")
      const toolPath = document.getElementById("wb-tool-path")
      const asstMsg = document.getElementById("wb-asst-msg")
      const isZh = currentLang() === "zh"

      if (activeProjKey === "ssh" || activeProjKey === "ssh2") {
        if (userMsg) {
          userMsg.textContent = isZh
            ? "排查远程训练流水线 DataLoader 瓶颈并合并融合算子"
            : "Profile the remote DataLoader bottleneck and fuse step kernels"
        }
        if (userMetaModel) userMetaModel.textContent = "antigravity / gemini-3.1-pro"
        if (toolPath) toolPath.textContent = "train/fused_step.py"
        if (asstMsg) {
          asstMsg.textContent = isZh
            ? "已在 gpu-server 完成融合算子与预取队列改造，点击预览查看吞吐对比："
            : "Fused step kernels and async prefetch queue on gpu-server — click Preview to inspect throughput:"
        }
        return
      }
      if (activeProjKey === "local2" || activeProjKey === "arch2") {
        if (userMsg) {
          userMsg.textContent = isZh
            ? "收敛并发 401 下的 Token 刷新锁，避免重复失效跳转"
            : "Serialize concurrent 401 token refreshes to prevent duplicate sign-out redirects"
        }
        if (userMetaModel) userMetaModel.textContent = "claude / claude-opus-4-6"
        if (toolPath) toolPath.textContent = "src/auth/refreshClient.ts"
        if (asstMsg) {
          asstMsg.textContent = isZh
            ? "已将并发刷新收敛为单飞 Promise，并补齐重放队列单测："
            : "Collapsed concurrent token refreshes into a single-flight Promise with replay queue tests:"
        }
        return
      }
      if (userMsg) {
        userMsg.textContent = isZh
          ? "复用上一轮 Claude 梳理的接口结构，生成可交互转化漏斗组件"
          : "Reuse the API schema from Claude's last turn and build an interactive checkout funnel"
      }
      if (userMetaModel) userMetaModel.textContent = "codex / gpt-5.4"
      if (toolPath) toolPath.textContent = "src/components/FunnelView.tsx"
      if (asstMsg) {
        asstMsg.textContent = isZh
          ? "已完成转化漏斗组件与周期切换逻辑，点击代码块右上角预览即可在右侧沙盒直接交互："
          : "Built the checkout funnel component with range switching — click Preview on the code block to test it live in the sandbox:"
      }
    }

    const syncWbComposerLang = () => {
      const isZh = currentLang() === "zh"
      const input = document.getElementById("wb-input-text")
      if (input && !input.dataset.typed) {
        input.textContent = isZh
          ? "随便问点什么， / 可查看命令， @ 可添加上下文…"
          : "Ask anything, / for commands, @ for context…"
      }
      const lbl = document.getElementById("wb-effort-label")
      const metaEffortEl = document.getElementById("wb-user-meta-effort")
      if (lbl) {
        lbl.textContent = selectedEffort === "Default" ? (isZh ? "默认" : "Default") : selectedEffort
      }
      if (metaEffortEl) {
        metaEffortEl.textContent = selectedEffort === "Default" ? "" : selectedEffort
      }
      if (followBtn) {
        const isQueue = followBtn.dataset.mode === "queue"
        followBtn.textContent = isZh ? (isQueue ? "排队" : "引导") : isQueue ? "Queue" : "Steer"
      }
    }

    const syncSandboxBars = () => {
      const is30 = activeSbRange === "30"
      const isZh = currentLang() === "zh"
      const b2 = document.getElementById("sb-bar-2")
      const b3 = document.getElementById("sb-bar-3")
      const b4 = document.getElementById("sb-bar-4")
      if (b2) {
        b2.style.width = is30 ? "86%" : "82%"
        b2.textContent = isZh
          ? is30
            ? "加入购物车 · 74%"
            : "加入购物车 · 68%"
          : is30
            ? "Add to Cart · 74%"
            : "Add to Cart · 68%"
      }
      if (b3) {
        b3.style.width = is30 ? "70%" : "64%"
        b3.textContent = isZh
          ? is30
            ? "提交订单 · 49%"
            : "提交订单 · 42%"
          : is30
            ? "Checkout · 49%"
            : "Checkout · 42%"
      }
      if (b4) {
        b4.style.width = is30 ? "55%" : "48%"
        b4.textContent = isZh
          ? is30
            ? "完成支付 · 34%"
            : "完成支付 · 29%"
          : is30
            ? "Payment · 34%"
            : "Payment · 29%"
      }
    }

    onLangChange(() => {
      updateArchiveCounts()
      syncBellVisual()
      syncWbSessionText()
      syncWbComposerLang()
      syncSandboxBars()
    })

    const setSandboxOpen = (open) => {
      if (sbPane) sbPane.hidden = !open
      wbMain.classList.toggle("with-side", open)
      wbShell.classList.toggle("compact-sidebar", open)
      if (sideToggle) sideToggle.classList.toggle("pressed", open)
    }

    const setWbStep = (step, popupMode = "none") => {
      closeCtxMenu()
      document.querySelectorAll("[data-wb-step]").forEach((el) => {
        el.classList.toggle("active", Number(el.getAttribute("data-wb-step")) === step)
      })

      if (modelModal) modelModal.hidden = !(step === 3 && popupMode === "model")
      if (effortPop) {
        const showEffort = step === 3 && popupMode === "effort"
        effortPop.hidden = !showEffort
        if (showEffort) positionEffortPop()
      }
      if (pop5) pop5.hidden = step !== 5
      if (wbModePop) wbModePop.hidden = true
      if (memModal) memModal.hidden = step !== 6
      const bellTip = document.getElementById("wb-bell-tip")
      if (bellTip) bellTip.hidden = step !== 7
      setSandboxOpen(step === 4)

      requestAnimationFrame(drawAllStageArrows)
    }

    if (modelBtn) {
      modelBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        const nextOpen = modelModal ? modelModal.hidden : true
        setWbStep(3, nextOpen ? "model" : "none")
      })
    }

    if (effortBtn) {
      effortBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        const nextOpen = effortPop ? effortPop.hidden : true
        setWbStep(3, nextOpen ? "effort" : "none")
      })
    }

    if (archProjBtn && archProjList) {
      archProjBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        const next = archProjList.hidden
        archProjList.hidden = !next
        archProjBtn.setAttribute("aria-expanded", next ? "true" : "false")
        requestAnimationFrame(drawAllStageArrows)
      })
    }

    document.querySelectorAll("[data-wb-step]").forEach((el) => {
      el.addEventListener("click", (e) => {
        e.stopPropagation()
        const step = Number(el.getAttribute("data-wb-step"))
        if (step === 2) {
          toggleArchSessions()
          setWbStep(2, "none")
          return
        }
        if (step === 3) {
          const nextEffort = effortPop ? effortPop.hidden : false
          setWbStep(3, nextEffort ? "effort" : "none")
          return
        }
        if (step === 4 && sbPane && !sbPane.hidden && el.classList.contains("active")) {
          setWbStep(3, "none")
          return
        }
        if (step === 7) {
          if (el.id === "wb-bell-btn" && el.classList.contains("active")) {
            bellEnabled = !bellEnabled
            syncBellVisual()
          }
          setWbStep(7, "none")
          return
        }
        setWbStep(step, "none")
      })
    })

    if (sideToggle) {
      sideToggle.addEventListener("click", () => {
        const nextOpen = sbPane ? sbPane.hidden : true
        setWbStep(nextOpen ? 4 : 3, "none")
      })
    }

    if (closeSb) {
      closeSb.addEventListener("click", () => setWbStep(3, "none"))
    }

    if (followBtn) {
      followBtn.addEventListener("click", () => {
        followBtn.dataset.mode = followBtn.dataset.mode === "queue" ? "steer" : "queue"
        syncWbComposerLang()
      })
    }

    document.querySelectorAll("[data-close-wb-modal]").forEach((btn) => {
      btn.addEventListener("click", () => setWbStep(3, "none"))
    })

    ;[modelModal, memModal].forEach((backdrop) => {
      if (!backdrop) return
      backdrop.addEventListener("click", (e) => {
        if (e.target === backdrop) setWbStep(3, "none")
      })
    })

    if (wbModeBtn && wbModePop) {
      wbModeBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        if (effortPop) effortPop.hidden = true
        if (pop5) pop5.hidden = true
        wbModePop.hidden = !wbModePop.hidden
      })
      document.querySelectorAll("[data-wb-pick-mode]").forEach((row) => {
        row.addEventListener("click", (e) => {
          e.stopPropagation()
          const picked = row.getAttribute("data-wb-pick-mode")
          wbModePop.hidden = true
          if (picked === "subagent" || picked === "swarm") {
            const targetBtn = document.querySelector(`[data-ma-switch="${picked === "swarm" ? "team" : "subagent"}"]`)
            if (targetBtn) targetBtn.click()
            if (jumpToGuideStep) jumpToGuideStep(2)
          }
        })
      })
    }

    document.addEventListener("click", () => {
      closeCtxMenu()
      if (wbModePop) wbModePop.hidden = true
    })

    document.querySelectorAll("[data-pick-model]").forEach((opt) => {
      opt.addEventListener("click", (e) => {
        e.stopPropagation()
        const [prov, mod, meta] = (opt.getAttribute("data-pick-model") || "").split("|")
        document.querySelectorAll("[data-pick-model]").forEach((o) => o.classList.remove("selected"))
        opt.classList.add("selected")
        const pEl = document.getElementById("wb-model-prov")
        const mEl = document.getElementById("wb-model-name")
        const metaModelEl = document.getElementById("wb-user-meta-model")
        if (pEl && prov) pEl.textContent = prov
        if (mEl && mod) mEl.textContent = mod
        if (metaModelEl && meta) metaModelEl.textContent = meta
        setWbStep(3, "none")
      })
    })

    document.querySelectorAll("[data-pick-effort]").forEach((opt) => {
      opt.addEventListener("click", (e) => {
        e.stopPropagation()
        selectedEffort = opt.getAttribute("data-pick-effort") || "High"
        document.querySelectorAll("[data-pick-effort]").forEach((o) => {
          const active = o === opt
          o.classList.toggle("selected", active)
          const chk = o.querySelector(".effort-chk")
          if (chk) chk.textContent = active ? "✓" : ""
        })
        syncWbComposerLang()
        setWbStep(3, "none")
      })
    })

    document.querySelectorAll("[data-pick-slash]").forEach((opt) => {
      opt.addEventListener("click", (e) => {
        e.stopPropagation()
        const val = opt.getAttribute("data-pick-slash") || ""
        const input = document.getElementById("wb-input-text")
        if (input) {
          input.dataset.typed = "true"
          input.textContent = `${val} `
          input.style.color = "var(--v2-text)"
        }
        if (pop5) pop5.hidden = true
      })
    })

    document.querySelectorAll(".demo-mem-toggle").forEach((sw) => {
      sw.addEventListener("click", (e) => {
        e.stopPropagation()
        sw.classList.toggle("on")
        const gTotal = document.querySelectorAll('.demo-mem-toggle[data-scope="g"]').length
        const pTotal = document.querySelectorAll('.demo-mem-toggle[data-scope="p"]').length
        const gCount = document.querySelectorAll('.demo-mem-toggle[data-scope="g"].on').length
        const pCount = document.querySelectorAll('.demo-mem-toggle[data-scope="p"].on').length
        const gEl = document.getElementById("mem-g-count")
        const pEl = document.getElementById("mem-p-count")
        if (gEl) gEl.textContent = `${gCount} / ${gTotal}`
        if (pEl) pEl.textContent = `${pCount} / ${pTotal}`
      })
    })

    const bindSessionRow = (row) => {
      row.addEventListener("click", (e) => {
        e.stopPropagation()
        closeCtxMenu()
        document.querySelectorAll("[data-demo-proj]").forEach((r) => r.classList.remove("selected"))
        row.classList.add("selected")
        activeProjKey = row.getAttribute("data-demo-proj") || "local"
        syncWbSessionText()
      })

      row.addEventListener("contextmenu", (e) => {
        e.preventDefault()
        e.stopPropagation()
        if (!sesCtxMenu || !ctxArchItem) return
        ctxTargetRow = row
        const isArchived = row.getAttribute("data-archived") === "true"
        const isZh = currentLang() === "zh"
        const span = ctxArchItem.querySelector("span")
        if (span) {
          span.textContent = isArchived
            ? isZh
              ? "恢复展示会话"
              : "Unarchive session"
            : isZh
              ? "收纳会话"
              : "Archive session"
        }
        const shellRect = wbShell.getBoundingClientRect()
        sesCtxMenu.style.left = `${Math.min(shellRect.width - 146, e.clientX - shellRect.left)}px`
        sesCtxMenu.style.top = `${Math.min(shellRect.height - 110, e.clientY - shellRect.top)}px`
        sesCtxMenu.hidden = false
      })
    }

    document.querySelectorAll("[data-demo-proj]").forEach(bindSessionRow)

    if (sesCtxMenu) {
      sesCtxMenu.addEventListener("click", (e) => {
        e.stopPropagation()
        const item = e.target.closest("[data-ctx-act]")
        if (!item) return
        const act = item.getAttribute("data-ctx-act")
        if (act === "archive" && ctxTargetRow && archSesList) {
          const activeWrap = document.getElementById("wb-active-ses-list")
          const isArchived = ctxTargetRow.getAttribute("data-archived") === "true"
          if (isArchived && activeWrap) {
            ctxTargetRow.removeAttribute("data-archived")
            activeWrap.appendChild(ctxTargetRow)
          } else if (!isArchived) {
            ctxTargetRow.setAttribute("data-archived", "true")
            archSesList.appendChild(ctxTargetRow)
            toggleArchSessions(true)
          }
          updateArchiveCounts()
          requestAnimationFrame(drawAllStageArrows)
        }
        closeCtxMenu()
      })
    }

    const sbToggleSrc = document.getElementById("sb-toggle-src")
    if (sbToggleSrc) {
      sbToggleSrc.addEventListener("click", () => {
        const canvas = document.getElementById("sb-live-canvas")
        const src = document.getElementById("sb-live-source")
        if (!canvas || !src) return
        const showCode = !canvas.hidden
        canvas.hidden = showCode
        src.hidden = !showCode
        sbToggleSrc.classList.toggle("pressed", showCode)
      })
    }

    document.querySelectorAll(".sb-range-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        activeSbRange = btn.getAttribute("data-sb-range") || "7"
        document.querySelectorAll(".sb-range-btn").forEach((b) => {
          const active = b === btn
          b.style.background = active ? "#161616" : "transparent"
          b.style.color = active ? "#ffffff" : "#5c5c5c"
        })
        syncSandboxBars()
      })
    })

    updateArchiveCounts()
    syncBellVisual()
    syncWbSessionText()
    syncWbComposerLang()
    syncSandboxBars()
  }

  // Step 3: 1:1 Multi-Agent (SubAgent & Team)
  const maStage = document.querySelector('[data-stage="multi-agent"]')
  if (maStage) {
    let maMode = "subagent"
    let selectedSubNode = "gpu-test"
    let subDetailExpanded = false
    let selectedTeamMember = "backend"
    let teamMerged = false

    const maModeBtn = document.getElementById("ma-hs-mode")
    const maModePop = document.getElementById("ma-mode-pop")
    const maTeamHeader = document.getElementById("ma-team-header")
    const maChatSub = document.getElementById("ma-chat-subagent")
    const maChatTeam = document.getElementById("ma-chat-team")
    const maPanelSub = document.getElementById("ma-panel-subagent")
    const maPanelTeam = document.getElementById("ma-panel-team")
    const maIcoSub = document.getElementById("ma-mode-ico-sub")
    const maIcoTeam = document.getElementById("ma-mode-ico-team")
    const maTabTitle = document.getElementById("ma-side-tab-title")
    const maInputText = document.getElementById("ma-input-text")
    const maMentionChips = document.getElementById("ma-mention-chips")

    const SUB_NODES = {
      supervisor: {
        name: "Supervisor",
        model: "codex / gpt-5.4 ▾",
        effort: "High ▾",
        hostZh: "",
        hostEn: "",
        descZh: "主代理（Main Agent）：负责拆解任务、调度子代理并汇总最终交付。",
        descEn: "Main Agent: plans work, dispatches SubAgents, and synthesizes final output.",
      },
      explore: {
        name: "explore",
        model: "claude / claude-sonnet-4-6 ▾",
        effort: "Medium ▾",
        hostZh: "本机 · 只读",
        hostEn: "Local · Read-only",
        descZh: "只读代码检索专家：快速定位调用链、配置与竞态风险，不修改文件。",
        descEn: "Read-only codebase explorer: traces call flows and race conditions without modifying files.",
      },
      "gpu-test": {
        name: "gpu-test",
        model: "codex / codex-mini ▾",
        effort: "High ▾",
        hostZh: "gpu-server · ~/ml-pipeline",
        hostEn: "gpu-server · ~/ml-pipeline",
        descZh: "在远程 gpu-server 运行集成与吞吐回归测试，仅汇报结论与失败堆栈。",
        descEn: "Runs integration & throughput regression tests on remote gpu-server and reports pass/fail traces.",
      },
    }

    const TEAM_MEMBERS = {
      leader: {
        name: "leader",
        model: "codex / gpt-5.4 ▾",
        hostZh: "本机 · 共享工作区",
        hostEn: "Local · Shared",
        hostClass: "v2-proj-pill local",
        statusZh: "统筹中",
        statusEn: "Leading",
        worktree: false,
      },
      backend: {
        name: "backend",
        model: "claude / claude-opus-4-6 ▾",
        hostZh: "本机 · 独立 Worktree",
        hostEn: "Local · Worktree",
        hostClass: "v2-proj-pill local",
        statusZh: "已就绪",
        statusEn: "Idle",
        worktree: true,
      },
      "gpu-test": {
        name: "gpu-test",
        model: "antigravity / gemini-3.1-pro ▾",
        hostZh: "gpu-server · ~/ml-pipeline",
        hostEn: "gpu-server · ~/ml-pipeline",
        hostClass: "v2-proj-pill ssh",
        statusZh: "已就绪",
        statusEn: "Idle",
        worktree: false,
      },
    }

    const renderSubInspector = () => {
      const data = SUB_NODES[selectedSubNode] || SUB_NODES["gpu-test"]
      const isZh = currentLang() === "zh"
      const nameEl = document.getElementById("sub-insp-name")
      const modelEl = document.getElementById("sub-insp-model")
      const effortEl = document.getElementById("sub-insp-effort")
      const targetRow = document.getElementById("sub-insp-target-row")
      const hostEl = document.getElementById("sub-insp-host")
      const descEl = document.getElementById("sub-insp-desc")
      const toggleBtn = document.getElementById("sub-detail-toggle")
      const extraEl = document.getElementById("sub-insp-extra")

      if (nameEl) nameEl.textContent = data.name
      if (modelEl) modelEl.textContent = data.model
      if (effortEl) effortEl.textContent = data.effort
      if (targetRow) targetRow.hidden = !data.hostEn
      if (hostEl && data.hostEn) {
        hostEl.textContent = isZh ? data.hostZh : data.hostEn
        hostEl.className = selectedSubNode === "gpu-test" ? "v2-proj-pill ssh" : "v2-proj-pill local"
      }
      if (descEl) descEl.textContent = isZh ? data.descZh : data.descEn
      if (toggleBtn) {
        toggleBtn.hidden = selectedSubNode === "supervisor"
        toggleBtn.textContent = isZh
          ? subDetailExpanded
            ? "详情 ▴"
            : "详情 ▾"
          : subDetailExpanded
            ? "Details ▴"
            : "Details ▾"
      }
      if (extraEl) extraEl.hidden = selectedSubNode === "supervisor" || !subDetailExpanded

      maStage.querySelectorAll("[data-sub-node]").forEach((card) => {
        card.classList.toggle("selected", card.getAttribute("data-sub-node") === selectedSubNode)
      })
    }

    const renderTeamInspector = () => {
      const data = TEAM_MEMBERS[selectedTeamMember] || TEAM_MEMBERS.backend
      const isZh = currentLang() === "zh"
      const nameEl = document.getElementById("team-insp-name")
      const statusEl = document.getElementById("team-insp-status")
      const modelEl = document.getElementById("team-insp-model")
      const hostEl = document.getElementById("team-insp-host")
      const wtEl = document.getElementById("team-wt-actions")
      const mergeBtn = document.getElementById("team-merge-btn")

      if (nameEl) nameEl.textContent = data.name
      if (statusEl) statusEl.textContent = isZh ? data.statusZh : data.statusEn
      if (modelEl) modelEl.textContent = data.model
      if (hostEl) {
        hostEl.textContent = isZh ? data.hostZh : data.hostEn
        hostEl.className = data.hostClass
      }
      if (wtEl) wtEl.hidden = !data.worktree
      if (mergeBtn) {
        mergeBtn.textContent = teamMerged
          ? isZh
            ? "已合并 ✓"
            : "Merged ✓"
          : isZh
            ? "合并回主工作区"
            : "Merge Worktree"
      }

      maStage.querySelectorAll("[data-team-member]").forEach((card) => {
        card.classList.toggle("selected", card.getAttribute("data-team-member") === selectedTeamMember)
      })
    }

    const syncMaCopy = () => {
      const isZh = currentLang() === "zh"
      if (maInputText) {
        const mentioned = maInputText.dataset.mentioned
        if (mentioned) {
          maInputText.textContent = isZh
            ? `${mentioned} 帮我补充边界用例并重新验证`
            : `${mentioned} add edge-case tests and re-verify`
        } else {
          maInputText.textContent =
            maMode === "team"
              ? isZh
                ? "输入消息，或直接 @"
                : "Message team, or @"
              : isZh
                ? "直接对话，或让主代理创建新的 SubAgent…"
                : "Ask Main Agent, or create a new SubAgent via chat…"
        }
      }
      renderSubInspector()
      renderTeamInspector()
    }

    const setMaMode = (next) => {
      maMode = next === "team" ? "team" : "subagent"
      const isTeam = maMode === "team"

      document.querySelectorAll("[data-ma-switch]").forEach((btn) => {
        const match = btn.getAttribute("data-ma-switch") === maMode
        if (btn.classList.contains("v2-mode-pill-btn")) btn.classList.toggle("active", match)
        if (btn.classList.contains("v2-ses-row")) btn.classList.toggle("selected", match)
      })

      if (maTeamHeader) maTeamHeader.hidden = !isTeam
      if (maChatSub) maChatSub.hidden = isTeam
      if (maChatTeam) maChatTeam.hidden = !isTeam
      if (maPanelSub) maPanelSub.hidden = isTeam
      if (maPanelTeam) maPanelTeam.hidden = !isTeam
      if (maIcoSub) maIcoSub.toggleAttribute("hidden", isTeam)
      if (maIcoTeam) maIcoTeam.toggleAttribute("hidden", !isTeam)
      if (maTabTitle) maTabTitle.textContent = isTeam ? "Team" : "SubAgent"
      if (maMentionChips) maMentionChips.hidden = !isTeam
      if (maInputText) delete maInputText.dataset.mentioned

      maStage.querySelectorAll("[data-ma-pick]").forEach((row) => {
        const picked = row.getAttribute("data-ma-pick")
        const match = picked === maMode
        row.classList.toggle("selected", match)
        const chk = row.querySelector(".ma-pick-chk")
        if (chk) chk.textContent = match ? "✓" : ""
      })

      const note2 = maStage.querySelector('.callout-note[data-ma-focus="2"]')
      const note3 = maStage.querySelector('.callout-note[data-ma-focus="3"]')
      const note4 = maStage.querySelector('.callout-note[data-ma-focus="4"]')
      if (note2) note2.setAttribute("data-arrow-to", isTeam ? "ma-hs-chat-team" : "ma-hs-chat")
      if (note3) note3.setAttribute("data-arrow-to", isTeam ? "ma-hs-cards-team" : "ma-hs-cards")
      if (note4) note4.setAttribute("data-arrow-to", isTeam ? "ma-hs-inspector-team" : "ma-hs-inspector")

      syncMaCopy()
      requestAnimationFrame(drawAllStageArrows)
    }

    const setMaFocus = (idx) => {
      maStage.querySelectorAll("[data-ma-focus]").forEach((el) => {
        el.classList.toggle("active", Number(el.getAttribute("data-ma-focus")) === idx)
      })
      if (maModePop) maModePop.hidden = true
      requestAnimationFrame(drawAllStageArrows)
    }

    document.querySelectorAll("[data-ma-switch]").forEach((btn) => {
      btn.addEventListener("click", () => {
        setMaMode(btn.getAttribute("data-ma-switch") || "subagent")
      })
    })

    if (maModeBtn && maModePop) {
      maModeBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        setMaFocus(1)
        maModePop.hidden = !maModePop.hidden
      })
      maStage.querySelectorAll("[data-ma-pick]").forEach((row) => {
        row.addEventListener("click", (e) => {
          e.stopPropagation()
          const picked = row.getAttribute("data-ma-pick")
          maModePop.hidden = true
          if (picked === "single") {
            if (jumpToGuideStep) jumpToGuideStep(1)
            return
          }
          setMaMode(picked || "subagent")
        })
      })
      document.addEventListener("click", () => {
        maModePop.hidden = true
      })
    }

    maStage.querySelectorAll("[data-ma-focus]").forEach((el) => {
      el.addEventListener("click", () => {
        if (el.id === "ma-hs-mode") return
        setMaFocus(Number(el.getAttribute("data-ma-focus")))
      })
    })

    maStage.querySelectorAll("[data-sub-node]").forEach((card) => {
      card.addEventListener("click", (e) => {
        e.stopPropagation()
        selectedSubNode = card.getAttribute("data-sub-node") || "gpu-test"
        subDetailExpanded = false
        renderSubInspector()
        setMaFocus(3)
      })
    })

    const subDetailToggle = document.getElementById("sub-detail-toggle")
    if (subDetailToggle) {
      subDetailToggle.addEventListener("click", (e) => {
        e.stopPropagation()
        subDetailExpanded = !subDetailExpanded
        renderSubInspector()
        setMaFocus(4)
      })
    }

    maStage.querySelectorAll("[data-team-member]").forEach((card) => {
      card.addEventListener("click", (e) => {
        e.stopPropagation()
        selectedTeamMember = card.getAttribute("data-team-member") || "backend"
        renderTeamInspector()
        setMaFocus(3)
      })
    })

    maStage.querySelectorAll("[data-team-tab]").forEach((tab) => {
      tab.addEventListener("click", (e) => {
        e.stopPropagation()
        const target = tab.getAttribute("data-team-tab") || "member"
        maStage.querySelectorAll("[data-team-tab]").forEach((t) => t.classList.toggle("active", t === tab))
        ;["member", "tasks", "details"].forEach((name) => {
          const pane = document.getElementById(`team-pane-${name}`)
          if (pane) pane.hidden = name !== target
        })
        setMaFocus(4)
      })
    })

    const teamMergeBtn = document.getElementById("team-merge-btn")
    if (teamMergeBtn) {
      teamMergeBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        teamMerged = !teamMerged
        renderTeamInspector()
      })
    }

    maStage.querySelectorAll("[data-ma-mention]").forEach((chip) => {
      chip.addEventListener("click", (e) => {
        e.stopPropagation()
        const tag = chip.getAttribute("data-ma-mention") || "@backend"
        if (maInputText) {
          maInputText.dataset.mentioned = tag
          syncMaCopy()
        }
        setMaFocus(2)
      })
    })

    onLangChange(syncMaCopy)
    setMaMode("subagent")
  }

  // Step 4: 1:1 Embedded Multi-Device VS Code & Files Browser
  const vscStage = document.querySelector('[data-stage="vscode"]')
  if (vscStage) {
    let activeVscFile = "hello.py"

    const VSC_FILES = {
      "hello.py": {
        lang: "Ln 8, Col 38 · Python",
        syncZh: "AI 感知：hello.py · L8 · zsh ✓",
        syncEn: "AI context: hello.py · L8 · zsh ✓",
        html: [
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">1</span><span><span style="color:var(--blue)">def</span> <span style="color:var(--amber)">greet</span>(name: str) -&gt; str:</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">2</span><span>    <span style="color:var(--pill-pigu-fg)">return</span> <span style="color:var(--emerald)">f"Hello from Pigu, {name}!"</span></span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">3</span><span></span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">4</span><span><span style="color:var(--pill-pigu-fg)">if</span> __name__ == <span style="color:var(--emerald)">"__main__"</span>:</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">5</span><span>    print(greet(<span style="color:var(--emerald)">"World"</span>))</span></div>',
          '<div class="v2-vsc-line hl"><span class="v2-vsc-ln">8</span><span style="color:var(--emerald)"># Saved via Cmd+S in Pigu VS Code!</span></div>',
        ].join(""),
      },
      "server.ts": {
        lang: "Ln 18, Col 24 · TypeScript",
        syncZh: "AI 感知：server.ts · L18 · 已同步跳转",
        syncEn: "AI context: server.ts · L18 · synced jump",
        html: [
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">14</span><span><span style="color:var(--pill-pigu-fg)">export function</span> <span style="color:var(--amber)">startServer</span>(port: number) {</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">15</span><span>  <span style="color:var(--pill-pigu-fg)">return</span> Bun.serve({</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">16</span><span>    hostname: <span style="color:var(--emerald)">"127.0.0.1"</span>,</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">17</span><span>    port,</span></div>',
          '<div class="v2-vsc-line hl"><span class="v2-vsc-ln">18</span><span>    fetch: (req) =&gt; handleTodos(req), <span style="color:var(--emerald)">// AI</span></span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">19</span><span>  })</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">20</span><span>}</span></div>',
        ].join(""),
      },
      "demo.ipynb": {
        lang: "Cell 1/2 · Jupyter Notebook",
        syncZh: "AI 感知：demo.ipynb · Cell 1 · Python 3.12",
        syncEn: "AI context: demo.ipynb · Cell 1 · Python 3.12",
        html: [
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">[1]</span><span style="color:var(--blue)">import</span> pandas <span style="color:var(--pill-pigu-fg)">as</span> pd</div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln"></span><span>df = pd.read_csv(<span style="color:var(--emerald)">"metrics.csv"</span>)</span></div>',
          '<div class="v2-vsc-line hl"><span class="v2-vsc-ln"></span><span>df.describe().round(<span style="color:var(--amber)">2</span>)</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">Out</span><span style="color:var(--emerald)">✓ 42 rows · latency p95 = 11.4 ms</span></div>',
        ].join(""),
      },
      "index.html": {
        lang: "Ln 18 · HTML",
        syncZh: "AI 感知：index.html",
        syncEn: "AI context: index.html",
        html: [
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">1</span><span>&lt;!<span style="color:var(--blue)">DOCTYPE</span> html&gt;</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">17</span><span><span style="color:var(--blue)">const</span> todos = [</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">18</span><span>  { id: 1, title: <span style="color:var(--emerald)">"Multi-Agent"</span>, done: true },</span></div>',
          '<div class="v2-vsc-line"><span class="v2-vsc-ln">19</span><span>]</span></div>',
        ].join(""),
      },
    }

    const vscDocked = document.getElementById("vsc-local-docked")
    const vscPopped = document.getElementById("vsc-local-popped")
    const vscPopModal = document.getElementById("vsc-popout-modal")
    const vscCodeEl = document.getElementById("vsc-local-code")
    const vscLangEl = document.getElementById("vsc-local-lang")
    const vscSyncEl = document.getElementById("vsc-sync-status")

    const syncVscFileView = () => {
      const spec = VSC_FILES[activeVscFile] || VSC_FILES["hello.py"]
      if (vscCodeEl) vscCodeEl.innerHTML = spec.html
      if (vscLangEl) vscLangEl.textContent = spec.lang
      if (vscSyncEl) vscSyncEl.textContent = currentLang() === "zh" ? spec.syncZh : spec.syncEn
      vscStage.querySelectorAll("[data-vsc-ed-file]").forEach((btn) => {
        btn.classList.toggle("active", btn.getAttribute("data-vsc-ed-file") === activeVscFile)
      })
    }

    const switchVscTab = (tabName) => {
      vscStage.querySelectorAll(".v2-pane-tab-btn[data-vsc-tab]").forEach((btn) => {
        btn.classList.toggle("active", btn.getAttribute("data-vsc-tab") === tabName)
      })
      ;["local", "ssh", "files", "newtab"].forEach((name) => {
        const pane = document.getElementById(`vsc-pane-${name}`)
        if (pane) pane.hidden = name !== tabName
      })
      requestAnimationFrame(drawAllStageArrows)
    }

    const setVscPopout = (open, showModal = false) => {
      if (vscDocked) vscDocked.hidden = open
      if (vscPopped) vscPopped.hidden = !open
      if (vscPopModal) vscPopModal.hidden = !(open && showModal)
      requestAnimationFrame(drawAllStageArrows)
    }

    const setVscFocus = (idx) => {
      vscStage.querySelectorAll("[data-vsc-focus]").forEach((el) => {
        el.classList.toggle("active", Number(el.getAttribute("data-vsc-focus")) === idx)
      })
      requestAnimationFrame(drawAllStageArrows)
    }

    vscStage.querySelectorAll("[data-vsc-tab]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        if (e.target.closest("#vsc-hs-popout")) return
        const tab = btn.getAttribute("data-vsc-tab") || "local"
        switchVscTab(tab)
        setVscFocus(tab === "files" ? 4 : 3)
      })
    })

    vscStage.querySelectorAll("[data-vsc-ed-file], [data-vsc-open-file]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation()
        activeVscFile = btn.getAttribute("data-vsc-ed-file") || btn.getAttribute("data-vsc-open-file") || "hello.py"
        switchVscTab("local")
        setVscPopout(false, false)
        syncVscFileView()
        setVscFocus(1)
      })
    })

    vscStage.querySelectorAll("[data-fb-file]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation()
        const fname = btn.getAttribute("data-fb-file") || "server.ts"
        vscStage.querySelectorAll("[data-fb-file]").forEach((b) => b.classList.toggle("active", b === btn))
        const preview = document.getElementById("vsc-files-preview")
        if (preview && VSC_FILES[fname]) preview.innerHTML = VSC_FILES[fname].html
      })
    })

    const popoutBtn = document.getElementById("vsc-hs-popout")
    if (popoutBtn) {
      popoutBtn.addEventListener("click", (e) => {
        e.stopPropagation()
        switchVscTab("local")
        setVscPopout(true, true)
        setVscFocus(2)
      })
    }

    const showPopBtn = document.getElementById("vsc-show-popout-btn")
    if (showPopBtn) {
      showPopBtn.addEventListener("click", () => setVscPopout(true, true))
    }

    ;[document.getElementById("vsc-dock-back-btn"), document.getElementById("vsc-modal-dock")].forEach((btn) => {
      if (!btn) return
      btn.addEventListener("click", () => {
        setVscPopout(false, false)
        setVscFocus(3)
      })
    })

    if (vscPopModal) {
      vscPopModal.addEventListener("click", (e) => {
        if (e.target === vscPopModal) setVscPopout(true, false)
      })
    }

    vscStage.querySelectorAll(".callout-note[data-vsc-focus]").forEach((note) => {
      note.addEventListener("click", () => {
        const idx = Number(note.getAttribute("data-vsc-focus"))
        setVscFocus(idx)
        if (idx === 1) {
          activeVscFile = "server.ts"
          switchVscTab("local")
          setVscPopout(false, false)
          syncVscFileView()
        } else if (idx === 2) {
          switchVscTab("local")
          setVscPopout(true, true)
        } else if (idx === 3) {
          setVscPopout(false, false)
          switchVscTab("ssh")
        } else if (idx === 4) {
          setVscPopout(false, false)
          switchVscTab("files")
        }
      })
    })

    onLangChange(syncVscFileView)
    syncVscFileView()
  }

  // Step 5: 1:1 Settings -> Models (Add SSH Server + Add API Provider + Hot Upgrade)
  const sshModal = document.getElementById("ssh-modal")
  const provModal = document.getElementById("prov-modal")
  const sshUpgBtn = document.getElementById("ssh-hs-upg")
  const sshVer = document.getElementById("ssh-ver-badge")

  const syncSshUpgradeText = () => {
    if (!sshUpgBtn) return
    const isZh = currentLang() === "zh"
    const mode = sshUpgBtn.dataset.mode || "available"
    if (mode === "busy") {
      sshUpgBtn.textContent = isZh ? "升级中…" : "Upgrading…"
    } else if (mode === "latest") {
      sshUpgBtn.textContent = isZh ? "已是最新" : "Up to date"
    } else {
      sshUpgBtn.textContent = isZh ? "升级至 v1.1.0" : "Upgrade to v1.1.0"
    }
  }

  onLangChange(syncSshUpgradeText)

  const setSshFocus = (idx) => {
    document.querySelectorAll("[data-ssh-focus]").forEach((el) => {
      el.classList.toggle("active", Number(el.getAttribute("data-ssh-focus")) === idx)
    })
    if (sshModal) sshModal.hidden = idx !== 2
    if (provModal) provModal.hidden = idx !== 3
    requestAnimationFrame(drawAllStageArrows)
  }

  document.querySelectorAll("[data-ssh-focus]").forEach((el) => {
    el.addEventListener("click", () => {
      setSshFocus(Number(el.getAttribute("data-ssh-focus")))
    })
  })

  document.querySelectorAll("[data-close-ssh]").forEach((btn) => {
    btn.addEventListener("click", () => setSshFocus(1))
  })

  ;[sshModal, provModal].forEach((backdrop) => {
    if (!backdrop) return
    backdrop.addEventListener("click", (e) => {
      if (e.target === backdrop) setSshFocus(1)
    })
  })

  if (sshUpgBtn) {
    sshUpgBtn.dataset.mode = "available"
    syncSshUpgradeText()
    sshUpgBtn.addEventListener("click", () => {
      if (sshUpgBtn.dataset.mode !== "available") return
      sshUpgBtn.dataset.mode = "busy"
      syncSshUpgradeText()
      requestAnimationFrame(drawAllStageArrows)
      setTimeout(() => {
        sshUpgBtn.dataset.mode = "latest"
        syncSshUpgradeText()
        sshUpgBtn.className = "v2-btn ghost hl-target active"
        if (sshVer) sshVer.textContent = "v1.1.0"
        requestAnimationFrame(drawAllStageArrows)
      }, 800)
    })
  }

  // Step 4: 1:1 Settings -> Extensions (MCP / Plugins / Skills / Multimodal)
  const mmModal = document.getElementById("mm-modal")
  const extMcpForm = document.getElementById("ext-mcp-form")
  const extSrvBtn = document.getElementById("ext-srv-btn")
  const extSrvName = document.getElementById("ext-srv-name")

  const syncExtSrvLabel = () => {
    if (!extSrvName) return
    const isLocal = extSrvName.dataset.srv !== "ssh"
    extSrvName.textContent = isLocal ? (currentLang() === "zh" ? "本机" : "Local") : "gpu-server"
  }

  onLangChange(syncExtSrvLabel)
  syncExtSrvLabel()

  const switchExtTab = (tabName) => {
    document.querySelectorAll("[data-ext-tab]").forEach((btn) => {
      btn.classList.toggle("selected", btn.getAttribute("data-ext-tab") === tabName)
    })
    ;["mcps", "plugins", "skills"].forEach((name) => {
      const pane = document.getElementById(`ext-pane-${name}`)
      if (pane) pane.hidden = name !== tabName
    })
    requestAnimationFrame(drawAllStageArrows)
  }

  const setExtFocus = (idx) => {
    document.querySelectorAll("[data-ext-focus]").forEach((el) => {
      el.classList.toggle("active", Number(el.getAttribute("data-ext-focus")) === idx)
    })
    if (idx === 3) {
      switchExtTab("mcps")
      if (extMcpForm) extMcpForm.hidden = !extMcpForm.hidden
    }
    if (mmModal) mmModal.hidden = idx !== 4
    requestAnimationFrame(drawAllStageArrows)
  }

  document.querySelectorAll("[data-ext-focus]").forEach((el) => {
    el.addEventListener("click", (e) => {
      if (e.target.closest("[data-ext-tab]")) return
      setExtFocus(Number(el.getAttribute("data-ext-focus")))
    })
  })

  document.querySelectorAll("[data-ext-tab]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation()
      switchExtTab(btn.getAttribute("data-ext-tab") || "mcps")
      setExtFocus(2)
    })
  })

  if (extSrvBtn && extSrvName) {
    extSrvBtn.addEventListener("click", () => {
      extSrvName.dataset.srv = extSrvName.dataset.srv === "ssh" ? "local" : "ssh"
      syncExtSrvLabel()
    })
  }

  document.querySelectorAll("[data-close-ext]").forEach((btn) => {
    btn.addEventListener("click", () => setExtFocus(1))
  })

  if (mmModal) {
    mmModal.addEventListener("click", (e) => {
      if (e.target === mmModal) setExtFocus(1)
    })
  }

  // Step 5: 1:1 Settings -> Mobile & DialogAddMobileRobot
  const mobModal = document.getElementById("mob-modal")
  const mobTitle = document.getElementById("mob-modal-title")
  const mobStep1 = document.getElementById("mob-step-1")
  const mobStep2 = document.getElementById("mob-step-2")
  const mobBack = document.getElementById("mob-back-step1")
  let activePlatRow = null

  const syncMobWizardTitle = () => {
    if (!mobTitle) return
    const isZh = currentLang() === "zh"
    if (mobStep2 && !mobStep2.hidden && activePlatRow) {
      const name = isZh
        ? activePlatRow.getAttribute("data-pick-plat-zh") || "飞书 / Lark"
        : activePlatRow.getAttribute("data-pick-plat") || "Feishu / Lark"
      mobTitle.textContent = isZh ? `配置 · ${name}` : `Configure · ${name}`
      return
    }
    mobTitle.textContent = isZh ? "选择接入平台" : "Select Platform"
  }

  onLangChange(syncMobWizardTitle)

  const resetMobWizard = () => {
    activePlatRow = null
    if (mobStep1) mobStep1.hidden = false
    if (mobStep2) mobStep2.hidden = true
    syncMobWizardTitle()
  }

  const setMobFocus = (idx) => {
    document.querySelectorAll("[data-mob-focus]").forEach((el) => {
      el.classList.toggle("active", Number(el.getAttribute("data-mob-focus")) === idx)
    })
    if (mobModal) {
      if (idx === 2) resetMobWizard()
      mobModal.hidden = idx !== 2
    }
    requestAnimationFrame(drawAllStageArrows)
  }

  document.querySelectorAll("[data-pick-plat]").forEach((row) => {
    row.addEventListener("click", () => {
      activePlatRow = row
      if (mobStep1) mobStep1.hidden = true
      if (mobStep2) mobStep2.hidden = false
      syncMobWizardTitle()
    })
  })

  if (mobBack) mobBack.addEventListener("click", resetMobWizard)

  document.querySelectorAll("[data-mob-focus]").forEach((el) => {
    el.addEventListener("click", () => {
      setMobFocus(Number(el.getAttribute("data-mob-focus")))
    })
  })

  document.querySelectorAll("[data-close-mob]").forEach((btn) => {
    btn.addEventListener("click", () => setMobFocus(1))
  })

  // Step 6: 1:1 Settings -> General (Language, Color Scheme, Theme, Zoom)
  const setGenFocus = (idx) => {
    document.querySelectorAll("[data-gen-focus]").forEach((el) => {
      el.classList.toggle("active", Number(el.getAttribute("data-gen-focus")) === idx)
    })
    requestAnimationFrame(drawAllStageArrows)
  }

  document.querySelectorAll("[data-gen-focus]").forEach((el) => {
    el.addEventListener("click", () => {
      setGenFocus(Number(el.getAttribute("data-gen-focus")))
    })
  })

  const genLangBtn = document.getElementById("gen-hs-lang")
  const genLangVal = document.getElementById("gen-lang-val")
  const syncGenLangVal = () => {
    if (genLangVal) {
      genLangVal.textContent = currentLang() === "zh" ? "简体中文" : "English"
    }
  }
  onLangChange(syncGenLangVal)
  syncGenLangVal()

  if (genLangBtn) {
    genLangBtn.addEventListener("click", () => {
      setLang(currentLang() === "en" ? "zh" : "en")
    })
  }

  const genSchemeBtn = document.getElementById("gen-scheme-btn")
  if (genSchemeBtn) {
    genSchemeBtn.addEventListener("click", (e) => {
      e.stopPropagation()
      setGenFocus(3)
      const themeToggle = document.getElementById("theme-toggle")
      if (themeToggle) themeToggle.click()
    })
  }

  const genThemeBtn = document.getElementById("gen-theme-btn")
  const genThemeVal = document.getElementById("gen-theme-val")
  if (genThemeBtn && genThemeVal) {
    const themes = ["Pigu", "GitHub", "Catppuccin", "One Dark"]
    genThemeBtn.addEventListener("click", (e) => {
      e.stopPropagation()
      setGenFocus(3)
      const idx = themes.indexOf(genThemeVal.textContent || "Pigu")
      genThemeVal.textContent = themes[(idx + 1) % themes.length]
    })
  }

  const genZoomBtn = document.getElementById("gen-hs-zoom")
  const genZoomVal = document.getElementById("gen-zoom-val")
  if (genZoomBtn && genZoomVal) {
    const zooms = ["100%", "110%", "125%", "90%"]
    genZoomBtn.addEventListener("click", () => {
      const idx = zooms.indexOf(genZoomVal.textContent || "100%")
      genZoomVal.textContent = zooms[(idx + 1) % zooms.length]
    })
  }

  // Allow clicking Settings sub-nav items ("Models" / "Extensions" / "Mobile" / "General") to jump directly between Steps 3–6
  document.querySelectorAll(".pigu-settings-nav .v2-nav-item[data-jump-step]").forEach((item) => {
    item.addEventListener("click", () => {
      if (!jumpToGuideStep || item.classList.contains("selected")) return
      const targetStep = Number(item.getAttribute("data-jump-step"))
      if (!Number.isNaN(targetStep)) jumpToGuideStep(targetStep)
    })
  })

  document.querySelectorAll(".demo-v2-sw").forEach((sw) => {
    sw.addEventListener("click", (e) => {
      e.stopPropagation()
      sw.classList.toggle("on")
    })
  })

  const guardToggle = document.getElementById("guard-toggle")
  const guardBadge = document.getElementById("guard-badge")
  if (guardToggle && guardBadge) {
    guardToggle.addEventListener("click", (e) => {
      e.stopPropagation()
      const on = guardToggle.classList.toggle("on")
      guardBadge.hidden = !on
    })
  }

  window.addEventListener("resize", () => requestAnimationFrame(drawAllStageArrows))
  setTimeout(drawAllStageArrows, 60)
}

document.addEventListener("DOMContentLoaded", () => {
  initLang()
  initTheme()
  initSmartDownload()
  initCopyButtons()
  initGitHubStars()
  initSlideDeck()
  initGuideDeck()
  initGuideLab()
})
