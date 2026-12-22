// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useState } from "react";
import { api } from "../../api/client";
import type { CharacterCasting } from "../../api/types";

interface LockDeskProps {
  casting: CharacterCasting;
  onChanged: () => Promise<void>;
}

/**
 * The last desk: what is on file for the character, a yes to what the
 * studio picked, and the lock that keeps a finished character from drifting.
 */
export function LockDesk({ casting, onChanged }: LockDeskProps) {
  const { member, sheet, element } = casting;
  const name = element.name;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const locked = member.lifecycle === "locked";
  const provisional = member.cast_state === "provisional";
  const written = Object.values(sheet.traits).filter((v) => typeof v === "string" && v.trim()).length;

  const run = async (work: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await work();
      await onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const rows: { label: string; value: string; ok: boolean }[] = [
    {
      label: "Brief",
      value: written > 0 ? `${written} of 8 traits written` : "Not written. Headshots go by the name alone.",
      ok: written > 0,
    },
    {
      label: "Face",
      value: !member.has_face
        ? "Not cast. Each shot will invent one."
        : provisional
          ? "Picked by the studio. Nobody has reviewed it."
          : "Cast",
      ok: member.has_face && !provisional,
    },
    {
      label: "Views",
      value: `${member.views.length} of 4 on file`,
      ok: member.views.length >= 4,
    },
    {
      label: "Voice",
      value: member.has_voice
        ? "Cast"
        : member.line_count === 0
          ? "None, and no lines to speak"
          : "Not cast. Lines fall to the speech service's default voice.",
      ok: member.has_voice || member.line_count === 0,
    },
  ];

  return (
    <div className="max-w-xl space-y-4">
      <dl data-testid="lock-checklist" className="rm-card divide-y rounded-2xl" style={{ borderColor: "var(--rm-hairline)" }}>
        {rows.map((r) => (
          <div
            key={r.label}
            data-testid={`lock-row-${r.label.toLowerCase()}`}
            data-ok={r.ok ? "true" : "false"}
            className="flex items-baseline gap-4 px-4 py-2.5 text-sm"
            style={{ borderColor: "var(--rm-hairline)" }}
          >
            <dt className="w-16 shrink-0 font-medium">{r.label}</dt>
            <dd style={{ color: r.ok ? "var(--rm-text)" : "var(--rm-text-secondary)" }}>{r.value}</dd>
          </div>
        ))}
      </dl>

      {error && (
        <p role="alert" className="text-sm" style={{ color: "var(--rm-danger)" }}>
          {error}
        </p>
      )}

      {locked ? (
        <p data-testid="lock-message" className="text-sm" style={{ color: "var(--rm-text-secondary)" }}>
          {name} is locked. Films that use {name} keep this face and brief. Recasting or
          rewriting the brief starts a new draft and leaves those films as they are.
        </p>
      ) : (
        <div className="space-y-3">
          <div className="flex flex-wrap gap-2">
            {provisional && (
              <button
                type="button"
                data-testid="confirm-cast-btn"
                disabled={busy}
                onClick={() => void run(() => api.confirmCast(element.id))}
                className="rm-focus rounded-xl px-3.5 py-2 text-xs font-medium disabled:opacity-40"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                Looks right
              </button>
            )}
            <button
              type="button"
              data-testid="lock-cast-btn"
              disabled={busy || !member.has_face}
              title={member.has_face ? undefined : "Cast a face first"}
              onClick={() => void run(() => api.lockCast(element.id))}
              className="rm-focus rounded-xl px-3.5 py-2 text-xs font-semibold disabled:opacity-40"
              style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
            >
              Lock character
            </button>
          </div>
          <p className="text-xs" style={{ color: "var(--rm-text-muted)" }}>
            {provisional ? "“Looks right” keeps the studio's pick as your cast. " : ""}
            Locking freezes this face and brief: every film that uses {name} keeps this version,
            even if you recast later.
          </p>
        </div>
      )}
    </div>
  );
}
