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
      async () => (await statusBadge.getText()).trim() === "ok",
      { timeout: 15_000, timeoutMsg: "Expected status-badge to reach 'ok'" },
    );

    const dataDirEl = await $('[data-testid="data-dir"]');
    const shownDataDir = (await dataDirEl.getText()).trim();
    if (process.env.REELMOGUL_DATA_DIR) {
      assert.equal(shownDataDir, process.env.REELMOGUL_DATA_DIR);
    }

    if (MODE === "verify-persisted") {
      const countEl = await $('[data-testid="project-count"]');
      await browser.waitUntil(
        async () => (await countEl.getText()).trim() === "1",
        { timeout: 10_000, timeoutMsg: "Expected persisted project count 1 after restart" },
      );
      const nameEl = await $('[data-testid="project-name"]');
      assert.equal((await nameEl.getText()).trim(), "Frontier Station");

      await browser.saveScreenshot(
        path.join(ARTIFACTS_DIR, "tier3-tauri-persisted.png"),
      );
      return;
    }

    // Fresh start assertions
    const countEl = await $('[data-testid="project-count"]');
    assert.equal((await countEl.getText()).trim(), "0");

    // Validation error round-trip through real Tauri IPC
    const input = await $('[data-testid="project-name-input"]');
    const submit = await $('[data-testid="create-project-submit"]');
    await input.setValue("   ");
    await submit.click();

    const errBanner = await $('[data-testid="error-banner"]');
    await errBanner.waitForDisplayed({ timeout: 10_000 });
    assert.match(await errBanner.getText(), /must not be empty/i);

    // Create a persisted project through real Tauri IPC + SQLite
    await input.clearValue();
    await input.setValue("Frontier Station");
    await submit.click();

    await browser.waitUntil(
      async () => (await countEl.getText()).trim() === "1",
      { timeout: 10_000, timeoutMsg: "Expected project count to increment to 1" },
    );

    const nameEl = await $('[data-testid="project-name"]');
    assert.equal((await nameEl.getText()).trim(), "Frontier Station");

    await browser.saveScreenshot(path.join(ARTIFACTS_DIR, "tier3-tauri.png"));
  });
});
