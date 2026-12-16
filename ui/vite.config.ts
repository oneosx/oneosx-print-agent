import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// Tauri loads the dev server from a fixed URL (tauri.conf.json devUrl).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
  },
  build: {
    target: "es2022",
    rolldownOptions: {
      // index.html: desktop window. mobile.html: phone page, served by the
      // agent at /m/ from the same embedded assets.
      // Paths resolve against the ui/ directory, where every script runs.
      input: { main: "index.html", mobile: "mobile.html" },
    },
  },
});
