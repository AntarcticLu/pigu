import { describe, expect, test } from "bun:test"
import { createRoot, createSignal } from "solid-js"
import {
  createWorkspaceHostState,
  DEFAULT_LOCAL_ACTOR,
  formatWorkspacePromptContext,
  parseActorResponse,
  parseWorkspaceDeepLink,
  resolveWorkspaceText,
  resolveWorkspaceTitle,
  workspaceRouteId,
  workspaceUrl,
} from "./workspace-host"
import { parseInlineCard } from "./inline-card"

describe("workspace-host", () => {
  test("computes canonical workspace route ids and URLs", () => {
    expect(workspaceRouteId("acme.canvas", "main")).toBe("acme.canvas")
    expect(workspaceRouteId("acme.canvas", "default")).toBe("acme.canvas")
    expect(workspaceRouteId("acme.canvas", "acme.canvas")).toBe("acme.canvas")
    expect(workspaceRouteId("acme.canvas", "board")).toBe("acme.canvas:board")

    expect(workspaceUrl("acme.canvas")).toBe("/workspace/acme.canvas")
    expect(workspaceUrl("acme.canvas", "nodes/P-101")).toBe("/workspace/acme.canvas/nodes/P-101")
    expect(workspaceUrl("acme.canvas:board", "/sheet/1/")).toBe("/workspace/acme.canvas%3Aboard/sheet/1")
  })

  test("parses pigu://workspace deep links", () => {
    expect(parseWorkspaceDeepLink("pigu://workspace/acme.canvas")).toEqual({
      id: "acme.canvas",
      subpath: "",
    })
    expect(parseWorkspaceDeepLink("pigu://workspace/acme.canvas/nodes/P-101")).toEqual({
      id: "acme.canvas",
      subpath: "nodes/P-101",
    })
    expect(parseWorkspaceDeepLink("https://example.com")).toBeUndefined()
  })

  test("manages per-plugin workspace context items cleanly and serializes prompt context", () => {
    createRoot((dispose) => {
      const state = createWorkspaceHostState()

      state.setPluginContext("acme.canvas", {
        id: "node-1",
        label: "Pump P-101",
        detail: "Pressure 4.2 bar",
        kind: "entity",
        subpath: "nodes/P-101",
        promptContext: "Pump P-101 inlet pressure = 4.2 bar, flow = 120 m3/h",
      })

      expect(state.contextItems()).toHaveLength(1)
      expect(state.contextItems()[0]?.workspaceId).toBe("acme.canvas")

      const formatted = formatWorkspacePromptContext(state.contextItems())
      expect(formatted).toContain("<workspace_context>")
      expect(formatted).toContain("[entity] Pump P-101 (Pressure 4.2 bar)")
      expect(formatted).toContain("workspace=acme.canvas/nodes/P-101")
      expect(formatted).toContain("Pump P-101 inlet pressure = 4.2 bar")

      state.removeContext("node-1", "acme.canvas")
      expect(state.contextItems()).toHaveLength(0)

      state.setPluginContext("acme.canvas", [
        { id: "a", label: "A", promptContext: "ctx-a" },
        { id: "b", label: "B", promptContext: "ctx-b" },
      ])
      state.setPluginContext("other.app", { id: "c", label: "C", promptContext: "ctx-c" })
      expect(state.contextItems()).toHaveLength(3)

      state.clearPluginContext("acme.canvas")
      expect(state.contextItems().map((item) => item.id)).toEqual(["c"])

      expect(state.companionOpen()).toBe(false)
      state.toggleCompanion()
      expect(state.companionOpen()).toBe(true)
      state.toggleCompanion(false)
      expect(state.companionOpen()).toBe(false)

      dispose()
    })
  })

  test("supports reactive workspace titles and runtime title overrides", () => {
    createRoot((dispose) => {
      const state = createWorkspaceHostState()
      const [name, setName] = createSignal("未登录")

      expect(resolveWorkspaceTitle("Static Tab")).toBe("Static Tab")
      expect(resolveWorkspaceTitle(name)).toBe("未登录")
      expect(resolveWorkspaceText(() => `用户：${name()}`)).toBe("用户：未登录")

      setName("芦思远")
      expect(resolveWorkspaceTitle(name)).toBe("芦思远")
      expect(resolveWorkspaceText(() => `用户：${name()}`)).toBe("用户：芦思远")

      state.setPluginTitle("acme.app", "动态标题")
      expect(state.titleFor("acme.app", "main")).toBe("动态标题")
      expect(state.titleFor("acme.app", "profile")).toBeUndefined()
      expect(resolveWorkspaceTitle(name, state.titleFor("acme.app", "main"))).toBe("动态标题")

      state.setPluginTitle("acme.app", "芦思远", "profile")
      expect(state.titleFor("acme.app", "profile")).toBe("芦思远")
      expect(state.titleFor("acme.app", "main")).toBe("动态标题")

      state.setPluginTitle("acme.app", null, "profile")
      expect(state.titleFor("acme.app", "profile")).toBeUndefined()

      state.clearPluginTitles("acme.app")
      expect(state.titleFor("acme.app", "main")).toBeUndefined()
      expect(resolveWorkspaceTitle(name, state.titleFor("acme.app", "main"))).toBe("芦思远")

      dispose()
    })
  })

  test("parses sanitized actor payloads and falls back safely", () => {
    expect(DEFAULT_LOCAL_ACTOR.mode).toBe("local")
    expect(DEFAULT_LOCAL_ACTOR.authenticated).toBe(false)
    expect(parseActorResponse(null)).toBeUndefined()
    expect(parseActorResponse({})).toBeUndefined()

    const parsed = parseActorResponse({
      id: "u_42",
      displayName: "Lin",
      email: "lin@example.com",
      providerId: "acme-oidc",
      providerName: "Acme SSO",
      workspaceId: "ws_1",
      workspaceName: "Ops Team",
      roles: ["admin"],
      authenticated: true,
      mode: "cloud",
    })
    expect(parsed).toEqual({
      id: "u_42",
      displayName: "Lin",
      email: "lin@example.com",
      avatarUrl: undefined,
      providerId: "acme-oidc",
      providerName: "Acme SSO",
      workspaceId: "ws_1",
      workspaceName: "Ops Team",
      roles: ["admin"],
      authenticated: true,
      mode: "cloud",
    })
  })
})

describe("parseInlineCard", () => {
  test("parses generic pigu-card payloads with fields, workspace jump, and actions", () => {
    const raw = JSON.stringify({
      kind: "approval",
      title: "Approve Schema Update",
      subtitle: "3 fields modified",
      status: "warning",
      badge: "Pending",
      fields: [
        { label: "Target", value: "Project Alpha" },
        { label: "Impact", value: "2 tables" },
      ],
      workspace: { id: "acme.canvas", subpath: "diff/12", label: "Inspect Diff" },
      actions: [
        { label: "Confirm", variant: "primary", prompt: "Confirmed, apply diff 12." },
        { label: "Open Canvas", workspace: { id: "acme.canvas", subpath: "diff/12" } },
      ],
    })

    const result = parseInlineCard(raw, "pigu-card")
    expect(result.kind).toBe("approval")
    expect(result.generic?.title).toBe("Approve Schema Update")
    expect(result.generic?.fields).toHaveLength(2)
    expect(result.generic?.workspace).toEqual({
      id: "acme.canvas",
      subpath: "diff/12",
      label: "Inspect Diff",
    })
    expect(result.generic?.actions).toHaveLength(2)
  })

  test("returns raw kind without generic payload on non-JSON input", () => {
    const result = parseInlineCard("not json", "pigu-card")
    expect(result.kind).toBe("pigu-card")
    expect(result.data).toBeUndefined()
    expect(result.generic).toBeUndefined()
  })
})
