// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

// Shared scaffolding for the browser tests: a real reelmogul-server on a
// throwaway data directory, and the page wired to it.

import { expect, type Page } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dirname, "../../..");
export const SERVER_NAME =
  process.platform === "win32" ? "reelmogul-server.exe" : "reelmogul-server";
export const SERVER_BIN = path.join(REPO_ROOT, "target/debug", SERVER_NAME);
export const ARTIFACTS_DIR = path.join(REPO_ROOT, "test-artifacts");
export const SAMPLE_PNG = path.join(
  REPO_ROOT,
  "crates/reelmogul-desktop/icons/icon.png",
);

export function isProcessExited(child: ChildProcess): boolean {
  return child.exitCode !== null || child.signalCode !== null;
}

export async function allocateFreePort(): Promise<number> {
  if (process.env.REELMOGUL_SERVER_PORT) {
    return Number(process.env.REELMOGUL_SERVER_PORT);
  }
  return await new Promise<number>((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      if (!address || typeof address === "string") {
        server.close(() =>
          reject(new Error("failed to allocate loopback port")),
        );
        return;
      }
      const { port } = address;
      server.close((err) => (err ? reject(err) : resolve(port)));
    });
  });
}

export async function waitForHealth(
  url: string,
  child: ChildProcess,
  timeoutMs = 10_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (isProcessExited(child)) {
      throw new Error(
        `reelmogul-server exited before becoming healthy (code=${child.exitCode}, signal=${child.signalCode})`,
      );
    }
    try {
      const res = await fetch(`${url}/health`);
      if (res.ok) return;
    } catch {
      // retry until reelmogul-server binds
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`Timed out waiting for reelmogul-server health at ${url}`);
}

export function startServer(
  dataDir: string,
  port: number,
  token: string,
  extraEnv: Record<string, string> = { REELMOGUL_DEMO_PROVIDERS: "1" },
): ChildProcess {
  if (!fs.existsSync(SERVER_BIN)) {
    throw new Error(
      `Server binary not found at ${SERVER_BIN}. Run 'cargo build -p reelmogul-server' first.`,
    );
  }
  const child = spawn(SERVER_BIN, [], {
    env: {
      ...process.env,
      REELMOGUL_DATA_DIR: dataDir,
      REELMOGUL_SECRETS_FILE: path.join(dataDir, "secrets.env"),
      REELMOGUL_SERVER_PORT: String(port),
      REELMOGUL_SERVER_TOKEN: token,
      REELMOGUL_ALLOWED_ORIGIN: "http://127.0.0.1:1420",
      // Never reach real providers from tests.
      REELMOGUL_ANTHROPIC_BASE_URL: "http://127.0.0.1:9",
      REELMOGUL_OPENAI_BASE_URL: "http://127.0.0.1:9",
      REELMOGUL_GOOGLE_BASE_URL: "http://127.0.0.1:9",
      REELMOGUL_VENICE_BASE_URL: "http://127.0.0.1:9",
      REELMOGUL_OLLAMA_BASE_URL: "http://127.0.0.1:9",
      ...extraEnv,
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr.on("data", (chunk) => {
    process.stderr.write(`[server stderr] ${chunk}`);
  });
  return child;
}

/** First-run setup in test mode: the offline demo stands in for real
 *  services, but the screen test must still run before the studio opens. */
export async function completeSetup(page: Page): Promise<void> {
  await expect(page.getByTestId("setup-screen")).toBeVisible();
  await expect(page.getByTestId("setup-open-studio")).toBeDisabled();
  await page.getByTestId("run-test-screenplay").click();
  await expect(page.getByTestId("screen-test-logline")).toBeVisible();
  await page.getByTestId("run-test-storyboard_still").click();
  await expect(page.getByTestId("screen-test-frame")).toBeVisible();
  await page.getByTestId("setup-open-studio").click();
  await expect(page.getByTestId("setup-screen")).toHaveCount(0);
}

export async function stopProcess(child: ChildProcess | null): Promise<void> {
  if (!child || isProcessExited(child)) return;
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => {
      if (!isProcessExited(child)) child.kill("SIGKILL");
      resolve();
    }, 3_000);
    timer.unref();
    child.once("exit", () => {
      clearTimeout(timer);
      resolve();
    });
    child.kill("SIGTERM");
  });
}

export interface Studio {
  dataDir: string;
  /** Stops the server and starts it again on the same data. */
  restart: () => Promise<void>;
  consoleErrors: string[];
  pageErrors: string[];
}

/**
 * Runs `body` against a fresh studio on the offline demo services, with the
 * page pointed at its server. Fails the test on any browser console error.
 */
/** What a browser logs for a request made while the server is being restarted. */
const SERVER_DOWN_ERRORS = [
  "net::ERR_CONNECTION_REFUSED",
  "net::ERR_CONNECTION_RESET",
  "net::ERR_EMPTY_RESPONSE",
];

export async function withStudio(
  page: Page,
  label: string,
  body: (studio: Studio) => Promise<void>,
): Promise<void> {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), `reelmogul-${label}-`));
  const port = await allocateFreePort();
  const token = crypto.randomBytes(32).toString("hex");
  const url = `http://127.0.0.1:${port}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });
  let server: ChildProcess | null = startServer(dataDir, port, token);
  const consoleErrors: string[] = [];
  let serverDown = false;
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() !== "error") return;
    // While the harness has the server stopped for a restart, a page that is
    // polling is refused, or cut off mid-request. That is the harness's
    // doing, not the app's.
    if (serverDown && SERVER_DOWN_ERRORS.some((e) => msg.text().includes(e))) return;
    consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));
  try {
    await waitForHealth(url, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (window as unknown as { __REELMOGUL_SERVER__: typeof conn }).__REELMOGUL_SERVER__ = conn;
      },
      { base_url: url, token, media_base_url: `${url}/m/${token}` },
    );
    await body({
      dataDir,
      consoleErrors,
      pageErrors,
      restart: async () => {
        serverDown = true;
        await stopProcess(server);
        server = startServer(dataDir, port, token);
        await waitForHealth(url, server);
        // Console messages arrive a beat after the request that caused them.
        await page.waitForTimeout(300);
        serverDown = false;
      },
    });
    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
}
