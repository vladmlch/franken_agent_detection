# Franken Agent Detection Correctness Qualification Profiles

All portable qualification profiles run offline across all 10 supported connectors with zero private session archive dependencies.

- **Fast**: `./scripts/qualification/run_profiles.sh fast` — Wave N.6 regressions + 280-scenario permanent semantic ledger & 10-connector matrix (`wave_n7_connector_semantics`).
- **Standard**: `./scripts/qualification/run_profiles.sh standard` — full unit test suite + 280 semantic scenarios + 20,000-case adversarial parser fuzzing & filesystem mutation tests.
- **Extended**: `./scripts/qualification/run_profiles.sh extended` — full `--all-features` integration & unit test suite.
