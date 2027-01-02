import { describe, expect, test } from "bun:test"
import { normalizeRelativeEntryPath, targetDirectoryPrefix } from "./fs-path"

describe("file tree path normalization helpers", () => {
  test("normalizes valid relative paths and rejects traversal or empty input", () => {
    expect(normalizeRelativeEntryPath("src/utils.ts")).toBe("src/utils.ts")
    expect(normalizeRelativeEntryPath(" /src\\nested/file.rs/ ")).toBe("src/nested/file.rs")
    expect(normalizeRelativeEntryPath("./a/./b.md")).toBe("a/b.md")
    expect(normalizeRelativeEntryPath("")).toBeUndefined()
    expect(normalizeRelativeEntryPath("   ")).toBeUndefined()
    expect(normalizeRelativeEntryPath("../escape.ts")).toBeUndefined()
    expect(normalizeRelativeEntryPath("a/../../escape.ts")).toBeUndefined()
    expect(normalizeRelativeEntryPath("bad\u0000name.ts")).toBeUndefined()
  })

  test("resolves default parent directory prefix for tree targets", () => {
    expect(targetDirectoryPrefix(undefined)).toBe("")
    expect(targetDirectoryPrefix({ path: "src/components", type: "directory" })).toBe("src/components/")
    expect(targetDirectoryPrefix({ path: "src/components/", type: "directory" })).toBe("src/components/")
    expect(targetDirectoryPrefix({ path: "src/components/App.tsx", type: "file" })).toBe("src/components/")
    expect(targetDirectoryPrefix({ path: "README.md", type: "file" })).toBe("")
  })
})
