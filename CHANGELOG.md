# Changelog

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
