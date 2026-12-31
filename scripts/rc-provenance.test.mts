import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import { recordProvenance } from "./rc-provenance.mts";

function fixture(t: TestContext) {
    const temp = mkdtempSync(join(tmpdir(), "rc-provenance-"));
    t.after(() => rmSync(temp, { recursive: true, force: true }));
    const env = {
        QUALITY_RUN_ID: "123", GITHUB_REPOSITORY: "owner/repo", EXPECTED_COMMIT: "a".repeat(40),
        GITHUB_REF: "refs/heads/main", QUALITY_WORKFLOW_PATH: ".github/workflows/quality.yml",
        QUALITY_WORKFLOW_NAME: "CI", RUNNER_TEMP: temp, GITHUB_ENV: join(temp, "env"),
    };
    const run = {
        id: 123, repository: { full_name: "owner/repo" }, workflow_id: 456, run_attempt: 2,
        head_sha: env.EXPECTED_COMMIT, head_branch: "main", status: "completed", conclusion: "success",
    };
    const workflow = { id: 456, path: ".github\\workflows\\quality.yml", name: "CI" };
    return { env, run, workflow, path: join(temp, "rc-quality-run-provenance.json") };
}

test("exports the exact promotion receipt once, after both API lookups", t => {
    const { env, run, workflow, path } = fixture(t);
    const calls: string[] = [];
    const get = (endpoint: string) => {
        calls.push(endpoint);
        return endpoint.endsWith("/123") ? run : workflow;
    };
    writeFileSync(env.GITHUB_ENV, "EXISTING=1\n");
    recordProvenance(env, get);
    assert.deepEqual(calls, ["repos/owner/repo/actions/runs/123", "repos/owner/repo/actions/workflows/456"]);
    assert.throws(() => recordProvenance(env, get), { code: "EEXIST" });
    assert.equal(readFileSync(env.GITHUB_ENV, "utf8"), `EXISTING=1\nRC_QUALITY_RUN_PROVENANCE=${path}\n`);
    assert.deepEqual(JSON.parse(readFileSync(path, "utf8")), {
        runId: 123, runAttempt: 2, repository: "owner/repo", workflowPath: ".github/workflows/quality.yml",
        workflowRef: "owner/repo/.github/workflows/quality.yml@refs/heads/main",
        ref: env.GITHUB_REF, head_sha: env.EXPECTED_COMMIT, conclusion: "success",
    });
});

test("rejects invalid input before requesting any API data", t => {
    const { env, path } = fixture(t);
    const script = fileURLToPath(new URL("./rc-provenance.mts", import.meta.url));
    const cli = spawnSync(process.execPath, [script], {
        env: { ...env, QUALITY_RUN_ID: "invalid" }, encoding: "utf8", timeout: 10_000,
    });
    assert.equal(cli.status, 1);
    assert.match(cli.stderr, /quality_run_id must be/);
    const unexpected = () => assert.fail("unexpected GitHub request");
    for (const id of ["", "0", "0123", "-1", "1.2", "1e3", "1\n", "9007199254740992", "../1"]) {
        assert.throws(() => recordProvenance({ ...env, QUALITY_RUN_ID: id }, unexpected), /quality_run_id/);
    }
    assert.throws(() => recordProvenance({ ...env, RUNNER_TEMP: "x\ny" }, unexpected), /output paths/);
    assert.equal(existsSync(path), false);
    assert.equal(existsSync(env.GITHUB_ENV), false);
});

test("fails closed on foreign, incomplete or inconsistent evidence", t => {
    const { env, run, workflow, path } = fixture(t);
    for (const change of [
        { id: 124 }, { repository: { full_name: "other/repo" } }, { workflow_id: 0 },
        { workflow_id: "456" }, { status: "in_progress" }, { conclusion: "failure" },
        { head_sha: "b".repeat(40) }, { head_branch: "other" }, { head_branch: null },
        { run_attempt: 0 }, { run_attempt: 0.5 },
    ]) {
        assert.throws(() => recordProvenance(env, endpoint => {
            assert.ok(endpoint.endsWith("/runs/123"));
            return { ...run, ...change };
        }), /quality|workflow/);
    }
    for (const change of [{ id: 457 }, { name: "Other" }, { path: "quality.yml" }]) {
        assert.throws(() => recordProvenance(env, endpoint =>
            endpoint.endsWith("/123") ? run : { ...workflow, ...change }), /workflow identity/);
    }
    assert.equal(existsSync(path), false);
    assert.equal(existsSync(env.GITHUB_ENV), false);
});
