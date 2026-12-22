// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type { CandidateState } from "../../api/types";
import { blobMediaUrl } from "../../lib/mediaUrl";
import { MarkerRing } from "./MarkerRing";

export interface SheetFrame {
  id: string;
  /** Frame code under the picture: "2C", or a view's name. */
  code: string;
  /** What a screen reader hears for the frame. */
  label: string;
  sha: string | null;
  state: CandidateState;
  /** Tall pictures (full length) are fitted, not cropped. */
  fit?: "cover" | "contain";
  /** What a screen reader hears after the label, in place of the state. */
  said?: string;
  /** Selecting this frame does nothing, so it is not offered as a control. */
  inert?: boolean;
}

interface ContactSheetProps {
  frames: SheetFrame[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  /** Frames marked in this visit: their ring is drawn, not just shown. */
  justMarked?: ReadonlySet<string>;
  /** Frames across at full width: a round of six, or the four views. */
  across?: 4 | 6;
  testId?: string;
}

const STATE_WORD: Record<CandidateState, string> = {
  pending: "being shot",
  ready: "not judged",
  kept: "kept",
  rejected: "passed on",
  cast: "cast",
  failed: "did not come out",
};

/**
 * Headshots side by side on the grey they were shot against, with no gaps
 * or borders: a round reads as a line-up along one backdrop. Kept frames
 * carry a china-marker ring, the cast one is circled twice, and frames
 * passed on fall back with a slash through them.
 */
export function ContactSheet({
  frames,
  selectedId,
  onSelect,
  justMarked,
  across = 6,
  testId,
}: ContactSheetProps) {
  return (
    <ul
      data-testid={testId ?? "contact-sheet"}
      className={`rm-seamless grid ${across === 4 ? "grid-cols-4" : "grid-cols-3 sm:grid-cols-6"}`}
    >
      {frames.map((f) => {
        const selected = f.id === selectedId;
        const marked = f.state === "kept" || f.state === "cast";
        return (
          <li key={f.id} className="min-w-0">
            <button
              type="button"
              data-testid="sheet-frame"
              data-state={f.state}
              data-code={f.code}
              aria-pressed={selected}
              aria-label={`${f.label}, ${f.said ?? STATE_WORD[f.state]}`}
              disabled={f.inert}
              onClick={() => onSelect(f.id)}
              className="rm-frame group relative block w-full"
            >
              <span className="relative block aspect-[3/4] w-full overflow-hidden">
                {f.sha ? (
                  <img
                    src={blobMediaUrl(f.sha)}
                    alt=""
                    className="h-full w-full"
                    style={{
                      objectFit: f.fit ?? "cover",
                      opacity: f.state === "rejected" ? 0.32 : 1,
                      filter: f.state === "rejected" ? "grayscale(1)" : undefined,
                    }}
                  />
                ) : (
                  <span className="absolute inset-0 flex items-end justify-center pb-3 text-[11px]">
                    {f.state === "pending" ? "Shooting" : f.state === "failed" ? "Did not come out" : ""}
                  </span>
                )}
                {f.state === "pending" && (
                  <span className="absolute inset-x-0 bottom-0 h-0.5 overflow-hidden" aria-hidden="true">
                    <span className="rm-indeterminate block h-full w-2/5" style={{ background: "var(--rm-seamless-ink)" }} />
                  </span>
                )}
                {f.state === "rejected" && (
                  <svg
                    viewBox="0 0 100 133"
                    preserveAspectRatio="none"
                    aria-hidden="true"
                    className="pointer-events-none absolute inset-0 h-full w-full"
                  >
                    <path
                      d="M 14 118 C 38 84, 62 50, 88 14"
                      fill="none"
                      stroke="var(--rm-seamless-ink)"
                      strokeOpacity={0.7}
                      strokeWidth={2}
                      strokeLinecap="round"
                      vectorEffect="non-scaling-stroke"
                    />
                  </svg>
                )}
                {marked && <MarkerRing twice={f.state === "cast"} draw={justMarked?.has(f.id)} />}
                {selected && <span className="rm-frame-loupe" aria-hidden="true" />}
              </span>
              <span
                className="block truncate px-1 py-1.5 text-center text-[11px]"
                style={{ fontFamily: "var(--rm-script)" }}
              >
                {f.code}
                {f.state === "cast" ? " cast" : ""}
              </span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}
