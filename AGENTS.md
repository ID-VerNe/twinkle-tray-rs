# Agent & Contributor Guidelines

## Local Pre-Commit Setup

Install the `pre-commit` framework hooks once per clone so formatting, linting, and config checks run automatically before every commit:

```bash
pre-commit install
```

Run all configured hooks across the entire repository (Rust formatting, Clippy, YAML/JSON validation, Python syntax checks for `scripts/generate_update_manifest.py`, and whitespace/EOF checks):

```bash
pre-commit run --all-files
```

## Required Local Cargo Verification Commands

Before pushing or opening a pull request, run the exact commands enforced by `.github/workflows/ci.yml`:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

- All checks run in strict mode; do not suppress Clippy warnings with global `#[allow(...)]` attributes.
- Keep `Cargo.lock` up to date whenever `Cargo.toml` dependencies change so `--locked` checks pass.
