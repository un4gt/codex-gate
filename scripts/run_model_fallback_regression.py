#!/usr/bin/env python3
"""End-to-end regression for Phase 1.2 seamless model switching, wildcard routing,
and opt-in same-provider cross-model fallback (default OFF).

Verifies:
1. Admin API validation: rejects `**`, rejects `*` in `upstream_model`, rejects
   `model_fallback: true` on default route `*`, rejects duplicate `(provider_id, model)`,
   and accepts same-provider multi-model chains with `model_fallback` defaulting to `false`.
2. Default OFF (`model_fallback: false`): when primary model (`gpt-5.4`) fails with 404,
   the gateway returns 404 and NEVER calls standby model (`gpt-5.3`).
3. Opt-in ON (`model_fallback: true`): when primary model (`gpt-5.4`) returns 429, 503, or 404,
   the gateway automatically falls back to `gpt-5.3` on the SAME provider/key/endpoint, returns 200,
   does not falsely cool down the shared key/endpoint when the fallback succeeds, and records both
   attempted `upstream_model` values in `routing_trace.attempts`. When `gpt-5.4` recovers, requests
   immediately resume using `gpt-5.4`.
4. Seamless 1-click primary switch: promoting `gpt-5.3` to priority 10 immediately shifts traffic
   for `gpt-main` to `gpt-5.3` with zero client changes.
5. Wildcard prefix matching (`gpt-5*`) with exact-rule precedence (`gpt-5.4`) and clean
   `/v1/models` listing (no literal wildcard entries leaked).
6. Toggling `model_fallback` back to `false` stops automatic fallback on 429 (returns 429, never
   calls standby model).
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
ADMIN_TOKEN = "model-fallback-admin"


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class FallbackMock(BaseHTTPRequestHandler):
    hits = []
    # Map (prefix, model) -> (status, error_message) or None for 200 OK
    failures = {}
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
        if self.path.endswith("/models"):
            models = (
                ["gpt-5.4", "gpt-5.3"]
                if self.path.startswith("/provider-a/")
                else ["gpt-5-preview", "gpt-5.4"]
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
        model = payload.get("model", "")
        prefix = self.path.split("/", 2)[1] if self.path.startswith("/") else ""
        with self.lock:
            self.hits.append((prefix, model))
            failure = self.failures.get((prefix, model))
        if failure is not None:
            status, message = failure
            self.send_json(
                status,
                {"error": {"message": message, "type": "upstream_error"}},
            )
            return
        self.send_json(
            200,
            {
                "id": f"chatcmpl-{prefix}-{model}",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": model,
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {
                            "role": "assistant",
                            "content": f"ok:{prefix}:{model}",
                        },
                    }
                ],
                "usage": {
                    "prompt_tokens": 12,
                    "completion_tokens": 6,
                    "total_tokens": 18,
                },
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


def api_raw(base, method, path, payload=None):
    return http_req(
        method,
        f"{base}/api/v1{path}",
        headers={"Authorization": f"Bearer {ADMIN_TOKEN}"},
        payload=payload,
    )


def api(base, method, path, payload=None):
    status, body = api_raw(base, method, path, payload)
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


def chat_call(base, token, model):
    st, raw = http_req(
        "POST",
        f"{base}/v1/chat/completions",
        headers={"Authorization": f"Bearer {token}"},
        payload={
            "model": model,
            "messages": [{"role": "user", "content": "ping"}],
        },
    )
    parsed = json.loads(raw) if raw else {}
    return st, parsed


def main():
    mock = ThreadingHTTPServer(("127.0.0.1", 0), FallbackMock)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    mock_port = mock.server_port
    gw_port = free_port()
    base = f"http://127.0.0.1:{gw_port}"

    with tempfile.TemporaryDirectory(prefix="faro-fallback-") as tmpdir:
        db_path = Path(tmpdir) / "gateway.sqlite"
        log_path = Path(tmpdir) / "gateway.log"
        env = os.environ.copy()
        env.update(
            {
                "LISTEN_ADDR": f"127.0.0.1:{gw_port}",
                "ADMIN_TOKEN": ADMIN_TOKEN,
                "MASTER_KEY": "fallback-master-key",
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

                # Create Provider A and Provider B (each with 1 endpoint & 1 key).
                pa = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Provider A",
                        "provider_type": "openai_compatible",
                        "max_attempts": 1,
                        "endpoints": [
                            {
                                "name": "Primary A",
                                "base_url": f"http://127.0.0.1:{mock_port}/provider-a/v1",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key A",
                                "secret": "sk-provider-a-1111",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                pa_id = pa["id"]

                pb = api(
                    base,
                    "POST",
                    "/upstreams",
                    {
                        "name": "Provider B",
                        "provider_type": "openai_compatible",
                        "max_attempts": 1,
                        "endpoints": [
                            {
                                "name": "Primary B",
                                "base_url": f"http://127.0.0.1:{mock_port}/provider-b/v1",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                        "keys": [
                            {
                                "name": "Key B",
                                "secret": "sk-provider-b-2222",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                pb_id = pb["id"]

                api(base, "POST", f"/upstreams/{pa_id}/models/sync", {})
                api(base, "POST", f"/upstreams/{pb_id}/models/sync", {})

                key_resp = api(
                    base,
                    "POST",
                    "/api-keys",
                    {
                        "name": "fallback-test-client",
                        "enabled": True,
                        "log_enabled": True,
                        "allowed_provider_ids": [pa_id, pb_id],
                    },
                )
                client_token = key_resp["api_key"]

                # 1. Admin API validation checks
                for bad_name, bad_payload in [
                    (
                        "wildcard-only **",
                        {
                            "model_name": "**",
                            "enabled": True,
                            "mode": "ordered",
                            "sticky": True,
                            "failover": True,
                            "targets": [{"provider_id": pa_id, "priority": 10, "weight": 1}],
                        },
                    ),
                    (
                        "wildcard in upstream_model",
                        {
                            "model_name": "gpt-bad",
                            "enabled": True,
                            "mode": "ordered",
                            "sticky": True,
                            "failover": True,
                            "targets": [
                                {
                                    "provider_id": pa_id,
                                    "upstream_model": "gpt-5*",
                                    "priority": 10,
                                    "weight": 1,
                                }
                            ],
                        },
                    ),
                    (
                        "model_fallback on default route",
                        {
                            "model_name": "*",
                            "enabled": True,
                            "mode": "ordered",
                            "sticky": True,
                            "failover": True,
                            "model_fallback": True,
                            "targets": [{"provider_id": pa_id, "priority": 10, "weight": 1}],
                        },
                    ),
                    (
                        "duplicate same provider + same model",
                        {
                            "model_name": "gpt-dup",
                            "enabled": True,
                            "mode": "ordered",
                            "sticky": True,
                            "failover": True,
                            "targets": [
                                {
                                    "provider_id": pa_id,
                                    "upstream_model": "gpt-5.4",
                                    "priority": 10,
                                    "weight": 1,
                                },
                                {
                                    "provider_id": pa_id,
                                    "upstream_model": "gpt-5.4",
                                    "priority": 20,
                                    "weight": 1,
                                },
                            ],
                        },
                    ),
                ]:
                    st, body = api_raw(base, "PUT", "/model-route-policies", bad_payload)
                    assert st == 400, f"expected 400 for {bad_name}, got {st}: {body}"

                # Create same-provider multi-model rule WITHOUT model_fallback -> must default to False!
                saved = api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-main",
                        "enabled": True,
                        "mode": "ordered",
                        "sticky": True,
                        "failover": True,
                        "targets": [
                            {
                                "provider_id": pa_id,
                                "upstream_model": "gpt-5.4",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            },
                            {
                                "provider_id": pa_id,
                                "upstream_model": "gpt-5.3",
                                "enabled": True,
                                "priority": 20,
                                "weight": 1,
                            },
                        ],
                    },
                )
                assert not saved.get("model_fallback", False), f"expected default OFF: {saved}"

                # 2. Default OFF: 404 on gpt-5.4 must NOT fall back to gpt-5.3!
                with FallbackMock.lock:
                    FallbackMock.failures = {
                        ("provider-a", "gpt-5.4"): (404, "model gpt-5.4 not found")
                    }
                    start = len(FallbackMock.hits)
                st, body = chat_call(base, client_token, "gpt-main")
                assert st == 404, f"expected 404 when fallback OFF, got {st}: {body}"
                with FallbackMock.lock:
                    seen = FallbackMock.hits[start:]
                assert seen == [("provider-a", "gpt-5.4")], (
                    f"must not call standby model when model_fallback is OFF; got {seen}"
                )

                # 3. Opt-in ON (`model_fallback: true`): 429, 503, and 404 fall back on same provider/key/endpoint!
                saved_on = api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-main",
                        "enabled": True,
                        "mode": "ordered",
                        "sticky": True,
                        "failover": True,
                        "model_fallback": True,
                        "targets": [
                            {
                                "provider_id": pa_id,
                                "upstream_model": "gpt-5.4",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            },
                            {
                                "provider_id": pa_id,
                                "upstream_model": "gpt-5.3",
                                "enabled": True,
                                "priority": 20,
                                "weight": 1,
                            },
                        ],
                    },
                )
                assert saved_on.get("model_fallback") is True, saved_on

                # 3a. 429 on gpt-5.4 -> falls back twice in a row (proving key wasn't falsely cooled down!)
                with FallbackMock.lock:
                    FallbackMock.failures = {
                        ("provider-a", "gpt-5.4"): (429, "rate limit exceeded for gpt-5.4")
                    }
                for attempt_round in range(2):
                    with FallbackMock.lock:
                        start = len(FallbackMock.hits)
                    st, body = chat_call(base, client_token, "gpt-main")
                    assert st == 200, f"round {attempt_round} 429 fallback failed: {st} {body}"
                    content = body["choices"][0]["message"]["content"]
                    assert content == "ok:provider-a:gpt-5.3", content
                    with FallbackMock.lock:
                        seen = FallbackMock.hits[start:]
                    assert seen == [
                        ("provider-a", "gpt-5.4"),
                        ("provider-a", "gpt-5.3"),
                    ], f"expected same-provider fallback sequence on round {attempt_round}, got {seen}"

                # 3b. 503 on gpt-5.4 -> falls back to gpt-5.3, and routing_trace records both upstream_models
                with FallbackMock.lock:
                    FallbackMock.failures = {
                        ("provider-a", "gpt-5.4"): (503, "gpt-5.4 temporarily overloaded")
                    }
                    start = len(FallbackMock.hits)
                st, body = chat_call(base, client_token, "gpt-main")
                assert st == 200, f"503 fallback failed: {st} {body}"
                assert body["choices"][0]["message"]["content"] == "ok:provider-a:gpt-5.3", body
                with FallbackMock.lock:
                    seen = FallbackMock.hits[start:]
                assert seen == [("provider-a", "gpt-5.4"), ("provider-a", "gpt-5.3")], seen

                # 3c. 404 on gpt-5.4 -> falls back to gpt-5.3
                with FallbackMock.lock:
                    FallbackMock.failures = {
                        ("provider-a", "gpt-5.4"): (404, "model gpt-5.4 not found")
                    }
                    start = len(FallbackMock.hits)
                st, body = chat_call(base, client_token, "gpt-main")
                assert st == 200, f"404 fallback failed: {st} {body}"
                assert body["choices"][0]["message"]["content"] == "ok:provider-a:gpt-5.3", body
                with FallbackMock.lock:
                    seen = FallbackMock.hits[start:]
                assert seen == [("provider-a", "gpt-5.4"), ("provider-a", "gpt-5.3")], seen

                # 3d. Recovery: once gpt-5.4 returns 200, requests immediately use gpt-5.4 again
                with FallbackMock.lock:
                    FallbackMock.failures = {}
                    start = len(FallbackMock.hits)
                st, body = chat_call(base, client_token, "gpt-main")
                assert st == 200, (st, body)
                assert body["choices"][0]["message"]["content"] == "ok:provider-a:gpt-5.4", body
                with FallbackMock.lock:
                    seen = FallbackMock.hits[start:]
                assert seen == [("provider-a", "gpt-5.4")], seen

                # Verify routing_trace.attempts recorded per-attempt upstream_model for the 503 fallback
                deadline = time.time() + 5.0
                trace_verified = False
                while time.time() < deadline:
                    logs = api(base, "GET", "/logs?page=1&page_size=25")
                    rows = (
                        logs
                        if isinstance(logs, list)
                        else (logs.get("items") or logs.get("rows") or [])
                    )
                    for row in rows:
                        trace = row.get("routing_trace") or {}
                        attempts = trace.get("attempts") or []
                        if (
                            len(attempts) == 2
                            and attempts[0].get("status") == 503
                            and attempts[0].get("upstream_model") == "gpt-5.4"
                            and attempts[1].get("status") == 200
                            and attempts[1].get("upstream_model") == "gpt-5.3"
                        ):
                            trace_verified = True
                            break
                    if trace_verified:
                        break
                    time.sleep(0.2)
                assert trace_verified, "expected routing_trace.attempts with gpt-5.4 (503) -> gpt-5.3 (200)"

                # 4. Seamless 1-click primary switch: promote gpt-5.3 to priority 10 (with fallback OFF)
                api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-main",
                        "enabled": True,
                        "mode": "ordered",
                        "sticky": True,
                        "failover": True,
                        "model_fallback": False,
                        "targets": [
                            {
                                "provider_id": pa_id,
                                "upstream_model": "gpt-5.3",
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            },
                            {
                                "provider_id": pa_id,
                                "upstream_model": "gpt-5.4",
                                "enabled": True,
                                "priority": 20,
                                "weight": 1,
                            },
                        ],
                    },
                )
                with FallbackMock.lock:
                    start = len(FallbackMock.hits)
                st, body = chat_call(base, client_token, "gpt-main")
                assert st == 200, (st, body)
                assert body["choices"][0]["message"]["content"] == "ok:provider-a:gpt-5.3", body
                with FallbackMock.lock:
                    seen = FallbackMock.hits[start:]
                assert seen == [("provider-a", "gpt-5.3")], seen

                # 5. Wildcard matching (`gpt-5*` -> Provider B) + exact precedence (`gpt-5.4` -> Provider A)
                #    + `/v1/models` must never expose literal wildcard `gpt-5*`.
                api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-5*",
                        "enabled": True,
                        "mode": "ordered",
                        "sticky": True,
                        "failover": True,
                        "targets": [
                            {
                                "provider_id": pb_id,
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )
                api(
                    base,
                    "PUT",
                    "/model-route-policies",
                    {
                        "model_name": "gpt-5.4",
                        "enabled": True,
                        "mode": "ordered",
                        "sticky": True,
                        "failover": True,
                        "targets": [
                            {
                                "provider_id": pa_id,
                                "enabled": True,
                                "priority": 10,
                                "weight": 1,
                            }
                        ],
                    },
                )

                st, body = chat_call(base, client_token, "gpt-5-preview")
                assert st == 200, (st, body)
                assert body["choices"][0]["message"]["content"] == "ok:provider-b:gpt-5-preview", body

                st, body = chat_call(base, client_token, "gpt-5.4")
                assert st == 200, (st, body)
                assert body["choices"][0]["message"]["content"] == "ok:provider-a:gpt-5.4", body

                st_models, raw_models = http_req(
                    "GET",
                    f"{base}/v1/models",
                    headers={"Authorization": f"Bearer {client_token}"},
                )
                assert st_models == 200, (st_models, raw_models)
                model_ids = {item["id"] for item in json.loads(raw_models).get("data", [])}
                assert "gpt-5*" not in model_ids, f"wildcard leaked into /v1/models: {model_ids}"
                assert "gpt-main" in model_ids and "gpt-5.4" in model_ids, model_ids

                # 6. Toggling model_fallback back to OFF blocks automatic fallback on 429 too!
                with FallbackMock.lock:
                    FallbackMock.failures = {
                        ("provider-a", "gpt-5.3"): (429, "rate limit exceeded for gpt-5.3")
                    }
                    start = len(FallbackMock.hits)
                st, body = chat_call(base, client_token, "gpt-main")
                assert st == 429, f"expected 429 when fallback toggled back OFF, got {st}: {body}"
                with FallbackMock.lock:
                    seen = FallbackMock.hits[start:]
                assert seen == [("provider-a", "gpt-5.3")], (
                    f"must not fall back to gpt-5.4 when model_fallback is OFF; got {seen}"
                )

                print("ALL MODEL FALLBACK & SWITCHING REGRESSION CHECKS PASSED")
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
