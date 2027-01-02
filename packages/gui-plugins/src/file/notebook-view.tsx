import {
  // oxlint-disable-next-line no-restricted-imports -- synchronizes parsed .ipynb notebook state and kernel session across file switches
  createEffect,
  createMemo,
  createSignal,
  ErrorBoundary,
  For,
  lazy,
  onCleanup,
  Show,
  Suspense,
  untrack,
} from "solid-js"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Loader } from "@opencode/ui/loader"
import { Tooltip } from "@opencode/ui/tooltip"
import { showToast } from "@opencode/ui/toast"
import { Markdown } from "@opencode/session-ui/markdown"
import { MarkdownProvider, useMarkdown } from "@opencode/session-ui/context/markdown"
import { getDirectory, getFilename } from "@opencode/util/path"
import { uuid } from "@opencode/util/uuid"
import { usePlugin, type FileContent, type MountedSession, type SessionScreen } from "@opencode/plugin/gui"
import { resolveArtifactPath } from "./artifact"
import { useShared } from "./context"
import {
  executeNotebookCell,
  fetchNotebookKernels,
  interruptNotebookKernel,
  restartNotebookKernel,
  type NotebookKernelStatus,
  type PythonInterpreter,
} from "./notebook-client"
import {
  clearAllOutputs,
  createEmptyCell,
  detectNotebookKernelDisplayName,
  detectNotebookLanguage,
  formatErrorForComposer,
  insertCellAt,
  moveCellByDelta,
  parseNotebookJson,
  removeCellById,
  serializeNotebookJson,
  toggleCellType,
  updateCellExecution,
  updateCellSource,
  type NotebookCell,
  type NotebookDocument,
  type NotebookOutput,
} from "./notebook-model"
import { NotebookOutputs } from "./notebook-outputs"
import { isPyodideKernel, PYODIDE_INTERPRETER, PYODIDE_KERNEL_ID } from "./pyodide-runtime"

const CodeEditor = lazy(() => import("../shared/code-editor"))

/** Above this cell count, unfocused code cells show lightweight `<pre>` until clicked. */
const EAGER_EDITOR_CELL_LIMIT = 24

export default function NotebookView(props: {
  session: MountedSession
  screen: SessionScreen
  path: string
  content: FileContent
  onInfo?: (info: { details?: readonly string[] }) => void
  onOpenSource?: () => void
}) {
  const ctx = usePlugin()
  const shared = useShared()
  const links = ctx.links
  const parentMarkdown = useMarkdown()

  const [doc, setDoc] = createSignal<NotebookDocument | undefined>(undefined)
  const [parseError, setParseError] = createSignal<string | undefined>(undefined)
  const [dirty, setDirty] = createSignal(false)
  const [saving, setSaving] = createSignal(false)
  const [activeCellId, setActiveCellId] = createSignal<string | undefined>(undefined)
  const [editingMarkdownIds, setEditingMarkdownIds] = createSignal<ReadonlySet<string>>(new Set())
  const [conflictDiskText, setConflictDiskText] = createSignal<string | undefined>(undefined)

  const [interpreters, setInterpreters] = createSignal<readonly PythonInterpreter[]>([PYODIDE_INTERPRETER])
  const [selectedPython, setSelectedPython] = createSignal<string>(PYODIDE_KERNEL_ID)
  const [kernelStatus, setKernelStatus] = createSignal<NotebookKernelStatus>({
    status: "stopped",
    python_path: null,
    python_version: null,
    execution_count: 0,
  })
  const [kernelUnavailable, setKernelUnavailable] = createSignal(false)
  const [pyodideStage, setPyodideStage] = createSignal<string | undefined>(undefined)
  const [runningCellId, setRunningCellId] = createSignal<string | undefined>(undefined)
  const [runningAll, setRunningAll] = createSignal(false)
  const [restarting, setRestarting] = createSignal(false)

  const pyodideKey = () => `${props.session.key}\n${props.screen.file.root}\n${props.path}`

  let loadedPath = ""
  let lastDiskText = ""
  let runAllCancelled = false

  const dir = createMemo(() => (props.path.includes("/") || props.path.includes("\\") ? getDirectory(props.path) : ""))
  const resolveLink = (href: string) => (/^([a-z]:)?\//i.test(href) ? href : (resolveArtifactPath(dir(), href) ?? href))

  const applyParsedDisk = (rawText: string) => {
    const parsed = parseNotebookJson(rawText)
    lastDiskText = rawText
    setConflictDiskText(undefined)
    setDirty(false)

    if (!parsed.ok) {
      setDoc(undefined)
      setParseError(parsed.error)

      return
    }

    setParseError(undefined)
    setDoc(parsed.document)
    setActiveCellId((prev) =>
      prev && parsed.document.cells.some((c) => c.id === prev) ? prev : parsed.document.cells[0]?.id,
    )
  }

  // Sync file content from disk into the notebook document without losing unsaved edits.
  createEffect(() => {
    const path = props.path
    const text = props.content.content

    if (path !== loadedPath) {
      loadedPath = path
      setEditingMarkdownIds(new Set<string>())
      applyParsedDisk(text)

      return
    }

    if (text === lastDiskText) return

    if (!untrack(dirty)) {
      applyParsedDisk(text)

      return
    }

    setConflictDiskText(text)
  })

  // Report notebook cell count & kernel label to ArtifactToolbar.
  createEffect(() => {
    const current = doc()

    if (!current) return

    props.onInfo?.({
      details: [ctx.plural("notebook.cells", current.cells.length), detectNotebookKernelDisplayName(current)],
    })
  })

  // Discover Python interpreters and active kernel status for this notebook, always keeping
  // on-demand Pyodide WASM available as a zero-install fallback (essential on Android tablets/phones).
  const refreshKernels = async (signal?: AbortSignal) => {
    try {
      const result = await fetchNotebookKernels(props.session, props.screen.file.root, props.path, signal)

      if (signal?.aborted) return

      setKernelUnavailable(false)
      const combined = [...result.interpreters, PYODIDE_INTERPRETER]
      setInterpreters(combined)

      if (result.kernel && result.kernel.python_path) {
        setKernelStatus(result.kernel)
        setSelectedPython(result.kernel.python_path)

        return
      }

      if (result.interpreters.length > 0) {
        setSelectedPython(result.interpreters[0].path)

        if (result.kernel) setKernelStatus(result.kernel)

        return
      }

      setSelectedPython(PYODIDE_KERNEL_ID)
      setKernelStatus(shared.pyodide.status(pyodideKey()))
    } catch {
      if (signal?.aborted) return
      // Fall back gracefully to local Pyodide WASM when the remote/server kernel endpoint is unavailable.
      setInterpreters([PYODIDE_INTERPRETER])
      setSelectedPython(PYODIDE_KERNEL_ID)
      setKernelStatus(shared.pyodide.status(pyodideKey()))
      setKernelUnavailable(false)
    }
  }

  createEffect(() => {
    // Re-query when path or workspace root changes.
    void props.path
    void props.screen.file.root
    const controller = new AbortController()
    void refreshKernels(controller.signal)
    onCleanup(() => controller.abort())
  })

  const mutateDoc = (updater: (current: NotebookDocument) => NotebookDocument) => {
    const current = doc()

    if (!current) return
    setDoc(updater(current))
    setDirty(true)
  }

  const saveNotebook = async () => {
    const current = doc()

    if (!current || saving() || !dirty()) return

    const serialized = serializeNotebookJson(current)
    setSaving(true)

    try {
      await props.screen.file.write(props.path, serialized)
      lastDiskText = serialized
      setDirty(false)
      setConflictDiskText(undefined)
      showToast({ variant: "success", title: ctx.t("editor.saved", { name: getFilename(props.path) || props.path }) })
    } catch (cause) {
      showToast({
        variant: "error",
        title: ctx.t("editor.saveFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
      })
    } finally {
      setSaving(false)
    }
  }

  // Register global save / source toggle actions so Cmd+S works from anywhere in the window.
  createEffect(() => {
    const unregister = shared.editActions.register(props.session.key, props.path, {
      toggleEdit: () => props.onOpenSource?.(),
      save: () => void saveNotebook(),
    })
    onCleanup(unregister)
  })

  const kernelLang = createMemo(() => {
    const current = doc()

    return current ? detectNotebookLanguage(current) : "python"
  })

  const isMarkdownEditing = (cellId: string) => editingMarkdownIds().has(cellId)

  const setMarkdownEditing = (cellId: string, editing: boolean) => {
    setEditingMarkdownIds((prev) => {
      const next = new Set(prev)

      if (editing) next.add(cellId)
      else next.delete(cellId)

      return next
    })
  }

  const addCell = (type: "code" | "markdown", afterCellId?: string) => {
    const current = doc()

    if (!current) return

    const created = createEmptyCell(type)
    const index = afterCellId ? current.cells.findIndex((c) => c.id === afterCellId) : current.cells.length - 1
    const insertIndex = index >= 0 ? index + 1 : current.cells.length

    mutateDoc((d) => insertCellAt(d, insertIndex, created))
    setActiveCellId(created.id)

    if (type === "markdown") setMarkdownEditing(created.id, true)
  }

  const focusNextOrAddCell = (cellId: string) => {
    const current = doc()

    if (!current) return

    const index = current.cells.findIndex((c) => c.id === cellId)

    if (index === -1) return

    const next = current.cells[index + 1]

    if (next) {
      setActiveCellId(next.id)

      return
    }

    addCell("code", cellId)
  }

  const runCell = async (cellId: string, advanceAfter = false): Promise<boolean> => {
    const current = doc()

    if (!current) return false

    const cell = current.cells.find((c) => c.id === cellId)

    if (!cell) return false

    if (cell.cell_type !== "code") {
      setMarkdownEditing(cellId, false)

      if (advanceAfter) focusNextOrAddCell(cellId)

      return true
    }

    if (runningCellId()) return false

    setActiveCellId(cellId)
    setRunningCellId(cellId)
    setKernelStatus((prev) => ({ ...prev, status: "busy" }))

    try {
      const useWasm = isPyodideKernel(selectedPython())
      const result = useWasm
        ? await shared.pyodide.execute(pyodideKey(), cell.source, (stage) => setPyodideStage(stage))
        : await executeNotebookCell(props.session, props.screen.file.root, {
            path: props.path,
            code: cell.source,
            pythonPath: selectedPython() || undefined,
          })

      mutateDoc((d) => updateCellExecution(d, cellId, result.execution_count, result.outputs))
      setKernelStatus((prev) => ({
        ...prev,
        status: "idle",
        python_path: result.python_path,
        execution_count: result.execution_count,
      }))
      setKernelUnavailable(false)

      if (result.python_path && !selectedPython()) {
        setSelectedPython(result.python_path)
      }

      if (advanceAfter) focusNextOrAddCell(cellId)

      return result.status === "ok"
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      setKernelStatus((prev) => ({ ...prev, status: "stopped" }))
      showToast({
        variant: "error",
        title: ctx.t("notebook.runFailed"),
        description: message,
      })

      return false
    } finally {
      setPyodideStage(undefined)
      setRunningCellId(undefined)
    }
  }

  const runAllCells = async () => {
    const current = doc()

    if (!current || runningCellId() || runningAll()) return

    const codeCellIds = current.cells.filter((c) => c.cell_type === "code").map((c) => c.id)

    if (codeCellIds.length === 0) return

    runAllCancelled = false
    setRunningAll(true)

    try {
      for (const id of codeCellIds) {
        if (runAllCancelled) break
        const ok = await runCell(id, false)

        if (!ok) break
      }
    } finally {
      setRunningAll(false)
    }
  }

  const interruptKernel = async () => {
    runAllCancelled = true

    if (isPyodideKernel(selectedPython())) {
      shared.pyodide.interrupt(pyodideKey())
      setKernelStatus(shared.pyodide.status(pyodideKey()))

      return
    }

    try {
      await interruptNotebookKernel(props.session, props.screen.file.root, props.path)
    } catch (cause) {
      showToast({
        variant: "error",
        title: ctx.t("notebook.interruptFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
      })
    }
  }

  const restartKernel = async (overridePython?: string) => {
    if (restarting()) return
    runAllCancelled = true
    const targetPython = overridePython ?? (selectedPython() || undefined)

    if (isPyodideKernel(targetPython)) {
      setKernelStatus(shared.pyodide.restart(pyodideKey()))
      showToast({ variant: "success", title: ctx.t("notebook.restarted") })

      return
    }

    setRestarting(true)

    try {
      const status = await restartNotebookKernel(props.session, props.screen.file.root, props.path, targetPython)
      setKernelStatus(status)
      setKernelUnavailable(false)
      showToast({ variant: "success", title: ctx.t("notebook.restarted") })
    } catch (cause) {
      showToast({
        variant: "error",
        title: ctx.t("notebook.restartFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
      })
    } finally {
      setRestarting(false)
    }
  }

  const handlePythonChange = (nextPath: string) => {
    setSelectedPython(nextPath)

    if (isPyodideKernel(nextPath)) {
      setKernelStatus(shared.pyodide.status(pyodideKey()))

      return
    }

    if (kernelStatus().status !== "stopped") {
      void restartKernel(nextPath)
    }
  }

  const quoteCellToAi = (cell: NotebookCell, index: number) => {
    const commentID = uuid()
    const lang = cell.cell_type === "code" ? kernelLang() : "markdown"
    const snippet = cell.source.slice(0, 4000)

    props.screen.composer.attach({
      type: "quote",
      commentID,
      text: `[${props.path} · Cell #${index + 1}]\n\`\`\`${lang}\n${snippet}\n\`\`\``,
      source: {
        label: ctx.t("notebook.cellLabel", { index: index + 1 }),
        icon: "code-slash",
        subject: `${getFilename(props.path) || props.path}#${index + 1}`,
      },
    })
    props.screen.composer.focus(commentID)
  }

  const askAiToFixError = (cell: NotebookCell, index: number, output: NotebookOutput) => {
    const text = formatErrorForComposer(props.path, index, cell.source, output)

    if (!text) return
    const commentID = uuid()

    props.screen.composer.attach({
      type: "quote",
      commentID,
      text,
      source: {
        label: ctx.t("notebook.askAiFix"),
        icon: "outline-hexagonal-warning",
        subject: `${getFilename(props.path) || props.path}#${index + 1}`,
      },
    })
    props.screen.composer.focus(commentID)
  }

  const mac = /(Mac|iPhone|iPad)/.test(navigator.platform)
  const modKey = mac ? "⌘" : "Ctrl+"

  const handleContainerKeyDown = (event: KeyboardEvent) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
      event.preventDefault()
      event.stopPropagation()
      void saveNotebook()
    }
  }

  const isBusy = () => Boolean(runningCellId()) || runningAll() || kernelStatus().status === "busy"

  const kernelStatusLabel = () => {
    const stage = pyodideStage()

    if (stage === "loading-runtime") return ctx.t("notebook.pyodide.loadingRuntime")

    if (stage === "installing-packages") return ctx.t("notebook.pyodide.installingPackages")

    if (stage === "loading-imports") return ctx.t("notebook.pyodide.loadingImports")

    if (kernelUnavailable()) return ctx.t("notebook.kernel.unavailable")

    if (isBusy()) return ctx.t("notebook.kernel.busy")

    if (kernelStatus().status === "idle") return ctx.t("notebook.kernel.idle")

    return ctx.t("notebook.kernel.stopped")
  }

  return (
    <div data-slot="notebook-root" onKeyDown={handleContainerKeyDown}>
      <Show
        when={!parseError() && doc()}
        fallback={
          <div data-slot="notebook-invalid" role="alert">
            <div class="flex items-center gap-2 text-14-medium text-text-strong">
              <Icon name="outline-hexagonal-warning" size="small" />
              <span>{ctx.t("notebook.invalidTitle")}</span>
            </div>
            <div class="text-12-regular text-text-weak">{parseError()}</div>
            <Show when={props.onOpenSource}>
              <Button size="small" variant="outline" onClick={() => props.onOpenSource?.()}>
                <Icon name="outline-code-brackets" size="small" />
                <span>{ctx.t("view.viewSource")}</span>
              </Button>
            </Show>
          </div>
        }
      >
        {(notebook) => (
          <>
            <div data-slot="notebook-toolbar">
              <div data-slot="notebook-toolbar-group">
                <Button size="small" variant="ghost" onClick={() => addCell("code", activeCellId())}>
                  <Icon name="plus" size="small" />
                  <span>{ctx.t("notebook.addCode")}</span>
                </Button>
                <Button size="small" variant="ghost" onClick={() => addCell("markdown", activeCellId())}>
                  <Icon name="plus" size="small" />
                  <span>{ctx.t("notebook.addMarkdown")}</span>
                </Button>
                <Show
                  when={!isBusy()}
                  fallback={
                    <Button size="small" variant="danger" onClick={() => void interruptKernel()}>
                      <Icon name="stop" size="small" />
                      <span>{ctx.t("notebook.interrupt")}</span>
                    </Button>
                  }
                >
                  <Button
                    size="small"
                    variant="ghost"
                    disabled={kernelUnavailable() || notebook().cells.every((c) => c.cell_type !== "code")}
                    onClick={() => void runAllCells()}
                  >
                    <Icon name="outline-video" size="small" />
                    <span>{ctx.t("notebook.runAll")}</span>
                  </Button>
                </Show>
                <Tooltip value={ctx.t("notebook.restart")}>
                  <IconButton
                    size="normal"
                    variant="ghost-muted"
                    disabled={restarting() || kernelUnavailable()}
                    aria-label={ctx.t("notebook.restart")}
                    onClick={() => void restartKernel()}
                    icon={<Icon name="outline-rotate-clockwise" size="small" />}
                  />
                </Tooltip>
                <Tooltip value={ctx.t("notebook.clearOutputs")}>
                  <IconButton
                    size="normal"
                    variant="ghost-muted"
                    aria-label={ctx.t("notebook.clearOutputs")}
                    onClick={() => mutateDoc(clearAllOutputs)}
                    icon={<Icon name="outline-trash" size="small" />}
                  />
                </Tooltip>
              </div>

              <div data-slot="notebook-toolbar-group">
                <Show when={pyodideStage()}>
                  <span class="truncate text-11-regular text-text-weak">{kernelStatusLabel()}</span>
                </Show>
                <div data-slot="notebook-kernel-picker" title={kernelStatusLabel()}>
                  <span
                    data-slot="notebook-kernel-dot"
                    data-status={isBusy() ? "busy" : kernelStatus().status}
                    aria-hidden="true"
                  />
                  <Show
                    when={interpreters().length > 0}
                    fallback={<span class="truncate text-12-regular text-text-weak">{kernelStatusLabel()}</span>}
                  >
                    <select
                      data-slot="notebook-kernel-select"
                      aria-label={ctx.t("notebook.selectKernel")}
                      value={selectedPython()}
                      disabled={isBusy() || restarting()}
                      onChange={(event) => handlePythonChange(event.currentTarget.value)}
                    >
                      <For each={interpreters()}>{(item) => <option value={item.path}>{item.label}</option>}</For>
                    </select>
                  </Show>
                </div>

                <Tooltip value={`${ctx.t("editor.save")} (${modKey}S)`}>
                  <Button
                    size="small"
                    variant={dirty() ? "contrast" : "ghost"}
                    disabled={!dirty() || saving()}
                    data-slot="notebook-save"
                    onClick={() => void saveNotebook()}
                  >
                    <Icon name="check" size="small" />
                    <span>{saving() ? ctx.t("editor.saving") : ctx.t("editor.save")}</span>
                  </Button>
                </Tooltip>
              </div>
            </div>

            <Show when={conflictDiskText() !== undefined}>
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
                      const next = conflictDiskText()

                      if (next !== undefined) applyParsedDisk(next)
                    }}
                  >
                    {ctx.t("editor.conflict.loadDisk")}
                  </Button>
                  <Button
                    size="small"
                    variant="ghost"
                    onClick={() => {
                      const next = conflictDiskText()

                      if (next !== undefined) lastDiskText = next
                      setConflictDiskText(undefined)
                    }}
                  >
                    {ctx.t("editor.conflict.keepMine")}
                  </Button>
                </div>
              </div>
            </Show>

            <MarkdownProvider
              readImage={(src, signal) => parentMarkdown?.readImage?.(resolveLink(src), signal) ?? Promise.resolve(undefined)}
              openLocalFile={(href) => void links.open({ href, base: dir(), session: props.session })}
              localFileExists={(href) => untrack(() => links.exists({ href, base: dir(), session: props.session }))}
            >
              <div data-slot="notebook-scroller" data-scrollable>
                <div data-slot="notebook-cells">
                  <For each={notebook().cells}>
                    {(cell, index) => {
                      const isActive = () => activeCellId() === cell.id
                      const isRunning = () => runningCellId() === cell.id
                      const useLiveCodeEditor = () =>
                        isActive() || notebook().cells.length <= EAGER_EDITOR_CELL_LIMIT
                      const badge = () => {
                        if (cell.cell_type === "markdown") return "MD"

                        if (cell.cell_type === "raw") return "RAW"

                        if (isRunning()) return "[*]"

                        return cell.execution_count !== null ? `[${cell.execution_count}]` : "[ ]"
                      }

                      return (
                        <div
                          data-slot="notebook-cell"
                          data-type={cell.cell_type}
                          data-active={isActive() ? "" : undefined}
                          data-running={isRunning() ? "" : undefined}
                          onMouseDown={() => setActiveCellId(cell.id)}
                        >
                          <div data-slot="notebook-cell-header">
                            <div data-slot="notebook-cell-meta">
                              <Show when={cell.cell_type === "code"}>
                                <Show
                                  when={!isRunning()}
                                  fallback={
                                    <Tooltip value={ctx.t("notebook.interrupt")}>
                                      <IconButton
                                        size="small"
                                        variant="ghost-muted"
                                        aria-label={ctx.t("notebook.interrupt")}
                                        onClick={() => void interruptKernel()}
                                        icon={<Loader class="size-3.5" />}
                                      />
                                    </Tooltip>
                                  }
                                >
                                  <Tooltip value={`${ctx.t("notebook.runCell")} (Shift+Enter)`}>
                                    <IconButton
                                      size="small"
                                      variant="ghost-muted"
                                      disabled={isBusy() || kernelUnavailable()}
                                      aria-label={ctx.t("notebook.runCell")}
                                      onClick={() => void runCell(cell.id, false)}
                                      icon={<Icon name="outline-video" size="small" />}
                                    />
                                  </Tooltip>
                                </Show>
                              </Show>
                              <span data-slot="notebook-cell-badge">{badge()}</span>
                              <Show when={cell.cell_type === "code"}>
                                <span class="text-11-regular text-text-weak">{kernelLang()}</span>
                              </Show>
                            </div>

                            <div data-slot="notebook-cell-actions">
                              <Show when={cell.cell_type === "markdown"}>
                                <Tooltip value={ctx.t(isMarkdownEditing(cell.id) ? "notebook.previewMarkdown" : "editor.edit")}>
                                  <IconButton
                                    size="small"
                                    variant={isMarkdownEditing(cell.id) ? "neutral" : "ghost-muted"}
                                    aria-label={ctx.t(isMarkdownEditing(cell.id) ? "notebook.previewMarkdown" : "editor.edit")}
                                    onClick={() => setMarkdownEditing(cell.id, !isMarkdownEditing(cell.id))}
                                    icon={<Icon name={isMarkdownEditing(cell.id) ? "check" : "edit"} size="small" />}
                                  />
                                </Tooltip>
                              </Show>
                              <Tooltip value={ctx.t("notebook.moveUp")}>
                                <IconButton
                                  size="small"
                                  variant="ghost-muted"
                                  disabled={index() === 0}
                                  aria-label={ctx.t("notebook.moveUp")}
                                  onClick={() => mutateDoc((d) => moveCellByDelta(d, cell.id, -1))}
                                  icon={<Icon name="chevron-down" size="small" class="rotate-180" />}
                                />
                              </Tooltip>
                              <Tooltip value={ctx.t("notebook.moveDown")}>
                                <IconButton
                                  size="small"
                                  variant="ghost-muted"
                                  disabled={index() === notebook().cells.length - 1}
                                  aria-label={ctx.t("notebook.moveDown")}
                                  onClick={() => mutateDoc((d) => moveCellByDelta(d, cell.id, 1))}
                                  icon={<Icon name="chevron-down" size="small" />}
                                />
                              </Tooltip>
                              <Tooltip
                                value={ctx.t(
                                  cell.cell_type === "code" ? "notebook.convertToMarkdown" : "notebook.convertToCode",
                                )}
                              >
                                <IconButton
                                  size="small"
                                  variant="ghost-muted"
                                  aria-label={ctx.t(
                                    cell.cell_type === "code" ? "notebook.convertToMarkdown" : "notebook.convertToCode",
                                  )}
                                  onClick={() => {
                                    mutateDoc((d) => toggleCellType(d, cell.id))
                                    setMarkdownEditing(cell.id, false)
                                  }}
                                  icon={
                                    <Icon
                                      name={cell.cell_type === "code" ? "outline-text" : "code-slash"}
                                      size="small"
                                    />
                                  }
                                />
                              </Tooltip>
                              <Tooltip value={ctx.t("editor.quoteSelection")}>
                                <IconButton
                                  size="small"
                                  variant="ghost-muted"
                                  aria-label={ctx.t("editor.quoteSelection")}
                                  onClick={() => quoteCellToAi(cell, index())}
                                  icon={<Icon name="outline-quote" size="small" />}
                                />
                              </Tooltip>
                              <Tooltip value={ctx.t("notebook.deleteCell")}>
                                <IconButton
                                  size="small"
                                  variant="ghost-muted"
                                  aria-label={ctx.t("notebook.deleteCell")}
                                  onClick={() => mutateDoc((d) => removeCellById(d, cell.id))}
                                  icon={<Icon name="outline-trash" size="small" />}
                                />
                              </Tooltip>
                            </div>
                          </div>

                          <div data-slot="notebook-cell-body">
                            <Show
                              when={cell.cell_type === "markdown"}
                              fallback={
                                <Show
                                  when={useLiveCodeEditor()}
                                  fallback={
                                    <pre
                                      data-slot="notebook-cell-code-preview"
                                      onClick={() => setActiveCellId(cell.id)}
                                    >
                                      {cell.source || " "}
                                    </pre>
                                  }
                                >
                                  <ErrorBoundary
                                    fallback={() => (
                                      <pre data-slot="notebook-cell-code-preview">{cell.source}</pre>
                                    )}
                                  >
                                    <Suspense
                                      fallback={<pre data-slot="notebook-cell-code-preview">{cell.source || " "}</pre>}
                                    >
                                      <CodeEditor
                                        compact
                                        wordWrap
                                        value={cell.source}
                                        pathOrLanguage={cell.cell_type === "raw" ? "txt" : kernelLang()}
                                        autoFocus={
                                          isActive() && notebook().cells.length > EAGER_EDITOR_CELL_LIMIT
                                        }
                                        onChange={(nextValue) =>
                                          mutateDoc((d) => updateCellSource(d, cell.id, nextValue))
                                        }
                                        onSave={() => void saveNotebook()}
                                        onRunCell={() => void runCell(cell.id, false)}
                                        onRunCellAndAdvance={() => void runCell(cell.id, true)}
                                      />
                                    </Suspense>
                                  </ErrorBoundary>
                                </Show>
                              }
                            >
                              <Show
                                when={isMarkdownEditing(cell.id)}
                                fallback={
                                  <div
                                    data-slot="notebook-cell-markdown"
                                    onDblClick={() => setMarkdownEditing(cell.id, true)}
                                  >
                                    <Show
                                      when={cell.source.trim().length > 0}
                                      fallback={
                                        <span
                                          data-slot="notebook-cell-markdown-empty"
                                          onClick={() => setMarkdownEditing(cell.id, true)}
                                        >
                                          {ctx.t("notebook.emptyMarkdown")}
                                        </span>
                                      }
                                    >
                                      <Markdown text={cell.source} />
                                    </Show>
                                  </div>
                                }
                              >
                                <Suspense
                                  fallback={<pre data-slot="notebook-cell-code-preview">{cell.source}</pre>}
                                >
                                  <CodeEditor
                                    compact
                                    wordWrap
                                    autoFocus
                                    value={cell.source}
                                    pathOrLanguage="markdown"
                                    onChange={(nextValue) =>
                                      mutateDoc((d) => updateCellSource(d, cell.id, nextValue))
                                    }
                                    onSave={() => void saveNotebook()}
                                    onRunCell={() => setMarkdownEditing(cell.id, false)}
                                    onRunCellAndAdvance={() => {
                                      setMarkdownEditing(cell.id, false)
                                      focusNextOrAddCell(cell.id)
                                    }}
                                  />
                                </Suspense>
                              </Show>
                            </Show>
                          </div>

                          <Show when={cell.cell_type === "code" && cell.outputs.length > 0}>
                            <NotebookOutputs
                              outputs={cell.outputs}
                              askAiFixLabel={ctx.t("notebook.askAiFix")}
                              onAskAiFix={(output) => askAiToFixError(cell, index(), output)}
                            />
                          </Show>
                        </div>
                      )
                    }}
                  </For>

                  <div data-slot="notebook-footer-add">
                    <Button size="small" variant="outline" onClick={() => addCell("code")}>
                      <Icon name="plus" size="small" />
                      <span>{ctx.t("notebook.addCode")}</span>
                    </Button>
                    <Button size="small" variant="outline" onClick={() => addCell("markdown")}>
                      <Icon name="plus" size="small" />
                      <span>{ctx.t("notebook.addMarkdown")}</span>
                    </Button>
                  </div>
                </div>
              </div>
            </MarkdownProvider>
          </>
        )}
      </Show>
    </div>
  )
}
