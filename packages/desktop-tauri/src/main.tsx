import "./polyfills"
import { invoke } from "@tauri-apps/api/core"
import { listen } from "@tauri-apps/api/event"
import type { EnableState } from "@opencode/plugin/gui/host"
import { DragCancelEvent } from "../../desktop/src/shared/ipc-transport"
import type { StorageSnapshot } from "../../desktop/src/shared/ipc-transport"
import type { WindowBootstrap } from "../../desktop/src/shared/window-bootstrap"

type DesktopBootstrapResponse = {
  readonly windowID: string
  readonly platform: "macos" | "windows" | "linux"
  readonly bootstrap: WindowBootstrap
  readonly storage: StorageSnapshot
  readonly plugins: readonly EnableState[]
}

type DroppedFileMeta = {
  readonly path: string
  readonly name: string
  readonly size: number
}

type FileDropPayload = {
  readonly token: string
  readonly files: readonly DroppedFileMeta[]
}

type MicStartResponse = {
  readonly sampleRate: number
}

type NativeMicSession = {
  readonly sampleRate: number
  readonly queue: Float32Array[]
  queueOffset: number
  stopped: boolean
  readonly onStop: Set<() => void>
  readonly stop: () => void
}

const MAX_DROP_READ_BYTES = 25 * 1024 * 1024
const MAX_MIC_QUEUE_CHUNKS = 60

const droppedFilePaths = new WeakMap<File, string>()
const nativeMicSessions = new WeakMap<MediaStream, NativeMicSession>()
const activeMicSessions = new Set<NativeMicSession>()

const NO_DRAG_SELECTOR = [
  "button",
  "a",
  "input",
  "textarea",
  "select",
  "[role='button']",
  "[role='menuitem']",
  "[role='tab']",
  "[contenteditable]",
  "[contenteditable='true']",
  "[data-no-drag]",
  "[class*='app-region:no-drag']",
].join(",")

function installWindowDragBridge() {
  document.addEventListener(
    "mousedown",
    (event) => {
      if (event.button !== 0) return
      const target = event.target instanceof Element ? event.target : null
      if (!target) return

      const region = target.closest("[data-tauri-drag-region]")
      if (!region) return

      const interactive = target.closest(NO_DRAG_SELECTOR)
      if (interactive && region.contains(interactive)) return

      event.preventDefault()
      if (event.detail === 2) {
        void invoke("desktop_toggle_maximize").catch(() => undefined)
        return
      }
      void invoke("desktop_start_dragging").catch(() => undefined)
    },
    true,
  )
}

function formatDiagnosticArg(value: unknown): string {
  if (value instanceof Error) return `${value.name}: ${value.message}`
  if (typeof value === "string") return value
  if (typeof value === "number" || typeof value === "boolean" || value === null || value === undefined) {
    return String(value)
  }
  const seen = new WeakSet<object>()
  return (
    JSON.stringify(value, (_k, v: unknown) => {
      if (typeof v === "object" && v !== null) {
        if (seen.has(v)) return "[Circular]"
        seen.add(v)
      }
      return v
    }) ?? String(value)
  )
}

function reportRendererDiagnostic(level: "warn" | "error", message: string) {
  void invoke("desktop_log", { level, message }).catch(() => undefined)
}

function installRendererDiagnostics() {
  document.addEventListener("securitypolicyviolation", (event) => {
    reportRendererDiagnostic(
      "error",
      `CSP violation directive=${event.effectiveDirective} blocked=${event.blockedURI} source=${event.sourceFile}:${event.lineNumber}`,
    )
  })

  window.addEventListener("error", (event) => {
    const detail = event.error ? formatDiagnosticArg(event.error) : event.message
    reportRendererDiagnostic("error", `window.error: ${detail} (${event.filename}:${event.lineno})`)
  })

  window.addEventListener("unhandledrejection", (event) => {
    reportRendererDiagnostic("error", `unhandledrejection: ${formatDiagnosticArg(event.reason)}`)
  })

  const originalError = console.error.bind(console)
  console.error = (...args: unknown[]) => {
    originalError(...args)
    reportRendererDiagnostic("error", `console.error: ${args.map(formatDiagnosticArg).join(" ").slice(0, 800)}`)
  }
}

function decodeBase64ToArrayBuffer(encoded: string): ArrayBuffer {
  const binary = atob(encoded)
  const buffer = new ArrayBuffer(binary.length)
  const bytes = new Uint8Array(buffer)
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i)
  }
  return buffer
}

function decodePcm16Base64(encoded: string): Float32Array {
  const buffer = decodeBase64ToArrayBuffer(encoded)
  const view = new DataView(buffer)
  const sampleCount = Math.floor(buffer.byteLength / 2)
  const out = new Float32Array(sampleCount)
  for (let i = 0; i < sampleCount; i++) {
    out[i] = view.getInt16(i * 2, true) / 32768
  }
  return out
}

function createSyntheticDragEvent(type: "dragover" | "drop", files: readonly File[]) {
  const event = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(event, "dataTransfer", {
    value: {
      files,
      types: ["Files"],
      getData: () => "",
    },
  })
  return event
}

function installFileDropBridge() {
  let pathDropClaimedAt = 0

  void listen("pigu-drag-enter", () => {
    window.dispatchEvent(new CustomEvent("pigu:drag-enter"))
    document.dispatchEvent(createSyntheticDragEvent("dragover", []))
  })

  void listen("pigu-drag-leave", () => {
    window.dispatchEvent(new CustomEvent("pigu:drag-leave"))
    window.dispatchEvent(new Event(DragCancelEvent))
  })

  void listen<{ paths?: string[]; x?: number; y?: number }>("pigu-path-drop", (event) => {
    const paths = event.payload?.paths ?? []
    window.dispatchEvent(new CustomEvent("pigu:drag-leave"))
    if (paths.length === 0) return

    const dropEvent = new CustomEvent("pigu:path-drop", {
      detail: { paths, x: event.payload?.x, y: event.payload?.y },
      cancelable: true,
    })
    window.dispatchEvent(dropEvent)
    if (dropEvent.defaultPrevented) {
      pathDropClaimedAt = Date.now()
      window.dispatchEvent(new Event(DragCancelEvent))
    }
  })

  void listen<FileDropPayload>("pigu-file-drop", (event) => {
    const payload = event.payload
    if (!payload?.token || !payload.files?.length) {
      window.dispatchEvent(new Event(DragCancelEvent))
      return
    }

    // Skip forwarding to chat composer when a dedicated drop target (e.g. P3 Plugin Installer) claimed the drop.
    if (Date.now() - pathDropClaimedAt < 500) {
      void invoke("desktop_rpc", {
        tag: "FilesReleasePickedFiles",
        payload: { token: payload.token },
      }).catch(() => undefined)
      window.dispatchEvent(new Event(DragCancelEvent))
      return
    }

    void handleNativeFileDrop(payload).catch((error: unknown) => {
      reportRendererDiagnostic("warn", `native file drop failed: ${formatDiagnosticArg(error)}`)
      window.dispatchEvent(new Event(DragCancelEvent))
    })
  })
}

async function handleNativeFileDrop(payload: FileDropPayload) {
  const files: File[] = []
  try {
    for (const meta of payload.files) {
      const file = await materializeDroppedFile(payload.token, meta)
      droppedFilePaths.set(file, meta.path)
      files.push(file)
    }
  } finally {
    void invoke("desktop_rpc", {
      tag: "FilesReleasePickedFiles",
      payload: { token: payload.token },
    }).catch(() => undefined)
  }

  if (files.length === 0) {
    window.dispatchEvent(new Event(DragCancelEvent))
    return
  }

  document.dispatchEvent(createSyntheticDragEvent("drop", files))
}

async function materializeDroppedFile(token: string, meta: DroppedFileMeta): Promise<File> {
  if (meta.size > MAX_DROP_READ_BYTES) {
    // Large local files attach by OS path without loading gigabytes into renderer RAM;
    // preserve the true file size so inline attachment size checks skip inlining.
    const placeholder = new File([], meta.name)
    Object.defineProperty(placeholder, "size", { value: meta.size })
    return placeholder
  }

  const base64 = await invoke<string>("desktop_rpc", {
    tag: "FilesReadPickedFile",
    payload: { token, path: meta.path },
  })
  return new File([decodeBase64ToArrayBuffer(base64)], meta.name)
}

function pullPcmSamples(session: NativeMicSession, count: number): Float32Array {
  const out = new Float32Array(count)
  let written = 0

  while (written < count && session.queue.length > 0) {
    const head = session.queue[0]
    if (!head) break
    const available = head.length - session.queueOffset
    const take = Math.min(available, count - written)
    out.set(head.subarray(session.queueOffset, session.queueOffset + take), written)
    written += take
    session.queueOffset += take
    if (session.queueOffset >= head.length) {
      session.queue.shift()
      session.queueOffset = 0
    }
  }

  return out
}

function fillMicOutput(session: NativeMicSession, output: Float32Array, targetRate: number) {
  if (session.sampleRate === targetRate) {
    output.set(pullPcmSamples(session, output.length))
    return
  }

  const ratio = session.sampleRate / targetRate
  const sourceCount = Math.max(1, Math.round(output.length * ratio))
  const source = pullPcmSamples(session, sourceCount)
  for (let i = 0; i < output.length; i++) {
    const pos = i * ratio
    const idx = Math.min(source.length - 1, Math.floor(pos))
    const next = Math.min(source.length - 1, idx + 1)
    const weight = pos - idx
    output[i] = (source[idx] ?? 0) * (1 - weight) + (source[next] ?? 0) * weight
  }
}

function installMicrophoneBridge() {
  const originalCreateMediaStreamSource = AudioContext.prototype.createMediaStreamSource
  AudioContext.prototype.createMediaStreamSource = function (stream: MediaStream) {
    const session = nativeMicSessions.get(stream)
    if (!session) return originalCreateMediaStreamSource.call(this, stream)

    if (this.state === "suspended") {
      void this.resume().catch(() => undefined)
    }

    const driver = this.createConstantSource()
    driver.offset.value = 0
    const feeder = this.createScriptProcessor(2048, 1, 1)

    feeder.onaudioprocess = (event) => {
      fillMicOutput(session, event.outputBuffer.getChannelData(0), this.sampleRate)
    }

    driver.connect(feeder)
    driver.start()

    session.onStop.add(() => {
      feeder.onaudioprocess = null
      driver.stop()
      driver.disconnect()
      feeder.disconnect()
    })

    return feeder as unknown as MediaStreamAudioSourceNode
  }

  const existingDevices = navigator.mediaDevices
  const originalGetUserMedia = existingDevices?.getUserMedia?.bind(existingDevices)

  const extractConstraintDeviceId = (audio: MediaStreamConstraints["audio"]): string | undefined => {
    if (!audio || typeof audio !== "object") return undefined
    const raw = audio.deviceId
    if (typeof raw === "string") return raw.trim() || undefined
    if (Array.isArray(raw)) return typeof raw[0] === "string" ? raw[0].trim() || undefined : undefined
    if (raw && typeof raw === "object") {
      const exact = raw.exact
      if (typeof exact === "string" && exact.trim()) return exact.trim()
      if (Array.isArray(exact) && typeof exact[0] === "string" && exact[0].trim()) return exact[0].trim()
      const ideal = raw.ideal
      if (typeof ideal === "string" && ideal.trim()) return ideal.trim()
      if (Array.isArray(ideal) && typeof ideal[0] === "string" && ideal[0].trim()) return ideal[0].trim()
    }
    return undefined
  }

  const createNativeMicStream = async (deviceId?: string): Promise<MediaStream> => {
    const queue: Float32Array[] = []
    let stopped = false

    const unlistenChunk = await listen<{ readonly pcm16Base64: string }>("pigu-mic-chunk", (event) => {
      if (stopped || !event.payload?.pcm16Base64) return
      const pcm = decodePcm16Base64(event.payload.pcm16Base64)
      if (pcm.length === 0) return
      if (queue.length >= MAX_MIC_QUEUE_CHUNKS) {
        queue.shift()
      }
      queue.push(pcm)
    })

    const unlistenError = await listen<{ readonly message: string }>("pigu-mic-error", (event) => {
      reportRendererDiagnostic("warn", `native microphone error: ${event.payload?.message ?? "unknown"}`)
    })

    const info = await invoke<MicStartResponse>(
      "desktop_mic_start",
      deviceId ? { deviceId } : {},
    ).catch((error: unknown) => {
      stopped = true
      unlistenChunk()
      unlistenError()
      throw error instanceof Error ? error : new Error(String(error))
    })

    const onStop = new Set<() => void>()
    const audioCtx = new AudioContext({ sampleRate: info.sampleRate })
    if (audioCtx.state === "suspended") {
      void audioCtx.resume().catch(() => undefined)
    }
    const destination = audioCtx.createMediaStreamDestination()
    const driver = audioCtx.createConstantSource()
    driver.offset.value = 0
    const feeder = audioCtx.createScriptProcessor(1024, 1, 1)
    const stream = destination.stream
    const realTrack = stream.getAudioTracks()[0]

    const session: NativeMicSession = {
      sampleRate: info.sampleRate,
      queue,
      queueOffset: 0,
      stopped: false,
      onStop,
      stop() {
        if (session.stopped) return
        session.stopped = true
        stopped = true
        activeMicSessions.delete(session)
        unlistenChunk()
        unlistenError()
        queue.length = 0
        feeder.onaudioprocess = null
        driver.stop()
        driver.disconnect()
        feeder.disconnect()
        destination.disconnect()
        void audioCtx.close().catch(() => undefined)
        for (const teardown of onStop) {
          teardown()
        }
        onStop.clear()
        void invoke("desktop_mic_stop").catch(() => undefined)
      },
    }

    feeder.onaudioprocess = (event) => {
      const output = event.outputBuffer.getChannelData(0)
      if (realTrack && !realTrack.enabled) {
        output.fill(0)
        return
      }
      fillMicOutput(session, output, audioCtx.sampleRate)
    }

    driver.connect(feeder)
    feeder.connect(destination)
    driver.start()

    if (realTrack) {
      const originalStop = realTrack.stop.bind(realTrack)
      realTrack.stop = () => {
        session.stop()
        originalStop()
      }
    }

    activeMicSessions.add(session)
    nativeMicSessions.set(stream, session)
    return stream
  }

  const bridgedGetUserMedia = async (constraints?: MediaStreamConstraints): Promise<MediaStream> => {
    // Prefer native browser getUserMedia when available (e.g. Windows WebView2 / localhost dev)
    // so hardware AEC, noise suppression, and camera work natively.
    if (originalGetUserMedia) {
      const nativeStream = await originalGetUserMedia(constraints).catch(() => undefined)
      if (nativeStream) return nativeStream
    }

    if (!constraints?.audio || constraints.video) {
      if (originalGetUserMedia) return originalGetUserMedia(constraints)
      throw new DOMException(
        "Camera capture on macOS requires a secure-origin media surface (ctx.desktop.media.openSurface)",
        "NotSupportedError",
      )
    }

    return createNativeMicStream(extractConstraintDeviceId(constraints?.audio))
  }

  const target = existingDevices ?? ({} as MediaDevices)
  Object.defineProperty(target, "getUserMedia", {
    configurable: true,
    writable: true,
    value: bridgedGetUserMedia,
  })
  if (!existingDevices) {
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: target,
    })
  }

  window.addEventListener("pagehide", () => {
    for (const session of [...activeMicSessions]) {
      session.stop()
    }
  })
}

const activeNotifications = new Map<string, TauriNotification>()
let nextNotificationSeq = 0

class TauriNotification extends EventTarget {
  static readonly permission: NotificationPermission = "granted"

  static requestPermission(): Promise<NotificationPermission> {
    return Promise.resolve("granted")
  }

  readonly id: string
  readonly title: string
  readonly body: string
  readonly icon: string
  readonly silent: boolean
  onclick: ((this: Notification, ev: Event) => unknown) | null = null
  onclose: ((this: Notification, ev: Event) => unknown) | null = null
  onerror: ((this: Notification, ev: Event) => unknown) | null = null
  onshow: ((this: Notification, ev: Event) => unknown) | null = null

  constructor(title: string, options?: NotificationOptions) {
    super()
    this.id = `notif_${Date.now()}_${++nextNotificationSeq}`
    this.title = title
    this.body = options?.body ?? ""
    this.icon = options?.icon ?? ""
    this.silent = options?.silent ?? false
    activeNotifications.set(this.id, this)
    window.setTimeout(() => {
      activeNotifications.delete(this.id)
    }, 5 * 60 * 1000)

    void invoke("desktop_notify", {
      title,
      body: this.body || null,
      silent: this.silent,
      notificationId: this.id,
    })
      .then(() => {
        this.onshow?.call(this as unknown as Notification, new Event("show"))
      })
      .catch(() => {
        activeNotifications.delete(this.id)
        this.onerror?.call(this as unknown as Notification, new Event("error"))
      })
  }

  close() {
    activeNotifications.delete(this.id)
    this.onclose?.call(this as unknown as Notification, new Event("close"))
  }
}

function installNotificationBridge() {
  Object.defineProperty(window, "Notification", {
    configurable: true,
    writable: true,
    value: TauriNotification,
  })
  void listen<{ readonly id?: string }>("pigu-notification-click", (event) => {
    const id = event.payload?.id
    const target = id ? activeNotifications.get(id) : Array.from(activeNotifications.values()).at(-1)
    if (!target) return
    activeNotifications.delete(target.id)
    target.onclick?.call(target as unknown as Notification, new Event("click"))
    target.dispatchEvent(new Event("click"))
  })
}

function installWindowsCaptionControls() {
  if (document.getElementById("pigu-win-caption-controls")) return

  const style = document.createElement("style")
  style.textContent = `
    #pigu-win-caption-controls {
      position: fixed;
      top: 0;
      right: 0;
      width: 138px;
      height: 38px;
      display: flex;
      align-items: stretch;
      z-index: 9999;
      user-select: none;
      -webkit-user-select: none;
      pointer-events: auto;
    }
    #pigu-win-caption-controls button {
      flex: 1 1 46px;
      border: 0;
      margin: 0;
      padding: 0;
      background: transparent;
      color: var(--v2-text-text-base, currentColor);
      display: flex;
      align-items: center;
      justify-content: center;
      cursor: default;
      transition: background-color 100ms ease, color 100ms ease;
    }
    #pigu-win-caption-controls button:hover {
      background: var(--v2-overlay-simple-overlay-hover, rgba(128, 128, 128, 0.16));
    }
    #pigu-win-caption-controls button[data-caption="close"]:hover {
      background: #c42b1c;
      color: #ffffff;
    }
  `
  document.head.appendChild(style)

  const bar = document.createElement("div")
  bar.id = "pigu-win-caption-controls"
  bar.setAttribute("data-no-drag", "true")

  const buttons: readonly { id: string; label: string; action: string; svg: string }[] = [
    {
      id: "minimize",
      label: "Minimize",
      action: "window.minimize",
      svg: '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M1 5.5H9" stroke="currentColor" stroke-width="1"/></svg>',
    },
    {
      id: "maximize",
      label: "Maximize",
      action: "window.toggleMaximize",
      svg: '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><rect x="1.5" y="1.5" width="7" height="7" stroke="currentColor" stroke-width="1"/></svg>',
    },
    {
      id: "close",
      label: "Close",
      action: "window.close",
      svg: '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M1.5 1.5L8.5 8.5M8.5 1.5L1.5 8.5" stroke="currentColor" stroke-width="1"/></svg>',
    },
  ]

  for (const item of buttons) {
    const btn = document.createElement("button")
    btn.type = "button"
    btn.setAttribute("data-caption", item.id)
    btn.setAttribute("data-no-drag", "true")
    btn.setAttribute("aria-label", item.label)
    btn.innerHTML = item.svg
    btn.addEventListener("click", () => {
      void invoke("desktop_rpc", {
        tag: "MenuRunAction",
        payload: { action: item.action },
      }).catch(() => undefined)
    })
    bar.appendChild(btn)
  }

  document.body.appendChild(bar)
}

async function boot() {
  installRendererDiagnostics()
  installWindowDragBridge()
  installFileDropBridge()
  installMicrophoneBridge()
  installNotificationBridge()

  const init = await invoke<DesktopBootstrapResponse>("desktop_bootstrap")
  if (init.platform === "windows") {
    installWindowsCaptionControls()
  }

  Object.defineProperty(window, "electron", {
    configurable: true,
    value: {
      windowID: init.windowID,
      bootstrap: init.bootstrap,
      storageSnapshot: Promise.resolve(init.storage),
      plugins: Promise.resolve(init.plugins),
      getPathForFile: (file: File) => droppedFilePaths.get(file) ?? "",
    },
  })

  await import("../../desktop/src/renderer/index")
}

void boot().catch((error: unknown) => {
  console.error("[pigu-tauri] failed to bootstrap desktop renderer", error)
  const root = document.getElementById("root")
  if (root) {
    root.textContent = `Pigu Tauri bootstrap failed: ${error instanceof Error ? error.message : String(error)}`
  }
})
