// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { SETUP_NEED_EVENT, api } from "../../api/client";
import type { ProviderOverview, StudioNeed } from "../../api/types";
import { NEEDS, failureDirection, failureKindOf, plainMessage } from "../../lib/setup";
import { CrewPanel } from "./CrewPanel";

/** Which need a "no connected service can do X" message is about. */
function needFromMessage(message: string): StudioNeed | null {
  const m = message.toLowerCase();
  if (m.includes("sound effect")) return "sound";
  for (const { need, label } of NEEDS) {
    if (m.includes(label.toLowerCase())) return need;
  }
  return null;
}

interface ConnectDrawerProps {
  /** Opened explicitly (e.g. from the sidebar) rather than by an error. */
  openSignal: number;
  onChanged: () => void;
}

/**
 * Inline setup: slides in over the current room when work is blocked on a
 * missing or failing service, so the user can fix it without losing place.
 */
export function ConnectDrawer({ openSignal, onChanged }: ConnectDrawerProps) {
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState<string | null>(null);
  const [need, setNeed] = useState<StudioNeed | null>(null);
  const [overview, setOverview] = useState<ProviderOverview | null>(null);
  const closeRef = useRef<HTMLButtonElement>(null);

  const load = useCallback(async () => {
    try {
      setOverview(await api.getProviderOverview());
    } catch {
      /* keep the last overview */
    }
  }, []);

  useEffect(() => {
    const onNeed = (e: Event) => {
      const msg = String((e as CustomEvent<string>).detail ?? "");
      const kind = failureKindOf(msg);
      const n = needFromMessage(msg);
      setNeed(n);
      setReason(
        kind === "not_connected" && n
          ? `${NEEDS.find((x) => x.need === n)?.label} isn't covered by a connected service yet.`
          : (failureDirection(kind) ?? plainMessage(msg)),
      );
      setOpen(true);
      void load();
    };
    window.addEventListener(SETUP_NEED_EVENT, onNeed);
    return () => window.removeEventListener(SETUP_NEED_EVENT, onNeed);
  }, [load]);

  useEffect(() => {
    if (openSignal > 0) {
      setReason(null);
      setNeed(null);
      setOpen(true);
      void load();
    }
  }, [openSignal, load]);

  useEffect(() => {
    if (!open) return;
    closeRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open]);

  if (!open) return null;
  return (
    <div className="fixed inset-0 z-40 flex justify-end" data-testid="connect-drawer">
      <button
        type="button"
        aria-label="Close"
        className="absolute inset-0 bg-black/50"
        onClick={() => setOpen(false)}
      />
      <aside
        role="dialog"
        aria-modal="true"
        aria-labelledby="connect-drawer-title"
        className="relative h-full w-full max-w-md overflow-y-auto p-6"
        style={{ background: "var(--rm-surface)", borderLeft: "1px solid var(--rm-hairline)" }}
      >
        <div className="mb-4 flex items-start justify-between gap-4">
          <div>
            <h2 id="connect-drawer-title" className="text-lg font-semibold tracking-tight">
              Connect a service
            </h2>
            {reason && (
              <p data-testid="connect-drawer-reason" className="mt-1 text-sm" style={{ color: "var(--rm-text-secondary)" }}>
                {reason}
              </p>
            )}
          </div>
          <button
            ref={closeRef}
            type="button"
            onClick={() => setOpen(false)}
            aria-label="Close"
            className="rm-focus rounded-md p-1"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
        {overview ? (
          <CrewPanel
            overview={overview}
            focusNeed={need}
            onChanged={async () => {
              await load();
              onChanged();
            }}
          />
        ) : (
          <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
            Loading services…
          </p>
        )}
      </aside>
    </div>
  );
}
