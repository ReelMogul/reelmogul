// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { invoke } from "@tauri-apps/api/core";
import { setMediaBaseUrl } from "../lib/mediaUrl";
import type {
  ApplyDirectorProposalResult,
  AutoCastPlan,
  AutoCastResult,
  FilmCallSheet,
  CandidateState,
  CastMember,
  CastWarning,
  CastingCandidate,
  CastingRound,
  CharacterCasting,
  CharacterSheet,
  CharacterTraits,
  ViewRole,
  VoiceAudition,
  VoiceChoice,
  VoicePick,
  AssembleMasterResult,
  AssemblyConfig,
  AssemblyTrackResult,
  BudgetSummary,
  Collection,
  CostEstimate,
  CreateElementRequest,
  CreateVideoRequest,
  CreativeDirection,
  DirectionScope,
  DirectorProposal,
  EffectiveDirection,
  ElementKind,
  ElementLifecycle,
  ExportArchiveResult,
  GeneratedTakeResult,
  GenerationJob,
  GenerationJobResult,
  StudioNeed,
  ImportLibraryResult,
  ImportProjectResult,
  LibraryElement,
  MediaAsset,
  ConnectKeyResult,
  Modality,
  OllamaStatus,
  OnboardingStatus,
  PingInfo,
  ProductionGuide,
  Project,
  ProjectAttachment,
  ProjectBible,
  ProposedChange,
  ProviderConfig,
  ProductionTask,
  ProviderOverview,
  ProviderStatus,
  PullState,
  ScreenplayDraft,
  ScriptBreakdownResult,
  ServerConnection,
  Scene,
  Shot,
  StudioSettings,
  StylePreset,
  SubmitJobRequest,
  Take,
  TakeProblem,
  TaskRoute,
  UpdateAssemblyRequest,
  UpdateElementRequest,
  UpdateShotRequest,
  UpsertCreativeDirectionRequest,
  UpsertProjectBibleRequest,
  Video,
  VideoDetail,
  VoiceCasting,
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

/** Event fired when a call may have started, finished or stopped generation
 *  jobs. Shared render state (the tally light, the render queue) refreshes. */
export const JOBS_CHANGED_EVENT = "rm:jobs-changed";

/** Commands that start, retry or stop generation jobs. */
const JOB_COMMANDS = new Set([
  "submit_generation_job",
  "retry_job",
  "cancel_job",
  "generate_shot_still",
  "generate_shot_take",
  "generate_video_audio_track",
  "draft_screenplay",
  "propose_director_changes",
  "run_onboarding_probe",
]);

/** `detail.phase` is "start" when a job call goes out and "end" when it settles. */
export type JobsChangedPhase = "start" | "end";

function announceJobsChanged(phase: JobsChangedPhase) {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent(JOBS_CHANGED_EVENT, { detail: { phase } }));
}

async function callApi<T>(
  cmd: string,
  args: Record<string, unknown> = {},
): Promise<T> {
  if (!JOB_COMMANDS.has(cmd)) return callApiRaw<T>(cmd, args);
  // Long renders keep the request open; announce the start so listeners
  // pick the new job up while it runs, and again when the call settles.
  announceJobsChanged("start");
  try {
    return await callApiRaw<T>(cmd, args);
  } finally {
    announceJobsChanged("end");
  }
}

async function callApiRaw<T>(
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
    const message = payload?.err ?? `API ${cmd} returned an unexpected response`;
    announceSetupNeed(message);
    throw new Error(message);
  }
  return payload.ok as T;
}

/** Event fired when a call fails because no connected service can do it, or
 *  a provider needs attention (bad key, billing). The app opens inline setup. */
export const SETUP_NEED_EVENT = "rm:setup-need";

function announceSetupNeed(message: string) {
  if (typeof window === "undefined") return;
  if (/\[(not_connected|auth|billing|verification)\]/.test(message)) {
    window.dispatchEvent(new CustomEvent(SETUP_NEED_EVENT, { detail: message }));
  }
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
  /** Saves a pasted key (provider detected from its prefix unless given) and verifies it. */
  connectProviderKey: (apiKey: string, providerId?: string | null) =>
    callApi<ConnectKeyResult>("connect_provider_key", {
      apiKey,
      ...(providerId ? { providerId } : {}),
    }),
  verifyProvider: (providerId: string) =>
    callApi<ProviderStatus>("verify_provider", { providerId }),
  disconnectProvider: (providerId: string) =>
    callApi<ProviderStatus>("disconnect_provider", { providerId }),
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
  updateTaskRoute: (task: ProductionTask, providerId: string, modelId: string) =>
    callApi<TaskRoute>("update_task_route", { task, providerId, modelId }),
  getOnboardingStatus: () =>
    callApi<OnboardingStatus>("get_onboarding_status"),
  runOnboardingProbe: (task: ProductionTask, confirmPaid = false) =>
    callApi<OnboardingStatus>("run_onboarding_probe", { task, confirmPaid }),
  completeOnboarding: () => callApi<OnboardingStatus>("complete_onboarding"),
  getOllamaStatus: () => callApi<OllamaStatus>("get_ollama_status"),
  pullOllamaModel: (model: string) =>
    callApi<PullState>("pull_ollama_model", { model }),
  draftScreenplay: (
    projectId: string,
    videoId: string | null,
    brief: string,
    targetMinutes: number,
    confirmPaid: boolean,
  ) =>
    callApi<ScreenplayDraft>("draft_screenplay", {
      projectId,
      ...(videoId ? { videoId } : {}),
      brief,
      targetMinutes,
      confirmPaid,
    }),
  setTakeUseAudio: (takeId: string, useAudio: boolean) =>
    callApi<Take>("set_take_use_audio", { takeId, useAudio }),
  castCharacterVoice: (
    characterElementId: string,
    voiceElementId: string | null,
  ) =>
    callApi<null>("cast_character_voice", {
      characterElementId,
      ...(voiceElementId ? { voiceElementId } : {}),
    }),
  setVoiceCasting: (
    voiceElementId: string,
    providerId: string,
    modelId: string,
    voiceId: string,
  ) =>
    callApi<VoiceCasting>("set_voice_casting", {
      voiceElementId,
      providerId,
      modelId,
      voiceId,
    }),
  getVoiceCasting: (voiceElementId: string) =>
    callApi<VoiceCasting>("get_voice_casting", { voiceElementId }),

  // Character Studio
  getCastList: (projectId: string) =>
    callApi<CastMember[]>("get_cast_list", { projectId }),
  getCastWarnings: (videoId: string) =>
    callApi<CastWarning[]>("get_cast_warnings", { videoId }),
  getCharacterCasting: (elementId: string) =>
    callApi<CharacterCasting>("get_character_casting", { elementId }),
  setCharacterTraits: (elementId: string, traits: CharacterTraits) =>
    callApi<CharacterSheet>("set_character_traits", { elementId, traits }),
  draftCharacterBrief: (elementId: string, confirmPaid = false) =>
    callApi<CharacterTraits>("draft_character_brief", { elementId, confirmPaid }),
  /** Returns at once; the headshots land on the round as each finishes. */
  openCastingRound: (
    elementId: string,
    opts: { note?: string; count?: number; callBack?: string[]; confirmPaid?: boolean } = {},
  ) =>
    callApi<CastingRound>("open_casting_round", {
      elementId,
      note: opts.note ?? "",
      count: opts.count ?? null,
      callBack: opts.callBack ?? [],
      confirmPaid: opts.confirmPaid ?? false,
    }),
  retryCastingCandidate: (candidateId: string, confirmPaid = false) =>
    callApi<CastingCandidate>("retry_casting_candidate", { candidateId, confirmPaid }),
  markCastingCandidate: (candidateId: string, state: CandidateState) =>
    callApi<CastingCandidate>("mark_casting_candidate", { candidateId, state }),
  castCandidate: (candidateId: string) =>
    callApi<CharacterCasting>("cast_candidate", { candidateId }),
  generateIdentityView: (elementId: string, view: ViewRole, confirmPaid = false) =>
    callApi<CharacterCasting>("generate_identity_view", { elementId, view, confirmPaid }),
  getVoiceChoices: (elementId: string) =>
    callApi<VoiceChoice[]>("get_voice_choices", { elementId }),
  auditionVoice: (
    elementId: string,
    voice: VoicePick,
    line: string | null = null,
    confirmPaid = false,
  ) => callApi<VoiceAudition>("audition_voice", { elementId, voice, line, confirmPaid }),
  castVoice: (elementId: string, voice: VoicePick) =>
    callApi<CharacterCasting>("cast_voice", { elementId, voice }),
  confirmCast: (elementId: string) =>
    callApi<CharacterCasting>("confirm_cast", { elementId }),
  lockCast: (elementId: string) => callApi<CharacterCasting>("lock_cast", { elementId }),
  /** What `autoCast` would do now and about what it would cost. Spends nothing. */
  autoCastPlan: (projectId: string, allowPlaceholder = false) =>
    callApi<AutoCastPlan>("auto_cast_plan", { projectId, allowPlaceholder }),
  /**
   * `approvedCents`: what the filmmaker said yes to after seeing the plan's
   * estimate. A pass estimated above it does nothing.
   * `allowPlaceholder`: the filmmaker asked, so the demo's pictures will do.
   */
  autoCast: (
    projectId: string,
    opts: { approvedCents?: number; allowPlaceholder?: boolean } = {},
  ) =>
    callApi<AutoCastResult>("auto_cast", {
      projectId,
      approvedCents: opts.approvedCents ?? 0,
      allowPlaceholder: opts.allowPlaceholder ?? false,
    }),
  /** The call sheet for a project: what the film asks of each need. */
  getFilmCallSheet: (projectId: string | null) =>
    callApi<FilmCallSheet>("get_film_call_sheet", { projectId }),
  /** One small real job for a need, as proof its service works. */
  testNeed: (need: StudioNeed, confirmPaid = false) =>
    callApi<GenerationJobResult>("test_need", { need, confirmPaid }),
  getBudgetSummary: () => callApi<BudgetSummary>("get_budget_summary"),
  updateBudgetLimit: (limitCents: number) =>
    callApi<BudgetSummary>("update_budget_limit", { limitCents }),
  estimateJobCost: (
    modality: Modality,
    itemCount = 1,
    durationSecs = 2.0,
    providerOverride?: string | null,
    task?: ProductionTask | null,
  ) =>
    callApi<CostEstimate>("estimate_job_cost", {
      modality,
      ...(task ? { task } : {}),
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
  createLibraryElement: (req: CreateElementRequest) =>
    callApi<LibraryElement>(
      "create_library_element",
      req as unknown as Record<string, unknown>,
    ),
  listLibraryElements: (
    projectId: string | null = null,
    includeAttachments = true,
    kind: ElementKind | null = null,
  ) =>
    callApi<LibraryElement[]>("list_library_elements", {
      projectId,
      includeAttachments,
      ...(kind ? { kind } : {}),
    }),
  getLibraryElement: (elementId: string, revision?: number) =>
    callApi<LibraryElement>("get_library_element", {
      elementId,
      ...(revision !== undefined ? { revision } : {}),
    }),
  updateLibraryElement: (req: UpdateElementRequest) =>
    callApi<LibraryElement>(
      "update_library_element",
      req as unknown as Record<string, unknown>,
    ),
  setElementLifecycle: (elementId: string, lifecycle: ElementLifecycle) =>
    callApi<LibraryElement>("set_element_lifecycle", { elementId, lifecycle }),
  addElementAsset: (
    elementId: string,
    assetId: string,
    angleLabel: string,
    makeCover = false,
  ) =>
    callApi<LibraryElement>("add_element_asset", {
      elementId,
      assetId,
      angleLabel,
      makeCover,
    }),
  setElementCover: (elementId: string, elementAssetId: string) =>
    callApi<LibraryElement>("set_element_cover", {
      elementId,
      elementAssetId,
    }),
  createCollection: (
    projectId: string | null,
    name: string,
    description = "",
  ) =>
    callApi<Collection>("create_collection", { projectId, name, description }),
  listCollections: (
    projectId: string | null = null,
    includeAttachments = true,
  ) =>
    callApi<Collection[]>("list_collections", { projectId, includeAttachments }),
  addCollectionItem: (
    collectionId: string,
    itemType: "asset" | "element",
    itemId: string,
  ) =>
    callApi<Collection>("add_collection_item", {
      collectionId,
      itemType,
      itemId,
    }),
  removeCollectionItem: (
    collectionId: string,
    itemType: "asset" | "element",
    itemId: string,
  ) =>
    callApi<Collection>("remove_collection_item", {
      collectionId,
      itemType,
      itemId,
    }),
  attachToProject: (
    projectId: string,
    targetType: "asset" | "element" | "collection",
    targetId: string,
  ) =>
    callApi<ProjectAttachment>("attach_to_project", {
      projectId,
      targetType,
      targetId,
    }),
  listProjectAttachments: (projectId: string) =>
    callApi<ProjectAttachment[]>("list_project_attachments", { projectId }),
  detachFromProject: (
    projectId: string,
    targetType: "asset" | "element" | "collection",
    targetId: string,
  ) =>
    callApi<boolean>("detach_from_project", {
      projectId,
      targetType,
      targetId,
    }),
  listStylePresets: () => callApi<StylePreset[]>("list_style_presets"),
  getCreativeDirection: (
    projectId: string,
    scopeKind: DirectionScope,
    scopeId: string,
  ) =>
    callApi<CreativeDirection | null>("get_creative_direction", {
      projectId,
      scopeKind,
      scopeId,
    }),
  upsertCreativeDirection: (req: UpsertCreativeDirectionRequest) =>
    callApi<CreativeDirection>(
      "upsert_creative_direction",
      req as unknown as Record<string, unknown>,
    ),
  getEffectiveDirection: (
    projectId: string,
    videoId?: string | null,
    sceneId?: string | null,
    shotId?: string | null,
  ) =>
    callApi<EffectiveDirection>("get_effective_direction", {
      projectId,
      ...(videoId ? { videoId } : {}),
      ...(sceneId ? { sceneId } : {}),
      ...(shotId ? { shotId } : {}),
    }),
  getProjectBible: (projectId: string) =>
    callApi<ProjectBible>("get_project_bible", { projectId }),
  upsertProjectBible: (req: UpsertProjectBibleRequest) =>
    callApi<ProjectBible>(
      "upsert_project_bible",
      req as unknown as Record<string, unknown>,
    ),
  createVideo: (req: CreateVideoRequest) =>
    callApi<Video>("create_video", req as unknown as Record<string, unknown>),
  listVideos: (projectId: string) =>
    callApi<Video[]>("list_videos", { projectId }),
  getVideoDetail: (videoId: string) =>
    callApi<VideoDetail>("get_video_detail", { videoId }),
  updateVideoScript: (
    videoId: string,
    scriptText: string,
    title?: string,
    synopsis?: string,
  ) =>
    callApi<Video>("update_video_script", {
      videoId,
      scriptText,
      ...(title !== undefined ? { title } : {}),
      ...(synopsis !== undefined ? { synopsis } : {}),
    }),
  analyzeVideoScript: (videoId: string, autoCreateElements = true) =>
    callApi<ScriptBreakdownResult>("analyze_video_script", {
      videoId,
      autoCreateElements,
    }),
  createShot: (
    sceneId: string,
    title: string,
    description = "",
    durationMs = 2500,
  ) =>
    callApi<Shot>("create_shot", { sceneId, title, description, durationMs }),
  updateShot: (req: UpdateShotRequest) =>
    callApi<Shot>("update_shot", req as unknown as Record<string, unknown>),
  setShotStill: (shotId: string, assetId: string) =>
    callApi<Shot>("set_shot_still", { shotId, assetId }),
  setSceneStaging: (sceneId: string, staging: string) =>
    callApi<Scene>("set_scene_staging", { sceneId, staging }),
  generateShotStill: (shotId: string, confirmPaid = false) =>
    callApi<Shot>("generate_shot_still", { shotId, confirmPaid }),
  renderVideoAnimatic: (videoId: string) =>
    callApi<MediaAsset>("render_video_animatic", { videoId }),
  getProductionGuide: (projectId: string) =>
    callApi<ProductionGuide>("get_production_guide", { projectId }),
  /** Shots whose latest video take failed, with why. */
  listTakeProblems: (videoId: string) =>
    callApi<TakeProblem[]>("list_take_problems", { videoId }),
  listVideoTakes: (videoId: string) =>
    callApi<Take[]>("list_video_takes", { videoId }),
  listShotTakes: (shotId: string) =>
    callApi<Take[]>("list_shot_takes", { shotId }),
  createTake: (
    shotId: string,
    modality: "video" | "speech" | "music" | "sfx",
    assetId: string,
    notes = "",
    autoSelect = true,
  ) =>
    callApi<Take>("create_take", {
      shotId,
      modality,
      assetId,
      notes,
      autoSelect,
    }),
  selectTake: (takeId: string) => callApi<Take>("select_take", { takeId }),
  updateTakeTrim: (
    takeId: string,
    trimInMs: number,
    trimOutMs: number | null,
    notes = "",
  ) =>
    callApi<Take>("update_take_trim", {
      takeId,
      trimInMs,
      trimOutMs,
      notes,
    }),
  generateShotTake: (
    shotId: string,
    modality: "video" | "speech",
    confirmPaid = false,
  ) =>
    callApi<GeneratedTakeResult>("generate_shot_take", {
      shotId,
      modality,
      confirmPaid,
    }),
  getAssembly: (videoId: string) =>
    callApi<AssemblyConfig>("get_assembly", { videoId }),
  updateAssembly: (req: UpdateAssemblyRequest) =>
    callApi<AssemblyConfig>(
      "update_assembly",
      req as unknown as Record<string, unknown>,
    ),
  generateVideoAudioTrack: (
    videoId: string,
    modality: "music" | "sfx",
    prompt = "",
    confirmPaid = false,
  ) =>
    callApi<AssemblyTrackResult>("generate_video_audio_track", {
      videoId,
      modality,
      prompt,
      confirmPaid,
    }),
  assembleVideoMaster: (videoId: string) =>
    callApi<AssembleMasterResult>("assemble_video_master", { videoId }),
  proposeDirectorChanges: (
    projectId: string,
    videoId: string | null,
    selectedShotId: string | null,
    note: string,
  ) =>
    callApi<DirectorProposal>("propose_director_changes", {
      projectId,
      ...(videoId ? { videoId } : {}),
      ...(selectedShotId ? { selectedShotId } : {}),
      note,
    }),
  applyDirectorProposal: (projectId: string, changes: ProposedChange[]) =>
    callApi<ApplyDirectorProposalResult>("apply_director_proposal", {
      projectId,
      changes,
    }),
  exportRmProjectBase64: (projectId: string) =>
    callApi<ExportArchiveResult>("export_rmproject_base64", { projectId }),
  importRmProjectBase64: (dataBase64: string) =>
    callApi<ImportProjectResult>("import_rmproject_base64", { dataBase64 }),
  exportRmLibraryBase64: (
    elementIds: string[] = [],
    collectionIds: string[] = [],
  ) =>
    callApi<ExportArchiveResult>("export_rmlibrary_base64", {
      elementIds,
      collectionIds,
    }),
  importRmLibraryBase64: (dataBase64: string) =>
    callApi<ImportLibraryResult>("import_rmlibrary_base64", { dataBase64 }),
};
