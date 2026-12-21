import { useState } from "@bgub/fig";
import { on } from "@bgub/fig-dom";
import { Link } from "@bgub/fig-tanstack-router";
import { createFileRoute } from "@tanstack/solid-router";
import home from "../generated/home.json";
import {
  ArticleBody,
  DocumentLinks,
  Layout,
  markdownHead,
  overview,
} from "../navigation.tsx";
import { Showcase } from "../showcase.tsx";

export const Route = createFileRoute("/")({
  head: () => ({
    links: markdownHead(overview),
    meta: [
      { title: "Frostlight · Mac apps on your Wayland desktop" },
      { name: "description", content: overview.summary },
    ],
  }),
  component: Home,
});

function AgentPrompt() {
  const [status, setStatus] = useState("");

  async function copy() {
    try {
      await navigator.clipboard.writeText(home.prompt);
      setStatus("Copied!");
    } catch {
      const selection = window.getSelection();
      const text = document.getElementById("prompt-text");
      if (text && selection) selection.selectAllChildren(text);
      setStatus("Copy manually with Ctrl+C or ⌘C.");
    }
  }

  return (
    <section class="prompt" aria-labelledby="agent-prompt">
      <div>
        <h2 id="agent-prompt">Install with your coding agent</h2>
        <button
          type="button"
          mix={[on("click", copy), on("blur", () => setStatus(""))]}
          aria-label="Copy install prompt"
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
          >
            <rect x="8" y="8" width="13" height="13" rx="2" />
            <path d="M15 5V4a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h1" />
          </svg>
          {status === "Copied!" ? status : "Copy prompt"}
        </button>
      </div>
      <p id="prompt-text">{home.prompt}</p>
      <div class="prompt-links">
        <DocumentLinks page={overview} />
        <span class={status === "Copied!" ? "sr-only" : ""} role="status">
          {status}
        </span>
      </div>
    </section>
  );
}

function Home() {
  return (
    <Layout page={overview}>
      <div class="article-top">
        <div class="eyebrow">Frostlight · Source alpha</div>
        <DocumentLinks page={overview} />
      </div>
      <div class="hero">
        <div class="hero-copy">
          <h1>Mac apps on your Wayland desktop.</h1>
          <p class="lead">
            Stream individual macOS windows or the full Mac desktop to Linux
            over SSH-bootstrapped QUIC—with native HiDPI resizing, Opus audio,
            and clean-room remote unlock over Apple Screen Sharing.
          </p>
          <div class="hero-actions">
            <Link
              to="/$section/$slug"
              params={{ section: "guides", slug: "install" }}
              class="btn-primary"
            >
              Install Frostlight →
            </Link>
            <Link
              to="/$section/$slug"
              params={{ section: "guides", slug: "sessions" }}
              class="btn-secondary"
            >
              How sessions &amp; unlock work
            </Link>
          </div>
        </div>
        <img
          class="hero-mark"
          src="/frostlight.svg"
          width="112"
          height="112"
          alt=""
        />
      </div>
      <AgentPrompt />
      <Showcase />
      <ArticleBody html={home.html} />
    </Layout>
  );
}
