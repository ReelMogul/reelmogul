// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { expect, test, type Page, type Route } from "@playwright/test";
import path from "node:path";
import { ARTIFACTS_DIR, completeSetup, withStudio } from "./harness";

/**
 * The offline demo is free, so the studio in these tests never has a paid
 * plan of its own. The two casting calls are answered here as a studio with
 * paid services would answer them; everything else is the real server.
 */
const PAID_PLAN = {
  characters: ["Captain Mara", "Jonas"],
  briefs: 1,
  faces: 2,
  voices: 2,
  views: 2,
  estimated_cents: 42,
};

async function answer(page: Page, cmd: string, body: (route: Route) => unknown) {
  await page.route(`**/api/${cmd}`, async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      headers: { "access-control-allow-origin": "*" },
      body: JSON.stringify({ ok: body(route) }),
    });
  });
}

test("Provisional casting that costs money asks first, with the price", async ({ page }) => {
  await withStudio(page, "cast-ask", async () => {
    const castCalls: Array<Record<string, unknown>> = [];
    await answer(page, "auto_cast_plan", () => PAID_PLAN);
    await answer(page, "auto_cast", (route) => {
      castCalls.push(route.request().postDataJSON() as Record<string, unknown>);
      return {
        briefs: [],
        faces: ["Captain Mara", "Jonas"],
        voices: ["Captain Mara", "Jonas"],
        views: [],
        cents: 37,
        notes: [],
      };
    });

    await page.goto("/");
    await completeSetup(page);
    await page.getByTestId("project-name-input").fill("Beacon Nine");
    await page.getByTestId("create-project-submit").click();
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();
    await expect(page.getByTestId("breakdown-summary")).toContainText("Captain Mara");

    // The studio says who, what and how much, and has spent nothing.
    const ask = page.getByTestId("cast-ask");
    await expect(ask).toContainText("Captain Mara and Jonas have no face or voice yet.");
    await expect(ask).toContainText("about $0.42");
    await expect(page.getByTestId("cast-ask-yes")).toHaveText("Cast them for about $0.42");
    expect(castCalls).toHaveLength(0);
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, "cast-ask-dark.png") });

    // No is no: the question goes away and nothing is cast.
    await page.getByTestId("cast-ask-no").click();
    await expect(ask).toHaveCount(0);
    expect(castCalls).toHaveLength(0);

    // Breaking the script down again asks again. Yes approves the amount
    // shown and no more.
    await page.getByTestId("analyze-script-btn").click();
    await expect(ask).toBeVisible();
    await page.getByTestId("cast-ask-yes").click();
    await expect(ask).toHaveCount(0);
    await expect(page.getByTestId("writers-notice")).toContainText(
      "The studio picked a provisional cast for 2 character(s).",
    );
    expect(castCalls).toHaveLength(1);
    expect(castCalls[0].approvedCents).toBe(42);
  });
});

test("Provisional casting that costs nothing is not asked about", async ({ page }) => {
  await withStudio(page, "cast-free", async () => {
    const castCalls: Array<Record<string, unknown>> = [];
    await answer(page, "auto_cast_plan", () => ({ ...PAID_PLAN, estimated_cents: 0 }));
    await answer(page, "auto_cast", (route) => {
      castCalls.push(route.request().postDataJSON() as Record<string, unknown>);
      return { briefs: [], faces: ["Jonas"], voices: [], views: [], cents: 0, notes: [] };
    });

    await page.goto("/");
    await completeSetup(page);
    await page.getByTestId("project-name-input").fill("Beacon Nine");
    await page.getByTestId("create-project-submit").click();
    await page.getByTestId("nav-room-writers-room").click();
    await page.getByTestId("load-sample-script-btn").click();
    await page.getByTestId("analyze-script-btn").click();

    await expect(page.getByTestId("writers-notice")).toContainText(
      "The studio picked a provisional cast for 1 character(s).",
    );
    await expect(page.getByTestId("cast-ask")).toHaveCount(0);
    expect(castCalls).toHaveLength(1);
    expect(castCalls[0].approvedCents).toBe(0);
  });
});
