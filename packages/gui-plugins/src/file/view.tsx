import {
  // oxlint-disable-next-line no-restricted-imports -- reconciles external disk reloads into draft store and resets per-file Python run output
  createEffect,
  createMemo,
  createSignal,
  ErrorBoundary,
  lazy,
  Match,
  on,
  onCleanup,
  onMount,
  Show,
  Suspense,
  Switch,
} from "solid-js"
import { createStore } from "solid-js/store"
import { Dynamic } from "solid-js/web"
import { makeEventListener } from "@solid-primitives/event-listener"
import type { FileSearchHandle } from "@opencode/session-ui/file"
import { useFileComponent } from "@opencode/ui/context/file"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Tooltip } from "@opencode/ui/tooltip"
import { showToast } from "@opencode/ui/toast"
import { cloneSelectedLineRange, previewSelectedLines } from "@opencode/session-ui/pierre/selection-bridge"
import { createLineCommentControllerV2 } from "@opencode/session-ui/v2/line-comment-annotations-v2"
import { sampledChecksum } from "@opencode/util/encode"
import { getFilename } from "@opencode/util/path"
import { uuid } from "@opencode/util/uuid"
import { LineCommentOverflowIcon } from "@opencode/ui/line-comment"
import { Menu } from "@opencode/ui/menu"
import { createKeyed, usePlugin, type LineRange, type MountedSession, type SessionScreen } from "@opencode/plugin/gui"
import { artifactKind } from "@opencode/util/artifact"
import type { CodeEditorCursor, CodeEditorHandle } from "../shared/code-editor"
import { checkFileEditability } from "../shared/code-editor-meta"
import ArtifactView from "./artifact-view"
import { useShared } from "./context"
import { isDraftDirty } from "./draft-store"
import { executeNotebookCell, fetchNotebookKernels, interruptNotebookKernel } from "./notebook-client"
import { formatErrorForComposer, type NotebookOutput } from "./notebook-model"
import { NotebookOutputs } from "./notebook-outputs"
import { fileTabPath } from "./path"

const CodeEditor = lazy(() => import("../shared/code-editor"))

type FileSelection = { startLine: number; endLine: number; startChar: number; endChar: number }

function selectionFromLines(range: LineRange): FileSelection {
  const startLine = Math.min(range.start, range.end)
  const endLine = Math.max(range.start, range.end)

  return {
    startLine,
    endLine,
    startChar: 0,
    endChar: 0,
  }
}

const selectionSide = (range: LineRange) => range.endSide ?? range.side ?? "additions"

function FileCommentMenu(props: {
  moreLabel: string
  editLabel: string
  deleteLabel: string
  onEdit: VoidFunction
  onDelete: VoidFunction
}) {
  return (
    <div onMouseDown={(event) => event.stopPropagation()} onClick={(event) => event.stopPropagation()}>
      <Menu gutter={4}>
        <Menu.Trigger as="button" type="button" data-slot="line-comment-v2-overflow" aria-label={props.moreLabel}>
          <LineCommentOverflowIcon />
        </Menu.Trigger>
        <Menu.Portal>
          <Menu.Content>
            <Menu.Item onSelect={props.onEdit}>{props.editLabel}</Menu.Item>
            <Menu.Item onSelect={props.onDelete}>{props.deleteLabel}</Menu.Item>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
    </div>
  )
}

type ScrollPos = { x: number; y: number }

type ScrollSyncState = { scroll?: HTMLDivElement; scrollFrame?: number; restoreFrame?: number; pending?: ScrollPos }

type NoteState = { openedComment: string | null; commenting: LineRange | null; selected: LineRange | null }

type FindState = { find: FileSearchHandle | null }

function createScrollSync(input: { get: () => ScrollPos | undefined; set: (pos: ScrollPos) => void }) {
  const state: ScrollSyncState = {}
  const [code, setCode] = createSignal<HTMLElement[]>([])

  const getCode = () => {
    const el = state.scroll

    if (!el) return []

    const host = el.querySelector("diffs-container")

    if (!(host instanceof HTMLElement)) return []

    const root = host.shadowRoot

    if (!root) return []

    return Array.from(root.querySelectorAll("[data-code]")).filter(
      (node): node is HTMLElement => node instanceof HTMLElement && node.clientWidth > 0,
    )
  }

  const save = (next: ScrollPos) => {
    state.pending = next

    if (state.scrollFrame !== undefined) return

    state.scrollFrame = requestAnimationFrame(() => {
      state.scrollFrame = undefined

      const out = state.pending
      state.pending = undefined

      if (!out) return

      input.set(out)
    })
  }

  const onCodeScroll = (event: Event) => {
    const el = state.scroll

    if (!el) return

    const target = event.currentTarget

    if (!(target instanceof HTMLElement)) return

    save({
      x: target.scrollLeft,
      y: el.scrollTop,
    })
  }

  const sync = () => {
    const next = getCode()
    const current = code()

    if (next.length === current.length && next.every((el, i) => el === current[i])) return
    setCode(next)
  }

  const restore = () => {
    const el = state.scroll

    if (!el) return

    const pos = input.get()

    if (!pos) return

    sync()

    if (code().length > 0) {
      for (const item of code()) {
        if (item.scrollLeft !== pos.x) item.scrollLeft = pos.x
      }
    }

    if (el.scrollTop !== pos.y) el.scrollTop = pos.y

    if (code().length > 0) return

    if (el.scrollLeft !== pos.x) el.scrollLeft = pos.x
  }

  const queueRestore = () => {
    if (state.restoreFrame !== undefined) return

    state.restoreFrame = requestAnimationFrame(() => {
      state.restoreFrame = undefined
      restore()
    })
  }

  const handleScroll = (event: Event & { currentTarget: HTMLDivElement }) => {
    if (code().length === 0) sync()

    save({
      x: code()[0]?.scrollLeft ?? event.currentTarget.scrollLeft,
      y: event.currentTarget.scrollTop,
    })
  }

  // The diff's code columns scroll on their own; listen to the ones on screen.
  createKeyed(code, (items) => items.forEach((item) => makeEventListener(item, "scroll", onCodeScroll)))

  const setViewport = (el: HTMLDivElement) => {
    state.scroll = el
    // The ref runs before the file renders into the element.
    onMount(restore)
  }

  onCleanup(() => {
    if (state.scrollFrame !== undefined) cancelAnimationFrame(state.scrollFrame)

    if (state.restoreFrame !== undefined) cancelAnimationFrame(state.restoreFrame)
  })

  return {
    handleScroll,
    queueRestore,
    setViewport,
  }
}

export function SessionFileView(props: { session: MountedSession; screen: SessionScreen; id: string }) {
  const ctx = usePlugin()
  const layout = ctx.layout
  const shared = useShared()
  const fileComponent = useFileComponent()
  const file = props.screen.file
  const comment = props.screen.comment
  const composer = props.screen.composer
  // The stored side tab key doubles as the scroll key, as it did before plugins.
  const key = () => `file:${props.id}`
  const active = () => shared.active(props.session, props.id)

  const state: FindState = { find: null }

  const search = {
    register: (handle: FileSearchHandle | null) => {
      state.find = handle
    },
  }

  const path = createMemo(() => fileTabPath(file, props.id))

  const current = createMemo(() => {
    const p = path()

    if (!p) return

    return file.get(p)
  })

  const contents = createMemo(() => current()?.content?.content ?? "")
  const cacheKey = createMemo(() => sampledChecksum(contents()))
  const draftEntry = createMemo(() => {
    const p = path()

    return p ? shared.drafts.get(props.session.key, p) : undefined
  })
  const editing = () => Boolean(draftEntry()?.editing)
  const dirty = () => isDraftDirty(draftEntry())
  const saving = () => Boolean(draftEntry()?.saving)
  const hasExternalConflict = () => draftEntry()?.externalContent !== undefined
  const editorText = () => draftEntry()?.draft ?? contents()
  const editability = createMemo(() => checkFileEditability(path() ?? "", current()?.content))
  const [wordWrap, setWordWrap] = createSignal(true)
  const [pyRunning, setPyRunning] = createSignal(false)
  const [pyStage, setPyStage] = createSignal<string | undefined>(undefined)
  const [pyOutputs, setPyOutputs] = createSignal<readonly NotebookOutput[] | undefined>(undefined)
  const [pyEngineUsed, setPyEngineUsed] = createSignal<"native" | "wasm" | undefined>(undefined)
  const [cursor, setCursor] = createSignal<CodeEditorCursor>({
    line: 1,
    col: 1,
    startLine: 1,
    endLine: 1,
    selectedText: "",
  })
  let editorHandle: CodeEditorHandle | null = null

  const isPythonFile = () => (path() ?? "").toLowerCase().endsWith(".py")
  const pyKey = () => `${props.session.key}\n${file.root}\n${path() ?? ""}`

  const runPythonFile = async () => {
    const p = path()

    if (!p || !isPythonFile() || pyRunning()) return

    setPyRunning(true)
    setPyStage(undefined)

    try {
      let useNative = false

      try {
        const kernels = await fetchNotebookKernels(props.session, file.root, p)
        useNative = kernels.interpreters.length > 0
      } catch {
        useNative = false
      }

      setPyEngineUsed(useNative ? "native" : "wasm")
      const result = useNative
        ? await executeNotebookCell(props.session, file.root, { path: p, code: editorText() })
        : await shared.pyodide.execute(pyKey(), editorText(), (stage) => setPyStage(stage))

      setPyOutputs(result.outputs.length > 0 ? result.outputs : [{ output_type: "stream", name: "stdout", text: "" }])
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      setPyOutputs([
        {
          output_type: "error",
          ename: "ExecutionError",
          evalue: message,
          traceback: [message],
        },
      ])
    } finally {
      setPyStage(undefined)
      setPyRunning(false)
    }
  }

  const stopPythonFile = () => {
    const p = path()

    if (!p || !pyRunning()) return

    if (pyEngineUsed() === "native") {
      void interruptNotebookKernel(props.session, file.root, p).catch(() => undefined)

      return
    }

    shared.pyodide.interrupt(pyKey())
  }

  const askAiFixPythonError = (output: NotebookOutput) => {
    const p = path()

    if (!p) return
    const text = formatErrorForComposer(p, 0, editorText(), output)

    if (!text) return
    const commentID = uuid()
    composer.attach({
      type: "quote",
      commentID,
      text,
      source: {
        label: ctx.t("notebook.askAiFix"),
        icon: "outline-hexagonal-warning",
        subject: getFilename(p) || p,
      },
    })
    composer.focus(commentID)
  }

  // Plain text keeps the code view; every other kind is rendered by ArtifactView.
  const artifact = createMemo(() => {
    const content = current()?.content

    return content?.type === "binary" || artifactKind(path() ?? "") !== "text"
  })

  // Reconcile disk changes (e.g. AI edits via file watcher) with local draft state.
  createEffect(() => {
    const p = path()
    const loaded = current()?.loaded
    const disk = contents()

    if (!p || !loaded) return
    shared.drafts.external(props.session.key, p, disk)
  })

  const editDisabledMessage = () => {
    const check = editability()

    if (check.editable) return undefined

    if (check.reason === "virtual") return ctx.t("editor.disabled.virtual")

    if (check.reason === "too-large") return ctx.t("editor.disabled.tooLarge")

    return ctx.t("editor.disabled.binary")
  }

  const toggleEditMode = () => {
    const p = path()

    if (!p || !current()?.loaded) return

    if (editing()) {
      shared.drafts.exit(props.session.key, p)

      return
    }

    const reason = editDisabledMessage()

    if (reason) {
      showToast({ variant: "default", title: reason })

      return
    }

    shared.drafts.enter(props.session.key, p, contents())
  }

  const saveFile = async () => {
    const p = path()
    const entry = draftEntry()

    if (!p || !entry || entry.saving || !isDraftDirty(entry)) return

    const contentToSave = entry.draft
    shared.drafts.setSaving(props.session.key, p, true)

    await file
      .write(p, contentToSave)
      .then(() => {
        shared.drafts.markSaved(props.session.key, p, contentToSave)
        showToast({ variant: "success", title: ctx.t("editor.saved", { name: getFilename(p) || p }) })
      })
      .catch((cause: unknown) => {
        shared.drafts.setSaving(props.session.key, p, false)
        showToast({
          variant: "error",
          title: ctx.t("editor.saveFailed"),
          description: cause instanceof Error ? cause.message : String(cause),
        })
      })
  }

  const copyDisplayedContent = () => {
    void ctx.system
      .copy(editorText())
      .then(() => {
        if (!ctx.signal.aborted) showToast({ variant: "success", title: ctx.t("common.copied") })
      })
      .catch(() => {
        if (!ctx.signal.aborted) showToast({ variant: "error", title: ctx.t("common.requestFailed") })
      })
  }

  const quoteEditorSelectionToComposer = () => {
    const p = path()
    const selected = editorHandle?.getSelection()

    if (!p || !selected) return

    const range =
      selected.startLine === selected.endLine ? `L${selected.startLine}` : `L${selected.startLine}-${selected.endLine}`
    const commentID = uuid()
    const snippet = selected.text.slice(0, 4000)

    composer.attach({
      type: "quote",
      commentID,
      text: `[${p}:${range}]\n\`\`\`\n${snippet}\n\`\`\``,
      source: {
        label: ctx.t("editor.quoteLabel"),
        icon: "code-slash",
        subject: `${getFilename(p) || p}:${range}`,
      },
    })
    composer.focus(commentID)
  }

  createKeyed(
    () => {
      const p = path()

      return p ? { session: props.session.key, path: p } : undefined
    },
    (target) =>
      onCleanup(
        shared.editActions.register(target.session, target.path, {
          toggleEdit: toggleEditMode,
          save: () => void saveFile(),
        }),
      ),
    { equals: (previous, next) => previous?.session === next?.session && previous?.path === next?.path },
  )

  const selectedLines = createMemo<LineRange | null>(() => {
    const p = path()

    if (!p) return null

    if (file.ready()) return file.selection.get(p) ?? null

    return shared.handoff.get(props.session.key, p) ?? null
  })

  const scrollSync = createScrollSync({
    get: () => layout.scroll.get(props.session, key()),
    set: (pos) => layout.scroll.set(props.session, key(), pos),
  })

  const selectionPreview = (source: string, selection: FileSelection) => {
    return previewSelectedLines(source, {
      start: selection.startLine,
      end: selection.endLine,
    })
  }

  const buildPreview = (filePath: string, lines: LineRange) => {
    const source = filePath === path() ? contents() : file.get(filePath)?.content?.content

    if (!source) return undefined

    return selectionPreview(source, selectionFromLines(lines))
  }

  const addCommentToContext = (input: {
    file: string
    selection: LineRange
    comment: string
    preview?: string
    origin?: "review" | "file"
  }) => {
    const selection = selectionFromLines(input.selection)
    const preview = input.preview ?? buildPreview(input.file, input.selection)

    const saved = comment.add({
      file: input.file,
      selection: input.selection,
      comment: input.comment,
    })

    composer.attach({
      type: "file",
      path: input.file,
      selection,
      comment: input.comment,
      commentID: saved.id,
      commentOrigin: input.origin,
      preview,
    })
  }

  const updateCommentInContext = (input: { id: string; file: string; selection: LineRange; comment: string }) => {
    comment.update(input.id, input.comment)
    const preview = input.file === path() ? buildPreview(input.file, input.selection) : undefined
    // The composer keeps a chip's preview unless the update names a new one.
    composer.update(input.id, preview ? { comment: input.comment, preview } : { comment: input.comment })
  }

  const removeCommentFromContext = (input: { id: string; file: string }) => {
    comment.remove(input.id)
    composer.detach(input.id)
  }

  const fileComments = createMemo(() => {
    const p = path()

    if (!p) return []

    return [...comment.list(p)]
  })

  const commentedLines = createMemo(() => fileComments().map((comment) => comment.selection))

  const [note, setNote] = createStore<NoteState>({ openedComment: null, commenting: null, selected: null })

  const syncSelected = (range: LineRange | null) => {
    const p = path()

    if (!p) return
    file.selection.set(p, range ? cloneSelectedLineRange(range) : null)
  }

  const activeSelection = () => note.selected ?? selectedLines()

  const commentsUi = createLineCommentControllerV2({
    comments: fileComments,
    label: ctx.t("ui.lineComment.submit"),
    draftKey: () => path() ?? props.id,
    mention: {
      items: (query) => file.search(query, { kind: "any" }),
    },
    getSide: selectionSide,
    state: {
      opened: () => note.openedComment,
      setOpened: (id) => setNote("openedComment", id),
      selected: () => note.selected,
      setSelected: (range) => setNote("selected", range),
      commenting: () => note.commenting,
      setCommenting: (range) => setNote("commenting", range),
      syncSelected,
      hoverSelected: syncSelected,
    },
    onSubmit: ({ comment, selection }) => {
      const p = path()

      if (!p) return
      addCommentToContext({ file: p, selection, comment, origin: "file" })
    },
    onUpdate: ({ id, comment, selection }) => {
      const p = path()

      if (!p) return
      updateCommentInContext({ id, file: p, selection, comment })
    },
    onDelete: (comment) => {
      const p = path()

      if (!p) return
      removeCommentFromContext({ id: comment.id, file: p })
    },
    editSubmitLabel: ctx.t("common.save"),
    renderCommentActions: (_, controls) => (
      <FileCommentMenu
        moreLabel={ctx.t("common.moreOptions")}
        editLabel={ctx.t("common.edit")}
        deleteLabel={ctx.t("common.delete")}
        onEdit={controls.edit}
        onDelete={controls.remove}
      />
    ),
  })

  // Mod+F finds in the shown file; Mod+E toggles edit mode; Mod+S saves unsaved edits.
  makeEventListener(
    window,
    "keydown",
    (event: KeyboardEvent) => {
      if (!active()) return

      if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return

      const lower = event.key.toLowerCase()

      if (lower === "f") {
        event.preventDefault()
        event.stopPropagation()

        if (editing()) {
          editorHandle?.openSearch()

          return
        }

        state.find?.focus()

        return
      }

      if (lower === "e") {
        if (!current()?.loaded) return
        event.preventDefault()
        event.stopPropagation()
        toggleEditMode()

        return
      }

      if (lower === "s" && (editing() || dirty())) {
        event.preventDefault()
        event.stopPropagation()
        void saveFile()
      }
    },
    { capture: true },
  )

  // A new path, e.g. after the workspace directory changes, drops the comment draft and selection of the old one.
  const moved = createMemo(on(path, () => ({}), { defer: true }))

  createKeyed(moved, () => commentsUi.note.reset())

  // A comment focused elsewhere, e.g. from its composer chip, opens here once this file shows.
  createKeyed(
    () => {
      const focus = comment.focus.current()
      const p = path()

      if (!focus || !p || focus.file !== p || !active()) return

      const target = fileComments().find((item) => item.id === focus.id)

      return target && { target }
    },
    (focus) => {
      commentsUi.note.openComment(focus.target.id, focus.target.selection, { cancelDraft: true })
      requestAnimationFrame(() => comment.focus.set(null))
    },
  )

  const previous = { loaded: false, ready: false, active: false }

  createKeyed(
    () => {
      const p = path()

      return p ? { session: props.session.key, path: p } : undefined
    },
    (target) =>
      onCleanup(
        shared.reveal.register(target.session, target.path, () => {
          setNote("selected", null)
          scrollSync.queueRestore()
        }),
      ),
    { equals: (previous, next) => previous?.session === next?.session && previous?.path === next?.path },
  )

  // Restores the stored scroll when the file loads, its view state loads, or the tab shows a loaded file again.
  createKeyed(
    () => ({ loaded: !!current()?.loaded, ready: file.ready(), shown: active() }),
    (next) => {
      const restore =
        (next.loaded && !previous.loaded) ||
        (next.ready && !previous.ready) ||
        (next.shown && next.loaded && !previous.active)

      previous.loaded = next.loaded
      previous.ready = next.ready
      previous.active = next.shown

      if (restore) scrollSync.queueRestore()
    },
    {
      // The file's content changing while it stays loaded is the same key.
      equals: (previous, next) =>
        previous.loaded === next.loaded && previous.ready === next.ready && previous.shown === next.shown,
    },
  )

  const renderFile = () => (
    <div class="relative overflow-hidden pb-40">
      <Dynamic
        component={fileComponent}
        mode="text"
        file={{
          name: path() ?? "",
          contents: contents(),
          cacheKey: cacheKey(),
        }}
        enableLineSelection
        enableGutterUtility
        selectedLines={activeSelection()}
        commentedLines={commentedLines()}
        onRendered={() => {
          scrollSync.queueRestore()
        }}
        annotations={commentsUi.annotations()}
        renderAnnotation={commentsUi.renderAnnotation}
        renderGutterUtility={commentsUi.renderGutterUtility}
        onLineSelected={(range: LineRange | null) => {
          commentsUi.onLineSelected(range)
        }}
        onLineSelectionEnd={(range: LineRange | null) => {
          if (!range) {
            commentsUi.note.select(null)
            commentsUi.note.cancelDraft()

            return
          }

          commentsUi.onLineSelectionEnd(range)
        }}
        onLineNumberSelectionEnd={(range: LineRange | null) => {
          commentsUi.onLineNumberSelectionEnd(range)
        }}
        search={search}
        class="select-text"
        // Media and previews have their own viewers below; the code view only ever shows text.
        media={{ mode: "off" }}
      />
    </div>
  )

  const mac = /(Mac|iPhone|iPad)/.test(navigator.platform)
  const modKey = mac ? "⌘" : "Ctrl+"

  const codeToolbar = () => (
    <div data-slot="file-code-toolbar">
      <div class="flex min-w-0 flex-1 items-center gap-2 overflow-hidden">
        <span class="truncate text-12-medium text-text-strong" title={path() ?? ""}>
          {getFilename(path() ?? "")}
        </span>
        <Show when={dirty()}>
          <span
            data-slot="file-code-unsaved-badge"
            class="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-11-regular text-text-weak bg-surface-raised-base"
          >
            <span class="size-1.5 rounded-full bg-[var(--v2-state-fg-info,#3b82f6)]" aria-hidden="true" />
            {ctx.t("editor.unsaved")}
          </span>
        </Show>
        <Show when={editing()}>
          <span
            data-slot="file-code-cursor"
            class="shrink-0 font-mono text-11-regular text-text-weak"
          >
            {ctx.t("editor.cursor", { line: cursor().line, col: cursor().col })}
          </span>
        </Show>
      </div>
      <div class="flex shrink-0 items-center gap-1">
        <Show when={isPythonFile()}>
          <Show
            when={!pyRunning()}
            fallback={
              <Button size="small" variant="danger" data-slot="file-code-stop-py" onClick={stopPythonFile}>
                <Icon name="stop" size="small" />
                <span>{ctx.t("notebook.interrupt")}</span>
              </Button>
            }
          >
            <Button size="small" variant="ghost" data-slot="file-code-run-py" onClick={() => void runPythonFile()}>
              <Icon name="outline-video" size="small" />
              <span>{ctx.t("editor.runPython")}</span>
            </Button>
          </Show>
        </Show>
        <Show when={editing() && cursor().selectedText.trim().length > 0}>
          <Button
            size="small"
            variant="ghost"
            data-slot="file-code-quote-selection"
            onClick={quoteEditorSelectionToComposer}
          >
            <Icon name="outline-quote" size="small" />
            <span>{ctx.t("editor.quoteSelection")}</span>
          </Button>
        </Show>
        <Show when={editing()}>
          <Tooltip value={ctx.t("editor.undo")}>
            <IconButton
              variant="ghost-muted"
              size="normal"
              aria-label={ctx.t("editor.undo")}
              onClick={() => editorHandle?.undo()}
              icon={<Icon name="outline-undo" size="small" />}
            />
          </Tooltip>
          <Tooltip value={ctx.t("editor.wrap")}>
            <IconButton
              variant={wordWrap() ? "neutral" : "ghost-muted"}
              size="normal"
              aria-label={ctx.t("editor.wrap")}
              aria-pressed={wordWrap()}
              onClick={() => setWordWrap((prev) => !prev)}
              icon={<Icon name="outline-text" size="small" />}
            />
          </Tooltip>
        </Show>
        <Show when={!editing()}>
          <Tooltip value={ctx.t("view.copyContent")}>
            <IconButton
              variant="ghost-muted"
              size="normal"
              aria-label={ctx.t("view.copyContent")}
              onClick={copyDisplayedContent}
              icon={<Icon name="outline-copy" size="small" />}
            />
          </Tooltip>
        </Show>
        <Show when={editing() || dirty()}>
          <Tooltip value={`${ctx.t("editor.save")} (${modKey}S)`}>
            <Button
              size="small"
              variant={dirty() ? "contrast" : "ghost"}
              disabled={!dirty() || saving()}
              data-slot="file-code-save"
              onClick={() => void saveFile()}
            >
              <Icon name="check" size="small" />
              <span>{saving() ? ctx.t("editor.saving") : ctx.t("editor.save")}</span>
            </Button>
          </Tooltip>
        </Show>
        <Tooltip value={editDisabledMessage() ?? `${ctx.t(editing() ? "editor.view" : "editor.edit")} (${modKey}E)`}>
          <Button
            size="small"
            variant={editing() ? "neutral" : "ghost"}
            disabled={!editing() && !editability().editable}
            data-slot="file-code-toggle-edit"
            onClick={toggleEditMode}
          >
            <Icon name={editing() ? "outline-eye" : "edit"} size="small" />
            <span>{ctx.t(editing() ? "editor.view" : "editor.edit")}</span>
          </Button>
        </Tooltip>
      </div>
    </div>
  )

  const conflictBanner = () => (
    <Show when={hasExternalConflict()}>
      <div data-slot="file-code-conflict-banner" role="alert">
        <div class="flex min-w-0 items-center gap-1.5">
          <Icon name="outline-hexagonal-warning" size="small" class="shrink-0 text-icon-warning-base" />
          <span class="truncate">{ctx.t("editor.conflict.message")}</span>
        </div>
        <div class="flex shrink-0 items-center gap-1.5">
          <Button
            size="small"
            variant="outline"
            onClick={() => {
              const p = path()

              if (p) shared.drafts.acceptExternal(props.session.key, p)
            }}
          >
            {ctx.t("editor.conflict.loadDisk")}
          </Button>
          <Button
            size="small"
            variant="ghost"
            onClick={() => {
              const p = path()

              if (p) shared.drafts.keepLocal(props.session.key, p)
            }}
          >
            {ctx.t("editor.conflict.keepMine")}
          </Button>
        </div>
      </div>
    </Show>
  )

  // The code view scrolls in its own container so line state and scroll position persist per tab.
  // It reads the text itself: `Show` tracks its fallback, so passing the content in would rebuild the view, scrolled to
  // the top, each time a reread stores a new content object.
  const codeView = () => (
    <div class="flex min-h-0 flex-1 flex-col overflow-hidden">
      {codeToolbar()}
      {conflictBanner()}
      <Show
        when={editing()}
        fallback={
          <div
            data-scrollable
            class="min-h-0 flex-1 overflow-y-auto"
            ref={scrollSync.setViewport}
            onScroll={scrollSync.handleScroll}
          >
            {renderFile()}
          </div>
        }
      >
        <div class="min-h-0 flex-1 overflow-hidden">
          <ErrorBoundary
            fallback={(err, reset) => (
              <div class="flex flex-col items-start gap-2 px-6 py-4 text-13-regular text-text-weak">
                <div>{err instanceof Error ? err.message : ctx.t("view.loadFailed")}</div>
                <Button size="small" variant="outline" onClick={reset}>
                  {ctx.t("editor.edit")}
                </Button>
              </div>
            )}
          >
            <Suspense fallback={<div class="px-6 py-4 text-text-weak">{ctx.t("common.loading")}…</div>}>
              <CodeEditor
                value={editorText()}
                pathOrLanguage={path() ?? ""}
                wordWrap={wordWrap()}
                autoFocus
                onReady={(handle) => {
                  editorHandle = handle
                }}
                onCursorChange={setCursor}
                onChange={(nextValue) => {
                  const p = path()

                  if (p) shared.drafts.update(props.session.key, p, contents(), nextValue)
                }}
                onSave={() => void saveFile()}
                onToggleMode={toggleEditMode}
              />
            </Suspense>
          </ErrorBoundary>
        </div>
      </Show>
      <Show when={isPythonFile() && (pyRunning() || pyOutputs() !== undefined)}>
        <div
          data-slot="file-python-output-drawer"
          class="flex max-h-[42%] shrink-0 flex-col border-t border-border-weak-base bg-background-base"
        >
          <div class="flex h-8 shrink-0 items-center justify-between gap-2 border-b border-border-weak-base px-3 text-12-medium text-text-weak">
            <div class="flex items-center gap-2 min-w-0">
              <span>{ctx.t("editor.pythonOutput")}</span>
              <Show when={pyEngineUsed() === "wasm"}>
                <span class="rounded bg-surface-raised-base px-1.5 py-0.5 text-11-regular">Pyodide WASM</span>
              </Show>
              <Show when={pyRunning()}>
                <span class="truncate text-11-regular">
                  {pyStage() === "loading-runtime"
                    ? ctx.t("notebook.pyodide.loadingRuntime")
                    : pyStage() === "installing-packages"
                      ? ctx.t("notebook.pyodide.installingPackages")
                      : pyStage() === "loading-imports"
                        ? ctx.t("notebook.pyodide.loadingImports")
                        : ctx.t("notebook.kernel.busy")}
                </span>
              </Show>
            </div>
            <IconButton
              size="small"
              variant="ghost-muted"
              aria-label={ctx.t("common.close")}
              onClick={() => setPyOutputs(undefined)}
              icon={<Icon name="close" size="small" />}
            />
          </div>
          <div class="min-h-0 flex-1 overflow-y-auto">
            <Show when={pyOutputs()}>
              {(outputs) => (
                <NotebookOutputs
                  outputs={outputs()}
                  askAiFixLabel={ctx.t("notebook.askAiFix")}
                  onAskAiFix={askAiFixPythonError}
                />
              )}
            </Show>
          </div>
        </div>
      </Show>
    </div>
  )

  return (
    <div class="relative h-full min-h-0 flex flex-col">
      <Switch>
        <Match when={current()?.loaded ? current()?.content : undefined}>
          {(value) => (
            <Show when={artifact()} fallback={codeView()}>
              <ArtifactView
                session={props.session}
                screen={props.screen}
                path={path() ?? ""}
                content={value()}
                cacheKey={cacheKey()}
                source={codeView()}
                forceSource={editing()}
                onExitEdit={() => {
                  const p = path()

                  if (p) shared.drafts.exit(props.session.key, p)
                }}
              />
            </Show>
          )}
        </Match>
        <Match when={current()?.loading}>
          <div class="px-6 py-4 text-text-weak">{ctx.t("common.loading")}…</div>
        </Match>
        <Match when={current()?.notFound ? current()?.name : undefined}>
          {(name) => <div class="px-6 py-4 text-text-weak">{ctx.t("tab.notFound", { name: name() })}</div>}
        </Match>
        <Match when={current()?.error}>{(err) => <div class="px-6 py-4 text-text-weak">{err()}</div>}</Match>
      </Switch>
    </div>
  )
}
