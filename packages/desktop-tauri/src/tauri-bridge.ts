import { invoke } from "@tauri-apps/api/core"
import { listen } from "@tauri-apps/api/event"

export const tauriBridge = {
  invoke,
  listen,
}
