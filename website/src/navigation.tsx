import { type FigNode, useState } from "@bgub/fig";
import { on } from "@bgub/fig-dom";
import { Link, useRouter } from "@bgub/fig-tanstack-router";
import pages from "./generated/pages.json";

export type Page = (typeof pages)[number];
export const overview = pages.find((p) => p.path === "/")!;

const SECTIONS = [
  { key: "guides", label: "Guides" },
  { key: "architecture", label: "Architecture" },
  { key: "reference", label: "Reference" },
] as const;

export function PageLink({
  page,
  children,
  hash,
}: {
  page: Page;
  children?: FigNode;
  hash?: string;
}) {
  if (!page.section) {
    return (
      <Link
        to="/"
        hash={hash}
        activeOptions={{ exact: true, includeHash: !!hash }}
      >
        {children ?? page.navTitle}
      </Link>
    );
  }
  return (
    <Link
      to="/$section/$slug"
      params={{ section: page.section, slug: page.slug }}
      hash={hash}
      activeOptions={{ includeHash: !!hash }}
    >
      {children ?? page.navTitle}
    </Link>
  );
}

function Navigation() {
  return (
    <nav aria-label="Frostlight documentation">
      <PageLink page={overview}>Overview</PageLink>
      {SECTIONS.map(({ key, label }) => (
        <section key={key}>
          <h2>{label}</h2>
          {pages
            .filter((p) => p.section === key)
            .map((page) => (
              <PageLink key={page.file} page={page} />
            ))}
        </section>
      ))}
    </nav>
  );
}

function show(id: string) {
  const dialog = document.getElementById(id) as HTMLDialogElement | null;
  if (!dialog) return;
  dialog.showModal();
  dialog.querySelector("input")?.focus();
}

function shortcuts(el: HTMLElement, signal: AbortSignal): undefined {
  el.ownerDocument.addEventListener(
    "keydown",
    (e) => {
      if (
        e.key === "/" &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        !(e.target instanceof HTMLInputElement) &&
        !(e.target instanceof HTMLTextAreaElement) &&
        !document.querySelector("dialog[open]")
      ) {
        e.preventDefault();
        show("search");
      }
    },
    { signal },
  );
}

function Modal({
  id,
  label,
  children,
}: {
  id: string;
  label: string;
  children: FigNode;
}) {
  return (
    <dialog
      closedby="any"
      id={id}
      aria-label={label}
      mix={on("click", (e) => {
        if (
          e.currentTarget instanceof HTMLDialogElement &&
          e.target instanceof Element &&
          e.target.closest("a, button")
        ) {
          e.currentTarget.close();
        }
      })}
    >
      <button type="button" class="close" aria-label="Close">
        ×
      </button>
      {children}
    </dialog>
  );
}

function Search() {
  const [query, setQuery] = useState("");
  const term = query.trim().toLowerCase();
  const results = pages.flatMap((page) => {
    const matches = (page.title + " " + page.navTitle + " " + page.summary)
      .toLowerCase()
      .includes(term)
      ? [
          <PageLink key={page.file} page={page}>
            {page.title}{" "}
            <small>{page.section ? page.section : "overview"}</small>
          </PageLink>,
        ]
      : [];
    if (term.length < 2) return matches;
    for (const h of page.headings) {
      if (h.text.toLowerCase().includes(term)) {
        matches.push(
          <PageLink key={page.file + "#" + h.id} page={page} hash={h.id}>
            {h.text} <small>{page.navTitle}</small>
          </PageLink>,
        );
      }
    }
    return matches;
  });

  return (
    <Modal label="Search documentation" id="search">
      <input
        aria-label="Search pages and headings"
        type="search"
        placeholder="Search pages and headings…"
        mix={[
          on("input", (e) => {
            if (e.target instanceof HTMLInputElement) setQuery(e.target.value);
          }),
          on("keydown", (e) => {
            if (e.key === "Enter") {
              document
                .querySelector<HTMLAnchorElement>("#search nav a")
                ?.click();
            }
          }),
        ]}
      />
      <nav aria-label="Search results">
        {results}
        {!results.length && <p role="status">No matching pages or headings.</p>}
      </nav>
    </Modal>
  );
}

export function Header() {
  return (
    <>
      <header bind={shortcuts}>
        <div class="bar">
          <button
            type="button"
            class="menu"
            aria-label="Open navigation"
            mix={on("click", () => show("menu"))}
          >
            <svg
              width="22"
              height="22"
              viewBox="0 0 24 24"
              stroke="currentColor"
              stroke-width="2"
            >
              <path d="M2 5h20M2 12h20M2 19h20" />
            </svg>
          </button>
          <Link to="/" class="brand">
            <img src="/frostlight.svg" width="32" height="32" alt="" />
            Frostlight
          </Link>
          <div class="top-links">
            <Link
              to="/$section/$slug"
              params={{ section: "guides", slug: "install" }}
            >
              Install
            </Link>
            <Link
              to="/$section/$slug"
              params={{ section: "guides", slug: "sessions" }}
            >
              Sessions
            </Link>
            <Link
              to="/$section/$slug"
              params={{ section: "architecture", slug: "overview" }}
            >
              Architecture
            </Link>
          </div>
          <button
            type="button"
            class="find"
            aria-label="Search documentation"
            mix={on("click", () => show("search"))}
          >
            <svg
              width="17"
              height="17"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="2"
            >
              <circle cx="10" cy="10" r="7" />
              <path d="m15 15 6 6" />
            </svg>
            <span>Search docs</span>
            <kbd>/</kbd>
          </button>
          <a class="github" href="https://github.com/bgub/frostlight">
            GitHub <span aria-hidden="true">↗</span>
          </a>
        </div>
      </header>
      <Modal id="menu" label="Documentation menu">
        <Navigation />
      </Modal>
      <Search />
    </>
  );
}

export function ArticleBody({ html }: { html: string }) {
  const router = useRouter();
  return (
    <article
      unsafeHTML={html}
      mix={on("click", (event) => {
        if (
          event.button ||
          event.metaKey ||
          event.ctrlKey ||
          event.shiftKey ||
          event.altKey ||
          !(event.target instanceof Element)
        ) {
          return;
        }
        const link = event.target.closest("a");
        if (!link?.getAttribute("href")?.startsWith("/")) return;
        event.preventDefault();
        void router.navigate({
          href: link.href.slice(location.origin.length),
        });
      })}
    />
  );
}

export function markdownHead(page: Page) {
  return [
    {
      rel: "alternate",
      type: "text/markdown",
      href: page.markdownPath,
      title: "Markdown",
    },
  ];
}

export function DocumentLinks({ page }: { page: Page }) {
  return (
    <div class="document-links">
      <a href={page.markdownPath} type="text/markdown">
        View Markdown
      </a>
      <a href="/llms.txt">llms.txt</a>
      <a href="/llms-full.txt">llms-full.txt</a>
    </div>
  );
}

export function Layout({ page, children }: { page: Page; children: FigNode }) {
  const headings = page.headings.filter((h) => h.level === "h2");
  const index = pages.indexOf(page);
  const prev = index > 0 ? pages[index - 1] : undefined;
  const next = pages[index + 1];
  return (
    <div class="layout">
      <aside>
        <Navigation />
      </aside>
      <main id="content" tabindex={-1} key={page.file}>
        {children}
        <footer>
          {prev && <PageLink page={prev}>← {prev.navTitle}</PageLink>}
          {next && (
            <span>
              <PageLink page={next}>{next.navTitle} →</PageLink>
            </span>
          )}
        </footer>
      </main>
      <nav class="toc" aria-label="On this page">
        <h2>On this page</h2>
        {headings.map((h) => (
          <a key={h.id} href={"#" + h.id}>
            {h.text}
          </a>
        ))}
      </nav>
    </div>
  );
}
