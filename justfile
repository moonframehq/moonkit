# rustfmt.toml uses options only nightly has.
fmt:
    cargo +nightly fmt --all

# Everything CI runs.
ci:
    cargo +nightly fmt --all --check
    cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
    cargo test --locked --workspace --all-features
    RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps
    ./scripts/check-boundaries.sh
    ./scripts/check-file-size.sh
    cargo +1.91 check --locked --workspace --all-features
