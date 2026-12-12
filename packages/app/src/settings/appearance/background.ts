import { Predicate } from "effect"

export type AppearanceBackgroundImage = {
  dataUrl: string
  name: string
}

export const DEFAULT_BACKGROUND_OPACITY = 0.2

export const DEFAULT_BACKGROUND_BLUR = 0

export const backgroundOpacityOptions = [0.1, 0.2, 0.35, 0.5] as const

export const backgroundBlurOptions = [0, 4, 8, 16] as const

export const MAX_BACKGROUND_UPLOAD_BYTES = 20 * 1024 * 1024

export const MAX_BACKGROUND_DATA_URL_LENGTH = 2_000_000

export const COMPRESS_THRESHOLD_DATA_URL_LENGTH = 360_000

export const MAX_BACKGROUND_IMAGE_DIMENSION = 1920

const MIN_BACKGROUND_OPACITY = 0.08

const MAX_BACKGROUND_OPACITY = 0.65

const MIN_BACKGROUND_BLUR = 0

const MAX_BACKGROUND_BLUR = 24

const BACKGROUND_DATA_URL_PATTERN = /^data:image\/(png|jpeg|jpg|webp|gif|avif|bmp);base64,([A-Za-z0-9+/=\s]+)$/i

export type RootBackgroundState = {
  active: boolean
  opacity: string | undefined
  blur: string | undefined
  image: string | undefined
}

export type PrepareBackgroundImageResult =
  | { ok: true; image: AppearanceBackgroundImage }
  | { ok: false; reason: "invalid-type" | "too-large" | "read-failed" }

export function clampBackgroundOpacity(value: number | undefined): number {
  if (value === undefined || !Number.isFinite(value)) return DEFAULT_BACKGROUND_OPACITY

  const clamped = Math.min(MAX_BACKGROUND_OPACITY, Math.max(MIN_BACKGROUND_OPACITY, value))

  return Math.round(clamped * 100) / 100
}

export function clampBackgroundBlur(value: number | undefined): number {
  if (value === undefined || !Number.isFinite(value)) return DEFAULT_BACKGROUND_BLUR

  const clamped = Math.min(MAX_BACKGROUND_BLUR, Math.max(MIN_BACKGROUND_BLUR, value))

  return Math.round(clamped)
}

export function closestOption<T extends number>(value: number, options: readonly T[]): T {
  let best = options[0]
  let bestDistance = Math.abs(value - best)

  for (const option of options) {
    const distance = Math.abs(value - option)

    if (distance < bestDistance) {
      best = option
      bestDistance = distance
    }
  }

  return best
}

export function encodeBackgroundCssUrl(dataUrl: string | undefined): string | undefined {
  const trimmed = dataUrl?.trim()

  if (!trimmed) return

  const match = trimmed.match(BACKGROUND_DATA_URL_PATTERN)

  if (!match) return

  const mime = match[1].toLowerCase()
  const payload = match[2].replace(/\s+/g, "")

  if (!payload) return

  return `url("data:image/${mime};base64,${payload}")`
}

export function resolveRootBackgroundState(input: {
  opacity: number
  blur: number
  imageUrl: string | undefined
}): RootBackgroundState {
  const image = encodeBackgroundCssUrl(input.imageUrl)

  if (!image) {
    return { active: false, opacity: undefined, blur: undefined, image: undefined }
  }

  return {
    active: true,
    opacity: String(clampBackgroundOpacity(input.opacity)),
    blur: `${clampBackgroundBlur(input.blur)}px`,
    image,
  }
}

function readFileAsDataUrl(file: File): Promise<string | undefined> {
  if (typeof FileReader === "undefined") return Promise.resolve(undefined)

  return new Promise((resolve) => {
    const reader = new FileReader()

    reader.onload = () => {
      resolve(Predicate.isString(reader.result) ? reader.result : undefined)
    }

    reader.onerror = () => {
      resolve(undefined)
    }

    reader.readAsDataURL(file)
  })
}

function compressBackgroundDataUrl(dataUrl: string): Promise<string> {
  if (typeof document === "undefined" || typeof Image === "undefined") {
    return Promise.resolve(dataUrl)
  }

  return new Promise((resolve) => {
    const image = new Image()

    image.onload = () => {
      const width = image.naturalWidth || image.width
      const height = image.naturalHeight || image.height

      if (!width || !height) {
        resolve(dataUrl)

        return
      }

      const scale = Math.min(1, MAX_BACKGROUND_IMAGE_DIMENSION / Math.max(width, height))
      const targetWidth = Math.max(1, Math.round(width * scale))
      const targetHeight = Math.max(1, Math.round(height * scale))
      const canvas = document.createElement("canvas")
      canvas.width = targetWidth
      canvas.height = targetHeight
      const ctx = canvas.getContext("2d")

      if (!ctx) {
        resolve(dataUrl)

        return
      }

      ctx.drawImage(image, 0, 0, targetWidth, targetHeight)

      const webp = canvas.toDataURL("image/webp", 0.82)
      const encoded = webp.startsWith("data:image/webp") ? webp : canvas.toDataURL("image/jpeg", 0.82)

      resolve(encoded.length < dataUrl.length ? encoded : dataUrl)
    }

    image.onerror = () => {
      resolve(dataUrl)
    }

    image.src = dataUrl
  })
}

export async function prepareBackgroundImageFile(file: File): Promise<PrepareBackgroundImageResult> {
  const mime = file.type.toLowerCase()

  if (!mime.startsWith("image/") || mime === "image/svg+xml") {
    return { ok: false, reason: "invalid-type" }
  }

  if (file.size > MAX_BACKGROUND_UPLOAD_BYTES) {
    return { ok: false, reason: "too-large" }
  }

  const raw = await readFileAsDataUrl(file)

  if (!raw) {
    return { ok: false, reason: "read-failed" }
  }

  const finalDataUrl =
    mime !== "image/gif" && raw.length > COMPRESS_THRESHOLD_DATA_URL_LENGTH
      ? await compressBackgroundDataUrl(raw)
      : raw

  if (!encodeBackgroundCssUrl(finalDataUrl)) {
    return { ok: false, reason: "invalid-type" }
  }

  if (finalDataUrl.length > MAX_BACKGROUND_DATA_URL_LENGTH) {
    return { ok: false, reason: "too-large" }
  }

  return {
    ok: true,
    image: {
      dataUrl: finalDataUrl,
      name: file.name || "background",
    },
  }
}
