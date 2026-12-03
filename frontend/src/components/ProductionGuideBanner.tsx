// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  ArrowRight,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Circle,
  Compass,
} from "lucide-react";
import { useState } from "react";
import type { ProductionGuide } from "../api/types";
import type { RoomId } from "../lib/rooms";

interface ProductionGuideBannerProps {
  guide: ProductionGuide;
  activeRoom: RoomId;
  onNavigate: (room: RoomId) => void;
}

export function ProductionGuideBanner({
  guide,
  activeRoom,
  onNavigate,
}: ProductionGuideBannerProps) {
  const [collapsed, setCollapsed] = useState(false);

  return (
    <section
      data-testid="production-guide-banner"
      className="rm-card mb-6 rounded-2xl px-5 py-3.5"
    >
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-3">
          <div
            className="flex h-8 w-8 shrink-0 items-center justify-center rounded-xl"
            style={{
              background: "var(--rm-accent-soft)",
              color: "var(--rm-accent)",
            }}
          >
            <Compass className="h-4 w-4" />
          </div>
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <span
                className="text-[10px] font-semibold uppercase tracking-wider"
                style={{ color: "var(--rm-accent)" }}
              >
                Next Step · {guide.completed_count}/{guide.total_count} Complete
              </span>
              <span
                data-testid="guide-next-title"
                className="truncate text-sm font-semibold"
              >
                {guide.next_step_title}
              </span>
            </div>
            {!collapsed && (
              <p
                className="mt-0.5 text-xs"
                style={{ color: "var(--rm-text-secondary)" }}
              >
                {guide.next_step_detail}
              </p>
            )}
          </div>
        </div>

        <div className="flex items-center gap-2">
          {guide.next_step_room !== activeRoom && (
            <button
              type="button"
              data-testid="guide-next-cta"
              onClick={() => onNavigate(guide.next_step_room as RoomId)}
              className="flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold"
              style={{
                background: "var(--rm-accent)",
                color: "var(--rm-accent-ink)",
              }}
            >
              {guide.next_step_cta}
              <ArrowRight className="h-3.5 w-3.5" />
            </button>
          )}
          <button
            type="button"
            onClick={() => setCollapsed((c) => !c)}
            aria-label={collapsed ? "Expand production guide" : "Collapse production guide"}
            className="rounded-lg p-1.5"
            style={{
              background: "var(--rm-elevated)",
              color: "var(--rm-text-secondary)",
            }}
          >
            {collapsed ? (
              <ChevronDown className="h-3.5 w-3.5" />
            ) : (
              <ChevronUp className="h-3.5 w-3.5" />
            )}
          </button>
        </div>
      </div>

      {!collapsed && (
        <div
          className="mt-3 flex flex-wrap gap-1.5 pt-3"
          style={{ borderTop: "1px solid var(--rm-hairline)" }}
        >
          {guide.steps.map((step) => {
            const isDone = step.status === "complete";
            const isCurrent = step.status === "current";
            return (
              <button
                key={step.id}
                type="button"
                data-testid={`guide-step-${step.id}`}
                onClick={() => onNavigate(step.room_id as RoomId)}
                title={step.summary}
                className="flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11px] font-medium"
                style={{
                  background: isCurrent
                    ? "var(--rm-accent-soft)"
                    : "var(--rm-elevated)",
                  border: isCurrent
                    ? "1px solid var(--rm-accent)"
                    : "1px solid var(--rm-hairline)",
                  color: isDone
                    ? "var(--rm-success)"
                    : isCurrent
                      ? "var(--rm-accent)"
                      : "var(--rm-text-muted)",
                }}
              >
                {isDone ? (
                  <CheckCircle2 className="h-3 w-3" />
                ) : (
                  <Circle className="h-3 w-3" />
                )}
                {step.label}
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
}
