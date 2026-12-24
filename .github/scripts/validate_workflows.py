#!/usr/bin/env python3
"""Offline repository workflow/toolchain contract validation.

This script deliberately uses only the Python standard library. It does not
try to execute GitHub Actions and does not contact the network; it checks the
invariants that caused stable-lane and documentation drift:

* stable workflow lanes must override the repository's pinned reference
  toolchain explicitly;
* nightly-only rustc flags must not leak into stable lanes through cargo
  configuration or workflow environment;
* pinned workflows must name the same toolchain as rust-toolchain.toml;
* README's feature matrix and connector registry claims must match the
  current trimmed Cargo.toml/lib.rs surface.
"""

from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
errors: list[str] = []
checks = 0


def check(condition: bool, message: str) -> None:
    global checks
    checks += 1
    if not condition:
        errors.append(message)


def read(relative: str) -> str:
    return (ROOT / relative).read_text(encoding="utf-8")


cargo_text = read("Cargo.toml")
cargo = tomllib.loads(cargo_text)
features = cargo.get("features", {})
public_features = sorted(
    name for name in features if not name.startswith("_") and name != "default"
)
expected_features = sorted(
    [
        "all-connectors",
        "chatgpt",
        "codex-zstd",
        "connectors",
        "cursor",
        "devin",
        "opencode",
        "qoder-sqlite",
    ]
)
check(
    public_features == expected_features,
    f"public feature matrix drifted: Cargo.toml={public_features}, expected={expected_features}",
)

lib_rs = read("crates/franken-agent-types/src/slugs.rs")
registry_match = re.search(
    r"const KNOWN_CONNECTORS: &\[&str\] = &\[(?P<body>.*?)\];",
    lib_rs,
    re.DOTALL,
)
check(registry_match is not None, "src/lib.rs: KNOWN_CONNECTORS registry not found")
connectors = (
    re.findall(r'"([a-z0-9_-]+)"', registry_match.group("body")) if registry_match else []
)
expected_connectors = sorted(
    [
        "antigravity",
        "chatgpt",
        "claude",
        "codex",
        "cursor",
        "devin",
        "gemini",
        "opencode",
        "qoder",
        "qwen",
    ]
)
check(
    sorted(connectors) == expected_connectors,
    f"connector registry drifted: lib.rs={sorted(connectors)}, expected={expected_connectors}",
)

readme = read("README.md")
for feature in public_features:
    check(
        f"`{feature}`" in readme,
        f"README.md feature matrix does not document `{feature}`",
    )
for slug in connectors:
    check(
        f"`{slug}`" in readme,
        f"README.md connector coverage does not document `{slug}`",
    )
for stale in [
    "PiAgentConnector",
    "MuseConnector",
    "34 connector",
    "34 connectors",
    "openclaw/<agent>",
]:
    check(stale not in readme, f"README.md still contains stale connector claim {stale!r}")

rust_version = cargo.get("package", {}).get("rust-version")
check(rust_version == "1.85", f"Cargo.toml rust-version drifted: {rust_version!r}")
check(
    'rust-version = "1.85"' in readme or '`rust-version = "1.85"`' in readme,
    "README.md does not state the detection-only rust-version/MSRV contract",
)
check("Rust 1.88" in readme or "rust 1.88" in readme.lower(), "README.md does not state the connector Rust 1.88+ requirement")

cargo_config = read(".cargo/config.toml")
config = tomllib.loads(cargo_config)
rustflags = config.get("build", {}).get("rustflags", [])
check(
    not any(str(flag).startswith("-Z") for flag in rustflags),
    f".cargo/config.toml still injects nightly-only rustflags: {rustflags!r}",
)
check(
    "threads=4" not in cargo_config and "-Z" not in cargo_config,
    ".cargo/config.toml still mentions the removed -Z threads lane",
)

toolchain_text = read("rust-toolchain.toml")
toolchain = tomllib.loads(toolchain_text)
channel = toolchain.get("toolchain", {}).get("channel")
check(
    channel == "nightly-2026-08-31",
    f"rust-toolchain.toml reference channel drifted: {channel!r}",
)

workflow_dir = ROOT / ".github" / "workflows"
workflows = [
    path
    for path in sorted(workflow_dir.glob("*.yml")) + sorted(workflow_dir.glob("*.yaml"))
    if not path.name.startswith(("._", "."))
]
check(bool(workflows), "no GitHub workflow files found")
stable_lane_count = 0
for workflow in workflows:
    relative = workflow.relative_to(ROOT)
    text = workflow.read_text(encoding="utf-8")
    check("\t" not in text, f"{relative}: tab indentation is invalid/unsafe in workflow YAML")
    check("<<<<<<<" not in text and ">>>>>>>" not in text, f"{relative}: merge-conflict marker present")
    check("-Z threads" not in text and "threads=4" not in text, f"{relative}: nightly-only -Z threads flag leaked into workflow")
    check("RUSTFLAGS" not in text or "-Z" not in text, f"{relative}: RUSTFLAGS carries a nightly-only -Z flag")

    lines = text.splitlines()
    for index, line in enumerate(lines):
        if "uses: dtolnay/rust-toolchain@" not in line:
            continue
        revision = line.rsplit("@", 1)[1].strip()
        following = "\n".join(lines[index + 1 : index + 8])
        if revision == "stable":
            stable_lane_count += 1
            check(
                re.search(r"^\s+RUSTUP_TOOLCHAIN:\s*stable\s*$", text, re.MULTILINE) is not None,
                f"{relative}: stable lane does not explicitly override rust-toolchain.toml",
            )
        elif revision == "master":
            check(
                "toolchain:" in following,
                f"{relative}: @master rust-toolchain step does not pin an explicit toolchain",
            )
            check(
                channel is not None and f"toolchain: {channel}" in following,
                f"{relative}: @master rust-toolchain step differs from rust-toolchain.toml channel {channel!r}",
            )

check(stable_lane_count == 3, f"expected exactly 3 stable regression lanes, found {stable_lane_count}")
ci = read(".github/workflows/ci.yml")
check(
    "python3 .github/scripts/validate_workflows.py" in ci,
    "main CI does not run the offline workflow validation contract",
)

if errors:
    print("workflow/toolchain validation failed:", file=sys.stderr)
    for error in errors:
        print(f"  - {error}", file=sys.stderr)
    raise SystemExit(1)

print(f"workflow/toolchain validation passed ({checks} checks, {len(workflows)} workflows)")
