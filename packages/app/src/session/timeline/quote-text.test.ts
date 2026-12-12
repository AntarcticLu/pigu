import { afterEach, expect, test } from "bun:test"
import { quoteText } from "./quote-text"

afterEach(() => {
  document.body.replaceChildren()
})

function katexInline(tex: string, visual = tex) {
  return `<span class="katex" style="display: inline; visibility: visible;"><span class="katex-mathml"><math><semantics><mrow>${visual}</mrow><annotation encoding="application/x-tex">${tex}</annotation></semantics></math></span><span class="katex-html" aria-hidden="true">${visual}</span></span>`
}

function katexDisplay(tex: string, visual = tex) {
  return `<span data-component="markdown-math" style="display: block; visibility: visible;"><span data-slot="markdown-math-scroll" style="display: block;"><span class="katex-display" style="display: block; visibility: visible;">${katexInline(tex, visual)}</span></span><div data-slot="markdown-copy-button"><button aria-label="Copy">Copy</button></div></span>`
}

function setupQuoteDom(html: string) {
  const root = document.createElement("div")
  root.style.display = "block"
  root.style.visibility = "visible"
  root.style.userSelect = "text"
  root.innerHTML = html
  root.querySelectorAll("p").forEach((p) => {
    p.style.display = "block"
    p.style.visibility = "visible"
  })
  root.querySelectorAll(".katex-mathml, mrow, math, semantics, annotation, .katex-html, button").forEach((el) => {
    if (el instanceof HTMLElement) el.style.visibility = "visible"
  })
  document.body.replaceChildren(root)

  return root
}

test("quotes inline KaTeX formula without duplicating MathML and annotation text", () => {
  const root = setupQuoteDom(`<p>Formula ${katexInline("E = mc^2", "E=mc2")} works.</p>`)
  const p = root.querySelector("p")!
  const range = document.createRange()
  range.setStart(p.firstChild!, 0)
  range.setEnd(p.lastChild!, p.lastChild!.textContent!.length)

  const quoted = quoteText({
    range,
    start: { node: range.startContainer, offset: range.startOffset },
    end: { node: range.endContainer, offset: range.endOffset },
    backward: false,
  })

  expect(quoted.text).toBe("Formula $E = mc^2$ works.")
})

test("expands partial selection inside .katex-html when quoting", () => {
  const root = setupQuoteDom(`<p>Before ${katexInline("\\alpha + \\beta", "a + b")} after.</p>`)
  const visual = root.querySelector(".katex-html")!.firstChild!
  const range = document.createRange()
  range.setStart(visual, 0)
  range.setEnd(visual, 3)

  const quoted = quoteText({
    range,
    start: { node: range.startContainer, offset: range.startOffset },
    end: { node: range.endContainer, offset: range.endOffset },
    backward: false,
  })

  expect(quoted.text).toBe("$\\alpha + \\beta$")
})

test("quotes display math and mixed paragraphs cleanly", () => {
  const multiline = "a &= 1 \\\\\nb &= 2"

  const root = setupQuoteDom(
    `<div data-timeline-part-id="part_1" style="display: block; visibility: visible;"><p>Lead ${katexInline("x")}</p>${katexDisplay(multiline, "ab")}<p>Tail</p></div>`,
  )

  const part = root.querySelector('[data-timeline-part-id="part_1"]')!
  const range = document.createRange()
  range.selectNodeContents(part)

  const quoted = quoteText({
    range,
    start: { node: range.startContainer, offset: range.startOffset },
    end: { node: range.endContainer, offset: range.endOffset },
    backward: false,
  })

  expect(quoted.text).toBe(`Lead $x$\n$$\n${multiline}\n$$\nTail`)
})
