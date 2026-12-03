// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "./api/client";
import type {
  MediaAsset,
  PingInfo,
  ProductionGuide,
  Project,
  StudioSettings,
} from "./api/types";
import { ProductionGuideBanner } from "./components/ProductionGuideBanner";
import { Sidebar } from "./components/Sidebar";
import { WelcomeModal } from "./components/WelcomeModal";
import { setMediaBaseUrl } from "./lib/mediaUrl";
import { ROOMS, type RoomId } from "./lib/rooms";
import { CreativeDirectionRoom } from "./rooms/CreativeDirectionRoom";
import { LibraryRoom } from "./rooms/LibraryRoom";
import { ProductionOfficeRoom } from "./rooms/ProductionOfficeRoom";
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
    ai_mode: "demo",
    onboarding_completed: true,
  });
  const [settingsLoaded, setSettingsLoaded] = useState(false);
  const [welcomeOpen, setWelcomeOpen] = useState(false);

  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectId, setActiveProjectId] = useState<string | null>(null);
  const [activeRoom, setActiveRoom] = useState<RoomId>("studio");

  const [assets, setAssets] = useState<MediaAsset[]>([]);
  const [selectedAsset, setSelectedAsset] = useState<MediaAsset | null>(null);
  const [guide, setGuide] = useState<ProductionGuide | null>(null);
  const [error, setError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const requestIdRef = useRef(0);
  const guideSeqRef = useRef(0);
  const activeProjectIdRef = useRef<string | null>(activeProjectId);
  activeProjectIdRef.current = activeProjectId;
  const settingsRef = useRef<StudioSettings>(settings);
  settingsRef.current = settings;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = settings.theme;
  }, [settings.theme]);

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
      setSettings(loadedSettings);
      setSettingsLoaded(true);
      if (!loadedSettings.onboarding_completed) {
        setWelcomeOpen(true);
      }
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
      setWelcomeOpen(false);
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

  const activeRoomDef = ROOMS.find((r) => r.id === activeRoom) ?? ROOMS[0];
  const activeProject =
    projects.find((p) => p.id === activeProjectId) ?? null;

  return (
    <div
      data-testid="studio-shell"
      data-theme={settings.theme}
      className="flex h-screen w-screen overflow-hidden"
      style={{ background: "var(--rm-canvas)", color: "var(--rm-text)" }}
    >
      <Sidebar
        activeRoom={activeRoom}
        onSelectRoom={setActiveRoom}
        projects={projects}
        activeProjectId={activeProjectId}
        onSelectProject={setActiveProjectId}
        theme={settings.theme === "light" ? "light" : "dark"}
        onToggleTheme={handleToggleTheme}
        onOpenWelcome={() => setWelcomeOpen(true)}
        ping={ping}
        guide={guide}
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
          ) : activeRoom === "storyboard" ? (
            <StoryboardRoom
              activeProject={activeProject}
              onProjectMutated={handleProjectMutated}
            />
          ) : activeRoom === "production-office" ? (
            <ProductionOfficeRoom
              activeProjectId={activeProjectId}
              onMediaGenerated={refresh}
            />
          ) : (
            <section
              data-testid={`room-placeholder-${activeRoom}`}
              className="rm-card rounded-2xl p-8"
            >
              <div
                className="mb-1 text-xs font-semibold uppercase tracking-wider"
                style={{ color: "var(--rm-accent)" }}
              >
                {activeRoomDef.section}
              </div>
              <h1 className="text-2xl font-semibold tracking-tight">
                {activeRoomDef.label}
              </h1>
              <p
                className="mt-2 max-w-xl text-sm"
                style={{ color: "var(--rm-text-secondary)" }}
              >
                {activeRoomDef.tagline}
              </p>
              {activeProject && (
                <div
                  className="mt-5 inline-flex items-center gap-2 rounded-xl px-3.5 py-2 text-xs"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline)",
                  }}
                >
                  Active project: <strong>{activeProject.name}</strong>
                </div>
              )}
            </section>
          )}
        </div>
      </main>

      {settingsLoaded && welcomeOpen && ping && (
        <WelcomeModal
          settings={settings}
          dataDir={ping.data_dir}
          onComplete={handleSaveSettings}
        />
      )}
    </div>
  );
}
