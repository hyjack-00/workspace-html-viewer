import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const ROOT = path.resolve(import.meta.dirname, "..");
const markedSrc = fs.readFileSync(path.join(ROOT, "assets/vendor/marked.min.js"), "utf8");
const assistantSrc = fs.readFileSync(path.join(ROOT, "assets/assistant.js"), "utf8");

test("marked@12 renders headings, bold, italic, code, blockquote, and tables to HTML", () => {
  const ctx = {};
  ctx.window = ctx;
  ctx.self = ctx;
  ctx.globalThis = ctx;
  vm.runInNewContext(markedSrc, ctx);

  assert.equal(typeof ctx.marked.parse, "function");
  const md = [
    "# Main Title",
    "",
    "Paragraph with **bold**, *italic*, ~~strike~~, and `inline_code`.",
    "",
    "> Quoted note",
    "",
    "| Col A | Col B |",
    "| --- | --- |",
    "| 1 | 2 |",
    "",
    "```rust",
    "fn main() {}",
    "```",
  ].join("\n");

  const html = ctx.marked.parse(md, { gfm: true, breaks: false });
  assert.match(html, /<h1>Main Title<\/h1>/);
  assert.match(html, /<strong>bold<\/strong>/);
  assert.match(html, /<em>italic<\/em>/);
  assert.match(html, /<del>strike<\/del>/);
  assert.match(html, /<code>inline_code<\/code>/);
  assert.match(html, /<blockquote>/);
  assert.match(html, /<table>/);
  assert.match(html, /<pre><code class="language-rust">/);
});

test("assistant.js detects DOMPurify when exported as a function (real browser UMD behavior)", () => {
  assert.doesNotMatch(
    assistantSrc,
    /typeof\s+window\.DOMPurify\s*===\s*["']object["']/,
    "DOMPurify UMD export is a function in browsers; never require typeof === 'object'"
  );
  assert.match(
    assistantSrc,
    /typeof\s+window\.DOMPurify\.sanitize\s*===\s*["']function["']/
  );
  assert.match(
    assistantSrc,
    /typeof\s+window\.marked\.parse\s*===\s*["']function["']/
  );
});

test("assistant.js enforces strict Markdown allowlist in DOMPurify (no class/style UI impersonation)", () => {
  assert.doesNotMatch(assistantSrc, /USE_PROFILES\s*:\s*\{\s*html\s*:\s*true/);
  assert.match(assistantSrc, /ALLOWED_TAGS\s*:\s*MD_ALLOWED_TAGS/);
  assert.match(assistantSrc, /ALLOWED_ATTR\s*:\s*MD_ALLOWED_ATTR/);
  assert.match(assistantSrc, /ALLOW_DATA_ATTR\s*:\s*false/);
});
