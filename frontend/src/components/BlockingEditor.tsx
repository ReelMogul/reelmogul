// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

// Blocking for one shot: the scene's set, where the camera stands, where each
// person is and what they look at. The scene plan fills it in; this is where
// a filmmaker corrects it.

import { Plus, X } from "lucide-react";
import type { CSSProperties } from "react";
import type { BlockedSubject, Blocking, FrameSide, Gaze } from "../api/types";

/** A shot's blocking with every field present, as the editor holds it. */
export interface BlockingDraft {
  camera: string;
  subjects: SubjectDraft[];
  foreground: string;
  background: string;
}

export interface SubjectDraft {
  name: string;
  place: string;
  side: FrameSide | null;
  looks_at: string;
  gaze: Gaze | null;
}

const SIDES: Array<{ value: FrameSide; label: string }> = [
  { value: "left", label: "Left" },
  { value: "center", label: "Center" },
  { value: "right", label: "Right" },
];

const GAZES: Array<{ value: Gaze; label: string }> = [
  { value: "screen_left", label: "Screen left" },
  { value: "screen_right", label: "Screen right" },
  { value: "down", label: "Down" },
  { value: "up", label: "Up" },
  { value: "away", label: "Away from camera" },
  { value: "camera", label: "Into the lens" },
];

/** The editor's copy of a shot's blocking (absent fields become empty). */
export function blockingDraft(blocking: Blocking | null | undefined): BlockingDraft {
  return {
    camera: blocking?.camera ?? "",
    subjects: (blocking?.subjects ?? []).map((s: BlockedSubject) => ({
      name: s.name,
      place: s.place ?? "",
      side: s.side ?? null,
      looks_at: s.looks_at ?? "",
      gaze: s.gaze ?? null,
    })),
    foreground: blocking?.foreground ?? "",
    background: blocking?.background ?? "",
  };
}

/** One line, as the studio keeps it: runs of white space are one space. */
export function oneLine(text: string): string {
  return text.split(/\s+/).filter(Boolean).join(" ");
}

/** The draft as it is sent and kept: text on one line, nobody without a name. */
export function blockingToSend(draft: BlockingDraft): Blocking {
  return {
    camera: oneLine(draft.camera),
    subjects: draft.subjects
      .filter((s) => oneLine(s.name) !== "")
      .map((s) => ({
        name: oneLine(s.name),
        place: oneLine(s.place),
        side: s.side,
        looks_at: oneLine(s.looks_at),
        gaze: s.gaze,
      })),
    foreground: oneLine(draft.foreground),
    background: oneLine(draft.background),
  };
}

/** Whether two blockings say the same thing. */
export function sameBlocking(a: BlockingDraft, b: BlockingDraft): boolean {
  return JSON.stringify(blockingToSend(a)) === JSON.stringify(blockingToSend(b));
}

const fieldStyle: CSSProperties = {
  background: "var(--rm-elevated)",
  border: "1px solid var(--rm-hairline-strong)",
  color: "var(--rm-text)",
};

const labelStyle: CSSProperties = { color: "var(--rm-text-muted)" };

interface BlockingEditorProps {
  /** "Scene 2", for the set's label. */
  sceneLabel: string;
  staging: string;
  /** The set differs from what is saved. */
  stagingChanged: boolean;
  onStagingChange: (staging: string) => void;
  blocking: BlockingDraft;
  onChange: (blocking: BlockingDraft) => void;
  /** Characters linked to the shot, as the cast list spells them. */
  castNames: string[];
}

export function BlockingEditor({
  sceneLabel,
  staging,
  stagingChanged,
  onStagingChange,
  blocking,
  onChange,
  castNames,
}: BlockingEditorProps) {
  const blocked = (name: string) =>
    blocking.subjects.some((s) => s.name.toLowerCase() === name.toLowerCase());
  const toAdd = castNames.filter((name) => !blocked(name));

  const setSubject = (index: number, patch: Partial<SubjectDraft>) =>
    onChange({
      ...blocking,
      subjects: blocking.subjects.map((s, i) => (i === index ? { ...s, ...patch } : s)),
    });

  const addSubject = (name: string) =>
    onChange({
      ...blocking,
      subjects: [
        ...blocking.subjects,
        { name, place: "", side: null, looks_at: "", gaze: null },
      ],
    });

  const removeSubject = (index: number) =>
    onChange({
      ...blocking,
      subjects: blocking.subjects.filter((_, i) => i !== index),
    });

  return (
    <div
      role="group"
      aria-label="Blocking"
      data-testid="blocking-section"
      className="space-y-2.5 rounded-xl p-3"
      style={{ border: "1px solid var(--rm-hairline)" }}
    >
      <div>
        <div
          className="text-[10px] font-semibold uppercase tracking-wider"
          style={labelStyle}
        >
          Blocking
        </div>
        <p className="text-[11px]" style={{ color: "var(--rm-text-secondary)" }}>
          Where everyone stands and what they look at.
        </p>
      </div>

      <label className="block space-y-1">
        <span className="text-[10px] uppercase" style={labelStyle}>
          The set, for every shot in {sceneLabel}
        </span>
        <textarea
          rows={2}
          value={staging}
          onChange={(e) => onStagingChange(e.target.value)}
          placeholder="Where the desk, the window and the door are. Leave people out: each shot says where they are..."
          data-testid="scene-set-input"
          className="w-full resize-none rounded-lg px-2.5 py-1.5 text-xs outline-none"
          style={fieldStyle}
        />
      </label>
      {stagingChanged && (
        <p
          data-testid="scene-set-changed-note"
          className="text-[11px]"
          style={{ color: "var(--rm-accent)" }}
        >
          Saving a new set marks the stills already drawn for {sceneLabel} out of
          date.
        </p>
      )}

      <label className="block space-y-1">
        <span className="text-[10px] uppercase" style={labelStyle}>
          Camera position
        </span>
        <input
          type="text"
          value={blocking.camera}
          onChange={(e) => onChange({ ...blocking, camera: e.target.value })}
          placeholder="Where the camera stands and what it faces..."
          data-testid="blocking-camera-input"
          className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
          style={fieldStyle}
        />
      </label>

      {blocking.subjects.map((subject, index) => (
        <div
          key={subject.name}
          role="group"
          aria-label={`${subject.name} in this shot`}
          data-testid={`blocking-person-${index}`}
          className="space-y-2 rounded-lg p-2.5"
          style={{
            background: "var(--rm-surface)",
            border: "1px solid var(--rm-hairline)",
          }}
        >
          <div className="flex items-center justify-between gap-2">
            <span className="truncate text-xs font-semibold">{subject.name}</span>
            <button
              type="button"
              onClick={() => removeSubject(index)}
              aria-label={`Remove ${subject.name} from the blocking`}
              title={`Remove ${subject.name} from the blocking`}
              className="rounded-md p-1"
              style={{ color: "var(--rm-text-muted)" }}
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
          <label className="block space-y-1">
            <span className="text-[10px] uppercase" style={labelStyle}>
              Where they are
            </span>
            <input
              type="text"
              value={subject.place}
              onChange={(e) => setSubject(index, { place: e.target.value })}
              placeholder="Seated at the console, pencil in hand..."
              aria-label={`${subject.name}: where they are`}
              className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
              style={fieldStyle}
            />
          </label>
          <label className="block space-y-1">
            <span className="text-[10px] uppercase" style={labelStyle}>
              Looks at
            </span>
            <input
              type="text"
              value={subject.looks_at}
              onChange={(e) => setSubject(index, { looks_at: e.target.value })}
              placeholder="Another person by name, or a thing in the set..."
              aria-label={`${subject.name}: looks at`}
              className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
              style={fieldStyle}
            />
          </label>
          <div className="grid grid-cols-2 gap-2.5">
            <label className="space-y-1">
              <span className="text-[10px] uppercase" style={labelStyle}>
                Side of frame
              </span>
              <select
                value={subject.side ?? ""}
                onChange={(e) =>
                  setSubject(index, {
                    side: e.target.value === "" ? null : (e.target.value as FrameSide),
                  })
                }
                aria-label={`${subject.name}: side of frame`}
                className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
                style={fieldStyle}
              >
                <option value="">Not set</option>
                {SIDES.map((s) => (
                  <option key={s.value} value={s.value}>
                    {s.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              <span className="text-[10px] uppercase" style={labelStyle}>
                Eyeline
              </span>
              <select
                value={subject.gaze ?? ""}
                onChange={(e) =>
                  setSubject(index, {
                    gaze: e.target.value === "" ? null : (e.target.value as Gaze),
                  })
                }
                aria-label={`${subject.name}: eyeline`}
                className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
                style={fieldStyle}
              >
                <option value="">Not set</option>
                {GAZES.map((g) => (
                  <option key={g.value} value={g.value}>
                    {g.label}
                  </option>
                ))}
              </select>
            </label>
          </div>
        </div>
      ))}

      {toAdd.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="text-[10px] uppercase" style={labelStyle}>
            Place in the shot
          </span>
          {toAdd.map((name) => (
            <button
              key={name}
              type="button"
              onClick={() => addSubject(name)}
              aria-label={`Place ${name} in the shot`}
              className="flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] font-medium"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline)",
                color: "var(--rm-text-secondary)",
              }}
            >
              <Plus className="h-3 w-3" />
              {name}
            </button>
          ))}
        </div>
      )}
      {toAdd.length === 0 && blocking.subjects.length === 0 && (
        <p className="text-[11px]" style={labelStyle}>
          Link a character to this shot to place them in it.
        </p>
      )}

      <div className="grid grid-cols-2 gap-2.5">
        <label className="space-y-1">
          <span className="text-[10px] uppercase" style={labelStyle}>
            Foreground
          </span>
          <input
            type="text"
            value={blocking.foreground}
            onChange={(e) => onChange({ ...blocking, foreground: e.target.value })}
            placeholder="Nearest the camera..."
            data-testid="blocking-foreground-input"
            className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
            style={fieldStyle}
          />
        </label>
        <label className="space-y-1">
          <span className="text-[10px] uppercase" style={labelStyle}>
            Background
          </span>
          <input
            type="text"
            value={blocking.background}
            onChange={(e) => onChange({ ...blocking, background: e.target.value })}
            placeholder="Behind them, from here..."
            data-testid="blocking-background-input"
            className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
            style={fieldStyle}
          />
        </label>
      </div>
    </div>
  );
}
