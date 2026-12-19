# opencode-ip-rotator-rs

[![CI](https://github.com/autcir/opencode-ip-rotator-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/autcir/opencode-ip-rotator-rs/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/autcir/opencode-ip-rotator-rs)](https://github.com/autcir/opencode-ip-rotator-rs/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Rust edition 2024](https://img.shields.io/badge/rust-edition%202024-orange)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)

A Rust reverse proxy for OpenCode Zen free-tier models. It speaks OpenAI- and
Anthropic-compatible APIs, forwards every request through Cloudflare WARP, and
rotates your egress IP the moment the upstream returns HTTP 429 or the learned
per-IP free token budget runs low.

OpenCode (or any compatible client) keeps pointing at one stable local endpoint:
the proxy handles quotas, IP rotation, model discovery and usage metrics behind
the scenes.

![Live dashboard showing verified IP, location, rotation count and model usage](docs/dashboard.png)

## Features

- OpenAI-compatible `POST /v1/chat/completions`, `POST /v1/responses`, `GET /v1/models`
- Anthropic-compatible `POST /v1/messages`
- Health, status, Prometheus-style `/metrics` and usage endpoints
- Optional built-in live dashboard at `/dashboard` (Cargo feature `dashboard`, enabled by default)
- Automatic IP rotation on HTTP 429 / quota exhaustion, with cooldown
- Preemptive rotation at a fraction of the learned per-IP token budget
- Learned budget persisted in SQLite (`data/metrics.db`)
- Optional outbound proxy pool (`proxies.txt`, `PROXY_LIST`, `CUSTOM_OUTBOUND_PROXY`)
- Cloudflare WARP SOCKS5 egress via `warp-cli` (Linux, macOS, Windows)
- Automatic fallback to the direct host IP when the WARP SOCKS tunnel is dead or unreachable, with a cooldown before WARP is retried
- Periodic rotation and WARP health-check loops (health probes run through WARP when its SOCKS port is open)
- Admin API on a separate port (`POST /rotate`, `GET /status`)
- Cross-compiled binaries for Linux x86_64 and Windows x86_64

## Quick start

### Linux / macOS

```bash
git clone https://github.com/autcir/opencode-ip-rotator-rs.git
cd opencode-ip-rotator-rs
cargo build --release
export WARP_CLI="$PWD/warp-docker-cli"
PORT=8000 ROTATOR_PORT=8001 ./target/release/opencode-ip-rotator
```

`warp-docker-cli` is the included `warp-cli` shim backed by the
`warp-lite:latest` Docker container (SOCKS5 on `127.0.0.1:40000`). Without
WARP, the proxy still works on your direct IP or via `proxies.txt`.

Point OpenCode at `http://127.0.0.1:8000/v1` and open
`http://127.0.0.1:8000/dashboard` for live metrics.

For a headless install (for example, a node running OpenCode workers only) build
without the dashboard:

```bash
cargo build --release --locked --no-default-features
```

That binary keeps `/health`, `/status`, `/metrics`, `/usage`, `/v1/*` and the
admin port, while `/dashboard` and `/dashboard/stats` answer `404 Not Found`.

### Docker

```bash
docker build -t opencode-ip-rotator .
docker run -p 127.0.0.1:8000:8000 -p 127.0.0.1:8001:8001 \
  -v "$PWD/data:/app/data" \
  -e WARP_AUTOCONNECT=false \
  -e WARP_PROXY_URL=socks5h://host.docker.internal:40000 \
  opencode-ip-rotator
```

### Windows

```powershell
.\opencode-ip-rotator.exe
```

Set `WARP_CLI` to Cloudflare's `warp-cli.exe` (usually under
`C:\Program Files\Cloudflare\Cloudflare WARP\`) so the proxy can rotate your
WARP registration. Without WARP, it runs on your direct IP or via
`proxies.txt`. Keep the MinGW runtime DLLs (`libstdc++-6.dll`,
`libgcc_s_seh-1.dll`, `libwinpthread-1.dll`) next to the executable.

## Configuration

All settings come from environment variables.

| Variable | Default | Meaning |
| --- | --- | --- |
| `BIND_ADDR` / `PORT` | `127.0.0.1` / `8000` | Public proxy listener |
| `ROTATOR_BIND` / `ROTATOR_PORT` | `127.0.0.1` / `8001` | Admin API listener |
| `OPENCODE_ZEN_TARGET_BASE` | `https://opencode.ai/inference/openai/v1` | OpenAI-compatible upstream base |
| `OPENCODE_ANTHROPIC_URL` | `https://opencode.ai/inference/anthropic/v1/messages` | Anthropic upstream endpoint |
| `OPENCODE_MODELS_URL` | `https://opencode.ai/inference/v1/models` | Model discovery endpoint |
| `DEFAULT_MODEL` | `big-pickle` | Fallback model name |
| `WARP_PROXY_URL` | `socks5h://127.0.0.1:40000` | WARP SOCKS5 egress |
| `WARP_CHECK_ENDPOINT` | `https://opencode.ai` | Endpoint used to verify egress health |
| `WARP_CLI` | unset | Path to `warp-cli` shim or client |
| `WARP_AUTOCONNECT` | `true` | Connect WARP at startup |
| `WARP_FORCE_IPV6` | `false` | Prefer an IPv6 target through WARP when DNS returns one |
| `WARP_FAILURE_COOLDOWN` | `60` | Seconds to skip WARP after a failed SOCKS connect/probe |
| `WARP_PROBE_TIMEOUT` | `5` | Seconds allowed for a WARP SOCKS egress or health probe |
| `UPSTREAM_CONNECT_TIMEOUT` | `8` | Seconds for a direct or SOCKS upstream connect attempt |
| `ROTATE_ON_429` | `true` | Rotate on quota responses |
| `ROTATE_ON_429_COOLDOWN` | `30` | Seconds between 429-triggered rotations |
| `AUTO_ROTATE_TOKENS` | `0` | Fixed token threshold (0 = learned budget) |
| `AUTO_ROTATE_PREEMPT_RATIO` | `0.85` | Fraction of learned budget that triggers rotation |
| `AUTO_ROTATE_MIN_TOKENS` | `2000` | Minimum observed tokens before learning |
| `ROTATE_MAX_ATTEMPTS` | `3` | WARP registration attempts per rotation |
| `ROTATOR_TOKEN` | empty | Optional token for `POST /rotate` (sent as `X-Rotator-Token`) |
| `METRICS_DB_PATH` | `data/metrics.db` | SQLite metrics path |
| `PROXY_LIST_FILE` | `data/proxies.txt` | Outbound proxy list |
| `CUSTOM_OUTBOUND_PROXY` | empty | Single custom outbound proxy |
| `REQUIRE_OUTBOUND_PROXY` | `false` | Fail if no outbound proxy |

When the WARP SOCKS port accepts TCP connections but the tunnel no longer
carries traffic, the first request detects the failed connect within
`UPSTREAM_CONNECT_TIMEOUT`, marks WARP unhealthy for `WARP_FAILURE_COOLDOWN`
seconds and retries through the direct host IP instead of returning HTTP 502.
WARP stays selected whenever its SOCKS path works; set `REQUIRE_OUTBOUND_PROXY=1`
to disable the direct fallback.

See `src/config.rs` for rotation cooldowns, timeouts and WARP options.

## API

```
POST /v1/chat/completions   OpenAI-compatible chat
POST /v1/messages           Anthropic-compatible messages
POST /v1/responses          OpenAI Responses API
GET  /v1/models             Discovered free models
GET  /health                Proxy health
GET  /status                Proxy status
GET  /metrics               Prometheus-style text metrics
GET  /usage                 Per-session usage snapshot
GET  /dashboard             Live dashboard (feature `dashboard`, on by default)
```

Dashboard routes (`/dashboard` and `/dashboard/stats`) are compiled only with the
`dashboard` feature. `--no-default-features` removes them and returns `404`.

Admin API (`127.0.0.1:8001`):

```
GET  /health
GET  /status                Current IP and rotation history
POST /rotate                Force a fresh WARP identity (X-Rotator-Token if set)
```

## Architecture

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for components and data flow.

- `config.rs` - environment configuration
- `routes.rs` - HTTP routes (axum)
- `upstream.rs` - request forwarding to OpenCode Zen
- `protocol.rs` / `stream.rs` - OpenAI/Anthropic protocol translation
- `rotator.rs` - WARP lifecycle, health checks, IP rotation
- `proxy_pool.rs` / `discovery.rs` - outbound proxies and model discovery
- `db.rs` / `metrics.rs` / `state.rs` - SQLite persistence and runtime metrics
- `dashboard.html` - built-in live dashboard (compiled only with the `dashboard` feature)

## Omarchy bar widget

This repository ships an Omarchy Shell bar widget at its root: it shows the verified WARP egress IP and rotation count in the bar (hover: IP and rotations), opens a popup panel with quota usage, recent IPs and one-click rotation, and exposes a shortcut to `/dashboard`. It targets Omarchy 4.5 and 4.6+ (Qt 6.12), including horizontal and vertical bars.

Install the plugin:

```sh
omarchy plugin add https://github.com/autcir/opencode-ip-rotator-rs --enable
```

Remove it:

```sh
omarchy plugin remove io.github.autcir.ip-rotator
```

After a source change, update the installed checkout with `omarchy plugin update`. The widget needs `curl` for the local status and rotate calls and `xdg-open` for the dashboard shortcut. It points at a running proxy on `127.0.0.1:8000` (admin API on `127.0.0.1:8001`), exactly the defaults of this project; the proxy is a separate process, see Quick start above.

## Limits and honest notes

- This is an independent tool, not affiliated with OpenCode or Cloudflare.
- Respect the terms of service of the services you use.
- Free-tier quotas change without notice; the proxy learns from real 429s but
  cannot guarantee uninterrupted access.
- The Linux release binary is built on `ubuntu-latest` and links against the
  system glibc; the Windows binary is cross-compiled with MinGW and ships with
  `libstdc++-6.dll`, `libgcc_s_seh-1.dll` and `libwinpthread-1.dll`.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports, feature ideas and pull
requests are welcome.

## Security

See [SECURITY.md](SECURITY.md). Report vulnerabilities through GitHub Private
Vulnerability Reporting.

## Code of conduct

See [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## Releasing

See [RELEASING.md](RELEASING.md).

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## License

MIT - see [LICENSE](LICENSE).
