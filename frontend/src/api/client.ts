// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { invoke } from "@tauri-apps/api/core";
import { setMediaBaseUrl } from "../lib/mediaUrl";
import type {
  BudgetSummary,
  CostEstimate,
  GenerationJob,
  GenerationJobResult,
  MediaAsset,
  Modality,
  ModalityRoute,
  PingInfo,
  Project,
  ProviderConfig,
  ProviderOverview,
  ProviderTestResult,
  SecretStatus,
  ServerConnection,
  StudioSettings,
  SubmitJobRequest,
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
  getProviderOverview: () =>
    callApi<ProviderOverview>("get_provider_overview"),
  setProviderSecret: (providerId: string, apiKey: string) =>
    callApi<SecretStatus>("set_provider_secret", { providerId, apiKey }),
  deleteProviderSecret: (providerId: string) =>
    callApi<SecretStatus>("delete_provider_secret", { providerId }),
  updateProviderConfig: (
    providerId: string,
    baseUrl: string,
    enabled: boolean,
  ) =>
    callApi<ProviderConfig>("update_provider_config", {
      providerId,
      baseUrl,
      enabled,
    }),
  updateModalityRoute: (
    modality: Modality,
    providerId: string,
    modelId: string,
  ) =>
    callApi<ModalityRoute>("update_modality_route", {
      modality,
      providerId,
      modelId,
    }),
  applyProviderPresetRoutes: (providerId: string) =>
    callApi<ModalityRoute[]>("apply_provider_preset_routes", { providerId }),
  testProviderConnection: (providerId: string, baseUrl?: string) =>
    callApi<ProviderTestResult>("test_provider_connection", {
      providerId,
      ...(baseUrl !== undefined ? { baseUrl } : {}),
    }),
  getBudgetSummary: () => callApi<BudgetSummary>("get_budget_summary"),
  updateBudgetLimit: (limitCents: number) =>
    callApi<BudgetSummary>("update_budget_limit", { limitCents }),
  estimateJobCost: (
    modality: Modality,
    itemCount = 1,
    durationSecs = 2.0,
    providerOverride?: string | null,
  ) =>
    callApi<CostEstimate>("estimate_job_cost", {
      modality,
      itemCount,
      durationSecs,
      ...(providerOverride ? { providerOverride } : {}),
    }),
  listJobs: (projectId: string | null = null, limit = 50) =>
    callApi<GenerationJob[]>("list_jobs", { projectId, limit }),
  submitGenerationJob: (req: SubmitJobRequest) =>
    callApi<GenerationJobResult>(
      "submit_generation_job",
      req as unknown as Record<string, unknown>,
    ),
  retryJob: (jobId: string, confirmPaid = false) =>
    callApi<GenerationJobResult>("retry_job", { jobId, confirmPaid }),
  cancelJob: (jobId: string) => callApi<GenerationJob>("cancel_job", { jobId }),
};
