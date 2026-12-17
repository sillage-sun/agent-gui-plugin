/**
 * Tiny DOM builders. The panel builds most of its trees by hand (there is no
 * framework and no build step), and the old code repeated
 * `document.createElement` + `className` + `textContent` in every renderer.
 *
 * These helpers keep that shape but make it one line, and they keep the
 * `textContent`-not-`innerHTML` discipline that makes agent output safe: the
 * only `innerHTML` in the panel is trusted, static SVG from `icons.js`.
 */

/** Every element the panel creates goes through here: attributes first, then
 * children (strings become text nodes, so page text is never parsed as HTML). */
export function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (key === "class") node.className = value;
    else if (key === "text") node.textContent = value;
    else if (key === "html") node.innerHTML = value;
    else if (key === "dataset") Object.assign(node.dataset, value);
    else if (key === "style") Object.assign(node.style, value);
    else if (key.startsWith("on") && typeof value === "function") node.addEventListener(key.slice(2).toLowerCase(), value);
    else if (key === "hidden") node.toggleAttribute("hidden", Boolean(value));
    else if (value === true) node.setAttribute(key, "");
    else node.setAttribute(key, String(value));
  }
  append(node, children);
  return node;
}

/** Appends strings as text nodes and nodes as-is; skips nullish so a caller can
 * write `el("div", {}, maybeLabel, child)`. */
export function append(node, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    node.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return node;
}

/** A `<span class=…>` — the shape used for every label and metadata chip. */
export function span(className, text) {
  return el("span", { class: className, text: text ?? "" });
}

/** A trusted inline SVG (from `icons.js`) as an element. */
export function icon(svg, className) {
  const wrap = el("span", { class: className });
  wrap.innerHTML = svg;
  return wrap;
}

/** A `<button type="button">`; the panel never submits a form, so the explicit
 * type stops an Enter in the composer from acting on the first button. */
export function button(props, ...children) {
  return el("button", { type: "button", ...props }, ...children);
}

/** The "·" between two metadata runs. */
export function separator() {
  return span("msg-sep", "·");
}

/** Empties a node without the `innerHTML = ""` string parse. */
export function clear(node) {
  node.replaceChildren();
}