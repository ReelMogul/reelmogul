// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  CheckCircle2,
  Clapperboard,
  Film,
  Image as ImageIcon,
  Save,
  Sparkles,
  Upload,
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
  LibraryElement,
  Project,
  Shot,
  Video,
  VideoDetail,
} from "../api/types";
import {
  BlockingEditor,
  type BlockingDraft,
  blockingDraft,
  blockingToSend,
  oneLine,
  sameBlocking,
} from "../components/BlockingEditor";
import { CastNotice } from "../components/character/CastNotice";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import type { RoomId } from "../lib/rooms";
import { blobMediaUrl, fileToBase64 } from "../lib/mediaUrl";

interface StoryboardRoomProps {
  activeProject: Project | null;
  onNavigate: (room: RoomId) => void;
  onProjectMutated: () => Promise<void>;
}

const FRAMINGS = [
  "Extreme Wide",
  "Wide",
  "Medium",
  "Close-Up",
  "Extreme Close-Up",
  "Over-the-Shoulder",
];
const MOVEMENTS = [
  "Static",
  "Slow Dolly In",
  "Slow Pan",
  "Handheld",
  "Tracking",
  "Crane Reveal",
];
const MAX_UPLOAD_BYTES = 48 * 1024 * 1024;

export function StoryboardRoom({
  activeProject,
  onNavigate,
  onProjectMutated,
}: StoryboardRoomProps) {
  const [videos, setVideos] = useState<Video[]>([]);
  const [selectedVideoId, setSelectedVideoId] = useState<string | null>(null);
  const [detail, setDetail] = useState<VideoDetail | null>(null);
  const [elements, setElements] = useState<LibraryElement[]>([]);
  const [selectedShotId, setSelectedShotId] = useState<string | null>(null);

  // Shot inspector draft fields
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [framing, setFraming] = useState("Medium");
  const [cameraMovement, setCameraMovement] = useState("Static");
  const [lensMmInput, setLensMmInput] = useState("35");
  const [durationMsInput, setDurationMsInput] = useState("2500");
  const [lightingNote, setLightingNote] = useState("");
  const [dialogueSpeaker, setDialogueSpeaker] = useState("");
  const [dialogueLine, setDialogueLine] = useState("");
  const [linkedElementIds, setLinkedElementIds] = useState<string[]>([]);
  // Where everyone stands and looks in the shot, and the scene's set.
  const [blocking, setBlocking] = useState<BlockingDraft>(() =>
    blockingDraft(null),
  );
  const [stagingDraft, setStagingDraft] = useState("");

  const [generatingShotId, setGeneratingShotId] = useState<string | null>(null);
  const [generatingBatch, setGeneratingBatch] = useState(false);
  const [batchProgress, setBatchProgress] = useState<{
    done: number;
    total: number;
  } | null>(null);
  const [uploadingStill, setUploadingStill] = useState(false);
  const [renderingAnimatic, setRenderingAnimatic] = useState(false);
  const [savingShot, setSavingShot] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const stillInputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const activeProjectIdRef = useRef<string | null>(activeProject?.id ?? null);
  activeProjectIdRef.current = activeProject?.id ?? null;
  const selectedVideoIdRef = useRef<string | null>(selectedVideoId);
  selectedVideoIdRef.current = selectedVideoId;

  const isGenerating = generatingBatch || generatingShotId !== null;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadStoryboard = useCallback(
    async (explicitVideoId?: string | null) => {
      if (!activeProject) {
        setVideos([]);
        setSelectedVideoId(null);
        setDetail(null);
        setElements([]);
        setLoading(false);
        return;
      }
      const seq = ++loadSeqRef.current;
      setLoading(true);
      try {
        const [vidList, elemList] = await Promise.all([
          api.listVideos(activeProject.id),
          api.listLibraryElements(activeProject.id, true, null),
        ]);
        if (!mountedRef.current || seq !== loadSeqRef.current) return;
        setVideos(vidList);
        setElements(elemList);

        const targetVid =
          explicitVideoId && vidList.some((v) => v.id === explicitVideoId)
            ? explicitVideoId
            : selectedVideoId && vidList.some((v) => v.id === selectedVideoId)
              ? selectedVideoId
              : (vidList[0]?.id ?? null);
        setSelectedVideoId(targetVid);

        if (targetVid) {
          const d = await api.getVideoDetail(targetVid);
          if (!mountedRef.current || seq !== loadSeqRef.current) return;
          setDetail(d);
        } else {
          setDetail(null);
        }
        setError(null);
      } catch (err) {
        if (!mountedRef.current || seq !== loadSeqRef.current) return;
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        if (mountedRef.current && seq === loadSeqRef.current) {
          setLoading(false);
        }
      }
    },
    [activeProject, selectedVideoId],
  );

  const loadRef = useRef(loadStoryboard);
  loadRef.current = loadStoryboard;

  useEffect(() => {
    setSelectedShotId(null);
    setNotice(null);
    setError(null);
    void loadStoryboard(null);
  }, [activeProject?.id]);

  const selectedShot: Shot | null =
    detail?.shots.find((s) => s.id === selectedShotId) ??
    detail?.shots[0] ??
    null;

  useEffect(() => {
    if (selectedShot) {
      setTitle(selectedShot.title);
      setDescription(selectedShot.description);
      setFraming(selectedShot.framing);
      setCameraMovement(selectedShot.camera_movement);
      setLensMmInput(String(selectedShot.lens_mm));
      setDurationMsInput(String(selectedShot.duration_ms));
      setLightingNote(selectedShot.lighting_note);
      setDialogueSpeaker(selectedShot.dialogue_speaker);
      setDialogueLine(selectedShot.dialogue_line);
      setLinkedElementIds(selectedShot.linked_element_ids);
      setBlocking(blockingDraft(selectedShot.blocking));
    }
  }, [selectedShot?.id, selectedShot?.updated_at_ms]);

  // The set belongs to the scene: every shot in it shows the same one.
  const selectedScene =
    detail?.scenes.find((sc) => sc.id === selectedShot?.scene_id) ?? null;
  const savedStaging = selectedScene?.staging ?? "";
  useEffect(() => {
    setStagingDraft(savedStaging);
  }, [selectedScene?.id, savedStaging]);
  const stagingChanged =
    selectedScene !== null && oneLine(stagingDraft) !== oneLine(savedStaging);
  const linkedCastNames = elements
    .filter((el) => el.kind === "character" && linkedElementIds.includes(el.id))
    .map((el) => el.name);

  const handleSaveShot = async () => {
    if (!selectedShot || !activeProject || savingShot) return;
    const targetProjectId = activeProject.id;
    const parsedLens = Math.max(
      12,
      Math.min(200, Math.round(Number(lensMmInput) || 35)),
    );
    const parsedDuration = Math.max(
      500,
      Math.min(30000, Math.round(Number(durationMsInput) || 2500)),
    );
    // Blocking is sent only when it was edited: an edit makes the shot one
    // the filmmaker set by hand.
    const blockingChanged = !sameBlocking(
      blocking,
      blockingDraft(selectedShot.blocking),
    );
    const sceneForSet = stagingChanged ? selectedScene : null;
    setSavingShot(true);
    setError(null);
    setNotice(null);
    try {
      if (sceneForSet) {
        await api.setSceneStaging(sceneForSet.id, stagingDraft);
      }
      await api.updateShot({
        shotId: selectedShot.id,
        title,
        description,
        dialogueSpeaker,
        dialogueLine,
        framing,
        cameraMovement,
        lensMm: parsedLens,
        lightingNote,
        durationMs: parsedDuration,
        linkedElementIds,
        linkedCollectionIds: selectedShot.linked_collection_ids,
        ...(blockingChanged ? { blocking: blockingToSend(blocking) } : {}),
      });
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNotice(
        sceneForSet
          ? `Saved Shot #${selectedShot.shot_number} specifications and the set for Scene ${sceneForSet.scene_number}.`
          : `Saved Shot #${selectedShot.shot_number} specifications.`,
      );
      await loadRef.current(selectedVideoIdRef.current);
    } catch (err) {
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setSavingShot(false);
    }
  };

  const handleGenerateShotStill = async (shot: Shot) => {
    if (!activeProject || isGenerating) return;
    const targetProjectId = activeProject.id;
    setGeneratingShotId(shot.id);
    setError(null);
    setNotice(null);
    try {
      const spend = await authorizeGenerationSpend("image", 1, 1.0);
      if (!spend.authorized) return;
      await api.generateShotStill(shot.id, spend.confirmPaid);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNotice(
        `Generated storyboard still for Shot #${shot.shot_number} (${shot.title}).`,
      );
      await loadRef.current(selectedVideoIdRef.current);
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
      if (mountedRef.current) setGeneratingShotId(null);
    }
  };

  const handleGenerateAllMissing = async () => {
    if (!detail || !activeProject || isGenerating) return;
    const missing = detail.shots.filter((s) => !s.still_asset_id);
    if (missing.length === 0) {
      setNotice("All shots already have storyboard stills.");
      return;
    }
    const targetProjectId = activeProject.id;
    setGeneratingBatch(true);
    setBatchProgress({ done: 0, total: missing.length });
    setError(null);
    setNotice(null);
    let succeededCount = 0;
    try {
      const spend = await authorizeGenerationSpend("image", missing.length, 1.0);
      if (!spend.authorized) return;
      for (let idx = 0; idx < missing.length; idx++) {
        const shot = missing[idx];
        if (
          !mountedRef.current ||
          activeProjectIdRef.current !== targetProjectId
        ) {
          return;
        }
        setGeneratingShotId(shot.id);
        await api.generateShotStill(shot.id, spend.confirmPaid);
        succeededCount += 1;
        if (mountedRef.current) {
          setBatchProgress({ done: succeededCount, total: missing.length });
        }
      }
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNotice(`Generated ${succeededCount} storyboard still(s).`);
    } catch (err) {
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setError(
        `${err instanceof Error ? err.message : String(err)}${succeededCount > 0 ? ` (${succeededCount}/${missing.length} stills saved)` : ""}`,
      );
    } finally {
      if (mountedRef.current) {
        setGeneratingBatch(false);
        setGeneratingShotId(null);
        setBatchProgress(null);
      }
      if (
        succeededCount > 0 &&
        mountedRef.current &&
        activeProjectIdRef.current === targetProjectId
      ) {
        await loadRef.current(selectedVideoIdRef.current);
        await onProjectMutated();
      }
    }
  };

  const handleUploadStill = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || !selectedShot || !activeProject || uploadingStill) return;
    if (file.size > MAX_UPLOAD_BYTES) {
      setError(`File "${file.name}" exceeds the 48 MiB upload limit.`);
      return;
    }
    const targetProjectId = activeProject.id;
    setUploadingStill(true);
    setError(null);
    setNotice(null);
    try {
      const b64 = await fileToBase64(file);
      const uploaded = await api.importMediaBase64(
        file.name,
        b64,
        targetProjectId,
      );
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      await api.setShotStill(selectedShot.id, uploaded.id);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNotice(
        `Uploaded storyboard still for Shot #${selectedShot.shot_number}.`,
      );
      await loadRef.current(selectedVideoIdRef.current);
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
      if (mountedRef.current) setUploadingStill(false);
    }
  };

  const handleRenderAnimatic = async () => {
    if (!detail || !activeProject || renderingAnimatic) return;
    const targetProjectId = activeProject.id;
    setRenderingAnimatic(true);
    setError(null);
    setNotice(null);
    try {
      const anim = await api.renderVideoAnimatic(detail.video.id);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== targetProjectId
      ) {
        return;
      }
      setNotice(
        `Compiled timed Animatic "${anim.filename}" (${((anim.duration_ms ?? 0) / 1000).toFixed(1)}s, ${anim.width}x${anim.height}).`,
      );
      await loadRef.current(selectedVideoIdRef.current ?? detail.video.id);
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
      if (mountedRef.current) setRenderingAnimatic(false);
    }
  };

  const toggleLinkedElement = (elemId: string) => {
    // Someone taken out of the shot is not blocked in it either.
    const unlinked = linkedElementIds.includes(elemId)
      ? elements.find((el) => el.id === elemId)
      : undefined;
    if (unlinked?.kind === "character") {
      const name = unlinked.name.toLowerCase();
      setBlocking((prev) => ({
        ...prev,
        subjects: prev.subjects.filter((s) => s.name.toLowerCase() !== name),
      }));
    }
    setLinkedElementIds((prev) =>
      prev.includes(elemId)
        ? prev.filter((id) => id !== elemId)
        : [...prev, elemId],
    );
  };

  if (!activeProject) {
    return (
      <div className="rm-card rounded-2xl p-10 text-center">
        <h1 className="text-xl font-semibold">Storyboard</h1>
        <p
          className="mt-2 text-sm"
          style={{ color: "var(--rm-text-secondary)" }}
        >
          Select or create a Project in Studio first to storyboard shots.
        </p>
      </div>
    );
  }

  return (
    <div data-testid="storyboard-room" className="space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Storyboard</h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Compose shot framing, generate reference-aware storyboard stills,
            and preview pacing as a timed FFmpeg Animatic.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {videos.length > 0 && (
            <select
              value={selectedVideoId ?? ""}
              onChange={(e) => void loadStoryboard(e.target.value)}
              data-testid="storyboard-video-select"
              className="rounded-xl px-3 py-2 text-xs outline-none"
              style={{
                background: "var(--rm-surface)",
                border: "1px solid var(--rm-hairline-strong)",
                color: "var(--rm-text)",
              }}
            >
              {videos.map((v) => (
                <option key={v.id} value={v.id}>
                  Ep {v.episode_number}: {v.title} ({v.storyboarded_shot_count}/
                  {v.shot_count})
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            disabled={!detail || detail.shots.length === 0 || isGenerating}
            data-testid="generate-all-stills-btn"
            onClick={() => void handleGenerateAllMissing()}
            className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-medium disabled:opacity-40"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          >
            <Sparkles className="h-3.5 w-3.5" />
            {generatingBatch && batchProgress
              ? `Generating ${batchProgress.done}/${batchProgress.total}...`
              : generatingBatch
                ? "Generating Stills..."
                : "Generate All Stills"}
          </button>
          <button
            type="button"
            disabled={!detail || detail.shots.length === 0 || renderingAnimatic}
            data-testid="render-animatic-btn"
            onClick={() => void handleRenderAnimatic()}
            className="flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            <Film className="h-3.5 w-3.5" />
            {renderingAnimatic ? "Compiling Animatic..." : "Render Animatic"}
          </button>
        </div>
      </div>

      <CastNotice
        videoId={detail?.video.id ?? null}
        refreshKey={detail}
        onOpenStudio={() => onNavigate("character-studio")}
      />

      {error && (
        <div
          role="alert"
          data-testid="storyboard-error"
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
          data-testid="storyboard-notice"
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

      {/* Playable Animatic Cinema Strip */}
      {detail?.video.animatic_blob_sha256 && (
        <section
          data-testid="animatic-player-card"
          className="rm-card grid items-center gap-4 rounded-2xl p-4 lg:grid-cols-12"
        >
          <div className="lg:col-span-5">
            <video
              key={detail.video.animatic_blob_sha256}
              src={blobMediaUrl(detail.video.animatic_blob_sha256)}
              controls
              preload="metadata"
              data-testid="animatic-video"
              className="aspect-video w-full rounded-xl bg-black"
            />
          </div>
          <div className="space-y-2 lg:col-span-7">
            <div
              className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider"
              style={{ color: "var(--rm-accent)" }}
            >
              <Clapperboard className="h-3.5 w-3.5" />
              Timed Animatic Preview
            </div>
            <h2 className="text-base font-semibold">
              {detail.video.title} — Storyboard Reel
            </h2>
            <p
              className="text-xs"
              style={{ color: "var(--rm-text-secondary)" }}
            >
              Compiled deterministically from {detail.shots.length} shots at{" "}
              {detail.video.fps_den > 1
                ? (detail.video.fps_num / detail.video.fps_den).toFixed(2)
                : detail.video.fps_num}{" "}
              fps ({detail.video.width}×{detail.video.height}). Adjust shot
              durations below and re-render anytime before generating paid video
              takes.
            </p>
          </div>
        </section>
      )}

      {loading && !detail ? (
        <div
          className="rm-card rounded-2xl p-10 text-center text-sm"
          style={{ color: "var(--rm-text-muted)" }}
        >
          Loading storyboard shots...
        </div>
      ) : !detail || detail.shots.length === 0 ? (
        <div
          className="rm-card rounded-2xl p-10 text-center text-sm"
          style={{ color: "var(--rm-text-muted)" }}
        >
          No shots yet for this project. Open <strong>Writer&apos;s Room</strong>{" "}
          to upload or load a screenplay and extract your shot list.
        </div>
      ) : (
        <div className="grid gap-6 lg:grid-cols-12">
          {/* Shot Cards Grid */}
          <div className="space-y-5 lg:col-span-7">
            {detail.scenes.map((scene) => {
              const sceneShots = detail.shots.filter(
                (s) => s.scene_id === scene.id,
              );
              return (
                <section key={scene.id} className="space-y-3">
                  <div
                    className="text-xs font-semibold uppercase tracking-wider"
                    style={{ color: "var(--rm-text-muted)" }}
                  >
                    Scene {scene.scene_number} · {scene.heading}
                  </div>
                  <div className="grid gap-3 sm:grid-cols-2">
                    {sceneShots.map((shot) => {
                      const active = selectedShot?.id === shot.id;
                      return (
                        <button
                          key={shot.id}
                          type="button"
                          data-testid={`shot-card-${shot.shot_number}`}
                          onClick={() => setSelectedShotId(shot.id)}
                          className="rm-card overflow-hidden rounded-2xl text-left"
                          style={{
                            borderColor: active
                              ? "var(--rm-accent)"
                              : "var(--rm-hairline)",
                          }}
                        >
                          <div className="relative aspect-video w-full bg-black/50">
                            {shot.still_blob_sha256 ? (
                              <img
                                src={blobMediaUrl(shot.still_blob_sha256)}
                                alt={shot.title}
                                data-testid={`shot-still-img-${shot.shot_number}`}
                                className="h-full w-full object-cover"
                              />
                            ) : (
                              <div
                                className="flex h-full flex-col items-center justify-center gap-1 text-xs"
                                style={{ color: "var(--rm-text-muted)" }}
                              >
                                <ImageIcon className="h-5 w-5 opacity-50" />
                                <span>No still yet</span>
                              </div>
                            )}
                            <span className="absolute left-2 top-2 rounded-md bg-black/70 px-2 py-0.5 font-mono text-[10px] font-semibold text-white">
                              #{shot.shot_number} ·{" "}
                              {(shot.duration_ms / 1000).toFixed(1)}s
                            </span>
                            <span className="absolute right-2 top-2 rounded-md bg-black/70 px-2 py-0.5 text-[10px] text-white">
                              {shot.framing}
                            </span>
                          </div>
                          <div className="p-3">
                            <div className="truncate text-xs font-semibold">
                              {shot.title}
                            </div>
                            <p
                              className="mt-0.5 line-clamp-2 text-[11px]"
                              style={{ color: "var(--rm-text-secondary)" }}
                            >
                              {shot.dialogue_line
                                ? `${shot.dialogue_speaker}: "${shot.dialogue_line}"`
                                : shot.description}
                            </p>
                          </div>
                        </button>
                      );
                    })}
                  </div>
                </section>
              );
            })}
          </div>

          {/* Shot Inspector */}
          <div className="lg:col-span-5">
            {selectedShot && (
              <div
                data-testid="shot-inspector"
                className="rm-card sticky top-4 max-h-[calc(100vh-2rem)] space-y-4 overflow-y-auto rounded-2xl p-5"
              >
                <div className="flex items-center justify-between gap-2">
                  <div>
                    <div
                      className="text-[11px] font-semibold uppercase tracking-wider"
                      style={{ color: "var(--rm-accent)" }}
                    >
                      Shot #{selectedShot.shot_number} Inspector
                    </div>
                    <h2 className="text-base font-semibold">
                      {selectedShot.title}
                    </h2>
                  </div>
                  <div className="flex gap-1.5">
                    <button
                      type="button"
                      disabled={isGenerating}
                      data-testid="generate-shot-still-btn"
                      onClick={() => void handleGenerateShotStill(selectedShot)}
                      className="flex items-center gap-1 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-40"
                      style={{
                        background: "var(--rm-accent)",
                        color: "var(--rm-accent-ink)",
                      }}
                    >
                      <Sparkles className="h-3.5 w-3.5" />
                      {generatingShotId === selectedShot.id
                        ? "Rendering..."
                        : "Generate Still"}
                    </button>
                    <input
                      ref={stillInputRef}
                      type="file"
                      accept="image/*"
                      onChange={handleUploadStill}
                      className="hidden"
                    />
                    <button
                      type="button"
                      disabled={uploadingStill}
                      onClick={() => stillInputRef.current?.click()}
                      className="rounded-xl px-2.5 py-1.5 text-xs disabled:opacity-40"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                      title="Upload storyboard still"
                    >
                      <Upload className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>

                <div className="space-y-3">
                  <input
                    type="text"
                    value={title}
                    onChange={(e) => setTitle(e.target.value)}
                    data-testid="shot-title-input"
                    className="w-full rounded-xl px-3 py-2 text-xs font-medium outline-none"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  />
                  <textarea
                    rows={2}
                    value={description}
                    onChange={(e) => setDescription(e.target.value)}
                    placeholder="Visual action beat..."
                    className="w-full resize-none rounded-xl px-3 py-2 text-xs outline-none"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  />

                  <div className="grid grid-cols-2 gap-2.5">
                    <label className="space-y-1">
                      <span
                        className="text-[10px] uppercase"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        Framing
                      </span>
                      <select
                        value={framing}
                        onChange={(e) => setFraming(e.target.value)}
                        className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      >
                        {FRAMINGS.map((f) => (
                          <option key={f} value={f}>
                            {f}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="space-y-1">
                      <span
                        className="text-[10px] uppercase"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        Camera Motion
                      </span>
                      <select
                        value={cameraMovement}
                        onChange={(e) => setCameraMovement(e.target.value)}
                        className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      >
                        {MOVEMENTS.map((m) => (
                          <option key={m} value={m}>
                            {m}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="space-y-1">
                      <span
                        className="text-[10px] uppercase"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        Lens (mm)
                      </span>
                      <input
                        type="number"
                        min={12}
                        max={200}
                        value={lensMmInput}
                        onChange={(e) => setLensMmInput(e.target.value)}
                        className="w-full rounded-lg px-2.5 py-1.5 font-mono text-xs outline-none"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      />
                    </label>
                    <label className="space-y-1">
                      <span
                        className="text-[10px] uppercase"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        Duration (ms)
                      </span>
                      <input
                        type="number"
                        step={250}
                        min={500}
                        max={30000}
                        value={durationMsInput}
                        onChange={(e) => setDurationMsInput(e.target.value)}
                        data-testid="shot-duration-input"
                        className="w-full rounded-lg px-2.5 py-1.5 font-mono text-xs outline-none"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      />
                    </label>
                  </div>

                  <div className="grid grid-cols-3 gap-2">
                    <input
                      type="text"
                      value={dialogueSpeaker}
                      onChange={(e) => setDialogueSpeaker(e.target.value)}
                      placeholder="Speaker"
                      className="rounded-lg px-2.5 py-1.5 text-xs outline-none"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                    />
                    <input
                      type="text"
                      value={dialogueLine}
                      onChange={(e) => setDialogueLine(e.target.value)}
                      placeholder="Dialogue line..."
                      className="col-span-2 rounded-lg px-2.5 py-1.5 text-xs outline-none"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                    />
                  </div>

                  <input
                    type="text"
                    value={lightingNote}
                    onChange={(e) => setLightingNote(e.target.value)}
                    placeholder="Optional shot-level lighting note..."
                    className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  />

                  {/* Linked Cast & Locations */}
                  {elements.length > 0 && (
                    <div className="space-y-1.5">
                      <span
                        className="text-[10px] font-semibold uppercase tracking-wider"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        Linked Cast &amp; World References
                      </span>
                      <div className="flex flex-wrap gap-1.5">
                        {elements.map((el) => {
                          const linked = linkedElementIds.includes(el.id);
                          return (
                            <button
                              key={el.id}
                              type="button"
                              onClick={() => toggleLinkedElement(el.id)}
                              className="rounded-lg px-2.5 py-1 text-[11px] font-medium"
                              style={{
                                background: linked
                                  ? "var(--rm-accent-soft)"
                                  : "var(--rm-elevated)",
                                border: linked
                                  ? "1px solid var(--rm-accent)"
                                  : "1px solid var(--rm-hairline)",
                                color: linked
                                  ? "var(--rm-accent)"
                                  : "var(--rm-text-secondary)",
                              }}
                            >
                              {el.name} (v{el.current_revision})
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  )}

                  <BlockingEditor
                    sceneLabel={`Scene ${selectedScene?.scene_number ?? 1}`}
                    staging={stagingDraft}
                    stagingChanged={stagingChanged}
                    onStagingChange={setStagingDraft}
                    blocking={blocking}
                    onChange={setBlocking}
                    castNames={linkedCastNames}
                  />

                  <button
                    type="button"
                    disabled={savingShot}
                    data-testid="save-shot-btn"
                    onClick={() => void handleSaveShot()}
                    className="flex w-full items-center justify-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  >
                    <Save className="h-3.5 w-3.5" />
                    {savingShot ? "Saving..." : "Save Shot Specs"}
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
