import { GlobalRegistrator } from "@happy-dom/global-registrator"
import { afterAll, beforeAll, expect, test } from "bun:test"
import {
  copyMarkdownMath,
  copyMarkdownTable,
  markdownClipboardHtml,
  markdownClipboardText,
  markdownTableHtml,
  markdownTableText,
  writeClipboard,
} from "./markdown-clipboard"

beforeAll(() => GlobalRegistrator.register())

afterAll(() => GlobalRegistrator.unregister())

function markdownRoot(html: string) {
  const root = document.createElement("div")
  root.setAttribute("data-component", "markdown")
  root.innerHTML = html
  document.body.replaceChildren(root)

  return root
}

function rangeOver(node: Node) {
  const range = document.createRange()
  range.selectNodeContents(node)

  return range
}

test("keeps semantic structure without colours, classes, or layout attributes", () => {
  const root = markdownRoot(
    [
      '<div data-markdown-block="" style="display: contents">',
      '<h2 class="heading" style="color: rgb(237, 237, 237)">Title</h2>',
      '<p style="color: white">Some <strong>bold</strong>, <em>italic</em> and <code data-inline-code-kind="path">src/app.ts</code>.</p>',
      '<ol start="3"><li>three</li><li>four</li></ol>',
      '<table><thead><tr><th style="text-align: left">A</th></tr></thead><tbody><tr><td colspan="2">1</td></tr></tbody></table>',
      "<blockquote><p>quoted</p></blockquote>",
      "</div>",
    ].join(""),
  )

  expect(markdownClipboardHtml(root, rangeOver(root))).toBe(
    [
      "<div>",
      "<h2>Title</h2>",
      "<p>Some <strong>bold</strong>, <em>italic</em> and <code>src/app.ts</code>.</p>",
      '<ol start="3"><li>three</li><li>four</li></ol>',
      '<table><thead><tr><th>A</th></tr></thead><tbody><tr><td colspan="2">1</td></tr></tbody></table>',
      "<blockquote><p>quoted</p></blockquote>",
      "</div>",
    ].join(""),
  )
})

test("strips syntax highlight colours and the copy button from code blocks", () => {
  const root = markdownRoot(
    [
      '<div data-component="markdown-code" data-language="ts">',
      '<pre class="highlights"><code class="language-ts">',
      '<span style="color: #c678dd">const</span><span style="color: #e5c07b"> a</span>',
      "</code></pre>",
      '<div data-slot="markdown-copy-button"><button aria-label="Copy"><svg></svg></button></div>',
      "</div>",
    ].join(""),
  )

  expect(markdownClipboardHtml(root, rangeOver(root))).toBe(
    "<div><pre><code><span>const</span><span> a</span></code></pre></div>",
  )
})

test("wraps a partial selection in its semantic ancestors", () => {
  const root = markdownRoot(
    '<ul><li>item <strong class="x">very bold</strong></li></ul><pre><code><span style="color: red">let x</span></code></pre>',
  )

  const bold = root.querySelector("strong")!.firstChild!
  const token = root.querySelector("pre span")!.firstChild!
  const boldRange = document.createRange()
  boldRange.setStart(bold, 5)
  boldRange.setEnd(bold, 9)
  const codeRange = document.createRange()
  codeRange.setStart(token, 0)
  codeRange.setEnd(token, 3)

  expect(markdownClipboardHtml(root, boldRange)).toBe("<ul><li><strong>bold</strong></li></ul>")
  expect(markdownClipboardHtml(root, codeRange)).toBe("<pre><code>let</code></pre>")
})

test("keeps web links and drops local paths, scripts, and decorative icons", () => {
  const root = markdownRoot(
    [
      '<p><a class="external-link" target="_blank" href="https://opencode.ai/docs">',
      '<span class="markdown-link-favicon" aria-hidden="true"><img src="https://example.com/icon.png"></span>docs</a> ',
      '<a href="javascript:alert(1)">bad</a> <a href="mailto:help@example.com">mail</a> ',
      '<a data-local-link="src/app.ts" href="src/app.ts">app</a> ',
      '<img src="https://example.com/chart.png" alt="chart" width="20"> <img src="blob:local" alt="local">',
      '<span class="sr-only">hidden</span></p>',
    ].join(""),
  )

  expect(markdownClipboardHtml(root, rangeOver(root))).toBe(
    [
      '<p><a href="https://opencode.ai/docs">docs</a> ',
      '<a>bad</a> <a href="mailto:help@example.com">mail</a> ',
      "<a>app</a> ",
      '<img src="https://example.com/chart.png" alt="chart"> <img alt="local">',
      "</p>",
    ].join(""),
  )
})

test("formats Markdown tables as TSV text and clean HTML without duplicating KaTeX glyphs", () => {
  const root = markdownRoot(
    [
      '<div data-component="markdown-table">',
      '<div data-slot="markdown-table-scroll">',
      "<table>",
      '<thead><tr><th style="text-align: left">Model</th><th>Complexity</th></tr></thead>',
      "<tbody>",
      '<tr><td><strong>Node2Vec</strong></td><td><span class="katex"><span class="katex-mathml"><math><semantics><mrow><mi>O</mi><mo>(</mo><mi>V</mi><mo>)</mo></mrow><annotation encoding="application/x-tex">O(V)</annotation></semantics></math></span><span class="katex-html" aria-hidden="true">O(V)</span></span></td></tr>',
      '<tr><td><code>DeepWalk</code></td><td colspan="1">Linear</td></tr>',
      "</tbody>",
      "</table>",
      "</div>",
      '<div data-slot="markdown-copy-button"><button aria-label="Copy"><svg></svg></button></div>',
      "</div>",
    ].join(""),
  )

  const table = root.querySelector("table")!
  expect(markdownTableText(table)).toBe(["Model\tComplexity", "Node2Vec\t$O(V)$", "DeepWalk\tLinear"].join("\n"))
  expect(markdownTableHtml(root, table)).toBe(
    [
      "<table>",
      "<thead><tr><th>Model</th><th>Complexity</th></tr></thead>",
      "<tbody>",
      "<tr><td><strong>Node2Vec</strong></td><td>$O(V)$</td></tr>",
      '<tr><td><code>DeepWalk</code></td><td colspan="1">Linear</td></tr>',
      "</tbody>",
      "</table>",
    ].join(""),
  )
})

function katexInlineHtml(tex: string, visual = tex) {
  return `<span class="katex"><span class="katex-mathml"><math><semantics><mrow>${visual}</mrow><annotation encoding="application/x-tex">${tex}</annotation></semantics></math></span><span class="katex-html" aria-hidden="true">${visual}</span></span>`
}

function katexDisplayHtml(tex: string, visual = tex) {
  return `<span data-component="markdown-math"><span data-slot="markdown-math-scroll"><span class="katex-display">${katexInlineHtml(tex, visual)}</span></span><div data-slot="markdown-copy-button"><button aria-label="Copy"><svg></svg></button></div></span>`
}

test("copies inline KaTeX formulas as clean LaTeX in text and HTML", () => {
  const root = markdownRoot(`<p>Energy ${katexInlineHtml("E = mc^2", "E=mc2")} holds.</p>`)
  const range = rangeOver(root)

  expect(markdownClipboardText(root, [range], "duplicated")).toBe("Energy $E = mc^2$ holds.")
  expect(markdownClipboardHtml(root, range)).toBe("<p>Energy $E = mc^2$ holds.</p>")
})

test("expands partial selection inside .katex-html to the whole formula", () => {
  const root = markdownRoot(`<p>Before ${katexInlineHtml("\\frac{a}{b}", "a b")} after.</p>`)
  const visual = root.querySelector(".katex-html")!.firstChild!
  const range = document.createRange()
  range.setStart(visual, 0)
  range.setEnd(visual, 2)

  expect(markdownClipboardText(root, [range], "a ")).toBe("$\\frac{a}{b}$")
  expect(markdownClipboardHtml(root, range)).toBe("<p>$\\frac{a}{b}$</p>")
})

test("copies single-line and multiline display math blocks with $$ delimiters", () => {
  const singleRoot = markdownRoot(katexDisplayHtml("x^2 + y^2", "x2 + y2"))
  const singleVisual = singleRoot.querySelector(".katex-html")!.firstChild!
  const singleRange = document.createRange()
  singleRange.setStart(singleVisual, 0)
  singleRange.setEnd(singleVisual, 2)

  expect(markdownClipboardText(singleRoot, [singleRange], "x2")).toBe("$$x^2 + y^2$$")
  expect(markdownClipboardHtml(singleRoot, singleRange)).toBe("$$x^2 + y^2$$")

  const multilineTex = "\\begin{aligned}\na &= 1 \\\\\nb &= 2\n\\end{aligned}"
  const multiRoot = markdownRoot(katexDisplayHtml(multilineTex, "a=1 b=2"))

  expect(markdownClipboardText(multiRoot, [rangeOver(multiRoot)], "fallback")).toBe(`$$\n${multilineTex}\n$$`)
})

test("preserves block boundaries when copying mixed prose, math, lists, and code", () => {
  const root = markdownRoot(
    [
      '<div data-markdown-block="" style="display: contents">',
      `<p>Intro ${katexInlineHtml("a")}</p>`,
      "\n",
      katexDisplayHtml("x = 1"),
      "\n",
      "<ul>\n<li>one</li>\n",
      `<li>two ${katexInlineHtml("b")}</li>\n</ul>`,
      "\n",
      '<div data-component="markdown-code"><pre><code>const z = 3</code></pre><div data-slot="markdown-copy-button"><button><svg></svg></button></div></div>',
      "</div>",
    ].join(""),
  )

  expect(markdownClipboardText(root, [rangeOver(root)], "fallback")).toBe(
    ["Intro $a$", "", "$$x = 1$$", "", "one\ntwo $b$", "", "const z = 3"].join("\n"),
  )
})

test("keeps native fallback text when no KaTeX formula is selected", () => {
  const root = markdownRoot("<p>Plain <strong>text</strong></p>")

  expect(markdownClipboardText(root, [rangeOver(root)], "Plain text")).toBe("Plain text")
})

test("copyMarkdownMath and writeClipboard fall back to execCommand when navigator.clipboard is unavailable", async () => {
  const multilineTex = "a = 1 \\\\\nb = 2"

  const root = markdownRoot(
    [
      katexDisplayHtml(multilineTex, "a=1 b=2"),
      "<table><thead><tr><th>K</th></tr></thead><tbody><tr><td>V</td></tr></tbody></table>",
    ].join(""),
  )

  const math = root.querySelector(".katex-display")!
  const table = root.querySelector("table")!
  const originalClipboard = navigator.clipboard
  const originalExec = document.execCommand
  const clipboardDescriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  const execDescriptor = Object.getOwnPropertyDescriptor(document, "execCommand")
  const captured: string[] = []

  Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined })
  Object.defineProperty(document, "execCommand", {
    configurable: true,
    value: (command: string) => {
      if (command !== "copy") return false
      const textarea = document.body.querySelector("textarea")

      if (!(textarea instanceof HTMLTextAreaElement)) return false
      captured.push(textarea.value)

      return true
    },
  })

  try {
    expect(await copyMarkdownMath(math)).toBe(true)
    expect(await writeClipboard("hello lan")).toBe(true)
    expect(await copyMarkdownTable(root, table)).toBe(true)
    expect(captured).toEqual([`$$\n${multilineTex}\n$$`, "hello lan", "K\nV"])
  } finally {
    Object.defineProperty(navigator, "clipboard", clipboardDescriptor ?? { configurable: true, value: originalClipboard })
    Object.defineProperty(document, "execCommand", execDescriptor ?? { configurable: true, value: originalExec })
  }
})
