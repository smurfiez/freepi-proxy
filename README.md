# freepi-proxy

A tiny, zero-config **OpenAI-compatible API endpoint** backed by [free-pi](https://freepi.ai)'s
free models (Particle-1, DeepSeek V4.1 Flash, GLM 5.3 Flash — whatever the backend currently
marks as free). Written in Rust, one small binary, no API keys to manage.

```
your apps (OpenAI SDK, opencode, curl, …)
        │  OpenAI wire format: /v1/chat/completions, /v1/models
        ▼
   freepi-proxy (this crate, ~400 lines)
        │  Bearer <sign-in token>, OpenAI-compatible backend
        ▼
   api.freepi.ai  ←  free-pi account (ad-funded free inference)
```

**Features**

- `/v1/chat/completions` — streaming (SSE, pass-through) and non-streaming
- `/v1/models` — live list of the backend's current free models
- **Tool calling works** — `tools`/`tool_choice` are forwarded as-is; the backend converts
  the models' native DSML tool-call markup into proper OpenAI `tool_calls`
- Real `usage` (token counts) in every response
- Request/reply logging to a file
- Optional bearer auth, LAN-ready, respects free-pi's per-account session limits
- No state: the client's full `messages[]` is forwarded every request, exactly like OpenAI

---

## Requirements

- **Rust 1.75+** (`rustup`) — to build; nothing else at runtime
- **A free-pi account**: install the CLI once and sign in — the proxy reads the token it stores
  (`~/.free-pi/agent/credentials.json`):

  ```bash
  npm install -g free-pi-cli@latest
  free-pi-cli          # sign in on freepi.ai (GitHub recommended)
  ```

> Usage is metered per free-pi account (daily free allowance + optional credits).
> Everything that hits the proxy spends *your* allowance.

## Quick start

```bash
git clone https://github.com/smurfiez/freepi-proxy
cd freepi-proxy
cargo build --release
OPENAI_COMPAT_KEY=<pick-a-secret> ./target/release/freepi-proxy
```

Then point any OpenAI client at it:

```bash
export OPENAI_BASE_URL=http://<host>:8789/v1
export OPENAI_API_KEY=<pick-a-secret>

curl $OPENAI_BASE_URL/chat/completions \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"glm-5.3-flash","messages":[{"role":"user","content":"hello"}]}'
```

Or with the OpenAI Python/JS SDKs, set `base_url` / `OPENAI_BASE_URL` the same way.

## Configuration (environment)

| var | default | meaning |
|---|---|---|
| `PORT` | `8789` | listen port |
| `HOST` | `0.0.0.0` | bind address; `127.0.0.1` for loopback only |
| `OPENAI_COMPAT_KEY` | *(unset = no auth)* | if set, clients must send `Authorization: Bearer <key>` |
| `MAX_CONCURRENT` | `3` | max in-flight backend calls (see session limits below) |
| `GLM_PROXY_LOG` | `freepi-proxy.log` | log file path (in the working directory) |

The token is re-read from disk **on every request**, so if your free-pi sign-in is refreshed
by the CLI, the proxy picks it up without a restart.

## Models

`GET /v1/models` lists **every** model in free-pi's live catalog (fetched from the public
`/client-version` endpoint at startup), with a `free` flag on each — free models cost no
credits, the rest spend premium credits. Pass one per request:

```json
{"model": "deepseek-v4.1-flash", ...}
```

Provider-prefixed ids are accepted too (`freepi-proxy/glm-5.3-flash`, `free-pi/particle`).
Unknown ids get a `400` listing the valid ones. The default is the first free model.

## Tool calling

Send standard OpenAI tools — the proxy forwards them untouched:

```json
{
  "model": "glm-5.3-flash",
  "messages": [{"role":"user","content":"Weather in Paris?"}],
  "tools": [{"type":"function","function":{"name":"get_weather","description":"…",
             "parameters":{"type":"object","properties":{"city":{"type":"string"}}}}}]
}
```

The reply comes back with `finish_reason: "tool_calls"` and structured
`tool_calls[].function.arguments` — send a `role:"tool"` message with the result and continue.
Note: tool calling is only as good as the small free models driving it; DeepSeek V4.1 Flash
and GLM 5.3 Flash handle it best.

## Image input

The free-pi backend rejects image input on free accounts (`image input is not available
for this account`). The proxy strips `image_url`/`image` parts from incoming messages and
replaces them with a `[image removed: …]` placeholder, so image-happy clients fail softly
instead of erroring (each strip is logged). To stop clients *offering* image input in the
first place, mark models as non-visual in their config — e.g. in opencode:

```json
"capabilities": { "tools": true, "attachment": false }
```

## Session limits (read this if you see 409/429)

free-pi enforces two limits per account:

1. **4 concurrent sessions** — the CLI, the web app, and API calls all count. This proxy caps
   itself at `MAX_CONCURRENT` (default 3) so you keep a slot for your own CLI. Backend
   `409 concurrent_session` errors pass through with that body; crashed slots free after ~30 min,
   or run `/close-other-session` inside the free-pi CLI.
2. **1 in-flight request per session** — requests are keyed by the `x-session-id` header.
   This proxy rotates a small pool of session ids so parallel client requests (opencode fires
   a title-generation call alongside the chat) don't collide.

Sending your own `X-Conversation-Id` header gives a thread a stable backend session
(useful for grouping usage).

## Logging

Every request and reply is logged to `freepi-proxy.log` (override with `GLM_PROXY_LOG`), e.g.:

```
[2026-12-07T08:03:39Z] POST /v1/chat/completions model=glm-5.3-flash stream=false msgs=1 tools=1
[2026-12-07T08:03:41Z] reply 200 OK model=glm-5.3-flash session=ff4f32e5-…: 17°C and cloudy
```

Streams log total bytes + the first 1 KiB; non-2xx upstream responses are logged in full.
The log also mirrors to stdout (systemd journal picks it up).

## Keep it running

**Linux (systemd user service)** — edit `OPENAI_COMPAT_KEY` in `freepi-proxy.service` first:

```bash
mkdir -p ~/.config/systemd/user && cp freepi-proxy.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now freepi-proxy
loginctl enable-linger $USER    # keep running after logout
```

**Windows** — PowerShell 5.1+:

```powershell
winget install Rustlang.Rustup OpenJS.NodeJS.LTS
npm i -g free-pi-cli@latest ; free-pi-cli
powershell -ExecutionPolicy Bypass -File .\freepi-proxy.ps1            # checks + build
powershell -ExecutionPolicy Bypass -File .\freepi-proxy.ps1 -Run       # + start
```

Token lives at `C:\Users\<you>\.free-pi\agent\credentials.json`. Allow the firewall prompt
for **private networks only**. For keep-alive use Task Scheduler or NSSM instead of systemd.

## Using with opencode

Add to `~/.config/opencode/opencode.json`:

```json
{
  "providers": {
    "freepi-proxy": {
      "name": "GLM Proxy (free-pi)",
      "package": "@opencode/ai/providers/openai-compatible",
      "options": { "baseURL": "http://<host>:8789/v1", "apiKey": "anything" },
      "models": {
        "particle": { "name": "Particle-1" },
        "deepseek-v4.1-flash": { "name": "DeepSeek V4.1 Flash" },
        "glm-5.3-flash": { "name": "GLM 5.3 Flash" }
      }
    }
  }
}
```

The `apiKey` value is ignored when the proxy runs without `OPENAI_COMPAT_KEY`, but it must be
non-empty — opencode refuses to start a provider without one.

## Troubleshooting

| symptom | cause / fix |
|---|---|
| `invalid or expired token` in your client, nothing in `freepi-proxy.log` | the client never reached the proxy — check `baseURL` ends in `/v1` and that a non-empty API key is configured client-side |
| `409` with `concurrent_session` | free-pi account is at its 4-session limit; `/close-other-session` in the CLI, or wait ~30 min |
| `429` with `concurrent` from the backend | two requests landed on the same session id; retry, or make sure you're on the latest build (session pool) |
| `401` mentioning the token on every request | the stored token expired — run `free-pi-cli` once to re-sign-in; no proxy restart needed |
| reply contains raw `<DSML …>` tags | you're on an old build that didn't forward `tools`; update |

## How it works

- One async Rust process; stateless HTTP → HTTP(S) translation, no subprocesses
- The model catalog comes from free-pi's public `/client-version` endpoint at startup
- Auth is the free-pi CLI's own sign-in token, sent as `Authorization: Bearer …` plus
  `x-client-version` / `x-session-id` headers, mirroring what the official CLI sends
- SSE streams are piped through byte-for-byte (the backend already speaks OpenAI chunk format)

## Disclaimer

This is an unofficial companion to [free-pi](https://freepi.ai) — it uses the token the CLI
stores on your machine and stays within the same limits the CLI itself is subject to. It is
meant for **personal use on your own network**: there is no multi-tenant auth, rate limiting,
or billing, and it is not affiliated with or endorsed by free-pi. Keep it off the public
internet.

## License

MIT — see [LICENSE](LICENSE).
