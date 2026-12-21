// Run against either the Vite dev server or a production preview.
import assert from "node:assert/strict";
import pages from "./src/generated/pages.json" with { type: "json" };

const origin = new URL(process.argv[2]).origin;

async function read(path, type, headers = {}) {
  const response = await fetch(origin + path, { redirect: "error", headers });
  assert.equal(response.status, 200, path);
  assert.equal(response.headers.get("content-type")?.split(";")[0], type, path);
  return response.text();
}

const index = await read("/llms.txt", "text/plain");
const full = await read("/llms-full.txt", "text/plain");
assert.ok(full.includes("# Sessions, displays, and remote unlock"));
assert.doesNotMatch(full, /\{\{origin\}\}/);

const paths = pages.map((p) => p.markdownPath);
const listed = [...index.matchAll(/\]\(([^)]+)\)/g)]
  .map((match) => match[1])
  .filter((href) => href.endsWith(".md"));
assert.deepEqual(listed.sort(), paths.map((path) => origin + path).sort());

const htmlPages = new Map();
const links = [];
for (const path of paths) {
  const htmlPath = path === "/index.md" ? "/" : path.slice(0, -3);
  const html = await read(htmlPath, "text/html");
  assert.ok(
    html.includes(`rel="alternate" type="text/markdown" href="${path}"`),
    path,
  );
  assert.ok(html.includes(`href="${path}"`), path);
  htmlPages.set(path, html);

  const markdown = await read(path, "text/markdown");
  assert.match(markdown, /^# /, path);
  assert.doesNotMatch(markdown, /\{\{origin\}\}/, path);

  // Content negotiation: Accept: text/markdown returns the exact raw markdown.
  const negotiated = await read(htmlPath, "text/markdown", {
    Accept: "text/markdown",
  });
  assert.equal(negotiated, markdown, `negotiated ${htmlPath}`);

  if (path === "/index.md") {
    const prompt = html.match(/<p id="prompt-text">([^<]+)<\/p>/)?.[1];
    assert.ok(prompt && markdown.includes(prompt), "homepage prompt");
  }

  for (const [, href] of markdown.matchAll(/\]\(([^)]+)\)/g)) {
    const url = new URL(href, origin + path);
    if (url.origin === origin) links.push(url);
  }
}

for (const url of links) {
  const html = htmlPages.get(url.pathname);
  assert.ok(html, url.href);
  if (url.hash) assert.ok(html.includes(`id="${url.hash.slice(1)}"`), url.href);
}

for (const path of [
  "/README.md",
  "/guides/missing.md",
  "/LLMS.txt",
  "/AGENTS.md",
]) {
  const response = await fetch(origin + path);
  assert.equal(response.status, 404, path);
}

console.log(
  `${origin}: ${paths.length} HTML/Markdown pairs, ${listed.length} llms.txt entries, Accept:text/markdown, ${links.length} internal links, and 404 checks passed`,
);
