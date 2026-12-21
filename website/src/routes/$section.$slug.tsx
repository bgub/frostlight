import { dataResource, readData } from "@bgub/fig";
import { ensureRouteData, notFound } from "@bgub/fig-tanstack-router";
import { createFileRoute } from "@tanstack/solid-router";
import pages from "../generated/pages.json";
import {
  ArticleBody,
  DocumentLinks,
  Layout,
  markdownHead,
} from "../navigation.tsx";

function lookup(params: { section: string; slug: string }) {
  const page = pages.find(
    (p) => p.section === params.section && p.slug === params.slug,
  );
  if (!page) throw notFound();
  return page;
}

const content = dataResource<[string], string>({
  key: (file) => ["article", file],
  load: async (file) =>
    (await import(`../generated/articles/${file}.json`)).default,
});

export const Route = createFileRoute("/$section/$slug")({
  loader: ({ context, params }) =>
    ensureRouteData(context, content, lookup(params).file),
  head: ({ params }) => {
    const page = lookup(params);
    return {
      links: markdownHead(page),
      meta: [
        { title: page.title + " · Frostlight Docs" },
        { name: "description", content: page.summary },
      ],
    };
  },
  component: Article,
});

function Article() {
  const page = lookup(Route.useParams());
  const html = readData(content, page.file);
  return (
    <Layout page={page}>
      <div class="article-top">
        <div class="eyebrow">Frostlight · {page.section}</div>
        <DocumentLinks page={page} />
      </div>
      <h1>{page.title}</h1>
      <ArticleBody html={html} />
    </Layout>
  );
}
