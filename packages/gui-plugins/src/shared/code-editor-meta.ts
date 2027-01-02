/** Pure language detection and file editability guards (zero CodeMirror runtime imports). */

/** Maximum text byte length allowed in the built-in lightweight editor (2 MiB). */
export const MAX_EDITABLE_FILE_BYTES = 2 * 1024 * 1024

export type EditorLanguageId =
  | "javascript"
  | "jsx"
  | "typescript"
  | "tsx"
  | "json"
  | "html"
  | "xml"
  | "css"
  | "markdown"
  | "rust"
  | "python"
  | "go"
  | "sql"
  | "yaml"
  | "cpp"
  | "java"
  | "shell"
  | "toml"
  | "dockerfile"
  | "plain"

export type FileEditability =
  | { readonly editable: true; readonly language: EditorLanguageId }
  | { readonly editable: false; readonly reason: "virtual" | "binary" | "too-large" }

const EXTENSION_LANGUAGE: Readonly<Record<string, EditorLanguageId>> = {
  js: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "jsx",
  ts: "typescript",
  mts: "typescript",
  cts: "typescript",
  tsx: "tsx",
  json: "json",
  jsonc: "json",
  json5: "json",
  ipynb: "json",
  html: "html",
  htm: "html",
  vue: "html",
  svelte: "html",
  svg: "xml",
  xml: "xml",
  plist: "xml",
  xaml: "xml",
  css: "css",
  scss: "css",
  less: "css",
  md: "markdown",
  mdx: "markdown",
  markdown: "markdown",
  rs: "rust",
  py: "python",
  pyi: "python",
  go: "go",
  sql: "sql",
  yaml: "yaml",
  yml: "yaml",
  c: "cpp",
  h: "cpp",
  cc: "cpp",
  cpp: "cpp",
  cxx: "cpp",
  hh: "cpp",
  hpp: "cpp",
  hxx: "cpp",
  java: "java",
  kt: "java",
  kts: "java",
  sh: "shell",
  bash: "shell",
  zsh: "shell",
  fish: "shell",
  toml: "toml",
  ini: "toml",
  cfg: "toml",
}

const BASENAME_LANGUAGE: Readonly<Record<string, EditorLanguageId>> = {
  dockerfile: "dockerfile",
  makefile: "shell",
  ".bashrc": "shell",
  ".zshrc": "shell",
  ".profile": "shell",
  ".env": "shell",
  "cargo.lock": "toml",
}

export function detectEditorLanguage(pathOrLang: string): EditorLanguageId {
  const normalized = pathOrLang.trim().toLowerCase()

  if (!normalized) return "plain"

  // Support explicit language names passed from Sandbox (e.g. "html", "tsx", "react", "svg").
  if (normalized === "react") return "tsx"

  if (normalized in EXTENSION_LANGUAGE) return EXTENSION_LANGUAGE[normalized]!

  const base = normalized.split(/[/\\]/).at(-1) ?? normalized

  if (base in BASENAME_LANGUAGE) return BASENAME_LANGUAGE[base]!

  if (base.startsWith("dockerfile.")) return "dockerfile"

  if (base.startsWith(".env.")) return "shell"

  const dot = base.lastIndexOf(".")

  if (dot <= 0 || dot === base.length - 1) return "plain"

  return EXTENSION_LANGUAGE[base.slice(dot + 1)] ?? "plain"
}

export function hasBinaryNullByte(text: string) {
  const limit = Math.min(text.length, 8192)

  for (let i = 0; i < limit; i += 1) {
    if (text.charCodeAt(i) === 0) return true
  }

  return false
}

export function checkFileEditability(
  path: string,
  content: { readonly type?: string; readonly content?: string } | undefined,
): FileEditability {
  if (path.startsWith("skill://") || path.startsWith("/builtin/")) {
    return { editable: false, reason: "virtual" }
  }

  if (!content || content.type === "binary") {
    return { editable: false, reason: "binary" }
  }

  const text = content.content ?? ""

  if (hasBinaryNullByte(text)) {
    return { editable: false, reason: "binary" }
  }

  if (new TextEncoder().encode(text).byteLength > MAX_EDITABLE_FILE_BYTES) {
    return { editable: false, reason: "too-large" }
  }

  return { editable: true, language: detectEditorLanguage(path) }
}
