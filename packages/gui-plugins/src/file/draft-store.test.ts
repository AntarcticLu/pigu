import { describe, expect, test } from "bun:test"
import {
  acceptExternal,
  applyExternalContent,
  discardDraft,
  draftKey,
  enterEdit,
  exitEdit,
  isDraftDirty,
  keepLocal,
  markSaved,
  markSaving,
  updateDraft,
} from "./draft-store"

describe("file draft store transitions", () => {
  test("enters and exits clean edit mode without leaving stale entries", () => {
    const entered = enterEdit(undefined, "hello")
    expect(entered.editing).toBe(true)
    expect(isDraftDirty(entered)).toBe(false)

    expect(exitEdit(entered)).toBeUndefined()
  })

  test("preserves unsaved draft across exitEdit and re-entry", () => {
    const entered = enterEdit(undefined, "const a = 1")
    const edited = updateDraft(entered, "const a = 1", "const a = 2")
    expect(isDraftDirty(edited)).toBe(true)

    const exited = exitEdit(edited)
    expect(exited?.editing).toBe(false)
    expect(exited?.draft).toBe("const a = 2")
    expect(isDraftDirty(exited)).toBe(true)

    const reentered = enterEdit(exited, "const a = 1")
    expect(reentered.editing).toBe(true)
    expect(reentered.draft).toBe("const a = 2")
  })

  test("handles save completion including concurrent typing during save", () => {
    const edited = updateDraft(enterEdit(undefined, "v1"), "v1", "v2")
    const saving = markSaving(edited, true)
    expect(saving?.saving).toBe(true)

    // User types v3 while v2 is still being written to disk.
    const typedMore = updateDraft(saving, "v1", "v3")
    const afterSave = markSaved(typedMore, "v2")
    expect(afterSave?.saving).toBe(false)
    expect(afterSave?.baseContent).toBe("v2")
    expect(afterSave?.draft).toBe("v3")
    expect(isDraftDirty(afterSave)).toBe(true)

    // Saving v3 makes it clean.
    const clean = markSaved(afterSave, "v3")
    expect(isDraftDirty(clean)).toBe(false)
  })

  test("auto-syncs external changes when clean, and flags conflict when dirty", () => {
    const clean = enterEdit(undefined, "disk-1")
    const synced = applyExternalContent(clean, "disk-2")
    expect(synced?.baseContent).toBe("disk-2")
    expect(synced?.draft).toBe("disk-2")
    expect(synced?.externalContent).toBeUndefined()
    expect(isDraftDirty(synced)).toBe(false)

    const dirty = updateDraft(synced, "disk-2", "local-edit")
    const conflicted = applyExternalContent(dirty, "ai-edit")
    expect(conflicted?.externalContent).toBe("ai-edit")
    expect(conflicted?.draft).toBe("local-edit")

    // Keeping local clears the conflict banner while keeping dirty = true.
    const kept = keepLocal(conflicted)
    expect(kept?.externalContent).toBeUndefined()
    expect(kept?.draft).toBe("local-edit")
    expect(kept?.baseContent).toBe("ai-edit")
    expect(isDraftDirty(kept)).toBe(true)

    // Another watcher ping with the same disk content does not re-open the banner.
    expect(applyExternalContent(kept, "ai-edit")).toBe(kept)

    // Accepting external replaces the draft with the disk version and clears dirty state.
    const accepted = acceptExternal(conflicted)
    expect(accepted?.draft).toBe("ai-edit")
    expect(accepted?.baseContent).toBe("ai-edit")
    expect(accepted?.externalContent).toBeUndefined()
    expect(isDraftDirty(accepted)).toBe(false)
  })

  test("discardDraft resets to latest disk content", () => {
    const dirty = updateDraft(enterEdit(undefined, "v1"), "v1", "v2")
    const conflicted = applyExternalContent(dirty, "v3")

    expect(discardDraft(conflicted, false)).toBeUndefined()

    const reset = discardDraft(conflicted, true)
    expect(reset?.editing).toBe(true)
    expect(reset?.draft).toBe("v3")
    expect(reset?.baseContent).toBe("v3")
    expect(isDraftDirty(reset)).toBe(false)
  })

  test("draftKey isolates sessions and paths", () => {
    expect(draftKey("s1", "a.ts")).not.toBe(draftKey("s2", "a.ts"))
    expect(draftKey("s1", "a.ts")).not.toBe(draftKey("s1", "b.ts"))
  })
})
