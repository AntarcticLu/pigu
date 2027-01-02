export type JsonPrimitive = string | number | boolean | null
export type JsonValue = JsonPrimitive | JsonObject | JsonArray
export interface JsonObject {
  readonly [key: string]: JsonValue | undefined
}
export type JsonArray = ReadonlyArray<JsonValue>

export interface LocationRef {
  readonly directory: string
}

export interface ModelRef {
  readonly providerID: string
  readonly id: string
  readonly variant?: string
}

export type PermissionDecision = "allow" | "deny" | "ask"
export type PermissionReplyDecision = "once" | "always" | "reject"

export interface PermissionRule {
  readonly action: string
  readonly pattern: string
  readonly decision: PermissionDecision
}

export type AgentMode = "primary" | "subagent" | "all"

export interface AgentInfo {
  readonly id: string
  readonly name: string
  readonly description?: string
  readonly mode: AgentMode
  readonly native?: boolean
  readonly hidden?: boolean
  readonly prompt?: string
  readonly system?: string
  readonly model?: ModelRef
  readonly temperature?: number
  readonly steps?: number
  readonly permissions?: ReadonlyArray<JsonObject>
}

export interface AgentUpsertInput {
  readonly id: string
  readonly name: string
  readonly description?: string
  readonly mode?: AgentMode
  readonly hidden?: boolean
  readonly prompt?: string
  readonly model?: ModelRef
  readonly temperature?: number
  readonly steps?: number
  readonly permissions?: ReadonlyArray<PermissionRule>
  readonly options?: JsonObject
}

export interface ProviderInfo {
  readonly id: string
  readonly name: string
  readonly source?: string
  readonly available?: boolean
  readonly activation?: string
  readonly package?: string
}

export interface ModelInfo {
  readonly id: string
  readonly modelID?: string
  readonly providerID: string
  readonly name: string
  readonly type?: string
  readonly status?: string
  readonly enabled?: boolean
}

export interface SdkToolSpec {
  readonly name: string
  readonly description: string
  readonly parameters?: JsonObject
  readonly sessionID?: string
  readonly ownerID?: string
  readonly timeoutMs?: number
}

export interface SdkToolCallRequest {
  readonly callID: string
  readonly sessionID: string
  readonly name: string
  readonly input: JsonValue
  readonly ownerID?: string
  readonly created: number
}

export interface SdkToolCallReply {
  readonly output?: JsonValue
  readonly content?: ReadonlyArray<JsonObject>
  readonly metadata?: JsonObject
  readonly error?: string
}

export interface SdkToolExecutionContext {
  readonly callID: string
  readonly sessionID: string
  readonly name: string
  readonly signal: AbortSignal
}

export type SdkToolHandler<TInput = JsonValue, TOutput = JsonValue | void> = (
  input: TInput,
  ctx: SdkToolExecutionContext,
) => TOutput | Promise<TOutput>

export interface SdkToolRegistration<TInput = JsonValue, TOutput = JsonValue | void> {
  readonly name: string
  readonly description: string
  readonly parameters?: JsonObject
  readonly sessionID?: string
  readonly timeoutMs?: number
  readonly execute: SdkToolHandler<TInput, TOutput>
}

export interface TokenUsage {
  readonly input: number
  readonly output: number
  readonly reasoning?: number
  readonly cache?: {
    readonly read: number
    readonly write: number
  }
}

export type ToolProfile = "full" | "chat" | "none"

export type ProviderProtocol = "openai-chat" | "openai-responses" | "anthropic" | "gemini"

export type ResponseFormat =
  | { readonly type: "text" }
  | { readonly type: "json_object" }
  | {
      readonly type: "json_schema"
      readonly name: string
      readonly description?: string
      readonly schema: JsonObject
      readonly strict?: boolean
    }

export interface SdkProviderConfigInput {
  readonly id: string
  readonly name?: string
  readonly protocol?: ProviderProtocol
  readonly apiKey: string
  readonly baseUrl?: string
  readonly proxy?: string
  readonly models?: ReadonlyArray<string>
  readonly defaultModel?: string
  readonly persist?: boolean
}

export interface PromptFileAttachment {
  readonly uri?: string
  readonly data?: string
  readonly mime?: string
  readonly name?: string
  readonly description?: string
}

export interface PromptSkillAttachment {
  readonly id: string
  readonly name?: string
  readonly text?: string
}

export interface TurnUsage {
  readonly input: number
  readonly output: number
  readonly reasoning: number
  readonly cacheRead: number
  readonly cacheWrite: number
  readonly total: number
  readonly cost: number
}

export interface PiguClientHooks {
  /** Called before submitting a prompt; may return a modified prompt or throw to block (e.g. quota/moderation). */
  readonly beforePrompt?: (ctx: {
    readonly sessionID: string
    readonly input: SessionPromptInput
  }) => SessionPromptInput | void | Promise<SessionPromptInput | void>
  /** Called after `ask()` completes (succeeded, failed, or interrupted) with final text and token usage. */
  readonly afterTurn?: (result: PiguAskResult) => void | Promise<void>
  /** Called immediately before an SDK callback tool handler runs. */
  readonly onToolCall?: (ctx: {
    readonly sessionID: string
    readonly callID: string
    readonly name: string
    readonly input: JsonValue
  }) => void | Promise<void>
}

export interface EnsureBinaryOptions {
  /** Explicit path to the `pigu` binary (skips lookup and download). */
  readonly bin?: string
  /** Release version tag (e.g. `"1.2.7"` or `"latest"`). Defaults to `"latest"`. */
  readonly version?: string
  /** When `true`, downloads the standalone `< 6 MB` pure-CLI archive if `pigu` is not installed locally. */
  readonly autoDownload?: boolean
  /** Optional custom mirror/base URL hosting `pigu-cli-<platform>-<arch>.(tar.gz|zip)` and `SHA256SUMS.txt`. */
  readonly downloadBaseUrl?: string
  /** Optional cache directory for downloaded binaries (defaults to `~/.pigu/cache/bin`). */
  readonly cacheDir?: string
  /** Verify SHA-256 against `SHA256SUMS.txt` when available (default `true`). */
  readonly verifySha256?: boolean
  /** Custom `fetch` implementation. */
  readonly fetch?: typeof globalThis.fetch
}

export interface SessionInfo {
  readonly id: string
  readonly projectID: string
  readonly namespace?: string
  readonly parentID?: string
  readonly slug: string
  readonly agent?: string
  readonly model?: ModelRef
  readonly cost?: number
  readonly tokens?: TokenUsage
  readonly outcome?: string
  readonly title?: string
  readonly location: LocationRef
  readonly metadata?: JsonObject
  readonly permissions?: ReadonlyArray<PermissionRule>
}

export interface SessionCreateInput {
  readonly id?: string
  readonly parentID?: string
  readonly namespace?: string
  readonly toolProfile?: ToolProfile
  readonly allowedTools?: ReadonlyArray<string>
  readonly disabledTools?: ReadonlyArray<string>
  readonly responseFormat?: ResponseFormat
  readonly directory?: string
  readonly location?: LocationRef
  readonly title?: string
  readonly agent?: string
  readonly model?: ModelRef
  readonly system?: string
  readonly metadata?: JsonObject
  readonly permissions?: ReadonlyArray<PermissionRule>
}

export interface SessionUpdateInput {
  readonly title?: string
  readonly metadata?: JsonObject
  readonly permissions?: ReadonlyArray<PermissionRule>
  readonly archived?: boolean
}

export interface SessionPromptInput {
  readonly id?: string
  readonly text: string
  readonly files?: ReadonlyArray<PromptFileAttachment>
  readonly skills?: ReadonlyArray<PromptSkillAttachment>
  readonly reasoningEffort?: string
  readonly responseFormat?: ResponseFormat
  readonly delivery?: "steer" | "queue"
  readonly resume?: boolean
  readonly metadata?: JsonObject
}

export interface SessionMessage {
  readonly id: string
  readonly type: string
  readonly sessionID?: string
  readonly text?: string
  readonly content?: ReadonlyArray<JsonObject>
  readonly [key: string]: JsonValue | undefined
}

export interface PermissionRequest {
  readonly id: string
  readonly sessionID: string
  readonly action: string
  readonly resources: ReadonlyArray<string>
  readonly save?: ReadonlyArray<string>
  readonly metadata?: JsonObject
  readonly source?: string
  readonly agent?: string
  readonly created?: number
}

export interface PermissionHandlerDecision {
  readonly decision: PermissionReplyDecision
  readonly message?: string
}

export type PermissionRequestHandler = (
  request: PermissionRequest,
) => PermissionReplyDecision | PermissionHandlerDecision | Promise<PermissionReplyDecision | PermissionHandlerDecision>

export interface FormInfo {
  readonly id: string
  readonly sessionID: string
  readonly title?: string
  readonly description?: string
  readonly fields?: ReadonlyArray<JsonObject>
}

export interface ServerEvent {
  readonly id: string
  readonly type: string
  readonly created?: number
  readonly location?: LocationRef
  readonly metadata?: JsonObject
  readonly data: JsonObject
}

export interface StreamToolRecord {
  readonly callID?: string
  readonly name: string
  readonly input?: JsonValue
  readonly output?: JsonValue
  readonly error?: string
}

export type PiguStreamEvent =
  | { readonly type: "text"; readonly delta: string; readonly event: ServerEvent }
  | { readonly type: "reasoning"; readonly delta: string; readonly event: ServerEvent }
  | { readonly type: "tool_called"; readonly name: string; readonly callID?: string; readonly input?: JsonValue; readonly event: ServerEvent }
  | { readonly type: "tool_success"; readonly name: string; readonly callID?: string; readonly output?: JsonValue; readonly event: ServerEvent }
  | { readonly type: "tool_failed"; readonly name: string; readonly callID?: string; readonly error?: string; readonly event: ServerEvent }
  | { readonly type: "permission_asked"; readonly request: PermissionRequest; readonly event: ServerEvent }
  | { readonly type: "usage"; readonly usage: TurnUsage; readonly event: ServerEvent }
  | { readonly type: "completed"; readonly sessionID: string; readonly usage?: TurnUsage; readonly event: ServerEvent }
  | { readonly type: "failed"; readonly sessionID: string; readonly message: string; readonly usage?: TurnUsage; readonly event: ServerEvent }
  | { readonly type: "interrupted"; readonly sessionID: string; readonly usage?: TurnUsage; readonly event: ServerEvent }
  | { readonly type: "event"; readonly event: ServerEvent }

export interface PiguAskResult {
  readonly sessionID: string
  readonly text: string
  readonly reasoning: string
  readonly toolCalls: ReadonlyArray<StreamToolRecord>
  readonly usage: TurnUsage
  readonly json?: JsonValue
  readonly outcome: "succeeded" | "failed" | "interrupted"
  readonly error?: string
}

export interface PiguClientOptions {
  readonly baseUrl: string
  readonly password?: string
  readonly directory?: string
  readonly ownerID?: string
  readonly hooks?: PiguClientHooks
  readonly fetch?: typeof globalThis.fetch
  readonly onClose?: () => Promise<void> | void
}

export interface ConnectOptions {
  readonly url?: string
  readonly password?: string
  readonly directory?: string
  readonly stateDir?: string
  readonly hooks?: PiguClientHooks
  readonly fetch?: typeof globalThis.fetch
}

export interface SpawnOptions {
  /** Path to the `pigu` binary (defaults to `PIGU_BIN`, `~/.pigu/bin/pigu`, or `PATH`). */
  readonly bin?: string
  /** Download the standalone `< 6 MB` pure-CLI archive automatically if `pigu` is not found locally. */
  readonly autoDownload?: boolean
  /** Optional custom mirror/base URL for `autoDownload`. */
  readonly downloadBaseUrl?: string
  /** Optional release version tag for `autoDownload` (defaults to `"latest"`). */
  readonly version?: string
  /** Default workspace directory passed as header and working directory. */
  readonly directory?: string
  /** Isolated data directory (`--data-dir`) for SQLite DB & memories. */
  readonly dataDir?: string
  /** Isolated config directory (`--config-dir`, keeps host `~/.config/pigu` untouched). */
  readonly configDir?: string
  /** Process-wide security ceiling & default tool profile (`"full"`, `"chat"`, or `"none"`). */
  readonly toolProfile?: ToolProfile
  /** Optional default multi-tenant / user isolation namespace (`--namespace`). */
  readonly namespace?: string
  /** Cloud providers configured automatically immediately after server startup. */
  readonly providers?: ReadonlyArray<SdkProviderConfigInput>
  /** Client lifecycle hooks (`beforePrompt`, `afterTurn`, `onToolCall`). */
  readonly hooks?: PiguClientHooks
  /** Bind hostname (default `127.0.0.1`). */
  readonly hostname?: string
  /** Bind port (`0` selects a free ephemeral port; default `0`). */
  readonly port?: number
  /** Explicit Basic Auth password (auto-generated random secret when omitted). */
  readonly password?: string
  /** Automatically approve all tool permission prompts (`--auto-approve`). */
  readonly autoApprove?: boolean
  /** Extra environment variables for the spawned `pigu serve` process. */
  readonly env?: Readonly<Record<string, string | undefined>>
  /** Startup readiness timeout in milliseconds (default `15_000`). */
  readonly startupTimeoutMs?: number
}

export interface RpcSpawnOptions {
  /** Path to the `pigu` binary (defaults to `PIGU_BIN`, `~/.pigu/bin/pigu`, or `PATH`). */
  readonly bin?: string
  /** Download the standalone `< 6 MB` pure-CLI archive automatically if `pigu` is not found locally. */
  readonly autoDownload?: boolean
  /** Optional custom mirror/base URL for `autoDownload`. */
  readonly downloadBaseUrl?: string
  /** Optional release version tag for `autoDownload` (defaults to `"latest"`). */
  readonly version?: string
  /** Workspace directory (`--dir`). */
  readonly directory?: string
  /** Isolated data directory (`--data-dir`). */
  readonly dataDir?: string
  /** Isolated config directory (`--config-dir`, keeps host `~/.config/pigu` untouched). */
  readonly configDir?: string
  /** Process-wide security ceiling & default tool profile (`"full"`, `"chat"`, or `"none"`). */
  readonly toolProfile?: ToolProfile
  /** Optional default multi-tenant / user isolation namespace (`--namespace`). */
  readonly namespace?: string
  /** Cloud providers configured automatically right after `initialize`. */
  readonly providers?: ReadonlyArray<SdkProviderConfigInput>
  /** Client lifecycle hooks (`beforePrompt`, `afterTurn`, `onToolCall`). */
  readonly hooks?: PiguClientHooks
  /** Automatically approve all tool permission prompts (`--auto-approve`). */
  readonly autoApprove?: boolean
  /** Extra environment variables for the spawned `pigu rpc` process. */
  readonly env?: Readonly<Record<string, string | undefined>>
  /** Default RPC request timeout in milliseconds (default `120_000`). */
  readonly requestTimeoutMs?: number
}

export function isJsonObject(value: JsonValue | undefined): value is JsonObject {
  return value !== null && typeof value === "object" && !Array.isArray(value)
}

export class PiguApiError extends Error {
  readonly status: number
  readonly body: JsonValue | undefined

  constructor(status: number, message: string, body?: JsonValue) {
    super(message)
    this.name = "PiguApiError"
    this.status = status
    this.body = body
  }
}
