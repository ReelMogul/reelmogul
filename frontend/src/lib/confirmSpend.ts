// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { api } from "../api/client";
import type { Modality } from "../api/types";

/**
 * Preflights a generation request against the studio budget guard.
 *
 * Returns `true` when the job is authorized to proceed (free, under threshold,
 * or explicitly confirmed by the user), `false` if the user cancels, and throws
 * an Error if the estimated cost exceeds the remaining studio spend cap.
 */
export async function authorizeGenerationSpend(
  modality: Modality,
  itemCount = 1,
  durationSecs = 2.0,
): Promise<{ authorized: boolean; confirmPaid: boolean }> {
  const est = await api.estimateJobCost(modality, itemCount, durationSecs);
  if (!est.within_budget) {
    throw new Error(
      est.warning ??
        "Estimated generation cost exceeds your remaining studio budget cap.",
    );
  }
  if (!est.requires_confirmation) {
    return { authorized: true, confirmPaid: false };
  }
  const msg =
    est.warning ??
    `This generation is estimated at $${(est.estimated_cost_cents / 100).toFixed(2)}. Continue?`;
  const ok = typeof window === "undefined" ? true : window.confirm(msg);
  return { authorized: ok, confirmPaid: ok };
}
