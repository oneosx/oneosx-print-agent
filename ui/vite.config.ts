import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// Tauri loads the dev server from a fixed URL (tauri.conf.json devUrl).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  // The desktop page is loaded from the Tauri protocol root and, on the
  // headless server, from /admin/; relative URLs resolve under both
  // (index.html → ./assets/*, chunks relative to the importing module).
  base: "./",
  experimental: {
    // The phone page is served at /m (with or without the slash) while its
    // assets stay at /assets/*, so its HTML references them absolutely.
    renderBuiltUrl(filename, { hostType, hostId }) {
      return hostType === "html" && hostId === "mobile.html" ? `/${filename}` : undefined;
    },
  },
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
  },
  build: {
    target: "es2022",
    rolldownOptions: {
      // index.html: desktop window (and the server's admin page at /admin/).
      // mobile.html: phone page, served by the agent at /m/ from the same
      // embedded assets.
      // Paths resolve against the ui/ directory, where every script runs.
      input: { main: "index.html", mobile: "mobile.html" },
    },
  },
});
