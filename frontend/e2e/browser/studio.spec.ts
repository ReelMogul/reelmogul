// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { BILLING_OFF_KEY, MOCK_LOGLINE, startMockProviders } from "./mockProviders";

const REPO_ROOT = path.resolve(import.meta.dirname, "../../..");
const SERVER_NAME =
  process.platform === "win32" ? "reelmogul-server.exe" : "reelmogul-server";
const SERVER_BIN = path.join(REPO_ROOT, "target/debug", SERVER_NAME);
const ARTIFACTS_DIR = path.join(REPO_ROOT, "test-artifacts");
const SAMPLE_PNG = path.join(
  REPO_ROOT,
  "crates/reelmogul-desktop/icons/icon.png",
);

function isProcessExited(child: ChildProcess): boolean {
  return child.exitCode !== null || child.signalCode !== null;
}

async function allocateFreePort(): Promise<number> {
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

async function waitForHealth(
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

function startServer(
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
async function completeSetup(page: import("@playwright/test").Page): Promise<void> {
  await expect(page.getByTestId("setup-screen")).toBeVisible();
  await expect(page.getByTestId("setup-open-studio")).toBeDisabled();
  await page.getByTestId("run-test-screenplay").click();
  await expect(page.getByTestId("screen-test-logline")).toBeVisible();
  await page.getByTestId("run-test-storyboard_still").click();
  await expect(page.getByTestId("screen-test-frame")).toBeVisible();
  await page.getByTestId("setup-open-studio").click();
  await expect(page.getByTestId("setup-screen")).toHaveCount(0);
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
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  await page.addInitScript(
    (conn: { base_url: string; token: string; media_base_url: string }) => {
      (window as unknown as Record<string, unknown>).__REELMOGUL_SERVER__ =
        conn;
    },
    {
      base_url: serverUrl,
      token: serverToken,
      media_base_url: `${serverUrl}/m/${serverToken}`,
    },
  );

  let server: ChildProcess | null = null;
  try {
    server = startServer(dataDir, serverPort, serverToken);
    await waitForHealth(serverUrl, server);

    await page.goto("/");

    // First-run Welcome Sheet (zero login!)
    await completeSetup(page);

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
    // Baseline: setup's screen test creates 1 asset (its frame) and 2 jobs,
    // so the demo clip is the second asset.
    await expect(page.getByTestId("asset-count")).toHaveText("2");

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
    // Setup frame + demo clip + this upload.
    await expect(page.getByTestId("asset-count")).toHaveText("3");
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
    await expect(page.getByTestId("library-room")).toBeVisible();
    await page.getByTestId("nav-room-storyboard").click();
    await expect(page.getByTestId("storyboard-room")).toBeVisible();
    await page.getByTestId("nav-room-studio").click();

    // Restart the Rust server on the same SQLite + CAS dir to verify durability
    await stopProcess(server);
    server = startServer(dataDir, serverPort, serverToken);
    await waitForHealth(serverUrl, server);

    await page.reload();
    await expect(page.getByTestId("setup-screen")).toHaveCount(0);
    await expect(page.getByTestId("studio-shell")).toHaveAttribute(
      "data-theme",
      "light",
    );
    await expect(page.getByTestId("project-count")).toHaveText("1");
    // Setup frame + demo clip + upload survive the restart.
    await expect(page.getByTestId("asset-count")).toHaveText("3");
    await expect(page.getByTestId("project-name")).toHaveText(
      "Frontier Station",
    );

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Phase 2 Tier 2: Production Office providers, masked secrets, routing, durable jobs, and budget cap", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(
    path.join(os.tmpdir(), "reelmogul-tier2-p2-"),
  );
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  let server: ChildProcess | null = startServer(
    dataDir,
    serverPort,
    serverToken,
  );
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (
          window as unknown as {
            __REELMOGUL_SERVER__: {
              base_url: string;
              token: string;
              media_base_url: string;
            };
          }
        ).__REELMOGUL_SERVER__ = conn;
      },
      {
        base_url: serverUrl,
        token: serverToken,
        media_base_url: `${serverUrl}/m/${serverToken}`,
      },
    );

    await page.goto("/");
    await completeSetup(page);

    // Navigate to Production Office
    await page.getByTestId("nav-room-production-office").click();
    await expect(page.getByTestId("production-office-room")).toBeVisible();

    // 1. Paste a Google-looking key: recognized from its prefix, stored in the
    //    isolated secrets file, verified (unreachable in tests -> a direction,
    //    not a raw error), and only ever shown masked.
    await page.getByTestId("paste-key-input").fill("AIzaSyFakeSecretTestKey9876");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toContainText("Google");
    await expect(page.getByTestId("paste-key-result")).toContainText("couldn't be reached");
    await expect(page.getByTestId("provider-state-google")).toHaveText("Needs attention");
    await page.getByTestId("provider-toggle-google").click();
    await expect(page.getByTestId("provider-detail-google")).toContainText("AIza••••9876");
    await expect(page.getByTestId("crew-panel")).not.toContainText("FakeSecretTestKey");

    // 2. The offline demo is on only because this is a test run.
    await expect(page.getByTestId("provider-state-demo")).toHaveText("On (test mode)");
    await expect(page.getByTestId("task-route-select-storyboard_still")).toBeVisible();

    // 3. Run Quick Test Bench Image generation -> verify durable job + rendered PNG
    await page.getByTestId("sandbox-modality-image").click();
    await expect(page.getByTestId("sandbox-cost-estimate")).toContainText(
      "$0.00",
    );
    await page.getByTestId("sandbox-generate-btn").click();
    const genImg = page.getByTestId("sandbox-result-image");
    await expect(genImg).toBeVisible({ timeout: 15_000 });
    await expect
      .poll(
        async () =>
          await genImg.evaluate(
            (el) => el instanceof HTMLImageElement && el.naturalWidth > 0,
          ),
      )
      .toBe(true);

    // 4. Run Quick Test Bench Text generation
    await page.getByTestId("sandbox-modality-text").click();
    await page.getByTestId("sandbox-generate-btn").click();
    await expect(page.getByTestId("sandbox-result-text")).toContainText(
      "STUDIO SYNTHESIS",
    );

    // Capture Production Office Dark Mode screenshot
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase2-office-dark.png"),
      fullPage: false,
    });

    // 5. Verify both jobs appear in Jobs Queue tab
    await page.getByTestId("office-tab-jobs").click();
    // 2 screen-test jobs from setup + 2 Quick Test Bench jobs.
    await expect(page.getByTestId("job-row")).toHaveCount(4);

    // 6. Update Monthly Spend Cap in Budget tab
    await page.getByTestId("office-tab-budget").click();
    await page.getByTestId("budget-limit-input").fill("12.50");
    await page.getByTestId("save-budget-btn").click();
    await expect(page.getByTestId("budget-cap-display")).toContainText(
      "$12.50",
    );

    // Remove the stored Google key cleanly
    await page.getByTestId("office-tab-providers").click();
    await page.getByTestId("provider-toggle-google").click();
    await page.getByTestId("disconnect-google").click();
    await expect(page.getByTestId("provider-state-google")).toHaveText("Add a key");

    // Capture Light Mode screenshot of Production Office
    await page.getByTestId("theme-toggle").click();
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase2-office-light.png"),
      fullPage: false,
    });

    // 7. Restart reelmogul-server and verify Jobs + Budget Cap persist across restart
    await stopProcess(server);
    server = startServer(dataDir, serverPort, serverToken);
    await waitForHealth(serverUrl, server);

    await page.reload();
    await page.getByTestId("nav-room-production-office").click();
    await page.getByTestId("office-tab-jobs").click();
    // 2 screen-test jobs from setup + 2 Quick Test Bench jobs.
    await expect(page.getByTestId("job-row")).toHaveCount(4);
    await page.getByTestId("office-tab-budget").click();
    await expect(page.getByTestId("budget-cap-display")).toContainText(
      "$12.50",
    );

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("First-run setup: real services by capability, gated on a proven screen test, survives restart", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "reelmogul-tier2-setup-"));
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  const mock = await startMockProviders(SAMPLE_PNG);
  // No demo: only real (mocked) Anthropic + Google can open the studio.
  const env = {
    REELMOGUL_ANTHROPIC_BASE_URL: mock.url,
    REELMOGUL_GOOGLE_BASE_URL: mock.url,
  };
  let server: ChildProcess | null = startServer(dataDir, serverPort, serverToken, env);
  const consoleErrors: string[] = [];
  // The test stops the server on purpose; requests made while it is down
  // fail with connection errors that say nothing about the app.
  let serverDown = false;
  page.on("console", (msg) => {
    if (msg.type() !== "error") return;
    if (serverDown && msg.text().includes("ERR_CONNECTION_REFUSED")) return;
    consoleErrors.push(msg.text());
  });

  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (window as unknown as { __REELMOGUL_SERVER__: typeof conn }).__REELMOGUL_SERVER__ = conn;
      },
      { base_url: serverUrl, token: serverToken, media_base_url: `${serverUrl}/m/${serverToken}` },
    );
    await page.goto("/");

    // Nothing connected: the studio can't open, and the sheet says why.
    await expect(page.getByTestId("setup-screen")).toBeVisible();
    await expect(page.getByTestId("setup-open-studio")).toBeDisabled();
    await expect(page.getByTestId("setup-blocker")).toHaveText("Connect a service that writes.");
    await expect(page.getByTestId("run-test-screenplay")).toBeDisabled();
    await expect(page.getByTestId("connect-suggestion")).toContainText("Venice");

    // A refused key gets a direction, not a raw error.
    await page.getByTestId("paste-key-input").fill("sk-ant-api03-bad");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toContainText("The key was refused");

    // Anthropic covers writing only.
    await page.getByTestId("paste-key-input").fill("sk-ant-api03-good");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toHaveText(
      "Anthropic connected. Now covering writing and judging.",
    );
    await expect(page.getByTestId("sheet-row-writing")).toContainText("Claude Opus 5.5");
    // Judgement calls (reviewing a cut, yes/no checks) ride on the same key.
    await expect(page.getByTestId("sheet-row-judging")).toContainText("Claude");
    await expect(page.getByTestId("sheet-row-images")).toContainText("No one on this yet.");
    await expect(page.getByTestId("setup-blocker")).toHaveText("Connect a service that makes images.");

    // An unrecognizable key asks which service it belongs to.
    await page.getByTestId("paste-key-input").fill("q8Zt3kVbNotAKnownPrefix");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("pick-provider")).toBeVisible();
    await expect(page.getByTestId("paste-key-result")).toHaveText(
      "This key's format isn't recognized. Choose which service it belongs to.",
    );

    // Google covers images, video, voices and music; sound stays open.
    await page.getByTestId("paste-key-input").fill("AIzaSyGoodMockKey1234");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toContainText("Google connected.");
    await expect(page.getByTestId("sheet-row-images")).toContainText("Nano Banana 3");
    await expect(page.getByTestId("sheet-row-video")).toContainText("Gemini Omni 1.2 Flash");
    await expect(page.getByTestId("sheet-row-sound")).toContainText("Offered by Venice");
    await expect(page.getByTestId("connect-suggestion")).toContainText("would add sound");

    // Screen test: a real logline, then a frame painted from it.
    await expect(page.getByTestId("run-test-storyboard_still")).toBeDisabled();
    await page.getByTestId("run-test-screenplay").click();
    await expect(page.getByTestId("screen-test-logline")).toHaveText(MOCK_LOGLINE);
    await page.getByTestId("run-test-storyboard_still").click();
    await expect(page.getByTestId("screen-test-frame")).toBeVisible();
    const framePrompt = mock.requests.find((r) => r.path === "/v1beta/interactions");
    expect(framePrompt?.body).toContain("lighthouse keeper");
    expect(framePrompt?.headers["x-goog-api-key"]).toBe("AIzaSyGoodMockKey1234");
    await expect(page.getByTestId("sheet-status-writing")).toHaveText("✓ tested");
    await expect(page.getByTestId("sheet-status-images")).toHaveText("✓ tested");

    await page.getByTestId("setup-open-studio").click();
    await expect(page.getByTestId("setup-screen")).toHaveCount(0);

    // Restart: setup stays finished; keys live outside the database.
    serverDown = true;
    await stopProcess(server);
    server = startServer(dataDir, serverPort, serverToken, env);
    await waitForHealth(serverUrl, server);
    await page.reload();
    await expect(page.getByTestId("studio-shell")).toBeVisible();
    serverDown = false;
    await expect(page.getByTestId("studio-shell")).toBeVisible();
    await expect(page.getByTestId("setup-screen")).toHaveCount(0);
    const key = Buffer.from("AIzaSyGoodMockKey1234");
    // The database (and its WAL/shared-memory sidecars, if any) never hold the key...
    for (const name of ["studio.sqlite", "studio.sqlite-wal", "studio.sqlite-shm"]) {
      const file = path.join(dataDir, name);
      if (!fs.existsSync(file)) continue;
      expect(fs.readFileSync(file).includes(key), `${name} must not contain the key`).toBe(false);
    }
    // ...the isolated secrets file does.
    expect(fs.readFileSync(path.join(dataDir, "secrets.env")).includes(key)).toBe(true);

    // Inline setup: asking for sound effects (nobody connected covers them)
    // fails with [not_connected] and opens the drawer in place.
    await page.getByTestId("nav-room-production-office").click();
    await expect(page.getByTestId("production-office-room")).toBeVisible();
    await page.getByTestId("sandbox-modality-sfx").click();
    await expect(page.getByTestId("connect-drawer")).toBeVisible();
    await expect(page.getByTestId("connect-drawer-reason")).toContainText("Sound");
    await expect(page.getByTestId("connect-drawer-close")).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("connect-drawer")).toHaveCount(0);

    // The sidebar opens it explicitly too.
    await page.getByTestId("open-connect-btn").click();
    await expect(page.getByTestId("connect-drawer")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("connect-drawer")).toHaveCount(0);

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
  } finally {
    await stopProcess(server);
    await mock.close();
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Setup gate pressure: no way into the studio without a proven logline and a proven frame", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "reelmogul-tier2-gate-"));
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  const mock = await startMockProviders(SAMPLE_PNG);
  const env = { REELMOGUL_ANTHROPIC_BASE_URL: mock.url, REELMOGUL_GOOGLE_BASE_URL: mock.url };
  let server: ChildProcess | null = startServer(dataDir, serverPort, serverToken, env);
  const shot = (name: string) =>
    page.screenshot({ path: path.join(ARTIFACTS_DIR, `gate-${name}.png`), fullPage: true });
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (window as unknown as { __REELMOGUL_SERVER__: typeof conn }).__REELMOGUL_SERVER__ = conn;
      },
      { base_url: serverUrl, token: serverToken, media_base_url: `${serverUrl}/m/${serverToken}` },
    );
    await page.goto("/");
    const setup = page.getByTestId("setup-screen");
    const open = page.getByTestId("setup-open-studio");
    await expect(setup).toBeVisible();
    await shot("1-empty");

    // Keyboard and programmatic escapes do nothing.
    await page.keyboard.press("Escape");
    await page.evaluate(() =>
      (document.querySelector('[data-testid="theme-toggle"]') as HTMLElement | null)?.click(),
    );
    await expect(setup).toBeVisible();
    await expect(open).toBeDisabled();
    // The finish endpoint itself refuses.
    const forced = await page.evaluate(
      async ([b, t]) =>
        (await fetch(`${b}/api/complete_onboarding`, {
          method: "POST",
          headers: { "content-type": "application/json", authorization: `Bearer ${t}` },
          body: "{}",
        }).then((r) => r.json())) as { err?: string },
      [serverUrl, serverToken],
    );
    expect(forced.err).toContain("must be proven working first");

    // Writing connected and proven, but images aren't: still locked.
    await page.getByTestId("paste-key-input").fill("sk-ant-api03-good");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toContainText("Anthropic connected");
    await expect(page.getByTestId("run-test-storyboard_still")).toBeDisabled();
    await page.getByTestId("run-test-screenplay").click();
    await expect(page.getByTestId("screen-test-logline")).toBeVisible();
    await expect(open).toBeDisabled();
    await expect(page.getByTestId("setup-blocker")).toContainText("makes images");
    await shot("2-text-only");

    // An image service that can't generate (billing off) fails the test and
    // keeps the studio closed, with a direction.
    await page.getByTestId("paste-key-input").fill(BILLING_OFF_KEY);
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toContainText("Google connected");
    await page.getByTestId("run-test-storyboard_still").click();
    await expect(page.getByTestId("screen-test-error-storyboard_still")).toContainText("billing");
    await expect(page.getByTestId("screen-test-frame")).toHaveCount(0);
    await expect(open).toBeDisabled();
    const blockerText = page.getByTestId("setup-blocker");
    await expect(blockerText).toContainText(/image test failed/i);
    await expect(blockerText).toContainText("billing");
    await expect(page.getByTestId("sheet-status-images")).toHaveText("test failed");
    await expect(page.getByTestId("provider-state-google")).toContainText("Image test failed");
    await expect(page.getByTestId("run-test-storyboard_still")).toContainText("again");
    await shot("3-image-failed");

    // Reload mid-flow: still in setup, writing stays proven, image still not.
    await page.reload();
    await expect(setup).toBeVisible();
    await expect(page.getByTestId("sheet-status-writing")).toHaveText("✓ tested");
    await expect(page.getByTestId("sheet-status-images")).not.toHaveText("✓ tested");
    await expect(open).toBeDisabled();

    // A working image key: the frame comes back and only now may setup finish.
    await page.getByTestId("paste-key-input").fill("AIzaSyGoodMockKey1234");
    await page.getByTestId("paste-key-connect").click();
    await expect(page.getByTestId("paste-key-result")).toContainText("Google connected");
    await page.getByTestId("run-test-storyboard_still").click();
    await expect(page.getByTestId("screen-test-frame")).toBeVisible();
    await expect(open).toBeEnabled();
    await shot("4-proven");
    await open.click();
    await expect(setup).toHaveCount(0);
  } finally {
    await stopProcess(server);
    await mock.close();
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Paid renders are always visible and cancellable from anywhere in the studio", async ({ page }) => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "reelmogul-tier2-render-"));
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  const mock = await startMockProviders(SAMPLE_PNG);
  const env = { REELMOGUL_ANTHROPIC_BASE_URL: mock.url, REELMOGUL_GOOGLE_BASE_URL: mock.url };
  const server: ChildProcess | null = startServer(dataDir, serverPort, serverToken, env);
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });
  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (window as unknown as { __REELMOGUL_SERVER__: typeof conn }).__REELMOGUL_SERVER__ = conn;
      },
      { base_url: serverUrl, token: serverToken, media_base_url: `${serverUrl}/m/${serverToken}` },
    );
    await page.goto("/");
    // Real (mocked) services: Anthropic writes, Google paints and shoots.
    for (const key of ["sk-ant-api03-good", "AIzaSyGoodMockKey1234"]) {
      await page.getByTestId("paste-key-input").fill(key);
      await page.getByTestId("paste-key-connect").click();
      await expect(page.getByTestId("paste-key-result")).toContainText("connected");
    }
    await page.getByTestId("run-test-screenplay").click();
    await expect(page.getByTestId("screen-test-logline")).toBeVisible();
    await page.getByTestId("run-test-storyboard_still").click();
    await expect(page.getByTestId("screen-test-frame")).toBeVisible();
    await page.getByTestId("setup-open-studio").click();
    await expect(page.getByTestId("setup-screen")).toHaveCount(0);

    // Nothing rendering: no indicator.
    await expect(page.getByTestId("rendering-indicator")).toHaveCount(0);

    // Start a paid video render (never finishes at the mock provider)...
    await page.getByTestId("nav-room-production-office").click();
    await page.getByTestId("sandbox-modality-video").click();
    await expect(page.getByTestId("sandbox-cost-estimate")).not.toContainText("$0.00");
    await page.getByTestId("sandbox-generate-btn").click();

    // ...then leave for another room: the studio still shows paid work rolling.
    await page.getByTestId("nav-room-studio").click();
    const indicator = page.getByTestId("rendering-indicator");
    await expect(indicator).toBeVisible({ timeout: 10_000 });
    await expect(indicator).toContainText("1");
    await expect(indicator).toContainText("$");
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, "render-indicator.png"), fullPage: false });

    // The indicator opens the render queue with the live job.
    await indicator.click();
    const queue = page.getByTestId("render-queue");
    await expect(queue).toBeVisible();
    const row = queue.getByTestId("render-row").first();
    await expect(row).toContainText("Gemini Omni");
    await expect(row).toContainText("$");
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, "render-queue.png"), fullPage: false });

    // Cancel asks first and says what cancelling means for charges.
    await row.getByRole("button", { name: /cancel/i }).click();
    const confirm = page.getByTestId("cancel-render-confirm");
    await expect(confirm).toBeVisible();
    await expect(confirm).toContainText(/charge/i);
    await confirm.getByRole("button", { name: /stop render/i }).click();

    await expect(queue.getByTestId("render-row")).toHaveCount(0, { timeout: 10_000 });
    await expect(page.getByTestId("rendering-indicator")).toHaveCount(0, { timeout: 10_000 });
    // The cancelled job stays in history, marked as possibly charged.
    await expect(page.getByTestId("job-row").first()).toContainText(/cancelled/i);
  } finally {
    await stopProcess(server);
    await mock.close();
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Phase 3 Tier 2: Day-0 Library upload/gen, Collections mosaic, multi-angle Lock + Smart Link Auto-Pin, Creative Direction & Bible", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(
    path.join(os.tmpdir(), "reelmogul-tier2-p3-"),
  );
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  let server: ChildProcess | null = startServer(
    dataDir,
    serverPort,
    serverToken,
  );
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (
          window as unknown as {
            __REELMOGUL_SERVER__: {
              base_url: string;
              token: string;
              media_base_url: string;
            };
          }
        ).__REELMOGUL_SERVER__ = conn;
      },
      {
        base_url: serverUrl,
        token: serverToken,
        media_base_url: `${serverUrl}/m/${serverToken}`,
      },
    );

    await page.goto("/");
    await completeSetup(page);

    // 1. Day-0 Global Library BEFORE creating any Project: Upload + Generate Image!
    await page.getByTestId("nav-room-library").click();
    await expect(page.getByTestId("library-room")).toBeVisible();

    // Setup's screen test already generated one still into the Global
    // Library. Wait for it first, so each count below can only be met by
    // the upload and then the generated image (counting from zero let the
    // setup still satisfy "1" and the upload satisfy "2", and CI failed
    // whenever both landed in one refresh).
    const mediaCards = page.getByTestId("library-media-card");
    await expect(mediaCards).toHaveCount(1, { timeout: 10_000 });
    await page.getByTestId("library-upload-input").setInputFiles(SAMPLE_PNG);
    await expect(mediaCards).toHaveCount(2, { timeout: 10_000 });
    await page.getByTestId("library-gen-image-btn").click();
    await expect(mediaCards).toHaveCount(3, { timeout: 15_000 });

    // 2. Create Day-0 Collection and populate mosaic
    await page.getByTestId("library-tab-collections").click();
    await page.getByTestId("collection-name-input").fill("Orbital Lookbook");
    await page.getByTestId("create-collection-btn").click();
    await expect(page.getByTestId("collection-card")).toHaveCount(1);
    await page.getByTestId("add-asset-to-coll-icon.png").click();
    await expect(page.getByTestId("collection-member-item")).toHaveCount(1);

    // 3. Create Global Character with 2 multi-angle references, Lock v1
    await page.getByTestId("library-tab-elements").click();
    await page.getByTestId("element-name-input").fill("Captain Mara");
    await page
      .getByTestId("element-desc-input")
      .fill("Orbital lighthouse keeper");
    await page
      .getByTestId("element-notes-input")
      .fill("Weathered 1970s amber flight jacket");
    await page.getByTestId("create-element-btn").click();
    await expect(page.getByTestId("inspector-element-name")).toHaveText(
      "Captain Mara",
    );

    // Generate 2 angles (Front + Profile)
    await page.getByTestId("angle-label-select").selectOption("Front");
    await page.getByTestId("generate-angle-btn").click();
    await expect(page.getByTestId("element-angle-card")).toHaveCount(1, {
      timeout: 15_000,
    });
    await page.getByTestId("angle-label-select").selectOption("Profile");
    await page.getByTestId("generate-angle-btn").click();
    await expect(page.getByTestId("element-angle-card")).toHaveCount(2, {
      timeout: 15_000,
    });

    // Lock v1
    await page.getByTestId("lock-element-btn").click();
    await expect(page.getByTestId("inspector-element-rev")).toContainText(
      "v1 locked",
    );

    // 4. Create a Project in Studio, return to Library, Smart-Link Attach Captain Mara (Auto-Pins v1!)
    await page.getByTestId("nav-room-studio").click();
    await page.getByTestId("project-name-input").fill("Frontier Station");
    await page.getByTestId("create-project-submit").click();
    await expect(page.getByTestId("project-count")).toHaveText("1");

    await page.getByTestId("nav-room-library").click();
    await page.getByTestId("library-tab-elements").click();
    await page.getByTestId("attach-element-btn").click();
    await expect(page.getByTestId("attach-element-btn")).toContainText(
      "Pinned v1 in Frontier Station",
    );

    // 5. Edit locked Captain Mara -> auto-forks v2 draft while Project stays pinned to v1!
    await page
      .getByTestId("edit-element-name-input")
      .fill("Captain Mara (EVA Suit)");
    await page.getByTestId("save-element-btn").click();
    await expect(page.getByTestId("inspector-element-rev")).toContainText(
      "v2 draft",
    );
    await expect(page.getByTestId("attach-element-btn")).toContainText(
      "Pinned v1 in Frontier Station",
    );

    // Screenshot Library Cast & World (Dark)
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase3-library-dark.png"),
      fullPage: false,
    });

    // 6. Creative Direction: apply 1970s Sci-Fi Analog preset, save, generate look-dev sample, save Bible
    await page.getByTestId("nav-room-creative-direction").click();
    await expect(page.getByTestId("creative-direction-room")).toBeVisible();
    await page.getByTestId("style-preset-retro-scifi-70s").click();
    await page.getByTestId("save-direction-btn").click();
    await expect(page.getByTestId("effective-direction-preview")).toContainText(
      "1970s analog",
    );
    await page.getByTestId("generate-lookdev-btn").click();
    await expect(page.getByTestId("lookdev-sample-image")).toBeVisible({
      timeout: 15_000,
    });

    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase3-direction-dark.png"),
      fullPage: false,
    });

    await page.getByTestId("direction-tab-bible").click();
    await page
      .getByTestId("bible-logline")
      .fill("A lone orbital beacon keeper answers a 12-second-delayed SOS.");
    await page
      .getByTestId("bible-world-rules")
      .fill("Analog vacuum tubes and magnetic tape survive solar flares.");
    await page.getByTestId("save-bible-btn").click();
    await expect(page.getByTestId("direction-notice")).toContainText(
      "Saved Project Bible",
    );

    // Light mode screenshot of Creative Direction
    await page.getByTestId("theme-toggle").click();
    await page.getByTestId("direction-tab-lookdev").click();
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase3-direction-light.png"),
      fullPage: false,
    });

    // 7. Restart server and verify Library + Direction + Bible survive restart
    await stopProcess(server);
    server = startServer(dataDir, serverPort, serverToken);
    await waitForHealth(serverUrl, server);

    await page.reload();
    await page.getByTestId("nav-room-creative-direction").click();
    await expect(page.getByTestId("effective-direction-preview")).toContainText(
      "1970s analog",
    );
    await page.getByTestId("direction-tab-bible").click();
    await expect(page.getByTestId("bible-logline")).toHaveValue(
      /12-second-delayed SOS/,
    );

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Phase 4 Tier 2: Script-First SLOPCANNON Guided Flow, Writer's Room breakdown, Storyboard stills, and playable FFmpeg Animatic", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(
    path.join(os.tmpdir(), "reelmogul-tier2-p4-"),
  );
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  let server: ChildProcess | null = startServer(
    dataDir,
    serverPort,
    serverToken,
  );
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (
          window as unknown as {
            __REELMOGUL_SERVER__: {
              base_url: string;
              token: string;
              media_base_url: string;
            };
          }
        ).__REELMOGUL_SERVER__ = conn;
      },
      {
        base_url: serverUrl,
        token: serverToken,
        media_base_url: `${serverUrl}/m/${serverToken}`,
      },
    );

    await page.goto("/");
    await completeSetup(page);

    // 1. Create Project -> Next Step Production Guide appears and points to Writer's Room
    await page.getByTestId("project-name-input").fill("Beacon Nine");
    await page.getByTestId("create-project-submit").click();
    await expect(page.getByTestId("production-guide-banner")).toBeVisible();
    await expect(page.getByTestId("guide-next-cta")).toContainText(
      "Writer's Room",
    );

    // 2. Follow Next Step CTA directly into Writer's Room
    await page.getByTestId("guide-next-cta").click();
    await expect(page.getByTestId("writers-room")).toBeVisible();

    // Load sample Fountain script and Analyze & Extract Cast, Locations & Shots
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("breakdown-summary")).toContainText(
      "Captain Mara",
    );
    await expect(page.getByTestId("extracted-shot-item")).toHaveCount(5);

    // Next Step Guide automatically advances to Creative Direction!
    await expect(page.getByTestId("guide-next-cta")).toContainText(
      "Look & Style",
    );

    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase4-writers-dark.png"),
      fullPage: false,
    });

    // 3. Jump to Storyboard, edit Shot 1 duration, Generate All Stills, Render Animatic!
    await page.getByTestId("goto-storyboard-btn").click();
    await expect(page.getByTestId("storyboard-room")).toBeVisible();
    await expect(page.getByTestId("shot-card-1")).toBeVisible();

    await page.getByTestId("generate-all-stills-btn").click();
    await expect(page.getByTestId("shot-still-img-5")).toBeVisible({
      timeout: 20_000,
    });

    await page.getByTestId("render-animatic-btn").click();
    const animVideo = page.getByTestId("animatic-video");
    await expect(animVideo).toBeVisible({ timeout: 20_000 });
    await expect
      .poll(
        async () =>
          await animVideo.evaluate(
            (el) =>
              el instanceof HTMLVideoElement &&
              el.readyState >= 1 &&
              el.videoWidth === 1280 &&
              el.duration >= 8.0 &&
              !el.error,
          ),
        { timeout: 15_000 },
      )
      .toBe(true);

    // Capture Storyboard + Animatic Dark & Light screenshots
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase4-storyboard-dark.png"),
      fullPage: false,
    });
    await page.getByTestId("theme-toggle").click();
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase4-storyboard-light.png"),
      fullPage: false,
    });

    // 4. Restart server and verify extracted shots, stills, and Animatic persist
    await stopProcess(server);
    server = startServer(dataDir, serverPort, serverToken);
    await waitForHealth(serverUrl, server);

    await page.reload();
    await page.getByTestId("nav-room-storyboard").click();
    await expect(page.getByTestId("animatic-video")).toBeVisible({
      timeout: 10_000,
    });
    await expect(page.getByTestId("shot-still-img-5")).toBeVisible();

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Phase 5 Tier 2: Director's Room takes & selective staleness, Screening Room mix, Cmd+K Director Bar, Master MP4 & .rmproject export", async ({
  page,
}) => {
  const dataDir = fs.mkdtempSync(
    path.join(os.tmpdir(), "reelmogul-tier2-p5-"),
  );
  const serverPort = await allocateFreePort();
  const serverToken = crypto.randomBytes(32).toString("hex");
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  let server: ChildProcess | null = startServer(
    dataDir,
    serverPort,
    serverToken,
  );
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  try {
    await waitForHealth(serverUrl, server);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (
          window as unknown as {
            __REELMOGUL_SERVER__: {
              base_url: string;
              token: string;
              media_base_url: string;
            };
          }
        ).__REELMOGUL_SERVER__ = conn;
      },
      {
        base_url: serverUrl,
        token: serverToken,
        media_base_url: `${serverUrl}/m/${serverToken}`,
      },
    );

    await page.goto("/");
    await completeSetup(page);

    // 1. Create Project & extract Sample Screenplay in Writer's Room
    await page.getByTestId("project-name-input").fill("Orbital Lighthouse");
    await page.getByTestId("create-project-submit").click();
    await expect(page.getByTestId("production-guide-banner")).toBeVisible();

    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("extracted-shot-item")).toHaveCount(5, {
      timeout: 15_000,
    });

    // 2. Open Director's Room -> shoot 2 video takes + 1 speech take for Shot 1, then shoot remaining shots
    await page.getByTestId("nav-room-directors-room").click();
    await expect(page.getByTestId("directors-room")).toBeVisible();

    await page.getByTestId("shoot-video-shot-1").click();
    await expect(page.getByTestId("video-take-card-1-1")).toBeVisible({
      timeout: 20_000,
    });
    await page.getByTestId("shoot-video-shot-1").click();
    await expect(page.getByTestId("video-take-card-1-2")).toBeVisible({
      timeout: 20_000,
    });

    // Swap winning take back to Take #1 on Shot 1
    await page.getByTestId("select-take-1-1").click();
    await expect(page.getByTestId("select-take-1-1")).toContainText("Winner");

    // Shoot speech take on Shot 1 & batch shoot missing video takes for Shots 2..5
    await page.getByTestId("shoot-speech-shot-1").click();
    await expect(page.getByTestId("directors-notice")).toContainText(
      "speech Take #1",
      { timeout: 20_000 },
    );
    await page.getByTestId("shoot-missing-takes-btn").click();
    await expect(page.getByTestId("video-take-card-5-1")).toBeVisible({
      timeout: 30_000,
    });

    // 3. Edit ONLY Shot 1 in Storyboard -> prove ONLY Shot 1 flags stale in Director's Room!
    await page.getByTestId("nav-room-storyboard").click();
    await page.getByTestId("shot-card-1").click();
    await page.getByTestId("shot-duration-input").fill("3000");
    await page.getByTestId("save-shot-btn").click();
    await expect(page.getByTestId("storyboard-notice")).toContainText(
      "Saved Shot #1",
    );

    await page.getByTestId("nav-room-directors-room").click();
    await expect(page.getByTestId("shot-stale-badge-1")).toBeVisible();
    await expect(page.getByTestId("shot-stale-badge-2")).toHaveCount(0);

    // Capture Director's Room Dark screenshot
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase5-directors-dark.png"),
      fullPage: false,
    });

    // 4. Open Screening Room -> add Music -> use Cmd+K Director Bar -> Assemble Master MP4!
    await page.getByTestId("goto-screening-btn").click();
    await expect(page.getByTestId("screening-room")).toBeVisible();

    await page.getByTestId("generate-music-btn").click();
    await expect(page.getByTestId("screening-notice")).toContainText(
      "Generated MUSIC track",
      { timeout: 20_000 },
    );

    // Open Contextual Director Bar via button (and Cmd+K works identically)
    await page.getByTestId("open-director-bar-btn").click();
    await expect(page.getByTestId("director-bar-modal")).toBeVisible();
    await page
      .getByTestId("director-bar-input")
      .fill("Lower music, boost dialogue, and switch to crossfade");
    await page.getByTestId("director-bar-propose-btn").click();
    await expect(page.getByTestId("director-proposal-cards")).toBeVisible();
    await expect(page.getByTestId("proposal-change-assembly_mix")).toBeVisible();
    await expect(
      page.getByTestId("proposal-change-assembly_transition"),
    ).toBeVisible();
    await page.getByTestId("director-bar-apply-btn").click();
    await expect(page.getByTestId("director-bar-modal")).toHaveCount(0);

    // Assemble unwatermarked Master MP4 and verify real HTML5 playback + dimensions
    await page.getByTestId("assemble-master-btn").click();
    const masterVideo = page.getByTestId("master-video");
    await expect(masterVideo).toBeVisible({ timeout: 30_000 });
    await expect
      .poll(
        async () =>
          await masterVideo.evaluate(
            (el) =>
              el instanceof HTMLVideoElement &&
              el.readyState >= 1 &&
              el.videoWidth === 1280 &&
              el.duration >= 7.0 &&
              !el.error,
          ),
        { timeout: 20_000 },
      )
      .toBe(true);

    // Export .rmproject portable archive and verify download succeeded
    const downloadPromise = page.waitForEvent("download");
    await page.getByTestId("export-rmproject-btn").click();
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toContain(".rmproject");
    const dlPath = await download.path();
    expect(dlPath).toBeTruthy();
    if (dlPath) {
      const stat = fs.statSync(dlPath);
      expect(stat.size).toBeGreaterThan(1000);
    }

    // Capture Screening Room Dark & Light screenshots
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase5-screening-dark.png"),
      fullPage: false,
    });
    await page.getByTestId("theme-toggle").click();
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase5-screening-light.png"),
      fullPage: false,
    });

    // Also capture Director's Room Light mode
    await page.getByTestId("nav-room-directors-room").click();
    await expect(page.getByTestId("director-shot-1")).toBeVisible();
    await page.screenshot({
      path: path.join(ARTIFACTS_DIR, "phase5-directors-light.png"),
      fullPage: false,
    });

    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test("Phase 6 Acceptance: Two-Episode Micro-Drama end-to-end (cast reuse, selective staleness, master MP4s, offline .rmproject restore & 8-room visual sweep)", async ({
  page,
}) => {
  test.setTimeout(90_000);
  const dataDirA = fs.mkdtempSync(
    path.join(os.tmpdir(), "reelmogul-tier2-p6-src-"),
  );
  const dataDirB = fs.mkdtempSync(
    path.join(os.tmpdir(), "reelmogul-tier2-p6-dst-"),
  );
  const serverPortA = await allocateFreePort();
  const serverTokenA = crypto.randomBytes(32).toString("hex");
  const serverUrlA = `http://127.0.0.1:${serverPortA}`;
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

  let serverA: ChildProcess | null = startServer(
    dataDirA,
    serverPortA,
    serverTokenA,
  );
  let serverB: ChildProcess | null = null;
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => pageErrors.push(err.message));

  try {
    await waitForHealth(serverUrlA, serverA);
    await page.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (
          window as unknown as {
            __REELMOGUL_SERVER__: {
              base_url: string;
              token: string;
              media_base_url: string;
            };
          }
        ).__REELMOGUL_SERVER__ = conn;
      },
      {
        base_url: serverUrlA,
        token: serverTokenA,
        media_base_url: `${serverUrlA}/m/${serverTokenA}`,
      },
    );

    await page.goto("/");
    await completeSetup(page);

    // 1. Create Project & set 1970s Sci-Fi Analog Creative Direction
    await page
      .getByTestId("project-name-input")
      .fill("Orbital Lighthouse Series");
    await page.getByTestId("create-project-submit").click();
    await expect(page.getByTestId("production-guide-banner")).toBeVisible();

    await page.getByTestId("nav-room-creative-direction").click();
    await page.getByTestId("style-preset-retro-scifi-70s").click();
    await page.getByTestId("save-direction-btn").click();
    await expect(page.getByTestId("effective-direction-preview")).toContainText(
      "1970s analog",
    );

    // 2. Create & lock 2 Characters (Captain Mara, Director Vance) + 1 Location in Library
    await page.getByTestId("nav-room-library").click();
    await page.getByTestId("library-tab-elements").click();

    for (const [name, desc, notes] of [
      [
        "Captain Mara",
        "Station commander",
        "Weathered amber flight jacket, warm CRT key light",
      ],
      [
        "Director Vance",
        "Ground control supervisor",
        "Crisp slate uniform, glasses, calm expression",
      ],
    ]) {
      await page.getByTestId("element-name-input").fill(name);
      await page.getByTestId("element-desc-input").fill(desc);
      await page.getByTestId("element-notes-input").fill(notes);
      await page.getByTestId("create-element-btn").click();
      await expect(page.getByTestId("inspector-element-name")).toHaveText(name);
      await page.getByTestId("generate-angle-btn").click();
      await expect(page.getByTestId("element-angle-card")).toHaveCount(1, {
        timeout: 15_000,
      });
      await page.getByTestId("lock-element-btn").click();
      await expect(page.getByTestId("inspector-element-rev")).toContainText(
        "v1 locked",
      );
      await page.getByTestId("attach-element-btn").click();
      await expect(page.getByTestId("attach-element-btn")).toContainText(
        "Pinned v1",
      );
    }

    // 3. Episode 1 end-to-end: Script -> Extract (reuses locked cast!) -> Storyboard -> Animatic -> Takes -> Master MP4
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("new-video-title-input").fill("Signal From Dock Four");
    await page.getByTestId("create-video-btn").click();
    await expect(page.getByTestId("video-pill-1")).toBeVisible();

    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("writers-notice")).toContainText(
      "2 reused from Library",
      { timeout: 15_000 },
    );
    await expect(page.getByTestId("extracted-shot-item")).toHaveCount(5);

    await page.getByTestId("goto-storyboard-btn").click();
    await page.getByTestId("generate-all-stills-btn").click();
    await expect(page.getByTestId("shot-still-img-5")).toBeVisible({
      timeout: 25_000,
    });
    await page.getByTestId("render-animatic-btn").click();
    await expect(page.getByTestId("animatic-video")).toBeVisible({
      timeout: 20_000,
    });

    await page.getByTestId("nav-room-directors-room").click();
    await page.getByTestId("shoot-missing-takes-btn").click();
    await expect(page.getByTestId("video-take-card-5-1")).toBeVisible({
      timeout: 30_000,
    });

    await page.getByTestId("goto-screening-btn").click();
    await page.getByTestId("assemble-master-btn").click();
    const ep1Master = page.getByTestId("master-video");
    await expect(ep1Master).toBeVisible({ timeout: 25_000 });
    await expect
      .poll(
        async () =>
          await ep1Master.evaluate(
            (el) =>
              el instanceof HTMLVideoElement &&
              el.readyState >= 1 &&
              el.videoWidth === 1280 &&
              !el.error,
          ),
        { timeout: 15_000 },
      )
      .toBe(true);

    // 4. Episode 2 reusing Episode 1's locked cast & location with ZERO manual re-upload!
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("new-video-title-input").fill("The Hatch Opens");
    await page.getByTestId("create-video-btn").click();
    await expect(page.getByTestId("video-pill-2")).toBeVisible();

    const EP2_SCRIPT = `INT. ORBITAL LIGHTHOUSE BRIDGE - NIGHT

Red emergency beacons sweep across the curved observation deck.

CAPTAIN MARA
Opening Dock Four now. Hold my channel open.

DIRECTOR VANCE (V.O.)
Copy that, Mara. Telemetry looks steady.`;
    await page.getByTestId("script-textarea").fill(EP2_SCRIPT);
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("writers-notice")).toContainText(
      "3 reused from Library",
      { timeout: 15_000 },
    );

    // Shoot Episode 2 takes: 2 takes on Shot 1, swap to Take #1, shoot missing takes
    await page.getByTestId("nav-room-directors-room").click();
    const ep2OptionVal = await page
      .getByTestId("directors-video-select")
      .locator("option")
      .nth(1)
      .getAttribute("value");
    expect(ep2OptionVal).toBeTruthy();
    await page
      .getByTestId("directors-video-select")
      .selectOption(ep2OptionVal!);

    await page.getByTestId("shoot-video-shot-1").click();
    await expect(page.getByTestId("video-take-card-1-1")).toBeVisible({
      timeout: 20_000,
    });
    await page.getByTestId("shoot-video-shot-1").click();
    await expect(page.getByTestId("video-take-card-1-2")).toBeVisible({
      timeout: 20_000,
    });
    await page.getByTestId("select-take-1-1").click();
    await page.getByTestId("shoot-missing-takes-btn").click();
    await expect(page.getByTestId("video-take-card-3-1")).toBeVisible({
      timeout: 25_000,
    });

    // Edit ONLY Episode 2 Shot 1 -> verify ONLY Shot 1 flags stale (Shot 2 stays fresh!)
    await page.getByTestId("nav-room-storyboard").click();
    await page
      .getByTestId("storyboard-video-select")
      .selectOption(ep2OptionVal!);
    await page.getByTestId("shot-card-1").click();
    await page.getByTestId("shot-duration-input").fill("3000");
    await page.getByTestId("save-shot-btn").click();
    await expect(page.getByTestId("storyboard-notice")).toContainText(
      "Saved Shot #1",
    );

    await page.getByTestId("nav-room-directors-room").click();
    await page
      .getByTestId("directors-video-select")
      .selectOption(ep2OptionVal!);
    await expect(page.getByTestId("shot-stale-badge-1")).toBeVisible();
    await expect(page.getByTestId("shot-stale-badge-2")).toHaveCount(0);

    // Re-shoot ONLY stale Shot 1 -> verify Shot 1 stale badge CLEARS (never loops!)
    await page.getByTestId("reshoot-stale-btn").click();
    await expect(page.getByTestId("video-take-card-1-3")).toBeVisible({
      timeout: 20_000,
    });
    await expect(page.getByTestId("shot-stale-badge-1")).toHaveCount(0);
    await expect(page.getByTestId("reshoot-stale-btn")).toHaveCount(0);

    // Assemble Episode 2 Master MP4
    await page.getByTestId("goto-screening-btn").click();
    await page
      .getByTestId("screening-video-select")
      .selectOption(ep2OptionVal!);
    await page.getByTestId("assemble-master-btn").click();
    await expect(page.getByTestId("master-video")).toBeVisible({
      timeout: 25_000,
    });

    // 5. Full 8-room Dark & Light Visual Audit screenshots
    const roomsToAudit = [
      ["studio", "studio-room"],
      ["library", "library-room"],
      ["creative-direction", "creative-direction-room"],
      ["writers-room", "writers-room"],
      ["storyboard", "storyboard-room"],
      ["directors-room", "directors-room"],
      ["screening-room", "screening-room"],
      ["production-office", "production-office-room"],
    ] as const;

    for (const [roomId, testId] of roomsToAudit) {
      await page.getByTestId(`nav-room-${roomId}`).click();
      await expect(page.getByTestId(testId)).toBeVisible();
      await page.screenshot({
        path: path.join(ARTIFACTS_DIR, `phase6-${roomId}-dark.png`),
        fullPage: false,
      });
    }
    await page.getByTestId("theme-toggle").click();
    for (const [roomId, testId] of roomsToAudit) {
      await page.getByTestId(`nav-room-${roomId}`).click();
      await expect(page.getByTestId(testId)).toBeVisible();
      await page.screenshot({
        path: path.join(ARTIFACTS_DIR, `phase6-${roomId}-light.png`),
        fullPage: false,
      });
    }

    // 6. Export .rmproject from Studio A, launch brand-new empty Studio B, import offline & verify playback!
    await page.getByTestId("nav-room-screening-room").click();
    const dlPromise = page.waitForEvent("download");
    await page.getByTestId("export-rmproject-btn").click();
    const dl = await dlPromise;
    const exportedArchivePath = path.join(dataDirA, "exported-series.rmproject");
    await dl.saveAs(exportedArchivePath);
    expect(fs.statSync(exportedArchivePath).size).toBeGreaterThan(2000);

    await stopProcess(serverA);
    serverA = null;

    const serverPortB = await allocateFreePort();
    const serverTokenB = crypto.randomBytes(32).toString("hex");
    const serverUrlB = `http://127.0.0.1:${serverPortB}`;
    serverB = startServer(dataDirB, serverPortB, serverTokenB);
    await waitForHealth(serverUrlB, serverB);

    const ctxB = await page.context().browser()!.newContext();
    const pageB = await ctxB.newPage();
    pageB.on("console", (msg) => {
      if (msg.type() === "error") consoleErrors.push(msg.text());
    });
    pageB.on("pageerror", (err) => pageErrors.push(err.message));

    await pageB.addInitScript(
      (conn: { base_url: string; token: string; media_base_url: string }) => {
        (
          window as unknown as {
            __REELMOGUL_SERVER__: {
              base_url: string;
              token: string;
              media_base_url: string;
            };
          }
        ).__REELMOGUL_SERVER__ = conn;
      },
      {
        base_url: serverUrlB,
        token: serverTokenB,
        media_base_url: `${serverUrlB}/m/${serverTokenB}`,
      },
    );

    await pageB.goto(page.url().replace(/\/$/, "") || "http://127.0.0.1:4173/");
    await completeSetup(pageB);
    // Day-0 zero-project offline restore directly in Screening Room!
    await pageB.getByTestId("nav-room-screening-room").click();
    await pageB
      .getByTestId("import-rmproject-input")
      .setInputFiles(exportedArchivePath);
    await expect(pageB.getByTestId("screening-notice")).toContainText(
      'Imported "Orbital Lighthouse Series" (2 video(s)',
      { timeout: 20_000 },
    );

    const restoredMaster = pageB.getByTestId("master-video");
    await expect(restoredMaster).toBeVisible({ timeout: 15_000 });
    await expect
      .poll(
        async () =>
          await restoredMaster.evaluate(
            (el) =>
              el instanceof HTMLVideoElement &&
              el.readyState >= 1 &&
              el.videoWidth === 1280 &&
              !el.error,
          ),
        { timeout: 15_000 },
      )
      .toBe(true);

    await ctxB.close();
    expect(consoleErrors, "unexpected browser console errors").toEqual([]);
    expect(pageErrors, "unexpected uncaught page errors").toEqual([]);
  } finally {
    await stopProcess(serverA);
    await stopProcess(serverB);
    fs.rmSync(dataDirA, { recursive: true, force: true });
    fs.rmSync(dataDirB, { recursive: true, force: true });
  }
});
