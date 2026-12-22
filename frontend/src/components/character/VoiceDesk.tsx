// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "../../api/client";
import type { CharacterCasting, VoiceChoice } from "../../api/types";
import { authorizeGenerationSpend } from "../../lib/confirmSpend";
import { blobMediaUrl } from "../../lib/mediaUrl";
import { Sides } from "./Sides";

interface VoiceDeskProps {
  casting: CharacterCasting;
  onChanged: () => Promise<void>;
}

const keyOf = (v: { provider_id: string; model_id: string; voice_id: string }) =>
  `${v.provider_id}/${v.model_id}/${v.voice_id}`;

const quiet = {
  background: "var(--rm-elevated)",
  border: "1px solid var(--rm-hairline-strong)",
  color: "var(--rm-text)",
} as const;
const BTN = "rm-focus shrink-0 rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-40";

/** "Jonas", "Jonas and Ada", "Jonas, Ada and Vance". */
function names(list: string[]): string {
  if (list.length <= 1) return list.join("");
  return `${list.slice(0, -1).join(", ")} and ${list[list.length - 1]}`;
}

/**
 * The voice desk: hear the connected voices read one of the character's own
 * lines, and cast one. Voices another character already has say so, since
 * two characters in one voice is the fault this desk is here to prevent.
 */
export function VoiceDesk({ casting, onChanged }: VoiceDeskProps) {
  const elementId = casting.element.id;
  const name = casting.element.name;
  const [choices, setChoices] = useState<VoiceChoice[] | null>(null);
  const [lineIndex, setLineIndex] = useState(0);
  const [filter, setFilter] = useState("");
  const [readingKey, setReadingKey] = useState<string | null>(null);
  const [heard, setHeard] = useState<{ key: string; label: string; sha: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const player = useRef<HTMLAudioElement | null>(null);

  const loadChoices = useMemo(
    () => async () => {
      try {
        setChoices(await api.getVoiceChoices(elementId));
      } catch (err) {
        setChoices([]);
        setError(err instanceof Error ? err.message : String(err));
      }
    },
    [elementId],
  );

  useEffect(() => {
    setChoices(null);
    setLineIndex(0);
    setFilter("");
    setHeard(null);
    setError(null);
    void loadChoices();
  }, [loadChoices]);

  // A reading plays as soon as it lands.
  useEffect(() => {
    if (heard) void player.current?.play().catch(() => undefined);
  }, [heard]);

  const line = casting.sides[lineIndex]?.line ?? null;
  const castKeys = useMemo(() => {
    const keys = new Set<string>();
    for (const v of casting.voices) {
      for (const c of choices ?? []) {
        if (
          c.provider_id === v.provider_id &&
          c.voice_id === v.voice_id &&
          (v.model_id === "" || v.model_id === c.model_id)
        ) {
          keys.add(keyOf(c));
        }
      }
    }
    return keys;
  }, [casting.voices, choices]);

  const hear = async (c: VoiceChoice) => {
    setError(null);
    setReadingKey(keyOf(c));
    try {
      const spend = await authorizeGenerationSpend("speech", 1);
      if (!spend.authorized) return;
      const audition = await api.auditionVoice(
        elementId,
        { providerId: c.provider_id, modelId: c.model_id, voiceId: c.voice_id },
        line,
        spend.confirmPaid,
      );
      if (audition.state === "failed" || !audition.blob_sha256) {
        throw new Error(audition.error || `${c.label} could not read the line.`);
      }
      setHeard({ key: keyOf(c), label: c.label, sha: audition.blob_sha256 });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setReadingKey(null);
    }
  };

  const cast = async (c: VoiceChoice) => {
    setBusy(true);
    setError(null);
    try {
      await api.castVoice(elementId, {
        providerId: c.provider_id,
        modelId: c.model_id,
        voiceId: c.voice_id,
      });
      await onChanged();
      await loadChoices();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const wanted = filter.trim().toLowerCase();
  const shown = (choices ?? []).filter(
    (c) => !wanted || `${c.label} ${c.description} ${c.model_name}`.toLowerCase().includes(wanted),
  );
  const models = [...new Map(shown.map((c) => [`${c.provider_id}/${c.model_id}`, c.model_name])).entries()];

  return (
    <div className="grid items-start gap-6 xl:grid-cols-[minmax(0,1fr)_21rem]">
      <section aria-label="Voices" className="min-w-0 space-y-3">
        <div className="rm-card rounded-2xl p-4">
          <p className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
            {line ? "Each voice reads this line:" : `${name} has no lines, so each voice reads a stock line.`}
          </p>
          {line && (
            <p data-testid="reading-line" className="mt-1 text-sm" style={{ fontFamily: "var(--rm-script)" }}>
              {line}
            </p>
          )}
          {heard && (
            <div className="mt-3 flex flex-wrap items-center gap-3">
              <span data-testid="now-reading" className="text-xs font-medium">
                {heard.label}
              </span>
              <audio
                ref={player}
                data-testid="audition-player"
                controls
                src={blobMediaUrl(heard.sha)}
                className="h-8 min-w-0 flex-1"
              />
            </div>
          )}
        </div>

        {error && (
          <p role="alert" data-testid="voice-error" className="text-sm" style={{ color: "var(--rm-danger)" }}>
            {error}
          </p>
        )}

        {choices === null ? (
          <p className="px-1 text-sm" style={{ color: "var(--rm-text-muted)" }}>
            Loading voices…
          </p>
        ) : choices.length === 0 ? (
          <p data-testid="voices-empty" className="rm-card rounded-2xl p-6 text-sm" style={{ color: "var(--rm-text-secondary)" }}>
            No connected service offers voices. Connect one under Services, then come back to
            cast {name}.
          </p>
        ) : (
          <>
            {choices.length > 12 && (
              <input
                type="search"
                data-testid="voice-filter"
                aria-label="Find a voice"
                placeholder="Find a voice: warm, gravelly, a name"
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
                className="rm-focus w-full rounded-lg px-3 py-2 text-sm outline-none"
                style={quiet}
              />
            )}
            {models.map(([modelKey, modelName]) => (
              <div key={modelKey}>
                {models.length > 1 && (
                  <h3 className="mb-1 px-1 text-xs font-medium" style={{ color: "var(--rm-text-secondary)" }}>
                    {modelName}
                  </h3>
                )}
                <ul className="rm-card divide-y rounded-2xl" style={{ borderColor: "var(--rm-hairline)" }}>
                  {shown
                    .filter((c) => `${c.provider_id}/${c.model_id}` === modelKey)
                    .map((c) => {
                      const key = keyOf(c);
                      const isCast = castKeys.has(key);
                      return (
                        <li
                          key={key}
                          data-testid="voice-row"
                          data-voice={c.voice_id}
                          data-cast={isCast ? "true" : "false"}
                          className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-2.5"
                          style={{ borderColor: "var(--rm-hairline)" }}
                        >
                          <div className="min-w-0 flex-1">
                            <p className="truncate text-sm font-medium">{c.label}</p>
                            <p className="truncate text-xs" style={{ color: "var(--rm-text-secondary)" }}>
                              {c.description}
                            </p>
                            {isCast && (
                              <p data-testid="voice-cast" className="text-xs" style={{ color: "var(--rm-success)" }}>
                                {name}'s voice
                              </p>
                            )}
                            {c.taken_by.length > 0 && (
                              <p data-testid="voice-taken" className="text-xs" style={{ color: "var(--rm-accent)" }}>
                                Already the voice of {names(c.taken_by)}
                              </p>
                            )}
                          </div>
                          <button
                            type="button"
                            data-testid="hear-voice-btn"
                            disabled={readingKey !== null}
                            onClick={() => void hear(c)}
                            className={BTN}
                            style={quiet}
                          >
                            {readingKey === key ? "Reading…" : "Hear it"}
                          </button>
                          {!isCast && (
                            <button
                              type="button"
                              data-testid="cast-voice-btn"
                              disabled={busy}
                              onClick={() => void cast(c)}
                              className={BTN}
                              style={quiet}
                            >
                              Cast this voice
                            </button>
                          )}
                        </li>
                      );
                    })}
                </ul>
              </div>
            ))}
            {shown.length === 0 && (
              <p className="px-1 text-sm" style={{ color: "var(--rm-text-muted)" }}>
                No voice matches “{filter}”.
              </p>
            )}
          </>
        )}
      </section>

      <Sides
        name={name}
        sides={casting.sides}
        lineAction={(_side, i) =>
          i === lineIndex ? (
            <span className="text-[11px]" style={{ color: "var(--rm-paper-muted)" }}>
              The line being read
            </span>
          ) : (
            <button
              type="button"
              data-testid="read-line-btn"
              onClick={() => {
                setLineIndex(i);
                setHeard(null);
              }}
              className="text-[11px] underline underline-offset-2"
              style={{ color: "var(--rm-paper-ink)" }}
            >
              Read this line
            </button>
          )
        }
      />
    </div>
  );
}
