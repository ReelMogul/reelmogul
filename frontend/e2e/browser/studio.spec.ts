// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "../../..");
const HARNESS_NAME =
  process.platform === "win32"
    ? "reelmogul-test-harness.exe"
    : "reelmogul-test-harness";
const HARNESS_BIN = path.join(REPO_ROOT, "target/debug", HARNESS_NAME);
const ARTIFACTS_DIR = path.join(REPO_ROOT, "test-artifacts");
const SAMPLE_PNG = path.join(
  REPO_ROOT,
  "crates/reelmogul-desktop/icons/icon.png",
);

function isProcessExited(child: ChildProcess): boolean {
  return child.exitCode !== null || child.signalCode !== null;
}

async function allocateFreePort(): Promise<number> {
  if (process.env.REELMOGUL_HARNESS_PORT) {
    return Number(process.env.REELMOGUL_HARNESS_PORT);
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

async function waitForHealth(
  url: string,
  child: ChildProcess,
  timeoutMs = 10_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (isProcessExited(child)) {
      throw new Error(
        `Test harness exited before becoming healthy (code=${child.exitCode}, signal=${child.signalCode})`,
      );
    }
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

function startHarness(dataDir: string, port: number): ChildProcess {
  if (!fs.existsSync(HARNESS_BIN)) {
    throw new Error(
      `Test harness binary not found at ${HARNESS_BIN}. Run 'cargo build -p reelmogul-test-harness' first.`,
    );
  }
  const child = spawn(HARNESS_BIN, [], {
    env: {
      ...process.env,
      REELMOGUL_DATA_DIR: dataDir,
      REELMOGUL_HARNESS_PORT: String(port),
      REELMOGUL_ALLOWED_ORIGIN: "http://127.0.0.1:1420",
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr.on("data", (chunk) => {
    process.stderr.write(`[harness stderr] ${chunk}`);
  });
  return child;
}

async function stopProcess(child: ChildProcess | null): Promise<void> {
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

test("Phase 1 Tier 2: Welcome Sheet, Apple shell, theme, CAS media upload + Range video seek + restart survival", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "reelmogul-tier2-"));
  const harnessPort = await allocateFreePort();
  const harnessUrl = `http://127.0.0.1:${harnessPort}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  await page.addInitScript((url: string) => {
    (window as unknown as Record<string, unknown>).__REELMOGUL_MEDIA_BASE__ =
      `${url}/media`;
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args?: Record<string, unknown>) => {
        const res = await fetch(`${url}/ipc/${encodeURIComponent(cmd)}`, {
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
  }, harnessUrl);

  let harness: ChildProcess | null = null;
  try {
    harness = startHarness(dataDir, harnessPort);
    await waitForHealth(harnessUrl, harness);

    await page.goto("/");

    // First-run Welcome Sheet (zero login!)
    await expect(page.getByTestId("welcome-modal")).toBeVisible();
    await page.getByTestId("ai-mode-demo").click();
    await page.getByTestId("welcome-start-btn").click();
    await expect(page.getByTestId("welcome-modal")).toHaveCount(0);

    await expect(page.getByTestId("status-badge")).toContainText("ok");
    await expect(page.getByTestId("data-dir")).toHaveText(dataDir);
    await expect(page.getByTestId("project-count")).toHaveText("0");
    await expect(page.getByTestId("empty-state")).toBeVisible();

    // Validation error round-trip from Rust core
    await page.getByTestId("project-name-input").fill("   ");
    await page.getByTestId("create-project-submit").click();
    await expect(page.getByTestId("error-banner")).toContainText(
      "must not be empty",
    );

    // Create a real persisted project
    await page.getByTestId("project-name-input").fill("Frontier Station");
    await page
      .getByTestId("project-description-input")
      .fill("1970s orbital lighthouse mystery");
    await page.getByTestId("create-project-submit").click();

    await expect(page.getByTestId("error-banner")).toHaveCount(0);
    await expect(page.getByTestId("project-count")).toHaveText("1");
    await expect(page.getByTestId("project-name")).toHaveText(
      "Frontier Station",
    );

    // Generate real FFmpeg demo clip into CAS and verify Range video playback + seek
    await page.getByTestId("generate-demo-clip-btn").click();
    const video = page.getByTestId("theater-video");
    await expect(video).toBeVisible();
    await expect(page.getByTestId("asset-count")).toHaveText("1");

    const seekResult = await page.evaluate(async () => {
      const el = document.querySelector<HTMLVideoElement>(
        '[data-testid="theater-video"]',
      );
      if (!el) throw new Error("video element missing");
      if (el.readyState < 1) {
        await new Promise<void>((resolve, reject) => {
          el.addEventListener("loadedmetadata", () => resolve(), {
            once: true,
          });
          el.addEventListener(
            "error",
            () => reject(new Error(`video error ${el.error?.code}`)),
            { once: true },
          );
        });
      }
      await new Promise<void>((resolve, reject) => {
        el.addEventListener("seeked", () => resolve(), { once: true });
        el.addEventListener(
          "error",
          () => reject(new Error(`seek error ${el.error?.code}`)),
          { once: true },
        );
        el.currentTime = 1.0;
      });
      return {
        width: el.videoWidth,
        height: el.videoHeight,
        duration: el.duration,
        currentTime: el.currentTime,
        hasError: el.error !== null,
      };
    });
    expect(seekResult.hasError).toBe(false);
    expect(seekResult.width).toBe(640);
    expect(seekResult.height).toBe(360);
    expect(seekResult.duration).toBeGreaterThan(1.5);
    expect(seekResult.currentTime).toBeGreaterThanOrEqual(0.8);

    // Capture Pro Cinema Dark screenshot
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase1-dark.png"),
      fullPage: true,
    });

    // Upload a real PNG image via file input -> verify it displays in MediaTheater
    await page.getByTestId("media-upload-input").setInputFiles(SAMPLE_PNG);
    await expect(page.getByTestId("asset-count")).toHaveText("2");
    await expect(page.getByTestId("theater-image")).toBeVisible();

    // Test Light mode toggle & capture Light screenshot
    await page.getByTestId("theme-toggle").click();
    await expect(page.getByTestId("studio-shell")).toHaveAttribute(
      "data-theme",
      "light",
    );
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase1-light.png"),
      fullPage: true,
    });

    // Verify 8-room macOS sidebar navigation
    await page.getByTestId("nav-room-library").click();
    await expect(page.getByTestId("room-placeholder-library")).toBeVisible();
    await page.getByTestId("nav-room-storyboard").click();
    await expect(page.getByTestId("room-placeholder-storyboard")).toBeVisible();
    await page.getByTestId("nav-room-studio").click();

    // Restart the Rust backend on the same SQLite + CAS dir to verify durability
    await stopProcess(harness);
    harness = startHarness(dataDir, harnessPort);
    await waitForHealth(harnessUrl, harness);

    await page.reload();
    await expect(page.getByTestId("welcome-modal")).toHaveCount(0);
    await expect(page.getByTestId("studio-shell")).toHaveAttribute(
      "data-theme",
      "light",
    );
    await expect(page.getByTestId("project-count")).toHaveText("1");
    await expect(page.getByTestId("asset-count")).toHaveText("2");
    await expect(page.getByTestId("project-name")).toHaveText(
      "Frontier Station",
    );

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(harness);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});
