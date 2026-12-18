# Contributing to Git Untangle

## Prerequisites

- **Rust (stable)** with `rustfmt` and `clippy`
- **Node.js `>= 22.0.0`** and **npm `>= 10`** (for `gitscope/` UI and `scripts/check.mjs`)

## Local Workflow

```bash
cargo fmt --all                                  # Format all Rust crates
cargo clippy --all-targets -- -D warnings        # Lint all Rust targets
cargo test --workspace                           # Run Rust workspace tests
(cd gitscope && npm ci && npm run typecheck && npm test)
node scripts/check.mjs                           # Run fail-at-end quality gate
```

## Quality Gates

Every pull request must pass `node scripts/check.mjs` and `.github/workflows/ci.yml` with zero warnings:

- **Rust Formatting**: `cargo fmt --all -- --check`
- **Rust Linting**: `cargo clippy --all-targets -- -D warnings`
- **Rust Testing**: `cargo test --workspace`
- **GitScope TypeScript & Tests**: `npm run typecheck` and `npm test` in `gitscope/`

## Conventions

- Keep pure DAG/untangling logic in `crates/commit-untangle-core` decoupled from Git I/O and UI code.
- Maintain strict CLI stream separation: structured output on `stdout`, logs/status on `stderr`.
- In `gitscope/`, use the structured logger (`gitscope/src/logger.ts`) rather than ad-hoc `console.log` calls.
- Dual-licensed under `MIT OR Apache-2.0`; all contributions are submitted under the same dual license.
