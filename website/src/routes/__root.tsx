import {
  createRootRouteWithContext,
  HeadContent,
  Link,
  Outlet,
} from "@bgub/fig-tanstack-router";
import { StartScripts, type StartDataContext } from "@bgub/fig-tanstack-start";
import { Header } from "../navigation.tsx";
import style from "../style.css?url";

export const Route = createRootRouteWithContext<StartDataContext>()({
  component: Document,
  head: () => ({
    links: [
      { rel: "stylesheet", href: style, precedence: "app" },
      { rel: "icon", href: "/favicon.svg", type: "image/svg+xml" },
    ],
  }),
  notFoundComponent: () => (
    <main class="missing">
      <h1>Page not found</h1>
      <p>That documentation page does not exist.</p>
      <Link to="/">Back to Frostlight docs</Link>
    </main>
  ),
});

function Document() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <HeadContent />
      </head>
      <body>
        <a class="skip" href="#content">
          Skip to content
        </a>
        <Header />
        <Outlet />
        <StartScripts />
      </body>
    </html>
  );
}
