import { expect, story } from "../../stories/playwright/story"

story("fills the grouped side-panel height, scrolls tall HTML content, and adapts on window resize", async ({
  mount,
  page,
}) => {
  await page.setViewportSize({ width: 1024, height: 720 })
  await mount("plugins-sandbox--html-tall")
  await page.evaluate(() => document.fonts.ready.then(() => undefined))

  const tabpanel = page.locator('[role="tabpanel"][data-slot="tabs-content"]')
  const frame = page.locator('[data-slot="sandbox-panel"] iframe')
  await expect(frame).toBeVisible()

  const panelBox = await tabpanel.boundingBox()
  const frameBox = await frame.boundingBox()
  expect(panelBox).not.toBeNull()
  expect(frameBox).not.toBeNull()
  // Viewport 720px - 40px top tabs bar = 680px tabpanel; minus 40px sandbox toolbar = 640px iframe (never 150px).
  expect(frameBox!.height).toBeGreaterThan(500)
  expect(Math.abs(frameBox!.height - (panelBox!.height - 40))).toBeLessThanOrEqual(2)

  const contentFrame = page.frameLocator('[data-slot="sandbox-panel"] iframe')
  await expect(contentFrame.locator("#bottom-marker")).toHaveText("Bottom Reached")

  const scrolledY = await contentFrame.locator("#bottom-marker").evaluate((el) => {
    el.scrollIntoView()
    return window.scrollY
  })
  expect(scrolledY).toBeGreaterThan(1000)

  await page.setViewportSize({ width: 1024, height: 900 })
  await expect
    .poll(async () => (await frame.boundingBox())?.height ?? 0)
    .toBeGreaterThan(780)
})

story("fills the grouped side-panel height and scrolls tall React TSX content", async ({ mount, page }) => {
  // Stub external sandbox CDN scripts so the TSX preview runs deterministically offline in CI.
  await page.route("https://cdn.tailwindcss.com/**", (route) =>
    route.fulfill({ contentType: "application/javascript", body: "" }),
  )
  await page.route("https://unpkg.com/@babel/standalone*/**", (route) =>
    route.fulfill({
      contentType: "application/javascript",
      body: `window.Babel = {
        transform: function() {
          return {
            code: 'export default function TallDashboard() { return React.createElement("div", null, React.createElement("div", { style: { height: "2020px" } }, "React TSX Top"), React.createElement("footer", { id: "tsx-bottom-marker" }, "TSX Bottom Reached")); }'
          };
        }
      };`,
    }),
  )
  await page.route("https://esm.sh/react@18.3.1", (route) =>
    route.fulfill({
      contentType: "application/javascript",
      body: `const React = {
        Component: function Component(props) { this.props = props; },
        createElement: function(tag, props) {
          const children = Array.prototype.slice.call(arguments, 2);
          return { tag, props: props || {}, children };
        },
        useState: function(v) { return [v, function(){}]; },
        useEffect: function(){},
        useMemo: function(fn){ return fn(); },
        useCallback: function(fn){ return fn; },
        useRef: function(v){ return { current: v }; },
        useReducer: function(_r, v){ return [v, function(){}]; },
        useContext: function(){ return undefined; },
        createContext: function(){ return {}; },
        Fragment: "fragment"
      };
      export default React;
      export const { useState, useEffect, useMemo, useCallback, useRef, useReducer, useContext, createContext, Fragment } = React;`,
    }),
  )
  await page.route("https://esm.sh/react-dom@18.3.1/client", (route) =>
    route.fulfill({
      contentType: "application/javascript",
      body: `function mountNode(vnode) {
        if (vnode == null || typeof vnode === "boolean") return document.createTextNode("");
        if (typeof vnode === "string" || typeof vnode === "number") return document.createTextNode(String(vnode));
        if (typeof vnode.tag === "function") {
          if (vnode.tag.prototype && typeof vnode.tag.prototype.render === "function") {
            const inst = new vnode.tag(Object.assign({}, vnode.props, { children: vnode.children }));
            return mountNode(inst.render());
          }
          return mountNode(vnode.tag(vnode.props));
        }
        if (Array.isArray(vnode)) {
          const frag = document.createDocumentFragment();
          vnode.forEach((child) => frag.appendChild(mountNode(child)));
          return frag;
        }
        const el = document.createElement(vnode.tag === "fragment" ? "div" : vnode.tag);
        const props = vnode.props || {};
        Object.keys(props).forEach((k) => {
          if (k === "style" && props.style) Object.assign(el.style, props.style);
          else if (k === "id") el.id = props.id;
        });
        (vnode.children || []).forEach((child) => el.appendChild(mountNode(child)));
        return el;
      }
      export function createRoot(container) {
        return { render(vnode) { container.replaceChildren(mountNode(vnode)); } };
      }`,
    }),
  )

  await page.setViewportSize({ width: 1024, height: 720 })
  await mount("plugins-sandbox--tsx-tall")
  await page.evaluate(() => document.fonts.ready.then(() => undefined))

  const frame = page.locator('[data-slot="sandbox-panel"] iframe')
  await expect(frame).toBeVisible()
  const frameBox = await frame.boundingBox()
  expect(frameBox!.height).toBeGreaterThan(600)

  const contentFrame = page.frameLocator('[data-slot="sandbox-panel"] iframe')
  await expect(contentFrame.locator("#tsx-bottom-marker")).toHaveText("TSX Bottom Reached")

  const scrolledY = await contentFrame.locator("#tsx-bottom-marker").evaluate((el) => {
    el.scrollIntoView()
    return window.scrollY
  })
  expect(scrolledY).toBeGreaterThan(1000)
})
