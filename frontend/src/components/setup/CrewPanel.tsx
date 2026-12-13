// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { ChevronDown, ChevronRight, Download, ExternalLink, Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api } from "../../api/client";
import type {
  GateItem,
  OllamaStatus,
  OnboardingStatus,
  ProviderOverview,
  ProviderStatus,
  StudioNeed,
} from "../../api/types";
import {
  NEED_LABEL,
  failureDirection,
  failureKindOf,
  gateFailed,
  gateFailureText,
  gateTestName,
  lowerFirst,
  plainMessage,
} from "../../lib/setup";

interface CrewPanelProps {
  overview: ProviderOverview;
  /** Called after any connection change so the parent reloads. */
  onChanged: (newlyCovered?: StudioNeed[]) => Promise<void> | void;
  /** Highlight providers that cover this need first (inline setup). */
  focusNeed?: StudioNeed | null;
  /** Hide the offline demo row (setup never offers it). */
  hideDemo?: boolean;
  /** Setup gate; a provider whose gate test failed says so. */
  onboarding?: OnboardingStatus | null;
}

function joinNeeds(needs: StudioNeed[]): string {
  const words = needs.map((n) => NEED_LABEL[n].toLowerCase());
  if (words.length <= 1) return words.join("");
  return `${words.slice(0, -1).join(", ")} and ${words[words.length - 1]}`;
}

/** Connect services: paste any key, or set up local models. */
export function CrewPanel({
  overview,
  onChanged,
  focusNeed,
  hideDemo = true,
  onboarding,
}: CrewPanelProps) {
  const [keyDraft, setKeyDraft] = useState("");
  const [pickProvider, setPickProvider] = useState<string | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [ollama, setOllama] = useState<OllamaStatus | null>(null);
  const mounted = useRef(true);
  const wasPullingRef = useRef(false);
  const [pollNonce, setPollNonce] = useState(0);
  // Callers pass inline closures; keep the latest without re-arming the poll.
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // Watch the local runtime while any download runs.
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    let stopped = false;
    const tick = async () => {
      try {
        const st = await api.getOllamaStatus();
        if (stopped) return;
        const pulling = st.pulls.some((p) => !p.done);
        if (wasPullingRef.current && !pulling) void onChangedRef.current();
        wasPullingRef.current = pulling;
        setOllama(st);
        if (pulling) timer = setTimeout(tick, 1000);
      } catch {
        /* runtime status is best-effort; keep watching a download in flight */
        if (!stopped && wasPullingRef.current) timer = setTimeout(tick, 2000);
      }
    };
    void tick();
    return () => {
      stopped = true;
      if (timer) clearTimeout(timer);
    };
    // Re-arm when the overview changes or a download starts.
  }, [overview, pollNonce]);

  const providers = overview.providers.filter(
    (p) => !(hideDemo && p.info.kind === "builtin") && p.info.kind !== "managed",
  );
  // Asked to cover a need: open the first service that offers it.
  useEffect(() => {
    if (!focusNeed) return;
    const first = overview.providers.find(
      (p) =>
        !(hideDemo && p.info.kind === "builtin") &&
        p.info.kind !== "managed" &&
        p.offers.includes(focusNeed),
    );
    if (first) setOpen(first.info.provider_id);
    // Only when the need changes, not on every overview reload.
  }, [focusNeed]);

  const ordered = focusNeed
    ? [...providers].sort(
        (a, b) => Number(b.offers.includes(focusNeed)) - Number(a.offers.includes(focusNeed)),
      )
    : providers;
  const suggestion = overview.suggestions.find((s) => !focusNeed || s.adds.includes(focusNeed));

  const handleConnect = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!keyDraft.trim() || connecting) return;
    setConnecting(true);
    setResult(null);
    try {
      const res = await api.connectProviderKey(keyDraft, pickProvider);
      if (!mounted.current) return;
      const name = res.status.info.display_name;
      const check = res.status.check;
      if (check && !check.ok) {
        setResult({
          ok: false,
          text: `${name}: ${failureDirection(check.failure_kind) ?? plainMessage(check.message)}`,
        });
      } else {
        setResult({
          ok: true,
          text:
            res.newly_covered.length > 0
              ? `${name} connected. Now covering ${joinNeeds(res.newly_covered)}.`
              : `${name} connected.`,
        });
      }
      // The key now lives in the secret store; don't keep it in memory.
      setKeyDraft("");
      setPickProvider(null);
      await onChanged(res.newly_covered);
    } catch (err) {
      if (!mounted.current) return;
      const msg = err instanceof Error ? err.message : String(err);
      if (msg.includes("isn't recognized")) {
        // Keep the draft only while the user picks which service it's for.
        setPickProvider((p) => p ?? "");
      } else {
        setKeyDraft("");
        setPickProvider(null);
      }
      setResult({ ok: false, text: plainMessage(msg) });
    } finally {
      if (mounted.current) setConnecting(false);
    }
  };

  const needsPick = pickProvider !== null;
  const keyProviders = providers.filter((p) => p.info.kind === "api_key");

  return (
    <section aria-label="Connect services" className="space-y-5" data-testid="crew-panel">
      <form onSubmit={(e) => void handleConnect(e)} className="space-y-2">
        <label htmlFor="rm-key" className="block text-sm font-semibold">
          Paste an API key
        </label>
        <p className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
          We recognize the service from the key. It's stored in this computer's keychain.
        </p>
        <div className="flex gap-2">
          <input
            id="rm-key"
            type="password"
            autoComplete="off"
            spellCheck={false}
            value={keyDraft}
            onChange={(e) => {
              // A new key gets detected afresh; drop any earlier "which service?" prompt.
              setKeyDraft(e.target.value);
              setPickProvider(null);
              setResult(null);
            }}
            placeholder="sk-ant-…, AIza…, sk-proj-…"
            data-testid="paste-key-input"
            className="rm-focus min-w-0 flex-1 rounded-lg px-3 py-2 text-sm outline-none"
            style={{
              background: "var(--rm-elevated)",
              border: "1px solid var(--rm-hairline-strong)",
              color: "var(--rm-text)",
            }}
          />
          <button
            type="submit"
            disabled={!keyDraft.trim() || connecting || (needsPick && !pickProvider)}
            data-testid="paste-key-connect"
            className="rm-focus flex items-center gap-1.5 rounded-lg px-4 py-2 text-sm font-semibold disabled:opacity-40"
            style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
          >
            {connecting && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
            {connecting ? "Connecting" : "Connect"}
          </button>
        </div>
        {needsPick && (
          <div className="flex flex-wrap items-center gap-2 text-xs" data-testid="pick-provider">
            <span style={{ color: "var(--rm-text-secondary)" }}>Which service is this key for?</span>
            {keyProviders.map((p) => (
              <button
                key={p.info.provider_id}
                type="button"
                data-testid={`pick-provider-${p.info.provider_id}`}
                onClick={() => setPickProvider(p.info.provider_id)}
                className="rm-focus rounded-md px-2 py-1"
                style={{
                  border: "1px solid var(--rm-hairline-strong)",
                  background:
                    pickProvider === p.info.provider_id ? "var(--rm-accent-soft)" : "transparent",
                  color: pickProvider === p.info.provider_id ? "var(--rm-accent)" : "var(--rm-text)",
                }}
              >
                {p.info.display_name}
              </button>
            ))}
          </div>
        )}
        {result && (
          <p
            role="status"
            data-testid="paste-key-result"
            className="text-xs"
            style={{ color: result.ok ? "var(--rm-success)" : "var(--rm-danger)" }}
          >
            {result.text}
          </p>
        )}
      </form>

      {suggestion && (
        <p className="text-xs" data-testid="connect-suggestion" style={{ color: "var(--rm-text-secondary)" }}>
          Next best:{" "}
          <button
            type="button"
            className="rm-focus font-semibold underline decoration-dotted underline-offset-2"
            style={{ color: "var(--rm-text)" }}
            onClick={() => setOpen(suggestion.provider_id)}
          >
            {overview.providers.find((p) => p.info.provider_id === suggestion.provider_id)?.info
              .display_name ?? suggestion.provider_id}
          </button>{" "}
          would add {joinNeeds(suggestion.adds)}.
        </p>
      )}

      <ul className="divide-y" style={{ borderColor: "var(--rm-hairline)" }}>
        {ordered.map((p) => (
          <ProviderRow
            key={p.info.provider_id}
            provider={p}
            open={open === p.info.provider_id}
            onToggle={() => setOpen((o) => (o === p.info.provider_id ? null : p.info.provider_id))}
            onChanged={onChanged}
            ollama={p.info.provider_id === "ollama" ? ollama : null}
            onOllama={(st) => {
              setOllama(st);
              setPollNonce((n) => n + 1);
            }}
            highlight={Boolean(focusNeed && p.offers.includes(focusNeed))}
            gateFailure={
              onboarding?.gate.find(
                (g) => g.provider_id === p.info.provider_id && gateFailed(g),
              ) ?? null
            }
          />
        ))}
      </ul>
    </section>
  );
}

function stateLine(
  p: ProviderStatus,
  ollama: OllamaStatus | null,
  gateFailure: GateItem | null,
): { text: string; tone: string } {
  if (p.connected && gateFailure) {
    const name = gateTestName(gateFailure);
    return {
      text: `${name.charAt(0).toUpperCase()}${name.slice(1)} failed`,
      tone: "var(--rm-danger)",
    };
  }
  if (p.info.kind === "builtin") {
    return p.connected
      ? { text: "On (test mode)", tone: "var(--rm-text-secondary)" }
      : { text: "Off", tone: "var(--rm-text-muted)" };
  }
  if (p.info.provider_id === "ollama") {
    if (p.connected) return { text: `Running, ${p.models.length} models`, tone: "var(--rm-success)" };
    if (ollama?.version) return { text: "Running, no models yet", tone: "var(--rm-text-secondary)" };
    return { text: "Not running", tone: "var(--rm-text-muted)" };
  }
  if (p.info.kind === "local") {
    if (p.connected) return { text: `Connected, ${p.models.length} models`, tone: "var(--rm-success)" };
    if (p.check && !p.check.ok) return { text: "Not reachable", tone: "var(--rm-danger)" };
    return { text: "Not set up", tone: "var(--rm-text-muted)" };
  }
  if (p.check && !p.check.ok) {
    return { text: "Needs attention", tone: "var(--rm-danger)" };
  }
  if (p.connected) return { text: "Connected", tone: "var(--rm-success)" };
  return { text: "Add a key", tone: "var(--rm-text-muted)" };
}

function ProviderRow({
  provider: p,
  open,
  onToggle,
  onChanged,
  ollama,
  onOllama,
  highlight,
  gateFailure,
}: {
  provider: ProviderStatus;
  open: boolean;
  onToggle: () => void;
  onChanged: (newlyCovered?: StudioNeed[]) => Promise<void> | void;
  ollama: OllamaStatus | null;
  onOllama: (s: OllamaStatus) => void;
  highlight: boolean;
  gateFailure: GateItem | null;
}) {
  const id = p.info.provider_id;
  const [busy, setBusy] = useState(false);
  const [urlDraft, setUrlDraft] = useState(p.config.base_url);
  const urlEditedRef = useRef(false);
  useEffect(() => {
    if (!urlEditedRef.current) setUrlDraft(p.config.base_url);
  }, [p.config.base_url]);
  const [message, setMessage] = useState<string | null>(null);
  const state = stateLine(p, ollama, gateFailure);
  const offers = p.offers.length > 0 ? p.offers.map((n) => NEED_LABEL[n]).join(", ") : "";
  const failure =
    p.check && !p.check.ok
      ? (failureDirection(p.check.failure_kind ?? failureKindOf(p.check.message)) ??
        plainMessage(p.check.message))
      : gateFailure
        ? `The ${gateTestName(gateFailure)} failed: ${lowerFirst(gateFailureText(gateFailure) ?? "")}`
        : null;

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setMessage(null);
    try {
      await fn();
      await onChanged();
    } catch (err) {
      setMessage(plainMessage(err instanceof Error ? err.message : String(err)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <li data-testid={`provider-row-${id}`} className="py-3">
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={open}
        data-testid={`provider-toggle-${id}`}
        className="rm-focus flex w-full items-start gap-2 text-left"
      >
        {open ? (
          <ChevronDown className="mt-0.5 h-4 w-4 shrink-0" style={{ color: "var(--rm-text-muted)" }} />
        ) : (
          <ChevronRight className="mt-0.5 h-4 w-4 shrink-0" style={{ color: "var(--rm-text-muted)" }} />
        )}
        <span className="min-w-0 flex-1">
          <span className="flex items-baseline justify-between gap-3">
            <span className="text-sm font-semibold" style={highlight ? { color: "var(--rm-accent)" } : undefined}>
              {p.info.display_name}
            </span>
            <span data-testid={`provider-state-${id}`} className="shrink-0 text-xs" style={{ color: state.tone }}>
              {state.text}
            </span>
          </span>
          <span className="block text-xs" style={{ color: "var(--rm-text-secondary)" }}>
            {p.info.pitch}
          </span>
          {offers && (
            <span className="block text-[11px]" style={{ color: "var(--rm-text-muted)" }}>
              Covers {offers}
            </span>
          )}
        </span>
      </button>

      {open && (
        <div className="mt-3 space-y-3 pl-6 text-xs" data-testid={`provider-detail-${id}`}>
          {failure && (
            <p role="alert" style={{ color: "var(--rm-danger)" }}>
              {failure}
            </p>
          )}
          {p.info.setup_steps.length > 0 && (
            <ol className="list-decimal space-y-1 pl-4" style={{ color: "var(--rm-text-secondary)" }}>
              {p.info.setup_steps.map((s) => (
                <li key={s}>{s}</li>
              ))}
            </ol>
          )}
          {p.info.setup_url && (
            <a
              href={p.info.setup_url}
              target="_blank"
              rel="noreferrer noopener"
              className="rm-focus inline-flex items-center gap-1 underline underline-offset-2"
              style={{ color: "var(--rm-text)" }}
            >
              {p.info.kind === "local" ? "Get Ollama" : `Open ${p.info.display_name} to create a key`}
              <ExternalLink className="h-3 w-3" />
            </a>
          )}
          {p.info.caveat && <p style={{ color: "var(--rm-text-muted)" }}>{p.info.caveat}</p>}

          {p.secret.has_key && (
            <p style={{ color: "var(--rm-text-secondary)" }}>
              Key <span className="font-mono">{p.secret.masked_preview}</span> saved in{" "}
              {p.secret.source === "keychain" ? "the keychain" : p.secret.source}.
            </p>
          )}

          {p.info.configurable_base_url && id !== "ollama" && (
            <div className="flex gap-2">
              <input
                type="url"
                value={urlDraft}
                onChange={(e) => {
                  urlEditedRef.current = true;
                  setUrlDraft(e.target.value);
                }}
                data-testid={`baseurl-input-${id}`}
                aria-label={`${p.info.display_name} address`}
                className="rm-focus min-w-0 flex-1 rounded-md px-2 py-1.5 font-mono text-[11px] outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <button
                type="button"
                disabled={busy}
                data-testid={`save-baseurl-${id}`}
                onClick={() =>
                  void run(async () => {
                    await api.updateProviderConfig(id, urlDraft, true);
                    // Saved: follow the server's value from here on.
                    urlEditedRef.current = false;
                    await api.verifyProvider(id);
                  })
                }
                className="rm-focus rounded-md px-3 py-1.5 font-medium"
                style={{ border: "1px solid var(--rm-hairline-strong)" }}
              >
                Save and check
              </button>
            </div>
          )}

          {id === "ollama" && (
            <OllamaSection
              ollama={ollama}
              installed={p.models.map((m) => m.model_id)}
              onOllama={onOllama}
              onCheck={() => void run(() => api.verifyProvider(id))}
              busy={busy}
            />
          )}

          <div className="flex gap-3">
            {(p.secret.has_key || p.info.kind === "local") && id !== "ollama" && (
              <button
                type="button"
                disabled={busy}
                data-testid={`verify-${id}`}
                onClick={() => void run(() => api.verifyProvider(id))}
                className="rm-focus underline underline-offset-2"
              >
                Check again
              </button>
            )}
            {p.secret.has_key && (
              <button
                type="button"
                disabled={busy}
                data-testid={`disconnect-${id}`}
                onClick={() => void run(() => api.disconnectProvider(id))}
                className="rm-focus underline underline-offset-2"
                style={{ color: "var(--rm-danger)" }}
              >
                Remove key
              </button>
            )}
          </div>
          {message && (
            <p role="alert" style={{ color: "var(--rm-danger)" }}>
              {message}
            </p>
          )}
        </div>
      )}
    </li>
  );
}

function OllamaSection({
  ollama,
  installed,
  onOllama,
  onCheck,
  busy,
}: {
  ollama: OllamaStatus | null;
  installed: string[];
  onOllama: (s: OllamaStatus) => void;
  onCheck: () => void;
  busy: boolean;
}) {
  const [error, setError] = useState<string | null>(null);
  if (!ollama?.version) {
    return (
      <div className="space-y-2">
        <p style={{ color: "var(--rm-text-secondary)" }}>
          Ollama isn't running on this computer. Install it, open it, then check again.
        </p>
        <button
          type="button"
          disabled={busy}
          onClick={onCheck}
          data-testid="verify-ollama"
          className="rm-focus underline underline-offset-2"
        >
          Check again
        </button>
      </div>
    );
  }
  const pull = async (model: string) => {
    setError(null);
    try {
      await api.pullOllamaModel(model);
      onOllama(await api.getOllamaStatus());
    } catch (err) {
      setError(plainMessage(err instanceof Error ? err.message : String(err)));
    }
  };
  return (
    <div className="space-y-2">
      <p style={{ color: "var(--rm-text-secondary)" }}>
        Ollama {ollama.version} is running. Ollama writes but can't make images, so pair it
        with an image service.
      </p>
      <ul className="space-y-1.5">
        {ollama.recommended.map((m) => {
          const job = ollama.pulls.find((p) => p.model === m.name);
          const have = installed.includes(m.name);
          const pct =
            job && job.progress.total_bytes && job.progress.total_bytes > 0
              ? Math.round(((job.progress.completed_bytes ?? 0) / job.progress.total_bytes) * 100)
              : null;
          return (
            <li key={m.name} className="flex items-center justify-between gap-3">
              <span>
                <span className="font-mono">{m.name}</span>{" "}
                <span style={{ color: "var(--rm-text-muted)" }}>
                  {m.purpose}
                  {m.size_gb ? `, ${m.size_gb.toFixed(1)} GB` : ""}, {m.min_ram_gb} GB memory
                </span>
              </span>
              {have ? (
                <span style={{ color: "var(--rm-success)" }}>Installed</span>
              ) : job && !job.done ? (
                <span data-testid={`ollama-pull-${m.name}`}>{pct === null ? job.progress.status : `${pct}%`}</span>
              ) : (
                <button
                  type="button"
                  onClick={() => void pull(m.name)}
                  data-testid={`ollama-download-${m.name}`}
                  className="rm-focus inline-flex items-center gap-1 underline underline-offset-2"
                >
                  <Download className="h-3 w-3" />
                  {job?.error ? "Retry download" : "Download"}
                </button>
              )}
            </li>
          );
        })}
      </ul>
      {error && <p style={{ color: "var(--rm-danger)" }}>{error}</p>}
    </div>
  );
}
