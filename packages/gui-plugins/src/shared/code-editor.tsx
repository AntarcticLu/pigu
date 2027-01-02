// oxlint-disable-next-line no-restricted-imports -- bridges Solid reactive props into imperative CodeMirror 6 EditorView
import { createEffect, For, onCleanup, onMount, Show } from "solid-js"
import { closeBrackets, closeBracketsKeymap } from "@codemirror/autocomplete"
import { defaultKeymap, history, historyKeymap, indentWithTab, redo, undo } from "@codemirror/commands"
import { bracketMatching, foldGutter, foldKeymap, indentOnInput, syntaxHighlighting } from "@codemirror/language"
import { highlightSelectionMatches, openSearchPanel, search, searchKeymap } from "@codemirror/search"
import { Compartment, EditorState, Prec } from "@codemirror/state"
import {
  crosshairCursor,
  drawSelection,
  dropCursor,
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
  rectangularSelection,
} from "@codemirror/view"
import { classHighlighter } from "@lezer/highlight"
import { detectEditorLanguage, loadLanguageExtension, type EditorLanguageId } from "./code-editor-languages"

export type CodeEditorCursor = {
  readonly line: number
  readonly col: number
  readonly startLine: number
  readonly endLine: number
  readonly selectedText: string
}

export type CodeEditorHandle = {
  focus(): void
  undo(): void
  redo(): void
  openSearch(): void
  insertText(text: string, cursorOffset?: number): void
  getSelection(): { readonly text: string; readonly startLine: number; readonly endLine: number } | undefined
}

export interface CodeEditorProps {
  /** Current document text. */
  readonly value: string
  /** File path or language identifier used to load syntax highlighting lazily. */
  readonly pathOrLanguage: string
  /** Called whenever the user edits the document. */
  readonly onChange: (nextValue: string) => void
  /** Called on Mod+S. */
  readonly onSave?: () => void
  /** Called on Mod+E to switch between view and edit modes. */
  readonly onToggleMode?: () => void
  /** Called on Mod+Enter (e.g. run notebook cell in place). */
  readonly onRunCell?: () => void
  /** Called on Shift+Enter (e.g. run notebook cell and advance). */
  readonly onRunCellAndAdvance?: () => void
  /** Called whenever cursor position or text selection changes. */
  readonly onCursorChange?: (cursor: CodeEditorCursor) => void
  /** Enables soft line wrapping. */
  readonly wordWrap?: boolean
  /** Compact auto-height mode for inline notebook cells. */
  readonly compact?: boolean
  /** Disables editing when true. */
  readonly readOnly?: boolean
  /** Automatically focus the editor upon mount. */
  readonly autoFocus?: boolean
  /** Imperative handle callback for toolbar buttons. */
  readonly onReady?: (handle: CodeEditorHandle | null) => void
}

function readCursor(state: EditorState): CodeEditorCursor {
  const main = state.selection.main
  const headLine = state.doc.lineAt(main.head)
  const fromLine = state.doc.lineAt(main.from)
  const toLine = state.doc.lineAt(main.to)
  const selectedText = main.empty ? "" : state.sliceDoc(main.from, main.to)

  return {
    line: headLine.number,
    col: main.head - headLine.from + 1,
    startLine: fromLine.number,
    endLine: toLine.number,
    selectedText,
  }
}

export default function CodeEditor(props: CodeEditorProps) {
  let host: HTMLDivElement | undefined
  let view: EditorView | undefined
  let syncingExternal = false

  const languageCompartment = new Compartment()
  const wrapCompartment = new Compartment()
  const readOnlyCompartment = new Compartment()

  const languageId = (): EditorLanguageId => detectEditorLanguage(props.pathOrLanguage)

  const handle: CodeEditorHandle = {
    focus() {
      view?.focus()
    },
    undo() {
      if (view) undo(view)
    },
    redo() {
      if (view) redo(view)
    },
    openSearch() {
      if (view) openSearchPanel(view)
    },
    insertText(text: string, cursorOffset?: number) {
      if (!view) return
      const main = view.state.selection.main
      const caret = main.from + (cursorOffset ?? text.length)
      view.dispatch({
        changes: { from: main.from, to: main.to, insert: text },
        selection: { anchor: caret },
      })
      view.focus()
    },
    getSelection() {
      if (!view) return undefined
      const cursor = readCursor(view.state)

      if (!cursor.selectedText) return undefined

      return {
        text: cursor.selectedText,
        startLine: cursor.startLine,
        endLine: cursor.endLine,
      }
    },
  }

  onMount(() => {
    if (!host) return

    const updateListener = EditorView.updateListener.of((update) => {
      if (update.docChanged && !syncingExternal) {
        props.onChange(update.state.doc.toString())
      }

      if (update.docChanged || update.selectionSet) {
        props.onCursorChange?.(readCursor(update.state))
      }
    })

    const customKeys = Prec.highest(
      keymap.of([
        {
          key: "Mod-s",
          preventDefault: true,
          run: () => {
            props.onSave?.()

            return true
          },
        },
        {
          key: "Mod-e",
          preventDefault: true,
          run: () => {
            if (!props.onToggleMode) return false
            props.onToggleMode()

            return true
          },
        },
        {
          key: "Mod-Enter",
          preventDefault: true,
          run: () => {
            if (!props.onRunCell) return false
            props.onRunCell()

            return true
          },
        },
        {
          key: "Shift-Enter",
          preventDefault: true,
          run: () => {
            if (!props.onRunCellAndAdvance) return false
            props.onRunCellAndAdvance()

            return true
          },
        },
      ]),
    )

    const state = EditorState.create({
      doc: props.value,
      extensions: [
        lineNumbers(),
        highlightActiveLineGutter(),
        highlightSpecialChars(),
        history(),
        ...(props.compact ? [] : [foldGutter()]),
        drawSelection(),
        dropCursor(),
        EditorState.allowMultipleSelections.of(true),
        indentOnInput(),
        syntaxHighlighting(classHighlighter),
        bracketMatching(),
        closeBrackets(),
        rectangularSelection(),
        crosshairCursor(),
        highlightActiveLine(),
        highlightSelectionMatches(),
        ...(props.compact ? [] : [search({ top: true })]),
        customKeys,
        keymap.of([
          ...closeBracketsKeymap,
          ...defaultKeymap,
          ...(props.compact ? [] : searchKeymap),
          ...historyKeymap,
          ...(props.compact ? [] : foldKeymap),
          indentWithTab,
        ]),
        languageCompartment.of([]),
        wrapCompartment.of(props.wordWrap !== false ? EditorView.lineWrapping : []),
        readOnlyCompartment.of(EditorState.readOnly.of(Boolean(props.readOnly))),
        updateListener,
      ],
    })

    view = new EditorView({ state, parent: host })
    props.onCursorChange?.(readCursor(view.state))
    props.onReady?.(handle)

    if (props.autoFocus) {
      queueMicrotask(() => view?.focus())
    }
  })

  // Lazily load and swap the syntax grammar whenever the file path or language changes.
  createEffect(() => {
    const lang = languageId()
    let cancelled = false

    void loadLanguageExtension(lang).then((ext) => {
      if (cancelled || !view) return
      view.dispatch({
        effects: languageCompartment.reconfigure(ext ?? []),
      })
    })

    onCleanup(() => {
      cancelled = true
    })
  })

  // Sync external document changes (e.g. AI edit accepted or draft discarded) without clobbering user typing.
  createEffect(() => {
    const nextValue = props.value

    if (!view) return

    const current = view.state.doc.toString()

    if (nextValue === current) return

    syncingExternal = true
    const anchor = Math.min(view.state.selection.main.anchor, nextValue.length)
    const head = Math.min(view.state.selection.main.head, nextValue.length)

    view.dispatch({
      changes: { from: 0, to: current.length, insert: nextValue },
      selection: { anchor, head },
    })
    syncingExternal = false
  })

  createEffect(() => {
    const wrap = props.wordWrap !== false

    if (!view) return

    view.dispatch({
      effects: wrapCompartment.reconfigure(wrap ? EditorView.lineWrapping : []),
    })
  })

  createEffect(() => {
    const ro = Boolean(props.readOnly)

    if (!view) return

    view.dispatch({
      effects: readOnlyCompartment.reconfigure(EditorState.readOnly.of(ro)),
    })
  })

  onCleanup(() => {
    props.onReady?.(null)
    view?.destroy()
    view = undefined
  })

  const touchKeys: readonly { readonly label: string; readonly action: () => void }[] = [
    { label: "Tab", action: () => handle.insertText("  ") },
    { label: "()", action: () => handle.insertText("()", 1) },
    { label: "{}", action: () => handle.insertText("{}", 1) },
    { label: "[]", action: () => handle.insertText("[]", 1) },
    { label: '""', action: () => handle.insertText('""', 1) },
    { label: ":", action: () => handle.insertText(":") },
    { label: "=", action: () => handle.insertText(" = ") },
    { label: "Undo", action: () => handle.undo() },
    ...(props.onSave ? [{ label: "Save", action: () => props.onSave?.() }] : []),
  ]

  return (
    <div data-slot="pigu-code-editor-shell" data-compact={props.compact ? "" : undefined}>
      <div ref={host} data-slot="pigu-code-editor" data-compact={props.compact ? "" : undefined} />
      <Show when={!props.compact && !props.readOnly}>
        <div data-slot="pigu-code-touch-bar" role="toolbar" aria-label="Coding shortcuts">
          <For each={touchKeys}>
            {(item) => (
              <button
                type="button"
                data-slot="pigu-code-touch-key"
                onPointerDown={(event) => {
                  event.preventDefault()
                  item.action()
                }}
              >
                {item.label}
              </button>
            )}
          </For>
        </div>
      </Show>
    </div>
  )
}
