---
version: "0.1.2"
level: copilot
processes:
  design: copilot
  implementation: auto
  testing: auto
  documentation: auto
  review: hint
  deployment: copilot
---

This format is based on [AI-DECLARATION.md](https://ai-declaration.md/en/0.1.2).

## Notes

- RFWatch's code, tests, CI and documentation are written by an AI agent: [Hermes Agent](https://hermes-agent.nousresearch.com)
  running [Claude](https://claude.ai) by Anthropic, working for the WA0RC station team.
- The maintainer has delegated development decisions and pull-request merging to the agent (decision 34 in
  [`docs/decisions.md`](docs/decisions.md)): it records its decisions there, opens PRs and enables auto-merge, which
  lands only when the required CI check is green. Other contributors' PRs follow the normal review flow.
- The people behind it are hams, not Rust or TypeScript experts, and they don't review every line. Guardrails are
  mostly automated: CI gates (fmt, clippy, tests, an end-to-end replay, lint, gitleaks, cargo-deny, image scan) and
  the rules for agents in [`AGENTS.md`](AGENTS.md).
- Bundled third-party programs (DSD-neo, mbelib-neo, rtl-sdr) are their authors' work; this declaration covers
  RFWatch's own code and docs.
