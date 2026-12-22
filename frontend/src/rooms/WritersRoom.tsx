// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  ArrowRight,
  CheckCircle2,
  FileText,
  Plus,
  Save,
  Sparkles,
  Upload,
  Wand2,
} from "lucide-react";
import {
  type ChangeEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { api } from "../api/client";
import type {
  AutoCastPlan,
  Project,
  ScriptBreakdownResult,
  Video,
  VideoDetail,
} from "../api/types";
import { castNames, castYesLabel, dollars } from "../lib/castPlan";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import type { RoomId } from "../lib/rooms";

interface WritersRoomProps {
  activeProject: Project | null;
  onNavigate: (room: RoomId) => void;
  onProjectMutated: () => Promise<void>;
}

const MAX_SCRIPT_BYTES = 2 * 1024 * 1024;

const SAMPLE_FOUNTAIN_SCRIPT = `INT. ORBITAL LIGHTHOUSE BRIDGE - NIGHT

Warm amber CRT consoles glow across curved glass windows overlooking deep space.

CAPTAIN MARA
(leaning over the radar console)
Twelve seconds of signal lag. That distress pulse came straight from Dock Four.

DIRECTOR VANCE (V.O.)
Keep the blast doors sealed until solar dawn, Mara.

EXT. DOCK FOUR AIRLOCK - NIGHT

Frost crawls over the circular steel hatch as an amber beacon pulses in the fog.

CAPTAIN MARA
Too late. Someone is already knocking.
`;

export function WritersRoom({
  activeProject,
  onNavigate,
  onProjectMutated,
}: WritersRoomProps) {
  const [videos, setVideos] = useState<Video[]>([]);
  const [selectedVideoId, setSelectedVideoId] = useState<string | null>(null);
  const [detail, setDetail] = useState<VideoDetail | null>(null);
  const [newTitle, setNewTitle] = useState("");
  const [scriptText, setScriptText] = useState("");
  const [breakdown, setBreakdown] = useState<ScriptBreakdownResult | null>(
    null,
  );
  const [busy, setBusy] = useState(false);
  const [draftingAi, setDraftingAi] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // Provisional casting that would cost money waits here for a yes.
  const [castAsk, setCastAsk] = useState<{ projectId: string; plan: AutoCastPlan } | null>(
    null,
  );
  const [castingFor, setCastingFor] = useState<string | null>(null);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const activeProjectIdRef = useRef<string | null>(activeProject?.id ?? null);
  activeProjectIdRef.current = activeProject?.id ?? null;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadVideos = useCallback(async () => {
    if (!activeProject) {
      setVideos([]);
      setDetail(null);
      setSelectedVideoId(null);
      return;
    }
    const seq = ++loadSeqRef.current;
    try {
      const list = await api.listVideos(activeProject.id);
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setVideos(list);
      const nextId =
        selectedVideoId && list.some((v) => v.id === selectedVideoId)
          ? selectedVideoId
          : (list[0]?.id ?? null);
      setSelectedVideoId(nextId);
      if (nextId) {
        const d = await api.getVideoDetail(nextId);
        if (!mountedRef.current || seq !== loadSeqRef.current) return;
        setDetail(d);
        setScriptText(d.video.script_text);
      } else {
        setDetail(null);
        setScriptText("");
      }
      setError(null);
    } catch (err) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [activeProject, selectedVideoId]);

  useEffect(() => {
    setBreakdown(null);
    setNotice(null);
    setError(null);
    setCastAsk(null);
    void loadVideos();
  }, [activeProject?.id]);

  // The studio picks a provisional cast for whoever has none, so every
  // shot has a face and a voice to be made from. It spends only what the
  // filmmaker said yes to.
  const castProvisionally = (projectId: string, plan: AutoCastPlan) => {
    setCastAsk(null);
    setCastingFor(castNames(plan));
    void api
      .autoCast(projectId, { approvedCents: plan.estimated_cents })
      .then(async (cast) => {
        const picked = new Set([...cast.faces, ...cast.voices]).size;
        if (mountedRef.current && activeProjectIdRef.current === projectId) {
          const said = [
            picked > 0
              ? `The studio picked a provisional cast for ${picked} character(s). Review them in Character Studio.`
              : "",
            ...cast.notes,
          ]
            .filter(Boolean)
            .join(" ");
          if (said) setNotice((cur) => `${cur ?? ""} ${said}`.trim());
        }
        if (picked > 0) await onProjectMutated();
      })
      .catch(() => undefined)
      .finally(() => {
        if (mountedRef.current) setCastingFor(null);
      });
  };

  const handleSelectVideo = async (videoId: string) => {
    const seq = ++loadSeqRef.current;
    const targetProjectId = activeProject?.id ?? null;
    setSelectedVideoId(videoId);
    setBreakdown(null);
    setNotice(null);
    setError(null);
    try {
      const d = await api.getVideoDetail(videoId);
      if (
        !mountedRef.current ||
        seq !== loadSeqRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setDetail(d);
      setScriptText(d.video.script_text);
    } catch (err) {
      if (
        !mountedRef.current ||
        seq !== loadSeqRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleCreateVideo = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeProject || !newTitle.trim() || busy) return;
    const targetProjectId = activeProject.id;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const created = await api.createVideo({
        projectId: targetProjectId,
        title: newTitle.trim(),
        synopsis: "",
        scriptText: "",
      });
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNewTitle("");
      setSelectedVideoId(created.id);
      const d = await api.getVideoDetail(created.id);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setDetail(d);
      setScriptText(d.video.script_text);
      const list = await api.listVideos(targetProjectId);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setVideos(list);
      setNotice(
        `Created "${created.title}" — paste or upload a screenplay below.`,
      );
      await onProjectMutated();
    } catch (err) {
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const handleUploadScriptFile = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    if (file.size > MAX_SCRIPT_BYTES) {
      setError(`Script "${file.name}" exceeds the 2 MiB size limit.`);
      return;
    }
    setError(null);
    try {
      const text = await file.text();
      if (!mountedRef.current) return;
      setScriptText(text);
      setNotice(
        `Loaded "${file.name}" (${text.split(/\r?\n/).length} lines) — click Analyze & Extract to build your Storyboard.`,
      );
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSaveAndAnalyze = async (autoCreateElements: boolean) => {
    if (!activeProject || busy) return;
    if (!scriptText.trim()) {
      setError("Paste, upload, or load a sample screenplay first.");
      return;
    }
    if (
      detail &&
      detail.video.id === selectedVideoId &&
      detail.video.storyboarded_shot_count > 0 &&
      typeof window !== "undefined" &&
      !window.confirm(
        `Re-analyzing "${detail.video.title}" will replace its current ${detail.video.shot_count} shot(s) (including ${detail.video.storyboarded_shot_count} storyboard still(s)). Continue?`,
      )
    ) {
      return;
    }
    const targetProjectId = activeProject.id;
    setBusy(true);
    setError(null);
    setNotice(null);
    setCastAsk(null);
    try {
      let targetVideoId = selectedVideoId;
      if (!targetVideoId) {
        const created = await api.createVideo({
          projectId: targetProjectId,
          title: `Episode ${videos.length + 1}`,
          synopsis: "",
          scriptText,
        });
        if (
          !mountedRef.current ||
          activeProjectIdRef.current !== targetProjectId
        ) {
          return;
        }
        targetVideoId = created.id;
        setSelectedVideoId(created.id);
      } else {
        await api.updateVideoScript(targetVideoId, scriptText);
      }

      const result = await api.analyzeVideoScript(
        targetVideoId,
        autoCreateElements,
      );
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setBreakdown(result);
      setDetail(result.detail);
      const list = await api.listVideos(targetProjectId);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setVideos(list);
      setNotice(
        `Extracted ${result.detail.scenes.length} scene(s), ${result.detail.shots.length} shot(s), ${result.extracted_characters.length} character(s), and ${result.extracted_locations.length} location(s) (${result.reused_element_count} reused from Library).`,
      );
      await onProjectMutated();
      // Whoever the script brought in has no face or voice yet. Where
      // casting them costs nothing the studio goes ahead; where it costs
      // money it asks first, with the price. Placeholder-only services
      // plan nothing.
      void api
        .autoCastPlan(targetProjectId)
        .then((plan) => {
          if (
            plan.characters.length === 0 ||
            !mountedRef.current ||
            activeProjectIdRef.current !== targetProjectId
          ) {
            return;
          }
          if (plan.estimated_cents === 0) castProvisionally(targetProjectId, plan);
          else setCastAsk({ projectId: targetProjectId, plan });
        })
        .catch(() => undefined);
    } catch (err) {
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const handleSaveScriptOnly = async () => {
    if (!selectedVideoId || !activeProject || busy) return;
    const targetProjectId = activeProject.id;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await api.updateVideoScript(selectedVideoId, scriptText);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNotice("Saved screenplay text.");
    } catch (err) {
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const handleAiDraftScript = async () => {
    if (!activeProject || draftingAi) return;
    const targetProjectId = activeProject.id;
    setDraftingAi(true);
    setError(null);
    setNotice(null);
    try {
      const spend = await authorizeGenerationSpend("text", 1, 1.0);
      if (!spend.authorized) return;
      const draft = await api.draftScreenplay(
        targetProjectId,
        selectedVideoId,
        activeProject.description || "",
        2,
        spend.confirmPaid,
      );
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setScriptText((prev) =>
        prev.trim() ? `${prev.trim()}\n\n${draft.text}` : draft.text,
      );
      setNotice(
        `Drafted ${draft.scene_count} ${draft.scene_count === 1 ? "scene" : "scenes"} with ${draft.job.job.model_id}. Edit freely, then extract shots.`,
      );
    } catch (err) {
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setDraftingAi(false);
    }
  };

  if (!activeProject) {
    return (
      <div className="rm-card rounded-2xl p-10 text-center">
        <h1 className="text-xl font-semibold">Writer&apos;s Room</h1>
        <p
          className="mt-2 text-sm"
          style={{ color: "var(--rm-text-secondary)" }}
        >
          Create or select a Project in Studio first to write or upload scripts.
        </p>
      </div>
    );
  }

  return (
    <div data-testid="writers-room" className="space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Writer&apos;s Room
          </h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Upload or write a screenplay for{" "}
            <strong>{activeProject.name}</strong> and extract scenes, cast,
            locations, and shots automatically.
          </p>
        </div>

        <form onSubmit={handleCreateVideo} className="flex items-center gap-2">
          <input
            type="text"
            value={newTitle}
            onChange={(e) => setNewTitle(e.target.value)}
            data-testid="new-video-title-input"
            placeholder="New Episode / Video title..."
            className="w-56 rounded-xl px-3 py-2 text-xs outline-none"
            style={{
              background: "var(--rm-surface)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          />
          <button
            type="submit"
            disabled={busy || !newTitle.trim()}
            data-testid="create-video-btn"
            className="flex items-center gap-1 rounded-xl px-3.5 py-2 text-xs font-semibold disabled:opacity-40"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            <Plus className="h-3.5 w-3.5" />
            New Episode
          </button>
        </form>
      </div>

      {/* Episode Pill Strip */}
      {videos.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {videos.map((v) => {
            const active = v.id === selectedVideoId;
            return (
              <button
                key={v.id}
                type="button"
                data-testid={`video-pill-${v.episode_number}`}
                onClick={() => void handleSelectVideo(v.id)}
                className="flex items-center gap-2 rounded-xl px-3.5 py-2 text-xs font-medium"
                style={{
                  background: active
                    ? "var(--rm-accent-soft)"
                    : "var(--rm-surface)",
                  border: active
                    ? "1px solid var(--rm-accent)"
                    : "1px solid var(--rm-hairline)",
                  color: active ? "var(--rm-accent)" : "var(--rm-text)",
                }}
              >
                <FileText className="h-3.5 w-3.5" />
                Ep {v.episode_number}: {v.title}
                <span
                  className="font-mono text-[10px]"
                  style={{ color: "var(--rm-text-muted)" }}
                >
                  ({v.shot_count} shots)
                </span>
              </button>
            );
          })}
        </div>
      )}

      {error && (
        <div
          role="alert"
          data-testid="writers-error"
          className="flex items-center gap-2 rounded-xl px-4 py-3 text-sm"
          style={{
            background: "rgba(239, 68, 68, 0.12)",
            border: "1px solid rgba(239, 68, 68, 0.35)",
            color: "var(--rm-danger)",
          }}
        >
          <AlertCircle className="h-4 w-4 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {notice && (
        <div
          data-testid="writers-notice"
          className="flex items-center gap-2 rounded-xl px-4 py-3 text-sm"
          style={{
            background: "rgba(34, 197, 94, 0.12)",
            border: "1px solid rgba(34, 197, 94, 0.3)",
            color: "var(--rm-success)",
          }}
        >
          <CheckCircle2 className="h-4 w-4 shrink-0" />
          <span>{notice}</span>
        </div>
      )}

      {castAsk && (
        <section
          data-testid="cast-ask"
          aria-label="Provisional casting"
          className="rm-card flex flex-wrap items-center justify-between gap-x-6 gap-y-3 rounded-2xl px-5 py-4"
        >
          <p className="max-w-prose text-sm" style={{ color: "var(--rm-text-secondary)" }}>
            <span className="font-semibold" style={{ color: "var(--rm-text)" }}>
              {castNames(castAsk.plan)} {castAsk.plan.characters.length === 1 ? "has" : "have"} no
              face or voice yet.
            </span>{" "}
            The studio can pick provisional ones, so every shot has someone to be made from.
            On your connected services that is about {dollars(castAsk.plan.estimated_cents)}.
            You can recast anyone later.
          </p>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              data-testid="cast-ask-no"
              onClick={() => setCastAsk(null)}
              className="rm-focus rounded-xl px-3 py-2 text-xs font-medium"
              style={{ color: "var(--rm-text-secondary)" }}
            >
              Not now
            </button>
            <button
              type="button"
              data-testid="cast-ask-yes"
              onClick={() => castProvisionally(castAsk.projectId, castAsk.plan)}
              className="rm-focus rounded-xl px-4 py-2 text-xs font-semibold"
              style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
            >
              {castYesLabel(castAsk.plan)}
            </button>
          </div>
        </section>
      )}

      {castingFor && (
        <p
          role="status"
          data-testid="cast-ask-working"
          className="text-sm"
          style={{ color: "var(--rm-text-secondary)" }}
        >
          The studio is casting {castingFor}…
        </p>
      )}

      <div className="grid gap-6 lg:grid-cols-12">
        {/* Script Editor */}
        <section className="rm-card space-y-4 rounded-2xl p-5 lg:col-span-7">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-sm font-semibold">
              {detail ? detail.video.title : "Screenplay (.fountain / .txt / .md)"}
            </span>
            <div className="flex flex-wrap gap-2">
              <input
                ref={fileInputRef}
                type="file"
                accept=".txt,.md,.fountain,text/plain"
                onChange={handleUploadScriptFile}
                data-testid="script-upload-input"
                className="hidden"
              />
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
                data-testid="script-upload-btn"
                className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-xs font-medium"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Upload className="h-3.5 w-3.5" />
                Upload File
              </button>
              <button
                type="button"
                data-testid="load-sample-script-btn"
                onClick={() => setScriptText(SAMPLE_FOUNTAIN_SCRIPT)}
                className="rounded-lg px-2.5 py-1.5 text-xs font-medium"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                Load Sample Script
              </button>
              <button
                type="button"
                disabled={draftingAi}
                data-testid="ai-draft-script-btn"
                onClick={() => void handleAiDraftScript()}
                className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-xs font-medium disabled:opacity-40"
                style={{
                  background: "var(--rm-accent-soft)",
                  color: "var(--rm-accent)",
                }}
              >
                <Wand2 className="h-3.5 w-3.5" />
                {draftingAi ? "Drafting..." : "AI Draft Beat"}
              </button>
            </div>
          </div>

          <textarea
            rows={14}
            value={scriptText}
            onChange={(e) => setScriptText(e.target.value)}
            data-testid="script-textarea"
            placeholder="INT. LOCATION - NIGHT&#10;&#10;Action description...&#10;&#10;CHARACTER&#10;Dialogue line..."
            className="w-full rounded-xl p-4 font-mono text-xs leading-relaxed outline-none"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          />

          <div className="flex flex-wrap items-center justify-between gap-2">
            {selectedVideoId && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleSaveScriptOnly()}
                className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-medium"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Save className="h-3.5 w-3.5" />
                Save Draft
              </button>
            )}
            <button
              type="button"
              disabled={busy || !scriptText.trim()}
              data-testid="analyze-script-btn"
              onClick={() => void handleSaveAndAnalyze(true)}
              className="ml-auto flex items-center gap-2 rounded-xl px-5 py-2.5 text-xs font-semibold disabled:opacity-40"
              style={{
                background: "var(--rm-accent)",
                color: "var(--rm-accent-ink)",
              }}
            >
              <Sparkles className="h-4 w-4" />
              {busy
                ? "Analyzing..."
                : "Analyze & Extract Cast, Locations & Shots"}
            </button>
          </div>
        </section>

        {/* Extracted Breakdown Preview */}
        <section className="rm-card space-y-4 rounded-2xl p-5 lg:col-span-5">
          <div className="flex items-center justify-between">
            <h2 className="text-sm font-semibold">Extracted Breakdown</h2>
            {detail && detail.shots.length > 0 && (
              <button
                type="button"
                data-testid="goto-storyboard-btn"
                onClick={() => onNavigate("storyboard")}
                className="flex items-center gap-1 rounded-lg px-3 py-1.5 text-xs font-semibold"
                style={{
                  background: "var(--rm-accent-soft)",
                  color: "var(--rm-accent)",
                }}
              >
                Open Storyboard
                <ArrowRight className="h-3.5 w-3.5" />
              </button>
            )}
          </div>

          {breakdown && (
            <div
              data-testid="breakdown-summary"
              className="grid grid-cols-2 gap-2"
            >
              <div
                className="rounded-xl p-3"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline)",
                }}
              >
                <div
                  className="text-[10px] uppercase"
                  style={{ color: "var(--rm-text-muted)" }}
                >
                  Characters ({breakdown.extracted_characters.length})
                </div>
                <div className="mt-1 text-xs font-medium">
                  {breakdown.extracted_characters.join(", ") || "None"}
                </div>
              </div>
              <div
                className="rounded-xl p-3"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline)",
                }}
              >
                <div
                  className="text-[10px] uppercase"
                  style={{ color: "var(--rm-text-muted)" }}
                >
                  Locations ({breakdown.extracted_locations.length})
                </div>
                <div className="mt-1 text-xs font-medium">
                  {breakdown.extracted_locations.join(", ") || "None"}
                </div>
              </div>
            </div>
          )}

          {/* The scene plan says who is in each shot, where they stand and
              what they look at. When it did not run for a scene, say so:
              those shots are drawn from the script's words alone. */}
          {breakdown?.scene_plan && breakdown.scene_plan.notes.length > 0 && (
            <div
              data-testid="scene-plan-notes"
              className="rounded-xl p-3 text-xs"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline)",
              }}
            >
              <div
                className="text-[10px] uppercase"
                style={{ color: "var(--rm-text-muted)" }}
              >
                Not every scene was planned
              </div>
              <ul className="mt-1 space-y-1">
                {breakdown.scene_plan.notes.map((note) => (
                  <li key={note}>{note}</li>
                ))}
              </ul>
            </div>
          )}

          {detail && detail.scenes.length > 0 ? (
            <div
              data-testid="extracted-scenes-list"
              className="max-h-96 space-y-3 overflow-y-auto pr-1"
            >
              {detail.scenes.map((scene) => {
                const sceneShots = detail.shots.filter(
                  (s) => s.scene_id === scene.id,
                );
                return (
                  <div
                    key={scene.id}
                    className="rounded-xl p-3.5"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline)",
                    }}
                  >
                    <div className="text-xs font-semibold">
                      Scene {scene.scene_number}: {scene.heading}
                    </div>
                    <div className="mt-2 space-y-1.5">
                      {sceneShots.map((sh) => (
                        <div
                          key={sh.id}
                          data-testid="extracted-shot-item"
                          className="flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-xs"
                          style={{ background: "var(--rm-surface)" }}
                        >
                          <span className="truncate font-medium">
                            #{sh.shot_number} {sh.title}
                          </span>
                          <span
                            className="shrink-0 font-mono text-[10px]"
                            style={{ color: "var(--rm-text-muted)" }}
                          >
                            {sh.framing} · {(sh.duration_ms / 1000).toFixed(1)}s
                          </span>
                        </div>
                      ))}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div
              className="rounded-xl p-8 text-center text-xs"
              style={{
                background: "var(--rm-elevated)",
                color: "var(--rm-text-muted)",
              }}
            >
              Upload or load a sample screenplay on the left, then click{" "}
              <strong>Analyze &amp; Extract</strong> to populate scenes, cast,
              locations, and storyboard shots in one click.
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
