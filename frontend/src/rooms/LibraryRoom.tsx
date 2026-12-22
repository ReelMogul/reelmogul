// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  CheckCircle2,
  FolderPlus,
  Globe,
  Images,
  Layers,
  Link2,
  Lock,
  Plus,
  Sparkles,
  Star,
  Upload,
  Users,
} from "lucide-react";
import {
  type ChangeEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { VoiceCastingPanel } from "../components/VoiceCasting";
import { api } from "../api/client";
import type {
  Collection,
  ElementKind,
  LibraryElement,
  MediaAsset,
  Project,
  ProjectAttachment,
} from "../api/types";
import { authorizeGenerationSpend } from "../lib/confirmSpend";
import { blobMediaUrl, fileToBase64 } from "../lib/mediaUrl";

interface LibraryRoomProps {
  activeProject: Project | null;
  onAssetsChanged: () => Promise<void>;
  /** Opens a character in Character Studio, where casting is done. */
  onOpenCharacter?: (elementId: string) => void;
}

type LibraryScope = "global" | "project";
type LibraryTab = "media" | "collections" | "elements";

const ELEMENT_KINDS: { id: ElementKind; label: string }[] = [
  { id: "character", label: "Character" },
  { id: "location", label: "Location" },
  { id: "prop", label: "Prop" },
  { id: "costume", label: "Costume" },
  { id: "voice", label: "Voice" },
  { id: "vehicle", label: "Vehicle" },
  { id: "creature", label: "Creature" },
  { id: "style", label: "Style" },
  { id: "music", label: "Music" },
  { id: "sound", label: "Sound" },
  { id: "reference", label: "Reference" },
];

const MAX_UPLOAD_BYTES = 48 * 1024 * 1024;

export function LibraryRoom({
  activeProject,
  onAssetsChanged,
  onOpenCharacter,
}: LibraryRoomProps) {
  const [scope, setScope] = useState<LibraryScope>("global");
  const [tab, setTab] = useState<LibraryTab>("media");
  const [assets, setAssets] = useState<MediaAsset[]>([]);
  const [collections, setCollections] = useState<Collection[]>([]);
  const [elements, setElements] = useState<LibraryElement[]>([]);
  const [attachments, setAttachments] = useState<ProjectAttachment[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Quick Generate / Upload media in Library (Day-0, no Project required!)
  const [genPrompt, setGenPrompt] = useState(
    "Weathered 1970s space station commander portrait, warm amber lighting",
  );
  const [generating, setGenerating] = useState(false);
  const [uploading, setUploading] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const angleFileInputRef = useRef<HTMLInputElement | null>(null);

  // Collection creation & inspection
  const [newCollName, setNewCollName] = useState("");
  const [newCollDesc, setNewCollDesc] = useState("");
  const [selectedCollId, setSelectedCollId] = useState<string | null>(null);

  // Element creation & Reference Sheet inspection
  const [newElemKind, setNewElemKind] = useState<ElementKind>("character");
  const [newElemName, setNewElemName] = useState("");
  const [newElemDesc, setNewElemDesc] = useState("");
  const [newElemNotes, setNewElemNotes] = useState("");
  const [selectedElemId, setSelectedElemId] = useState<string | null>(null);

  // Edit / Refine form for selected element
  const [editName, setEditName] = useState("");
  const [editDesc, setEditDesc] = useState("");
  const [editNotes, setEditNotes] = useState("");
  const [angleLabel, setAngleLabel] = useState("Profile");
  const [anglePrompt, setAnglePrompt] = useState("");
  const [generatingAngle, setGeneratingAngle] = useState(false);
  const [uploadingAngle, setUploadingAngle] = useState(false);

  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (!activeProject && scope === "project") {
      setScope("global");
    }
  }, [activeProject, scope]);

  const scopedProjectId =
    scope === "project" && activeProject ? activeProject.id : null;

  useEffect(() => {
    setSelectedElemId(null);
    setSelectedCollId(null);
  }, [scopedProjectId]);

  const loadLibrary = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    try {
      const [allAssets, colls, elems, atts] = await Promise.all([
        api.listMediaAssets(scopedProjectId),
        api.listCollections(scopedProjectId, true),
        api.listLibraryElements(scopedProjectId, true, null),
        activeProject
          ? api.listProjectAttachments(activeProject.id)
          : Promise.resolve([]),
      ]);
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setAssets(allAssets);
      setCollections(colls);
      setElements(elems);
      setAttachments(atts);
      setError(null);
    } catch (err) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [scopedProjectId, activeProject]);

  const loadLibraryRef = useRef(loadLibrary);
  loadLibraryRef.current = loadLibrary;

  useEffect(() => {
    void loadLibrary();
  }, [loadLibrary]);

  const selectedElement =
    elements.find((e) => e.id === selectedElemId) ?? elements[0] ?? null;
  const selectedCollection =
    collections.find((c) => c.id === selectedCollId) ?? collections[0] ?? null;

  useEffect(() => {
    if (selectedElement) {
      setEditName(selectedElement.name);
      setEditDesc(selectedElement.description);
      setEditNotes(selectedElement.prompt_notes);
    }
  }, [
    selectedElement?.id,
    selectedElement?.current_revision,
    selectedElement?.updated_at_ms,
  ]);

  useEffect(() => {
    if (selectedElement) {
      setAnglePrompt(
        `${selectedElement.name} — ${angleLabel} reference view, ${selectedElement.prompt_notes || selectedElement.description}`.trim(),
      );
    }
  }, [
    selectedElement?.id,
    selectedElement?.name,
    selectedElement?.prompt_notes,
    selectedElement?.description,
    angleLabel,
  ]);

  const handleUploadMedia = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || uploading) return;
    if (file.size > MAX_UPLOAD_BYTES) {
      setError(`File "${file.name}" exceeds the 48 MiB upload limit.`);
      return;
    }
    setUploading(true);
    setError(null);
    setNotice(null);
    try {
      const b64 = await fileToBase64(file);
      const uploaded = await api.importMediaBase64(
        file.name,
        b64,
        scopedProjectId,
      );
      if (!mountedRef.current) return;
      setNotice(`Imported "${uploaded.filename}" into ${scope} Library.`);
      await loadLibraryRef.current();
      await onAssetsChanged();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setUploading(false);
    }
  };

  const handleGenerateImage = async () => {
    if (!genPrompt.trim() || generating) return;
    setGenerating(true);
    setError(null);
    setNotice(null);
    try {
      const spend = await authorizeGenerationSpend("image", 1, 1.0);
      if (!spend.authorized) return;
      const res = await api.submitGenerationJob({
        projectId: scopedProjectId,
        targetKind: "library_media",
        targetId: null,
        modality: "image",
        prompt: genPrompt,
        negativePrompt: null,
        referenceAssetIds: [],
        providerOverride: null,
        modelOverride: null,
        durationSecs: null,
        colorHex: null,
        confirmPaid: spend.confirmPaid,
      });
      if (!mountedRef.current) return;
      if (res.output_asset) {
        setNotice(
          `Generated "${res.output_asset.filename}" in ${scope} Library.`,
        );
      } else {
        setError(
          res.job.error_message ?? "Image generation did not produce an asset",
        );
      }
      await loadLibraryRef.current();
      await onAssetsChanged();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setGenerating(false);
    }
  };

  const handleCreateCollection = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newCollName.trim()) return;
    setError(null);
    setNotice(null);
    try {
      const created = await api.createCollection(
        scopedProjectId,
        newCollName,
        newCollDesc,
      );
      setNewCollName("");
      setNewCollDesc("");
      setSelectedCollId(created.id);
      setNotice(`Created collection "${created.name}".`);
      await loadLibrary();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleAddToCollection = async (
    collectionId: string,
    itemType: "asset" | "element",
    itemId: string,
  ) => {
    setError(null);
    try {
      await api.addCollectionItem(collectionId, itemType, itemId);
      setNotice("Added item to collection.");
      await loadLibrary();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleCreateElement = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newElemName.trim()) return;
    setError(null);
    setNotice(null);
    try {
      const created = await api.createLibraryElement({
        projectId: scopedProjectId,
        kind: newElemKind,
        name: newElemName,
        description: newElemDesc,
        promptNotes: newElemNotes,
        initialAssetIds: [],
      });
      setNewElemName("");
      setNewElemDesc("");
      setNewElemNotes("");
      setSelectedElemId(created.id);
      setNotice(`Created ${created.kind} "${created.name}" (v1 draft).`);
      await loadLibrary();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSaveElement = async () => {
    if (!selectedElement) return;
    setError(null);
    setNotice(null);
    try {
      const wasLocked = selectedElement.lifecycle === "locked";
      const updated = await api.updateLibraryElement({
        elementId: selectedElement.id,
        name: editName,
        description: editDesc,
        promptNotes: editNotes,
      });
      setNotice(
        wasLocked
          ? `Forked new draft v${updated.current_revision} (prior locked revision remains untouched!).`
          : `Saved "${updated.name}" (v${updated.current_revision}).`,
      );
      await loadLibrary();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleLifecycle = async (
    elementId: string,
    next: "approved" | "locked",
  ) => {
    setError(null);
    setNotice(null);
    try {
      const updated = await api.setElementLifecycle(elementId, next);
      setNotice(
        next === "locked"
          ? `Locked "${updated.name}" at immutable v${updated.current_revision}.`
          : `Approved "${updated.name}" v${updated.current_revision}.`,
      );
      await loadLibrary();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleGenerateElementAngle = async () => {
    if (!selectedElement || generatingAngle) return;
    setGeneratingAngle(true);
    setError(null);
    setNotice(null);
    try {
      const spend = await authorizeGenerationSpend("image", 1, 1.0);
      if (!spend.authorized) return;
      const refIds = selectedElement.assets.slice(0, 3).map((a) => a.asset_id);
      const res = await api.submitGenerationJob({
        projectId: selectedElement.project_id,
        targetKind: "element_reference",
        targetId: selectedElement.id,
        modality: "image",
        prompt:
          anglePrompt.trim() ||
          `${selectedElement.name} — ${angleLabel} studio reference`,
        negativePrompt: null,
        referenceAssetIds: refIds,
        providerOverride: null,
        modelOverride: null,
        durationSecs: null,
        colorHex: null,
        confirmPaid: spend.confirmPaid,
      });
      if (!mountedRef.current) return;
      if (res.output_asset) {
        await api.addElementAsset(
          selectedElement.id,
          res.output_asset.id,
          angleLabel || "Reference",
          selectedElement.assets.length === 0,
        );
        if (!mountedRef.current) return;
        setNotice(
          `Added "${angleLabel}" reference angle to ${selectedElement.name}.`,
        );
      } else {
        setError(res.job.error_message ?? "Failed to generate angle");
      }
      await loadLibraryRef.current();
      await onAssetsChanged();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setGeneratingAngle(false);
    }
  };

  const handleUploadElementAngle = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || !selectedElement || uploadingAngle) return;
    if (file.size > MAX_UPLOAD_BYTES) {
      setError(`File "${file.name}" exceeds the 48 MiB upload limit.`);
      return;
    }
    setUploadingAngle(true);
    setError(null);
    setNotice(null);
    try {
      const b64 = await fileToBase64(file);
      const uploaded = await api.importMediaBase64(
        file.name,
        b64,
        selectedElement.project_id,
      );
      if (!mountedRef.current) return;
      await api.addElementAsset(
        selectedElement.id,
        uploaded.id,
        angleLabel || "Uploaded",
        selectedElement.assets.length === 0,
      );
      if (!mountedRef.current) return;
      setNotice(
        `Uploaded "${angleLabel || file.name}" angle to ${selectedElement.name}.`,
      );
      await loadLibraryRef.current();
      await onAssetsChanged();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setUploadingAngle(false);
    }
  };

  const handleSetCover = async (elementId: string, elementAssetId: string) => {
    setError(null);
    try {
      await api.setElementCover(elementId, elementAssetId);
      if (!mountedRef.current) return;
      setNotice("Updated primary cover reference.");
      await loadLibraryRef.current();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleAttachToProject = async (
    targetType: "asset" | "element" | "collection",
    targetId: string,
    label: string,
  ) => {
    if (!activeProject) {
      setError("Create or select a Project in Studio first to attach items.");
      return;
    }
    setError(null);
    setNotice(null);
    try {
      const att = await api.attachToProject(
        activeProject.id,
        targetType,
        targetId,
      );
      if (!mountedRef.current) return;
      setNotice(
        att.pinned_revision != null
          ? `Smart-linked "${label}" to ${activeProject.name} (Auto-Pinned v${att.pinned_revision}).`
          : `Smart-linked "${label}" to ${activeProject.name} (live-tracking draft).`,
      );
      await loadLibraryRef.current();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const attachmentFor = (targetType: string, targetId: string) =>
    attachments.find(
      (a) => a.target_type === targetType && a.target_id === targetId,
    );

  return (
    <div data-testid="library-room" className="space-y-6">
      {/* Header + Scope Toggle + Segmented Tabs */}
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Library</h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Upload or AI-generate reference media on Day 0, organize Collections
            &amp; multi-angle Cast/Locations, and Smart-Link into any Project.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {/* Scope Switcher */}
          <div
            className="inline-flex rounded-xl p-1"
            style={{
              background: "var(--rm-surface)",
              border: "1px solid var(--rm-hairline)",
            }}
          >
            <button
              type="button"
              data-testid="library-scope-global"
              onClick={() => setScope("global")}
              className="flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium"
              style={{
                background:
                  scope === "global" ? "var(--rm-accent-soft)" : "transparent",
                color:
                  scope === "global"
                    ? "var(--rm-accent)"
                    : "var(--rm-text-secondary)",
              }}
            >
              <Globe className="h-3.5 w-3.5" />
              Global Studio
            </button>
            <button
              type="button"
              disabled={!activeProject}
              data-testid="library-scope-project"
              onClick={() => setScope("project")}
              className="flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-40"
              style={{
                background:
                  scope === "project" ? "var(--rm-accent-soft)" : "transparent",
                color:
                  scope === "project"
                    ? "var(--rm-accent)"
                    : "var(--rm-text-secondary)",
              }}
            >
              <Layers className="h-3.5 w-3.5" />
              {activeProject ? activeProject.name : "No Project"}
            </button>
          </div>

          {/* Segmented Tabs */}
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
                  id: "media",
                  label: `All Media (${assets.length})`,
                  icon: Images,
                },
                {
                  id: "collections",
                  label: `Collections (${collections.length})`,
                  icon: FolderPlus,
                },
                {
                  id: "elements",
                  label: `Cast & World (${elements.length})`,
                  icon: Users,
                },
              ] as const
            ).map((t) => {
              const Icon = t.icon;
              const active = tab === t.id;
              return (
                <button
                  key={t.id}
                  type="button"
                  data-testid={`library-tab-${t.id}`}
                  onClick={() => setTab(t.id)}
                  className="flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium"
                  style={{
                    background: active ? "var(--rm-accent-soft)" : "transparent",
                    color: active
                      ? "var(--rm-accent)"
                      : "var(--rm-text-secondary)",
                  }}
                >
                  <Icon className="h-3.5 w-3.5" />
                  {t.label}
                </button>
              );
            })}
          </div>
        </div>
      </div>

      {error && (
        <div
          role="alert"
          data-testid="library-error"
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
          data-testid="library-notice"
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

      {/* TAB 1: ALL MEDIA (Day-0 Upload & Generate!) */}
      {tab === "media" && (
        <div className="space-y-6">
          <div className="rm-card flex flex-wrap items-center gap-3 rounded-2xl p-4">
            <input
              type="text"
              value={genPrompt}
              onChange={(e) => setGenPrompt(e.target.value)}
              data-testid="library-gen-prompt"
              placeholder="Generate a reference image directly in Library..."
              className="min-w-[260px] flex-1 rounded-xl px-3.5 py-2 text-sm outline-none"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline-strong)",
                color: "var(--rm-text)",
              }}
            />
            <button
              type="button"
              disabled={generating || !genPrompt.trim()}
              onClick={() => void handleGenerateImage()}
              data-testid="library-gen-image-btn"
              className="flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
              style={{
                background: "var(--rm-accent)",
                color: "var(--rm-accent-ink)",
              }}
            >
              <Sparkles className="h-3.5 w-3.5" />
              {generating ? "Generating..." : "Generate Image"}
            </button>
            <input
              ref={fileInputRef}
              type="file"
              accept="image/*,video/*,audio/*"
              onChange={handleUploadMedia}
              data-testid="library-upload-input"
              className="hidden"
            />
            <button
              type="button"
              disabled={uploading}
              onClick={() => fileInputRef.current?.click()}
              data-testid="library-upload-btn"
              className="flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-medium"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline-strong)",
                color: "var(--rm-text)",
              }}
            >
              <Upload className="h-3.5 w-3.5" />
              {uploading ? "Uploading..." : "Upload Media"}
            </button>
          </div>

          {assets.length === 0 ? (
            <div
              className="rm-card rounded-2xl p-10 text-center text-sm"
              style={{ color: "var(--rm-text-muted)" }}
            >
              No media in this view yet. Generate or upload images above to
              start building your visual library.
            </div>
          ) : (
            <div
              data-testid="library-media-grid"
              className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4"
            >
              {assets.map((asset) => {
                const thumbSha = asset.thumbnail_sha256 ?? asset.blob_sha256;
                const linked = attachmentFor("asset", asset.id);
                return (
                  <div
                    key={asset.id}
                    data-testid="library-media-card"
                    className="rm-card overflow-hidden rounded-2xl"
                  >
                    <div className="h-36 w-full bg-black/50">
                      {asset.kind === "audio" ? (
                        <div className="flex h-full items-center justify-center text-xs text-white/70">
                          AUDIO · {asset.filename}
                        </div>
                      ) : (
                        <img
                          src={blobMediaUrl(thumbSha)}
                          alt={asset.filename}
                          className="h-full w-full object-cover"
                        />
                      )}
                    </div>
                    <div className="space-y-2 p-3">
                      <div className="truncate text-xs font-semibold">
                        {asset.filename}
                      </div>
                      <div
                        className="flex items-center justify-between text-[11px]"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        <span className="uppercase">{asset.kind}</span>
                        <span>{asset.source}</span>
                      </div>
                      {activeProject && asset.project_id === null && (
                        <button
                          type="button"
                          onClick={() =>
                            void handleAttachToProject(
                              "asset",
                              asset.id,
                              asset.filename,
                            )
                          }
                          className="flex w-full items-center justify-center gap-1 rounded-lg px-2.5 py-1.5 text-[11px] font-medium"
                          style={{
                            background: linked
                              ? "rgba(34, 197, 94, 0.14)"
                              : "var(--rm-accent-soft)",
                            color: linked
                              ? "var(--rm-success)"
                              : "var(--rm-accent)",
                          }}
                        >
                          <Link2 className="h-3 w-3" />
                          {linked
                            ? `Linked to ${activeProject.name}`
                            : `Attach to ${activeProject.name}`}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* TAB 2: COLLECTIONS (Apple Photos 2x2 Mosaic Albums) */}
      {tab === "collections" && (
        <div className="grid gap-6 lg:grid-cols-12">
          <div className="space-y-5 lg:col-span-5">
            <form
              onSubmit={handleCreateCollection}
              className="rm-card space-y-3 rounded-2xl p-4"
            >
              <div className="text-xs font-semibold uppercase tracking-wider" style={{ color: "var(--rm-accent)" }}>
                New Collection Album
              </div>
              <input
                type="text"
                value={newCollName}
                onChange={(e) => setNewCollName(e.target.value)}
                data-testid="collection-name-input"
                placeholder="Collection name (e.g. Hero Ship References)"
                className="w-full rounded-xl px-3 py-2 text-sm outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <input
                type="text"
                value={newCollDesc}
                onChange={(e) => setNewCollDesc(e.target.value)}
                placeholder="Optional note or mood description"
                className="w-full rounded-xl px-3 py-2 text-xs outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <button
                type="submit"
                disabled={!newCollName.trim()}
                data-testid="create-collection-btn"
                className="flex w-full items-center justify-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
                style={{
                  background: "var(--rm-accent)",
                  color: "var(--rm-accent-ink)",
                }}
              >
                <Plus className="h-3.5 w-3.5" />
                Create Collection
              </button>
            </form>

            <div className="grid gap-3 sm:grid-cols-2">
              {collections.map((coll) => {
                const active = selectedCollection?.id === coll.id;
                return (
                  <button
                    key={coll.id}
                    type="button"
                    data-testid="collection-card"
                    onClick={() => setSelectedCollId(coll.id)}
                    className="rm-card overflow-hidden rounded-2xl text-left"
                    style={{
                      borderColor: active
                        ? "var(--rm-accent)"
                        : "var(--rm-hairline)",
                    }}
                  >
                    {/* Apple Photos 2x2 Mosaic */}
                    <div
                      className="grid h-28 grid-cols-2 grid-rows-2 gap-0.5"
                      style={{ background: "var(--rm-elevated)" }}
                    >
                      {[0, 1, 2, 3].map((slot) => {
                        const sha = coll.mosaic_shas[slot];
                        return sha ? (
                          <img
                            key={slot}
                            src={blobMediaUrl(sha)}
                            alt=""
                            className="h-full w-full object-cover"
                          />
                        ) : (
                          <div
                            key={slot}
                            style={{ background: "var(--rm-surface)" }}
                          />
                        );
                      })}
                    </div>
                    <div className="p-3">
                      <div className="truncate text-xs font-semibold">
                        {coll.name}
                      </div>
                      <div
                        className="mt-0.5 text-[11px]"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        {coll.item_count} item{coll.item_count === 1 ? "" : "s"}
                      </div>
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Collection Inspector */}
          <div className="lg:col-span-7">
            {selectedCollection ? (
              <div
                data-testid="collection-inspector"
                className="rm-card space-y-4 rounded-2xl p-5"
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div>
                    <h2 className="text-base font-semibold">
                      {selectedCollection.name}
                    </h2>
                    <p
                      className="text-xs"
                      style={{ color: "var(--rm-text-secondary)" }}
                    >
                      {selectedCollection.description ||
                        "Group character looks, location stills, and inspiration media into one reusable album."}
                    </p>
                  </div>
                  {activeProject && selectedCollection.project_id === null && (
                    <button
                      type="button"
                      data-testid="attach-collection-btn"
                      onClick={() =>
                        void handleAttachToProject(
                          "collection",
                          selectedCollection.id,
                          selectedCollection.name,
                        )
                      }
                      className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold"
                      style={{
                        background: "var(--rm-accent)",
                        color: "var(--rm-accent-ink)",
                      }}
                    >
                      <Link2 className="h-3.5 w-3.5" />
                      {attachmentFor("collection", selectedCollection.id)
                        ? `Linked to ${activeProject.name}`
                        : `Attach to ${activeProject.name}`}
                    </button>
                  )}
                </div>

                {/* Items in Collection */}
                <div>
                  <div
                    className="mb-2 text-[11px] font-semibold uppercase tracking-wider"
                    style={{ color: "var(--rm-text-muted)" }}
                  >
                    Items in Collection ({selectedCollection.items.length})
                  </div>
                  {selectedCollection.items.length === 0 ? (
                    <div
                      className="rounded-xl p-5 text-center text-xs"
                      style={{
                        background: "var(--rm-elevated)",
                        color: "var(--rm-text-muted)",
                      }}
                    >
                      Add media assets or Cast &amp; World elements below to
                      populate this collection&apos;s mosaic.
                    </div>
                  ) : (
                    <div className="grid gap-2.5 sm:grid-cols-3">
                      {selectedCollection.items.map((item) => (
                        <div
                          key={item.id}
                          data-testid="collection-member-item"
                          className="overflow-hidden rounded-xl"
                          style={{
                            background: "var(--rm-elevated)",
                            border: "1px solid var(--rm-hairline)",
                          }}
                        >
                          {item.preview_sha256 && (
                            <img
                              src={blobMediaUrl(item.preview_sha256)}
                              alt={item.display_name}
                              className="h-20 w-full object-cover"
                            />
                          )}
                          <div className="p-2">
                            <div className="truncate text-xs font-medium">
                              {item.display_name}
                            </div>
                            <div
                              className="text-[10px] uppercase"
                              style={{ color: "var(--rm-text-muted)" }}
                            >
                              {item.item_type}
                            </div>
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>

                {/* Quick-Add Assets into Collection */}
                {assets.length > 0 && (
                  <div
                    className="pt-3"
                    style={{ borderTop: "1px solid var(--rm-hairline)" }}
                  >
                    <div
                      className="mb-2 text-[11px] font-semibold uppercase tracking-wider"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      Quick-Add Media Assets
                    </div>
                    <div className="flex flex-wrap gap-2">
                      {assets.slice(0, 8).map((a) => (
                        <button
                          key={a.id}
                          type="button"
                          data-testid={`add-asset-to-coll-${a.filename}`}
                          onClick={() =>
                            void handleAddToCollection(
                              selectedCollection.id,
                              "asset",
                              a.id,
                            )
                          }
                          className="flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs"
                          style={{
                            background: "var(--rm-elevated)",
                            border: "1px solid var(--rm-hairline)",
                            color: "var(--rm-text)",
                          }}
                        >
                          <Plus className="h-3 w-3" />
                          {a.filename}
                        </button>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            ) : (
              <div
                className="rm-card rounded-2xl p-10 text-center text-sm"
                style={{ color: "var(--rm-text-muted)" }}
              >
                Create a Collection on the left to group reference images,
                characters, and scene boards.
              </div>
            )}
          </div>
        </div>
      )}

      {/* TAB 3: CAST & WORLD ELEMENTS (Multi-Angle Sheets + Immutable Locks + Smart Link) */}
      {tab === "elements" && (
        <div className="grid gap-6 lg:grid-cols-12">
          {/* Left: Create + List */}
          <div className="space-y-4 lg:col-span-5">
            <form
              onSubmit={handleCreateElement}
              className="rm-card space-y-3 rounded-2xl p-4"
            >
              <div
                className="text-xs font-semibold uppercase tracking-wider"
                style={{ color: "var(--rm-accent)" }}
              >
                New Cast / World Element
              </div>
              <div className="flex gap-2">
                <select
                  value={newElemKind}
                  onChange={(e) =>
                    setNewElemKind(e.target.value as ElementKind)
                  }
                  data-testid="element-kind-select"
                  className="rounded-xl px-3 py-2 text-xs outline-none"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline-strong)",
                    color: "var(--rm-text)",
                  }}
                >
                  {ELEMENT_KINDS.map((k) => (
                    <option key={k.id} value={k.id}>
                      {k.label}
                    </option>
                  ))}
                </select>
                <input
                  type="text"
                  value={newElemName}
                  onChange={(e) => setNewElemName(e.target.value)}
                  data-testid="element-name-input"
                  placeholder="Name (e.g. Captain Mara)"
                  className="min-w-0 flex-1 rounded-xl px-3 py-2 text-sm outline-none"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline-strong)",
                    color: "var(--rm-text)",
                  }}
                />
              </div>
              <input
                type="text"
                value={newElemDesc}
                onChange={(e) => setNewElemDesc(e.target.value)}
                data-testid="element-desc-input"
                placeholder="Role / character bio or location summary"
                className="w-full rounded-xl px-3 py-2 text-xs outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <input
                type="text"
                value={newElemNotes}
                onChange={(e) => setNewElemNotes(e.target.value)}
                data-testid="element-notes-input"
                placeholder="Visual prompt notes (wardrobe, lighting, textures)"
                className="w-full rounded-xl px-3 py-2 text-xs outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <button
                type="submit"
                disabled={!newElemName.trim()}
                data-testid="create-element-btn"
                className="flex w-full items-center justify-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
                style={{
                  background: "var(--rm-accent)",
                  color: "var(--rm-accent-ink)",
                }}
              >
                <Plus className="h-3.5 w-3.5" />
                Add to Library
              </button>
            </form>

            <div className="space-y-2.5">
              {elements.map((elem) => {
                const active = selectedElement?.id === elem.id;
                const linked = attachmentFor("element", elem.id);
                return (
                  <button
                    key={elem.id}
                    type="button"
                    data-testid="element-card"
                    onClick={() => setSelectedElemId(elem.id)}
                    className="rm-card flex w-full items-center gap-3 rounded-2xl p-3 text-left"
                    style={{
                      borderColor: active
                        ? "var(--rm-accent)"
                        : "var(--rm-hairline)",
                    }}
                  >
                    <div
                      className="h-14 w-14 shrink-0 overflow-hidden rounded-xl"
                      style={{ background: "var(--rm-elevated)" }}
                    >
                      {elem.cover_blob_sha256 ? (
                        <img
                          src={blobMediaUrl(elem.cover_blob_sha256)}
                          alt={elem.name}
                          className="h-full w-full object-cover"
                        />
                      ) : (
                        <div className="flex h-full items-center justify-center text-[10px] uppercase opacity-50">
                          {elem.kind.slice(0, 4)}
                        </div>
                      )}
                    </div>
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-sm font-semibold">
                          {elem.name}
                        </span>
                        <span
                          className="rounded-md px-1.5 py-0.5 font-mono text-[10px] uppercase"
                          style={{
                            background:
                              elem.lifecycle === "locked"
                                ? "rgba(34, 197, 94, 0.14)"
                                : "var(--rm-accent-soft)",
                            color:
                              elem.lifecycle === "locked"
                                ? "var(--rm-success)"
                                : "var(--rm-accent)",
                          }}
                        >
                          v{elem.current_revision} {elem.lifecycle}
                        </span>
                      </div>
                      <div
                        className="mt-0.5 truncate text-xs"
                        style={{ color: "var(--rm-text-secondary)" }}
                      >
                        {elem.kind} · {elem.assets.length} angle
                        {elem.assets.length === 1 ? "" : "s"}
                        {linked
                          ? linked.pinned_revision != null
                            ? ` · Pinned v${linked.pinned_revision}`
                            : " · Linked"
                          : ""}
                      </div>
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Right: Multi-Angle Reference Sheet Inspector */}
          <div className="lg:col-span-7">
            {selectedElement ? (
              <div
                data-testid="element-inspector"
                className="rm-card space-y-5 rounded-2xl p-5"
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div>
                    <div className="flex items-center gap-2">
                      <h2
                        data-testid="inspector-element-name"
                        className="text-lg font-semibold"
                      >
                        {selectedElement.name}
                      </h2>
                      <span
                        data-testid="inspector-element-rev"
                        className="rounded-full px-2.5 py-0.5 font-mono text-[11px] font-medium uppercase"
                        style={{
                          background:
                            selectedElement.lifecycle === "locked"
                              ? "rgba(34, 197, 94, 0.14)"
                              : "var(--rm-accent-soft)",
                          color:
                            selectedElement.lifecycle === "locked"
                              ? "var(--rm-success)"
                              : "var(--rm-accent)",
                        }}
                      >
                        v{selectedElement.current_revision}{" "}
                        {selectedElement.lifecycle}
                      </span>
                    </div>
                    <p
                      className="mt-0.5 text-xs uppercase tracking-wider"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      {selectedElement.scope} {selectedElement.kind} ·{" "}
                      {selectedElement.revisions.length} revision
                      {selectedElement.revisions.length === 1 ? "" : "s"}
                    </p>
                  </div>

                  <div className="flex flex-wrap gap-2">
                    {/* Character Studio casts the open project's characters. */}
                    {selectedElement.kind === "character" &&
                      onOpenCharacter &&
                      activeProject &&
                      (selectedElement.project_id === activeProject.id ||
                        attachments.some(
                          (a) => a.target_type === "element" && a.target_id === selectedElement.id,
                        )) && (
                      <button
                        type="button"
                        data-testid="open-character-studio-btn"
                        onClick={() => onOpenCharacter(selectedElement.id)}
                        className="rm-focus flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-medium"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      >
                        Cast in Character Studio
                      </button>
                    )}
                    {selectedElement.lifecycle !== "locked" && (
                      <button
                        type="button"
                        data-testid="lock-element-btn"
                        onClick={() =>
                          void handleLifecycle(selectedElement.id, "locked")
                        }
                        className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold"
                        style={{
                          background: "var(--rm-accent)",
                          color: "var(--rm-accent-ink)",
                        }}
                      >
                        <Lock className="h-3.5 w-3.5" />
                        Lock v{selectedElement.current_revision}
                      </button>
                    )}
                    {activeProject && selectedElement.project_id === null && (
                      <button
                        type="button"
                        data-testid="attach-element-btn"
                        onClick={() =>
                          void handleAttachToProject(
                            "element",
                            selectedElement.id,
                            selectedElement.name,
                          )
                        }
                        className="flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-medium"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      >
                        <Link2 className="h-3.5 w-3.5" />
                        {(() => {
                          const att = attachmentFor(
                            "element",
                            selectedElement.id,
                          );
                          if (!att) return `Attach to ${activeProject.name}`;
                          return att.pinned_revision != null
                            ? `Pinned v${att.pinned_revision} in ${activeProject.name}`
                            : `Linked to ${activeProject.name}`;
                        })()}
                      </button>
                    )}
                  </div>
                </div>

                {/* Multi-Angle Reference Gallery */}
                <div className="space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div
                      className="text-[11px] font-semibold uppercase tracking-wider"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      Reference Angles ({selectedElement.assets.length})
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <select
                        value={angleLabel}
                        onChange={(e) => setAngleLabel(e.target.value)}
                        data-testid="angle-label-select"
                        className="rounded-lg px-2.5 py-1.5 text-xs outline-none"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline-strong)",
                          color: "var(--rm-text)",
                        }}
                      >
                        {[
                          "Front",
                          "Profile",
                          "3/4 Turn",
                          "Wide",
                          "Lighting",
                          "Detail",
                        ].map((lbl) => (
                          <option key={lbl} value={lbl}>
                            {lbl}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        disabled={generatingAngle}
                        onClick={() => void handleGenerateElementAngle()}
                        data-testid="generate-angle-btn"
                        className="flex items-center gap-1 rounded-lg px-3 py-1.5 text-xs font-semibold disabled:opacity-40"
                        style={{
                          background: "var(--rm-accent-soft)",
                          color: "var(--rm-accent)",
                        }}
                      >
                        <Sparkles className="h-3.5 w-3.5" />
                        {generatingAngle ? "Generating..." : "Generate Angle"}
                      </button>
                      <input
                        ref={angleFileInputRef}
                        type="file"
                        accept="image/*"
                        onChange={handleUploadElementAngle}
                        className="hidden"
                      />
                      <button
                        type="button"
                        onClick={() => angleFileInputRef.current?.click()}
                        className="flex items-center gap-1 rounded-lg px-3 py-1.5 text-xs font-medium"
                        style={{
                          background: "var(--rm-elevated)",
                          border: "1px solid var(--rm-hairline)",
                          color: "var(--rm-text)",
                        }}
                      >
                        <Upload className="h-3.5 w-3.5" />
                        Upload
                      </button>
                    </div>
                  </div>

                  {selectedElement.assets.length === 0 ? (
                    <div
                      className="rounded-xl p-6 text-center text-xs"
                      style={{
                        background: "var(--rm-elevated)",
                        color: "var(--rm-text-muted)",
                      }}
                    >
                      No reference angles yet. Click{" "}
                      <strong>Generate Angle</strong> or <strong>Upload</strong>{" "}
                      to build a consistent turnaround sheet.
                    </div>
                  ) : (
                    <div
                      data-testid="element-angles-grid"
                      className="grid gap-3 sm:grid-cols-3"
                    >
                      {selectedElement.assets.map((ea) => (
                        <div
                          key={ea.id}
                          data-testid="element-angle-card"
                          className="overflow-hidden rounded-xl"
                          style={{
                            background: "var(--rm-elevated)",
                            border: ea.is_cover
                              ? "1px solid var(--rm-accent)"
                              : "1px solid var(--rm-hairline)",
                          }}
                        >
                          <img
                            src={blobMediaUrl(
                              ea.asset.thumbnail_sha256 ?? ea.asset.blob_sha256,
                            )}
                            alt={ea.angle_label}
                            className="h-28 w-full object-cover"
                          />
                          <div className="flex items-center justify-between px-2.5 py-2">
                            <span className="text-xs font-medium">
                              {ea.angle_label}
                            </span>
                            {ea.is_cover ? (
                              <span
                                className="flex items-center gap-1 text-[10px] font-semibold uppercase"
                                style={{ color: "var(--rm-accent)" }}
                              >
                                <Star className="h-3 w-3 fill-current" />
                                Cover
                              </span>
                            ) : (
                              selectedElement.lifecycle !== "locked" && (
                                <button
                                  type="button"
                                  onClick={() =>
                                    void handleSetCover(
                                      selectedElement.id,
                                      ea.id,
                                    )
                                  }
                                  className="text-[11px]"
                                  style={{ color: "var(--rm-text-muted)" }}
                                >
                                  Set Cover
                                </button>
                              )
                            )}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>

                {/* Edit / Refine Metadata (Auto-Forks v(N+1) if Locked!) */}
                <div
                  className="space-y-3 pt-4"
                  style={{ borderTop: "1px solid var(--rm-hairline)" }}
                >
                  <div className="flex items-center justify-between">
                    <span
                      className="text-[11px] font-semibold uppercase tracking-wider"
                      style={{ color: "var(--rm-text-muted)" }}
                    >
                      {selectedElement.lifecycle === "locked"
                        ? `Edit to Fork Draft v${selectedElement.current_revision + 1} (v${selectedElement.current_revision} stays immutable)`
                        : "Identity & Visual Prompt Notes"}
                    </span>
                  </div>
                  <input
                    type="text"
                    value={editName}
                    onChange={(e) => setEditName(e.target.value)}
                    data-testid="edit-element-name-input"
                    className="w-full rounded-xl px-3 py-2 text-sm outline-none"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  />
                  <textarea
                    rows={2}
                    value={editDesc}
                    onChange={(e) => setEditDesc(e.target.value)}
                    placeholder="Bio / dramatic role"
                    className="w-full resize-none rounded-xl px-3 py-2 text-xs outline-none"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  />
                  <textarea
                    rows={2}
                    value={editNotes}
                    onChange={(e) => setEditNotes(e.target.value)}
                    placeholder="Prompt notes injected into storyboard & take generation"
                    className="w-full resize-none rounded-xl px-3 py-2 text-xs outline-none"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline-strong)",
                      color: "var(--rm-text)",
                    }}
                  />
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex flex-wrap gap-1.5">
                      {selectedElement.revisions.map((rev) => (
                        <span
                          key={rev.id}
                          className="rounded-md px-2 py-0.5 font-mono text-[10px]"
                          style={{
                            background: "var(--rm-elevated)",
                            color: "var(--rm-text-secondary)",
                          }}
                        >
                          v{rev.revision_number} ({rev.lifecycle})
                        </span>
                      ))}
                    </div>
                    <button
                      type="button"
                      data-testid="save-element-btn"
                      onClick={() => void handleSaveElement()}
                      className="rounded-xl px-4 py-2 text-xs font-semibold"
                      style={{
                        background: "var(--rm-accent)",
                        color: "var(--rm-accent-ink)",
                      }}
                    >
                      {selectedElement.lifecycle === "locked"
                        ? `Create Draft v${selectedElement.current_revision + 1}`
                        : "Save Changes"}
                    </button>
                  </div>
                  <VoiceCastingPanel element={selectedElement} elements={elements} />
                </div>
              </div>
            ) : (
              <div
                className="rm-card rounded-2xl p-10 text-center text-sm"
                style={{ color: "var(--rm-text-muted)" }}
              >
                Create a Character, Location, Prop, or Costume on the left to
                build a locked visual reference sheet.
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
