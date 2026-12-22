import path from "node:path"
import { defineConfig, type Plugin } from "vite"
import appPlugin from "@opencode/app/vite"

const electronIpcClientPath = path.resolve(import.meta.dirname, "../desktop/src/renderer/ipc-client.ts")
const tauriIpcClientPath = path.resolve(import.meta.dirname, "src/ipc-client.ts")

function tauriIpcBridgePlugin(): Plugin {
  return {
    name: "pigu-tauri:ipc-bridge",
    enforce: "pre",
    resolveId(source, importer) {
      if (!importer) return undefined
      if (source !== "./ipc-client" && source !== "./ipc-client.ts") return undefined
      const resolved = path.resolve(path.dirname(importer), source.endsWith(".ts") ? source : `${source}.ts`)
      if (resolved === electronIpcClientPath) return tauriIpcClientPath
      return undefined
    },
  }
}

export default defineConfig(({ command }) => ({
  root: "src",
  publicDir: "../../app/public",
  define: {
    "import.meta.env.OPENCODE_VERSION": JSON.stringify(process.env.OPENCODE_VERSION ?? "1.1.0-tauri"),
    "import.meta.env.VITE_OPENCODE_CHANNEL": JSON.stringify(process.env.OPENCODE_CHANNEL ?? "dev"),
    "import.meta.env.OPENCODE_COMMIT": "undefined",
    "import.meta.env.OPENCODE_BETA_NOTES": "undefined",
    "import.meta.env.OPENCODE_TEST_ONBOARDING": "false",
  },
  plugins: [tauriIpcBridgePlugin(), appPlugin],
  server: {
    host: "127.0.0.1",
    port: 1420,
    strictPort: true,
    fs: {
      allow: [path.resolve(import.meta.dirname, "../..")],
    },
  },
  build: {
    outDir: process.env.PIGU_TAURI_DIST_DIR || "../dist",
    emptyOutDir: true,
    minify: command === "build",
    sourcemap: false,
    rollupOptions: {
      input: {
        main: path.resolve(import.meta.dirname, "src/index.html"),
      },
    },
  },
}))
