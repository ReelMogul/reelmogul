// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  BookOpen,
  CheckCircle2,
  Palette,
  Save,
  Sparkles,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type {
  EffectiveDirection,
  MediaAsset,
  Project,
  StylePreset,
} from "../api/types";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import { blobMediaUrl } from "../lib/mediaUrl";

interface CreativeDirectionRoomProps {
  activeProject: Project | null;
  onMediaGenerated: () => Promise<void>;
}

type DirectionTab = "lookdev" | "bible";

export function CreativeDirectionRoom({
  activeProject,
  onMediaGenerated,
}: CreativeDirectionRoomProps) {
  const [tab, setTab] = useState<DirectionTab>("lookdev");
  const [presets, setPresets] = useState<StylePreset[]>([]);
  const [selectedPresetId, setSelectedPresetId] = useState<string | null>(null);
  const [visualStyle, setVisualStyle] = useState("");
  const [lighting, setLighting] = useState("");
  const [colorPalette, setColorPalette] = useState("");
  const [cameraGrammar, setCameraGrammar] = useState("");
  const [lensLanguage, setLensLanguage] = useState("");
  const [pacing, setPacing] = useState("");
  const [audioMood, setAudioMood] = useState("");
  const [negativePrompt, setNegativePrompt] = useState("");
  const [effective, setEffective] = useState<EffectiveDirection | null>(null);

  // Project Bible fields
  const [logline, setLogline] = useState("");
  const [worldRules, setWorldRules] = useState("");
  const [relationships, setRelationships] = useState("");
  const [continuityNotes, setContinuityNotes] = useState("");
  const [episodeArc, setEpisodeArc] = useState("");

  // Sample look-dev image
  const [sampleAsset, setSampleAsset] = useState<MediaAsset | null>(null);
  const [generatingSample, setGeneratingSample] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const activeProjectIdRef = useRef<string | null>(activeProject?.id ?? null);
  activeProjectIdRef.current = activeProject?.id ?? null;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setSampleAsset(null);
    setNotice(null);
    setError(null);
  }, [activeProject?.id]);

  const loadData = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    try {
      const presetList = await api.listStylePresets();
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setPresets(presetList);

      if (!activeProject) {
        setEffective(null);
        return;
      }
      const [dir, eff, bible] = await Promise.all([
        api.getCreativeDirection(activeProject.id, "project", activeProject.id),
        api.getEffectiveDirection(activeProject.id),
        api.getProjectBible(activeProject.id),
      ]);
      if (!mountedRef.current || seq !== loadSeqRef.current) return;

      if (dir) {
        setSelectedPresetId(dir.preset_id);
        setVisualStyle(dir.visual_style);
        setLighting(dir.lighting);
        setColorPalette(dir.color_palette);
        setCameraGrammar(dir.camera_grammar);
        setLensLanguage(dir.lens_language);
        setPacing(dir.pacing);
        setAudioMood(dir.audio_mood);
        setNegativePrompt(dir.negative_prompt);
      } else {
        setSelectedPresetId(null);
        setVisualStyle("");
        setLighting("");
        setColorPalette("");
        setCameraGrammar("");
        setLensLanguage("");
        setPacing("");
        setAudioMood("");
        setNegativePrompt("");
      }
      setEffective(eff);
      setLogline(bible.logline);
      setWorldRules(bible.world_rules);
      setRelationships(bible.character_relationships);
      setContinuityNotes(bible.continuity_notes);
      setEpisodeArc(bible.episode_arc);
      setError(null);
    } catch (err) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [activeProject]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  const applyPreset = (preset: StylePreset) => {
    setSelectedPresetId(preset.id);
    setVisualStyle(preset.visual_style);
    setLighting(preset.lighting);
    setColorPalette(preset.color_palette);
    setCameraGrammar(preset.camera_grammar);
    setLensLanguage(preset.lens_language);
    setPacing(preset.pacing);
    setAudioMood(preset.audio_mood);
    setNegativePrompt(preset.negative_prompt);
    setNotice(
      `Loaded "${preset.name}" preset — click Save Direction to apply project-wide.`,
    );
  };

  const handleSaveDirection = async () => {
    if (!activeProject || saving) return;
    const targetProjectId = activeProject.id;
    const targetProjectName = activeProject.name;
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      await api.upsertCreativeDirection({
        projectId: targetProjectId,
        scopeKind: "project",
        scopeId: targetProjectId,
        presetId: selectedPresetId,
        visualStyle,
        lighting,
        colorPalette,
        cameraGrammar,
        lensLanguage,
        pacing,
        audioMood,
        negativePrompt,
      });
      const eff = await api.getEffectiveDirection(targetProjectId);
      if (!mountedRef.current || activeProjectIdRef.current !== targetProjectId)
        return;
      setEffective(eff);
      setNotice(`Saved Creative Direction for ${targetProjectName}.`);
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== targetProjectId)
        return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  };

  const handleGenerateLookDevSample = async () => {
    if (!activeProject || generatingSample) return;
    const targetProjectId = activeProject.id;
    const targetProjectName = activeProject.name;
    setGeneratingSample(true);
    setError(null);
    setNotice(null);
    try {
      const spend = await authorizeGenerationSpend("image", 1, 1.0);
      if (!spend.authorized) return;

      const prompt = [
        `Cinematic look-dev hero frame for "${targetProjectName}"`,
        visualStyle && `Style: ${visualStyle}`,
        lighting && `Lighting: ${lighting}`,
        colorPalette && `Palette: ${colorPalette}`,
        lensLanguage && `Lens: ${lensLanguage}`,
      ]
        .filter(Boolean)
        .join(". ");

      const presetSwatch = presets.find(
        (p) => p.id === selectedPresetId,
      )?.swatch_hex;

      const res = await api.submitGenerationJob({
        projectId: targetProjectId,
        targetKind: "lookdev_sample",
        targetId: targetProjectId,
        modality: "image",
        prompt,
        negativePrompt: negativePrompt || null,
        referenceAssetIds: [],
        providerOverride: null,
        modelOverride: null,
        durationSecs: null,
        colorHex: presetSwatch ?? "#f59e0b",
        confirmPaid: spend.confirmPaid,
      });
      if (!mountedRef.current || activeProjectIdRef.current !== targetProjectId)
        return;
      if (res.output_asset) {
        setSampleAsset(res.output_asset);
        setNotice("Generated look-development sample frame.");
        await onMediaGenerated();
      } else {
        setError(res.job.error_message ?? "Look-dev sample generation failed");
      }
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== targetProjectId)
        return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setGeneratingSample(false);
    }
  };

  const handleSaveBible = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeProject || saving) return;
    const targetProjectId = activeProject.id;
    const targetProjectName = activeProject.name;
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      await api.upsertProjectBible({
        projectId: targetProjectId,
        logline,
        worldRules,
        characterRelationships: relationships,
        continuityNotes,
        episodeArc,
      });
      if (!mountedRef.current || activeProjectIdRef.current !== targetProjectId)
        return;
      setNotice(`Saved Project Bible for ${targetProjectName}.`);
    } catch (err) {
      if (!mountedRef.current || activeProjectIdRef.current !== targetProjectId)
        return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  };

  if (!activeProject) {
    return (
      <div
        data-testid="creative-direction-empty"
        className="rm-card rounded-2xl p-10 text-center"
      >
        <h1 className="text-xl font-semibold">Creative Direction</h1>
        <p
          className="mt-2 text-sm"
          style={{ color: "var(--rm-text-secondary)" }}
        >
          Create or select a Project in Studio first to establish its look,
          directorial grammar, and Project Bible.
        </p>
      </div>
    );
  }

  return (
    <div data-testid="creative-direction-room" className="space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Creative Direction
          </h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Define the visual look, lens language, and narrative Bible for{" "}
            <strong>{activeProject.name}</strong> — inherited cleanly down to
            every episode, scene, and shot.
          </p>
        </div>

        <div
          className="inline-flex rounded-xl p-1"
          style={{
            background: "var(--rm-surface)",
            border: "1px solid var(--rm-hairline)",
          }}
        >
          {(
            [
              {
                id: "lookdev",
                label: "Visual Look & Presets",
                icon: Palette,
              },
              { id: "bible", label: "Project Bible", icon: BookOpen },
            ] as const
          ).map((item) => {
            const Icon = item.icon;
            const active = tab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                data-testid={`direction-tab-${item.id}`}
                onClick={() => setTab(item.id)}
                className="flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-medium"
                style={{
                  background: active ? "var(--rm-accent-soft)" : "transparent",
                  color: active
                    ? "var(--rm-accent)"
                    : "var(--rm-text-secondary)",
                }}
              >
                <Icon className="h-3.5 w-3.5" />
                {item.label}
              </button>
            );
          })}
        </div>
      </div>

      {error && (
        <div
          role="alert"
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
          data-testid="direction-notice"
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

      {tab === "lookdev" && (
        <div className="space-y-6">
          {/* Curated Style Preset Gallery */}
          <section className="space-y-3">
            <div className="text-xs font-semibold uppercase tracking-wider" style={{ color: "var(--rm-text-muted)" }}>
              Curated Directorial Presets
            </div>
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {presets.map((preset) => {
                const active = selectedPresetId === preset.id;
                return (
                  <button
                    key={preset.id}
                    type="button"
                    data-testid={`style-preset-${preset.id}`}
                    onClick={() => applyPreset(preset)}
                    className="rm-card flex items-start gap-3 rounded-2xl p-4 text-left"
                    style={{
                      borderColor: active
                        ? "var(--rm-accent)"
                        : "var(--rm-hairline)",
                    }}
                  >
                    <span
                      className="mt-0.5 h-8 w-8 shrink-0 rounded-xl"
                      style={{ background: preset.swatch_hex }}
                    />
                    <div className="min-w-0">
                      <div className="text-sm font-semibold">{preset.name}</div>
                      <div
                        className="mt-0.5 text-xs"
                        style={{ color: "var(--rm-text-secondary)" }}
                      >
                        {preset.tagline}
                      </div>
                    </div>
                  </button>
                );
              })}
            </div>
          </section>

          {/* Detailed Direction Controls + Look-Dev Preview */}
          <div className="grid gap-6 lg:grid-cols-12">
            <section className="rm-card space-y-4 rounded-2xl p-5 lg:col-span-7">
              <div className="grid gap-3 sm:grid-cols-2">
                {[
                  {
                    label: "Visual Style",
                    val: visualStyle,
                    set: setVisualStyle,
                    testId: "dir-visual-style",
                  },
                  {
                    label: "Lighting",
                    val: lighting,
                    set: setLighting,
                    testId: "dir-lighting",
                  },
                  {
                    label: "Color Palette",
                    val: colorPalette,
                    set: setColorPalette,
                    testId: "dir-palette",
                  },
                  {
                    label: "Camera Grammar",
                    val: cameraGrammar,
                    set: setCameraGrammar,
                    testId: "dir-camera",
                  },
                  {
                    label: "Lens Language",
                    val: lensLanguage,
                    set: setLensLanguage,
                    testId: "dir-lens",
                  },
                  {
                    label: "Pacing & Edit Rhythm",
                    val: pacing,
                    set: setPacing,
                    testId: "dir-pacing",
                  },
                  {
                    label: "Audio Mood",
                    val: audioMood,
                    set: setAudioMood,
                    testId: "dir-audio",
                  },
                  {
                    label: "Negative / Avoid",
                    val: negativePrompt,
                    set: setNegativePrompt,
                    testId: "dir-negative",
                  },
                ].map((f) => (
                  <label key={f.label} className="block space-y-1">
                    <span
                      className="text-[11px] font-medium"
                      style={{ color: "var(--rm-text-secondary)" }}
                    >
                      {f.label}
                    </span>
                    <textarea
                      rows={3}
                      value={f.val}
                      onChange={(e) => f.set(e.target.value)}
                      data-testid={f.testId}
                      className="w-full resize-none rounded-xl px-3 py-2 text-xs outline-none"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                    />
                  </label>
                ))}
              </div>

              <div className="flex justify-end">
                <button
                  type="button"
                  disabled={saving}
                  data-testid="save-direction-btn"
                  onClick={() => void handleSaveDirection()}
                  className="flex items-center gap-1.5 rounded-xl px-5 py-2.5 text-xs font-semibold disabled:opacity-40"
                  style={{
                    background: "var(--rm-accent)",
                    color: "var(--rm-accent-ink)",
                  }}
                >
                  <Save className="h-3.5 w-3.5" />
                  {saving ? "Saving..." : "Save Creative Direction"}
                </button>
              </div>
            </section>

            {/* Effective Prompt + Sample Frame Preview */}
            <section className="rm-card flex flex-col justify-between space-y-4 rounded-2xl p-5 lg:col-span-5">
              <div className="space-y-3">
                <div className="text-sm font-semibold">
                  Look-Dev Frame Preview
                </div>
                <div
                  className="overflow-hidden rounded-xl"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline)",
                  }}
                >
                  {sampleAsset ? (
                    <img
                      src={blobMediaUrl(sampleAsset.blob_sha256)}
                      alt="Look-dev sample"
                      data-testid="lookdev-sample-image"
                      className="h-44 w-full object-cover"
                    />
                  ) : (
                    <div
                      className="flex h-44 items-center justify-center px-6 text-center text-xs"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      Generate a quick test frame to validate your visual look
                      before storyboarding.
                    </div>
                  )}
                </div>

                <button
                  type="button"
                  disabled={generatingSample}
                  data-testid="generate-lookdev-btn"
                  onClick={() => void handleGenerateLookDevSample()}
                  className="flex w-full items-center justify-center gap-1.5 rounded-xl px-4 py-2.5 text-xs font-semibold disabled:opacity-40"
                  style={{
                    background: "var(--rm-accent-soft)",
                    color: "var(--rm-accent)",
                  }}
                >
                  <Sparkles className="h-3.5 w-3.5" />
                  {generatingSample
                    ? "Rendering Look-Dev..."
                    : "Generate Look-Dev Sample"}
                </button>
              </div>

              {effective?.compiled_prompt_prefix && (
                <div
                  data-testid="effective-direction-preview"
                  className="rounded-xl p-3 text-xs"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline)",
                    color: "var(--rm-text-secondary)",
                  }}
                >
                  <div
                    className="mb-1 text-[10px] font-semibold uppercase tracking-wider"
                    style={{ color: "var(--rm-text-muted)" }}
                  >
                    Inherited Prompt Prefix
                  </div>
                  {effective.compiled_prompt_prefix}
                </div>
              )}
            </section>
          </div>
        </div>
      )}

      {tab === "bible" && (
        <form
          onSubmit={handleSaveBible}
          data-testid="project-bible-form"
          className="rm-card space-y-4 rounded-2xl p-6"
        >
          {[
            {
              label: "Universe Logline",
              val: logline,
              set: setLogline,
              rows: 2,
              testId: "bible-logline",
              ph: "One or two sentences capturing the core hook of the series or film...",
            },
            {
              label: "World Rules & Setting",
              val: worldRules,
              set: setWorldRules,
              rows: 3,
              testId: "bible-world-rules",
              ph: "Physics, technology constraints, era details, architecture, tone rules...",
            },
            {
              label: "Character Relationships",
              val: relationships,
              set: setRelationships,
              rows: 3,
              testId: "bible-relationships",
              ph: "Key alliances, rivalries, secrets, and character dynamics...",
            },
            {
              label: "Continuity Notes",
              val: continuityNotes,
              set: setContinuityNotes,
              rows: 3,
              testId: "bible-continuity",
              ph: "Props, scars, wardrobe details, and visual facts that must hold across episodes...",
            },
            {
              label: "Episode / Story Arc",
              val: episodeArc,
              set: setEpisodeArc,
              rows: 3,
              testId: "bible-arc",
              ph: "High-level arc across Episode 1, Episode 2, and beyond...",
            },
          ].map((f) => (
            <label key={f.label} className="block space-y-1.5">
              <span className="text-xs font-semibold">{f.label}</span>
              <textarea
                rows={f.rows}
                value={f.val}
                onChange={(e) => f.set(e.target.value)}
                data-testid={f.testId}
                placeholder={f.ph}
                className="w-full resize-none rounded-xl px-3.5 py-2.5 text-sm outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
            </label>
          ))}
          <div className="flex justify-end">
            <button
              type="submit"
              disabled={saving}
              data-testid="save-bible-btn"
              className="flex items-center gap-1.5 rounded-xl px-5 py-2.5 text-xs font-semibold disabled:opacity-40"
              style={{
                background: "var(--rm-accent)",
                color: "var(--rm-accent-ink)",
              }}
            >
              <Save className="h-3.5 w-3.5" />
              {saving ? "Saving..." : "Save Project Bible"}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
