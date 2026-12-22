// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { SETUP_NEED_EVENT, api } from "../../api/client";
import type { ProviderOverview, StudioNeed } from "../../api/types";
import { useFocusTrap } from "../../lib/focusTrap";
import { NEEDS, failureDirection, failureKindOf, plainMessage } from "../../lib/setup";
import { CrewPanel } from "./CrewPanel";

/** Engine wording for each need in "No connected service can do <words> yet". */
const NEED_WORDS: Record<string, StudioNeed> = {
  writing: "writing",
  images: "images",
  video: "video",
  voices: "voices",
  music: "music",
  "sound effects": "sound",
  judging: "judging",
};

/** Which need an explicit `[not_connected]` engine message is about. */
function needFromMessage(message: string): StudioNeed | null {
  if (!message.includes("[not_connected]")) return null;
  const m = /No connected service can do (.+?) yet/.exec(message);
  return m ? (NEED_WORDS[m[1].trim().toLowerCase()] ?? null) : null;
}

interface ConnectDrawerProps {
  /** Opened explicitly (e.g. from the sidebar) rather than by an error. */
  openSignal: number;
  /** First-run setup is up: stay closed and ignore setup-need events. */
  suppressed?: boolean;
  onChanged: () => void;
}

/**
 * Inline setup: slides in over the current room when work is blocked on a
 * missing or failing service, so the user can fix it without losing place.
 */
export function ConnectDrawer({ openSignal, suppressed = false, onChanged }: ConnectDrawerProps) {
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState<string | null>(null);
  const [need, setNeed] = useState<StudioNeed | null>(null);
  const [overview, setOverview] = useState<ProviderOverview | null>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLElement>(null);
  const visible = open && !suppressed;
  useFocusTrap(panelRef, visible, closeRef);

  const load = useCallback(async () => {
    try {
      setOverview(await api.getProviderOverview());
    } catch {
      /* keep the last overview */
    }
  }, []);

  useEffect(() => {
    if (suppressed) setOpen(false);
  }, [suppressed]);

  useEffect(() => {
    if (suppressed) return;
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
  }, [load, suppressed]);

  const lastSignal = useRef(openSignal);
  useEffect(() => {
    if (openSignal === lastSignal.current) return;
    lastSignal.current = openSignal;
    if (openSignal > 0 && !suppressed) {
      setReason(null);
      setNeed(null);
      setOpen(true);
      void load();
    }
  }, [openSignal, suppressed, load]);

  useEffect(() => {
    if (!visible) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [visible]);

  if (!visible) return null;
  return (
    <div className="fixed inset-0 z-40 flex justify-end" data-testid="connect-drawer">
      <button
        type="button"
        tabIndex={-1}
        aria-hidden="true"
        className="absolute inset-0 bg-black/50"
        onClick={() => setOpen(false)}
      />
      <aside
        ref={panelRef}
        tabIndex={-1}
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
            aria-label="Close connect a service"
            data-testid="connect-drawer-close"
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
