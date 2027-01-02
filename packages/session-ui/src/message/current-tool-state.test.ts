import { describe, expect, test } from "bun:test"
import type { SessionMessageAssistantTool } from "@opencode/client/promise"
import {
  currentContentDefaultOpen,
  currentToolError,
  currentToolHtmlOutputs,
  currentToolImages,
  currentToolInput,
  currentToolMetadata,
  currentToolOutput,
  isRenderHtmlToolName,
} from "./current-tool-state"

const time = { created: 1 }

describe("current tool state", () => {
  test("decodes complete streaming input", () => {
    const tool = {
      type: "tool",
      id: "tool_streaming",
      name: "edit",
      state: { status: "streaming", input: '{"path":"src/session.ts"}' },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolInput(tool)).toEqual({ path: "src/session.ts" })
    expect(currentToolMetadata(tool)).toEqual({})
  })

  test("uses an empty input until streaming JSON has a field value", () => {
    const tool = {
      type: "tool",
      id: "tool_partial",
      name: "edit",
      state: { status: "streaming", input: '{"path":' },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolInput(tool)).toEqual({})
  })

  test("extracts in-progress string fields from partial streaming JSON", () => {
    const tool = {
      type: "tool",
      id: "tool_patch_stream",
      name: "patch",
      state: {
        status: "streaming",
        input: '{"patchText":"*** Begin Patch\\n*** Add File: index.html\\n+<!DOCTYPE html>\\',
      },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolInput(tool)).toEqual({
      patchText: "*** Begin Patch\n*** Add File: index.html\n+<!DOCTYPE html>",
    })
  })

  test("preserves running input and metadata", () => {
    const input = { command: "bun test src/timeline" }
    const metadata = { background: true, output: "Running timeline tests..." }

    const tool = {
      type: "tool",
      id: "tool_running",
      name: "shell",
      state: { status: "running", input, metadata },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolInput(tool)).toBe(input)
    expect(currentToolMetadata(tool)).toBe(metadata)
    expect(currentToolOutput(tool)).toBe("Running timeline tests...")
  })

  test("reads completed text without converting file content", () => {
    const tool = {
      type: "tool",
      id: "tool_completed",
      name: "read",
      state: {
        status: "completed",
        input: { path: "src/session.ts" },
        content: [
          { type: "text", text: "first" },
          { type: "file", mime: "text/plain", uri: "file:///src/session.ts", name: "session.ts" },
          { type: "text", text: "second" },
        ],
        metadata: { loaded: ["src/session.ts"] },
      },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolOutput(tool)).toBe("first\nsecond")
    expect(currentToolMetadata(tool)).toBe(tool.state.metadata)
  })

  test("keeps structured errors at the current boundary", () => {
    const tool = {
      type: "tool",
      id: "tool_error",
      name: "shell",
      state: {
        status: "error",
        input: { command: "bun test" },
        error: { type: "ToolExecutionError", message: "Command failed" },
      },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolError(tool)).toBe("Command failed")
    expect(currentToolOutput(tool)).toBeUndefined()
  })

  test("extracts image and HTML/SVG resources from tool outputs and defaults rich tools open", () => {
    const hash = "b".repeat(64)
    const mcpTool = {
      type: "tool",
      id: "tool_mcp_media",
      name: "mcp_browser_screenshot",
      state: {
        status: "completed",
        input: { url: "https://example.com" },
        content: [
          { type: "text", text: "Captured screenshot" },
          { type: "image", mime: "image/png", data: "iVBORw0KGgo=" },
          { type: "file", mime: "image/jpeg", uri: `media:${hash}`, name: "snap.jpg" },
          { type: "file", mime: "image/webp", uri: "./charts/out.webp", name: "out.webp" },
          {
            type: "file",
            mime: "text/html",
            uri: `data:text/html;base64,${btoa("<div>Hello MCP UI</div>")}`,
            name: "MCP Widget",
          },
          {
            type: "file",
            mime: "image/svg+xml",
            uri: `data:image/svg+xml;charset=utf-8,${encodeURIComponent("<svg></svg>")}`,
            name: "Vector",
          },
        ] as unknown as [{ type: "text"; text: string }],
        metadata: {},
      },
      time,
    } satisfies SessionMessageAssistantTool

    expect(currentToolImages(mcpTool)).toEqual([
      { src: "data:image/png;base64,iVBORw0KGgo=", mime: "image/png", name: undefined, kind: "url" },
      { src: `media:${hash}`, mime: "image/jpeg", name: "snap.jpg", kind: "media" },
      { src: "./charts/out.webp", mime: "image/webp", name: "out.webp", kind: "local" },
    ])
    expect(currentToolHtmlOutputs(mcpTool)).toEqual([
      { html: "<div>Hello MCP UI</div>", title: "MCP Widget", format: "html" },
      { html: "<svg></svg>", title: "Vector", format: "svg" },
    ])
    expect(currentContentDefaultOpen(mcpTool, false, false)).toBe(true)
  })

  test("recognizes built-in and MCP-bridge render_html tool names", () => {
    expect(isRenderHtmlToolName("render_html")).toBe(true)
    expect(isRenderHtmlToolName("mcp__pigu__render_html")).toBe(true)
    expect(isRenderHtmlToolName("pigu:render_html")).toBe(true)
    expect(isRenderHtmlToolName("read")).toBe(false)
  })
})
