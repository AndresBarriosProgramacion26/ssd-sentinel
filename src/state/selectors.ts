import type { AppState, DevWorkspaceAnalysis, Job } from "../types.ts";
import type { UpdateStatus } from "../views/tools.ts";

export function isPortableEditionFor(
  state: AppState | null,
  updateStatus: UpdateStatus | null,
): boolean {
  return !!(
    state?.portable ||
    updateStatus?.portable ||
    updateStatus?.asset_kind === "portable_zip"
  );
}

export function currentJobFor(
  kind: string,
  selected: string,
  viewedJob: Job | null,
  state: AppState | null,
): Job | null {
  if (viewedJob?.kind === kind && viewedJob.disk_id === selected) {
    return viewedJob;
  }
  if (state?.job?.kind === kind && state.job.disk_id === selected) {
    return state.job;
  }
  return null;
}

export function recoveryJobFor(
  selected: string,
  viewedJob: Job | null,
  state: AppState | null,
  recoveryHistory: Job[],
): Job | null {
  return (
    currentJobFor("recovery", selected, viewedJob, state) ??
    recoveryHistory.find((job) => job.disk_id === selected) ??
    null
  );
}

export function pruneCleanedDevArtifact(
  analysis: DevWorkspaceAnalysis,
  artifactPath: string,
): DevWorkspaceAnalysis {
  const normTarget = artifactPath.toLowerCase();
  const projects = analysis.projects.map((p) => {
    const artifacts = p.artifacts.filter(
      (a) => a.path.toLowerCase() !== normTarget,
    );
    return {
      ...p,
      artifacts,
      artifact_bytes: artifacts.reduce((s, a) => s + a.size_bytes, 0),
    };
  });
  const global_caches = analysis.global_caches.filter(
    (c) => c.path.toLowerCase() !== normTarget,
  );
  const total_artifact_bytes = projects.reduce(
    (s, p) => s + p.artifact_bytes,
    0,
  );
  const stale_artifact_bytes = projects
    .filter((p) => p.stale)
    .reduce((s, p) => s + p.artifact_bytes, 0);
  const total_cache_bytes = global_caches
    .filter((c) => !c.is_junction)
    .reduce((s, c) => s + c.size_bytes, 0);
  const reclaimable_cache = global_caches
    .filter((c) => c.can_clean)
    .reduce((s, c) => s + c.size_bytes, 0);
  return {
    ...analysis,
    projects,
    global_caches,
    total_artifact_bytes,
    stale_artifact_bytes,
    total_cache_bytes,
    total_reclaimable_bytes: stale_artifact_bytes + reclaimable_cache,
  };
}
