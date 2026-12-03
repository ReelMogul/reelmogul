// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { Film, Image as ImageIcon, Music } from "lucide-react";
import type { MediaAsset } from "../api/types";
import { blobMediaUrl, formatBytes, formatDuration } from "../lib/mediaUrl";

interface MediaTheaterProps {
  asset: MediaAsset | null;
}

export function MediaTheater({ asset }: MediaTheaterProps) {
  if (!asset) {
    return (
      <div
        data-testid="media-theater-empty"
        className="flex aspect-video w-full flex-col items-center justify-center rounded-2xl text-center"
        style={{
          background: "#050507",
          border: "1px solid var(--rm-hairline)",
          color: "#a1a1aa",
        }}
      >
        <Film className="mb-3 h-8 w-8 opacity-40" strokeWidth={1.5} />
        <p className="text-sm font-medium text-zinc-300">Cinema Preview</p>
        <p className="mt-1 max-w-sm text-xs text-zinc-500">
          Select an imported asset or generate a demo clip to preview playback
          directly from your local content-addressable vault.
        </p>
      </div>
    );
  }

  const srcUrl = blobMediaUrl(asset.blob_sha256);
  const posterUrl = asset.thumbnail_sha256
    ? blobMediaUrl(asset.thumbnail_sha256)
    : undefined;

  return (
    <div
      data-testid="media-theater"
      className="overflow-hidden rounded-2xl"
      style={{
        background: "#050507",
        border: "1px solid var(--rm-hairline)",
        boxShadow: "var(--rm-shadow)",
      }}
    >
      <div className="relative flex aspect-video w-full items-center justify-center bg-black">
        {asset.kind === "video" && (
          <video
            key={asset.id}
            data-testid="theater-video"
            src={srcUrl}
            poster={posterUrl}
            controls
            playsInline
            preload="metadata"
            className="h-full w-full object-contain"
          />
        )}
        {asset.kind === "image" && (
          <img
            key={asset.id}
            data-testid="theater-image"
            src={srcUrl}
            alt={asset.filename}
            className="h-full w-full object-contain"
          />
        )}
        {asset.kind === "audio" && (
          <div className="flex flex-col items-center gap-4 p-8 text-zinc-200">
            <Music className="h-10 w-10 text-amber-400" strokeWidth={1.5} />
            <audio
              key={asset.id}
              data-testid="theater-audio"
              src={srcUrl}
              controls
              preload="metadata"
            />
          </div>
        )}
      </div>

      <div
        className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 text-xs text-zinc-300"
        style={{ borderTop: "1px solid rgba(255,255,255,0.08)" }}
      >
        <div className="flex items-center gap-2">
          {asset.kind === "image" ? (
            <ImageIcon className="h-3.5 w-3.5 text-amber-400" />
          ) : asset.kind === "audio" ? (
            <Music className="h-3.5 w-3.5 text-amber-400" />
          ) : (
            <Film className="h-3.5 w-3.5 text-amber-400" />
          )}
          <span data-testid="theater-filename" className="font-medium text-white">
            {asset.filename}
          </span>
          <span className="rounded bg-white/10 px-1.5 py-0.5 text-[10px] uppercase tracking-wider text-zinc-300">
            {asset.source}
          </span>
        </div>
        <div className="flex items-center gap-3 text-[11px] text-zinc-400 tabular-nums">
          {asset.width && asset.height && (
            <span>
              {asset.width}&times;{asset.height}
            </span>
          )}
          {asset.duration_ms != null && (
            <span>{formatDuration(asset.duration_ms)}</span>
          )}
          <span>{formatBytes(asset.byte_size)}</span>
          <code className="text-zinc-500">{asset.blob_sha256.slice(0, 10)}</code>
        </div>
      </div>
    </div>
  );
}
