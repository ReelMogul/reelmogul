// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from "@playwright/test";
import path from "node:path";
import { ARTIFACTS_DIR, completeSetup, withStudio } from "./harness";

test("Call sheet: what the film asks of each department, proof from real jobs, and a test for any need", async ({
  page,
}) => {
  await withStudio(page, "call-sheet", async (studio) => {
    await page.goto("/");
    await completeSetup(page);
    await page.getByTestId("project-name-input").fill("Beacon Nine");
    await page.getByTestId("create-project-submit").click();

    // No script yet: the sheet says who is on each job and nothing of the film.
    await page.getByTestId("nav-room-production-office").click();
    await expect(page.getByTestId("call-sheet")).toBeVisible();
    await expect(page.getByTestId("sheet-uses-video")).toHaveText("can wait");
    // Setup's own screen tests were real jobs, so they already count as proof.
    await expect(page.getByTestId("sheet-proof-writing")).toHaveAttribute("data-proof", "proven");
    await expect(page.getByTestId("sheet-proof-video")).toHaveAttribute("data-proof", "untested");

    // Break a script down, and the sheet counts what the film will ask for.
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("breakdown-summary")).toContainText("Captain Mara");
    await page.getByTestId("nav-room-production-office").click();
    await expect(page.getByTestId("sheet-uses-writing")).toHaveText("1 script and 1 scene plan");
    await expect(page.getByTestId("sheet-uses-images")).toHaveText(
      /^\d+ frames to board, 1 face to cast$/,
    );
    await expect(page.getByTestId("sheet-uses-video")).toHaveText(/^\d+ takes to shoot$/);
    await expect(page.getByTestId("sheet-uses-voices")).toHaveText("3 lines to speak");
    await expect(page.getByTestId("sheet-uses-music")).toHaveText("1 score");
    // Every task still shows its model and what one unit costs.
    await expect(page.getByTestId("task-route-select-shot_take")).toBeVisible();
    await expect(page.getByTestId("task-route-transcribe")).toBeVisible();
    // Nothing here is the filmmaker's pick yet, and the sheet says how the
    // studio chooses until it is.
    const shotTake = page.getByTestId("task-route-about-shot_take");
    await expect(shotTake).toHaveAttribute("data-picked", "no");
    await expect(shotTake).not.toContainText("Your pick.");
    await expect(page.getByTestId("sheet-default-rule")).toContainText(
      "The studio does not rate models.",
    );

    // Nothing has spoken a line yet. Test it: one real line, and that is the proof.
    const voices = page.getByTestId("sheet-proof-voices");
    await expect(voices).toHaveAttribute("data-proof", "untested");
    await page.getByTestId("sheet-test-voices").click();
    await expect(voices).toHaveAttribute("data-proof", "proven", { timeout: 20_000 });
    await expect(voices).toHaveText("✓ worked 1 time");
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, "call-sheet-film-dark.png") });

    // Proof is the ledger's, so it is still there after a restart.
    await studio.restart();
    await page.reload();
    await page.getByTestId("nav-room-production-office").click();
    await expect(page.getByTestId("sheet-proof-voices")).toHaveAttribute("data-proof", "proven");
    await page.getByTestId("theme-toggle").click();
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, "call-sheet-film-light.png") });
  });
});
