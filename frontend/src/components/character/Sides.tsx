// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type { ReactNode } from "react";
import type { SideLine } from "../../api/types";

interface SidesProps {
  name: string;
  sides: SideLine[];
  /** A control shown beside each line (the Voice desk's "Read this line"). */
  lineAction?: (side: SideLine, index: number) => ReactNode;
}

/**
 * The character's sides: only their own lines, typed as the script types
 * them, on the same paper as the call sheet.
 */
export function Sides({ name, sides, lineAction }: SidesProps) {
  return (
    <section
      data-testid="character-sides"
      aria-label={`${name}'s lines`}
      className="rm-sheet rounded-sm px-9 py-7 text-[13px] leading-relaxed"
    >
      <h3 className="text-sm font-bold">Sides: {name}</h3>
      <p className="mt-0.5 text-xs" style={{ color: "var(--rm-ink-soft)" }}>
        {sides.length === 0
          ? "No lines in the script. Seen, not heard."
          : `${sides.length} ${sides.length === 1 ? "line" : "lines"}, in script order.`}
      </p>
      <ol className="mt-4">
        {sides.map((s, i) => (
          <li
            key={`${s.video_id}-${s.shot_number}-${i}`}
            data-testid="side-line"
            className="rm-sheet-row py-3 last:border-b-0"
          >
            <div className="flex items-baseline justify-between gap-3 text-xs" style={{ color: "var(--rm-ink-faint)" }}>
              <span className="truncate">{s.scene_heading}</span>
              <span className="shrink-0">shot {s.shot_number}</span>
            </div>
            <div className="mt-2 text-center">
              {name.toUpperCase()}
              {s.off_screen ? " (V.O.)" : ""}
            </div>
            {s.delivery && (
              <div className="text-center" style={{ color: "var(--rm-ink-soft)" }}>
                ({s.delivery})
              </div>
            )}
            <p className="mx-auto max-w-[30ch] text-left">{s.line}</p>
            {lineAction && <div className="mt-2 flex justify-center">{lineAction(s, i)}</div>}
          </li>
        ))}
      </ol>
    </section>
  );
}
