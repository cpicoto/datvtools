// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  // the port tauri.conf.json names
  server: { port: 1420, strictPort: true },
  build: { target: "es2022" },
  test: { environment: "jsdom" },
});
