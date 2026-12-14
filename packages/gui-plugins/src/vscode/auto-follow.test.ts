import { describe, expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client/promise"
import type { Schema } from "effect"
import { extractEditedFileFromTool, findLatestCompletedFileEdit, sameLocalDirectory } from "./auto-follow"

type TestToolSpec = {
  readonly id: string
  readonly name: string
  readonly status: "pending" | "running" | "completed" | "error"
  readonly input: Record<string, Schema.Json>
}

function makeToolState(tool: TestToolSpec) {
  if (tool.status === "completed") {
    return { status: "completed" as const, input: tool.input, output: "ok", time: { start: 1, end: 2 } }
  }

  if (tool.status === "running") {
    return { status: "running" as const, input: tool.input, time: { start: 1 } }
  }

  if (tool.status === "error") {
    return { status: "error" as const, input: tool.input, error: "boom", time: { start: 1, end: 2 } }
  }

  return { status: "pending" as const, input: tool.input }
}

function makeAssistantWithTools(id: string, tools: readonly TestToolSpec[]): SessionMessageInfo {
  const base = {
    id,
    type: "assistant" as const,
    content: tools.map((tool) => ({
      id: tool.id,
      type: "tool" as const,
      callID: `call_${tool.id}`,
      name: tool.name,
      state: makeToolState(tool),
    })),
  }

  // SAFETY: test fixture supplies the `id`, `type`, and `content` fields read by `findLatestCompletedFileEdit`.
  // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- minimal test fixture for SessionMessageInfo
  return base as unknown as SessionMessageInfo
}

describe("extractEditedFileFromTool", () => {
  test("extracts file paths from built-in write, edit, and patch tools", () => {
    expect(extractEditedFileFromTool("write", { filePath: "src/app.ts" })).toEqual({ path: "src/app.ts" })
    expect(extractEditedFileFromTool("edit", { path: "hello.py", startLine: 14 })).toEqual({
      path: "hello.py",
      line: 14,
    })
    expect(
      extractEditedFileFromTool("patch", {
        patchText: "*** Begin Patch\n*** Update File: packages/core/a.ts\n@@\n-a\n+b\n*** End Patch",
      }),
    ).toEqual({ path: "packages/core/a.ts" })
  })

  test("extracts file paths from external CLI tools (Claude Code, Codex, Antigravity)", () => {
    expect(extractEditedFileFromTool("Write", { file_path: "/tmp/demo/index.ts" })).toEqual({
      path: "/tmp/demo/index.ts",
    })
    expect(extractEditedFileFromTool("NotebookEdit", { notebook_path: "demo.ipynb" })).toEqual({
      path: "demo.ipynb",
    })
    expect(extractEditedFileFromTool("replace_file_content", { TargetFile: "server.ts", StartLine: 22 })).toEqual({
      path: "server.ts",
      line: 22,
    })
  })

  test("ignores read-only and non-file tools", () => {
    expect(extractEditedFileFromTool("read", { filePath: "hello.py" })).toBeUndefined()
    expect(extractEditedFileFromTool("shell", { command: "ls" })).toBeUndefined()
    expect(extractEditedFileFromTool("grep", { path: "src" })).toBeUndefined()
  })
})

describe("findLatestCompletedFileEdit", () => {
  test("returns the most recent completed edit and skips running or errored calls", () => {
    const messages = [
      makeAssistantWithTools("m1", [
        { id: "t1", name: "write", status: "completed", input: { filePath: "first.py" } },
      ]),
      makeAssistantWithTools("m2", [
        { id: "t2", name: "edit", status: "completed", input: { filePath: "second.ts", line: 9 } },
        { id: "t3", name: "write", status: "running", input: { filePath: "in-progress.ts" } },
        { id: "t4", name: "edit", status: "error", input: { filePath: "failed.ts" } },
        { id: "t5", name: "read", status: "completed", input: { filePath: "readme.md" } },
      ]),
    ]

    expect(findLatestCompletedFileEdit(messages)).toEqual({
      id: "m2:t2",
      path: "second.ts",
      line: 9,
    })
  })
})

describe("sameLocalDirectory", () => {
  test("matches macOS /private/tmp aliases and normalizes trailing slashes", () => {
    expect(sameLocalDirectory("/tmp/pigu-team-demo", "/private/tmp/pigu-team-demo/")).toBe(true)
    expect(sameLocalDirectory("C:\\repo\\app\\", "C:/repo/app")).toBe(true)
    expect(sameLocalDirectory("/tmp/a", "/tmp/b")).toBe(false)
  })
})
