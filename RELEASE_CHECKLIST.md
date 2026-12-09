# Release checklist — current state (v0.5.0 released, v0.6.0 pending)

## Done

- v0.3.0 released 2026-12-09, tag `v0.3.0`, Linux 1.7 MB, macOS 1.56 MB, Windows 1.44 MB.
- v0.4.0 released 2026-12-09, tag `v0.4.0` on main commit `739a652`, Latest, Linux 1.38 MB, macOS 1.24 MB, Windows 1.39 MB. Release workflow run #2 succeeded in 2m 6s.
- Workflow files `.github/workflows/ci.yml` and `release.yml` are on GitHub, added via the web UI. The GitHub App cannot create files under `.github/workflows/`, so any future workflow change also needs the web UI.
- Install one-liner tested 2026-12-09 in a clean temp home: downloaded v0.4.0, installed `forge 0.4.0`, `forge demo` ran with the optimized column as n/a without rustc, as designed.
- Full test run 2026-12-09: fmt clean, clippy clean, 39 unit tests passing, 11 integration tests passing on rerun. Note: `watch_once_optimizes` failed twice in full-suite runs and passed alone and on a later full run, so it is flaky in the suite, likely a timing or shared-state race.

- v0.5.0 released 2026-12-09, tag `v0.5.0`.
- v0.6.0 prepared 2026-12-09 (forge_eval agent loop): version bumped to 0.6.0, fmt and clippy clean, 105 tests passing (88 unit + 17 integration) with `cargo test -j1`, `forge demo` runs in ~7 s, release binary 4.0 MB. Install fallback tag moved to `v0.5.0`.

## Remaining

- Release v0.6.0: after the PR is merged, create the tag in the web UI (Releases > Draft a new release, tag `v0.6.0`, target `main`, notes from the v0.6.0 section of RELEASES.md). Then check the three assets and run the install one-liner in a clean temp home (`forge --version` should print `forge 0.6.0`).

- Delete the stray `test-write-check` branch on GitHub (created during a write-permission test on 2026-12-09; it points at the v0.1 commit and is not needed). No delete-branch tool is available in the connector, so delete it in the web UI: repo > Branches > delete `test-write-check`.
- For the next release, create the tag in the web UI (Releases > Draft a new release, tag `vX.Y.Z`, target `main`). The release workflow triggers on the tag and builds the three assets.
