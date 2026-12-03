// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  Activity,
  AlertCircle,
  CheckCircle2,
  Cpu,
  DollarSign,
  KeyRound,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  Sparkles,
  Trash2,
  Wand2,
  XCircle,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type {
  BudgetSummary,
  CostEstimate,
  GenerationJob,
  GenerationJobResult,
  Modality,
  ProviderModelInfo,
  ProviderOverview,
  ProviderStatus,
  ProviderTestResult,
} from "../api/types";
import { blobMediaUrl } from "../lib/mediaUrl";

interface ProductionOfficeRoomProps {
  activeProjectId: string | null;
  onMediaGenerated: () => Promise<void>;
}

type OfficeTab = "providers" | "jobs" | "budget";

const MODALITY_LABELS: Record<Modality, { label: string; hint: string }> = {
  text: { label: "Text & Scripts", hint: "Screenplays, breakdowns, director notes" },
  image: { label: "Images & Stills", hint: "Character sheets, locations, storyboards" },
  video: { label: "Video Takes", hint: "Shot motion generation" },
  speech: { label: "Dialogue / TTS", hint: "Character voice synthesis" },
  music: { label: "Music Score", hint: "Original soundtrack cues" },
  sfx: { label: "Sound Effects", hint: "Foley and atmospheric beds" },
};

function formatUsd(cents: number): string {
  return `$${(cents / 100).toFixed(2)}`;
}

export function ProductionOfficeRoom({
  activeProjectId,
  onMediaGenerated,
}: ProductionOfficeRoomProps) {
  const [tab, setTab] = useState<OfficeTab>("providers");
  const [overview, setOverview] = useState<ProviderOverview | null>(null);
  const [budget, setBudget] = useState<BudgetSummary | null>(null);
  const [jobs, setJobs] = useState<GenerationJob[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Per-provider UI state (never holds persisted keys; inputs stay blank after save)
  const [keyDrafts, setKeyDrafts] = useState<Record<string, string>>({});
  const [urlDrafts, setUrlDrafts] = useState<Record<string, string>>({});
  const [testResults, setTestResults] = useState<
    Record<string, ProviderTestResult>
  >({});
  const [busyProviders, setBusyProviders] = useState<Record<string, number>>(
    {},
  );
  const [busyJobs, setBusyJobs] = useState<Record<string, boolean>>({});

  // Quick Generation Sandbox state
  const [sandboxModality, setSandboxModality] = useState<Modality>("image");
  const [sandboxPrompt, setSandboxPrompt] = useState(
    "1970s orbital lighthouse control room bathed in warm amber console glow",
  );
  const [sandboxEstimate, setSandboxEstimate] = useState<CostEstimate | null>(
    null,
  );
  const [paidConfirmed, setPaidConfirmed] = useState(false);
  const [runningSandbox, setRunningSandbox] = useState(false);
  const [lastResult, setLastResult] = useState<GenerationJobResult | null>(null);

  // Budget form
  const [budgetDollars, setBudgetDollars] = useState("50.00");
  const [budgetDirty, setBudgetDirty] = useState(false);
  const [savingBudget, setSavingBudget] = useState(false);

  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const budgetDirtyRef = useRef(false);
  budgetDirtyRef.current = budgetDirty;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const setProviderBusy = (providerId: string, delta: 1 | -1) => {
    setBusyProviders((prev) => {
      const next = Math.max(0, (prev[providerId] ?? 0) + delta);
      return { ...prev, [providerId]: next };
    });
  };

  const loadAll = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    try {
      const [ov, bud, jobList] = await Promise.all([
        api.getProviderOverview(),
        api.getBudgetSummary(),
        api.listJobs(null, 50),
      ]);
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setOverview(ov);
      setBudget(bud);
      setJobs(jobList);
      if (!budgetDirtyRef.current) {
        setBudgetDollars((bud.limit_cents / 100).toFixed(2));
      }
      setUrlDrafts((prev) => {
        const next = { ...prev };
        for (const p of ov.providers) {
          if (next[p.capabilities.provider_id] === undefined) {
            next[p.capabilities.provider_id] = p.config.base_url;
          }
        }
        return next;
      });
      setError(null);
    } catch (err) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const sandboxDurationSecs = sandboxModality === "video" ? 4.0 : 1.5;

  useEffect(() => {
    let active = true;
    setPaidConfirmed(false);
    void api
      .estimateJobCost(sandboxModality, 1, sandboxDurationSecs)
      .then((est) => {
        if (active) setSandboxEstimate(est);
      })
      .catch(() => {
        if (active) setSandboxEstimate(null);
      });
    return () => {
      active = false;
    };
  }, [sandboxModality, sandboxDurationSecs, overview, budget]);

  const handleSaveKey = async (providerId: string) => {
    const raw = (keyDrafts[providerId] ?? "").trim();
    if (!raw) return;
    setProviderBusy(providerId, 1);
    setError(null);
    setNotice(null);
    try {
      await api.setProviderSecret(providerId, raw);
      if (!mountedRef.current) return;
      setKeyDrafts((prev) => ({ ...prev, [providerId]: "" }));
      setNotice(`Saved API key securely for ${providerId}.`);
      await loadAll();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setProviderBusy(providerId, -1);
    }
  };

  const handleDeleteKey = async (providerId: string) => {
    setProviderBusy(providerId, 1);
    setError(null);
    setNotice(null);
    try {
      await api.deleteProviderSecret(providerId);
      if (!mountedRef.current) return;
      setNotice(`Removed stored API key for ${providerId}.`);
      await loadAll();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setProviderBusy(providerId, -1);
    }
  };

  const handleSaveEndpoint = async (providerId: string) => {
    setProviderBusy(providerId, 1);
    setError(null);
    setNotice(null);
    try {
      await api.updateProviderConfig(
        providerId,
        urlDrafts[providerId] ?? "",
        true,
      );
      if (!mountedRef.current) return;
      setNotice(`Updated endpoint URL for ${providerId}.`);
      await loadAll();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setProviderBusy(providerId, -1);
    }
  };

  const handleTestProvider = async (provider: ProviderStatus) => {
    const pid = provider.capabilities.provider_id;
    setProviderBusy(pid, 1);
    setError(null);
    try {
      const res = await api.testProviderConnection(
        pid,
        provider.capabilities.configurable_base_url
          ? urlDrafts[pid]
          : undefined,
      );
      if (!mountedRef.current) return;
      setTestResults((prev) => ({ ...prev, [pid]: res }));
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setProviderBusy(pid, -1);
    }
  };

  const handleApplyPreset = async (providerId: string) => {
    setProviderBusy(providerId, 1);
    setError(null);
    setNotice(null);
    try {
      await api.applyProviderPresetRoutes(providerId);
      if (!mountedRef.current) return;
      setNotice(`Routed supported modalities to ${providerId}.`);
      await loadAll();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setProviderBusy(providerId, -1);
    }
  };

  const handleUpdateRoute = async (
    modality: Modality,
    providerId: string,
    modelId: string,
  ) => {
    setError(null);
    try {
      await api.updateModalityRoute(modality, providerId, modelId);
      await loadAll();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleRunSandbox = async () => {
    if (!sandboxPrompt.trim() || runningSandbox) return;
    if (sandboxEstimate && !sandboxEstimate.within_budget) return;
    if (sandboxEstimate?.requires_confirmation && !paidConfirmed) return;
    setRunningSandbox(true);
    setError(null);
    setNotice(null);
    try {
      const result = await api.submitGenerationJob({
        projectId: activeProjectId,
        targetKind: "production_office_test",
        targetId: null,
        modality: sandboxModality,
        prompt: sandboxPrompt,
        negativePrompt: null,
        referenceAssetIds: [],
        providerOverride: null,
        modelOverride: null,
        durationSecs: sandboxDurationSecs,
        colorHex: null,
        confirmPaid: Boolean(
          !sandboxEstimate?.requires_confirmation || paidConfirmed,
        ),
      });
      if (!mountedRef.current) return;
      setPaidConfirmed(false);
      setLastResult(result);
      if (result.job.status === "failed") {
        setError(result.job.error_message ?? "Generation job failed");
      } else {
        setNotice(
          `Completed ${result.job.modality} job (${result.job.model_id}) — ${formatUsd(result.job.actual_cost_cents ?? 0)}.`,
        );
      }
      await loadAll();
      if (result.output_asset) {
        await onMediaGenerated();
      }
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setRunningSandbox(false);
    }
  };

  const handleRetryJob = async (job: GenerationJob) => {
    if (busyJobs[job.id]) return;
    const needsConfirm = job.estimated_cost_cents >= 50;
    if (
      needsConfirm &&
      typeof window !== "undefined" &&
      !window.confirm(
        `Retry paid ${job.modality} job estimated at ${formatUsd(job.estimated_cost_cents)}?`,
      )
    ) {
      return;
    }
    setBusyJobs((prev) => ({ ...prev, [job.id]: true }));
    setError(null);
    try {
      const res = await api.retryJob(job.id, needsConfirm);
      if (!mountedRef.current) return;
      if (res.job.status === "failed") {
        setError(res.job.error_message ?? "Retry failed");
      } else {
        setNotice(`Retried job succeeded (${res.job.id}).`);
      }
      await loadAll();
      if (res.output_asset) {
        await onMediaGenerated();
      }
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) {
        setBusyJobs((prev) => ({ ...prev, [job.id]: false }));
      }
    }
  };

  const handleCancelJob = async (jobId: string) => {
    if (busyJobs[jobId]) return;
    setBusyJobs((prev) => ({ ...prev, [jobId]: true }));
    setError(null);
    try {
      await api.cancelJob(jobId);
      await loadAll();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) {
        setBusyJobs((prev) => ({ ...prev, [jobId]: false }));
      }
    }
  };

  const handleSaveBudget = async (e: React.FormEvent) => {
    e.preventDefault();
    const parsed = Number.parseFloat(budgetDollars);
    if (!Number.isFinite(parsed) || parsed < 0 || parsed > 100_000) {
      setError("Enter a valid dollar cap between $0.00 and $100,000.00.");
      return;
    }
    setSavingBudget(true);
    setError(null);
    setNotice(null);
    try {
      const cents = Math.round(parsed * 100);
      const updated = await api.updateBudgetLimit(cents);
      if (!mountedRef.current) return;
      setBudget(updated);
      setBudgetDollars((updated.limit_cents / 100).toFixed(2));
      setBudgetDirty(false);
      setNotice(`Studio budget cap updated to ${formatUsd(updated.limit_cents)}.`);
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setSavingBudget(false);
    }
  };

  const modelsForProvider = (
    providerId: string,
    modality: Modality,
  ): ProviderModelInfo[] => {
    const discovered = testResults[providerId]?.discovered_models ?? [];
    const recommended =
      overview?.providers.find((p) => p.capabilities.provider_id === providerId)
        ?.capabilities.recommended_models ?? [];
    const seen = new Set<string>();
    const combined: ProviderModelInfo[] = [];
    for (const m of [...recommended, ...discovered]) {
      if (m.modalities.includes(modality) && !seen.has(m.id)) {
        seen.add(m.id);
        combined.push(m);
      }
    }
    return combined;
  };

  const effectiveSpent = budget
    ? budget.total_spent_cents + budget.pending_estimated_cents
    : 0;
  const budgetPct = !budget
    ? 0
    : budget.limit_cents > 0
      ? Math.min(100, Math.round((effectiveSpent / budget.limit_cents) * 100))
      : effectiveSpent > 0
        ? 100
        : 0;

  return (
    <div data-testid="production-office-room" className="space-y-7">
      {/* Header + Apple Segmented Tabs */}
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Production Office
          </h1>
          <p
            className="mt-1 text-sm"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Connect AI providers, route models by modality, monitor durable
            jobs, and guard spend.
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
              { id: "providers", label: "Providers & Routing", icon: Cpu },
              {
                id: "jobs",
                label: `Jobs (${jobs.length})`,
                icon: Activity,
              },
              { id: "budget", label: "Budget & Spend", icon: DollarSign },
            ] as const
          ).map((item) => {
            const Icon = item.icon;
            const active = tab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                data-testid={`office-tab-${item.id}`}
                onClick={() => setTab(item.id)}
                className="flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-medium"
                style={{
                  background: active ? "var(--rm-accent-soft)" : "transparent",
                  color: active ? "var(--rm-accent)" : "var(--rm-text-secondary)",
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
          data-testid="office-error"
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
          data-testid="office-notice"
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

      {/* TAB 1: PROVIDERS & ROUTING */}
      {tab === "providers" && overview && (
        <div className="space-y-7">
          {/* Provider Cards */}
          <div className="grid gap-4 lg:grid-cols-3">
            {overview.providers.map((provider) => {
              const pid = provider.capabilities.provider_id;
              const testRes = testResults[pid];
              const isBusy = (busyProviders[pid] ?? 0) > 0;
              return (
                <div
                  key={pid}
                  data-testid={`provider-card-${pid}`}
                  className="rm-card flex flex-col justify-between rounded-2xl p-5"
                >
                  <div className="space-y-4">
                    <div className="flex items-start justify-between gap-2">
                      <div>
                        <h2 className="text-sm font-semibold">
                          {provider.capabilities.display_name}
                        </h2>
                        <p
                          className="mt-1 text-xs"
                          style={{ color: "var(--rm-text-secondary)" }}
                        >
                          {provider.capabilities.subtitle}
                        </p>
                      </div>
                      <span
                        data-testid={`provider-badge-${pid}`}
                        className="shrink-0 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                        style={{
                          background:
                            pid === "demo" || provider.secret.has_key
                              ? "rgba(34, 197, 94, 0.14)"
                              : "var(--rm-elevated)",
                          color:
                            pid === "demo" || provider.secret.has_key
                              ? "var(--rm-success)"
                              : "var(--rm-text-muted)",
                        }}
                      >
                        {pid === "demo"
                          ? "Offline $0"
                          : provider.secret.has_key
                            ? "Key Saved"
                            : "No Key"}
                      </span>
                    </div>

                    {/* Secret Key Controls */}
                    {pid !== "demo" && (
                      <div className="space-y-2">
                        {provider.secret.has_key && (
                          <div
                            data-testid={`secret-status-${pid}`}
                            className="flex items-center justify-between rounded-xl px-3 py-2 text-xs"
                            style={{
                              background: "var(--rm-elevated)",
                              border: "1px solid var(--rm-hairline)",
                            }}
                          >
                            <span className="flex items-center gap-1.5 font-mono">
                              <ShieldCheck
                                className="h-3.5 w-3.5"
                                style={{ color: "var(--rm-success)" }}
                              />
                              {provider.secret.masked_preview}
                            </span>
                            <span
                              className="text-[10px] uppercase"
                              style={{ color: "var(--rm-text-muted)" }}
                            >
                              {provider.secret.source}
                            </span>
                          </div>
                        )}
                        <div className="flex gap-2">
                          <input
                            type="password"
                            value={keyDrafts[pid] ?? ""}
                            onChange={(e) =>
                              setKeyDrafts((prev) => ({
                                ...prev,
                                [pid]: e.target.value,
                              }))
                            }
                            placeholder={
                              pid === "gemini"
                                ? "Paste Gemini AI Studio key..."
                                : "Optional Bearer API key..."
                            }
                            data-testid={`secret-input-${pid}`}
                            className="min-w-0 flex-1 rounded-xl px-3 py-2 text-xs outline-none"
                            style={{
                              background: "var(--rm-elevated)",
                              border: "1px solid var(--rm-hairline-strong)",
                              color: "var(--rm-text)",
                            }}
                          />
                          <button
                            type="button"
                            disabled={isBusy || !(keyDrafts[pid] ?? "").trim()}
                            onClick={() => void handleSaveKey(pid)}
                            data-testid={`save-secret-${pid}`}
                            className="flex items-center gap-1 rounded-xl px-3 py-2 text-xs font-semibold disabled:opacity-40"
                            style={{
                              background: "var(--rm-accent)",
                              color: "var(--rm-accent-ink)",
                            }}
                          >
                            <KeyRound className="h-3.5 w-3.5" />
                            Save
                          </button>
                          {provider.secret.has_key && (
                            <button
                              type="button"
                              disabled={isBusy}
                              onClick={() => void handleDeleteKey(pid)}
                              data-testid={`delete-secret-${pid}`}
                              title="Remove saved API key"
                              className="rounded-xl px-2.5 py-2 text-xs"
                              style={{
                                background: "var(--rm-elevated)",
                                border: "1px solid var(--rm-hairline)",
                                color: "var(--rm-danger)",
                              }}
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </button>
                          )}
                        </div>
                      </div>
                    )}

                    {/* Configurable Base URL (OpenAI-compatible / Ollama / LM Studio) */}
                    {provider.capabilities.configurable_base_url && (
                      <div className="flex gap-2">
                        <input
                          type="url"
                          value={urlDrafts[pid] ?? ""}
                          onChange={(e) =>
                            setUrlDrafts((prev) => ({
                              ...prev,
                              [pid]: e.target.value,
                            }))
                          }
                          placeholder="http://127.0.0.1:11434/v1"
                          data-testid={`baseurl-input-${pid}`}
                          className="min-w-0 flex-1 rounded-xl px-3 py-2 font-mono text-[11px] outline-none"
                          style={{
                            background: "var(--rm-elevated)",
                            border: "1px solid var(--rm-hairline-strong)",
                            color: "var(--rm-text)",
                          }}
                        />
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => void handleSaveEndpoint(pid)}
                          data-testid={`save-baseurl-${pid}`}
                          className="rounded-xl px-3 py-2 text-xs font-medium"
                          style={{
                            background: "var(--rm-elevated)",
                            border: "1px solid var(--rm-hairline-strong)",
                            color: "var(--rm-text)",
                          }}
                        >
                          Save URL
                        </button>
                      </div>
                    )}

                    {/* Test Result Banner */}
                    {testRes && (
                      <div
                        data-testid={`test-result-${pid}`}
                        className="rounded-xl px-3 py-2 text-xs"
                        style={{
                          background: testRes.ok
                            ? "rgba(34, 197, 94, 0.1)"
                            : "rgba(239, 68, 68, 0.1)",
                          border: testRes.ok
                            ? "1px solid rgba(34, 197, 94, 0.25)"
                            : "1px solid rgba(239, 68, 68, 0.25)",
                          color: testRes.ok
                            ? "var(--rm-success)"
                            : "var(--rm-danger)",
                        }}
                      >
                        <div className="font-medium">{testRes.message}</div>
                        {testRes.discovered_models.length > 0 && (
                          <div className="mt-1.5 flex flex-wrap gap-1">
                            {testRes.discovered_models.slice(0, 6).map((m) => (
                              <span
                                key={m.id}
                                className="rounded-md px-1.5 py-0.5 font-mono text-[10px]"
                                style={{
                                  background: "var(--rm-surface)",
                                  color: "var(--rm-text-secondary)",
                                }}
                              >
                                {m.id}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                    )}
                  </div>

                  {/* Card Footer Actions */}
                  <div className="mt-4 flex gap-2 pt-3" style={{ borderTop: "1px solid var(--rm-hairline)" }}>
                    <button
                      type="button"
                      disabled={isBusy}
                      onClick={() => void handleTestProvider(provider)}
                      data-testid={`test-provider-${pid}`}
                      className="flex flex-1 items-center justify-center gap-1.5 rounded-xl px-3 py-2 text-xs font-medium"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline-strong)",
                        color: "var(--rm-text)",
                      }}
                    >
                      <RefreshCw
                        className={`h-3.5 w-3.5 ${isBusy ? "animate-spin" : ""}`}
                      />
                      Test &amp; Discover
                    </button>
                    <button
                      type="button"
                      disabled={isBusy}
                      onClick={() => void handleApplyPreset(pid)}
                      data-testid={`use-preset-${pid}`}
                      className="rounded-xl px-3 py-2 text-xs font-medium"
                      style={{
                        background: "var(--rm-accent-soft)",
                        color: "var(--rm-accent)",
                      }}
                    >
                      Use Default
                    </button>
                  </div>
                </div>
              );
            })}
          </div>

          {/* Modality Routing + Quick Generation Sandbox */}
          <div className="grid gap-6 lg:grid-cols-12">
            {/* Modality Routing Table */}
            <section className="rm-card rounded-2xl p-5 lg:col-span-7">
              <div className="mb-4 flex items-center justify-between">
                <div>
                  <h2 className="text-sm font-semibold">
                    Per-Modality Routing
                  </h2>
                  <p
                    className="text-xs"
                    style={{ color: "var(--rm-text-secondary)" }}
                  >
                    Mix and match providers — e.g. Gemini for scripts/images and
                    Demo for free motion previews.
                  </p>
                </div>
              </div>
              <div className="space-y-2.5">
                {overview.routes.map((route) => {
                  const meta = MODALITY_LABELS[route.modality];
                  const models = modelsForProvider(
                    route.provider_id,
                    route.modality,
                  );
                  return (
                    <div
                      key={route.modality}
                      data-testid={`route-row-${route.modality}`}
                      className="grid grid-cols-12 items-center gap-2 rounded-xl px-3 py-2.5"
                      style={{
                        background: "var(--rm-elevated)",
                        border: "1px solid var(--rm-hairline)",
                      }}
                    >
                      <div className="col-span-4">
                        <div className="text-xs font-medium">{meta.label}</div>
                        <div
                          className="truncate text-[11px]"
                          style={{ color: "var(--rm-text-muted)" }}
                        >
                          {meta.hint}
                        </div>
                      </div>
                      <div className="col-span-4">
                        <select
                          aria-label={`${meta.label} provider`}
                          data-testid={`route-provider-${route.modality}`}
                          value={route.provider_id}
                          onChange={(e) => {
                            const nextProv = e.target.value;
                            const firstModel =
                              modelsForProvider(nextProv, route.modality)[0]
                                ?.id ?? "";
                            void handleUpdateRoute(
                              route.modality,
                              nextProv,
                              firstModel,
                            );
                          }}
                          className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none"
                          style={{
                            background: "var(--rm-surface)",
                            border: "1px solid var(--rm-hairline-strong)",
                            color: "var(--rm-text)",
                          }}
                        >
                          {overview.providers
                            .filter((p) =>
                              p.capabilities.supported_modalities.includes(
                                route.modality,
                              ),
                            )
                            .map((p) => (
                              <option
                                key={p.capabilities.provider_id}
                                value={p.capabilities.provider_id}
                              >
                                {p.capabilities.display_name}
                              </option>
                            ))}
                        </select>
                      </div>
                      <div className="col-span-4">
                        <select
                          aria-label={`${meta.label} model`}
                          data-testid={`route-model-${route.modality}`}
                          value={route.model_id}
                          onChange={(e) =>
                            void handleUpdateRoute(
                              route.modality,
                              route.provider_id,
                              e.target.value,
                            )
                          }
                          className="w-full rounded-lg px-2.5 py-1.5 font-mono text-[11px] outline-none"
                          style={{
                            background: "var(--rm-surface)",
                            border: "1px solid var(--rm-hairline-strong)",
                            color: "var(--rm-text)",
                          }}
                        >
                          {models.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.id}
                            </option>
                          ))}
                          {!models.some((m) => m.id === route.model_id) && (
                            <option value={route.model_id}>
                              {route.model_id}
                            </option>
                          )}
                        </select>
                      </div>
                    </div>
                  );
                })}
              </div>
            </section>

            {/* Quick Generation Sandbox */}
            <section className="rm-card flex flex-col justify-between rounded-2xl p-5 lg:col-span-5">
              <div className="space-y-4">
                <div className="flex items-center justify-between">
                  <div className="flex items-center gap-2">
                    <Wand2
                      className="h-4 w-4"
                      style={{ color: "var(--rm-accent)" }}
                    />
                    <h2 className="text-sm font-semibold">Quick Test Bench</h2>
                  </div>
                  {sandboxEstimate && (
                    <span
                      data-testid="sandbox-cost-estimate"
                      className="rounded-full px-2.5 py-0.5 font-mono text-[11px] font-medium"
                      style={{
                        background: sandboxEstimate.within_budget
                          ? "var(--rm-accent-soft)"
                          : "rgba(239, 68, 68, 0.14)",
                        color: sandboxEstimate.within_budget
                          ? "var(--rm-accent)"
                          : "var(--rm-danger)",
                      }}
                    >
                      Est. {formatUsd(sandboxEstimate.estimated_cost_cents)}
                    </span>
                  )}
                </div>

                <div className="flex flex-wrap gap-1.5">
                  {(["image", "text", "video", "speech"] as const).map((m) => (
                    <button
                      key={m}
                      type="button"
                      data-testid={`sandbox-modality-${m}`}
                      onClick={() => setSandboxModality(m)}
                      className="rounded-lg px-3 py-1 text-xs font-medium capitalize"
                      style={{
                        background:
                          sandboxModality === m
                            ? "var(--rm-accent)"
                            : "var(--rm-elevated)",
                        color:
                          sandboxModality === m
                            ? "var(--rm-accent-ink)"
                            : "var(--rm-text-secondary)",
                      }}
                    >
                      {m}
                    </button>
                  ))}
                </div>

                <textarea
                  rows={3}
                  value={sandboxPrompt}
                  onChange={(e) => setSandboxPrompt(e.target.value)}
                  data-testid="sandbox-prompt-input"
                  placeholder="Describe a character, location, scene beat, or sound cue..."
                  className="w-full resize-none rounded-xl px-3.5 py-2.5 text-sm outline-none"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline-strong)",
                    color: "var(--rm-text)",
                  }}
                />

                {sandboxEstimate?.warning && (
                  <div
                    data-testid="sandbox-budget-warning"
                    className="rounded-xl px-3 py-2 text-xs"
                    style={{
                      background: sandboxEstimate.within_budget
                        ? "var(--rm-accent-soft)"
                        : "rgba(239, 68, 68, 0.12)",
                      color: sandboxEstimate.within_budget
                        ? "var(--rm-accent)"
                        : "var(--rm-danger)",
                    }}
                  >
                    {sandboxEstimate.warning}
                    {sandboxEstimate.within_budget &&
                      sandboxEstimate.requires_confirmation && (
                        <label className="mt-2 flex items-center gap-2 font-medium">
                          <input
                            type="checkbox"
                            checked={paidConfirmed}
                            onChange={(e) => setPaidConfirmed(e.target.checked)}
                          />
                          Authorize estimated spend (
                          {formatUsd(sandboxEstimate.estimated_cost_cents)})
                        </label>
                      )}
                  </div>
                )}

                <button
                  type="button"
                  disabled={
                    runningSandbox ||
                    !sandboxPrompt.trim() ||
                    Boolean(sandboxEstimate && !sandboxEstimate.within_budget) ||
                    Boolean(
                      sandboxEstimate?.requires_confirmation && !paidConfirmed,
                    )
                  }
                  onClick={() => void handleRunSandbox()}
                  data-testid="sandbox-generate-btn"
                  className="flex w-full items-center justify-center gap-2 rounded-xl px-4 py-2.5 text-sm font-semibold disabled:opacity-40"
                  style={{
                    background: "var(--rm-accent)",
                    color: "var(--rm-accent-ink)",
                  }}
                >
                  <Sparkles className="h-4 w-4" />
                  {runningSandbox
                    ? "Generating..."
                    : `Run Test ${sandboxModality.toUpperCase()} Job`}
                </button>

                {/* Live Result Preview */}
                {lastResult && (
                  <div
                    data-testid="sandbox-result"
                    className="rounded-xl p-3"
                    style={{
                      background: "var(--rm-elevated)",
                      border: "1px solid var(--rm-hairline)",
                    }}
                  >
                    <div className="mb-2 flex items-center justify-between text-[11px]">
                      <span className="font-mono">{lastResult.job.model_id}</span>
                      <span
                        className="font-medium uppercase"
                        style={{
                          color:
                            lastResult.job.status === "completed"
                              ? "var(--rm-success)"
                              : "var(--rm-danger)",
                        }}
                      >
                        {lastResult.job.status}
                      </span>
                    </div>
                    {lastResult.output_asset?.kind === "image" && (
                      <img
                        src={blobMediaUrl(lastResult.output_asset.blob_sha256)}
                        alt={lastResult.output_asset.filename}
                        data-testid="sandbox-result-image"
                        className="h-36 w-full rounded-lg object-cover"
                      />
                    )}
                    {lastResult.output_asset?.kind === "video" && (
                      <video
                        src={blobMediaUrl(lastResult.output_asset.blob_sha256)}
                        controls
                        className="h-36 w-full rounded-lg bg-black object-contain"
                      />
                    )}
                    {lastResult.output_asset?.kind === "audio" && (
                      <audio
                        src={blobMediaUrl(lastResult.output_asset.blob_sha256)}
                        controls
                        className="w-full"
                      />
                    )}
                    {lastResult.job.output_text && (
                      <pre
                        data-testid="sandbox-result-text"
                        className="max-h-36 overflow-y-auto whitespace-pre-wrap rounded-lg p-2.5 text-xs"
                        style={{
                          background: "var(--rm-surface)",
                          color: "var(--rm-text-secondary)",
                        }}
                      >
                        {lastResult.job.output_text}
                      </pre>
                    )}
                  </div>
                )}
              </div>
            </section>
          </div>
        </div>
      )}

      {/* TAB 2: DURABLE JOBS QUEUE */}
      {tab === "jobs" && (
        <section className="rm-card rounded-2xl p-5">
          <div className="mb-4 flex items-center justify-between">
            <div>
              <h2 className="text-sm font-semibold">Durable Job History</h2>
              <p
                className="text-xs"
                style={{ color: "var(--rm-text-secondary)" }}
              >
                Persisted in SQLite — interrupted runs automatically reconcile
                on restart so you can retry cleanly.
              </p>
            </div>
            <button
              type="button"
              onClick={() => void loadAll()}
              className="flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-medium"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline)",
                color: "var(--rm-text)",
              }}
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Refresh
            </button>
          </div>

          {jobs.length === 0 ? (
            <div
              className="rounded-xl p-8 text-center text-sm"
              style={{
                background: "var(--rm-elevated)",
                color: "var(--rm-text-muted)",
              }}
            >
              No generation jobs yet. Run a quick test in Providers &amp;
              Routing or generate an asset in the Library.
            </div>
          ) : (
            <div className="space-y-2.5" data-testid="jobs-list">
              {jobs.map((job) => (
                <div
                  key={job.id}
                  data-testid="job-row"
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl px-4 py-3"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline)",
                  }}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className="rounded-md px-2 py-0.5 text-[10px] font-semibold uppercase"
                        style={{
                          background:
                            job.status === "completed"
                              ? "rgba(34, 197, 94, 0.14)"
                              : job.status === "failed"
                                ? "rgba(239, 68, 68, 0.14)"
                                : "var(--rm-accent-soft)",
                          color:
                            job.status === "completed"
                              ? "var(--rm-success)"
                              : job.status === "failed"
                                ? "var(--rm-danger)"
                                : "var(--rm-accent)",
                        }}
                      >
                        {job.status}
                      </span>
                      <span className="text-xs font-semibold uppercase">
                        {job.modality}
                      </span>
                      <span
                        className="font-mono text-[11px]"
                        style={{ color: "var(--rm-text-muted)" }}
                      >
                        {job.provider_id} / {job.model_id}
                      </span>
                      <span
                        className="font-mono text-[11px]"
                        style={{ color: "var(--rm-text-secondary)" }}
                      >
                        {formatUsd(
                          job.actual_cost_cents ?? job.estimated_cost_cents,
                        )}
                      </span>
                    </div>
                    <p
                      className="mt-1 truncate text-xs"
                      style={{ color: "var(--rm-text-secondary)" }}
                    >
                      {job.prompt}
                    </p>
                    {job.error_message && (
                      <p
                        className="mt-1 text-xs"
                        style={{ color: "var(--rm-danger)" }}
                      >
                        {job.error_message}
                      </p>
                    )}
                  </div>

                  <div className="flex items-center gap-2">
                    {(job.status === "failed" ||
                      job.status === "cancelled") && (
                      <button
                        type="button"
                        disabled={Boolean(busyJobs[job.id])}
                        onClick={() => void handleRetryJob(job)}
                        className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-xs font-medium disabled:opacity-40"
                        style={{
                          background: "var(--rm-accent-soft)",
                          color: "var(--rm-accent)",
                        }}
                      >
                        <RotateCcw className="h-3.5 w-3.5" />
                        Retry
                      </button>
                    )}
                    {(job.status === "queued" || job.status === "running") && (
                      <button
                        type="button"
                        disabled={Boolean(busyJobs[job.id])}
                        onClick={() => void handleCancelJob(job.id)}
                        className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-xs font-medium disabled:opacity-40"
                        style={{
                          background: "var(--rm-surface)",
                          color: "var(--rm-danger)",
                        }}
                      >
                        <XCircle className="h-3.5 w-3.5" />
                        Cancel
                      </button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>
      )}

      {/* TAB 3: BUDGET & SPEND */}
      {tab === "budget" && budget && (
        <div className="grid gap-6 lg:grid-cols-12">
          <section className="rm-card space-y-5 rounded-2xl p-6 lg:col-span-7">
            <div className="flex items-end justify-between">
              <div>
                <h2 className="text-sm font-semibold">Studio Spend Guard</h2>
                <p
                  className="mt-0.5 text-xs"
                  style={{ color: "var(--rm-text-secondary)" }}
                >
                  Hard local spending cap enforced before paid provider jobs
                  launch.
                </p>
              </div>
              <div
                data-testid="budget-cap-display"
                className="font-mono text-lg font-semibold"
              >
                {formatUsd(budget.total_spent_cents)}{" "}
                <span
                  className="text-xs font-normal"
                  style={{ color: "var(--rm-text-muted)" }}
                >
                  / {formatUsd(budget.limit_cents)}
                </span>
              </div>
            </div>

            {/* Progress bar */}
            <div
              className="h-2.5 w-full overflow-hidden rounded-full"
              style={{ background: "var(--rm-elevated)" }}
            >
              <div
                className="h-full rounded-full"
                style={{
                  width: `${budgetPct}%`,
                  background:
                    budgetPct >= 90 ? "var(--rm-danger)" : "var(--rm-accent)",
                }}
              />
            </div>

            <div className="grid grid-cols-3 gap-3">
              {[
                {
                  label: "Remaining Cap",
                  val: formatUsd(budget.remaining_cents),
                },
                {
                  label: "Completed Jobs",
                  val: String(budget.completed_jobs),
                },
                {
                  label: "Failed Jobs",
                  val: String(budget.failed_jobs),
                },
              ].map((stat) => (
                <div
                  key={stat.label}
                  className="rounded-xl p-3.5"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline)",
                  }}
                >
                  <div
                    className="text-[11px]"
                    style={{ color: "var(--rm-text-muted)" }}
                  >
                    {stat.label}
                  </div>
                  <div className="mt-1 font-mono text-base font-semibold">
                    {stat.val}
                  </div>
                </div>
              ))}
            </div>
          </section>

          <section className="rm-card rounded-2xl p-6 lg:col-span-5">
            <h2 className="text-sm font-semibold">Monthly Budget Cap (USD)</h2>
            <p
              className="mt-1 text-xs"
              style={{ color: "var(--rm-text-secondary)" }}
            >
              Built-in Demo and local Ollama/LM Studio models are always $0.00.
            </p>
            <form onSubmit={handleSaveBudget} className="mt-4 space-y-3">
              <input
                type="number"
                step="0.50"
                min="0"
                value={budgetDollars}
                onChange={(e) => {
                  setBudgetDirty(true);
                  setBudgetDollars(e.target.value);
                }}
                data-testid="budget-limit-input"
                className="w-full rounded-xl px-3.5 py-2.5 font-mono text-sm outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <button
                type="submit"
                disabled={savingBudget}
                data-testid="save-budget-btn"
                className="w-full rounded-xl px-4 py-2.5 text-sm font-semibold disabled:opacity-40"
                style={{
                  background: "var(--rm-accent)",
                  color: "var(--rm-accent-ink)",
                }}
              >
                {savingBudget ? "Saving..." : "Update Spend Cap"}
              </button>
            </form>
          </section>
        </div>
      )}
    </div>
  );
}
