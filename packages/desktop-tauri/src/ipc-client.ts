import { tauriBridge } from "./tauri-bridge"
import type { Effect } from "effect"
import type { DesktopRpcClient } from "../../desktop/src/shared/ipc-rpc"
import type { DesktopEvent } from "../../desktop/src/shared/ipc-rpc/events"
import { omitUndefined } from "../../desktop/src/shared/ipc-transport"

type EventTag = DesktopEvent["_tag"]
type InvokeTag = Exclude<keyof DesktopRpcClient, "DesktopEvents">
type InvokeArgs<Tag extends InvokeTag> = Parameters<DesktopRpcClient[Tag]>
type InvokeResult<Tag extends InvokeTag> =
  ReturnType<DesktopRpcClient[Tag]> extends Effect.Effect<infer Value, unknown> ? Value : never
type EventValue<Tag extends EventTag> = Extract<DesktopEvent, { readonly _tag: Tag }>

const listeners = new Map<EventTag, Set<(value: DesktopEvent) => void>>()
const beforeDispose = new Set<() => Promise<unknown> | void>()

void tauriBridge.listen<DesktopEvent>("desktop-event", (event) => {
  const value = event.payload
  if (!value || !value._tag) return
  listeners.get(value._tag)?.forEach((fn) => fn(value))
})

window.addEventListener(
  "pagehide",
  () => {
    void Promise.allSettled([...beforeDispose].map((callback) => callback()))
  },
  { once: true },
)

export function onBeforeDispose(callback: () => Promise<unknown> | void) {
  beforeDispose.add(callback)
  return () => beforeDispose.delete(callback)
}

export async function invoke<Tag extends InvokeTag>(
  tag: Tag,
  ...payload: InvokeArgs<Tag>
): Promise<InvokeResult<Tag>> {
  return dispatch(tag, payload[0] ?? null)
}

export function send<Tag extends InvokeTag>(tag: Tag, ...payload: InvokeArgs<Tag>) {
  void invoke(tag, ...payload).catch(() => undefined)
}

export function cancellable<Tag extends InvokeTag>(
  tag: Tag,
  payload: InvokeArgs<Tag>[0],
  signal: AbortSignal | undefined,
): Promise<InvokeResult<Tag>> {
  if (signal?.aborted) return Promise.reject(signal.reason)

  return new Promise<InvokeResult<Tag>>((resolve, reject) => {
    const onAbort = () => reject(signal?.reason)
    signal?.addEventListener("abort", onAbort, { once: true })

    void dispatch(tag, payload ?? null)
      .then((value) => {
        signal?.removeEventListener("abort", onAbort)
        resolve(value)
      })
      .catch((error: unknown) => {
        signal?.removeEventListener("abort", onAbort)
        reject(error)
      })
  })
}

async function dispatch<Tag extends InvokeTag>(tag: Tag, payload: unknown): Promise<InvokeResult<Tag>> {
  const encodedPayload = encodePayload(tag, payload)
  const raw = await tauriBridge.invoke<unknown>("desktop_rpc", {
    tag,
    payload: encodedPayload,
  })
  return decodeResult(tag, raw) as InvokeResult<Tag>
}

export function listen<Tag extends EventTag>(tag: Tag, listener: (value: EventValue<Tag>) => void) {
  const callback = listener as (value: DesktopEvent) => void
  const callbacks = listeners.get(tag) ?? new Set()
  callbacks.add(callback)
  listeners.set(tag, callbacks)

  return () => {
    callbacks.delete(callback)
    if (callbacks.size === 0) listeners.delete(tag)
  }
}

function encodePayload(tag: InvokeTag, payload: unknown): unknown {
  if (payload === null || payload === undefined) return null
  if (tag === "DraftsPutBlob" && typeof payload === "object" && "data" in payload) {
    const data = (payload as { data: unknown }).data
    if (data instanceof Uint8Array) {
      return { data: bytesToBase64(data) }
    }
  }
  return omitUndefined(payload)
}

function decodeResult(tag: InvokeTag, value: unknown): unknown {
  if (value === null || value === undefined) return value
  if ((tag === "DraftsGetBlob" || tag === "FilesReadPickedFile") && typeof value === "string") {
    return base64ToBytes(value)
  }
  if (tag === "FilesReadClipboardImage" && typeof value === "object" && "buffer" in value) {
    const img = value as { buffer: unknown; width: number; height: number }
    if (typeof img.buffer === "string") {
      return { buffer: base64ToBytes(img.buffer), width: img.width, height: img.height }
    }
  }
  return value
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = ""
  const chunkSize = 0x8000
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize)
    binary += String.fromCharCode(...slice)
  }
  return btoa(binary)
}

function base64ToBytes(encoded: string): Uint8Array {
  const binary = atob(encoded)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i)
  }
  return out
}
