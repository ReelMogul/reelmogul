// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useEffect, useState } from "react";
import { api } from "../../api/client";
import type { CharacterCasting, CharacterTraits } from "../../api/types";
import { authorizeGenerationSpend } from "../../lib/confirmSpend";
import { Sides } from "./Sides";

interface BriefDeskProps {
  casting: CharacterCasting;
  /**
   * What has been typed or drafted and not saved. The room keeps it, so it
   * outlives a look at another department or character, and a reload of
   * the saved brief does not write over it.
   */
  unsaved: Brief | null;
  onUnsaved: (brief: Brief | null) => void;
  onSaved: () => Promise<void>;
}

/** The brief with every trait present (the wire type leaves empty ones out). */
export type Brief = Required<CharacterTraits>;

const full = (t: CharacterTraits): Brief => ({
  age: t.age ?? "",
  presents_as: t.presents_as ?? "",
  build: t.build ?? "",
  face: t.face ?? "",
  hair: t.hair ?? "",
  wardrobe: t.wardrobe ?? "",
  manner: t.manner ?? "",
  voice: t.voice ?? "",
});

const WIDE: ReadonlySet<keyof Brief> = new Set(["face", "wardrobe", "manner", "voice"]);

const FIELDS: { key: keyof Brief; label: string; example: string }[] = [
  { key: "presents_as", label: "Presents as", example: "woman" },
  { key: "age", label: "Age", example: "early 40s" },
  { key: "build", label: "Build", example: "tall, wiry" },
  { key: "hair", label: "Hair", example: "cropped grey" },
  { key: "face", label: "Face", example: "weathered, grey eyes, a scar through one brow" },
  { key: "wardrobe", label: "Wardrobe", example: "yellow raincoat over a grey sweater" },
  { key: "manner", label: "Manner", example: "steady, economical with movement" },
  { key: "voice", label: "Voice", example: "low, warm, slightly hoarse" },
];

const same = (a: Brief, b: Brief) =>
  FIELDS.every((f) => a[f.key].trim() === b[f.key].trim());

/**
 * The brief: who the character is to look at and listen to. It is what every
 * headshot is asked for and what every reading is directed by.
 */
export function BriefDesk({ casting, unsaved, onUnsaved, onSaved }: BriefDeskProps) {
  const saved = full(casting.sheet.traits);
  const draft = unsaved ?? saved;
  const setDraft = (next: Brief) => onUnsaved(same(next, saved) ? null : next);
  const [busy, setBusy] = useState<"save" | "draft" | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Only a different character clears what was last said.
  useEffect(() => {
    setMessage(null);
    setError(null);
  }, [casting.element.id]);

  const dirty = !same(draft, saved);

  const save = async () => {
    setBusy("save");
    setError(null);
    try {
      await api.setCharacterTraits(casting.element.id, draft);
      onUnsaved(null);
      await onSaved();
      setMessage("Brief saved.");
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const draftFromScript = async () => {
    setBusy("draft");
    setError(null);
    setMessage(null);
    try {
      const spend = await authorizeGenerationSpend("text", 1);
      if (!spend.authorized) return;
      const drafted = await api.draftCharacterBrief(casting.element.id, spend.confirmPaid);
      setDraft(full(drafted));
      setMessage("Drafted from the script. Edit it, then save.");
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="grid items-start gap-6 xl:grid-cols-[minmax(0,1fr)_21rem]">
      <form
        data-testid="brief-form"
        className="rm-card rounded-2xl p-5"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h3 className="text-sm font-semibold">Brief</h3>
            <p className="mt-0.5 max-w-prose text-xs" style={{ color: "var(--rm-text-secondary)" }}>
              Every headshot is asked for by the first five. Wardrobe dresses the full-length
              view. Manner and voice direct the readings.
            </p>
          </div>
          <button
            type="button"
            data-testid="draft-brief-btn"
            disabled={busy !== null}
            onClick={() => void draftFromScript()}
            className="rm-focus rounded-xl px-3.5 py-2 text-xs font-medium disabled:opacity-40"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          >
            {busy === "draft" ? "Reading the script…" : "Draft from the script"}
          </button>
        </div>

        <div className="mt-4 grid grid-cols-2 gap-x-4 gap-y-3">
          {FIELDS.map((f) => (
            <label key={f.key} className={`block text-xs ${WIDE.has(f.key) ? "col-span-2" : ""}`}>
              <span className="font-medium" style={{ color: "var(--rm-text-secondary)" }}>
                {f.label}
              </span>
              <input
                type="text"
                data-testid={`brief-${f.key}`}
                value={draft[f.key]}
                maxLength={400}
                placeholder={f.example}
                onChange={(e) => {
                  setDraft({ ...draft, [f.key]: e.target.value });
                  setMessage(null);
                }}
                className="rm-focus mt-1 w-full rounded-lg px-3 py-2 text-sm outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
            </label>
          ))}
        </div>

        <div className="mt-4 flex flex-wrap items-center gap-3">
          <button
            type="submit"
            data-testid="save-brief-btn"
            disabled={!dirty || busy !== null}
            className="rm-focus rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
            style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
          >
            {busy === "save" ? "Saving…" : "Save brief"}
          </button>
          <span role="status" data-testid="brief-message" className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
            {message}
          </span>
          {error && (
            <span role="alert" className="text-xs" style={{ color: "var(--rm-danger)" }}>
              {error}
            </span>
          )}
        </div>
      </form>

      <Sides name={casting.element.name} sides={casting.sides} />
    </div>
  );
}
