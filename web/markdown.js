/**
 * Markdown for agent replies, built as DOM instead of HTML strings.
 *
 * Two things drove the rewrite. The old renderer emitted HTML text and patched
 * holes back into it with placeholders, so every inline rule could corrupt
 * another: `snake_case` became `<em>`, `https://x.com/a_b_c` got an `<em>`
 * inside its own `href`, nested lists came out as `<ul>` *siblings* of `<li>`
 * (invalid HTML, and the per-level indent was lost), a `|` inside a code span
 * split the table cell, `#` rendered as `<h2>`, every soft newline became
 * `<br>`, and images collapsed to a stray `!`. Building nodes removes that
 * whole class of bug — there is no string left to re-scan — and it lets the
 * page patch one reply in place.
 *
 * Streaming shape, following ZCode: the reply is split into blocks at
 * blank-line boundaries outside a fence. Every block before the tail keeps its
 * DOM and is never re-parsed while later text arrives; only the tail block is
 * rebuilt per batch. A 40 KB reply therefore costs the same per update as a
 * 4 KB one, and a settled block can never flicker.
 *
 * The tail's newly arrived words fade in by scheduling `transition-delay`,
 * exactly like ZCode's reveal: the text is in the DOM on the first frame — so
 * height, copy, selection, search and screen readers always see the whole
 * reply — and only opacity animates. There is no second growing copy of the
 * text and no rAF/timer loop, because this web view throttles both when it is
 * not the focused window, which is what made the old per-frame reveal stall.
 */

export const escapeHtml = (text) =>
  String(text).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);

/* ---------------------------------------------------------------- project */

/** Absolute path for a `path:line` reference, from the snapshot's root. */
let projectRoot = "";
export function setProjectRoot(root) {
  projectRoot = root || "";
}

function absolutePath(rel) {
  if (!projectRoot) return String(rel);
  return `${projectRoot.replace(/[\\/]$/, "")}/${String(rel).replace(/\\/g, "/")}`;
}

/* ------------------------------------------------------------------ nodes */

function el(tag, props, ...children) {
  const node = document.createElement(tag);
  if (props) {
    for (const [key, value] of Object.entries(props)) {
      if (value === null || value === undefined || value === false) continue;
      if (key === "class") node.className = value;
      else if (key === "text") node.textContent = value;
      else if (key === "style") Object.assign(node.style, value);
      else if (key === "dataset") Object.assign(node.dataset, value);
      else node.setAttribute(key, String(value));
    }
  }
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    node.appendChild(typeof child === "string" ? document.createTextNode(child) : child);
  }
  return node;
}

/* ----------------------------------------------------------------- inline */

const SAFE_HREF = /^(?:https?:\/\/|mailto:)/i;
const AUTOLINK = /^<((?:https?:\/\/|mailto:)[^>\s]+)>/i;
const BARE_URL = /^https?:\/\/[^\s<>"'`]+/i;
const ESCAPABLE = /[\\`*_{}[\]()#+\-.!~|>]/;
// A `./src/a.ts` / `src/a/b.ts:42` / `a.ts#L10-L20` workspace reference. It has
// to start a token so it never eats the middle of an identifier or a URL.
const FILE_REF =
  /^((?:\.{1,2}\/)?(?:[\w.@-]+\/)+[\w.@-]+\.[A-Za-z0-9]{1,8})(?::(\d+)(?:-(\d+))?|#L(\d+)(?:-L?(\d+))?)?/;

/** A link target the panel may open, or null. Agent output is untrusted, so
 * `javascript:` and friends stay inert text. */
function hrefOf(raw) {
  const href = String(raw || "").trim();
  return SAFE_HREF.test(href) ? href : null;
}

function externalLink(labelNodes, href) {
  const a = el("a", { class: "md-link", href, target: "_blank", rel: "noreferrer noopener" });
  for (const node of labelNodes) a.appendChild(typeof node === "string" ? document.createTextNode(node) : node);
  return a;
}

function fileLink(label, rel, line) {
  const target = absolutePath(rel);
  return el(
    "a",
    { class: "md-file-link", href: "#", dataset: { path: target, line: line ? String(line) : "0" } },
    label,
  );
}

/**
 * Splits one run of inline source into nodes.
 *
 * Emphasis must see the whole run — `**bold with `code` inside**` has to close
 * its `**` *after* a code span — while code spans, links and URLs must never be
 * re-scanned as emphasis. Both hold because every construct is pulled out into
 * a cell list first, and the emphasis pass runs over a flat string in which
 * each non-text cell is a single placeholder character; so a rule can never
 * reach inside a code span, an href or a URL (the old renderer emitted the
 * `<a>` first and then italicised part of its own href).
 */
export function inlineNodes(text, ctx = { defs: new Map() }) {
  return emphasisCells(scanInline(String(text), ctx), ctx);
}

/**
 * Nodes for a link's own label. A link inside a link is invalid HTML, and
 * re-scanning the label would match the same URL again (`<https://x>`), so the
 * label keeps its text, emphasis and code spans and nothing else.
 */
function labelNodes(text, ctx) {
  const cells = scanInline(String(text), ctx).map((cell) =>
    cell.type === "link" ? { type: "text", value: cell.label } :
    cell.type === "image" ? { type: "text", value: cell.value } :
    cell.type === "file" ? { type: "text", value: cell.value } :
    cell,
  );
  return emphasisCells(cells, ctx);
}

/** First pass: literal text, plus the constructs that must stay opaque. */
function scanInline(text, ctx) {
  /** @type {Array<{type: string, value?: string, node?: Node}>} */
  const cells = [];
  let plain = "";
  const flush = () => {
    if (plain) cells.push({ type: "text", value: plain });
    plain = "";
  };

  let i = 0;
  const n = text.length;
  while (i < n) {
    const ch = text[i];

    // A backslash escape makes the next character literal. Because it lands in
    // a text cell, it is never read as a delimiter again.
    if (ch === "\\" && i + 1 < n && ESCAPABLE.test(text[i + 1])) {
      plain += text[i + 1];
      i += 2;
      continue;
    }

    // A newline inside a paragraph is a soft space; two trailing spaces or a
    // trailing backslash is a deliberate hard break. With `breaks` (user
    // messages) every newline is a line break of its own.
    if (ch === "\n") {
      if (ctx.breaks || /(?: {2,}|\\)$/.test(plain)) {
        plain = plain.replace(/(?: {2,}|\\)$/, "");
        flush();
        cells.push({ type: "break" });
      } else {
        plain += " ";
      }
      i += 1;
      continue;
    }

    // A code span is one opaque cell, trimmed the way CommonMark trims one
    // leading and one trailing space.
    if (ch === "`") {
      let run = 0;
      while (text[i + run] === "`") run += 1;
      const ticks = "`".repeat(run);
      const close = text.indexOf(ticks, i + run);
      if (close > -1) {
        let code = text.slice(i + run, close).replace(/\n/g, " ");
        if (code.startsWith(" ") && code.endsWith(" ") && code.trim()) code = code.slice(1, -1);
        flush();
        cells.push({ type: "code", value: code });
        i = close + run;
        continue;
      }
      plain += ticks;
      i += run;
      continue;
    }

    // Image or link.
    if ((ch === "!" && text[i + 1] === "[") || ch === "[") {
      const image = ch === "!";
      const parsed = parseLinkAt(text, image ? i + 1 : i, ctx);
      if (parsed) {
        flush();
        if (image) {
          // The page has no network, so an <img src="https://…"> would be a
          // broken box; show the alt text as a chip carrying its target.
          cells.push({ type: "image", value: parsed.label || "image", href: parsed.href });
        } else if (parsed.href) {
          cells.push({ type: "link", href: parsed.href, label: parsed.label });
        } else {
          // An unsafe protocol keeps its label as ordinary text.
          cells.push({ type: "text", value: parsed.label });
        }
        i = parsed.end;
        continue;
      }
    }

    if (ch === "<") {
      const auto = AUTOLINK.exec(text.slice(i));
      if (auto) {
        flush();
        cells.push({ type: "link", href: auto[1], label: auto[1] });
        i += auto[0].length;
        continue;
      }
    }

    // A bare URL is consumed whole, so `_` and `*` inside it never become
    // emphasis. (The old renderer emitted the <a> first and then italicised
    // part of its own href.)
    if ((i === 0 || /[\s(<>"']/.test(text[i - 1])) && /^https?:\/\//i.test(text.slice(i, i + 8))) {
      const bare = BARE_URL.exec(text.slice(i));
      if (bare) {
        let url = bare[0];
        while (/[.,;:!?]$/.test(url)) url = url.slice(0, -1);
        flush();
        cells.push({ type: "link", href: url, label: url });
        i += url.length;
        continue;
      }
    }

    // A workspace file reference, checked before emphasis so `src/a_b.ts`
    // keeps its underscores.
    if (i === 0 || /[\s(`"'\[]/.test(text[i - 1])) {
      const ref = FILE_REF.exec(text.slice(i, i + 256));
      if (ref) {
        flush();
        cells.push({ type: "file", value: ref[1], line: ref[2] || ref[4] });
        i += ref[0].length;
        continue;
      }
    }

    plain += ch;
    i += 1;
  }
  flush();
  return cells;
}

/**
 * Second pass: emphasis and strikethrough.
 *
 * The cell list is flattened into one string, with every opaque construct (code
 * span, link, URL, file reference) replaced by a one-character key that maps
 * back to its node. Emphasis is then matched on that string — so
 * `**bold `code` here**` closes after the code span — and the markers are cut
 * out, with the surviving runs mapped back through the key table. A marker can
 * never land inside a code span or an href, because those are a single key
 * character that no rule matches.
 */
const KEY_FIRST = 0xe000;
const KEY_LAST = 0xefff;

function emphasisCells(input, ctx) {
  const nodes = new Map();
  let flat = "";
  let serial = 0;

  for (const cell of input) {
    if (cell.type === "text") {
      flat += cell.value;
      continue;
    }
    if (cell.type === "break") {
      flat += "\n";
      continue;
    }
    const key = String.fromCharCode(KEY_FIRST + (serial % (KEY_LAST - KEY_FIRST + 1)));
    serial += 1;
    nodes.set(key, cellToNode(cell, ctx));
    flat += key;
  }

  return resolveEmphasis(flat, nodes, ctx);
}

function resolveEmphasis(flat, nodes, ctx) {
  /** @type {Array<Node|string>} */
  const out = [];
  let i = 0;
  while (i < flat.length) {
    const match = matchEmphasisAt(flat, i);
    if (!match) {
      out.push(...textRun(flat.slice(i), nodes));
      break;
    }
    if (match.at > i) out.push(...textRun(flat.slice(i, match.at), nodes));
    const node = el(match.tag);
    for (const child of resolveEmphasis(flat.slice(match.contentStart, match.close), nodes, ctx)) {
      node.appendChild(typeof child === "string" ? document.createTextNode(child) : child);
    }
    out.push(node);
    i = match.close + match.len;
  }
  return out;
}

/** Builds the node standing behind one non-text cell. */
function cellToNode(cell, ctx) {
  switch (cell.type) {
    case "break":
      return el("br");
    case "code":
      return el("code", { class: "md-code", text: cell.value });
    case "image":
      return el("span", { class: "md-image" }, cell.value);
    case "file":
      return fileLink(cell.value, cell.value, cell.line);
    case "link":
      return externalLink(labelNodes(cell.label, ctx), cell.href);
    default:
      return document.createTextNode(cell.value);
  }
}

/** Turns a plain run into text nodes, restoring keyed constructs as elements.
 * A newline becomes a hard break (the scanner already collapsed soft ones). */
function textRun(text, nodes) {
  const out = [];
  let run = "";
  const flush = () => {
    if (run) out.push(run);
    run = "";
  };
  for (const ch of text) {
    if (ch === "\n") {
      flush();
      out.push(el("br"));
      continue;
    }
    const key = nodes.get(ch);
    if (key) {
      flush();
      out.push(key.cloneNode(true));
      continue;
    }
    run += ch;
  }
  flush();
  return out;
}

/** The next emphasis marker at or after `from`, resolved to its closer. */
function matchEmphasisAt(flat, from) {
  for (let i = from; i < flat.length; i += 1) {
    const ch = flat[i];
    const before = i > 0 ? flat[i - 1] : "";
    const after = flat[i + 1] || "";

    const spec =
      ch === "~" && after === "~" ? { mark: "~~", tag: "del", len: 2 } :
      (ch === "*" || ch === "_") && after === ch ? { mark: ch + ch, tag: "strong", len: 2 } :
      ch === "*" || ch === "_" ? { mark: ch, tag: "em", len: 1 } :
      null;
    if (!spec) continue;

    // An underscore inside a word belongs to the identifier. The check also
// covers the lone `_` left after a rejected `__`, so `a__b__c` stays literal
// (CommonMark forbids intraword `_` emphasis entirely).
    if (spec.mark[0] === "_" && before && /[\p{L}\p{N}_]/u.test(before)) continue;
    // The marker must open onto text, not whitespace: that is what keeps a
    // bullet (`* item`) and arithmetic (`2 * 3`) literal.
    if (!after || /\s/.test(after)) continue;

    const contentStart = i + spec.len;
    const close = findClose(flat, contentStart, spec);
    if (close < 0) continue;
    return { at: i, mark: spec.mark, tag: spec.tag, len: spec.len, contentStart, close };
  }
  return null;
}

function findClose(flat, start, spec) {
  for (let j = start + 1; j <= flat.length - spec.len; j += 1) {
    if (!flat.startsWith(spec.mark, j)) continue;
    if (/\s/.test(flat[j - 1])) continue;
    if (spec.mark[0] === "_") {
      const after = flat[j + spec.len];
      if (after && /[\p{L}\p{N}]/u.test(after)) continue;
    }
    return j;
  }
  return -1;
}

/** `[label](href "title")`, `[label][ref]` or `[label]` against `ctx.defs`.
 * Returns null when the text at `at` is not a link, so the caller keeps it. */
function parseLinkAt(text, at, ctx) {
  if (text[at] !== "[") return null;
  const close = text.indexOf("]", at + 1);
  if (close < 0) return null;
  const label = text.slice(at + 1, close);

  if (text[close + 1] === "(") {
    let depth = 0;
    let end = -1;
    for (let j = close + 1; j < text.length; j += 1) {
      if (text[j] === "(") depth += 1;
      else if (text[j] === ")" && --depth === 0) {
        end = j;
        break;
      }
    }
    if (end < 0) return null;
    const raw = text.slice(close + 2, end).trim().replace(/\s+(?:"[^"]*"|'[^']*'|\([^)]*\))$/, "").trim();
    return { label, href: hrefOf(raw), end: end + 1 };
  }

  if (text[close + 1] === "[") {
    const refEnd = text.indexOf("]", close + 2);
    if (refEnd >= 0) {
      const key = normalizeRef(text.slice(close + 2, refEnd) || label);
      return { label, href: hrefOf(ctx.defs.get(key) || ""), end: refEnd + 1 };
    }
  }
  const shortcut = ctx.defs.get(normalizeRef(label));
  if (shortcut) return { label, href: hrefOf(shortcut), end: close + 1 };
  return null;
}

const normalizeRef = (label) => String(label).trim().toLowerCase().replace(/\s+/g, " ");

/* ----------------------------------------------------------------- blocks */

const FENCE = /^\s*(`{3,}|~{3,})\s*([^\s`]*)\s*$/;
const HEADING = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
const HR = /^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/;
const QUOTE = /^\s{0,3}>\s?/;
const LIST_ITEM = /^(\s*)([-*+]|(\d{1,9})[.)])\s+(.*)$/;
const TASK = /^\[([ xX])\]\s+/;
const REF_DEF = /^\s{0,3}\[([^\]]+)\]:\s*(\S+)(?:\s+(?:"[^"]*"|'[^']*'|\([^)]*\)))?\s*$/;
const TABLE_DELIM = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/;

/** Table cell split that respects code spans and `\|`. The old version used a
 * plain `split("|")`, so a `|` inside inline code broke the row. */
function splitRow(line) {
  let text = String(line).trim();
  if (text.startsWith("|")) text = text.slice(1);
  if (text.endsWith("|") && !text.endsWith("\\|")) text = text.slice(0, -1);
  const cells = [];
  let cell = "";
  let ticks = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "\\" && text[i + 1] === "|") {
      cell += "|";
      i += 1;
      continue;
    }
    if (ch === "`") {
      let run = 0;
      while (text[i + run] === "`") run += 1;
      if (ticks === 0) ticks = run;
      else if (run === ticks) ticks = 0;
      cell += "`".repeat(run);
      i += run - 1;
      continue;
    }
    if (ch === "|" && ticks === 0) {
      cells.push(cell.trim());
      cell = "";
      continue;
    }
    cell += ch;
  }
  cells.push(cell.trim());
  return cells;
}

function isTableStart(lines, i) {
  if (i + 1 >= lines.length || !lines[i].includes("|")) return false;
  if (!TABLE_DELIM.test(lines[i + 1])) return false;
  return splitRow(lines[i]).length === splitRow(lines[i + 1]).length;
}

function alignOf(cell) {
  const left = cell.startsWith(":");
  const right = cell.endsWith(":");
  if (left && right) return "center";
  if (right) return "right";
  if (left) return "left";
  return "";
}

/**
 * Splits a reply into blocks, each carrying its own source so an unchanged
 * block can keep its DOM. `open` is true for an unterminated fence.
 */
export function parseBlocks(source, withOffsets = true) {
  const lines = String(source).replace(/\r\n?/g, "\n").split("\n");
  // Character offset of each line start, so a block can report where it begins
  // in `source`. MarkdownView uses the tail block's offset to re-parse only the
  // tail on each streaming batch without scanning the whole reply.
  let starts = null;
  if (withOffsets) {
    starts = new Array(lines.length + 1);
    let offset = 0;
    for (let index = 0; index < lines.length; index += 1) {
      starts[index] = offset;
      offset += lines[index].length + 1;
    }
    starts[lines.length] = offset;
  }
  const startOf = (index) => (starts ? starts[index] : 0);
  const blocks = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i += 1;
      continue;
    }

    // Fenced code first: nothing inside it is Markdown.
    const fence = FENCE.exec(line);
    if (fence) {
      const marker = fence[1];
      const char = marker[0];
      const body = [];
      const closeRe = new RegExp(`^\\s*\\${char}{${marker.length},}\\s*$`);
      let j = i + 1;
      let closed = false;
      for (; j < lines.length; j += 1) {
        if (closeRe.test(lines[j])) {
          closed = true;
          j += 1;
          break;
        }
        body.push(lines[j]);
      }
      blocks.push({
        kind: "code",
        start: startOf(i),
        src: lines.slice(i, j).join("\n"),
        lang: fence[2] || "",
        code: body.join("\n"),
        open: !closed,
      });
      i = j;
      continue;
    }

    if (HR.test(line)) {
      blocks.push({ kind: "hr", start: startOf(i), src: line });
      i += 1;
      continue;
    }

    const heading = HEADING.exec(line);
    if (heading) {
      blocks.push({ kind: "heading", start: startOf(i), src: line, level: heading[1].length, text: heading[2] });
      i += 1;
      continue;
    }

    // Setext heading: a paragraph line underlined by === or ---.
    if (
      i + 1 < lines.length && lines[i].trim() &&
      /^\s{0,3}(=+|-+)\s*$/.test(lines[i + 1]) && !LIST_ITEM.test(line)
    ) {
      const level = lines[i + 1].trim()[0] === "=" ? 1 : 2;
      blocks.push({ kind: "heading", start: startOf(i), src: `${line}\n${lines[i + 1]}`, level, text: line.trim() });
      i += 2;
      continue;
    }

    if (QUOTE.test(line)) {
      // Collect the quoted lines and strip exactly one `>` marker from each, so
      // the inner text keeps its own blank lines: `> a\n>\n> b` is two
      // paragraphs inside one quote, not one run-on line.
      const body = [];
      let j = i;
      while (j < lines.length) {
        const next = lines[j];
        if (QUOTE.test(next)) {
          body.push(next.replace(/^\s{0,3}> ?/, ""));
          j += 1;
          continue;
        }
        // A non-empty line without a marker continues the quote (lazy).
        if (body.length && next.trim() && !FENCE.test(next) && !LIST_ITEM.test(next) && !HEADING.test(next)) {
          body.push(next);
          j += 1;
          continue;
        }
        break;
      }
      blocks.push({ kind: "quote", start: startOf(i), src: lines.slice(i, j).join("\n"), blocks: parseBlocks(body.join("\n"), false) });
      i = j;
      continue;
    }

    if (LIST_ITEM.test(line)) {
      const parsed = parseList(lines, i);
      blocks.push({ kind: "list", start: startOf(i), src: lines.slice(i, parsed.next).join("\n"), ...parsed.list });
      i = parsed.next;
      continue;
    }

    if (isTableStart(lines, i)) {
      const align = splitRow(lines[i + 1]).map(alignOf);
      const header = splitRow(lines[i]);
      const rows = [];
      let j = i + 2;
      while (j < lines.length && lines[j].trim() && lines[j].includes("|")) {
        rows.push(splitRow(lines[j]));
        j += 1;
      }
      blocks.push({ kind: "table", start: startOf(i), src: lines.slice(i, j).join("\n"), align, header, rows });
      i = j;
      continue;
    }

    // Paragraph: until a blank line or the start of another block.
    const para = [line];
    let j = i + 1;
    while (
      j < lines.length && lines[j].trim() &&
      !FENCE.test(lines[j]) && !HEADING.test(lines[j]) && !HR.test(lines[j]) &&
      !QUOTE.test(lines[j]) && !LIST_ITEM.test(lines[j]) && !isTableStart(lines, j)
    ) {
      para.push(lines[j]);
      j += 1;
    }
    blocks.push({ kind: "para", start: startOf(i), src: para.join("\n"), lines: para });
    i = j;
  }

  return blocks;
}

/** One list, with each item owning its nested blocks — so a sub-list lives
 * *inside* its `li`, which is what makes the per-level indent work. */
function parseList(lines, start) {
  const first = LIST_ITEM.exec(lines[start]);
  const baseIndent = first[1].length;
  const ordered = !/[-*+]/.test(first[2]);
  const items = [];
  let i = start;

  while (i < lines.length) {
    const match = LIST_ITEM.exec(lines[i]);
    // A marker deeper than the base belongs to the previous item's nested list,
    // which the item's own content parse picks up.
    if (!match || match[1].length !== baseIndent) break;

    const contentIndent = match[1].length + match[2].length + 1;
    const body = [match[4]];
    let j = i + 1;
    for (; j < lines.length; j += 1) {
      const next = lines[j];
      if (!next.trim()) {
        // A blank line continues the item only when the next line is still
        // indented into it (the item then holds more than one block).
        const after = lines[j + 1] || "";
        if (after.trim() && after.match(/^\s*/)[0].length > baseIndent) {
          body.push("");
          continue;
        }
        break;
      }
      const indent = next.match(/^\s*/)[0].length;
      if (indent > baseIndent) {
        body.push(next.slice(Math.min(contentIndent, indent)));
        continue;
      }
      // Lazy continuation of the item's paragraph.
      if (!LIST_ITEM.test(next) && !FENCE.test(next) && !HEADING.test(next) && !QUOTE.test(next)) {
        body.push(next);
        continue;
      }
      break;
    }

    // A task marker is the item's state, not part of its text.
    const task = TASK.exec(body[0] || "");
    if (task) body[0] = body[0].slice(task[0].length);
    items.push({
      blocks: parseBlocks(body.join("\n").replace(/\n+$/, ""), false),
      task: task ? task[1].toLowerCase() === "x" : null,
    });
    i = j;
  }

  return { next: i, list: { ordered, start: ordered ? Number(first[3]) || 1 : 1, items } };
}

/* -------------------------------------------------------------- rendering */

function renderInlineInto(parent, text, ctx) {
  for (const node of inlineNodes(text, ctx)) {
    parent.appendChild(typeof node === "string" ? document.createTextNode(node) : node);
  }
  return parent;
}

function renderBlock(block, ctx) {
  switch (block.kind) {
    case "hr":
      return el("hr", { class: "md-hr" });

    case "heading": {
      const level = Math.min(block.level, 6);
      return renderInlineInto(el(`h${level}`, { class: "md-h" }), block.text, ctx);
    }

    case "code":
      return renderCodeBlock(block);

    case "quote": {
      const quote = el("blockquote", { class: "md-quote" });
      for (const inner of block.blocks) quote.appendChild(renderBlock(inner, ctx));
      return quote;
    }

    case "list": {
      const list = el(block.ordered ? "ol" : "ul", { class: "md-list" });
      if (block.ordered && block.start > 1) list.start = block.start;
      for (const item of block.items) {
        const li = el("li", { class: "md-li" });
        if (item.task !== null) {
          const box = el("input", { type: "checkbox", class: "md-task", disabled: true, "aria-hidden": "true" });
          box.checked = item.task;
          li.classList.add("md-li-task");
          li.classList.toggle("done", item.task);
          li.appendChild(box);
        }
        // A single-paragraph item renders tight; anything richer keeps its
        // blocks so nested lists, code and quotes stack correctly.
        if (item.blocks.length === 1 && item.blocks[0].kind === "para") {
          renderInlineInto(li, item.blocks[0].lines.join("\n"), ctx);
        } else {
          for (const inner of item.blocks) li.appendChild(renderBlock(inner, ctx));
        }
        list.appendChild(li);
      }
      return list;
    }

    case "table":
      return renderTable(block, ctx);

    default:
      return renderInlineInto(el("p", { class: "md-p" }), block.lines.join("\n"), ctx);
  }
}

/** A code block with a header (language, wrap toggle, copy) — ZCode's shape.
 * Copy and wrap are delegated: the transcript's one click listener answers
 * `[data-copy]`, so a re-render never strands a listener. */
function renderCodeBlock(block) {
  const wrap = el("div", { class: "md-code-block", dataset: { lang: block.lang || "", wrap: "1" } });
  const head = el("div", { class: "md-code-head" });
  head.appendChild(el("span", { class: "md-code-lang", text: block.lang || "text" }));
  const actions = el("span", { class: "md-code-actions" });
  const wrapBtn = el("button", {
    type: "button",
    class: "md-code-btn on",
    "aria-label": "Wrap lines",
    "aria-pressed": "true",
  }, "↩");
  wrapBtn.dataset.wrapToggle = "";
  const copyBtn = el("button", { type: "button", class: "md-code-btn md-copy", "aria-label": "Copy code" }, "Copy");
  copyBtn.dataset.copy = "";
  actions.append(wrapBtn, copyBtn);
  head.appendChild(actions);

  // The source is kept verbatim on the element: highlighting splits the text
  // into spans, so copying through the DOM would rejoin tokens with whatever
  // whitespace the spans preserved. Copy reads this instead.
  const code = el("code", { class: "md-code-body", dataset: { code: block.code } });
  // Highlight only a closed block: the open tail is rebuilt on every batch, and
  // re-tokenizing it per batch would fight the fade-in for no visible gain.
  if (!block.open && block.lang) highlightInto(code, block.code, block.lang);
  else code.textContent = block.code;

  // The view patches an open tail in place instead of rebuilding it per batch,
  // and highlights a closed one once.
  wrap.__mdCode = { codeEl: code, lang: block.lang || "", source: block.code, open: block.open === true };
  wrap.append(head, el("pre", { class: "md-pre" }, code));
  return wrap;
}

/** Patches an open (or just-closed) code block's body in place while it
 * streams. Only the appended text is touched while the fence is open, so a
 * long code block no longer rebuilds its whole text node on every batch. */
function patchCodeBlock(wrap, block, info) {
  const codeEl = info.codeEl;
  const nextCode = block.code || "";
  codeEl.dataset.code = nextCode;
  if (!block.open) {
    // The fence closed: tokenize once, now that the block is settled.
    if (block.lang) {
      codeEl.textContent = "";
      highlightInto(codeEl, nextCode, block.lang);
    } else {
      codeEl.textContent = nextCode;
    }
  } else if (codeEl.childNodes.length === 1 && codeEl.firstChild.nodeType === 3) {
    if (nextCode.startsWith(info.source || "")) {
      codeEl.firstChild.appendData(nextCode.slice((info.source || "").length));
    } else {
      codeEl.firstChild.data = nextCode;
    }
  } else {
    codeEl.textContent = nextCode;
  }
  info.source = nextCode;
  info.open = block.open === true;
}

/** A table scrolls horizontally inside its own frame; the dragged edges show
 * only when content is clipped (ZCode's `MarkdownTableEdgeShadow`). */
function renderTable(block, ctx) {
  const frame = el("div", { class: "md-table" });
  const view = el("div", { class: "md-table-scroll" });
  const table = el("table", { class: "md-table-grid" });

  const headRow = el("tr");
  block.header.forEach((cell, index) => {
    const th = el("th", block.align[index] ? { style: { textAlign: block.align[index] } } : null);
    renderInlineInto(th, cell, ctx);
    headRow.appendChild(th);
  });

  const body = el("tbody");
  for (const row of block.rows) {
    const tr = el("tr");
    for (let index = 0; index < block.header.length; index += 1) {
      const td = el("td", block.align[index] ? { style: { textAlign: block.align[index] } } : null);
      renderInlineInto(td, row[index] ?? "", ctx);
      tr.appendChild(td);
    }
    body.appendChild(tr);
  }
  table.append(el("thead", null, headRow), body);

  const sync = () => {
    const max = view.scrollWidth - view.clientWidth;
    frame.dataset.overflow = max > 1 ? "1" : "0";
    frame.dataset.atLeft = view.scrollLeft > 1 ? "0" : "1";
    frame.dataset.atRight = view.scrollLeft >= max - 1 ? "1" : "0";
  };
  view.addEventListener("scroll", sync, { passive: true });
  // The caller measures once the frame is in the document (see MarkdownView).
  frame.syncOverflow = sync;

  view.appendChild(table);
  frame.append(view, el("span", { class: "md-table-shade left", "aria-hidden": "true" }), el("span", { class: "md-table-shade right", "aria-hidden": "true" }));
  return frame;
}

/* ------------------------------------------------------------ highlighter */

/** A small regex tokenizer for the languages agent replies actually contain.
 * Purely cosmetic: an unknown or mis-detected language stays plain text, and a
 * failed pattern falls back to the same plain text. */
const LANG_SPECS = {
  js: {
    keywords:
      "as async await break case catch class const continue debugger default delete do else export extends finally for from function get if implements import in instanceof interface let new of private protected public return set static super switch this throw try type typeof var void while with yield",
    comment: "//[^\\n]*|/\\*[\\s\\S]*?\\*/",
    string: "'(?:\\\\.|[^'\\\\\\n])*'|\"(?:\\\\.|[^\"\\\\\\n])*\"|`(?:\\\\.|[^`\\\\])*`",
  },
  json: { keywords: "true false null", comment: "", string: "\"(?:\\\\.|[^\"\\\\])*\"" },
  py: {
    keywords:
      "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield self None True False",
    comment: "#[^\\n]*",
    string: "\"(?:\\\\.|[^\"\\\\\\n])*\"|'(?:\\\\.|[^'\\\\\\n])*'",
  },
  sh: {
    keywords: "if then else elif fi for while do done case esac function in local export readonly return set unset shift source alias",
    comment: "#[^\\n]*",
    string: "\"(?:\\\\.|[^\"\\\\])*\"|'[^']*'",
  },
  rs: {
    keywords:
      "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while yield",
    comment: "//[^\\n]*|/\\*[\\s\\S]*?\\*/",
    string: "\"(?:\\\\.|[^\"\\\\\\n])*\"|'(?:\\\\.|[^'\\\\\\n])*'",
  },
  go: {
    keywords:
      "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var nil true false",
    comment: "//[^\\n]*|/\\*[\\s\\S]*?\\*/",
    string: "\"(?:\\\\.|[^\"\\\\\\n])*\"|`[^`]*`",
  },
  c: {
    keywords:
      "auto break case char const continue default do double else enum extern float for goto if inline int long register return short signed sizeof static struct switch typedef union unsigned void volatile while class namespace template public private protected new delete using",
    comment: "//[^\\n]*|/\\*[\\s\\S]*?\\*/",
    string: "\"(?:\\\\.|[^\"\\\\\\n])*\"|'(?:\\\\.|[^'\\\\\\n])*'",
  },
  css: { keywords: "", comment: "/\\*[\\s\\S]*?\\*/", string: "\"(?:\\\\.|[^\"\\\\\\n])*\"|'(?:\\\\.|[^'\\\\\\n])*'" },
  html: { keywords: "", comment: "<!--[\\s\\S]*?-->", string: "\"[^\"]*\"|'[^']*'" },
  sql: {
    keywords:
      "select from where insert into values update set delete create table alter drop index join left right inner outer on group by order having limit offset as and or not null primary key foreign references distinct union all",
    comment: "--[^\\n]*|/\\*[\\s\\S]*?\\*/",
    string: "'(?:[^']|'')*'",
  },
  yaml: { keywords: "true false null yes no on off", comment: "#[^\\n]*", string: "\"(?:\\\\.|[^\"\\\\\\n])*\"|'[^'\\n]*'" },
};

const LANG_ALIAS = {
  javascript: "js", jsx: "js", mjs: "js", cjs: "js", ts: "js", typescript: "js", tsx: "js", node: "js",
  python: "py", py3: "py", bash: "sh", shell: "sh", zsh: "sh", console: "sh", sh: "sh", bat: "sh", powershell: "sh",
  rust: "rs", golang: "go", "c++": "c", cpp: "c", cc: "c", h: "c", hpp: "c", java: "c", kotlin: "c", cs: "c", swift: "c",
  scss: "css", less: "css", html5: "html", xml: "html", svg: "html", vue: "html",
  postgres: "sql", postgresql: "sql", mysql: "sql", sqlite: "sql", yml: "yaml", toml: "yaml", ini: "yaml", env: "yaml",
};

const HIGHLIGHT_RE = new Map();

function highlightRegex(name) {
  if (HIGHLIGHT_RE.has(name)) return HIGHLIGHT_RE.get(name);
  const spec = LANG_SPECS[name];
  if (!spec) {
    HIGHLIGHT_RE.set(name, null);
    return null;
  }
  const parts = [];
  if (spec.comment) parts.push(`(?<comment>${spec.comment})`);
  if (spec.string) parts.push(`(?<string>${spec.string})`);
  parts.push(`(?<number>\\b(?:0[xX][0-9a-fA-F]+|\\d+(?:\\.\\d+)?(?:[eE][+-]?\\d+)?)\\b)`);
  // The keyword list is space-separated prose above; in a regex it has to be an
  // alternation, or the whole list becomes one impossible optional word.
  const keywords = String(spec.keywords || "").trim().split(/\s+/).filter(Boolean);
  if (keywords.length) parts.push(`(?<keyword>\\b(?:${keywords.join("|")})\\b)`);

  let re = null;
  try {
    re = new RegExp(parts.join("|"), "gm");
  } catch {
    re = null;
  }
  HIGHLIGHT_RE.set(name, re);
  return re;
}

function highlightInto(code, source, lang) {
  const name = LANG_ALIAS[lang.toLowerCase()] || lang.toLowerCase();

  // A diff is line-classified, not tokenized: the +/- gutter is the signal.
  if (name === "diff" || name === "patch") {
    const lines = source.split("\n");
    lines.forEach((line, index) => {
      const cls = /^\+(?!\+\+)/.test(line) ? "hl-add" : /^-(?!--)/.test(line) ? "hl-del" : /^@@/.test(line) ? "hl-hunk" : "";
      if (cls) code.appendChild(el("span", { class: cls, text: line }));
      else code.appendChild(document.createTextNode(line));
      if (index < lines.length - 1) code.appendChild(document.createTextNode("\n"));
    });
    return;
  }

  if (!LANG_SPECS[name]) {
    code.textContent = source;
    return;
  }

  const re = highlightRegex(name);
  if (!re) {
    code.textContent = source;
    return;
  }

  let last = 0;
  for (const match of source.matchAll(re)) {
    if (match.index > last) code.appendChild(document.createTextNode(source.slice(last, match.index)));
    const groups = match.groups || {};
    const cls = groups.comment ? "hl-comment" : groups.string ? "hl-string" : groups.number ? "hl-number" : "hl-keyword";
    code.appendChild(el("span", { class: cls, text: match[0] }));
    last = match.index + match[0].length;
  }
  if (last < source.length) code.appendChild(document.createTextNode(source.slice(last)));
}

/* --------------------------------------------------------------- the view */

/** Word boundaries: Latin by word, CJK by character (a dictionary segmenter
 * would surface 「拍板」 as one unit, which reads as a jump rather than typing). */
const UNIT_RE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]|\s+|[\p{L}\p{N}_'’-]+|[^\s]/gu;
const NON_SPACE = /\S/;
const WORD_CHAR = /[\p{L}\p{N}_'’-]/u;
const CJK_CHAR = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;

/** The start of the UNIT_RE token containing `pos`, so a partial scan from
 * `from` never splits a word/emoji and animates half of an already-shown token. */
function unitBoundary(value, pos) {
  if (pos <= 0) return 0;
  if (pos >= value.length) return value.length;
  // Never land inside a surrogate pair.
  const previousCode = value.charCodeAt(pos - 1);
  if (previousCode >= 0xd800 && previousCode <= 0xdbff) return pos - 1;
  const previous = value[pos - 1];
  if (/\s/.test(previous)) {
    let start = pos;
    while (start > 0 && /\s/.test(value[start - 1])) start -= 1;
    return start;
  }
  if (CJK_CHAR.test(previous)) return pos;
  if (WORD_CHAR.test(previous)) {
    let start = pos;
    while (start > 0 && WORD_CHAR.test(value[start - 1])) start -= 1;
    return start;
  }
  return pos;
}

/** Only a pure append of a modest batch is a live delta; a restore, a retried
 * attempt or a jump to another message must not play the old text back in. */
const REVEAL_MAX_DELTA = 4000;
/** Beyond this many new units a batch is a dump, not typing: skip the fade
 * rather than queue hundreds of spans. */
const REVEAL_MAX_UNITS = 1200;

/**
 * A reveal clock, after ZCode's `planRevealSchedule`: each batch is spread
 * evenly until the next one is due. Only `transition-delay` is written;
 * nothing grows and no timer runs.
 *
 * The host polls a child process at its 250 ms timer floor (this plugin polls
 * at 300 ms), so the old 80–250 ms spread finished and then sat still until
 * the next poll — text visibly arrived a small paragraph at a time. The clock
 * now spreads every batch across the measured arrival gap (300 ms by default)
 * at the measured unit rate, so the next batch starts before the previous
 * fade ends and the reply reads as one continuous stream. A long pause (a
 * tool call or a slow model) resets the measurement for the next stretch.
 */
class RevealClock {
  constructor() {
    this.tail = 0;
    this.rate = 0;
    this.gap = 0;
    this.arrival = 0;
  }

  plan(count) {
    const units = Math.max(1, count);
    const now = performance.now();
    const gap = this.arrival ? now - this.arrival : 0;
    // A long pause is not typing speed: start a fresh measurement for the
    // next stretch instead of spreading its first batch over a second.
    if (gap > 1200) {
      this.tail = 0;
      this.rate = 0;
      this.gap = 0;
    }
    if (this.arrival && gap > 0 && gap <= 1200) {
      const sampleGap = Math.min(600, Math.max(120, gap));
      const sampleRate = units / sampleGap;
      this.gap = this.gap ? this.gap * 0.6 + sampleGap * 0.4 : sampleGap;
      this.rate = this.rate ? this.rate * 0.6 + sampleRate * 0.4 : sampleRate;
    }
    if (!this.rate) {
      // First batch: assume the next one lands one poll interval away.
      this.gap = 300;
      this.rate = units / 300;
    }
    this.arrival = now;

    // Cover the gap until the next poll (and at least the measured unit rate)
    // so the fade does not finish early and leave a visible pause.
    const duration = Math.max(units / this.rate, this.gap * 0.92);
    let interval = Math.min(55, Math.max(2.5, duration / units));
    const start = Math.max(now, this.tail);
    // Bound the backlog if bursts arrive faster than the reveal can spend.
    const ahead = start - now;
    if (ahead + units * interval > 1800) {
      interval = Math.max(2, (1800 - ahead) / units);
    }
    this.tail = start + units * interval;
    return { now, start, interval };
  }

  reset() {
    this.tail = 0;
    this.rate = 0;
    this.gap = 0;
    this.arrival = 0;
  }
}

/**
 * One reply's Markdown, patched in place.
 *
 *     const view = new MarkdownView();
 *     bubble.appendChild(view.el);
 *     view.update(text, { streaming: true });
 *
 * Blocks are matched to the previous render by position and source. An
 * unchanged block keeps its DOM (so a settled paragraph, code block, table or
 * open fold never re-parses while later text streams), and only the tail is
 * rebuilt. When the turn ends, `streaming: false` rebuilds nothing that did not
 * change — the final Markdown is already on screen.
 */
/** Cheap content signature for block reuse. Stored instead of the block's
 * source text: keeping every block's source in the view doubled a reply's
 * memory (the view already keeps `source`), and the tail's offset replaces
 * `lastIndexOf(tail.src)`. */
function blockSignature(block) {
  const src = block.src || "";
  let hash = 2166136261;
  for (let index = 0; index < src.length; index += 1) {
    hash ^= src.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return `${block.kind}:${src.length}:${(hash >>> 0).toString(36)}`;
}

export class MarkdownView {
  constructor() {
    this.el = el("div", { class: "md" });
    /** @type {Array<{sig: string, node: Node, plain: number, kind: string, lang: string}>} */
    this.blocks = [];
    this.source = "";
    this.streaming = false;
    this.hasRefDefs = false;
    /** Readable length of the previous tail, so this batch marks only what is new. */
    this.tailPlain = 0;
    /** Character offset where the previous tail block starts in `source`. */
    this.tailStart = 0;
    this.clock = new RevealClock();
    this.caret = null;
  }

  update(text, options = {}) {
    const streaming = Boolean(options.streaming);
    const showCaret = options.caret !== false;
    const caretVisible = streaming && showCaret;
    const source = String(text ?? "").replace(/\r\n?/g, "\n");

    if (this.source === source && this.streaming === streaming) {
      if (Boolean(this.caret) === caretVisible) return;
      this.setCaret(caretVisible);
      return;
    }

    if (!source.trim()) {
      this.el.replaceChildren();
      this.blocks = [];
      this.source = source;
      this.streaming = streaming;
      this.hasRefDefs = false;
      this.tailPlain = 0;
      this.tailStart = 0;
      this.clock.reset();
      this.caret = null;
      return;
    }

    // A pure append of a modest batch is live typing; anything else (a restore,
    // a rewrite, a jump) replaces the reply and must not animate.
    const previousSource = this.source;
    const delta = source.length - previousSource.length;
    const hasRefDefs = source.includes("]:");
    const incremental = streaming && delta > 0 && delta <= REVEAL_MAX_DELTA
      && !hasRefDefs && !this.hasRefDefs
      && this.blocks.length > 0
      && this.tailStart >= 0 && this.tailStart < source.length
      && sameReply(previousSource, source);

    // While streaming, only the previous tail block can change when text is
    // appended: every earlier block was closed by a blank line or a block
    // boundary and cannot be extended by text added at the end. Re-parse from
    // the tail's start instead of slicing and scanning the whole reply on every
    // delta. Link definitions are reply-wide, so replies using them take the
    // full parse.
    let defs = new Map();
    let parsedBlocks;
    let baseOffset = 0;
    let keepPrefix = 0;
    if (incremental) {
      keepPrefix = this.blocks.length - 1;
      baseOffset = this.tailStart;
      parsedBlocks = parseBlocks(source.slice(baseOffset));
    } else {
      defs = collectDefinitions(source);
      parsedBlocks = parseBlocks(stripDefinitions(source));
    }

    const blockCount = keepPrefix + parsedBlocks.length;
    const lastIndex = blockCount - 1;
    // A new paragraph/block at the tail has no previous fade offset of its
    // own; only a continuing tail starts after the units already revealed.
    const sameTail = this.blocks.length === blockCount;
    const next = [];
    const createdSpans = [];
    let cursor = this.el.firstChild;
    let nextTailStart = this.tailStart;
    if (parsedBlocks.length > 0) {
      const lastBlock = parsedBlocks[parsedBlocks.length - 1];
      nextTailStart = hasRefDefs ? 0 : baseOffset + (lastBlock.start || 0);
    }

    const place = (node) => {
      if (cursor === node) cursor = cursor.nextSibling;
      else this.el.insertBefore(node, cursor);
    };

    for (let index = 0; index < keepPrefix; index += 1) {
      const entry = this.blocks[index];
      place(entry.node);
      next.push(entry);
    }

    for (let offset = 0; offset < parsedBlocks.length; offset += 1) {
      const index = keepPrefix + offset;
      const block = parsedBlocks[offset];
      const isTail = index === lastIndex;
      const sig = blockSignature(block);
      const previous = this.blocks[index];
      let node = null;
      let entry = null;
      let reuse = false;

      if (previous && previous.sig === sig && !(streaming && isTail)) {
        node = previous.node;
        entry = previous;
        reuse = true;
      } else if (
        previous && previous.kind === "code" && block.kind === "code"
        && previous.node?.__mdCode
        && streaming && isTail
        && previous.node.__mdCode.lang === (block.lang || "")
      ) {
        const info = previous.node.__mdCode;
        const previousCode = info.source || "";
        const nextCode = block.code || "";
        if (nextCode.startsWith(previousCode)) {
          patchCodeBlock(previous.node, block, info);
          node = previous.node;
          reuse = true;
          const codeBase = previous.codeBase ?? (previous.plain - previousCode.length);
          entry = {
            sig,
            node,
            plain: codeBase + nextCode.length,
            codeBase,
            kind: "code",
            lang: block.lang || "",
          };
        }
      }

      if (!reuse) {
        node = renderBlock(block, { defs });
        const from = streaming && isTail && incremental ? (sameTail ? this.tailPlain : 0) : Infinity;
        const marked = markNewUnits(node, from, this.clock);
        for (const span of marked.created) createdSpans.push(span);
        // Only the tail's readable length is needed (for the next batch's fade
        // offset); measuring every settled block serialized its whole DOM.
        const plain = isTail
          ? (marked.walked ? marked.plain : node.textContent.length)
          : 0;
        const codeBase = block.kind === "code"
          ? (isTail ? plain - (block.code || "").length : node.textContent.length - (block.code || "").length)
          : 0;
        entry = {
          sig,
          node,
          plain,
          codeBase,
          kind: block.kind,
          lang: block.kind === "code" ? (block.lang || "") : "",
        };
        for (const frame of node?.querySelectorAll?.(".md-table") ?? []) {
          frame.syncOverflow();
          requestAnimationFrame(frame.syncOverflow);
        }
      }

      place(node);
      next.push(entry);
    }

    const owned = new Set(next.map((entry) => entry.node));
    for (const child of [...this.el.children]) {
      if (child !== this.caret && !owned.has(child)) child.remove();
    }

    this.blocks = next;
    this.source = source;
    this.streaming = streaming;
    this.hasRefDefs = hasRefDefs;
    this.tailPlain = next.length ? next[next.length - 1].plain : 0;
    this.tailStart = next.length ? nextTailStart : 0;
    if (!incremental) this.clock.reset();

    // The fade spans are visual scaffolding: once the reveal has played they
    // are unwrapped, so a settled reply's DOM is plain text again (clean copy,
    // clean find-in-page, no per-word layers kept alive for the rest of the
    // conversation). During a stream they must stay, or the next batch could
    // not tell which words are already on screen.
    if (!streaming) unwrapRevealSpans(this.el);
    else scheduleRevealCleanup(createdSpans);

    this.setCaret(caretVisible);
  }

  /** A soft caret after the reply's last character — ZCode's "still writing"
   * cue in place of a second copy of the text. It never truncates anything. */
  setCaret(visible) {
    if (!visible) {
      this.caret?.remove();
      this.caret = null;
      return;
    }
    if (!this.caret) this.caret = el("span", { class: "caret", "aria-hidden": "true" });
    let host = lastInlineHost(this.el) || this.el;
    if (host === this.caret) host = this.el;
    if (this.caret.parentNode !== host) host.appendChild(this.caret);
  }
}

/** The element the reply's text ends in, so the caret lands after the last
 * character rather than on its own line. */
function lastInlineHost(root) {
  let node = root.lastElementChild;
  while (node) {
    // The caret is a trailing overlay, not a block: skip it when finding the
    // reply's last inline host (a code block keeps the caret at the root).
    if (node.classList?.contains("caret")) {
      node = node.previousElementSibling;
      continue;
    }
    if (node.matches("pre, .md-table, hr, .md-code-block")) return null;
    const last = node.lastElementChild;
    if (!last || last.classList?.contains("caret") || last.matches("pre, .md-table, hr, .md-code-block, .md-list")) return node;
    node = last;
  }
  return null;
}

/** Link definitions (`[x]: https://…`) are collected for the whole reply and
 * their lines removed, so they never show up as paragraphs. */
function collectDefinitions(source) {
  const defs = new Map();
  // Almost no reply carries link reference definitions; skip splitting every
  // line and running the definition regex once per line in that common case.
  if (!source.includes("]:")) return defs;
  for (const line of source.split("\n")) {
    const match = REF_DEF.exec(line);
    if (match) defs.set(normalizeRef(match[1]), match[2]);
  }
  return defs;
}

function stripDefinitions(source) {
  if (!source.includes("]:")) return source;
  return source.split("\n").filter((line) => !REF_DEF.test(line)).join("\n");
}

/**
 * Whether `next` is `previous` plus more text. A block's own last characters
 * may be rewritten by the parser (a trimmed trailing space, a fence closed
 * later), so a short tail of whitespace/punctuation is allowed to differ; a
 * tail containing words means a different reply that happens to share a prefix.
 */
function sameReply(previous, next) {
  if (!previous) return Boolean(next);
  if (next.startsWith(previous)) return true;
  const limit = Math.min(previous.length, next.length);
  let index = 0;
  while (index < limit && previous[index] === next[index]) index += 1;
  if (index === limit) return true;
  const tail = previous.slice(index);
  return tail.length <= 8 && !/[\p{L}\p{N}]/u.test(tail);
}

/**
 * Wraps the words of `node` whose readable offset is at or after `from` in
 * spans that fade in. Everything before them stays a plain text node, so a
 * long block costs nothing to re-render, and `@starting-style` plays the fade
 * only for elements that are newly mounted (an already-revealed word that is
 * re-rendered during the same batch therefore cannot flash twice).
 *
 * Inline code chips fade as one element (so their background does not appear
 * alone while the surrounding prose is still hidden); only block code and
 * tables are left out of the word reveal.
 */
function markNewUnits(node, from, clock) {
  if (from === Infinity) return { created: [], plain: 0, walked: false };

  /** @type {Array<{text: Text, start: number, value: string, li: Element | null}>} */
  const texts = [];
  /** @type {Array<{element: Element, start: number, li: Element | null}>} */
  const inlineCodes = [];
  const seenCodes = new Set();
  const animatedCodes = new Set();
  /** First readable offset of each list item's own text, so a freshly arrived
   * item's marker can wait for its first word instead of showing ahead of it. */
  const firstVisible = new Map();
  /** Repeated `closest()` walks per text node dominated a long tail; most text
   * nodes share one parent, so its ancestor flags are cached once. */
  const parentCache = new Map();
  const emptyInfo = { skip: false, li: null, inlineCode: null };
  const infoFor = (parent) => {
    if (!parent) return emptyInfo;
    let info = parentCache.get(parent);
    if (!info) {
      const skip = parent.closest("pre, .md-table") !== null;
      info = skip
        ? { skip: true, li: null, inlineCode: null }
        : { skip: false, li: parent.closest("li.md-li"), inlineCode: parent.closest("code.md-code") };
      parentCache.set(parent, info);
    }
    return info;
  };
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
  let offset = 0;
  while (walker.nextNode()) {
    const text = walker.currentNode;
    const value = text.nodeValue || "";
    const nodeEnd = offset + value.length;
    // `textContent` order is the readable order (this offset accumulates over
    // every node, skipped or not), so an offset taken from the previous render's
    // `textContent.length` stays comparable even though block code and table
    // text is skipped for animation. Text entirely before `from` is already on
    // screen: no rule needs to scan it again.
    if (nodeEnd <= from) {
      offset = nodeEnd;
      continue;
    }
    const info = infoFor(text.parentElement);
    if (info.skip) {
      offset = nodeEnd;
      continue;
    }
    const li = info.li;
    if (li && NON_SPACE.test(value)) {
      const first = offset + value.search(NON_SPACE);
      const known = firstVisible.get(li);
      if (known === undefined || first < known) firstVisible.set(li, first);
    }
    const inlineCode = info.inlineCode;
    if (inlineCode) {
      if (!seenCodes.has(inlineCode)) {
        seenCodes.add(inlineCode);
        // A whole code chip arriving after `from` fades as one element. A chip
        // already partly revealed (streaming inside an existing span) lets its
        // new words be wrapped by the normal text path below instead.
        if (NON_SPACE.test(value) && offset >= from) {
          inlineCodes.push({ element: inlineCode, start: offset, li });
          animatedCodes.add(inlineCode);
          offset = nodeEnd;
          continue;
        }
      } else if (animatedCodes.has(inlineCode)) {
        offset = nodeEnd;
        continue;
      }
    }
    if (NON_SPACE.test(value) && nodeEnd > from) texts.push({ text, start: offset, value, li });
    offset = nodeEnd;
  }
  const plain = offset;

  const units = [];
  for (const code of inlineCodes) units.push({ code, at: code.start, li: code.li });
  for (const { text, start, value, li } of texts) {
    // Only tokenize from the boundary at or before this batch's start; a 40 KB
    // paragraph with 20 new characters no longer runs the word regex over the
    // whole settled prefix on every delta.
    const localFrom = Math.max(0, from - start);
    if (localFrom >= value.length) continue;
    const sliceStart = localFrom <= 0 ? 0 : unitBoundary(value, localFrom);
    const slice = sliceStart === 0 ? value : value.slice(sliceStart);
    for (const match of slice.matchAll(UNIT_RE)) {
      if (!NON_SPACE.test(match[0])) continue;
      const index = sliceStart + match.index;
      const at = start + index;
      if (at < from) continue;
      units.push({ text, index, value: match[0], at, li });
    }
  }
  if (!units.length || units.length > REVEAL_MAX_UNITS) return { created: [], plain, walked: true };
  units.sort((a, b) => a.at - b.at);

  const { start, interval, now } = clock.plan(units.length);
  const byText = new Map();
  const markerLis = new Map();
  const created = [];
  let order = 0;
  for (const unit of units) {
    const delay = Math.max(0, start + order * interval - now);
    order += 1;
    // A list marker is a pseudo-element outside the word spans, so it would
    // otherwise render immediately while the item's first words are still
    // hidden by their reveal delay. Only the first unit of a wholly new item
    // (not one whose earlier words are already settled) schedules its marker.
    const li = unit.li;
    if (li && !markerLis.has(li) && !li.classList.contains("md-li-task")) {
      const first = firstVisible.get(li);
      if (first !== undefined && first >= from) markerLis.set(li, delay);
    }
    if (unit.code) {
      const code = unit.code.element;
      code.classList.add("md-u");
      code.dataset.reveal = "new";
      code.style.setProperty("--reveal-delay", `${delay.toFixed(1)}ms`);
      created.push(code);
      continue;
    }
    if (!byText.has(unit.text)) byText.set(unit.text, []);
    byText.get(unit.text).push({ ...unit, delay });
  }

  for (const [li, delay] of markerLis) {
    li.classList.add("md-li-reveal");
    li.style.setProperty("--reveal-delay", `${delay.toFixed(1)}ms`);
    created.push(li);
  }

  for (const [text, list] of byText) {
    const value = text.nodeValue || "";
    const fragment = document.createDocumentFragment();
    let cursor = 0;
    for (const unit of list) {
      if (unit.index > cursor) fragment.appendChild(document.createTextNode(value.slice(cursor, unit.index)));
      const span = el("span", { class: "md-u", dataset: { reveal: "new", revealWrap: "1" } });
      span.style.setProperty("--reveal-delay", `${unit.delay.toFixed(1)}ms`);
      span.textContent = unit.value;
      fragment.appendChild(span);
      created.push(span);
      cursor = unit.index + unit.value.length;
    }
    if (cursor < value.length) fragment.appendChild(document.createTextNode(value.slice(cursor)));
    text.parentNode.replaceChild(fragment, text);
  }
  return { created, plain, walked: true };
}

/** Clears one reveal marker: word spans collapse back to plain text, an
 * inline code chip keeps its element and only loses the fade class, and a
 * list item drops the marker animation class. */
function clearRevealNode(node) {
  if (!node?.parentNode) return;
  if (node.classList?.contains("md-li-reveal")) {
    node.classList.remove("md-li-reveal");
    node.style.removeProperty("--reveal-delay");
    return;
  }
  if (node.dataset?.revealWrap === "1") {
    node.replaceWith(document.createTextNode(node.textContent || ""));
    return;
  }
  node.classList.remove("md-u");
  delete node.dataset.reveal;
  node.style.removeProperty("--reveal-delay");
}

/** Replaces each fade span with its text, so a settled reply holds no extra
 * elements. Called when `streaming` turns false and, during a stream, once a
 * batch's transition has played. */
function unwrapRevealSpans(root) {
  for (const node of root.querySelectorAll(".md-u, .md-li-reveal")) clearRevealNode(node);
}

/** Unwraps only the spans one batch created, once that batch's fade has
 * played. Unwrapping every span in the reply from an earlier batch's timer
 * dropped the next batch's still-waiting spans to full opacity at once, which
 * made streamed text jump a paragraph at a time. */
function scheduleRevealCleanup(nodes) {
  if (!nodes.length) return;
  let longest = 0;
  for (const node of nodes) {
    // The delay was written inline by markNewUnits; reading it from the style
    // declaration avoids a getComputedStyle style flush for every node.
    const delay = parseFloat(node.style.getPropertyValue("--reveal-delay")) || 0;
    if (delay > longest) longest = delay;
  }
  setTimeout(() => {
    for (const node of nodes) clearRevealNode(node);
  }, longest + 220);
}

/** Renders a whole reply into `container` in one go. Used for user messages,
 * which are small and never streamed. `breaks` keeps single newlines as line
 * breaks (user input), while replies keep Markdown's soft-wrap rules. */
export function renderMarkdownInto(container, source, options = {}) {
  const text = String(source ?? "").replace(/\r\n?/g, "\n");
  const ctx = { defs: collectDefinitions(text), breaks: options.breaks === true };
  const blocks = parseBlocks(stripDefinitions(text));
  // Keep the same `.md` wrapper MarkdownView uses so the shared `.bubble .md`
  // block-rhythm rules (margin reset and block gaps) apply to user turns too.
  const root = el("div", { class: "md" });
  for (const block of blocks) root.appendChild(renderBlock(block, ctx));
  container.replaceChildren(root);
  for (const frame of container.querySelectorAll(".md-table")) {
    frame.syncOverflow();
    requestAnimationFrame(frame.syncOverflow);
  }
  return container;
}