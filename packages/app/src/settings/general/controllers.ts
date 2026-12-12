import { createMemo, createResource, onMount, type Accessor } from "solid-js"
import type { ColorScheme } from "@opencode/ui/theme/context"
import { useTheme } from "@opencode/ui/theme/context"
import {
  monoDefault,
  monoFontFamily,
  monoInput,
  sansDefault,
  sansFontFamily,
  sansInput,
  type ReduceMotion,
  terminalDefault,
  terminalFontFamily,
  terminalInput,
  useSettings,
} from "@/settings/model"
import {
  backgroundBlurOptions,
  backgroundOpacityOptions,
  closestOption,
  prepareBackgroundImageFile,
} from "@/settings/appearance/background"
import { usePlatform } from "@/runtime/platform/platform"
import { desktopZoomLevels, nextDesktopZoomLevel, type DesktopZoomLevel } from "@/shell/commands/desktop-menu"
import { playSoundById, SOUND_OPTIONS } from "@/shell/notifications/sound"
import { createSoundPreviewController } from "./behavior"
import { ServerConnection } from "@/runtime/server/registry"
import { useServerCtx } from "@/runtime/server/runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"

export function createServerShellController(server: Accessor<ServerConnection.Any>) {
  const language = useLanguage()
  const serverCtx = useServerCtx(server)

  // Loads again for the controller a server's new credentials start; a server without one keeps the initial value.
  const [state, actions] = createResource(
    serverCtx,
    async (context) => {
      const [entries, shells] = await Promise.all([
        context.sdk.api.config.get().catch(() => []),
        context.sdk.api.config.shells().catch(() => []),
      ])

      const boundary = entries.findIndex((entry) => entry.type === "directory")
      const global = boundary === -1 ? entries : entries.slice(0, boundary)

      return {
        shells,
        shell: global
          .flatMap((entry) => (entry.type === "document" && entry.info.shell !== undefined ? [entry.info.shell] : []))
          .at(-1),
      }
    },
    { initialValue: { shells: [], shell: undefined } },
  )

  return {
    shells: () => state.latest.shells,
    current: () => state.latest.shell ?? "",
    select: (value: string) => {
      const context = serverCtx()

      if (!context || value === (state.latest.shell ?? "")) return
      const previous = state.latest
      actions.mutate({ ...previous, shell: value || undefined })
      void context.sdk.api.experimental.config.update({ shell: value || null })
        .catch((error) => {
          actions.mutate(previous)
          showToast({
            variant: "error",
            title: language.t("common.requestFailed"),
            description: error instanceof Error ? error.message : language.t("common.requestFailed"),
          })
        })
    },
  }
}

const classicThemes = [
  { id: "oc-2", zh: "黑色", en: "Dark" },
  { id: "white", zh: "白色", en: "Light" },
  { id: "zenburn", zh: "灰色", en: "Gray" },
  { id: "everforest", zh: "绿色", en: "Green" },
] as const

const backgroundBlurLabels = {
  0: "settings.appearance.row.background.blur.none",
  4: "settings.appearance.row.background.blur.subtle",
  8: "settings.appearance.row.background.blur.medium",
  16: "settings.appearance.row.background.blur.strong",
} as const

const backgroundErrorMessages = {
  "invalid-type": "settings.appearance.row.background.invalidType",
  "too-large": "settings.appearance.row.background.tooLarge",
  "read-failed": "settings.appearance.row.background.readFailed",
} as const

export function createAppearanceSettingsController() {
  const settings = useSettings()
  const platform = usePlatform()
  const language = useLanguage()
  const theme = useTheme()

  const themes = createMemo(() =>
    classicThemes.map((item) => ({ id: item.id, name: language.tr(item.zh, item.en) })),
  )

  onMount(() => void theme.loadThemes())

  return {
    scheme: {
      current: theme.colorScheme,
      select: (value: ColorScheme) => theme.setColorScheme(value),
    },
    theme: {
      options: themes,
      current: createMemo(() => themes().find((option) => option.id === theme.themeId()) ?? themes()[2]),
      select: (option: { id: string } | null) => option && theme.setTheme(option.id),
    },
    background: {
      opacity: {
        options: [...backgroundOpacityOptions],
        current: () => closestOption(settings.appearance.backgroundOpacity(), backgroundOpacityOptions),
        label: (value: number) => new Intl.NumberFormat(language.intl(), { style: "percent" }).format(value),
        select: (value: number | null) => value !== null && settings.appearance.setBackgroundOpacity(value),
      },
      blur: {
        options: [...backgroundBlurOptions],
        current: () => closestOption(settings.appearance.backgroundBlur(), backgroundBlurOptions),
        label: (value: (typeof backgroundBlurOptions)[number]) => language.t(backgroundBlurLabels[value]),
        select: (value: (typeof backgroundBlurOptions)[number] | null) =>
          value !== null && settings.appearance.setBackgroundBlur(value),
      },
      image: {
        current: settings.appearance.backgroundImage,
        hasImage: () => settings.appearance.backgroundImage().dataUrl.length > 0,
        async pick(file: File) {
          const result = await prepareBackgroundImageFile(file)

          if (!result.ok) {
            showToast({
              variant: "error",
              title: language.t("common.requestFailed"),
              description: language.t(backgroundErrorMessages[result.reason]),
            })

            return false
          }

          settings.appearance.setBackgroundImage(result.image)

          return true
        },
        clear: () => settings.appearance.clearBackgroundImage(),
      },
    },
    zoom: {
      available: () => platform.zoomLevel !== undefined,
      options: [...desktopZoomLevels],
      current: () => platform.zoomLevel?.() ?? 1,
      canZoomOut: () => (platform.zoomLevel?.() ?? 1) > desktopZoomLevels[0] + 0.01,
      canZoomIn: () => (platform.zoomLevel?.() ?? 1) < desktopZoomLevels[desktopZoomLevels.length - 1] - 0.01,
      label: (level: DesktopZoomLevel) => new Intl.NumberFormat(language.intl(), { style: "percent" }).format(level),
      select: (level: DesktopZoomLevel) => void platform.setZoomLevel?.(level),
      zoomOut: () => void platform.setZoomLevel?.(nextDesktopZoomLevel(platform.zoomLevel?.() ?? 1, "out")),
      zoomIn: () => void platform.setZoomLevel?.(nextDesktopZoomLevel(platform.zoomLevel?.() ?? 1, "in")),
    },
    reduceMotion: {
      current: settings.appearance.reduceMotion,
      select: (value: ReduceMotion) => settings.appearance.setReduceMotion(value),
    },
    fonts: {
      ui: createMemo(() => ({
        value: sansInput(settings.appearance.uiFont()),
        family: sansFontFamily(settings.appearance.uiFont()),
        placeholder: sansDefault,
      })),
      code: createMemo(() => ({
        value: monoInput(settings.appearance.font()),
        family: monoFontFamily(settings.appearance.font()),
        placeholder: monoDefault,
      })),
      terminal: createMemo(() => ({
        value: terminalInput(settings.appearance.terminalFont()),
        family: terminalFontFamily(settings.appearance.terminalFont()),
        placeholder: terminalDefault,
      })),
      setUI: (value: string) => settings.appearance.setUIFont(value),
      setCode: (value: string) => settings.appearance.setFont(value),
      setTerminal: (value: string) => settings.appearance.setTerminalFont(value),
    },
  }
}

const noneSound = { id: "none", label: "sound.option.none" } as const

export const soundOptions = [noneSound, ...SOUND_OPTIONS]

export type SoundSelectOption = (typeof soundOptions)[number]

export function createSoundSettingsController() {
  const settings = useSettings()
  const preview = createSoundPreviewController(playSoundById)

  const channel = (
    enabled: Accessor<boolean>,
    current: Accessor<string>,
    setEnabled: (value: boolean) => void,
    set: (id: string) => void,
  ) => ({
    current: createMemo(() =>
      enabled() ? (soundOptions.find((option) => option.id === current()) ?? noneSound) : noneSound,
    ),
    highlight: (option: SoundSelectOption | undefined) => {
      if (!option) return
      preview.play(option.id === "none" ? undefined : option.id)
    },
    select: (option: SoundSelectOption | null) => {
      if (!option) return

      if (option.id === "none") {
        setEnabled(false)
        preview.stop()

        return
      }

      setEnabled(true)
      set(option.id)
      preview.play(option.id)
    },
  })

  return {
    agent: channel(
      settings.sounds.agentEnabled,
      settings.sounds.agent,
      (value) => settings.sounds.setAgentEnabled(value),
      (id) => settings.sounds.setAgent(id),
    ),
    permissions: channel(
      settings.sounds.permissionsEnabled,
      settings.sounds.permissions,
      (value) => settings.sounds.setPermissionsEnabled(value),
      (id) => settings.sounds.setPermissions(id),
    ),
    questions: channel(
      settings.sounds.questionsEnabled,
      settings.sounds.questions,
      (value) => settings.sounds.setQuestionsEnabled(value),
      (id) => settings.sounds.setQuestions(id),
    ),
    errors: channel(
      settings.sounds.errorsEnabled,
      settings.sounds.errors,
      (value) => settings.sounds.setErrorsEnabled(value),
      (id) => settings.sounds.setErrors(id),
    ),
  }
}

export type ShellSettingsController = ReturnType<typeof createServerShellController>

export type AppearanceSettingsController = ReturnType<typeof createAppearanceSettingsController>

export type SoundSettingsController = ReturnType<typeof createSoundSettingsController>
