// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "../../..");
const ARTIFACTS_DIR = path.join(REPO_ROOT, "test-artifacts");
const MODE = process.env.REELMOGUL_TIER3_MODE ?? "create";
if (MODE !== "create" && MODE !== "verify-persisted") {
  throw new Error(
    `Invalid REELMOGUL_TIER3_MODE="${MODE}" (expected "create" or "verify-persisted")`,
  );
}

describe("Tier 3: Real Compiled Tauri 2 Binary E2E", () => {
  it(`executes ${MODE} workflow inside real WebView`, async () => {
    fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });

    const statusBadge = await $('[data-testid="status-badge"]');
    await statusBadge.waitForDisplayed({ timeout: 15_000 });
    await browser.waitUntil(
      async () => (await statusBadge.getText()).includes("ok"),
      { timeout: 15_000, timeoutMsg: "Expected status-badge to reach 'ok'" },
    );

    if (MODE === "verify-persisted") {
      // Settings have loaded once the studio content (project count) shows;
      // only then is the absence of setup meaningful.
      const countEl = await $('[data-testid="project-count"]');
      await countEl.waitForDisplayed({ timeout: 15_000 });
      await browser.waitUntil(
        async () => (await countEl.getText()).trim() === "1",
        {
          timeout: 10_000,
          timeoutMsg: "Expected persisted project count 1 after restart",
        },
      );

      // First-run setup should stay finished after restart
      const modals = await $$('[data-testid="setup-screen"]');
      assert.equal(modals.length, 0);

      // The create run made 2 assets: the setup screen test's frame plus the
      // demo clip.
      const assetCountEl = await $('[data-testid="asset-count"]');
      assert.equal((await assetCountEl.getText()).trim(), "2");

      const nameEl = await $('[data-testid="project-name"]');
      assert.equal((await nameEl.getText()).trim(), "Frontier Station");

      // Verify authenticated loopback video still loads after restart
      const videoEl = await $('[data-testid="theater-video"]');
      await videoEl.waitForDisplayed({ timeout: 10_000 });

      // Walk all 9 rooms inside real compiled Tauri 2 WebKitGTK WebView
      const rooms: Array<[string, string]> = [
        ["library", "library-room"],
        ["creative-direction", "creative-direction-room"],
        ["writers-room", "writers-room"],
        ["character-studio", "character-studio-room"],
        ["storyboard", "storyboard-room"],
        ["directors-room", "directors-room"],
        ["screening-room", "screening-room"],
        ["production-office", "production-office-room"],
        ["studio", "studio-room"],
      ];
      for (const [roomId, roomTestId] of rooms) {
        const navBtn = await $(`[data-testid="nav-room-${roomId}"]`);
        await navBtn.click();
        const panel = await $(`[data-testid="${roomTestId}"]`);
        await panel.waitForDisplayed({ timeout: 10_000 });
      }

      await browser.saveScreenshot(
        path.join(ARTIFACTS_DIR, "tier3-tauri-persisted.png"),
      );
      return;
    }

    // First-run setup: run the screen test, then open the studio
    const writeTest = await $('[data-testid="run-test-screenplay"]');
    await writeTest.waitForDisplayed({ timeout: 10_000 });
    await writeTest.click();
    await (await $('[data-testid="screen-test-logline"]')).waitForDisplayed({ timeout: 15_000 });
    const frameTest = await $('[data-testid="run-test-storyboard_still"]');
    await frameTest.waitForEnabled({ timeout: 15_000 });
    await frameTest.click();
    await (await $('[data-testid="screen-test-frame"]')).waitForDisplayed({ timeout: 15_000 });
    await (await $('[data-testid="setup-open-studio"]')).click();
    await (await $('[data-testid="setup-screen"]')).waitForDisplayed({
      reverse: true,
      timeout: 10_000,
    });

    const dataDirEl = await $('[data-testid="data-dir"]');
    await dataDirEl.waitForDisplayed({ timeout: 10_000 });
    if (process.env.REELMOGUL_DATA_DIR) {
      assert.equal(
        (await dataDirEl.getText()).trim(),
        process.env.REELMOGUL_DATA_DIR,
      );
    }

    // Validation error round-trip through real Tauri IPC
    const input = await $('[data-testid="project-name-input"]');
    const submit = await $('[data-testid="create-project-submit"]');
    await input.setValue("   ");
    await submit.click();

    const errBanner = await $('[data-testid="error-banner"]');
    await errBanner.waitForDisplayed({ timeout: 10_000 });
    assert.match(await errBanner.getText(), /must not be empty/i);

    // Create persisted project
    await input.clearValue();
    await input.setValue("Frontier Station");
    await submit.click();

    const countEl = await $('[data-testid="project-count"]');
    await browser.waitUntil(
      async () => (await countEl.getText()).trim() === "1",
      {
        timeout: 10_000,
        timeoutMsg: "Expected project count to increment to 1",
      },
    );

    // Generate real FFmpeg demo clip and verify native video load in WebKitGTK
    const demoBtn = await $('[data-testid="generate-demo-clip-btn"]');
    await demoBtn.click();

    const videoEl = await $('[data-testid="theater-video"]');
    await videoEl.waitForDisplayed({ timeout: 15_000 });

    try {
      await browser.waitUntil(
        async () => {
          const ready = await browser.execute(() => {
            const v = document.querySelector<HTMLVideoElement>(
              '[data-testid="theater-video"]',
            );
            return v
              ? v.readyState >= 1 && v.videoWidth === 640 && !v.error
              : false;
          });
          return ready === true;
        },
        {
          timeout: 15_000,
          timeoutMsg:
            "Expected loopback video to load 640x360 metadata in WebKitGTK",
        },
      );
    } catch (err) {
      const diag = await browser.execute(() => {
        const v = document.querySelector<HTMLVideoElement>(
          '[data-testid="theater-video"]',
        );
        return v
          ? {
              src: v.src,
              readyState: v.readyState,
              networkState: v.networkState,
              videoWidth: v.videoWidth,
              duration: v.duration,
              errorCode: v.error?.code ?? null,
              errorMessage: v.error?.message ?? null,
            }
          : null;
      });
      throw new Error(`${String(err)} | videoDiag=${JSON.stringify(diag)}`);
    }

    await browser.saveScreenshot(path.join(ARTIFACTS_DIR, "tier3-tauri.png"));
  });
});
