# rustfmt.toml uses options only nightly has.
fmt:
    cargo +nightly fmt --all

# Everything CI runs.
ci:
    cargo +nightly fmt --all --check
    ./scripts/check-features.sh
    RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
    ./scripts/check-boundaries.sh
    ./scripts/check-file-size.sh
    cargo +1.91 check --locked --workspace --all-features
