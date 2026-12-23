/**
 * File-path references in agent output.
 *
 * Agents mention files in prose, inline code spans and tool output in several
 * shapes: `src/app.ts:42`, `./src/app.ts#L10-L20`, `\`package.json\``,
 * `D:\repo\src\app.ts:42`, `/repo/README.md`, `app/[locale]/page.tsx`,
 * `file.ts(12,5)`, and so on. These helpers recognize those shapes and turn
 * them into click targets for the panel. They are pure (no DOM) so the parser
 * can be unit-tested under plain Node.
 */

/** Absolute path for a reference, from the snapshot's project root. */
let projectRoot = "";
/** Project paths known to exist (files and their parent directories), keyed by
 * normalized absolute path. `null` until the page has loaded the project's file
 * list, so a path is never rendered as a link before it is verified. */
let knownPaths = null;
let knownWindows = false;
/** Whether the loaded file list is the whole project. A truncated or failed
 * scan cannot prove a path is missing, so links fall back to plausible-path
 * matching and let the plugin report a missing target on click. */
let knownPathsComplete = true;

export function setProjectRoot(root) {
  const next = String(root || "");
  if (next !== projectRoot) {
    projectRoot = next;
    knownPaths = null;
    knownPathsComplete = true;
  }
}

/** Replaces the existing-path index from the plugin's project file list and
 * returns the keys that appeared or disappeared, so callers can repaint only
 * the messages whose clickable references may have changed. */
export function setKnownPaths(files, options = {}) {
  const previous = knownPaths;
  const index = new Set();
  const root = normalizePath(projectRoot);
  knownWindows = /^[a-z]:\//i.test(root) || root.startsWith("//");
  const key = (value) => {
    const normalized = normalizePath(value);
    return knownWindows ? normalized.toLowerCase() : normalized;
  };
  const rootKey = key(root);
  if (projectRoot) index.add(rootKey);
  for (const file of files || []) {
    if (typeof file !== "string" || !file.trim()) continue;
    const absolute = key(resolveProjectPath(file));
    index.add(absolute);
    // Every ancestor directory up to the project root exists too, so folder
    // references and terminal working directories stay usable.
    let prefix = absolute;
    while (prefix.length > rootKey.length) {
      const cut = prefix.lastIndexOf("/");
      if (cut <= 0) break;
      prefix = prefix.slice(0, cut);
      index.add(prefix);
      if (prefix === rootKey) break;
    }
    if (projectRoot) index.add(rootKey);
  }
  const added = [];
  const removed = [];
  if (previous) {
    for (const entry of index) if (!previous.has(entry)) added.push(entry);
    for (const entry of previous) if (!index.has(entry)) removed.push(entry);
  } else {
    for (const entry of index) added.push(entry);
  }
  knownPaths = index;
  knownPathsComplete = options.complete !== false;
  return { added, removed };
}

/**
 * Display labels for a list of changed files: each path is shortened to its
 * file name, and only paths whose file name collides grow extra parent
 * directories until every label is unique (or the whole path is shown).
 * Returns labels in the same order as `paths`.
 */
export function shortenPathLabels(paths) {
  const list = Array.isArray(paths) ? paths : [];
  const parsed = list.map((value) => {
    const raw = String(value ?? "");
    const sep = raw.includes("\\") && !raw.includes("/") ? "\\" : "/";
    const parts = raw.split(/[\\/]/).filter(Boolean);
    return { parts, sep };
  });
  const labels = new Array(parsed.length).fill("");
  let pending = parsed.map((_, index) => index).filter((index) => parsed[index].parts.length > 0);
  let depth = 1;
  while (pending.length > 0) {
    const groups = new Map();
    for (const index of pending) {
      const { parts } = parsed[index];
      const take = Math.min(depth, parts.length);
      const key = parts.slice(parts.length - take).join("/");
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push(index);
    }
    const next = [];
    for (const [key, indexes] of groups) {
      if (indexes.length === 1 || indexes.every((index) => parsed[index].parts.length <= depth)) {
        for (const index of indexes) {
          const { parts, sep } = parsed[index];
          const take = Math.min(depth, parts.length);
          labels[index] = parts.slice(parts.length - take).join(sep);
        }
      } else {
        next.push(...indexes);
      }
    }
    pending = next;
    depth += 1;
  }
  return labels;
}

/** Drops the existence index (project closed / switched). */
export function clearKnownPaths() {
  knownPaths = null;
  knownPathsComplete = true;
}

export function pathIndexReady() {
  return knownPaths !== null;
}

/** Whether `value` names a file or directory that exists in the loaded project
 * index. Until the index has loaded, nothing is considered clickable. */
export function pathExists(value) {
  if (!knownPaths) return false;
  const path = String(value || "").trim();
  if (!path || /[\r\n\0]/.test(path)) return false;
  // A truncated or failed scan is not proof of absence: let plausible paths
  // stay clickable and let the plugin toast a genuinely missing target.
  if (!knownPathsComplete) return plausiblePath(path);
  let normalized = normalizePath(resolveProjectPath(path));
  if (knownWindows) normalized = normalized.toLowerCase();
  return knownPaths.has(normalized);
}

function plausiblePath(value) {
  if (/^[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(value)) return false;
  if (isAbsolutePath(value) || /[\\/]/.test(value)) return true;
  return looksLikeFilename(value, true) || KNOWN_FILENAMES.has(value.toLowerCase());
}

function normalizePath(value) {
  let text = String(value || "").replace(/\\/g, "/");
  let prefix = "";
  if (/^[A-Za-z]:\//.test(text)) {
    prefix = `${text.slice(0, 2).toLowerCase()}/`;
    text = text.slice(3);
  } else if (text.startsWith("//")) {
    prefix = "//";
    text = text.slice(2);
  } else if (text.startsWith("/")) {
    prefix = "/";
    text = text.slice(1);
  }
  const parts = [];
  for (const part of text.split("/")) {
    if (!part || part === ".") continue;
    if (part === "..") {
      if (parts.length) parts.pop();
      continue;
    }
    parts.push(part);
  }
  const result = `${prefix}${parts.join("/")}`;
  return result.replace(/\/+$/, "") || "/";
}

/** Whether `value` is already an absolute (POSIX, Windows drive or UNC) path. */
export function isAbsolutePath(value) {
  const path = String(value || "");
  return path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path) || path.startsWith("\\\\");
}

/** Resolves a relative reference against the project root; absolute paths pass
 * through unchanged. Keeps the caller's separator style where it matters. */
export function resolveProjectPath(rel) {
  const value = String(rel ?? "");
  if (!value) return value;
  if (isAbsolutePath(value)) return value;
  if (!projectRoot) return value;
  const root = projectRoot.replace(/[\\/]+$/, "");
  const sep = root.includes("\\") ? "\\" : "/";
  const relPath = value.replace(/^\.([\\/])/, "").replace(/[\\/]+/g, sep);
  return `${root}${sep}${relPath}`;
}

/** Extensions that make a bare filename (`package.json`) recognizable without
 * a directory prefix. Deliberately excludes ambiguous words like `.log`
 * (`console.log`) that would turn ordinary code spans into file links. */
const KNOWN_EXTENSIONS = new Set([
  "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "json", "jsonc", "json5",
  "md", "markdown", "mdx", "txt", "rst", "adoc", "tex",
  "yaml", "yml", "toml", "ini", "cfg", "conf", "properties", "env", "xml",
  "html", "htm", "xhtml", "css", "scss", "sass", "less", "styl", "vue", "svelte", "astro",
  "py", "pyi", "pyx", "rb", "erb", "gemspec", "go", "mod", "sum",
  "java", "kt", "kts", "scala", "groovy", "gradle", "c", "h", "cc", "cpp", "cxx", "hpp", "hh",
  "cs", "fs", "fsx", "swift", "m", "mm", "dart", "lua", "r", "pl", "pm", "php",
  "rs", "sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd",
  "sql", "graphql", "gql", "proto", "cmake", "tf", "tfvars", "hcl", "nix", "zig", "v",
  "ex", "exs", "erl", "hrl", "clj", "cljs", "elm", "hs", "ml",
  "csv", "tsv", "svg", "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "pdf",
  "zip", "gz", "tar", "lock", "map", "wasm", "plist", "xib", "storyboard",
]);

const KNOWN_FILENAMES = new Set([
  "makefile", "gnumakefile", "dockerfile", "containerfile", "vagrantfile",
  "procfile", "gemfile", "rakefile", "jenkinsfile", "cmakelists.txt",
  "license", "licence", "readme", "changelog", "authors", "notice", "copying",
  "cargo.toml", "cargo.lock", "package.json", "package-lock.json", "pnpm-lock.yaml",
  "yarn.lock", "tsconfig.json", "jsconfig.json", "go.mod", "go.sum",
]);

// Path segments in flowing text stay ASCII so Chinese prose directly before or
// after a path (`修改src/a.ts文件`) is never absorbed into the path token.
// Brackets and parentheses are allowed inside a path (`app/[id]/page.tsx`,
// `src/(auth)/login.tsx`) but a token never starts with one, so a Markdown link
// or a parenthesised remark is not mistaken for a path. A path body must have
// balanced brackets (checked in `validPathBody`).
const SEG = "[A-Za-z0-9_,.@+~$%&=!^\\-\\[\\]()]";
const START = "[A-Za-z0-9_.~@+$%&=!^-]";
const PATH_ATOM = `(?:${SEG}+[\\\\/])*${SEG}+`;
const PATH_RE = new RegExp(
  `(?:[A-Za-z]:[\\\\/]|\\\\\\\\|/|\\.{1,2}[\\\\/])${PATH_ATOM}|${START}${SEG}*(?:[\\\\/]${SEG}*)+`,
  "y",
);

const BOUNDARY_JOIN = /[A-Za-z0-9_.@+\-~\\/%:]/;

/** Whether a path may start at `index`. Latin letters, digits and path-join
 * characters before it mean this is the middle of a token; whitespace,
 * punctuation and CJK characters are boundaries, so `修改src/a.ts` still finds
 * the path. `]` and `:` are joiners too: they suppress the tail of a bracketed
 * path (`[id]/page.tsx`) and the path inside a URL (`file:///D:/a.ts`). */
export function isPathBoundary(text, index) {
  if (index <= 0) return true;
  const previous = text[index - 1];
  if (previous === "]" || previous === ")") return false;
  return !BOUNDARY_JOIN.test(previous);
}

function atBoundary(text, index) {
  return isPathBoundary(text, index);
}

function looksLikeFilename(name, permissiveExtension = false) {
  const value = String(name || "");
  if (!value) return false;
  const lower = value.toLowerCase();
  if (KNOWN_FILENAMES.has(lower)) return true;
  // A dotfile such as `.env` or `.gitignore`.
  if (/^\.[A-Za-z0-9][A-Za-z0-9._-]*$/.test(value) && /\.[A-Za-z]/.test(value)) return true;
  const match = /^(.*)\.([A-Za-z][A-Za-z0-9]{0,7})$/.exec(value);
  if (!match) return false;
  const base = match[1];
  const ext = match[2].toLowerCase();
  if (!base || !/[A-Za-z0-9]/.test(base)) return false;
  if (KNOWN_EXTENSIONS.has(ext)) return true;
  return permissiveExtension;
}

function balancedBrackets(value) {
  let paren = 0;
  let bracket = 0;
  let brace = 0;
  for (const ch of value) {
    if (ch === "(") paren += 1;
    else if (ch === ")") {
      paren -= 1;
      if (paren < 0) return false;
    } else if (ch === "[") bracket += 1;
    else if (ch === "]") {
      bracket -= 1;
      if (bracket < 0) return false;
    } else if (ch === "{") brace += 1;
    else if (ch === "}") {
      brace -= 1;
      if (brace < 0) return false;
    }
  }
  return paren === 0 && bracket === 0 && brace === 0;
}

function hasStrayComma(value) {
  let paren = 0;
  for (const ch of value) {
    if (ch === "(") paren += 1;
    else if (ch === ")") paren = Math.max(0, paren - 1);
    else if (ch === "," && paren === 0) return true;
  }
  return false;
}

/** Whether a bare path body (already stripped of line suffix) names a file or
 * directory plausibly enough to make clickable. */
function validPathBody(value, options = {}) {
  const path = String(value || "");
  if (!path || path.length > 4096 || /[\r\n\t\0]/.test(path)) return false;
  if (!balancedBrackets(path) || hasStrayComma(path)) return false;
  if (/^[A-Za-z]:[\\/]/.test(path)) {
    return path.slice(3).trim().length > 0;
  }
  if (path.startsWith("\\\\")) {
    return /^\\\\[^\\/]+[\\/][^\\/]+/.test(path);
  }
  if (path.startsWith("/")) {
    if (path.startsWith("//")) return false;
    return path.length > 1 && path.slice(1).trim().length > 0;
  }
  if (/^\.{1,2}[\\/]/.test(path)) {
    const rest = path.replace(/^\.{1,2}[\\/]/, "").trim();
    return rest.length > 0 && !/^\.{1,2}$/.test(rest);
  }
  const normalized = path.replace(/\\/g, "/");
  if (normalized.startsWith("//")) return false;
  const trailingSlash = normalized.endsWith("/");
  const parts = normalized.split("/").filter(Boolean);
  if (parts.length === 0 || parts.some((part) => part === "." || part === "..")) return false;
  if (parts.length === 1) {
    if (!options.singleSegment) return false;
    return looksLikeFilename(parts[0], options.permissiveExtension === true);
  }
  if (trailingSlash) return parts.some((part) => /\p{L}/u.test(part));
  const lastPart = parts[parts.length - 1];
  // A numeric tail (`/api/users/1`) is an endpoint, not a file name.
  if (/^\d+$/.test(lastPart)) return false;
  return looksLikeFilename(lastPart, true);
}

function parseSuffix(text, from) {
  const rest = text.slice(from);
  let line = 0;
  let column = 0;
  let end = from;
  const colon = /^:(\d+)(?::(\d+)|-(\d+))?/.exec(rest);
  if (colon) {
    line = Number(colon[1]);
    if (colon[2]) column = Number(colon[2]);
    end += colon[0].length;
  } else {
    const hash = /^#L(\d+)(?:-L?(\d+))?/i.exec(rest);
    if (hash) {
      line = Number(hash[1]);
      end += hash[0].length;
    } else {
      // Compiler diagnostics: `src/app.ts(12,5)`.
      const paren = /^\((\d+)(?:,(\d+))?\)/.exec(rest);
      if (paren) {
        line = Number(paren[1]);
        if (paren[2]) column = Number(paren[2]);
        end += paren[0].length;
      }
    }
  }
  return { line, column, end };
}

/** Trims sentence punctuation and an unmatched closing bracket from the end of
 * a path candidate; returns the new end offset. */
function trimPathEnd(source, index, end) {
  let coreEnd = end;
  // A top-level comma separates list items / prose clauses, not one path;
  // commas inside parentheses (`file.ts(12,5)`) stay.
  let depth = 0;
  for (let cursor = index; cursor < coreEnd; cursor += 1) {
    const ch = source[cursor];
    if (ch === "(") depth += 1;
    else if (ch === ")") depth = Math.max(0, depth - 1);
    else if (ch === "," && depth === 0) {
      coreEnd = cursor;
      break;
    }
  }
  while (coreEnd > index && /[.,!?]/.test(source[coreEnd - 1])) coreEnd -= 1;
  while (coreEnd > index) {
    const last = source[coreEnd - 1];
    if (last !== ")" && last !== "]" && last !== "}") break;
    const open = last === ")" ? "(" : last === "]" ? "[" : "{";
    let balance = 0;
    const raw = source.slice(index, coreEnd);
    for (const ch of raw) {
      if (ch === open) balance += 1;
      else if (ch === last) balance -= 1;
    }
    if (balance >= 0) break;
    coreEnd -= 1;
  }
  return coreEnd;
}

/**
 * Matches one path reference starting at `index` in flowing text (no spaces in
 * the path). Returns null when the text there is not a path.
 * @param {string} text
 * @param {number} index
 * @param {{singleSegment?: boolean, permissiveExtension?: boolean, gitPrefix?: boolean}} [options]
 */
export function matchPathRefAt(text, index, options = {}) {
  const source = String(text ?? "");
  if (index < 0 || index >= source.length) return null;
  if (source[index] === "(" || source[index] === "[" || source[index] === "{") return null;
  PATH_RE.lastIndex = index;
  const match = PATH_RE.exec(source);
  if (!match) return null;
  let rawsource = match[0];
  let coreEnd = index + rawsource.length;
  coreEnd = trimPathEnd(source, index, coreEnd);
  if (coreEnd <= index) return null;
  let raw = source.slice(index, coreEnd);

  let path = raw;
  let line = 0;
  let column = 0;
  let end = coreEnd;

  // `src/app.ts(12,5)` is parsed as one path token because parentheses are path
  // characters, so split the compiler-style line/column suffix off here.
  const compiler = /^(.*?)\((\d+)(?:,(\d+))?\)$/.exec(raw);
  if (compiler && validPathBody(compiler[1], options)) {
    path = compiler[1];
    line = Number(compiler[2]);
    if (compiler[3]) column = Number(compiler[3]);
  } else {
    const suffix = parseSuffix(source, coreEnd);
    if (suffix.line > 0) {
      line = suffix.line;
      column = suffix.column;
      end = suffix.end;
      const next = source[end] || "";
      // `foo:12/bar` is not a path with line 12.
      if (next === "/" || next === "\\") return null;
    }
  }

  if (options.gitPrefix && /^(?:a|b)[\\/]/.test(path) && path.length > 2) {
    path = path.slice(2);
  }
  if (!validPathBody(path, options)) return null;
  return {
    index,
    end,
    path,
    line,
    column,
    label: source.slice(index, end),
  };
}

/** Parses a `file://` URL into a path reference, or null. */
function parseFileUrl(token) {
  let rest = token.replace(/^file:\/\//i, "");
  // `file:///D:/repo/a.ts` (Windows) → `D:/repo/a.ts`; `file:///repo/a.ts` stays absolute.
  if (/^\/+[A-Za-z]:[\\/]/.test(rest)) rest = rest.replace(/^\/+/, "");
  else if (rest.startsWith("//")) rest = rest.slice(2); // file://host/share → host/share
  const parsed = parsePathText(rest);
  if (!parsed) return null;
  return parsed;
}

const URL_SCHEME = /^[A-Za-z][A-Za-z0-9+.-]*:\/\//;
const URL_TOKEN = /^[A-Za-z][A-Za-z0-9+.-]*:\/\/[^\s"'`<>]+/;

/**
 * Finds every path reference in a block of plain text (tool output, terminal
 * output). Quoted paths (including paths with spaces), `file://` URLs and
 * compiler line suffixes are understood; ordinary URLs and prose punctuation
 * are left alone.
 * @param {string} text
 * @param {{singleSegment?: boolean}} [options]
 */
export function findPathRefs(text, options = {}) {
  const source = String(text ?? "");
  const refs = [];
  let index = 0;
  let diffHeader = false;
  let lineOptions = options;
  while (index < source.length) {
    if (index === 0 || source[index - 1] === "\n") {
      let endOfLine = source.indexOf("\n", index);
      if (endOfLine < 0) endOfLine = source.length;
      diffHeader = /^(?:diff --git |\+\+\+ |--- |rename from |rename to |copy from |copy to )/.test(
        source.slice(index, endOfLine),
      );
      lineOptions = diffHeader ? { ...options, gitPrefix: true } : options;
    }

    if (atBoundary(source, index)) {
      // A complete `scheme://…` URL is one token: skip it so its path-looking
      // tail (`file:///D:/repo/a.ts` → `/repo/a.ts`) is never linked, except
      // `file://` URLs which become file references themselves.
      if (URL_SCHEME.test(source.slice(index, index + 24))) {
        const url = URL_TOKEN.exec(source.slice(index));
        if (url) {
          if (/^file:\/\//i.test(url[0])) {
            let urlText = url[0];
            while (/[),;!?.]+$/.test(urlText)) urlText = urlText.slice(0, -1);
            const parsed = parseFileUrl(urlText);
            if (parsed) {
              refs.push({
                index,
                end: index + urlText.length,
                path: parsed.path,
                line: parsed.line,
                column: parsed.column,
                label: urlText,
              });
            }
          }
          index += url[0].length;
          continue;
        }
      }

      // Quoted or backticked values: a whole quoted path (including one with
      // spaces) is one reference; a quoted phrase containing slashes is skipped
      // so only a wrong tail fragment is never linked.
      const quote = source[index];
      if (quote === '"' || quote === "'" || quote === "`") {
        const close = source.indexOf(quote, index + 1);
        if (close > index + 1 && !source.slice(index + 1, close).includes("\n")) {
          const inner = source.slice(index + 1, close);
          const parsed = /^file:\/\//i.test(inner) ? parseFileUrl(inner) : parsePathText(inner, options);
          if (parsed) {
            let line = parsed.line;
            let column = parsed.column;
            if (line === 0) {
              // Python traceback: `File "/path/a.py", line 10`.
              const traceback = /^\s*,\s*line\s+(\d+)/i.exec(source.slice(close + 1));
              if (traceback) line = Number(traceback[1]);
            }
            refs.push({
              index: index + 1,
              end: close,
              path: parsed.path,
              line,
              column,
              label: inner,
            });
            index = close + 1;
            continue;
          }
          if (/[\\/]/.test(inner)) {
            index = close + 1;
            continue;
          }
        }
      }

      const ref = matchPathRefAt(source, index, lineOptions);
      if (ref) {
        refs.push(ref);
        index = ref.end;
        continue;
      }
    }
    index += 1;
  }
  return refs;
}

/** Splits a line suffix (`:12`, `:12:5`, `:12-20`, `#L12-L20`, `(12,5)`,
 * ` (line 12)`) off an already-trimmed path string. */
function splitFullSuffix(source) {
  const colon = /^(.*?):(\d+)(?::(\d+)|-(\d+))?$/.exec(source);
  if (colon && colon[1].trim() !== "") {
    return {
      body: colon[1],
      line: Number(colon[2]),
      column: colon[3] ? Number(colon[3]) : 0,
    };
  }
  const hash = /^(.*?)#L(\d+)(?:-L?(\d+))?$/i.exec(source);
  if (hash) {
    return { body: hash[1], line: Number(hash[2]), column: 0 };
  }
  const compiler = /^(.*?)\((\d+)(?:,(\d+))?\)$/.exec(source);
  if (compiler) {
    return {
      body: compiler[1],
      line: Number(compiler[2]),
      column: compiler[3] ? Number(compiler[3]) : 0,
    };
  }
  const paren = /^(.*?)\s+\((?:line|lines)\s+(\d+)(?:-\d+)?\)$/i.exec(source);
  if (paren) {
    return { body: paren[1], line: Number(paren[2]), column: 0 };
  }
  return { body: source, line: 0, column: 0 };
}

/**
 * Parses a whole text value (an inline code span, a copied path) as one path
 * reference. Unlike flowing-text scanning this accepts paths containing
 * spaces, and a bare filename when it looks like a known file.
 * @param {string} text
 * @param {{singleSegment?: boolean, permissiveExtension?: boolean}} [options]
 */
export function parsePathText(text, options = {}) {
  const source = String(text ?? "").trim();
  if (!source || source.length > 4096 || /[\r\n\0]/.test(source)) return null;
  if (/^[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(source)) return null;
  const { body, line, column } = splitFullSuffix(source);
  const path = body.trim();
  if (!path) return null;
  if (/[\s]/.test(path)) {
    // A path with spaces: require a real path shape (prefix, slash or known
    // filename) rather than an arbitrary phrase such as `npm test` or a quoted
    // command like `cat src/a.ts`. Relative paths may keep spaces after the
    // first segment (`src/my file.ts`); absolute paths (often quoted, such as
    // `C:\Program Files\app\main.ts`) are accepted as a whole.
    if (!isAbsolutePath(path)) {
      const hasSeparator = /[\\/]/.test(path);
      if (!hasSeparator) {
        if (!looksLikeFilename(path, false)) return null;
      } else {
        const firstSegment = path.split(/[\\/]/)[0];
        if (!firstSegment || /\s/.test(firstSegment)) return null;
      }
    }
  }
  if (!validPathBody(path, { singleSegment: true, permissiveExtension: options.permissiveExtension })) {
    return null;
  }
  return { path, line, column };
}
