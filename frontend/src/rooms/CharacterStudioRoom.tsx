// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type { CastMember, CharacterCasting, Project } from "../api/types";
import { BriefDesk } from "../components/character/BriefDesk";
import { CastingDesk } from "../components/character/CastingDesk";
import { CastRail } from "../components/character/CastRail";
import { LockDesk } from "../components/character/LockDesk";
import { VoiceDesk } from "../components/character/VoiceDesk";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import { castStatus, count, toneColor } from "../components/character/castStatus";
import type { RoomId } from "../lib/rooms";

interface CharacterStudioRoomProps {
  activeProject: Project | null;
  /** A character another room asked to open. */
  openCharacterId: string | null;
  onNavigate: (room: RoomId) => void;
  onProjectMutated: () => Promise<void>;
}

/**
 * Character Studio: where a name in a script becomes a cast character.
 * The Library lists characters; this room is where they are briefed, cast,
 * voiced and locked.
 */
export function CharacterStudioRoom({
  activeProject,
  openCharacterId,
  onNavigate,
  onProjectMutated,
}: CharacterStudioRoomProps) {
  const projectId = activeProject?.id ?? null;
  const [cast, setCast] = useState<CastMember[] | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(openCharacterId);
  const [casting, setCasting] = useState<CharacterCasting | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The department stays put from one character to the next: voices are
  // cast down the list, not character by character.
  const [desk, setDesk] = useState<Desk>("brief");
  const [castingAll, setCastingAll] = useState(false);
  const [castAllNote, setCastAllNote] = useState<string | null>(null);
  // Only the latest request for the current project or character may write.
  const seq = useRef(0);

  const loadCast = useCallback(async () => {
    if (!projectId) {
      setCast(null);
      return;
    }
    const mine = ++seq.current;
    try {
      const list = await api.getCastList(projectId);
      if (mine !== seq.current) return;
      setCast(list);
      setSelectedId((cur) =>
        cur && list.some((m) => m.element_id === cur) ? cur : (list[0]?.element_id ?? null),
      );
      setError(null);
    } catch (err) {
      if (mine !== seq.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [projectId]);

  useEffect(() => {
    setCasting(null);
    setCastAllNote(null);
    void loadCast();
  }, [loadCast]);

  useEffect(() => {
    if (openCharacterId) setSelectedId(openCharacterId);
  }, [openCharacterId]);

  const loadCasting = useCallback(async (elementId: string) => {
    try {
      const next = await api.getCharacterCasting(elementId);
      setCasting((cur) => (cur && cur.element.id !== elementId && cur.element.id !== next.element.id ? cur : next));
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    if (!selectedId) {
      setCasting(null);
      return;
    }
    setCasting((cur) => (cur?.element.id === selectedId ? cur : null));
    void loadCasting(selectedId);
  }, [selectedId, loadCasting]);

  const reload = useCallback(async () => {
    await loadCast();
    if (selectedId) await loadCasting(selectedId);
  }, [loadCast, loadCasting, selectedId]);

  const shown = casting && casting.element.id === selectedId ? casting : null;
  const uncast = (cast ?? []).filter((m) => m.missing.length > 0 && m.shot_count + m.line_count > 0);

  // Faces and voices appear on the board as the studio picks them.
  useEffect(() => {
    if (!castingAll) return;
    const t = window.setInterval(() => void reload(), 1500);
    return () => window.clearInterval(t);
  }, [castingAll, reload]);

  const castEveryone = async () => {
    if (!projectId) return;
    setError(null);
    setCastAllNote(null);
    try {
      const spend = await authorizeGenerationSpend("image", uncast.length * 2);
      if (!spend.authorized) return;
      setCastingAll(true);
      const done = await api.autoCast(projectId, {
        confirmPaid: spend.confirmPaid,
        allowPlaceholder: true,
      });
      const parts = [
        done.faces.length > 0 ? `${count(done.faces.length, "face")}` : "",
        done.voices.length > 0 ? `${count(done.voices.length, "voice")}` : "",
      ].filter(Boolean);
      setCastAllNote(
        [
          parts.length > 0
            ? `The studio picked ${parts.join(" and ")}. Review each one, then say it looks right or recast.`
            : "Nothing was cast.",
          ...done.notes,
        ].join(" "),
      );
      await onProjectMutated();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setCastingAll(false);
      await reload();
    }
  };

  return (
    <div data-testid="character-studio-room" className="space-y-6">
      <header>
        <h1 className="text-2xl font-semibold tracking-tight">Character Studio</h1>
        <p className="mt-1 max-w-prose text-sm" style={{ color: "var(--rm-text-secondary)" }}>
          Give each character a brief, a face and a voice. Every shot is made from what you
          choose here, so the same person walks through the whole film.
        </p>
      </header>

      {error && (
        <div role="alert" className="rm-card rounded-xl px-4 py-3 text-sm" style={{ color: "var(--rm-danger)" }}>
          {error}
        </div>
      )}

      {!activeProject ? (
        <div data-testid="character-studio-empty" className="rm-card rounded-2xl p-10 text-center text-sm" style={{ color: "var(--rm-text-secondary)" }}>
          Pick a project to cast its characters.
        </div>
      ) : cast === null ? (
        <div className="rm-card rounded-2xl p-10 text-center text-sm" style={{ color: "var(--rm-text-muted)" }}>
          Loading the cast…
        </div>
      ) : cast.length === 0 ? (
        <div data-testid="character-studio-empty" className="rm-card rounded-2xl p-10 text-center text-sm" style={{ color: "var(--rm-text-secondary)" }}>
          <p>No characters in {activeProject.name} yet. Break down a script and its characters appear here.</p>
          <button
            type="button"
            onClick={() => onNavigate("writers-room")}
            className="rm-focus mt-4 rounded-xl px-4 py-2 text-xs font-semibold"
            style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
          >
            Open the Writer's Room
          </button>
        </div>
      ) : (
        <div className="grid gap-6 lg:grid-cols-[15rem_minmax(0,1fr)]">
          <div className="space-y-3">
            <CastRail cast={cast} selectedId={selectedId} onSelect={setSelectedId} />
            {(uncast.length > 0 || castingAll) && (
              <button
                type="button"
                data-testid="cast-everyone-btn"
                disabled={castingAll}
                onClick={() => void castEveryone()}
                className="rm-focus w-full rounded-xl px-3 py-2 text-xs font-medium disabled:opacity-50"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                {castingAll ? "The studio is casting…" : "Let the studio cast the rest"}
              </button>
            )}
            {castAllNote && (
              <p role="status" data-testid="cast-everyone-note" className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
                {castAllNote}
              </p>
            )}
          </div>
          <div className="min-w-0">
            {shown ? (
              <CharacterStage casting={shown} desk={desk} onDesk={setDesk} onChanged={reload} />
            ) : (
              <div className="rm-card rounded-2xl p-10 text-center text-sm" style={{ color: "var(--rm-text-muted)" }}>
                Loading…
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

type Desk = "brief" | "casting" | "voice" | "lock";

const DESKS: { id: Desk; label: string }[] = [
  { id: "brief", label: "Brief" },
  { id: "casting", label: "Casting" },
  { id: "voice", label: "Voice" },
  { id: "lock", label: "Lock" },
];

function CharacterStage({
  casting,
  desk,
  onDesk,
  onChanged,
}: {
  casting: CharacterCasting;
  desk: Desk;
  onDesk: (desk: Desk) => void;
  onChanged: () => Promise<void>;
}) {
  const status = castStatus(casting.member);
  return (
    <section aria-label={casting.element.name} className="space-y-5">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 data-testid="character-name" className="text-xl font-semibold tracking-tight">
          {casting.element.name}
        </h2>
        <span data-testid="character-status" className="text-sm" style={{ color: toneColor(status.tone) }}>
          {status.text}
        </span>
        <span className="text-xs" style={{ color: "var(--rm-text-muted)" }}>
          On screen in {count(casting.member.shot_count, "shot")}, speaks{" "}
          {count(casting.member.line_count, "line")}
        </span>
      </div>
      <div role="tablist" aria-label="Departments" className="flex gap-5 border-b" style={{ borderColor: "var(--rm-hairline)" }}>
        {DESKS.map((d) => {
          const active = d.id === desk;
          return (
            <button
              key={d.id}
              type="button"
              role="tab"
              id={`desk-tab-${d.id}`}
              aria-selected={active}
              aria-controls="desk-panel"
              data-testid={`desk-tab-${d.id}`}
              onClick={() => onDesk(d.id)}
              className="rm-focus -mb-px border-b-2 px-0.5 pb-2 text-sm font-medium"
              style={{
                borderColor: active ? "var(--rm-accent)" : "transparent",
                color: active ? "var(--rm-text)" : "var(--rm-text-secondary)",
              }}
            >
              {d.label}
            </button>
          );
        })}
      </div>
      <div role="tabpanel" id="desk-panel" aria-labelledby={`desk-tab-${desk}`}>
        {desk === "brief" ? (
          <BriefDesk casting={casting} onSaved={onChanged} />
        ) : desk === "casting" ? (
          <CastingDesk casting={casting} onChanged={onChanged} />
        ) : desk === "voice" ? (
          <VoiceDesk casting={casting} onChanged={onChanged} />
        ) : (
          <LockDesk casting={casting} onChanged={onChanged} />
        )}
      </div>
    </section>
  );
}
