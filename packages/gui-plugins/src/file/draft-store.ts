/** Per-file editing state and unsaved draft transitions for the built-in file panel. */

export type FileDraftEntry = {
  readonly editing: boolean
  readonly baseContent: string
  readonly draft: string
  readonly saving: boolean
  /** Present when disk content changed externally while local unsaved edits exist. */
  readonly externalContent?: string
}

export function draftKey(sessionKey: string, path: string) {
  return `${sessionKey}\u0000${path}`
}

export function isDraftDirty(entry: FileDraftEntry | undefined) {
  return Boolean(entry && entry.draft !== entry.baseContent)
}

export function enterEdit(prev: FileDraftEntry | undefined, diskContent: string): FileDraftEntry {
  if (prev) return { ...prev, editing: true }

  return {
    editing: true,
    baseContent: diskContent,
    draft: diskContent,
    saving: false,
  }
}

export function exitEdit(prev: FileDraftEntry | undefined): FileDraftEntry | undefined {
  if (!prev) return undefined

  if (prev.draft === prev.baseContent && prev.externalContent === undefined) return undefined

  return { ...prev, editing: false }
}

export function updateDraft(
  prev: FileDraftEntry | undefined,
  diskContent: string,
  nextDraft: string,
): FileDraftEntry {
  const base = prev ? prev.baseContent : diskContent
  const externalContent =
    prev?.externalContent !== undefined && nextDraft === prev.externalContent ? undefined : prev?.externalContent

  return {
    editing: prev?.editing ?? true,
    baseContent: externalContent === undefined && prev?.externalContent !== undefined ? nextDraft : base,
    draft: nextDraft,
    saving: prev?.saving ?? false,
    externalContent,
  }
}

export function markSaving(prev: FileDraftEntry | undefined, saving: boolean): FileDraftEntry | undefined {
  if (!prev) return undefined

  if (prev.saving === saving) return prev

  return { ...prev, saving }
}

export function markSaved(prev: FileDraftEntry | undefined, savedContent: string): FileDraftEntry | undefined {
  if (!prev) return undefined

  const next: FileDraftEntry = {
    editing: prev.editing,
    baseContent: savedContent,
    draft: prev.draft,
    saving: false,
  }

  if (!next.editing && next.draft === next.baseContent) return undefined

  return next
}

export function applyExternalContent(
  prev: FileDraftEntry | undefined,
  diskContent: string,
): FileDraftEntry | undefined {
  if (!prev) return undefined

  if (prev.baseContent === diskContent && prev.externalContent === undefined) return prev

  // Clean local state automatically adopts external updates (e.g. AI edits).
  if (prev.draft === prev.baseContent) {
    return {
      ...prev,
      baseContent: diskContent,
      draft: diskContent,
      externalContent: undefined,
    }
  }

  // External content already matches what the user typed locally.
  if (prev.draft === diskContent) {
    if (!prev.editing) return undefined

    return {
      ...prev,
      baseContent: diskContent,
      externalContent: undefined,
    }
  }

  if (prev.externalContent === diskContent) return prev

  return {
    ...prev,
    externalContent: diskContent,
  }
}

export function acceptExternal(prev: FileDraftEntry | undefined): FileDraftEntry | undefined {
  if (!prev || prev.externalContent === undefined) return prev

  if (!prev.editing) return undefined

  return {
    editing: true,
    baseContent: prev.externalContent,
    draft: prev.externalContent,
    saving: false,
  }
}

export function keepLocal(prev: FileDraftEntry | undefined): FileDraftEntry | undefined {
  if (!prev || prev.externalContent === undefined) return prev

  // Advance baseContent to the latest disk snapshot so the conflict banner clears while
  // keeping `draft !== baseContent` (dirty = true) so Mod+S still saves the user's version.
  return {
    editing: prev.editing,
    baseContent: prev.externalContent,
    draft: prev.draft,
    saving: prev.saving,
  }
}

export function discardDraft(prev: FileDraftEntry | undefined, keepEditing = false): FileDraftEntry | undefined {
  if (!prev) return undefined

  if (!keepEditing) return undefined

  const disk = prev.externalContent ?? prev.baseContent

  return {
    editing: true,
    baseContent: disk,
    draft: disk,
    saving: false,
  }
}
