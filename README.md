# franken-agent-detection

<div align="center">
  <img src="fad_illustration.webp" alt="franken-agent-detection - local deterministic coding-agent installation detection">
</div>

<div align="center">

[![crates.io](https://img.shields.io/crates/v/franken-agent-detection.svg)](https://crates.io/crates/franken-agent-detection)
[![docs.rs](https://img.shields.io/docsrs/franken-agent-detection)](https://docs.rs/franken-agent-detection)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

</div>

A Rust crate with two synchronous, local, read-only layers for coding-agent
tooling:

1. **Detection** (always compiled): report which known coding agents are
   installed on this machine as one stable, JSON-serializable report.
2. **Connectors** (feature-gated): read supported agents' session history into
   one normalized conversation model, with pre-parse source discovery,
   provenance, streaming, incremental scanning, and resumable source-boundary
   hooks. This is the parsing layer used by
   [`cass`](https://github.com/Dicklesworthstone/coding_agent_session_search).

```bash
cargo add franken-agent-detection                                # detection only
cargo add franken-agent-detection --features all-connectors      # every connector
```

No connector writes to, checkpoints, repairs, or otherwise mutates an agent's
store. SQLite-backed stores are opened through the crate's read-only `rusqlite`
facade, including snapshot fallback for stores whose WAL state cannot be read
safely in place.

## Detection

Detection is available with the default feature set (`default = []`):

```rust
use franken_agent_detection::{
    detect_installed_agents, AgentDetectOptions, AgentDetectRootOverride,
};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report = detect_installed_agents(&AgentDetectOptions {
        only_connectors: Some(vec!["codex".into(), "gemini".into()]),
        include_undetected: true,
        root_overrides: vec![AgentDetectRootOverride {
            slug: "codex".into(),
            root: PathBuf::from("/tmp/mock-codex"),
        }],
    })?;

    println!(
        "Detected {} of {}",
        report.summary.detected_count, report.summary.total_count
    );
    Ok(())
}
```

Important detection APIs:

| API | Purpose |
|---|---|
| `detect_installed_agents` | Run filesystem probes and produce `InstalledAgentDetectionReport` |
| `AgentDetectOptions` | Restrict slugs, include undetected entries, and supply deterministic root overrides |
| `default_probe_paths_tilde` | Return the `~/…` probe table for remote or shell-based probes |
| `canonical_connector_slug` | Resolve public aliases and emitted conversation slugs to canonical slugs |
| `AgentDetectError` | Reports unknown slugs explicitly |

The canonical detection registry currently contains ten agents:
`antigravity`, `chatgpt`, `claude`, `codex`, `cursor`, `devin`, `gemini`,
`opencode`, `qoder`, and `qwen`. Detection probes are filesystem probes only:
they do not open databases, validate schemas, or require connector features.

Environment relocation settings shared with the connectors include:

| Agent | Environment settings |
|---|---|
| Antigravity | `CASS_ANTIGRAVITY_DATA_ROOT` |
| Claude Code | `CLAUDE_CONFIG_DIR` (with XDG/home defaults) |
| Codex | `CODEX_HOME` |
| Cursor | `CASS_CURSOR_PROJECTS_ROOT` |
| Devin | `CASS_DEVIN_DATA_ROOT` |
| Gemini | `GEMINI_HOME` |
| OpenCode | `OPENCODE_SQLITE_DB`, `OPENCODE_STORAGE_ROOT` |
| Qoder | `QODER_PROJECTS_DIR`, `QODER_HOME` |
| Qwen | `QWEN_RUNTIME_DIR`, `QWEN_HOME` |

## Connectors

Enable `connectors` for the base parsing layer, plus optional features for
compressed, encrypted, or SQLite-backed stores. Example:

```rust
use franken_agent_detection::{
    CodexConnector, Connector, ScanContext, ScanRoot, get_connector_factories,
};
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    // One connector at its default location.
    let ctx = ScanContext::local_default(PathBuf::from("/tmp/cass-state"), None);
    for conversation in CodexConnector::new().scan(&ctx)? {
        println!("{:?}: {} messages", conversation.title, conversation.messages.len());
    }

    // Every connector compiled into this build, over explicit roots.
    let ctx = ScanContext::with_roots(
        PathBuf::from("/tmp/cass-state"),
        vec![ScanRoot::local(PathBuf::from("/home/me/.codex"))],
        None, // or Some(since_ms) for an incremental scan
    );
    for (slug, make) in get_connector_factories() {
        make().scan_with_callback(&ctx, &mut |conversation| {
            println!("{slug}: {:?}", conversation.external_id);
            Ok(())
        })?;
    }
    Ok(())
}
```

Connectors emit `NormalizedConversation` values containing `agent_slug`,
`external_id`, `title`, `workspace`, `source_path`, timestamps, structured
metadata, and ordered `NormalizedMessage` values. Messages preserve content,
raw provider records in `extra`, and structured tool/skill invocations where
the provider records them. Token extraction helpers preserve provider-reported
usage when present and clearly distinguish estimates from API data.

### Feature flags

| Feature | Meaning |
|---|---|
| `connectors` | Connector framework and the dependency-light JSON/JSONL connectors |
| `codex-zstd` | Read compressed Codex `rollout-*.jsonl.zst` files |
| `chatgpt` | ChatGPT connector, including AES-GCM encrypted v2/v3 conversations |
| `cursor` | Cursor SQLite (`state.vscdb`) support in addition to agent transcripts |
| `opencode` | OpenCode SQLite (`opencode.db`) support in addition to legacy JSON storage |
| `devin` | Devin CLI/IDE SQLite stores |
| `qoder-sqlite` | Qoder native SQLite title-store enrichment |
| `all-connectors` | All connector features above |
| `_sqlite-sync` | Internal shared SQLite facade; not a public connector feature |

With only `connectors`, the factory list contains the base connectors:
`codex` (uncompressed rollouts), `gemini`, `claude`, `antigravity`, `qoder`,
and `qwen`. `DevinConnector` is also compiled, but without the `devin` feature
its scan and discovery methods return empty results. Optional features add
`opencode`, `chatgpt`, and `cursor`, and enable SQLite-backed Devin/Qoder
behavior. The exact compiled set is always available at runtime through
`get_connector_factories()`.

### Storage coverage

| Slug | Agent | Session storage read |
|---|---|---|
| `antigravity` | Antigravity IDE / `agy` CLI | transcript JSONL plus descriptor and companion metadata |
| `chatgpt` | ChatGPT desktop | conversation JSON, including encrypted generations with `chatgpt` |
| `claude` | Claude Code | session JSONL |
| `codex` | Codex CLI | rollout JSONL; compressed rollouts with `codex-zstd` |
| `cursor` | Cursor | Agent transcripts; Composer `state.vscdb` with `cursor` |
| `devin` | Devin CLI / IDE | `sessions.db` and `acp-messages/*.db` with `devin` |
| `gemini` | Gemini CLI | session JSON and event-sourced JSONL |
| `opencode` | OpenCode | legacy JSON storage; `opencode.db` with `opencode` |
| `qoder` | Qoder | project session JSONL; native title store with `qoder-sqlite` |
| `qwen` | Qwen Code | current project JSONL, subagent JSONL, and legacy `tmp` JSON |

### Scanning APIs and policies

| API / setting | Purpose |
|---|---|
| `discover_source_files` | Pre-parse inventory of source files and dependency sidecars, with roles, provenance, size, and mtime |
| `scan_with_callback` / `supports_streaming_scan` | Incremental conversation emission without materializing the full corpus |
| `scan_with_source_boundaries` / `supports_source_boundaries` | Resumable ingestion hooks: pre-parse admission and post-emission completion records |
| `ScanContext::since_ts` | Incremental freshness cutoff; dependency sidecars participate where they affect parsing |
| `ScanRoot::remote`, `Origin`, `mirrored_store` | Attribute and scan synchronized copies of remote host stores without losing host provenance |
| `ScanRoot::with_rewrite`, `with_agent_rewrite`, `with_mapping` | Rewrite remote workspace prefixes and preserve original workspace metadata |
| `ScanContext::with_progress_tick` | Host liveness/stall-watchdog callback during long scans |
| `ScanContext::without_local_default_stores` | Hermetic mode that prevents ambient `$HOME`/XDG stores from joining explicit scans |
| `CASS_EXCLUDE_PATHS` | Comma/newline-separated files or directories excluded before opening or parsing |

Completion records identify the primary file actually read and fingerprint
required reconstruction sidecars. SQLite connectors treat `-wal`, `-shm`, and
`-journal` companions as one dependency bundle: existing companions participate
in discovery and freshness, excluded companions withdraw the store before
SQLite can read them, and source-boundary implementations track relevant
absence-to-appearance transitions.

## Installation

For detection only:

```toml
[dependencies]
franken-agent-detection = "0.3"
```

For all session connectors:

```toml
[dependencies]
franken-agent-detection = { version = "0.3", features = ["all-connectors"] }
```

From source:

```bash
git clone https://github.com/Dicklesworthstone/franken_agent_detection
cd franken_agent_detection
cargo test --locked --all-features
```

## Toolchain and MSRV

`Cargo.toml` declares `rust-version = "1.85"` for the default detection-only
crate. That MSRV applies to `default = []`.

Connector code uses Rust 2024 `let`-chains and therefore requires Rust 1.88 or
newer when any connector feature is enabled. This applies equally to the
SQLite-backed features; SQLite support does not require a nightly compiler.

The repository still pins `nightly-2026-08-31` in `rust-toolchain.toml` as its
reference development toolchain. The pin is not part of the crate's MSRV
contract. To test a stable compiler inside a checkout, override the pin, for
example:

```bash
RUSTUP_TOOLCHAIN=stable cargo test --locked --no-default-features --features connectors
```

`.cargo/config.toml` intentionally does not set nightly-only `-Z` rustflags.
It only raises `RUST_MIN_STACK` for deep debug-build SQLite test stacks.

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `UnknownConnectors` error | Slug is not in the ten-agent registry | Use a canonical slug or documented alias |
| Empty detection results | No probe roots exist | Set `include_undetected = true` to inspect evidence |
| A connector scans nothing | Required feature is disabled or store layout is absent | Enable the feature from the table above and use explicit `ScanRoot`s for custom layouts |
| Non-deterministic tests | Ambient home-directory probing | Use `root_overrides`, explicit roots, and `without_local_default_stores` |
| Stable toolchain not used in a checkout | `rust-toolchain.toml` takes precedence over rustup's default | Set `RUSTUP_TOOLCHAIN=stable` or invoke `cargo +stable` |
| Stack overflow in SQLite tests | Deep debug-build connector test stacks | Keep `.cargo/config.toml`'s `RUST_MIN_STACK` setting |

## Design goals and limitations

1. Keep output stable for downstream tooling and snapshot tests.
2. Keep behavior explicit: unknown slugs, unsupported store versions, unreadable
   sources, and incomplete provenance are reported rather than guessed.
3. Stay local, synchronous, and read-only.
4. Remote scans operate on synchronized byte copies; the host is responsible
   for copying a database and its live sidecars as a coherent set.
5. There is no background watcher. Scans run when called; `since_ts` and
   source-boundary hooks make repeated scans incremental and resumable.

## About Contributions

> *About Contributions:* Please don't take this the wrong way, but I do not accept outside contributions for any of my projects. I simply don't have the mental bandwidth to review anything, and it's my name on the thing, so I'm responsible for any problems it causes; thus, the risk-reward is highly asymmetric from my perspective. I'd also have to worry about other "stakeholders," which seems unwise for tools I mostly make for myself for free. Feel free to submit issues, and even PRs if you want to illustrate a proposed fix, but know I won't merge them directly. Instead, I'll have Claude or Codex review submissions via `gh` and independently decide whether and how to address them. Bug reports in particular are welcome. Sorry if this offends, but I want to avoid wasted time and hurt feelings. I understand this isn't in sync with the prevailing open-source ethos that seeks community contributions, but it's the only way I can move at this velocity and keep my sanity.

## Codex development

For work on the Codex reader, run
`cargo test --locked -p franken-agent-codex --features codex-zstd --lib`.
This target does not compile the provider registry or other connectors.
The full facade continues to expose `franken_agent_detection::CodexConnector`
and `franken_agent_detection::connectors::codex`.

## License

MIT
