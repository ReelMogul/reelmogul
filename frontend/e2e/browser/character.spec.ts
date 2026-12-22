// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test, type Page } from "@playwright/test";
import path from "node:path";
import { ARTIFACTS_DIR, completeSetup, withStudio } from "./harness";

/** A project whose sample script is broken down: two characters to cast. */
async function projectWithScript(page: Page): Promise<void> {
  await page.goto("/");
  await completeSetup(page);
  await page.getByTestId("project-name-input").fill("Beacon Nine");
  await page.getByTestId("create-project-submit").click();
  await page.getByTestId("nav-room-writers-room").click();
  await page.getByTestId("load-sample-script-btn").click();
  await page.getByTestId("analyze-script-btn").click();
  await expect(page.getByTestId("breakdown-summary")).toContainText("Captain Mara");
}

const shot = (page: Page, name: string) =>
  page.screenshot({ path: path.join(ARTIFACTS_DIR, `${name}.png`), fullPage: false });

test("Character Studio: the cast, a character's sides and a saved brief", async ({ page }) => {
  await withStudio(page, "character-brief", async (studio) => {
    await projectWithScript(page);

    await page.getByTestId("nav-room-character-studio").click();
    await expect(page.getByTestId("character-studio-room")).toBeVisible();

    // Everyone the script names is on the board, most seen first, with what
    // casting still lacks.
    const rail = page.getByTestId("cast-rail-item");
    await expect(rail).toHaveCount(2);
    await expect(rail.nth(0)).toContainText("Captain Mara");
    await expect(rail.nth(0).getByTestId("cast-rail-status")).toHaveText(
      "Needs a face and a voice",
    );
    await expect(rail.nth(1)).toContainText("Director Vance");

    // The first character is open, with their own lines as the script has them.
    await expect(page.getByTestId("character-name")).toHaveText("Captain Mara");
    const sides = page.getByTestId("side-line");
    await expect(sides).toHaveCount(2);
    await expect(sides.nth(0)).toContainText("Twelve seconds of signal lag.");
    await expect(sides.nth(0)).toContainText("(leaning over the radar console)");

    // The other character is heard, not seen.
    await rail.nth(1).click();
    await expect(page.getByTestId("character-name")).toHaveText("Director Vance");
    await expect(page.getByTestId("side-line")).toHaveCount(1);
    await expect(page.getByTestId("side-line")).toContainText("DIRECTOR VANCE (V.O.)");
    await rail.nth(0).click();

    // Write a brief and save it.
    await expect(page.getByTestId("save-brief-btn")).toBeDisabled();
    await page.getByTestId("brief-presents_as").fill("woman");
    await page.getByTestId("brief-age").fill("early 40s");
    await page.getByTestId("brief-hair").fill("cropped grey");
    await page.getByTestId("brief-voice").fill("low, warm, slightly hoarse");
    await page.getByTestId("save-brief-btn").click();
    await expect(page.getByTestId("brief-message")).toHaveText("Brief saved.");
    await expect(page.getByTestId("save-brief-btn")).toBeDisabled();
    await shot(page, "character-studio-brief-dark");

    // The brief is the studio's, not the page's: it survives a restart.
    await studio.restart();
    await page.reload();
    await page.getByTestId("nav-room-character-studio").click();
    await expect(page.getByTestId("brief-hair")).toHaveValue("cropped grey");

    // The Library lists characters and sends them here to be cast.
    await page.getByTestId("nav-room-library").click();
    await page.getByTestId("library-scope-project").click();
    await page.getByTestId("library-tab-elements").click();
    await page.getByTestId("element-card").filter({ hasText: "Director Vance" }).click();
    await page.getByTestId("open-character-studio-btn").click();
    await expect(page.getByTestId("character-studio-room")).toBeVisible();
    await expect(page.getByTestId("character-name")).toHaveText("Director Vance");

    await page.getByTestId("theme-toggle").click();
    await shot(page, "character-studio-brief-light");
  });
});
