import { Schema } from "effect"
import { builtinCatalog } from "@opencode/plugin/gui/builtin"
import { Plugin, Store } from "@opencode/plugin/gui"
import en from "./i18n/en"

const VsCodePreferences = Schema.Struct({
  autoFollow: Schema.Boolean,
})

export default Plugin.define({
  stores: {
    prefs: Store.global(VsCodePreferences, { autoFollow: true }, "vscode.prefs"),
  },
  i18n: builtinCatalog({
    en,
    zh: () => import("./i18n/zh"),
  }),
})
