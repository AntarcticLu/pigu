export * as SwarmWorktree from "./swarm-worktree.js"

import fs from "node:fs"
import path from "node:path"
import type { Swarm } from "@opencode/schema/swarm"
import { gitExecutable } from "../util/git-executable.js"

const MAX_DIFF_BYTES = 128 * 1024
const MAX_UNTRACKED_PREVIEW_BYTES = 256 * 1024

const mergeQueues = new Map<string, Promise<unknown>>()

async function withRepoMergeLock<T>(repoKey: string, task: () => Promise<T>): Promise<T> {
  const previous = mergeQueues.get(repoKey) ?? Promise.resolve()
  const next = previous.catch(() => undefined).then(task)
  const settled = next.then(
    () => undefined,
    () => undefined,
  )
  mergeQueues.set(repoKey, settled)

  return next.finally(() => {
    if (mergeQueues.get(repoKey) === settled) {
      mergeQueues.delete(repoKey)
    }
  })
}

export type CreatedWorktree = {
  readonly directory: string
  readonly branch: string
  readonly baseCommit: string
}

export type MergeOutcome = {
  readonly ok: boolean
  readonly message: string
  readonly changedFiles: readonly string[]
  readonly mergedCommit?: string
}

function sanitizeSegment(raw: string): string {
  return raw.replace(/[^a-zA-Z0-9_-]/g, "_").replace(/_+/g, "_").slice(0, 48) || "swarm"
}

async function runGit(
  cwd: string,
  args: readonly string[],
  input?: string,
): Promise<{ readonly exitCode: number; readonly stdout: string; readonly stderr: string }> {
  const proc = Bun.spawn([gitExecutable(), ...args], {
    cwd,
    stdin: input !== undefined ? new Blob([input]) : "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })

  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ])

  return { exitCode, stdout, stderr }
}

export async function isGitRepoWithHead(directory: string): Promise<boolean> {
  if (!directory || !fs.existsSync(directory)) return false
  const inside = await runGit(directory, ["rev-parse", "--is-inside-work-tree"]).catch(() => undefined)

  if (!inside || inside.exitCode !== 0 || inside.stdout.trim() !== "true") return false
  const head = await runGit(directory, ["rev-parse", "--verify", "HEAD"]).catch(() => undefined)

  return Boolean(head && head.exitCode === 0 && head.stdout.trim())
}

export async function create(input: {
  readonly baseDirectory: string
  readonly dataDirectory: string
  readonly swarmID: string
  readonly workerName: string
}): Promise<CreatedWorktree> {
  const headRes = await runGit(input.baseDirectory, ["rev-parse", "HEAD"])

  if (headRes.exitCode !== 0 || !headRes.stdout.trim()) {
    throw new Error(`Cannot create worktree: repository has no HEAD commit (${headRes.stderr.trim()})`)
  }

  const baseCommit = headRes.stdout.trim()
  const root = path.join(input.dataDirectory, "swarm-worktrees", sanitizeSegment(input.swarmID))
  fs.mkdirSync(root, { recursive: true })

  const slug = sanitizeSegment(input.workerName)
  const suffix = Date.now().toString(36).slice(-5)
  const directory = path.join(root, `${slug}-${suffix}`)
  const branch = `pigu-swarm/${sanitizeSegment(input.swarmID).slice(-8)}-${slug}-${suffix}`

  const added = await runGit(input.baseDirectory, ["worktree", "add", "-b", branch, directory, baseCommit])

  if (added.exitCode !== 0) {
    throw new Error(`Failed to create git worktree for "${input.workerName}": ${added.stderr.trim() || added.stdout.trim()}`)
  }

  return { directory, branch, baseCommit }
}

export async function inspect(input: {
  readonly directory: string
  readonly branch?: string
  readonly baseCommit?: string
  readonly merged?: boolean
}): Promise<Swarm.WorktreeStats> {
  if (!fs.existsSync(input.directory)) {
    return {
      directory: input.directory,
      ...(input.branch ? { branch: input.branch } : {}),
      changedFiles: 0,
      files: [],
      ...(input.merged ? { merged: true } : {}),
    }
  }

  const base = input.baseCommit || "HEAD"
  const [tracked, untracked] = await Promise.all([
    runGit(input.directory, ["-c", "core.quotePath=false", "diff", "--name-only", base]).catch(() => undefined),
    runGit(input.directory, ["-c", "core.quotePath=false", "ls-files", "--others", "--exclude-standard"]).catch(
      () => undefined,
    ),
  ])

  const fileSet = new Set<string>()
  const addLines = (raw: string | undefined) => {
    if (!raw) return

    for (const line of raw.split(/\r?\n/)) {
      const trimmed = line.trim()

      if (trimmed) fileSet.add(trimmed)
    }
  }

  if (tracked?.exitCode === 0) addLines(tracked.stdout)

  if (untracked?.exitCode === 0) addLines(untracked.stdout)

  const files = [...fileSet].toSorted((a, b) => a.localeCompare(b))

  return {
    directory: input.directory,
    ...(input.branch ? { branch: input.branch } : {}),
    changedFiles: files.length,
    files,
    ...(input.merged ? { merged: true } : {}),
  }
}

export async function diff(input: {
  readonly directory: string
  readonly baseCommit?: string
}): Promise<{ readonly diff: string; readonly files: readonly string[] }> {
  if (!fs.existsSync(input.directory)) return { diff: "", files: [] }

  const stats = await inspect({ directory: input.directory, baseCommit: input.baseCommit })
  const base = input.baseCommit || "HEAD"
  const trackedDiff = await runGit(input.directory, ["-c", "core.quotePath=false", "diff", base]).catch(() => undefined)
  const chunks: string[] = []

  if (trackedDiff?.exitCode === 0 && trackedDiff.stdout.trim()) {
    chunks.push(trackedDiff.stdout.trimEnd())
  }

  const untrackedRes = await runGit(input.directory, [
    "-c",
    "core.quotePath=false",
    "ls-files",
    "--others",
    "--exclude-standard",
  ]).catch(() => undefined)

  if (untrackedRes?.exitCode === 0) {
    const untrackedFiles = untrackedRes.stdout
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)

    for (const rel of untrackedFiles) {
      const abs = path.join(input.directory, rel)

      if (!fs.existsSync(abs)) continue
      const stat = fs.statSync(abs)

      if (stat.isDirectory()) continue

      if (stat.size > MAX_UNTRACKED_PREVIEW_BYTES) {
        chunks.push(
          [
            `diff --git a/${rel} b/${rel}`,
            "new file",
            `... [file omitted: ${Math.round(stat.size / 1024)} KB exceeds preview limit]`,
          ].join("\n"),
        )
        continue
      }

      const rawBytes = await Bun.file(abs)
        .bytes()
        .catch(() => new Uint8Array())

      if (rawBytes.includes(0)) {
        chunks.push([`diff --git a/${rel} b/${rel}`, "new binary file"].join("\n"))
        continue
      }

      const content = new TextDecoder().decode(rawBytes)
      const lines = content.split(/\r?\n/).slice(0, 200)
      chunks.push(
        [`diff --git a/${rel} b/${rel}`, "new file", "--- /dev/null", `+++ b/${rel}`, ...lines.map((line) => `+${line}`)].join(
          "\n",
        ),
      )
    }
  }

  const combined = chunks.join("\n\n")
  const trimmed =
    combined.length > MAX_DIFF_BYTES
      ? `${combined.slice(0, MAX_DIFF_BYTES)}\n\n... [diff truncated at ${Math.round(MAX_DIFF_BYTES / 1024)} KB]`
      : combined

  return { diff: trimmed, files: stats.files }
}

export async function merge(input: {
  readonly baseDirectory: string
  readonly worktreeDirectory: string
  readonly branch?: string
  readonly baseCommit?: string
  readonly workerName: string
}): Promise<MergeOutcome> {
  if (!fs.existsSync(input.worktreeDirectory)) {
    return { ok: false, message: `Worktree directory does not exist for "${input.workerName}".`, changedFiles: [] }
  }

  const topRes = await runGit(input.baseDirectory, ["rev-parse", "--show-toplevel"]).catch(() => undefined)
  const applyRoot = topRes?.exitCode === 0 && topRes.stdout.trim() ? topRes.stdout.trim() : input.baseDirectory

  return withRepoMergeLock(applyRoot, async () => {
    const preHeadRes = !input.baseCommit
      ? await runGit(input.worktreeDirectory, ["rev-parse", "HEAD"]).catch(() => undefined)
      : undefined
    const base = input.baseCommit || (preHeadRes?.exitCode === 0 ? preHeadRes.stdout.trim() : "")

    if (!base) {
      return {
        ok: false,
        message: `Cannot determine base commit for "${input.workerName}" worktree.`,
        changedFiles: [],
      }
    }

    // Snapshot any uncommitted edits in the worker's worktree onto its temporary branch first.
    const dirty = await runGit(input.worktreeDirectory, ["-c", "core.quotePath=false", "status", "--porcelain"])

    if (dirty.exitCode === 0 && dirty.stdout.trim()) {
      const staged = await runGit(input.worktreeDirectory, ["add", "-A"])

      if (staged.exitCode !== 0) {
        return {
          ok: false,
          message: `Failed to stage worktree changes for "${input.workerName}": ${staged.stderr.trim()}`,
          changedFiles: [],
        }
      }

      const committed = await runGit(input.worktreeDirectory, [
        "-c",
        "user.name=Pigu Swarm",
        "-c",
        "user.email=swarm@pigu.local",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--no-verify",
        "-m",
        `swarm(${input.workerName}): worktree changes`,
      ])

      if (committed.exitCode !== 0 && !committed.stdout.includes("nothing to commit")) {
        return {
          ok: false,
          message: `Failed to commit worktree snapshot for "${input.workerName}": ${committed.stderr.trim() || committed.stdout.trim()}`,
          changedFiles: [],
        }
      }
    }

    const changedNames = await runGit(input.worktreeDirectory, [
      "-c",
      "core.quotePath=false",
      "diff",
      "--name-only",
      `${base}..HEAD`,
    ])
    const files =
      changedNames.exitCode === 0
        ? changedNames.stdout
            .split(/\r?\n/)
            .map((line) => line.trim())
            .filter(Boolean)
        : []

    if (files.length === 0) {
      return { ok: true, message: `No changes in "${input.workerName}" worktree to merge.`, changedFiles: [] }
    }

    const patchRes = await runGit(input.worktreeDirectory, [
      "-c",
      "core.quotePath=false",
      "diff",
      "--binary",
      `${base}..HEAD`,
    ])

    if (patchRes.exitCode !== 0 || !patchRes.stdout) {
      return {
        ok: false,
        message: `Failed to generate patch from "${input.workerName}" worktree: ${patchRes.stderr.trim()}`,
        changedFiles: files,
      }
    }

    // Apply from repo toplevel with --3way so monorepo subdirectories and parallel workers apply cleanly.
    const applied = await runGit(applyRoot, ["apply", "--3way", "--whitespace=nowarn"], patchRes.stdout)

    if (applied.exitCode !== 0) {
      return {
        ok: false,
        message: `Merge conflict applying "${input.workerName}" changes: ${applied.stderr.trim() || applied.stdout.trim()}`,
        changedFiles: files,
      }
    }

    const headRes = await runGit(input.worktreeDirectory, ["rev-parse", "HEAD"]).catch(() => undefined)
    const mergedCommit = headRes?.exitCode === 0 ? headRes.stdout.trim() || undefined : undefined

    return {
      ok: true,
      message: `Merged ${files.length} file${files.length === 1 ? "" : "s"} from "${input.workerName}" into main workspace.`,
      changedFiles: files,
      ...(mergedCommit ? { mergedCommit } : {}),
    }
  })
}

export async function remove(input: {
  readonly baseDirectory: string
  readonly worktreeDirectory: string
  readonly branch?: string
}): Promise<void> {
  if (fs.existsSync(input.baseDirectory)) {
    await runGit(input.baseDirectory, ["worktree", "remove", "--force", input.worktreeDirectory]).catch(() => undefined)
  }

  if (fs.existsSync(input.worktreeDirectory)) {
    fs.rmSync(input.worktreeDirectory, { recursive: true, force: true })
  }

  if (input.branch && fs.existsSync(input.baseDirectory)) {
    await runGit(input.baseDirectory, ["branch", "-D", input.branch]).catch(() => undefined)
  }
}
