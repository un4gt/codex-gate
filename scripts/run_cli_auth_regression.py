#!/usr/bin/env python3
"""End-to-end regression for Faro CLI M1 server-side APIs:
1. PKCE S256 device approval (`POST /api/v1/cli-auth/approve`) & unauthenticated
   exchange (`POST /api/v1/cli-auth/exchange`), verifying single-use burning,
   `plain` rejection, and wrong-verifier protection.
2. Minted client key works immediately against `GET /v1/faro/bootstrap`,
   `GET /v1/models` (including Claude Code dual-header Anthropic discovery),
   and `POST /v1/chat/completions`.
"""
import base64
import hashlib
import json
import os
import secrets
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
ADMIN_TOKEN = "faro-cli-auth-admin"


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def s256_challenge(verifier: str) -> str:
    digest = hashlib.sha256(verifier.encode("ascii")).digest()
    return base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii")


class MockUpstream(BaseHTTPRequestHandler):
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
        if self.path.endswith("/models"):
            models = (
                ["claude-sonnet-4-5"]
                if self.path.startswith("/anthropic/")
                else ["gpt-5.4"]
            )
            self.send_json(
                200,
                {
                    "object": "list",
                    "data": [{"id": m, "object": "model"} for m in models],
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
                "id": "chatcmpl-cli-auth",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": model,
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": f"ok:{model}"},
                    }
                ],
                "usage": {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12},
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
            raw = resp.read().decode("utf-8", "replace")
            return resp.getcode(), dict(resp.headers), raw
    except urllib.error.HTTPError as err:
        return err.code, dict(err.headers), err.read().decode("utf-8", "replace")


def api(base, method, path, payload=None):
    st, _, body = http_req(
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
            st, _, _ = http_req("GET", f"{base}/readyz", timeout=2.0)
            if st == 200:
                return
        except Exception:
            pass
        time.sleep(0.2)
    raise RuntimeError("gateway did not become ready")


def backend_binary():
    name = "backend.exe" if os.name == "nt" else "backend"
    for profile in ("debug", "release"):
        candidate = ROOT / "backend" / "target" / profile / name
        if candidate.exists():
            return str(candidate)
    raise RuntimeError("backend binary not found; build backend first")


def main():
    mock = ThreadingHTTPServer(("127.0.0.1", 0), MockUpstream)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    mock_port = mock.server_port
    gw_port = free_port()
    base = f"http://127.0.0.1:{gw_port}"

    with tempfile.TemporaryDirectory(prefix="faro-cli-auth-") as tmpdir:
        db_path = Path(tmpdir) / "faro.sqlite"
        log_path = Path(tmpdir) / "faro.log"
        env = os.environ.copy()
        env.update(
            {
                "LISTEN_ADDR": f"127.0.0.1:{gw_port}",
                "ADMIN_TOKEN": ADMIN_TOKEN,
                "MASTER_KEY": "cli-auth-master-key",
                "DB_DSN": f"sqlite://{db_path.as_posix()}",
                "PRICE_SYNC_ENABLED": "false",
                "CODEX_CLIENT_VERSION_AUTO_SYNC": "false",
                "REQUEST_LOG_ARCHIVE_ENABLED": "false",
            }
        )
        with open(log_path, "w+", encoding="utf-8") as log_file:
            proc = subprocess.Popen(
                [backend_binary()],
                cwd=ROOT,
                env=env,
                stdout=log_file,
                stderr=subprocess.STDOUT,
            )
            try:
                wait_ready(base)

                # Seed one OpenAI provider and one Anthropic provider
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
                p_anth = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Anthropic Mock",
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
                                "name": "Key 1",
                                "secret": "sk-ant-2222",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p_openai_id = p_openai["id"]
                p_anth_id = p_anth["id"]
                api(base, "POST", f"/upstreams/{p_openai_id}/models/sync", {})
                api(base, "POST", f"/upstreams/{p_anth_id}/models/sync", {})

                # 1. Approve requires ADMIN_TOKEN and rejects plain PKCE
                verifier = secrets.token_urlsafe(48)
                challenge = s256_challenge(verifier)

                st_unauth, _, _ = http_req(
                    "POST",
                    f"{base}/api/v1/cli-auth/approve",
                    payload={"code_challenge": challenge, "name": "cli-test"},
                )
                assert st_unauth == 401, f"approve must require admin token, got {st_unauth}"

                st_plain, _, _ = http_req(
                    "POST",
                    f"{base}/api/v1/cli-auth/approve",
                    headers={"Authorization": f"Bearer {ADMIN_TOKEN}"},
                    payload={
                        "code_challenge": challenge,
                        "code_challenge_method": "plain",
                        "name": "cli-test",
                    },
                )
                assert st_plain == 400, f"expected 400 for plain PKCE, got {st_plain}"

                # 2. Wrong verifier burns code immediately
                bad_approved = api(
                    base,
                    "POST",
                    "/cli-auth/approve",
                    {
                        "code_challenge": challenge,
                        "code_challenge_method": "S256",
                        "name": "cli-burn-test",
                        "allowed_provider_ids": [p_openai_id],
                    },
                )
                st_wrong, _, _ = http_req(
                    "POST",
                    f"{base}/api/v1/cli-auth/exchange",
                    payload={
                        "code": bad_approved["code"],
                        "code_verifier": secrets.token_urlsafe(48),
                    },
                )
                assert st_wrong == 400, st_wrong
                # Even with the right verifier now, the burned code must fail!
                st_burned, _, _ = http_req(
                    "POST",
                    f"{base}/api/v1/cli-auth/exchange",
                    payload={"code": bad_approved["code"], "code_verifier": verifier},
                )
                assert st_burned == 400, f"burned code should not succeed, got {st_burned}"

                # 3. Full happy-path PKCE approve -> unauthenticated exchange -> single-use replay rejection
                approved = api(
                    base,
                    "POST",
                    "/cli-auth/approve",
                    {
                        "code_challenge": challenge,
                        "code_challenge_method": "S256",
                        "name": "cli-devbox",
                        "log_enabled": True,
                        "allowed_provider_ids": [p_openai_id, p_anth_id],
                    },
                )
                assert approved["code"].startswith("faro_auth_"), approved

                st_ex, ex_hdrs, ex_raw = http_req(
                    "POST",
                    f"{base}/api/v1/cli-auth/exchange",
                    payload={"code": approved["code"], "code_verifier": verifier},
                )
                assert st_ex == 200, (st_ex, ex_raw)
                assert "no-store" in ex_hdrs.get("cache-control", "").lower(), ex_hdrs
                exchanged = json.loads(ex_raw)
                client_key = exchanged["api_key"]
                assert exchanged["name"] == "cli-devbox", exchanged

                st_replay, _, _ = http_req(
                    "POST",
                    f"{base}/api/v1/cli-auth/exchange",
                    payload={"code": approved["code"], "code_verifier": verifier},
                )
                assert st_replay == 400, f"replayed code must fail, got {st_replay}"

                # 4. Minted key calls GET /v1/faro/bootstrap
                st_bs, _, bs_raw = http_req(
                    "GET",
                    f"{base}/v1/faro/bootstrap",
                    headers={"Authorization": f"Bearer {client_key}"},
                )
                assert st_bs == 200, (st_bs, bs_raw)
                bs = json.loads(bs_raw)
                assert bs["key"]["name"] == "cli-devbox", bs
                models_by_id = {m["id"]: m["protocols"] for m in bs["models"]}
                assert "chat_completions" in models_by_id["gpt-5.4"], models_by_id
                assert "messages" in models_by_id["claude-sonnet-4-5"], models_by_id

                # 5. Claude Code dual-header discovery hits Anthropic format & filters models
                st_cl, _, cl_raw = http_req(
                    "GET",
                    f"{base}/v1/models",
                    headers={
                        "Authorization": f"Bearer {client_key}",
                        "x-api-key": client_key,
                        "User-Agent": "claude-cli/2.1.334",
                    },
                )
                assert st_cl == 200, (st_cl, cl_raw)
                cl_json = json.loads(cl_raw)
                assert "has_more" in cl_json, f"expected Anthropic list format, got {cl_json}"
                cl_ids = {item["id"] for item in cl_json["data"]}
                assert "claude-sonnet-4-5" in cl_ids and "gpt-5.4" not in cl_ids, cl_ids

                # 6. Minted key routes real chat completions
                st_chat, _, chat_raw = http_req(
                    "POST",
                    f"{base}/v1/chat/completions",
                    headers={"Authorization": f"Bearer {client_key}"},
                    payload={
                        "model": "gpt-5.4",
                        "messages": [{"role": "user", "content": "hi"}],
                    },
                )
                assert st_chat == 200, (st_chat, chat_raw)
                assert json.loads(chat_raw)["choices"][0]["message"]["content"] == "ok:gpt-5.4"

                print("ALL FARO CLI AUTH & BOOTSTRAP REGRESSION CHECKS PASSED")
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
