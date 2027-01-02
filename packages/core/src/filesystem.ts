export * as FileSystem from "./filesystem.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import path from "path"
import { Context, Effect, Layer, type Option, type PlatformError, Schema, type Stream } from "effect"
import { FSUtil } from "@opencode/util/fs-util"
import { Location } from "./location.js"
import { AbsolutePath, PositiveInt, RelativePath } from "./schema.js"
import { FileSystemSearch } from "./filesystem/search.js"
import { Entry, FileSystem, FindInput, Write } from "@opencode/schema/filesystem"
export { Entry, Match, Submatch } from "@opencode/schema/filesystem"

export interface ReadInput {
  readonly path: RelativePath
}

export interface WriteInput {
  /** Absolute, or relative to the location directory. */
  readonly path: string
  readonly data: Uint8Array
}

export interface MkdirInput {
  /** Relative path strictly inside the location directory. */
  readonly path: string
}

export interface RemoveInput {
  /** Relative path strictly inside the location directory. */
  readonly path: string
}

export interface RenameInput {
  /** Existing relative path strictly inside the location directory. */
  readonly from: string
  /** Target relative path strictly inside the location directory. */
  readonly to: string
}

export class InvalidPathError extends Schema.TaggedError<InvalidPathError>()("FileSystem.InvalidPathError", {
  message: Schema.String,
  field: Schema.optional(Schema.String),
}) {}

export class ConflictError extends Schema.TaggedError<ConflictError>()("FileSystem.ConflictError", {
  message: Schema.String,
  resource: Schema.optional(Schema.String),
}) {}

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("FileSystem.NotFoundError", {
  path: RelativePath,
}) {}

export class DirectoryNotFoundError extends Schema.TaggedError<DirectoryNotFoundError>()(
  "FileSystem.DirectoryNotFoundError",
  {
    directory: AbsolutePath,
    cause: Schema.Defect(),
  },
) {
  override get message() {
    return `Directory not found: ${this.directory}`
  }
}

export class DirectoryAccessDeniedError extends Schema.TaggedError<DirectoryAccessDeniedError>()(
  "FileSystem.DirectoryAccessDeniedError",
  {
    directory: AbsolutePath,
    cause: Schema.Defect(),
  },
) {
  override get message() {
    return `Access denied to directory: ${this.directory}`
  }
}

export const Content = Schema.Struct({
  uri: Schema.String,
  name: Schema.String.pipe(Schema.optional),
  content: Schema.String,
  encoding: Schema.Literals(["utf8", "base64"]),
  mime: Schema.String,
}).annotate({ identifier: "FileSystem.Content" })
export type Content = typeof Content.Type

export interface ListInput {
  readonly path?: string
}

export { FindInput, Write }

export const DEFAULT_SEARCH_LIMIT = 100
export const DEFAULT_SEARCH_TIMEOUT_MS = 30_000

export class GlobInput extends Schema.Class<GlobInput>("FileSystem.GlobInput")({
  pattern: Schema.String,
  path: Schema.optionalKey(RelativePath),
  hidden: Schema.optionalKey(Schema.Boolean),
  limit: Schema.optionalKey(PositiveInt),
}) {}

export class GrepInput extends Schema.Class<GrepInput>("FileSystem.GrepInput")({
  pattern: Schema.String,
  path: Schema.optionalKey(RelativePath),
  include: Schema.optionalKey(Schema.String),
  literal: Schema.optionalKey(Schema.Boolean),
  caseSensitive: Schema.optionalKey(Schema.Boolean),
  limit: Schema.optionalKey(PositiveInt),
}) {}

export const Event = FileSystem.Event

export interface File {
  readonly mime: string
  readonly size: number
  readonly mtime: Option.Option<Date>
  readonly stream: (options?: {
    readonly offset?: number
    readonly bytesToRead?: number
  }) => Stream.Stream<Uint8Array, PlatformError.PlatformError>
}

export interface Interface {
  readonly read: (input: ReadInput) => Effect.Effect<File, NotFoundError>
  /** Fails with `NotFoundError` when the path is missing or is not a directory. */
  readonly list: (input?: ListInput) => Effect.Effect<Entry[], NotFoundError>
  readonly find: (input: FindInput) => Effect.Effect<Entry[]>
  /** Writes a file at an absolute path or one relative to the location; not confined to it. */
  readonly write: (input: WriteInput) => Effect.Effect<Write>
  /** Creates a directory (and missing parents) strictly inside the location. */
  readonly mkdir: (input: MkdirInput) => Effect.Effect<Write, InvalidPathError>
  /** Removes a file, symlink, or directory recursively strictly inside the location. */
  readonly remove: (input: RemoveInput) => Effect.Effect<Write, InvalidPathError | NotFoundError>
  /** Renames or moves an entry strictly inside the location. */
  readonly rename: (input: RenameInput) => Effect.Effect<Write, InvalidPathError | NotFoundError | ConflictError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileSystem") {}

const baseLayer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const location = yield* Location.Service
    const search = yield* FileSystemSearch.Service
    // Workspace-placed directories exist only inside the workspace, so a host
    // realpath probe at boot consults the wrong filesystem and would block
    // construction on servers without a matching local directory. Treat the
    // configured directory as canonical; local placements keep symlink
    // canonicalization. This skip is boot-only: resolve/read/list below still
    // access the host filesystem per operation (tracked in #44568).
    const root = location.workspaceID
      ? location.directory
      : yield* fs.realPath(location.directory).pipe(
          // Linux realpath succeeds on an unreadable directory, so probe readability explicitly.
          Effect.tap((real) => fs.access(real, { readable: true })),
          Effect.catch((cause): Effect.Effect<never, DirectoryNotFoundError | DirectoryAccessDeniedError> => {
            if (cause.reason._tag === "NotFound")
              return Effect.fail(new DirectoryNotFoundError({ directory: location.directory, cause }))
            if (FSUtil.isAccessDenied(cause))
              return Effect.fail(new DirectoryAccessDeniedError({ directory: location.directory, cause }))
            return Effect.die(cause)
          }),
        )
    const resolve = Effect.fnUntraced(function* (input: RelativePath) {
      if (input.includes("\u0000")) return yield* Effect.fail(new NotFoundError({ path: input }))
      const absolute = path.resolve(location.directory, input)
      if (!FSUtil.contains(location.directory, absolute)) return yield* Effect.fail(new NotFoundError({ path: input }))
      const real = yield* fs.realPath(absolute).pipe(
        Effect.catchReason(
          "PlatformError",
          "NotFound",
          () => Effect.fail(new NotFoundError({ path: input })),
          (_, error) => Effect.die(error),
        ),
      )
      if (!FSUtil.contains(root, real)) return yield* Effect.fail(new NotFoundError({ path: input }))
      return { absolute, real, directory: location.directory }
    })
    return Service.of({
      find: search.find,
      read: Effect.fn("FileSystem.read")(function* (input) {
        const target = yield* resolve(input.path)
        const info = yield* fs.stat(target.real).pipe(
          Effect.catchReason(
            "PlatformError",
            "NotFound",
            () => Effect.fail(new NotFoundError({ path: input.path })),
            (_, error) => Effect.die(error),
          ),
        )
        if (info.type !== "File") return yield* Effect.fail(new NotFoundError({ path: input.path }))
        return {
          mime: FSUtil.mimeType(target.real),
          size: Number(info.size),
          mtime: info.mtime,
          stream: (options) => fs.stream(target.real, options),
        }
      }),
      list: Effect.fn("FileSystem.list")(function* (input = {}) {
        // Navigation can leave the cwd without activating another Location.
        const directory = path.resolve(location.directory, input.path ?? ".")
        const missing = new NotFoundError({ path: RelativePath.make(input.path ?? ".") })
        const info = yield* fs.stat(directory).pipe(
          Effect.catchReason(
            "PlatformError",
            "NotFound",
            () => Effect.fail(missing),
            (_, error) => Effect.die(error),
          ),
        )
        if (info.type !== "Directory") return yield* missing
        return yield* fs.readDirectoryEntries(directory).pipe(
          Effect.orDie,
          Effect.map((items) =>
            items
              .flatMap((item) => {
                if (item.type !== "File" && item.type !== "Directory") return []
                const type = item.type === "Directory" ? "directory" : "file"
                const absolute = path.join(directory, item.name)
                const relative = path.relative(location.directory, absolute) || "."
                return [
                  Entry.make({
                    path: RelativePath.make(relative + (type === "directory" ? path.sep : "")),
                    type,
                  }),
                ]
              })
              .sort((a, b) => (a.type === b.type ? a.path.localeCompare(b.path) : a.type === "directory" ? -1 : 1)),
          ),
        )
      }),
      // Unlike read, write reaches outside the location so clients can stage files in the
      // server tmp directory, which the model is already told to prefer and permitted to access.
      write: Effect.fn("FileSystem.write")(function* (input) {
        const target = path.resolve(location.directory, input.path)
        yield* fs.writeWithDirs(target, input.data).pipe(Effect.orDie)
        return Write.make({ path: AbsolutePath.make(target) })
      }),
      mkdir: Effect.fn("FileSystem.mkdir")(function* (input) {
        const trimmed = input.path.trim()
        if (!trimmed || trimmed.includes("\u0000"))
          return yield* Effect.fail(new InvalidPathError({ message: "Invalid directory path", field: "path" }))
        const target = path.resolve(location.directory, trimmed)
        if (!FSUtil.contains(location.directory, target) || target === path.resolve(location.directory))
          return yield* Effect.fail(
            new InvalidPathError({ message: "Directory path must stay within the location root", field: "path" }),
          )
        yield* fs.ensureDir(target).pipe(Effect.orDie)
        return Write.make({ path: AbsolutePath.make(target) })
      }),
      remove: Effect.fn("FileSystem.remove")(function* (input) {
        const trimmed = input.path.trim()
        if (!trimmed || trimmed.includes("\u0000"))
          return yield* Effect.fail(new InvalidPathError({ message: "Invalid path", field: "path" }))
        const target = path.resolve(location.directory, trimmed)
        if (!FSUtil.contains(location.directory, target) || target === path.resolve(location.directory))
          return yield* Effect.fail(
            new InvalidPathError({ message: "Cannot remove the location root or a path outside it", field: "path" }),
          )
        const exists = yield* fs.existsSafe(target)
        if (!exists) return yield* Effect.fail(new NotFoundError({ path: RelativePath.make(trimmed) }))
        yield* fs.remove(target, { recursive: true }).pipe(Effect.orDie)
        return Write.make({ path: AbsolutePath.make(target) })
      }),
      rename: Effect.fn("FileSystem.rename")(function* (input) {
        const from = input.from.trim()
        const to = input.to.trim()
        if (!from || from.includes("\u0000"))
          return yield* Effect.fail(new InvalidPathError({ message: "Invalid source path", field: "from" }))
        if (!to || to.includes("\u0000"))
          return yield* Effect.fail(new InvalidPathError({ message: "Invalid destination path", field: "to" }))
        const rootDir = path.resolve(location.directory)
        const fromTarget = path.resolve(location.directory, from)
        const toTarget = path.resolve(location.directory, to)
        if (!FSUtil.contains(rootDir, fromTarget) || fromTarget === rootDir)
          return yield* Effect.fail(
            new InvalidPathError({ message: "Cannot rename the location root or a path outside it", field: "from" }),
          )
        if (!FSUtil.contains(rootDir, toTarget) || toTarget === rootDir)
          return yield* Effect.fail(
            new InvalidPathError({ message: "Destination path must stay within the location root", field: "to" }),
          )
        const fromExists = yield* fs.existsSafe(fromTarget)
        if (!fromExists) return yield* Effect.fail(new NotFoundError({ path: RelativePath.make(from) }))
        if (fromTarget === toTarget) return Write.make({ path: AbsolutePath.make(toTarget) })
        if (FSUtil.contains(fromTarget, toTarget))
          return yield* Effect.fail(
            new InvalidPathError({ message: "Cannot move a directory into itself", field: "to" }),
          )
        const caseOnlySameDir =
          path.dirname(fromTarget) === path.dirname(toTarget) &&
          path.basename(fromTarget).toLowerCase() === path.basename(toTarget).toLowerCase() &&
          path.basename(fromTarget) !== path.basename(toTarget)
        if (!caseOnlySameDir && (yield* fs.existsSafe(toTarget)))
          return yield* Effect.fail(
            new ConflictError({ message: `Destination already exists: ${to}`, resource: to }),
          )
        yield* fs.ensureDir(path.dirname(toTarget)).pipe(Effect.orDie)
        yield* fs.rename(fromTarget, toTarget).pipe(Effect.orDie)
        return Write.make({ path: AbsolutePath.make(toTarget) })
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer: baseLayer,
  deps: [FSUtil.node, Location.node, FileSystemSearch.node],
})
