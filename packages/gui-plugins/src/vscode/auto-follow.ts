import type { SessionMessageInfo } from "@opencode/client/promise"
import { Option, Schema } from "effect"

const FILE_EDIT_TOOLS: readonly string[] = [
  "write",
  "edit",
  "patch",
  "apply_patch",
  "multiedit",
  "notebookedit",
  "write_to_file",
  "replace_file_content",
  "multi_replace_file_content",
  "edit_file",
]

const ToolInputSchema = Schema.Struct({
  filePath: Schema.optionalKey(Schema.String),
  file_path: Schema.optionalKey(Schema.String),
  path: Schema.optionalKey(Schema.String),
  notebook_path: Schema.optionalKey(Schema.String),
  TargetFile: Schema.optionalKey(Schema.String),
  patchText: Schema.optionalKey(Schema.String),
  patch: Schema.optionalKey(Schema.String),
  startLine: Schema.optionalKey(Schema.Number),
  StartLine: Schema.optionalKey(Schema.Number),
  line: Schema.optionalKey(Schema.Number),
})

const decodeToolInput = Schema.decodeUnknownOption(ToolInputSchema)

export type EditedFileTarget = {
  readonly id: string
  readonly path: string
  readonly line?: number
}

function extractPatchFilePath(patchText: string): string | undefined {
  const match = patchText.match(/^\*\*\*\s+(?:Update|Add)\s+File:\s+(.+)$/m)

  if (!match?.[1]) return undefined

  return match[1].trim() || undefined
}

type ToolInputRecord = Readonly<Record<string, Schema.Json | undefined>>

export function extractEditedFileFromTool(
  toolName: string,
  rawInput: ToolInputRecord | undefined,
): { readonly path: string; readonly line?: number } | undefined {
  const normalized = toolName.trim().toLowerCase()

  if (!FILE_EDIT_TOOLS.includes(normalized) || !rawInput) return undefined

  const decoded = decodeToolInput(rawInput)

  if (Option.isNone(decoded)) return undefined

  const input = decoded.value

  const directPath = (
    input.filePath ??
    input.file_path ??
    input.path ??
    input.notebook_path ??
    input.TargetFile ??
    ""
  ).trim()

  const patchSource = input.patchText ?? input.patch ?? ""
  const resolvedPath = directPath || (patchSource ? (extractPatchFilePath(patchSource) ?? "") : "")

  if (!resolvedPath) return undefined

  const rawLine = input.startLine ?? input.StartLine ?? input.line
  const validLine = rawLine !== undefined && Number.isFinite(rawLine) && rawLine > 0 ? Math.floor(rawLine) : undefined

  if (validLine !== undefined) {
    return { path: resolvedPath, line: validLine }
  }

  return { path: resolvedPath }
}

export function findLatestCompletedFileEdit(messages: readonly SessionMessageInfo[]): EditedFileTarget | undefined {
  for (let m = messages.length - 1; m >= 0; m -= 1) {
    const message = messages[m]

    if (!message || message.type !== "assistant") continue

    for (let p = message.content.length - 1; p >= 0; p -= 1) {
      const part = message.content[p]

      if (!part || part.type !== "tool" || part.state.status !== "completed") continue

      const extracted = extractEditedFileFromTool(part.name, part.state.input)

      if (!extracted) continue

      const id = `${message.id}:${part.id}`

      if (extracted.line !== undefined) {
        return { id, path: extracted.path, line: extracted.line }
      }

      return { id, path: extracted.path }
    }
  }

  return undefined
}

export function sameLocalDirectory(a: string, b: string): boolean {
  const normalize = (value: string) =>
    value
      .trim()
      .replaceAll("\\", "/")
      .replace(/^\/private(?=\/(?:tmp|var|etc)(?:\/|$))/, "")
      .replace(/\/+$/, "")

  const left = normalize(a)
  const right = normalize(b)

  return Boolean(left) && left === right
}
