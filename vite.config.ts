import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  // The host's app refuses requests from other origins, so hide the dev server from it.
  server: {
    port: 1421,
    strictPort: true,
    proxy: {
      "/api": {
        target: "http://127.0.0.1:4210",
        changeOrigin: true,
        headers: { origin: "http://127.0.0.1:4210" },
      },
    },
  },
});
