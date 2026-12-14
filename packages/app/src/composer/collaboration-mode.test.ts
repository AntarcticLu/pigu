import { describe, expect, test } from "bun:test"
import { Subagent } from "@opencode/schema/subagent"
import { resolveSessionCollaborationMode } from "./collaboration-mode"

describe("collaboration mode helpers", () => {
  test("reads explicit collaboration mode from session metadata", () => {
    expect(Subagent.readCollaborationMode({ [Subagent.COLLABORATION_MODE_METADATA_KEY]: "single" })).toBe("single")
    expect(Subagent.readCollaborationMode({ [Subagent.COLLABORATION_MODE_METADATA_KEY]: "subagent" })).toBe("subagent")
    expect(Subagent.readCollaborationMode({ [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm" })).toBe("swarm")
    expect(Subagent.readCollaborationMode({ [Subagent.COLLABORATION_MODE_METADATA_KEY]: "invalid" })).toBeUndefined()
    expect(Subagent.readCollaborationMode(undefined)).toBeUndefined()
  })

  test("resolves session mode from explicit metadata or child session history", () => {
    expect(
      resolveSessionCollaborationMode({
        metadata: { [Subagent.COLLABORATION_MODE_METADATA_KEY]: "single" },
        hasChildren: true,
      }),
    ).toBe("single")

    expect(
      resolveSessionCollaborationMode({
        metadata: { [Subagent.COLLABORATION_MODE_METADATA_KEY]: "subagent" },
        hasChildren: false,
      }),
    ).toBe("subagent")

    expect(
      resolveSessionCollaborationMode({
        metadata: { [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm" },
        hasChildren: false,
      }),
    ).toBe("swarm")

    expect(
      resolveSessionCollaborationMode({
        metadata: { [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm" },
        hasChildren: true,
      }),
    ).toBe("swarm")

    expect(
      resolveSessionCollaborationMode({
        metadata: undefined,
        hasChildren: true,
      }),
    ).toBe("subagent")

    expect(
      resolveSessionCollaborationMode({
        metadata: undefined,
        hasChildren: false,
      }),
    ).toBe("single")
  })
})
