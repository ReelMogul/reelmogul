import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "..");
const BINARY_NAME =
  process.platform === "win32" ? "reelmogul-desktop.exe" : "reelmogul-desktop";
const APP_BINARY =
  process.env.REELMOGUL_TAURI_BIN ??
  path.join(REPO_ROOT, "target/tier3/debug", BINARY_NAME);

const CREATED_DATA_DIR = !process.env.REELMOGUL_DATA_DIR;
const DATA_DIR =
  process.env.REELMOGUL_DATA_DIR ??
  fs.mkdtempSync(path.join(os.tmpdir(), "reelmogul-tier3-"));

process.env.REELMOGUL_DATA_DIR = DATA_DIR;

export const config = {
  runner: "local",
  specs: ["./e2e/tauri/**/*.e2e.ts"],
  maxInstances: 1,
  logLevel: "warn",
  bail: 0,
  waitforTimeout: 15_000,
  connectionRetryTimeout: 60_000,
  connectionRetryCount: 2,
  framework: "mocha",
  reporters: ["spec"],
  mochaOpts: {
    ui: "bdd",
    timeout: 60_000,
  },
  services: [
    [
      "tauri",
      {
        appBinaryPath: APP_BINARY,
        driverProvider: "embedded",
        statusPollTimeout: 10_000,
        env: {
          REELMOGUL_DATA_DIR: DATA_DIR,
          // Offline demo stands in for real AI services in automated runs.
          REELMOGUL_DEMO_PROVIDERS: "1",
          WEBKIT_DISABLE_DMABUF_RENDERER: "1",
          WEBKIT_DMABUF_RENDERER_FORCE_SHM: "1",
          WEBKIT_GST_DMABUF_SINK_DISABLED: "1",
        },
      },
    ],
  ],
  capabilities: [
    {
      "tauri:options": {
        application: APP_BINARY,
      },
      "wdio:enforceWebDriverClassic": true,
    },
  ],
  onComplete() {
    if (CREATED_DATA_DIR) {
      fs.rmSync(DATA_DIR, { recursive: true, force: true });
    }
  },
};
