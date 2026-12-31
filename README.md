# Local Agent Launchers (`llm-harnesses`)

Standalone Rust launchers, installers and configuration adapters for ten coding clients. Run them in a terminal or connect an ACP host to a supported client. The launchers need no source checkout, desktop application or companion service.

Choose an inference endpoint on **Linux, macOS, and Windows**. Choose a harness that matches the [APIs your endpoint serves](#endpoint-compatibility).

For browser automation, see the optional [Playwright CLI skill and MCP server](tools/playwright/README.md). Run `llm-harnesses install playwright` for a private runtime and headless browser on Linux x64 (glibc), Apple silicon or Windows x64.

The umbrella commands `install all` and `update all` include Playwright on supported systems. Append `--skip-playwright` to omit it. Single-harness installs stay independent. Use `llm-harnesses update playwright` to apply the browser versions pinned by your current launcher. Starting with 0.5.0, `self-update` also refreshes an existing managed Playwright installation from the incoming release. When upgrading from an older launcher, run `llm-harnesses install playwright` once after updating the wrappers.

## Supported Harnesses

Each crate in [`harnesses/`](harnesses/) builds into its own **standalone native binary** — install only the harness(es) you want, or all of them:

| Harness Crate | Binary(s) | Upstream Source (`<harness> update`) | Upstream Runtime |
|---|---|---|---|
| [`harnesses/openclaude`](harnesses/openclaude) | `openclaude` | Official Anthropic Claude Code binary | None *(Node >=22 only for `--acp`)* |
| [`harnesses/opencodex`](harnesses/opencodex) | `opencodex` | Official OpenAI Codex GitHub release | None *(Node >=22 only for `--acp`)* |
| [`harnesses/openmuse`](harnesses/openmuse) | `openmuse` | Official Meta Muse Code stable binary | None |
| [`harnesses/opencode`](harnesses/opencode) | `opencode`, `opencode2` | Official `@opencode/cli` **v2** native binary | **None** *(direct tarball download)* |
| [`harnesses/omp`](harnesses/omp) | `omp` | Official `can1357/oh-my-pi` GitHub binary | None |
| [`harnesses/qwencode`](harnesses/qwencode) | `qwencode`, `qwen` | Official `@qwen-code/qwen-code` (npm) | Node.js + npm |
| [`harnesses/pi`](harnesses/pi) | `pi` | Official `@earendil-works/pi-coding-agent` (npm) | Node.js + npm |
| [`harnesses/dsh`](harnesses/dsh) | `dsh`, `dsh-web` | Official `@deepseek-ai/dsh` (npm) | Node.js + npm |
| [`harnesses/vibe`](harnesses/vibe) | `vibe`, `vibe-acp` | Official `mistral-vibe` (PyPI) | `uv` |
| [`harnesses/hermes`](harnesses/hermes) | `hermes` | Official `NousResearch/hermes-agent` (GitHub) | `uv` + `git` |
| [`cli`](cli) | `llm-harnesses` | Optional umbrella CLI for all 10 harnesses | None |

All 10 harnesses run **unmodified upstream releases** (no forks to maintain). Every `<harness> update` verifies checksums/integrity, validates against a built-in loopback HTTP fixture, and atomically activates the new release while retaining the previous version for instant `<harness> rollback`.

## Updating the wrappers

```sh
llm-harnesses self-update --check
llm-harnesses self-update
llm-harnesses self-update --version 0.5.1
llm-harnesses self-rollback
```

Each standalone wrapper also accepts these commands. `self-update` checks GitHub's latest stable release and updates recognized wrapper binaries beside the running executable, including installed aliases and a matching OpenCode mirror. It skips symlinks and unrelated programs. Downloads resume in `.llm-harnesses-updates` beside the executable. The updater checks GitHub's asset size and SHA-256, archive membership and wrapper versions before replacement. Keep this directory for rollback. Close running wrappers on Windows before updating. Use `llm-harnesses update all` to upgrade the underlying agents separately.

An interactive CLI prints a short notice on stderr once per newer stable release, after a command or just before handing off an interactive session. The check runs at most once per day per cache, fails silently offline and skips redirected streams, CI, machine output and ACP. Set `LLM_HARNESSES_NO_UPDATE_CHECK=1` to disable it. Explicit checks always contact GitHub.

**Installing from an archive or changing release sources** — Download the matching `llm-harnesses-<target>` archive and `SHA256SUMS` from [GitHub Releases](https://github.com/evanq123/local-agent-launchers/releases/latest). Compare its SHA-256 with the entry in the checksum file. Extract to a temporary directory, back up your existing umbrella binary, then place the new one alongside your wrappers and run `llm-harnesses self-update`. For a single standalone installation, bootstrap the matching standalone binary instead. Supported builds cover Linux (glibc) and macOS on x86-64 and ARM64, and Windows on x86-64.

## Installing a Single Harness

Install just the harness you want via Cargo (or download a single prebuilt binary from GitHub Releases):

```bash
# Install ONLY openclaude:
cargo install --git https://github.com/evanq123/local-agent-launchers openclaude-harness

# Install ONLY opencodex:
cargo install --git https://github.com/evanq123/local-agent-launchers opencodex-harness

# Install ONLY opencode (v2):
cargo install --git https://github.com/evanq123/local-agent-launchers opencode-harness

# Or build & install everything from a local checkout:
make install-bins CLIENT=openclaude   # or CLIENT=all
```

Then install/update the upstream coding tool itself:

```bash
openclaude install    # downloads, SHA-256 checks, fixture-validates, activates
openclaude update     # updates to latest upstream release safely
openclaude rollback   # restores previous working release immediately
```

## Endpoint compatibility

Set `base_url` to the OpenAI-compatible API prefix, usually ending in `/v1`. The harnesses use `GET /v1/models` for discovery unless a matching catalog is available. Generation requires a compatible service implementing the corresponding route below.

| Harness | API for generation |
|---|---|
| OpenClaude | Anthropic Messages (`/v1/messages`) |
| OpenCodex | OpenAI Responses (`/v1/responses`) |
| OpenMuse | Streaming Responses or Chat Completions with streaming tool calls |
| OpenCode, Qwen Code, Pi, OMP, DSH, Hermes, Vibe | OpenAI Chat Completions (`/v1/chat/completions`) |

For a shared endpoint, OpenClaude derives its root by removing the final `/v1`. For a separate Messages prefix, set `anthropic_base_url` on the endpoint to the trusted root before `/v1/messages`. Both URLs use the same endpoint credential.

A Chat Completions-only server needs gateway-side translation for OpenClaude and current OpenCodex. The wrappers pass through legacy `wire_api = "chat"` for older clients. [Current Codex](https://developers.openai.com/codex/config-reference/) accepts only `responses`. No specific gateway distribution or local translation service is required.

```bash
# Examples for servers exposing the relevant APIs
openclaude --base-url http://127.0.0.1:11434/v1
opencodex  --base-url http://127.0.0.1:8080/v1
opencode   --base-url http://127.0.0.1:8000/v1 --model my-local-model

# Named endpoint profile or environment variables:
LLM_GATEWAY_URL=http://127.0.0.1:4000/v1 openclaude
openclaude --endpoint ollama --pick-model
```

Create a starter config with:

```bash
openclaude config init   # or: llm-harnesses config init
```

See [`examples/config.example.toml`](examples/config.example.toml) for named endpoints, keyless/env/file auth, model capability overrides (glob patterns), and opt-in cloud providers.

### Checking an endpoint

```sh
llm-harnesses doctor
llm-harnesses doctor --endpoint team --json
llm-harnesses catalog --endpoint team --refresh
```

`doctor` checks the selected profile and credential source, queries the live model list and reports missing runtime files, broken installations and invalid profile references. It omits addresses, credentials, paths, model IDs and server messages. It does not run clients, check runtime versions, change profiles or send inference requests. A successful listing can also come from a public endpoint. Unauthenticated `OPTIONS` requests check whether the generation routes advertise POST. An unknown result is inconclusive.

Exit code 0 means no check failed. Missing optional clients and an unsupported model list are reported separately. Exit code 1 indicates a failed check, and 2 indicates invalid arguments or configuration.

### Choosing a model without discovery

On servers returning 404, 405 or 501 for `GET /v1/models`, check the API prefix first. Supply a matching catalog or give the launcher an exact model ID and opt in for this launch.

```sh
opencodex --endpoint team --model example --allow-unknown-model
```

The launcher uses configured model defaults for an unlisted ID. It does not publish that entry to the shared cache, infer Fast support or bypass explicit exclusions, known unavailability or provider restrictions. An authentication failure, server error, malformed response or failed connection during discovery stops the launch. Clients may save the selected ID in their own settings.

### Requesting fast mode

For `openclaude` and `opencodex`, put `"fast_mode": true` on each [catalog model](#optional-catalogjson-format) that supports a faster service tier. Both launchers include that field on the corresponding `--orca-models-json` row. Other rows and other launchers omit it. A model name, a reasoning profile or a gateway URL never enables the flag.

```sh
openclaude --model example --fast
opencodex --model example --fast --effort high
openclaude --acp --model example --fast --effort high
opencodex --acp --model example --fast
```

Use `--acp` first for ACP. The wrapper validates the exact launch model before starting the client. Fast requests for unknown, ambiguous, unavailable and unsupported models fail even with `--allow-unknown-model`. Speed and reasoning are independent. `--effort fast` is an error. To disable reasoning where supported, use `--effort none` or `--effort off`.

| Launcher | Terminal request | ACP request |
|---|---|---|
| OpenClaude | `--fast-mode on` | The pinned v1 adapter passes the same flag through SDK `extraArgs` |
| OpenCodex | `-c 'service_tier="fast"'` | `CODEX_CONFIG` sets `service_tier` to `"fast"` |

The request applies to this launch only. The wrappers leave saved speed preferences alone. OpenCodex also records the model's supported tiers in its generated model list. Upstream clients and endpoints can decline or ignore the request, and usage charges can differ. The wrapper does not retry with another model or lower effort. Later in-session model changes follow the native client's rules.

### Custom endpoint headers

Set literal, **nonsecret** HTTP headers on a named endpoint. All ten wrappers send them during model discovery and apply them to generation. The separate Messages URL, when configured, receives the same headers and credential. Only configure trusted destinations.

```toml
[endpoints.team]
base_url = "https://gateway.example.com/v1"
anthropic_base_url = "https://gateway.example.com/anthropic"
auth = { mode = "file", path = "team-key" }

[endpoints.team.headers]
X-Workload = "interactive"
X-Project = "example"
```

Select the profile with `--endpoint team`. Relative paths for keys and catalogs resolve from the launcher configuration directory. A different base URL supplied at launch clears profile headers, explicit profile authentication and the separate Messages URL. Discovery caches are separated by header values.

Clients can save these headers in generated settings. Keep keys in the separate `auth` file (mode `0600` in a `0700` directory). Use letters, digits and hyphens for names and single-line printable ASCII values. The wrappers reject case-insensitive duplicates, reserved authentication and transport headers, surrounding whitespace, dollar signs and leading `!` to prevent native clients from interpreting values as variables or commands.

### Private certificate authorities

In isolated mode put these public certificate files beside `$LLM_HARNESS_HOME/config/config.toml`. Native installs use the platform config directory. Keep signing keys separate. Use an absolute home so GUI and terminal launches resolve the same files.

| File | Trust behavior | Consumers |
| --- | --- | --- |
| `local-ca.pem` | Adds private CA certificates to Node’s built-in roots | Node ACP, npm and Node agents via `NODE_EXTRA_CA_CERTS` |
| `ca-bundle.pem` | Complete PEM bundle including trusted public **and** private roots | Rust API discovery and downloads, Python and uv via `SSL_CERT_FILE`, Requests via `REQUESTS_CA_BUNDLE`, Hermes Git clone via `GIT_SSL_CAINFO`, OpenCodex via `CODEX_CA_CERTIFICATE` |

By default Rust uses native roots on macOS and Windows and bundled public roots on Linux. With a full bundle configured it verifies against that bundle. Each explicit variable takes precedence over its corresponding file. Invalid bundles produce an error during HTTPS setup. Discovery can still return cached models if a refresh fails.

With both files populated you can remove the three launcher exports `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, and `REQUESTS_CA_BUNDLE` for these wrappers. First check an uncached gateway request, public downloads and a turn from each client. Keep the bundle current when public or private roots change. See the [disposable smoke checks](docs/portable-home.md#smoke-checks).

## Home Directories (Native Defaults + Isolated OpenClaude, OpenCodex and OpenMuse)

Each harness uses its standard home directory so your existing configs, extensions, and sessions work seamlessly — **except `openclaude`, `opencodex` and `openmuse`**, which use dedicated directories so they never conflict with stock client installations:

| Harness | Default Home / Config Path | Notes |
|---|---|---|
| `openclaude` | `~/.openclaude` | Dedicated `CLAUDE_CONFIG_DIR` (never touches `~/.claude`) |
| `opencodex` | `~/.opencodex` | Dedicated `CODEX_HOME` (never touches `~/.codex`) |
| `openmuse` | `~/.openmuse` | Private sessions and cache, isolated launch configuration |
| `opencode` / `opencode2` | `~/.config/opencode` | Native OpenCode 2 config (`$XDG_CONFIG_HOME/opencode`) |
| `pi` | `~/.pi/agent` | Native Pi dir (respects `$PI_CODING_AGENT_DIR`) |
| `omp` | `~/.omp/agent` | Native Oh My Pi dir (separate from `~/.pi/agent`) |
| `qwencode` / `qwen` | `~/.qwen` | Native Qwen Code dir (`QWEN_HOME`) |
| `dsh` / `dsh-web` | `~/.dsh` | Native DeepSeek Harness dir (`DSH_HOME`) |
| `hermes` | `~/.hermes` | Native Hermes dir (`HERMES_HOME`) |
| `vibe` / `vibe-acp` | `~/.vibe` | Native Mistral Vibe dir (`VIBE_HOME`) |

Versioned upstream binaries live under the platform data dir (`~/.local/share/llm-harnesses/installations/<harness>` on Linux, `~/Library/Application Support/llm-harnesses/installations/<harness>` on macOS, `%LOCALAPPDATA%\llm-harnesses\installations\<harness>` on Windows). Set `LLM_HARNESS_HOME=/path` at any time if you want fully portable, self-contained homes for all harnesses.

For a portable macOS install, keep `LLM_HARNESS_HOME` at `$HOME/Library/Application Support/llm-harnesses/isolated` across releases. See [manual migration, rollback and disposable verification](docs/portable-home.md).

### Node for Finder and terminal launches

A GUI launcher can omit versioned NVM directories from PATH. Each Node-backed invocation checks the installed package's `engines.node` range (Node 22+ for the OpenClaude and OpenCodex adapters). Installations check registry metadata before npm runs. The wrapper tries compatible absolute PATH entries in order, then on macOS the standard Apple silicon and Intel Homebrew bin directories, then installed versions under `~/.nvm/versions/node` newest first. Setting `NVM_DIR` selects another NVM root and checks it before Homebrew. No shell startup files run. The chosen bin directory leads the child PATH, including for cached ACP launchers.

For an explicit choice set `LLM_HARNESS_NODE` to a stable path ending in `node` (`node.exe` on Windows) and optionally `LLM_HARNESS_NPM` to npm. An invalid override stops that operation. npm is needed for installation, with the matching sibling preferred by default. Native commands, `list` and model discovery work without Node. If startup reports an incompatible engine range, install a Node version satisfying that range or clear a stale override.

## Opt-In Cloud Providers (Local-Only by Default)

The default `[cloud] mode = "none"` filters vendor credentials and configures the selected endpoint. This is a launch policy. The endpoint may itself be remote, and native tools, plugins and saved logins can have network access. The wrappers request telemetry opt-outs even when cloud providers are enabled.

### Keeping native settings

The launchers check saved providers and roles before changing managed settings. If a profile conflicts with the policy and the client cannot filter it at runtime, the launcher stops and keeps the file. Allow only the providers you intend to use, or set `LLM_HARNESS_HOME` to a separate absolute path and run `llm-harnesses install <harness>` there. Keep that environment variable set for subsequent launches. This separate home starts without your original sessions or credentials.

- Qwen keeps folder trust and enforced authentication. Incompatible authentication settings stop the launch.
- Pi, OMP, Hermes and Vibe preserve compatible native providers and reject conflicting saved routes. Review saved fallback roles as well as the default model. Vibe respects unmarked model restrictions, including lists from older launchers.
- OpenCode filters providers at runtime and checks the selected endpoint before attaching credentials. DSH keeps settings outside its managed blocks.
- Existing configuration files can be reformatted, and YAML comments may be lost on write. These checks cannot restore settings removed before this update.

Opt in globally, per harness, or per session:

```toml
# Global default stays local-only:
[cloud]
mode = "none"

# Opt in specific providers for OpenCode 2 and Hermes:
[harnesses.opencode.cloud]
mode = "allowlist"
providers = ["anthropic", "openrouter"]

[harnesses.hermes.cloud]
mode = "allowlist"
providers = ["openai", "gemini"]

# Or allow all native cloud providers for Pi:
[harnesses.pi.cloud]
mode = "all"
```

Or per invocation:

```bash
opencode --allow-cloud anthropic,openrouter
pi --allow-cloud all
```

## Per-Harness Details & Differences from Upstream

All 10 harnesses launch **unmodified upstream releases** (zero source forks, zero binary patches). Each wrapper adds endpoint wiring, telemetry opt-outs, safe checksum/fixture-gated updates, and a few harness-specific integrations where upstream tools need help with local models:

- **`openclaude` (Claude Code)**
  - Uses dedicated `~/.openclaude` (`CLAUDE_CONFIG_DIR`) so it never touches official `~/.claude`.
  - Routes Anthropic `/v1/messages` to your configured endpoint (`ANTHROPIC_BASE_URL` = `anthropic_base_url` or `base_url` without `/v1`).
  - **Embedded router plugin (`--plugin-dir`):** Materializes and loads a lightweight native Claude Code plugin (`router/hooks/register.js`) that adds:
    - `/router` slash command (`/router`, `/router refresh`, `/router <MODEL> [EFFORT]`, `/router effort <EFFORT>`) calling `openclaude catalog --refresh` directly.
    - Subagent alias remapping (`haiku` / `sonnet` / `opus` → your active local model) so subagent calls don't fail on non-Anthropic gateways.
    - A live status line showing active model, reasoning effort, context window usage (`%`), generation tok/s, prefill tok/s, and total input/output tokens.
  - Populates Claude Code's native `modelPicker` (`settings.json`) with discovered models and configurable `behavesAs` profiles (via `[[model_overrides]] claude_profile = "..."`).
  - Configurable endpoint compatibility flags (`[endpoints.<name>.compat]`): `prompt_caching`, `tool_search`, `auto_mode_server`, and `disable_client_timeouts`.
  - Optional `--acp` mode installs `@agentclientprotocol/claude-agent-acp` (`openclaude acp-install`) with small JS patches to disable extra title-generation calls, report true local context windows and effort tiers, and preserve streamed-block tracking across split consolidated `assistant` frames (preventing duplicate assistant text in ACP chat UIs such as Orca when messages include tool calls).

- **`opencodex` (OpenAI Codex CLI)**
  - Uses dedicated `~/.opencodex` (`CODEX_HOME`) so it never touches official `~/.codex`.
  - Downloads official prebuilt GitHub release tarballs/zips across Linux, macOS, and Windows (no Rust compilation required).
  - Edits `config.toml` in place (preserving comments and user tables) to configure `[model_providers.llm]` with Responses by default, generates `models.json`, and disables analytics, feedback, OTel, and plugin marketplace sync.
  - **Embedded native Rust stdio MCP router (`opencodex mcp-router`):** Automatically registered under `[mcp_servers.opencodex_model_router]` exposing `list_models`, `refresh_models`, and `select_model` directly over stdio (no Python or external plugin marketplace).
  - Optional `--acp` mode installs `@agentclientprotocol/codex-acp` (`opencodex acp-install`) with a 1-line patch disabling extra title-generation calls.

- **`opencode` / `opencode2` (OpenCode 2 — `@opencode/cli` v2.x)**
  - Targets **OpenCode 2** exclusively (no legacy v1 support) and downloads the platform's native prebuilt tarball straight from the npm registry with SRI SHA-512 verification — **no Node.js or `npm` required**.
  - **Embedded v2 provider plugin (`router-v2/index.mjs`):** Uses OpenCode 2's native `context.provider.transform` API to register your local endpoint (`llm`) and filter out built-in cloud providers unless opted in via `CloudPolicy`.
  - Preserves your existing `~/.config/opencode/opencode.json` while disabling share/auto-update telemetry and enabling auto-compaction.

- **`pi` (`@earendil-works/pi-coding-agent`)**
  - Uses native `~/.pi/agent` (`PI_CODING_AGENT_DIR`), configures the `llm-local` OpenAI-compatible provider in `models.json`, and sets `PI_OFFLINE=1` when local-only.
  - **Bundled Pi permission-system starter config (enabled by default, opt-out via config):** Auto-syncs `pi-permission-system/config.json` into `~/.pi/agent/extensions/` without overwriting user edits. Set `[harnesses.pi] sync_extensions = false` to disable auto-sync, or run `pi sync-extensions` manually. The wrapper no longer installs `approve-for-me`. Existing copies can still load until you disable or remove them from your Pi extensions directory.

- **`omp` (`can1357/oh-my-pi`)**
  - Cross-platform native release binary (`linux`, `darwin`, `windows`; `x64`/`arm64`) with SHA-256 and executable-header verification.
  - Pure native `models.yml` + `config.yml` in `~/.omp/agent` (separate from `~/.pi/agent`); passes `--offline` when local-only and unlocks cloud roles when `CloudPolicy` opts in.

- **`qwencode` / `qwen` (`@qwen-code/qwen-code`)**
  - Pure native `~/.qwen/settings.json` provider/capability generation with configurable zero-timeout support (`disable_client_timeouts`) for slow/cold-starting local models and standard OpenAI effort mapping.

- **`dsh` / `dsh-web` (`@deepseek-ai/dsh`)**
  - Uses DSH's native `cordis.patch.yml` configuration layer inside `~/.dsh` via delimited managed blocks (preserving any external hooks). Disables DeepSeek telemetry, session-log uploads, and registry probes; gates DeepSeek cloud routes on `CloudPolicy`.
  - For DSH basic compaction, the launcher adjusts headroom per destination when the installed plugin supports it. The 0.3.0 policy leaves at least half of the post-completion budget for history. The 0.4.0 policy only adjusts small windows that can still fit the native summary minimum. A custom `compaction-basic` entry in the home patch takes precedence. The launcher leaves request output limits and history intact. If a switch fails, check the execution host's DSH version and model limits, then reselect the previous model.
  - Bare `dsh` retains DSH's native CLI behavior; `dsh-web` launches the local Web UI (`dsh web`).

- **`hermes` (`NousResearch/hermes-agent`)**
  - Installs via `uv sync --frozen` (respecting upstream's lockfile Python version automatically) and writes pure native `~/.hermes/config.yaml` (`custom:llm` local provider + opt-in cloud providers via `CloudPolicy`).

- **`vibe` / `vibe-acp` (`mistral-vibe`)**
  - Installs cross-platform via `uv tool install` with zero source patches, shipping both `vibe` and `vibe-acp`.
  - Edits `~/.vibe/config.toml` in place so user settings (`enable_mcp`, approval modes, custom keys) are preserved, while wiring local models, setting `utility_models = active` in local-only mode (so titles/suggestions use your local model instead of Mistral cloud), and enforcing `VIBE_DISABLE_EXTERNAL_MONITORING=1`.

## Endpoint configuration

### Model discovery

Use `llm-harnesses catalog` to browse available models. A matching published file or a saved snapshot works offline. The `source` field identifies `file`, `cache` or `live`. Saved lists report `gateway_status` as `published` or `cached` instead of claiming live availability. A failed `catalog --refresh` exits nonzero and preserves the previous snapshot.

The default discovery request is `GET /v1/models`. Set `metadata` inside an endpoint table to enable extra requests only on a trusted server. They send the same headers and credentials as the model list. Overriding the URL with a different address disables these probes.

On refresh, a positive integer `max_input_tokens` on a model row supplies the context size when explicit context fields and supplemental limits are absent. The output limit is separate. Model overrides still win. Use `llm-harnesses catalog --refresh` to replace a stale snapshot.

| Value | Additional requests |
|---|---|
| `"none"` (default) | None |
| `"litellm"` | `/v1/model/info`, falling back to `/model/info` |
| `"llamacpp"` | `/props` |
| `"all"` | Both groups |

If the service publishes visibility rules or limits only through LiteLLM metadata, use `metadata = "litellm"` or supply a matching published catalog. Set `compat.exclude_models` to block IDs with case-insensitive `*` and `?` patterns. Model defaults and glob overrides are shown in [the example configuration](examples/config.example.toml).

### Authentication

Starting in 0.6.0, the launcher ignores `LLM_HARNESSES_ROOT` and old checkout configuration and key files. Use the standard `config.toml` or a portable [launcher home](docs/portable-home.md). Put key files in private storage and use absolute paths or paths relative to that configuration directory. Existing explicit file profiles with absolute paths require no changes.

- Select authentication with `auth.mode`.
  - `auto` (default) checks `LLM_GATEWAY_API_KEY`, `LLM_API_KEY`, `LLM_GATEWAY_KEY_FILE`, then the configured gateway key file. Automatic credentials apply only to the default profile at its configured URL. Other profiles using `auto` are keyless. Bind each additional profile with its own `env` or `file` setting.
  - `none` (keyless), `env` (`var = "..."`), or `file` (`path = "..."`, owner-only `0600` on Unix).
- **Environment overrides:**
  - `LLM_ENDPOINT` — select a named `[endpoints.<name>]` profile from `config.toml`
  - `LLM_GATEWAY_URL` / `LLM_BASE_URL` — override the active endpoint base URL
  - Changing a URL with `--base-url` or the environment drops stored authentication, custom headers and a separate Messages endpoint. For a trusted override, use `--api-key-env DESTINATION_KEY` with a variable containing that destination's key. Never put a secret on the command line.
  - `LLM_GATEWAY_KEY_FILE` participates in automatic lookup only. It cannot override `none` or replace a named profile credential. Nested router refreshes reuse the selected key only within the original launcher, profile and endpoint URLs.
  - `LLM_CATALOG_FILE` / `ORCA_MODEL_CATALOG_FILE` — optional pre-published `catalog.json` fast-path cache (see schema below)

### Optional `catalog.json` Format

A published catalog is optional. The launchers can discover models directly over HTTP or accept an explicit launch model on services without discovery.

However, standard OpenAI `/v1/models` payloads rarely include context windows, output caps, multimodal capabilities, or model-specific reasoning options. If you run a gateway or script that aggregates multiple inference backends (or want instant offline model discovery without hitting `/v1/models` on every picker open), you can publish a `catalog.json` file and point `catalog_file` (in `config.toml`) or `LLM_CATALOG_FILE` / `ORCA_MODEL_CATALOG_FILE` at it.

Starting with 0.5.1, an optional boolean `catalog_visible` on a model row, its `model_info` metadata or a published catalog entry controls listing. A fresh `false` hides the ID from the public catalog, wrapper pickers and automatic choices. An exact saved ID or `--model` can still select an available generation model. A launcher may register that active route in the upstream client's own provider settings. Visibility is independent of access control.

New IDs default to visible. Conflicting live flags favor `false`. Missing or malformed flags retain the last known preference for that endpoint until a fresh boolean changes it. A successful discovery replaces the inventory, dropping removed IDs. The shared cache contains listed rows only. A private lookup scoped to the endpoint URL and headers preserves hidden metadata for exact matches. Neither stale nor unavailable models can be selected using `--allow-unknown-model`.

Set `gateway_url` on published catalogs to bind them to one endpoint. Mismatched URLs are ignored. Files without a URL inherit the selected endpoint.

Example `catalog.json`:

```json
{
  "updated_at": 1766640000.0,
  "gateway_url": "http://127.0.0.1:4000/v1",
  "gateway_status": "ready",
  "models": [
    {
      "id": "qwen3-coder-32b",
      "name": "Qwen3 Coder 32B",
      "available": true,
      "catalog_visible": true,
      "kind": "generation",
      "context_window": 262144,
      "max_output_tokens": 32768,
      "input_modalities": ["text", "image"],
      "reasoning": {
        "default": "high",
        "options": {
          "none": {
            "description": "Disable thinking",
            "chat_template_kwargs": { "enable_thinking": false }
          },
          "low": {
            "description": "Brief thinking",
            "chat_template_kwargs": { "enable_thinking": true, "reasoning_effort": "low" }
          },
          "high": {
            "description": "Full thinking",
            "chat_template_kwargs": { "enable_thinking": true, "reasoning_effort": "high" }
          }
        }
      },
      "sampling_defaults": {
        "temperature": 0.6,
        "top_p": 0.95
      },
      "auto_compact_threshold": 220000,
      "claude_profile": "claude-opus-4-7"
    },
    {
      "id": "nomic-embed-text",
      "name": "Nomic Embed",
      "available": true,
      "kind": "embedding",
      "context_window": 8192
    }
  ]
}
```

Field reference:
- `id` *(required)*: exact model ID sent in API requests.
- `name`, `available` *(default `true`)*, `kind` (`"generation"` | `"embedding"` | `"rerank"`, default `"generation"` — coding harnesses automatically filter to available `"generation"` models).
- `context_window` *(default `131072`)*, `max_output_tokens` *(default `16384`)*, `input_modalities` *(default `["text"]`)*.
- `reasoning` *(optional)*: `{ "default": "<tier>", "options": { "<tier>": { "description": "...", "chat_template_kwargs": { ... } } } }`. Omit for non-reasoning models or standard OpenAI `reasoning_effort` passthrough.
- `fast_mode` *(optional)* accepts only the boolean `true` as an opt-in. For example, `{"id":"example","fast_mode":true}` enables [fast mode](#requesting-fast-mode) for that ID. A direct `/models` row can advertise the same field. If a matching published entry exists, it must opt in and its catalog must be ready. An explicit live `false` or malformed value blocks the request on refresh. Discovery and ACP can use the existing catalog offline, so keep the published file up to date.
- `sampling_defaults`, `auto_compact_threshold`, `claude_profile` *(all optional)*: per-model hints (can also be supplied locally via `[[model_overrides]]` in `config.toml`).

### Exact reasoning effort

OpenClaude, Qwen Code and OpenMuse support integer effort on terminal launches when the model advertises it. For example, use `openclaude --model example --effort 37` or `qwencode --model example --effort 63`. Zero disables thinking. The number measures effort independently of token counts. Unsupported requests fail instead of rounding to a preset.

An endpoint can include the following object as `reasoning` on a model in its standard model list. The same shape works in optional catalog metadata.

```json
{
  "default": "high",
  "options": { "none": {}, "low": {}, "high": {} },
  "range": {
    "min": 1, "max": 100, "step": 1, "default": 75, "disabled": 0,
    "presets": { "none": 0, "low": 50, "high": 75 }
  }
}
```

The range opts the route into exact integers for its supported APIs. OpenClaude sends `output_config.effort` on Messages and Qwen Code sends `reasoning_effort` on Chat Completions. OpenMuse sets `reasoning.effort` on Responses or `reasoning_effort` on Chat Completions for the selected model. The endpoint must honor those fields, including zero. Setting `reasoning_transport` to `none` or `chat-template-kwargs` disables numeric controls.

The positive grid starts at `min`, ends at `max` and advances by `step`. Each named option has one preset. The two defaults must agree. Omission uses the advertised default. Refresh the catalog after changing a route.

Only launchers with an exact terminal transport set `numeric_terminal_effort: true` in `--orca-models-json`. ACP and live model changes keep their named controls. Start a fresh terminal to change the exact value or route. OpenClaude sets the request override for the life of that process. Other clients and endpoints without this metadata keep their existing behavior.

## OpenMuse

Install the standalone `openmuse` executable on PATH, then install its private Muse Code runtime. The umbrella command `llm-harnesses install openmuse` also installs the runtime. If an older wrapper bundle lacks the standalone command, add the OpenMuse executable from the same release. Self-update replaces existing managed commands only.

```sh
openmuse install
openmuse --orca-models-json
openmuse --endpoint team --model example --effort high
openmuse --base-url http://127.0.0.1:8000/v1 --wire-api chat --pick-model
openmuse update
```

Choose **OpenMuse** in Orca for the native `openmuse serve` MSP transport. Editors using ACP can run `openmuse --acp`. These modes use the same native binary and require no separate adapter installation. Stock Muse remains a separate provider. To use a specific binary set `OPENMUSE_BIN` to its absolute path. `OPENMUSE_HOME` selects the persistent home outside portable mode.

Each launch takes the visible, available generation IDs from the selected endpoint catalog, with no license checks. This permits any model exposed there. Restrict the endpoint itself if you need open weights exclusively. Start a new process to pick up catalog changes. Unknown IDs, including unlisted subagent selections, fail instead of falling back to Meta. Use an endpoint profile for authentication. The wrapper keeps the endpoint key in the bridge and gives Muse a process-specific loopback credential. It disables telemetry, feedback and built-in web tools. Tools and MCP servers can still make their own network requests.

The bridge handles Muse catalog discovery and streams to the selected Responses endpoint by default. For Chat Completions use `wire_api = "chat"`. This adapter supports text, input images and function tools. It rejects unsupported input types and interrupted tool calls. A server must support the corresponding input, tool and reasoning options. Muse settings for each launch are temporary. Sessions live under `data/muse` inside the OpenMuse home.

## Orca IDE Integration (Forked Orca Only)

> **Important:** Native Orca Chat integration and external harness model discovery (`openclaude`, `opencodex`, `openmuse`, `--orca-models-json`, `ORCA_MODEL_CATALOG_FILE`, `OPENCLAUDE_PLUGINS`) **do not work with official upstream Orca (`stablyai/orca`)**. They require our forked Orca build: **[`evanq123/orca-extended`](https://github.com/evanq123/orca-extended)** (`fork/stable` branch).
>
> All 10 harnesses still work completely standalone in any terminal without Orca.

### How `evanq123/orca-extended` Integrates with `llm-harnesses`

1. **Place harness binaries on `PATH`** (e.g. `~/.local/bin/`, plus `~/.opencode/bin/opencode` for OpenCode 2; `make install-bins` handles both). For Qwen and DeepSeek alongside system CLIs, give the wrappers dedicated names and set **Chat executable** in [Orca Settings → Agents](https://github.com/evanq123/orca-extended/blob/fork/stable/LOCAL_BUILD.md#separate-qwen-and-deepseek-chat-from-terminal-commands). Leave the terminal Command unchanged.
2. **Install the optional ACP adapters** if you use Orca native Chat with OpenClaude or OpenCodex:
   ```bash
   openclaude acp-install   # installs @agentclientprotocol/claude-agent-acp (requires Node >= 22)
   opencodex acp-install    # installs @agentclientprotocol/codex-acp (requires Node >= 22)
   ```
   Mistral Vibe ships its own `vibe-acp` binary automatically when you run `vibe install`.
3. **External harness contracts implemented by these binaries:**
   - **Picker order** follows model family A–Z, then variant (including engine and precision), then host. Numbers sort naturally. The exact route ID breaks ties. Listing order does not change the saved selection or endpoint fallback. Native clients may apply their own ordering.
   - **Display names:** The shared picker uses the endpoint's human-readable name and optional engine and precision metadata. An empty or invalid name falls back to the route ID. Treat labels as display text and keep the exact provider-specific ID for selection and resume.
   - **Model picker discovery:** `openmuse`, `openclaude`, `opencodex`, `opencode`, `opencode2`, `qwencode`, `pi`, `omp`, `dsh`, `hermes`, `vibe`, and `vibe-acp` implement `--orca-models-json` (emitting `{"selected", "models"}` in each client's native wire-ID format). Orca can also use the native `omp models --json` command.
   - **Terminal model and effort flags.** The `dsh`, `opencode` and `opencode2` wrappers include the optional top-level field `"capabilities":{"terminal_launch":{"model":true,"effort":true}}` in their picker JSON. Keep DSH model IDs intact, including JSON tuples such as `["llm","example"]`. OpenCode 2 requires a model with `--effort` (standalone users can also choose one with `--pick-model`).
   - To enable these overrides for Orca’s `dsh` and `opencode2` agents, set the execution host’s **Command** to the corresponding wrapper and include those agents in `ORCA_EXTERNAL_CATALOG_AGENTS`. Orca checks each requested flag against that terminal executable. A dedicated **Chat executable** grants no terminal capabilities. Stock commands and earlier wrappers still work without terminal overrides.
   - **Native Chat (ACP):** `openclaude --acp`, `opencodex --acp`, and `vibe-acp` speak Agent Client Protocol JSON-RPC over stdio directly to Orca Chat.
   - **Environment hooks recognized by `evanq123/orca-extended`:**
     - `ORCA_MODEL_CATALOG_FILE` — optional gateway catalog JSON shared with Orca's model picker
     - `OPENCLAUDE_HOME` (default `~/.openclaude`), `OPENCODEX_HOME` (default `~/.opencodex`), `VIBE_HOME` (default `~/.vibe`)
     - `OPENCLAUDE_PLUGINS` — set to `<DATA_DIR>/assets/openclaude/router` (e.g. `~/.local/share/llm-harnesses/assets/openclaude/router`) so OpenClaude Chat sessions load the embedded router plugin

## Development & Tests

```bash
make test     # cargo test --workspace
make clippy   # cargo clippy --workspace --all-targets
make build    # cargo build --release --workspace
```
