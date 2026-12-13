// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { Loader2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../../api/client";
import type {
  CostEstimate,
  GateItem,
  OnboardingStatus,
  ProductionTask,
  ProviderOverview,
  StudioNeed,
} from "../../api/types";
import { useFocusTrap } from "../../lib/focusTrap";
import { blobMediaUrl } from "../../lib/mediaUrl";
import { failureDirection, failureKindOf, plainMessage, providerName } from "../../lib/setup";
import { CallSheet } from "./CallSheet";
import { CrewPanel } from "./CrewPanel";

interface SetupScreenProps {
  dataDir: string;
  /** Called with the server's status once onboarding is recorded complete. */
  onDone: (status: OnboardingStatus) => Promise<void> | void;
}

/**
 * First-run setup. The studio opens only after a real logline and a frame
 * painted from it have come back from connected services; the server enforces
 * the same rule.
 */
export function SetupScreen({ dataDir, onDone }: SetupScreenProps) {
  const [overview, setOverview] = useState<ProviderOverview | null>(null);
  const [onboarding, setOnboarding] = useState<OnboardingStatus | null>(null);
  const [fresh, setFresh] = useState<StudioNeed[]>([]);
  const [running, setRunning] = useState<ProductionTask | null>(null);
  const [testError, setTestError] = useState<Partial<Record<ProductionTask, string>>>({});
  const [frameCost, setFrameCost] = useState<CostEstimate | null>(null);
  const [focusNeed, setFocusNeed] = useState<StudioNeed | null>(null);
  const [finishing, setFinishing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const mounted = useRef(true);
  const dialogRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const crewRef = useRef<HTMLElement>(null);
  useFocusTrap(dialogRef, true, titleRef);

  const askConnect = useCallback((need: StudioNeed) => {
    setFocusNeed(need);
    crewRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
  }, []);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const load = useCallback(async (newlyCovered?: StudioNeed[]) => {
    try {
      const ov = await api.getProviderOverview();
      if (!mounted.current) return;
      setOverview(ov);
      setOnboarding(ov.onboarding);
      setLoadError(null);
      if (newlyCovered?.length) setFresh(newlyCovered);
    } catch (err) {
      if (mounted.current) setLoadError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const imageGate = onboarding?.gate.find((g) => g.task === "storyboard_still");
  useEffect(() => {
    if (!imageGate?.routed) {
      setFrameCost(null);
      return;
    }
    let active = true;
    void api
      .estimateJobCost("image", 1, 0, null, "storyboard_still")
      .then((e) => active && setFrameCost(e))
      .catch(() => active && setFrameCost(null));
    return () => {
      active = false;
    };
  }, [imageGate?.routed, imageGate?.provider_id, imageGate?.model_id]);

  const runTest = async (task: ProductionTask) => {
    setRunning(task);
    setTestError((e) => ({ ...e, [task]: undefined }));
    try {
      const st = await api.runOnboardingProbe(task, true);
      if (!mounted.current) return;
      setOnboarding(st);
      const item = st.gate.find((g) => g.task === task);
      if (item && !item.proven) {
        const kind = failureKindOf(item.message);
        setTestError((e) => ({
          ...e,
          [task]: failureDirection(kind) ?? plainMessage(item.message),
        }));
      }
      await load();
    } catch (err) {
      if (!mounted.current) return;
      const msg = err instanceof Error ? err.message : String(err);
      setTestError((e) => ({
        ...e,
        [task]: failureDirection(failureKindOf(msg)) ?? plainMessage(msg),
      }));
    } finally {
      if (mounted.current) setRunning(null);
    }
  };

  const finish = async () => {
    setFinishing(true);
    try {
      const status = await api.completeOnboarding();
      await onDone(status);
    } catch (err) {
      if (mounted.current) setLoadError(plainMessage(err instanceof Error ? err.message : String(err)));
    } finally {
      if (mounted.current) setFinishing(false);
    }
  };

  const writing = onboarding?.gate.find((g) => g.task === "screenplay");
  const canFinish = onboarding?.can_finish ?? false;
  const blocker = !writing?.routed
    ? "Connect a service that writes."
    : !imageGate?.routed
      ? "Connect a service that makes images."
      : !writing.proven
        ? "Run the writing test."
        : !imageGate.proven
          ? "Run the image test."
          : null;

  return (
    <div
      ref={dialogRef}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-labelledby="setup-title"
      data-testid="setup-screen"
      className="fixed inset-0 z-50 overflow-y-auto"
      style={{ background: "var(--rm-canvas)" }}
    >
      <div className="mx-auto max-w-6xl px-8 py-10">
        <header className="mb-8 flex flex-wrap items-end justify-between gap-4">
          <div className="max-w-2xl">
            <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
              ReelMogul Studio
            </p>
            <h1
              ref={titleRef}
              id="setup-title"
              tabIndex={-1}
              className="mt-1 text-3xl font-semibold tracking-tight outline-none"
            >
              Staff your studio
            </h1>
            <p className="mt-2 text-[15px] leading-relaxed" style={{ color: "var(--rm-text-secondary)" }}>
              Each department needs a service that can do its job. Connect at least one that
              writes and one that makes images, then run a quick screen test.
            </p>
          </div>
          <p className="max-w-xs truncate text-xs" style={{ color: "var(--rm-text-muted)" }} title={dataDir}>
            Studio files: <span className="font-mono">{dataDir}</span>
          </p>
        </header>

        {loadError && (
          <p role="alert" className="mb-4 text-sm" style={{ color: "var(--rm-danger)" }}>
            {loadError}
          </p>
        )}

        {!overview ? (
          <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
            Loading services…
          </p>
        ) : (
          <div className="grid gap-10 lg:grid-cols-[minmax(0,1.15fr)_minmax(0,1fr)]">
            <div className="space-y-6">
              <CallSheet
                overview={overview}
                mode="setup"
                onboarding={onboarding}
                freshNeeds={fresh}
                onAskConnect={askConnect}
              />

              <section aria-labelledby="screen-test" className="rm-sheet rounded-[3px] py-6 pl-12 pr-7">
                <h2 id="screen-test" className="text-lg font-bold tracking-tight">
                  Screen test
                </h2>
                <p className="mb-4 text-xs" style={{ color: "var(--rm-ink-soft)" }}>
                  Real generations from your connected services, so you know they work.
                </p>
                <ol className="space-y-4 text-[13px]">
                  <TestStep
                    n={1}
                    title="Write a logline"
                    item={writing}
                    overview={overview}
                    running={running === "screenplay"}
                    disabled={running !== null || !writing?.routed}
                    action="Write it"
                    error={testError.screenplay}
                    onRun={() => void runTest("screenplay")}
                  />
                  <TestStep
                    n={2}
                    title="Paint its opening frame"
                    item={imageGate}
                    overview={overview}
                    running={running === "storyboard_still"}
                    disabled={running !== null || !imageGate?.routed || !writing?.proven}
                    action={
                      frameCost && frameCost.estimated_cost_cents > 0
                        ? `Paint it (about ${frameCost.estimated_cost_cents}¢)`
                        : "Paint it"
                    }
                    error={testError.storyboard_still}
                    onRun={() => void runTest("storyboard_still")}
                  />
                </ol>
              </section>
            </div>

            <aside ref={crewRef} className="scroll-mt-6">
              <h2 className="mb-1 text-lg font-semibold tracking-tight">Hire crew</h2>
              <p className="mb-5 text-sm" style={{ color: "var(--rm-text-secondary)" }}>
                Claude, ChatGPT and Gemini subscriptions don't include API access. Each
                service below says where to create a key.
              </p>
              <CrewPanel overview={overview} onChanged={load} focusNeed={focusNeed} />
            </aside>
          </div>
        )}

        <footer
          className="sticky bottom-0 mt-10 flex flex-wrap items-center justify-end gap-4 border-t py-4"
          style={{ background: "var(--rm-canvas)", borderColor: "var(--rm-hairline)" }}
        >
          {blocker && (
            <p data-testid="setup-blocker" className="text-sm" style={{ color: "var(--rm-text-secondary)" }}>
              {blocker}
            </p>
          )}
          <button
            type="button"
            data-testid="setup-open-studio"
            disabled={!canFinish || finishing}
            onClick={() => void finish()}
            className="rm-focus rounded-xl px-6 py-3 text-sm font-semibold transition-opacity disabled:opacity-40"
            style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
          >
            {finishing ? "Opening" : "Open the studio"}
          </button>
        </footer>
      </div>
    </div>
  );
}

function TestStep({
  n,
  title,
  item,
  overview,
  running,
  disabled,
  action,
  error,
  onRun,
}: {
  n: number;
  title: string;
  item: GateItem | undefined;
  overview: ProviderOverview;
  running: boolean;
  disabled: boolean;
  action: string;
  error?: string;
  onRun: () => void;
}) {
  const who =
    item?.provider_id && item.model_id
      ? `${item.model_id}, ${providerName(overview, item.provider_id)}`
      : null;
  return (
    <li data-testid={`screen-test-${item?.task ?? n}`} className="grid grid-cols-[1.5rem_1fr] gap-x-2">
      <span className="font-bold">{n}.</span>
      <div className="min-w-0 space-y-2">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <span className="font-bold">{title}</span>
          {item?.proven ? (
            <span style={{ color: "var(--rm-ink-ok)" }}>✓ worked</span>
          ) : (
            <button
              type="button"
              disabled={disabled}
              onClick={onRun}
              data-testid={`run-test-${item?.task ?? n}`}
              className="rm-focus inline-flex items-center gap-1.5 rounded-[2px] px-3 py-1 font-bold disabled:opacity-40"
              style={{ background: "var(--rm-ink)", color: "var(--rm-paper)" }}
            >
              {running && <Loader2 className="h-3 w-3 animate-spin" />}
              {running ? "Working" : action}
            </button>
          )}
        </div>
        {who && (
          <div className="text-[11px]" style={{ color: "var(--rm-ink-faint)" }}>
            {who}
          </div>
        )}
        {item?.proven && item.sample_text && (
          <blockquote data-testid="screen-test-logline" className="border-l-2 pl-3" style={{ borderColor: "var(--rm-ink)" }}>
            {item.sample_text}
          </blockquote>
        )}
        {item?.proven && item.sample_asset_id && (
          <ProbeFrame assetId={item.sample_asset_id} />
        )}
        {error && (
          <p role="alert" data-testid={`screen-test-error-${item?.task ?? n}`} style={{ color: "#8b1d1d" }}>
            {error}
          </p>
        )}
      </div>
    </li>
  );
}

function ProbeFrame({ assetId }: { assetId: string }) {
  const [sha, setSha] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    void api
      .listMediaAssets(null)
      .then((assets) => {
        const a = assets.find((x) => x.id === assetId);
        if (active && a) setSha(a.blob_sha256);
      })
      .catch(() => {
        /* the frame preview is best-effort; the test result stands */
      });
    return () => {
      active = false;
    };
  }, [assetId]);
  if (!sha) return null;
  return (
    <img
      data-testid="screen-test-frame"
      src={blobMediaUrl(sha)}
      alt="Opening frame painted from the logline"
      className="w-full rounded-[2px]"
      style={{ aspectRatio: "16 / 9", objectFit: "cover", background: "var(--rm-paper-rule)" }}
    />
  );
}
