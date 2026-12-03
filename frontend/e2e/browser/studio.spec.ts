import { expect, test } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "../../..");
const HARNESS_BIN = path.join(REPO_ROOT, "target/debug/reelmogul-test-harness");
const HARNESS_PORT = Number(process.env.REELMOGUL_HARNESS_PORT ?? "1421");
const HARNESS_URL = `http://127.0.0.1:${HARNESS_PORT}`;
const ARTIFACTS_DIR = path.join(REPO_ROOT, "test-artifacts");

async function waitForHealth(url: string, timeoutMs = 10_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${url}/health`);
      if (res.ok) return;
    } catch {
      // retry until harness binds
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`Timed out waiting for test harness health at ${url}`);
}

function startHarness(dataDir: string): ChildProcess {
  if (!fs.existsSync(HARNESS_BIN)) {
    throw new Error(
      `Test harness binary not found at ${HARNESS_BIN}. Run 'cargo build -p reelmogul-test-harness' first.`,
    );
  }
  const child = spawn(HARNESS_BIN, [], {
    env: {
      ...process.env,
      REELMOGUL_DATA_DIR: dataDir,
      REELMOGUL_HARNESS_PORT: String(HARNESS_PORT),
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stderr.on("data", (chunk) => {
    process.stderr.write(`[harness stderr] ${chunk}`);
  });
  return child;
}

async function stopProcess(child: ChildProcess | null): Promise<void> {
  if (!child || child.exitCode !== null) return;
  await new Promise<void>((resolve) => {
    child.once("exit", () => resolve());
    child.kill("SIGTERM");
    setTimeout(() => {
      if (child.exitCode === null) child.kill("SIGKILL");
      resolve();
    }, 3_000);
  });
}

test("Tier 2: real React UI + real Rust core + SQLite persistence across harness restart", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "reelmogul-tier2-"));
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  // Shim Tauri's internal IPC bridge so generated tauri-specta bindings.ts
  // talk unmodified to the real Rust test harness over loopback HTTP.
  await page.addInitScript((harnessUrl: string) => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args?: Record<string, unknown>) => {
        const res = await fetch(`${harnessUrl}/ipc/${encodeURIComponent(cmd)}`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(args ?? {}),
        });
        const payload = (await res.json()) as { ok?: unknown; err?: string };
        if (!res.ok || "err" in payload) {
          throw payload.err ?? `IPC ${cmd} failed with HTTP ${res.status}`;
        }
        return payload.ok;
      },
      transformCallback: () => 0,
      unregisterCallback: () => {},
      convertFileSrc: (filePath: string) => filePath,
    };
  }, HARNESS_URL);

  let harness: ChildProcess | null = null;
  try {
    harness = startHarness(dataDir);
    await waitForHealth(HARNESS_URL);

    await page.goto("/");

    await expect(page.getByTestId("status-badge")).toHaveText("ok");
    await expect(page.getByTestId("data-dir")).toHaveText(dataDir);
    await expect(page.getByTestId("project-count")).toHaveText("0");
    await expect(page.getByTestId("empty-state")).toBeVisible();

    // Validation error round-trip from Rust core
    await page.getByTestId("project-name-input").fill("   ");
    await page.getByTestId("create-project-submit").click();
    await expect(page.getByTestId("error-banner")).toContainText("must not be empty");

    // Create a real persisted project
    await page.getByTestId("project-name-input").fill("Frontier Station");
    await page.getByTestId("create-project-submit").click();

    await expect(page.getByTestId("error-banner")).toHaveCount(0);
    await expect(page.getByTestId("project-count")).toHaveText("1");
    await expect(page.getByTestId("project-name")).toHaveText("Frontier Station");
    await expect(page.getByTestId("project-name-input")).toHaveValue("");

    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "tier2-playwright.png"),
      fullPage: true,
    });

    // Restart the Rust backend on the same SQLite directory to verify durability
    await stopProcess(harness);
    harness = startHarness(dataDir);
    await waitForHealth(HARNESS_URL);

    await page.reload();
    await expect(page.getByTestId("status-badge")).toHaveText("ok");
    await expect(page.getByTestId("project-count")).toHaveText("1");
    await expect(page.getByTestId("project-name")).toHaveText("Frontier Station");

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(harness);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});
