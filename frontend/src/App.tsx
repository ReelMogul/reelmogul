// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { FormEvent, useCallback, useEffect, useRef, useState } from "react";
import { commands, type PingInfo, type Project } from "./bindings";

function formatError(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

export default function App() {
  const [ping, setPing] = useState<PingInfo | null>(null);
  const [projects, setProjects] = useState<Project[]>([]);
  const [projectName, setProjectName] = useState("");
  const [loading, setLoading] = useState(true);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const requestIdRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const refresh = useCallback(async () => {
    const reqId = ++requestIdRef.current;
    try {
      const [pingInfo, projectList] = await Promise.all([
        commands.ping(),
        commands.listProjects(),
      ]);
      if (!mountedRef.current || reqId !== requestIdRef.current) return;
      setPing(pingInfo);
      setProjects(projectList);
      setError(null);
    } catch (err) {
      if (!mountedRef.current || reqId !== requestIdRef.current) return;
      setError(formatError(err));
    } finally {
      if (mountedRef.current && reqId === requestIdRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (submitting) return;
    setSubmitting(true);
    setError(null);
    // Invalidate any in-flight background refresh so it cannot clobber submit errors.
    requestIdRef.current += 1;
    try {
      await commands.createProject(projectName, null);
      if (!mountedRef.current) return;
      setProjectName("");
      await refresh();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(formatError(err));
    } finally {
      if (mountedRef.current) {
        setSubmitting(false);
      }
    }
  };

  return (
    <div className="min-h-screen bg-zinc-950 text-zinc-100">
      <header className="border-b border-zinc-800 bg-zinc-900/70">
        <div className="mx-auto flex max-w-4xl items-center justify-between px-6 py-4">
          <div>
            <h1 className="text-xl font-semibold tracking-tight text-white">
              ReelMogul Studio
            </h1>
            <p className="text-xs text-zinc-400">
              Local-first open-source AI film studio
            </p>
          </div>
          <div className="flex items-center gap-3 text-xs">
            <span
              data-testid="status-badge"
              className={`rounded-full px-2.5 py-1 font-medium ${
                ping?.status === "ok"
                  ? "bg-emerald-500/15 text-emerald-300 ring-1 ring-emerald-500/30"
                  : loading
                    ? "bg-zinc-800 text-zinc-300"
                    : "bg-red-500/15 text-red-300 ring-1 ring-red-500/30"
              }`}
            >
              {ping?.status ?? (loading ? "connecting" : "error")}
            </span>
            {ping && (
              <span data-testid="engine-version" className="text-zinc-400">
                v{ping.version}
              </span>
            )}
          </div>
        </div>
      </header>

      <main className="mx-auto max-w-4xl space-y-6 px-6 py-8">
        {ping && (
          <section
            aria-label="Storage status"
            className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-4 text-xs text-zinc-400"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span>
                Storage root:{" "}
                <code data-testid="data-dir" className="text-zinc-200">
                  {ping.data_dir}
                </code>
              </span>
              <span>
                Projects:{" "}
                <strong data-testid="project-count" className="text-zinc-100">
                  {ping.project_count}
                </strong>
              </span>
            </div>
          </section>
        )}

        <section
          aria-label="Create project"
          className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-5"
        >
          <h2 className="mb-3 text-sm font-medium text-zinc-200">
            New Production Project
          </h2>
          <form
            data-testid="create-project-form"
            onSubmit={handleSubmit}
            className="flex gap-3"
          >
            <input
              type="text"
              data-testid="project-name-input"
              aria-label="Project name"
              placeholder="e.g. Frontier Station"
              value={projectName}
              onChange={(e) => setProjectName(e.target.value)}
              disabled={submitting}
              className="flex-1 rounded-md border border-zinc-700 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-500 focus:border-amber-400 focus:outline-none"
            />
            <button
              type="submit"
              data-testid="create-project-submit"
              disabled={submitting}
              className="rounded-md bg-amber-500 px-4 py-2 text-sm font-medium text-zinc-950 transition hover:bg-amber-400 disabled:opacity-50"
            >
              {submitting ? "Creating..." : "Create Project"}
            </button>
          </form>

          {error && (
            <div
              role="alert"
              data-testid="error-banner"
              className="mt-3 rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-200"
            >
              {error}
            </div>
          )}
        </section>

        <section
          aria-label="Projects"
          className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-5"
        >
          <h2 className="mb-3 text-sm font-medium text-zinc-200">Projects</h2>
          {loading ? (
            <p className="text-sm text-zinc-400">Loading studio...</p>
          ) : projects.length === 0 ? (
            <p data-testid="empty-state" className="text-sm text-zinc-500">
              No projects yet. Create your first production universe above.
            </p>
          ) : (
            <ul data-testid="project-list" className="divide-y divide-zinc-800">
              {projects.map((project) => (
                <li
                  key={project.id}
                  data-testid="project-item"
                  data-project-id={project.id}
                  className="flex items-center justify-between py-3"
                >
                  <span
                    data-testid="project-name"
                    className="text-sm font-medium text-zinc-100"
                  >
                    {project.name}
                  </span>
                  <code className="text-xs text-zinc-500">{project.id}</code>
                </li>
              ))}
            </ul>
          )}
        </section>
      </main>
    </div>
  );
}
