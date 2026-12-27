# `faro` CLI (`faro-cli`)

Zero-config launcher CLI for coding agents backed by a self-hosted **Faro AI Gateway**.

Authenticate once via `faro login <gateway-url>`, then launch coding agents directly through Faro without hand-editing user config files or pasting plaintext API keys.

## Install

Install [Rust 1.88 or newer and Cargo](https://rustup.rs/), then build the CLI from source.

```bash
cargo install --git https://github.com/un4gt/codex-gate.git --locked faro-cli
```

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

## Supported Agents

`claude`, `codex`, `agy`, `opencode`, `grok`, `hermes`, `pi`, `prime-agent` (`prime`), `cline`, `kilo`, `omp`, `zcode`, `unreal`, `crush`, `droid`, `dsh`, plus universal `faro run -- <command...>`.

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
