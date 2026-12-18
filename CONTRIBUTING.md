# Contributing

Thanks for your interest in opencode-ip-rotator-rs. Bug reports, feature ideas
and pull requests are welcome.

## How to contribute

1. Fork the repository and create a branch from `main`.
2. Make your change, then run:

   ```bash
   cargo fmt
   cargo clippy --all-targets -- -D warnings
   cargo test --locked
   cargo build --release --locked
   ```

3. Open a pull request against `main`. Describe what changed and why.

## Reporting bugs

Use the bug report issue template and include:

- your operating system and Rust version,
- how you run the proxy (binary, Docker, WARP or direct IP),
- the steps to reproduce, and
- relevant log lines.

## Releases

Maintainers push a tag like `v0.1.0`. The `Release` workflow builds Linux and
Windows binaries and attaches them to the GitHub Release.

## Code of conduct

This project follows the [Contributor Covenant](CODE_OF_CONDUCT.md).
