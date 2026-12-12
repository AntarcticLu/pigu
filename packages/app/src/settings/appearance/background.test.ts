import { describe, expect, test } from "bun:test"
import {
  backgroundBlurOptions,
  backgroundOpacityOptions,
  clampBackgroundBlur,
  clampBackgroundOpacity,
  closestOption,
  DEFAULT_BACKGROUND_BLUR,
  DEFAULT_BACKGROUND_OPACITY,
  encodeBackgroundCssUrl,
  prepareBackgroundImageFile,
  resolveRootBackgroundState,
} from "./background"

describe("appearance background helpers", () => {
  test("clamps opacity and blur values with finite defaults", () => {
    expect(clampBackgroundOpacity(undefined)).toBe(DEFAULT_BACKGROUND_OPACITY)
    expect(clampBackgroundOpacity(Number.NaN)).toBe(DEFAULT_BACKGROUND_OPACITY)
    expect(clampBackgroundOpacity(Number.POSITIVE_INFINITY)).toBe(DEFAULT_BACKGROUND_OPACITY)
    expect(clampBackgroundOpacity(0.01)).toBe(0.08)
    expect(clampBackgroundOpacity(0.95)).toBe(0.65)
    expect(clampBackgroundOpacity(0.333)).toBe(0.33)

    expect(clampBackgroundBlur(undefined)).toBe(DEFAULT_BACKGROUND_BLUR)
    expect(clampBackgroundBlur(Number.NaN)).toBe(DEFAULT_BACKGROUND_BLUR)
    expect(clampBackgroundBlur(-5)).toBe(0)
    expect(clampBackgroundBlur(40)).toBe(24)
    expect(clampBackgroundBlur(7.6)).toBe(8)
  })

  test("finds the closest preset option for numeric controls", () => {
    expect(closestOption(0.2, backgroundOpacityOptions)).toBe(0.2)
    expect(closestOption(0.29, backgroundOpacityOptions)).toBe(0.35)
    expect(closestOption(0.05, backgroundOpacityOptions)).toBe(0.1)

    expect(closestOption(0, backgroundBlurOptions)).toBe(0)
    expect(closestOption(5, backgroundBlurOptions)).toBe(4)
    expect(closestOption(14, backgroundBlurOptions)).toBe(16)
  })

  test("validates and normalizes image data URLs for CSS usage", () => {
    expect(encodeBackgroundCssUrl("data:image/png;base64,iVBOR w0KGgo=\n")).toBe(
      'url("data:image/png;base64,iVBORw0KGgo=")',
    )
    expect(encodeBackgroundCssUrl("DATA:image/JPEG;base64,/9j/4AAQ==")).toBe('url("data:image/jpeg;base64,/9j/4AAQ==")')

    expect(encodeBackgroundCssUrl("")).toBeUndefined()
    expect(encodeBackgroundCssUrl("https://example.com/bg.png")).toBeUndefined()
    expect(encodeBackgroundCssUrl("javascript:alert(1)")).toBeUndefined()
    expect(encodeBackgroundCssUrl("data:image/svg+xml;base64,PHN2Zz4=")).toBeUndefined()
    expect(encodeBackgroundCssUrl('data:image/png;base64,abc");background:red;')).toBeUndefined()
  })

  test("resolves root background attributes and CSS variables from image availability", () => {
    expect(
      resolveRootBackgroundState({
        opacity: 0.35,
        blur: 8,
        imageUrl: undefined,
      }),
    ).toEqual({ active: false, opacity: undefined, blur: undefined, image: undefined })

    expect(
      resolveRootBackgroundState({
        opacity: 0.35,
        blur: 8,
        imageUrl: "",
      }),
    ).toEqual({ active: false, opacity: undefined, blur: undefined, image: undefined })

    expect(
      resolveRootBackgroundState({
        opacity: 0.35,
        blur: 8,
        imageUrl: "https://example.com/bg.png",
      }),
    ).toEqual({ active: false, opacity: undefined, blur: undefined, image: undefined })

    expect(
      resolveRootBackgroundState({
        opacity: 0.5,
        blur: 16,
        imageUrl: "data:image/webp;base64,UklGRg==",
      }),
    ).toEqual({
      active: true,
      opacity: "0.5",
      blur: "16px",
      image: 'url("data:image/webp;base64,UklGRg==")',
    })
  })

  test("validates selected background files before persistence", async () => {
    const valid = await prepareBackgroundImageFile(new File(["png-bytes"], "wallpaper.png", { type: "image/png" }))

    expect(valid.ok).toBe(true)

    if (valid.ok) {
      expect(valid.image.name).toBe("wallpaper.png")
      expect(valid.image.dataUrl).toStartWith("data:image/png;base64,")
    }

    const wrongType = await prepareBackgroundImageFile(new File(["hello"], "note.txt", { type: "text/plain" }))
    expect(wrongType).toEqual({ ok: false, reason: "invalid-type" })

    const svgType = await prepareBackgroundImageFile(new File(["<svg/>"], "bg.svg", { type: "image/svg+xml" }))
    expect(svgType).toEqual({ ok: false, reason: "invalid-type" })

    const oversized = await prepareBackgroundImageFile(
      new File([new Uint8Array(1_600_000)], "huge.gif", { type: "image/gif" }),
    )

    expect(oversized).toEqual({ ok: false, reason: "too-large" })
  })
})
