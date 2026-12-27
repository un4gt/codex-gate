#!/usr/bin/env python3
"""End-to-end regression for Phase 1 multi-API-key rotation & management UX.

Verifies:
1. Per-request key rotation (`round_robin`) rotates keys even inside a sticky session
   (`session_id` header + route `sticky: true`), never getting glued to a single key.
2. Per-session key rotation (`sticky_round_robin`) pins one key per session while
   rotating across new sessions.
3. Batch key import (`POST /api/v1/upstreams/{id}/keys/batch`) auto-names keys,
   skips duplicates against existing keys and within the batch.
4. Upstream detail returns safe `secret_masked` (never raw secrets) and per-key `usage`
   metrics proving traffic distribution across keys.
5. Single-key probe (`POST /api/v1/keys/{id}/test`) verifies live upstream auth (`200` vs `401`).
6. Cross-provider route `mode: "round_robin"` deterministically alternates providers.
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
ADMIN_TOKEN = "multikey-admin"
VALID_KEYS = {"sk-valid-alpha-1111", "sk-valid-beta-2222", "sk-valid-gamma-3333"}
INVALID_KEY = "sk-invalid-dead-9999"


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class MultiKeyMock(BaseHTTPRequestHandler):
    hits = []
    lock = threading.Lock()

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
        auth = self.headers.get("Authorization", "")
        token = auth.removeprefix("Bearer ").strip()
        if self.path.endswith("/models"):
            if token not in VALID_KEYS:
                self.send_json(401, {"error": {"message": "invalid api key"}})
                return
            self.send_json(
                200,
                {
                    "object": "list",
                    "data": [
                        {"id": "gpt-pool", "object": "model"},
                        {"id": "gpt-cross", "object": "model"},
                    ],
                },
            )
            return
        self.send_json(200, {"ok": True})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or "0")
        body = self.rfile.read(length) if length else b""
        auth = self.headers.get("Authorization", "")
        token = auth.removeprefix("Bearer ").strip()
        with self.lock:
            self.hits.append((self.path, token))
        if token not in VALID_KEYS:
            self.send_json(401, {"error": {"message": "unauthorized key"}})
            return
        payload = json.loads(body.decode("utf-8")) if body else {}
        model = payload.get("model", "gpt-pool")
        self.send_json(
            200,
            {
                "id": "chatcmpl-multi",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": model,
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": f"ok:{token}"},
                    }
                ],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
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
            return resp.getcode(), raw
    except urllib.error.HTTPError as err:
        return err.code, err.read().decode("utf-8", "replace")


def api(base, method, path, payload=None):
    status, body = http_req(
        method,
        f"{base}/api/v1{path}",
        headers={"Authorization": f"Bearer {ADMIN_TOKEN}"},
        payload=payload,
    )
    if not (200 <= status < 300):
        raise RuntimeError(f"{method} {path} -> {status}: {body}")
    return json.loads(body) if body else {}


def wait_ready(base, timeout=20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            status, _ = http_req("GET", f"{base}/readyz", timeout=2.0)
            if status == 200:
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
    mock = ThreadingHTTPServer(("127.0.0.1", 0), MultiKeyMock)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    mock_port = mock.server_port
    gw_port = free_port()
    base = f"http://127.0.0.1:{gw_port}"

    with tempfile.TemporaryDirectory(prefix="faro-multikey-") as tmpdir:
        db_path = Path(tmpdir) / "gateway.sqlite"
        log_path = Path(tmpdir) / "gateway.log"
        env = os.environ.copy()
        env.update(
            {
                "LISTEN_ADDR": f"127.0.0.1:{gw_port}",
                "ADMIN_TOKEN": ADMIN_TOKEN,
                "MASTER_KEY": "multikey-master-key",
                "DB_DSN": f"sqlite://{db_path.as_posix()}",
                "PRICE_SYNC_ENABLED": "false",
                "CODEX_CLIENT_VERSION_AUTO_SYNC": "false",
                "STATS_FLUSH_INTERVAL_MS": "200",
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

                # 1. Create provider with 1 initial key, then batch import 2 more + 1 duplicate + 1 invalid key
                p1 = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Pool Provider",
                        "provider_type": "openai_compatible",
                        "key_selection_strategy": "round_robin",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"http://127.0.0.1:{mock_port}/pool-a/v1",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key 1",
                                "secret": "sk-valid-alpha-1111",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p1_id = p1["id"]

                batch = api(
                    base,
                    "POST",
                    f"/upstreams/{p1_id}/keys/batch",
                    {
                        "items": [
                            {"secret": "sk-valid-alpha-1111"},  # duplicate of existing
                            {"name": "Beta", "secret": "sk-valid-beta-2222"},
                            {"secret": "sk-valid-gamma-3333"},
                            {"secret": "sk-valid-gamma-3333"},  # duplicate inside batch
                            {"name": "Bad Key", "secret": INVALID_KEY, "enabled": False},
                        ],
                        "name_prefix": "PoolKey",
                        "skip_duplicates": True,
                    },
                )
                assert batch["created_count"] == 3, batch
                assert batch["skipped_duplicates"] == 2, batch

                # Sync models & inspect masked secrets
                api(base, "POST", f"/upstreams/{p1_id}/models/sync", {})
                detail = api(base, "GET", f"/upstreams/{p1_id}")
                detail_raw = json.dumps(detail)
                for secret in list(VALID_KEYS) + [INVALID_KEY]:
                    assert secret not in detail_raw, f"secret leaked: {secret}"
                keys_by_name = {k["name"]: k for k in detail["keys"]}
                assert keys_by_name["Key 1"]["secret_masked"] == "sk-v••••1111", keys_by_name
                assert keys_by_name["Beta"]["secret_masked"] == "sk-v••••2222", keys_by_name
                assert keys_by_name["Bad Key"]["secret_masked"] == "sk-i••••9999", keys_by_name

                # 2. Single-key test (200 ok vs 401 auth)
                ok_probe = api(base, "POST", f"/keys/{keys_by_name['Key 1']['id']}/test", {})
                assert ok_probe["ok"] is True and ok_probe["status"] == 200 and ok_probe["model_count"] == 2, ok_probe
                bad_probe = api(base, "POST", f"/keys/{keys_by_name['Bad Key']['id']}/test", {})
                assert bad_probe["ok"] is False and bad_probe["status"] == 401 and bad_probe["category"] == "auth", bad_probe

                # Create second provider for cross-provider round-robin test
                p2 = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Pool Provider B",
                        "provider_type": "openai_compatible",
                        "key_selection_strategy": "round_robin",
                        "endpoints": [
                            {
                                "name": "Primary",
                                "base_url": f"http://127.0.0.1:{mock_port}/pool-b/v1",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key B",
                                "secret": "sk-valid-alpha-1111",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                p2_id = p2["id"]
                api(base, "POST", f"/upstreams/{p2_id}/models/sync", {})

                client = api(
                    base,
                    "POST",
                    "/api-keys",
                    {
                        "name": "multikey-client",
                        "enabled": True,
                        "log_enabled": True,
                        "allowed_provider_ids": [p1_id, p2_id],
                    },
                )
                token = client["api_key"]

                # 3. Route gpt-pool to p1 with sticky=True; same session_id MUST rotate across all 3 keys under round_robin!
                api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-pool",
                        "enabled": True,
                        "mode": "ordered",
                        "sticky": True,
                        "failover": True,
                        "targets": [{"provider_id": p1_id, "priority": 10, "weight": 1}],
                    },
                )
                start = len(MultiKeyMock.hits)
                for _ in range(6):
                    st, body = http_req(
                        "POST",
                        f"{base}/v1/chat/completions",
                        headers={
                            "Authorization": f"Bearer {token}",
                            "x-session-id": "sticky-session-1",
                        },
                        payload={"model": "gpt-pool", "messages": [{"role": "user", "content": "hi"}]},
                    )
                    assert st == 200, (st, body)
                rr_keys = [hit[1] for hit in MultiKeyMock.hits[start:]]
                assert rr_keys == [
                    "sk-valid-alpha-1111",
                    "sk-valid-beta-2222",
                    "sk-valid-gamma-3333",
                    "sk-valid-alpha-1111",
                    "sk-valid-beta-2222",
                    "sk-valid-gamma-3333",
                ], f"expected per-request key rotation inside sticky session, got {rr_keys}"

                # 4. Switch p1 to sticky_round_robin: same session stays pinned to one key, new session rotates to next key!
                api(base, "PATCH", f"/upstreams/{p1_id}", {"key_selection_strategy": "sticky_round_robin"})
                start = len(MultiKeyMock.hits)
                for sess in ["sess-A", "sess-A", "sess-A", "sess-B", "sess-B"]:
                    st, body = http_req(
                        "POST",
                        f"{base}/v1/chat/completions",
                        headers={"Authorization": f"Bearer {token}", "x-session-id": sess},
                        payload={"model": "gpt-pool", "messages": [{"role": "user", "content": "hi"}]},
                    )
                    assert st == 200, (st, body)
                sticky_keys = [hit[1] for hit in MultiKeyMock.hits[start:]]
                assert sticky_keys[0] == sticky_keys[1] == sticky_keys[2], sticky_keys
                assert sticky_keys[3] == sticky_keys[4], sticky_keys
                assert sticky_keys[0] != sticky_keys[3], sticky_keys

                # 5. Cross-provider route `mode: "round_robin"` with sticky=False deterministically alternates pool-a and pool-b
                api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-cross",
                        "enabled": True,
                        "mode": "round_robin",
                        "sticky": False,
                        "failover": True,
                        "targets": [
                            {"provider_id": p1_id, "priority": 100, "weight": 1},
                            {"provider_id": p2_id, "priority": 100, "weight": 1},
                        ],
                    },
                )
                start = len(MultiKeyMock.hits)
                for _ in range(4):
                    st, body = http_req(
                        "POST",
                        f"{base}/v1/chat/completions",
                        headers={"Authorization": f"Bearer {token}", "x-session-id": "sess-cross"},
                        payload={"model": "gpt-cross", "messages": [{"role": "user", "content": "hi"}]},
                    )
                    assert st == 200, (st, body)
                cross_paths = [hit[0] for hit in MultiKeyMock.hits[start:]]
                assert cross_paths == [
                    "/pool-a/v1/chat/completions",
                    "/pool-b/v1/chat/completions",
                    "/pool-a/v1/chat/completions",
                    "/pool-b/v1/chat/completions",
                ], f"expected deterministic cross-provider round_robin, got {cross_paths}"

                # 6. Wait for stats flush and verify per-key usage totals are returned on `/upstreams/{id}`
                deadline = time.time() + 5.0
                usage_ok = False
                while time.time() < deadline:
                    refreshed = api(base, "GET", f"/upstreams/{p1_id}")
                    counts = {
                        k["name"]: (k.get("usage") or {}).get("request_success", 0)
                        for k in refreshed["keys"]
                    }
                    if sum(counts.values()) >= 11:
                        assert counts["Key 1"] >= 2 and counts["Beta"] >= 2, counts
                        usage_ok = True
                        break
                    time.sleep(0.25)
                assert usage_ok, f"expected per-key usage stats to flush, last={refreshed['keys']}"

                print("ALL MULTI-KEY ROTATION REGRESSION CHECKS PASSED")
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
