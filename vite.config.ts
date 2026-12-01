import { defineConfig } from "vite";
import type { Plugin } from "vite";
import { tanstackRouter } from "@tanstack/router-plugin/vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

/** KaTeX ships woff2 + woff + ttf per face; drop everything but woff2. */
function katexWoff2Only(): Plugin {
  return {
    name: "katex-woff2-only",
    enforce: "pre",
    transform(code, id) {
      const file = id.replace(/\\/g, "/");
      if (!file.includes("katex") || !file.endsWith(".css")) return null;
      return {
        code: code.replace(/,url\(fonts\/[^)]+\.(?:woff|ttf)\) format\([^)]+\)/g, ""),
        map: null,
      };
    },
  };
}

export default defineConfig({
  plugins: [tanstackRouter({ target: "react" }), react(), tailwindcss(), katexWoff2Only()],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
  },
  envPrefix: ["VITE_", "TAURI_ENV_"],
  build: {
    target: "chrome110",
    sourcemap: false,
  },
});
