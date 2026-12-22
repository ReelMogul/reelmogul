// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from "@playwright/test";
import path from "node:path";
import { ARTIFACTS_DIR, completeSetup, withStudio } from "./harness";

test("Director's Room: a shot whose last take was refused says so, and can be shot again", async ({
  page,
}) => {
  await withStudio(page, "take-problem", async () => {
    // The offline demo never refuses a take, so the list of failed takes is
    // answered here as a studio would answer it after a video model's
    // moderation refused shot 2 twice. Everything else is the real server,
    // and once a take is shot the real answer is used.
    let shot2: string | null = null;
    let reshot = false;
    await page.route("**/api/get_video_detail", async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as {
        ok?: { shots: Array<{ id: string; shot_number: number }> };
      };
      shot2 = body.ok?.shots.find((s) => s.shot_number === 2)?.id ?? shot2;
      await route.fulfill({ response });
    });
    await page.route("**/api/generate_shot_take", async (route) => {
      reshot = true;
      await route.fallback();
    });
    await page.route("**/api/list_take_problems", async (route) => {
      if (route.request().method() !== "POST" || reshot || !shot2) return route.fallback();
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        headers: { "access-control-allow-origin": "*" },
        body: JSON.stringify({
          ok: [
            {
              shot_id: shot2,
              job_id: "job_refused",
              refused: true,
              tried_still_alone: true,
              provider_name: "Venice",
              model_id: "seedance-2-0",
              said: "provider error: [safety] HTTP 422: Your input was blocked by content moderation.",
              holds_frame: true,
              at_ms: "1766400000000",
            },
          ],
        }),
      });
    });

    await page.goto("/");
    await completeSetup(page);
    await page.getByTestId("project-name-input").fill("Beacon Nine");
    await page.getByTestId("create-project-submit").click();
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("extracted-shot-item")).toHaveCount(5, { timeout: 15_000 });

    await page.getByTestId("nav-room-directors-room").click();
    await expect(page.getByTestId("director-shot-2")).toBeVisible();
    // The page asks for the shots and for their failed takes together; look
    // again now that the shots are known here.
    await page.reload();
    await page.getByTestId("nav-room-directors-room").click();

    // The shot says what happened, what the service said, what the film
    // shows instead and what may help. No other shot says anything.
    const problem = page.getByTestId("take-problem-2");
    await expect(problem).toHaveAttribute("data-refused", "yes");
    await expect(problem).toContainText("The last take was refused twice.");
    await expect(problem).toContainText(
      "The moderation at Venice (seedance-2-0) refused it with the cast's reference pictures, then again from the storyboard frame alone.",
    );
    await expect(problem).toContainText(
      'It said: "HTTP 422: Your input was blocked by content moderation."',
    );
    await expect(problem).toContainText("The film holds on the storyboard frame for this shot.");
    await expect(page.getByTestId("take-problem-1")).toHaveCount(0);
    await problem.scrollIntoViewIfNeeded();
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, "take-problem-dark.png") });

    // Shoot again from the notice: a take is made and the notice is gone.
    await page.getByTestId("take-problem-reshoot-2").click();
    await expect(page.getByTestId("video-take-card-2-1")).toBeVisible({ timeout: 20_000 });
    await expect(problem).toHaveCount(0);
  });
});
