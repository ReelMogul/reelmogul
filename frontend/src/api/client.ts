// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { invoke } from "@tauri-apps/api/core";
import { setMediaBaseUrl } from "../lib/mediaUrl";
import type {
  MediaAsset,
  PingInfo,
  Project,
  ServerConnection,
  StudioSettings,
} from "./types";

declare global {
  interface Window {
    __REELMOGUL_SERVER__?: ServerConnection;
  }
}

let cachedConnection: Promise<ServerConnection> | null = null;

async function resolveConnection(): Promise<ServerConnection> {
  if (typeof window !== "undefined" && window.__REELMOGUL_SERVER__) {
    const conn = window.__REELMOGUL_SERVER__;
    setMediaBaseUrl(conn.media_base_url);
    return conn;
  }

  const conn = await invoke<ServerConnection>("bootstrap_connection");
  setMediaBaseUrl(conn.media_base_url);
  return conn;
}

function getConnection(): Promise<ServerConnection> {
  if (!cachedConnection) {
    cachedConnection = resolveConnection().catch((err) => {
      cachedConnection = null;
      throw err;
    });
  }
  return cachedConnection;
}

async function callApi<T>(
  cmd: string,
  args: Record<string, unknown> = {},
): Promise<T> {
  const conn = await getConnection();
  const res = await fetch(`${conn.base_url}/api/${encodeURIComponent(cmd)}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${conn.token}`,
    },
    body: JSON.stringify(args),
  });
  const rawText = await res.text();
  let payload: { ok?: T; err?: string } | null = null;
  if (rawText.trim()) {
    try {
      payload = JSON.parse(rawText) as { ok?: T; err?: string };
    } catch {
      payload = null;
    }
  }
  if (!res.ok) {
    throw new Error(
      payload?.err ??
        (rawText.trim() || `API ${cmd} failed with HTTP ${res.status}`),
    );
  }
  if (!payload || "err" in payload) {
    throw new Error(
      payload?.err ?? `API ${cmd} returned an unexpected response`,
    );
  }
  return payload.ok as T;
}

export const api = {
  ping: () => callApi<PingInfo>("ping"),
  getSettings: () => callApi<StudioSettings>("get_settings"),
  updateSettings: (settings: StudioSettings) =>
    callApi<StudioSettings>("update_settings", { settings }),
  createProject: (name: string, description: string | null) =>
    callApi<Project>("create_project", { name, description }),
  listProjects: () => callApi<Project[]>("list_projects"),
  importMediaFile: (path: string, projectId: string | null) =>
    callApi<MediaAsset>("import_media_file", { path, projectId }),
  importMediaBase64: (
    filename: string,
    dataBase64: string,
    projectId: string | null,
  ) =>
    callApi<MediaAsset>("import_media_base64", {
      filename,
      dataBase64,
      projectId,
    }),
  createDemoVideo: (
    projectId: string | null,
    label: string,
    colorHex: string,
  ) =>
    callApi<MediaAsset>("create_demo_video", { projectId, label, colorHex }),
  listMediaAssets: (projectId: string | null) =>
    callApi<MediaAsset[]>("list_media_assets", { projectId }),
};
