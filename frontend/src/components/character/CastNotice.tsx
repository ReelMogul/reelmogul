// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useEffect, useState } from "react";
import { api } from "../../api/client";
import type { CastWarning } from "../../api/types";

interface CastNoticeProps {
  videoId: string | null;
  /** Changes whenever the film is reloaded, so the notice is asked for again. */
  refreshKey?: unknown;
  onOpenStudio: () => void;
}

function shots(numbers: number[]): string {
  if (numbers.length === 0) return "";
  if (numbers.length === 1) return `shot ${numbers[0]}`;
  return `shots ${numbers.slice(0, -1).join(", ")} and ${numbers[numbers.length - 1]}`;
}

/**
 * Shown before paid stills and takes: the characters this film would shoot
 * without a face, a voice, or anyone having looked at the studio's pick.
 * It warns and never blocks.
 */
export function CastNotice({ videoId, refreshKey, onOpenStudio }: CastNoticeProps) {
  const [warnings, setWarnings] = useState<CastWarning[]>([]);

  useEffect(() => {
    if (!videoId) {
      setWarnings([]);
      return;
    }
    let live = true;
    api
      .getCastWarnings(videoId)
      .then((w) => live && setWarnings(w))
      .catch(() => live && setWarnings([]));
    return () => {
      live = false;
    };
  }, [videoId, refreshKey]);

  if (warnings.length === 0) return null;
  return (
    <aside
      data-testid="cast-notice"
      aria-label="Cast not ready"
      className="rm-card flex flex-wrap items-start gap-x-6 gap-y-3 rounded-2xl px-5 py-4"
    >
      <div className="min-w-0 flex-1">
        <h2 className="text-sm font-semibold">Check the cast before you shoot</h2>
        <ul className="mt-1.5 space-y-1 text-sm" style={{ color: "var(--rm-text-secondary)" }}>
          {warnings.map((w) => (
            <li key={w.element_id} data-testid="cast-notice-item">
              <span className="font-medium" style={{ color: "var(--rm-text)" }}>
                {w.name}
              </span>
              {w.shot_numbers.length > 0 ? `, ${shots(w.shot_numbers)}. ` : ". "}
              {w.problems.join(" ")}
            </li>
          ))}
        </ul>
      </div>
      <button
        type="button"
        data-testid="cast-notice-open-btn"
        onClick={onOpenStudio}
        className="rm-focus shrink-0 rounded-xl px-3.5 py-2 text-xs font-medium"
        style={{
          background: "var(--rm-elevated)",
          border: "1px solid var(--rm-hairline-strong)",
          color: "var(--rm-text)",
        }}
      >
        Open Character Studio
      </button>
    </aside>
  );
}
