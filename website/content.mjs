import { readFileSync, mkdirSync, writeFileSync, existsSync } from "node:fs";
import { resolve, dirname, relative } from "node:path";
import MarkdownIt from "markdown-it";
import highlight from "highlight.js";
import Slugger from "github-slugger";

const read = (file) => readFileSync(file, "utf8");
const root = resolve(import.meta.dirname, "..");
const repoBlob = "https://github.com/bgub/frostlight/blob/main/";
const overview = resolve(import.meta.dirname, "overview.md.in");

const pagesSpec = [
  {
    path: overview,
    section: "",
    slug: "",
    file: "overview",
    navTitle: "Overview",
    summary:
      "Per-window Mac app streaming to Linux/Wayland, copy-pasteable agent install prompt, and quick start.",
  },
  {
    path: resolve(root, "docs/install.md"),
    section: "guides",
    slug: "install",
    file: "install",
    navTitle: "Install & uninstall",
    summary:
      "Build the macOS host and Linux viewer, verify SSH fingerprints, and configure optional remote unlock.",
  },
  {
    path: resolve(root, "docs/sessions.md"),
    section: "guides",
    slug: "sessions",
    file: "sessions",
    navTitle: "Sessions & Screen Sharing",
    summary:
      "How shared login sessions, frostlight Stage, clean-room SRP-6a remote unlock, and TCC/Gatekeeper click forwarding work.",
  },
  {
    path: resolve(root, "crates/frostlight-launcher/LINUX.md"),
    section: "guides",
    slug: "linux",
    file: "linux",
    navTitle: "Linux controls & files",
    summary:
      "Wayland shortcuts, pinned app entries, clipboard transfers, and drag-and-drop file handling.",
  },
  {
    path: resolve(root, "docs/compatibility.md"),
    section: "guides",
    slug: "compatibility",
    file: "compatibility",
    navTitle: "Compatibility",
    summary:
      "Supported Wayland compositors, Vulkan/SDL requirements, and distribution notes.",
  },
  {
    path: resolve(root, "docs/manager.md"),
    section: "guides",
    slug: "manager",
    file: "manager",
    navTitle: "Connection manager",
    summary:
      "Persistent SSH control sockets, catalog caching, and systemd user integration.",
  },
  {
    path: resolve(root, "docs/tray.md"),
    section: "guides",
    slug: "tray",
    file: "tray",
    navTitle: "Linux tray",
    summary: "StatusNotifierItem panel icon for connected Macs.",
  },
  {
    path: resolve(root, "ARCHITECTURE.md"),
    section: "architecture",
    slug: "overview",
    file: "architecture",
    navTitle: "How Frostlight works",
    summary:
      "Process boundaries from launcher and SSH queries to ScreenCaptureKit, VideoToolbox, QUIC, and SDL.",
  },
  {
    path: resolve(root, "docs/transport.md"),
    section: "architecture",
    slug: "transport",
    file: "transport",
    navTitle: "Stream transport",
    summary: "FROST2 framing, QUIC transport, SSH fallback, and recovery.",
  },
  {
    path: resolve(root, "docs/adaptive.md"),
    section: "architecture",
    slug: "adaptive",
    file: "adaptive",
    navTitle: "Adaptive video",
    summary: "Mac-side bitrate and frame pacing feedback loop.",
  },
  {
    path: resolve(root, "docs/decoder.md"),
    section: "architecture",
    slug: "decoder",
    file: "decoder",
    navTitle: "H.264 decoding",
    summary: "Native FFmpeg h264 / VA-API decoding on Linux.",
  },
  {
    path: resolve(root, "docs/pacing.md"),
    section: "architecture",
    slug: "pacing",
    file: "pacing",
    navTitle: "Upload pacing",
    summary: "RTT-aware pacing for clipboard and file uploads.",
  },
  {
    path: resolve(root, "docs/resident-host.md"),
    section: "architecture",
    slug: "resident-host",
    file: "resident-host",
    navTitle: "Resident query bridge",
    summary: "Low-latency resident Mac metadata queries over SSH.",
  },
  {
    path: resolve(root, "docs/protocol-assessment.md"),
    section: "architecture",
    slug: "why-ssh",
    file: "why-ssh",
    navTitle: "Why SSH",
    summary: "Why Frostlight bootstraps sessions over OpenSSH.",
  },
  {
    path: resolve(root, "SECURITY.md"),
    section: "reference",
    slug: "security",
    file: "security",
    navTitle: "Security",
    summary:
      "Trust boundaries for SSH, local sockets, remote unlock, input, and clipboard transfers.",
  },
  {
    path: resolve(root, "docs/licensing.md"),
    section: "reference",
    slug: "licensing",
    file: "licensing",
    navTitle: "Licensing",
    summary: "MPL-2.0 source license and third-party notices.",
  },
  {
    path: resolve(root, "docs/source.md"),
    section: "reference",
    slug: "source",
    file: "source",
    navTitle: "Source export",
    summary: "Reproducible alpha source allowlist and preflight verification.",
  },
  {
    path: resolve(root, "CONTRIBUTING.md"),
    section: "reference",
    slug: "contributing",
    file: "contributing",
    navTitle: "Contributing",
    summary: "Build commands, test suites, and bug reporting.",
  },
];

const sources = new Map(pagesSpec.map((spec) => [spec.path, spec]));
export const inputs = [...sources.keys()];

function route(page) {
  return page.section ? "/" + page.section + "/" + page.slug : "/";
}

const md = new MarkdownIt({
  highlight(code, lang) {
    if (lang && highlight.getLanguage(lang))
      return highlight.highlight(code, { language: lang }).value;
    return "";
  },
});

const output = resolve(import.meta.dirname, "src/generated");
function save(name, data) {
  const path = resolve(output, name + ".json");
  const json = JSON.stringify(data);
  if (!existsSync(path) || read(path) !== json) writeFileSync(path, json);
}

export function generate() {
  mkdirSync(resolve(output, "articles"), { recursive: true });
  mkdirSync(resolve(output, "agent"), { recursive: true });
  const index = [];
  const documents = {};
  const links = [];
  const ids = new Map();
  let homePrompt = "";

  for (const [file, page] of sources) {
    let markdown = read(file);
    const [first, ...lines] = markdown.split("\n");
    const body = lines.join("\n").trimStart();
    const promptMatch =
      file === overview
        ? body.match(/## Prompt for your coding agent\n+([^\n]+)\n+/)
        : null;
    if (file === overview) {
      if (!promptMatch) throw Error("Missing coding agent prompt in overview.md.in");
      homePrompt = promptMatch[1];
    }

    const title = first.replace(/^# /, "").trim();
    const slugger = new Slugger();
    const headings = [];
    // On the homepage, render the prompt in its dedicated interactive card above the prose.
    const renderBody = promptMatch
      ? body.replace(promptMatch[0], "")
      : body;
    const tokens = md.parse(renderBody, {});

    for (const [i, token] of tokens.entries()) {
      if (token.type === "heading_open") {
        const text = tokens[i + 1].children.map((t) => t.content).join("");
        const id = slugger.slug(text);
        token.attrSet("id", id);
        headings.push({ id, text, level: token.tag });
      }
      for (const child of token.children ?? []) {
        if (child.type !== "link_open") continue;
        const href = child.attrGet("href");
        if (!href) continue;
        const [rawPath, hash] = href.split("#");
        if (
          (rawPath.startsWith("https://") || rawPath.startsWith("http://")) &&
          !rawPath.startsWith(repoBlob)
        ) {
          continue;
        }
        const target = rawPath.startsWith(repoBlob)
          ? resolve(root, rawPath.slice(repoBlob.length))
          : rawPath
            ? resolve(dirname(file), rawPath)
            : file;

        const dest = sources.get(target);
        if (dest) {
          links.push({ file, target, hash });
          if (rawPath) {
            const url = route(dest);
            const fragment = hash ? "#" + hash : "";
            child.attrSet("href", url + fragment);
            markdown = markdown.replaceAll(
              "](" + href + ")",
              "]({{origin}}" +
                (url === "/" ? "/index" : url) +
                ".md" +
                fragment +
                ")",
            );
          }
          continue;
        }

        // Non-doc repo paths (Rust/Obj-C source files, LICENSE, scripts) link to GitHub.
        const rel = relative(root, target).replaceAll("\\", "/");
        if (!rel.startsWith("..") && existsSync(target)) {
          const fragment = hash ? "#" + hash : "";
          const githubUrl = repoBlob + rel + fragment;
          child.attrSet("href", githubUrl);
          markdown = markdown.replaceAll("](" + href + ")", "](" + githubUrl + ")");
          continue;
        }

        throw Error("Unresolved link in " + file + ": " + href);
      }
    }

    ids.set(file, new Set(headings.map((h) => h.id)));
    const html = md.renderer.render(tokens, md.options, {});
    const path = route(page);
    const markdownPath = path === "/" ? "/index.md" : path + ".md";
    documents[markdownPath] = markdown;

    if (file === overview) {
      headings.unshift(
        { id: "agent-prompt", text: "Coding agent prompt", level: "h2" },
        { id: "demo", text: "Demo & previews", level: "h2" },
      );
    }

    index.push({
      section: page.section,
      slug: page.slug,
      file: page.file,
      title,
      navTitle: page.navTitle,
      summary: page.summary,
      headings,
      path,
      markdownPath,
    });

    if (file === overview) {
      save("home", { prompt: homePrompt, html });
    } else {
      save("articles/" + page.file, html);
    }
  }

  for (const { file, target, hash } of links) {
    if (hash && !ids.get(target)?.has(hash)) {
      throw Error("Missing #" + hash + " in " + target + " from " + file);
    }
  }

  save("pages", index);
  documents["/llms.txt"] = agentIndex(index);
  documents["/llms-full.txt"] = agentFull(index, documents);
  save("agent/documents", documents);
}

function agentIndex(pages) {
  const lines = [
    "# Frostlight",
    "",
    "> Stream individual macOS apps or the full Mac desktop to Linux/Wayland over SSH-bootstrapped QUIC, with optional clean-room remote unlock and TCC/Gatekeeper click support via Apple Screen Sharing.",
    "",
    "- Repository: https://github.com/bgub/frostlight",
    "- Full documentation bundle: {{origin}}/llms-full.txt",
    "- Tip: Append `.md` to any docs URL (or send `Accept: text/markdown`) for raw Markdown.",
    "",
    "## Start here",
    "",
  ];
  const home = pages.find((p) => p.path === "/");
  lines.push(`- [${home.title}]({{origin}}/index.md) — ${home.summary}`);

  const sections = [
    ["guides", "Guides"],
    ["architecture", "Architecture"],
    ["reference", "Reference"],
  ];
  for (const [key, label] of sections) {
    lines.push("", "## " + label, "");
    for (const p of pages.filter((entry) => entry.section === key)) {
      lines.push(`- [${p.title}]({{origin}}${p.markdownPath}) — ${p.summary}`);
    }
  }
  return lines.join("\n") + "\n";
}

function agentFull(pages, documents) {
  const chunks = [
    "# Frostlight — Full Documentation",
    "",
    "> Source: {{origin}}/llms.txt · Repository: https://github.com/bgub/frostlight",
  ];
  for (const page of pages) {
    chunks.push(
      "",
      "---",
      `<!-- Source: {{origin}}${page.markdownPath} -->`,
      "",
      documents[page.markdownPath].trim(),
    );
  }
  return chunks.join("\n") + "\n";
}
