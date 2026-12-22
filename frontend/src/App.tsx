// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "./api/client";
import type {
  MediaAsset,
  OnboardingStatus,
  PingInfo,
  ProductionGuide,
  Project,
  StudioSettings,
} from "./api/types";
import { DirectorBarModal } from "./components/DirectorBarModal";
import { ProductionGuideBanner } from "./components/ProductionGuideBanner";
import { Sidebar } from "./components/Sidebar";
import { ConnectDrawer } from "./components/setup/ConnectDrawer";
import { SetupScreen } from "./components/setup/SetupScreen";
import { setMediaBaseUrl } from "./lib/mediaUrl";
import { useActiveRenders } from "./lib/useActiveRenders";
import type { RoomId } from "./lib/rooms";
import { CharacterStudioRoom } from "./rooms/CharacterStudioRoom";
import { CreativeDirectionRoom } from "./rooms/CreativeDirectionRoom";
import { DirectorsRoom } from "./rooms/DirectorsRoom";
import { LibraryRoom } from "./rooms/LibraryRoom";
import { ProductionOfficeRoom } from "./rooms/ProductionOfficeRoom";
import { ScreeningRoom } from "./rooms/ScreeningRoom";
import { StoryboardRoom } from "./rooms/StoryboardRoom";
import { StudioRoom } from "./rooms/StudioRoom";
import { WritersRoom } from "./rooms/WritersRoom";

function formatError(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

export default function App() {
  const [ping, setPing] = useState<PingInfo | null>(null);
  const [settings, setSettings] = useState<StudioSettings>({
    theme: "dark",
    ai_mode: "keys",
    // Unknown until the server says otherwise; the studio isn't shown before then.
    onboarding_completed: false,
  });
  const [settingsLoaded, setSettingsLoaded] = useState(false);
  const [connectSignal, setConnectSignal] = useState(0);
  const [servicesNonce, setServicesNonce] = useState(0);

  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectId, setActiveProjectId] = useState<string | null>(null);
  const [activeRoom, setActiveRoom] = useState<RoomId>("studio");
  // The character Character Studio opens on, when another room sends one.
  const [studioCharacterId, setStudioCharacterId] = useState<string | null>(null);

  const [assets, setAssets] = useState<MediaAsset[]>([]);
  const [selectedAsset, setSelectedAsset] = useState<MediaAsset | null>(null);
  const [guide, setGuide] = useState<ProductionGuide | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [directorBarOpen, setDirectorBarOpen] = useState(false);
  const [directorBarContext, setDirectorBarContext] = useState<{
    videoId: string | null;
    shotId: string | null;
  }>({ videoId: null, shotId: null });
  const [screeningRefreshNonce, setScreeningRefreshNonce] = useState(0);
  const [renderQueueSignal, setRenderQueueSignal] = useState(0);

  const mountedRef = useRef(true);
  const requestIdRef = useRef(0);
  const guideSeqRef = useRef(0);
  const activeProjectIdRef = useRef<string | null>(activeProjectId);
  activeProjectIdRef.current = activeProjectId;
  const settingsRef = useRef<StudioSettings>(settings);
  settingsRef.current = settings;

  // First-run setup is open exactly while the server says onboarding isn't done.
  const setupOpen = settingsLoaded && !settings.onboarding_completed;

  // One live view of jobs, shared by the tally light and the render queue.
  const renders = useActiveRenders(settingsLoaded);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = settings.theme;
  }, [settings.theme]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (setupOpen) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setDirectorBarOpen((prev) => !prev);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [setupOpen]);

  useEffect(() => {
    setDirectorBarContext({ videoId: null, shotId: null });
    setDirectorBarOpen(false);
  }, [activeProjectId]);

  const refresh = useCallback(async () => {
    const reqId = ++requestIdRef.current;
    try {
      const [pingInfo, projectList, loadedSettings, assetList] =
        await Promise.all([
          api.ping(),
          api.listProjects(),
          api.getSettings(),
          api.listMediaAssets(null),
        ]);
      if (!mountedRef.current || reqId !== requestIdRef.current) return;
      setMediaBaseUrl(pingInfo.media_base_url);
      setPing(pingInfo);
      setProjects(projectList);
      settingsRef.current = loadedSettings;
      setSettings(loadedSettings);
      setSettingsLoaded(true);
      setActiveProjectId((prev) => {
        if (prev && projectList.some((p) => p.id === prev)) return prev;
        return projectList[0]?.id ?? null;
      });
      setAssets(assetList);
      setSelectedAsset((prev) => {
        if (prev && assetList.some((a) => a.id === prev.id)) return prev;
        return assetList[0] ?? null;
      });
      setError(null);
    } catch (err) {
      if (!mountedRef.current || reqId !== requestIdRef.current) return;
      setError(formatError(err));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const handleSaveSettings = async (next: StudioSettings) => {
    setError(null);
    const reqId = ++requestIdRef.current;
    settingsRef.current = next;
    setSettings(next);
    try {
      const saved = await api.updateSettings(next);
      if (!mountedRef.current || reqId !== requestIdRef.current) return;
      settingsRef.current = saved;
      setSettings(saved);
    } catch (err) {
      if (!mountedRef.current || reqId !== requestIdRef.current) return;
      setError(formatError(err));
    }
  };

  const handleToggleTheme = () => {
    const current = settingsRef.current;
    const nextTheme = current.theme === "dark" ? "light" : "dark";
    void handleSaveSettings({ ...current, theme: nextTheme });
  };

  const handleCreateProject = async (name: string, description: string) => {
    setError(null);
    requestIdRef.current += 1;
    try {
      const created = await api.createProject(
        name,
        description.trim() || null,
      );
      if (!mountedRef.current) return;
      setActiveProjectId(created.id);
      await refresh();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(formatError(err));
      throw err;
    }
  };

  const handleGenerateDemoClip = async () => {
    setError(null);
    requestIdRef.current += 1;
    try {
      const clip = await api.createDemoVideo(
        activeProjectId,
        "Demo Slate",
        "#f59e0b",
      );
      if (!mountedRef.current) return;
      setSelectedAsset(clip);
      await refresh();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(formatError(err));
    }
  };

  const handleUploadMediaFile = async (
    filename: string,
    dataBase64: string,
  ) => {
    setError(null);
    requestIdRef.current += 1;
    try {
      const uploaded = await api.importMediaBase64(
        filename,
        dataBase64,
        activeProjectId,
      );
      if (!mountedRef.current) return;
      setSelectedAsset(uploaded);
      await refresh();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(formatError(err));
    }
  };

  const refreshGuide = useCallback(async (projectId: string | null) => {
    const seq = ++guideSeqRef.current;
    if (!projectId) {
      setGuide(null);
      return;
    }
    try {
      const next = await api.getProductionGuide(projectId);
      if (
        !mountedRef.current ||
        seq !== guideSeqRef.current ||
        activeProjectIdRef.current !== projectId
      ) {
        return;
      }
      setGuide(next);
    } catch {
      // Non-fatal; guide refreshes on next project mutation
    }
  }, []);

  useEffect(() => {
    void refreshGuide(activeProjectId);
  }, [activeProjectId, refreshGuide]);

  const handleProjectMutated = useCallback(async () => {
    await refresh();
    await refreshGuide(activeProjectIdRef.current);
  }, [refresh, refreshGuide]);

  const handleProjectImported = useCallback(
    async (projectId: string) => {
      setActiveProjectId(projectId);
      await refresh();
      await refreshGuide(projectId);
      setScreeningRefreshNonce((n) => n + 1);
    },
    [refresh, refreshGuide],
  );

  const handleOpenDirectorBar = useCallback(
    (videoId: string | null, shotId: string | null) => {
      setDirectorBarContext({ videoId, shotId });
      setDirectorBarOpen(true);
    },
    [],
  );

  const activeProject =
    projects.find((p) => p.id === activeProjectId) ?? null;

  // A character another room asked Character Studio to open belongs to the
  // project that was open then.
  useEffect(() => {
    setStudioCharacterId(null);
  }, [activeProjectId]);

  const handleSetupDone = async (status: OnboardingStatus) => {
    if (status.complete) {
      // Record completion locally so a later settings save (e.g. a theme
      // toggle racing the refresh) can't write `false` back.
      const next = { ...settingsRef.current, onboarding_completed: true };
      settingsRef.current = next;
      setSettings(next);
    }
    await refresh();
  };

  if (!settingsLoaded) {
    return (
      <div
        data-testid="studio-loading"
        className="flex h-screen w-screen items-center justify-center"
        style={{ background: "var(--rm-canvas)", color: "var(--rm-text)" }}
      >
        {error ? (
          <div role="alert" className="max-w-md space-y-3 text-center">
            <p className="text-sm font-semibold">The studio couldn't load.</p>
            <p data-testid="studio-load-error" className="text-sm" style={{ color: "var(--rm-danger)" }}>
              {error}
            </p>
            <button
              type="button"
              data-testid="studio-load-retry"
              onClick={() => {
                setError(null);
                void refresh();
              }}
              className="rm-focus rounded-lg px-4 py-2 text-sm font-semibold"
              style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
            >
              Retry
            </button>
          </div>
        ) : (
          <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
            Opening the studio…
          </p>
        )}
      </div>
    );
  }

  return (
    <>
      <div
        data-testid="studio-shell"
        data-theme={settings.theme}
        className="flex h-screen w-screen overflow-hidden"
        style={{ background: "var(--rm-canvas)", color: "var(--rm-text)" }}
        inert={setupOpen}
        aria-hidden={setupOpen || undefined}
      >
        <Sidebar
          activeRoom={activeRoom}
          onSelectRoom={setActiveRoom}
          projects={projects}
          activeProjectId={activeProjectId}
          onSelectProject={setActiveProjectId}
          theme={settings.theme === "light" ? "light" : "dark"}
          onToggleTheme={handleToggleTheme}
          onOpenConnect={() => setConnectSignal((n) => n + 1)}
          ping={ping}
          guide={guide}
          activeRenderCount={renders.active.length}
          activeRenderCostCents={renders.activeCostCents}
          onOpenRenderQueue={() => {
            setActiveRoom("production-office");
            setRenderQueueSignal((n) => n + 1);
          }}
        />

        <main className="flex-1 overflow-y-auto px-8 py-7">
          <div className="mx-auto max-w-6xl">
            {guide &&
              activeProject &&
              guide.project_id === activeProject.id &&
              activeRoom !== "production-office" && (
              <ProductionGuideBanner
                guide={guide}
                activeRoom={activeRoom}
                onNavigate={setActiveRoom}
              />
            )}
            {activeRoom === "studio" ? (
              <StudioRoom
                ping={ping}
                projects={projects}
                activeProjectId={activeProjectId}
                onSelectProject={setActiveProjectId}
                onCreateProject={handleCreateProject}
                assets={assets}
                selectedAsset={selectedAsset}
                onSelectAsset={setSelectedAsset}
                onGenerateDemoClip={handleGenerateDemoClip}
                onUploadMediaFile={handleUploadMediaFile}
                onReportError={setError}
                error={error}
              />
            ) : activeRoom === "library" ? (
              <LibraryRoom
                activeProject={activeProject}
                onAssetsChanged={handleProjectMutated}
                onOpenCharacter={(elementId) => {
                  setStudioCharacterId(elementId);
                  setActiveRoom("character-studio");
                }}
              />
            ) : activeRoom === "creative-direction" ? (
              <CreativeDirectionRoom
                activeProject={activeProject}
                onMediaGenerated={handleProjectMutated}
              />
            ) : activeRoom === "writers-room" ? (
              <WritersRoom
                activeProject={activeProject}
                onNavigate={setActiveRoom}
                onProjectMutated={handleProjectMutated}
              />
            ) : activeRoom === "character-studio" ? (
              <CharacterStudioRoom
                // A new room per project: nothing asked of one project can
                // land in another's.
                key={activeProject?.id ?? "no-project"}
                activeProject={activeProject}
                openCharacterId={studioCharacterId}
                onNavigate={setActiveRoom}
                onProjectMutated={handleProjectMutated}
              />
            ) : activeRoom === "storyboard" ? (
              <StoryboardRoom
                activeProject={activeProject}
                onNavigate={setActiveRoom}
                onProjectMutated={handleProjectMutated}
              />
            ) : activeRoom === "directors-room" ? (
              <DirectorsRoom
                activeProject={activeProject}
                onNavigate={setActiveRoom}
                onProjectMutated={handleProjectMutated}
                refreshNonce={screeningRefreshNonce}
              />
            ) : activeRoom === "screening-room" ? (
              <ScreeningRoom
                activeProject={activeProject}
                onOpenDirectorBar={handleOpenDirectorBar}
                onProjectMutated={handleProjectMutated}
                onProjectImported={handleProjectImported}
                refreshNonce={screeningRefreshNonce}
              />
            ) : (
              <ProductionOfficeRoom
                key={servicesNonce}
                activeProjectId={activeProjectId}
                onMediaGenerated={refresh}
                renders={renders}
                renderQueueSignal={renderQueueSignal}
                onRenderQueueShown={() => setRenderQueueSignal(0)}
              />
            )}
          </div>
        </main>

        <DirectorBarModal
          open={directorBarOpen}
          activeProject={activeProject}
          videoId={directorBarContext.videoId}
          selectedShotId={directorBarContext.shotId}
          onClose={() => setDirectorBarOpen(false)}
          onApplied={async () => {
            setScreeningRefreshNonce((n) => n + 1);
            await handleProjectMutated();
          }}
        />

        <ConnectDrawer
          openSignal={connectSignal}
          suppressed={setupOpen}
          onChanged={() => setServicesNonce((n) => n + 1)}
        />
      </div>

      {setupOpen && (
        <SetupScreen dataDir={ping?.data_dir ?? ""} onDone={handleSetupDone} />
      )}
    </>
  );
}
