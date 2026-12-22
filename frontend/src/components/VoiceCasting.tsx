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
 * element picks a concrete voice for each connected speech model (one
 * service's models have different voices). The Voice's prompt notes also
 * direct video models that speak lines in-picture.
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

  // Voice element: one concrete voice per connected speech model.
  const casting = castings[element.id];
  const speechModels = (overview?.providers ?? [])
    .filter((p) => p.connected)
    .flatMap((p) =>
      p.models
        .filter((m) => m.capabilities.includes("speech") && m.constraints.voices.length > 0)
        .map((m) => ({ provider: p, model: m })),
    );
  const castFor = (providerId: string, modelId: string) =>
    casting?.provider_voices.find((pv) => pv.provider_id === providerId && pv.model_id === modelId)
      ?.voice_id ?? "";

  return (
    <section className="space-y-2 border-t pt-3" style={{ borderColor: "var(--rm-hairline)" }}>
      <h3 className="text-xs font-semibold">Casting</h3>
      <p className="text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
        Describe the voice in the notes above; video models that speak lines in-picture use that
        description. Pick a concrete voice for each speech model you use; a line is never spoken
        in a voice you did not pick.
      </p>
      {speechModels.length === 0 && (
        <p className="text-[11px]" style={{ color: "var(--rm-text-secondary)" }}>
          No connected model offers named voices yet.
        </p>
      )}
      {speechModels.map(({ provider, model }) => {
        const pid = provider.info.provider_id;
        const mid = model.model_id;
        const opts = model.constraints.voices;
        // A voice picked before casting was per model applies to every model
        // of the service that offers it.
        const shared = castFor(pid, "");
        const current =
          castFor(pid, mid) || (opts.some((v) => v.id === shared) ? shared : "");
        return (
          <label key={`${pid}/${mid}`} className="flex flex-wrap items-center gap-2 text-xs">
            <span className="w-36 min-w-0">
              <span className="block truncate">{model.display_name}</span>
              <span className="block truncate text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
                {provider.info.display_name}
              </span>
            </span>
            <select
              data-testid={`voice-casting-${pid}-${mid}`}
              value={current}
              onChange={async (e) => {
                try {
                  await api.setVoiceCasting(element.id, pid, mid, e.target.value);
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
              <option value="">Not cast</option>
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
