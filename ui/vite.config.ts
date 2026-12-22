import { defineConfig } from "vite";
import solid from "vite-plugin-solid";

export default defineConfig({
  plugins: [solid()],
  // The daemon's content policy allows no inline data, so every asset is a file.
  build: { assetsInlineLimit: 0, target: "es2023" },
});
