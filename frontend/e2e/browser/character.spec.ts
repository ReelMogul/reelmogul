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

    // Write a brief and save it. What is typed and not yet saved is kept
    // through a look at another department and another character.
    await expect(page.getByTestId("save-brief-btn")).toBeDisabled();
    await page.getByTestId("brief-presents_as").fill("woman");
    await page.getByTestId("desk-tab-casting").click();
    await rail.nth(1).click();
    await expect(page.getByTestId("character-name")).toHaveText("Director Vance");
    await page.getByTestId("desk-tab-brief").click();
    await expect(page.getByTestId("brief-presents_as")).toHaveValue("");
    await rail.nth(0).click();
    await expect(page.getByTestId("character-name")).toHaveText("Captain Mara");
    await expect(page.getByTestId("brief-presents_as")).toHaveValue("woman");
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

test("Character Studio: a round of headshots, kept, called back and cast, then the identity set", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await withStudio(page, "character-casting", async (studio) => {
    await projectWithScript(page);
    await page.getByTestId("nav-room-character-studio").click();
    await page.getByTestId("desk-tab-casting").click();
    await expect(page.getByTestId("casting-empty")).toContainText("Nobody has read for Captain Mara");
    await expect(page.getByTestId("call-back-btn")).toBeDisabled();

    // A round is six headshots, landing on the sheet as each is shot.
    await page.getByTestId("shoot-round-btn").click();
    const round1 = page.locator('[data-testid="casting-round"][data-round="1"]');
    const frames1 = round1.getByTestId("sheet-frame");
    await expect(frames1).toHaveCount(6);
    await expect(round1.locator('[data-testid="sheet-frame"][data-state="ready"]')).toHaveCount(6, {
      timeout: 30_000,
    });
    await expect(frames1.nth(0)).toHaveAttribute("data-code", "1A");
    await expect(frames1.nth(5)).toHaveAttribute("data-code", "1F");

    // Judge them: keep one, pass on one.
    await frames1.nth(0).click();
    await page.getByTestId("keep-frame-btn").click();
    await expect(frames1.nth(0)).toHaveAttribute("data-state", "kept");
    await frames1.nth(1).click();
    await page.getByTestId("pass-frame-btn").click();
    await expect(frames1.nth(1)).toHaveAttribute("data-state", "rejected");

    // Call the keeper back with a direction: a second round of the same face.
    await page.getByTestId("round-note").fill("older, more tired around the eyes");
    await page.getByTestId("call-back-btn").click();
    const round2 = page.locator('[data-testid="casting-round"][data-round="2"]');
    await expect(round2).toContainText("older, more tired around the eyes");
    await expect(round2).toContainText("a call-back");
    await expect(round2.locator('[data-testid="sheet-frame"][data-state="ready"]')).toHaveCount(6, {
      timeout: 30_000,
    });
    await shot(page, "character-studio-casting-dark");

    // Cast one. The board has her face and now only asks for a voice.
    await round2.getByTestId("sheet-frame").nth(2).click();
    await page.getByTestId("cast-frame-btn").click();
    await expect(round2.getByTestId("sheet-frame").nth(2)).toHaveAttribute("data-state", "cast");
    await expect(page.getByTestId("character-status")).toHaveText("Needs a voice");
    const mara = page.getByTestId("cast-rail-item").filter({ hasText: "Captain Mara" });
    await expect(mara.locator("img")).toBeVisible();

    // The other views are made from the cast face and filed beside it.
    const set = page.getByTestId("identity-sheet").getByTestId("sheet-frame");
    await expect(set).toHaveCount(4);
    await expect(page.getByTestId("identity-sheet").locator("img")).toHaveCount(1);
    await page.getByTestId("shoot-views-btn").click();
    await expect(page.getByTestId("identity-sheet").locator("img")).toHaveCount(4, { timeout: 30_000 });
    await expect(page.getByTestId("identity-status")).toContainText("All four views are filed");
    await expect(page.getByTestId("shoot-views-btn")).toHaveCount(0);
    await shot(page, "character-studio-identity-dark");

    // All of it is the studio's: a restart keeps the marks and the face.
    await studio.restart();
    await page.reload();
    await page.getByTestId("nav-room-character-studio").click();
    await page.getByTestId("desk-tab-casting").click();
    await expect(page.locator('[data-testid="casting-round"][data-round="1"] [data-state="kept"]')).toHaveCount(1);
    await expect(page.locator('[data-testid="casting-round"][data-round="1"] [data-state="rejected"]')).toHaveCount(1);
    await expect(page.locator('[data-testid="casting-round"][data-round="2"] [data-state="cast"]')).toHaveCount(1);
    await expect(page.getByTestId("identity-sheet").locator("img")).toHaveCount(4);

    await page.getByTestId("theme-toggle").click();
    await shot(page, "character-studio-casting-light");
  });
});

test("Character Studio: voices heard and cast, the studio casts the rest, lock, and the cast notice shrinks", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await withStudio(page, "character-voice", async (studio) => {
    await projectWithScript(page);

    // Breaking the script down cast nobody: the demo's pictures are
    // placeholders, and the studio does not cast those unasked.
    await page.getByTestId("nav-room-storyboard").click();
    const notice = page.getByTestId("cast-notice");
    await expect(notice.getByTestId("cast-notice-item")).toHaveCount(2);
    await expect(notice).toContainText("Captain Mara, shots 2 and 5.");
    await expect(notice).toContainText("No face yet, so each shot will invent one.");
    await expect(notice).toContainText("No voice cast");
    await page.getByTestId("nav-room-directors-room").click();
    await expect(page.getByTestId("cast-notice").getByTestId("cast-notice-item")).toHaveCount(2);
    await page.getByTestId("cast-notice-open-btn").click();
    await expect(page.getByTestId("character-studio-room")).toBeVisible();

    // Hear a voice read Mara's own line, then another line, and cast it.
    await page.getByTestId("desk-tab-voice").click();
    const rows = page.getByTestId("voice-row");
    await expect(rows).toHaveCount(3);
    await expect(page.getByTestId("reading-line")).toContainText("Twelve seconds of signal lag.");
    await rows.nth(0).getByTestId("hear-voice-btn").click();
    await expect(page.getByTestId("audition-player")).toHaveAttribute("src", /\/m\/[0-9a-f]{64}\/[0-9a-f]{64}$/);
    await page.getByTestId("read-line-btn").click();
    await expect(page.getByTestId("reading-line")).toContainText("Too late.");
    await rows.nth(0).getByTestId("cast-voice-btn").click();
    await expect(rows.nth(0)).toHaveAttribute("data-cast", "true");
    await expect(rows.nth(0)).toContainText("Captain Mara's voice");
    await expect(page.getByTestId("character-status")).toHaveText("Needs a face");
    await shot(page, "character-studio-voice-dark");

    // The next character is told that voice is taken, and takes another.
    await page.getByTestId("cast-rail-item").filter({ hasText: "Director Vance" }).click();
    await expect(page.getByTestId("character-name")).toHaveText("Director Vance");
    await expect(rows.nth(0).getByTestId("voice-taken")).toHaveText(
      "Already the voice of Captain Mara",
    );
    await rows.nth(2).getByTestId("cast-voice-btn").click();
    await expect(rows.nth(2)).toHaveAttribute("data-cast", "true");

    // Asked to, the studio casts whoever still has no face. Director Vance
    // is only heard, so a voice is all he needs: he gets no face.
    await expect(page.getByTestId("character-status")).toHaveText("Cast");
    await page.getByTestId("cast-everyone-btn").click();
    await expect(page.getByTestId("cast-everyone-note")).toContainText("The studio picked 1 face.", {
      timeout: 30_000,
    });
    await expect(page.getByTestId("cast-everyone-btn")).toHaveCount(0);
    const mara = page.getByTestId("cast-rail-item").filter({ hasText: "Captain Mara" });
    await expect(mara.getByTestId("cast-rail-status")).toHaveText("Picked by the studio");

    // Until somebody looks, the Storyboard says who the studio picked.
    await page.getByTestId("nav-room-storyboard").click();
    await expect(page.getByTestId("cast-notice").getByTestId("cast-notice-item")).toHaveCount(1);
    await expect(page.getByTestId("cast-notice")).toContainText("Captain Mara");
    await expect(page.getByTestId("cast-notice")).toContainText("Nobody has reviewed the choice.");
    await page.getByTestId("nav-room-character-studio").click();

    // Say yes to the pick, then lock her.
    await mara.click();
    await page.getByTestId("desk-tab-lock").click();
    await expect(page.getByTestId("lock-row-face")).toContainText("Picked by the studio");
    await page.getByTestId("confirm-cast-btn").click();
    await expect(page.getByTestId("character-status")).toHaveText("Cast");
    await expect(page.getByTestId("lock-row-face")).toHaveAttribute("data-ok", "true");
    await page.getByTestId("lock-cast-btn").click();
    await expect(page.getByTestId("character-status")).toHaveText("Locked");
    await expect(page.getByTestId("lock-message")).toContainText("Captain Mara is locked.");
    await shot(page, "character-studio-lock-dark");

    // Everyone is cast and looked at: the notice is gone.
    await page.getByTestId("nav-room-storyboard").click();
    await expect(page.getByTestId("storyboard-room")).toBeVisible();
    await expect(page.getByTestId("cast-notice")).toHaveCount(0);

    await studio.restart();
    await page.reload();
    await page.getByTestId("nav-room-character-studio").click();
    await expect(page.getByTestId("character-status")).toHaveText("Locked");
    await page.getByTestId("desk-tab-voice").click();
    await expect(page.getByTestId("voice-row").nth(0)).toHaveAttribute("data-cast", "true");
    await page.getByTestId("theme-toggle").click();
    await shot(page, "character-studio-voice-light");
  });
});
