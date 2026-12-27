#!/usr/bin/env python3
"""End-to-end regression testing the compiled Rust `faro` CLI against a real compiled Faro gateway.

Verifies:
1. `faro login <gateway> --with-key` authenticates against `/v1/faro/bootstrap` and persists profile.
2. `faro auth status --json`, `faro auth token`, `faro models --json`, `faro models --protocol gemini --json`,
   and `faro doctor` all work cleanly against the live gateway.
3. `faro claude|codex|agy|opencode --dry-run` produce zero-file-edit plans, redact API keys,
   support OpenCode v1/v2 schema switching, and clean up ephemeral dirs on exit.
4. `faro run -- python ...` executes a real child process that calls `POST /v1/chat/completions`
   through Faro using only the env vars injected by `faro` and receives 200 OK.
5. `faro logout` removes stored credentials cleanly.
"""
import json
import os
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
ADMIN_TOKEN = "faro-cli-e2e-admin"


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class CliMockUpstream(BaseHTTPRequestHandler):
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
            self.send_json(200, {"data": [{"id": "messages-only", "type": "model"}]})
            return
        if self.path.endswith("/models"):
            self.send_json(
                200,
                {
                    "object": "list",
                    "data": [{"id": "gpt-5.4", "object": "model"}],
                },
            )
            return
        self.send_json(200, {"ok": True})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or "0")
        body = self.rfile.read(length) if length else b""
        payload = json.loads(body.decode("utf-8")) if body else {}
        model = payload.get("model", "gpt-5.4")
        self.send_json(
            200,
            {
                "id": "chatcmpl-faro-cli",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": model,
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": f"faro-cli-ok:{model}"},
                    }
                ],
                "usage": {"prompt_tokens": 5, "completion_tokens": 5, "total_tokens": 10},
            },
        )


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


def find_bin(crate_dir, base_name):
    name = f"{base_name}.exe" if os.name == "nt" else base_name
    for profile in ("debug", "release"):
        candidate = ROOT / crate_dir / "target" / profile / name
        if candidate.exists():
            return str(candidate)
    raise RuntimeError(f"{crate_dir} binary '{name}' not found; build it first")


def run_cli(faro_bin, args, env):
    res = subprocess.run(
        [faro_bin, *args],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=20,
    )
    return res


def main():
    backend_bin = find_bin("backend", "backend")
    faro_bin = find_bin("cli", "faro")

    mock = ThreadingHTTPServer(("127.0.0.1", 0), CliMockUpstream)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    mock_port = mock.server_port
    gw_port = free_port()
    base = f"http://127.0.0.1:{gw_port}"

    with tempfile.TemporaryDirectory(prefix="faro-cli-e2e-") as tmpdir:
        tmp = Path(tmpdir)
        db_path = tmp / "faro.sqlite"
        log_path = tmp / "faro-server.log"
        cli_cfg_dir = tmp / "cli-config"

        srv_env = os.environ.copy()
        srv_env.update(
            {
                "LISTEN_ADDR": f"127.0.0.1:{gw_port}",
                "ADMIN_TOKEN": ADMIN_TOKEN,
                "MASTER_KEY": "faro-cli-e2e-master",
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
                        "name": "OpenAI Mock",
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
                                "name": "Key 1",
                                "secret": "sk-openai-1111",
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
                p_anthropic = api(
                    base, "POST", "/upstreams",
                    {
                        "name": "Messages only",
                        "provider_type": "anthropic",
                        "endpoints": [{"name": "Primary", "base_url": f"http://127.0.0.1:{mock_port}/anthropic", "enabled": True, "priority": 10, "weight": 1}],
                        "keys": [{"name": "Key A", "secret": "sk-messages-mock", "enabled": True, "priority": 10, "weight": 1}],
                    },
                )
                p_gemini = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Gemini Mock",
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
                                "secret": "AIza-gemini-mock",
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
                        "name": "e2e-cli-device",
                        "enabled": True,
                        "log_enabled": True,
                        "allowed_provider_ids": [p["id"] for p in providers],
                    },
                )
                client_key = created_key["api_key"]

                cli_env = os.environ.copy()
                cli_env["FARO_CONFIG_DIR"] = str(cli_cfg_dir)
                cli_env.pop("FARO_API_KEY", None)
                cli_env.pop("FARO_GATEWAY_URL", None)
                cli_env.pop("FARO_PROFILE", None)

                # 1. `faro login <base> --with-key`
                login_env = dict(cli_env)
                login_env["FARO_API_KEY"] = client_key
                res = run_cli(faro_bin, ["login", base, "--with-key"], login_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                assert (cli_cfg_dir / "credentials.json").exists()

                # 2. `faro auth status --json` and `faro auth token`
                res = run_cli(faro_bin, ["auth", "status", "--json"], cli_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                status_json = json.loads(res.stdout)
                assert status_json["authenticated"] is True, status_json
                assert status_json["key"]["name"] == "e2e-cli-device", status_json
                assert status_json["model_count"] == 4, status_json

                res = run_cli(faro_bin, ["auth", "token"], cli_env)
                assert res.returncode == 0 and res.stdout == client_key, (res.stdout, res.stderr)

                # 3. `faro models` & `faro doctor`
                res = run_cli(faro_bin, ["models", "--protocol", "gemini", "--json"], cli_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                gemini_models = json.loads(res.stdout)
                assert [m["id"] for m in gemini_models] == ["gemini-2.5-pro"], gemini_models

                res = run_cli(faro_bin, ["doctor"], cli_env)
                assert res.returncode == 0 and "Bootstrap: ok" in res.stdout, (res.stdout, res.stderr)

                # 4. Dry-run checks for claude, codex, agy, opencode (v1 & v2)
                res = run_cli(
                    faro_bin,
                    ["claude", "--dry-run", "--model", "messages-only", "--", "-p", "hello"],
                    cli_env,
                )
                assert res.returncode == 0, (res.stdout, res.stderr)
                assert client_key not in res.stdout, "secret leaked in dry-run!"
                assert f'"ANTHROPIC_BASE_URL": "{base}"' in res.stdout, res.stdout
                assert '"ENABLE_TOOL_SEARCH": "false"' in res.stdout, res.stdout

                res = run_cli(
                    faro_bin,
                    ["codex", "--dry-run", "--model", "responses-only", "--no-ws"],
                    cli_env,
                )
                assert res.returncode == 0, (res.stdout, res.stderr)
                assert "model_provider='faro'" in res.stdout, res.stdout
                assert "model_providers.faro.supports_websockets=false" in res.stdout, res.stdout

                res = run_cli(
                    faro_bin,
                    ["agy", "--dry-run", "--model", "gemini-2.5-pro"],
                    cli_env,
                )
                assert res.returncode == 0, (res.stdout, res.stderr)
                assert '"modelProvider": "gemini"' in res.stdout, res.stdout
                assert '"modelName": "gemini-api://gemini-2.5-pro"' in res.stdout, res.stdout
                assert '"apiProvider": "API_PROVIDER_GOOGLE_GEMINI"' in res.stdout, res.stdout

                for major, expected_key in [("1", '"npm": "@ai-sdk/openai-compatible"'), ("2", '"package": "@opencode/ai/providers/openai-compatible"')]:
                    oc_env = dict(cli_env)
                    oc_env["FARO_OPENCODE_MAJOR"] = major
                    res = run_cli(
                        faro_bin,
                        ["opencode", "--dry-run", "--model", "gpt-5.4"],
                        oc_env,
                    )
                    assert res.returncode == 0, (major, res.stdout, res.stderr)
                    assert expected_key in res.stdout, (major, res.stdout)

                for agent in ("claude", "agy", "unreal"):
                    res = run_cli(faro_bin, [agent, "--dry-run", "--model", "gpt-5.4"], cli_env)
                    assert res.returncode != 0 and "chat_completions" in res.stderr, res.stderr

                # 4b. Dry-run checks for all 10 M3 adapters (including `prime` alias)
                m3_cases = [
                    (["grok", "--dry-run", "--model", "gpt-5.4"], ["GROK_CONFIG_PATH=", "Env unset: GROK_CONFIG"]),
                    (["hermes", "--dry-run", "--model", "gpt-5.4"], ["--provider", "custom", "Env unset: OPENROUTER_API_KEY"]),
                    (["pi", "--dry-run", "--model", "gpt-5.4"], ["--agent-dir", "--provider", "PI_OFFLINE=1"]),
                    (["prime-agent", "--dry-run", "--model", "gpt-5.4"], ["PRIME_AGENT_CODING_AGENT_DIR=", "PRIME_AGENT_DAEMON_SOCKET="]),
                    (["prime", "--dry-run", "--model", "gpt-5.4"], ["PRIME_AGENT_CODING_AGENT_DIR=", "PRIME_AGENT_DAEMON_SOCKET="]),
                    (["cline", "--dry-run", "--model", "gpt-5.4"], ["CLINE_DIR=", "--config", "--data-dir"]),
                    (["kilo", "--dry-run", "--model", "gpt-5.4"], ["KILO_CONFIG=", "faro/gpt-5.4"]),
                    (["omp", "--dry-run", "--model", "gpt-5.4"], ["OMP_SKIP_SETUP=1", "models.yml", "faro/gpt-5.4"]),
                    (["zcode", "--dry-run", "--model", "gpt-5.4"], ["ZCODE_BUILTIN_PROVIDER_CONFIG_FILE=", "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE=", "defaultModelSelection"]),
                    (["unreal", "--dry-run", "--model", "responses-only"], ["UNREAL_HARNESS_LLM_PROVIDER=openai", "UNREAL_HARNESS_LLM_MODEL=responses-only"]),
                    (["unreal", "--dry-run", "--model", "claude-sonnet-4-5"], ["UNREAL_HARNESS_LLM_PROVIDER=anthropic"]),
                    (["crush", "--dry-run", "--model", "gpt-5.4"], ["CRUSH_GLOBAL_CONFIG=", "CRUSH_GLOBAL_DATA=", "CRUSH_DISABLE_PROVIDER_AUTO_UPDATE=1"]),
                    (["droid", "--dry-run", "--model", "gpt-5.4"], ["--settings", "custom:faro/gpt-5.4", "${FARO_API_KEY}"]),
                    (["dsh", "--dry-run", "--model", "gpt-5.4", "--", "--profile", "web"], ["--patch", "@deepseek-ai/dsh-llm-pi-ai/provider", "apiKeyEnv: FARO_API_KEY"]),
                ]
                for cmd_args, expected_snippets in m3_cases:
                    res = run_cli(faro_bin, cmd_args, cli_env)
                    assert res.returncode == 0, (cmd_args, res.stdout, res.stderr)
                    assert client_key not in res.stdout, f"secret leaked in {cmd_args}!"
                    for snippet in expected_snippets:
                        assert snippet in res.stdout, (cmd_args, snippet, res.stdout)
                # Ensure Cline never passes `-k` directly on CLI
                cline_res = run_cli(faro_bin, ["cline", "--dry-run", "--model", "gpt-5.4"], cli_env)
                assert "\n  -k\n" not in cline_res.stdout, cline_res.stdout

                # 4c. Reversible `faro setup` & `faro reset` against isolated temp directories
                setup_env = dict(cli_env)
                codex_home = tmp / "fake-codex"
                claude_dir = tmp / "fake-claude"
                pi_dir = tmp / "fake-pi"
                factory_dir = tmp / "fake-factory"
                dsh_home = tmp / "fake-dsh"
                codex_home.mkdir()
                factory_dir.mkdir()
                dsh_home.mkdir()
                original_codex = b"# original comment\nmodel = \"o3\"\n"
                original_factory = b'{"telemetry":false,"customModels":[{"id":"custom:mine/m1","model":"m1"}]}\n'
                original_dsh = b"# user existing dsh patch\n- id: user-plugin\n  name: '@example/user'\n"
                (codex_home / "config.toml").write_bytes(original_codex)
                (factory_dir / "settings.json").write_bytes(original_factory)
                (dsh_home / "cordis.patch.yml").write_bytes(original_dsh)
                setup_env["CODEX_HOME"] = str(codex_home)
                setup_env["CLAUDE_CONFIG_DIR"] = str(claude_dir)
                setup_env["PI_CODING_AGENT_DIR"] = str(pi_dir)
                setup_env["FACTORY_CONFIG_DIR"] = str(factory_dir)
                setup_env["DSH_HOME"] = str(dsh_home)

                # A stale preference must not leave a receipt that later removes an unrelated file.
                res = run_cli(faro_bin, ["models", "claude", "responses-only"], setup_env)
                assert res.returncode == 0, res.stderr
                res = run_cli(faro_bin, ["setup", "claude"], setup_env)
                assert res.returncode != 0 and "no preferred Claude model" in res.stderr, res.stderr
                assert not (cli_cfg_dir / "receipts" / "claude.json").exists()
                assert not (claude_dir / "settings.json").exists()
                res = run_cli(faro_bin, ["models", "claude", "responses-only,messages-only"], setup_env)
                assert res.returncode == 0, res.stderr

                for target in ("codex", "claude", "pi", "droid", "dsh"):
                    res = run_cli(faro_bin, ["setup", target], setup_env)
                    assert res.returncode == 0, (target, res.stdout, res.stderr)

                codex_text = (codex_home / "config.toml").read_text(encoding="utf-8")
                assert 'model_provider = "faro"' in codex_text, codex_text
                assert "# original comment" in codex_text, codex_text
                assert client_key not in codex_text, "plaintext key written to codex config!"

                claude_text = (claude_dir / "settings.json").read_text(encoding="utf-8")
                assert '"apiKeyHelper"' in claude_text, claude_text
                assert f'"ANTHROPIC_BASE_URL": "{base}"' in claude_text, claude_text
                assert client_key not in claude_text, "plaintext key written to claude settings!"
                claude = json.loads(claude_text)
                assert claude["model"] == "messages-only"
                assert [row["model"] for row in claude["modelPicker"]["options"]] == ["messages-only"]
                assert "--profile default auth token" in claude["apiKeyHelper"]
                res = run_cli(faro_bin, ["models", "claude", "--reset"], setup_env)
                assert res.returncode == 0 and not (cli_cfg_dir / "claude-models.json").exists()

                pi_text = (pi_dir / "models.json").read_text(encoding="utf-8")
                assert f'"baseUrl": "{base}/v1"' in pi_text, pi_text
                assert client_key not in pi_text, "plaintext key written to pi models.json!"
                pi = json.loads(pi_text)["providers"]["faro"]
                assert pi["apiKey"].startswith("!") and "--profile default auth token" in pi["apiKey"]
                assert {model["id"]: model["api"] for model in pi["models"]} == {
                    "gpt-5.4": "openai-completions",
                    "responses-only": "openai-responses",
                    "messages-only": "anthropic-messages",
                    "gemini-2.5-pro": "google-generative-ai",
                }

                droid_text = (factory_dir / "settings.json").read_text(encoding="utf-8")
                assert '"custom:mine/m1"' in droid_text and '"custom:faro/gpt-5.4"' in droid_text, droid_text
                assert '"apiKeyHelper"' in droid_text and "FARO_API_KEY" not in droid_text
                assert client_key not in droid_text, "plaintext key written to droid settings!"

                dsh_text = (dsh_home / "cordis.patch.yml").read_text(encoding="utf-8")
                assert "# user existing dsh patch" in dsh_text and "@deepseek-ai/dsh-llm-pi-ai/provider" in dsh_text, dsh_text
                assert client_key not in dsh_text, "plaintext key written to dsh cordis.patch.yml!"

                res = run_cli(faro_bin, ["setup", "list"], setup_env)
                assert res.returncode == 0 and res.stdout.count("configured") == 5, res.stdout

                for target in ("codex", "claude", "pi", "droid", "dsh"):
                    res = run_cli(faro_bin, ["reset", target], setup_env)
                    assert res.returncode == 0, (target, res.stdout, res.stderr)

                assert (codex_home / "config.toml").read_bytes() == original_codex
                assert not (claude_dir / "settings.json").exists()
                assert not (pi_dir / "models.json").exists()
                assert (factory_dir / "settings.json").read_bytes() == original_factory
                assert (dsh_home / "cordis.patch.yml").read_bytes() == original_dsh

                # 4d. `faro alias install|list|remove` against isolated FARO_SHIM_DIR
                shim_env = dict(cli_env)
                shim_dir = tmp / "shims"
                shim_env["FARO_SHIM_DIR"] = str(shim_dir)
                res = run_cli(faro_bin, ["alias", "install", "claude", "codex", "prime"], shim_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                res = run_cli(faro_bin, ["alias", "list"], shim_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                for expected_id in ("claude", "codex", "prime-agent"):
                    assert expected_id in res.stdout, res.stdout
                res = run_cli(faro_bin, ["alias", "remove", "claude"], shim_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                res = run_cli(faro_bin, ["alias", "remove", "--all"], shim_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                res = run_cli(faro_bin, ["alias", "list"], shim_env)
                assert "No Faro alias shims installed" in res.stdout, res.stdout

                # 5. Live child process via `faro run -- python -c ...` calling real gateway!
                py_probe = (
                    "import json, os, urllib.request; "
                    "req = urllib.request.Request("
                    "os.environ['OPENAI_BASE_URL'] + '/chat/completions', "
                    "data=json.dumps({'model':'gpt-5.4','messages':[{'role':'user','content':'hi'}]}).encode(), "
                    "headers={'Authorization':'Bearer ' + os.environ['OPENAI_API_KEY'], 'Content-Type':'application/json'}); "
                    "resp = json.loads(urllib.request.urlopen(req, timeout=10).read().decode()); "
                    "print(resp['choices'][0]['message']['content'])"
                )
                res = run_cli(
                    faro_bin,
                    ["run", "--", sys.executable, "-c", py_probe],
                    cli_env,
                )
                assert res.returncode == 0, (res.stdout, res.stderr)
                assert res.stdout.strip() == "faro-cli-ok:gpt-5.4", res.stdout

                # 6. `faro logout`
                res = run_cli(faro_bin, ["logout"], cli_env)
                assert res.returncode == 0, (res.stdout, res.stderr)
                res_after = run_cli(faro_bin, ["auth", "token"], cli_env)
                assert res_after.returncode != 0, "expected error after logout"

                print("ALL FARO CLI END-TO-END REGRESSION CHECKS PASSED")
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
