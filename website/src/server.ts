import { createFigStartHandler } from "@bgub/fig-tanstack-start/server";
import documents from "./generated/agent/documents.json";

const render = createFigStartHandler();
const files = new Map<string, string>(Object.entries(documents));

function wantsMarkdown(request: Request): boolean {
  const accept = request.headers.get("accept") ?? "";
  return accept.includes("text/markdown") && !accept.includes("text/html");
}

function serveText(
  request: Request,
  source: string,
  origin: string,
  contentType: string,
  varyAccept = false,
) {
  if (request.method !== "GET" && request.method !== "HEAD") {
    return new Response(null, {
      status: 405,
      headers: { Allow: "GET, HEAD" },
    });
  }
  const headers: Record<string, string> = {
    "Content-Type": contentType + "; charset=utf-8",
    "X-Content-Type-Options": "nosniff",
  };
  if (varyAccept) headers["Vary"] = "Accept";
  return new Response(
    request.method === "HEAD" ? null : source.replaceAll("{{origin}}", origin),
    { headers },
  );
}

export default {
  fetch(request: Request) {
    const url = new URL(request.url);
    if (request.headers.get("x-forwarded-proto") === "https") {
      url.protocol = "https:";
    }
    const { pathname, origin } = url;

    if (pathname === "/llms.txt" || pathname === "/llms-full.txt") {
      const source = files.get(pathname);
      if (!source) return new Response("Document not found\n", { status: 404 });
      return serveText(request, source, origin, "text/plain");
    }

    if (pathname.endsWith(".md")) {
      const source = files.get(pathname);
      if (!source) return new Response("Document not found\n", { status: 404 });
      return serveText(request, source, origin, "text/markdown");
    }

    if (wantsMarkdown(request)) {
      const mdPath =
        pathname === "/" ? "/index.md" : pathname.replace(/\/$/, "") + ".md";
      const source = files.get(mdPath);
      if (source) {
        return serveText(request, source, origin, "text/markdown", true);
      }
    }

    return render(request);
  },
};
