import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// coldsteel-server (Rust) listens here; override with COLDSTEEL_SERVER for a remote box.
const SERVER = process.env.COLDSTEEL_SERVER ?? "http://127.0.0.1:3847";

export default defineConfig({
  plugins: [react()],
  // Relative-safe absolute base: the Rust server serves web/dist at "/".
  base: "/",
  server: {
    port: 5173,
    proxy: {
      "/api": { target: SERVER, changeOrigin: true },
      "/ws": { target: SERVER, changeOrigin: true, ws: true },
      "/mcp": { target: SERVER, changeOrigin: true },
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2022",
    sourcemap: false,
    chunkSizeWarningLimit: 1400,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes("node_modules/three/build/three.webgpu")) return "three-webgpu";
          if (id.includes("node_modules/three/")) return "three";
          if (id.includes("node_modules/react")) return "react";
          return undefined;
        },
      },
    },
  },
});
