import { Contract, type MountedSession, type SessionRef } from "@opencode/plugin/gui"

export interface VsCodeFileTarget {
  readonly path: string
  readonly line?: number
  readonly endLine?: number
}

export interface VsCodeWorkspaceTarget {
  /** `"local"` for this machine, or `"ssh:<id>"` for a connected SSH server. */
  readonly serverKey: string
  readonly serverName?: string
  readonly directory: string
  readonly label?: string
  readonly file?: VsCodeFileTarget
}

export interface VsCodeService {
  /** Whether this session currently has its primary VS Code tab open (docked in the side panel or popped out). */
  active(session: SessionRef): boolean
  /** Whether VS Code can handle this workspace path (code/text/markdown/notebook files on local or SSH workspaces). */
  canOpen(session: SessionRef, path: string): boolean
  /** Opens a file inside the session's primary VS Code editor (activating the VS Code tab first if needed). */
  openFile(session: MountedSession, target: VsCodeFileTarget): void
  /**
   * Opens VS Code for a specific workspace/device. Reuses the primary tab when it matches the session's workspace,
   * or opens a separate device tab so the user can view two devices or worktrees side-by-side.
   */
  openWorkspace(session: MountedSession, target: VsCodeWorkspaceTarget): void
}

export const VsCode = Contract.define<VsCodeService, "vscode">("vscode")
