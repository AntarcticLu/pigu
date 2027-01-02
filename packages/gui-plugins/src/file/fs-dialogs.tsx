import { createSignal, Show } from "solid-js"
import { Button } from "@opencode/ui/button"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitle } from "@opencode/ui/dialog"
import { TextInput } from "@opencode/ui/text-input"
import { showToast } from "@opencode/ui/toast"
import { getFilename } from "@opencode/util/path"
import type { Context, DialogHandle, MountedSession, SessionScreen } from "@opencode/plugin/gui"
import { fileTabId } from "./path"
import { normalizeRelativeEntryPath, targetDirectoryPrefix } from "./fs-path"

export { normalizeRelativeEntryPath, targetDirectoryPrefix }

function PathInputDialog(props: {
  dialog: DialogHandle
  title: string
  placeholder: string
  submitLabel: string
  cancelLabel: string
  initialValue: string
  selectBasename?: boolean
  onSubmit: (path: string) => Promise<void>
  invalidMessage: string
}) {
  const [value, setValue] = createSignal(props.initialValue)
  const [error, setError] = createSignal<string>()
  const [busy, setBusy] = createSignal(false)

  const submit = async (event: SubmitEvent) => {
    event.preventDefault()

    if (busy()) return

    const normalized = normalizeRelativeEntryPath(value())

    if (!normalized) {
      setError(props.invalidMessage)

      return
    }

    setBusy(true)
    setError(undefined)
    await props
      .onSubmit(normalized)
      .then(() => props.dialog.close())
      .catch((cause: unknown) => {
        setError(cause instanceof Error ? cause.message : String(cause))
      })
      .finally(() => setBusy(false))
  }

  return (
    <Dialog size="normal">
      <DialogHeader>
        <DialogTitle>{props.title}</DialogTitle>
      </DialogHeader>
      <form onSubmit={(event) => void submit(event)}>
        <DialogBody class="flex flex-col gap-2 py-2">
          <TextInput
            value={value()}
            placeholder={props.placeholder}
            invalid={Boolean(error())}
            disabled={busy()}
            autofocus
            ref={(input) => {
              queueMicrotask(() => {
                if (!input.isConnected) return
                input.focus()

                if (props.selectBasename) {
                  const slash = props.initialValue.lastIndexOf("/")
                  const start = slash === -1 ? 0 : slash + 1
                  const dot = props.initialValue.lastIndexOf(".")
                  const end = dot > start ? dot : props.initialValue.length
                  input.setSelectionRange(start, end)

                  return
                }

                input.setSelectionRange(props.initialValue.length, props.initialValue.length)
              })
            }}
            onInput={(event) => {
              setValue(event.currentTarget.value)
              setError(undefined)
            }}
          />
          <Show when={error()}>
            {(message) => <div class="text-12-regular text-text-danger-base">{message()}</div>}
          </Show>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost" disabled={busy()} onClick={() => props.dialog.close()}>
            {props.cancelLabel}
          </Button>
          <Button type="submit" variant="contrast" disabled={busy()}>
            {props.submitLabel}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  )
}

export function openNewFileDialog(input: {
  ctx: Context
  session: MountedSession
  screen: SessionScreen
  target?: { readonly path: string; readonly type: "file" | "directory" }
  onCreated: (path: string) => void
}) {
  const prefix = targetDirectoryPrefix(input.target)

  input.ctx.dialogs.open((dialog) => (
    <PathInputDialog
      dialog={dialog}
      title={input.ctx.t("fs.newFile.title")}
      placeholder={input.ctx.t("fs.newFile.placeholder")}
      submitLabel={input.ctx.t("fs.create")}
      cancelLabel={input.ctx.t("fs.cancel")}
      invalidMessage={input.ctx.t("fs.pathRequired")}
      initialValue={prefix}
      onSubmit={async (nextPath) => {
        await input.screen.file.write(nextPath, "")
        input.onCreated(nextPath)
      }}
    />
  ))
}

export function openNewFolderDialog(input: {
  ctx: Context
  screen: SessionScreen
  target?: { readonly path: string; readonly type: "file" | "directory" }
}) {
  const prefix = targetDirectoryPrefix(input.target)

  input.ctx.dialogs.open((dialog) => (
    <PathInputDialog
      dialog={dialog}
      title={input.ctx.t("fs.newFolder.title")}
      placeholder={input.ctx.t("fs.newFolder.placeholder")}
      submitLabel={input.ctx.t("fs.create")}
      cancelLabel={input.ctx.t("fs.cancel")}
      invalidMessage={input.ctx.t("fs.pathRequired")}
      initialValue={prefix}
      onSubmit={async (nextPath) => {
        await input.screen.file.mkdir(nextPath)
        const parent = nextPath.includes("/") ? nextPath.slice(0, nextPath.lastIndexOf("/")) : ""

        if (parent) input.screen.file.tree.expand(parent)
      }}
    />
  ))
}

export function openRenameDialog(input: {
  ctx: Context
  session: MountedSession
  screen: SessionScreen
  target: { readonly path: string; readonly type: "file" | "directory" }
  onRenamed: (fromPath: string, toPath: string) => void
}) {
  const cleanFrom = input.target.path.replace(/\/+$/, "")

  input.ctx.dialogs.open((dialog) => (
    <PathInputDialog
      dialog={dialog}
      title={input.ctx.t("fs.rename.title")}
      placeholder={input.ctx.t("fs.rename.placeholder")}
      submitLabel={input.ctx.t("fs.confirmRename")}
      cancelLabel={input.ctx.t("fs.cancel")}
      invalidMessage={input.ctx.t("fs.pathRequired")}
      initialValue={cleanFrom}
      selectBasename
      onSubmit={async (nextPath) => {
        if (nextPath === cleanFrom) return
        await input.screen.file.rename(cleanFrom, nextPath)
        input.onRenamed(cleanFrom, nextPath)
      }}
    />
  ))
}

export async function confirmAndDeleteEntry(input: {
  ctx: Context
  session: MountedSession
  screen: SessionScreen
  target: { readonly path: string; readonly type: "file" | "directory" }
  onDeleted: (path: string) => void
}) {
  const cleanPath = input.target.path.replace(/\/+$/, "")
  const name = getFilename(cleanPath) || cleanPath

  const confirmed = await input.ctx.dialogs.confirm({
    title: input.ctx.t("fs.delete.title", { name }),
    description: input.ctx.t("fs.delete.description", { path: cleanPath }),
    confirm: input.ctx.t("fs.confirmDelete"),
    cancel: input.ctx.t("fs.cancel"),
    danger: true,
  })

  if (!confirmed) return

  await input.screen.file
    .remove(cleanPath)
    .then(() => {
      input.onDeleted(cleanPath)
      const tabKey = `file:${fileTabId(input.screen.file, cleanPath)}`
      input.ctx.layout.close(tabKey, input.session)
    })
    .catch((cause: unknown) => {
      showToast({
        variant: "error",
        title: input.ctx.t("fs.actionFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
      })
    })
}

export function openUnsavedCloseDialog(input: {
  ctx: Context
  path: string
  onSave: () => Promise<void>
  onDiscard: () => void
  onReopen: () => void
}) {
  const name = getFilename(input.path) || input.path

  input.ctx.dialogs.open((dialog) => {
    const [busy, setBusy] = createSignal(false)

    const save = async () => {
      if (busy()) return
      setBusy(true)
      await input
        .onSave()
        .then(() => dialog.close())
        .catch(() => {
          input.onReopen()
          dialog.close()
        })
        .finally(() => setBusy(false))
    }

    return (
      <Dialog size="normal" preventBackdropDismiss>
        <DialogHeader hideClose>
          <DialogTitle>{input.ctx.t("editor.closeUnsaved.title", { name })}</DialogTitle>
        </DialogHeader>
        <DialogBody class="py-2 text-13-regular text-text-weak">
          {input.ctx.t("editor.closeUnsaved.description")}
        </DialogBody>
        <DialogFooter>
          <Button
            type="button"
            variant="ghost"
            disabled={busy()}
            onClick={() => {
              input.onDiscard()
              dialog.close()
            }}
          >
            {input.ctx.t("editor.closeUnsaved.discard")}
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={busy()}
            onClick={() => {
              input.onReopen()
              dialog.close()
            }}
          >
            {input.ctx.t("editor.closeUnsaved.reopen")}
          </Button>
          <Button type="button" variant="contrast" disabled={busy()} onClick={() => void save()}>
            {input.ctx.t("editor.closeUnsaved.save")}
          </Button>
        </DialogFooter>
      </Dialog>
    )
  })
}
