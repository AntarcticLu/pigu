import type { Data } from "@opencode/client/solid"
import type { LocationRef, OpenCodeClient, ProjectListOutput, WorktreeDirectory } from "@opencode/client/promise"
import type { Schema } from "effect"
import type { JSX } from "solid-js"
import type { Store } from "solid-js/store"
import type { Cleanup, OS, Persisted, StoreFrom } from "./core.js"
import type { IconName, Link, SessionPanelMenuItem } from "./registries.js"

/**
 * A server the app lists. One ref per id that follows the live connection: read `client`, `data` and `url` from it
 * each time, as a restarted or re-authenticated server gets a new controller under the same id.
 */
export interface ServerRef {
  /** Host key: "sidecar", an http URL, or `${plugin}:${id}` for servers a plugin contributes. */
  readonly id: string
  /** Display name; the id when the server has none. */
  readonly name: string
  /** The server's base URL. */
  readonly url: string
  /** The HTTP basic password the user configured; undefined when there is none. */
  readonly password?: string
  /** The server's API client. */
  readonly client: OpenCodeClient
  /** The server's synced data (sessions, projects, …). Reactive. */
  readonly data: Data
  /** The app's own local server, or a loopback http connection to its port. */
  readonly local: boolean
  /** The app's own server, the desktop sidecar. */
  readonly builtin: boolean
  /** The server's version works with this app; false after a health check found it incompatible. */
  readonly compatible: boolean
  /** The event connection to this server is up. */
  readonly connected: boolean
}

/** A session owned by an open shell tab, mounted or not. */
export interface SessionRef {
  /** `${server id}\n${session id}`: unique across servers. Key per-session state by it. */
  readonly key: string
  /** The session's id on its server. */
  readonly id: string
  /** The key of the shell tab that owns the session. */
  readonly tab: string
  /** The session's server. */
  readonly server: ServerRef
  /** The server is still creating the session. */
  readonly pending: boolean
  /**
   * Where the session runs. Undefined until the server reports it, and again while it is unknown, e.g. after the
   * server re-authenticates. Layout reads return nothing meanwhile; layout writes wait for it.
   */
  readonly location: LocationRef | undefined
}

/** A project as the sidebar lists it, with the worktrees found on disk and the user's local name and icon. */
export type Project = Omit<ProjectListOutput[number], "canonical"> & {
  /** The project's root directory. */
  worktree: string
  /** The project's worktrees. */
  worktrees: WorktreeDirectory[]
}

/** A file's content as the server read it. */
export type FileContent = {
  /**
   * How to read `content`.
   * - `text`: `content` is the text.
   * - `binary`: `bytes` holds the raw bytes, `content` is base64 when `encoding` says so, or empty when only `size` is known.
   */
  type: "text" | "binary"
  /** The text, or the base64 bytes of a binary file. */
  content: string
  /** The raw bytes of a binary file, when kept without base64 encoding. */
  bytes?: Uint8Array
  /** A unified diff of the file's uncommitted change, when there is one. */
  diff?: string
  /** The same change, parsed. */
  patch?: {
    /** The file's name before the change. */
    oldFileName: string
    /** The file's name after the change. */
    newFileName: string
    /** The header of the old side. */
    oldHeader?: string
    /** The header of the new side. */
    newHeader?: string
    /** The changed regions. */
    hunks: Array<{
      /** First line of the hunk in the old file. */
      oldStart: number
      /** Lines of the hunk in the old file. */
      oldLines: number
      /** First line of the hunk in the new file. */
      newStart: number
      /** Lines of the hunk in the new file. */
      newLines: number
      /** The hunk's lines, each prefixed with " ", "+" or "-". */
      lines: string[]
    }>
    /** The diff's index line. */
    index?: string
  }
  /** `base64` when `content` holds encoded bytes. */
  encoding?: "base64"
  /** The file's MIME type, when the server knows it. */
  mimeType?: string
  /** On-disk size when the bytes themselves are not retained. */
  size?: number
  /** A URL the server streams the file from with range requests, set instead of `bytes` for images, audio and video. */
  url?: string
}

/** A range of lines in a file, or in one side of its diff. */
export interface LineRange {
  /** The first line. */
  start: number
  /** The last line. */
  end: number
  /**
   * The diff side `start` is on. Omit it for the file itself.
   * - `additions`: the new side.
   * - `deletions`: the old side.
   */
  side?: "additions" | "deletions"
  /** The diff side `end` is on, when it differs from `side`. */
  endSide?: "additions" | "deletions"
}

/** One file of the session's workspace as the file model holds it. */
export interface FileState {
  /** The workspace-relative path. */
  path: string
  /** The file's name. */
  name: string
  /** The content has loaded at least once. */
  loaded?: boolean
  /** A load is in flight. */
  loading?: boolean
  /** The last load found no such file. */
  notFound?: boolean
  /** The last load's error message. */
  error?: string
  /** The loaded content. */
  content?: FileContent
}

/** An entry of the workspace file tree. */
export interface FileNode {
  /** The entry's name. */
  name: string
  /** The workspace-relative path. */
  path: string
  /** The absolute path. */
  absolute: string
  /**
   * What the entry is.
   * - `file`: a file.
   * - `directory`: a directory.
   */
  type: "file" | "directory"
  /** Ignored by the workspace's ignore files. */
  ignored: boolean
}

/** The session screen's workspace files: content, view state and the file tree, of the routed session. */
export interface Files {
  /** The workspace root directory. */
  readonly root: string
  /** The per-file view state (selection, scroll) has loaded. Reactive. */
  ready(): boolean
  /**
   * Normalizes a path, URL or `file://` link to a workspace-relative path. A path outside the root stays absolute.
   *
   * @param path - Any path or link to a file.
   */
  resolve(path: string): string
  /**
   * Whether a normalized path is absolute, and so outside the workspace.
   *
   * @param path - A path from `resolve`.
   */
  absolute(path: string): boolean
  /**
   * The file's state; undefined until `sync` first loads it. Reactive.
   *
   * @param path - A workspace-relative path.
   */
  get(path: string): FileState | undefined
  /**
   * The last load found no such file. Unlike `get`, it does not touch the content cache.
   *
   * @param path - A workspace path.
   */
  missing(path: string): boolean
  /**
   * Loads the file's content, once unless forced, and asks the server to watch a workspace file for changes.
   *
   * @param path - A workspace path.
   * @param options - Load options.
   */
  sync(
    path: string,
    options?: {
      /** Reloads even when the content has loaded. Defaults to false. */
      readonly force?: boolean
      /** Suppresses the error toast when the load fails. Defaults to false. */
      readonly silent?: boolean
    },
  ): Promise<void>
  /**
   * Stops the server watch `sync` started, for a file whose tab closed.
   *
   * @param path - A workspace path.
   */
  unwatch(path: string): void
  /**
   * Whether a file exists, checked by listing its directory without reading the file.
   *
   * @param path - A workspace-relative or absolute path.
   * @returns False when the file is missing or its directory cannot be listed.
   */
  exists(path: string): Promise<boolean>
  /**
   * Writes UTF-8 text content to a workspace file, creating missing parent directories, and refreshes its cached state.
   *
   * @param path - A workspace path.
   * @param content - The full UTF-8 file text to write.
   */
  write(path: string, content: string): Promise<void>
  /**
   * Creates a directory and any missing parent directories strictly inside the workspace root.
   *
   * @param path - A workspace-relative directory path.
   */
  mkdir(path: string): Promise<void>
  /**
   * Removes a file, symlink, or directory recursively strictly inside the workspace root.
   *
   * @param path - A workspace-relative path.
   */
  remove(path: string): Promise<void>
  /**
   * Renames or moves a file, symlink, or directory strictly inside the workspace root.
   *
   * @param from - The existing workspace-relative path.
   * @param to - The destination workspace-relative path.
   */
  rename(from: string, to: string): Promise<void>
  /**
   * Searches the workspace by fuzzy path.
   *
   * @param query - The search text.
   * @param options - Search options.
   * @returns Matching workspace-relative paths, best first.
   */
  search(
    query: string,
    options?: {
      /**
       * What to match. Defaults to `file`.
       * - `file`: files only.
       * - `any`: files and directories.
       */
      readonly kind?: "file" | "any"
      /** The most results to return. Defaults to the server's limit. */
      readonly limit?: number
      /** Aborts the search, which then rejects. A search that fails otherwise resolves with no results. */
      readonly signal?: AbortSignal
    },
  ): Promise<string[]>
  /** The selected line range per file, kept with the session's view state. */
  readonly selection: {
    /**
     * The file's selected range: null when the selection was cleared, undefined when none is stored. Reactive.
     *
     * @param path - A workspace path.
     */
    get(path: string): LineRange | null | undefined
    /**
     * Selects a range, or clears the selection with null.
     *
     * @param path - A workspace path.
     * @param range - The range to select.
     */
    set(path: string, range: LineRange | null): void
  }
  /** The scroll offset per file, kept with the session's view state. */
  readonly scroll: {
    /**
     * The file's stored scroll offset.
     *
     * @param path - A workspace path.
     */
    get(path: string): {
      /** Vertical offset in CSS pixels; undefined when none is stored. */
      readonly top?: number
      /** Horizontal offset in CSS pixels; undefined when none is stored. */
      readonly left?: number
    }
    /**
     * Stores the file's scroll offset. An offset left out keeps its stored value.
     *
     * @param path - A workspace path.
     * @param value - The offsets to store.
     */
    set(
      path: string,
      value: {
        /** Vertical offset in CSS pixels. */
        readonly top?: number
        /** Horizontal offset in CSS pixels. */
        readonly left?: number
      },
    ): void
  }
  /** The workspace file tree, loaded one directory at a time. */
  readonly tree: {
    /**
     * The loaded entries of a directory; empty until `sync` loads it. Reactive.
     *
     * @param path - A workspace-relative directory; "" for the root.
     */
    list(path: string): readonly FileNode[]
    /**
     * A directory's tree state; undefined before anything touched it. Reactive.
     *
     * @param path - A workspace-relative directory.
     */
    state(path: string):
      | {
          /** The directory is expanded. */
          expanded: boolean
          /** Its entries have loaded. */
          loaded?: boolean
          /** A load is in flight. */
          loading?: boolean
          /** The last load's error message. */
          error?: string
        }
      | undefined
    /**
     * Loads a directory's entries, once unless forced.
     *
     * @param path - A workspace-relative directory.
     * @param options - Load options.
     */
    sync(
      path: string,
      options?: {
        /** Lists the directory again even when it has loaded. Defaults to false. */
        readonly force?: boolean
      },
    ): Promise<void>
    /**
     * Expands a directory.
     *
     * @param path - A workspace-relative directory.
     * @param options - Expand options.
     */
    expand(
      path: string,
      options?: {
        /** False expands without loading its entries. Defaults to true. */
        readonly list?: boolean
      },
    ): void
    /**
     * Collapses a directory.
     *
     * @param path - A workspace-relative directory.
     */
    collapse(path: string): void
  }
}

/** A line comment the user left on a workspace file, before it is sent. */
export interface Comment {
  /** The comment's id. */
  id: string
  /** When it was made, in milliseconds since the epoch. */
  time: number
  /** The workspace path of the file. */
  file: string
  /** The lines it is about. */
  selection: LineRange
  /** The comment text. */
  comment: string
}

/** The session screen's line comments, by file, of the routed session's next prompt. */
export interface Comments {
  /**
   * The comments on one file, or on every file. Reactive.
   *
   * @param file - A workspace path; omit it for all comments.
   */
  list(file?: string): readonly Comment[]
  /**
   * Adds a comment and focuses it.
   *
   * @param input - The comment without its id and time.
   * @returns The comment with its id and time.
   */
  add(input: Omit<Comment, "id" | "time">): Comment
  /**
   * Replaces a comment's text. An unknown id does nothing.
   *
   * @param id - The comment's id.
   * @param comment - The new text.
   */
  update(id: string, comment: string): void
  /**
   * Removes a comment. An unknown id does nothing.
   *
   * @param id - The comment's id.
   */
  remove(id: string): void
  /** The comment a view should reveal and edit, e.g. the one just added. */
  readonly focus: {
    /** The focused comment, or null. Reactive. */
    current(): {
      /** The comment's file. */
      readonly file: string
      /** The comment's id. */
      readonly id: string
    } | null
    /**
     * Focuses a comment, or clears the focus with null.
     *
     * @param value - The comment's file and id.
     */
    set(
      value: {
        /** The comment's file. */
        readonly file: string
        /** The comment's id. */
        readonly id: string
      } | null,
    ): void
  }
  /** The comment views mark as current. */
  readonly active: {
    /** The current comment, or null. Reactive. */
    current(): {
      /** The comment's file. */
      readonly file: string
      /** The comment's id. */
      readonly id: string
    } | null
    /**
     * Marks a comment as current, or clears the mark with null.
     *
     * @param value - The comment's file and id.
     */
    set(
      value: {
        /** The comment's file. */
        readonly file: string
        /** The comment's id. */
        readonly id: string
      } | null,
    ): void
  }
}

/** A workspace file attached to the composer, with an optional line selection and comment. */
export interface ComposerFile {
  /** The part kind. */
  type: "file"
  /** The workspace path. */
  path: string
  /** The selected text, when only part of the file is attached. */
  selection?: {
    /** First selected line. */
    startLine: number
    /** Last selected line. */
    endLine: number
    /** First selected character on `startLine`. */
    startChar: number
    /** Character after the selection on `endLine`. */
    endChar: number
  }
  /** Text the chip previews. */
  preview?: string
  /** The user's comment on the attachment. */
  comment?: string
  /** The id that `Composer.update` and `detach` take. */
  commentID?: string
  /**
   * The view the comment was made in.
   * - `review`: the review panel.
   * - `file`: a file tab.
   */
  commentOrigin?: "review" | "file"
}

/**
 * A reference to something other than workspace lines, such as an element picked in a page, with an optional comment.
 * The model reads "The user referenced <subject>." when `comment` is empty, otherwise
 * "The user made the following comment regarding <subject>: <comment>".
 */
export interface ComposerNote {
  /** The part kind. */
  type: "note"
  /** The plugin that attached it. Opening the chip routes `Links.open({ href, origin })` to its LinkHandler. */
  origin: string
  /** The id that `Composer.update` and `detach` take. */
  commentID: string
  /** Chip text naming the subject, e.g. `button#save`. */
  label: string
  /** Primary heading while `comment` is empty, e.g. `button#save`. Defaults to `label`; ignored with a comment. */
  title?: string
  /** Plain-text footer with or without a comment, e.g. `Browser annotation`. Defaults to `label` when omitted. */
  subtitle?: string
  /** Chip icon. */
  icon: IconName
  /** What the comment is about, for the model. Quote untrusted text such as page content. */
  subject: string
  /** The user's comment. An empty string attaches the subject without a comment. */
  comment: string
  /** The link opening the chip routes, with `origin`. */
  href?: string
  /**
   * Replaces `subject` and `href` while the note stays in this app process, for references only this process
   * can resolve (e.g. a page element ref). A stored draft and a sent message restored by revert or fork drop it.
   */
  live?: {
    /** The subject while the note stays in this process. */
    readonly subject: string
    /** The link while the note stays in this process. */
    readonly href?: string
  }
}

/**
 * Text the user quoted from something the plugin shows, such as terminal output, with an optional comment. It
 * renders like a quote from the session timeline, under the source's icon and label. The model reads "The user quoted
 * the following from <subject>:" and the text, each line prefixed with `> `, then the comment when there is one.
 */
export interface ComposerQuote {
  /** The part kind. */
  type: "quote"
  /** The id that `Composer.update`, `detach` and `focus` take. */
  commentID: string
  /** The quoted text, as plain text. */
  text: string
  /** The user's comment on the quote. Omit it to let the user add one from the chip. */
  comment?: string
  /** Where the text came from. It stays with the draft and the sent message. */
  source: {
    /** Chip text while the quote has no comment, e.g. `Terminal`. */
    readonly label: string
    /** Chip icon. */
    readonly icon: IconName
    /** Where the text came from, for the model, e.g. `the terminal`. Not localized. */
    readonly subject: string
  }
}

/**
 * Positions a quote's optional comment editor beside its source, in viewport pixels. Called after the first editor
 * measurement, on scroll and resize, and when reactive values it reads change. The editor holds its opening bottom
 * edge as its input grows upward. Return undefined when the source is unavailable to use the composer tile instead.
 * Never persisted.
 *
 * @param size - The current editor width and its frozen opening height; never called with an unmeasured zero height.
 * @example
 * const anchor: ComposerQuoteAnchor = (size) => ({ top: 200, left: 400 - size.width / 2 })
 */
export type ComposerQuoteAnchor = (size: {
  /** Current editor width in pixels. */
  width: number
  /** Measured opening height in pixels, unchanged as the input grows. */
  height: number
}) =>
  | {
      /** Physical distance from the viewport's top edge, in pixels. Clamped to the viewport. */
      top: number
      /** Physical distance from the viewport's left edge, in pixels. Clamped to the viewport. */
      left: number
    }
  | undefined

/** Optional placement for a newly attached quote's comment editor. */
export interface ComposerFocusOptions {
  /** Positions the editor beside its source instead of its tile. Omit for tile placement. */
  anchor?: ComposerQuoteAnchor
}

/** A model the composer sends a prompt with, as the model picker names it. */
export interface ComposerModel {
  /** The provider's id, e.g. `anthropic`. */
  providerID: string
  /** The model's id within its provider, e.g. `claude-sonnet-4-5`. */
  modelID: string
  /** The model's variant, e.g. `high`. Undefined for the model's default. */
  variant?: string
}

/**
 * The session screen's composer: the routed session's next prompt, with its text, its attached parts and the model it
 * is sent with. Nothing here sends the prompt; the user does. A write to the draft (`insert`, `setText`, `attach`,
 * `update`, `detach`) made before the session's stored draft loads waits for it, then applies to the session routed
 * when it was made, in call order with the other draft writes; the stored draft is never replaced.
 */
export interface Composer {
  /**
   * The prompt's text, as plain text: a mention reads as its `@` text, and attachments and attached parts are left
   * out. In shell mode, the shell command. Empty until the session's draft loads, and in a subagent's session, which
   * has no composer. Reactive.
   *
   * @example
   * const empty = () => screen.composer.text().trim() === ""
   */
  text(): string
  /**
   * Inserts plain text into the prompt as typing would, at the cursor the user last left in it, else at the end, and
   * moves the cursor after it. Selected text is not replaced. The text is not parsed: `@path` stays text rather than a
   * mention, and line breaks stay line breaks. Focus stays where it is; call `focus` to move it. Before the session's
   * draft loads, it waits and applies in call order. Does nothing in a subagent's session, which has no composer, or
   * for empty text.
   *
   * @param text - The text to insert.
   *
   * @example
   * screen.composer.insert(`Explain ${path}`)
   */
  insert(text: string): void
  /**
   * Replaces the prompt's text, mentions included, and moves the cursor to the end. Attachments and attached parts
   * stay. Before the session's draft loads, it waits and applies in call order. Does nothing in a subagent's session,
   * which has no composer.
   *
   * @param text - The new text. Empty clears the text.
   */
  setText(text: string): void
  /**
   * The model the next prompt is sent with: the user's choice for the routed session, else the session's agent
   * default, else the app's default. Undefined while the model catalog loads, when no connected provider offers the
   * choice, and in a subagent's session, which has no composer. Reactive.
   */
  model(): ComposerModel | undefined
  /**
   * Selects the model for the routed session's next prompts, as picking it in the model picker does: it becomes the
   * session's choice and the first recent model. Without `variant`, the model keeps the variant the picker would show
   * for it. Returns false, and changes nothing, while the model catalog loads, when no connected provider offers the
   * model, when the model has no such variant, and in a subagent's session.
   *
   * @param model - The model, and optionally its variant.
   */
  setModel(model: ComposerModel): boolean
  /**
   * Selects a variant of the current model, as the composer's variant control does. Returns false, and changes
   * nothing, when there is no current model, when the model has no such variant, and in a subagent's session.
   *
   * @param variant - The variant. Undefined selects the model's default.
   */
  setVariant(variant: string | undefined): boolean
  /**
   * Attaches a file, a note or a quote to the next prompt. Focus stays where it is; call `focus` to move it. Before
   * the session's draft loads, it waits and applies in call order.
   *
   * @param part - The part to attach.
   */
  attach(part: ComposerFile | ComposerNote | ComposerQuote): void
  /**
   * Whether the composer takes quotes now. False in a subagent's session, which has no composer, and while the
   * composer runs shell commands. Reactive.
   *
   * @example
   * if (screen.composer.quotable()) screen.composer.attach(quote)
   */
  quotable(): boolean
  /**
   * Moves focus to the prompt, at its cursor. With the `commentID` of an attached quote, opens that quote's comment
   * editor instead. While the composer is not shown, such as on a narrow screen showing a panel, the prompt keeps
   * its focus and the comment editor opens once the composer shows.
   *
   * @param commentID - The attached quote whose comment editor to open. Omit it to focus the prompt.
   * @param options - Optional placement beside the quote's source. Omit to anchor to its composer tile.
   */
  focus(commentID?: string, options?: ComposerFocusOptions): void
  /**
   * Changes an attached part. Files, notes and quotes alike; a note or a quote takes only `comment`. Before the
   * session's draft loads, it waits and applies in call order.
   *
   * @param id - The part's `commentID`.
   * @param patch - The fields to change.
   */
  update(
    id: string,
    patch: {
      /** The new comment. */
      readonly comment?: string
      /** The new preview, for a file. */
      readonly preview?: string
    },
  ): void
  /**
   * Removes an attached part. Before the session's draft loads, it waits and applies in call order.
   *
   * @param id - The part's `commentID`.
   */
  detach(id: string): void
  /**
   * Whether keyboard focus is in the prompt now. Not reactive: read it where you act, such as in `Command.run`.
   *
   * @example
   * run: () => (screen.composer.focused() ? send() : false)
   */
  focused(): boolean
}

/** Work the session moved to the background. */
export interface BackgroundTask {
  /** The task's id. */
  id: string
  /**
   * What runs.
   * - `shell`: a shell command.
   * - `subagent`: a subagent.
   */
  type: "shell" | "subagent"
  /** The task's display label. */
  label: string
  /** The subagent's name, for `subagent` tasks. */
  agent?: string
}

/**
 * A routed session on the session screen: its identity and data, and nothing that acts on whichever session is
 * routed. Slot inputs and panel renders receive it, and `Sessions.current` returns it. One frozen object per routed
 * session and directory: a new one each time a session is routed, each time the routed session moves to another
 * directory, and once its shell tab is known. `key`, `id`, `tab`, `server`, `directory` and `visit` never change on
 * one object, and the other fields read this session's own data, never the route's. A render receives each new
 * object through its reactive input instead of remounting, so read `input.session` or `props.session` where you use
 * it rather than copying it. Key per-session state by `key`, which a move keeps. The workspace files, comments and
 * composer follow the route instead, so they belong to the screen: see `Screen`.
 */
export interface MountedSession extends SessionRef {
  /** This routing visit: a new object each time the session is routed, e.g. after Home and back; a move keeps it. */
  readonly visit: object
  /**
   * This session's project. `sandboxes` includes worktrees found on disk; `name` and `icon` carry the user's local
   * overrides. Reactive.
   */
  readonly project: Project | undefined
  /**
   * The sidebar project whose worktree or a sandbox is this session's directory, with the user's local name and
   * icon. Undefined when no listed project is opened there, e.g. for a session in a project subfolder. Reactive.
   */
  readonly listedProject:
    | {
        /** The project's root directory. */
        readonly worktree: string
        /** The user's local name for the project. */
        readonly name?: string
        /** The project's icon. */
        readonly icon?: Project["icon"]
      }
    | undefined
  /** The session's workspace directory. When the session moves, the next object carries the new one. */
  readonly directory: string
  /** The session runs in the project root rather than a worktree. Reactive. */
  readonly local: boolean
  /** Shell commands and subagents the session moved to the background; empty once another session is routed. */
  readonly background: readonly BackgroundTask[]
}

/**
 * The session screen: the app's view that shows the routed session, and stays the same object while it routes A, then
 * B, then A again. It follows the route on purpose: its files, comments and composer are the screen's workspace models,
 * and every action through them targets the session routed at that moment. Read it where you act, or pass it to the
 * views that render inside it; a `MountedSession` you keep never acts on another session.
 */
export interface SessionScreen {
  /** The routed workspace's files. */
  readonly file: Files
  /** The line comments of the routed session's next prompt. */
  readonly comment: Comments
  /** The routed session's composer. */
  readonly composer: Composer
}

/** The session screen, while it routes the mounted session. */
export interface Screen {
  /**
   * The mounted session screen: the same object for as long as it stays mounted, whichever session it routes. Defined
   * exactly when `Sessions.current()` is, after the screen's first render; undefined on Home, on a draft,
   * while the route has left the mounted screen, and before the app interface mounts. Panel callbacks and session
   * slots receive a non-null screen directly. Reactive.
   */
  current(): SessionScreen | undefined
}

/** The sessions of open shell tabs. */
export interface Sessions {
  /** Sessions owned by open shell tabs. Empty until the app interface mounts. Reactive. */
  list(): readonly SessionRef[]
  /**
   * The routed, mounted session: a new object each time a session is routed. Undefined on Home, on a draft, and
   * before the app interface mounts and during the screen's first render. Defined exactly when `Screen.current()`
   * is, after that first render. Panel and session-slot inputs are available during render directly.
   * Reactive.
   */
  current(): MountedSession | undefined
}

/**
 * Where a panel key stands in a session.
 * - `closed`: not in the strip.
 * - `open`: in the strip, not the tab its pane shows.
 * - `active`: the tab its pane shows, with the pane hidden (the side region closed, or the bottom pane hidden).
 * - `visible`: the tab its pane shows, on screen.
 */
export type PanelState = "closed" | "open" | "active" | "visible"

/** How `Layout.open` places a tab. */
export interface OpenOptions {
  /**
   * How the tab lands in the strip. Defaults to `open`.
   * - `open`: select it, reusing the preview slot.
   * - `preview`: select it as the new preview tab.
   * - `append`: add it at the end without selecting it, changing neither the region nor the preview tab.
   * - `select`: add it at the end and select it, keeping the preview tab. Like `background`, it keeps the
   *   narrow-screen view, and opens the side region.
   */
  readonly tab?: "open" | "preview" | "append" | "select"
  /**
   * On narrow screens, keep the current view, and open the side region so the tab shows when the window
   * is wide. Pass it when the user stays where they are (a palette pick, a composer chip) or the agent opened the tab.
   * Defaults to false.
   */
  readonly background?: boolean
}

/**
 * The session layout: side panel tabs, scroll offsets, and the settings and project dialogs. Panel keys are
 * `${plugin}:${tab id}`. Nothing throws before the app interface mounts: `ready()` is false, reads return what an
 * empty layout holds (each says its default), and writes (`open`, `close`, `toggle`, `hide`, `side.toggle`, `scroll.set`,
 * `settings`, `project`) wait and apply in call order once it mounts.
 */
export interface Layout {
  /** Viewport under 768px. Reactive. */
  narrow(): boolean
  /** Stored layout (tabs, scroll) has loaded; false before the app interface mounts. Reactive. */
  ready(): boolean
  /**
   * Opens a panel tab. Works for sessions that are not mounted. On narrow screens, an `open` or `preview` selects the
   * panel's mobile view; opening a tab its panel does not list, or a `transient` tab, stores nothing. A transient tab
   * is never selected on narrow screens, but a stored one stays the preview slot. Writes (`open`, `close`, `toggle`, `scroll.set`) made while `session.location` is
   * unknown wait until it is known, and apply in order.
   *
   * @param key - `${plugin}:${tab id}`.
   * @param session - The session whose strip changes.
   * @param options - How the tab lands; see `OpenOptions`.
   */
  open(key: string, session: SessionRef, options?: OpenOptions): void
  /**
   * Removes a tab from the strip and calls its panel's `close`.
   *
   * @param key - `${plugin}:${tab id}`.
   * @param session - The session whose strip changes.
   */
  close(key: string, session: SessionRef): void
  /**
   * Closes a visible tab, else opens it. Closing the last panel the side region was opened for also closes the region.
   *
   * @param key - `${plugin}:${tab id}`.
   * @param session - The session whose strip changes.
   */
  toggle(key: string, session: SessionRef): void
  /**
   * Hides the pane that shows a visible tab without closing the tab: the side region for a tab in the side panes, the
   * bottom pane for a tab the user moved there. Does nothing unless `state` is "visible". Opening the tab again shows
   * its pane.
   *
   * @param key - `${plugin}:${tab id}`.
   * @param session - The session whose pane hides.
   */
  hide(key: string, session: SessionRef): void
  /**
   * Where a key stands. "closed" while the session's location is unknown and before the app interface mounts.
   * Reactive.
   *
   * @param key - `${plugin}:${tab id}`.
   * @param session - Any session.
   */
  state(key: string, session: SessionRef): PanelState
  /**
   * This plugin's tab ids stored in the session's side strip, mounted or not. Empty while the session's location
   * is unknown, as `state` is then "closed", and before the app interface mounts. Reactive.
   *
   * @param session - Any session.
   */
  stored(session: SessionRef): readonly string[]
  /** The side region. */
  readonly side: {
    /**
     * The side region is open; false before the app interface mounts. Reactive.
     *
     * @param session - Any session.
     */
    opened(session: SessionRef): boolean
    /**
     * Opens or closes the side region.
     *
     * @param session - Any session.
     */
    toggle(session: SessionRef): void
    /**
     * The + menu's items: every plugin's `session.panel` `MenuItem`, in `order`. Use it to list them on a page of
     * your own, such as a new tab page. Empty before the app interface mounts. Reactive.
     *
     * @example
     * ```ts
     * const launchers = () => ctx.layout.side.menu().filter((item) => !item.primary && !item.opened)
     * ```
     */
    menu(): readonly SessionPanelMenuItem[]
    /**
     * The side region width the user dragged to, or `resize` stored, while one of your panel's tabs shows; undefined
     * when none is stored, as before the app interface mounts. Reactive.
     *
     * @param panel - Your `Panel`'s id.
     */
    width(panel: string): number | undefined
    /**
     * Stores the side region width for your panel, as a drag on one of its tabs does; it applies while the side pane
     * shows one of the panel's tabs, and the user's next drag replaces it. Waits until the app interface mounts.
     *
     * @param panel - Your `Panel`'s id.
     * @param width - CSS pixels. The host keeps the conversation at its minimum width and the region at its own.
     *
     * @example
     * ```ts
     * ctx.layout.side.resize("quota", 360)
     * ```
     */
    resize(panel: string, width: number): void
  }
  /**
   * The inner sidebar preference every side panel shares, which `usePanel().sidebar` also reads inside a panel render.
   * One value for the app, for code outside a render such as a tab's fields. Reactive.
   */
  readonly sidebar: {
    /** The inner sidebar is open; true until a session screen shows the preference. Reactive. */
    opened(): boolean
  }
  /** Scroll offsets the host stores per session and key. */
  readonly scroll: {
    /**
     * The stored offset; undefined when none is stored, the location is unknown, or the app interface is not mounted.
     *
     * @param session - Any session.
     * @param key - Your own key, e.g. a panel key.
     */
    get(
      session: SessionRef,
      key: string,
    ):
      | {
          /** Horizontal offset in CSS pixels. */
          readonly x: number
          /** Vertical offset in CSS pixels. */
          readonly y: number
        }
      | undefined
    /**
     * Stores an offset. Waits while the session's location is unknown.
     *
     * @param session - Any session.
     * @param key - Your own key, e.g. a panel key.
     * @param value - The offset.
     */
    set(
      session: SessionRef,
      key: string,
      value: {
        /** Horizontal offset in CSS pixels. */
        readonly x: number
        /** Vertical offset in CSS pixels. */
        readonly y: number
      },
    ): void
  }
  /**
   * Opens Settings.
   *
   * @param page - A `SettingsPage` id you contributed, or a host page tab; defaults to `general`.
   */
  settings(page?: string): void
  /**
   * Opens a project on a server: a directory picker titled `title`, then a new draft. Waits until the server is listed.
   *
   * @param server - The server's `ServerRef.id`.
   * @param title - The picker's title.
   */
  project(server: string, title: string): void
  /**
   * Opens a new draft session in a directory on a server with its prompt filled in, for the user to review and send.
   * The draft opens in its own tab, as a new session from Home does. Does nothing when the app does not list the
   * server.
   *
   * @param input - Where the draft runs and what it asks.
   *
   * @example
   * ```ts
   * ctx.layout.draft({ server: session.server.id, directory, prompt: ctx.t("setup.prompt") })
   * ```
   */
  draft(input: {
    /** The server's `ServerRef.id`. */
    readonly server: string
    /** The directory the new session runs in. */
    readonly directory: string
    /** The prompt the draft starts with. */
    readonly prompt: string
  }): void
}

/**
 * Where `Storage.store` keeps a value.
 * - `"global"`: one value for the app. The default.
 * - `{ server, directory? }`: one value per server, or per workspace directory on it. Opens once the app interface
 *   mounts; until then `value` is undefined and `update` waits.
 * - `{ session }`: one value per session. Also waits for the session's location, and opens again in a new directory;
 *   a declared `Store.session` does the same for every session.
 */
export type StorageScope =
  | "global"
  | {
      /** The server's `ServerRef.id`. */
      readonly server: string
      /** A workspace directory on that server; omit it for one value per server. */
      readonly directory?: string
    }
  | {
      /** The session. */
      readonly session: SessionRef
    }

/** What `Storage.store` opens. */
export interface StoreOptions<S extends Schema.ConstraintCodec<object, unknown>> {
  /** Decodes the stored JSON, as `StoreDeclaration.schema` does. */
  readonly schema: S
  /** The value before anything is stored, and after `remove`. */
  readonly initial: S["Type"]
  /** Where the value lives. Defaults to `"global"`. */
  readonly scope?: StorageScope
  /**
   * Imports an older key of the same storage once (the raw stored key, e.g. `"plugin.acme.recent"`), or the first of
   * several that holds a value. See `StoreFrom`.
   */
  readonly from?: StoreFrom | readonly StoreFrom[]
}

/**
 * Window storage, in the plugin's namespace (`plugin.<id>.<key>`). Synced across windows. On desktop it loads
 * over IPC, so a value is undefined until it loads; on the web it is synchronous.
 */
export interface Storage {
  /**
   * Opens a durable, schema-decoded store. For keys only known at runtime, such as one per server and directory;
   * declare `stores` in the definition for keys known up front. Derive nothing from it, such as a request, before
   * `value` is defined.
   *
   * @param key - The store's key in your namespace.
   * @param options - Its schema, initial value, scope and older homes.
   */
  store<S extends Schema.ConstraintCodec<object, unknown>>(key: string, options: StoreOptions<S>): Persisted<S["Type"]>
  /**
   * Window-local state that survives plugin reloads, but not a window reload. The first open of a key creates it;
   * later opens return the same store and ignore `initial`.
   *
   * @param key - The store's key in your namespace.
   * @param options - The store's options.
   * @returns The store and its setter, which edits a draft.
   */
  memory<T extends object>(
    key: string,
    options: {
      /** The value the first open creates. */
      readonly initial: T
    },
  ): readonly [Store<T>, (mutation: (draft: T) => void) => void]
  /**
   * Deletes the value, so opening the key again reads its `initial`. Pass the store's `scope` and `from`: an older key
   * `from` names is deleted too, so it is never imported again. A server or session store's removal waits, in call
   * order, until the app interface mounts and the session's location is known.
   *
   * @param key - The store's key in your namespace.
   * @param options - The store's scope and older homes.
   */
  remove(
    key: string,
    options?: {
      /** The store's scope. Defaults to `"global"`. */
      readonly scope?: StorageScope
      /** The store's `from`. */
      readonly from?: StoreFrom | readonly StoreFrom[]
    },
  ): void
}

/** System services that work on every platform. */
export interface System {
  /**
   * Copies text to the clipboard.
   *
   * @param text - The text to copy.
   */
  copy(text: string): Promise<void>
  /**
   * Saves a file: a save dialog on desktop, a download on the web.
   *
   * @param file - The suggested name and the content.
   * @returns False when the user cancelled the desktop dialog; always true on the web.
   */
  save(file: {
    /** The suggested file name. */
    readonly name: string
    /** The file's content. */
    readonly content: string
  }): Promise<boolean>
  /**
   * Opens a URL in the system browser; desktop opens file:// URLs with the default app. For links inside the app,
   * use `Links.open`.
   *
   * @param url - The URL to open.
   */
  openExternal(url: string): void
}

/** Desktop-only abilities; `ctx.desktop` is undefined on the web. */
export interface Desktop {
  /** The operating system. */
  readonly os: OS
  /** The window's zoom factor; 1 is 100%. */
  zoom(): number
  /**
   * Opens a path with an app, or with the default app.
   *
   * @param path - An absolute path.
   * @param app - The app's name or path; omit it for the default app.
   */
  launch(path: string, app?: string): Promise<void>
  /**
   * Shows a path in the system file manager.
   *
   * @param path - An absolute path.
   * @returns False when it could not.
   */
  reveal(path: string): Promise<boolean>
  /**
   * Whether an app is installed.
   *
   * @param app - The app's name.
   */
  installed(app: string): Promise<boolean>
  /**
   * Asks the user for files or folders with the system's open dialog. Desktop only: a browser never tells the page
   * where a picked file is.
   *
   * @param options - What to pick.
   * @returns The absolute paths the user picked, in the order the dialog reports them; empty when the user cancelled.
   *   Rejects when the dialog cannot open.
   *
   * @example
   * ```ts
   * const [folder] = (await ctx.desktop?.pick({ directory: true, title: ctx.t("pick.folder") })) ?? []
   * ```
   */
  pick(options?: PickOptions): Promise<readonly string[]>
  /** Cross-platform native screen and window capture for real-time sharing and previews. */
  readonly capture?: DesktopCapture
  /** Transparent always-on-top click-through desktop overlay windows for annotations and floating HUDs. */
  readonly overlay?: DesktopOverlay
  /** Host media capabilities and isolated secure-origin (`http://127.0.0.1`) child WebView surfaces. */
  readonly media?: DesktopMedia
  /** Generic RFC 8252 loopback OAuth 2.0 + PKCE callback helper for browser-delegated sign-in flows. */
  readonly auth?: DesktopAuth
  /** Sandboxed local recording bundle writer for streaming media chunks, snapshots, and manifests. */
  readonly recording?: DesktopRecording
  /** Native OS Keychain / Credential Manager / Secret Service storage isolated to this plugin. */
  readonly secrets?: DesktopSecrets
  /** Cross-platform OS Dock / Taskbar unread badge controller aggregated across plugins. */
  readonly badge?: DesktopBadge
  /** Scoped in-app network proxy core & per-plugin HTTP/WS/TURN relay controller. */
  readonly netProxy?: DesktopNetProxy
  /** Native video/audio probing, Range streaming, silence detection, and ffmpeg export engine. */
  readonly video?: DesktopVideo
}

/** Whether a capture source represents a physical display or an application window. */
export type DesktopCaptureSourceKind = "screen" | "window"

/** A display or window source returned by `DesktopCapture.listSources`. */
export interface DesktopCaptureSource {
  /** Stable capture identifier (`screen:<id>` or `window:<id>`). */
  readonly id: string
  /** Source kind (`"screen"` or `"window"`). */
  readonly kind: DesktopCaptureSourceKind
  /** Display name or window title. */
  readonly name: string
  /** Owning application name when `kind` is `"window"`. */
  readonly appName?: string
  /** OS display identifier when `kind` is `"screen"`. */
  readonly displayId?: string
  /** Zero-based display index when `kind` is `"screen"`. */
  readonly screenIndex?: number
  /** Left coordinate in display space. */
  readonly x: number
  /** Top coordinate in display space. */
  readonly y: number
  /** Source width. */
  readonly width: number
  /** Source height. */
  readonly height: number
  /** Display scale factor (e.g. `2` on Retina displays). */
  readonly scaleFactor: number
  /** Whether this monitor is the primary display (screens only). */
  readonly isPrimary?: boolean
  /** Optional JPEG data URL preview thumbnail. */
  readonly thumbnailDataUrl?: string
}

/** Options accepted by `DesktopCapture.listSources`. */
export interface DesktopCaptureListOptions {
  /** Source kinds to enumerate. Defaults to both `"screen"` and `"window"`. */
  readonly types?: readonly DesktopCaptureSourceKind[]
  /** Maximum thumbnail width in pixels (`0` disables thumbnails). Defaults to `320`. */
  readonly thumbnailWidth?: number
}

/** Options accepted by `DesktopCapture.startSession` and `DesktopCapture.startStream`. */
export interface DesktopCaptureStreamOptions {
  /** Target source identifier returned by `listSources` (e.g. `"screen:1"` or `"window:42"`). */
  readonly sourceId: string
  /** Target frames per second (clamped to `1..=30`). Defaults to `15`. */
  readonly fps?: number
  /** Maximum output frame width in pixels (clamped to `320..=2560`). Defaults to `1600`. */
  readonly maxWidth?: number
  /** JPEG frame quality (`30..=95`). Defaults to `78`. */
  readonly quality?: number
  /** Whether to draw the OS cursor into captured screen frames. Defaults to `true`. */
  readonly includeCursor?: boolean
}

/** Metadata for a running native screen/window capture stream session. */
export interface DesktopCaptureSession {
  /** Unique native session identifier. */
  readonly sessionId: string
  /** Authenticated loopback WebSocket URL streaming binary JPEG frames. */
  readonly wsUrl: string
  /** Authenticated loopback HTTP long-poll URL streaming binary JPEG frames. */
  readonly frameUrl?: string
  /** Source identifier being captured. */
  readonly sourceId: string
  /** Negotiated output frame width in pixels. */
  readonly width: number
  /** Negotiated output frame height in pixels. */
  readonly height: number
  /** Negotiated capture frame rate. */
  readonly fps: number
}

/** A WebRTC-compatible `MediaStream` backed by a native Rust screen/window capture session. */
export interface DesktopCaptureStream {
  /** Underlying native session metadata. */
  readonly session: DesktopCaptureSession
  /** Live `MediaStream` whose video track can be rendered or published over WebRTC. */
  readonly stream: MediaStream
  /** Stops the video track, closes the loopback socket, and releases OS screen capture. */
  stop(): Promise<void>
}

/** Cross-platform native screen and window enumeration and streaming API. */
export interface DesktopCapture {
  /**
   * Lists available displays and application windows with optional preview thumbnails.
   *
   * @param options - Optional source kind filters and thumbnail width.
   */
  listSources(options?: DesktopCaptureListOptions): Promise<readonly DesktopCaptureSource[]>
  /**
   * Starts a native capture session streaming binary JPEG frames over a loopback WebSocket.
   *
   * @param options - Target source identifier and encoding parameters.
   */
  startSession(options: DesktopCaptureStreamOptions): Promise<DesktopCaptureSession>
  /**
   * Stops a running native capture session and releases system resources.
   *
   * @param sessionId - Session identifier returned by `startSession`.
   */
  stopSession(sessionId: string): Promise<void>
  /**
   * Starts a native capture session and wraps it into a standard WebRTC-compatible `MediaStream`.
   * Stopping the returned stream's video track automatically stops the underlying capture session.
   *
   * @param options - Target source identifier and stream parameters.
   */
  startStream(options: DesktopCaptureStreamOptions): Promise<DesktopCaptureStream>
}

/** Logical geometry of a host display returned by `DesktopOverlay.listDisplays`. */
export interface DesktopDisplayInfo {
  /** Stable host display identifier (e.g. `"display:0"`). */
  readonly id: string
  /** Human-readable display name. */
  readonly name: string
  /** Zero-based display index. */
  readonly screenIndex: number
  /** Left coordinate in logical window points. */
  readonly x: number
  /** Top coordinate in logical window points. */
  readonly y: number
  /** Width in logical window points. */
  readonly width: number
  /** Height in logical window points. */
  readonly height: number
  /** Display DPI scale factor. */
  readonly scaleFactor: number
  /** Whether this display is the OS primary monitor. */
  readonly isPrimary: boolean
}

/** Window-local logical rectangle that stays interactive while an overlay is in click-through mode. */
export interface DesktopOverlayRect {
  /** Left offset in CSS logical pixels relative to the overlay viewport. */
  readonly x: number
  /** Top offset in CSS logical pixels relative to the overlay viewport. */
  readonly y: number
  /** Width in CSS logical pixels. */
  readonly width: number
  /** Height in CSS logical pixels. */
  readonly height: number
}

/** Optional target display geometry hint (e.g. from `capture.listSources`) for multi-monitor alignment. */
export interface DesktopOverlayDisplayHint {
  /** Target display X origin (logical or physical). */
  readonly x: number
  /** Target display Y origin (logical or physical). */
  readonly y: number
  /** Target display width (logical or physical). */
  readonly width: number
  /** Target display height (logical or physical). */
  readonly height: number
  /** Optional display DPI scale factor. */
  readonly scaleFactor?: number
  /** Whether the target display is the OS primary monitor. */
  readonly isPrimary?: boolean
}

/** Options for opening a transparent always-on-top desktop overlay window. */
export interface DesktopOverlayOptions {
  /** Self-contained HTML rendered inside the overlay window; `window.piguOverlay` is injected automatically. */
  readonly html: string
  /** Optional target display identifier from `listDisplays`. */
  readonly displayId?: string
  /** Optional zero-based display index fallback when `displayId` is omitted. */
  readonly screenIndex?: number
  /** Optional target display geometry hint for reliable multi-monitor matching. */
  readonly targetBounds?: DesktopOverlayDisplayHint
  /** Whether mouse events pass through to underlying windows initially. Defaults to `true`. */
  readonly ignoreMouse?: boolean
  /** Keeps the overlay above other windows. Defaults to `true`. */
  readonly alwaysOnTop?: boolean
  /** Shows the overlay across all virtual desktops/Spaces on macOS. Defaults to `true`. */
  readonly visibleOnAllWorkspaces?: boolean
  /** Excludes the overlay window from OS screen capture (`NSWindowSharingNone` / `WDA_EXCLUDEFROMCAPTURE`). Defaults to `true`. */
  readonly contentProtected?: boolean
  /** Optional accessibility window title. */
  readonly title?: string
}

/** Live handle to an open transparent desktop overlay window. */
export interface DesktopOverlayHandle {
  /** Unique overlay identifier. */
  readonly id: string
  /** Target display identifier. */
  readonly displayId: string
  /** Target display index. */
  readonly screenIndex: number
  /** Logical X origin of the overlay window. */
  readonly x: number
  /** Logical Y origin of the overlay window. */
  readonly y: number
  /** Logical width of the overlay window. */
  readonly width: number
  /** Logical height of the overlay window. */
  readonly height: number
  /** Display DPI scale factor. */
  readonly scaleFactor: number
  /**
   * Toggles whether pointer events pass through the overlay window to underlying apps.
   *
   * @param ignore - `true` for click-through, `false` to receive pointer input (e.g. drawing).
   */
  setIgnoreMouse(ignore: boolean): Promise<void>
  /**
   * Registers window-local logical rectangles (such as a floating mini-toolbar) that remain
   * clickable while the rest of the overlay passes pointer events through to underlying apps.
   *
   * @param rects - Viewport-relative logical rectangles.
   */
  setInteractiveRects?(rects: readonly DesktopOverlayRect[]): Promise<void>
  /**
   * Moves and resizes the overlay to cover a different display.
   *
   * @param target - Target display identifier, geometry hint, or zero-based screen index.
   */
  setDisplay(target: {
    /** Optional target display identifier from `listDisplays`. */
    readonly displayId?: string
    /** Optional zero-based screen index fallback when `displayId` is omitted. */
    readonly screenIndex?: number
    /** Optional target display geometry hint for reliable multi-monitor matching. */
    readonly targetBounds?: DesktopOverlayDisplayHint
  }): Promise<DesktopDisplayInfo>
  /**
   * Sends a JSON-serializable payload to the overlay window (`window.piguOverlay.onMessage`).
   *
   * @param payload - Arbitrary JSON payload.
   * @returns Whether the overlay's live WebSocket was connected and accepted the message.
   */
  send(payload: unknown): Promise<boolean>
  /**
   * Subscribes to messages sent from the overlay window via `window.piguOverlay.send(...)`.
   *
   * @param listener - Callback invoked for each incoming payload.
   * @returns Unsubscribe function.
   */
  onMessage(listener: (payload: unknown) => void): () => void
  /**
   * Subscribes to the overlay window closing.
   *
   * @param listener - Callback invoked once the overlay window is destroyed.
   * @returns Unsubscribe function.
   */
  onClose(listener: () => void): () => void
  /** Closes the overlay window and releases its bridge resources. */
  close(): Promise<void>
}

/** Transparent always-on-top desktop overlay window manager for plugins. */
export interface DesktopOverlay {
  /** Lists all connected host displays with their logical bounds. */
  listDisplays(): Promise<readonly DesktopDisplayInfo[]>
  /**
   * Opens a frameless transparent overlay window over the selected display.
   *
   * @param options - Overlay HTML, target display, and click-through behavior.
   */
  open(options: DesktopOverlayOptions): Promise<DesktopOverlayHandle>
}

/** Reported host media capabilities on the current OS and WebView engine. */
export interface DesktopMediaCapabilities {
  /** Host operating system. */
  readonly os: OS
  /** Whether the main window directly supports native `navigator.mediaDevices.getUserMedia`. */
  readonly nativeGetUserMedia: boolean
  /** Whether the main window directly supports native `navigator.mediaDevices.getDisplayMedia`. */
  readonly nativeGetDisplayMedia: boolean
  /** Whether Pigu's native OS microphone bridge is active as a `MediaStream` fallback. */
  readonly nativeMicBridge: boolean
  /** Whether `ctx.desktop.capture` supports native OS screen/window capture. */
  readonly nativeScreenCapture: boolean
  /** Whether `ctx.desktop.overlay` supports transparent click-through overlay windows. */
  readonly nativeOverlay: boolean
  /** Whether `ctx.desktop.media.openSurface` can mount secure-origin `http://127.0.0.1` child webviews. */
  readonly secureMediaSurface: boolean
}

/** Logical bounding rectangle for a native child media surface inside the main window. */
export interface DesktopSurfaceBounds {
  /** Left offset in logical window points. */
  readonly x: number
  /** Top offset in logical window points. */
  readonly y: number
  /** Width in logical window points. */
  readonly width: number
  /** Height in logical window points. */
  readonly height: number
}

/** Visibility and geometry update for a secure-origin media surface. */
export interface DesktopSurfaceLayout {
  /** Whether the host container slot is currently visible. */
  readonly visible: boolean
  /** Measured bounds of the slot in logical window coordinates. */
  readonly bounds?: DesktopSurfaceBounds
}

/** Options for opening an isolated secure-origin (`http://127.0.0.1` or `https://`) child WebView surface. */
export interface DesktopMediaSurfaceOptions {
  /** Self-contained HTML served from `http://127.0.0.1` with `window.piguSurface` injected automatically. */
  readonly html?: string
  /** Alternative `https://` or loopback `http://127.0.0.1` URL to load directly. */
  readonly url?: string
  /** Optional initial layout geometry in logical window coordinates. */
  readonly layout?: DesktopSurfaceLayout
  /** Whether to show the surface immediately once laid out. Defaults to `false`. */
  readonly shown?: boolean
}

/** Live handle to an isolated secure-origin child WebView surface. */
export interface DesktopMediaSurfaceHandle {
  /** Unique surface identifier. */
  readonly id: string
  /** Native child WebView embed identifier. */
  readonly embedId: string
  /** Secure origin the surface runs under (e.g. `"http://127.0.0.1:54321"`). */
  readonly origin: string
  /** Authenticated loopback WebSocket URL when created from `html`. */
  readonly wsUrl?: string
  /**
   * Updates the child WebView's visibility and logical window bounds.
   *
   * @param layout - Updated layout geometry, or `null` to hide.
   */
  setLayout(layout: DesktopSurfaceLayout | null): Promise<void>
  /**
   * Sets whether the surface wants to be shown when laid out.
   *
   * @param shown - Visibility flag.
   */
  setShown(shown: boolean): Promise<void>
  /**
   * Sends a JSON-serializable payload to the surface (`window.piguSurface.onMessage`).
   *
   * @param payload - Arbitrary JSON payload.
   * @returns Whether the surface WebSocket was connected and accepted the message.
   */
  send(payload: unknown): Promise<boolean>
  /**
   * Subscribes to messages sent from the surface via `window.piguSurface.send(...)`.
   *
   * @param listener - Callback invoked for each incoming payload.
   * @returns Unsubscribe function.
   */
  onMessage(listener: (payload: unknown) => void): () => void
  /** Destroys the child WebView surface and cleans up its loopback bridge. */
  close(): Promise<void>
}

/** Descriptor for a native OS audio input (microphone) or output (speaker) device. */
export interface DesktopAudioDevice {
  /** Stable identifier passed back to `getUserMedia` or `startAudioOutput`. */
  readonly id: string
  /** Human-readable device label from the OS audio stack. */
  readonly label: string
  /** True when this device is the current OS default input/output device. */
  readonly isDefault: boolean
}

/** Snapshot of available OS audio input and output devices returned by `DesktopMedia.listAudioDevices`. */
export interface DesktopAudioDeviceList {
  /** Available OS audio input (microphone) devices. */
  readonly inputs: readonly DesktopAudioDevice[]
  /** Available OS audio output (speaker) devices. */
  readonly outputs: readonly DesktopAudioDevice[]
}

/** Descriptor for a native OS video capture (camera) device returned silently without opening any capture stream. */
export interface DesktopVideoDevice {
  /** Stable OS hardware device identifier. */
  readonly id: string
  /** Human-readable device label from the OS hardware registry. */
  readonly label: string
  /** True when this device is the primary/default camera. */
  readonly isDefault: boolean
}

/** Snapshot of available OS video capture (camera) devices returned by `DesktopMedia.listVideoDevices`. */
export interface DesktopVideoDeviceList {
  /** Available camera devices queried read-only without lighting hardware camera LEDs. */
  readonly devices: readonly DesktopVideoDevice[]
}

/** Hardware configuration returned when starting a native speaker output stream. */
export interface DesktopAudioOutputInfo {
  /** Negotiated output sample rate in Hz. */
  readonly sampleRate: number
  /** Number of output audio channels. */
  readonly channels: number
  /** Resolved OS device identifier actually opened for playback. */
  readonly deviceId: string
}

/** Host media capability discovery and secure-origin child WebView surface API. */
export interface DesktopMedia {
  /** Reports which native media, capture, overlay, and secure-surface features are available on this host. */
  capabilities(): Promise<DesktopMediaCapabilities>
  /**
   * Enumerates available OS microphones and speakers directly from the native audio host
   * (works on macOS WKWebView where browser `enumerateDevices` omits output devices).
   */
  listAudioDevices?(): Promise<DesktopAudioDeviceList>
  /**
   * Enumerates available OS cameras read-only from the native platform registry without opening
   * a video stream or lighting the hardware camera LED.
   */
  listVideoDevices?(): Promise<DesktopVideoDeviceList>
  /**
   * Starts a native OS speaker output stream on a specific output device (useful on macOS WKWebView
   * where `HTMLAudioElement.setSinkId` is unavailable).
   *
   * @param options - Optional output device selection parameters.
   */
  startAudioOutput?(options?: {
    /** Target OS output device identifier; omits or empty to use the system default speaker. */
    readonly deviceId?: string
  }): Promise<DesktopAudioOutputInfo>
  /**
   * Appends a base64-encoded mono little-endian PCM16 chunk to the active native speaker output stream.
   *
   * @param pcm16Base64 - Base64-encoded mono signed 16-bit little-endian PCM audio payload.
   */
  pushAudioOutput?(pcm16Base64: string): Promise<void>
  /** Stops the active native speaker output stream cleanly. */
  stopAudioOutput?(): Promise<void>
  /**
   * Opens an isolated secure-origin child WebView surface (with full `getUserMedia` camera & hardware AEC on macOS).
   *
   * @param options - Surface HTML or URL and optional initial layout.
   */
  openSurface(options: DesktopMediaSurfaceOptions): Promise<DesktopMediaSurfaceHandle>
}

/** Options for `DesktopAuth.startOAuthLoopback`. */
export interface DesktopOAuthLoopbackOptions {
  /** Milliseconds before the pending loopback callback expires. Defaults to 180000 (3 minutes). */
  readonly timeoutMs?: number
}

/** Callback payload delivered when the system browser redirects to the loopback OAuth endpoint. */
export interface DesktopOAuthCallbackResult {
  /** Single-use authorization code returned by the identity provider, if approved. */
  readonly code?: string
  /** OAuth `state` parameter echoed by the identity provider. */
  readonly state: string
  /** OAuth error code when authorization was denied, cancelled, or timed out. */
  readonly error?: string
  /** Optional human-readable description accompanying `error`. */
  readonly errorDescription?: string
  /** True when the loopback flow expired before any browser redirect arrived. */
  readonly timedOut?: boolean
}

/** Active single-use RFC 8252 loopback OAuth 2.0 + PKCE session created by `DesktopAuth.startOAuthLoopback`. */
export interface DesktopOAuthLoopbackFlow {
  /** Unique flow identifier matching `state`. */
  readonly flowId: string
  /** Local loopback redirect URI (`http://127.0.0.1:<port>/oauth/callback`) to pass as `redirect_uri`. */
  readonly redirectUri: string
  /** High-entropy random `state` token bound to this loopback listener. */
  readonly state: string
  /** High-entropy PKCE `code_verifier` to send during token exchange. */
  readonly codeVerifier: string
  /** Base64url-encoded SHA-256 PKCE `code_challenge` to send on the authorization URL. */
  readonly codeChallenge: string
  /** PKCE challenge method; always `"S256"`. */
  readonly codeChallengeMethod: "S256"
  /** Resolves once the browser redirects to `redirectUri` or the flow times out / is cancelled. */
  waitForCallback(): Promise<DesktopOAuthCallbackResult>
  /** Cancels the pending loopback listener and frees its slot immediately. */
  cancel(): Promise<void>
}

/** Generic RFC 8252 loopback OAuth 2.0 + PKCE helper exposed on `Desktop.auth`. */
export interface DesktopAuth {
  /**
   * Starts a single-use `http://127.0.0.1:<port>/oauth/callback` listener and generates CSPRNG `state` and PKCE
   * (`S256`) parameters in the native desktop host.
   *
   * @param options - Optional timeout settings.
   */
  startOAuthLoopback(options?: DesktopOAuthLoopbackOptions): Promise<DesktopOAuthLoopbackFlow>
}

/** Options for `DesktopRecording.startSession`. */
export interface DesktopRecordingStartOptions {
  /** Storage root directory (relative to home such as `"PiguMeet/Recordings"`, `~/...`, or validated absolute path). */
  readonly rootDir?: string
  /** Base folder name for this bundle; numeric suffixes are added automatically on collision. */
  readonly folderName: string
  /** Optional safe single-segment subdirectories to create inside the bundle (e.g. `["snapshots", "audio_segments"]`). */
  readonly subdirs?: readonly string[]
  /** Optional initial UTF-8 text files (such as a draft `"manifest.json"`) to write immediately. */
  readonly initialFiles?: Readonly<Record<string, string>>
}

/** Result returned by `DesktopRecording.resolveRootDir`. */
export interface DesktopRecordingRootDirInfo {
  /** Resolved absolute storage root directory path on disk. */
  readonly rootDir: string
  /** Whether the resolved directory currently exists on disk. */
  readonly exists: boolean
}

/** Result returned by `DesktopRecordingSession.finalize`. */
export interface DesktopRecordingFinalized {
  /** Allocated bundle directory name. */
  readonly bundleId: string
  /** Absolute path to the saved bundle directory on disk. */
  readonly bundleDir: string
  /** Byte sizes of top-level files written inside the bundle. */
  readonly fileSizes: Readonly<Record<string, number>>
}

/** Summary entry returned by `DesktopRecording.listBundles`. */
export interface DesktopRecordingBundleInfo {
  /** Bundle directory name. */
  readonly bundleId: string
  /** Absolute path to the bundle directory. */
  readonly bundleDir: string
  /** Parsed `manifest.json` payload when present, or `null`. */
  readonly manifest: unknown
  /** Sorted list of top-level filenames present inside the bundle directory (e.g. `minutes.md`, `minutes.html`). */
  readonly files?: readonly string[]
}

/** Result returned by `DesktopRecording.readBundleFile`. */
export interface DesktopRecordingFileRead {
  /** Whether the requested file exists inside the bundle. */
  readonly exists: boolean
  /** UTF-8 file contents when present, or `null`. */
  readonly content: string | null
  /** UTF-8 byte length of `content`, or `0` when missing. */
  readonly bytes: number
}

/** Active local recording bundle session created by `DesktopRecording.startSession`. */
export interface DesktopRecordingSession {
  /** Unique host session identifier. */
  readonly sessionId: string
  /** Allocated bundle directory name. */
  readonly bundleId: string
  /** Absolute path to the bundle directory. */
  readonly bundleDir: string
  /** Absolute path to the parent recordings root directory. */
  readonly rootDir: string
  /**
   * Appends a base64-encoded binary chunk (such as `MediaRecorder` output) to a top-level file in the bundle.
   *
   * @param file - Safe single-segment filename (e.g. `"meeting.webm"` or `"audio.webm"`).
   * @param dataBase64 - Base64-encoded chunk bytes (optional data-URL prefix allowed).
   */
  appendChunk(file: string, dataBase64: string): Promise<number>
  /**
   * Writes a single file inside the bundle (up to 2 segments deep, e.g. `"snapshots/snap_0001_0ms.webp"`).
   *
   * @param relativePath - Bundle-relative path.
   * @param content - Base64 binary bytes (`dataBase64`) or UTF-8 string (`text`).
   */
  writeFile(
    relativePath: string,
    content: {
      /** Base64-encoded binary content (optional data-URL prefix allowed). */
      readonly dataBase64?: string
      /** Plain UTF-8 text content. */
      readonly text?: string
    },
  ): Promise<{
    /** Normalized forward-slash relative path inside the bundle. */
    readonly relativePath: string
    /** Total bytes written. */
    readonly bytes: number
  }>
  /**
   * Flushes and closes all open media writers, writes optional final text/JSON files, and marks the bundle complete.
   *
   * @param textFiles - Final bundle-relative UTF-8 files such as `manifest.json`, `timeline.json`, and `speaker_script.md`.
   */
  finalize(textFiles?: Readonly<Record<string, string>>): Promise<DesktopRecordingFinalized>
}

/** Sandboxed local recording bundle API exposed on `Desktop.recording`. */
export interface DesktopRecording {
  /**
   * Allocates a new local recording bundle directory under the user's home folder and opens a streaming session.
   *
   * @param options - Root folder, bundle name, subdirectories, and initial draft files.
   */
  startSession(options: DesktopRecordingStartOptions): Promise<DesktopRecordingSession>
  /**
   * Lists recently saved recording bundles under `rootDir` (newest first).
   *
   * @param options - Optional root directory and maximum item count.
   */
  listBundles(options?: {
    /** Safe relative root directory under the user's home folder. */
    readonly rootDir?: string
    /** Maximum number of bundles to return (1..100). Defaults to 20. */
    readonly limit?: number
  }): Promise<readonly DesktopRecordingBundleInfo[]>
  /**
   * Reads a UTF-8 text file (up to 4 MiB) inside a saved recording bundle (e.g. `minutes.md` or `speaker_script.md`).
   *
   * @param options - Target root directory, bundle ID, and bundle-relative path.
   */
  readBundleFile?(options: {
    /** Safe relative root directory under the user's home folder. */
    readonly rootDir?: string
    /** Target bundle directory name. */
    readonly bundleId: string
    /** Bundle-relative path (1-2 segments deep, e.g. `"minutes.md"`). */
    readonly relativePath: string
  }): Promise<DesktopRecordingFileRead>
  /**
   * Writes or updates a file (UTF-8 text or base64 binary) inside an existing finalized recording bundle.
   *
   * @param options - Target root directory, bundle ID, bundle-relative path, and content.
   */
  writeBundleFile?(options: {
    /** Storage root directory (relative to home, `~/...`, or validated absolute path). */
    readonly rootDir?: string
    /** Target bundle directory name. */
    readonly bundleId: string
    /** Bundle-relative path (1-2 segments deep, e.g. `"minutes.md"` or `"manifest.json"`). */
    readonly relativePath: string
    /** Plain UTF-8 text content. */
    readonly text?: string
    /** Base64-encoded binary content (optional data-URL prefix allowed). */
    readonly dataBase64?: string
  }): Promise<{
    /** Normalized forward-slash relative path inside the bundle. */
    readonly relativePath: string
    /** Total bytes written. */
    readonly bytes: number
  }>
  /**
   * Resolves and validates a configured `rootDir` into its absolute local directory path.
   *
   * @param options - Optional root directory setting; defaults to the host default when omitted.
   */
  resolveRootDir?(options?: {
    /** Storage root directory (relative to home, `~/...`, or validated absolute path). */
    readonly rootDir?: string
  }): Promise<DesktopRecordingRootDirInfo>
  /**
   * Opens a file inside a saved recording bundle (such as `minutes.html` or `meeting.mp4`) with the OS default app.
   *
   * @param options - Target root directory, bundle ID, and bundle-relative path.
   */
  openBundleFile?(options: {
    /** Safe relative root directory under the user's home folder. */
    readonly rootDir?: string
    /** Target bundle directory name. */
    readonly bundleId: string
    /** Bundle-relative path (1-2 segments deep, e.g. `"minutes.html"`). */
    readonly relativePath: string
  }): Promise<boolean>
  /**
   * Permanently deletes a finalized recording bundle directory inside `rootDir`.
   *
   * @param options - Target root directory and bundle ID.
   */
  deleteBundle?(options: {
    /** Safe relative root directory under the user's home folder. */
    readonly rootDir?: string
    /** Target bundle directory name. */
    readonly bundleId: string
  }): Promise<boolean>
}

/** Native OS secret storage backend active on this desktop host. */
export type DesktopSecretBackend = "keychain" | "dpapi" | "secret-service" | "local-file"

/** Native OS secret storage isolated to the calling plugin via `Desktop.secrets`. */
export interface DesktopSecrets {
  /** Reports which native secret backend is active on this system. */
  backend(): Promise<DesktopSecretBackend>
  /**
   * Reads a secret previously stored under this plugin's isolated namespace.
   *
   * @param key - Safe key identifier (1-128 chars from `[a-zA-Z0-9._:/-]`).
   * @returns The stored UTF-8 string, or `null` when not found.
   */
  get(key: string): Promise<string | null>
  /**
   * Stores or overwrites a secret under this plugin's isolated OS credential namespace.
   *
   * @param key - Safe key identifier (1-128 chars from `[a-zA-Z0-9._:/-]`).
   * @param value - UTF-8 secret value (up to 64 KiB).
   * @returns The OS backend that persisted the secret.
   */
  set(key: string, value: string): Promise<DesktopSecretBackend>
  /**
   * Deletes a stored secret under this plugin's namespace.
   *
   * @param key - Safe key identifier to remove.
   * @returns `true` if a secret existed and was removed; `false` if none was stored.
   */
  delete(key: string): Promise<boolean>
}

/** Cross-platform OS Dock / Taskbar unread badge controller exposed on `Desktop.badge`. */
export interface DesktopBadge {
  /**
   * Sets this plugin's unread count contribution to the OS application badge. Pass `0` or `null` to clear.
   *
   * @param count - Non-negative integer count for this plugin, or `null` to clear.
   * @returns The updated aggregated total across all plugins.
   */
  setCount(count: number | null): Promise<number>
  /** Returns the current aggregated total unread count across all plugins. */
  getCount(): Promise<number>
  /** Clears this plugin's unread badge contribution and returns the remaining global total. */
  clear(): Promise<number>
}

/** Stored Clash subscription or imported YAML profile summary. */
export interface DesktopNetProxyProfile {
  /** Stable unique identifier for this stored profile. */
  readonly id: string
  /** Display name shown in the proxy selector UI. */
  readonly name: string
  /** Source subscription URL, or empty string for manually imported YAML. */
  readonly url: string
  /** Unix timestamp in milliseconds when the profile was last updated. */
  readonly updatedAt: number
  /** Number of proxy nodes parsed from this profile. */
  readonly nodeCount: number
}

/** Clash routing mode: `"rule"` (split rules) or `"global"` (all traffic via proxy). */
export type DesktopNetProxyMode = "rule" | "global"

/** Scoped routing rules selecting which targets use the managed proxy core. */
export interface DesktopNetProxyRouting {
  /** Whether to route OS-level system HTTP/SOCKS traffic through the proxy core. */
  readonly applyToSystem?: boolean
  /** Active Clash routing mode (`"rule"` or `"global"`) for system proxy traffic. */
  readonly proxyMode?: DesktopNetProxyMode
  /** Whether Desktop AI model requests route through the managed proxy core. */
  readonly applyToDesktopAi: boolean
  /** Plugin IDs opted into scoped loopback proxy routing. */
  readonly enabledPlugins: readonly string[]
  /** Whether the managed proxy core starts automatically with the desktop app. */
  readonly autoStart: boolean
  /** Currently selected subscription profile ID, or null if none is active. */
  readonly activeProfileId: string | null
  /** Optional custom path to an external `mihomo` binary, or null to use the managed copy. */
  readonly customBinaryPath: string | null
}

/** Installed desktop plugin available as a proxy routing target. */
export interface DesktopNetProxyPluginTarget {
  /** Unique identifier of the installed plugin. */
  readonly id: string
  /** Human-readable plugin name. */
  readonly name: string
  /** Whether this plugin is currently routed through the proxy core. */
  readonly enabled: boolean
}

/** Live status snapshot of the desktop proxy core, subscriptions, and routing policy. */
export interface DesktopNetProxyStatus {
  /** Whether the managed proxy core binary is present on disk. */
  readonly installed: boolean
  /** Resolved filesystem path to the proxy core executable. */
  readonly binaryPath: string
  /** Detected version string of the proxy core binary, or null if unknown. */
  readonly coreVersion: string | null
  /** Whether the proxy core process is currently running. */
  readonly running: boolean
  /** Whether OS system proxy settings are currently pointed at this core. */
  readonly systemProxyActive?: boolean
  /** Local loopback mixed HTTP/SOCKS port when running, or null when stopped. */
  readonly mixedPort: number | null
  /** Dedicated global-mode loopback port for app and plugin traffic, or null when stopped. */
  readonly appGlobalPort?: number | null
  /** Full loopback proxy URL (`http://127.0.0.1:<port>`) when running, or null when stopped. */
  readonly proxyUrl: string | null
  /** ID of the currently loaded profile, or null if none is active. */
  readonly activeProfileId: string | null
  /** All saved subscription and imported YAML profiles. */
  readonly profiles: readonly DesktopNetProxyProfile[]
  /** Current routing policy across system, Desktop AI, and plugins. */
  readonly routing: DesktopNetProxyRouting
  /** Installed desktop plugins eligible for per-plugin proxy routing. */
  readonly installedPlugins: readonly DesktopNetProxyPluginTarget[]
  /** Most recent proxy core startup or runtime error message, or null when healthy. */
  readonly lastError: string | null
}

/** Scoped loopback endpoints resolved for a plugin when proxy routing is active. */
export interface DesktopNetProxyResolved {
  /** Whether scoped proxy routing is currently active for the caller. */
  readonly active: boolean
  /** Loopback relay origin to use when active, or the original origin when bypassed. */
  readonly origin: string
  /** Optional looped TCP-to-TLS TURN relay URL when requested and active, or null. */
  readonly turnUrl: string | null
  /** Loopback HTTP/SOCKS proxy URL when active, or null. */
  readonly proxyUrl: string | null
}

/** Real-time byte-rate and cumulative traffic sample streamed from the running proxy core. */
export interface DesktopNetProxyTraffic {
  /** Current upload throughput in bytes per second. */
  readonly up: number
  /** Current download throughput in bytes per second. */
  readonly down: number
  /** Cumulative uploaded bytes since the core started. */
  readonly totalUp: number
  /** Cumulative downloaded bytes since the core started. */
  readonly totalDown: number
}

/** Delay probe result for a proxy node. */
export interface DesktopNetProxyDelayResult {
  /** Proxy node name that was probed. */
  readonly name: string
  /** Measured round-trip latency in milliseconds, or null on failure/timeout. */
  readonly delayMs: number | null
  /** Failure reason when the latency probe could not complete. */
  readonly error?: string
}

/** Scoped in-app network proxy host exposed on `Desktop.netProxy`. */
export interface DesktopNetProxy {
  /** Returns current proxy core status, saved profiles, routing rules, and target plugins. */
  getStatus(): Promise<DesktopNetProxyStatus>
  /**
   * Downloads/installs the managed proxy core binary (`mihomo`) or imports a local binary.
   *
   * @param options Optional override download URL or local binary path to copy into managed storage.
   */
  installCore(options?: {
    /** Custom HTTPS URL to download the proxy core archive from. */
    readonly downloadUrl?: string
    /** Existing local filesystem path to a pre-downloaded `mihomo` binary. */
    readonly localBinaryPath?: string
  }): Promise<DesktopNetProxyStatus>
  /**
   * Fetches and persists a Clash YAML subscription URL.
   *
   * @param input Subscription URL and optional profile name or existing ID to update.
   */
  fetchSubscription(input: {
    /** Remote Clash YAML subscription URL. */
    readonly url: string
    /** Optional display name overriding the hostname or Content-Disposition header. */
    readonly name?: string
    /** Optional existing profile ID to refresh in place. */
    readonly id?: string
  }): Promise<{
    /** Newly created or refreshed profile summary. */
    readonly profile: DesktopNetProxyProfile
    /** Updated proxy host status snapshot. */
    readonly status: DesktopNetProxyStatus
  }>
  /**
   * Imports raw Clash YAML text as a local profile.
   *
   * @param input Raw YAML payload and optional profile display name or ID.
   */
  importYaml(input: {
    /** Optional display name for the imported profile. */
    readonly name?: string
    /** Raw Clash YAML configuration text. */
    readonly yaml: string
    /** Optional existing profile ID to overwrite in place. */
    readonly id?: string
  }): Promise<{
    /** Created or updated profile summary. */
    readonly profile: DesktopNetProxyProfile
    /** Updated proxy host status snapshot. */
    readonly status: DesktopNetProxyStatus
  }>
  /**
   * Deletes a saved subscription/profile by ID.
   *
   * @param id Profile ID to remove.
   */
  deleteSubscription(id: string): Promise<DesktopNetProxyStatus>
  /**
   * Starts the managed proxy core on isolated loopback ports (never alters OS TUN/system proxy unless enabled).
   *
   * @param profileId Optional profile ID to activate before starting.
   */
  start(profileId?: string): Promise<DesktopNetProxyStatus>
  /** Stops the managed proxy core and tears down all scoped relays. */
  stop(): Promise<DesktopNetProxyStatus>
  /**
   * Updates which targets (OS system proxy, Desktop AI, and specific plugins) and mode route through the proxy.
   *
   * @param patch Partial routing policy fields to merge into persistent settings.
   */
  setRouting(patch: {
    /** Toggle OS-level system proxy configuration. */
    readonly applyToSystem?: boolean
    /** Switch Clash routing mode between `"rule"` and `"global"`. */
    readonly proxyMode?: DesktopNetProxyMode
    /** Toggle proxy routing for Desktop AI requests. */
    readonly applyToDesktopAi?: boolean
    /** Replace the list of plugin IDs routed through the proxy. */
    readonly enabledPlugins?: readonly string[]
    /** Toggle automatic startup of the proxy core with the app. */
    readonly autoStart?: boolean
  }): Promise<DesktopNetProxyStatus>
  /** Reads proxy groups and node lists from the running core controller. */
  listProxies(): Promise<Record<string, unknown>>
  /**
   * Switches the active node inside a proxy selector group.
   *
   * @param group Proxy selector group name.
   * @param name Target node or sub-group name to select.
   */
  selectProxy(group: string, name: string): Promise<void>
  /**
   * Measures HTTP latency (ms) through a proxy node.
   *
   * @param name Proxy node name to probe.
   * @param options Optional probe URL and timeout override.
   */
  testDelay(
    name: string,
    options?: {
      /** Probe target URL used for latency testing. */
      readonly url?: string
      /** Probe timeout in milliseconds. */
      readonly timeoutMs?: number
    },
  ): Promise<DesktopNetProxyDelayResult>
  /**
   * Resolves scoped loopback HTTP/WS and optional TCP→TLS TURN endpoints for the calling plugin.
   * Returns `{ active: false, origin }` unchanged when the proxy is stopped or this plugin is not opted in.
   *
   * @param options Target upstream origin, optional TURN endpoint, and optional plugin ID override.
   */
  resolve(options: {
    /** Upstream HTTPS or WSS origin to relay through the proxy. */
    readonly origin: string
    /** Optional `host:port` TURN server to expose via a local loopback relay. */
    readonly turnTarget?: string
    /** Optional explicit plugin ID when resolving on behalf of another target. */
    readonly pluginId?: string
  }): Promise<DesktopNetProxyResolved>
  /**
   * Subscribes to live status/routing changes emitted when the proxy starts, stops, or updates targets.
   *
   * @param listener Callback invoked with each updated proxy status snapshot.
   */
  onChange(listener: (status: DesktopNetProxyStatus) => void): () => void
  /**
   * Subscribes to 1-second live upload/download traffic speed samples from the running proxy core.
   *
   * @param listener Callback invoked with each throughput sample.
   */
  onTraffic?(listener: (sample: DesktopNetProxyTraffic) => void): () => void
}

/** Reported native ffmpeg/ffprobe availability and hardware encoder capabilities. */
export interface DesktopVideoCapabilities {
  /** Whether a usable `ffmpeg` binary is available on this machine. */
  readonly available: boolean
  /** Resolved path to `ffmpeg`, or null when unavailable. */
  readonly ffmpegPath: string | null
  /** Resolved path to `ffprobe`, or null when unavailable. */
  readonly ffprobePath: string | null
  /** Detected `ffmpeg` version string, or null when unavailable. */
  readonly version: string | null
  /** Best detected hardware video encoder (e.g. `h264_videotoolbox`, `h264_nvenc`), or null for software encoding. */
  readonly hwEncoder: string | null
  /** Default directory where saved video project files are stored. */
  readonly projectsDir: string
  /** Default directory where rendered exports are written. */
  readonly exportsDir: string
}

/** Probed local video, audio, or image media metadata with an authenticated HTTP Range playback URL. */
export interface DesktopVideoProbeResult {
  /** Stable local media registration ID. */
  readonly mediaId: string
  /** Authenticated loopback HTTP Range URL for streaming playback in WebView. */
  readonly mediaUrl: string
  /** Absolute local filesystem path of the probed media file. */
  readonly path: string
  /** Basename of the probed media file. */
  readonly name: string
  /** Detected top-level media category. */
  readonly kind: "video" | "audio" | "image"
  /** Media duration in seconds (0 for still images). */
  readonly durationSec: number
  /** Pixel width of the primary video or image stream. */
  readonly width: number
  /** Pixel height of the primary video or image stream. */
  readonly height: number
  /** Frames per second of the primary video stream. */
  readonly fps: number
  /** Whether the media file contains a video or image stream. */
  readonly hasVideo: boolean
  /** Whether the media file contains an audio stream. */
  readonly hasAudio: boolean
  /** Primary codec identifier reported by `ffprobe`. */
  readonly codec: string
  /** File size in bytes on disk. */
  readonly sizeBytes: number
}

/** Detected silent pause interval returned by `DesktopVideo.detectSilences`. */
export interface DesktopVideoSilenceInterval {
  /** Silence start timestamp in seconds. */
  readonly startSec: number
  /** Silence end timestamp in seconds. */
  readonly endSec: number
  /** Duration of the silent interval in seconds. */
  readonly durationSec: number
}

/** Video/image clip descriptor passed into `DesktopVideo.export`. */
export interface DesktopVideoExportVideoClip {
  /** Absolute local filesystem path to the video or image source. */
  readonly path: string
  /** Whether the source file is a still image rather than a video stream. */
  readonly isImage: boolean
  /** Placement start time on the output timeline in seconds. */
  readonly startSec: number
  /** Playback duration on the output timeline in seconds. */
  readonly durationSec: number
  /** Source in-point offset in seconds before trimming. */
  readonly trimStartSec: number
  /** Playback speed multiplier (defaults to 1.0). */
  readonly speed?: number
  /** Clip opacity from 0 to 1. */
  readonly opacity?: number
  /** Uniform scale multiplier relative to canvas fit. */
  readonly scale?: number
  /** Horizontal canvas offset in pixels. */
  readonly posX?: number
  /** Vertical canvas offset in pixels. */
  readonly posY?: number
  /** Clockwise rotation angle in degrees. */
  readonly rotation?: number
  /** Color brightness adjustment offset. */
  readonly brightness?: number
  /** Color contrast multiplier. */
  readonly contrast?: number
  /** Color saturation multiplier. */
  readonly saturation?: number
  /** Fade-in duration in seconds. */
  readonly fadeInSec?: number
  /** Fade-out duration in seconds. */
  readonly fadeOutSec?: number
  /** Optional named color grading filter preset. */
  readonly filterPreset?: string
}

/** Audio clip descriptor passed into `DesktopVideo.export`. */
export interface DesktopVideoExportAudioClip {
  /** Absolute local filesystem path to the audio or video source. */
  readonly path: string
  /** Placement start time on the output timeline in seconds. */
  readonly startSec: number
  /** Playback duration on the output timeline in seconds. */
  readonly durationSec: number
  /** Source in-point offset in seconds before trimming. */
  readonly trimStartSec: number
  /** Playback speed multiplier (defaults to 1.0). */
  readonly speed?: number
  /** Linear gain multiplier (1.0 is original volume). */
  readonly volume?: number
  /** Audio fade-in duration in seconds. */
  readonly fadeInSec?: number
  /** Audio fade-out duration in seconds. */
  readonly fadeOutSec?: number
}

/** Pre-rendered transparent PNG overlay (text/subtitles) composited during `DesktopVideo.export`. */
export interface DesktopVideoExportOverlay {
  /** Base64-encoded RGBA PNG image data. */
  readonly pngBase64: string
  /** Start timestamp on the output timeline in seconds. */
  readonly startSec: number
  /** Visible duration on the output timeline in seconds. */
  readonly durationSec: number
  /** Overlay fade-in duration in seconds. */
  readonly fadeInSec?: number
  /** Overlay fade-out duration in seconds. */
  readonly fadeOutSec?: number
}

/** Complete multi-track or lossless export plan passed to `DesktopVideo.export`. */
export interface DesktopVideoExportPlan {
  /** Target output width in pixels. */
  readonly width: number
  /** Target output height in pixels. */
  readonly height: number
  /** Target output frames per second. */
  readonly fps: number
  /** Total timeline duration to render in seconds. */
  readonly durationSec: number
  /** Container/codec export format or lossless stream-copy mode. */
  readonly format: "mp4" | "mov" | "gif" | "mp3" | "wav" | "lossless"
  /** Encoding quality preset balancing file size and speed. */
  readonly quality?: "high" | "medium" | "fast"
  /** Explicit output file path, or omitted to save into the default exports directory. */
  readonly outputPath?: string
  /** Project name used to derive a default output filename. */
  readonly projectName?: string
  /** Ordered video and image clips to composite. */
  readonly videoClips: readonly DesktopVideoExportVideoClip[]
  /** Ordered audio clips to mix. */
  readonly audioClips: readonly DesktopVideoExportAudioClip[]
  /** Timed PNG subtitle or title overlays to burn into the output. */
  readonly overlays: readonly DesktopVideoExportOverlay[]
}

/** Live export progress notification emitted over `DesktopVideo.onExportProgress`. */
export interface DesktopVideoExportProgress {
  /** Identifier of the running export job. */
  readonly jobId: string
  /** Completion percentage from 0 to 100. */
  readonly percent: number
  /** Current encoded output timestamp in seconds. */
  readonly outTimeSec: number
  /** Human-readable `ffmpeg` encoding speed indicator (e.g. `"2.4x"`). */
  readonly speed: string
  /** Current lifecycle status of the export job. */
  readonly status: "running" | "done" | "cancelled" | "error"
  /** Destination filesystem path for the rendered output. */
  readonly outputPath: string
  /** Error message when `status` is `"error"`, or null otherwise. */
  readonly error: string | null
}

/** Saved video editing project summary stored under `~/PiguCut/Projects/`. */
export interface DesktopVideoProjectSummary {
  /** Unique project identifier. */
  readonly id: string
  /** Human-readable project name. */
  readonly name: string
  /** Filesystem path of the persisted project JSON file. */
  readonly path: string
  /** Unix timestamp in milliseconds when the project was last saved. */
  readonly updatedAt: number
  /** Total project timeline duration in seconds. */
  readonly durationSec: number
  /** Canvas width in pixels. */
  readonly width: number
  /** Canvas height in pixels. */
  readonly height: number
}

/** Discovered Pigu Work meeting recording available for one-click import. */
export interface DesktopVideoWorkRecording {
  /** Recording bundle identifier. */
  readonly bundleId: string
  /** Video or audio filename inside the bundle. */
  readonly fileName: string
  /** Absolute filesystem path to the recording media file. */
  readonly path: string
  /** File size in bytes. */
  readonly sizeBytes: number
  /** Unix timestamp in milliseconds when the recording was last modified. */
  readonly updatedAt: number
}

/** Curated local Whisper GGML model entry returned by `DesktopVideo.asrStatus`. */
export interface DesktopVideoAsrModel {
  /** Stable model identifier (e.g. `"small"`, `"medium"`). */
  readonly id: string
  /** Display name of the model. */
  readonly name: string
  /** Expected GGML binary filename on disk. */
  readonly fileName: string
  /** Human-readable approximate download size label. */
  readonly sizeLabel: string
  /** Approximate expected size in bytes for progress display. */
  readonly approxBytes: number
  /** Whether the model file is currently downloaded in `modelsDir`. */
  readonly installed: boolean
  /** Actual size in bytes on disk when installed (0 otherwise). */
  readonly actualBytes: number
  /** Full target filesystem path for this model file. */
  readonly filePath: string
}

/** On-demand speech-to-text configuration and model installation state. */
export interface DesktopVideoAsrStatus {
  /** Whether a local `whisper-cli` binary is available. */
  readonly whisperInstalled: boolean
  /** Resolved path to `whisper-cli`, or null when unavailable. */
  readonly whisperPath: string | null
  /** User-configured custom `whisper-cli` path, or null when auto-detected. */
  readonly customWhisperBin: string | null
  /** Directory where downloaded Whisper GGML models are stored. */
  readonly modelsDir: string
  /** Model IDs currently being downloaded. */
  readonly downloadingModelIds: readonly string[]
  /** Catalog of curated Whisper models and their install state. */
  readonly models: readonly DesktopVideoAsrModel[]
}

/** Live Whisper model download progress notification emitted via `DesktopVideo.onAsrDownload`. */
export interface DesktopVideoAsrDownloadProgress {
  /** Identifier of the model being downloaded. */
  readonly modelId: string
  /** Number of bytes written so far. */
  readonly downloadedBytes: number
  /** Total expected bytes (0 if server omits Content-Length). */
  readonly totalBytes: number
  /** Download completion percentage from 0 to 100. */
  readonly percent: number
  /** Current lifecycle status of the download. */
  readonly status: "running" | "done" | "cancelled" | "error"
  /** Failure message when `status` is `"error"`, or null otherwise. */
  readonly error: string | null
}

/** Single timestamped subtitle cue returned by `DesktopVideo.transcribe`. */
export interface DesktopVideoTranscriptSegment {
  /** Cue start timestamp in seconds. */
  readonly startSec: number
  /** Cue end timestamp in seconds. */
  readonly endSec: number
  /** Transcribed subtitle text. */
  readonly text: string
}

/** Request payload for `DesktopVideo.transcribe`. */
export interface DesktopVideoTranscribeRequest {
  /** Absolute filesystem path to the audio or video file to transcribe. */
  readonly path: string
  /** Execution backend: offline `"local"` whisper-cli or remote OpenAI-compatible `"api"`. */
  readonly mode: "local" | "api"
  /** Local Whisper model ID when `mode` is `"local"`. */
  readonly modelId?: string
  /** Optional ISO-639-1 language hint (e.g. `"zh"`, `"en"`, `"auto"`). */
  readonly language?: string
  /** Custom cloud transcription API base URL when `mode` is `"api"`. */
  readonly apiBaseUrl?: string
  /** Cloud API key when `mode` is `"api"`. */
  readonly apiKey?: string
  /** Cloud transcription model name when `mode` is `"api"`. */
  readonly apiModel?: string
  /** Optional start offset in seconds to transcribe only a trimmed clip range. */
  readonly trimStartSec?: number
  /** Optional clip duration in seconds to limit transcription range. */
  readonly durationSec?: number
}

/** Built-in Edge neural voice descriptor returned by `DesktopVideo.ttsStatus`. */
export interface DesktopVideoTtsVoice {
  /** Neural voice identifier (e.g. `"zh-CN-XiaoxiaoNeural"`). */
  readonly id: string
  /** Human-readable voice display name. */
  readonly name: string
  /** BCP-47 locale tag for this voice. */
  readonly locale: string
  /** Voice gender label. */
  readonly gender: string
  /** Speaking style or tone summary. */
  readonly style: string
}

/** Curated local Sherpa-ONNX TTS model entry returned by `DesktopVideo.ttsStatus`. */
export interface DesktopVideoTtsModel {
  /** Stable local TTS model identifier. */
  readonly id: string
  /** Display name of the model. */
  readonly name: string
  /** Subdirectory name inside `modelsDir` holding the extracted model files. */
  readonly dirName: string
  /** Human-readable approximate download size label. */
  readonly sizeLabel: string
  /** Approximate expected size in bytes. */
  readonly approxBytes: number
  /** Whether the model directory is extracted and ready on disk. */
  readonly installed: boolean
  /** Actual bytes occupied on disk when installed. */
  readonly actualBytes: number
  /** Full filesystem path to the extracted model directory. */
  readonly dirPath: string
}

/** On-demand text-to-speech configuration, voice catalog, and local model status. */
export interface DesktopVideoTtsStatus {
  /** Whether a local `sherpa-onnx-offline-tts` executable is available. */
  readonly localBinInstalled: boolean
  /** Resolved path to the local TTS binary, or null when unavailable. */
  readonly localBinPath: string | null
  /** User-configured custom local TTS binary path, or null when auto-detected. */
  readonly customTtsBin: string | null
  /** Directory where downloaded offline TTS models are stored. */
  readonly modelsDir: string
  /** Model IDs currently being downloaded. */
  readonly downloadingModelIds: readonly string[]
  /** Catalog of curated offline TTS models and their install state. */
  readonly models: readonly DesktopVideoTtsModel[]
  /** Built-in Edge neural voices available without downloading models. */
  readonly edgeVoices: readonly DesktopVideoTtsVoice[]
}

/** Live local TTS model download progress notification emitted via `DesktopVideo.onTtsDownload`. */
export interface DesktopVideoTtsDownloadProgress {
  /** Identifier of the TTS model being downloaded. */
  readonly modelId: string
  /** Number of bytes downloaded so far. */
  readonly downloadedBytes: number
  /** Total expected bytes (0 if unknown). */
  readonly totalBytes: number
  /** Download completion percentage from 0 to 100. */
  readonly percent: number
  /** Current lifecycle status of the download. */
  readonly status: "running" | "done" | "cancelled" | "error"
  /** Failure message when `status` is `"error"`, or null otherwise. */
  readonly error: string | null
}

/** Request payload for `DesktopVideo.synthesizeSpeech`. */
export interface DesktopVideoSynthesizeSpeechRequest {
  /** Plain text or subtitle line to synthesize into speech. */
  readonly text: string
  /** Synthesis backend: `"edge"`, OpenAI-compatible `"api"`, or offline `"local"` Sherpa-ONNX. */
  readonly mode: "edge" | "api" | "local"
  /** Target voice identifier for Edge or API synthesis. */
  readonly voice?: string
  /** Speaking rate multiplier (1.0 is normal speed). */
  readonly rate?: number
  /** Pitch shift in Hertz for supported backends. */
  readonly pitchHz?: number
  /** Local Sherpa-ONNX model ID when `mode` is `"local"`. */
  readonly modelId?: string
  /** Speaker ID index for multi-speaker local TTS models. */
  readonly speakerId?: number
  /** Custom cloud TTS API base URL when `mode` is `"api"`. */
  readonly apiBaseUrl?: string
  /** Cloud API key when `mode` is `"api"`. */
  readonly apiKey?: string
  /** Cloud TTS model name when `mode` is `"api"`. */
  readonly apiModel?: string
  /** Optional project ID used to organize generated audio files. */
  readonly projectId?: string
  /** Optional descriptive label used in the generated audio filename. */
  readonly label?: string
}

/** Native video/audio editing engine exposed on `Desktop.video`. */
export interface DesktopVideo {
  /** Queries local ffmpeg/ffprobe availability, hardware encoder, and storage paths. */
  capabilities(): Promise<DesktopVideoCapabilities>
  /**
   * Probes a local media file with ffprobe and registers an HTTP Range playback URL.
   *
   * @param path Absolute local filesystem path to the media file.
   */
  probe(path: string): Promise<DesktopVideoProbeResult>
  /**
   * Extracts evenly spaced JPEG thumbnail data URLs for timeline filmstrips.
   *
   * @param path Absolute local filesystem path to the video file.
   * @param options Optional thumbnail count, target height, and clip duration hint.
   */
  thumbnails(
    path: string,
    options?: {
      /** Number of evenly spaced frames to extract. */
      readonly count?: number
      /** Target thumbnail height in pixels. */
      readonly height?: number
      /** Optional pre-probed duration in seconds to avoid re-probing. */
      readonly durationSec?: number
    },
  ): Promise<readonly string[]>
  /**
   * Extracts normalized audio waveform peak bars (`0..1`) from a media file.
   *
   * @param path Absolute local filesystem path to the media file.
   * @param options Optional number of amplitude buckets to compute.
   */
  waveform(
    path: string,
    options?: {
      /** Number of evenly spaced waveform peak bars to return. */
      readonly buckets?: number
    },
  ): Promise<readonly number[]>
  /**
   * Detects silent pause intervals for one-click silence removal.
   *
   * @param path Absolute local filesystem path to the media file.
   * @param options Optional silence threshold in dB and minimum pause duration.
   */
  detectSilences(
    path: string,
    options?: {
      /** Audio level threshold in decibels below which audio counts as silence. */
      readonly noiseDb?: number
      /** Minimum continuous duration in seconds to report as a silent interval. */
      readonly minDurationSec?: number
    },
  ): Promise<readonly DesktopVideoSilenceInterval[]>
  /**
   * Starts an asynchronous hardware-accelerated or lossless ffmpeg export job.
   *
   * @param plan Complete multi-track timeline and output format specification.
   */
  export(plan: DesktopVideoExportPlan): Promise<{
    /** Unique identifier for tracking or cancelling this export job. */
    readonly jobId: string
    /** Resolved destination path where the rendered file will be written. */
    readonly outputPath: string
    /** Hardware encoder selected for this job, or null when using software encoding. */
    readonly hwEncoder: string | null
  }>
  /**
   * Cancels an active export job and removes partial output.
   *
   * @param jobId Identifier returned by `DesktopVideo.export`.
   */
  cancelExport(jobId: string): Promise<boolean>
  /**
   * Opens a native Save File dialog for choosing an export destination.
   *
   * @param options Optional default filename and extension filter.
   */
  pickSavePath(options?: {
    /** Suggested default filename in the Save dialog. */
    readonly defaultName?: string
    /** Default file extension without a leading dot (e.g. `"mp4"`). */
    readonly extension?: string
  }): Promise<string | null>
  /**
   * Persists a project JSON file under `~/PiguCut/Projects/`.
   *
   * @param id Stable project identifier.
   * @param data Serializable project payload to write.
   */
  saveProject(
    id: string,
    data: unknown,
  ): Promise<{
    /** Saved project identifier. */
    readonly id: string
    /** Filesystem path where the project JSON was written. */
    readonly path: string
    /** Unix timestamp in milliseconds when the save completed. */
    readonly savedAt: number
  }>
  /**
   * Loads a saved project JSON file by ID.
   *
   * @param id Stable project identifier to load.
   */
  loadProject(id: string): Promise<{
    /** Loaded project identifier. */
    readonly id: string
    /** Filesystem path of the loaded project file. */
    readonly path: string
    /** Parsed JSON project payload. */
    readonly data: unknown
  }>
  /** Lists saved projects sorted newest-first. */
  listProjects(): Promise<readonly DesktopVideoProjectSummary[]>
  /**
   * Deletes a saved project by ID.
   *
   * @param id Stable project identifier to delete.
   */
  deleteProject(id: string): Promise<boolean>
  /** Lists Pigu Work meeting recordings available for one-click import. */
  listWorkRecordings(): Promise<readonly DesktopVideoWorkRecording[]>
  /**
   * Subscribes to live export progress updates.
   *
   * @param listener Callback invoked as export frames complete or status changes.
   */
  onExportProgress(listener: (event: DesktopVideoExportProgress) => void): () => void
  /** Queries local whisper-cli availability, configurable model directory, and installed GGML models. */
  asrStatus?(): Promise<DesktopVideoAsrStatus>
  /**
   * Updates persistent ASR model directory (`modelsDir`) or custom `whisper-cli` binary path.
   *
   * @param patch Partial ASR configuration fields to persist.
   */
  setAsrConfig?(patch: {
    /** Custom directory path for storing downloaded Whisper GGML models. */
    readonly modelsDir?: string
    /** Custom path to a `whisper-cli` binary. */
    readonly customWhisperBin?: string
  }): Promise<DesktopVideoAsrStatus>
  /**
   * Starts an on-demand download of a Whisper GGML model into the configured `modelsDir`.
   *
   * @param modelId Curated Whisper model identifier from `asrStatus()`.
   */
  downloadAsrModel?(modelId: string): Promise<{
    /** Whether a new download was started (false if already installed or running). */
    readonly started: boolean
    /** Target Whisper model identifier. */
    readonly modelId: string
    /** Destination directory where the model is being saved. */
    readonly modelsDir: string
  }>
  /**
   * Cancels an active Whisper model download and cleans up partial files.
   *
   * @param modelId Identifier of the model download to cancel.
   */
  cancelAsrDownload?(modelId: string): Promise<boolean>
  /**
   * Deletes a downloaded Whisper model from `modelsDir` to free disk space.
   *
   * @param modelId Identifier of the installed model to remove.
   */
  deleteAsrModel?(modelId: string): Promise<DesktopVideoAsrStatus>
  /**
   * Transcribes speech from a media file into timestamped subtitle segments via local whisper-cli or Cloud API.
   *
   * @param req Transcription source path, backend mode, and optional language/trim settings.
   */
  transcribe?(req: DesktopVideoTranscribeRequest): Promise<readonly DesktopVideoTranscriptSegment[]>
  /**
   * Subscribes to live Whisper model download progress notifications.
   *
   * @param listener Callback invoked with each download progress update.
   */
  onAsrDownload?(listener: (event: DesktopVideoAsrDownloadProgress) => void): () => void
  /** Queries TTS voice catalog, configurable local model directory, and installed offline TTS models. */
  ttsStatus?(): Promise<DesktopVideoTtsStatus>
  /**
   * Updates persistent local TTS model directory (`modelsDir`) or custom `sherpa-onnx-offline-tts` path.
   *
   * @param patch Partial TTS configuration fields to persist.
   */
  setTtsConfig?(patch: {
    /** Custom directory path for storing downloaded offline TTS models. */
    readonly modelsDir?: string
    /** Custom path to a `sherpa-onnx-offline-tts` executable. */
    readonly customTtsBin?: string
  }): Promise<DesktopVideoTtsStatus>
  /**
   * Starts an on-demand download & extraction of a local offline TTS model into `modelsDir`.
   *
   * @param modelId Curated local TTS model identifier from `ttsStatus()`.
   */
  downloadTtsModel?(modelId: string): Promise<{
    /** Whether a new download was started (false if already installed or running). */
    readonly started: boolean
    /** Target TTS model identifier. */
    readonly modelId: string
    /** Destination directory where the model will be extracted. */
    readonly modelsDir: string
  }>
  /**
   * Cancels an active local TTS model download.
   *
   * @param modelId Identifier of the model download to cancel.
   */
  cancelTtsDownload?(modelId: string): Promise<boolean>
  /**
   * Deletes an installed local TTS model directory from `modelsDir` to reclaim disk space.
   *
   * @param modelId Identifier of the installed TTS model to remove.
   */
  deleteTtsModel?(modelId: string): Promise<DesktopVideoTtsStatus>
  /**
   * Synthesizes speech from text via Edge Neural TTS, Cloud API, or local Sherpa-ONNX and returns a ready-to-play probed media asset.
   *
   * @param req Speech text, backend mode, voice/model selection, and output options.
   */
  synthesizeSpeech?(req: DesktopVideoSynthesizeSpeechRequest): Promise<DesktopVideoProbeResult>
  /**
   * Subscribes to live local TTS model download progress updates.
   *
   * @param listener Callback invoked with each TTS download progress update.
   */
  onTtsDownload?(listener: (event: DesktopVideoTtsDownloadProgress) => void): () => void
}

/** What `Desktop.pick` asks for. */
export interface PickOptions {
  /** Picks folders instead of files. Defaults to false. */
  readonly directory?: boolean
  /** Lets the user pick more than one. Defaults to false. */
  readonly multiple?: boolean
  /** The dialog's title; the system's default title when omitted. Not every system shows it. */
  readonly title?: string
  /** File extensions to offer, without the dot (e.g. `["json"]`); every file when omitted. Ignored for folders. */
  readonly extensions?: readonly string[]
}

/** The interface language and its writing direction. */
export interface Locale {
  /** BCP 47 locale of the interface language, for Intl formatting. Reactive. */
  locale(): string
  /**
   * The writing direction. Reactive.
   * - `ltr`: left to right.
   * - `rtl`: right to left.
   */
  direction(): "ltr" | "rtl"
}

/** The user's appearance settings. */
export interface Appearance {
  /**
   * The CSS font family the user chose; the default mono font before the app interface mounts. Reactive.
   *
   * @param kind - `mono`, the terminal font.
   */
  font(kind: "mono"): string
  /**
   * The color scheme the interface shows: the user's choice in Settings › Appearance, with "System" resolved to the
   * system's current scheme. Before the app interface mounts, the system's scheme. Reactive.
   * - `light`: dark text on light backgrounds.
   * - `dark`: light text on dark backgrounds.
   *
   * @example
   * ```ts
   * const background = () => (ctx.appearance.mode() === "dark" ? "#000" : "#fff")
   * ```
   */
  mode(): "light" | "dark"
}

/** The app's route. */
export interface Router {
  /** A route transition is in progress. Reactive. */
  routing(): boolean
  /** The current route path with its query string; "" before the app interface mounts. Reactive. */
  path(): string
}

/** The effective keybinds of published commands. */
export interface Keybinds {
  /**
   * Display parts of a published command's effective keybind, e.g. ["Ctrl", "K"]. Empty when unbound. Reactive.
   *
   * @param command - A published command id, `${plugin}.${id}`.
   */
  keybind(command: string): readonly string[]
  /**
   * Display parts of a chord the app does not own, e.g. "mod+shift+c" that a page handles itself.
   *
   * @param bind - A chord in keybind syntax.
   */
  keys(bind: string): readonly string[]
  /**
   * The event matches a published command's effective keybind.
   *
   * @param command - A published command id.
   * @param event - The keyboard event.
   */
  matches(command: string, event: KeyboardEvent): boolean
}

/** The servers the app lists. */
export interface Servers {
  /** Ids of the servers the app lists (`ServerRef.id`). Reactive. */
  list(): readonly string[]
  /**
   * A listed server's ref, already authenticated for this window: the desktop's own server included, whose credentials
   * stay in the main process. The same ref for the same id; read its `client` each time you call it. Reactive.
   *
   * @param id - The server's id, as `list()` returns it.
   * @returns Undefined while the app does not list the server, before the app interface mounts, and while a server
   * that rejects the app's credentials has not connected in this window yet.
   *
   * @example
   * ```ts
   * const builtin = () => ctx.servers.list().map((id) => ctx.servers.get(id)).find((server) => server?.builtin)
   * const info = () => builtin()?.client.server.info()
   * ```
   */
  get(id: string): ServerRef | undefined
}

/** Workspace lifecycle events. */
export interface Workspaces {
  /**
   * Listens to an event. The listener is removed with the current owner, else with the plugin.
   *
   * @param event - `remove`: the user removed a workspace directory from a server.
   * @param handler - Receives the server's id and the directory.
   * @returns Removes the listener.
   */
  on(
    event: "remove",
    handler: (value: {
      /** The server's `ServerRef.id`. */
      readonly server: string
      /** The removed directory. */
      readonly directory: string
    }) => void,
  ): Cleanup
}

/** Routes local links to the plugins that handle them. */
export interface Links {
  /**
   * Routes a local link to the LinkHandler with the highest priority that matches it.
   *
   * @param link - The link to open.
   * @returns False when no handler matches.
   */
  open(link: Link): boolean
  /**
   * Whether a link's target exists, so text that names it can be styled as a link. Asks the LinkHandler `open` would
   * use. Untracked: calling it inside an effect does not subscribe that effect.
   *
   * @param link - The candidate link.
   * @returns False when no handler matches, the handler has no `exists`, or the target does not exist.
   */
  exists(link: Link): boolean | Promise<boolean>
}

/** One dialog `Dialogs.open` opened. */
export interface DialogHandle {
  /**
   * Closes this dialog, wherever it is in the stack; another dialog stays open. A dialog that still waits for the app
   * interface never shows. Does nothing once the dialog closed, including when it never opened because its plugin
   * went away first.
   */
  close(): void
}

/**
 * Dialogs. The render runs with this plugin's context. A dialog closes when the owner that opened it ends (the
 * component or `createKeyed` run), else when the plugin goes away.
 */
export interface Dialogs {
  /**
   * Opens a dialog above the open ones. Opening is deferred to a transition, so a dialog opened while its owner ends
   * never shows. Before the app interface mounts, as during setup, the dialog waits and shows after the interface's
   * first render, behind the writes made before it: never behind the startup screen, and never before the restored
   * route takes focus. A render that throws closes the dialog and records the error.
   *
   * @param render - Renders the dialog's content; receives the dialog's handle, so the content can close itself.
   * @param options - How the dialog opens.
   * @returns The dialog's handle.
   *
   * @example
   * ```ts
   * const dialog = ctx.dialogs.open((dialog) => <Confirm onDone={dialog.close} />)
   * ```
   */
  open(
    render: (dialog: DialogHandle) => JSX.Element,
    options?: {
      /** Closes every open dialog first, the host's and other plugins' too. Defaults to false. */
      readonly replace?: boolean
    },
  ): DialogHandle
  /** Some dialog is open. Reactive. */
  active(): boolean
  /**
   * Asks the user to confirm an action, in the app's own confirmation dialog. Opens as `open` does, with the same
   * lifetime: it waits for the app interface, and closes with the owner that asked, else with the plugin.
   *
   * @param options - The question and its buttons.
   * @returns True only when the user chose the confirm button. False when they chose cancel, pressed Escape or clicked
   *   outside, when another dialog replaced it, and when it closed or never opened because its owner or plugin went
   *   away.
   *
   * @example
   * ```ts
   * if (await ctx.dialogs.confirm({ title: ctx.t("end.title"), confirm: ctx.t("end"), danger: true })) end()
   * ```
   */
  confirm(options: ConfirmOptions): Promise<boolean>
  /**
   * Tells the user something they must acknowledge, in a dialog with one button. Opens and closes as `confirm` does.
   *
   * @param options - What the dialog says.
   * @returns Resolves once the dialog closes, however it closes.
   *
   * @example
   * ```ts
   * await ctx.dialogs.alert({ title: ctx.t("export.done"), description: path })
   * ```
   */
  alert(options: AlertOptions): Promise<void>
  /**
   * Asks the user for a line of text, in the app's own dialog. Enter submits. Opens and closes as `confirm` does.
   *
   * @param options - The question, the field and its button.
   * @returns The text the user submits, which is never empty: the submit button and Enter do nothing while the field
   *   is empty. Undefined when the user cancels, dismisses the dialog, or it closes with its owner.
   *
   * @example
   * ```ts
   * const invite = await ctx.dialogs.prompt({ title: ctx.t("join.title"), placeholder: "https://…" })
   * ```
   */
  prompt(options: PromptOptions): Promise<string | undefined>
  /**
   * Asks the user to pick one option from a searchable list, in the app's own dialog, as the command palette lists
   * commands. Opens and closes as `confirm` does.
   *
   * @param options - The title, the search field and the options.
   * @returns The picked option's `value`; undefined when the user dismisses the dialog or it closes with its owner.
   *
   * @example
   * ```ts
   * const url = await ctx.dialogs.select({ title: ctx.t("links"), options: links.map((url) => ({ title: url, value: url })) })
   * ```
   */
  select<T>(options: SelectOptions<T>): Promise<T | undefined>
}

/** What `Dialogs.confirm` asks. */
export interface ConfirmOptions {
  /** The question, as the dialog's title. */
  readonly title: string
  /** More detail under the title, such as what the action cannot undo. Omit it for none. */
  readonly description?: string
  /** The confirm button's label. Defaults to the app's "Confirm". */
  readonly confirm?: string
  /** The cancel button's label. Defaults to the app's "Cancel". */
  readonly cancel?: string
  /**
   * Styles the confirm button as destructive, for an action that deletes or ends something, and starts focus on
   * Cancel. Defaults to false.
   */
  readonly danger?: boolean
}

/** What `Dialogs.alert` says. */
export interface AlertOptions {
  /** The headline, as the dialog's title. */
  readonly title: string
  /** More detail under the title. Omit it for none. */
  readonly description?: string
  /** The button's label. Defaults to the app's "OK". */
  readonly ok?: string
}

/** What `Dialogs.prompt` asks. */
export interface PromptOptions {
  /** The question, as the dialog's title. */
  readonly title: string
  /** More detail under the title. Omit it for none. */
  readonly description?: string
  /** The field's placeholder. Omit it for none. */
  readonly placeholder?: string
  /** The field's initial text, selected so typing replaces it. Defaults to "". */
  readonly value?: string
  /**
   * Hides what the user types, for a password or a token. The host neither stores nor logs the value. Defaults to
   * false.
   */
  readonly secret?: boolean
  /** The submit button's label. Defaults to the app's "Submit". */
  readonly submit?: string
}

/** One option of `Dialogs.select`. */
export interface SelectOption<T> {
  /** The option's label; search matches it. */
  readonly title: string
  /** What `select` resolves with when the user picks this option. */
  readonly value: T
  /** A muted second line; search matches it too. Omit it for none. */
  readonly description?: string
  /** The heading the option lists under. Options of one group list together, in the order first seen. */
  readonly group?: string
}

/** What `Dialogs.select` asks. */
export interface SelectOptions<T> {
  /** The dialog's title. */
  readonly title: string
  /** The search field's placeholder. Defaults to the app's "Search". */
  readonly placeholder?: string
  /** The options, in display order. */
  readonly options: readonly SelectOption<T>[]
  /** The value of the option to highlight first, compared with `===`. Defaults to the first option. */
  readonly current?: T
}

/** A button on a toast. */
export interface ToastAction {
  /** The button's label. */
  readonly label: string
  /** Runs when the user clicks it; the toast then closes. A throw is logged to the console and the toast still closes. */
  run(): void
}

/** What `Toasts.show` shows. */
export interface ToastOptions {
  /** The headline. */
  readonly title: string
  /** More detail under the title. Omit it for none. */
  readonly description?: string
  /**
   * The toast's tone. Defaults to `default`.
   * - `default`: neutral information.
   * - `success`: something finished; shows a check icon unless `icon` is set.
   * - `error`: something failed.
   * - `loading`: something is in progress. Pair it with `persistent` and dismiss it when the work ends.
   */
  readonly variant?: "default" | "success" | "error" | "loading"
  /** An icon before the title. Omit it for none, or the variant's own. */
  readonly icon?: IconName
  /** Milliseconds before the toast closes itself. Ignored when `persistent` is true. Defaults to the app's 5 seconds. */
  readonly duration?: number
  /** Stays until the user or `dismiss` closes it, instead of closing after `duration`. Defaults to false. */
  readonly persistent?: boolean
  /** Buttons on the toast, in order. Omit it for none. */
  readonly actions?: readonly ToastAction[]
}

/** One toast `Toasts.show` showed. */
export interface ToastHandle {
  /** Closes the toast. Does nothing once it closed. */
  dismiss(): void
}

/**
 * The app's toasts: short messages in a corner of the window that do not take focus. Every toast of a plugin that is
 * still showing closes when the plugin goes away (disabled, reloaded or removed), so no button outlives the code it
 * runs; a toast does not close with the component or `createKeyed` run that showed it.
 */
export interface Toasts {
  /**
   * Shows a toast at once, also before the app interface mounts: it appears as soon as the window shows its toasts.
   * Showing a toast equal to one still showing (same title, description, variant, duration, persistence and action
   * labels) replaces that one instead of stacking a copy.
   *
   * @param options - What the toast shows.
   * @returns The toast's handle.
   */
  show(options: ToastOptions): ToastHandle
}

/** What `Attention.notify` sends. */
export interface NotifyOptions {
  /** The notification's headline. */
  readonly title: string
  /** The notification's body. Omit it for none. */
  readonly message?: string
  /**
   * Which of the user's notification settings it follows, both the system notification and the sound. Defaults to
   * `default`.
   * - `default`: Settings › Notifications › Agent ("complete or needs attention") and its sound.
   * - `error`: Settings › Notifications › Errors and its sound.
   */
  readonly variant?: "default" | "error"
  /** The session the notification is about: clicking the notification opens and shows it, as `Tabs.open` does. */
  readonly session?: {
    /** The server's `ServerRef.id`. */
    readonly server: string
    /** The session's id on that server. */
    readonly id: string
  }
  /**
   * Optional plugin Workspace route to open when the notification is clicked (used when `session` is omitted).
   * Ideal for chat, meeting, or inbox plugins that want OS notifications to jump straight to a thread or room.
   */
  readonly workspace?: {
    /** Target Workspace route id or plugin id. Defaults to the calling plugin's id. */
    readonly id?: string
    /** Optional subpath inside the workspace (e.g. `"room/123-456-789"` or `"channel/general"`). */
    readonly subpath?: string
  }
  /** Plays the sound the user chose for `variant`, when its sound is on. False never plays one. Defaults to true. */
  readonly sound?: boolean
  /**
   * Shows the notification and plays its sound at most once across the app's windows, each of which runs its own
   * instance of the plugin: the first window to send an id wins, and later sends with that id do nothing. Use an id
   * of the event, such as a run's id. Omit it to always notify.
   */
  readonly id?: string
}

/** What `Attention.notify` did. */
export interface NotifyResult {
  /**
   * The app asked the system to show the notification. False when the user turned it off for `variant`, when one of
   * the app's windows has focus, or when another window already sent `id`. The system may still hide one it was
   * asked to show, for example when the user denied a browser's permission.
   */
  readonly notification: boolean
  /** The sound started. False when `sound` is false, the user turned it off for `variant`, or `id` was sent before. */
  readonly sound: boolean
}

/** Gets the user's attention while they look elsewhere, with the same rules as the app's own notifications. */
export interface Attention {
  /**
   * Sends a system notification while no window of the app has focus, and plays a sound, each only when the user's
   * notification settings for `variant` allow it. Clicking the notification brings the window forward and opens
   * `session`, when given. Before the app interface mounts, it waits for it.
   *
   * @param options - What to send.
   * @returns What it did; never rejects.
   */
  notify(options: NotifyOptions): Promise<NotifyResult>
}

/** The commands the app runs from its command palette, keybinds and slash menu. */
export interface Commands {
  /**
   * Runs a command as choosing it in the command palette does: a published plugin command (`${plugin}.${id}`, any
   * plugin's) or one of the app's own. The app's command ids are not a stable API and may change between releases.
   * A command that is listed but disabled does not run. A command that runs async work is not awaited.
   *
   * @param id - The command's id.
   * @returns False when no enabled command has the id, and before the app interface mounts, when the app has
   *   registered no commands yet.
   */
  run(id: string): boolean
}

/** One tab of the shell's tab strip. */
export interface ShellTab {
  /** The tab's key, `SessionRef.tab` for a session's tab. Stays the same while the tab is open. */
  readonly key: string
  /** The session the tab shows; undefined for a draft. */
  readonly session: SessionRef | undefined
  /** The tab is the one on screen. */
  readonly active: boolean
}

/**
 * The shell's tab strip: the sessions and drafts open as tabs. Nothing throws before the app interface mounts:
 * `list` is empty, and writes wait and apply in call order once it mounts.
 */
export interface Tabs {
  /** The open tabs, in strip order. Reactive. */
  list(): readonly ShellTab[]
  /**
   * Opens a session as a tab at the end of the strip, or keeps its open tab where it is. A tab that shows the session
   * already, such as a subagent opened from its parent's tab, is its tab. Does nothing when the app does not list the
   * server. A session id the server does not know still opens a tab, which shows the app's "session not found" page.
   *
   * @param session - The session's server and id.
   * @param options - Whether to show the tab.
   *
   * @example
   * ```ts
   * ctx.tabs.open({ server: session.server.id, id: session.id }, { focus: true })
   * ```
   */
  open(
    session: {
      /** The server's `ServerRef.id`. */
      readonly server: string
      /** The session's id on that server. */
      readonly id: string
    },
    options?: {
      /**
       * Also shows the tab and the session in it, as clicking the session in the session list does. Defaults to
       * false: the tab opens in the background.
       */
      readonly focus?: boolean
    },
  ): void
  /**
   * Shows an open tab, as a click on it does. Does nothing when no open tab has the key.
   *
   * @param key - The tab's `ShellTab.key`.
   */
  focus(key: string): void
  /**
   * Moves an open tab to a place in the strip. Does nothing when no open tab has the key.
   *
   * @param key - The tab's `ShellTab.key`.
   * @param index - The tab's new place, from 0; clamped to the strip.
   */
  move(key: string, index: number): void
  /**
   * Closes an open tab, as the user does: it lists under recently closed tabs. Does nothing when no open tab has the key.
   *
   * @param key - The tab's `ShellTab.key`.
   */
  close(key: string): void
}

/** Props of `Embeds.View`. */
export interface EmbedProps {
  /** An embed the plugin's main entry created with `Embeds.create`. Undefined renders the box alone. */
  readonly id: string | undefined
  /** The embed should be on screen. The host also hides it while the window is hidden or a dialog is open. */
  readonly visible: boolean
  /** Paints a still of the embed in place of the live view, so DOM content can float above it. */
  readonly frozen?: boolean
  /**
   * What the embed shows, such as its URL. While a panel moves, the host paints a still of the embed in its place; a
   * still taken while this had another value is dropped rather than shown.
   */
  readonly page?: string
  /** Radius of the bottom corners in CSS pixels. */
  readonly radius?: number
  /** CSS color the rounded corners show; defaults to the app backdrop behind the panel. */
  readonly background?: string
  /** Classes of the box. */
  readonly class?: string
  /** Rendered inside the box, under the embed. */
  readonly children?: JSX.Element
}

/** Web pages (Electron WebContentsViews) the plugin's main entry placed in the window layout. */
export interface Embeds {
  /**
   * The box a main-process embed fills. The host measures it (webview zoom included), pushes
   * coalesced layouts, masks the rounded corners, hides the embed while it is invisible or unmounted,
   * and paints a still of it while floating content covers it. Children render inside the box.
   *
   * @param props - The embed and how to show it.
   */
  View(props: EmbedProps): JSX.Element
  /**
   * A JPEG still of a shown embed; undefined while it is hidden, and always on the web.
   *
   * @param id - The embed's id.
   */
  capture(id: string): Promise<Uint8Array | undefined>
}

/** Props of `Ui.Icon`. */
export interface UiIconProps {
  /** The artwork, by its name in the app's icon catalog. */
  readonly name: IconName
  /**
   * The icon's size. Defaults to `normal`.
   * - `small`: 14px.
   * - `normal`: 16px.
   * - `large`: 20px.
   */
  readonly size?: "small" | "normal" | "large"
  /** Classes of the `svg`, for layout and color: the icon draws in `currentColor`. */
  readonly class?: string
}

/** Props of `Ui.Button`. */
export interface UiButtonProps {
  /** The button's text. */
  readonly children: JSX.Element
  /** Runs when the user clicks the button, or presses Enter or Space on it. Not called while it is disabled or busy. */
  readonly onClick?: (event: MouseEvent) => void
  /**
   * How the button looks. Defaults to `neutral`.
   * - `neutral`: a bordered button for most actions.
   * - `contrast`: the main action of a dialog or form.
   * - `ghost`: no border or background until hovered, for toolbars.
   * - `ghost-muted`: like `ghost`, with muted text, for secondary toolbar actions.
   * - `danger`: an action that deletes or discards.
   */
  readonly variant?: "neutral" | "contrast" | "ghost" | "ghost-muted" | "danger"
  /**
   * The button's height. Defaults to `normal`.
   * - `small`: for dense rows.
   * - `normal`: for most places.
   * - `large`: for toolbars that use large icon buttons.
   */
  readonly size?: "small" | "normal" | "large"
  /** An icon before the text. Omit it for none. */
  readonly icon?: IconName
  /** The button cannot be clicked. Defaults to false. */
  readonly disabled?: boolean
  /**
   * The action is running: a loading indicator replaces the icon, and the button cannot be clicked until it is false
   * again. Defaults to false.
   */
  readonly busy?: boolean
  /** `submit` submits the form the button is in. Defaults to `button`. */
  readonly type?: "button" | "submit"
  /** Takes focus when its dialog opens, as the app's own dialogs focus their main button. Defaults to false. */
  readonly autofocus?: boolean
  /** Classes of the button, for layout. The app's styles give it its look. */
  readonly class?: string
}

/** Props of `Ui.IconButton`. */
export interface UiIconButtonProps {
  /** The button's icon. */
  readonly icon: IconName
  /** The button's accessible name, which screen readers announce. Pass translated copy; it is not shown. */
  readonly label: string
  /** Runs when the user clicks the button, or presses Enter or Space on it. Not called while it is disabled or busy. */
  readonly onClick?: (event: MouseEvent) => void
  /**
   * How the button looks. Defaults to `ghost-muted`.
   * - `neutral`: a bordered button.
   * - `ghost`: no border or background until hovered.
   * - `ghost-muted`: like `ghost`, with a muted icon, for toolbars.
   */
  readonly variant?: "neutral" | "ghost" | "ghost-muted"
  /**
   * The button's size. Defaults to `normal`.
   * - `small`: for dense rows.
   * - `normal`: for most places.
   * - `large`: for panel toolbars.
   */
  readonly size?: "small" | "normal" | "large"
  /** The button cannot be clicked. Defaults to false. */
  readonly disabled?: boolean
  /** The button is a toggle that is on: it shows pressed and reports `aria-pressed`. Omit it for a plain button. */
  readonly pressed?: boolean
  /**
   * The action is running: a loading indicator replaces the icon, and the button cannot be clicked until it is false
   * again. Defaults to false.
   */
  readonly busy?: boolean
  /** Classes of the button, for layout. The app's styles give it its look. */
  readonly class?: string
}

/** Props of `Ui.Tooltip`. */
export interface UiTooltipProps {
  /** What the tooltip shows: usually translated text. */
  readonly value: JSX.Element
  /** Keys shown after `value`, such as `ctx.keybinds.keybind(command)`. Omit it, or pass an empty list, for none. */
  readonly keys?: readonly string[]
  /** Where the tooltip opens from the element. Defaults to `top`; it flips when there is no room. */
  readonly placement?: "top" | "bottom" | "left" | "right"
  /** The element that shows the tooltip while the pointer rests on it or it has keyboard focus. */
  readonly children: JSX.Element
}

/** An action in `UiMenuProps.items`, and the props of `Ui.MenuItem`. */
export interface UiMenuItem {
  /** Marks the entry as an action. Optional: an entry without `type` is an action. */
  readonly type?: "item"
  /** The action's text. */
  readonly label: string
  /** An icon before the text. Omit it for none. */
  readonly icon?: IconName
  /** Keys shown at the end of the row, such as `ctx.keybinds.keybind(command)`. Omit it for none. */
  readonly keys?: readonly string[]
  /** The action cannot be chosen. Defaults to false. */
  readonly disabled?: boolean
  /** Runs when the user chooses the action; the menu then closes. */
  onSelect(): void
}

/** A line between entries in `UiMenuProps.items`. */
export interface UiMenuSeparator {
  /** Marks the entry as a separator. */
  readonly type: "separator"
}

/** Actions under a heading in `UiMenuProps.items`. */
export interface UiMenuGroup {
  /** Marks the entry as a group. */
  readonly type: "group"
  /** The group's heading. */
  readonly label: string
  /** The group's actions, in order. */
  readonly items: readonly UiMenuItem[]
}

/** One entry of `UiMenuProps.items`: an action, a separator, or a group of actions under a heading. */
export type UiMenuEntry = UiMenuItem | UiMenuSeparator | UiMenuGroup

/** Props of `Ui.Menu`. */
export interface UiMenuProps {
  /** The trigger's accessible name, and its text when `trigger` is `button`. Pass translated copy. */
  readonly label: string
  /** The menu's entries, in order. */
  readonly items: readonly UiMenuEntry[]
  /**
   * The button that opens the menu. Defaults to `icon`.
   * - `icon`: an icon button, as `Ui.IconButton` with the `ghost-muted` look.
   * - `button`: a button that shows `label`, as `Ui.Button`.
   */
  readonly trigger?: "icon" | "button"
  /** The trigger's icon. Defaults to the "more" dots for an `icon` trigger, and to no icon for a `button` trigger. */
  readonly icon?: IconName
  /** Where the menu opens from the trigger. Defaults to `bottom-end`; it flips when there is no room. */
  readonly placement?: "bottom-start" | "bottom-end" | "top-start" | "top-end"
  /** The trigger cannot open the menu. Defaults to false. */
  readonly disabled?: boolean
}

/** Props of `Ui.MenuGroup`. */
export interface UiMenuGroupProps {
  /** The group's heading. Pass translated copy. */
  readonly label: string
  /** The group's rows, such as `Ui.MenuItem` and `Ui.MenuSub`. */
  readonly children: JSX.Element
}

/** Props of `Ui.MenuSub`. */
export interface UiMenuSubProps {
  /** The text of the row that opens the submenu, which also names the submenu for screen readers. */
  readonly label: string
  /** An icon before the text. Omit it for none. */
  readonly icon?: IconName
  /** The row cannot open the submenu. Defaults to false. */
  readonly disabled?: boolean
  /** Runs with true when the submenu opens and false when it closes, for example to load its rows only while open. */
  readonly onOpenChange?: (open: boolean) => void
  /** The submenu's rows, such as `Ui.MenuItem`, `Ui.MenuSeparator` and `Ui.MenuGroup`. */
  readonly children: JSX.Element
}

/** Props of `Ui.Loader`. */
export interface UiLoaderProps {
  /**
   * The indicator's size. Defaults to `normal`.
   * - `small`: 14px, for buttons and dense rows.
   * - `normal`: 16px.
   * - `large`: 20px, for a pane that loads.
   */
  readonly size?: "small" | "normal" | "large"
  /** Classes of the indicator, for layout and color. */
  readonly class?: string
}

/** Props of `Ui.Dialog`. */
export interface UiDialogProps {
  /** The dialog's title, which also names it for screen readers. */
  readonly title: string
  /** Text under the title. Omit it for none. */
  readonly description?: string
  /** The dialog's content, with the app's dialog padding. It scrolls when it is taller than the dialog. */
  readonly children?: JSX.Element
  /** The dialog's buttons, aligned to the end of its last row. Omit it for none. */
  readonly footer?: JSX.Element
  /**
   * The dialog's size. Defaults to `fit`.
   * - `fit`: 480px wide and as tall as its content.
   * - `normal`: 480 by 368px.
   * - `large`: 640 by 480px.
   * - `x-large`: up to 980 by 600px, smaller in a small window.
   */
  readonly size?: "fit" | "normal" | "large" | "x-large"
  /**
   * Shows the close button in the header, labelled with the app's "Close". Escape and a click outside close the dialog
   * either way. Defaults to true.
   */
  readonly closable?: boolean
}

/** Props of `Ui.Switch`. */
export interface UiSwitchProps {
  /** The switch is on. */
  readonly checked: boolean
  /** Runs with the new state when the user flips the switch. Pass it on to `checked` to keep the switch in step. */
  readonly onChange: (checked: boolean) => void
  /** The switch's label, which also names it for screen readers. Pass translated copy. */
  readonly label: string
  /** Hides the label from view and keeps it for screen readers, for a row that shows its own text. Defaults to false. */
  readonly hideLabel?: boolean
  /** Text under the label. Omit it for none. */
  readonly description?: string
  /** The switch cannot be flipped. Defaults to false. */
  readonly disabled?: boolean
}

/** Props of `Ui.TextInput`. */
export interface UiTextInputProps {
  /** The field's text. */
  readonly value: string
  /** Runs with the field's text on every edit. Pass it on to `value` to keep the field in step. */
  readonly onInput: (value: string) => void
  /** The field's accessible name, which screen readers announce. Pass translated copy; it is not shown. */
  readonly label: string
  /** Text the empty field shows. Omit it for none. */
  readonly placeholder?: string
  /** Runs with the field's text when the user presses Enter, except while an input method composes text. */
  readonly onSubmit?: (value: string) => void
  /**
   * What the field holds. Defaults to `text`.
   * - `text`: plain text.
   * - `password`: hidden text.
   * - `search`: a search query.
   * - `url`: a web address.
   */
  readonly type?: "text" | "password" | "search" | "url"
  /**
   * The field's height. Defaults to `normal`.
   * - `normal`: 28px.
   * - `large`: 32px, as in dialogs.
   */
  readonly size?: "normal" | "large"
  /** The field cannot be edited. Defaults to false. */
  readonly disabled?: boolean
  /** Shows the field as invalid and reports `aria-invalid`. Defaults to false. */
  readonly invalid?: boolean
  /** Takes focus when its dialog opens. Defaults to false. */
  readonly autofocus?: boolean
  /** Classes of the field, for layout. The app's styles give it its look. */
  readonly class?: string
}

/** Props of `Ui.Keybind`. */
export interface UiKeybindProps {
  /** The keys, one chip each, as `Keybinds.keybind` and `Keybinds.keys` return them. Empty shows nothing. */
  readonly keys: readonly string[]
  /** Classes of the chips' row, for layout. */
  readonly class?: string
}

/** Props of `Ui.Markdown`. */
export interface UiMarkdownProps {
  /** The Markdown source. */
  readonly text: string
  /** Classes of the rendered block, such as a text size. */
  readonly class?: string
}

/** Props of `Ui.Code`. */
export interface UiCodeProps {
  /** The code, shown as it is. */
  readonly content: string
  /**
   * The language to highlight, by a highlighter id or a common alias (`ts`, `tsx`, `py`, `json`, `bash`). A language
   * the app cannot highlight shows plain text; `mermaid` draws the diagram, as the timeline does. Defaults to plain
   * text.
   */
  readonly language?: string
  /** Classes of the code block, for layout. */
  readonly class?: string
}

/** One choice in `UiSelectProps.options`. */
export interface UiSelectOption<T extends string = string> {
  /** The value `onChange` receives. Unique among the options. */
  readonly value: T
  /** The choice's text, in the list and on the closed select. Pass translated copy. */
  readonly label: string
}

/** Props of `Ui.Select`. */
export interface UiSelectProps<T extends string = string> {
  /** The choices, in order. */
  readonly options: readonly UiSelectOption<T>[]
  /** The selected choice's value. Undefined, or a value no option has, shows `placeholder`. */
  readonly value: T | undefined
  /**
   * Runs with the value the user picks. Pass it on to `value` to keep the select in step. Picking the selected choice
   * again does not call it.
   */
  readonly onChange: (value: T) => void
  /** The select's accessible name, which screen readers announce. Pass translated copy; it is not shown. */
  readonly label: string
  /** Text the select shows while no choice is selected. Omit it for none. */
  readonly placeholder?: string
  /** The select cannot be opened. Defaults to false. */
  readonly disabled?: boolean
  /** Shows the select as invalid. Defaults to false. */
  readonly invalid?: boolean
  /**
   * Where the list opens from the select. Defaults to `bottom-end`, as the app's settings rows open theirs; it flips
   * when there is no room.
   */
  readonly placement?: "bottom-start" | "bottom-end" | "top-start" | "top-end"
  /** Classes of the select, for layout. The app's styles give it its look. */
  readonly class?: string
}

/** Props of `Ui.SettingsLayout`. */
export interface UiSettingsLayoutProps {
  /** The page's title, at the top of the page. Pass translated copy, usually the `SettingsPage.title`. */
  readonly title: string
  /** Text under the title. Omit it for none. */
  readonly description?: string
  /** Controls at the end of the title row, such as a `Ui.Button` that opens a website. Omit it for none. */
  readonly actions?: JSX.Element
  /** The page's sections, usually `Ui.SettingsSection`s. */
  readonly children: JSX.Element
}

/** Props of `Ui.SettingsSection`. */
export interface UiSettingsSectionProps {
  /** The section's heading, which also names it for screen readers. Omit it for a section without a heading. */
  readonly title?: string
  /** The section's rows, usually `Ui.SettingsRow`s, in the app's bordered list. */
  readonly children: JSX.Element
  /** Content under the list, outside its border, such as an error that concerns the rows. Omit it for none. */
  readonly footer?: JSX.Element
}

/** Props of `Ui.SettingsRow`. */
export interface UiSettingsRowProps {
  /** The setting's name. Pass translated copy. */
  readonly title: JSX.Element
  /** Text under the title that says what the setting does. Omit it for none. */
  readonly description?: JSX.Element
  /**
   * The `SettingEntry.id` that reveals this row: when the user picks the entry in settings search, the host scrolls
   * to the row and highlights it. Omit it for a row that search does not list.
   */
  readonly id?: string
  /** The row's control at its end, such as a `Ui.Switch`, `Ui.Select` or `Ui.Button`. Omit it for none. */
  readonly children?: JSX.Element
}

/**
 * The app's own components, so a plugin's UI looks and behaves like the app's: the same buttons, menus, dialogs and
 * fields, in the user's theme, fonts and language. Each takes a small set of props the SDK keeps stable. A component
 * renders with the context of the plugin that renders it, and works in any of its contributions and dialogs.
 */
export interface Ui {
  /**
   * An icon from the app's catalog, the artwork every `icon` field of the SDK names.
   *
   * @param props - The icon and its size.
   *
   * @example
   * ```tsx
   * <ctx.ui.Icon name="branch" size="small" />
   * ```
   */
  Icon(props: UiIconProps): JSX.Element
  /**
   * A button with text.
   *
   * @param props - Its text, look and action.
   *
   * @example
   * ```tsx
   * <ctx.ui.Button variant="contrast" busy={saving()} onClick={save}>{ctx.t("save")}</ctx.ui.Button>
   * ```
   */
  Button(props: UiButtonProps): JSX.Element
  /**
   * A button that shows only an icon. Wrap it in `Tooltip` to show its label on hover.
   *
   * @param props - Its icon, accessible name and action.
   *
   * @example
   * ```tsx
   * <ctx.ui.IconButton icon="outline-rotate-clockwise" label={ctx.t("reload")} onClick={reload} />
   * ```
   */
  IconButton(props: UiIconButtonProps): JSX.Element
  /**
   * A tooltip on an element.
   *
   * @param props - What it shows, and the element.
   *
   * @example
   * ```tsx
   * <ctx.ui.Tooltip value={ctx.t("toggle")} keys={ctx.keybinds.keybind(`${ctx.id}.toggle`)}>
   *   <ctx.ui.IconButton icon="sidebar" label={ctx.t("toggle")} onClick={toggle} />
   * </ctx.ui.Tooltip>
   * ```
   */
  Tooltip(props: UiTooltipProps): JSX.Element
  /**
   * A button that opens a menu of actions.
   *
   * @param props - The trigger and the entries.
   *
   * @example
   * ```tsx
   * <ctx.ui.Menu label={ctx.t("more")} items={[{ label: ctx.t("delete"), icon: "trash", onSelect: remove }]} />
   * ```
   */
  Menu(props: UiMenuProps): JSX.Element
  /**
   * One action row of a menu the host renders, such as the `session.location.menu` slot, so your rows look and
   * behave like the host's: keyboard navigation, the muted icon, shortcut chips, and the menu closing on a pick. It
   * also renders inside `Ui.MenuGroup` and `Ui.MenuSub`. It takes the fields of an entry of `UiMenuProps.items`.
   * Outside a menu it throws, so the host records the error and the contribution renders nothing.
   *
   * @param props - The row's text, icon, keys and action.
   *
   * @example
   * ```tsx
   * ctx.add(Slot, {
   *   at: "session.location.menu",
   *   render: (input) => <ctx.ui.MenuItem label={ctx.t("usage")} icon="status" onSelect={() => open(input.session)} />,
   * })
   * ```
   */
  MenuItem(props: UiMenuItem): JSX.Element
  /**
   * A line between rows of a menu the host renders, or of a `Ui.MenuSub`, with the menu's spacing and color.
   *
   * @example
   * ```tsx
   * <>
   *   <ctx.ui.MenuSeparator />
   *   <ctx.ui.MenuItem label={ctx.t("usage")} onSelect={open} />
   * </>
   * ```
   */
  MenuSeparator(): JSX.Element
  /**
   * Rows of a menu the host renders under a heading, as `UiMenuGroup` groups the entries of `Ui.Menu`. Outside a menu
   * it throws, as `Ui.MenuItem` does.
   *
   * @param props - The heading and its rows.
   *
   * @example
   * ```tsx
   * <ctx.ui.MenuGroup label={ctx.t("usage")}>
   *   <ctx.ui.MenuItem label={ctx.t("today")} onSelect={() => open("today")} />
   *   <ctx.ui.MenuItem label={ctx.t("month")} onSelect={() => open("month")} />
   * </ctx.ui.MenuGroup>
   * ```
   */
  MenuGroup(props: UiMenuGroupProps): JSX.Element
  /**
   * A row of a menu the host renders that opens a submenu beside it, with the host's chevron, as the location menu's
   * branch and folder rows do. Outside a menu it throws, as `Ui.MenuItem` does.
   *
   * @param props - The row's text and icon, and the submenu's rows.
   *
   * @example
   * ```tsx
   * <ctx.ui.MenuSub label={ctx.t("openIn")} icon="outline-share">
   *   <For each={apps()}>{(app) => <ctx.ui.MenuItem label={app.name} onSelect={() => launch(app)} />}</For>
   * </ctx.ui.MenuSub>
   * ```
   */
  MenuSub(props: UiMenuSubProps): JSX.Element
  /**
   * The app's loading indicator, for anything that loads, connects or runs that is not the AI working.
   *
   * @param props - Its size.
   *
   * @example
   * ```tsx
   * <Show when={!loading()} fallback={<ctx.ui.Loader />}>{content()}</Show>
   * ```
   */
  Loader(props: UiLoaderProps): JSX.Element
  /**
   * The app's dialog frame: title, content and buttons. Render it from `ctx.dialogs.open`; it renders nothing useful
   * elsewhere.
   *
   * @param props - The title, content and buttons.
   *
   * @example
   * ```tsx
   * ctx.dialogs.open((dialog) => (
   *   <ctx.ui.Dialog title={ctx.t("about")} footer={<ctx.ui.Button onClick={dialog.close}>{ctx.t("done")}</ctx.ui.Button>}>
   *     {ctx.t("about.body")}
   *   </ctx.ui.Dialog>
   * ))
   * ```
   */
  Dialog(props: UiDialogProps): JSX.Element
  /**
   * An on/off switch with a label.
   *
   * @param props - Its state, label and handler.
   *
   * @example
   * ```tsx
   * <ctx.ui.Switch label={ctx.t("wrap")} checked={wrap()} onChange={setWrap} />
   * ```
   */
  Switch(props: UiSwitchProps): JSX.Element
  /**
   * A one-line text field.
   *
   * @param props - Its text, accessible name and handlers.
   *
   * @example
   * ```tsx
   * <ctx.ui.TextInput label={ctx.t("name")} value={name()} onInput={setName} onSubmit={save} />
   * ```
   */
  TextInput(props: UiTextInputProps): JSX.Element
  /**
   * A select that opens a list of choices, as the app's settings rows pick a language or a width. The value is a
   * string; `T` narrows it to your choices' values.
   *
   * @param props - The choices, the selected value and its handler.
   *
   * @example
   * ```tsx
   * <ctx.ui.Select
   *   label={ctx.t("period")}
   *   options={[
   *     { value: "day", label: ctx.t("period.day") },
   *     { value: "month", label: ctx.t("period.month") },
   *   ]}
   *   value={period()}
   *   onChange={setPeriod}
   * />
   * ```
   */
  Select<T extends string>(props: UiSelectProps<T>): JSX.Element
  /**
   * Keys shown as chips, as menus and tooltips show shortcuts.
   *
   * @param props - The keys.
   *
   * @example
   * ```tsx
   * <ctx.ui.Keybind keys={ctx.keybinds.keybind(`${ctx.id}.toggle`)} />
   * ```
   */
  Keybind(props: UiKeybindProps): JSX.Element
  /**
   * Markdown rendered as the timeline renders a message: headings, lists, tables, links, math and highlighted code
   * blocks with a copy button. On the session screen, links to local files open through the LinkHandler
   * contributions, and fenced code blocks show `CodeBlock` and `CodeBlockAction` contributions, as the timeline's do;
   * inside a `CodeBlock` render they do not. Rendering is asynchronous: the block fills in shortly after it mounts.
   *
   * @param props - The Markdown source.
   *
   * @example
   * ```tsx
   * <ctx.ui.Markdown text={summary()} />
   * ```
   */
  Markdown(props: UiMarkdownProps): JSX.Element
  /**
   * A read-only code block, highlighted as the timeline highlights code, with a copy button. It always shows the code:
   * `CodeBlock` and `CodeBlockAction` contributions do not apply, so a `CodeBlock` render can show its source through
   * it. Highlighting is asynchronous: the block fills in shortly after it mounts.
   *
   * @param props - The code and its language.
   *
   * @example
   * ```tsx
   * <ctx.ui.Code content={JSON.stringify(config, null, 2)} language="json" />
   * ```
   */
  Code(props: UiCodeProps): JSX.Element
  /**
   * The frame of a settings page of your own (a `SettingsPage` without `page`): the app's page header with the title,
   * then your sections, spaced as the app's pages are. Search that reveals the page itself highlights its header. The
   * settings components take their look from the Settings screen's styles, so render them from a `SettingsPage`.
   *
   * @param props - The page's title, header actions and sections.
   *
   * @example
   * ```tsx
   * ctx.add(SettingsPage, {
   *   id: "acme",
   *   get title() {
   *     return ctx.t("title")
   *   },
   *   render: () => (
   *     <ctx.ui.SettingsLayout title={ctx.t("title")} description={ctx.t("description")}>
   *       <ctx.ui.SettingsSection title={ctx.t("sync")}>{rows()}</ctx.ui.SettingsSection>
   *     </ctx.ui.SettingsLayout>
   *   ),
   * })
   * ```
   */
  SettingsLayout(props: UiSettingsLayoutProps): JSX.Element
  /**
   * A section of settings rows: an optional heading over the app's bordered list. Render it in `SettingsLayout`, or on
   * its own as a section on a host page (`SettingsPage.page`).
   *
   * @param props - The heading and rows.
   *
   * @example
   * ```tsx
   * <ctx.ui.SettingsSection title={ctx.t("sync")}>
   *   <ctx.ui.SettingsRow id="acme-sync" title={ctx.t("sync")} description={ctx.t("sync.description")}>
   *     <ctx.ui.Switch label={ctx.t("sync")} hideLabel checked={sync()} onChange={setSync} />
   *   </ctx.ui.SettingsRow>
   * </ctx.ui.SettingsSection>
   * ```
   */
  SettingsSection(props: UiSettingsSectionProps): JSX.Element
  /**
   * One setting, as the app's own settings rows show it: its title and description, and its control at the end. Render
   * it in a `SettingsSection`, or on its own as rows in a host section (`SettingsPage.section`), where it lines up
   * with the host's rows.
   *
   * @param props - The setting's text, search id and control.
   *
   * @example
   * ```tsx
   * <ctx.ui.SettingsRow id="acme-sync" title={ctx.t("sync")} description={ctx.t("sync.description")}>
   *   <ctx.ui.Switch label={ctx.t("sync")} hideLabel checked={sync()} onChange={setSync} />
   * </ctx.ui.SettingsRow>
   * ```
   */
  SettingsRow(props: UiSettingsRowProps): JSX.Element
}

/**
 * A structured context item published by a Workspace plugin to the Companion AI Chat and Floating AI Composer Bar.
 * Shown as a removable chip above the composer and serialized into the prompt context when sent.
 */
export interface WorkspaceContextItem {
  /** Stable id within the publishing plugin; publishing with the same id updates the chip in place. */
  readonly id: string
  /** Short label shown on the chip (e.g. "Node · Pump P-101"). */
  readonly label: string
  /** Optional secondary detail shown in tooltip or subtitle. */
  readonly detail?: string
  /** Optional icon from the app's icon catalog. */
  readonly icon?: IconName
  /** Optional semantic kind tag (e.g. "selection", "entity", "view", "document"). */
  readonly kind?: string
  /** Structured plain-text or JSON context injected into the AI prompt while this chip is attached. */
  readonly promptContext: string
  /** Optional subpath inside the workspace to jump to when the chip is clicked. */
  readonly subpath?: string
  /** Target workspace id; defaults to the publishing plugin's primary workspace when omitted. */
  readonly workspaceId?: string
}

/** Options for `WorkspaceApi.sendToChat`. */
export interface WorkspaceSendOptions {
  /** Whether to expand the symmetric Companion AI third pane when sending. Defaults to true. */
  readonly openCompanion?: boolean
  /** Start a fresh session instead of continuing the active companion session. */
  readonly newSession?: boolean
  /** Additional workspace context items attached specifically to this prompt. */
  readonly context?: readonly WorkspaceContextItem[]
}

/** The active workspace route snapshot. */
export interface ActiveWorkspace {
  /** Full workspace route id (e.g. "acme.canvas" or "acme.canvas:board"). */
  readonly id: string
  /** Owning plugin id. */
  readonly plugin: string
  /** Subpath under `/workspace/:id/*`, without leading slash. */
  readonly subpath: string
}

/**
 * Host API for full-screen Workspace plugins, the symmetric Companion AI third pane, and the bidirectional
 * Workspace ↔ AI context bridge.
 */
export interface WorkspaceApi {
  /** Active workspace route info, or undefined when viewing Chat, Home, or Settings. Reactive. */
  active(): ActiveWorkspace | undefined
  /**
   * Opens a registered Workspace route (`/workspace/:id` or `/workspace/:id/:subpath`).
   *
   * @param id - Workspace route id or owning plugin id.
   * @param subpath - Optional subpath inside the workspace.
   */
  open(id: string, subpath?: string): void
  /** Returns to the Chat / Sessions view. */
  openChat(): void
  /**
   * Publishes or replaces this plugin's Workspace context items shown as removable chips in the Companion AI Chat
   * and Floating AI Composer Bar. Pass `null` or an empty array to clear this plugin's items.
   *
   * @param items - One item, a list of items, or `null` to clear this plugin's published context.
   */
  setContext(items: WorkspaceContextItem | readonly WorkspaceContextItem[] | null): void
  /**
   * Removes a single published Workspace context item by id.
   *
   * @param id - The context item id previously passed to `setContext`.
   */
  removeContext(id: string): void
  /** All active Workspace context items across plugins. Reactive. */
  context(): readonly WorkspaceContextItem[]
  /**
   * Sends a prompt into the Companion AI Chat with active workspace context attached.
   *
   * @param prompt - Plain-text user instruction to send.
   * @param options - Optional companion visibility, session, and context overrides.
   */
  sendToChat(prompt: string, options?: WorkspaceSendOptions): Promise<void>
  /** Whether the symmetric Companion AI third pane is currently open. Reactive. */
  companionOpen(): boolean
  /**
   * Opens, closes, or toggles the symmetric Companion AI third pane.
   *
   * @param open - Explicit target state; omit to toggle.
   */
  toggleCompanion(open?: boolean): void
  /**
   * Updates the live badge shown beside this plugin's entry in the left App Switcher (for example an unread message
   * count or short status label). Numeric values also sync automatically with the OS Dock / Taskbar badge on desktop.
   * Pass `0`, `""`, or `null` to clear.
   *
   * @param badge - Unread count, short label, or `null` to clear.
   */
  setBadge(badge: number | string | null): void
  /**
   * Dynamically updates the label shown for this plugin's entry in the left App Switcher and workspace header
   * (for example to reflect a signed-in username or active context). Pass `""` or `null` to restore the declared
   * `Workspace.title`.
   *
   * @param title - Replacement label, or `null` to restore the declared title.
   * @param workspaceId - Optional `Workspace.id` when a plugin registers multiple workspaces.
   */
  setTitle(title: string | null, workspaceId?: string): void
}

/** A tenant, organization, or space available under an `AuthProvider`. */
export interface ActorSpace {
  /** Unique space identifier within the provider. */
  readonly id: string
  /** Human-readable space name. */
  readonly name: string
  /** Optional role label in this space (e.g. "Admin", "Member"). */
  readonly role?: string
  /** Optional short badge (e.g. "Pro", "Team"). */
  readonly badge?: string
}

/**
 * Sanitized active user & space identity exposed to the renderer and plugins. Raw access tokens and secrets never
 * appear here — they remain exclusively in the native backend credential store.
 */
export interface CurrentActor {
  /** Stable actor identifier ("local" in offline local mode). */
  readonly id: string
  /** Display name shown in the Unified Account Center. */
  readonly displayName: string
  /** Optional email or handle. */
  readonly email?: string
  /** Optional avatar image URL. */
  readonly avatarUrl?: string
  /** Owning AuthProvider id ("local" for offline local space). */
  readonly providerId: string
  /** Human-readable provider name. */
  readonly providerName: string
  /** Active space / tenant identifier. */
  readonly workspaceId: string
  /** Human-readable space / tenant name. */
  readonly workspaceName: string
  /** Granted role names within the active space. */
  readonly roles: readonly string[]
  /** True when signed in via an external AuthProvider; false in offline local mode. */
  readonly authenticated: boolean
  /** Operating mode: offline "local" or authenticated "cloud". */
  readonly mode: "local" | "cloud"
}

/** Summary of a registered `AuthProvider` exposed via `ActorApi.providers()`. */
export interface ActorProviderInfo {
  /** Provider id. */
  readonly id: string
  /** Display title. */
  readonly title: string
  /** True when the provider currently holds an active authenticated actor. */
  readonly authenticated: boolean
}

/** Parameters passed to `ActorApi.getToken` and `AuthProvider.getToken` for cross-plugin SSO. */
export interface AuthTokenRequest {
  /** Optional OAuth or API scopes requested by the calling plugin (e.g. `["meet:access"]`). */
  readonly scopes?: readonly string[]
  /** When true, allows triggering an interactive sign-in flow if the provider is currently signed out. */
  readonly interactive?: boolean
  /** When true, asks the provider to refresh any cached token before returning. */
  readonly forceRefresh?: boolean
}

/** Shared scoped credential returned by `AuthProvider.getToken` / `ActorApi.getToken`. */
export interface AuthTokenGrant {
  /** Opaque access token or scoped credential issued by the provider. */
  readonly token: string
  /** Optional authorization scheme (typically `"Bearer"`). */
  readonly tokenType?: string
  /** Optional space-delimited scope string granted on this token. */
  readonly scope?: string
  /** Optional Unix timestamp in seconds when the token expires. */
  readonly expiresAt?: number
  /** Optional sanitized actor profile associated with the token. */
  readonly actor?: CurrentActor
}

/** Host API exposing the sanitized current actor and Unified Account Center state. */
export interface ActorApi {
  /** The active sanitized actor (defaults to Local Space offline mode). Reactive. */
  current(): CurrentActor
  /** Summary of available AuthProviders including built-in Local Space. Reactive. */
  providers(): readonly ActorProviderInfo[]
  /**
   * Switches active identity provider by id (e.g. "local" or a plugin AuthProvider id).
   *
   * @param providerId - Provider identifier to activate.
   */
  selectProvider(providerId: string): Promise<void>
  /**
   * Requests a scoped credential from a registered `AuthProvider` for cross-plugin single sign-on without
   * exposing raw secrets from another plugin's Keychain namespace.
   *
   * @param providerId - Registered `AuthProvider.id` to request a token from.
   * @param request - Optional scope, interactivity, and refresh preferences.
   * @returns The issued token grant, or `null` when unavailable, signed out, or declined.
   */
  getToken(providerId: string, request?: AuthTokenRequest): Promise<AuthTokenGrant | null>
  /** Refreshes the persisted actor state from the backend server. */
  refresh(): Promise<void>
}
