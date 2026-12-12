# benches/

No standalone Criterion benchmark targets or `baselines/*.json` files are
checked into `benches/` today.

Hot-path, projection-budget, frame-slot, and large-document performance checks
currently run as deterministic workspace tests under `crates/` and `tests/`
(`cargo test --workspace`).
