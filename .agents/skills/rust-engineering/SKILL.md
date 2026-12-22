---
name: rust-engineering
description: >-
  Engineering-grade Rust coding standards, strict Cargo quality gates, and
  incremental TypeScript-to-Rust migration workflow for this repository.
  Use whenever writing, reviewing, scaffolding, or migrating any Rust code,
  Cargo workspace, crate, sidecar, or CLI module.
---

# Rust Engineering & TS-to-Rust Migration

Use this skill to write idiomatic, maintainable, AI-verifiable Rust in Pigu and to migrate TypeScript modules incrementally without regressions.

## Source Of Truth

1. **Microsoft Pragmatic Rust Guidelines**: A local copy lives at `.opencode/references/rust-guidelines.txt` (if missing, download `https://microsoft.github.io/rust-guidelines/agents/all.txt` there — `.opencode/references/` is gitignored). Search it for specific `M-*` rules when making API, error, async, or performance decisions.
2. **Current Crate APIs**: Never guess crate APIs from older major versions (especially `tauri` v2, `tokio`, `axum`, `reqwest`, `rusqlite`, `clap`). Check the exact version in `Cargo.toml` / `Cargo.lock` and verify via Context7, `cargo doc`, or crate source.
3. **Existing TypeScript Behavior**: When migrating an existing Pigu module, treat the current TypeScript implementation and its tests as the behavioral specification.

## Workspace & Toolchain Discipline

- Pin the Rust toolchain with `rust-toolchain.toml` (`stable` or exact version) inside the Rust workspace root.
- Declare third-party crates **once** in root `[workspace.dependencies]`; member crates inherit with `{ workspace = true }`. Do not add obscure crates for trivial helpers.
- Configure strict `[workspace.lints]` and `deny.toml` from day one — see [references/quality-gates.md](references/quality-gates.md) for the canonical templates.
- Keep `unsafe_code = "forbid"` at workspace level. If FFI or OS interop genuinely requires `unsafe`, isolate it inside a dedicated thin crate/module with a `// SAFETY:` invariant comment on every block.

## Core Coding Standards

### Error Handling & Panics
- **Libraries / internal crates**: Use typed errors with `thiserror`. Propagate errors with `?`; never silently drop errors.
- **Binaries / entrypoints**: `anyhow` is acceptable only at the top-level application/CLI boundary.
- **No accidental panics**: Never use `.unwrap()`, `.expect()`, `todo!()`, `unimplemented!()`, or unchecked indexing in production paths. Reserve panics strictly for broken internal programming invariants, with a descriptive message (`M-PANIC-ON-BUG`).

### Types, Ownership & API Shape
- Prevent primitive obsession with newtypes (`struct SessionId(String);`) at domain boundaries (`M-DESIGN-FOR-AI`).
- Prefer borrowing (`&str`, `&[T]`, `impl AsRef<Path>`) over unnecessary `.clone()` or `String` ownership in function parameters.
- Prefer concrete types over generics, and generics over `dyn Trait`, unless dynamic dispatch is truly required.
- Avoid macros (especially proc macros) unless code duplication is genuinely severe (`M-MACRO-LAST-RESORT`).
- Put a concise one-line doc comment on public modules and exported items so both humans and agents can navigate without reading every implementation.

### Async & Concurrency (Tokio)
- **Never hold a `std::sync::Mutex` (or `RwLock`) guard across an `.await` point.** Drop the guard before awaiting, or use `tokio::sync::Mutex` only when locking across `.await` is unavoidable.
- **Never block the async executor or UI thread** with sync filesystem, heavy CPU, SQLite, or subprocess waits — offload to `tokio::task::spawn_blocking`.
- **Always use bounded channels** (`tokio::sync::mpsc::channel(cap)`) between producers and UI/consumers so slow consumers apply backpressure instead of leaking memory.
- Wire explicit shutdown/cancellation (`tokio_util::sync::CancellationToken` or drop-based guards) for every background task and child process so no zombie sidecars or orphaned SSH processes survive exit.

## TypeScript-to-Rust Migration Protocol

Follow **Strangler-Fig + Parity Testing**; never do a big-bang rewrite:

1. **Pick a clean boundary first**: Only migrate a slice whose contract is an explicit wire/IPC/CLI boundary (HTTP/SSE, JSON-RPC, Tauri IPC command, stdio protocol).
2. **Capture golden fixtures from TypeScript**: Before writing Rust logic, record representative inputs, outputs, and edge cases from the existing TS module.
3. **Verify behavioral parity**: Run the Rust implementation against the same fixture suite.
4. **Log every intentional deviation**: If Rust intentionally differs from TS (e.g., stricter validation or improved error format), record it in a `parity/deviations/` markdown note beside the crate. An undocumented difference is a bug.
5. **Keep a fast rollback path**: Until the Rust slice passes all parity and E2E checks, keep the existing TS path buildable and selectable.

## Mandatory Verification Gate

Before declaring any Rust task complete, every check below must pass with zero warnings:

```bash
cargo fmt --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
```

If `cargo-deny` is installed, also run:

```bash
cargo deny check
```

Never weaken clippy lints or add `#[allow(...)]` to silence real issues without a brief justification comment.
