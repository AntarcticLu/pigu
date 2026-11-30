import type { OpenCodeEvent, SessionInfo } from "@opencode/client/promise"
import { createStore } from "solid-js/store"
import { mergeHomeSessionIndex } from "@/home/sessions/index"

export function sidebarActivitySessionID(event: OpenCodeEvent): string | undefined {
  switch (event.type) {
    case "form.created":
      return event.data.form.sessionID
    case "session.created":
    case "session.inbox.enqueued":
    case "session.inbox.delivered":
    case "session.execution.started":
    case "session.execution.succeeded":
    case "session.execution.failed":
    case "session.execution.interrupted":
    case "session.step.started":
    case "session.step.ended":
    case "session.step.failed":
    case "permission.asked":
    case "session.renamed":
    case "session.moved":
    case "session.archived":
    case "session.unarchived":
    case "session.revert.staged":
    case "session.revert.cleared":
    case "session.revert.committed":
      return event.data.sessionID
    default:
      return undefined
  }
}

// Passive metadata and agent/model selection sync must not promote a session just because it was opened.
export function isSidebarSessionActivity(event: OpenCodeEvent): boolean {
  return sidebarActivitySessionID(event) !== undefined
}

// Completion and waiting-on-user events auto-expand a collapsed project so the finished/waiting session is visible.
export function isSidebarCompletionOrAttentionEvent(event: OpenCodeEvent): boolean {
  return (
    event.type === "session.execution.succeeded" ||
    event.type === "session.execution.failed" ||
    event.type === "session.step.ended" ||
    event.type === "permission.asked" ||
    event.type === "form.created"
  )
}

export function createSidebarSessionActivity() {
  const [activity, setActivity] = createStore<Record<string, Record<string, number | undefined>>>({})

  return {
    get(server: string, sessionId: string) {
      return activity[server]?.[sessionId]
    },
    update(server: string, event: OpenCodeEvent, rootSessionID?: string) {
      const sessionID = sidebarActivitySessionID(event)

      if (!sessionID) return
      const created = "created" in event ? event.created : Date.now()
      setActivity(server, (sessions) => {
        const next = {
          ...sessions,
          [sessionID]: Math.max(sessions?.[sessionID] ?? 0, created),
        }

        if (rootSessionID && rootSessionID !== sessionID) {
          next[rootSessionID] = Math.max(sessions?.[rootSessionID] ?? 0, created)
        }

        return next
      })

      return { event, sessionID }
    },
  }
}

export function resolveSessionSource(session: SessionInfo) {
  const metadataSource = String(session.metadata?.source ?? "")
    .trim()
    .toLowerCase()

  const localEngine =
    !metadataSource && session.model?.providerID === "local"
      ? (session.model.id.split("/")[0]?.trim().toLowerCase() ?? "")
      : ""

  const raw = metadataSource || localEngine || "pigu"

  if (raw === "codex") {
    return {
      label: "Codex",
      class: "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400",
    }
  }

  if (raw === "claude") {
    return {
      label: "Claude",
      class: "bg-amber-500/15 text-amber-600 dark:text-amber-400",
    }
  }

  if (raw === "agy") {
    return {
      label: "Antigravity",
      class: "bg-blue-500/15 text-blue-600 dark:text-blue-400",
    }
  }

  if (raw === "deepseek-harness" || raw === "dsh") {
    return {
      label: "DSH",
      class: "bg-cyan-500/15 text-cyan-600 dark:text-cyan-400",
    }
  }

  if (raw === "workbuddy") {
    return {
      label: "WorkBuddy",
      class: "bg-teal-500/15 text-teal-600 dark:text-teal-400",
    }
  }

  if (raw === "opencode") {
    return {
      label: "OpenCode",
      class: "bg-zinc-500/15 text-zinc-600 dark:text-zinc-400",
    }
  }

  if (raw === "pi") {
    return {
      label: "Pi",
      class: "bg-purple-500/15 text-purple-600 dark:text-purple-400",
    }
  }

  if (raw === "cursor") {
    return {
      label: "Cursor",
      class: "bg-sky-500/15 text-sky-600 dark:text-sky-400",
    }
  }

  if (raw === "grok") {
    return {
      label: "Grok",
      class: "bg-rose-500/15 text-rose-600 dark:text-rose-400",
    }
  }

  return {
    label: "Pigu",
    class: "bg-indigo-500/15 text-indigo-600 dark:text-indigo-400",
  }
}

// Loading a tab refreshes its metadata, not its place in the project list; completion (`time.idle`) and real activity
// events advance the session's timestamp so active and newly completed sessions float to the top.
export function mergeSidebarSessions(
  indexed: SessionInfo[],
  known: SessionInfo[],
  activity: (id: string) => number | undefined,
  indexLoaded = true,
) {
  const timestamps = new Map(indexed.map((session) => [session.id, session.time.updated]))

  const activeKnown = indexLoaded
    ? known.filter((session) => !session.id.startsWith("ses_ext_") || timestamps.has(session.id))
    : known

  return mergeHomeSessionIndex(
    indexed,
    activeKnown.map((session) => {
      const indexedUpdated = timestamps.get(session.id)

      if (indexedUpdated === undefined) return session
      const effective = Math.max(indexedUpdated, session.time.idle ?? 0)

      return { ...session, time: { ...session.time, updated: effective } }
    }),
  ).map((session) => {
    const updated = Math.max(session.time.idle ?? 0, activity(session.id) ?? 0)

    return updated > session.time.updated
      ? { ...session, time: { ...session.time, updated } }
      : session
  })
}
