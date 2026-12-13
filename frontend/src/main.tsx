// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import "@fontsource/courier-prime/400.css";
import "@fontsource/courier-prime/700.css";
import "./index.css";

async function bootstrap() {
  if (import.meta.env.VITE_ENABLE_WDIO === "1") {
    await import("@wdio/tauri-plugin");
  }

  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}

void bootstrap();
