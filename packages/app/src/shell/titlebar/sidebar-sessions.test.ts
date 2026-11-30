import { expect, test } from "bun:test"
import type { OpenCodeEvent, SessionInfo } from "@opencode/client/promise"
import {
  createSidebarSessionActivity,
  isSidebarCompletionOrAttentionEvent,
  isSidebarSessionActivity,
  mergeSidebarSessions,
  resolveSessionSource,
} from "./sidebar-sessions"

const session: SessionInfo = {
  id: "ses_sidebar",
  projectID: "project",
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 1, updated: 10 },
  title: "Indexed title",
  location: { directory: "/project" },
}

test.each([5, 50])("loading metadata with timestamp %i does not move an indexed session", (updated) => {
  expect(
    mergeSidebarSessions(
      [session],
      [{ ...session, title: "Loaded title", time: { created: 1, updated } }],
      () => undefined,
    ),
  ).toEqual([{ ...session, title: "Loaded title" }])
})

test("includes newly created sessions that are not in the fetched index yet", () => {
  const created = { ...session, id: "ses_new", time: { created: 20, updated: 20 } }

  expect(mergeSidebarSessions([session], [created], () => undefined)).toEqual([session, created])
})

test("real activity advances the indexed timestamp without treating loaded metadata as activity", () => {
  expect(mergeSidebarSessions([session], [{ ...session, time: { created: 1, updated: 100 } }], () => 50)).toEqual([
    { ...session, time: { created: 1, updated: 50 } },
  ])
})

const envelope = {
  id: "evt_sidebar",
  created: 50,
  durable: { aggregateID: session.id, seq: 1, version: 1 as const },
}

test("records the first activity for a previously unseen server and session", () => {
  const activity = createSidebarSessionActivity()

  expect(activity.get("server", session.id)).toBeUndefined()
  activity.update("server", { ...envelope, type: "session.viewed", data: { sessionID: session.id, idle: 10 } })
  expect(activity.get("server", session.id)).toBeUndefined()
  activity.update("server", {
    ...envelope,
    type: "session.inbox.enqueued",
    data: {
      sessionID: session.id,
      inboxID: "msg_sidebar",
      item: { type: "user", payload: { text: "Hello" }, delivery: "steer" },
    },
  })
  expect(activity.get("server", session.id)).toBe(50)
})

test.each([
  { event: { ...envelope, type: "session.viewed", data: { sessionID: session.id, idle: 10 } }, expected: false },
  {
    event: {
      ...envelope,
      type: "session.metadata.updated",
      data: { sessionID: session.id, metadata: { viewed: true } },
    },
    expected: false,
  },
  {
    event: { ...envelope, type: "session.agent.selected", data: { sessionID: session.id, agent: "build" } },
    expected: false,
  },
  {
    event: {
      ...envelope,
      type: "session.model.selected",
      data: { sessionID: session.id, model: { providerID: "provider", id: "model" } },
    },
    expected: false,
  },
  {
    event: { ...envelope, type: "session.renamed", data: { sessionID: session.id, title: "New title" } },
    expected: true,
  },
  {
    event: { ...envelope, type: "session.execution.succeeded", data: { sessionID: session.id } },
    expected: true,
  },
] satisfies { event: OpenCodeEvent; expected: boolean }[])(
  "$event.type counts as sidebar activity: $expected",
  ({ event, expected }) => {
    expect(isSidebarSessionActivity(event)).toBe(expected)
  },
)

test("completion events promote both child and root session timestamps and trigger project auto-expand", () => {
  const activity = createSidebarSessionActivity()

  const completed: OpenCodeEvent = {
    ...envelope,
    created: 250,
    type: "session.execution.succeeded",
    data: { sessionID: "ses_child" },
  }

  expect(isSidebarCompletionOrAttentionEvent(completed)).toBe(true)
  activity.update("server", completed, session.id)
  expect(activity.get("server", "ses_child")).toBe(250)
  expect(activity.get("server", session.id)).toBe(250)

  const merged = mergeSidebarSessions([session], [], (id) => activity.get("server", id))

  expect(merged[0]?.time.updated).toBe(250)
})

test("advances timestamp when known session records a newer completion idle time", () => {
  const merged = mergeSidebarSessions(
    [session],
    [{ ...session, time: { created: 1, updated: 10, idle: 180 } }],
    () => undefined,
  )

  expect(merged[0]?.time.updated).toBe(180)
})

test("evicts stale ses_ext_* rows removed on server while preserving newly created ses_* rows", () => {
  const staleExternal: SessionInfo = {
    ...session,
    id: "ses_ext_agy_stale",
    title: "暂时金融的不开放",
    metadata: { source: "agy" },
    time: { created: 20, updated: 30 },
  }

  const freshNative: SessionInfo = {
    ...session,
    id: "ses_fresh",
    title: "New native session",
    time: { created: 25, updated: 25 },
  }

  expect(mergeSidebarSessions([session], [staleExternal, freshNative], () => undefined, true)).toEqual([
    session,
    freshNative,
  ])

  expect(mergeSidebarSessions([], [staleExternal, freshNative], () => undefined, false)).toEqual([
    staleExternal,
    freshNative,
  ])
})

test("resolves local CLI engine badge when session metadata.source is absent", () => {
  expect(
    resolveSessionSource({
      ...session,
      model: { providerID: "local", id: "agy/gemini-4-neon", variant: "xhigh" },
    }).label,
  ).toBe("Antigravity")

  expect(
    resolveSessionSource({
      ...session,
      model: { providerID: "local", id: "claude/claude-opus-4-6" },
    }).label,
  ).toBe("Claude")

  expect(
    resolveSessionSource({
      ...session,
      model: { providerID: "pigutoken", id: "gpt-6.2-sol" },
    }).label,
  ).toBe("Pigu")
})
