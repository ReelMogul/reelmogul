// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Clapperboard,
  Mic,
  RefreshCw,
  Sparkles,
  Star,
  Upload,
  Video as VideoIcon,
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
  CostEstimate,
  Project,
  Shot,
  Take,
  TakeProblem,
  Video,
  VideoDetail,
} from "../api/types";
import { CastNotice } from "../components/character/CastNotice";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import { takeProblemWords } from "../lib/takeProblem";
import { blobMediaUrl, fileToBase64 } from "../lib/mediaUrl";
import type { RoomId } from "../lib/rooms";

interface DirectorsRoomProps {
  activeProject: Project | null;
  onNavigate: (room: RoomId) => void;
  onProjectMutated: () => Promise<void>;
  refreshNonce: number;
}

const MAX_UPLOAD_BYTES = 48 * 1024 * 1024;

function formatUsd(cents: number): string {
  return `$${(cents / 100).toFixed(2)}`;
}

export function DirectorsRoom({
  activeProject,
  onNavigate,
  onProjectMutated,
  refreshNonce,
}: DirectorsRoomProps) {
  const [videos, setVideos] = useState<Video[]>([]);
  const [selectedVideoId, setSelectedVideoId] = useState<string | null>(null);
  const [detail, setDetail] = useState<VideoDetail | null>(null);
  const [takes, setTakes] = useState<Take[]>([]);
  // Shots whose latest video take failed: said on the shot, not left to
  // be found as a held frame in the cut.
  const [takeProblems, setTakeProblems] = useState<TakeProblem[]>([]);
  const [batchEstimate, setBatchEstimate] = useState<CostEstimate | null>(null);
  const [loading, setLoading] = useState(true);

  const [busyShotId, setBusyShotId] = useState<string | null>(null);
  const [busyBatch, setBusyBatch] = useState(false);
  const [selectingTakeId, setSelectingTakeId] = useState<string | null>(null);
  const [batchProgress, setBatchProgress] = useState<{
    done: number;
    total: number;
  } | null>(null);
  const [uploadTargetShotId, setUploadTargetShotId] = useState<string | null>(
    null,
  );
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const uploadInputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const activeProjectId = activeProject?.id ?? null;
  const activeProjectIdRef = useRef<string | null>(activeProjectId);
  activeProjectIdRef.current = activeProjectId;
  const selectedVideoIdRef = useRef<string | null>(selectedVideoId);
  selectedVideoIdRef.current = selectedVideoId;

  const isBusy = busyBatch || busyShotId !== null || selectingTakeId !== null;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadRoom = useCallback(
    async (explicitVideoId?: string | null) => {
      if (!activeProjectId) {
        setVideos([]);
        setSelectedVideoId(null);
        setDetail(null);
        setTakes([]);
        setTakeProblems([]);
        setBatchEstimate(null);
        setLoading(false);
        return;
      }
      const seq = ++loadSeqRef.current;
      const pid = activeProjectId;
      setLoading(true);
      try {
        const vidList = await api.listVideos(pid);
        if (
          !mountedRef.current ||
          seq !== loadSeqRef.current ||
          activeProjectIdRef.current !== pid
        ) {
          return;
        }
        setVideos(vidList);
        const targetVid =
          explicitVideoId && vidList.some((v) => v.id === explicitVideoId)
            ? explicitVideoId
            : selectedVideoIdRef.current &&
                vidList.some((v) => v.id === selectedVideoIdRef.current)
              ? selectedVideoIdRef.current
              : (vidList[0]?.id ?? null);
        setSelectedVideoId(targetVid);

        if (targetVid) {
          const [d, tList, problems] = await Promise.all([
            api.getVideoDetail(targetVid),
            api.listVideoTakes(targetVid),
            api.listTakeProblems(targetVid),
          ]);
          if (
            !mountedRef.current ||
            seq !== loadSeqRef.current ||
            activeProjectIdRef.current !== pid
          ) {
            return;
          }
          setDetail(d);
          setTakes(tList);
          setTakeProblems(problems);

          const missingCount = d.shots.filter(
            (sh) =>
              !tList.some(
                (t) =>
                  t.shot_id === sh.id && t.modality === "video" && t.is_selected,
              ),
          ).length;
          const est = await api.estimateJobCost(
            "video",
            Math.max(1, missingCount),
            2.5,
          );
          if (
            !mountedRef.current ||
            seq !== loadSeqRef.current ||
            activeProjectIdRef.current !== pid
          ) {
            return;
          }
          setBatchEstimate(est);
        } else {
          setDetail(null);
          setTakes([]);
          setTakeProblems([]);
          setBatchEstimate(null);
        }
        setError(null);
      } catch (err) {
        if (
          !mountedRef.current ||
          seq !== loadSeqRef.current ||
          activeProjectIdRef.current !== pid
        ) {
          return;
        }
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        if (mountedRef.current && seq === loadSeqRef.current) {
          setLoading(false);
        }
      }
    },
    [activeProjectId],
  );

  const loadRef = useRef(loadRoom);
  loadRef.current = loadRoom;

  useEffect(() => {
    setDetail(null);
    setTakes([]);
    setTakeProblems([]);
    setSelectedVideoId(null);
    setNotice(null);
    setError(null);
    void loadRoom(null);
  }, [activeProjectId, loadRoom]);

  useEffect(() => {
    if (refreshNonce > 0) {
      void loadRef.current(selectedVideoIdRef.current);
    }
  }, [refreshNonce]);

  const handleGenerateShotTake = async (
    shot: Shot,
    modality: "video" | "speech",
  ) => {
    if (!activeProject || isBusy) return;
    const pid = activeProject.id;
    setBusyShotId(shot.id);
    setError(null);
    setNotice(null);
    try {
      const durSecs = Math.max(1, shot.duration_ms / 1000);
      const spend = await authorizeGenerationSpend(modality, 1, durSecs);
      if (!spend.authorized) return;
      const res = await api.generateShotTake(
        shot.id,
        modality,
        spend.confirmPaid,
      );
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setNotice(
        res.take
          ? `Shot #${shot.shot_number}: generated ${modality} Take #${res.take.take_number} and starred as winner.`
          : `Shot #${shot.shot_number}: the ${modality} take is still rendering at the provider. It will appear here when it finishes, even if you close the studio.`,
      );
      await loadRef.current(selectedVideoIdRef.current);
      await onProjectMutated();
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(err instanceof Error ? err.message : String(err));
      // The failure is the shot's to report from now on.
      await loadRef.current(selectedVideoIdRef.current);
    } finally {
      if (mountedRef.current) setBusyShotId(null);
    }
  };

  const handleBatchShoot = async (mode: "missing" | "stale") => {
    if (!detail || !activeProject || isBusy) return;
    const targets = detail.shots.filter((sh) => {
      const vidTakes = takes.filter(
        (t) => t.shot_id === sh.id && t.modality === "video",
      );
      if (mode === "missing") {
        return vidTakes.length === 0;
      }
      const selectedTake = vidTakes.find((t) => t.is_selected);
      return sh.is_stale || Boolean(selectedTake?.is_stale);
    });
    if (targets.length === 0) {
      setNotice(
        mode === "missing"
          ? "Every shot already has a selected video take."
          : "No stale shots need regeneration.",
      );
      return;
    }

    const pid = activeProject.id;
    setBusyBatch(true);
    setBatchProgress({ done: 0, total: targets.length });
    setError(null);
    setNotice(null);
    let succeeded = 0;
    try {
      const avgSecs =
        targets.reduce((acc, s) => acc + s.duration_ms, 0) /
        targets.length /
        1000;
      const spend = await authorizeGenerationSpend(
        "video",
        targets.length,
        Math.max(1, avgSecs),
      );
      if (!spend.authorized) return;

      for (const shot of targets) {
        if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
        setBusyShotId(shot.id);
        await api.generateShotTake(shot.id, "video", spend.confirmPaid);
        succeeded += 1;
        if (mountedRef.current) {
          setBatchProgress({ done: succeeded, total: targets.length });
        }
      }
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setNotice(
        `Shot ${succeeded} ${mode === "stale" ? "stale " : ""}video take(s). Ready for Screening Room.`,
      );
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(
        `${err instanceof Error ? err.message : String(err)}${succeeded > 0 ? ` (${succeeded}/${targets.length} saved)` : ""}`,
      );
    } finally {
      if (mountedRef.current) {
        setBusyBatch(false);
        setBusyShotId(null);
        setBatchProgress(null);
      }
      if (
        succeeded > 0 &&
        mountedRef.current &&
        activeProjectIdRef.current === pid
      ) {
        await loadRef.current(selectedVideoIdRef.current);
        await onProjectMutated();
      }
    }
  };

  const handleSyncChange = async (shot: Shot, strategy: string) => {
    setError(null);
    try {
      await api.updateShot({
        shotId: shot.id,
        title: shot.title,
        description: shot.description,
        dialogueSpeaker: shot.dialogue_speaker,
        dialogueLine: shot.dialogue_line,
        framing: shot.framing,
        cameraMovement: shot.camera_movement,
        lensMm: shot.lens_mm,
        lightingNote: shot.lighting_note,
        durationMs: shot.duration_ms,
        linkedElementIds: shot.linked_element_ids,
        linkedCollectionIds: shot.linked_collection_ids,
        syncStrategy: strategy,
      });
      await loadRef.current(selectedVideoIdRef.current);
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleTakeAudio = async (take: Take, useAudio: boolean) => {
    setError(null);
    try {
      await api.setTakeUseAudio(take.id, useAudio);
      await loadRef.current(selectedVideoIdRef.current);
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSelectTake = async (take: Take) => {
    if (!activeProject || isBusy) return;
    const pid = activeProject.id;
    setSelectingTakeId(take.id);
    setError(null);
    setNotice(null);
    try {
      await api.selectTake(take.id);
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setNotice(
        `Starred ${take.modality} Take #${take.take_number} as active winner (re-assemble in Screening Room for free).`,
      );
      await loadRef.current(selectedVideoIdRef.current);
      await onProjectMutated();
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setSelectingTakeId(null);
    }
  };

  const handleUploadTake = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    const shotId = uploadTargetShotId;
    setUploadTargetShotId(null);
    if (!file || !shotId || !activeProject) return;
    if (file.size > MAX_UPLOAD_BYTES) {
      setError(`File "${file.name}" exceeds the 48 MiB upload limit.`);
      return;
    }
    const pid = activeProject.id;
    setBusyShotId(shotId);
    setError(null);
    setNotice(null);
    try {
      const b64 = await fileToBase64(file);
      const uploaded = await api.importMediaBase64(file.name, b64, pid);
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      const modality = uploaded.kind === "audio" ? "speech" : "video";
      const created = await api.createTake(
        shotId,
        modality,
        uploaded.id,
        `Uploaded ${file.name}`,
        true,
      );
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setNotice(
        `Uploaded ${modality} Take #${created.take_number} ("${file.name}").`,
      );
      await loadRef.current(selectedVideoIdRef.current);
      await onProjectMutated();
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setBusyShotId(null);
    }
  };

  if (!activeProject) {
    return (
      <div className="rm-card rounded-2xl p-10 text-center">
        <h1 className="text-xl font-semibold">Director&apos;s Room</h1>
        <p
          className="mt-2 text-sm"
          style={{ color: "var(--rm-text-secondary)" }}
        >
          Select or create a Project in Studio first to shoot and compare takes.
        </p>
      </div>
    );
  }

  const missingVideoCount =
    detail?.shots.filter(
      (sh) => !takes.some((t) => t.shot_id === sh.id && t.modality === "video"),
    ).length ?? 0;

  const staleShotCount =
    detail?.shots.filter((sh) => {
      const selectedVideo = takes.find(
        (t) => t.shot_id === sh.id && t.modality === "video" && t.is_selected,
      );
      return sh.is_stale || Boolean(selectedVideo?.is_stale);
    }).length ?? 0;

  return (
    <div data-testid="directors-room" className="space-y-6">
      <input
        ref={uploadInputRef}
        type="file"
        accept="video/*,audio/*"
        onChange={handleUploadTake}
        className="hidden"
      />

      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Director&apos;s Room
          </h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Shoot budgeted motion &amp; dialogue takes, compare candidate takes
            side-by-side, star winners, and re-shoot only stale shots.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {videos.length > 0 && (
            <select
              value={selectedVideoId ?? ""}
              disabled={isBusy}
              aria-label="Select episode"
              onChange={(e) => void loadRoom(e.target.value)}
              data-testid="directors-video-select"
              className="rounded-xl px-3 py-2 text-xs outline-none disabled:opacity-40"
              style={{
                background: "var(--rm-surface)",
                border: "1px solid var(--rm-hairline-strong)",
                color: "var(--rm-text)",
              }}
            >
              {videos.map((v) => (
                <option key={v.id} value={v.id}>
                  Ep {v.episode_number}: {v.title} ({v.shot_count} shots)
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            data-testid="goto-screening-btn"
            onClick={() => onNavigate("screening-room")}
            className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold"
            style={{
              background: "var(--rm-accent-soft)",
              color: "var(--rm-accent)",
            }}
          >
            Screening Room
            <ArrowRight className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <CastNotice
        videoId={detail?.video.id ?? null}
        refreshKey={detail}
        onOpenStudio={() => onNavigate("character-studio")}
      />

      {/* Budget Authorization & Batch Shoot Bar */}
      {detail && detail.shots.length > 0 && (
        <section
          data-testid="batch-shoot-bar"
          className="rm-card flex flex-wrap items-center justify-between gap-4 rounded-2xl p-4"
        >
          <div className="space-y-1">
            <div
              className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider"
              style={{ color: "var(--rm-accent)" }}
            >
              <Clapperboard className="h-3.5 w-3.5" />
              Upfront Budget &amp; Selective Shoot Control
            </div>
            <div className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
              {missingVideoCount > 0 ? (
                <>
                  <strong>{missingVideoCount}</strong> shot(s) missing video
                  takes · Estimated batch cost:{" "}
                  <strong className="font-mono">
                    {batchEstimate
                      ? formatUsd(batchEstimate.estimated_cost_cents)
                      : "$0.00"}
                  </strong>
                  {batchEstimate && (
                    <>
                      {" "}
                      · Remaining cap:{" "}
                      <span className="font-mono">
                        {formatUsd(batchEstimate.remaining_budget_cents)}
                      </span>
                    </>
                  )}
                </>
              ) : (
                <>
                  All <strong>{detail.shots.length}</strong> shot(s) have
                  selected video takes.
                  {staleShotCount > 0 && (
                    <span style={{ color: "var(--rm-accent)" }}>
                      {" "}
                      · {staleShotCount} stale shot(s) can be re-shot
                      selectively without re-paying fresh shots.
                    </span>
                  )}
                </>
              )}
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {staleShotCount > 0 && (
              <button
                type="button"
                disabled={isBusy}
                data-testid="reshoot-stale-btn"
                onClick={() => void handleBatchShoot("stale")}
                className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold disabled:opacity-40"
                style={{
                  background: "rgba(245, 158, 11, 0.16)",
                  border: "1px solid rgba(245, 158, 11, 0.45)",
                  color: "var(--rm-accent)",
                }}
              >
                <RefreshCw className="h-3.5 w-3.5" />
                Re-shoot {staleShotCount} Stale Only
              </button>
            )}
            <button
              type="button"
              disabled={isBusy || missingVideoCount === 0}
              data-testid="shoot-missing-takes-btn"
              onClick={() => void handleBatchShoot("missing")}
              className="flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
              style={{
                background: "var(--rm-accent)",
                color: "var(--rm-accent-ink)",
              }}
            >
              <Sparkles className="h-3.5 w-3.5" />
              {busyBatch && batchProgress
                ? `Shooting ${batchProgress.done}/${batchProgress.total}...`
                : `Shoot Missing Video (${missingVideoCount})`}
            </button>
          </div>
        </section>
      )}

      {error && (
        <div
          role="alert"
          data-testid="directors-error"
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
          data-testid="directors-notice"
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

      {loading && !detail ? (
        <div
          className="rm-card rounded-2xl p-10 text-center text-sm"
          style={{ color: "var(--rm-text-muted)" }}
        >
          Loading shots &amp; takes...
        </div>
      ) : !detail || detail.shots.length === 0 ? (
        <div
          className="rm-card rounded-2xl p-10 text-center text-sm"
          style={{ color: "var(--rm-text-muted)" }}
        >
          No shots yet for this project. Extract scenes &amp; shots in{" "}
          <strong>Writer&apos;s Room</strong> first.
        </div>
      ) : (
        <div className="space-y-5">
          {detail.shots.map((shot) => {
            const shotVideoTakes = takes.filter(
              (t) => t.shot_id === shot.id && t.modality === "video",
            );
            const shotSpeechTakes = takes.filter(
              (t) => t.shot_id === shot.id && t.modality === "speech",
            );
            const selectedVideoTake = shotVideoTakes.find((t) => t.is_selected);
            const problem = takeProblems.find((p) => p.shot_id === shot.id);
            const problemWords = problem ? takeProblemWords(problem) : null;
            const hasStale =
              shot.is_stale || Boolean(selectedVideoTake?.is_stale);
            const staleReason =
              shot.stale_reason ??
              (selectedVideoTake?.is_stale
                ? selectedVideoTake.stale_reason
                : null);

            return (
              <section
                key={shot.id}
                data-testid={`director-shot-${shot.shot_number}`}
                className="rm-card space-y-4 rounded-2xl p-5"
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className="rounded-md px-2 py-0.5 font-mono text-[11px] font-semibold"
                        style={{
                          background: "var(--rm-elevated)",
                          color: "var(--rm-text)",
                        }}
                      >
                        Shot #{shot.shot_number}
                      </span>
                      <h2 className="text-sm font-semibold">{shot.title}</h2>
                      <span
                        className="font-mono text-[11px]"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        {shot.framing} · {shot.lens_mm}mm ·{" "}
                        {(shot.duration_ms / 1000).toFixed(1)}s
                      </span>
                      {hasStale && (
                        <span
                          data-testid={`shot-stale-badge-${shot.shot_number}`}
                          className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                          style={{
                            background: "rgba(245, 158, 11, 0.16)",
                            color: "var(--rm-accent)",
                          }}
                        >
                          <AlertTriangle className="h-3 w-3" />
                          Stale{staleReason ? `: ${staleReason}` : ""}
                        </span>
                      )}
                    </div>
                    <p
                      className="text-xs"
                      style={{ color: "var(--rm-text-secondary)" }}
                    >
                      {shot.dialogue_line
                        ? `${shot.dialogue_speaker || "Dialogue"}: "${shot.dialogue_line}"`
                        : shot.description}
                    </p>
                    {shot.dialogue_line && (
                      <label className="mt-1.5 flex items-center gap-2 text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
                        Line is
                        <select
                          data-testid={`shot-sync-${shot.shot_number}`}
                          value={shot.sync_strategy === "joint" ? "joint" : "split"}
                          disabled={isBusy}
                          onChange={(e) => void handleSyncChange(shot, e.target.value)}
                          className="rm-focus rounded-md px-1.5 py-0.5 text-[11px]"
                          style={{
                            background: "var(--rm-elevated)",
                            border: "1px solid var(--rm-hairline-strong)",
                            color: "var(--rm-text)",
                          }}
                          title="In the cast voice: the line comes from the character's cast voice, the same in every shot, and the take carries ambience only. By the video model: the model performs the line with lip sync, in a voice it picks for that take."
                        >
                          <option value="split">in the cast voice</option>
                          <option value="joint">spoken by the video model</option>
                        </select>
                      </label>
                    )}
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      disabled={isBusy}
                      data-testid={`shoot-video-shot-${shot.shot_number}`}
                      onClick={() => void handleGenerateShotTake(shot, "video")}
                      className="flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-40"
                      style={{
                        background: "var(--rm-accent)",
                        color: "var(--rm-accent-ink)",
                      }}
                    >
                      <VideoIcon className="h-3.5 w-3.5" />
                      {busyShotId === shot.id
                        ? "Shooting..."
                        : shotVideoTakes.length > 0
                          ? "Shoot New Video Take"
                          : "Shoot Video Take"}
                    </button>
                    <button
                      type="button"
                      disabled={isBusy}
                      data-testid={`shoot-speech-shot-${shot.shot_number}`}
                      onClick={() =>
                        void handleGenerateShotTake(shot, "speech")
                      }
                      className="flex items-center gap-1 rounded-xl px-3 py-1.5 text-xs font-medium disabled:opacity-40"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                    >
                      <Mic className="h-3.5 w-3.5" />
                      Dialogue Take
                    </button>
                    <button
                      type="button"
                      disabled={isBusy}
                      onClick={() => {
                        setUploadTargetShotId(shot.id);
                        uploadInputRef.current?.click();
                      }}
                      className="rounded-xl px-2.5 py-1.5 text-xs disabled:opacity-40"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                      aria-label={`Upload custom video or audio take for Shot #${shot.shot_number}`}
                      title="Upload custom video or audio take"
                    >
                      <Upload className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>

                {problem && problemWords && (
                  <div
                    role="note"
                    data-testid={`take-problem-${shot.shot_number}`}
                    data-refused={problem.refused ? "yes" : "no"}
                    className="flex flex-wrap items-start justify-between gap-x-6 gap-y-3 rounded-xl px-4 py-3"
                    style={{
                      background: "rgba(245, 158, 11, 0.10)",
                      border: "1px solid rgba(245, 158, 11, 0.35)",
                    }}
                  >
                    <div className="max-w-prose space-y-1 text-xs">
                      <p className="flex items-center gap-1.5 font-semibold" style={{ color: "var(--rm-accent)" }}>
                        <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                        {problemWords.headline}
                      </p>
                      <p style={{ color: "var(--rm-text-secondary)" }}>{problemWords.detail}</p>
                    </div>
                    <button
                      type="button"
                      data-testid={`take-problem-reshoot-${shot.shot_number}`}
                      disabled={isBusy}
                      onClick={() => void handleGenerateShotTake(shot, "video")}
                      className="rm-focus shrink-0 rounded-xl px-3 py-2 text-xs font-semibold disabled:opacity-50"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                    >
                      {busyShotId === shot.id ? "Shooting…" : "Shoot again"}
                    </button>
                  </div>
                )}

                {/* Side-by-Side Video Takes Comparison */}
                {shotVideoTakes.length > 0 ? (
                  <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                    {shotVideoTakes.map((take) => (
                      <div
                        key={take.id}
                        data-testid={`video-take-card-${shot.shot_number}-${take.take_number}`}
                        className="overflow-hidden rounded-xl"
                        style={{
                          background: "var(--rm-elevated)",
                          border: take.is_selected
                            ? "1.5px solid var(--rm-accent)"
                            : "1px solid var(--rm-hairline)",
                        }}
                      >
                        <video
                          key={take.blob_sha256}
                          src={blobMediaUrl(take.blob_sha256)}
                          controls
                          preload="metadata"
                          className="aspect-video w-full bg-black"
                        />
                        <div className="flex items-center justify-between gap-2 p-2.5">
                          <div>
                            <div className="flex items-center gap-1.5 text-xs font-semibold">
                              <span>Take #{take.take_number}</span>
                              {take.is_stale && (
                                <span
                                  data-testid={`take-stale-pill-${shot.shot_number}-${take.take_number}`}
                                  className="rounded px-1.5 py-0.5 text-[10px]"
                                  style={{
                                    background: "rgba(245, 158, 11, 0.16)",
                                    color: "var(--rm-accent)",
                                  }}
                                >
                                  Stale
                                </span>
                              )}
                            </div>
                            <div
                              className="font-mono text-[10px]"
                              style={{ color: "var(--rm-text-muted)" }}
                            >
                              {(take.duration_ms / 1000).toFixed(1)}s
                            </div>
                            {take.has_audio && (
                              <label
                                className="mt-1 flex items-center gap-1.5 text-[11px]"
                                style={{ color: "var(--rm-text-secondary)" }}
                              >
                                <input
                                  type="checkbox"
                                  data-testid={`take-audio-${shot.shot_number}-${take.take_number}`}
                                  checked={take.use_take_audio}
                                  disabled={isBusy}
                                  onChange={(e) => void handleTakeAudio(take, e.target.checked)}
                                />
                                {take.audio_role === "dialogue"
                                  ? "Use its spoken line"
                                  : "Use its ambience"}
                              </label>
                            )}
                          </div>
                          <button
                            type="button"
                            disabled={take.is_selected || isBusy}
                            data-testid={`select-take-${shot.shot_number}-${take.take_number}`}
                            onClick={() => void handleSelectTake(take)}
                            className="flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold disabled:opacity-75"
                            style={{
                              background: take.is_selected
                                ? "var(--rm-accent-soft)"
                                : "var(--rm-surface)",
                              color: take.is_selected
                                ? "var(--rm-accent)"
                                : "var(--rm-text)",
                              border: "1px solid var(--rm-hairline)",
                            }}
                          >
                            <Star
                              className="h-3 w-3"
                              fill={take.is_selected ? "currentColor" : "none"}
                            />
                            {take.is_selected ? "Winner" : "Select"}
                          </button>
                        </div>
                      </div>
                    ))}
                  </div>
                ) : (
                  <div
                    className="rounded-xl px-4 py-3 text-xs"
                    style={{
                      background: "var(--rm-elevated)",
                      color: "var(--rm-text-muted)",
                    }}
                  >
                    No video takes yet. Click <strong>Shoot Video Take</strong>{" "}
                    above (anchored on your storyboard still &amp; locked Cast
                    references).
                  </div>
                )}

                {/* Speech / Dialogue Audio Takes */}
                {shotSpeechTakes.length > 0 && (
                  <div className="space-y-2 pt-1">
                    <div
                      className="text-[10px] font-semibold uppercase tracking-wider"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      Dialogue Audio Takes
                    </div>
                    <div className="grid gap-2 sm:grid-cols-2">
                      {shotSpeechTakes.map((take) => (
                        <div
                          key={take.id}
                          className="flex items-center gap-2 rounded-xl p-2"
                          style={{
                            background: "var(--rm-elevated)",
                            border: take.is_selected
                              ? "1px solid var(--rm-accent)"
                              : "1px solid var(--rm-hairline)",
                          }}
                        >
                          <audio
                            src={blobMediaUrl(take.blob_sha256)}
                            controls
                            preload="metadata"
                            className="h-8 flex-1"
                          />
                          <button
                            type="button"
                            disabled={take.is_selected || isBusy}
                            onClick={() => void handleSelectTake(take)}
                            className="shrink-0 rounded-lg px-2 py-1 text-[10px] font-semibold"
                            style={{
                              background: take.is_selected
                                ? "var(--rm-accent-soft)"
                                : "var(--rm-surface)",
                              color: take.is_selected
                                ? "var(--rm-accent)"
                                : "var(--rm-text)",
                            }}
                          >
                            {take.is_selected
                              ? `★ #${take.take_number}`
                              : `Use #${take.take_number}`}
                          </button>
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </section>
            );
          })}
        </div>
      )}
    </div>
  );
}
