import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { resolve } from "node:path";

export default defineConfig({
  base: "./",
  plugins: [react()],
  build: {
    rollupOptions: {
      input: {
        main: resolve(__dirname, "index.html"),
        progress: resolve(__dirname, "progress.html"),
        problems: resolve(__dirname, "problems.html"),
        todo: resolve(__dirname, "todo.html"),
        comfirm: resolve(__dirname, "comfirm.html"),
      },
    },
  },
});
