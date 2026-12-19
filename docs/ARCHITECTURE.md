# Architecture

opencode-ip-rotator is a Rust reverse proxy for OpenCode Zen free-tier models.
Clients point at one stable local endpoint (`http://127.0.0.1:8000/v1`); the
proxy forwards requests upstream through Cloudflare WARP or the direct host IP,
rotates the egress IP on quota exhaustion, and serves live usage metrics.

## Components

| File | Responsibility |
| --- | --- |
| `src/main.rs` | Bootstrap: config, state, admin and public servers |
| `src/config.rs` | Environment configuration with validation and defaults |
| `src/routes.rs` | Public HTTP routes (`/v1/*`, `/health`, `/status`, `/metrics`, `/usage`, optional `/dashboard`) |
| `src/upstream.rs` | HTTP forwarding to OpenCode Zen: direct, WARP SOCKS5 or custom proxy |
| `src/protocol.rs` | OpenAI-compatible and Anthropic-compatible request/response translation |
| `src/stream.rs` | SSE streaming passthrough for both protocols |
| `src/rotator.rs` | WARP lifecycle, health checks, IP verification, rotation on 429 / preemptive budget |
| `src/proxy_pool.rs` | Outbound proxy pool (`proxies.txt`) and WARP SOCKS health with cooldown |
| `src/discovery.rs` | Free model discovery from OpenCode Zen |
| `src/db.rs` / `src/metrics.rs` | SQLite persistence and runtime counters |
| `src/state.rs` | Shared runtime state and admin API |
| `src/dashboard.html` | Embedded live dashboard (feature `dashboard`) |

## Data flow

1. Client sends an OpenAI/Anthropic-compatible request to `/v1/*`.
2. `protocol.rs` translates it to the OpenCode Zen upstream shape.
3. `upstream.rs` forwards it: through WARP SOCKS5 when reachable and healthy,
   otherwise through the direct host IP or a pool proxy (`REQUIRE_OUTBOUND_PROXY`
   disables the direct fallback).
4. On HTTP 429 or when learned tokens hit `AUTO_ROTATE_PREEMPT_RATIO` of the
   per-IP budget, `rotator.rs` rotates the WARP registration and verifies the
   new egress IP through the WARP SOCKS proxy.
5. `db.rs` persists usage, quotas, IP history and model usage in SQLite
   (`data/metrics.db`).
6. `/dashboard`, `/dashboard/stats`, `/metrics` and `/usage` expose live state;
   `POST /rotate` on the admin port forces a rotation.

## Failure handling

- WARP SOCKS connect attempts are bounded by `UPSTREAM_CONNECT_TIMEOUT`.
- Failed WARP probes mark WARP unhealthy for `WARP_FAILURE_COOLDOWN` seconds;
  requests go direct meanwhile.
- BoringSSL (via `boring`/`hyper-boring`) is the TLS stack, matching Bun-compatible
  behavior expected by the upstream.
