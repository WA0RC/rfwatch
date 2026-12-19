# Security

Report vulnerabilities privately through GitHub's **Report a vulnerability** button (Security tab), not in a public
issue.

RFWatch's HTTP API is read-only and has no authentication. It listens on `127.0.0.1` by default; if you set
`web.listen` to a LAN address, keep it on a trusted network or behind a reverse proxy with authentication. Never
expose it to the internet. The OTLP exporter speaks plain HTTP and is meant for a collector on the same host or LAN.
