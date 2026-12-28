# Releasing radicom-codecs

Publishing is **tag-driven**: pushing a `v<version>` tag is the only trigger, and
`master`/`main` only builds and tests. The workflows are the authoritative
procedure — `.github/workflows/release.yml` verifies the tag against every crate
version, re-runs the gates, publishes the five crates in dependency order and
writes the release notes from the commit range, while `.github/workflows/ci.yml`
runs the same gates on a branch. This page records only what those files cannot.

`docs/changelog.md` is the record of what each release changed for its users; this page
is how a release gets made.

## Before tagging

- Push access to `cocosip/radicom-codecs`, and the repository secret
  **`CARGO_REGISTRY_TOKEN`**: a crates.io token allowed to publish the five library
  crates.
- The `radicom` version pinned in `[workspace.dependencies]` must already be on
  crates.io. The release build resolves it from the registry, so the publish job
  cannot start before that core release exists.

## Bumping the version

A bump edits the literals in the root `Cargo.toml` together — leaving any one
stale makes `cargo build` fail before publish:

1. `[workspace.package] version` and the five `version = "X.Y.Z"` literals under
   `[workspace.dependencies]` (`radicom-codecs*`); keep `radicom = "..."` at the
   published core version.
2. Refresh the tracked lockfiles — `cargo update -p radicom --precise X.Y.Z` for the
   workspace and for `benchmarks/`, which keeps its own — and commit them.
3. Update the installation example and compatibility notes in `README.md` and the
   design/development docs: consumers must use the same core version as the codecs
   because codec types and the global registry belong to that version.
4. Add the `## [X.Y.Z] - YYYY-MM-DD` section to `docs/changelog.md` with the headings
   the release touched (`### Added`, `### Changed`, `### Fixed`). State a
   dependency bump there even when no code changed.

## Local pre-flight

Run the gates the tag workflow re-runs before pushing the tag; `ci.yml` and
`release.yml` stay authoritative.

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo test --workspace --all-features
$env:RUSTDOCFLAGS = '-D warnings'
cargo doc --workspace --all-features --no-deps
cargo +1.100.1 check --workspace --all-features
cargo check --workspace --all-targets --all-features --target aarch64-unknown-linux-gnu
# Every published crate must ship LICENSE and README.md with valid metadata.
# `--list --allow-dirty` works before the new internal versions are published and
# after the bump has modified the working tree.
foreach ($pkg in 'radicom-codecs-rle','radicom-codecs-jpeg','radicom-codecs-jpeg-ls',
                 'radicom-codecs-jpeg2000','radicom-codecs') {
    cargo package -p $pkg --list --allow-dirty
}
```

## Cutting the release

```powershell
# After Cargo.toml, Cargo.lock and docs/changelog.md carry the new version:
$releaseVersion = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).packages[0].version
git tag "v$releaseVersion"
git push origin "v$releaseVersion"
```

## Recovery

- **A step failed mid-publish:** re-run the failed job for the same tag. Versions
  already on crates.io are skipped and a fresh crate is retried until the index
  exposes it, so only the remaining crates are pushed.
- **A bad version went out:** `cargo yank --version X.Y.Z <crate>` for each affected
  crate, then release a fixed `X.Y.(Z+1)`. Yanking is reversible with
  `cargo yank --undo`.
