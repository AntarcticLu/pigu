import { GlobalRegistrator } from "@happy-dom/global-registrator"
import { afterAll, beforeAll, expect, test } from "bun:test"
import { mermaidSvgDataUrl } from "./markdown-mermaid"

beforeAll(() => GlobalRegistrator.register())

afterAll(() => GlobalRegistrator.unregister())

test("mermaidSvgDataUrl builds a self-contained SVG data URL with padding and resolved colors", () => {
  const diagram = document.createElement("div")
  diagram.style.backgroundColor = "rgb(24, 24, 27)"
  diagram.style.setProperty("--pele-fg", "rgb(244, 244, 245)")
  diagram.style.setProperty("--pele-line", "var(--pele-fg)")
  diagram.innerHTML =
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 40" width="100" height="40" style="max-width: 100%; height: auto;"><path d="M0 0 L100 40"/></svg>'
  document.body.replaceChildren(diagram)

  const svg = diagram.querySelector("svg")!
  const url = mermaidSvgDataUrl(diagram, svg)

  expect(url.startsWith("data:image/svg+xml;charset=utf-8,")).toBe(true)
  const decoded = decodeURIComponent(url.slice("data:image/svg+xml;charset=utf-8,".length))

  expect(decoded).toContain('viewBox="-20 -20 140 80"')
  expect(decoded).toContain('width="280"')
  expect(decoded).toContain('height="160"')
  expect(decoded).toContain('<rect x="-20" y="-20" width="140" height="80" rx="8" fill="rgb(24, 24, 27)"')
  expect(decoded).toContain("--pele-fg: rgb(244, 244, 245)")
  expect(decoded).toContain("--pele-line: rgb(244, 244, 245)")
  expect(decoded).not.toContain("max-width")
})
