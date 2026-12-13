// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useCallback, useEffect, useRef, useState } from "react";
import { api, JOBS_CHANGED_EVENT, type JobsChangedPhase } from "../api/client";
import type { GenerationJob, ProviderOverview } from "../api/types";

/** Poll while something renders or a job call is in flight (a long render
 *  keeps its request open). When idle, refresh only on job calls, window
 *  focus or the page becoming visible, so a stopped server isn't hammered. */
const ACTIVE_POLL_MS = 2_000;
const JOB_LIMIT = 100;

export interface ActiveRenders {
  /** Recent jobs, newest first (the shared job history). */
  jobs: GenerationJob[];
  /** Jobs queued or running right now. */
  active: GenerationJob[];
  /** Sum of estimated cost of active jobs, in cents. */
  activeCostCents: number;
  /** Refetch now. */
  refresh: () => Promise<void>;
}

export function isActiveJob(job: GenerationJob): boolean {
  return job.status === "queued" || job.status === "running";
}

export function formatUsd(cents: number): string {
  return `$${(cents / 100).toFixed(2)}`;
}

/** Friendly model name: the catalog's display name, else a tidied model id. */
export function modelDisplayName(
  modelId: string,
  overview: ProviderOverview | null,
): string {
  for (const p of overview?.providers ?? []) {
    const m = p.models.find((mm) => mm.model_id === modelId);
    if (m) return m.display_name;
  }
  return modelId
    .split(/[-_/]+/)
    .filter(Boolean)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(" ");
}

export function providerDisplayName(
  providerId: string,
  overview: ProviderOverview | null,
): string {
  const p = overview?.providers.find((pp) => pp.info.provider_id === providerId);
  return p?.info.display_name ?? providerId;
}

/** Live view of generation jobs shared by the tally light and the render queue. */
export function useActiveRenders(enabled = true): ActiveRenders {
  const [jobs, setJobs] = useState<GenerationJob[]>([]);
  const seqRef = useRef(0);
  const pendingCallsRef = useRef(0);
  const activeCountRef = useRef(0);
  const timerRef = useRef<number | null>(null);
  const mountedRef = useRef(true);

  const fetchJobs = useCallback(async () => {
    const seq = ++seqRef.current;
    try {
      const list = await api.listJobs(null, JOB_LIMIT);
      if (!mountedRef.current || seq !== seqRef.current) return;
      activeCountRef.current = list.filter(isActiveJob).length;
      setJobs(list);
    } catch {
      // Transient; the next poll tries again.
    }
  }, []);

  const schedule = useCallback(() => {
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = null;
    const live = activeCountRef.current > 0 || pendingCallsRef.current > 0;
    if (!live) return;
    timerRef.current = window.setTimeout(async () => {
      timerRef.current = null;
      await fetchJobs();
      if (mountedRef.current) schedule();
    }, ACTIVE_POLL_MS);
  }, [fetchJobs]);

  const refresh = useCallback(async () => {
    await fetchJobs();
    if (mountedRef.current) schedule();
  }, [fetchJobs, schedule]);

  useEffect(() => {
    mountedRef.current = true;
    if (!enabled) return () => {
      mountedRef.current = false;
    };
    void refresh();
    const onChanged = (e: Event) => {
      const phase = (e as CustomEvent<{ phase?: JobsChangedPhase }>).detail?.phase;
      if (phase === "start") pendingCallsRef.current += 1;
      else if (phase === "end")
        pendingCallsRef.current = Math.max(0, pendingCallsRef.current - 1);
      void refresh();
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    const onFocus = () => void refresh();
    window.addEventListener(JOBS_CHANGED_EVENT, onChanged);
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      mountedRef.current = false;
      window.removeEventListener(JOBS_CHANGED_EVENT, onChanged);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = null;
    };
  }, [enabled, refresh]);

  const active = jobs.filter(isActiveJob);
  const activeCostCents = active.reduce(
    (sum, j) => sum + (j.estimated_cost_cents || 0),
    0,
  );
  return { jobs, active, activeCostCents, refresh };
}
