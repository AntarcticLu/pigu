import type { SessionMessageInfo, SessionMessageUser } from "@opencode/client/promise"

export function selectSessionUserMessages(messages: SessionMessageInfo[]) {
  return messages.filter((message): message is SessionMessageUser => message.type === "user")
}

export function selectVisibleSessionUserMessages(messages: SessionMessageUser[], revertMessageID?: string) {
  if (!revertMessageID) return messages

  const boundary = messages.findIndex((message) => message.id === revertMessageID)

  if (boundary !== -1) return messages.slice(0, boundary)

  return messages.filter((message) => message.id < revertMessageID)
}
