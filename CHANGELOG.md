# Changelog

## [0.2.0] - 2026-12-19

### Added

- `dashboard` Cargo feature, enabled by default, gating `/dashboard`,
  `/dashboard/stats`, their handlers and the embedded `dashboard.html`
- `--no-default-features` builds without the dashboard while keeping
  `/health`, `/status`, `/metrics`, `/usage`, `/v1/*` and the admin API; a test
  checks that `/dashboard` answers `404` without the feature

### Fixed

- Fall back to the direct host IP instead of returning `502 upstream_connect_error` when the WARP SOCKS tunnel is dead or unreachable, and mark WARP unhealthy for `WARP_FAILURE_COOLDOWN` before retrying it
- Use bounded SOCKS/direct connect timeouts (`UPSTREAM_CONNECT_TIMEOUT`) instead of 30 s per connect attempt
- Verify `egress_ip` through WARP SOCKS with a bounded `WARP_PROBE_TIMEOUT`, log whether egress is `via warp` or `via direct`, and stop treating the direct IP as a successful WARP rotation
- Run WARP health probes through the WARP SOCKS proxy when its port is open so a dead tunnel is detected instead of probing the direct host

### Changed

- `WARP_FORCE_IPV6` now defaults to `false` because the bundled `warp-lite` container disables IPv6 and the IPv6-first attempt added latency before falling back

## [0.1.0] - 2026-12-18

### Added

- OpenAI-compatible `/v1/chat/completions`, `/v1/responses`, `/v1/models`
- Anthropic-compatible `/v1/messages`
- Automatic Cloudflare WARP IP rotation on HTTP 429 / quota exhaustion
- Preemptive rotation from the learned per-IP free token budget
- SQLite persistence of usage, quotas, IP history and model usage
- Prometheus-style `/metrics`, usage and status endpoints
- Built-in live dashboard at `/dashboard`
- Admin API on port 8001 (`POST /rotate`, `GET /status`)
- Optional outbound proxy pool and custom proxy
- `warp-docker-cli`: `warp-cli` shim backed by the `warp-lite:latest` container
- 26 unit tests covering protocol, stream, discovery, proxy pool, state, metrics and SQLite
- MIT license, README, Dockerfile, CI, release workflow, contributing and security docs
