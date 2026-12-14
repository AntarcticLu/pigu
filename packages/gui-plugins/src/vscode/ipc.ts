import { Schema } from "effect"
import { Ipc } from "@opencode/plugin/gui"

const text = (maximum: number) => Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(maximum))

export const VsCodeAction = Schema.Literals(["reload", "quickOpen", "toggleSidebar", "save", "focus"])

export type VsCodeAction = typeof VsCodeAction.Type

export const VsCodePaneEvent = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("status"),
    phase: Schema.Literals(["starting", "downloading", "loading", "ready"]),
  }),
  Schema.Struct({
    type: Schema.Literal("popout"),
    poppedOut: Schema.Boolean,
    embed: Schema.optionalKey(text(256)),
  }),
  Schema.Struct({
    type: Schema.Literal("activate"),
    directory: text(16_384),
    serverID: Schema.optionalKey(text(256)),
  }),
  Schema.Struct({
    type: Schema.Literal("error"),
    code: Schema.Literals(["not_found", "failed"]),
    message: Schema.String,
  }),
])

export type VsCodePaneEvent = typeof VsCodePaneEvent.Type

export const VsCodePane = Ipc.define({
  id: "vscode.pane",
  methods: {
    open: {
      input: Schema.Struct({
        binding: text(4096),
        directory: text(16_384),
        serverID: Schema.optionalKey(text(256)),
        serverName: Schema.optionalKey(text(256)),
        file: Schema.optionalKey(text(16_384)),
        line: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThan(0))),
        endLine: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThan(0))),
        theme: Schema.optionalKey(Schema.Literals(["dark", "light"])),
      }),
      output: Schema.Struct({
        embed: text(256),
        phase: Schema.Literals(["starting", "downloading", "loading", "ready"]),
        poppedOut: Schema.Boolean,
      }),
    },
    openFile: {
      input: Schema.Struct({
        binding: text(4096),
        directory: text(16_384),
        serverID: Schema.optionalKey(text(256)),
        path: text(16_384),
        line: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThan(0))),
        endLine: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThan(0))),
        preserveFocus: Schema.optionalKey(Schema.Boolean),
        reveal: Schema.optionalKey(Schema.Boolean),
      }),
    },
    popout: {
      input: Schema.Struct({
        binding: text(4096),
        x: Schema.optionalKey(Schema.Finite),
        y: Schema.optionalKey(Schema.Finite),
      }),
      output: Schema.Struct({
        poppedOut: Schema.Boolean,
      }),
    },
    dock: {
      input: Schema.Struct({
        binding: text(4096),
      }),
      output: Schema.Struct({
        embed: Schema.String,
        poppedOut: Schema.Boolean,
      }),
    },
    focusPopout: {
      input: Schema.Struct({
        binding: text(4096),
      }),
    },
    action: {
      input: Schema.Struct({
        binding: text(4096),
        action: VsCodeAction,
      }),
    },
    setTheme: {
      input: Schema.Struct({
        theme: Schema.Literals(["dark", "light"]),
      }),
    },
    close: {
      input: Schema.Struct({
        binding: text(4096),
      }),
    },
  },
  events: {
    event: Schema.Struct({
      binding: Schema.String,
      event: VsCodePaneEvent,
    }),
  },
})
