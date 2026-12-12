import { useDialog } from "@opencode/ui/context/dialog"
import { useI18n } from "@opencode/ui/context/i18n"
import { ImagePreview } from "@opencode/ui/image-preview"
import { mermaidSvgDataUrl } from "./markdown-mermaid"

export function createImagePreview() {
  const dialog = useDialog()
  const i18n = useI18n()

  const open = (event: MouseEvent | KeyboardEvent) => {
    const image = event.currentTarget

    if (!(image instanceof HTMLImageElement)) return
    const src = image.currentSrc || image.getAttribute("src")

    if (!src) return
    const alt = image.alt || i18n.t("ui.imagePreview.alt")
    event.preventDefault()
    event.stopPropagation()
    dialog.show(() => <ImagePreview src={src} alt={alt} origin={image} />)
  }

  return (root: HTMLElement) => {
    root.querySelectorAll<HTMLImageElement>("img:not([data-markdown-favicon])").forEach((image) => {
      image.setAttribute("role", "button")
      image.setAttribute("aria-haspopup", "dialog")
      image.setAttribute("aria-label", image.alt || i18n.t("ui.imagePreview.alt"))
      image.tabIndex = 0
      image.onclick = open
      image.onkeydown = (event) => {
        if (event.key !== "Enter" && event.key !== " ") return
        open(event)
      }
    })
  }
}

export function createMermaidPreview() {
  const dialog = useDialog()
  const i18n = useI18n()

  const open = (diagram: HTMLElement) => {
    const svg = diagram.querySelector("svg")

    if (!(svg instanceof SVGSVGElement)) return
    const src = mermaidSvgDataUrl(diagram, svg)

    if (!src) return
    const alt = diagram.getAttribute("aria-label") || i18n.t("ui.imagePreview.alt")
    dialog.show(() => <ImagePreview src={src} alt={alt} origin={diagram} />)
  }

  return (root: HTMLElement) => {
    const handleClick = (event: MouseEvent) => {
      if (event.defaultPrevented || event.button !== 0) return
      const target = event.target

      if (!(target instanceof Element)) return

      if (target.closest('a, button, [data-slot="markdown-copy-button"], [data-slot="markdown-code-actions"]')) return
      const diagram = target.closest('[data-component="markdown-mermaid"]')

      if (!(diagram instanceof HTMLElement) || !root.contains(diagram)) return
      const selection = window.getSelection()

      if (selection && !selection.isCollapsed && diagram.contains(selection.anchorNode)) return
      event.preventDefault()
      event.stopPropagation()
      open(diagram)
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || (event.key !== "Enter" && event.key !== " ")) return
      const target = event.target

      if (!(target instanceof HTMLElement)) return

      if (target.closest('a, button, [data-slot="markdown-copy-button"], [data-slot="markdown-code-actions"]')) return
      const diagram = target.closest('[data-component="markdown-mermaid"]')

      if (!(diagram instanceof HTMLElement) || !root.contains(diagram)) return
      event.preventDefault()
      event.stopPropagation()
      open(diagram)
    }

    root.addEventListener("click", handleClick)
    root.addEventListener("keydown", handleKeyDown)

    return () => {
      root.removeEventListener("click", handleClick)
      root.removeEventListener("keydown", handleKeyDown)
    }
  }
}
