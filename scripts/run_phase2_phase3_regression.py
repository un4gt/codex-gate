#!/usr/bin/env python3
"""End-to-end regression for Phase 2 & Phase 3 features:

- P2.1: Global & per-provider outbound HTTP/HTTPS/SOCKS5/SOCKS5H proxy with auth,
        "direct" bypass, encrypted storage & masked admin display.
- P2.2: CCH stats overview (`this_month`, `custom` range), per-bucket `cost_usd`,
        `by_api_key` leaderboard, enriched model/provider metrics, `/api/v1/stats/live`
        (`live_rpm`, `live_tpm`, `active_sessions`).
- P2.3: Real model probe (`POST /api/v1/upstreams/{id}/test`) across OpenAI, Anthropic,
        and Gemini; `cost_multiplier` applied to logs, stats overview, and API key spend;
        `health_summary` on `/api/v1/upstreams`.
- P3.1: Visual Config Backup (`GET /api/v1/config/backup?include_secrets=false|true`)
        and Validated Restore (`POST /api/v1/config/restore` dry_run + apply) onto a fresh
        second gateway instance.
- P3.2: API Key windowed spend cap (`cost_5h_usd`), sliding-window `rpm_limit`, and
        `max_concurrency` returning HTTP 429 + `Retry-After`.
- P3.3: Codex OAuth `quota_priority` key selection strategy acceptance & persistence.
"""

import base64
import json
import os
import select
import socket
import socketserver
import struct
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
ADMIN_TOKEN = "p2p3-admin-token"
HTTP_PROXY_USER = "proxyuser"
HTTP_PROXY_PASS = "proxypass-secret"
SOCKS_USER = "socksuser"
SOCKS_PASS = "sockspass-secret"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def backend_binary() -> str:
    name = "backend.exe" if os.name == "nt" else "backend"
    for profile in ("debug", "release"):
        candidate = ROOT / "backend" / "target" / profile / name
        if candidate.exists():
            return str(candidate)
    raise RuntimeError("backend binary not found; run cargo build first")


def http_req(method: str, url: str, headers=None, payload=None, timeout: float = 15.0):
    body = None if payload is None else json.dumps(payload).encode("utf-8")
    merged = {}
    if payload is not None:
        merged["Content-Type"] = "application/json"
    merged.update(headers or {})
    req = urllib.request.Request(url=url, method=method, data=body, headers=merged)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", "replace")
            return resp.getcode(), dict(resp.headers.items()), raw
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8", "replace")
        return err.code, dict(err.headers.items()), raw


def api_raw(base: str, method: str, path: str, payload=None):
    return http_req(
        method,
        f"{base}/api/v1{path}",
        headers={"Authorization": f"Bearer {ADMIN_TOKEN}"},
        payload=payload,
    )


def api(base: str, method: str, path: str, payload=None):
    status, _, body = api_raw(base, method, path, payload)
    if not (200 <= status < 300):
        raise RuntimeError(f"{method} {path} -> {status}: {body}")
    return json.loads(body) if body else {}


def wait_ready(base: str, timeout: float = 20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            status, _, _ = http_req("GET", f"{base}/readyz", timeout=2.0)
            if status == 200:
                return
        except Exception:
            pass
        time.sleep(0.2)
    raise RuntimeError(f"gateway at {base} did not become ready")


class MockUpstreamHandler(BaseHTTPRequestHandler):
    hits = []
    lock = threading.Lock()

    def log_message(self, format, *args):
        return

    def send_json(self, status: int, payload):
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path.endswith("/models"):
            self.send_json(
                200,
                {
                    "object": "list",
                    "data": [
                        {"id": "gpt-test", "object": "model"},
                        {"id": "slow-model", "object": "model"},
                    ],
                },
            )
            return
        self.send_json(200, {"ok": True})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or "0")
        body = self.rfile.read(length) if length else b""
        payload = json.loads(body.decode("utf-8")) if body else {}
        with self.lock:
            self.hits.append((self.path, payload.get("model")))

        if self.path.startswith("/anthropic/"):
            model = payload.get("model", "claude-sonnet-4-5")
            self.send_json(
                200,
                {
                    "id": "msg_mock_01",
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [{"type": "text", "text": "anthropic-probe-ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 10, "output_tokens": 5},
                },
            )
            return

        if self.path.startswith("/gemini/"):
            self.send_json(
                200,
                {
                    "candidates": [
                        {
                            "content": {
                                "role": "model",
                                "parts": [{"text": "gemini-probe-ok"}],
                            },
                            "finishReason": "STOP",
                        }
                    ],
                    "usageMetadata": {
                        "promptTokenCount": 12,
                        "candidatesTokenCount": 6,
                        "totalTokenCount": 18,
                    },
                },
            )
            return

        model = payload.get("model", "gpt-test")
        if model == "slow-model":
            time.sleep(0.9)
        self.send_json(
            200,
            {
                "id": f"chatcmpl-{model}",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": model,
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {
                            "role": "assistant",
                            "content": f"openai-ok:{model}",
                        },
                    }
                ],
                "usage": {
                    "prompt_tokens": 1000,
                    "completion_tokens": 1000,
                    "total_tokens": 2000,
                },
            },
        )


def relay_sockets(a: socket.socket, b: socket.socket):
    try:
        while True:
            r, _, _ = select.select([a, b], [], [], 10.0)
            if not r:
                break
            for s in r:
                data = s.recv(65536)
                if not data:
                    return
                (b if s is a else a).sendall(data)
    except OSError:
        pass


class AuthHttpProxyHandler(BaseHTTPRequestHandler):
    hits = 0
    lock = threading.Lock()
    expected_auth = "Basic " + base64.b64encode(
        f"{HTTP_PROXY_USER}:{HTTP_PROXY_PASS}".encode()
    ).decode()

    def log_message(self, format, *args):
        return

    def _check_auth(self) -> bool:
        if self.headers.get("Proxy-Authorization") != self.expected_auth:
            self.send_response(407)
            self.send_header("Proxy-Authenticate", 'Basic realm="test"')
            self.send_header("Content-Length", "0")
            self.end_headers()
            return False
        return True

    def do_CONNECT(self):
        if not self._check_auth():
            return
        host, port_s = self.path.split(":", 1)
        port = int(port_s)
        with self.lock:
            AuthHttpProxyHandler.hits += 1
        upstream = socket.create_connection((host, port), timeout=10.0)
        try:
            self.wfile.write(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            self.wfile.flush()
            relay_sockets(self.connection, upstream)
        finally:
            upstream.close()

    def _forward_plain(self):
        if not self._check_auth():
            return
        with self.lock:
            AuthHttpProxyHandler.hits += 1
        length = int(self.headers.get("Content-Length") or "0")
        body = self.rfile.read(length) if length else None
        out_headers = {}
        for k, v in self.headers.items():
            if k.lower() in ("proxy-authorization", "proxy-connection", "host"):
                continue
            out_headers[k] = v
        req = urllib.request.Request(
            self.path, method=self.command, data=body, headers=out_headers
        )
        try:
            with urllib.request.urlopen(req, timeout=15.0) as resp:
                data = resp.read()
                self.send_response(resp.getcode())
                for k, v in resp.headers.items():
                    if k.lower() in ("transfer-encoding", "connection"):
                        continue
                    self.send_header(k, v)
                self.end_headers()
                self.wfile.write(data)
        except urllib.error.HTTPError as err:
            data = err.read()
            self.send_response(err.code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    def do_GET(self):
        self._forward_plain()

    def do_POST(self):
        self._forward_plain()


class AuthSocks5Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    hits = 0
    lock = threading.Lock()


class AuthSocks5Handler(socketserver.BaseRequestHandler):
    def recv_exact(self, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = self.request.recv(n - len(buf))
            if not chunk:
                raise EOFError("unexpected EOF")
            buf.extend(chunk)
        return bytes(buf)

    def handle(self):
        try:
            ver, nmethods = self.recv_exact(2)
            if ver != 5:
                return
            methods = self.recv_exact(nmethods)
            if 2 not in methods:
                self.request.sendall(b"\x05\xff")
                return
            self.request.sendall(b"\x05\x02")

            auth_ver, ulen = self.recv_exact(2)
            uname = self.recv_exact(ulen).decode("utf-8", "replace")
            plen = self.recv_exact(1)[0]
            passwd = self.recv_exact(plen).decode("utf-8", "replace")
            if auth_ver != 1 or uname != SOCKS_USER or passwd != SOCKS_PASS:
                self.request.sendall(b"\x01\x01")
                return
            self.request.sendall(b"\x01\x00")

            ver, cmd, _, atyp = self.recv_exact(4)
            if ver != 5 or cmd != 1:
                self.request.sendall(b"\x05\x07\x00\x01\x00\x00\x00\x00\x00\x00")
                return
            if atyp == 1:
                host = socket.inet_ntoa(self.recv_exact(4))
            elif atyp == 3:
                dlen = self.recv_exact(1)[0]
                host = self.recv_exact(dlen).decode("utf-8")
            elif atyp == 4:
                host = socket.inet_ntop(socket.AF_INET6, self.recv_exact(16))
            else:
                self.request.sendall(b"\x05\x08\x00\x01\x00\x00\x00\x00\x00\x00")
                return
            port = struct.unpack("!H", self.recv_exact(2))[0]

            upstream = socket.create_connection((host, port), timeout=10.0)
            try:
                with AuthSocks5Server.lock:
                    AuthSocks5Server.hits += 1
                self.request.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00")
                relay_sockets(self.request, upstream)
            finally:
                upstream.close()
        except Exception:
            pass


def start_gateway(tmpdir: Path, name: str, port: int):
    db_path = tmpdir / f"{name}.sqlite"
    log_path = tmpdir / f"{name}.log"
    env = os.environ.copy()
    env.update(
        {
            "LISTEN_ADDR": f"127.0.0.1:{port}",
            "ADMIN_TOKEN": ADMIN_TOKEN,
            "MASTER_KEY": "p2p3-master-key-32-bytes-minimum",
            "DB_DSN": f"sqlite://{db_path.as_posix()}",
            "PRICE_SYNC_ENABLED": "false",
            "CODEX_CLIENT_VERSION_AUTO_SYNC": "false",
            "STATS_FLUSH_INTERVAL_MS": "200",
            "REQUEST_LOG_ARCHIVE_ENABLED": "false",
        }
    )
    log_file = open(log_path, "w+", encoding="utf-8")
    proc = subprocess.Popen(
        [backend_binary()],
        cwd=ROOT,
        env=env,
        stdout=log_file,
        stderr=subprocess.STDOUT,
    )
    return proc, log_file, log_path


def stop_gateway(proc, log_file):
    proc.terminate()
    try:
        proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)
    log_file.close()


def chat(base: str, key: str, model: str):
    status, headers, raw = http_req(
        "POST",
        f"{base}/v1/chat/completions",
        headers={"Authorization": f"Bearer {key}"},
        payload={
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
        },
        timeout=20.0,
    )
    parsed = json.loads(raw) if raw else {}
    return status, headers, parsed


def main():
    mock = ThreadingHTTPServer(("127.0.0.1", 0), MockUpstreamHandler)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    mock_port = mock.server_port

    http_proxy = ThreadingHTTPServer(("127.0.0.1", 0), AuthHttpProxyHandler)
    http_proxy.daemon_threads = True
    threading.Thread(target=http_proxy.serve_forever, daemon=True).start()
    http_proxy_port = http_proxy.server_port

    socks_proxy = AuthSocks5Server(("127.0.0.1", 0), AuthSocks5Handler)
    threading.Thread(target=socks_proxy.serve_forever, daemon=True).start()
    socks_port = socks_proxy.server_address[1]

    gw1_port = free_port()
    gw2_port = free_port()
    base1 = f"http://127.0.0.1:{gw1_port}"
    base2 = f"http://127.0.0.1:{gw2_port}"

    with tempfile.TemporaryDirectory(prefix="faro-p2p3-") as tmp:
        tmpdir = Path(tmp)
        proc1, log1, log1_path = start_gateway(tmpdir, "gw1", gw1_port)
        proc2 = log2 = None
        try:
            wait_ready(base1)

            # ------------------------------------------------------------------
            # 1. P2.1 Global Outbound Proxy + Masked Runtime Settings Display
            # ------------------------------------------------------------------
            global_proxy_url = (
                f"http://{HTTP_PROXY_USER}:{HTTP_PROXY_PASS}@127.0.0.1:{http_proxy_port}"
            )
            api(
                base1,
                "PATCH",
                "/runtime-settings",
                {"key": "outbound_proxy_url", "value": global_proxy_url},
            )
            rt = api(base1, "GET", "/runtime-settings")
            proxy_setting = next(
                s for s in rt["settings"] if s["key"] == "outbound_proxy_url"
            )
            assert HTTP_PROXY_PASS not in str(proxy_setting["value"]), (
                f"global proxy password leaked: {proxy_setting['value']}"
            )
            assert "****" in str(proxy_setting["value"]), proxy_setting

            # Create providers:
            # P1: inherits global HTTP proxy + cost_multiplier = 0.5
            p1 = api(
                base1,
                "POST",
                "/upstreams",
                {
                    "name": "OpenAI Proxy Half",
                    "provider_type": "openai_compatible",
                    "cost_multiplier": "0.5",
                    "endpoints": [
                        {
                            "name": "main",
                            "base_url": f"http://127.0.0.1:{mock_port}/openai/v1",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                    "keys": [
                        {
                            "name": "k1",
                            "secret": "sk-openai-half-1111",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )
            # P2: per-provider SOCKS5H proxy with auth
            socks_url = f"socks5h://{SOCKS_USER}:{SOCKS_PASS}@127.0.0.1:{socks_port}"
            p2 = api(
                base1,
                "POST",
                "/upstreams",
                {
                    "name": "OpenAI Socks5",
                    "provider_type": "openai_compatible",
                    "proxy_url": socks_url,
                    "endpoints": [
                        {
                            "name": "socks-ep",
                            "base_url": f"http://127.0.0.1:{mock_port}/openai/v1",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                    "keys": [
                        {
                            "name": "k2",
                            "secret": "sk-openai-socks-2222",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )
            # P3: per-provider "direct" bypass
            p3 = api(
                base1,
                "POST",
                "/upstreams",
                {
                    "name": "OpenAI Direct",
                    "provider_type": "openai_compatible",
                    "proxy_url": "direct",
                    "endpoints": [
                        {
                            "name": "direct-ep",
                            "base_url": f"http://127.0.0.1:{mock_port}/openai/v1",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                    "keys": [
                        {
                            "name": "k3",
                            "secret": "sk-openai-direct-3333",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )
            # P4: Anthropic + P5: Gemini for real model probes (direct)
            p4 = api(
                base1,
                "POST",
                "/upstreams",
                {
                    "name": "Anthropic Direct",
                    "provider_type": "anthropic",
                    "proxy_url": "direct",
                    "endpoints": [
                        {
                            "name": "ant-ep",
                            "base_url": f"http://127.0.0.1:{mock_port}/anthropic/v1",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                    "keys": [
                        {
                            "name": "k4",
                            "secret": "sk-ant-4444",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )
            p5 = api(
                base1,
                "POST",
                "/upstreams",
                {
                    "name": "Gemini Direct",
                    "provider_type": "gemini",
                    "proxy_url": "direct",
                    "endpoints": [
                        {
                            "name": "gem-ep",
                            "base_url": f"http://127.0.0.1:{mock_port}/gemini/v1beta",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                    "keys": [
                        {
                            "name": "k5",
                            "secret": "AIza-gem-5555",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )
            # P6: P3.3 Codex OAuth with quota_priority
            p6 = api(
                base1,
                "POST",
                "/upstreams",
                {
                    "name": "Codex Quota Priority",
                    "provider_type": "openai_codex_oauth",
                    "key_selection_strategy": "quota_priority",
                    "endpoints": [
                        {
                            "name": "codex-ep",
                            "base_url": "https://chatgpt.com/backend-api/codex",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )

            upstreams = api(base1, "GET", "/upstreams")
            p2_view = next(u for u in upstreams if u["provider"]["id"] == p2["id"])
            assert SOCKS_PASS not in str(p2_view["provider"]["proxy_url"]), (
                f"per-provider socks password leaked: {p2_view['provider']['proxy_url']}"
            )
            assert "****" in str(p2_view["provider"]["proxy_url"]), p2_view["provider"]
            assert "health_summary" in p2_view["provider"], (
                "missing health_summary on /upstreams provider"
            )
            p6_view = next(u for u in upstreams if u["provider"]["id"] == p6["id"])
            assert p6_view["provider"]["key_selection_strategy"] == "quota_priority"

            # Add model price for gpt-test: $1000/1M in + $2000/1M out => 1000 in + 1000 out = $3.00 base
            api(
                base1,
                "POST",
                "/prices",
                {
                    "model_name": "gpt-test",
                    "price_data": {
                        "schema_version": 2,
                        "unit": "usd_per_million_tokens",
                        "base": {
                            "input": "1000",
                            "output": "2000",
                            "cache_read": "0",
                            "cache_write": "0",
                        },
                        "tiers": [],
                    },
                },
            )

            # Route gpt-test explicitly to P1 (for backup round-trip verification too)
            api(
                base1,
                "PUT",
                "/model-route-policies",
                {
                    "model_name": "gpt-test",
                    "enabled": True,
                    "mode": "ordered",
                    "sticky": False,
                    "failover": True,
                    "model_fallback": False,
                    "targets": [
                        {
                            "provider_id": p1["id"],
                            "upstream_model": "gpt-test",
                            "enabled": True,
                            "priority": 10,
                            "weight": 1,
                        }
                    ],
                },
            )

            # Create dedicated API keys per provider so routing is deterministic
            key_p1 = api(
                base1,
                "POST",
                "/api-keys",
                {
                    "name": "key-half-price",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [p1["id"]],
                },
            )
            key_p2 = api(
                base1,
                "POST",
                "/api-keys",
                {
                    "name": "key-socks",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [p2["id"]],
                },
            )
            key_p3 = api(
                base1,
                "POST",
                "/api-keys",
                {
                    "name": "key-direct",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [p3["id"]],
                },
            )

            # Verify HTTP global proxy hit (P1)
            http_before = AuthHttpProxyHandler.hits
            st, _, body = chat(base1, key_p1["api_key"], "gpt-test")
            assert st == 200, f"P1 failed: {st} {body}"
            assert AuthHttpProxyHandler.hits > http_before, (
                "P1 did not route through global HTTP proxy"
            )

            # Verify per-provider SOCKS5 proxy hit (P2)
            socks_before = AuthSocks5Server.hits
            st, _, body = chat(base1, key_p2["api_key"], "gpt-socks")
            assert st == 200, f"P2 failed: {st} {body}"
            assert AuthSocks5Server.hits > socks_before, (
                "P2 did not route through SOCKS5 proxy"
            )

            # Verify "direct" bypass hits neither proxy (P3)
            http_before = AuthHttpProxyHandler.hits
            socks_before = AuthSocks5Server.hits
            st, _, body = chat(base1, key_p3["api_key"], "gpt-direct")
            assert st == 200, f"P3 failed: {st} {body}"
            assert AuthHttpProxyHandler.hits == http_before, "direct hit HTTP proxy"
            assert AuthSocks5Server.hits == socks_before, "direct hit SOCKS5 proxy"
            print("[PASS] P2.1 Outbound HTTP/SOCKS5 proxy + direct bypass + masking")

            # ------------------------------------------------------------------
            # 2. P2.3 Real Model Probes + Cost Multiplier
            # ------------------------------------------------------------------
            probe_oai = api(
                base1, "POST", f"/upstreams/{p3['id']}/test", {"model": "gpt-test"}
            )
            assert probe_oai["ok"] is True and probe_oai["status"] == 200, probe_oai
            assert "openai-ok:gpt-test" in (probe_oai.get("preview") or ""), probe_oai

            probe_ant = api(
                base1,
                "POST",
                f"/upstreams/{p4['id']}/test",
                {"model": "claude-sonnet-4-5"},
            )
            assert probe_ant["ok"] is True and probe_ant["status"] == 200, probe_ant
            assert "anthropic-probe-ok" in (probe_ant.get("preview") or ""), probe_ant

            probe_gem = api(
                base1,
                "POST",
                f"/upstreams/{p5['id']}/test",
                {"model": "gemini-2.5-flash"},
            )
            assert probe_gem["ok"] is True and probe_gem["status"] == 200, probe_gem
            assert "gemini-probe-ok" in (probe_gem.get("preview") or ""), probe_gem

            # Wait for log + stats flush and check cost_multiplier (0.5 * $3.00 = $1.50)
            time.sleep(0.8)
            logs = api(base1, "GET", f"/logs?page=1&page_size=25&api_key_id={key_p1['id']}")
            assert len(logs) >= 1, "expected request log for key_p1"
            p1_pricing = logs[0].get("pricing") or {}
            assert p1_pricing.get("cost_multiplier") == "0.5", p1_pricing
            assert float(p1_pricing["card"]["base"]["input"]) == 500.0, p1_pricing
            assert float(p1_pricing["card"]["base"]["output"]) == 1000.0, p1_pricing
            print("[PASS] P2.3 Real model probes (OpenAI/Anthropic/Gemini) + 0.5x cost_multiplier")

            # ------------------------------------------------------------------
            # 3. P2.2 CCH Stats Overview (`this_month`, `custom`, `cost_usd`, `by_api_key`, live)
            # ------------------------------------------------------------------
            ov_month = api(base1, "GET", "/stats/overview?period=this_month")
            assert abs(float(ov_month["pricing"]["estimated_cost_usd"]) - 1.5) < 1e-6, (
                ov_month["pricing"]
            )
            series_cost_sum = sum(
                float(b.get("cost_usd", 0.0)) for b in ov_month["series"]["points"]
            )
            assert abs(series_cost_sum - 1.5) < 1e-4, (
                f"expected series cost_usd sum ~ 1.5, got {series_cost_sum}"
            )
            by_key = ov_month["breakdown"].get("by_api_key") or []
            p1_key_row = next(
                (row for row in by_key if row["api_key_id"] == key_p1["id"]), None
            )
            assert p1_key_row is not None and p1_key_row["api_key_name"] == "key-half-price", by_key
            assert abs(float(p1_key_row["cost_usd"]) - 1.5) < 1e-6, p1_key_row
            assert len(ov_month["breakdown"].get("model_metrics") or []) >= 1
            assert len(ov_month["breakdown"].get("provider_metrics") or []) >= 1

            today_str = time.strftime("%Y-%m-%d")
            ov_custom = api(
                base1,
                "GET",
                f"/stats/overview?period=custom&start_date={today_str}&end_date={today_str}",
            )
            assert ov_custom["kpis"]["requests"] >= 3, ov_custom["kpis"]

            live = api(base1, "GET", "/stats/live")
            assert live["metrics"]["live_rpm"] >= 3, live
            assert live["metrics"]["live_tpm"] >= 2000, live
            assert "active_sessions" in live, live
            print("[PASS] P2.2 CCH stats overview (this_month/custom/cost_usd/by_api_key) + live metrics")

            # ------------------------------------------------------------------
            # 4. P3.2 API Key Windowed Budget + RPM + Max Concurrency
            # ------------------------------------------------------------------
            # 4a. Max concurrency = 1
            key_conc = api(
                base1,
                "POST",
                "/api-keys",
                {
                    "name": "key-conc-1",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [p3["id"]],
                    "policy_limits": {"max_concurrency": 1},
                },
            )
            conc_results = []

            def run_slow():
                conc_results.append(chat(base1, key_conc["api_key"], "slow-model"))

            t1 = threading.Thread(target=run_slow)
            t2 = threading.Thread(target=run_slow)
            t1.start()
            time.sleep(0.15)
            t2.start()
            t1.join()
            t2.join()
            statuses = sorted(r[0] for r in conc_results)
            assert statuses == [200, 429], f"expected [200, 429] for concurrency=1, got {conc_results}"
            rejected = next(r for r in conc_results if r[0] == 429)
            assert rejected[2]["error"]["code"] == "api_key_concurrency_limited", rejected
            assert rejected[2]["error"]["type"] == "rate_limit_error", rejected
            assert any(k.lower() == "retry-after" for k in rejected[1]), rejected[1]

            # 4b. RPM limit = 2
            key_rpm = api(
                base1,
                "POST",
                "/api-keys",
                {
                    "name": "key-rpm-2",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [p3["id"]],
                    "policy_limits": {"rpm_limit": 2},
                },
            )
            r1 = chat(base1, key_rpm["api_key"], "gpt-direct")
            r2 = chat(base1, key_rpm["api_key"], "gpt-direct")
            r3 = chat(base1, key_rpm["api_key"], "gpt-direct")
            assert r1[0] == 200 and r2[0] == 200 and r3[0] == 429, (r1[0], r2[0], r3)
            assert r3[2]["error"]["code"] == "api_key_rpm_limited", r3
            assert r3[2]["error"]["type"] == "rate_limit_error", r3
            assert any(k.lower() == "retry-after" for k in r3[1]), r3[1]

            # 4c. 5-hour rolling USD budget ($1.00 cap; single request to P1 costs $1.50)
            key_5h = api(
                base1,
                "POST",
                "/api-keys",
                {
                    "name": "key-5h-budget",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [p1["id"]],
                    "policy_limits": {"cost_5h_usd": "1.0"},
                },
            )
            b1 = chat(base1, key_5h["api_key"], "gpt-test")
            assert b1[0] == 200, b1
            time.sleep(0.6)
            b2 = chat(base1, key_5h["api_key"], "gpt-test")
            assert b2[0] == 429, f"expected 429 after exceeding 5h budget, got {b2}"
            assert b2[2]["error"]["code"] == "api_key_5h_limit_reached", b2
            assert b2[2]["error"]["type"] == "insufficient_quota", b2

            keys_list = api(base1, "GET", "/api-keys")
            k5h_view = next(k for k in keys_list if k["id"] == key_5h["id"])
            assert k5h_view["usage_limit_reached"] is True, k5h_view
            assert abs(float(k5h_view["window_usage"]["spend_5h_usd"]) - 1.5) < 1e-6, k5h_view
            print("[PASS] P3.2 API Key concurrency=1, rpm=2, and 5h rolling USD cap (429 + Retry-After)")

            # ------------------------------------------------------------------
            # 5. P3.1 Visual Config Backup & Validated Restore onto Fresh Instance 2
            # ------------------------------------------------------------------
            masked_backup = api(base1, "GET", "/config/backup?include_secrets=false")
            assert masked_backup["schema_version"] == 1
            assert masked_backup["include_secrets"] is False
            masked_dump = json.dumps(masked_backup)
            assert HTTP_PROXY_PASS not in masked_dump, "masked backup leaked global proxy pass"
            assert SOCKS_PASS not in masked_dump, "masked backup leaked socks pass"
            assert "sk-openai-half-1111" not in masked_dump, "masked backup leaked upstream secret"

            full_backup = api(base1, "GET", "/config/backup?include_secrets=true")
            assert full_backup["include_secrets"] is True
            assert len(full_backup["upstreams"]) >= 6

            proc2, log2, log2_path = start_gateway(tmpdir, "gw2", gw2_port)
            wait_ready(base2)

            dry = api(
                base2,
                "POST",
                "/config/restore",
                {"dry_run": True, "backup": full_backup},
            )
            assert dry["dry_run"] is True
            assert dry["upstreams_created"] >= 6, dry
            assert dry["routes_saved"] >= 1, dry
            assert dry["prices_upserted"] >= 1, dry
            assert len(api(base2, "GET", "/upstreams")) == 0, "dry_run must not mutate DB"

            applied = api(
                base2,
                "POST",
                "/config/restore",
                {"dry_run": False, "backup": full_backup},
            )
            assert applied["dry_run"] is False
            assert applied["upstreams_created"] >= 6, applied

            gw2_upstreams = api(base2, "GET", "/upstreams")
            restored_p1 = next(
                u for u in gw2_upstreams if u["provider"]["name"] == "OpenAI Proxy Half"
            )
            assert restored_p1["provider"]["cost_multiplier"] == "0.5", restored_p1["provider"]
            restored_p6 = next(
                u for u in gw2_upstreams if u["provider"]["name"] == "Codex Quota Priority"
            )
            assert restored_p6["provider"]["key_selection_strategy"] == "quota_priority"

            gw2_key = api(
                base2,
                "POST",
                "/api-keys",
                {
                    "name": "gw2-verify",
                    "enabled": True,
                    "log_enabled": True,
                    "allowed_provider_ids": [restored_p1["provider"]["id"]],
                },
            )
            http_before = AuthHttpProxyHandler.hits
            st, _, body = chat(base2, gw2_key["api_key"], "gpt-test")
            assert st == 200, f"restored gw2 request failed: {st} {body}"
            assert AuthHttpProxyHandler.hits > http_before, (
                "restored gw2 did not inherit restored global HTTP proxy"
            )
            print("[PASS] P3.1 Config Backup (masked & full) + Dry-Run + Restore onto clean instance")
            print("[PASS] P3.3 Codex OAuth quota_priority accepted & round-tripped")
            print("ALL PHASE 2 & PHASE 3 E2E REGRESSION CHECKS PASSED!")
        except Exception:
            for name, p in [("gw1", log1_path), ("gw2", tmpdir / "gw2.log")]:
                if p.exists():
                    print(f"--- {name} log tail ---", file=sys.stderr)
                    print(p.read_text(encoding="utf-8", errors="replace")[-3000:], file=sys.stderr)
            raise
        finally:
            stop_gateway(proc1, log1)
            if proc2 is not None and log2 is not None:
                stop_gateway(proc2, log2)
            mock.shutdown()
            http_proxy.shutdown()
            socks_proxy.shutdown()


if __name__ == "__main__":
    main()
