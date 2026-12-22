// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  Activity,
  Clapperboard,
  Drama,
  Film,
  FolderKanban,
  Home,
  LayoutGrid,
  Moon,
  Palette,
  PenTool,
  Sparkles,
  Sun,
  Tv,
} from "lucide-react";
import type { PingInfo, ProductionGuide, Project } from "../api/types";
import { ROOM_SECTIONS, ROOMS, type RoomId } from "../lib/rooms";
import { RenderingIndicator } from "./RenderingIndicator";

interface SidebarProps {
  activeRoom: RoomId;
  onSelectRoom: (room: RoomId) => void;
  projects: Project[];
  activeProjectId: string | null;
  onSelectProject: (id: string) => void;
  theme: "dark" | "light";
  onToggleTheme: () => void;
  onOpenConnect: () => void;
  ping: PingInfo | null;
  guide: ProductionGuide | null;
  activeRenderCount: number;
  activeRenderCostCents: number;
  onOpenRenderQueue: () => void;
}

const ROOM_ICONS: Record<RoomId, typeof Home> = {
  studio: Home,
  library: FolderKanban,
  "creative-direction": Palette,
  "writers-room": PenTool,
  "character-studio": Drama,
  storyboard: LayoutGrid,
  "directors-room": Clapperboard,
  "screening-room": Tv,
  "production-office": Activity,
};

export function Sidebar({
  activeRoom,
  onSelectRoom,
  projects,
  activeProjectId,
  onSelectProject,
  theme,
  onToggleTheme,
  onOpenConnect,
  ping,
  guide,
  activeRenderCount,
  activeRenderCostCents,
  onOpenRenderQueue,
}: SidebarProps) {
  const roomStatusDot = (roomId: RoomId): "complete" | "current" | null => {
    if (!guide) return null;
    const matching = guide.steps.filter((s) => s.room_id === roomId);
    if (matching.length === 0) return null;
    if (matching.some((s) => s.status === "current")) return "current";
    if (matching.every((s) => s.status === "complete")) return "complete";
    return null;
  };
  return (
    <aside
      aria-label="Studio navigation"
      style={{
        background: "var(--rm-sidebar)",
        borderRight: "1px solid var(--rm-hairline)",
      }}
      className="flex h-full w-64 shrink-0 flex-col backdrop-blur-xl select-none"
    >
      {/* Brand header */}
      <div
        className="flex items-center justify-between px-4 pt-5 pb-4"
        style={{ borderBottom: "1px solid var(--rm-hairline)" }}
      >
        <div className="flex items-center gap-2.5">
          <div
            className="flex h-8 w-8 items-center justify-center rounded-lg"
            style={{
              background: "var(--rm-accent-soft)",
              color: "var(--rm-accent)",
            }}
          >
            <Film className="h-4 w-4" strokeWidth={1.75} />
          </div>
          <div>
            <div className="text-sm font-semibold tracking-tight leading-tight">
              ReelMogul
            </div>
            <div
              className="text-[11px] leading-tight"
              style={{ color: "var(--rm-text-muted)" }}
            >
              Studio {ping ? `v${ping.version}` : ""}
            </div>
          </div>
        </div>
        <span
          data-testid="status-badge"
          title={ping ? `Storage: ${ping.data_dir}` : "Connecting"}
          className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium"
          style={{
            background:
              ping?.status === "ok"
                ? "rgba(16, 185, 129, 0.14)"
                : "rgba(239, 68, 68, 0.14)",
            color: ping?.status === "ok" ? "#34d399" : "#f87171",
          }}
        >
          <span
            className="h-1.5 w-1.5 rounded-full"
            style={{
              background: ping?.status === "ok" ? "#34d399" : "#f87171",
            }}
          />
          {ping?.status ?? "connecting"}
        </span>
      </div>

      <RenderingIndicator
        count={activeRenderCount}
        costCents={activeRenderCostCents}
        onOpen={onOpenRenderQueue}
      />

      {/* Active Project selector */}
      <div
        className="px-3 py-3"
        style={{ borderBottom: "1px solid var(--rm-hairline)" }}
      >
        <label
          htmlFor="active-project-select"
          className="mb-1.5 block px-1 text-[10px] font-semibold uppercase tracking-wider"
          style={{ color: "var(--rm-text-muted)" }}
        >
          Active Project
        </label>
        {projects.length === 0 ? (
          <div
            data-testid="sidebar-no-project"
            className="rounded-lg px-2.5 py-2 text-xs"
            style={{
              background: "var(--rm-hover)",
              color: "var(--rm-text-secondary)",
            }}
          >
            No project yet
          </div>
        ) : (
          <select
            id="active-project-select"
            data-testid="active-project-select"
            value={activeProjectId ?? ""}
            onChange={(e) => onSelectProject(e.target.value)}
            className="w-full rounded-lg px-2.5 py-1.5 text-xs font-medium outline-none"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          >
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        )}
      </div>

      {/* 8-Room macOS Navigation */}
      <nav className="flex-1 space-y-4 overflow-y-auto px-3 py-4">
        {ROOM_SECTIONS.map((section) => {
          const items = ROOMS.filter((r) => r.section === section);
          return (
            <div key={section}>
              <div
                className="mb-1 px-2 text-[10px] font-semibold uppercase tracking-wider"
                style={{ color: "var(--rm-text-muted)" }}
              >
                {section}
              </div>
              <ul className="space-y-0.5">
                {items.map((room) => {
                  const Icon = ROOM_ICONS[room.id];
                  const active = activeRoom === room.id;
                  return (
                    <li key={room.id}>
                      <button
                        type="button"
                        data-testid={`nav-room-${room.id}`}
                        aria-current={active ? "page" : undefined}
                        onClick={() => onSelectRoom(room.id)}
                        className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[13px] font-medium"
                        style={{
                          background: active
                            ? "var(--rm-accent-soft)"
                            : "transparent",
                          color: active
                            ? "var(--rm-accent)"
                            : "var(--rm-text-secondary)",
                        }}
                      >
                        <Icon className="h-4 w-4 shrink-0" strokeWidth={1.75} />
                        <span className="flex-1 truncate">{room.label}</span>
                        {(() => {
                          const dot = roomStatusDot(room.id);
                          if (!dot) return null;
                          return (
                            <span
                              title={
                                dot === "complete"
                                  ? "Stage complete"
                                  : "Recommended next step"
                              }
                              className="h-2 w-2 shrink-0 rounded-full"
                              style={{
                                background:
                                  dot === "complete"
                                    ? "var(--rm-success)"
                                    : "var(--rm-accent)",
                              }}
                            />
                          );
                        })()}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </div>
          );
        })}
      </nav>

      {/* Bottom utility bar */}
      <div
        className="space-y-2 px-3 py-3"
        style={{ borderTop: "1px solid var(--rm-hairline)" }}
      >
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            data-testid="theme-toggle"
            onClick={onToggleTheme}
            className="flex flex-1 items-center justify-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline)",
              color: "var(--rm-text-secondary)",
            }}
          >
            {theme === "dark" ? (
              <>
                <Sun className="h-3.5 w-3.5" /> Light
              </>
            ) : (
              <>
                <Moon className="h-3.5 w-3.5" /> Dark
              </>
            )}
          </button>
          <button
            type="button"
            data-testid="open-connect-btn"
            onClick={onOpenConnect}
            className="flex items-center justify-center gap-1 rounded-lg px-2.5 py-1.5 text-xs font-medium"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline)",
              color: "var(--rm-text-secondary)",
            }}
            title="Connect AI services"
          >
            <Sparkles className="h-3.5 w-3.5" />
            Services
          </button>
        </div>
        {ping && (
          <div
            className="flex items-center justify-between px-1 text-[11px] tabular-nums"
            style={{ color: "var(--rm-text-muted)" }}
          >
            <span>
              Projects: <strong data-testid="project-count">{ping.project_count}</strong>
            </span>
            <span>
              Assets: <strong data-testid="asset-count">{ping.asset_count}</strong>
            </span>
          </div>
        )}
      </div>
    </aside>
  );
}
