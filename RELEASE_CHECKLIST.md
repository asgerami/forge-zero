# Release checklist — v0.2.0

Do NOT run these steps from the Muse connector. The GitHub App cannot
create files under `.github/workflows/` (403 for workflow files), and
tag/release creation is not covered by the connector tools used here.
Do them in the GitHub web UI, or from a local git clone with your own
credentials. Everything below was prepared locally in step 3 and is
ready to go; nothing here has been executed.

## 0. What is already done (locally, verified)

- `install.sh` at repo root, POSIX sh, tested locally with
  `--from-file` (see "Local install test" in the step 3 report).
- `.github/workflows/release.yml` prepared locally (not on GitHub yet).
- `RELEASES.md` with exact asset names and v0.2.0 notes.
- README "Install (no Rust needed)" section added locally.
- `forge` 0.2.0 release binary builds clean, 22 tests pass.
- v0.2.0 code (21 files, CI file excluded) is already on GitHub at
  commit `5079e9ad58153777e03a08649af62a2355de81e2`, branch `main`.

## 1. Add the two workflow files via the GitHub web UI

The App cannot push these, so add them by hand. Contents are the
local files of the same names — copy-paste them verbatim.

(a) `.github/workflows/ci.yml`
    - Local: `.github/workflows/ci.yml`
    - Web UI: repo > Add file > Create new file, path
      `.github/workflows/ci.yml`, paste the local file, commit to `main`.
    - This file runs fmt, clippy (`-D warnings`), `cargo test -j1`,
      release build, and `./target/release/forge demo` on push/PR.

(b) `.github/workflows/release.yml`
    - Local: `.github/workflows/release.yml`
    - Web UI: same as above, path `.github/workflows/release.yml`,
      paste the local file, commit to `main`.
    - This file runs on tag push `v*` only.

Do (a) and (b) before tagging, so the tag run has both workflows in
place. After (a), check Actions: the CI run on `main` should go green.

## 2. Create tag v0.2.0

Exact tag name: `v0.2.0`

Option A — web UI (simplest):
- Repo > Releases > Draft a new release > Choose a tag: type `v0.2.0`
  > Target: `main` > Publish release. This creates the tag AND a
  release; the release workflow will then also run and attach assets.
  If you do this, skip the `gh release create` step below and just
  watch the workflow add the assets to this release.

Option B — from a local clone:
```sh
git clone https://github.com/asgerami/forge-zero.git
cd forge-zero
git tag v0.2.0
git push origin v0.2.0
```
The `release.yml` workflow triggers on the tag push and creates the
GitHub Release with `softprops/action-gh-release@v2`.

## 3. Watch the release workflow run

- Repo > Actions > Release. Wait for all three jobs.
- Expected assets (exact names):
  - `forge-linux-x86_64.tar.gz`
  - `forge-macos-arm64.tar.gz`
  - `forge-windows-x86_64.zip`
- Linux and macOS assets are `.tar.gz` containing `forge` at the top
  level; Windows is a `.zip` containing `forge.exe` at the top level.
- macOS and Windows jobs are NOT tested on this Linux VM; a first
  real tag run is their first true test. If a job fails, check its
  log first — the Linux job is the one validated locally.

## 4. Test the one-liner on a clean machine

On a machine without Rust and without a local `forge` build:

```sh
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge --version   # expect: forge 0.2.0
forge demo
forge bench
```

Expected: installs to `$HOME/.local/bin/forge`, no sudo, prints the
version, `forge demo` runs end to end. If `$HOME/.local/bin` is not
on PATH, the script prints the `export PATH=...` line to add.

## 5. Clean up (optional)

- Delete the stray `test-write-check` branch on GitHub (created
  during a write-permission test on 2026-12-09; it points at the
  v0.1 commit and is not needed).
- After the release is green, the next work is v0.3 (ForgeLang
  floats / strings / arrays, arity N, stack fix for
  `is_prime(104729)`).
