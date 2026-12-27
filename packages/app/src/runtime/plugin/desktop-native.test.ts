import { describe, expect, test } from "bun:test"
import type { Bridge, BridgeMessage } from "@opencode/plugin/gui/host"
import { createDesktopNativeCapabilities } from "./desktop-native"

function createMockBridge() {
  const calls: { ipc: string; method: string; input: unknown }[] = []
  const listeners = new Set<(message: BridgeMessage) => void>()

  const bridge: Bridge = {
    packaged: false,
    async call(input) {
      calls.push({ ipc: input.ipc, method: input.method, input: input.input })

      if (input.ipc === "desktop.capture" && input.method === "listSources") {
        return [
          {
            id: "screen:1",
            kind: "screen",
            name: "Built-in Retina Display",
            displayId: "1",
            screenIndex: 0,
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
            scaleFactor: 2,
            isPrimary: true,
            thumbnailDataUrl: "data:image/jpeg;base64,/9j/",
          },
        ]
      }

      if (input.ipc === "desktop.overlay" && input.method === "listDisplays") {
        return [
          {
            id: "display:0",
            name: "Built-in",
            screenIndex: 0,
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
            scaleFactor: 2,
            isPrimary: true,
          },
        ]
      }

      if (input.ipc === "desktop.overlay" && input.method === "open") {
        return {
          id: "ov-1",
          displayId: "display:0",
          screenIndex: 0,
          x: 0,
          y: 0,
          width: 1512,
          height: 982,
          scaleFactor: 2,
        }
      }

      if (input.ipc === "desktop.overlay" && input.method === "send") {
        return { delivered: true }
      }

      if (input.ipc === "desktop.media" && input.method === "capabilities") {
        return {
          os: "macos",
          nativeGetUserMedia: false,
          nativeGetDisplayMedia: false,
          nativeMicBridge: true,
          nativeScreenCapture: true,
          nativeOverlay: true,
          secureMediaSurface: true,
        }
      }

      if (input.ipc === "desktop.media" && input.method === "openSurface") {
        return {
          id: "surf-1",
          embedId: "embed-1",
          origin: "http://127.0.0.1:41234",
          wsUrl: "ws://127.0.0.1:41234/surface-ws/surf-1?token=abc",
        }
      }

      if (input.ipc === "desktop.media" && input.method === "send") {
        return { delivered: true }
      }

      if (input.ipc === "desktop.auth" && input.method === "startLoopback") {
        return {
          flowId: "state-abc",
          redirectUri: "http://127.0.0.1:45123/oauth/callback",
          state: "state-abc",
          codeVerifier: "verifier-123456789012345678901234567890123456789",
          codeChallenge: "challenge-123456789012345678901234567890123",
          codeChallengeMethod: "S256",
        }
      }

      if (input.ipc === "desktop.recording" && input.method === "startSession") {
        return {
          sessionId: "rec-1",
          bundleId: "2026-12-23_100-200-300",
          bundleDir: "/Users/test/PiguMeet/Recordings/2026-12-23_100-200-300",
          rootDir: "/Users/test/PiguMeet/Recordings",
        }
      }

      if (input.ipc === "desktop.recording" && input.method === "appendChunk") {
        return { bytes: 5 }
      }

      if (input.ipc === "desktop.recording" && input.method === "writeFile") {
        return { relativePath: "snapshots/snap_0001_100ms.webp", bytes: 12 }
      }

      if (input.ipc === "desktop.recording" && input.method === "finalizeSession") {
        return {
          bundleId: "2026-12-23_100-200-300",
          bundleDir: "/Users/test/PiguMeet/Recordings/2026-12-23_100-200-300",
          fileSizes: { "audio.webm": 5 },
        }
      }

      if (input.ipc === "desktop.recording" && input.method === "listBundles") {
        return [
          {
            bundleId: "2026-12-23_100-200-300",
            bundleDir: "/Users/test/PiguMeet/Recordings/2026-12-23_100-200-300",
            manifest: { roomId: "100-200-300" },
            files: ["manifest.json", "minutes.md"],
          },
        ]
      }

      if (input.ipc === "desktop.recording" && input.method === "readBundleFile") {
        return { exists: true, content: "# Minutes", bytes: 9 }
      }

      if (input.ipc === "desktop.recording" && input.method === "writeBundleFile") {
        return { relativePath: "minutes.md", bytes: 18 }
      }

      if (input.ipc === "desktop.recording" && input.method === "resolveRootDir") {
        return { rootDir: "/Users/test/PiguMeet/Recordings", exists: true }
      }

      if (input.ipc === "desktop.recording" && input.method === "openBundleFile") {
        return { opened: true }
      }

      if (input.ipc === "desktop.recording" && input.method === "deleteBundle") {
        return { deleted: true }
      }

      if (input.ipc === "desktop.secrets" && input.method === "backend") {
        return { backend: "keychain" }
      }

      if (input.ipc === "desktop.secrets" && input.method === "set") {
        return { stored: true, backend: "keychain" }
      }

      if (input.ipc === "desktop.secrets" && input.method === "get") {
        return { value: "pgs_secret_token" }
      }

      if (input.ipc === "desktop.secrets" && input.method === "delete") {
        return { deleted: true }
      }

      if (input.ipc === "desktop.badge" && input.method === "set") {
        const count =
          typeof input.input === "object" && input.input !== null && "count" in input.input
            ? Number((input.input as { count: unknown }).count)
            : 0
        return { total: count }
      }

      if (input.ipc === "desktop.badge" && (input.method === "get" || input.method === "clear")) {
        return { total: 0 }
      }

      return null
    },
    subscribe: async () => ({ available: true }),
    on(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    embed() {},
    capture: async () => undefined,
    runMenubarItem() {},
    configure() {},
    pluginGuis: async () => ({ plugins: [], reserved: [] }),
    manager: {
      initial: Promise.resolve([]),
      list: async () => [],
      enable: async () => {},
      disable: async () => {},
      reload: async () => {},
    },
  }

  return {
    bridge,
    calls,
    emit: (message: BridgeMessage) => listeners.forEach((fn) => fn(message)),
  }
}

describe("createDesktopNativeCapabilities", () => {
  test("lists capture sources and exposes media capabilities", async () => {
    const cleanups: (() => void)[] = []
    const mock = createMockBridge()
    const native = createDesktopNativeCapabilities(mock.bridge, (fn) => {
      cleanups.push(fn)
      return fn
    })

    const sources = await native.capture!.listSources({ types: ["screen"] })
    expect(sources.length).toBe(1)
    expect(sources[0]!.id).toBe("screen:1")
    expect(sources[0]!.isPrimary).toBe(true)

    const caps = await native.media!.capabilities()
    expect(caps.os).toBe("macos")
    expect(caps.nativeScreenCapture).toBe(true)
    expect(caps.nativeOverlay).toBe(true)
    expect(caps.secureMediaSurface).toBe(true)
  })

  test("routes overlay & media surface events and cleans up on plugin dispose", async () => {
    const cleanups: (() => void)[] = []
    const mock = createMockBridge()
    const native = createDesktopNativeCapabilities(mock.bridge, (fn) => {
      cleanups.push(fn)
      return fn
    })

    const overlay = await native.overlay!.open({ html: "<canvas />", ignoreMouse: true })
    const receivedOverlay: unknown[] = []
    overlay.onMessage((payload) => receivedOverlay.push(payload))

    const surface = await native.media!.openSurface({ html: "<div>cam</div>" })
    const receivedSurface: unknown[] = []
    surface.onMessage((payload) => receivedSurface.push(payload))

    mock.emit({ type: "event", ipc: "desktop.overlay", name: "message", data: { id: "ov-1", payload: { stroke: 1 } } })
    mock.emit({ type: "event", ipc: "desktop.media", name: "message", data: { id: "surf-1", payload: { ready: true } } })

    expect(receivedOverlay).toEqual([{ stroke: 1 }])
    expect(receivedSurface).toEqual([{ ready: true }])

    expect(await overlay.send({ cmd: "clear" })).toBe(true)
    await overlay.setInteractiveRects?.([{ x: 100, y: 40, width: 280, height: 40 }])
    expect(
      mock.calls.some((c) => c.ipc === "desktop.overlay" && c.method === "setInteractiveRects"),
    ).toBe(true)
    expect(await surface.send({ cmd: "startCamera" })).toBe(true)

    // Unloading the plugin must automatically close still-open overlays and media surfaces.
    cleanups.forEach((fn) => fn())
    expect(mock.calls.some((c) => c.ipc === "desktop.overlay" && c.method === "close")).toBe(true)
    expect(mock.calls.some((c) => c.ipc === "desktop.media" && c.method === "close")).toBe(true)
  })

  test("starts RFC 8252 loopback OAuth flow and resolves callback event", async () => {
    const cleanups: (() => void)[] = []
    const mock = createMockBridge()
    const native = createDesktopNativeCapabilities(mock.bridge, (fn) => {
      cleanups.push(fn)
      return fn
    })

    const flow = await native.auth!.startOAuthLoopback({ timeoutMs: 60_000 })
    expect(flow.redirectUri).toBe("http://127.0.0.1:45123/oauth/callback")
    expect(flow.codeChallengeMethod).toBe("S256")

    const waiting = flow.waitForCallback()
    mock.emit({
      type: "event",
      ipc: "desktop.auth",
      name: "callback",
      data: {
        id: "state-abc",
        state: "state-abc",
        code: "pgc_testcode123",
        error: null,
        errorDescription: null,
        timedOut: false,
      },
    })

    const result = await waiting
    expect(result.code).toBe("pgc_testcode123")
    expect(result.state).toBe("state-abc")
    expect(result.timedOut).toBe(false)
  })

  test("streams local recording chunks, snapshots, and finalizes bundle", async () => {
    const cleanups: (() => void)[] = []
    const mock = createMockBridge()
    const native = createDesktopNativeCapabilities(mock.bridge, (fn) => {
      cleanups.push(fn)
      return fn
    })

    const rec = await native.recording!.startSession({
      rootDir: "PiguMeet/Recordings",
      folderName: "2026-12-23_100-200-300",
      subdirs: ["snapshots", "audio_segments"],
    })
    expect(rec.bundleId).toBe("2026-12-23_100-200-300")
    expect(await rec.appendChunk("audio.webm", "aGVsbG8=")).toBe(5)
    const snap = await rec.writeFile("snapshots/snap_0001_100ms.webp", { dataBase64: "aGVsbG8=" })
    expect(snap.relativePath).toBe("snapshots/snap_0001_100ms.webp")

    const done = await rec.finalize({ "manifest.json": "{}" })
    expect(done.bundleId).toBe("2026-12-23_100-200-300")
    expect(done.fileSizes["audio.webm"]).toBe(5)

    const bundles = await native.recording!.listBundles({ rootDir: "PiguMeet/Recordings" })
    expect(bundles[0]!.files).toEqual(["manifest.json", "minutes.md"])

    const minutes = await native.recording!.readBundleFile!({
      rootDir: "PiguMeet/Recordings",
      bundleId: "2026-12-23_100-200-300",
      relativePath: "minutes.md",
    })
    expect(minutes.exists).toBe(true)
    expect(minutes.content).toBe("# Minutes")

    const updated = await native.recording!.writeBundleFile!({
      rootDir: "PiguMeet/Recordings",
      bundleId: "2026-12-23_100-200-300",
      relativePath: "minutes.md",
      text: "# Updated Minutes",
    })
    expect(updated.relativePath).toBe("minutes.md")
    expect(updated.bytes).toBe(18)

    const rootInfo = await native.recording!.resolveRootDir!({
      rootDir: "PiguMeet/Recordings",
    })
    expect(rootInfo.rootDir).toBe("/Users/test/PiguMeet/Recordings")
    expect(rootInfo.exists).toBe(true)

    expect(
      await native.recording!.openBundleFile!({
        rootDir: "PiguMeet/Recordings",
        bundleId: "2026-12-23_100-200-300",
        relativePath: "minutes.html",
      }),
    ).toBe(true)

    expect(
      await native.recording!.deleteBundle!({
        rootDir: "PiguMeet/Recordings",
        bundleId: "2026-12-23_100-200-300",
      }),
    ).toBe(true)
  })

  test("isolates plugin secrets by host pluginId and clears badge on dispose", async () => {
    const cleanups: (() => void)[] = []
    const mock = createMockBridge()
    const native = createDesktopNativeCapabilities(
      mock.bridge,
      (fn) => {
        cleanups.push(fn)
        return fn
      },
      "pigu-chat",
    )

    expect(await native.secrets!.backend()).toBe("keychain")
    expect(await native.secrets!.set("oauth_token", "pgs_secret_token")).toBe("keychain")
    expect(await native.secrets!.get("oauth_token")).toBe("pgs_secret_token")
    expect(await native.secrets!.delete("oauth_token")).toBe(true)

    const setCall = mock.calls.find((c) => c.ipc === "desktop.secrets" && c.method === "set")
    expect(setCall?.input).toEqual({
      namespace: "plugin:pigu-chat",
      key: "oauth_token",
      value: "pgs_secret_token",
    })

    expect(await native.badge!.setCount(7)).toBe(7)
    cleanups.forEach((fn) => fn())
    expect(mock.calls.some((c) => c.ipc === "desktop.badge" && c.method === "clear")).toBe(true)
  })
})
