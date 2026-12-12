// Chromium's default copy inlines computed styles, so text copied from a dark theme pastes as light text on the
// destination's white page. Copied HTML keeps only semantic markup and lets the destination style it.

const removedSelector = [
  "button",
  "input",
  "textarea",
  "select",
  "script",
  "style",
  "template",
  "svg",
  '[aria-hidden="true"]',
  ".sr-only",
  '[data-slot="markdown-copy-button"]',
].join(", ")

// Ancestors that give a partial selection its meaning, such as a phrase inside bold text or a line inside a code block.
const semanticTags = new Set([
  "A",
  "B",
  "BLOCKQUOTE",
  "CODE",
  "DEL",
  "EM",
  "H1",
  "H2",
  "H3",
  "H4",
  "H5",
  "H6",
  "I",
  "KBD",
  "LI",
  "OL",
  "P",
  "PRE",
  "S",
  "STRONG",
  "TABLE",
  "TBODY",
  "TD",
  "TH",
  "THEAD",
  "TR",
  "UL",
])

const keptAttributes = new Set(["alt", "colspan", "rowspan", "start"])

const linkProtocols = new Set(["http:", "https:", "mailto:"])

const webProtocols = new Set(["http:", "https:"])

function sanitizeAttributes(element: Element) {
  for (const attribute of Array.from(element.attributes)) {
    if (keptAttributes.has(attribute.name)) continue

    if (attribute.name === "href" && element.tagName === "A" && hasProtocol(attribute.value, linkProtocols)) continue

    if (attribute.name === "src" && element.tagName === "IMG" && hasProtocol(attribute.value, webProtocols)) continue
    element.removeAttribute(attribute.name)
  }
}

function hasProtocol(value: string, protocols: Set<string>) {
  return URL.canParse(value) && protocols.has(new URL(value).protocol)
}

export async function writeClipboard(text: string): Promise<boolean> {
  const written = await navigator.clipboard?.writeText(text).then(
    () => true,
    () => false,
  )

  if (written) return true
  // The textarea sits beside the focused element so a focus trap, such as an open menu's, keeps its selection.
  const active = document.activeElement instanceof HTMLElement ? document.activeElement : undefined
  const host = active && active !== document.body ? (active.parentElement ?? document.body) : document.body
  const textarea = document.createElement("textarea")
  textarea.value = text
  textarea.setAttribute("readonly", "")
  textarea.setAttribute("aria-hidden", "true")
  textarea.tabIndex = -1
  textarea.style.position = "fixed"
  textarea.style.opacity = "0"
  textarea.style.pointerEvents = "none"
  host.appendChild(textarea)
  textarea.select()
  const copied = document.execCommand("copy")
  textarea.remove()
  active?.focus({ preventScroll: true })

  return copied
}

export function katexSource(node: Element) {
  const tex = node.querySelector('annotation[encoding="application/x-tex"]')?.textContent?.trim()

  if (!tex) return

  const display = node.classList.contains("katex-display") || !!node.closest(".katex-display")

  return { tex, display }
}

export function formatKatexLatex(tex: string, display: boolean, multiline = false) {
  if (!display) return `$${tex}$`

  if (multiline && tex.includes("\n")) return `$$\n${tex}\n$$`

  return `$$${tex}$$`
}

function katexAncestor(node: Node, root: Element) {
  const element = node instanceof Element ? node : node.parentElement

  if (!element) return
  const match = element.closest(".katex-display") ?? element.closest(".katex")

  if (!match || !root.contains(match)) return

  return match
}

export function expandRangeForKatex(root: Element, range: Range) {
  const expanded = range.cloneRange()
  const start = katexAncestor(expanded.startContainer, root)

  if (start) expanded.setStartBefore(start)
  const end = katexAncestor(expanded.endContainer, root)

  if (end) expanded.setEndAfter(end)

  return expanded
}

function replaceKatexWithLatex(container: Element, multiline: boolean) {
  container.querySelectorAll(".katex-display, .katex").forEach((math) => {
    if (!container.contains(math)) return
    const source = katexSource(math)

    if (!source) return
    math.replaceWith(formatKatexLatex(source.tex, source.display, multiline))
  })
}

export function markdownClipboardHtml(root: Element, range: Range) {
  const expanded = expandRangeForKatex(root, range)
  const ancestor = expanded.commonAncestorContainer
  let content: Node = expanded.cloneContents()

  for (
    let element = ancestor instanceof Element ? ancestor : ancestor.parentElement;
    element && element !== root && root.contains(element);
    element = element.parentElement
  ) {
    if (!semanticTags.has(element.tagName)) continue
    const wrapper = element.cloneNode(false)
    wrapper.appendChild(content)
    content = wrapper
  }

  const container = document.createElement("div")
  container.appendChild(content)
  replaceKatexWithLatex(container, false)
  container.querySelectorAll(removedSelector).forEach((element) => element.remove())
  container.querySelectorAll("*").forEach(sanitizeAttributes)

  return container.innerHTML
}

const inlineElements = new Set([
  "A",
  "ABBR",
  "B",
  "BDI",
  "BDO",
  "BR",
  "CODE",
  "DEL",
  "DFN",
  "EM",
  "I",
  "KBD",
  "MARK",
  "Q",
  "S",
  "SAMP",
  "SMALL",
  "SPAN",
  "STRONG",
  "SUB",
  "SUP",
  "TIME",
  "U",
  "VAR",
])

function isDisplayMathElement(element: Element) {
  return (
    element.getAttribute("data-component") === "markdown-math" ||
    element.getAttribute("data-slot") === "markdown-math-scroll" ||
    element.classList.contains("katex-display")
  )
}

function isBlockElement(element: Element) {
  return !inlineElements.has(element.tagName) || isDisplayMathElement(element)
}

function inlinePlainText(node: Node): string {
  if (node instanceof Text) return node.data

  if (!(node instanceof Element)) return ""

  if (node.tagName === "BR") return "\n"

  return Array.from(node.childNodes).map(inlinePlainText).join("")
}

function elementPlainText(element: Element): string {
  if (element.tagName === "PRE") return (element.textContent ?? "").replace(/\n+$/, "")

  if (element instanceof HTMLTableElement) return markdownTableText(element)

  if (element.tagName === "HR") return ""

  const separator = element.tagName === "UL" || element.tagName === "OL" ? "\n" : "\n\n"

  return containerPlainText(element, separator)
}

function containerPlainText(container: ParentNode, blockSeparator: string): string {
  const children = Array.from(container.childNodes)
  const hasBlock = children.some((child) => child instanceof Element && isBlockElement(child))

  if (!hasBlock) return children.map(inlinePlainText).join("")

  const blocks: string[] = []
  let inline = ""

  const flushInline = () => {
    const trimmed = inline.replace(/^[ \t\n]+|[ \t\n]+$/g, "")
    inline = ""

    if (trimmed) blocks.push(trimmed)
  }

  for (const child of children) {
    if (child instanceof Text) {
      if (/^\s*\n\s*$/.test(child.data)) continue
      inline += child.data
      continue
    }

    if (!(child instanceof Element)) continue

    if (!isBlockElement(child)) {
      inline += inlinePlainText(child)
      continue
    }

    flushInline()
    const block = elementPlainText(child)

    if (block) blocks.push(block)
  }

  flushInline()

  return blocks.join(blockSeparator)
}

export function markdownClipboardText(root: Element, ranges: Range[], fallbackText: string) {
  const fragments = ranges.map((range) => {
    const container = document.createElement("div")
    container.appendChild(expandRangeForKatex(root, range).cloneContents())

    return container
  })

  if (!fragments.some((fragment) => fragment.querySelector(".katex, .katex-display"))) return fallbackText

  return fragments
    .flatMap((fragment) => {
      replaceKatexWithLatex(fragment, true)
      fragment.querySelectorAll(removedSelector).forEach((element) => element.remove())
      const text = containerPlainText(fragment, "\n\n")

      return text.length > 0 ? [text] : []
    })
    .join("\n\n")
}

export async function copyMarkdownMath(math: Element): Promise<boolean> {
  const source = katexSource(math)

  if (!source) return false

  return writeClipboard(formatKatexLatex(source.tex, true, true))
}

function tableCellText(cell: Element) {
  const clone = cell.cloneNode(true)

  if (!(clone instanceof Element)) return (cell.textContent ?? "").trim()

  replaceKatexWithLatex(clone, false)
  clone.querySelectorAll(removedSelector).forEach((element) => element.remove())

  return (clone.textContent ?? "").replace(/\s*\n\s*/g, " ").trim()
}

export function markdownTableText(table: HTMLTableElement) {
  return Array.from(table.querySelectorAll("tr"))
    .map((row) =>
      Array.from(row.children)
        .filter((cell) => cell.tagName === "TH" || cell.tagName === "TD")
        .map(tableCellText)
        .join("\t"),
    )
    .filter((line) => line.length > 0)
    .join("\n")
}

export function markdownTableHtml(root: Element, table: HTMLTableElement) {
  const range = document.createRange()
  range.selectNode(table)

  return markdownClipboardHtml(root, range)
}

export async function copyMarkdownTable(root: Element, table: HTMLTableElement) {
  const text = markdownTableText(table)

  if (!text) return false
  const clipboard = navigator?.clipboard
  const html = `<meta charset="utf-8">${markdownTableHtml(root, table)}`

  if (clipboard?.write && typeof ClipboardItem !== "undefined") {
    return clipboard
      .write([
        new ClipboardItem({
          "text/plain": new Blob([text], { type: "text/plain" }),
          "text/html": new Blob([html], { type: "text/html" }),
        }),
      ])
      .then(
        () => true,
        () => writeClipboard(text),
      )
  }

  return writeClipboard(text)
}
