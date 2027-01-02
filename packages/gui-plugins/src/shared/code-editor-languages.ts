import type { Extension } from "@codemirror/state"
import type { EditorLanguageId } from "./code-editor-meta"

export {
  checkFileEditability,
  detectEditorLanguage,
  hasBinaryNullByte,
  MAX_EDITABLE_FILE_BYTES,
  type EditorLanguageId,
  type FileEditability,
} from "./code-editor-meta"

export async function loadLanguageExtension(language: EditorLanguageId): Promise<Extension | null> {
  if (language === "plain") return null

  if (language === "javascript" || language === "jsx" || language === "typescript" || language === "tsx") {
    const { javascript } = await import("@codemirror/lang-javascript")

    return javascript({
      jsx: language === "jsx" || language === "tsx",
      typescript: language === "typescript" || language === "tsx",
    })
  }

  if (language === "json") {
    const { json } = await import("@codemirror/lang-json")

    return json()
  }

  if (language === "html") {
    const { html } = await import("@codemirror/lang-html")

    return html({ autoCloseTags: true })
  }

  if (language === "xml") {
    const { xml } = await import("@codemirror/lang-xml")

    return xml()
  }

  if (language === "css") {
    const { css } = await import("@codemirror/lang-css")

    return css()
  }

  if (language === "markdown") {
    const { markdown } = await import("@codemirror/lang-markdown")

    return markdown()
  }

  if (language === "rust") {
    const { rust } = await import("@codemirror/lang-rust")

    return rust()
  }

  if (language === "python") {
    const { python } = await import("@codemirror/lang-python")

    return python()
  }

  if (language === "go") {
    const { go } = await import("@codemirror/lang-go")

    return go()
  }

  if (language === "sql") {
    const { sql } = await import("@codemirror/lang-sql")

    return sql()
  }

  if (language === "yaml") {
    const { yaml } = await import("@codemirror/lang-yaml")

    return yaml()
  }

  if (language === "cpp") {
    const { cpp } = await import("@codemirror/lang-cpp")

    return cpp()
  }

  if (language === "java") {
    const { java } = await import("@codemirror/lang-java")

    return java()
  }

  if (language === "shell") {
    const [{ StreamLanguage }, { shell }] = await Promise.all([
      import("@codemirror/language"),
      import("@codemirror/legacy-modes/mode/shell"),
    ])

    return StreamLanguage.define(shell)
  }

  if (language === "toml") {
    const [{ StreamLanguage }, { toml }] = await Promise.all([
      import("@codemirror/language"),
      import("@codemirror/legacy-modes/mode/toml"),
    ])

    return StreamLanguage.define(toml)
  }

  if (language === "dockerfile") {
    const [{ StreamLanguage }, { dockerFile }] = await Promise.all([
      import("@codemirror/language"),
      import("@codemirror/legacy-modes/mode/dockerfile"),
    ])

    return StreamLanguage.define(dockerFile)
  }

  return null
}
