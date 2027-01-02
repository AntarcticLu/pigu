/** Pure path normalization helpers for file-tree create/rename dialogs. */

/** Normalizes a user-entered workspace relative path and rejects empty or parent-escaping values. */
export function normalizeRelativeEntryPath(raw: string): string | undefined {
  const cleaned = raw.trim().replaceAll("\\", "/").replace(/^\/+/, "").replace(/\/+$/, "")

  if (!cleaned || cleaned.includes("\u0000")) return undefined

  const parts = cleaned.split("/").filter((part) => part.length > 0 && part !== ".")

  if (parts.length === 0 || parts.some((part) => part === "..")) return undefined

  return parts.join("/")
}

/** Resolves the default directory prefix when creating an entry relative to a tree target. */
export function targetDirectoryPrefix(target?: { readonly path: string; readonly type: "file" | "directory" }): string {
  if (!target || !target.path) return ""

  const clean = target.path.replace(/\/+$/, "")

  if (!clean) return ""

  if (target.type === "directory") return `${clean}/`

  const slash = clean.lastIndexOf("/")

  return slash === -1 ? "" : `${clean.slice(0, slash)}/`
}
