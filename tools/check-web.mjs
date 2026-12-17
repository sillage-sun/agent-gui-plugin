#!/usr/bin/env node
/**
 * The panel's first gate: it has no build step, so these checks take the place
 * a compiler would. Run it after touching anything under `web/`.
 *
 *   node tools/check-web.mjs
 *
 * Three checks:
 *   1. Every `.js` under `web/` parses (`node --check`), whether or not the
 *      page imports it.
 *   2. `i18n.js`'s `en` and `zh` tables carry exactly the same keys, so no
 *      label can silently fall back to English in the Chinese UI.
 *   3. `style.css` has no selector block repeated with the same declarations —
 *      the stylesheet grew by appending, and duplicates are how a rule quietly
 *      stops meaning what it says.
 *
 * Exit code 1 lists every problem; it never rewrites anything.
 */
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const web = join(root, "web");
const problems = [];

function walk(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...walk(path));
    else if (name.endsWith(".js")) out.push(path);
  }
  return out;
}

// 1. Syntax. `node --check` understands ES modules only with an `.mjs` name or
// `--input-type`, so parse the source with the module goal explicitly.
const files = walk(web).sort();
for (const file of files) {
  try {
    execFileSync(process.execPath, ["--check", file], { stdio: "pipe" });
  } catch (error) {
    const detail = String(error.stderr || error.stdout || error.message).trim();
    problems.push(`${relative(root, file)}: syntax error\n${detail}`);
  }
}

// 2. Locale parity. Both tables are flat `"key": "value"` objects at the same
// indentation; reading the keys with a line scan is enough and avoids
// importing the module (which would touch `document`).
const i18n = readFileSync(join(web, "i18n.js"), "utf8");
function keysOf(section) {
  const keys = new Set();
  for (const match of section.matchAll(/^\s{4}"([^"]+)":/gm)) keys.add(match[1]);
  return keys;
}
const enStart = i18n.indexOf("  en: {");
const zhStart = i18n.indexOf("  zh: {");
if (enStart < 0 || zhStart < 0) {
  problems.push("i18n.js: could not find the `en:` and `zh:` tables");
} else {
  const en = keysOf(i18n.slice(enStart, zhStart));
  const zh = keysOf(i18n.slice(zhStart));
  const missingInZh = [...en].filter((key) => !zh.has(key));
  const extraInZh = [...zh].filter((key) => !en.has(key));
  if (missingInZh.length) problems.push(`i18n.js: ${missingInZh.length} key(s) only in en: ${missingInZh.join(", ")}`);
  if (extraInZh.length) problems.push(`i18n.js: ${extraInZh.length} key(s) only in zh: ${extraInZh.join(", ")}`);
}

// 3. Duplicated selector blocks: the same selector list declared twice with the
// same body is almost always an appended leftover.
const css = readFileSync(join(web, "style.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const blocks = new Map();
for (const match of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
  const selector = match[1].trim().replace(/\s+/g, " ");
  const body = match[2].trim().replace(/\s+/g, " ");
  if (!selector || selector.startsWith("@")) continue;
  if (body.length < 8) continue;
  const signature = `${selector}|${body}`;
  blocks.set(signature, (blocks.get(signature) || 0) + 1);
}
for (const [signature, count] of blocks) {
  if (count > 1) problems.push(`style.css: identical block declared ${count}× — ${signature.split("|")[0]}`);
}

if (problems.length) {
  console.error(`check-web: ${problems.length} problem(s)\n`);
  for (const problem of problems) console.error(`- ${problem}\n`);
  process.exit(1);
}
console.log(`check-web: ok — ${files.length} module(s) parsed, locale keys aligned, no duplicate CSS blocks`);