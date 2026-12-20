# RFWatch documentation

| Document | Content |
|---|---|
| [requirements.md](requirements.md) | Goal, functional and non-functional requirements with status, out of scope |
| [architecture.md](architecture.md) | Components, data flow, HTTP API, build and CI |
| [data-format.md](data-format.md) | Event fields, metric names, example LogQL/PromQL and alert rules |
| [host-prep.md](host-prep.md) | Preparing a host and dongles; placement near transmitters |
| [multichannel.md](multichannel.md) | Several channels per dongle: config, plan rules, DSP cost, labels, phases |
| [telemetry-budget.md](telemetry-budget.md) | Measured export volume per path and the WA0RC LTE budget (NFR-5) |
| [../deploy/wa0rc5070](../deploy/wa0rc5070/README.md) | WA0RC station deployment draft: compose, frequency plan against the co-sited receivers, export settings (untested) |
| [../deploy/observability](../deploy/observability/README.md) | "RF monitors" Grafana board and Prometheus alert rules: import, labels, adding a site |
| [decisions.md](decisions.md) | Design decisions with reasons |
| [methodology.md](methodology.md) | Tracking, gates, testing strategy |
| [../AGENTS.md](../AGENTS.md) | Rules for AI agents working in this repo: receive only, gates, decisions, who merges |
| [ux.md](ux.md) | Web UI design |
