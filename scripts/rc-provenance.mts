import { execFileSync } from "node:child_process";
import { appendFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

function github(endpoint: string): unknown {
    return JSON.parse(execFileSync("gh", ["api", "--method", "GET", endpoint], {
        encoding: "utf8",
        timeout: 30_000,
    }));
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === "object" && value !== null && !Array.isArray(value);
}

function positiveId(value: unknown): value is number {
    return typeof value === "number" && Number.isSafeInteger(value) && value > 0;
}

/** Bind the selected CI run to the dispatch before downloading any evidence. */
export function recordProvenance(env: NodeJS.ProcessEnv, get: typeof github = github): void {
    const input = env.QUALITY_RUN_ID ?? "";
    const runId = Number(input);
    if (!positiveId(runId) || String(runId) !== input) {
        throw new Error("quality_run_id must be a positive decimal Actions run ID");
    }
    const repository = env.GITHUB_REPOSITORY;
    const commit = env.EXPECTED_COMMIT;
    if (!repository || !/^[a-z0-9-]+\/[a-z0-9_.-]+$/i.test(repository) ||
        !commit || !/^[0-9a-f]{40}$/i.test(commit) || !env.GITHUB_REF ||
        !env.QUALITY_WORKFLOW_PATH || !env.QUALITY_WORKFLOW_NAME) {
        throw new Error("invalid dispatch context");
    }
    if (!env.GITHUB_ENV || !env.RUNNER_TEMP || /[\r\n]/.test(env.RUNNER_TEMP)) {
        throw new Error("invalid Actions output paths");
    }

    const actions = `repos/${repository}/actions`;
    const run = get(`${actions}/runs/${runId}`);
    if (!isObject(run) || run.id !== runId || !isObject(run.repository) || run.repository.full_name !== repository) {
        throw new Error("quality run identity or repository mismatch");
    }
    if (!positiveId(run.workflow_id)) throw new Error("invalid workflow ID");
    if (run.status !== "completed" || run.conclusion !== "success") {
        throw new Error("quality run is not completed/success");
    }
    if (typeof run.head_sha !== "string" || run.head_sha.toLowerCase() !== commit.toLowerCase()) {
        throw new Error("quality commit mismatch");
    }
    if (typeof run.head_branch !== "string" || !run.head_branch || !positiveId(run.run_attempt)) {
        throw new Error("invalid quality ref or attempt");
    }
    const ref = run.head_branch.startsWith("refs/") ? run.head_branch : `refs/heads/${run.head_branch}`;
    if (ref !== env.GITHUB_REF) throw new Error("quality ref mismatch");

    const workflow = get(`${actions}/workflows/${run.workflow_id}`);
    if (!isObject(workflow) || workflow.id !== run.workflow_id || workflow.name !== env.QUALITY_WORKFLOW_NAME ||
        typeof workflow.path !== "string" || workflow.path.replaceAll("\\", "/") !== env.QUALITY_WORKFLOW_PATH) {
        throw new Error("quality workflow identity mismatch");
    }
    const workflowPath = env.QUALITY_WORKFLOW_PATH;
    const provenance = {
        runId, runAttempt: run.run_attempt, repository, workflowPath,
        workflowRef: `${repository}/${workflowPath}@${ref}`,
        ref, head_sha: run.head_sha, conclusion: run.conclusion,
    };
    const path = join(env.RUNNER_TEMP, "rc-quality-run-provenance.json");
    writeFileSync(path, JSON.stringify(provenance, null, 2) + "\n", { flag: "wx" });
    appendFileSync(env.GITHUB_ENV, `RC_QUALITY_RUN_PROVENANCE=${path}\n`);
}

if (import.meta.main) recordProvenance(process.env);
