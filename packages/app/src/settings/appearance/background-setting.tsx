import { Button } from "@opencode/ui/button"
import { Select } from "@opencode/ui/select"
import { Show, createMemo, type Component } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { encodeBackgroundCssUrl } from "@/settings/appearance/background"
import type { AppearanceSettingsController } from "@/settings/general/controllers"
import { SettingsRow } from "@/settings/row"

export const BackgroundSetting: Component<{
  controller: AppearanceSettingsController["background"]
  showDescription?: boolean
}> = (props) => {
  const language = useLanguage()
  let inputRef: HTMLInputElement | undefined

  const encodedImageUrl = createMemo(() => encodeBackgroundCssUrl(props.controller.image.current().dataUrl))

  const handleFileChange = (event: Event & { currentTarget: HTMLInputElement }) => {
    const file = event.currentTarget.files?.[0]

    event.currentTarget.value = ""

    if (!file) return
    void props.controller.image.pick(file)
  }

  return (
    <>
      <SettingsRow
        title={language.t("settings.appearance.row.background.title")}
        description={
          props.controller.image.hasImage()
            ? props.controller.image.current().name
            : props.showDescription
              ? language.t("settings.appearance.row.background.description")
              : undefined
        }
      >
        <div class="flex flex-wrap items-center justify-end gap-2">
          <input
            ref={inputRef}
            type="file"
            accept="image/png,image/jpeg,image/webp,image/gif,image/avif"
            class="hidden"
            onChange={handleFileChange}
          />
          <Show when={encodedImageUrl()}>
            {(url) => (
              <div
                aria-hidden="true"
                class="h-6 w-10 shrink-0 rounded border border-v2-border-border-base bg-cover bg-center"
                style={{ "background-image": url() }}
              />
            )}
          </Show>
          <Button
            type="button"
            data-action="settings-background"
            variant="outline"
            size="small"
            onClick={() => inputRef?.click()}
          >
            {props.controller.image.hasImage()
              ? language.t("settings.appearance.row.background.changeImage")
              : language.t("settings.appearance.row.background.chooseImage")}
          </Button>
          <Show when={props.controller.image.hasImage()}>
            <Button
              type="button"
              data-action="settings-background-clear"
              variant="ghost-muted"
              size="small"
              onClick={props.controller.image.clear}
            >
              {language.t("settings.appearance.row.background.clearImage")}
            </Button>
          </Show>
        </div>
      </SettingsRow>

      <Show when={props.controller.image.hasImage()}>
        <SettingsRow title={language.t("settings.appearance.row.background.strength")}>
          <Select
            data-action="settings-background-opacity"
            options={props.controller.opacity.options}
            current={props.controller.opacity.current()}
            placement="bottom-end"
            gutter={6}
            numeric
            value={(value) => String(value)}
            label={props.controller.opacity.label}
            onSelect={props.controller.opacity.select}
          />
        </SettingsRow>

        <SettingsRow title={language.t("settings.appearance.row.background.blur")}>
          <Select
            data-action="settings-background-blur"
            options={props.controller.blur.options}
            current={props.controller.blur.current()}
            placement="bottom-end"
            gutter={6}
            value={(value) => String(value)}
            label={props.controller.blur.label}
            onSelect={props.controller.blur.select}
          />
        </SettingsRow>
      </Show>
    </>
  )
}
