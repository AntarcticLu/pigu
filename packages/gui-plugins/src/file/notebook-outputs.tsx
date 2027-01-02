import { For, Show } from "solid-js"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Markdown } from "@opencode/session-ui/markdown"
import { joinMultiline, stripAnsi, type NotebookOutput } from "./notebook-model"

function buildHtmlOutputDocument(snippet: string): string {
  return `<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<meta name="color-scheme" content="light dark" />
<style>
  :root { color-scheme: light dark; }
  html, body {
    margin: 0;
    padding: 8px 10px;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    font-size: 12.5px;
    line-height: 1.45;
    background: transparent;
    color: CanvasText;
    overflow-x: auto;
  }
  table {
    border-collapse: collapse;
    font-variant-numeric: tabular-nums;
    font-size: 12px;
  }
  th, td {
    border: 1px solid color-mix(in srgb, CanvasText 16%, transparent);
    padding: 4px 8px;
    text-align: left;
    white-space: nowrap;
  }
  thead th {
    background: color-mix(in srgb, CanvasText 6%, transparent);
    font-weight: 600;
  }
  tbody tr:nth-child(even) {
    background: color-mix(in srgb, CanvasText 3%, transparent);
  }
  img, svg { max-width: 100%; height: auto; }
</style>
</head>
<body>${snippet}</body>
</html>`
}

function estimateHtmlOutputHeight(html: string): number {
  const rows = (html.match(/<tr\b/gi) ?? []).length

  if (rows > 0) return Math.min(440, Math.max(96, 56 + rows * 28))

  const lines = html.split("\n").length

  return Math.min(400, Math.max(96, 48 + lines * 18))
}

function mimeValue(data: Readonly<Record<string, string | readonly string[]>>, key: string): string | undefined {
  const raw = data[key]

  if (raw === undefined) return undefined

  const joined = joinMultiline(raw)

  return joined.length > 0 ? joined : undefined
}

function svgToDataUrl(svg: string): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`
}

export function NotebookOutputs(props: {
  outputs: readonly NotebookOutput[]
  askAiFixLabel: string
  onAskAiFix: (output: NotebookOutput) => void
}) {
  return (
    <div data-slot="notebook-outputs">
      <For each={props.outputs}>
        {(output) => (
          <NotebookOutputItem output={output} askAiFixLabel={props.askAiFixLabel} onAskAiFix={props.onAskAiFix} />
        )}
      </For>
    </div>
  )
}

function NotebookOutputItem(props: {
  output: NotebookOutput
  askAiFixLabel: string
  onAskAiFix: (output: NotebookOutput) => void
}) {
  const out = () => props.output

  if (out().output_type === "stream") {
    const stream = out() as { readonly name?: string; readonly text?: string | readonly string[] }
    const text = stripAnsi(joinMultiline(stream.text))

    return (
      <pre data-slot="notebook-output-stream" data-stream={stream.name === "stderr" ? "stderr" : "stdout"}>
        {text}
      </pre>
    )
  }

  if (out().output_type === "error") {
    const err = out() as {
      readonly ename?: string
      readonly evalue?: string
      readonly traceback?: readonly string[]
    }
    const title = [err.ename || "Error", err.evalue].filter(Boolean).join(": ")
    const trace = Array.isArray(err.traceback) ? err.traceback.map((line) => stripAnsi(String(line))).join("\n") : ""

    return (
      <div data-slot="notebook-output-error" role="alert">
        <div data-slot="notebook-output-error-head">
          <span data-slot="notebook-output-error-title">
            <Icon name="outline-hexagonal-warning" size="small" />
            <span>{title}</span>
          </span>
          <Button size="small" variant="outline" onClick={() => props.onAskAiFix(out())}>
            <Icon name="outline-quote" size="small" />
            <span>{props.askAiFixLabel}</span>
          </Button>
        </div>
        <Show when={trace.trim().length > 0}>
          <pre data-slot="notebook-output-error-trace">{trace}</pre>
        </Show>
      </div>
    )
  }

  if (out().output_type === "display_data" || out().output_type === "execute_result") {
    const bundle = (out() as { readonly data?: Readonly<Record<string, string | readonly string[]>> }).data

    if (!bundle || typeof bundle !== "object") return null

    const png = mimeValue(bundle, "image/png")

    if (png) {
      return (
        <div data-slot="notebook-output-image-wrap">
          <img
            data-slot="notebook-output-image"
            src={`data:image/png;base64,${png.replace(/\s+/g, "")}`}
            alt="Notebook output"
          />
        </div>
      )
    }

    const jpeg = mimeValue(bundle, "image/jpeg")

    if (jpeg) {
      return (
        <div data-slot="notebook-output-image-wrap">
          <img
            data-slot="notebook-output-image"
            src={`data:image/jpeg;base64,${jpeg.replace(/\s+/g, "")}`}
            alt="Notebook output"
          />
        </div>
      )
    }

    const svg = mimeValue(bundle, "image/svg+xml")

    if (svg) {
      return (
        <div data-slot="notebook-output-image-wrap">
          <img data-slot="notebook-output-image" src={svgToDataUrl(svg)} alt="Notebook SVG output" />
        </div>
      )
    }

    const html = mimeValue(bundle, "text/html")

    if (html) {
      return (
        <iframe
          data-slot="notebook-output-html"
          title="Notebook HTML output"
          sandbox=""
          referrerPolicy="no-referrer"
          srcdoc={buildHtmlOutputDocument(html)}
          style={{ height: `${estimateHtmlOutputHeight(html)}px` }}
        />
      )
    }

    const md = mimeValue(bundle, "text/markdown") ?? mimeValue(bundle, "text/latex")

    if (md) {
      return <Markdown text={md} />
    }

    const plain = mimeValue(bundle, "text/plain")

    if (plain !== undefined) {
      return (
        <pre data-slot="notebook-output-stream" data-stream="stdout">
          {stripAnsi(plain)}
        </pre>
      )
    }
  }

  return null
}
