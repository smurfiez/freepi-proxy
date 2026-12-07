# glm-proxy-rs

OpenAI-compatible endpoint over free-pi's **free models** — pure Rust, no node
subprocess. It calls `https://api.freepi.ai/v1/chat/completions` directly with the
sign-in token from `~/.free-pi/agent/credentials.json`, which means:

- truly stateless, OpenAI semantics: the client's full `messages[]` is forwarded
  every request — no session diffing, no subprocess pool
- real `usage` (token counts) in every response, straight from the backend
- backend SSE streams pass through untouched (`reasoning_content` deltas included)
- backend errors pass through with their real status (e.g. the 4-session limit)

## Fresh install

```bash
# 1. Rust (rustup) and Node-free runtime
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# 2. free-pi CLI + one-time sign-in (creates the token the proxy reads)
npm install -g free-pi-cli@latest && free-pi-cli

# 3. build
cargo build --release          # -> target/release/glm-proxy (~6 MB)

# 4. run
OPENAI_COMPAT_KEY=<pick-a-secret> PORT=8088 ./target/release/glm-proxy
```

Client side:

```bash
export OPENAI_BASE_URL=http://<host>:8088/v1
export OPENAI_API_KEY=anything    # ignored when no OPENAI_COMPAT_KEY is set
```

## Windows

Same code, same flow:

```powershell
winget install Rustlang.Rustup OpenJS.NodeJS.LTS
npm i -g free-pi-cli@latest ; free-pi-cli      # sign in once
cd glm-proxy-rs
powershell -ExecutionPolicy Bypass -File .\glm-proxy.ps1          # checks + build
powershell -ExecutionPolicy Bypass -File .\glm-proxy.ps1 -Run     # checks + build + start
```

The token is read from `C:\Users\<you>\.free-pi\agent\credentials.json` (the
proxy handles `HOME` vs `USERPROFILE` automatically).

Windows-only notes:

- keep-alive: Task Scheduler (run at startup) or NSSM instead of systemd
- the first LAN bind triggers a Defender firewall prompt — allow the port for
  **private** networks only

## Env

| var | default | meaning |
|---|---|---|
| `PORT` | 8088 | listen port |
| `HOST` | 0.0.0.0 | bind address; set 127.0.0.1 for loopback only |
| `OPENAI_COMPAT_KEY` | unset (**no auth**) | if set, clients must send `Authorization: Bearer <key>` |
| `MAX_CONCURRENT` | 3 | max in-flight backend calls |

## The 4-session limit

free-pi allows **4 concurrent sessions per account** (CLI + API calls). This proxy
caps itself at `MAX_CONCURRENT` (default 3) so you keep a slot for your own CLI
session. Exceeding it returns a local 429. The backend's own
`concurrent_session` error (e.g. after a crashed session, freed after ~30 min)
passes through untouched.

## Model selection

`GET /v1/models` lists the models the backend currently marks free (fetched at
startup from the public `/client-version` endpoint). Pass `"model": "<id>"` per
request (default: first free model); unknown ids get a 400 listing valid options.

## Conversations

Stateless by default. Sending an `X-Conversation-Id` header gives the backend a
stable `x-session-id` for that thread, which keeps the session-slot accounting
predictable when several clients use the proxy at once.
