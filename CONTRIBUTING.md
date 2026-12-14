# Contributing to editxr

Everyone who takes part in the project is expected to follow the [code of conduct](CODE_OF_CONDUCT.md).

Contributions are welcome under the repository's dual `MIT OR Apache-2.0` license (see the License section of [`README.md`](README.md#license)). Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in `editxr` is dual-licensed under `MIT OR Apache-2.0`, without additional terms or conditions.

## Architectural invariants

1. **Single-writer canonical document.** Every mutation to document bytes goes through the transaction engine in `crates/editxr-document` and the single-writer reducer in `crates/editxr-core`. The Markdown parser and viewport projection are derived views and are never canonical.
2. **Test-first changes.** Behavioural changes should include a regression test that fails without the fix and passes with it. Features that mutate state or cross trust boundaries should also include negative (refusal) tests.
3. **Pinned dependencies and MSRV.** External dependencies in the root `Cargo.toml` use exact version pins (`=major.minor.patch`) and must pass `cargo deny check`. Keep compatibility with the workspace `rust-version` floor as well as the pinned toolchain in `rust-toolchain.toml`.

## Local setup and checks

`rust-toolchain.toml` selects the pinned Rust toolchain with `rustfmt` and `clippy`. See [`docs/GETTING_STARTED.md`](docs/GETTING_STARTED.md) for prerequisites and build instructions.

Run the workspace checks locally before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
cargo deny check
```

## Pull requests

- Keep each pull request focused on one logical change, explain the motivation and user-visible impact, and note the tests that exercise the change.
- CI (`.github/workflows/ci.yml`) runs `rustfmt`, `clippy` (`-D warnings`), the workspace test suite, a release binary build, the MSRV build, and `cargo deny check`.

## Security and releases

Report security vulnerabilities privately as described in [`SECURITY.md`](SECURITY.md). Release notes are published on GitHub Releases; see [`CHANGELOG.md`](CHANGELOG.md).
