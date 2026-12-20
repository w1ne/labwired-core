# CI budget

Owner decision (2026-12-20): exactly one required PR check, `fast-gate`, at
**3 min or less** wall clock. Everything that needs a full Rust build runs
nightly on `main` and on dispatch; a nightly failure opens or updates one
issue labelled `nightly-red`.

Measure, do not estimate: `gh api repos/w1ne/labwired-core/actions/runs/<id>/jobs`
gives `started_at` and `completed_at` per job.

## Before (measured 2026-12-20)

Source: the last 20 successful `pull_request` runs of `core-ci.yml`
(2026-12-15 to 2026-12-20), job time (`completed_at - started_at`). All jobs
run on GitHub-hosted `ubuntu-latest` (public repo); queue time was 0.

Required: `pr-gate`, `release-runner-contract`, `browser-layer`,
`pr-core-feature-off` (aggregate of the eight workers below), `fmt-autofix`.

| Job | median min | p90 | max |
| --- | ---: | ---: | ---: |
| pr-core-feature-off-tests | 13.4 | 16.2 | 17.1 |
| pr-default-members-lib | 10.8 | 12.5 | 13.1 |
| pr-oled-routing | 10.4 | 11.6 | 11.7 |
| browser-layer (R) | 10.3 | 12.5 | 13.2 |
| pr-performance / pr-throughput | 8.8 | 10.5 | 18.9 |
| pr-ngspice-differential | 7.3 | 9.2 | 9.3 |
| pr-gate (R) | 6.3 | 8.2 | 8.2 |
| pr-nrf52-rng-firmware | 5.7 | 6.8 | 7.1 |
| pr-ieee802154-world | 4.5 | 5.3 | 5.5 |
| pr-silabs-firmware | 4.0 | 5.2 | 5.4 |
| release-runner-contract (R) | 0.7 | 0.8 | 0.8 |
| pr-performance / perf-scope | 0.7 | 0.8 | 0.9 |
| fmt-autofix (R) | 0.5 | 0.6 | 0.7 |
| pr-performance / pr-perf-verdict | 0.2 | 0.3 | 0.3 |
| pr-core-feature-off (R), aggregate | 0.1 | 0.1 | 0.1 |

- Runner-minutes per PR, mean: **86 min**.
- Slowest required check (`pr-core-feature-off`, waits for all eight workers): **13.4 min** median, 17.1 max.
- Where the time goes: each worker compiles the workspace again. In
  `pr-core-feature-off-tests` the `labwired-core` unit-test step is 579 s and
  firmware survival 174 s; in `pr-default-members-lib` the lib tests are 673 s;
  in `browser-layer` the unit tests are 188 s and the wasm-pack build 180 s.

## Budget

| Check | budget |
| --- | ---: |
| fast-gate (required) | 3 min |
| fmt-autofix (not required) | 1 min |
| Runner-minutes per PR | 5 min |

## After

| Check | measured |
| --- | ---: |
| fast-gate, `--all-targets` clippy (run 50684101267) | 3.5 min |
| fast-gate, lib/bin clippy (runs on #2606) | 1.4 to 1.6 min |
