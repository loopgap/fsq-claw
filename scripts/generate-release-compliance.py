"""Generate offline release SBOM/license materials from a stable clean checkout."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[1]
TOOL_VERSIONS = {"cargoCyclonedx": "0.5.9", "cyclonedxNpm": "6.0.0", "cargoAbout": "0.9.1"}
NPM_PACKAGE = "@cyclonedx/cyclonedx-npm@6.0.0"
OUTPUT_NAMES = ("rust.cdx.json", "gui-npm.cdx.json", "sbom-index.json",
                "THIRD_PARTY_LICENSES.html", "license-manifest.json")
REQUIRED_INPUTS = ("Cargo.toml", "Cargo.lock", "crates/claw-gui/package.json",
                   "crates/claw-gui/package-lock.json", "about.toml", "LICENSE")
MAX_METADATA_BYTES = 16 * 1024 * 1024
ABOUT_TEMPLATE = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Third-party licenses</title>
<style>body{font-family:system-ui,sans-serif;line-height:1.45;margin:2rem}pre{white-space:pre-wrap;border:1px solid #ddd;padding:1rem;overflow:auto}h2{border-bottom:1px solid #ddd;padding-bottom:.25rem}</style>
</head><body><h1>Third-party licenses</h1>
<ul>{{#each overview}}<li><a href="#{{id}}">{{name}}</a> ({{count}})</li>{{/each}}</ul>
{{#each licenses}}<section><h2 id="{{id}}">{{name}} ({{id}})</h2>{{#each used_by}}<p><strong>{{crate.name}}</strong> {{crate.version}}{{#if path}} — {{path}}{{/if}}</p>{{/each}}<pre>{{text}}</pre></section>{{/each}}
</body></html>
"""


def require(condition, message):
    if not condition:
        raise ValueError(message)


def plain_path(path):
    """Reject links/junctions before resolving or writing a supplied path."""
    path = Path(os.path.abspath(path))
    for current in (*reversed(path.parents), path):
        if current.exists() or current.is_symlink():
            info = current.lstat()
            require(not current.is_symlink() and not (
                getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT),
                f"release-compliance path contains a link/reparse point: {current}")
    return path


def sha(path):
    path = plain_path(path)
    require(path.is_file(), f"cannot hash missing file: {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checked(command, cwd, env, runner=subprocess.run):
    result = runner([str(value) for value in command], cwd=cwd, env=env,
                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                    encoding="utf-8", errors="replace", check=False)
    require(result.returncode == 0,
            f"release-compliance command failed ({result.returncode}): {command[0]}: {result.stdout}")
    return result.stdout.strip()


def resolve_tool(name, resolver=shutil.which):
    value = resolver(name)
    require(value, f"required local command is unavailable: {name}")
    path = Path(value)
    require(path.suffix.lower() != ".ps1", f"PowerShell entry points are not supported: {path}")
    require(path.is_file(), f"required local command is not a file: {path}")
    return str(path)


def tool_commands(resolver=shutil.which):
    paths = {key: resolve_tool(name, resolver) for key, name in (
        ("cargo", "cargo"), ("cargoCyclonedx", "cargo-cyclonedx"),
        ("cargoAbout", "cargo-about"), ("node", "node"),
        ("npm", "npm.cmd" if os.name == "nt" else "npm"))}
    npm = Path(paths["npm"])
    npm_command = [str(npm)]
    if npm.suffix.lower() in (".cmd", ".bat"):
        require(npm.name.lower() == "npm.cmd", "only the official npm launcher is supported")
        cli = npm.parent / "node_modules/npm/bin/npm-cli.js"
        require(cli.is_file(), "npm.cmd requires its official Node/npm installation layout")
        npm_command = [paths["node"], str(cli)]
        # Hash the code actually executed, rather than a batch wrapper we bypass.
        paths["npm"] = str(cli)
    return paths, npm_command


def repository_snapshot(root, git, env, runner=subprocess.run):
    head = checked([git, "-C", root, "rev-parse", "HEAD"], root, env, runner).lower()
    require(re.fullmatch(r"[0-9a-f]{40}", head), "git HEAD is not a full commit hash")
    status = checked([git, "-C", root, "status", "--porcelain=v1", "--untracked-files=all"],
                     root, env, runner).splitlines()
    status = [line for line in status if line.strip()]
    return {"clean": not status, "head": head, "status": status, "statusCount": len(status)}


def discover_inputs(root):
    """Bind every workspace manifest, including members outside crates/."""
    root = plain_path(root)
    with (root / "Cargo.toml").open("rb") as stream:
        workspace = tomllib.load(stream).get("workspace", {})
    members = workspace.get("members", [])
    require(isinstance(members, list) and all(isinstance(item, str) for item in members),
            "workspace.members must be an array of local paths")
    manifests = set()
    for member in members:
        relative = Path(member)
        require(not relative.is_absolute() and ".." not in relative.parts,
                f"workspace member is outside repository: {member}")
        matches = sorted(root.glob(member))
        require(matches, f"workspace member pattern has no matches: {member}")
        for match in matches:
            manifest = plain_path(match / "Cargo.toml")
            require(manifest.is_relative_to(root) and manifest.is_file(),
                    f"workspace manifest is missing or outside repository: {member}")
            manifests.add(manifest.relative_to(root).as_posix())
    crates = root / "crates"
    require(crates.is_dir(), "crates directory is missing")
    # os.walk does not follow directory links; still reject them so discovery
    # cannot quietly omit a redirected workspace package.
    for directory, children, files in os.walk(crates, followlinks=False):
        for name in children:
            plain_path(Path(directory) / name)
        if "Cargo.toml" in files:
            manifest = plain_path(Path(directory) / "Cargo.toml")
            manifests.add(manifest.relative_to(root).as_posix())
    require(any(item.startswith("crates/") for item in manifests),
            "no crates/**/Cargo.toml workspace manifests were discovered")
    paths = list(REQUIRED_INPUTS) + sorted(manifests)
    if (root / ".cargo/config.toml").is_file():
        paths.append(".cargo/config.toml")
    return list(dict.fromkeys(paths))


def input_summary(root, paths):
    return {relative: {"sha256": sha(root / relative),
                       "sizeBytes": (root / relative).stat().st_size} for relative in paths}


def exact_version(label, output, version):
    require(re.search(r"(?<![\d.])" + re.escape(version) + r"(?![\d.])", output),
            f"{label} version probe did not report required version {version}: {output}")


def source_date_epoch(value, root, git, head, env, runner):
    if value is None:
        value = env.get("SOURCE_DATE_EPOCH")
        if value is None or not str(value).strip():
            value = checked([git, "-C", root, "show", "-s", "--format=%ct", head], root, env, runner)
    require(re.fullmatch(r"[0-9]+", str(value)) is not None,
            f"SOURCE_DATE_EPOCH must be a non-negative integer: {value}")
    value = int(value)
    require(value <= 2**63 - 1, "SOURCE_DATE_EPOCH exceeds a signed 64-bit integer")
    return value


def prepare_workspace(root, workspace, inputs):
    for relative in inputs:
        if not relative.endswith("Cargo.toml") and relative not in (
                "Cargo.lock", "LICENSE", "about.toml", ".cargo/config.toml"):
            continue
        destination = workspace / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(root / relative, destination)
        if relative.endswith("Cargo.toml"):
            for source in ("lib.rs", "main.rs"):
                original = (root / relative).parent / "src" / source
                if original.is_file():
                    placeholder = destination.parent / "src" / source
                    placeholder.parent.mkdir(parents=True, exist_ok=True)
                    placeholder.write_text("// Temporary metadata-only source placeholder.\n", encoding="utf-8")


def generate(root, staging_dir, epoch=None, *, runner=subprocess.run, resolver=shutil.which):
    root = plain_path(root)
    require(root.is_dir(), f"repository root is not a directory: {root}")
    staging = plain_path(staging_dir)
    require(staging != root, "staging directory must not be the repository root")
    staging.mkdir(parents=True, exist_ok=True)
    outputs = {name: staging / name for name in OUTPUT_NAMES}
    for path in outputs.values():
        require(not path.exists() and not path.is_symlink(), f"refusing to overwrite existing staging output: {path}")
    env = os.environ.copy()
    git = resolve_tool("git", resolver)
    initial_repository = repository_snapshot(root, git, env, runner)
    require(initial_repository["clean"], "release-compliance generation requires a clean repository before generation")
    head = initial_repository["head"]
    inputs = discover_inputs(root)
    initial_inputs = input_summary(root, inputs)
    paths, npm = tool_commands(resolver)
    initial_tools = {name: sha(Path(path).resolve()) for name, path in paths.items()}
    epoch = source_date_epoch(epoch, root, git, head, env, runner)
    env.update(SOURCE_DATE_EPOCH=str(epoch), BOM_REPRODUCIBLE="1", CARGO_NET_OFFLINE="true")
    cargo = paths["cargo"]
    for key, subcommand in (("cargoCyclonedx", "cyclonedx"), ("cargoAbout", "about")):
        exact_version(key, checked([cargo, subcommand, "--version"], root, env, runner), TOOL_VERSIONS[key])
    node_version = checked([paths["node"], "--version"], root, env, runner)
    npm_version = checked([*npm, "--version"], root, env, runner)
    require(re.fullmatch(r"v[0-9]+(?:\.[0-9]+){2}(?:[-+].*)?", node_version), "Node version is not a semantic version")
    require(re.fullmatch(r"[0-9]+(?:\.[0-9]+){2}(?:[-+].*)?", npm_version), "npm version is not a semantic version")
    npm_prefix = [*npm, "exec", "--offline", "--package", NPM_PACKAGE, "--", "cyclonedx-npm"]
    gui = root / "crates/claw-gui"
    exact_version("cyclonedx-npm", checked([*npm_prefix, "--version"], gui, env, runner), TOOL_VERSIONS["cyclonedxNpm"])
    tmp = plain_path(root / ".tmp")
    tmp.mkdir(exist_ok=True)
    created = []
    try:
        with tempfile.TemporaryDirectory(prefix="rc-legal-sbom-", dir=tmp) as temporary:
            workspace = Path(temporary)
            prepare_workspace(root, workspace, inputs)
            manifest = workspace / "Cargo.toml"
            checked([cargo, "cyclonedx", "--locked", "--manifest-path", manifest, "--format", "json",
                     "--all", "--all-features", "--spec-version", "1.5"], workspace, env, runner)
            candidates = sorted(workspace.rglob("claw.cdx.json"))
            require(len(candidates) == 1, f"Rust CycloneDX generation must produce exactly one claw.cdx.json, found {len(candidates)}")
            created.append(outputs["rust.cdx.json"])
            with outputs["rust.cdx.json"].open("xb") as stream:
                stream.write(plain_path(candidates[0]).read_bytes())
            template = workspace / "about.hbs"
            template.write_text(ABOUT_TEMPLATE, encoding="utf-8")
            about = [cargo, "about", "generate", "--workspace", "--all-features", "--frozen", "--fail",
                     "--manifest-path", manifest, "--config", workspace / "about.toml"]
            for name, extra in (("THIRD_PARTY_LICENSES.html", [template]),
                                ("license-manifest.json", ["--format", "json"])):
                created.append(outputs[name])
                checked([*about, "--output-file", outputs[name], *extra], workspace, env, runner)
            created.append(outputs["gui-npm.cdx.json"])
            checked([*npm_prefix, "--package-lock-only", "--output-reproducible", "--output-format", "JSON",
                     "--output-file", outputs["gui-npm.cdx.json"], gui / "package.json"], gui, env, runner)
            for name in OUTPUT_NAMES:
                if name == "sbom-index.json":
                    continue
                path = plain_path(outputs[name])
                require(path.is_file() and path.stat().st_size > 0, f"release-compliance output is missing or empty: {name}")
                if name.endswith(".json"):
                    json.loads(path.read_text(encoding="utf-8"))
            final_inputs = input_summary(root, discover_inputs(root))
            require(final_inputs == initial_inputs, "release-compliance input drift detected while generating materials")
            final_repository = repository_snapshot(root, git, env, runner)
            require(final_repository["clean"] and final_repository["head"] == head,
                    "repository changed while generating release-compliance materials")
            final_tools = {name: sha(Path(path).resolve()) for name, path in paths.items()}
            require(final_tools == initial_tools, "release-compliance tool binary drift detected while generating materials")
            index = {"schemaVersion": 1, "project": "fsq-claw", "head": head,
                     "cargoLockSha256": initial_inputs["Cargo.lock"]["sha256"],
                     "npmLockSha256": initial_inputs["crates/claw-gui/package-lock.json"]["sha256"],
                     "sourceDateEpoch": epoch, "initialRepository": initial_repository,
                     "finalRepository": final_repository, "repositoryStable": True,
                     "inputs": {"initial": initial_inputs, "final": final_inputs, "stable": True},
                     "tools": {**TOOL_VERSIONS, "nodeVersion": node_version, "npmVersion": npm_version,
                               "binarySha256": initial_tools, "binarySha256Final": final_tools, "binarySha256Stable": True},
                     "nodeVersion": node_version, "npmVersion": npm_version,
                     "toolBinaries": {**initial_tools, "initial": initial_tools, "final": final_tools, "stable": True},
                     "toolBinarySummary": {"initial": initial_tools, "final": final_tools, "stable": True},
                     "artifacts": [{"name": name, "sha256": sha(outputs[name])}
                                   for name in OUTPUT_NAMES if name != "sbom-index.json"]}
            created.append(outputs["sbom-index.json"])
            with outputs["sbom-index.json"].open("x", encoding="utf-8", newline="\n") as stream:
                json.dump(index, stream, ensure_ascii=False, indent=2)
                stream.write("\n")
            json.loads(outputs["sbom-index.json"].read_text(encoding="utf-8"))
            require(sum(path.stat().st_size for path in outputs.values()) <= MAX_METADATA_BYTES,
                    "SBOM and license outputs exceed the 16 MiB budget")
            return index
    except BaseException:
        for path in created:
            # Only this run's exact output names are eligible; never recurse.
            if path.is_file() or path.is_symlink():
                path.unlink(missing_ok=True)
        raise


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--staging-dir", type=Path, required=True)
    parser.add_argument("--source-date-epoch", type=int)
    args = parser.parse_args(argv)
    try:
        generate(args.root, args.staging_dir, args.source_date_epoch)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"release-compliance generation failed: {error}\n")
    print(f"release-compliance materials generated in {args.staging_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
