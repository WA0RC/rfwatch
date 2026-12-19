import { defineConfig } from "vitest/config";
import preact from "@preact/preset-vite";

export default defineConfig({
  plugins: [preact()],
  server: {
    proxy: { "/api": "http://127.0.0.1:8090", "/metrics": "http://127.0.0.1:8090" },
  },
  test: {
    environment: "jsdom",
  },
});
