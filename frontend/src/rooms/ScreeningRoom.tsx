// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  AlertTriangle,
  Archive,
  CheckCircle2,
  Download,
  Film,
  Music,
  Save,
  Sliders,
  Sparkles,
  Upload,
  Volume2,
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
  AssemblyConfig,
  Project,
  Take,
  Video,
  VideoDetail,
} from "../api/types";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import { blobMediaUrl, fileToBase64 } from "../lib/mediaUrl";

interface ScreeningRoomProps {
  activeProject: Project | null;
  onOpenDirectorBar: (videoId: string | null, shotId: string | null) => void;
  onProjectMutated: () => Promise<void>;
  onProjectImported: (projectId: string) => Promise<void>;
  refreshNonce: number;
}

const MAX_ARCHIVE_UPLOAD_BYTES = 48 * 1024 * 1024;

function triggerBase64Download(
  filename: string,
  base64: string,
  mimeType: string,
) {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  const blob = new Blob([bytes], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 15_000);
}

export function ScreeningRoom({
  activeProject,
  onOpenDirectorBar,
  onProjectMutated,
  onProjectImported,
  refreshNonce,
}: ScreeningRoomProps) {
  const [videos, setVideos] = useState<Video[]>([]);
  const [selectedVideoId, setSelectedVideoId] = useState<string | null>(null);
  const [detail, setDetail] = useState<VideoDetail | null>(null);
  const [takes, setTakes] = useState<Take[]>([]);
  const [assembly, setAssembly] = useState<AssemblyConfig | null>(null);
  const [selectedShotId, setSelectedShotId] = useState<string | null>(null);

  // Editable mix / transition draft state
  const [transitionKind, setTransitionKind] = useState<"cut" | "crossfade">(
    "cut",
  );
  const [transitionMs, setTransitionMs] = useState(300);
  const [dialogueDb, setDialogueDb] = useState(0);
  const [musicDb, setMusicDb] = useState(-14);
  const [sfxDb, setSfxDb] = useState(-8);

  const [assembling, setAssembling] = useState(false);
  const [savingMix, setSavingMix] = useState(false);
  const [generatingAudio, setGeneratingAudio] = useState<
    "music" | "sfx" | null
  >(null);
  const [exportingArchive, setExportingArchive] = useState(false);
  const [importingArchive, setImportingArchive] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const importInputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const skipNextNoticeResetRef = useRef(false);
  const activeProjectId = activeProject?.id ?? null;
  const activeProjectIdRef = useRef<string | null>(activeProjectId);
  activeProjectIdRef.current = activeProjectId;
  const selectedVideoIdRef = useRef<string | null>(selectedVideoId);
  selectedVideoIdRef.current = selectedVideoId;

  const isTimelineBusy = assembling || savingMix || generatingAudio !== null;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadScreening = useCallback(
    async (explicitVideoId?: string | null) => {
      if (!activeProjectId) {
        setVideos([]);
        setSelectedVideoId(null);
        setDetail(null);
        setTakes([]);
        setAssembly(null);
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
          const [d, tList, asm] = await Promise.all([
            api.getVideoDetail(targetVid),
            api.listVideoTakes(targetVid),
            api.getAssembly(targetVid),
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
          setAssembly(asm);
          setTransitionKind(
            asm.transition_kind === "crossfade" ? "crossfade" : "cut",
          );
          setTransitionMs(asm.transition_ms);
          setDialogueDb(asm.dialogue_gain_db ?? 0);
          setMusicDb(asm.music_gain_db ?? -14);
          setSfxDb(asm.sfx_gain_db ?? -8);
          setSelectedShotId((prev) =>
            prev && d.shots.some((s) => s.id === prev)
              ? prev
              : (d.shots[0]?.id ?? null),
          );
        } else {
          setDetail(null);
          setTakes([]);
          setAssembly(null);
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

  const loadRef = useRef(loadScreening);
  loadRef.current = loadScreening;

  useEffect(() => {
    setDetail(null);
    setTakes([]);
    setAssembly(null);
    setSelectedVideoId(null);
    if (skipNextNoticeResetRef.current) {
      skipNextNoticeResetRef.current = false;
    } else {
      setNotice(null);
    }
    setError(null);
    void loadScreening(null);
  }, [activeProjectId, loadScreening]);

  useEffect(() => {
    if (refreshNonce > 0) {
      void loadRef.current(selectedVideoIdRef.current);
    }
  }, [refreshNonce]);

  const handleSaveMix = async () => {
    if (!assembly || !activeProject || isTimelineBusy) return;
    const pid = activeProject.id;
    const vid = assembly.video_id;
    setSavingMix(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.updateAssembly({
        video_id: vid,
        transition_kind: transitionKind,
        transition_ms: transitionMs,
        dialogue_gain_db: dialogueDb,
        music_gain_db: musicDb,
        sfx_gain_db: sfxDb,
        music_asset_id: assembly.music_asset_id,
        sfx_asset_id: assembly.sfx_asset_id,
      });
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== pid ||
        selectedVideoIdRef.current !== vid
      ) {
        return;
      }
      setAssembly(updated);
      setNotice(
        "Saved transition & audio mix settings. Click Assemble Master Cut to render (free).",
      );
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setSavingMix(false);
    }
  };

  const handleGenerateAudioTrack = async (modality: "music" | "sfx") => {
    if (!detail || !activeProject || isTimelineBusy) return;
    const pid = activeProject.id;
    const vid = detail.video.id;
    setGeneratingAudio(modality);
    setError(null);
    setNotice(null);
    try {
      const spend = await authorizeGenerationSpend(modality, 1, 5.0);
      if (!spend.authorized) return;
      const res = await api.generateVideoAudioTrack(
        vid,
        modality,
        "",
        spend.confirmPaid,
      );
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== pid ||
        selectedVideoIdRef.current !== vid
      ) {
        return;
      }
      setAssembly(res.assembly);
      setNotice(
        `Generated ${modality.toUpperCase()} track and attached to timeline.`,
      );
      await onProjectMutated();
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setGeneratingAudio(null);
    }
  };

  const handleAssembleMaster = async () => {
    if (!detail || !activeProject || isTimelineBusy) return;
    const pid = activeProject.id;
    const vid = detail.video.id;
    setAssembling(true);
    setError(null);
    setNotice(null);
    try {
      // Save any pending mix edits before compiling so the render matches sliders exactly
      if (assembly) {
        await api.updateAssembly({
          video_id: vid,
          transition_kind: transitionKind,
          transition_ms: transitionMs,
          dialogue_gain_db: dialogueDb,
          music_gain_db: musicDb,
          sfx_gain_db: sfxDb,
          music_asset_id: assembly.music_asset_id,
          sfx_asset_id: assembly.sfx_asset_id,
        });
      }
      const res = await api.assembleVideoMaster(vid);
      if (
        !mountedRef.current ||
        activeProjectIdRef.current !== pid ||
        selectedVideoIdRef.current !== vid
      ) {
        return;
      }
      setAssembly(res.assembly);
      setNotice(
        `Assembled unwatermarked Master MP4 "${res.asset.filename}" (${((res.asset.duration_ms ?? 0) / 1000).toFixed(1)}s, ${res.asset.width}x${res.asset.height}).`,
      );
      await loadRef.current(vid);
      await onProjectMutated();
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== pid) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setAssembling(false);
    }
  };

  const handleExportProject = async () => {
    if (!activeProject || exportingArchive) return;
    setExportingArchive(true);
    setError(null);
    setNotice(null);
    try {
      const archive = await api.exportRmProjectBase64(activeProject.id);
      if (!mountedRef.current) return;
      triggerBase64Download(
        archive.filename,
        archive.data_base64,
        "application/zip",
      );
      const kb = Math.max(1, Math.round(Number(archive.byte_size) / 1024));
      setNotice(
        `Exported portable archive "${archive.filename}" (${kb} KB, zero secrets included).`,
      );
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setExportingArchive(false);
    }
  };

  const handleImportProject = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || importingArchive) return;
    if (file.size > MAX_ARCHIVE_UPLOAD_BYTES) {
      setError(`Archive "${file.name}" exceeds the 48 MiB limit.`);
      return;
    }
    setImportingArchive(true);
    setError(null);
    setNotice(null);
    try {
      const b64 = await fileToBase64(file);
      const res = await api.importRmProjectBase64(b64);
      if (!mountedRef.current) return;
      setNotice(
        `Imported "${res.project.name}" (${res.imported_videos} video(s), ${res.imported_shots} shot(s), ${res.imported_takes} take(s), ${res.imported_blobs} verified blob(s)).`,
      );
      skipNextNoticeResetRef.current = true;
      await onProjectImported(res.project.id);
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setImportingArchive(false);
    }
  };

  if (!activeProject) {
    return (
      <div
        data-testid="screening-room"
        className="rm-card space-y-4 rounded-2xl p-10 text-center"
      >
        <input
          ref={importInputRef}
          type="file"
          accept=".rmproject,.zip,application/zip"
          onChange={handleImportProject}
          data-testid="import-rmproject-input"
          className="hidden"
        />
        <h1 className="text-xl font-semibold">Screening Room</h1>
        <p
          className="mx-auto max-w-md text-sm"
          style={{ color: "var(--rm-text-secondary)" }}
        >
          Select or create a Project in Studio to assemble and screen your film,
          or import a portable <code className="font-mono">.rmproject</code>{" "}
          archive directly.
        </p>
        {error && (
          <div
            role="alert"
            className="mx-auto max-w-md rounded-xl px-4 py-2 text-xs"
            style={{
              background: "rgba(239, 68, 68, 0.12)",
              color: "var(--rm-danger)",
            }}
          >
            {error}
          </div>
        )}
        <div>
          <button
            type="button"
            disabled={importingArchive}
            data-testid="import-rmproject-btn"
            onClick={() => importInputRef.current?.click()}
            className="inline-flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            <Upload className="h-3.5 w-3.5" />
            {importingArchive ? "Restoring..." : "Import .rmproject Archive"}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div data-testid="screening-room" className="space-y-6">
      <input
        ref={importInputRef}
        type="file"
        accept=".rmproject,.zip,application/zip"
        onChange={handleImportProject}
        data-testid="import-rmproject-input"
        className="hidden"
      />

      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Screening Room
          </h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Watch your assembled cut, balance Dialogue / Music / SFX levels,
            give Director Notes (⌘K), and export unwatermarked MP4 or portable{" "}
            <code className="font-mono text-xs">.rmproject</code> archives.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {videos.length > 0 && (
            <select
              value={selectedVideoId ?? ""}
              disabled={isTimelineBusy}
              aria-label="Select episode"
              onChange={(e) => void loadScreening(e.target.value)}
              data-testid="screening-video-select"
              className="rounded-xl px-3 py-2 text-xs outline-none disabled:opacity-40"
              style={{
                background: "var(--rm-surface)",
                border: "1px solid var(--rm-hairline-strong)",
                color: "var(--rm-text)",
              }}
            >
              {videos.map((v) => (
                <option key={v.id} value={v.id}>
                  Ep {v.episode_number}: {v.title}
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            data-testid="open-director-bar-btn"
            onClick={() =>
              onOpenDirectorBar(selectedVideoId, selectedShotId)
            }
            className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-medium"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          >
            <Wand2 className="h-3.5 w-3.5" style={{ color: "var(--rm-accent)" }} />
            Director Note (⌘K)
          </button>
          <button
            type="button"
            disabled={!detail || detail.shots.length === 0 || isTimelineBusy}
            data-testid="assemble-master-btn"
            onClick={() => void handleAssembleMaster()}
            className="flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            <Film className="h-3.5 w-3.5" />
            {assembling ? "Assembling Master..." : "Assemble Master Cut"}
          </button>
        </div>
      </div>

      {assembly?.is_stale && (
        <div
          data-testid="assembly-stale-banner"
          className="flex flex-wrap items-center justify-between gap-3 rounded-xl px-4 py-3 text-xs"
          style={{
            background: "rgba(245, 158, 11, 0.14)",
            border: "1px solid rgba(245, 158, 11, 0.35)",
            color: "var(--rm-accent)",
          }}
        >
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 shrink-0" />
            <span>
              <strong>Master cut out of date:</strong>{" "}
              {assembly.stale_reason ??
                "Upstream take or mix changed — re-assemble for free."}
            </span>
          </div>
          <button
            type="button"
            disabled={assembling}
            onClick={() => void handleAssembleMaster()}
            className="rounded-lg px-3 py-1 font-semibold"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            Re-assemble (Free)
          </button>
        </div>
      )}

      {error && (
        <div
          role="alert"
          data-testid="screening-error"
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
          data-testid="screening-notice"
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

      {/* Cinema Theater + Portable Export Card */}
      <div className="grid gap-6 lg:grid-cols-12">
        <section className="rm-card space-y-4 rounded-2xl p-5 lg:col-span-8">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="text-sm font-semibold">
              {detail
                ? `${detail.video.title} — Cinema Theater`
                : "Cinema Theater"}
            </div>
            {assembly?.master_blob_sha256 && (
              <a
                href={blobMediaUrl(assembly.master_blob_sha256)}
                download={`${detail?.video.title.toLowerCase().replace(/[^a-z0-9]+/g, "-") || "master"}-master.mp4`}
                data-testid="download-master-mp4-link"
                className="flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold"
                style={{
                  background: "var(--rm-accent-soft)",
                  color: "var(--rm-accent)",
                }}
              >
                <Download className="h-3.5 w-3.5" />
                Download Unwatermarked MP4
              </a>
            )}
          </div>

          {assembly?.master_blob_sha256 ? (
            <video
              key={assembly.master_blob_sha256}
              src={blobMediaUrl(assembly.master_blob_sha256)}
              controls
              preload="metadata"
              data-testid="master-video"
              className="aspect-video w-full rounded-xl bg-black"
            />
          ) : loading ? (
            <div
              className="flex aspect-video items-center justify-center rounded-xl text-xs"
              style={{
                background: "var(--rm-elevated)",
                color: "var(--rm-text-muted)",
              }}
            >
              Loading cinema timeline...
            </div>
          ) : (
            <div
              className="flex aspect-video flex-col items-center justify-center gap-2 rounded-xl text-center text-xs"
              style={{
                background: "var(--rm-elevated)",
                color: "var(--rm-text-muted)",
              }}
            >
              <Film className="h-8 w-8 opacity-40" />
              <div>
                No master cut rendered yet. Click{" "}
                <strong>Assemble Master Cut</strong> above to compile your
                selected takes and audio mix into a playable MP4.
              </div>
            </div>
          )}

          {/* Shot Filmstrip */}
          {detail && detail.shots.length > 0 && (
            <div className="space-y-2 pt-2">
              <div
                className="text-[10px] font-semibold uppercase tracking-wider"
                style={{ color: "var(--rm-text-muted)" }}
              >
                Timeline Shot Filmstrip (click a shot to target with ⌘K Director
                Note)
              </div>
              <div className="flex gap-2.5 overflow-x-auto pb-1">
                {detail.shots.map((shot) => {
                  const winVideo = takes.find(
                    (t) =>
                      t.shot_id === shot.id &&
                      t.modality === "video" &&
                      t.is_selected,
                  );
                  const winSpeech = takes.find(
                    (t) =>
                      t.shot_id === shot.id &&
                      t.modality === "speech" &&
                      t.is_selected,
                  );
                  const active = selectedShotId === shot.id;
                  return (
                    <button
                      key={shot.id}
                      type="button"
                      aria-pressed={active}
                      data-testid={`filmstrip-shot-${shot.shot_number}`}
                      onClick={() => setSelectedShotId(shot.id)}
                      className="w-40 shrink-0 rounded-xl p-2.5 text-left"
                      style={{
                        background: "var(--rm-elevated)",
                        border: active
                          ? "1.5px solid var(--rm-accent)"
                          : "1px solid var(--rm-hairline)",
                      }}
                    >
                      <div className="flex items-center justify-between text-[11px] font-semibold">
                        <span>#{shot.shot_number}</span>
                        <span
                          className="font-mono text-[10px]"
                          style={{ color: "var(--rm-text-muted)" }}
                        >
                          {(shot.duration_ms / 1000).toFixed(1)}s
                        </span>
                      </div>
                      <div className="mt-1 truncate text-xs font-medium">
                        {shot.title}
                      </div>
                      <div
                        className="mt-1.5 flex flex-wrap gap-1 text-[10px]"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        <span>
                          {winVideo
                            ? `Take #${winVideo.take_number}`
                            : shot.still_asset_id
                              ? "Still"
                              : "Slate"}
                        </span>
                        {winSpeech && <span>· Speech</span>}
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </section>

        {/* Audio Mix & Transitions + Portable Archive Controls */}
        <div className="space-y-5 lg:col-span-4">
          <section className="rm-card space-y-4 rounded-2xl p-5">
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-1.5 text-sm font-semibold">
                <Sliders
                  className="h-4 w-4"
                  style={{ color: "var(--rm-accent)" }}
                />
                Transitions &amp; Audio Mix
              </div>
              <button
                type="button"
                disabled={!assembly || isTimelineBusy}
                data-testid="save-mix-btn"
                onClick={() => void handleSaveMix()}
                className="flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold disabled:opacity-40"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Save className="h-3 w-3" />
                Save
              </button>
            </div>

            <div className="grid grid-cols-2 gap-2">
              {(["cut", "crossfade"] as const).map((kind) => {
                const active = transitionKind === kind;
                return (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={active}
                    data-testid={`transition-${kind}-btn`}
                    onClick={() => setTransitionKind(kind)}
                    className="rounded-xl px-3 py-2 text-xs font-semibold capitalize"
                    style={{
                      background: active
                        ? "var(--rm-accent-soft)"
                        : "var(--rm-elevated)",
                      border: active
                        ? "1px solid var(--rm-accent)"
                        : "1px solid var(--rm-hairline)",
                      color: active ? "var(--rm-accent)" : "var(--rm-text)",
                    }}
                  >
                    {kind === "cut" ? "Hard Cut" : "Crossfade"}
                  </button>
                );
              })}
            </div>

            {transitionKind === "crossfade" && (
              <label className="block space-y-1">
                <div className="flex justify-between text-[11px]">
                  <span style={{ color: "var(--rm-text-muted)" }}>
                    Crossfade Duration
                  </span>
                  <span className="font-mono">{transitionMs} ms</span>
                </div>
                <input
                  type="range"
                  min={150}
                  max={1000}
                  step={50}
                  value={transitionMs}
                  onChange={(e) => setTransitionMs(Number(e.target.value))}
                  className="w-full accent-amber-500"
                />
              </label>
            )}

            <div className="space-y-3 pt-1">
              <label className="block space-y-1">
                <div className="flex justify-between text-[11px]">
                  <span style={{ color: "var(--rm-text-muted)" }}>
                    Dialogue Level
                  </span>
                  <span className="font-mono">
                    {dialogueDb > 0 ? `+${dialogueDb}` : dialogueDb} dB
                  </span>
                </div>
                <input
                  type="range"
                  min={-24}
                  max={12}
                  step={1}
                  value={dialogueDb}
                  onChange={(e) => setDialogueDb(Number(e.target.value))}
                  data-testid="dialogue-gain-slider"
                  className="w-full accent-amber-500"
                />
              </label>

              <label className="block space-y-1">
                <div className="flex justify-between text-[11px]">
                  <span style={{ color: "var(--rm-text-muted)" }}>
                    Music Bed Level
                  </span>
                  <span className="font-mono">
                    {musicDb > 0 ? `+${musicDb}` : musicDb} dB
                  </span>
                </div>
                <input
                  type="range"
                  min={-36}
                  max={6}
                  step={1}
                  value={musicDb}
                  onChange={(e) => setMusicDb(Number(e.target.value))}
                  data-testid="music-gain-slider"
                  className="w-full accent-amber-500"
                />
              </label>

              <label className="block space-y-1">
                <div className="flex justify-between text-[11px]">
                  <span style={{ color: "var(--rm-text-muted)" }}>
                    SFX Level
                  </span>
                  <span className="font-mono">
                    {sfxDb > 0 ? `+${sfxDb}` : sfxDb} dB
                  </span>
                </div>
                <input
                  type="range"
                  min={-36}
                  max={6}
                  step={1}
                  value={sfxDb}
                  onChange={(e) => setSfxDb(Number(e.target.value))}
                  data-testid="sfx-gain-slider"
                  className="w-full accent-amber-500"
                />
              </label>
            </div>

            <div className="grid grid-cols-2 gap-2 pt-1">
              <button
                type="button"
                disabled={!detail || isTimelineBusy}
                data-testid="generate-music-btn"
                onClick={() => void handleGenerateAudioTrack("music")}
                className="flex items-center justify-center gap-1 rounded-xl px-3 py-2 text-xs font-medium disabled:opacity-40"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Music className="h-3.5 w-3.5" />
                {generatingAudio === "music"
                  ? "Scoring..."
                  : assembly?.music_asset_id
                    ? "Regen Music"
                    : "Add Music"}
              </button>
              <button
                type="button"
                disabled={!detail || isTimelineBusy}
                data-testid="generate-sfx-btn"
                onClick={() => void handleGenerateAudioTrack("sfx")}
                className="flex items-center justify-center gap-1 rounded-xl px-3 py-2 text-xs font-medium disabled:opacity-40"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Volume2 className="h-3.5 w-3.5" />
                {generatingAudio === "sfx"
                  ? "Creating..."
                  : assembly?.sfx_asset_id
                    ? "Regen SFX"
                    : "Add SFX"}
              </button>
            </div>
          </section>

          {/* Portable .rmproject Archive Box */}
          <section className="rm-card space-y-3 rounded-2xl p-5">
            <div className="flex items-center gap-1.5 text-sm font-semibold">
              <Archive
                className="h-4 w-4"
                style={{ color: "var(--rm-accent)" }}
              />
              Portable Project Archive
            </div>
            <p
              className="text-xs"
              style={{ color: "var(--rm-text-secondary)" }}
            >
              Export a self-contained <code className="font-mono">.rmproject</code>{" "}
              ZIP containing scripts, locked Library references, takes, and
              SHA-256 verified blobs — never your API keys.
            </p>
            <div className="flex flex-col gap-2">
              <button
                type="button"
                disabled={exportingArchive}
                data-testid="export-rmproject-btn"
                onClick={() => void handleExportProject()}
                className="flex w-full items-center justify-center gap-1.5 rounded-xl px-3 py-2 text-xs font-semibold disabled:opacity-40"
                style={{
                  background: "var(--rm-accent-soft)",
                  color: "var(--rm-accent)",
                }}
              >
                <Sparkles className="h-3.5 w-3.5" />
                {exportingArchive ? "Packing..." : "Export .rmproject Archive"}
              </button>
              <button
                type="button"
                disabled={importingArchive}
                data-testid="import-rmproject-btn"
                onClick={() => importInputRef.current?.click()}
                className="flex w-full items-center justify-center gap-1.5 rounded-xl px-3 py-2 text-xs font-medium disabled:opacity-40"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Upload className="h-3.5 w-3.5" />
                {importingArchive ? "Restoring..." : "Import .rmproject Archive"}
              </button>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
