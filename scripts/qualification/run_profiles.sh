#!/usr/bin/env bash
set -euo pipefail
PROFILE="${1:-fast}"
unset RUSTC_WRAPPER
case "$PROFILE" in
  fast)
    cargo test --all-features --test wave_n6_a1_regressions --test wave_n6_a2_regressions --test wave_n7_connector_semantics
    ;;
  standard)
    cargo test --all-features --lib
    cargo test --all-features --test wave_n7_connector_semantics --test wave_n7_fad_empirical
    ;;
  extended)
    cargo test --all-features
    ;;
  *)
    echo "Usage: $0 [fast|standard|extended]" >&2
    exit 2
    ;;
esac
