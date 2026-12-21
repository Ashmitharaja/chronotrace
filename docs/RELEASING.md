# Releasing

One tag push publishes everything: GitHub Release binaries, crates.io, PyPI, npm, a GHCR image and the Pages site. No registry tokens are stored in the repository; each registry trusts this repository's GitHub Actions identity (OIDC).

Replace `OWNER` with the GitHub account or organization throughout (`Cargo.toml`, `crates/chronotrace-node/package.json`, `README.md`, `crates/chronotrace-py/python/chronotrace/__init__.py`).

## One-time setup

| registry | where | what to enter |
|---|---|---|
| GitHub | Settings → Environments | create `crates-io`, `pypi`, `npm` (add required reviewers if you want a manual gate) and `github-pages` |
| GitHub Pages | Settings → Pages | Source: **GitHub Actions** |
| crates.io | publish `chronotrace-core` and `ctrace` once by hand (`cargo login`, `cargo publish -p chronotrace-core`, `cargo publish -p ctrace`), then each crate → Settings → Trusted Publishing | repository `OWNER/chronotrace`, workflow `release.yml`, environment `crates-io` |
| PyPI | Account → Publishing → add a pending publisher | project `chronotrace`, owner `OWNER`, repository `chronotrace`, workflow `release.yml`, environment `pypi` |
| npm | publish `chronotrace` once by hand (`npm publish` from `crates/chronotrace-node` after a local build), then package → Settings → Trusted Publisher → GitHub Actions | organization/user `OWNER`, repository `chronotrace`, workflow `release.yml`, environment `npm` |
| GHCR | nothing: the workflow's `GITHUB_TOKEN` has `packages: write` | after the first push, make the package public under the repository's Packages tab if you want anonymous pulls |

The npm platform packages (`chronotrace-linux-x64-gnu` and so on) are published by `napi pre-publish` during `npm publish`. Each needs its own trusted-publisher entry once it exists, or a first manual publish.

## Each release

1. Make sure `main` is green.
2. Bump the version in **three** places, which must match:
   - `Cargo.toml` → `[workspace.package] version` and `[workspace.dependencies] chronotrace-core.version`
   - `crates/chronotrace-node/package.json` → `version`
   - `crates/chronotrace-py/pyproject.toml` takes its version from Cargo, so nothing to do there.
3. Run locally:
   ```sh
   cargo test --workspace
   cargo run --release -p ctrace -- bench --verify
   ```
4. Move the `Unreleased` notes in `CHANGELOG.md` under a new `## [X.Y.Z] - YYYY-MM-DD` heading. The release body is cut from that section.
5. If the wire format changed, bump `wire::VERSION`, regenerate the golden roots (`cargo test --test golden` prints the new values), and say so in the changelog.
6. Commit, tag and push:
   ```sh
   git commit -am "Release vX.Y.Z"
   git tag -a vX.Y.Z -m "vX.Y.Z"
   git push origin main vX.Y.Z
   ```
7. Watch the **Release** workflow. The `verify` job fails the whole release if the tag does not match the crate version, any test fails, or any `bench --verify` check fails.
8. After it finishes, check:
   ```sh
   cargo install ctrace --version X.Y.Z && ctrace bench --verify --quick
   pip install chronotrace==X.Y.Z && python -c "import chronotrace; print(chronotrace.__version__)"
   npm view chronotrace@X.Y.Z version
   docker run --rm ghcr.io/OWNER/chronotrace:X.Y.Z bench --verify --quick
   ```

## If a job fails halfway

Registries do not allow re-uploading a version. If crates.io succeeded but PyPI failed, fix the cause and re-run only the failed jobs from the Actions page (**Re-run failed jobs**); do not delete and re-push the tag. If a broken version reached a registry, yank it (`cargo yank --version X.Y.Z ctrace`, PyPI "Yank", `npm deprecate chronotrace@X.Y.Z "…"`) and release X.Y.Z+1.

## What runs where

| workflow | trigger | jobs |
|---|---|---|
| `ci.yml` | push to `main`, pull requests | fmt + clippy; tests and `bench --verify --quick` on Linux/macOS/Windows; MSRV 1.85; Python wheel + pytest; Node build + tests; 30 s fuzz smoke per target |
| `release.yml` | tag `v*` | verify → binaries (5 targets) → GitHub Release with SHA256SUMS; crates.io; PyPI wheels (6) + sdist; npm (5 targets); GHCR multi-arch image |
| `pages.yml` | tag `v*`, manual | full `bench --verify` and Criterion on the runner, rustdoc, static site |
