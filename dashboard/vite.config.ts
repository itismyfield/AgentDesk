/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import path from "path";
import { readFileSync } from "fs";

// Single source of truth for port/host defaults (shared with Rust backend & scripts)
const defaults = JSON.parse(readFileSync(path.resolve(import.meta.dirname, "../defaults.json"), "utf-8"));

export default defineConfig({
  test: {
    exclude: ["node_modules/**"],
  },
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { "@": path.resolve(import.meta.dirname, "./src") },
  },
  server: {
    port: 5173,
    proxy: {
      "/api": { target: `http://${defaults.loopback}:${defaults.port}`, changeOrigin: false },
      "/ws": { target: `ws://${defaults.loopback}:${defaults.port}`, ws: true, changeOrigin: false },
    },
  },
  build: {
    outDir: "dist",
    chunkSizeWarningLimit: 600,
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [
            {
              name: "react",
              test: /[\\/]node_modules[\\/](?:react|react-dom|scheduler)[\\/]/,
              priority: 30,
            },
            {
              name: "router",
              test: /[\\/]node_modules[\\/]react-router[\\/]/,
              priority: 20,
            },
            {
              name: "icons",
              test: /[\\/]node_modules[\\/]lucide-react[\\/]/,
              priority: 20,
            },
            {
              name: "charts",
              test: /[\\/]node_modules[\\/](?:recharts|d3-[^/\\]+)[\\/]/,
              priority: 15,
            },
            {
              name: "flow",
              test: /[\\/]node_modules[\\/]@xyflow[\\/]/,
              priority: 10,
            },
          ],
        },
      },
    },
  },
});
