// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

declare global {
  interface Window {
    __REELMOGUL_MEDIA_BASE__?: string;
  }
}

let activeMediaBaseUrl = "";

/** Updates the runtime media base URL returned by `ping().media_base_url`. */
export function setMediaBaseUrl(url: string): void {
  if (url) {
    activeMediaBaseUrl = url.replace(/\/+$/, "");
  }
}

/**
 * Resolves the playable/displayable URL for a SHA-256 blob in the local CAS.
 */
export function blobMediaUrl(sha256: string): string {
  const base =
    activeMediaBaseUrl ||
    (typeof window !== "undefined" ? window.__REELMOGUL_MEDIA_BASE__ : "") ||
    "";
  if (base) {
    return `${base.replace(/\/+$/, "")}/${encodeURIComponent(sha256)}`;
  }
  return `media://localhost/${encodeURIComponent(sha256)}`;
}

/** Reads a browser `File` object into a raw base64 string (without data URL prefix). */
export function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      const commaIdx = result.indexOf(",");
      resolve(commaIdx >= 0 ? result.slice(commaIdx + 1) : result);
    };
    reader.onerror = () =>
      reject(reader.error ?? new Error("Failed to read file"));
    reader.readAsDataURL(file);
  });
}

/** Formats duration in milliseconds as `0:02.0` for tabular timecode displays. */
export function formatDuration(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms)) return "—";
  const totalSec = ms / 1000;
  const mins = Math.floor(totalSec / 60);
  const secs = (totalSec % 60).toFixed(1).padStart(4, "0");
  return `${mins}:${secs}`;
}

/** Formats byte counts into compact human-readable strings. */
export function formatBytes(byteSizeStr: string): string {
  const bytes = Number(byteSizeStr);
  if (!Number.isFinite(bytes) || bytes < 0) return byteSizeStr;
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024)
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}
