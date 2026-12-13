// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type { LibraryElement, ProviderOverview, VoiceCasting } from "../api/types";

interface VoiceCastingPanelProps {
  element: LibraryElement;
  /** Elements visible in this project (to list Voice elements). */
  elements: LibraryElement[];
}

/**
 * Casting for dialogue. A Character is cast with a Voice element; a Voice
 * element picks a concrete voice per connected speech service. The Voice's
 * prompt notes also direct video models that speak lines in-picture.
 */
export function VoiceCastingPanel({ element, elements }: VoiceCastingPanelProps) {
  const voices = elements.filter((e) => e.kind === "voice");
  // Refetch only when the set of Voice elements changes, not on every render.
  const voiceKey = voices.map((v) => v.id).join(",");
  const [castings, setCastings] = useState<Record<string, VoiceCasting>>({});
  const [overview, setOverview] = useState<ProviderOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const load = useCallback(async () => {
    // Only the latest load (for the current element) may write state.
    const seq = ++loadSeqRef.current;
    const current = () => mountedRef.current && seq === loadSeqRef.current;
    try {
      const entries = await Promise.all(
        voices.map(async (v) => [v.id, await api.getVoiceCasting(v.id)] as const),
      );
      if (!current()) return;
      setCastings(Object.fromEntries(entries));
      if (element.kind === "voice") {
        const ov = await api.getProviderOverview();
        if (!current()) return;
        setOverview(ov);
      }
      setError(null);
    } catch (err) {
      if (!current()) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [element.id, element.kind, voiceKey]);

  useEffect(() => {
    void load();
  }, [load]);

  if (element.kind !== "character" && element.kind !== "voice") return null;

  if (element.kind === "character") {
    const current =
      voices.find((v) => castings[v.id]?.character_element_ids.includes(element.id))?.id ?? "";
    return (
      <section className="space-y-1.5 border-t pt-3" style={{ borderColor: "var(--rm-hairline)" }}>
        <label className="flex flex-wrap items-center gap-2 text-xs">
          <span className="font-semibold">Voice</span>
          <select
            data-testid="cast-voice-select"
            value={current}
            onChange={async (e) => {
              const voiceId = e.target.value || null;
              // Show the pick at once: a character is cast with at most one voice.
              setCastings((prev) =>
                Object.fromEntries(
                  Object.entries(prev).map(([id, c]) => {
                    const others = c.character_element_ids.filter((x) => x !== element.id);
                    return [
                      id,
                      {
                        ...c,
                        character_element_ids: id === voiceId ? [...others, element.id] : others,
                      },
                    ];
                  }),
                ),
              );
              let failure: string | null = null;
              try {
                await api.castCharacterVoice(element.id, voiceId);
              } catch (err) {
                failure = err instanceof Error ? err.message : String(err);
              }
              // Reconcile with the server either way (reverts a failed pick).
              await load();
              if (failure && mountedRef.current) setError(failure);
            }}
            className="rm-focus rounded-md px-2 py-1 text-xs"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          >
            <option value="">Not cast</option>
            {voices.map((v) => (
              <option key={v.id} value={v.id}>
                {v.name}
              </option>
            ))}
          </select>
        </label>
        <p className="text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
          {voices.length === 0
            ? "Create a Voice element to cast this character's lines."
            : "Lines spoken by this character use the cast voice in every take."}
        </p>
        {error && <p className="text-[11px]" style={{ color: "var(--rm-danger)" }}>{error}</p>}
      </section>
    );
  }

  // Voice element: one concrete voice per connected speech service.
  const casting = castings[element.id];
  const speechProviders = (overview?.providers ?? [])
    .filter((p) => p.connected)
    .map((p) => ({
      provider: p,
      voices: Array.from(
        new Map(
          p.models
            .filter((m) => m.capabilities.includes("speech"))
            .flatMap((m) => m.constraints.voices)
            .map((v) => [v.id, v]),
        ).values(),
      ),
    }))
    .filter((x) => x.voices.length > 0);

  return (
    <section className="space-y-2 border-t pt-3" style={{ borderColor: "var(--rm-hairline)" }}>
      <h3 className="text-xs font-semibold">Casting</h3>
      <p className="text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
        Describe the voice in the notes above; video models that speak lines in-picture use that
        description. Pick a concrete voice for each speech service.
      </p>
      {speechProviders.length === 0 && (
        <p className="text-[11px]" style={{ color: "var(--rm-text-secondary)" }}>
          No connected service offers named voices yet.
        </p>
      )}
      {speechProviders.map(({ provider, voices: opts }) => {
        const pid = provider.info.provider_id;
        const current = casting?.provider_voices.find((pv) => pv.provider_id === pid)?.voice_id ?? "";
        return (
          <label key={pid} className="flex flex-wrap items-center gap-2 text-xs">
            <span className="w-20">{provider.info.display_name}</span>
            <select
              data-testid={`voice-casting-${pid}`}
              value={current}
              onChange={async (e) => {
                try {
                  await api.setVoiceCasting(element.id, pid, e.target.value);
                  await load();
                } catch (err) {
                  setError(err instanceof Error ? err.message : String(err));
                }
              }}
              className="rm-focus min-w-0 flex-1 rounded-md px-2 py-1 text-xs"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline-strong)",
                color: "var(--rm-text)",
              }}
            >
              <option value="">Service default</option>
              {opts.map((v) => (
                <option key={v.id} value={v.id}>
                  {v.label}
                  {v.description ? `, ${v.description}` : ""}
                </option>
              ))}
            </select>
          </label>
        );
      })}
      {error && <p className="text-[11px]" style={{ color: "var(--rm-danger)" }}>{error}</p>}
    </section>
  );
}
