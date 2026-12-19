# Releasing

Maintainers only. Cut a release when a set of changes is ready for users.

## Steps

1. Make sure `main` is clean and the release notes are written in
   `CHANGELOG.md` under a new `## [Unreleased]` block.
2. Run locally (no GitHub Actions spend):

   ```bash
   cargo fmt --check
   cargo clippy --locked --all-targets -- -D warnings
   cargo clippy --locked --all-targets --no-default-features -- -D warnings
   cargo test --locked
   cargo test --locked --no-default-features
   cargo build --release --locked
   cargo build --release --locked --no-default-features
   ```

   Gate actions are blocked on this account by GitHub billing, so CI cannot
   run remotely; local green is the gate.

3. Move the `Unreleased` block to `## [vX.Y.Z] - YYYY-MM-DD` in
   `CHANGELOG.md`.
4. Tag and push:

   ```bash
   git tag vX.Y.Z
   git push origin main vX.Y.Z
   ```

5. Build release artifacts locally and cross-compile Windows:

   ```bash
   CMAKE_TOOLCHAIN_FILE="$PWD/cmake/mingw-w64-toolchain.cmake" \
     cargo build --release --locked --target x86_64-pc-windows-gnu
   ```

   - Linux: `tar -czf opencode-ip-rotator-linux-x86_64.tar.gz -C target/release opencode-ip-rotator`
   - Windows: zip `opencode-ip-rotator.exe` with `libstdc++-6.dll`,
     `libgcc_s_seh-1.dll` and `libwinpthread-1.dll`

6. Create the GitHub Release from tag `vX.Y.Z` and attach the artifacts plus
   `SHA256SUMS` (verify with `sha256sum -c SHA256SUMS`).
7. Update the Omarchy plugin README if the proxy endpoints changed.

## Versioning

SemVer: `MAJOR.MINOR.PATCH`. Breaking config or endpoint changes bump
`MINOR`; fixes bump `PATCH`.
