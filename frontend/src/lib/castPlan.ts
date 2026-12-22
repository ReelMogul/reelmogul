// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type { AutoCastPlan } from "../api/types";

/** A cost in cents as dollars: `$0.42`. */
export function dollars(cents: number): string {
  return `$${(cents / 100).toFixed(2)}`;
}

/** "Mara", "Mara and Jonas", "Mara, Jonas and Ines", "5 characters". */
export function castNames(plan: AutoCastPlan): string {
  const n = plan.characters;
  if (n.length > 3) return `${n.length} characters`;
  if (n.length <= 1) return n[0] ?? "";
  return `${n.slice(0, -1).join(", ")} and ${n[n.length - 1]}`;
}

/** What the yes button does, with its price: the click is the yes. */
export function castYesLabel(plan: AutoCastPlan): string {
  const who = plan.characters.length === 1 ? plan.characters[0] : "them";
  return `Cast ${who} for about ${dollars(plan.estimated_cents)}`;
}
