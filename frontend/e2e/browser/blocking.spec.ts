// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test, type Page } from "@playwright/test";
import { completeSetup, withStudio } from "./harness";

const SET = "The radar console faces the long window. The hatch is behind it.";

/**
 * Saves the shot in the inspector and returns what was sent. Waits until the
 * room has read the film back (the button leaves "Saving..."), so a field
 * filled next is not overwritten by that reload.
 */
async function saveShot(page: Page): Promise<Record<string, unknown>> {
  const sent = page.waitForRequest(
    (req) => req.url().endsWith("/api/update_shot") && req.method() === "POST",
  );
  const save = page.getByTestId("save-shot-btn");
  await save.click();
  const body = (await sent).postDataJSON() as Record<string, unknown>;
  await expect(save).toHaveText("Save Shot Specs");
  await expect(save).toBeEnabled();
  return body;
}

test("Storyboard: a shot's blocking and its scene's set can be set by hand, and are kept", async ({
  page,
}) => {
  await withStudio(page, "blocking", async () => {
    await page.goto("/");
    await completeSetup(page);
    await page.getByTestId("project-name-input").fill("Beacon Nine");
    await page.getByTestId("create-project-submit").click();
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("extracted-shot-item")).toHaveCount(5, { timeout: 15_000 });

    // Shot 2 is Captain Mara's line in scene 1. The offline demo plans
    // nothing, so nobody is placed and the scene has no set yet.
    await page.getByTestId("nav-room-storyboard").click();
    await page.getByTestId("shot-card-2").click();
    const inspector = page.getByTestId("shot-inspector");
    await expect(inspector).toContainText("Shot #2 Inspector");
    const blocking = page.getByRole("group", { name: "Blocking" });
    await expect(blocking).toBeVisible();
    const set = page.getByLabel("The set, for every shot in Scene 1");
    const camera = page.getByLabel("Camera position");
    await expect(set).toHaveValue("");
    await expect(camera).toHaveValue("");
    await expect(page.getByTestId("blocking-person-0")).toHaveCount(0);

    // Saving a shot nobody blocked sends no blocking: it stays the plan's.
    expect(await saveShot(page)).not.toHaveProperty("blocking");
    await expect(page.getByTestId("storyboard-notice")).toContainText("Saved Shot #2 specifications.");

    // Where the camera is, where she is, and what she looks at.
    await camera.fill("Across the console, facing the long window");
    await page.getByRole("button", { name: /^Place Captain Mara in the shot$/i }).click();
    await expect(page.getByTestId("blocking-person-0")).toContainText(/Captain Mara/i);
    // Once placed she is not offered again.
    await expect(page.getByRole("button", { name: /^Place Captain Mara in the shot$/i })).toHaveCount(0);
    const where = page.getByLabel(/Captain Mara: where they are/i);
    const looksAt = page.getByLabel(/Captain Mara: looks at/i);
    const side = page.getByLabel(/Captain Mara: side of frame/i);
    const eyeline = page.getByLabel(/Captain Mara: eyeline/i);
    await expect(side).toHaveValue("");
    await expect(eyeline).toHaveValue("");
    await where.fill("seated at the radar console");
    await looksAt.fill("the radar screen in front of her");
    await side.selectOption({ label: "Left" });
    await eyeline.selectOption({ label: "Down" });
    await page.getByLabel("Foreground").fill("the edge of the console");
    await page.getByLabel("Background").fill("the long window");

    // The set is the scene's: a new one outdates the stills drawn in it,
    // and the room says so before it is saved.
    await expect(page.getByTestId("scene-set-changed-note")).toHaveCount(0);
    await set.fill(SET);
    await expect(page.getByTestId("scene-set-changed-note")).toContainText("Scene 1");

    expect((await saveShot(page)).blocking).toEqual({
      camera: "Across the console, facing the long window",
      subjects: [
        {
          name: expect.stringMatching(/^Captain Mara$/i),
          place: "seated at the radar console",
          side: "left",
          looks_at: "the radar screen in front of her",
          gaze: "down",
        },
      ],
      foreground: "the edge of the console",
      background: "the long window",
    });
    await expect(page.getByTestId("storyboard-notice")).toContainText(
      "Saved Shot #2 specifications and the set for Scene 1.",
    );
    await expect(page.getByTestId("scene-set-changed-note")).toHaveCount(0);

    // Kept across a reload.
    await page.reload();
    await page.getByTestId("nav-room-storyboard").click();
    await page.getByTestId("shot-card-2").click();
    await expect(inspector).toContainText("Shot #2 Inspector");
    await expect(set).toHaveValue(SET);
    await expect(camera).toHaveValue("Across the console, facing the long window");
    await expect(where).toHaveValue("seated at the radar console");
    await expect(looksAt).toHaveValue("the radar screen in front of her");
    await expect(side).toHaveValue("left");
    await expect(eyeline).toHaveValue("down");
    await expect(page.getByLabel("Foreground")).toHaveValue("the edge of the console");
    await expect(page.getByLabel("Background")).toHaveValue("the long window");

    // Saved again untouched, the blocking is not sent again.
    expect(await saveShot(page)).not.toHaveProperty("blocking");
    await expect(page.getByTestId("storyboard-notice")).toContainText("Saved Shot #2 specifications.");

    // The other shot of the scene is drawn in the same set and has its own
    // blocking; the next scene has its own set.
    await page.getByTestId("shot-card-1").click();
    await expect(inspector).toContainText("Shot #1 Inspector");
    await expect(set).toHaveValue(SET);
    await expect(camera).toHaveValue("");
    await expect(page.getByTestId("blocking-person-0")).toHaveCount(0);
    await page.getByTestId("shot-card-4").click();
    await expect(inspector).toContainText("Shot #4 Inspector");
    await expect(page.getByLabel("The set, for every shot in Scene 2")).toHaveValue("");

    // Taking her out of the blocking is kept too, and she can be placed again.
    await page.getByTestId("shot-card-2").click();
    await expect(inspector).toContainText("Shot #2 Inspector");
    await page.getByRole("button", { name: /^Remove Captain Mara from the blocking$/i }).click();
    await expect(page.getByTestId("blocking-person-0")).toHaveCount(0);
    expect((await saveShot(page)).blocking).toMatchObject({ subjects: [] });
    await expect(page.getByTestId("storyboard-notice")).toContainText("Saved Shot #2 specifications.");
    await page.reload();
    await page.getByTestId("nav-room-storyboard").click();
    await page.getByTestId("shot-card-2").click();
    await expect(camera).toHaveValue("Across the console, facing the long window");
    await expect(page.getByTestId("blocking-person-0")).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: /^Place Captain Mara in the shot$/i }),
    ).toBeVisible();
  });
});
