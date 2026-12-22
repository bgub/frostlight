import { tanstackStart } from "@bgub/fig-tanstack-start/plugin/vite";
import { defineConfig } from "vite";
import { generate, inputs } from "./content.mjs";

generate();
const port = Number(process.env.PORT ?? 4198);

export default defineConfig({
  plugins: [
    tanstackStart(),
    {
      name: "frostlight-docs",
      configureServer(server) {
        server.watcher.add(inputs);
        server.watcher.on("change", (file) => {
          if (inputs.includes(file)) generate();
        });
      },
    },
  ],
  resolve: {
    dedupe: ["@bgub/fig", "@bgub/fig-dom", "@tanstack/router-core"],
  },
  server: { host: "127.0.0.1", port, allowedHosts: [".test"] },
  preview: { host: "127.0.0.1", port, allowedHosts: [".test"] },
});
