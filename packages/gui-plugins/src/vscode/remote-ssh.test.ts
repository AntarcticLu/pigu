import { spawn } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { describe, expect, test } from "bun:test"
import { EXTENSION_DIR_NAME, EXTENSION_ID } from "./bridge"
import {
  buildRemoteServeCommand,
  buildRemoteSetupScript,
  buildSshExecArgs,
  preferredRemoteProxyPort,
  resolveRemoteDirectory,
} from "./remote-ssh"

describe("vscode remote-ssh helpers", () => {
  test("computes deterministic proxy ports within dedicated remote loopback range", () => {
    const a1 = preferredRemoteProxyPort("ssh:gpu-a")
    const a2 = preferredRemoteProxyPort("ssh:gpu-a")
    const b = preferredRemoteProxyPort("ssh:gpu-b")

    expect(a1).toBe(a2)
    expect(a1).toBeGreaterThanOrEqual(48732)
    expect(a1).toBeLessThan(48832)
    expect(b).toBeGreaterThanOrEqual(48732)
    expect(b).toBeLessThan(48832)
  })

  test("expands remote home directory shorthands without touching absolute paths", () => {
    expect(resolveRemoteDirectory("", "/home/ubuntu")).toBe("/home/ubuntu")
    expect(resolveRemoteDirectory("~", "/home/ubuntu")).toBe("/home/ubuntu")
    expect(resolveRemoteDirectory("~/workspace/app", "/home/ubuntu/")).toBe("/home/ubuntu/workspace/app")
    expect(resolveRemoteDirectory("/srv/project", "/home/ubuntu")).toBe("/srv/project")
  })

  test("builds multiplexed SSH execution args reusing ControlPath and target port options", () => {
    const withControl = buildSshExecArgs({
      id: "gpu-1",
      name: "GPU Box",
      target: "-p 2222 ubuntu@10.0.0.5",
      host: "ubuntu@10.0.0.5",
      sshBinary: "ssh",
      sshArgs: ["-T", "-o", "ControlMaster=auto", "-o", "ControlPath=/tmp/oc-ssh-123/s", "-p", "2222"],
      controlPath: "/tmp/oc-ssh-123/s",
    })

    expect(withControl.binary).toBe("ssh")
    expect(withControl.host).toBe("ubuntu@10.0.0.5")
    expect(withControl.args).toContain("ControlPath=/tmp/oc-ssh-123/s")
    expect(withControl.args).toContain("ControlMaster=no")
    expect(withControl.args).not.toContain("ControlMaster=auto")
    expect(withControl.args).toContain("-p")
    expect(withControl.args).toContain("2222")

    const withoutControl = buildSshExecArgs({
      id: "gpu-2",
      name: "Win SSH",
      target: "root@10.0.0.6",
      host: "root@10.0.0.6",
      sshBinary: "ssh.exe",
      sshArgs: ["-T"],
    })

    expect(withoutControl.binary).toBe("ssh.exe")
    expect(withoutControl.host).toBe("root@10.0.0.6")
    expect(withoutControl.args.some((arg) => arg.startsWith("ControlPath="))).toBe(false)
    expect(withoutControl.args).toContain("BatchMode=yes")
  })

  test("generates self-contained remote setup script syncing bridge extension and server-scoped bridge.json", () => {
    const script = buildRemoteSetupScript({
      serverKey: "ssh:gpu-1",
      bridgeToken: "secret-tok-123",
      settingsJson: JSON.stringify({ "workbench.sideBar.location": "right" }),
    })

    expect(script).toContain("PIGU_PHASE=downloading")
    expect(script).toContain("cli-alpine-x64")
    expect(script).toContain("cli-alpine-arm64")
    expect(script).toContain("cli-darwin-arm64")
    expect(script).toContain('chmod 700 "$DATA_DIR"')
    expect(script).toContain('chmod 600 "$DATA_DIR/bridge.json"')
    expect(script).toContain(EXTENSION_DIR_NAME)
    expect(script).toContain(`"id": "${EXTENSION_ID}"`)
    expect(script).toContain('"\\$mid": 1')
    expect(script).toContain('"token": "secret-tok-123"')
    expect(script).toContain('"serverID": "ssh:gpu-1"')
    expect(script).toContain("PIGU_VSCODE_READY=")
  })

  test("remote serve-web shell wrapper stays alive while stdin is open, cleans matching bridge.json on EOF, and exits immediately if serve-web fails", async () => {
    if (process.platform === "win32") return

    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-ssh-wrap-"))

    try {
      const fakeBin = path.join(dir, "fake-code.sh")
      const bridgeFile = path.join(dir, "bridge.json")
      fs.writeFileSync(fakeBin, '#!/bin/sh\necho "READY"\nexec sleep 30\n', { mode: 0o755 })
      fs.writeFileSync(bridgeFile, JSON.stringify({ token: "tok-run-1" }), "utf8")

      const cmd = buildRemoteServeCommand({
        codeBin: fakeBin,
        remoteWebPort: 48851,
        webToken: "web-tok",
        bridgeToken: "tok-run-1",
        remoteDataDir: dir,
      })

      const child = spawn("sh", ["-c", cmd], { stdio: ["pipe", "pipe", "pipe"] })
      let out = ""
      const ready = Promise.withResolvers<void>()
      child.stdout.on("data", (chunk: Buffer) => {
        out += chunk.toString("utf8")
        if (out.includes("READY")) ready.resolve()
      })

      const exitedPromise = new Promise<number | null>((resolve) => {
        child.once("exit", (code) => resolve(code))
      })

      // Verify child starts and stays alive while stdin remains open (no POSIX background /dev/null EOF bug)
      await Promise.race([
        ready.promise,
        Bun.sleep(3_000).then(() => {
          throw new Error(`Timed out waiting for READY; stdout=${out}`)
        }),
      ])
      await Bun.sleep(200)
      expect(out).toContain("READY")
      expect(child.exitCode).toBeNull()

      // Closing stdin terminates serve-web cleanly and removes the matching bridge.json
      child.stdin.end()
      await exitedPromise
      expect(fs.existsSync(bridgeFile)).toBe(false)

      // If serve-web exits immediately with failure, wrapper exits immediately without waiting on open stdin
      // and preserves bridge.json when a newer session overwrote it with a different token
      const failBin = path.join(dir, "fail-code.sh")
      fs.writeFileSync(failBin, "#!/bin/sh\nexit 42\n", { mode: 0o755 })
      fs.writeFileSync(bridgeFile, JSON.stringify({ token: "tok-newer" }), "utf8")

      const failCmd = buildRemoteServeCommand({
        codeBin: failBin,
        remoteWebPort: 48851,
        webToken: "web-tok",
        bridgeToken: "tok-old",
        remoteDataDir: dir,
      })

      const failChild = spawn("sh", ["-c", failCmd], { stdio: ["pipe", "pipe", "pipe"] })
      const failCode = await new Promise<number | null>((resolve) => {
        failChild.once("exit", (code) => resolve(code))
      })
      failChild.stdin.end()

      expect(failCode).toBe(42)
      expect(fs.existsSync(bridgeFile)).toBe(true)
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  })
})
