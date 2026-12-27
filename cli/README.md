# `faro` CLI (`faro-cli`)

Zero-config launcher CLI for coding agents backed by a self-hosted **Faro AI Gateway**.

Authenticate once via `faro login <gateway-url>`, then launch coding agents directly through Faro without hand-editing user config files or pasting plaintext API keys.

## Install

Install [Rust 1.88 or newer and Cargo](https://rustup.rs/), then build the CLI from source.

```bash
cargo install --git https://github.com/un4gt/codex-gate.git --locked faro-cli
```

To update from the latest source, rerun the install command with `--force`. Add `--tag v0.0.68-beta` to install that specific revision. Check the installed version with `faro --version`. Your saved credentials and model preferences stay in place. If you use persistent setup, run `faro setup list` and repeat setup for the configured agents.

## Quick Start

```bash
# 1. Browser PKCE sign-in (or --no-browser for SSH, or --with-key)
faro login https://your-faro-gateway

# 2. Check gateway reachability, authorized models, and installed agents
faro doctor
faro models

# 3. Launch any supported coding agent with zero config edits
faro claude --model claude-sonnet-4-5
faro codex --model gpt-main
faro agy --model gemini-2.5-pro
faro opencode --model gpt-5.4
faro pi --model gpt-5.4
faro kilo --model gpt-5.4
faro droid --model gpt-5.4
faro dsh -- --profile web
faro run -- python my_script.py
```

## Codex model picker

`faro codex` reads the authorized Responses inventory and Codex catalog from the gateway. It runs `codex debug models --bundled` in an isolated directory to match native model IDs and obtain local model details. Gateway-only models and aliases retain their gateway metadata. When the local probe is unavailable, Faro uses the gateway catalog.

```bash
faro models --protocol responses
faro models codex gpt-6.3-astra gpt-6.2-sol
faro models codex
faro models codex --reset
```

The second command saves an ordered list of model IDs in `codex-models.json` in the Faro configuration directory. It accepts spaces or commas. The third command shows the preference. The last command clears it. These local preferences apply across profiles. Only visible models the current credential can use appear in the picker. If none match, update or reset the preference. Selecting another authorized model with `--model` remains possible. The gateway enforces access on every request.

Use `/model` inside Codex to select a model and its reasoning effort. GPT-6.3 Astra defaults to `low` and offers `low`, `medium`, `high`, `xhigh`, and `max`. Faro ignores a stale saved effort of `none` for this model.

For persistent setup, rerun `faro setup codex` after changing preferences, credentials, gateway inventory, or Codex versions. Restart Codex to reload the generated catalog. This also repairs older Faro configurations containing both `env_key` and `auth`. Setup uses the Faro credential helper and saves the catalog separately from your original configuration. Reset restores the original file and removes the generated catalog. The `--offline` option skips catalog generation.

## Supported Agents

`claude`, `codex`, `agy`, `opencode`, `grok`, `hermes`, `pi`, `prime-agent` (`prime`), `cline`, `kilo`, `omp`, `zcode`, `unreal`, `crush`, `droid`, `dsh`, plus universal `faro run -- <command...>`.

## Gateway protocols

Faro reads the protocols authorized for each model from `/v1/faro/bootstrap`. It selects the first compatible model when the adapter needs a default. For models with multiple protocols, the adapter uses the first matching protocol in the table. Explicitly selecting a known incompatible model reports an error before launch. Unlisted IDs can still match wildcard routes, so Faro warns and lets the gateway check them. Offline launches and older gateways without protocol metadata cannot perform these checks.

| Agent | Protocol preference |
| --- | --- |
| Claude Code | Messages |
| Codex | Responses |
| Antigravity | Gemini |
| Pi, Prime Agent, OMP, OpenCode 2, DSH | Chat Completions, Responses, Messages, Gemini |
| OpenCode 1, Kilo, Cline | Chat Completions, Responses, Messages |
| Grok, Droid | Responses, Messages, Chat Completions |
| Unreal | Responses, Messages |
| Hermes, ZCode, Crush | Chat Completions |

OpenCode 2 uses a private server for interactive sessions, `run`, `mini`, and `models` unless you select a server yourself. Kilo's `--no-telemetry` uses an isolated global configuration directory for that launch. Kilo can still attempt to refresh its own public model list.

### Claude Code model picker

Use IDs from `faro models --protocol messages`. The first matching preference becomes the default. A one-off `--model` can still select another authorized Messages model.

```bash
faro models claude claude-sonnet-4-5 gemini-4-neon
faro models claude
faro claude
faro models claude --reset
```

Claude preferences live in `claude-models.json` alongside the independent Codex preferences. Rerun `faro setup claude` after changing the order or gateway permissions to refresh persistent settings.

## Persistent Setup, Rollback & Transparent Aliases

```bash
# Reversible persistent config (byte-for-byte backup saved under ~/.config/faro/receipts/)
faro setup codex    # also supports: claude, pi, droid, dsh, list
faro reset codex

# Transparent PATH shims (typing `claude` / `codex` routes through `faro`)
faro alias install claude codex
faro alias list
faro alias remove --all
```

Claude Code, Codex, Pi and Droid read credentials from the Faro helper after setup. DSH loads one provider per protocol and reads the key from its process environment. Use `faro dsh` to supply the credential automatically. Standalone DSH launched outside Faro needs an existing `FARO_API_KEY`.
