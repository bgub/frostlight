// Generated from repository Markdown by content.mjs during Vite startup.
declare module "*/generated/pages.json" {
  const pages: Array<{
    section: string;
    slug: string;
    file: string;
    title: string;
    navTitle: string;
    summary: string;
    headings: Array<{ id: string; text: string; level: string }>;
    path: string;
    markdownPath: string;
  }>;
  export default pages;
}

declare module "*/generated/home.json" {
  const home: {
    prompt: string;
    html: string;
  };
  export default home;
}

declare module "*/generated/agent/documents.json" {
  const documents: Record<string, string>;
  export default documents;
}
