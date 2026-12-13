// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { formatUsd } from "../lib/useActiveRenders";

interface RenderingIndicatorProps {
  count: number;
  costCents: number;
  onOpen: () => void;
}

/** The tally light: lit only while paid work is rolling, from any room. */
export function RenderingIndicator({ count, costCents, onOpen }: RenderingIndicatorProps) {
  if (count <= 0) return null;
  const noun = count === 1 ? "render" : "renders";
  const cost = costCents > 0 ? formatUsd(costCents) : null;
  const label = `${count} ${noun} rolling${cost ? `, about ${cost}` : ""}. Open the render queue.`;
  return (
    <div className="px-3 pt-3">
      <button
        type="button"
        data-testid="rendering-indicator"
        aria-label={label}
        title="Open the render queue"
        onClick={onOpen}
        className="rm-focus flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-xs font-medium"
        style={{
          background: "var(--rm-elevated)",
          border: "1px solid var(--rm-hairline-strong)",
          color: "var(--rm-text)",
        }}
      >
        <span aria-hidden="true" className="rm-tally" />
        <span className="min-w-0 flex-1 truncate">
          Rolling: {count} {noun}
          {cost && (
            <span style={{ color: "var(--rm-text-secondary)" }}>, about {cost}</span>
          )}
        </span>
      </button>
    </div>
  );
}
