# Rust Workspace Quality Gate Templates

Copy these templates when initializing a new Rust workspace (for example, a Tauri v2 desktop PoC or a Rust CLI/sidecar crate).

## 1. `rust-toolchain.toml`

```toml
[toolchain]
channel = "stable"
components = ["rustfmt", "clippy"]
```

## 2. Root `Cargo.toml` Workspace Lints

```toml
[workspace]
resolver = "2"
members = [
  # Add crates here
]

[workspace.lints.rust]
unsafe_code = "forbid"
unreachable_pub = "warn"

[workspace.lints.clippy]
all = { level = "warn", priority = -1 }
pedantic = { level = "warn", priority = -1 }
unwrap_used = "deny"
expect_used = "deny"
panic = "deny"
todo = "deny"
unimplemented = "deny"
dbg_macro = "deny"
await_holding_lock = "deny"
large_futures = "warn"
# Pragmatic exemptions to avoid noisy pedantic churn
module_name_repetitions = "allow"
missing_errors_doc = "allow"
missing_panics_doc = "allow"
```

In each member crate's `Cargo.toml`, inherit workspace lints:

```toml
[lints]
workspace = true
```

In unit test modules (`#[cfg(test)] mod tests`), allow test assertions cleanly:

```rust
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    // ...
}
```

## 3. `deny.toml` (Dependency & License Gate)

```toml
[advisories]
version = 2
yanked = "deny"

[licenses]
version = 2
allow = [
  "MIT",
  "Apache-2.0",
  "Apache-2.0 WITH LLVM-exception",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "ISC",
  "Unicode-3.0",
  "Zlib",
  "MPL-2.0",
]

[bans]
multiple-versions = "warn"
wildcards = "deny"

[sources]
unknown-registry = "deny"
unknown-git = "deny"
```

## 4. Local Pre-Commit / CI Check Command

```bash
cargo fmt --check \
  && cargo clippy --locked --workspace --all-targets -- -D warnings \
  && cargo test --locked --workspace --no-fail-fast
```
