import { Option, Schema } from "effect"
import type { Bridge, BridgeMessage } from "@opencode/plugin/gui/host"
import type {
  DesktopAudioDeviceList,
  DesktopAudioOutputInfo,
  DesktopAuth,
  DesktopBadge,
  DesktopCapture,
  DesktopCaptureSession,
  DesktopCaptureSource,
  DesktopCaptureStream,
  DesktopCaptureStreamOptions,
  DesktopDisplayInfo,
  DesktopMedia,
  DesktopMediaCapabilities,
  DesktopMediaSurfaceHandle,
  DesktopMediaSurfaceOptions,
  DesktopNetProxy,
  DesktopNetProxyDelayResult,
  DesktopNetProxyProfile,
  DesktopNetProxyResolved,
  DesktopNetProxyStatus,
  DesktopNetProxyTraffic,
  DesktopOAuthCallbackResult,
  DesktopOAuthLoopbackFlow,
  DesktopOAuthLoopbackOptions,
  DesktopOverlay,
  DesktopOverlayHandle,
  DesktopOverlayOptions,
  DesktopRecording,
  DesktopRecordingBundleInfo,
  DesktopRecordingFileRead,
  DesktopRecordingFinalized,
  DesktopRecordingRootDirInfo,
  DesktopRecordingSession,
  DesktopRecordingStartOptions,
  DesktopSecretBackend,
  DesktopSecrets,
  DesktopVideo,
  DesktopVideoAsrDownloadProgress,
  DesktopVideoAsrStatus,
  DesktopVideoCapabilities,
  DesktopVideoExportProgress,
  DesktopVideoProbeResult,
  DesktopVideoProjectSummary,
  DesktopVideoSilenceInterval,
  DesktopVideoTranscriptSegment,
  DesktopVideoTtsDownloadProgress,
  DesktopVideoTtsStatus,
  DesktopVideoWorkRecording,
  DesktopVideoDeviceList,
} from "@opencode/plugin/gui"

const CaptureSourceSchema = Schema.Struct({
  id: Schema.String,
  kind: Schema.Literals(["screen", "window"]),
  name: Schema.String,
  appName: Schema.optionalKey(Schema.String),
  displayId: Schema.optionalKey(Schema.String),
  screenIndex: Schema.optionalKey(Schema.Number),
  x: Schema.Number,
  y: Schema.Number,
  width: Schema.Number,
  height: Schema.Number,
  scaleFactor: Schema.Number,
  isPrimary: Schema.optionalKey(Schema.Boolean),
  thumbnailDataUrl: Schema.optionalKey(Schema.String),
})

const CaptureSourceListSchema = Schema.Array(CaptureSourceSchema)

const CaptureSessionSchema = Schema.Struct({
  sessionId: Schema.String,
  wsUrl: Schema.String,
  frameUrl: Schema.optionalKey(Schema.String),
  sourceId: Schema.String,
  width: Schema.Number,
  height: Schema.Number,
  fps: Schema.Number,
})

const DisplayInfoSchema = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  screenIndex: Schema.Number,
  x: Schema.Number,
  y: Schema.Number,
  width: Schema.Number,
  height: Schema.Number,
  scaleFactor: Schema.Number,
  isPrimary: Schema.Boolean,
})

const DisplayInfoListSchema = Schema.Array(DisplayInfoSchema)

const OpenOverlayResultSchema = Schema.Struct({
  id: Schema.String,
  displayId: Schema.String,
  screenIndex: Schema.Number,
  x: Schema.Number,
  y: Schema.Number,
  width: Schema.Number,
  height: Schema.Number,
  scaleFactor: Schema.Number,
})

const AudioDeviceSchema = Schema.Struct({
  id: Schema.String,
  label: Schema.String,
  isDefault: Schema.Boolean,
})

const AudioDeviceListSchema = Schema.Struct({
  inputs: Schema.Array(AudioDeviceSchema),
  outputs: Schema.Array(AudioDeviceSchema),
})

const VideoDeviceSchema = Schema.Struct({
  id: Schema.String,
  label: Schema.String,
  isDefault: Schema.Boolean,
})

const VideoDeviceListSchema = Schema.Struct({
  devices: Schema.Array(VideoDeviceSchema),
})

const AudioOutputInfoSchema = Schema.Struct({
  sampleRate: Schema.Number,
  channels: Schema.Number,
  deviceId: Schema.String,
})

const MediaCapabilitiesSchema = Schema.Struct({
  os: Schema.Literals(["macos", "windows", "linux"]),
  nativeGetUserMedia: Schema.Boolean,
  nativeGetDisplayMedia: Schema.Boolean,
  nativeMicBridge: Schema.Boolean,
  nativeScreenCapture: Schema.Boolean,
  nativeOverlay: Schema.Boolean,
  secureMediaSurface: Schema.Boolean,
})

const OpenSurfaceResultSchema = Schema.Struct({
  id: Schema.String,
  embedId: Schema.String,
  origin: Schema.String,
  wsUrl: Schema.optionalKey(Schema.NullOr(Schema.String)),
})

const DeliveredResultSchema = Schema.Struct({
  delivered: Schema.Boolean,
})

const BridgeEventIdSchema = Schema.Struct({
  id: Schema.String,
  payload: Schema.optionalKey(Schema.Unknown),
})

const OAuthLoopbackStartSchema = Schema.Struct({
  flowId: Schema.String,
  redirectUri: Schema.String,
  state: Schema.String,
  codeVerifier: Schema.String,
  codeChallenge: Schema.String,
  codeChallengeMethod: Schema.Literal("S256"),
})

const OAuthCallbackEventSchema = Schema.Struct({
  id: Schema.String,
  state: Schema.String,
  code: Schema.optionalKey(Schema.NullOr(Schema.String)),
  error: Schema.optionalKey(Schema.NullOr(Schema.String)),
  errorDescription: Schema.optionalKey(Schema.NullOr(Schema.String)),
  timedOut: Schema.optionalKey(Schema.Boolean),
})

const RecordingStartSchema = Schema.Struct({
  sessionId: Schema.String,
  bundleId: Schema.String,
  bundleDir: Schema.String,
  rootDir: Schema.String,
})

const RecordingAppendSchema = Schema.Struct({
  bytes: Schema.Number,
})

const RecordingWriteSchema = Schema.Struct({
  relativePath: Schema.String,
  bytes: Schema.Number,
})

const RecordingFinalizeSchema = Schema.Struct({
  bundleId: Schema.String,
  bundleDir: Schema.String,
  fileSizes: Schema.Record(Schema.String, Schema.Number),
})

const RecordingBundleInfoSchema = Schema.Struct({
  bundleId: Schema.String,
  bundleDir: Schema.String,
  manifest: Schema.Unknown,
  files: Schema.optionalKey(Schema.Array(Schema.String)),
})

const RecordingBundleListSchema = Schema.Array(RecordingBundleInfoSchema)

const RecordingReadFileSchema = Schema.Struct({
  exists: Schema.Boolean,
  content: Schema.NullOr(Schema.String),
  bytes: Schema.Number,
})

const RecordingOpenFileSchema = Schema.Struct({
  opened: Schema.Boolean,
})

const RecordingDeleteBundleSchema = Schema.Struct({
  deleted: Schema.Boolean,
})

const RecordingResolveRootDirSchema = Schema.Struct({
  rootDir: Schema.String,
  exists: Schema.Boolean,
})

const SecretBackendSchema = Schema.Literals(["keychain", "dpapi", "secret-service", "local-file"])
const SecretBackendResponseSchema = Schema.Struct({ backend: SecretBackendSchema })
const SecretGetSchema = Schema.Struct({ value: Schema.NullOr(Schema.String) })
const SecretSetSchema = Schema.Struct({ stored: Schema.Boolean, backend: SecretBackendSchema })
const SecretDeleteSchema = Schema.Struct({ deleted: Schema.Boolean })
const BadgeResultSchema = Schema.Struct({ total: Schema.Number })

const PluginInstallResultSchema = Schema.Struct({
  id: Schema.String,
  name: Schema.optionalKey(Schema.NullOr(Schema.String)),
  version: Schema.optionalKey(Schema.NullOr(Schema.String)),
  description: Schema.optionalKey(Schema.NullOr(Schema.String)),
  manifestUrl: Schema.optionalKey(Schema.NullOr(Schema.String)),
  sha256: Schema.String,
})

const PluginUninstallResultSchema = Schema.Struct({
  id: Schema.String,
  uninstalled: Schema.Boolean,
})

const PluginUpdateResultSchema = Schema.Struct({
  id: Schema.String,
  previousVersion: Schema.optionalKey(Schema.NullOr(Schema.String)),
  version: Schema.optionalKey(Schema.NullOr(Schema.String)),
  updated: Schema.Boolean,
})

const PluginCatalogEntrySchema = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  version: Schema.optionalKey(Schema.NullOr(Schema.String)),
  description: Schema.String,
  author: Schema.optionalKey(Schema.NullOr(Schema.String)),
  homepage: Schema.optionalKey(Schema.NullOr(Schema.String)),
  manifestUrl: Schema.String,
  sha256: Schema.optionalKey(Schema.NullOr(Schema.String)),
  installed: Schema.Boolean,
  installedVersion: Schema.optionalKey(Schema.NullOr(Schema.String)),
  updateAvailable: Schema.Boolean,
})

const PluginCatalogResponseSchema = Schema.Struct({
  catalogUrl: Schema.NullOr(Schema.String),
  plugins: Schema.Array(PluginCatalogEntrySchema),
})

const PluginCatalogUrlResponseSchema = Schema.Struct({
  catalogUrl: Schema.NullOr(Schema.String),
})

const PluginPickArchiveResponseSchema = Schema.Struct({
  path: Schema.NullOr(Schema.String),
})

const PluginDevSkillResponseSchema = Schema.Struct({
  id: Schema.String,
  filename: Schema.String,
  content: Schema.String,
})

const decodeSources = Schema.decodeUnknownOption(CaptureSourceListSchema)
const decodeSession = Schema.decodeUnknownOption(CaptureSessionSchema)
const decodeDisplay = Schema.decodeUnknownOption(DisplayInfoSchema)
const decodeDisplays = Schema.decodeUnknownOption(DisplayInfoListSchema)
const decodeOpenOverlay = Schema.decodeUnknownOption(OpenOverlayResultSchema)
const decodeCapabilities = Schema.decodeUnknownOption(MediaCapabilitiesSchema)
const decodeAudioDeviceList = Schema.decodeUnknownOption(AudioDeviceListSchema)
const decodeVideoDeviceList = Schema.decodeUnknownOption(VideoDeviceListSchema)
const decodeAudioOutputInfo = Schema.decodeUnknownOption(AudioOutputInfoSchema)
const decodeOpenSurface = Schema.decodeUnknownOption(OpenSurfaceResultSchema)
const decodeDelivered = Schema.decodeUnknownOption(DeliveredResultSchema)
const decodeBridgeEvent = Schema.decodeUnknownOption(BridgeEventIdSchema)
const decodeOAuthStart = Schema.decodeUnknownOption(OAuthLoopbackStartSchema)
const decodeOAuthCallback = Schema.decodeUnknownOption(OAuthCallbackEventSchema)
const decodeRecordingStart = Schema.decodeUnknownOption(RecordingStartSchema)
const decodeRecordingAppend = Schema.decodeUnknownOption(RecordingAppendSchema)
const decodeRecordingWrite = Schema.decodeUnknownOption(RecordingWriteSchema)
const decodeRecordingFinalize = Schema.decodeUnknownOption(RecordingFinalizeSchema)
const decodeRecordingBundles = Schema.decodeUnknownOption(RecordingBundleListSchema)
const decodeRecordingReadFile = Schema.decodeUnknownOption(RecordingReadFileSchema)
const decodeRecordingOpenFile = Schema.decodeUnknownOption(RecordingOpenFileSchema)
const decodeRecordingDeleteBundle = Schema.decodeUnknownOption(RecordingDeleteBundleSchema)
const decodeRecordingResolveRootDir = Schema.decodeUnknownOption(RecordingResolveRootDirSchema)
const decodeSecretBackend = Schema.decodeUnknownOption(SecretBackendResponseSchema)
const decodeSecretGet = Schema.decodeUnknownOption(SecretGetSchema)
const decodeSecretSet = Schema.decodeUnknownOption(SecretSetSchema)
const decodeSecretDelete = Schema.decodeUnknownOption(SecretDeleteSchema)
const decodeBadgeResult = Schema.decodeUnknownOption(BadgeResultSchema)
const decodePluginInstall = Schema.decodeUnknownOption(PluginInstallResultSchema)
const decodePluginUninstall = Schema.decodeUnknownOption(PluginUninstallResultSchema)
const decodePluginUpdate = Schema.decodeUnknownOption(PluginUpdateResultSchema)
const decodePluginCatalog = Schema.decodeUnknownOption(PluginCatalogResponseSchema)
const decodePluginCatalogUrl = Schema.decodeUnknownOption(PluginCatalogUrlResponseSchema)
const decodePluginPickArchive = Schema.decodeUnknownOption(PluginPickArchiveResponseSchema)
const decodePluginDevSkill = Schema.decodeUnknownOption(PluginDevSkillResponseSchema)

export type DesktopPluginInstallResult = typeof PluginInstallResultSchema.Type
export type DesktopPluginUpdateResult = typeof PluginUpdateResultSchema.Type
export type DesktopPluginCatalogEntry = typeof PluginCatalogEntrySchema.Type
export type DesktopPluginCatalogResponse = typeof PluginCatalogResponseSchema.Type

export type RegisterCleanup = (fn: () => void) => () => void

export type DesktopNativeCapabilities = {
  readonly capture?: DesktopCapture
  readonly overlay?: DesktopOverlay
  readonly media?: DesktopMedia
  readonly auth?: DesktopAuth
  readonly recording?: DesktopRecording
  readonly secrets?: DesktopSecrets
  readonly badge?: DesktopBadge
  readonly netProxy?: DesktopNetProxy
  readonly video?: DesktopVideo
}

type BridgePayloadListener = (payload: unknown) => void

type CanvasCaptureHandle = {
  readonly stream: MediaStream
  readonly stop: () => Promise<void>
}

/**
 * Creates the generic desktop native capability adapters (`capture`, `overlay`, `media`) backed by
 * Tauri's `desktop.capture`, `desktop.overlay`, and `desktop.media` plugin IPC endpoints.
 * Automatically tracks resources opened by a plugin so unloading the plugin releases them cleanly.
 */
export function createDesktopNativeCapabilities(
  bridge: Bridge | undefined,
  register: RegisterCleanup,
  pluginId = "default",
): DesktopNativeCapabilities {
  if (!bridge) return {}

  const secretNamespace = `plugin:${pluginId}`
  let badgeTouched = false
  let audioOutputActive = false

  const activeCaptureStops = new Set<() => Promise<void>>()
  const activeOverlayIds = new Set<string>()
  const activeSurfaceIds = new Set<string>()
  const activeRecordingIds = new Set<string>()
  const activeOAuthFlows = new Map<string, (result: DesktopOAuthCallbackResult) => void>()

  const overlayMessageListeners = new Map<string, Set<BridgePayloadListener>>()
  const overlayCloseListeners = new Map<string, Set<() => void>>()
  const surfaceMessageListeners = new Map<string, Set<BridgePayloadListener>>()
  const netProxyListeners = new Set<(status: DesktopNetProxyStatus) => void>()
  const netProxyTrafficListeners = new Set<(sample: DesktopNetProxyTraffic) => void>()
  const videoExportListeners = new Set<(event: DesktopVideoExportProgress) => void>()
  const videoAsrDownloadListeners = new Set<(event: DesktopVideoAsrDownloadProgress) => void>()
  const videoTtsDownloadListeners = new Set<(event: DesktopVideoTtsDownloadProgress) => void>()

  let unsubscribeBridge: (() => void) | undefined

  const ensureSubscribed = () => {
    if (unsubscribeBridge) return
    unsubscribeBridge = bridge.on((message: BridgeMessage) => {
      if (message.type !== "event") return

      if (message.ipc === "desktop.auth" && message.name === "callback") {
        const parsed = Option.getOrUndefined(decodeOAuthCallback(message.data))
        if (!parsed) return
        const resolve = activeOAuthFlows.get(parsed.id)
        if (!resolve) return
        activeOAuthFlows.delete(parsed.id)
        resolve({
          state: parsed.state,
          code: parsed.code ?? undefined,
          error: parsed.error ?? undefined,
          errorDescription: parsed.errorDescription ?? undefined,
          timedOut: parsed.timedOut ?? false,
        })
        return
      }

      if (message.ipc === "desktop.netProxy" && message.name === "changed") {
        const status = message.data as DesktopNetProxyStatus
        netProxyListeners.forEach((fn) => fn(status))
        return
      }

      if (message.ipc === "desktop.netProxy" && message.name === "traffic") {
        const sample = message.data as DesktopNetProxyTraffic
        netProxyTrafficListeners.forEach((fn) => fn(sample))
        return
      }

      if (message.ipc === "desktop.video" && message.name === "progress") {
        const progress = message.data as DesktopVideoExportProgress
        videoExportListeners.forEach((fn) => fn(progress))
        return
      }

      if (message.ipc === "desktop.video" && message.name === "asrDownload") {
        const download = message.data as DesktopVideoAsrDownloadProgress
        videoAsrDownloadListeners.forEach((fn) => fn(download))
        return
      }

      if (message.ipc === "desktop.video" && message.name === "ttsDownload") {
        const download = message.data as DesktopVideoTtsDownloadProgress
        videoTtsDownloadListeners.forEach((fn) => fn(download))
        return
      }

      const parsed = Option.getOrUndefined(decodeBridgeEvent(message.data))
      if (!parsed) return

      if (message.ipc === "desktop.overlay") {
        if (message.name === "message") {
          overlayMessageListeners.get(parsed.id)?.forEach((fn) => fn(parsed.payload))
          return
        }
        if (message.name === "closed") {
          activeOverlayIds.delete(parsed.id)
          overlayCloseListeners.get(parsed.id)?.forEach((fn) => fn())
          overlayMessageListeners.delete(parsed.id)
          overlayCloseListeners.delete(parsed.id)
        }
        return
      }

      if (message.ipc === "desktop.media" && message.name === "message") {
        surfaceMessageListeners.get(parsed.id)?.forEach((fn) => fn(parsed.payload))
      }
    })
  }

  register(() => {
    unsubscribeBridge?.()
    unsubscribeBridge = undefined
    overlayMessageListeners.clear()
    overlayCloseListeners.clear()
    surfaceMessageListeners.clear()
    netProxyListeners.clear()
    netProxyTrafficListeners.clear()
    videoExportListeners.clear()
    videoAsrDownloadListeners.clear()
    videoTtsDownloadListeners.clear()

    activeCaptureStops.forEach((stop) => void stop().catch(() => undefined))
    activeCaptureStops.clear()

    activeOverlayIds.forEach((id) => {
      void bridge.call({ ipc: "desktop.overlay", method: "close", input: { id } }).catch(() => undefined)
    })
    activeOverlayIds.clear()

    activeSurfaceIds.forEach((id) => {
      void bridge.call({ ipc: "desktop.media", method: "close", input: { id } }).catch(() => undefined)
    })
    activeSurfaceIds.clear()

    activeOAuthFlows.forEach((resolve, flowId) => {
      resolve({ state: flowId, error: "cancelled", errorDescription: "Plugin unloaded" })
      void bridge.call({ ipc: "desktop.auth", method: "cancelLoopback", input: { flowId } }).catch(() => undefined)
    })
    activeOAuthFlows.clear()

    activeRecordingIds.forEach((sessionId) => {
      void bridge
        .call({ ipc: "desktop.recording", method: "finalizeSession", input: { sessionId } })
        .catch(() => undefined)
    })
    activeRecordingIds.clear()

    if (audioOutputActive) {
      audioOutputActive = false
      void bridge
        .call({ ipc: "desktop.media", method: "stopAudioOutput", input: {} })
        .catch(() => undefined)
    }

    if (badgeTouched) {
      badgeTouched = false
      void bridge
        .call({ ipc: "desktop.badge", method: "clear", input: { source: pluginId } })
        .catch(() => undefined)
    }
  })

  const capture: DesktopCapture = {
    async listSources(options) {
      const raw = await bridge.call({
        ipc: "desktop.capture",
        method: "listSources",
        input: options ?? {},
      })
      return Option.getOrElse(decodeSources(raw), (): readonly DesktopCaptureSource[] => [])
    },

    async startSession(options) {
      const raw = await bridge.call({
        ipc: "desktop.capture",
        method: "startSession",
        input: options,
      })
      const session = Option.getOrUndefined(decodeSession(raw))
      if (!session) throw new Error("Invalid capture session response from desktop host")
      return session
    },

    async stopSession(sessionId) {
      await bridge.call({
        ipc: "desktop.capture",
        method: "stopSession",
        input: { sessionId },
      })
    },

    async startStream(options: DesktopCaptureStreamOptions): Promise<DesktopCaptureStream> {
      const session = await capture.startSession(options)
      const created = createCanvasCaptureStream(session, () => capture.stopSession(session.sessionId))
      const trackedStop = async () => {
        activeCaptureStops.delete(trackedStop)
        await created.stop()
      }
      activeCaptureStops.add(trackedStop)
      return {
        session,
        stream: created.stream,
        stop: trackedStop,
      }
    },
  }

  const overlay: DesktopOverlay = {
    async listDisplays() {
      const raw = await bridge.call({
        ipc: "desktop.overlay",
        method: "listDisplays",
        input: {},
      })
      return Option.getOrElse(decodeDisplays(raw), (): readonly DesktopDisplayInfo[] => [])
    },

    async open(options: DesktopOverlayOptions): Promise<DesktopOverlayHandle> {
      ensureSubscribed()
      const raw = await bridge.call({
        ipc: "desktop.overlay",
        method: "open",
        input: options,
      })
      const opened = Option.getOrUndefined(decodeOpenOverlay(raw))
      if (!opened) throw new Error("Invalid overlay open response from desktop host")

      activeOverlayIds.add(opened.id)

      return {
        id: opened.id,
        displayId: opened.displayId,
        screenIndex: opened.screenIndex,
        x: opened.x,
        y: opened.y,
        width: opened.width,
        height: opened.height,
        scaleFactor: opened.scaleFactor,

        async setIgnoreMouse(ignore) {
          await bridge.call({
            ipc: "desktop.overlay",
            method: "setIgnoreMouse",
            input: { id: opened.id, ignore },
          })
        },

        async setInteractiveRects(rects) {
          await bridge.call({
            ipc: "desktop.overlay",
            method: "setInteractiveRects",
            input: { id: opened.id, rects },
          })
        },

        async setDisplay(target) {
          const moved = await bridge.call({
            ipc: "desktop.overlay",
            method: "setDisplay",
            input: { id: opened.id, ...target },
          })
          const info = Option.getOrUndefined(decodeDisplay(moved))
          if (!info) throw new Error("Invalid overlay display response from desktop host")
          return info
        },

        async send(payload) {
          const res = await bridge.call({
            ipc: "desktop.overlay",
            method: "send",
            input: { id: opened.id, payload },
          })
          return Option.getOrUndefined(decodeDelivered(res))?.delivered ?? false
        },

        onMessage(listener) {
          ensureSubscribed()
          const set = overlayMessageListeners.get(opened.id) ?? new Set()
          set.add(listener)
          overlayMessageListeners.set(opened.id, set)
          return () => {
            set.delete(listener)
            if (set.size === 0) overlayMessageListeners.delete(opened.id)
          }
        },

        onClose(listener) {
          ensureSubscribed()
          const set = overlayCloseListeners.get(opened.id) ?? new Set()
          set.add(listener)
          overlayCloseListeners.set(opened.id, set)
          return () => {
            set.delete(listener)
            if (set.size === 0) overlayCloseListeners.delete(opened.id)
          }
        },

        async close() {
          activeOverlayIds.delete(opened.id)
          overlayMessageListeners.delete(opened.id)
          overlayCloseListeners.delete(opened.id)
          await bridge.call({
            ipc: "desktop.overlay",
            method: "close",
            input: { id: opened.id },
          })
        },
      }
    },
  }

  const media: DesktopMedia = {
    async capabilities(): Promise<DesktopMediaCapabilities> {
      const raw = await bridge.call({
        ipc: "desktop.media",
        method: "capabilities",
        input: {},
      })
      const parsed = Option.getOrUndefined(decodeCapabilities(raw))
      if (!parsed) throw new Error("Invalid media capabilities response from desktop host")
      return parsed
    },

    async listAudioDevices(): Promise<DesktopAudioDeviceList> {
      const raw = await bridge.call({
        ipc: "desktop.media",
        method: "listAudioDevices",
        input: {},
      })
      return Option.getOrElse(decodeAudioDeviceList(raw), (): DesktopAudioDeviceList => ({
        inputs: [],
        outputs: [],
      }))
    },

    async listVideoDevices(): Promise<DesktopVideoDeviceList> {
      const raw = await bridge.call({
        ipc: "desktop.media",
        method: "listVideoDevices",
        input: {},
      })
      return Option.getOrElse(decodeVideoDeviceList(raw), (): DesktopVideoDeviceList => ({
        devices: [],
      }))
    },

    async startAudioOutput(options?: { readonly deviceId?: string }): Promise<DesktopAudioOutputInfo> {
      const raw = await bridge.call({
        ipc: "desktop.media",
        method: "startAudioOutput",
        input: options ?? {},
      })
      const parsed = Option.getOrUndefined(decodeAudioOutputInfo(raw))
      if (!parsed) throw new Error("Invalid startAudioOutput response from desktop host")
      audioOutputActive = true
      return parsed
    },

    async pushAudioOutput(pcm16Base64: string): Promise<void> {
      if (!audioOutputActive) return
      await bridge.call({
        ipc: "desktop.media",
        method: "pushAudioOutput",
        input: { pcm16Base64 },
      })
    },

    async stopAudioOutput(): Promise<void> {
      audioOutputActive = false
      await bridge.call({
        ipc: "desktop.media",
        method: "stopAudioOutput",
        input: {},
      })
    },

    async openSurface(options: DesktopMediaSurfaceOptions): Promise<DesktopMediaSurfaceHandle> {
      ensureSubscribed()
      const raw = await bridge.call({
        ipc: "desktop.media",
        method: "openSurface",
        input: options,
      })
      const opened = Option.getOrUndefined(decodeOpenSurface(raw))
      if (!opened) throw new Error("Invalid openSurface response from desktop host")

      activeSurfaceIds.add(opened.id)

      return {
        id: opened.id,
        embedId: opened.embedId,
        origin: opened.origin,
        wsUrl: opened.wsUrl ?? undefined,

        async setLayout(layout) {
          await bridge.call({
            ipc: "desktop.media",
            method: "setLayout",
            input: { id: opened.id, layout },
          })
        },

        async setShown(shown) {
          await bridge.call({
            ipc: "desktop.media",
            method: "setShown",
            input: { id: opened.id, shown },
          })
        },

        async send(payload) {
          const res = await bridge.call({
            ipc: "desktop.media",
            method: "send",
            input: { id: opened.id, payload },
          })
          return Option.getOrUndefined(decodeDelivered(res))?.delivered ?? false
        },

        onMessage(listener) {
          ensureSubscribed()
          const set = surfaceMessageListeners.get(opened.id) ?? new Set()
          set.add(listener)
          surfaceMessageListeners.set(opened.id, set)
          return () => {
            set.delete(listener)
            if (set.size === 0) surfaceMessageListeners.delete(opened.id)
          }
        },

        async close() {
          activeSurfaceIds.delete(opened.id)
          surfaceMessageListeners.delete(opened.id)
          await bridge.call({
            ipc: "desktop.media",
            method: "close",
            input: { id: opened.id },
          })
        },
      }
    },
  }

  const auth: DesktopAuth = {
    async startOAuthLoopback(options?: DesktopOAuthLoopbackOptions): Promise<DesktopOAuthLoopbackFlow> {
      ensureSubscribed()
      const raw = await bridge.call({
        ipc: "desktop.auth",
        method: "startLoopback",
        input: options ?? {},
      })
      const started = Option.getOrUndefined(decodeOAuthStart(raw))
      if (!started) throw new Error("Invalid desktop.auth startLoopback response from desktop host")

      let settled = false
      let resolveCallback: ((result: DesktopOAuthCallbackResult) => void) | undefined
      const callbackPromise = new Promise<DesktopOAuthCallbackResult>((resolve) => {
        resolveCallback = (result) => {
          if (settled) return
          settled = true
          activeOAuthFlows.delete(started.flowId)
          resolve(result)
        }
      })
      if (resolveCallback) {
        activeOAuthFlows.set(started.flowId, resolveCallback)
      }

      return {
        flowId: started.flowId,
        redirectUri: started.redirectUri,
        state: started.state,
        codeVerifier: started.codeVerifier,
        codeChallenge: started.codeChallenge,
        codeChallengeMethod: started.codeChallengeMethod,

        waitForCallback() {
          return callbackPromise
        },

        async cancel() {
          const resolve = activeOAuthFlows.get(started.flowId)
          activeOAuthFlows.delete(started.flowId)
          resolve?.({ state: started.state, error: "cancelled", errorDescription: "Authorization cancelled" })
          await bridge
            .call({
              ipc: "desktop.auth",
              method: "cancelLoopback",
              input: { flowId: started.flowId },
            })
            .catch(() => undefined)
        },
      }
    },
  }

  const recording: DesktopRecording = {
    async startSession(options: DesktopRecordingStartOptions): Promise<DesktopRecordingSession> {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "startSession",
        input: options,
      })
      const started = Option.getOrUndefined(decodeRecordingStart(raw))
      if (!started) throw new Error("Invalid desktop.recording startSession response from desktop host")

      activeRecordingIds.add(started.sessionId)

      return {
        sessionId: started.sessionId,
        bundleId: started.bundleId,
        bundleDir: started.bundleDir,
        rootDir: started.rootDir,

        async appendChunk(file, dataBase64) {
          const res = await bridge.call({
            ipc: "desktop.recording",
            method: "appendChunk",
            input: { sessionId: started.sessionId, file, dataBase64 },
          })
          return Option.getOrUndefined(decodeRecordingAppend(res))?.bytes ?? 0
        },

        async writeFile(relativePath, content) {
          const res = await bridge.call({
            ipc: "desktop.recording",
            method: "writeFile",
            input: {
              sessionId: started.sessionId,
              relativePath,
              dataBase64: content.dataBase64,
              text: content.text,
            },
          })
          const parsed = Option.getOrUndefined(decodeRecordingWrite(res))
          if (!parsed) throw new Error("Invalid desktop.recording writeFile response from desktop host")
          return parsed
        },

        async finalize(textFiles): Promise<DesktopRecordingFinalized> {
          activeRecordingIds.delete(started.sessionId)
          const res = await bridge.call({
            ipc: "desktop.recording",
            method: "finalizeSession",
            input: { sessionId: started.sessionId, textFiles },
          })
          const parsed = Option.getOrUndefined(decodeRecordingFinalize(res))
          if (!parsed) throw new Error("Invalid desktop.recording finalizeSession response from desktop host")
          return parsed
        },
      }
    },

    async listBundles(options) {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "listBundles",
        input: options ?? {},
      })
      return Option.getOrElse(decodeRecordingBundles(raw), (): readonly DesktopRecordingBundleInfo[] => [])
    },

    async readBundleFile(options): Promise<DesktopRecordingFileRead> {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "readBundleFile",
        input: options,
      })
      return Option.getOrElse(decodeRecordingReadFile(raw), (): DesktopRecordingFileRead => ({
        exists: false,
        content: null,
        bytes: 0,
      }))
    },

    async writeBundleFile(options) {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "writeBundleFile",
        input: options,
      })
      const parsed = Option.getOrUndefined(decodeRecordingWrite(raw))
      if (!parsed) throw new Error("Invalid desktop.recording writeBundleFile response from desktop host")
      return parsed
    },

    async resolveRootDir(options): Promise<DesktopRecordingRootDirInfo> {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "resolveRootDir",
        input: options ?? {},
      })
      const parsed = Option.getOrUndefined(decodeRecordingResolveRootDir(raw))
      if (!parsed) throw new Error("Invalid desktop.recording resolveRootDir response from desktop host")
      return parsed
    },

    async openBundleFile(options): Promise<boolean> {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "openBundleFile",
        input: options,
      })
      return Option.getOrUndefined(decodeRecordingOpenFile(raw))?.opened ?? false
    },

    async deleteBundle(options): Promise<boolean> {
      const raw = await bridge.call({
        ipc: "desktop.recording",
        method: "deleteBundle",
        input: options,
      })
      return Option.getOrUndefined(decodeRecordingDeleteBundle(raw))?.deleted ?? false
    },
  }

  const secrets: DesktopSecrets = {
    async backend(): Promise<DesktopSecretBackend> {
      const raw = await bridge.call({ ipc: "desktop.secrets", method: "backend", input: {} })
      return Option.getOrUndefined(decodeSecretBackend(raw))?.backend ?? "local-file"
    },

    async get(key) {
      const raw = await bridge.call({
        ipc: "desktop.secrets",
        method: "get",
        input: { namespace: secretNamespace, key },
      })
      return Option.getOrUndefined(decodeSecretGet(raw))?.value ?? null
    },

    async set(key, value): Promise<DesktopSecretBackend> {
      const raw = await bridge.call({
        ipc: "desktop.secrets",
        method: "set",
        input: { namespace: secretNamespace, key, value },
      })
      const parsed = Option.getOrUndefined(decodeSecretSet(raw))
      if (!parsed?.stored) throw new Error("Failed persisting secret in desktop OS store")
      return parsed.backend
    },

    async delete(key) {
      const raw = await bridge.call({
        ipc: "desktop.secrets",
        method: "delete",
        input: { namespace: secretNamespace, key },
      })
      return Option.getOrUndefined(decodeSecretDelete(raw))?.deleted ?? false
    },
  }

  const badge: DesktopBadge = {
    async setCount(count) {
      badgeTouched = true
      const normalized = count === null || !Number.isFinite(count) || count <= 0 ? 0 : Math.trunc(count)
      const raw = await bridge.call({
        ipc: "desktop.badge",
        method: "set",
        input: { source: pluginId, count: normalized },
      })
      return Option.getOrUndefined(decodeBadgeResult(raw))?.total ?? 0
    },

    async getCount() {
      const raw = await bridge.call({ ipc: "desktop.badge", method: "get", input: {} })
      return Option.getOrUndefined(decodeBadgeResult(raw))?.total ?? 0
    },

    async clear() {
      badgeTouched = false
      const raw = await bridge.call({
        ipc: "desktop.badge",
        method: "clear",
        input: { source: pluginId },
      })
      return Option.getOrUndefined(decodeBadgeResult(raw))?.total ?? 0
    },
  }

  const netProxy: DesktopNetProxy = {
    async getStatus() {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "getStatus",
        input: {},
      })) as DesktopNetProxyStatus
    },

    async installCore(options) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "installCore",
        input: options ?? {},
      })) as DesktopNetProxyStatus
    },

    async fetchSubscription(input) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "fetchSubscription",
        input,
      })) as { readonly profile: DesktopNetProxyProfile; readonly status: DesktopNetProxyStatus }
    },

    async importYaml(input) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "importYaml",
        input,
      })) as { readonly profile: DesktopNetProxyProfile; readonly status: DesktopNetProxyStatus }
    },

    async deleteSubscription(id) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "deleteSubscription",
        input: { id },
      })) as DesktopNetProxyStatus
    },

    async start(profileId) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "start",
        input: profileId ? { profileId } : {},
      })) as DesktopNetProxyStatus
    },

    async stop() {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "stop",
        input: {},
      })) as DesktopNetProxyStatus
    },

    async setRouting(patch) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "setRouting",
        input: patch,
      })) as DesktopNetProxyStatus
    },

    async listProxies() {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "listProxies",
        input: {},
      })) as Record<string, unknown>
    },

    async selectProxy(group, name) {
      await bridge.call({
        ipc: "desktop.netProxy",
        method: "selectProxy",
        input: { group, name },
      })
    },

    async testDelay(name, options) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "testDelay",
        input: { name, url: options?.url, timeoutMs: options?.timeoutMs },
      })) as DesktopNetProxyDelayResult
    },

    async resolve(options) {
      return (await bridge.call({
        ipc: "desktop.netProxy",
        method: "resolve",
        input: {
          pluginId: options.pluginId ?? pluginId,
          origin: options.origin,
          turnTarget: options.turnTarget,
        },
      })) as DesktopNetProxyResolved
    },

    onChange(listener) {
      ensureSubscribed()
      netProxyListeners.add(listener)
      return () => {
        netProxyListeners.delete(listener)
      }
    },

    onTraffic(listener) {
      ensureSubscribed()
      netProxyTrafficListeners.add(listener)
      return () => {
        netProxyTrafficListeners.delete(listener)
      }
    },
  }

  const video: DesktopVideo = {
    async capabilities() {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "capabilities",
        input: {},
      })) as DesktopVideoCapabilities
    },

    async probe(path) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "probe",
        input: { path },
      })) as DesktopVideoProbeResult
    },

    async thumbnails(path, options) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "thumbnails",
        input: {
          path,
          count: options?.count,
          height: options?.height,
          durationSec: options?.durationSec,
        },
      })) as { readonly thumbnails?: readonly string[] } | null
      return res?.thumbnails ?? []
    },

    async waveform(path, options) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "waveform",
        input: { path, buckets: options?.buckets },
      })) as { readonly peaks?: readonly number[] } | null
      return res?.peaks ?? []
    },

    async detectSilences(path, options) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "detectSilences",
        input: {
          path,
          noiseDb: options?.noiseDb,
          minDurationSec: options?.minDurationSec,
        },
      })) as { readonly silences?: readonly DesktopVideoSilenceInterval[] } | null
      return res?.silences ?? []
    },

    async export(plan) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "export",
        input: plan,
      })) as { readonly jobId: string; readonly outputPath: string; readonly hwEncoder: string | null }
    },

    async cancelExport(jobId) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "cancelExport",
        input: { jobId },
      })) as { readonly cancelled?: boolean } | null
      return Boolean(res?.cancelled)
    },

    async pickSavePath(options) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "pickSavePath",
        input: options ?? {},
      })) as { readonly path?: string | null } | null
      return res?.path ?? null
    },

    async saveProject(id, data) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "saveProject",
        input: { id, data },
      })) as { readonly id: string; readonly path: string; readonly savedAt: number }
    },

    async loadProject(id) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "loadProject",
        input: { id },
      })) as { readonly id: string; readonly path: string; readonly data: unknown }
    },

    async listProjects() {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "listProjects",
        input: {},
      })) as { readonly projects?: readonly DesktopVideoProjectSummary[] } | null
      return res?.projects ?? []
    },

    async deleteProject(id) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "deleteProject",
        input: { id },
      })) as { readonly deleted?: boolean } | null
      return Boolean(res?.deleted)
    },

    async listWorkRecordings() {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "listWorkRecordings",
        input: {},
      })) as { readonly recordings?: readonly DesktopVideoWorkRecording[] } | null
      return res?.recordings ?? []
    },

    onExportProgress(listener) {
      ensureSubscribed()
      videoExportListeners.add(listener)
      return () => {
        videoExportListeners.delete(listener)
      }
    },

    async asrStatus() {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "asrStatus",
        input: {},
      })) as DesktopVideoAsrStatus
    },

    async setAsrConfig(patch) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "setAsrConfig",
        input: patch,
      })) as DesktopVideoAsrStatus
    },

    async downloadAsrModel(modelId) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "downloadAsrModel",
        input: { modelId },
      })) as { readonly started: boolean; readonly modelId: string; readonly modelsDir: string }
    },

    async cancelAsrDownload(modelId) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "cancelAsrDownload",
        input: { modelId },
      })) as { readonly cancelled?: boolean } | null
      return Boolean(res?.cancelled)
    },

    async deleteAsrModel(modelId) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "deleteAsrModel",
        input: { modelId },
      })) as DesktopVideoAsrStatus
    },

    async transcribe(req) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "transcribe",
        input: req,
      })) as { readonly segments?: readonly DesktopVideoTranscriptSegment[] } | null
      return res?.segments ?? []
    },

    onAsrDownload(listener) {
      ensureSubscribed()
      videoAsrDownloadListeners.add(listener)
      return () => {
        videoAsrDownloadListeners.delete(listener)
      }
    },

    async ttsStatus() {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "ttsStatus",
        input: {},
      })) as DesktopVideoTtsStatus
    },

    async setTtsConfig(patch) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "setTtsConfig",
        input: patch,
      })) as DesktopVideoTtsStatus
    },

    async downloadTtsModel(modelId) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "downloadTtsModel",
        input: { modelId },
      })) as { readonly started: boolean; readonly modelId: string; readonly modelsDir: string }
    },

    async cancelTtsDownload(modelId) {
      const res = (await bridge.call({
        ipc: "desktop.video",
        method: "cancelTtsDownload",
        input: { modelId },
      })) as { readonly cancelled?: boolean } | null
      return Boolean(res?.cancelled)
    },

    async deleteTtsModel(modelId) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "deleteTtsModel",
        input: { modelId },
      })) as DesktopVideoTtsStatus
    },

    async synthesizeSpeech(req) {
      return (await bridge.call({
        ipc: "desktop.video",
        method: "synthesizeSpeech",
        input: req,
      })) as DesktopVideoProbeResult
    },

    onTtsDownload(listener) {
      ensureSubscribed()
      videoTtsDownloadListeners.add(listener)
      return () => {
        videoTtsDownloadListeners.delete(listener)
      }
    },
  }

  return { capture, overlay, media, auth, recording, secrets, badge, netProxy, video }
}

/**
 * Typed Settings-side adapter for installing, updating, uninstalling, and browsing external desktop
 * GUI plugins backed by Tauri's `"desktop.plugins"` IPC.
 */
export function createDesktopPluginInstaller(bridge: Bridge | undefined) {
  if (!bridge) return undefined

  return {
    async installFromUrl(manifestUrl: string, sha256?: string): Promise<DesktopPluginInstallResult> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "install",
        input: { manifestUrl, sha256 },
      })
      const parsed = Option.getOrUndefined(decodePluginInstall(raw))
      if (!parsed) throw new Error("Invalid desktop.plugins install response from host")
      return parsed
    },

    async installFromDir(localDir: string): Promise<DesktopPluginInstallResult> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "install",
        input: { localDir },
      })
      const parsed = Option.getOrUndefined(decodePluginInstall(raw))
      if (!parsed) throw new Error("Invalid desktop.plugins install response from host")
      return parsed
    },

    async installFromPath(localPath: string): Promise<DesktopPluginInstallResult> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "install",
        input: { localPath },
      })
      const parsed = Option.getOrUndefined(decodePluginInstall(raw))
      if (!parsed) throw new Error("Invalid desktop.plugins install response from host")
      return parsed
    },

    async pickArchive(title?: string): Promise<string | null> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "pickArchive",
        input: title ? { title } : {},
      })
      return Option.getOrUndefined(decodePluginPickArchive(raw))?.path ?? null
    },

    async getDevSkill(): Promise<{ id: string; filename: string; content: string } | null> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "getDevSkill",
        input: {},
      })
      return Option.getOrUndefined(decodePluginDevSkill(raw)) ?? null
    },

    async uninstall(id: string): Promise<boolean> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "uninstall",
        input: { id },
      })
      return Option.getOrUndefined(decodePluginUninstall(raw))?.uninstalled ?? false
    },

    async update(id: string): Promise<DesktopPluginUpdateResult> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "update",
        input: { id },
      })
      const parsed = Option.getOrUndefined(decodePluginUpdate(raw))
      if (!parsed) throw new Error("Invalid desktop.plugins update response from host")
      return parsed
    },

    async getCatalogUrl(): Promise<string | null> {
      const raw = await bridge.call({ ipc: "desktop.plugins", method: "getCatalogUrl", input: {} })
      return Option.getOrUndefined(decodePluginCatalogUrl(raw))?.catalogUrl ?? null
    },

    async setCatalogUrl(catalogUrl: string): Promise<string | null> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "setCatalogUrl",
        input: { catalogUrl },
      })
      return Option.getOrUndefined(decodePluginCatalogUrl(raw))?.catalogUrl ?? null
    },

    async fetchCatalog(catalogUrl?: string): Promise<DesktopPluginCatalogResponse> {
      const raw = await bridge.call({
        ipc: "desktop.plugins",
        method: "catalog",
        input: catalogUrl ? { catalogUrl } : {},
      })
      const parsed = Option.getOrUndefined(decodePluginCatalog(raw))
      if (!parsed) throw new Error("Invalid desktop.plugins catalog response from host")
      return parsed
    },
  }
}

/**
 * Bridges a native Rust capture stream onto a DOM-mounted canvas and returns a standard
 * WebRTC-compatible `MediaStream` via `canvas.captureStream(fps)`.
 *
 * Uses authenticated loopback HTTP long-polling (`frameUrl`, keep-alive) when available because
 * macOS WKWebView blocks `ws://127.0.0.1` WebSockets from the `tauri://localhost` custom scheme,
 * and falls back to `wsUrl` on older hosts.
 */
function createCanvasCaptureStream(
  session: DesktopCaptureSession,
  stopRemote: () => Promise<void>,
): CanvasCaptureHandle {
  const canvas = document.createElement("canvas")
  canvas.width = Math.max(2, session.width & ~1)
  canvas.height = Math.max(2, session.height & ~1)
  // Keep a 1x1 canvas inside the active viewport so macOS CoreAnimation / Metal never culls it
  // and `canvas.captureStream(fps)` continuously emits painted frames.
  canvas.style.position = "fixed"
  canvas.style.left = "0"
  canvas.style.top = "0"
  canvas.style.width = "1px"
  canvas.style.height = "1px"
  canvas.style.opacity = "0.01"
  canvas.style.pointerEvents = "none"
  canvas.style.zIndex = "0"
  canvas.setAttribute("aria-hidden", "true")
  document.body?.appendChild(canvas)

  const ctx = canvas.getContext("2d")
  if (ctx) {
    ctx.fillStyle = "#000000"
    ctx.fillRect(0, 0, canvas.width, canvas.height)
  }

  const stream = canvas.captureStream(session.fps)
  const videoTrack = stream.getVideoTracks()[0]
  const requestFrame = () => {
    const trackWithRequest = videoTrack as (MediaStreamTrack & { requestFrame?: () => void }) | undefined
    trackWithRequest?.requestFrame?.()
  }

  let stopped = false
  let decoding = false
  let objectUrlBroken = false
  let latestBlob: Blob | undefined
  let lastDrawAt = 0
  let ws: WebSocket | undefined
  const abortController = new AbortController()

  const blobToDataUrl = (blob: Blob) =>
    new Promise<string | undefined>((resolve) => {
      const reader = new FileReader()
      reader.onload = () => resolve(typeof reader.result === "string" ? reader.result : undefined)
      reader.onerror = () => resolve(undefined)
      reader.readAsDataURL(blob)
    })

  const paintImageSource = (src: string) =>
    new Promise<boolean>((resolve) => {
      const img = new Image()
      img.onload = () => {
        if (!stopped && ctx && img.naturalWidth > 0 && img.naturalHeight > 0) {
          ctx.drawImage(img, 0, 0, canvas.width, canvas.height)
          lastDrawAt = Date.now()
          requestFrame()
          resolve(true)
          return
        }
        resolve(false)
      }
      img.onerror = () => resolve(false)
      img.src = src
    })

  // Materialize JPEG bytes in WebContent heap and decode with HTMLImageElement instead of
  // `createImageBitmap(blob)`, which silently produces blank black frames in macOS WKWebView.
  const decodeAndDraw = async (blob: Blob): Promise<void> => {
    if (!objectUrlBroken) {
      const url = URL.createObjectURL(blob)
      const ok = await paintImageSource(url)
      URL.revokeObjectURL(url)
      if (ok || stopped) return
      objectUrlBroken = true
    }
    const dataUrl = await blobToDataUrl(blob)
    if (!dataUrl || stopped) return
    await paintImageSource(dataUrl)
  }

  const renderNext = () => {
    if (stopped || decoding || !latestBlob || !ctx) return
    const next = latestBlob
    latestBlob = undefined
    decoding = true

    void decodeAndDraw(next).finally(() => {
      decoding = false
      if (latestBlob && !stopped) renderNext()
    })
  }

  const runHttpFrameLoop = async (baseFrameUrl: string) => {
    let lastSeq = 0
    while (!stopped) {
      const sep = baseFrameUrl.includes("?") ? "&" : "?"
      const url = `${baseFrameUrl}${sep}after=${lastSeq}`
      const res = await fetch(url, {
        cache: "no-store",
        signal: abortController.signal,
      }).catch(() => undefined)
      if (stopped) return
      if (!res) {
        await new Promise((resolve) => setTimeout(resolve, 150))
        continue
      }
      if (res.status === 404 || res.status === 410) return
      if (res.status === 204) continue
      if (!res.ok) {
        await new Promise((resolve) => setTimeout(resolve, 150))
        continue
      }
      const seqHeader = Number(res.headers.get("x-frame-seq") ?? "0")
      if (Number.isFinite(seqHeader) && seqHeader > lastSeq) {
        lastSeq = seqHeader
      }
      const bytes = await res.arrayBuffer().catch(() => undefined)
      if (!bytes || bytes.byteLength === 0 || stopped) continue
      await decodeAndDraw(new Blob([bytes], { type: "image/jpeg" }))
    }
  }

  const startTransport = () => {
    if (session.frameUrl) {
      void runHttpFrameLoop(session.frameUrl)
      return
    }
    const socket = new WebSocket(session.wsUrl)
    socket.binaryType = "arraybuffer"
    socket.onmessage = (event) => {
      if (stopped) return
      if (event.data instanceof ArrayBuffer) {
        latestBlob = new Blob([event.data], { type: "image/jpeg" })
        renderNext()
        return
      }
      if (event.data instanceof Blob) {
        latestBlob = event.data.type ? event.data : new Blob([event.data], { type: "image/jpeg" })
        renderNext()
      }
    }
    ws = socket
  }
  startTransport()

  // Keep WebKit captureStream + WebRTC encoder active when the captured screen is static.
  const keepaliveTimer = setInterval(() => {
    if (stopped || !ctx || lastDrawAt === 0) return
    if (Date.now() - lastDrawAt < 1000) return
    ctx.save()
    ctx.globalAlpha = 0.001
    ctx.fillStyle = "#000000"
    ctx.fillRect(0, 0, 1, 1)
    ctx.restore()
    requestFrame()
  }, 1000)

  const stop = async () => {
    if (stopped) return
    stopped = true
    latestBlob = undefined
    clearInterval(keepaliveTimer)
    abortController.abort()
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
      ws.close()
    }
    stream.getTracks().forEach((track) => {
      if (track.readyState !== "ended") track.stop()
    })
    canvas.remove()
    await stopRemote().catch(() => undefined)
  }

  if (videoTrack) {
    const originalStop = videoTrack.stop.bind(videoTrack)
    videoTrack.stop = () => {
      originalStop()
      void stop()
    }
  }

  return { stream, stop }
}
