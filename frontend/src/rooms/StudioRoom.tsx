// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  Clapperboard,
  Film,
  FolderOpen,
  Image as ImageIcon,
  Music,
  Plus,
  Sparkles,
  Upload,
} from "lucide-react";
import { type ChangeEvent, type FormEvent, useRef, useState } from "react";
import type { MediaAsset, PingInfo, Project } from "../api/types";
import { MediaTheater } from "../components/MediaTheater";
import { blobMediaUrl, fileToBase64, formatDuration } from "../lib/mediaUrl";

interface StudioRoomProps {
  ping: PingInfo | null;
  projects: Project[];
  activeProjectId: string | null;
  onSelectProject: (id: string) => void;
  onCreateProject: (name: string, description: string) => Promise<void>;
  assets: MediaAsset[];
  selectedAsset: MediaAsset | null;
  onSelectAsset: (asset: MediaAsset) => void;
  onGenerateDemoClip: () => Promise<void>;
  onUploadMediaFile: (filename: string, dataBase64: string) => Promise<void>;
  onReportError: (message: string) => void;
  error: string | null;
}

const MAX_UPLOAD_BYTES = 48 * 1024 * 1024;

const POSTER_GRADIENTS = [
  "linear-gradient(135deg, #1e1b4b 0%, #312e81 45%, #78350f 100%)",
  "linear-gradient(135deg, #18181b 0%, #27272a 50%, #92400e 100%)",
  "linear-gradient(135deg, #0f172a 0%, #1e293b 50%, #0f766e 100%)",
  "linear-gradient(135deg, #1f2937 0%, #3b0764 55%, #b45309 100%)",
];

export function StudioRoom({
  ping,
  projects,
  activeProjectId,
  onSelectProject,
  onCreateProject,
  assets,
  selectedAsset,
  onSelectAsset,
  onGenerateDemoClip,
  onUploadMediaFile,
  onReportError,
  error,
}: StudioRoomProps) {
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [creating, setCreating] = useState(false);
  const [generatingDemo, setGeneratingDemo] = useState(false);
  const [uploading, setUploading] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (creating) return;
    setCreating(true);
    try {
      await onCreateProject(name, description);
      setName("");
      setDescription("");
    } catch {
      // Error surfaced via parent error banner
    } finally {
      setCreating(false);
    }
  };

  const handleDemo = async () => {
    if (generatingDemo) return;
    setGeneratingDemo(true);
    try {
      await onGenerateDemoClip();
    } finally {
      setGeneratingDemo(false);
    }
  };

  const handleFileChange = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || uploading) return;
    if (file.size > MAX_UPLOAD_BYTES) {
      onReportError(
        `File "${file.name}" exceeds the ${MAX_UPLOAD_BYTES / (1024 * 1024)} MiB browser upload limit.`,
      );
      return;
    }
    setUploading(true);
    try {
      const b64 = await fileToBase64(file);
      await onUploadMediaFile(file.name, b64);
    } catch (err) {
      onReportError(
        err instanceof Error ? err.message : `Failed to read "${file.name}"`,
      );
    } finally {
      setUploading(false);
    }
  };

  return (
    <div data-testid="studio-room" className="space-y-8">
      {/* Studio Header */}
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Studio</h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Your local production shelf — create a universe, import references,
            and preview cinema playback.
          </p>
        </div>
        {ping && (
          <div
            className="inline-flex items-center gap-2 rounded-xl px-3 py-1.5 text-xs"
            style={{
              background: "var(--rm-surface)",
              border: "1px solid var(--rm-hairline)",
              color: "var(--rm-text-secondary)",
            }}
          >
            <FolderOpen className="h-3.5 w-3.5" />
            <code data-testid="data-dir" className="font-mono text-[11px]">
              {ping.data_dir}
            </code>
          </div>
        )}
      </div>

      {error && (
        <div
          role="alert"
          data-testid="error-banner"
          className="rounded-xl border border-red-500/40 bg-red-500/10 px-4 py-3 text-xs text-red-400"
        >
          {error}
        </div>
      )}

      {/* New Production Form */}
      <section className="rm-card rounded-2xl p-5">
        <div className="mb-3 flex items-center gap-2">
          <Plus
            className="h-4 w-4"
            style={{ color: "var(--rm-accent)" }}
            strokeWidth={2}
          />
          <h2 className="text-sm font-semibold">New Production Project</h2>
        </div>
        <form
          data-testid="create-project-form"
          onSubmit={handleSubmit}
          className="grid gap-3 md:grid-cols-[1fr_1.4fr_auto]"
        >
          <input
            type="text"
            data-testid="project-name-input"
            aria-label="Project name"
            placeholder="Project title (e.g. Frontier Station)"
            value={name}
            onChange={(e) => setName(e.target.value)}
            disabled={creating}
            className="rounded-xl px-3.5 py-2.5 text-sm outline-none"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          />
          <input
            type="text"
            data-testid="project-description-input"
            aria-label="Project logline"
            placeholder="Optional 1-sentence logline or aesthetic note"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            disabled={creating}
            className="rounded-xl px-3.5 py-2.5 text-sm outline-none"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline)",
              color: "var(--rm-text)",
            }}
          />
          <button
            type="submit"
            data-testid="create-project-submit"
            disabled={creating}
            className="rounded-xl px-5 py-2.5 text-sm font-semibold transition-opacity disabled:opacity-50"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            {creating ? "Creating..." : "Create Project"}
          </button>
        </form>
      </section>

      {/* Projects Poster Shelf (iMovie Theater style) */}
      <section className="space-y-3">
        <div className="flex items-center justify-between">
          <h2 className="text-sm font-semibold">Projects</h2>
          <span
            className="text-xs tabular-nums"
            style={{ color: "var(--rm-text-muted)" }}
          >
            {projects.length} {projects.length === 1 ? "project" : "projects"}
          </span>
        </div>

        {projects.length === 0 ? (
          <div
            data-testid="empty-state"
            className="rm-card flex flex-col items-center justify-center rounded-2xl px-6 py-12 text-center"
          >
            <Clapperboard
              className="mb-3 h-8 w-8 opacity-40"
              strokeWidth={1.5}
            />
            <p className="text-sm font-medium">No projects yet</p>
            <p
              className="mt-1 max-w-md text-xs"
              style={{ color: "var(--rm-text-secondary)" }}
            >
              Create your first production universe above — or upload media into
              your Global Library below before starting a film.
            </p>
          </div>
        ) : (
          <div
            data-testid="project-list"
            className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3"
          >
            {projects.map((project, idx) => {
              const isActive = project.id === activeProjectId;
              return (
                <button
                  key={project.id}
                  type="button"
                  data-testid="project-item"
                  data-project-id={project.id}
                  onClick={() => onSelectProject(project.id)}
                  className="rm-card group overflow-hidden rounded-2xl text-left transition-transform hover:-translate-y-0.5"
                  style={{
                    borderColor: isActive
                      ? "var(--rm-accent)"
                      : "var(--rm-hairline)",
                  }}
                >
                  <div
                    className="relative flex h-32 items-end p-4"
                    style={{
                      background:
                        POSTER_GRADIENTS[idx % POSTER_GRADIENTS.length],
                    }}
                  >
                    {isActive && (
                      <span
                        className="absolute top-3 right-3 rounded-full px-2 py-0.5 text-[10px] font-semibold uppercase tracking-wider"
                        style={{
                          background: "var(--rm-accent)",
                          color: "var(--rm-accent-ink)",
                        }}
                      >
                        Active
                      </span>
                    )}
                    <Film
                      className="h-5 w-5 text-white/70"
                      strokeWidth={1.5}
                    />
                  </div>
                  <div className="p-4">
                    <div
                      data-testid="project-name"
                      className="truncate text-sm font-semibold"
                    >
                      {project.name}
                    </div>
                    <p
                      className="mt-1 line-clamp-2 min-h-[2rem] text-xs"
                      style={{ color: "var(--rm-text-secondary)" }}
                    >
                      {project.description || "Production universe ready for preproduction."}
                    </p>
                    <div
                      className="mt-2 truncate font-mono text-[10px]"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      {project.id}
                    </div>
                  </div>
                </button>
              );
            })}
          </div>
        )}
      </section>

      {/* Media Vault & Cinema Preview */}
      <section className="grid gap-6 lg:grid-cols-[1.35fr_1fr]">
        <div className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="text-sm font-semibold">Cinema Preview</h2>
            <div className="flex items-center gap-2">
              <input
                ref={fileInputRef}
                data-testid="media-upload-input"
                type="file"
                accept="image/*,video/*,audio/*"
                onChange={(e) => void handleFileChange(e)}
                className="hidden"
              />
              <button
                type="button"
                data-testid="upload-media-btn"
                disabled={uploading}
                onClick={() => fileInputRef.current?.click()}
                className="inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-medium disabled:opacity-50"
                style={{
                  background: "var(--rm-surface)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              >
                <Upload className="h-3.5 w-3.5" />
                {uploading ? "Uploading..." : "Upload Media"}
              </button>
              <button
                type="button"
                data-testid="generate-demo-clip-btn"
                disabled={generatingDemo}
                onClick={() => void handleDemo()}
                className="inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold transition-opacity disabled:opacity-50"
                style={{
                  background: "var(--rm-accent)",
                  color: "var(--rm-accent-ink)",
                }}
              >
                <Sparkles className="h-3.5 w-3.5" />
                {generatingDemo ? "Rendering..." : "Generate Demo Clip"}
              </button>
            </div>
          </div>

          <MediaTheater asset={selectedAsset} />
        </div>

        <div className="space-y-3">
          <div className="flex items-center justify-between">
            <h2 className="text-sm font-semibold">Studio Media Vault</h2>
            <span
              className="text-xs tabular-nums"
              style={{ color: "var(--rm-text-muted)" }}
            >
              {assets.length} {assets.length === 1 ? "item" : "items"}
            </span>
          </div>

          <div
            data-testid="media-vault-list"
            className="rm-card max-h-[380px] space-y-2 overflow-y-auto rounded-2xl p-3"
          >
            {assets.length === 0 ? (
              <div
                data-testid="media-vault-empty"
                className="py-10 text-center text-xs"
                style={{ color: "var(--rm-text-muted)" }}
              >
                Upload an image/clip or click{" "}
                <strong>Generate Demo Clip</strong> to test local CAS storage
                and playback.
              </div>
            ) : (
              assets.map((asset) => {
                const isSelected = selectedAsset?.id === asset.id;
                const thumbSrc = asset.thumbnail_sha256
                  ? blobMediaUrl(asset.thumbnail_sha256)
                  : asset.kind === "image"
                    ? blobMediaUrl(asset.blob_sha256)
                    : null;
                return (
                  <button
                    key={asset.id}
                    type="button"
                    data-testid="media-asset-item"
                    data-asset-id={asset.id}
                    onClick={() => onSelectAsset(asset)}
                    className="flex w-full items-center gap-3 rounded-xl p-2 text-left"
                    style={{
                      background: isSelected
                        ? "var(--rm-accent-soft)"
                        : "var(--rm-elevated)",
                      border: isSelected
                        ? "1px solid var(--rm-accent)"
                        : "1px solid var(--rm-hairline)",
                    }}
                  >
                    <div className="flex h-12 w-20 shrink-0 items-center justify-center overflow-hidden rounded-lg bg-black/80">
                      {thumbSrc ? (
                        <img
                          src={thumbSrc}
                          alt={asset.filename}
                          className="h-full w-full object-cover"
                        />
                      ) : asset.kind === "audio" ? (
                        <Music className="h-4 w-4 text-amber-400" />
                      ) : (
                        <ImageIcon className="h-4 w-4 text-zinc-500" />
                      )}
                    </div>
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-xs font-medium">
                        {asset.filename}
                      </div>
                      <div
                        className="mt-0.5 flex items-center gap-2 text-[11px] tabular-nums"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        <span className="uppercase">{asset.kind}</span>
                        {asset.duration_ms != null && (
                          <span>{formatDuration(asset.duration_ms)}</span>
                        )}
                        {asset.width && asset.height && (
                          <span>
                            {asset.width}&times;{asset.height}
                          </span>
                        )}
                      </div>
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </div>
      </section>
    </div>
  );
}
