import { describe, expect, test } from "bun:test"
import {
  compactDirectoryTail,
  encodeDeviceTabId,
  isSupportedVsCodeServer,
  isVsCodeTabId,
  MAIN_TAB_ID,
  parseDeviceTabId,
  sameWorkspaceTarget,
  serverKeyOf,
} from "./tabs"

describe("vscode multi-device tabs helpers", () => {
  test("recognizes local and SSH servers as supported while rejecting generic remote URLs", () => {
    expect(isSupportedVsCodeServer({ local: true, id: "sidecar" })).toBe(true)
    expect(isSupportedVsCodeServer({ local: false, id: "ssh:gpu-box" })).toBe(true)
    expect(isSupportedVsCodeServer({ local: false, id: "http://example.com" })).toBe(false)

    expect(serverKeyOf({ local: true, id: "sidecar" })).toBe("local")
    expect(serverKeyOf({ local: false, id: "ssh:gpu-box" })).toBe("ssh:gpu-box")
  })

  test("round-trips encoded device tab IDs with SSH keys, spaces, and Unicode paths", () => {
    const sshTab = encodeDeviceTabId({ serverKey: "ssh:prod-1", directory: "/home/al/项目 space/app" })
    expect(isVsCodeTabId(sshTab)).toBe(true)
    expect(parseDeviceTabId(sshTab)).toEqual({
      serverKey: "ssh:prod-1",
      directory: "/home/al/项目 space/app",
    })

    const localTab = encodeDeviceTabId({ serverKey: "local", directory: "/tmp/worktree-a" })
    expect(parseDeviceTabId(localTab)).toEqual({
      serverKey: "local",
      directory: "/tmp/worktree-a",
    })

    expect(isVsCodeTabId(MAIN_TAB_ID)).toBe(true)
    expect(parseDeviceTabId(MAIN_TAB_ID)).toBeUndefined()
    expect(parseDeviceTabId("device:missing-colon")).toBeUndefined()
    expect(parseDeviceTabId("device:%E0%A4%A:/bad")).toBeUndefined()
  })

  test("distinguishes identical paths across different devices in sameWorkspaceTarget", () => {
    expect(
      sameWorkspaceTarget(
        { serverKey: "local", directory: "/tmp/demo/" },
        { serverKey: "local", directory: "/tmp/demo" },
      ),
    ).toBe(true)

    expect(
      sameWorkspaceTarget(
        { serverKey: "ssh:gpu-1", directory: "/home/al/demo/" },
        { serverKey: "ssh:gpu-1", directory: "/home/al/demo" },
      ),
    ).toBe(true)

    expect(
      sameWorkspaceTarget(
        { serverKey: "local", directory: "/tmp/demo" },
        { serverKey: "ssh:gpu-1", directory: "/tmp/demo" },
      ),
    ).toBe(false)
  })

  test("formats compact directory tails cleanly", () => {
    expect(compactDirectoryTail("/home/al/work/my-repo/")).toBe("my-repo")
    expect(compactDirectoryTail("~")).toBe("~")
    expect(compactDirectoryTail("/")).toBe("/")
  })
})
