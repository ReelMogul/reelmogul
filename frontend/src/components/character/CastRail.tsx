// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type { CastMember } from "../../api/types";
import { blobMediaUrl } from "../../lib/mediaUrl";
import { castStatus, count, toneColor } from "./castStatus";

interface CastRailProps {
  cast: CastMember[];
  selectedId: string | null;
  onSelect: (elementId: string) => void;
}

/**
 * The cast board: everyone in the project, most seen first, each with the
 * headshot pinned up (or the empty backdrop) and what casting still lacks.
 */
export function CastRail({ cast, selectedId, onSelect }: CastRailProps) {
  return (
    <nav aria-label="Cast" data-testid="cast-rail">
      <ul className="flex gap-2 overflow-x-auto pb-1 lg:block lg:space-y-1 lg:overflow-visible lg:pb-0">
        {cast.map((m) => {
          const status = castStatus(m);
          const active = m.element_id === selectedId;
          return (
            <li key={m.element_id} className="shrink-0 lg:shrink">
              <button
                type="button"
                data-testid="cast-rail-item"
                data-character={m.name}
                aria-current={active ? "true" : undefined}
                onClick={() => onSelect(m.element_id)}
                className="rm-focus flex w-56 items-center gap-3 rounded-xl p-2 text-left lg:w-full"
                style={{
                  background: active ? "var(--rm-accent-soft)" : "transparent",
                  border: `1px solid ${active ? "transparent" : "var(--rm-hairline)"}`,
                }}
              >
                <span
                  className="rm-seamless block h-14 w-[42px] shrink-0 overflow-hidden rounded-[3px]"
                  aria-hidden="true"
                >
                  {m.cover_blob_sha256 && (
                    <img
                      src={blobMediaUrl(m.cover_blob_sha256)}
                      alt=""
                      className="h-full w-full object-cover"
                    />
                  )}
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-semibold">{m.name}</span>
                  <span
                    data-testid="cast-rail-status"
                    className="block truncate text-xs"
                    style={{ color: toneColor(status.tone) }}
                  >
                    {status.text}
                  </span>
                  <span className="block truncate text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
                    {count(m.shot_count, "shot")}, {count(m.line_count, "line")}
                  </span>
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </nav>
  );
}
