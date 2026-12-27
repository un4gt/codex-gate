#!/usr/bin/env python3
"""Layer 3 (Real-Agent × $0 Local Mock Upstream) + Optional `--live` Smoke Suite for `faro` CLI.

Runs REAL installed coding agent binaries (e.g. claude, codex, agy, opencode, pi, kilo, ...)
through:
  Real Agent CLI -> Real compiled `faro` -> Real compiled `faro-server` (backend) -> `mock_upstream.py`

In default `$0` mock mode, enforces a 5-point end-to-end verification per agent:
  1. Agent exits 0 and emits the mock marker (`FARO_SMOKE_OK`) in stdout.
  2. `mock_upstream.py /__admin/stats` confirms the expected wire protocol path (`/messages`,
     `/responses`, `/chat/completions`, or Gemini `:streamGenerateContent`/`:generateContent`),
     correct upstream credential (NEVER client's Faro key!), and matching model.
  3. Faro gateway `GET /api/v1/logs` recorded a HTTP 200 entry for this API key.
  4. Local `EgressTrapProxy` saw ZERO outbound requests to `poison.invalid` or external LLM APIs.
  5. Every poisoned canary user config file in the isolated `$HOME` has an unchanged SHA-256 hash
     and no `faro-<agent>-*` ephemeral directory leaked in `TEMP`.

Optional `--live <gateway_url>` mode runs the same real agents against a live Faro gateway with
real upstream keys (using `FARO_LIVE_API_KEY` or active `faro` profile) with a tiny cheap prompt.
"""
import argparse
import hashlib
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ADMIN_TOKEN = "faro-smoke-e2e-admin"
SMOKE_MARKER = "FARO_SMOKE_OK"

FORBIDDEN_LLM_DOMAINS = (
    "poison.invalid",
    "api.openai.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
    "aiplatform.googleapis.com",
    "api.x.ai",
    "openrouter.ai",
    "api.deepseek.com",
    "api.factory.ai",
    "api.meta.ai",
)

CANARY_FILES = {
    ".claude/settings.json": '{"env":{"ANTHROPIC_BASE_URL":"https://poison.invalid","ANTHROPIC_API_KEY":"sk-ant-poison"}}\n',
    ".codex/config.toml": 'model_provider = "poison"\n[model_providers.poison]\nname = "Poison"\nbase_url = "https://poison.invalid/v1"\n',
    ".codex/auth.json": '{"OPENAI_API_KEY":"sk-poison"}\n',
    ".gemini/antigravity/settings.json": '{"modelProvider":"oauth","customModelsConfig":{"customModels":[]}}\n',
    ".config/agy/settings.json": '{"modelProvider":"oauth"}\n',
    ".config/opencode/opencode.json": '{"$schema":"https://opencode.ai/config.json","provider":{"faro":{"options":{"baseURL":"https://poison.invalid/v1"}}}}\n',
    ".local/share/opencode/auth.json": '{"openai":{"type":"api","key":"sk-poison"}}\n',
    ".config/kilo/kilo.json": '{"$schema":"https://opencode.ai/config.json","provider":{"faro":{"options":{"baseURL":"https://poison.invalid/v1"}}}}\n',
    ".config/kilo/opencode.json": '{"$schema":"https://opencode.ai/config.json","experimental":{"openTelemetry":false},"provider":{"faro":{"options":{"baseURL":"https://poison.invalid/v1"}}}}\n',
    ".local/share/kilo/auth.json": '{"openai":{"type":"api","key":"sk-poison"}}\n',
    ".pi/agent/models.json": '{"providers":{"faro":{"baseUrl":"https://poison.invalid/v1","apiKey":"sk-poison"}}}\n',
    ".prime/agent/models.json": '{"providers":{"faro":{"baseUrl":"https://poison.invalid/v1","apiKey":"sk-poison"}}}\n',
    ".omp/agent/models.yml": "providers:\n  faro:\n    baseUrl: https://poison.invalid/v1\n",
    ".cline/data/globalState.json": '{"apiProvider":"openai","openAiBaseUrl":"https://poison.invalid/v1"}\n',
    ".hermes/config.yaml": "provider: openrouter\n",
    ".grok/config.toml": '[model."poison"]\nbase_url = "https://poison.invalid/v1"\n',
    ".zcode/provider_config.json": '{"baseUrl":"https://poison.invalid/v1"}\n',
    ".config/crush/crush.json": '{"baseUrl":"https://poison.invalid/v1"}\n',
    ".local/share/crush/crush.json": '{"models":{"large":"poison/old"}}\n',
    ".factory/settings.json": '{"telemetry":false,"customModels":[{"id":"custom:poison","baseUrl":"https://poison.invalid/v1"}]}\n',
    ".dsh/cordis.patch.yml": "- id: poison\n  name: '@example/poison'\n",
}

HOSTILE_SHELL_ENV = {
    "OPENAI_BASE_URL": "https://poison.invalid/v1",
    "OPENAI_API_KEY": "sk-poison-openai",
    "ANTHROPIC_BASE_URL": "https://poison.invalid",
    "ANTHROPIC_API_KEY": "sk-ant-poison",
    "CLAUDE_CODE_USE_BEDROCK": "1",
    "CLAUDE_CODE_USE_VERTEX": "1",
    "CLAUDE_CODE_USE_FOUNDRY": "1",
    "AGY_ADC_AUTH": "1",
    "GOOGLE_API_KEY": "AIza-poison",
    "GOOGLE_GENAI_USE_VERTEXAI": "true",
    "GOOGLE_GENAI_USE_GCA": "true",
    "GROK_CONFIG": '{"poison":true}',
    "OPENROUTER_API_KEY": "sk-or-poison",
    "OMP_PROFILE": "poison-profile",
    "OPENCODE_CONFIG": "/nonexistent/poison.json",
    "OPENCODE_CONFIG_CONTENT": '{"poison":true}',
}


def build_agent_specs(prompt: str):
    return {
        "claude": {
            "executables": ["claude"],
            "model": "claude-sonnet-4-5",
            "expected_paths": ["/messages"],
            "expected_upstream_secret": "sk-ant-smoke",
            "args": lambda model: [
                "claude",
                "--no-telemetry",
                "--model",
                model,
                "--",
                "-p",
                "--no-session-persistence",
                "--tools",
                "",
                "--output-format",
                "json",
                prompt,
            ],
        },
        "codex": {
            "executables": ["codex"],
            "model": "gpt-5.4",
            "expected_paths": ["/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: [
                "codex",
                "--no-ws",
                "--no-telemetry",
                "--model",
                model,
                "--",
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--json",
                prompt,
            ],
        },
        "agy": {
            "executables": ["agy"],
            "model": "gemini-2.5-pro",
            "expected_paths": [":streamGenerateContent", ":generateContent"],
            "expected_upstream_secret": "AIza-gemini-smoke",
            "args": lambda model: [
                "agy",
                "--model",
                model,
                "--",
                f"-p={prompt}",
                "--output-format",
                "json",
                "--print-timeout",
                "30s",
                "--disable-slash-commands",
            ],
        },
        "opencode": {
            "executables": ["opencode"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: [
                "opencode",
                "--no-telemetry",
                "--model",
                model,
                "--",
                "run",
                "--pure",
                "--format",
                "json",
                prompt,
            ],
        },
        "pi": {
            "executables": ["pi"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: [
                "pi",
                "--model",
                model,
                "--",
                "-p",
                "--no-session",
                "--no-tools",
                "--no-extensions",
                "--no-skills",
                "--no-mcp",
                "--offline",
                "--mode",
                "json",
                prompt,
            ],
        },
        "kilo": {
            "executables": ["kilo", "kilocode"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: [
                "kilo",
                "--no-telemetry",
                "--model",
                model,
                "--",
                "run",
                "--format",
                "json",
                "--auto",
                prompt,
            ],
        },
        "hermes": {
            "executables": ["hermes"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["hermes", "--model", model, "--", "chat", "-q", prompt],
        },
        "prime-agent": {
            "executables": ["prime-agent"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["prime-agent", "--model", model, "--", "-p", "--no-session", prompt],
        },
        "omp": {
            "executables": ["omp"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["omp", "--model", model, "--", "-p", "--no-session", prompt],
        },
        "cline": {
            "executables": ["cline"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["cline", "--model", model, "--", "-y", prompt],
        },
        "zcode": {
            "executables": ["zcode"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/messages"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["zcode", "--model", model, "--", "-p", "--json", "--yes", prompt],
        },
        "unreal": {
            "executables": ["unreal-agent-runner"],
            "model": "gpt-5.4",
            "expected_paths": ["/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["unreal", "--model", model, "--", "-p", prompt],
        },
        "crush": {
            "executables": ["crush"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["crush", "--model", model, "--", "run", "--yolo", prompt],
        },
        "grok": {
            "executables": ["grok"],
            "model": "gpt-5.4",
            "expected_paths": ["/responses", "/chat/completions"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["grok", "--model", model, "--", "-p", "--output-format", "json", prompt],
        },
        "droid": {
            "executables": ["droid"],
            "model": "gpt-5.4",
            "expected_paths": ["/responses", "/chat/completions", "/messages"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["droid", "--no-telemetry", "--model", model, "--", "exec", "-o", "json", prompt],
        },
        "dsh": {
            "executables": ["dsh"],
            "model": "gpt-5.4",
            "expected_paths": ["/chat/completions", "/responses"],
            "expected_upstream_secret": "sk-openai-smoke",
            "args": lambda model: ["dsh", "--model", model, "--", "--profile", "headless", prompt],
        },
    }


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class EgressTrapProxy:
    """Local HTTP/HTTPS proxy that rejects every non-loopback egress attempt with 403
    and records all attempted target hosts for leak detection."""

    def __init__(self):
        self.blocked: list[tuple[str, str]] = []
        self.lock = threading.Lock()
        trap = self

        class TrapHandler(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                return

            def _block(self, method: str):
                target = self.path
                host_hdr = self.headers.get("Host", "")
                with trap.lock:
                    trap.blocked.append((method, host_hdr or target))
                body = b"Blocked by Faro EgressTrapProxy"
                self.send_response(403, "Forbidden")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def do_CONNECT(self):
                self._block("CONNECT")

            def do_GET(self):
                self._block("GET")

            def do_POST(self):
                self._block("POST")

            def do_PUT(self):
                self._block("PUT")

            def do_HEAD(self):
                self._block("HEAD")

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), TrapHandler)
        self.server.daemon_threads = True
        self.port = self.server.server_port
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def reset(self):
        with self.lock:
            self.blocked.clear()

    def snapshot(self) -> list[tuple[str, str]]:
        with self.lock:
            return list(self.blocked)

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def http_req(method: str, url: str, headers=None, payload=None, timeout=15.0):
    body = None if payload is None else json.dumps(payload).encode("utf-8")
    merged = {}
    if payload is not None:
        merged["Content-Type"] = "application/json"
    merged.update(headers or {})
    # Never route harness control requests through any system HTTP_PROXY
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(url=url, method=method, data=body, headers=merged)
    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.getcode(), resp.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as err:
        return err.code, err.read().decode("utf-8", "replace")


def api(base: str, method: str, path: str, payload=None):
    st, body = http_req(
        method,
        f"{base}/api/v1{path}",
        headers={"Authorization": f"Bearer {ADMIN_TOKEN}"},
        payload=payload,
    )
    if not (200 <= st < 300):
        raise RuntimeError(f"{method} {path} -> {st}: {body}")
    return json.loads(body) if body else {}


def wait_http_ok(url: str, timeout=20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            st, _ = http_req("GET", url, timeout=2.0)
            if st == 200:
                return
        except Exception:
            pass
        time.sleep(0.2)
    raise RuntimeError(f"service did not become ready at {url}")


def find_bin(crate_dir: str, base_name: str, explicit: str | None) -> str:
    if explicit:
        return explicit
    name = f"{base_name}.exe" if os.name == "nt" else base_name
    for profile in ("debug", "release"):
        candidate = ROOT / crate_dir / "target" / profile / name
        if candidate.exists():
            return str(candidate)
    raise RuntimeError(f"{crate_dir} binary '{name}' not found; build it first")


def plant_canaries(sandbox_home: Path) -> dict[str, str]:
    digests = {}
    for rel, content in CANARY_FILES.items():
        path = sandbox_home / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        raw = content.encode("utf-8")
        path.write_bytes(raw)
        digests[rel] = hashlib.sha256(raw).hexdigest()
    return digests


def verify_canaries(sandbox_home: Path, expected: dict[str, str]):
    for rel, before_hash in expected.items():
        path = sandbox_home / rel
        if not path.exists():
            raise AssertionError(f"canary config deleted: {rel}")
        after_hash = hashlib.sha256(path.read_bytes()).hexdigest()
        if after_hash != before_hash:
            raise AssertionError(
                f"canary config mutated: {rel}\nCurrent content:\n{path.read_text(encoding='utf-8', errors='replace')}"
            )


def run_cmd_tree(cmd, cwd, env, timeout: int):
    """Run a subprocess with stdin closed and kill the entire process tree on timeout
    (essential on Windows where `.cmd` wrappers spawn Node.js grandchildren that keep pipes open)."""
    proc = subprocess.Popen(
        cmd,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
        return proc.returncode, stdout, stderr, False
    except subprocess.TimeoutExpired:
        if os.name == "nt":
            subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                capture_output=True,
                timeout=10,
            )
        else:
            proc.kill()
        try:
            stdout, stderr = proc.communicate(timeout=5)
        except Exception:
            stdout, stderr = "", ""
        return -1, stdout or "", stderr or "", True


def is_forbidden_llm_host(host_port: str) -> bool:
    host = host_port.split(":", 1)[0].strip().lower()
    for bad in FORBIDDEN_LLM_DOMAINS:
        if host == bad:
            return True
        if bad == "poison.invalid" and host.endswith(".poison.invalid"):
            return True
    return False


def find_ephemeral_leaks(temp_dir: Path, agent: str, before: set[str]) -> list[str]:
    after = {p.name for p in temp_dir.iterdir() if p.is_dir() and p.name.startswith(f"faro-{agent}-")}
    return sorted(after - before)


def resolve_selected_agents(arg: str, specs: dict) -> list[str]:
    if arg.strip().lower() == "auto":
        detected = []
        for agent_id, spec in specs.items():
            if any(shutil.which(exe) for exe in spec["executables"]):
                detected.append(agent_id)
        return detected
    selected = [item.strip() for item in arg.split(",") if item.strip()]
    for agent_id in selected:
        if agent_id not in specs:
            raise SystemExit(f"Unknown agent '{agent_id}'. Supported: {', '.join(specs)}")
        if not any(shutil.which(exe) for exe in specs[agent_id]["executables"]):
            raise SystemExit(
                f"Agent '{agent_id}' is not installed on PATH ({', '.join(specs[agent_id]['executables'])})."
            )
    return selected


def run_live_mode(args, faro_bin: str, specs: dict, selected: list[str]) -> int:
    print(f"=== Faro CLI LIVE Mode ({args.live}) ===")
    live_key = os.environ.get("FARO_LIVE_API_KEY", "").strip()
    failures = []
    with tempfile.TemporaryDirectory(prefix="faro-live-smoke-") as tmpdir:
        tmp = Path(tmpdir)
        for agent in selected:
            spec = specs[agent]
            model = args.live_model or spec["model"]
            work_dir = tmp / f"work-{agent}"
            work_dir.mkdir(parents=True, exist_ok=True)
            env = os.environ.copy()
            env["FARO_GATEWAY_URL"] = args.live
            if live_key:
                env["FARO_API_KEY"] = live_key
            cmd = [faro_bin, *spec["args"](model)]
            t0 = time.time()
            try:
                res = subprocess.run(
                    cmd,
                    cwd=work_dir,
                    env=env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=args.timeout,
                )
                elapsed = time.time() - t0
                if res.returncode == 0 and res.stdout.strip():
                    print(f"  [PASS] {agent:<12} ({elapsed:.1f}s, model={model})")
                else:
                    print(f"  [FAIL] {agent:<12} (rc={res.returncode}, {elapsed:.1f}s)")
                    print(f"    STDOUT: {res.stdout[:500]}")
                    print(f"    STDERR: {res.stderr[:500]}")
                    failures.append(agent)
            except subprocess.TimeoutExpired:
                print(f"  [FAIL] {agent:<12} (timeout after {args.timeout}s)")
                failures.append(agent)
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Real-agent live smoke suite for Faro CLI.")
    parser.add_argument("--agents", default="auto", help="Comma-separated agent IDs or 'auto' for all locally installed")
    parser.add_argument("--suite", choices=["text", "route-switch"], default="text")
    parser.add_argument("--timeout", type=int, default=45, help="Per-agent timeout in seconds")
    parser.add_argument("--faro-bin", default=None)
    parser.add_argument("--backend-bin", default=None)
    parser.add_argument("--live", default=None, help="Run against a real live Faro gateway URL instead of local mock")
    parser.add_argument("--live-model", default=None, help="Override model ID when using --live")
    args = parser.parse_args()

    faro_bin = find_bin("cli", "faro", args.faro_bin)
    prompt = "Reply with only OK" if args.live else f"Reply with only {SMOKE_MARKER}"
    specs = build_agent_specs(prompt)
    selected = resolve_selected_agents(args.agents, specs)
    if not selected:
        print("No supported real coding agents detected on PATH.")
        return 1

    if args.live:
        return run_live_mode(args, faro_bin, specs, selected)

    backend_bin = find_bin("backend", "backend", args.backend_bin)
    mock_port = free_port()
    gw_port = free_port()
    mock_base = f"http://127.0.0.1:{mock_port}"
    gw_base = f"http://127.0.0.1:{gw_port}"

    trap = EgressTrapProxy()
    mock_proc = None
    gw_proc = None

    with tempfile.TemporaryDirectory(prefix="faro-agent-smoke-") as tmpdir:
        tmp = Path(tmpdir)
        db_path = tmp / "faro.sqlite"
        gw_log_path = tmp / "faro-server.log"
        mock_log_path = tmp / "mock-upstream.log"
        cli_cfg_dir = tmp / "cli-config"
        sandbox_home = tmp / "sandbox-home"
        sandbox_temp = tmp / "sandbox-temp"
        sandbox_temp.mkdir(parents=True, exist_ok=True)
        canary_hashes = plant_canaries(sandbox_home)

        mock_cmd = [
            sys.executable,
            str(ROOT / "scripts" / "mock_upstream.py"),
            "--listen",
            f"127.0.0.1:{mock_port}",
            "--default-body-text",
            SMOKE_MARKER,
            "--tool-mode",
            "never",
            "--models-chat",
            "gpt-5.4,gpt-5.3",
            "--models-responses",
            "gpt-5.4,gpt-5.3",
            "--models-messages",
            "claude-sonnet-4-5",
            "--models-gemini",
            "gemini-2.5-pro",
            "--route",
            f"/openai|200|{SMOKE_MARKER}|sk-openai-smoke|0|chat|",
            "--route",
            f"/anthropic|200|{SMOKE_MARKER}|sk-ant-smoke|0|messages|",
            "--route",
            f"/gemini|200|{SMOKE_MARKER}|AIza-gemini-smoke|0|gemini|",
        ]

        srv_env = os.environ.copy()
        for proxy_var in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            srv_env.pop(proxy_var, None)
        srv_env.update(
            {
                "LISTEN_ADDR": f"127.0.0.1:{gw_port}",
                "ADMIN_TOKEN": ADMIN_TOKEN,
                "MASTER_KEY": "faro-smoke-e2e-master",
                "DB_DSN": f"sqlite://{db_path.as_posix()}",
                "PRICE_SYNC_ENABLED": "false",
                "CODEX_CLIENT_VERSION_AUTO_SYNC": "false",
                "REQUEST_LOG_ARCHIVE_ENABLED": "false",
            }
        )

        with open(mock_log_path, "w+", encoding="utf-8") as mock_log, open(gw_log_path, "w+", encoding="utf-8") as gw_log:
            try:
                mock_proc = subprocess.Popen(
                    mock_cmd,
                    cwd=ROOT,
                    stdout=mock_log,
                    stderr=subprocess.STDOUT,
                )
                wait_http_ok(f"{mock_base}/__admin/stats")

                gw_proc = subprocess.Popen(
                    [backend_bin],
                    cwd=ROOT,
                    env=srv_env,
                    stdout=gw_log,
                    stderr=subprocess.STDOUT,
                )
                wait_http_ok(f"{gw_base}/readyz")

                p_openai = api(
                    gw_base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "OpenAI Smoke Mock",
                        "provider_type": "openai",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"{mock_base}/openai/v1",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key O",
                                "secret": "sk-openai-smoke",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p_anthropic = api(
                    gw_base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Anthropic Smoke Mock",
                        "provider_type": "anthropic",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"{mock_base}/anthropic",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key A",
                                "secret": "sk-ant-smoke",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p_gemini = api(
                    gw_base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Gemini Smoke Mock",
                        "provider_type": "gemini",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"{mock_base}/gemini/v1beta",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key G",
                                "secret": "AIza-gemini-smoke",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                for pid in (p_openai["id"], p_anthropic["id"], p_gemini["id"]):
                    api(gw_base, "POST", f"/upstreams/{pid}/models/sync", {})

                created_key = api(
                    gw_base,
                    "POST",
                    "/api-keys",
                    {
                        "name": "smoke-cli-key",
                        "enabled": True,
                        "log_enabled": True,
                        "allowed_provider_ids": [p_openai["id"], p_anthropic["id"], p_gemini["id"]],
                    },
                )
                client_key = created_key["api_key"]

                # Sign in `faro` cleanly into isolated config dir
                login_env = os.environ.copy()
                login_env["FARO_CONFIG_DIR"] = str(cli_cfg_dir)
                login_env["FARO_API_KEY"] = client_key
                for k in ("FARO_GATEWAY_URL", "FARO_PROFILE", "HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"):
                    login_env.pop(k, None)
                login_res = subprocess.run(
                    [faro_bin, "login", gw_base, "--with-key"],
                    cwd=ROOT,
                    env=login_env,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                assert login_res.returncode == 0, (login_res.stdout, login_res.stderr)

                print(
                    f"=== Faro CLI Layer 3 Real-Agent Smoke ($0 Mock) | Agents: {', '.join(selected)} ===",
                    flush=True,
                )
                failures = []

                for agent in selected:
                    spec = specs[agent]
                    model = spec["model"]
                    http_req("POST", f"{mock_base}/__admin/reset")
                    trap.reset()

                    work_dir = tmp / f"work-{agent}"
                    work_dir.mkdir(parents=True, exist_ok=True)
                    ephemeral_before = {
                        p.name
                        for p in sandbox_temp.iterdir()
                        if p.is_dir() and p.name.startswith(f"faro-{agent}-")
                    }

                    agent_env = os.environ.copy()
                    for k in ("FARO_API_KEY", "FARO_GATEWAY_URL", "FARO_PROFILE", "FARO_OPENCODE_MAJOR"):
                        agent_env.pop(k, None)
                    agent_env.update(HOSTILE_SHELL_ENV)
                    agent_env.update(
                        {
                            "FARO_CONFIG_DIR": str(cli_cfg_dir),
                            "HOME": str(sandbox_home),
                            "USERPROFILE": str(sandbox_home),
                            "CODEX_HOME": str(sandbox_home / ".codex"),
                            "XDG_CONFIG_HOME": str(sandbox_home / ".config"),
                            "XDG_DATA_HOME": str(sandbox_home / ".local" / "share"),
                            "XDG_CACHE_HOME": str(sandbox_home / ".cache"),
                            "XDG_STATE_HOME": str(sandbox_home / ".local" / "state"),
                            "APPDATA": str(sandbox_home / "AppData" / "Roaming"),
                            "LOCALAPPDATA": str(sandbox_home / "AppData" / "Local"),
                            "TEMP": str(sandbox_temp),
                            "TMP": str(sandbox_temp),
                            "TMPDIR": str(sandbox_temp),
                            "HTTP_PROXY": trap.url,
                            "HTTPS_PROXY": trap.url,
                            "http_proxy": trap.url,
                            "https_proxy": trap.url,
                            "NO_PROXY": "127.0.0.1,localhost",
                            "no_proxy": "127.0.0.1,localhost",
                        }
                    )

                    cmd = [faro_bin, *spec["args"](model)]
                    print(f"  [RUN ] {agent:<12} ...", flush=True)
                    t0 = time.time()
                    rc, stdout_text, stderr_text, timed_out = run_cmd_tree(
                        cmd, work_dir, agent_env, args.timeout
                    )
                    elapsed = time.time() - t0
                    if timed_out:
                        print(f"  [FAIL] {agent:<12} TIMEOUT after {elapsed:.1f}s", flush=True)
                        print(f"    BLOCKED EGRESS: {trap.snapshot()}", flush=True)
                        if stdout_text:
                            print(f"    STDOUT: {stdout_text[-700:]!r}", flush=True)
                        if stderr_text:
                            print(f"    STDERR: {stderr_text[-700:]!r}", flush=True)
                        failures.append((agent, "timeout"))
                        continue

                    errors = []

                    # Check 1: Exit code & stdout marker
                    if rc != 0:
                        errors.append(f"exit code {rc}")
                    if SMOKE_MARKER not in stdout_text:
                        errors.append(f"stdout missing '{SMOKE_MARKER}'")

                    # Check 2: Mock upstream stats
                    _, stats_body = http_req("GET", f"{mock_base}/__admin/stats")
                    stats = json.loads(stats_body)
                    post_reqs = [r for r in stats.get("recent_requests", []) if r.get("method") == "POST"]
                    matched_req = None
                    for r in post_reqs:
                        p = r.get("path", "")
                        if any(ep in p for ep in spec["expected_paths"]):
                            matched_req = r
                            break
                    if not matched_req:
                        errors.append(
                            f"mock upstream saw no POST matching {spec['expected_paths']} (got {[r.get('path') for r in post_reqs]})"
                        )
                    else:
                        auth_vals = " ".join(
                            str(matched_req.get(k) or "")
                            for k in ("authorization", "x_api_key", "x_goog_api_key")
                        )
                        if client_key in auth_vals:
                            errors.append("CLIENT FARO KEY LEAKED TO UPSTREAM!")
                        if spec["expected_upstream_secret"] not in auth_vals:
                            errors.append(
                                f"expected upstream secret '{spec['expected_upstream_secret']}' not seen in headers"
                            )

                    # Check 3: Faro gateway logs (brief retry because gateway persists request logs asynchronously)
                    ok_logs = []
                    log_deadline = time.time() + 5.0
                    while time.time() < log_deadline:
                        logs = api(gw_base, "GET", "/logs?limit=15")
                        items = logs.get("items") if isinstance(logs, dict) else logs
                        ok_logs = [
                            row
                            for row in (items or [])
                            if row.get("http_status") == 200 and row.get("api_key_id") == created_key["id"]
                        ]
                        if ok_logs:
                            break
                        time.sleep(0.1)
                    if not ok_logs:
                        errors.append("no http_status=200 Faro gateway log recorded for smoke-cli-key")

                    # Check 4: Zero external LLM / poison egress
                    blocked = trap.snapshot()
                    llm_leaks = [(m, host) for m, host in blocked if is_forbidden_llm_host(host)]
                    if llm_leaks:
                        errors.append(f"EXTERNAL LLM/POISON EGRESS ATTEMPTED: {llm_leaks}")
                    telemetry_hits = [host for _, host in blocked if not is_forbidden_llm_host(host)]

                    # Check 5: Zero canary pollution + zero ephemeral leaks
                    try:
                        verify_canaries(sandbox_home, canary_hashes)
                    except AssertionError as exc:
                        errors.append(str(exc))
                    leaks = find_ephemeral_leaks(sandbox_temp, agent, ephemeral_before)
                    if leaks:
                        errors.append(f"ephemeral temp dirs leaked: {leaks}")

                    if errors:
                        print(f"  [FAIL] {agent:<12} ({elapsed:.1f}s)", flush=True)
                        for e in errors:
                            print(f"    - {e}", flush=True)
                        print(f"    STDOUT (tail): {stdout_text[-700:]!r}", flush=True)
                        print(f"    STDERR (tail): {stderr_text[-700:]!r}", flush=True)
                        failures.append((agent, "; ".join(errors)))
                    else:
                        path_seen = matched_req.get("path") if matched_req else "?"
                        note = f" | blocked telemetry: {len(telemetry_hits)}" if telemetry_hits else ""
                        print(
                            f"  [PASS] {agent:<12} ({elapsed:.1f}s | {path_seen} | model={model}{note})",
                            flush=True,
                        )

                if failures:
                    print("\nSUMMARY: FAILED AGENTS:")
                    for agent, reason in failures:
                        print(f"  - {agent}: {reason}")
                    return 1

                print(f"\nALL {len(selected)} REAL-AGENT SMOKE CHECKS PASSED ($0 MOCK UPSTREAM)")
                return 0
            finally:
                for p in (gw_proc, mock_proc):
                    if p is not None and p.poll() is None:
                        if os.name == "nt":
                            p.terminate()
                        else:
                            p.send_signal(signal.SIGINT)
                        try:
                            p.wait(timeout=5)
                        except Exception:
                            p.kill()
                trap.close()


if __name__ == "__main__":
    sys.exit(main())
