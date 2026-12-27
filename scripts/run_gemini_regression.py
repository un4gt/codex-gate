#!/usr/bin/env python3
"""End-to-end regression for native Google Gemini protocol support.

Verifies:
- Creating a `gemini` provider and syncing paginated `/models` (`models/gemini-*` -> `gemini-*`)
- `GET /v1beta/models` and `GET /v1beta/models/{model}` with `x-goog-api-key` and `?key=`
- `POST /v1beta/models/{model}:generateContent` (usage, cached tokens, thinking tokens, effort)
- `POST /v1beta/models/{model}:streamGenerateContent?alt=sse` (SSE streaming, TTFT, `?key=` stripped)
- `POST /v1beta/models/{model}:streamGenerateContent` (non-SSE JSON array streaming + usage metering)
- `POST /v1beta/models/{model}:countTokens` (native passthrough)
- Model routing alias rewriting in URL path without injecting `model` into the JSON body
- Native Google API error format on unauthorized / unknown model requests
- Request logs (`api_format = gemini`) and Prometheus metrics (`api_format="gemini"`)
"""
import json
import os
import signal
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DB_PATH = ROOT / 'data' / 'gemini_regression.sqlite'
BASE_URL = 'http://127.0.0.1:18084'
MOCK_URL = 'http://127.0.0.1:19094'
ADMIN_TOKEN = 'gemini-admin'
UPSTREAM_SECRET = 'AIza-mock-upstream-secret'
PRIMARY_MODEL = 'gemini-2.5-pro'
SECONDARY_MODEL = 'gemini-2.5-flash'
ALIAS_MODEL = 'gemini-auto'


def wait_http(url, timeout=20.0):
    deadline = time.time() + timeout
    last_error = None
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=2.0) as response:
                if 200 <= response.getcode() < 500:
                    return
        except Exception as error:
            last_error = error
        time.sleep(0.2)
    raise RuntimeError(f'timeout waiting for {url}: {last_error}')


def request_json(method, url, token=None, payload=None, timeout=20.0):
    body = None if payload is None else json.dumps(payload).encode('utf-8')
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = f'Bearer {token}'
    request = urllib.request.Request(url=url, method=method, data=body, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read()
            return json.loads(raw.decode('utf-8')) if raw else {}
    except urllib.error.HTTPError as error:
        raise RuntimeError(f'{method} {url} -> {error.code}: {error.read().decode("utf-8", "replace")}')


def request_http(method, url, headers=None, payload=None, timeout=30.0):
    body = None if payload is None else json.dumps(payload).encode('utf-8')
    merged = {}
    if payload is not None:
        merged['Content-Type'] = 'application/json'
    merged.update(headers or {})
    request = urllib.request.Request(url=url, method=method, data=body, headers=merged)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.getcode(), dict(response.headers), response.read().decode('utf-8', 'replace')
    except urllib.error.HTTPError as error:
        return error.code, dict(error.headers), error.read().decode('utf-8', 'replace')


def start_process(args, env=None, log_name='gemini_proc.log'):
    log_path = ROOT / 'data' / 'tmp' / log_name
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_file = open(log_path, 'w', encoding='utf-8')
    process = subprocess.Popen(
        args,
        cwd=ROOT,
        env=env,
        stdout=log_file,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    return process, log_file


def stop_process(process, log_file):
    try:
        if process.poll() is None:
            if os.name == 'nt':
                process.terminate()
            else:
                os.killpg(os.getpgid(process.pid), signal.SIGINT)
            process.wait(timeout=5)
    except Exception:
        try:
            if process.poll() is None:
                process.kill()
        except Exception:
            pass
    finally:
        log_file.close()


def prepare_clean_state():
    DB_PATH.parent.mkdir(parents=True, exist_ok=True)
    if DB_PATH.exists():
        DB_PATH.unlink()
    for suffix in ('-shm', '-wal'):
        path = Path(str(DB_PATH) + suffix)
        if path.exists():
            path.unlink()


def mock_requests():
    with urllib.request.urlopen(f'{MOCK_URL}/__admin/stats', timeout=5.0) as response:
        return json.loads(response.read().decode('utf-8'))['recent_requests']


def parse_sse(text):
    events = []
    for frame in text.replace('\r\n', '\n').split('\n\n'):
        data = [line[5:].strip() for line in frame.split('\n') if line.startswith('data:')]
        if not data:
            continue
        events.append(json.loads('\n'.join(data)))
    return events


def wait_for_logs(count, timeout=10.0):
    deadline = time.time() + timeout
    rows = []
    while time.time() < deadline:
        connection = sqlite3.connect(DB_PATH)
        try:
            rows = connection.execute(
                'SELECT api_format, upstream_api_format, model, span_kind, '
                'input_tokens, output_tokens, cache_read_input_tokens, '
                'reasoning_output_tokens, requested_reasoning_effort, http_status, usage_observed '
                'FROM request_logs ORDER BY time_ms ASC, id ASC'
            ).fetchall()
        finally:
            connection.close()
        if len(rows) >= count:
            return rows
        time.sleep(0.2)
    raise AssertionError(f'expected at least {count} request logs, got {rows}')


def backend_binary():
    name = 'backend.exe' if os.name == 'nt' else 'backend'
    for profile in ('debug', 'release'):
        candidate = ROOT / 'backend' / 'target' / profile / name
        if candidate.exists():
            return str(candidate)
    raise RuntimeError('backend binary not found; build backend first')


def main():
    prepare_clean_state()
    mock_proc, mock_log = start_process(
        [
            sys.executable,
            str(ROOT / 'scripts' / 'mock_upstream.py'),
            '--listen', '127.0.0.1:19094',
            '--default-format', 'gemini',
            '--default-body-text', 'gemini-hello-world',
            '--default-auth', UPSTREAM_SECRET,
            '--models-gemini', f'{PRIMARY_MODEL},{SECONDARY_MODEL}',
        ],
        log_name='gemini_mock.log',
    )
    gw_env = os.environ.copy()
    gw_env.update({
        'LISTEN_ADDR': '127.0.0.1:18084',
        'ADMIN_TOKEN': ADMIN_TOKEN,
        'MASTER_KEY': 'gemini-master-key',
        'DB_DSN': 'sqlite://./data/gemini_regression.sqlite',
        'STATIC_DIR': './frontend/dist',
        'PRICE_SYNC_ENABLED': 'false',
        'CODEX_CLIENT_VERSION_AUTO_SYNC': 'false',
        'STATS_FLUSH_INTERVAL_MS': '200',
        'REQUEST_LOG_ARCHIVE_ENABLED': 'false',
        'UPSTREAM_REQUEST_TIMEOUT_MS': '15000',
    })
    gw_proc, gw_log = start_process([backend_binary()], env=gw_env, log_name='gemini_gw.log')

    try:
        wait_http(f'{MOCK_URL}/__admin/stats')
        wait_http(f'{BASE_URL}/healthz')
        wait_http(f'{BASE_URL}/readyz')

        # 1. Create native Gemini provider with bare origin (should default to /v1beta)
        created_provider = request_json('POST', f'{BASE_URL}/api/v1/providers', ADMIN_TOKEN, {
            'name': 'Google Gemini Mock',
            'providerType': 'gemini',
            'enabled': True,
            'priority': 10,
            'weight': 1,
        })
        provider_id = created_provider['id']
        request_json('POST', f'{BASE_URL}/api/v1/providers/{provider_id}/endpoints', ADMIN_TOKEN, {
            'name': 'Primary',
            'baseUrl': MOCK_URL,
            'enabled': True,
            'priority': 10,
            'weight': 1,
        })
        request_json('POST', f'{BASE_URL}/api/v1/providers/{provider_id}/keys', ADMIN_TOKEN, {
            'name': 'Key 1',
            'secret': UPSTREAM_SECRET,
            'enabled': True,
            'priority': 10,
            'weight': 1,
        })

        # 2. Sync paginated models (`models/gemini-2.5-pro` + page 2 `models/gemini-2.5-flash`)
        sync_res = request_json('POST', f'{BASE_URL}/api/v1/providers/{provider_id}/models/sync', ADMIN_TOKEN, {})
        synced = {item['upstream_model'] for item in sync_res}
        assert synced == {PRIMARY_MODEL, SECONDARY_MODEL}, f'unexpected synced models: {sync_res}'

        # 3. Create route alias `gemini-auto` -> `gemini-2.5-pro`
        request_json('PUT', f'{BASE_URL}/api/v1/model-route-policies', ADMIN_TOKEN, {
            'model_name': ALIAS_MODEL,
            'enabled': True,
            'mode': 'ordered',
            'sticky': True,
            'failover': True,
            'targets': [
                {
                    'provider_id': provider_id,
                    'upstream_model': PRIMARY_MODEL,
                    'enabled': True,
                    'priority': 10,
                    'weight': 1,
                }
            ],
        })

        # 4. Create client API key authorized for Gemini provider
        created_key = request_json('POST', f'{BASE_URL}/api/v1/api-keys', ADMIN_TOKEN, {
            'name': 'gemini-client',
            'enabled': True,
            'log_enabled': True,
            'allowed_provider_ids': [provider_id],
        })
        client_key = created_key['api_key']

        # 5. Unauthorized request returns Google API error structure
        status, _, body = request_http('GET', f'{BASE_URL}/v1beta/models')
        assert status == 401, f'expected 401, got {status}: {body}'
        err_json = json.loads(body)
        assert err_json['error']['status'] == 'UNAUTHENTICATED', err_json
        assert err_json['error']['code'] == 401, err_json

        # 6. List models via x-goog-api-key and query ?key=
        status, _, body = request_http('GET', f'{BASE_URL}/v1beta/models', headers={'x-goog-api-key': client_key})
        assert status == 200, f'expected 200, got {status}: {body}'
        model_names = {item['name'] for item in json.loads(body)['models']}
        assert f'models/{PRIMARY_MODEL}' in model_names, model_names
        assert f'models/{SECONDARY_MODEL}' in model_names, model_names
        assert f'models/{ALIAS_MODEL}' in model_names, model_names

        status, _, body = request_http('GET', f'{BASE_URL}/v1beta/models/{PRIMARY_MODEL}?key={client_key}')
        assert status == 200, f'expected 200, got {status}: {body}'
        assert json.loads(body)['name'] == f'models/{PRIMARY_MODEL}'

        # 7. Non-streaming generateContent with thinkingConfig
        gen_payload = {
            'contents': [{'role': 'user', 'parts': [{'text': 'hello'}]}],
            'generationConfig': {'thinkingConfig': {'thinkingLevel': 'HIGH'}},
        }
        status, _, body = request_http(
            'POST',
            f'{BASE_URL}/v1beta/models/{PRIMARY_MODEL}:generateContent',
            headers={'x-goog-api-key': client_key, 'x-goog-api-client': 'gemini-cli/1.0'},
            payload=gen_payload,
        )
        assert status == 200, f'generateContent failed: {status} {body}'
        gen_json = json.loads(body)
        assert gen_json['candidates'][0]['content']['parts'][0]['text'] == 'gemini-hello-world'

        # Verify upstream received x-goog-api-key (not Authorization) and x-goog-api-client
        reqs = mock_requests()
        gen_req = reqs[-1]
        assert gen_req['path'] == f'/v1beta/models/{PRIMARY_MODEL}:generateContent', gen_req
        assert gen_req['x_goog_api_key'] == UPSTREAM_SECRET, gen_req
        assert gen_req['authorization'] is None, gen_req
        assert gen_req['x_goog_api_client'] == 'gemini-cli/1.0', gen_req

        # 8. Streaming SSE via alias + ?key=client_key&alt=sse (verify ?key= stripped and alias rewritten in path only)
        status, headers, body = request_http(
            'POST',
            f'{BASE_URL}/v1beta/models/{ALIAS_MODEL}:streamGenerateContent?key={client_key}&alt=sse',
            payload={'contents': [{'role': 'user', 'parts': [{'text': 'stream me'}]}]},
        )
        assert status == 200, f'streamGenerateContent SSE failed: {status} {body}'
        events = parse_sse(body)
        assert len(events) == 2, events
        combined = ''.join(e['candidates'][0]['content']['parts'][0]['text'] for e in events)
        assert combined == 'gemini-hello-world', combined
        sse_req = mock_requests()[-1]
        assert sse_req['path'] == f'/v1beta/models/{PRIMARY_MODEL}:streamGenerateContent?alt=sse', sse_req
        assert 'model' not in sse_req['payload'], f'must not inject model into Gemini JSON body: {sse_req}'
        assert client_key not in sse_req['path'], f'client key leaked to upstream path: {sse_req}'

        # 9. Non-SSE JSON array streaming
        status, _, body = request_http(
            'POST',
            f'{BASE_URL}/v1beta/models/{SECONDARY_MODEL}:streamGenerateContent',
            headers={'x-goog-api-key': client_key},
            payload={'contents': [{'role': 'user', 'parts': [{'text': 'json stream'}]}]},
        )
        assert status == 200, f'streamGenerateContent JSON failed: {status} {body}'
        arr = json.loads(body)
        assert isinstance(arr, list) and len(arr) == 2, arr

        # 10. Native countTokens passthrough
        status, _, body = request_http(
            'POST',
            f'{BASE_URL}/v1beta/models/{ALIAS_MODEL}:countTokens',
            headers={'x-goog-api-key': client_key},
            payload={'contents': [{'role': 'user', 'parts': [{'text': 'count me'}]}]},
        )
        assert status == 200, f'countTokens failed: {status} {body}'
        assert json.loads(body) == {'totalTokens': 64}, body
        count_req = mock_requests()[-1]
        assert count_req['path'] == f'/v1beta/models/{PRIMARY_MODEL}:countTokens', count_req

        # 11. Verify telemetry logs & metrics
        logs = wait_for_logs(4)
        # Log 0: generateContent (120 prompt - 50 cached = 70 input, 15+25 = 40 output, 50 cache_read, 25 reasoning, effort='high')
        assert logs[0] == ('gemini', 'gemini', PRIMARY_MODEL, 'request', 70, 40, 50, 25, 'high', 200, 1), logs[0]
        # Log 1: SSE streamGenerateContent via alias (100 - 40 = 60 input, 12+20 = 32 output, 40 cache_read, 20 reasoning)
        assert logs[1] == ('gemini', 'gemini', ALIAS_MODEL, 'request', 60, 32, 40, 20, None, 200, 1), logs[1]
        # Log 2: JSON array streamGenerateContent (90 - 30 = 60 input, 10+5 = 15 output, 30 cache_read, 5 reasoning)
        assert logs[2] == ('gemini', 'gemini', SECONDARY_MODEL, 'request', 60, 15, 30, 5, None, 200, 1), logs[2]
        # Log 3: countTokens
        assert logs[3][0:4] == ('gemini', 'gemini', ALIAS_MODEL, 'count_tokens'), logs[3]
        assert logs[3][9] == 200, logs[3]

        # Admin logs filter with api_format=gemini
        filtered_logs = request_json('GET', f'{BASE_URL}/api/v1/logs?api_format=gemini&page=1&page_size=25', ADMIN_TOKEN)
        assert len(filtered_logs) >= 4, filtered_logs

        # Prometheus metrics include api_format="gemini"
        status, _, metrics_text = request_http('GET', f'{BASE_URL}/metrics')
        assert status == 200
        assert 'faro_requests_total{api_format="gemini",result="ok"} 3' in metrics_text, metrics_text

        print('ALL GEMINI REGRESSION CHECKS PASSED')
    except Exception:
        print('--- gateway log tail ---', file=sys.stderr)
        try:
            print((ROOT / 'data' / 'tmp' / 'gemini_gw.log').read_text(encoding='utf-8')[-4000:], file=sys.stderr)
        except Exception:
            pass
        print('--- mock log tail ---', file=sys.stderr)
        try:
            print((ROOT / 'data' / 'tmp' / 'gemini_mock.log').read_text(encoding='utf-8')[-4000:], file=sys.stderr)
        except Exception:
            pass
        raise
    finally:
        stop_process(gw_proc, gw_log)
        stop_process(mock_proc, mock_log)


if __name__ == '__main__':
    main()
