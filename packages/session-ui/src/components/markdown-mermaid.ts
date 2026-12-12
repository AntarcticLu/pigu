let sequence = 0

export async function renderMermaidSvg(source: string) {
  const pele = await import("pele/lazy")

  if (!pele.detectType(source)) return

  const result = await pele.renderAsync(source, {
    idPrefix: `markdown-mermaid-${sequence++}-`,
    // Pele sizes boxes from measured label widths, so it must measure the font the CSS applies.
    fontFamily: getComputedStyle(document.documentElement).getPropertyValue("--font-family-sans"),
    fontSize: 14,
    images: false,
    linkRel: "noopener noreferrer",
  })

  return result.svg
}

const peleCustomProperties = [
  "--pele-bg",
  "--pele-fg",
  "--pele-muted",
  "--pele-line",
  "--pele-surface",
  "--pele-surface-alt",
  "--pele-border",
  "--pele-accent",
  "--pele-critical",
  "--pele-error",
  "--pele-font",
  "--pele-font-mono",
  "--pele-radius",
] as const

export function mermaidSvgDataUrl(diagram: HTMLElement, svg: SVGSVGElement) {
  const cloned = svg.cloneNode(true)

  if (!(cloned instanceof SVGSVGElement)) return ""
  cloned.setAttribute("xmlns", "http://www.w3.org/2000/svg")

  const computed = getComputedStyle(diagram)

  if (computed.colorScheme) cloned.style.colorScheme = computed.colorScheme

  for (const name of peleCustomProperties) {
    const raw = computed.getPropertyValue(name).trim()

    if (!raw) continue
    const resolved = resolveCssValue(computed, raw)

    if (resolved) cloned.style.setProperty(name, resolved)
  }

  const box = parseViewBox(cloned.getAttribute("viewBox")) ?? {
    x: 0,
    y: 0,
    width: parseDimension(cloned.getAttribute("width")) ?? (svg.getBoundingClientRect().width || 300),
    height: parseDimension(cloned.getAttribute("height")) ?? (svg.getBoundingClientRect().height || 150),
  }

  const pad = 20
  const vx = box.x - pad
  const vy = box.y - pad
  const vw = box.width + pad * 2
  const vh = box.height + pad * 2
  cloned.setAttribute("viewBox", `${vx} ${vy} ${vw} ${vh}`)
  cloned.setAttribute("width", String(Math.round(vw * 2)))
  cloned.setAttribute("height", String(Math.round(vh * 2)))
  cloned.style.removeProperty("max-width")
  cloned.style.removeProperty("height")

  const bg = computed.backgroundColor

  const fill =
    (bg && bg !== "rgba(0, 0, 0, 0)" && bg !== "transparent" ? bg : undefined) ||
    resolveCssValue(computed, computed.getPropertyValue("--pele-bg").trim()) ||
    "#ffffff"

  const rect = svg.ownerDocument.createElementNS("http://www.w3.org/2000/svg", "rect")
  rect.setAttribute("x", String(vx))
  rect.setAttribute("y", String(vy))
  rect.setAttribute("width", String(vw))
  rect.setAttribute("height", String(vh))
  rect.setAttribute("rx", "8")
  rect.setAttribute("fill", fill)
  cloned.insertBefore(rect, cloned.firstChild)

  const xml = new XMLSerializer().serializeToString(cloned)

  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(xml)}`
}

function resolveCssValue(computed: CSSStyleDeclaration, raw: string, seen = new Set<string>()): string {
  return raw.replace(/var\((--[^,)]+)(?:,\s*([^)]+))?\)/g, (full, name: string, fallback?: string) => {
    if (seen.has(name)) return fallback?.trim() ?? full
    seen.add(name)
    const resolved = computed.getPropertyValue(name).trim()
    const next = resolved ? resolveCssValue(computed, resolved, seen) : (fallback?.trim() ?? full)
    seen.delete(name)

    return next
  })
}

function parseViewBox(raw: string | null) {
  if (!raw) return

  const parts = raw
    .trim()
    .split(/[\s,]+/)
    .map(Number)

  if (parts.length !== 4 || parts.some((value) => !Number.isFinite(value)) || parts[2]! <= 0 || parts[3]! <= 0) return

  return { x: parts[0]!, y: parts[1]!, width: parts[2]!, height: parts[3]! }
}

function parseDimension(raw: string | null) {
  if (!raw) return
  const value = Number.parseFloat(raw)

  if (!Number.isFinite(value) || value <= 0) return

  return value
}
