// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type { CastMember } from "../../api/types";

export type CastTone = "todo" | "provisional" | "done";

/** Where a character's casting stands, in a few plain words. */
export function castStatus(m: CastMember): { text: string; tone: CastTone } {
  if (m.missing.length > 0) {
    return { text: `Needs ${m.missing.join(" and ")}`, tone: "todo" };
  }
  if (m.cast_state === "provisional") {
    return { text: "Picked by the studio", tone: "provisional" };
  }
  if (m.lifecycle === "locked") return { text: "Locked", tone: "done" };
  return { text: "Cast", tone: "done" };
}

export function toneColor(tone: CastTone): string {
  if (tone === "done") return "var(--rm-success)";
  if (tone === "provisional") return "var(--rm-accent)";
  return "var(--rm-text-secondary)";
}

/** "3 shots", "1 line". */
export function count(n: number, one: string): string {
  return `${n} ${one}${n === 1 ? "" : "s"}`;
}
