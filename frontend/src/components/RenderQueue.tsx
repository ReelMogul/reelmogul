// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { forwardRef, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type { GenerationJob, ProviderOverview } from "../api/types";
import { TASK_ONE } from "../lib/setup";
import {
  formatUsd,
  modelDisplayName,
  providerDisplayName,
} from "../lib/useActiveRenders";

interface RenderQueueProps {
  active: GenerationJob[];
  overview: ProviderOverview | null;
  onChanged: () => Promise<void> | void;
}

function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

function truncate(text: string, max: number): string {
  const t = text.trim();
  return t.length > max ? `${t.slice(0, max - 1).trimEnd()}…` : t;
}

function taskLabel(job: GenerationJob): string {
  if (job.task) return TASK_ONE[job.task];
  const m = job.modality;
  return m.charAt(0).toUpperCase() + m.slice(1);
}

/** "Rendering now": live, cancellable jobs at the top of the Jobs tab. */
export const RenderQueue = forwardRef<HTMLHeadingElement, RenderQueueProps>(
  function RenderQueue({ active, overview, onChanged }, headingRef) {
    const [now, setNow] = useState(() => Date.now());
    const hasActive = active.length > 0;

    useEffect(() => {
      if (!hasActive) return;
      const id = window.setInterval(() => setNow(Date.now()), 1000);
      return () => window.clearInterval(id);
    }, [hasActive]);

    return (
      <section
        data-testid="render-queue"
        aria-labelledby="render-queue-title"
        className="rm-card rounded-2xl p-5"
      >
        <h2
          id="render-queue-title"
          ref={headingRef}
          tabIndex={-1}
          className="rm-focus mb-3 text-sm font-semibold"
        >
          Rendering now
        </h2>
        {!hasActive ? (
          <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
            Nothing is rendering.
          </p>
        ) : (
          <ul className="space-y-2.5">
            {active.map((job) => (
              <RenderRow
                key={job.id}
                job={job}
                overview={overview}
                now={now}
                onChanged={onChanged}
              />
            ))}
          </ul>
        )}
      </section>
    );
  },
);

interface RenderRowProps {
  job: GenerationJob;
  overview: ProviderOverview | null;
  now: number;
  onChanged: () => Promise<void> | void;
}

function RenderRow({ job, overview, now, onChanged }: RenderRowProps) {
  const [confirming, setConfirming] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const keepRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (confirming) keepRef.current?.focus();
  }, [confirming]);

  const close = () => {
    setConfirming(false);
    cancelRef.current?.focus();
  };

  const stop = async () => {
    setStopping(true);
    setError(null);
    try {
      await api.cancelJob(job.id);
      await onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setStopping(false);
    }
  };

  const started = job.started_at_ms ? Number(job.started_at_ms) : null;
  const elapsed = started ? formatElapsed(now - started) : null;
  const pct =
    job.progress !== null && job.progress !== undefined
      ? Math.round(Math.min(1, Math.max(0, job.progress)) * 100)
      : null;
  const cost = formatUsd(job.estimated_cost_cents);
  const model = modelDisplayName(job.model_id, overview);
  const provider = providerDisplayName(job.provider_id, overview);
  const confirmId = `cancel-render-${job.id}`;

  return (
    <li
      data-testid="render-row"
      className="rounded-xl px-4 py-3"
      style={{
        background: "var(--rm-elevated)",
        border: "1px solid var(--rm-hairline)",
      }}
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
            <span className="text-sm font-semibold">{taskLabel(job)}</span>
            <span className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
              {model} on {provider}
            </span>
          </div>
          <p
            className="mt-1 truncate text-xs"
            title={job.prompt}
            style={{ color: "var(--rm-text-secondary)" }}
          >
            {truncate(job.prompt, 140)}
          </p>
          <div
            className="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs tabular-nums"
            style={{ color: "var(--rm-text-muted)" }}
          >
            <span>
              {job.status === "queued"
                ? "Waiting to start"
                : elapsed
                  ? `Running for ${elapsed}`
                  : "Running"}
            </span>
            {pct !== null && <span>{pct}% done</span>}
            <span>About {cost}</span>
          </div>
          <div
            role="progressbar"
            aria-label={`${taskLabel(job)} progress`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={pct ?? undefined}
            aria-valuetext={pct === null ? "In progress" : `${pct}%`}
            className="mt-2 h-1.5 w-full overflow-hidden rounded-full"
            style={{ background: "var(--rm-hover)" }}
          >
            {pct !== null ? (
              <div
                className="h-full rounded-full"
                style={{ width: `${pct}%`, background: "var(--rm-accent)" }}
              />
            ) : (
              <div
                className="rm-indeterminate h-full w-2/5 rounded-full"
                style={{ background: "var(--rm-accent)", opacity: 0.7 }}
              />
            )}
          </div>
        </div>
        <button
          ref={cancelRef}
          type="button"
          onClick={() => setConfirming(true)}
          disabled={stopping}
          aria-expanded={confirming}
          aria-controls={confirming ? confirmId : undefined}
          className="rm-focus rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-40"
          style={{
            background: "var(--rm-surface)",
            border: "1px solid var(--rm-hairline-strong)",
            color: "var(--rm-text)",
          }}
        >
          Cancel
        </button>
      </div>

      {confirming && (
        <div
          id={confirmId}
          data-testid="cancel-render-confirm"
          role="group"
          aria-label="Stop this render?"
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.stopPropagation();
              close();
            }
          }}
          className="mt-3 rounded-lg px-3.5 py-3 text-xs"
          style={{
            background: "var(--rm-surface)",
            border: "1px solid var(--rm-hairline-strong)",
          }}
        >
          <p className="font-semibold" style={{ color: "var(--rm-text)" }}>
            Stop this render?
          </p>
          <p className="mt-1" style={{ color: "var(--rm-text-secondary)" }}>
            Work already started may still be charged (about {cost}). The result
            will be discarded.
          </p>
          {error && (
            <p role="alert" className="mt-2" style={{ color: "var(--rm-danger)" }}>
              {error}
            </p>
          )}
          <div className="mt-3 flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void stop()}
              disabled={stopping}
              className="rm-focus rounded-lg px-3 py-1.5 text-xs font-semibold disabled:opacity-40"
              style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
            >
              {stopping ? "Stopping…" : "Stop render"}
            </button>
            <button
              ref={keepRef}
              type="button"
              onClick={close}
              disabled={stopping}
              className="rm-focus rounded-lg px-3 py-1.5 text-xs font-medium"
              style={{
                background: "var(--rm-elevated)",
                border: "1px solid var(--rm-hairline)",
                color: "var(--rm-text)",
              }}
            >
              Keep rendering
            </button>
          </div>
        </div>
      )}
    </li>
  );
}
