import { describe, expect, test } from "bun:test"
import { detectModelModality, pickPreferredModalityDefault, rankModalityCandidate } from "./protocol"

describe("detectModelModality", () => {
  test("classifies text, image, video, and audio model ids", () => {
    expect(detectModelModality("gpt-5")).toBe("text")
    expect(detectModelModality("claude-sonnet-4-5")).toBe("text")
    expect(detectModelModality("gpt-image-2")).toBe("image")
    expect(detectModelModality("gemini-2.5-flash-image")).toBe("image")
    expect(detectModelModality("sora-2")).toBe("video")
    expect(detectModelModality("veo-3")).toBe("video")
    expect(detectModelModality("whisper-large-v3")).toBe("audio")
    expect(detectModelModality("gpt-4o-audio-preview")).toBe("audio")
  })
})

describe("pickPreferredModalityDefault", () => {
  test("returns empty string when no models of the modality are enabled", () => {
    expect(
      pickPreferredModalityDefault({
        modality: "image",
        visibleKeys: [],
        currentDefault: "openai/gpt-image-2",
        preferredKey: "openai/dall-e-3",
      }),
    ).toBe("")
  })

  test("keeps the current default when it remains enabled", () => {
    expect(
      pickPreferredModalityDefault({
        modality: "image",
        visibleKeys: ["openai/dall-e-3", "openai/gpt-image-2"],
        currentDefault: "openai/dall-e-3",
        preferredKey: "openai/gpt-image-2",
      }),
    ).toBe("openai/dall-e-3")
  })

  test("selects preferredKey when current default is missing or disabled", () => {
    expect(
      pickPreferredModalityDefault({
        modality: "video",
        visibleKeys: ["google/veo-3", "openai/sora-2"],
        currentDefault: "runway/gen-4",
        preferredKey: "openai/sora-2",
      }),
    ).toBe("openai/sora-2")
  })

  test("falls back to highest ranked enabled candidate when current default is turned off", () => {
    expect(rankModalityCandidate("image", "gpt-image-2")).toBeLessThan(rankModalityCandidate("image", "gpt-image-1"))
    expect(rankModalityCandidate("image", "gpt-image-1")).toBeLessThan(
      rankModalityCandidate("image", "gemini-2.5-flash-image"),
    )
    expect(
      pickPreferredModalityDefault({
        modality: "image",
        visibleKeys: ["openai/dall-e-3", "google/gemini-2.5-flash-image", "openai/gpt-image-2"],
        currentDefault: "custom/disabled-image",
      }),
    ).toBe("openai/gpt-image-2")
  })

  test("breaks equal-rank ties deterministically", () => {
    expect(
      pickPreferredModalityDefault({
        modality: "audio",
        visibleKeys: ["openai/whisper-1", "elevenlabs/tts-v2"],
        currentDefault: undefined,
      }),
    ).toBe("elevenlabs/tts-v2")
  })
})
