# AGENTS.md: rules for agents (Hermes, Claude Code, Codex) in this repo

**Who merges.** The maintainer has delegated RFWatch development decisions and PR merging to the Hermes agent
(decision 34): Hermes opens PRs, records decisions and enables auto-merge, which lands once the required `CI OK` check
is green. Every other contributor, human or agent, follows the normal review flow: branch, PR, a maintainer merges.
Nobody pushes to `main`, and no agent changes repo settings, rulesets or secrets.

- **Receive only (NFR-1, decision 4).** No transmit path and no connection to BrandMeister, reflectors or any other
  amateur network without a recorded decision. The SoapySDR helper opens only an RX stream;
  `scripts/check-soapy-rx-only.sh` enforces it in CI and the image build, so don't weaken or bypass it.
- **Tracking:** work is a GitHub issue with a phase milestone and labels; PRs say `Closes #N`. Conventional-commit
  titles, one PR per task. See [docs/methodology.md](docs/methodology.md).
- **Decisions** go in [docs/decisions.md](docs/decisions.md) as a new numbered row with who decided, the date and the
  reason. Before picking a number, check `main` and the diffs of open PRs for numbers they already claim. Change an
  existing decision only with a new row that says what it supersedes.
- **Stable names (NFR-6).** Event fields, metric names and labels are an interface for dashboards and alerts. Add,
  don't rename; a rename needs a decision, a migration note and [docs/data-format.md](docs/data-format.md) updated.
- **Docs change in the same PR** as the code they describe: requirements status, architecture, data-format,
  host-prep, multichannel.
- **Gates before every push** (CI runs the same; table in [docs/methodology.md](docs/methodology.md#gates-run-before-every-push-ci-runs-the-same)):
  - `scripts/rust-gates.sh`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
    `cargo test --workspace` (pedantic clippy config, `unsafe_code = forbid`; every behaviour change gets a test).
  - `scripts/e2e-synth.sh` and `scripts/e2e-multich.sh` (synthetic recordings through the real binary).
  - `scripts/web-gates.sh`: `npm run lint`, `npm run typecheck`, `npm test`, `npm run build`, `npm audit`.
  - `scripts/check-observability.sh` when `deploy/observability/` or a metric changes.
  - `scripts/smoke-test.sh`, `scripts/arm64-check.sh` (Cortex-A53) and `scripts/amd64-check.sh` (no-AVX CPU) when
    the Dockerfile, `upstream/` or `helpers/` change.
  - `shellcheck scripts/*.sh` and `gitleaks dir .`.
- **Screenshots:** a PR that changes the UI refreshes `img/screenshots/` with `scripts/screenshots.sh --fixture`,
  checks every changed image, and commits the regenerated `CAPTURED.md`.
- **Upstream pins** are the git submodules under `upstream/` (DSD-neo, mbelib-neo at the commit DSD-neo pins, decision
  10). Bump them in their own PR and summarise the upstream diff.
- **Image:** runs as a non-root user, no `--privileged`. Pin every base image by tag and digest, and every GitHub
  Action by commit SHA with the version in a comment.
- **No secrets** in git, configs, logs, events or exports. Examples use placeholders.
