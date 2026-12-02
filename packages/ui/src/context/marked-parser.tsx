import { codeToHtml, isSupportedLanguage } from "@pierre/highlights"
import katex from "katex"
import type { MarkedExtension, Tokens } from "marked"
import { createMarkdownBase } from "./marked-base"
import { OpenCodeTheme } from "./highlight-theme"

export function createMarkdownParser() {
  return createMarkdownBase().use(markdownMath, markdownCode)
}

const decoder = new TextDecoder()

// The class keeps the fence's own language, even one without a lexer, so the viewer can label it and render Mermaid.
const markdownCode: MarkedExtension = {
  renderer: {
    code(token) {
      const language = (token.lang?.match(/^\S*/)?.[0] ?? "").toLowerCase().replace(/[^\w#+.-]/g, "") || "text"

      const html = decoder.decode(
        codeToHtml(token.text, { lang: isSupportedLanguage(language) ? language : "text", theme: OpenCodeTheme }),
      )

      return html.replace("<code>", `<code class="language-${language}">`) + "\n"
    },
  },
}

// `$$...$$` and `\[...\]` render as display math both inline and across lines.
// `$...$` follows Pandoc's boundaries so prices and shell variables stay text: the opening `$` needs a non-space
// after it, the closing `$` needs a non-space before it and no letter, digit, or underscore after it.
// Single `$...$` and `\(...\)` never span a newline; `\[...\]` stops at the next unescaped `\[` or `\]` and yields to
// escaped Markdown links (`\[label\](url)`).
const inlineDollarMathRegex =
  /\$\$(?!\$)((?:\\[\s\S]|[^\\$]|\$(?!\$))+?)\$\$|\$(?=[^\s$])((?:\\.|[^\\\n$])*?(?:\\\S|[^\s\\$]))\$(?!\w)/y

const inlineParenMathRegex = /^\\\(((?:\\.|[^\\\n])*?)\\\)/

const inlineBracketMathRegex = /^\\\[((?:\\(?![[\]])[\s\S]|[^\\])+?)\\\](?!\()/

const blockDollarMathRegex =
  /^ {0,3}\$\$(?!\$)((?:\\[\s\S]|[^\\$]|\$(?!\$))+?)\$\$[ \t]*(?:\n|$)|^ {0,3}\$(?!\$)[ \t]*\n((?:\\[\s\S]|[^\\])+?)\n {0,3}\$[ \t]*(?:\n|$)/

const blockBracketMathRegex = /^ {0,3}\\\[((?:\\(?![[\]])[\s\S]|[^\\])+?)\\\][ \t]*(?:\n|$)/

const blockMathStartRegex = /\n {0,3}(?:\$\$|\\\[)/

function renderMath(token: Tokens.Generic) {
  return katex.renderToString(token.text, { throwOnError: false, displayMode: token.displayMode })
}

function nextLatexInlineStart(src: string) {
  const paren = src.indexOf("\\(")
  const bracket = src.indexOf("\\[")

  if (paren === -1) return bracket === -1 ? undefined : bracket
  if (bracket === -1) return paren

  return Math.min(paren, bracket)
}

export const markdownMath: MarkedExtension = {
  extensions: [
    {
      name: "inlineDollarKatex",
      level: "inline",
      // marked calls `start` again for every text token with the rest of the paragraph, so it must not try the
      // regex at each `$`; a `$` that fails the tokenizer just stays in the merged text.
      start(src) {
        const index = src.indexOf("$")

        if (index === -1) return

        return index
      },
      tokenizer(src) {
        inlineDollarMathRegex.lastIndex = 0
        const match = inlineDollarMathRegex.exec(src)

        if (!match) return
        const text = (match[1] ?? match[2]).trim()

        if (!text) return

        return {
          type: "inlineDollarKatex",
          raw: match[0],
          text,
          displayMode: match[1] !== undefined,
        }
      },
      renderer: renderMath,
    },
    {
      name: "inlineParenKatex",
      level: "inline",
      start: nextLatexInlineStart,
      tokenizer(src) {
        if (src.startsWith("\\[")) {
          const match = src.match(inlineBracketMathRegex)

          if (!match) return
          const text = match[1].trim()

          if (!text) return

          return {
            type: "inlineParenKatex",
            raw: match[0],
            text,
            displayMode: true,
          }
        }

        const match = src.match(inlineParenMathRegex)

        if (!match) return
        const text = match[1].trim()

        if (!text) return

        return {
          type: "inlineParenKatex",
          raw: match[0],
          text,
          displayMode: false,
        }
      },
      renderer: renderMath,
    },
    {
      name: "blockKatex",
      level: "block",
      start(src) {
        const match = blockMathStartRegex.exec(src)

        if (!match) return

        return match.index + 1
      },
      tokenizer(src) {
        const bracket = src.match(blockBracketMathRegex)

        if (bracket) {
          const text = bracket[1].trim()

          if (!text) return

          return {
            type: "blockKatex",
            raw: bracket[0],
            text,
            displayMode: true,
          }
        }

        const match = src.match(blockDollarMathRegex)

        if (!match) return
        const text = (match[1] ?? match[2]).trim()

        if (!text) return

        return {
          type: "blockKatex",
          raw: match[0],
          text,
          displayMode: match[1] !== undefined,
        }
      },
      renderer: (token) => renderMath(token) + "\n",
    },
  ],
}
