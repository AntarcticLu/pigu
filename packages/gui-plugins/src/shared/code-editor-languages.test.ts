import { describe, expect, test } from "bun:test"
import {
  checkFileEditability,
  detectEditorLanguage,
  hasBinaryNullByte,
  MAX_EDITABLE_FILE_BYTES,
} from "./code-editor-languages"

describe("code editor language & editability detection", () => {
  test.each([
    ["src/app.tsx", "tsx"],
    ["src/index.ts", "typescript"],
    ["scripts/run.mjs", "javascript"],
    ["crates/pigu-server/src/router.rs", "rust"],
    ["Cargo.toml", "toml"],
    ["Dockerfile", "dockerfile"],
    ["Dockerfile.prod", "dockerfile"],
    [".env.local", "shell"],
    ["docs/README.md", "markdown"],
    ["styles/main.css", "css"],
    ["assets/icon.svg", "xml"],
    ["react", "tsx"],
    ["html", "html"],
    ["unknown.xyz", "plain"],
  ] as const)("detects %s as %s", (input, expected) => {
    expect(detectEditorLanguage(input)).toBe(expected)
  })

  test("rejects virtual skills, binary content, null bytes, and oversized files", () => {
    expect(checkFileEditability("skill://demo/SKILL.md", { type: "text", content: "# hi" })).toEqual({
      editable: false,
      reason: "virtual",
    })
    expect(checkFileEditability("photo.png", { type: "binary", content: "" })).toEqual({
      editable: false,
      reason: "binary",
    })
    expect(hasBinaryNullByte("abc\u0000def")).toBe(true)
    expect(checkFileEditability("raw.dat", { type: "text", content: "abc\u0000def" })).toEqual({
      editable: false,
      reason: "binary",
    })
    expect(
      checkFileEditability("huge.log", { type: "text", content: "a".repeat(MAX_EDITABLE_FILE_BYTES + 1) }),
    ).toEqual({
      editable: false,
      reason: "too-large",
    })
    expect(checkFileEditability("src/main.rs", { type: "text", content: "fn main() {}" })).toEqual({
      editable: true,
      language: "rust",
    })
  })
})
