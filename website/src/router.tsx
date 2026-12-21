import { createRouter } from "@bgub/fig-tanstack-router";
import { createStartDataContext } from "@bgub/fig-tanstack-start";
import type {} from "@tanstack/router-core";
import { routeTree } from "./routeTree.gen.ts";

export function getRouter() {
  return createRouter({
    ...createStartDataContext(),
    isServer: typeof document === "undefined",
    routeTree,
    scrollRestoration: true,
    defaultPreload: "intent",
  });
}

export type AppRouter = ReturnType<typeof getRouter>;

declare module "@tanstack/router-core" {
  interface Register {
    router: AppRouter;
  }
}
