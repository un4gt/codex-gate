#!/usr/bin/env python3
"""Layer 2: Fake-Binary (Spy) Contract Integration Harness for the compiled `faro` CLI.

Runs the REAL compiled `faro` binary against spy executables prepended to `PATH`
(using genuine `.cmd` batch wrappers on Windows and `0755` scripts on Unix) across
all implemented coding agent adapters.

Verifies what `--dry-run` cannot prove:
1. Real OS process spawning & Windows `.cmd` quoting survival (e.g. `codex.cmd` single-quoted TOML).
2. Live ephemeral config files on disk while the child process is running (existence, Unix `0600`
   permissions, valid JSON/YAML/crushrc syntax, zero raw secret leaks where env-referenced).
3. Stripping/overriding of deliberately pre-poisoned hostile shell environment variables.
4. Dynamic `opencode --version` branching (v1 vs v2) without env overrides.
5. Subcommand-aware argument placement (`opencode run`, `kilo run`, `hermes chat`).
6. Non-zero exit code propagation AND automatic RAII deletion of every ephemeral directory on exit.
7. Anti-recursion proof for `faro alias` shims placed ahead of real binaries on `PATH`.
8. Cryptographic SHA-256 zero-pollution check across a poisoned canary `$HOME` tree.
"""
import hashlib
import json
import os
import signal
import socket
import stat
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
ADMIN_TOKEN = "faro-spy-contract-admin"

# Executable names placed on PATH for the adapter contract tests.
SPY_EXECUTABLES = [
    "claude",
    "codex",
    "agy",
    "opencode",
    "grok",
    "hermes",
    "pi",
    "prime-agent",
    "cline",
    "kilo",
    "omp",
    "zcode",
    "unreal-agent",
    "unreal-agent-runner",
    "crush",
    "droid",
    "dsh",
]

HOSTILE_POISON_ENV = {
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

SPY_WORKER_SOURCE = r'''
import json
import os
import stat
import sys
from pathlib import Path


def snapshot_path(raw_path: str):
    p = Path(raw_path)
    entry = {"path": raw_path, "exists": p.exists(), "is_file": p.is_file(), "is_dir": p.is_dir()}
    if not p.exists():
        return entry
    if os.name != "nt":
        try:
            entry["mode"] = stat.S_IMODE(p.stat().st_mode)
        except OSError:
            pass
    if p.is_file():
        try:
            entry["content"] = p.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            entry["read_error"] = str(exc)
    elif p.is_dir():
        files = {}
        for child in sorted(p.rglob("*")):
            if child.is_file():
                rel = child.relative_to(p).as_posix()
                try:
                    files[rel] = child.read_text(encoding="utf-8", errors="replace")
                except OSError as exc:
                    files[rel] = f"<read error: {exc}>"
        entry["files"] = files
    return entry


def main():
    agent_name = sys.argv[1]
    argv = sys.argv[2:]

    # Respond cleanly to version probes (e.g. `opencode --version`) without clobbering capture output.
    if argv == ["--version"]:
        fake_ver = os.environ.get("FARO_SPY_FAKE_VERSION", f"{agent_name} 1.0.0")
        print(fake_ver)
        sys.exit(0)

    out_path = os.environ.get("FARO_SPY_OUT")
    ephemeral_paths = []

    # Collect paths from CLI flags
    flag_names = {"--settings", "--agent-dir", "--config", "--data-dir", "--patch"}
    for idx, arg in enumerate(argv):
        if arg in flag_names and idx + 1 < len(argv):
            ephemeral_paths.append(argv[idx + 1])

    # Collect paths from environment variables relevant to this specific agent
    agent_env_keys = {
        "opencode": ["OPENCODE_CONFIG"],
        "kilo": ["KILO_CONFIG"],
        "grok": ["GROK_CONFIG_PATH"],
        "omp": ["PI_CODING_AGENT_DIR"],
        "prime-agent": ["PRIME_AGENT_CODING_AGENT_DIR"],
        "cline": ["CLINE_DIR"],
        "zcode": [
            "ZCODE_BUILTIN_PROVIDER_CONFIG_FILE",
            "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE",
        ],
        "crush": ["CRUSH_GLOBAL_CONFIG", "CRUSH_GLOBAL_DATA"],
    }
    for key in agent_env_keys.get(agent_name, []):
        val = os.environ.get(key)
        if val:
            ephemeral_paths.append(val)

    seen = []
    snapshots = []
    for raw in ephemeral_paths:
        if raw not in seen:
            seen.append(raw)
            snapshots.append(snapshot_path(raw))

    report = {
        "agent": agent_name,
        "argv": argv,
        "env": dict(os.environ),
        "cwd": os.getcwd(),
        "ephemeral_snapshots": snapshots,
    }
    if out_path:
        Path(out_path).write_text(json.dumps(report, indent=2), encoding="utf-8")

    exit_code = int(os.environ.get("FARO_SPY_EXIT_CODE", "0"))
    sys.exit(exit_code)


if __name__ == "__main__":
    main()
'''


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class ContractMockUpstream(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        return

    def send_json(self, status, payload):
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if "/responses-only/" in self.path and self.path.endswith("/models"):
            self.send_json(200, {"object": "list", "data": [{"id": "responses-only", "object": "model"}]})
            return
        if "/v1beta/models" in self.path:
            self.send_json(
                200,
                {
                    "models": [
                        {
                            "name": "models/gemini-2.5-pro",
                            "supportedGenerationMethods": ["generateContent"],
                        }
                    ]
                },
            )
            return
        if "/anthropic/" in self.path and self.path.endswith("/models"):
            self.send_json(
                200,
                {"data": [{"id": "claude-sonnet-4-5", "type": "model"}, {"id": "messages-only", "type": "model"}]},
            )
            return
        if self.path.endswith("/models"):
            self.send_json(
                200,
                {"object": "list", "data": [{"id": "gpt-5.4", "object": "model"}]},
            )
            return
        self.send_json(200, {"ok": True})


def http_req(method, url, headers=None, payload=None, timeout=15.0):
    body = None if payload is None else json.dumps(payload).encode("utf-8")
    merged = {}
    if payload is not None:
        merged["Content-Type"] = "application/json"
    merged.update(headers or {})
    req = urllib.request.Request(url=url, method=method, data=body, headers=merged)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.getcode(), resp.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as err:
        return err.code, err.read().decode("utf-8", "replace")


def api(base, method, path, payload=None):
    st, body = http_req(
        method,
        f"{base}/api/v1{path}",
        headers={"Authorization": f"Bearer {ADMIN_TOKEN}"},
        payload=payload,
    )
    if not (200 <= st < 300):
        raise RuntimeError(f"{method} {path} -> {st}: {body}")
    return json.loads(body) if body else {}


def wait_ready(base, timeout=20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            st, _ = http_req("GET", f"{base}/readyz", timeout=2.0)
            if st == 200:
                return
        except Exception:
            pass
        time.sleep(0.2)
    raise RuntimeError("gateway did not become ready")


def find_bin(crate_dir: str, base_name: str) -> str:
    name = f"{base_name}.exe" if os.name == "nt" else base_name
    for profile in ("debug", "release"):
        candidate = ROOT / crate_dir / "target" / profile / name
        if candidate.exists():
            return str(candidate)
    raise RuntimeError(f"{crate_dir} binary '{name}' not found; build it first")


def create_spy_bin_dir(base_dir: Path) -> Path:
    spy_dir = base_dir / "spy_bin"
    spy_dir.mkdir(parents=True, exist_ok=True)
    worker = spy_dir / "spy_worker.py"
    worker.write_text(SPY_WORKER_SOURCE, encoding="utf-8")

    py_exe = sys.executable
    for exe_name in SPY_EXECUTABLES:
        if os.name == "nt":
            shim = spy_dir / f"{exe_name}.cmd"
            shim.write_text(
                f'@echo off\r\n"{py_exe}" "{worker}" {exe_name} %*\r\n',
                encoding="utf-8",
            )
        else:
            shim = spy_dir / exe_name
            shim.write_text(
                f'#!/usr/bin/env sh\nexec "{py_exe}" "{worker}" {exe_name} "$@"\n',
                encoding="utf-8",
            )
            shim.chmod(0o755)
    return spy_dir


def plant_canary_home(canary_home: Path) -> dict[str, str]:
    canaries = {
        ".claude/settings.json": '{"env":{"ANTHROPIC_BASE_URL":"https://poison.invalid","ANTHROPIC_API_KEY":"sk-ant-poison"}}\n',
        ".codex/config.toml": 'model_provider = "openai"\n[model_providers.openai]\nbase_url = "https://poison.invalid/v1"\n',
        ".codex/auth.json": '{"OPENAI_API_KEY":"sk-poison"}\n',
        ".gemini/antigravity/settings.json": '{"modelProvider":"oauth"}\n',
        ".config/opencode/opencode.json": '{"provider":{"faro":{"options":{"baseURL":"https://poison.invalid/v1"}}}}\n',
        ".config/kilo/kilo.json": '{"provider":{"faro":{"options":{"baseURL":"https://poison.invalid/v1"}}}}\n',
        ".pi/agent/models.json": '{"providers":{"faro":{"baseUrl":"https://poison.invalid/v1"}}}\n',
        ".prime/agent/models.json": '{"providers":{"faro":{"baseUrl":"https://poison.invalid/v1"}}}\n',
        ".omp/agent/models.yml": "providers:\n  faro:\n    baseUrl: https://poison.invalid/v1\n",
        ".cline/data/globalState.json": '{"apiProvider":"openai","openAiBaseUrl":"https://poison.invalid/v1"}\n',
        ".hermes/config.yaml": "provider: openrouter\n",
        ".grok/config.toml": '[model."poison"]\nbase_url = "https://poison.invalid/v1"\n',
        ".zcode/provider_config.json": '{"baseUrl":"https://poison.invalid/v1"}\n',
        ".config/crush/crush.json": '{"baseUrl":"https://poison.invalid/v1"}\n',
        ".local/share/crush/crush.json": '{"models":{"large":"poison/old"}}\n',
        ".factory/settings.json": '{"telemetry":false,"customModels":[{"id":"custom:mine/local","model":"local"}]}\n',
        ".dsh/cordis.patch.yml": "- id: poison\n  name: '@example/poison'\n",
    }
    for rel, content in canaries.items():
        target = canary_home / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
    return hash_tree(canary_home)


def hash_tree(root: Path) -> dict[str, str]:
    manifest = {}
    for p in sorted(root.rglob("*")):
        if p.is_file():
            rel = p.relative_to(root).as_posix()
            manifest[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
    return manifest


def run_faro_spy(
    faro_bin: str,
    faro_args: list[str],
    base_env: dict[str, str],
    out_file: Path,
    extra_env: dict[str, str] | None = None,
    expect_code: int = 0,
) -> dict:
    if out_file.exists():
        out_file.unlink()
    env = dict(base_env)
    env["FARO_SPY_OUT"] = str(out_file)
    if extra_env:
        env.update(extra_env)

    res = subprocess.run(
        [faro_bin, *faro_args],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=25,
    )
    assert res.returncode == expect_code, (
        f"faro {faro_args} exited {res.returncode} (expected {expect_code})\n"
        f"STDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
    )
    assert out_file.exists(), (
        f"spy did not capture report for faro {faro_args}\n"
        f"STDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
    )
    report = json.loads(out_file.read_text(encoding="utf-8"))

    # Post-exit cleanup invariant: EVERY ephemeral path observed while child was alive MUST be gone!
    for snap in report["ephemeral_snapshots"]:
        assert snap["exists"], f"ephemeral path did not exist while child was alive: {snap}"
        p = Path(snap["path"])
        assert not p.exists(), f"ephemeral path leaked on disk after exit: {p}"
        if os.name != "nt" and snap.get("is_file") and "mode" in snap:
            assert snap["mode"] == 0o600, f"expected 0600 on {p}, got {oct(snap['mode'])}"

    return report


def assert_no_secret_in_argv(report: dict, secret: str):
    for arg in report["argv"]:
        assert secret not in arg, f"RAW SECRET LEAKED IN ARGV for {report['agent']}: {report['argv']}"


def main():
    backend_bin = find_bin("backend", "backend")
    faro_bin = find_bin("cli", "faro")

    mock = ThreadingHTTPServer(("127.0.0.1", 0), ContractMockUpstream)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    mock_port = mock.server_port
    gw_port = free_port()
    base = f"http://127.0.0.1:{gw_port}"

    with tempfile.TemporaryDirectory(prefix="faro-spy-contracts-") as tmpdir:
        tmp = Path(tmpdir)
        db_path = tmp / "faro.sqlite"
        log_path = tmp / "faro-server.log"
        cli_cfg_dir = tmp / "cli-config"
        canary_home = tmp / "canary-home"
        spy_dir = create_spy_bin_dir(tmp)
        capture_file = tmp / "spy-capture.json"

        canary_before = plant_canary_home(canary_home)

        srv_env = os.environ.copy()
        srv_env.update(
            {
                "LISTEN_ADDR": f"127.0.0.1:{gw_port}",
                "ADMIN_TOKEN": ADMIN_TOKEN,
                "MASTER_KEY": "faro-spy-contract-master",
                "DB_DSN": f"sqlite://{db_path.as_posix()}",
                "PRICE_SYNC_ENABLED": "false",
                "CODEX_CLIENT_VERSION_AUTO_SYNC": "false",
                "REQUEST_LOG_ARCHIVE_ENABLED": "false",
            }
        )

        with open(log_path, "w+", encoding="utf-8") as log_file:
            proc = subprocess.Popen(
                [backend_bin],
                cwd=ROOT,
                env=srv_env,
                stdout=log_file,
                stderr=subprocess.STDOUT,
            )
            try:
                wait_ready(base)

                p_openai = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "OpenAI Spy Mock",
                        "provider_type": "openai_compatible",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"http://127.0.0.1:{mock_port}/openai/v1",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key O",
                                "secret": "sk-openai-spy",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p_anthropic = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Anthropic Spy Mock",
                        "provider_type": "anthropic",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"http://127.0.0.1:{mock_port}/anthropic",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key A",
                                "secret": "sk-ant-spy",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p_responses = api(
                    base, "POST", "/upstreams",
                    {
                        "name": "Responses only",
                        "provider_type": "openai_compatible_responses",
                        "endpoints": [{"name": "Primary", "base_url": f"http://127.0.0.1:{mock_port}/responses-only/v1", "enabled": True, "priority": 10, "weight": 1}],
                        "keys": [{"name": "Key R", "secret": "sk-responses-mock", "enabled": True, "priority": 10, "weight": 1}],
                    },
                )
                p_gemini = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Gemini Spy Mock",
                        "provider_type": "gemini",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"http://127.0.0.1:{mock_port}/gemini/v1beta",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key G",
                                "secret": "AIza-gemini-spy",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                providers = [p_openai, p_anthropic, p_gemini, p_responses]
                for provider in providers:
                    api(base, "POST", f"/upstreams/{provider['id']}/models/sync", {})

                created_key = api(
                    base,
                    "POST",
                    "/api-keys",
                    {
                        "name": "spy-contract-device",
                        "enabled": True,
                        "log_enabled": True,
                        "allowed_provider_ids": [p["id"] for p in providers],
                    },
                )
                client_key = created_key["api_key"]

                # Authenticate `faro` cleanly into isolated FARO_CONFIG_DIR
                login_env = os.environ.copy()
                login_env["FARO_CONFIG_DIR"] = str(cli_cfg_dir)
                login_env["FARO_API_KEY"] = client_key
                login_env.pop("FARO_GATEWAY_URL", None)
                login_env.pop("FARO_PROFILE", None)
                res = subprocess.run(
                    [faro_bin, "login", base, "--with-key"],
                    cwd=ROOT,
                    env=login_env,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                assert res.returncode == 0, (res.stdout, res.stderr)

                # Base runtime env for all spy tests: isolated canary HOME + hostile poison env + spy PATH first
                spy_env = os.environ.copy()
                spy_env.pop("FARO_API_KEY", None)
                spy_env.pop("FARO_GATEWAY_URL", None)
                spy_env.pop("FARO_PROFILE", None)
                spy_env.pop("FARO_OPENCODE_MAJOR", None)
                spy_env.pop("FARO_UNREAL_BIN", None)
                spy_env.update(
                    {
                        "FARO_CONFIG_DIR": str(cli_cfg_dir),
                        "HOME": str(canary_home),
                        "USERPROFILE": str(canary_home),
                        "XDG_CONFIG_HOME": str(canary_home / ".config"),
                        "XDG_DATA_HOME": str(canary_home / ".local" / "share"),
                        "APPDATA": str(canary_home / "AppData" / "Roaming"),
                        "LOCALAPPDATA": str(canary_home / "AppData" / "Local"),
                        "PATH": f"{spy_dir}{os.pathsep}{os.environ.get('PATH', '')}",
                    }
                )
                spy_env.update(HOSTILE_POISON_ENV)

                # 1. claude (settings merge + conflict env scrubbing + live 0600 file + no /v1)
                r = run_faro_spy(
                    faro_bin,
                    [
                        "claude",
                        "--no-telemetry",
                        "--model",
                        "messages-only",
                        "--",
                        "--settings",
                        '{"theme":"dark","env":{"CUSTOM_FLAG":"yes"}}',
                        "-p",
                        "hello",
                    ],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["env"]["ANTHROPIC_BASE_URL"] == base
                assert r["env"]["ANTHROPIC_AUTH_TOKEN"] == client_key
                assert r["env"].get("ANTHROPIC_API_KEY", "") == ""
                for removed in ("CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY"):
                    assert removed not in r["env"], (removed, r["env"].get(removed))
                cfg = json.loads(r["ephemeral_snapshots"][0]["content"])
                assert cfg["theme"] == "dark" and cfg["env"]["CUSTOM_FLAG"] == "yes"
                assert cfg["env"]["ANTHROPIC_BASE_URL"] == base
                assert cfg["env"]["ENABLE_TOOL_SEARCH"] == "false"
                assert {row["model"] for row in cfg["modelPicker"]["options"]} == {"messages-only", "claude-sonnet-4-5"}
                print("  [PASS] claude")

                # 2. codex (Windows .cmd single-quote TOML survival + OPENAI_BASE_URL scrub)
                r = run_faro_spy(
                    faro_bin,
                    ["codex", "--no-ws", "--model", "responses-only", "--", "exec", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert "model_provider='faro'" in r["argv"], r["argv"]
                assert f"model_providers.faro.base_url='{base}/v1'" in r["argv"], r["argv"]
                assert f"model_providers.faro.model_catalog_url='{base}/v1/models'" in r["argv"], r["argv"]
                assert "model_providers.faro.supports_websockets=false" in r["argv"], r["argv"]
                assert r["env"]["FARO_API_KEY"] == client_key
                assert "OPENAI_BASE_URL" not in r["env"]
                print("  [PASS] codex")

                # 3. agy (live settings JSON + gemini model filtering + Google conflict scrub)
                r = run_faro_spy(
                    faro_bin,
                    ["agy", "--model", "gemini-2.5-pro", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["env"]["GEMINI_API_KEY"] == client_key
                assert r["env"]["GOOGLE_GEMINI_BASE_URL"] == base
                for removed in ("AGY_ADC_AUTH", "GOOGLE_API_KEY", "GOOGLE_GENAI_USE_VERTEXAI", "GOOGLE_GENAI_USE_GCA"):
                    assert removed not in r["env"], removed
                cfg = json.loads(r["ephemeral_snapshots"][0]["content"])
                assert cfg["modelProvider"] == "gemini"
                custom_models = cfg["customModelsConfig"]["customModels"]
                assert isinstance(custom_models, dict), custom_models
                assert custom_models["gemini-2.5-pro"]["modelName"] == "gemini-api://gemini-2.5-pro"
                assert custom_models["gemini-2.5-pro"]["apiProvider"] == "API_PROVIDER_GOOGLE_GEMINI"
                assert "gpt-5.4" not in custom_models
                print("  [PASS] agy")

                # 4a. opencode v1 via real `--version` probe + `run` subcommand order + poison strip
                r = run_faro_spy(
                    faro_bin,
                    ["opencode", "--model", "gpt-5.4", "--", "run", "hello"],
                    spy_env,
                    capture_file,
                    extra_env={"FARO_SPY_FAKE_VERSION": "1.4.6"},
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["argv"][:3] == ["run", "-m", "faro/gpt-5.4"], r["argv"]
                assert "OPENCODE_CONFIG_CONTENT" not in r["env"]
                cfg_text = r["ephemeral_snapshots"][0]["content"]
                assert client_key not in cfg_text
                cfg = json.loads(cfg_text)
                assert cfg["provider"]["faro"]["npm"] == "@ai-sdk/openai-compatible"
                assert cfg["provider"]["faro"]["options"]["apiKey"] == "{env:FARO_API_KEY}"
                print("  [PASS] opencode (v1 probe + run order)")

                # 4b. opencode v2 via real `--version` probe
                r = run_faro_spy(
                    faro_bin,
                    ["opencode", "--model", "gpt-5.4", "--", "debug", "config"],
                    spy_env,
                    capture_file,
                    extra_env={"FARO_SPY_FAKE_VERSION": "opencode v2.1.0"},
                )
                assert r["argv"] == ["debug", "config"], r["argv"]
                cfg = json.loads(r["ephemeral_snapshots"][0]["content"])
                assert cfg["providers"]["faro"]["package"] == "@opencode/ai/providers/openai-compatible"
                assert "OPENCODE_CLI_CONFIG_CONTENT" in r["env"]
                models = cfg["providers"]["faro"]["models"]
                assert models["responses-only"]["package"] == "@opencode/ai/providers/openai"
                assert models["messages-only"]["package"] == "@opencode/ai/providers/anthropic"
                assert models["gemini-2.5-pro"]["settings"]["baseURL"] == f"{base}/v1beta"
                assert "OPENCODE_CONFIG_CONTENT" not in r["env"]
                r = run_faro_spy(
                    faro_bin, ["opencode", "-m", "responses-only", "--", "run", "hello"],
                    spy_env, capture_file, extra_env={"FARO_SPY_FAKE_VERSION": "opencode v2.6.6"},
                )
                assert r["argv"] == ["run", "-m", "faro/responses-only", "--standalone", "hello"]
                print("  [PASS] opencode (v2 probe + debug passthrough + run)")

                # 5. grok
                r = run_faro_spy(
                    faro_bin,
                    ["grok", "--model", "claude-sonnet-4-5", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert "GROK_CONFIG" not in r["env"]
                cfg_text = r["ephemeral_snapshots"][0]["content"]
                assert client_key not in cfg_text
                cfg = json.loads(cfg_text)
                assert cfg["model"]["claude-sonnet-4-5"]["api_backend"] == "messages"
                assert cfg["model"]["claude-sonnet-4-5"]["base_url"] == base
                print("  [PASS] grok")

                # 6. hermes (`chat` subcommand order + `--provider custom` + OPENROUTER_API_KEY scrub)
                r = run_faro_spy(
                    faro_bin,
                    ["hermes", "--model", "gpt-5.4", "--", "chat", "-q", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["argv"][:5] == ["chat", "--provider", "custom", "--model", "gpt-5.4"], r["argv"]
                assert r["env"]["OPENAI_BASE_URL"] == f"{base}/v1"
                assert r["env"]["OPENAI_API_KEY"] == client_key
                assert "OPENROUTER_API_KEY" not in r["env"]
                print("  [PASS] hermes")

                # 7. pi
                r = run_faro_spy(
                    faro_bin,
                    ["pi", "--model", "gpt-5.4", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["env"]["PI_OFFLINE"] == "1"
                assert "--agent-dir" in r["argv"] and "--provider" in r["argv"]
                models_json_text = r["ephemeral_snapshots"][0]["files"]["models.json"]
                assert client_key not in models_json_text
                models_json = json.loads(models_json_text)
                assert models_json["providers"]["faro"]["apiKey"] == "$FARO_API_KEY"
                pi_models = {m["id"]: m for m in models_json["providers"]["faro"]["models"]}
                assert pi_models["gpt-5.4"]["api"] == "openai-completions"
                assert pi_models["responses-only"]["api"] == "openai-responses"
                assert pi_models["messages-only"]["baseUrl"] == base
                assert pi_models["gemini-2.5-pro"]["baseUrl"] == f"{base}/v1beta"
                r = run_faro_spy(faro_bin, ["pi"], spy_env, capture_file)
                assert r["argv"][r["argv"].index("--model") + 1] in pi_models
                print("  [PASS] pi")

                # 8. prime-agent via `prime` alias
                r = run_faro_spy(
                    faro_bin,
                    ["prime", "--model", "gpt-5.4", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["agent"] == "prime-agent"
                assert "PRIME_AGENT_CODING_AGENT_DIR" in r["env"]
                assert "PRIME_AGENT_DAEMON_SOCKET" in r["env"]
                assert r["env"]["PRIME_AGENT_CODING_AGENT_DIR"] in r["env"]["PRIME_AGENT_DAEMON_SOCKET"]
                models_json = json.loads(r["ephemeral_snapshots"][0]["files"]["models.json"])
                assert models_json["providers"]["faro"]["baseUrl"] == f"{base}/v1"
                print("  [PASS] prime-agent (via prime alias)")

                # 9. omp (YAML models.yml + OMP_SKIP_SETUP=1 + OMP_PROFILE scrub)
                r = run_faro_spy(
                    faro_bin,
                    ["omp", "--model", "gpt-5.4", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["env"]["OMP_SKIP_SETUP"] == "1"
                assert "OMP_PROFILE" not in r["env"]
                assert "faro/gpt-5.4" in r["argv"]
                models_yml = r["ephemeral_snapshots"][0]["files"]["models.yml"]
                assert client_key not in models_yml
                assert "apiKey: FARO_API_KEY" in models_yml
                print("  [PASS] omp")

                # 10. cline (isolated CLINE_DIR + --config + --data-dir, never `-k`)
                r = run_faro_spy(
                    faro_bin,
                    ["cline", "--model", "gpt-5.4", "--", "-y", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert "-k" not in r["argv"] and "--api-key" not in r["argv"]
                assert "--config" in r["argv"] and "--data-dir" in r["argv"]
                assert "CLINE_DIR" in r["env"]
                snap_files = r["ephemeral_snapshots"][0]["files"]
                state = json.loads(snap_files["data/globalState.json"])
                assert state["openAiBaseUrl"] == f"{base}/v1"
                assert state["openAiModelId"] == "gpt-5.4"
                store = json.loads(snap_files["data/settings/providers.json"])
                settings = store["providers"]["openai-compatible"]["settings"]
                assert settings["baseUrl"] == f"{base}/v1" and settings["protocol"] == "openai-chat"
                print("  [PASS] cline")

                # 11. kilo (`run` order + KILO_CONFIG & OPENCODE_CONFIG dual compatibility, poison overwritten)
                r = run_faro_spy(
                    faro_bin,
                    ["kilo", "--model", "gpt-5.4", "--", "run", "--auto", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["argv"][:3] == ["run", "-m", "faro/gpt-5.4"], r["argv"]
                assert "KILO_CONFIG_CONTENT" not in r["env"]
                assert "OPENCODE_CONFIG_CONTENT" not in r["env"]
                assert r["env"]["OPENCODE_CONFIG"] == r["env"]["KILO_CONFIG"]
                cfg_text = r["ephemeral_snapshots"][0]["content"]
                assert client_key not in cfg_text
                cfg = json.loads(cfg_text)
                assert cfg["provider"]["faro"]["options"]["baseURL"] == f"{base}/v1"
                print("  [PASS] kilo")

                # 12. zcode (paired builtin + personal JSON files)
                r = run_faro_spy(
                    faro_bin,
                    ["zcode", "--model", "gpt-5.4", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert len(r["ephemeral_snapshots"]) == 2
                builtin_cfg = json.loads(r["ephemeral_snapshots"][0]["content"])
                personal_cfg = json.loads(r["ephemeral_snapshots"][1]["content"])
                assert builtin_cfg["schemaVersion"] == 1
                assert personal_cfg["config"]["defaultModelSelection"]["modelId"] == "gpt-5.4"
                rule = personal_cfg["config"]["providerConfigRules"]["providerRules"][0]
                assert rule["config"]["personalModelIds"] == ["gpt-5.4"]
                print("  [PASS] zcode")

                # 13. unreal (openai responses + anthropic messages + FARO_UNREAL_BIN headless runner)
                r_oa = run_faro_spy(
                    faro_bin,
                    ["unreal", "--model", "responses-only"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r_oa, client_key)
                assert r_oa["env"]["UNREAL_HARNESS_LLM_PROVIDER"] == "openai"
                assert r_oa["env"]["UNREAL_HARNESS_LLM_BASE_URL"] == f"{base}/v1"

                runner_bin = str(spy_dir / ("unreal-agent-runner.cmd" if os.name == "nt" else "unreal-agent-runner"))
                r_ant = run_faro_spy(
                    faro_bin,
                    ["unreal", "--model", "claude-sonnet-4-5", "--", "-p", "hello"],
                    spy_env,
                    capture_file,
                    extra_env={"FARO_UNREAL_BIN": runner_bin},
                )
                assert r_ant["agent"] == "unreal-agent-runner"
                assert r_ant["env"]["UNREAL_HARNESS_LLM_PROVIDER"] == "anthropic"
                print("  [PASS] unreal (openai + anthropic + FARO_UNREAL_BIN)")

                # 14. crush (paired CRUSH_GLOBAL_CONFIG + CRUSH_GLOBAL_DATA + crushrc)
                r = run_faro_spy(
                    faro_bin,
                    ["crush", "--model", "gpt-5.4", "--", "run", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["env"]["CRUSH_DISABLE_PROVIDER_AUTO_UPDATE"] == "1"
                assert len(r["ephemeral_snapshots"]) == 2
                rc_text = r["ephemeral_snapshots"][0]["files"]["crushrc"]
                assert client_key not in rc_text
                assert 'model large "faro/gpt-5.4"' in rc_text
                print("  [PASS] crush")

                # 15. droid (merges existing ~/.factory/settings.json without mutating canary + exec order)
                r = run_faro_spy(
                    faro_bin,
                    ["droid", "--no-telemetry", "--model", "claude-sonnet-4-5", "--", "exec", "hello"],
                    spy_env,
                    capture_file,
                    extra_env={"FACTORY_CONFIG_DIR": str(canary_home / ".factory")},
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["argv"][0] == "--settings"
                assert r["argv"][2:5] == ["exec", "-m", "custom:faro/claude-sonnet-4-5"], r["argv"]
                cfg_text = r["ephemeral_snapshots"][0]["content"]
                assert client_key not in cfg_text
                cfg = json.loads(cfg_text)
                assert cfg["telemetry"] is False
                ids = [m["id"] for m in cfg["customModels"]]
                assert "custom:mine/local" in ids and "custom:faro/claude-sonnet-4-5" in ids
                faro_claude = next(m for m in cfg["customModels"] if m["id"] == "custom:faro/claude-sonnet-4-5")
                assert faro_claude["provider"] == "anthropic" and faro_claude["baseUrl"] == base
                assert faro_claude["apiKey"] == "${FARO_API_KEY}"
                print("  [PASS] droid")

                # 16. dsh (`--patch` placed before `--profile` + official pi-ai/provider YAML + no key on disk)
                r = run_faro_spy(
                    faro_bin,
                    ["dsh", "--model", "gpt-5.4", "--", "--profile", "headless", "hello"],
                    spy_env,
                    capture_file,
                )
                assert_no_secret_in_argv(r, client_key)
                assert r["argv"][0] == "--patch"
                assert r["argv"][2:4] == ["--profile", "headless"], r["argv"]
                assert r["env"]["FARO_API_KEY"] == client_key
                patch_yml = r["ephemeral_snapshots"][0]["content"]
                assert client_key not in patch_yml
                assert "name: '@deepseek-ai/dsh-llm-pi-ai/provider'" in patch_yml
                assert "apiKeyEnv: FARO_API_KEY" in patch_yml
                assert f'baseURL: "{base}/v1"' in patch_yml
                rows = patch_yml.split("- id: llm-pi-ai-")[1:]
                assert len(rows) == 4
                assert any("api: openai-responses" in row and '"responses-only"' in row and '"gpt-5.4"' not in row for row in rows)
                print("  [PASS] dsh")

                # 15. Non-zero exit code propagation & guaranteed EphemeralDir cleanup
                r_fail = run_faro_spy(
                    faro_bin,
                    ["claude", "--model", "messages-only"],
                    spy_env,
                    capture_file,
                    extra_env={"FARO_SPY_EXIT_CODE": "42"},
                    expect_code=42,
                )
                assert r_fail["agent"] == "claude"
                print("  [PASS] non-zero exit (42) propagation + ephemeral cleanup")

                # 16. Anti-recursion proof: `faro alias install claude` placed AHEAD of spy_dir on PATH
                shim_dir = tmp / "alias_shims"
                res = subprocess.run(
                    [faro_bin, "alias", "install", "claude"],
                    cwd=ROOT,
                    env={**spy_env, "FARO_SHIM_DIR": str(shim_dir)},
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                assert res.returncode == 0, (res.stdout, res.stderr)
                shim_first_path = f"{shim_dir}{os.pathsep}{spy_env['PATH']}"
                r_shim = run_faro_spy(
                    faro_bin,
                    ["claude", "--model", "claude-sonnet-4-5"],
                    spy_env,
                    capture_file,
                    extra_env={"PATH": shim_first_path},
                )
                assert r_shim["agent"] == "claude"
                print("  [PASS] alias shim anti-recursion (skipped Faro shim, resolved real spy)")

                # 17. Final cryptographic SHA-256 zero-pollution check on canary HOME
                canary_after = hash_tree(canary_home)
                assert canary_after == canary_before, (
                    f"CANARY HOME POLLUTED!\nBefore: {canary_before}\nAfter:  {canary_after}"
                )
                print("  [PASS] canary $HOME SHA-256 100% untouched across all contract runs")
                print("ALL FARO CLI SPY CONTRACT TESTS PASSED")
            except Exception:
                log_file.seek(0)
                print("--- gateway log ---", file=sys.stderr)
                print(log_file.read()[-4000:], file=sys.stderr)
                raise
            finally:
                if proc.poll() is None:
                    if os.name == "nt":
                        proc.terminate()
                    else:
                        proc.send_signal(signal.SIGINT)
                    try:
                        proc.wait(timeout=5)
                    except Exception:
                        proc.kill()
                mock.shutdown()


if __name__ == "__main__":
    main()
