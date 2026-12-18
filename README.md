# opencode-ip-rotator-rs

A Rust proxy for OpenCode Zen free-tier models that automatically rotates your egress IP through Cloudflare WARP when the upstream returns HTTP 429 or when the learned per-IP token budget is about to run out.

It exposes OpenAI- and Anthropic-compatible endpoints so OpenCode (or any compatible client) can point at it unchanged:

- `POST /v1/chat/completions`
- `POST /v1/messages`
- `POST /v1/responses`
- `GET  /v1/models`
- `GET  /health` / `GET /status`
- `GET  /metrics`, `GET /usage`, `GET /dashboard`

The admin API on port `8001` (`POST /rotate`, `GET /health`, `GET /status`) lets you force a fresh WARP identity.

## How it works

- Forwards requests to the OpenCode Zen inference endpoints using the client's own headers.
- Detects `429` / quota exhaustion responses and rotates the Cloudflare WARP registration (new WireGuard identity → new egress IP).
- Learns the per-IP free token budget from real quota hits and rotates preemptively at a configurable ratio.
- Persists usage and learned budget in a local SQLite database (`data/metrics.db`).
- Optional outbound proxy pool (`data/proxies.txt` or `PROXY_LIST`), WARP health checks, periodic rotation, and a small live dashboard at `/dashboard`.

## Requirements

- Rust (edition 2024) and Cargo
- Docker (for the WARP SOCKS5 container) and a `warp-lite:latest` image exposing SOCKS5 on port `1080`
- The `warp-docker-cli` shim on your `PATH` (or point `WARP_CLI` at it). It is a drop-in `warp-cli` replacement that recreates the `opencode-warp` container to rotate the WARP registration and listens on `127.0.0.1:40000`.

## Quick start

```bash
# 1. Build the proxy
cargo build --release

# 2. Put the warp-cli shim on PATH (or set WARP_CLI)
export WARP_CLI="$PWD/warp-docker-cli"

# 3. Run it
PORT=8000 ROTATOR_PORT=8001 ./target/release/opencode-ip-rotator
```

Then point your OpenCode client at `http://127.0.0.1:8000/v1` and open `http://127.0.0.1:8000/dashboard` for live metrics.

## Configuration

All settings come from environment variables; sensible defaults are built in.

| Variable | Default | Purpose |
| --- | --- | --- |
| `BIND_ADDR` / `PORT` | `127.0.0.1` / `8000` | Proxy listener |
| `ROTATOR_BIND` / `ROTATOR_PORT` | `127.0.0.1` / `8001` | Admin API listener |
| `OPENCODE_ZEN_TARGET_BASE` | `https://opencode.ai/inference/openai/v1` | Upstream OpenAI-compatible base |
| `OPENCODE_ANTHROPIC_URL` | `https://opencode.ai/inference/anthropic/v1/messages` | Upstream Anthropic endpoint |
| `OPENCODE_MODELS_URL` | `https://opencode.ai/inference/v1/models` | Upstream model list |
| `DEFAULT_MODEL` | `big-pickle` | Fallback model name |
| `WARP_PROXY_URL` | `socks5h://127.0.0.1:40000` | Local WARP SOCKS5 egress |
| `WARP_CHECK_ENDPOINT` | `https://opencode.ai` | Endpoint used to verify egress health |
| `WARP_CLI` | unset | Path to `warp-cli` shim |
| `ROTATE_ON_429` | `true` | Rotate on quota responses |
| `AUTO_ROTATE_TOKENS` | `0` | Fixed token threshold (0 = use learned budget) |
| `AUTO_ROTATE_PREEMPT_RATIO` | `0.85` | Fraction of learned budget that triggers preemptive rotation |
| `AUTO_ROTATE_MIN_TOKENS` | `2000` | Minimum observed tokens before learning a budget |
| `ROTATOR_TOKEN` | empty | Optional bearer token for the admin API |
| `METRICS_DB_PATH` | `data/metrics.db` | SQLite metrics path |
| `PROXY_LIST_FILE` | `data/proxies.txt` | Optional outbound proxy list |
| `CUSTOM_OUTBOUND_PROXY` | empty | Single custom outbound proxy |
| `REQUIRE_OUTBOUND_PROXY` | `false` | Fail if no outbound proxy is configured |

See `src/config.rs` for the complete list, including rotation cooldowns, timeouts, and WARP autoconnect options.

## Repository layout

- `src/config.rs` — environment configuration
- `src/routes.rs` — proxy and admin routes
- `src/upstream.rs`, `src/protocol.rs`, `src/stream.rs` — request forwarding and protocol translation
- `src/rotator.rs` — WARP lifecycle, health checks, IP rotation
- `src/proxy_pool.rs`, `src/discovery.rs` — outbound proxy pool and model discovery
- `src/db.rs`, `src/metrics.rs`, `src/state.rs` — SQLite persistence and runtime metrics
- `src/dashboard.html` — built-in live dashboard
- `warp-docker-cli` — Cloudflare WARP `warp-cli` shim backed by Docker

## Legal note

This project is an independent tool and is not affiliated with OpenCode or Cloudflare. Respect the terms of service of any service you use and use it responsibly.

## License

MIT — see [LICENSE](LICENSE).
