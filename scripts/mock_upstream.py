#!/usr/bin/env python3
import argparse
import json
import socket
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse


def parse_args():
    parser = argparse.ArgumentParser(description='Local mock upstream for Faro validation.')
    parser.add_argument('--listen', default='127.0.0.1:19090')
    parser.add_argument('--default-format', choices=['chat', 'responses', 'messages', 'gemini'], default='chat')
    parser.add_argument('--default-status', type=int, default=200)
    parser.add_argument('--default-body-text', default='mock-ok')
    parser.add_argument('--default-auth', default='')
    parser.add_argument('--default-delay-ms', type=int, default=0)
    parser.add_argument(
        '--route',
        action='append',
        default=[],
        help='path_prefix|status|body_text|auth|delay_ms|format|error_type',
    )
    parser.add_argument('--models-chat', default='gpt-4o-mini,gpt-4.1-mini')
    parser.add_argument('--models-responses', default='gpt-4.1-mini')
    parser.add_argument('--models-messages', default='claude-sonnet-4-5')
    parser.add_argument('--models-gemini', default='gemini-2.5-pro,gemini-2.5-flash')
    parser.add_argument(
        '--tool-mode',
        choices=['auto', 'never', 'prompt-trigger'],
        default='auto',
        help='Controls mock tool-call emission when tools are declared in requests',
    )
    return parser.parse_args()


class RouteConfig:
    def __init__(self, path_prefix, status, body_text, auth, delay_ms, response_format, error_type):
        self.path_prefix = path_prefix
        self.status = status
        self.body_text = body_text
        self.auth = auth
        self.delay_ms = delay_ms
        self.response_format = response_format
        self.error_type = error_type
        self.hits = 0


class MockState:
    def __init__(self, default_route, routes):
        self.default_route = default_route
        self.routes = routes
        self.lock = threading.Lock()
        self.recent_requests = []

    def resolve(self, path):
        for route in self.routes:
            if path.startswith(route.path_prefix):
                return route
        return self.default_route

    def note_hit(self, route):
        with self.lock:
            route.hits += 1

    def reset(self):
        with self.lock:
            self.recent_requests = []
            for route in self.routes + [self.default_route]:
                route.hits = 0

    def note_request(self, method, path, payload, headers):
        with self.lock:
            self.recent_requests.append({
                'method': method,
                'path': path,
                'model': payload.get('model'),
                'stream': payload.get('stream', False),
                'has_tools': bool(payload.get('tools')),
                'user_agent': headers.get('User-Agent'),
                'prompt_cache_key': payload.get('prompt_cache_key'),
                'session_id': headers.get('session-id'),
                'authorization': headers.get('Authorization'),
                'x_api_key': headers.get('x-api-key'),
                'x_goog_api_key': headers.get('x-goog-api-key'),
                'x_goog_api_client': headers.get('x-goog-api-client'),
                'anthropic_version': headers.get('anthropic-version'),
                'anthropic_beta': headers.get('anthropic-beta'),
                'payload': payload,
            })
            self.recent_requests = self.recent_requests[-20:]

    def snapshot(self):
        with self.lock:
            items = []
            for route in self.routes + [self.default_route]:
                items.append({
                    'path_prefix': route.path_prefix,
                    'status': route.status,
                    'body_text': route.body_text,
                    'auth': route.auth,
                    'delay_ms': route.delay_ms,
                    'response_format': route.response_format,
                    'error_type': route.error_type,
                    'hits': route.hits,
                })
            return {
                'routes': items,
                'recent_requests': list(self.recent_requests),
            }


def parse_route(raw, default_format):
    parts = raw.split('|')
    while len(parts) < 7:
        parts.append('')
    path_prefix, status, body_text, auth, delay_ms, response_format, error_type = parts[:7]
    if not path_prefix:
        raise ValueError(f'invalid route, missing path_prefix: {raw}')
    return RouteConfig(
        path_prefix=path_prefix,
        status=int(status or 200),
        body_text=body_text or 'mock-ok',
        auth=auth or '',
        delay_ms=int(delay_ms or 0),
        response_format=(response_format or default_format),
        error_type=error_type or '',
    )


class MockHandler(BaseHTTPRequestHandler):
    server_version = 'Faro-mock/0.1'
    protocol_version = 'HTTP/1.1'

    def setup(self):
        super().setup()
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def do_GET(self):
        parsed = urlparse(self.path)
        if parsed.path.endswith('/models'):
            self.server.state.note_request('GET', self.path, {}, self.headers)
            return self.handle_models(parsed.path, parsed.query)
        if self.path.startswith('/__admin/stats'):
            return self.handle_stats()
        self.respond_not_found()

    def do_POST(self):
        parsed = urlparse(self.path)
        path = parsed.path
        if path == '/__admin/reset':
            self.server.state.reset()
            self.respond_json(200, {'ok': True})
            return
        query = parse_qs(parsed.query)
        route = self.server.state.resolve(path)
        self.server.state.note_hit(route)

        content_length = int(self.headers.get('Content-Length', '0') or '0')
        body = self.rfile.read(content_length) if content_length > 0 else b''
        auth = self.headers.get('Authorization', '')
        api_key = self.headers.get('x-api-key', '')
        goog_api_key = self.headers.get('x-goog-api-key', '')
        try:
            payload = json.loads(body.decode('utf-8')) if body else {}
        except Exception:
            payload = {}
        self.server.state.note_request('POST', self.path, payload, self.headers)

        if route.delay_ms > 0:
            time.sleep(route.delay_ms / 1000.0)

        if route.auth and auth != f'Bearer {route.auth}' and api_key != route.auth and goog_api_key != route.auth:
            self.respond_json(401, {
                'error': {
                    'code': 401,
                    'status': 'UNAUTHENTICATED',
                    'message': 'invalid upstream credential',
                    'type': 'invalid_api_key',
                }
            })
            return

        if route.status >= 400:
            is_gemini_err = (
                path.endswith(':generateContent')
                or path.endswith(':streamGenerateContent')
                or path.endswith(':countTokens')
                or route.response_format == 'gemini'
            )
            err_body = {
                'message': route.body_text,
                'type': route.error_type or f'http_{route.status}',
            }
            if is_gemini_err:
                err_body['code'] = route.status
                err_body['status'] = route.error_type or f'HTTP_{route.status}'
            self.respond_json(route.status, {'error': err_body})
            return

        response_format = route.response_format
        is_gemini = (
            path.endswith(':generateContent')
            or path.endswith(':streamGenerateContent')
            or path.endswith(':countTokens')
            or response_format == 'gemini'
        )
        is_messages = path.endswith('/messages') or path.endswith('/messages/count_tokens')
        if is_gemini and path.endswith(':countTokens'):
            self.respond_json(200, {'totalTokens': 64})
        elif is_gemini and path.endswith(':streamGenerateContent'):
            alt = (query.get('alt') or [''])[0].lower()
            if alt == 'sse':
                self.respond_gemini_sse(route.body_text)
            else:
                self.respond_json(200, build_gemini_stream_array(route.body_text))
        elif is_gemini:
            self.respond_json(200, build_gemini_body(route.body_text))
        elif is_messages and path.endswith('/messages/count_tokens'):
            self.respond_json(200, {'input_tokens': 42})
        elif is_messages:
            if payload.get('stream'):
                self.respond_messages_sse(route.body_text, payload)
            else:
                self.respond_json(200, build_messages_body(route.body_text, body))
        elif payload.get('stream') and response_format == 'chat' and not path.endswith('/responses'):
            self.respond_chat_sse(route.body_text, payload)
        elif response_format == 'responses' or path.endswith('/responses'):
            if payload.get('stream'):
                self.respond_responses_sse(route.body_text, payload)
            else:
                self.respond_json(200, build_responses_body(route.body_text, body))
        else:
            self.respond_json(200, build_chat_body(route.body_text, body))

    def log_message(self, fmt, *args):
        return

    def handle_stats(self):
        snapshot = self.server.state.snapshot()
        snapshot['time_ms'] = int(time.time() * 1000)
        self.respond_json(200, snapshot)

    def handle_models(self, path, query_raw):
        route = self.server.state.resolve(path)
        self.server.state.note_hit(route)
        if route.delay_ms > 0:
            time.sleep(route.delay_ms / 1000.0)
        auth = self.headers.get('Authorization', '')
        api_key = self.headers.get('x-api-key', '')
        goog_api_key = self.headers.get('x-goog-api-key', '')
        if route.auth and auth != f'Bearer {route.auth}' and api_key != route.auth and goog_api_key != route.auth:
            self.respond_json(401, {
                'error': {
                    'message': 'invalid upstream credential',
                    'type': 'invalid_api_key',
                }
            }, {
                'X-Upstream-Error': 'authentication-failed',
                'Set-Cookie': 'upstream_session=unsafe',
                'Connection': 'X-Remove-Me',
                'X-Remove-Me': 'unsafe',
            })
            return
        if route.status >= 400:
            self.respond_json(route.status, {
                'error': {
                    'message': route.body_text,
                    'type': route.error_type or f'http_{route.status}',
                }
            })
            return
        query = parse_qs(query_raw)
        requested_format = (query.get('api_format') or [route.response_format])[0]
        if goog_api_key or requested_format == 'gemini' or '/v1beta/' in path or '/gemini/' in path:
            models = self.server.gemini_models
            page_token = (query.get('pageToken') or [''])[0]
            if len(models) > 1 and not page_token:
                page = models[:1]
                next_token = 'page-2'
            elif page_token == 'page-2':
                page = models[1:]
                next_token = None
            else:
                page = models
                next_token = None
            payload = {
                'models': [
                    {
                        'name': f'models/{model_id}',
                        'displayName': model_id,
                        'supportedGenerationMethods': ['generateContent', 'countTokens'],
                    }
                    for model_id in page
                ]
            }
            if next_token:
                payload['nextPageToken'] = next_token
            self.respond_json(200, payload)
            return
        if self.headers.get('anthropic-version') or (api_key and not auth):
            models = self.server.messages_models
            data = [
                {
                    'type': 'model',
                    'id': model_id,
                    'display_name': model_id,
                    'created_at': '1970-01-01T00:00:00Z',
                }
                for model_id in models
            ]
            self.respond_json(200, {
                'data': data,
                'has_more': False,
                'first_id': models[0] if models else None,
                'last_id': models[-1] if models else None,
            })
            return
        models = (
            self.server.responses_models
            if requested_format == 'responses'
            else self.server.chat_models
        )
        data = [
            {
                'id': model_id,
                'object': 'model',
                'created': 0,
                'owned_by': 'mock-upstream',
            }
            for model_id in models
        ]
        self.respond_json(200, {
            'object': 'list',
            'data': data,
        })

    def respond_not_found(self):
        self.respond_json(404, {'error': {'message': 'not found', 'type': 'not_found'}})

    def respond_json(self, status, payload, headers=None):
        raw = json.dumps(payload, ensure_ascii=False).encode('utf-8')
        self.send_response(status)
        self.send_header('Content-Type', 'application/json; charset=utf-8')
        self.send_header('Content-Length', str(len(raw)))
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(raw)

    def respond_messages_sse(self, body_text, payload):
        model = payload.get('model') or 'unknown'
        has_tool_output = any(
            isinstance(message, dict)
            and any(
                isinstance(block, dict) and block.get('type') == 'tool_result'
                for block in (message.get('content') if isinstance(message.get('content'), list) else [])
            )
            for message in payload.get('messages', [])
        )
        tools = payload.get('tools') or []
        tool_mode = getattr(self.server, 'tool_mode', 'auto')
        emit_tool = should_emit_tool(tool_mode, payload, has_tool_output)
        effective_text = 'FARO_TOOL_ROUNDTRIP_OK' if (tool_mode == 'prompt-trigger' and has_tool_output) else body_text
        events = [
            {
                'type': 'message_start',
                'message': {
                    'id': 'msg_mock_stream',
                    'type': 'message',
                    'role': 'assistant',
                    'model': model,
                    'content': [],
                    'stop_reason': None,
                    'usage': {
                        'input_tokens': 10,
                        'output_tokens': 1,
                        'cache_read_input_tokens': 90,
                        'cache_creation_input_tokens': 3,
                    },
                },
            },
            {
                'type': 'content_block_start',
                'index': 0,
                'content_block': {'type': 'text', 'text': ''},
            },
        ]
        if emit_tool:
            name = tools[0].get('name') or 'mock_tool'
            arguments = json.dumps({'input': 'mock'}, separators=(',', ':'))
            mid = max(1, len(arguments) // 2)
            events.extend([
                {
                    'type': 'content_block_delta',
                    'index': 0,
                    'delta': {'type': 'text_delta', 'text': 'calling '},
                },
                {'type': 'content_block_stop', 'index': 0},
                {
                    'type': 'content_block_start',
                    'index': 1,
                    'content_block': {
                        'type': 'tool_use',
                        'id': 'tool_mock_1',
                        'name': name,
                        'input': {},
                    },
                },
                {
                    'type': 'content_block_delta',
                    'index': 1,
                    'delta': {'type': 'input_json_delta', 'partial_json': arguments[:mid]},
                },
                {
                    'type': 'content_block_delta',
                    'index': 1,
                    'delta': {'type': 'input_json_delta', 'partial_json': arguments[mid:]},
                },
                {'type': 'content_block_stop', 'index': 1},
                {
                    'type': 'message_delta',
                    'delta': {'stop_reason': 'tool_use', 'stop_sequence': None},
                    'usage': {'output_tokens': 5},
                },
            ])
        else:
            mid = max(1, len(effective_text) // 2)
            for text in (effective_text[:mid], effective_text[mid:]):
                if text:
                    events.append({
                        'type': 'content_block_delta',
                        'index': 0,
                        'delta': {'type': 'text_delta', 'text': text},
                    })
            events.extend([
                {'type': 'content_block_stop', 'index': 0},
                {
                    'type': 'message_delta',
                    'delta': {'stop_reason': 'end_turn', 'stop_sequence': None},
                    'usage': {'output_tokens': 5},
                },
            ])
        events.append({'type': 'message_stop'})
        raw = ''.join(
            f'event: {event["type"]}\r\ndata: {json.dumps(event, ensure_ascii=False)}\r\n\r\n'
            for event in events
        ).encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
        self.send_header('Cache-Control', 'no-cache')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        for offset in range(0, len(raw), 23):
            self.wfile.write(raw[offset:offset + 23])
            self.wfile.flush()

    def respond_chat_sse(self, body_text, payload):
        model = payload.get('model') or 'unknown'
        has_tool_output = any(
            message.get('role') == 'tool'
            for message in payload.get('messages', [])
            if isinstance(message, dict)
        )
        tools = payload.get('tools') or []
        tool_mode = getattr(self.server, 'tool_mode', 'auto')
        emit_tool = should_emit_tool(tool_mode, payload, has_tool_output)
        effective_text = 'FARO_TOOL_ROUNDTRIP_OK' if (tool_mode == 'prompt-trigger' and has_tool_output) else body_text
        chunks = [{
            'id': 'chatcmpl-mock-stream',
            'object': 'chat.completion.chunk',
            'created': int(time.time()),
            'model': model,
            'choices': [{'index': 0, 'delta': {'role': 'assistant'}, 'finish_reason': None}],
        }]
        if emit_tool:
            function = tools[0].get('function', {})
            name = function.get('name', 'mock_tool')
            properties = function.get('parameters', {}).get('properties', {})
            if 'cmd' in properties:
                arguments = json.dumps({'cmd': 'echo mock'}, separators=(',', ':'))
            elif 'command' in properties:
                arguments = json.dumps({'command': 'echo mock'}, separators=(',', ':'))
            else:
                arguments = json.dumps({'input': 'echo mock'}, separators=(',', ':'))
            midpoint = max(1, len(arguments) // 2)
            chunks.extend([
                {
                    'id': 'chatcmpl-mock-stream',
                    'object': 'chat.completion.chunk',
                    'created': int(time.time()),
                    'model': model,
                    'choices': [{'index': 0, 'delta': {'tool_calls': [{
                        'index': 0,
                        'id': 'call_mock_1',
                        'type': 'function',
                        'function': {'name': name, 'arguments': arguments[:midpoint]},
                    }]}, 'finish_reason': None}],
                },
                {
                    'id': 'chatcmpl-mock-stream',
                    'object': 'chat.completion.chunk',
                    'created': int(time.time()),
                    'model': model,
                    'choices': [{'index': 0, 'delta': {'tool_calls': [{
                        'index': 0,
                        'function': {'arguments': arguments[midpoint:]},
                    }]}, 'finish_reason': 'tool_calls'}],
                },
            ])
        else:
            midpoint = max(1, len(effective_text) // 2)
            for text in (effective_text[:midpoint], effective_text[midpoint:]):
                if text:
                    chunks.append({
                        'id': 'chatcmpl-mock-stream',
                        'object': 'chat.completion.chunk',
                        'created': int(time.time()),
                        'model': model,
                        'choices': [{'index': 0, 'delta': {'content': text}, 'finish_reason': None}],
                    })
            chunks.append({
                'id': 'chatcmpl-mock-stream',
                'object': 'chat.completion.chunk',
                'created': int(time.time()),
                'model': model,
                'choices': [{'index': 0, 'delta': {}, 'finish_reason': 'stop'}],
            })
        chunks.append({
            'id': 'chatcmpl-mock-stream',
            'object': 'chat.completion.chunk',
            'created': int(time.time()),
            'model': model,
            'choices': [],
            'usage': {
                'prompt_tokens': 12,
                'completion_tokens': 5,
                'total_tokens': 17,
                'prompt_tokens_details': {'cached_tokens': 2, 'cache_creation_tokens': 1},
            },
        })
        events = ''.join(
            f'data: {json.dumps(chunk, ensure_ascii=False)}\r\n\r\n'
            for chunk in chunks
        ) + 'data: [DONE]\r\n\r\n'
        raw = events.encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
        self.send_header('Cache-Control', 'no-cache')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        for offset in range(0, len(raw), 17):
            self.wfile.write(raw[offset:offset + 17])
            self.wfile.flush()

    def respond_responses_sse(self, body_text, payload):
        model = payload.get('model') or 'unknown'
        created_at = int(time.time())
        resp_id = 'resp_mock_stream'
        inputs = payload.get('input') if isinstance(payload.get('input'), list) else []
        has_tool_output = any(
            isinstance(item, dict) and item.get('type') == 'function_call_output'
            for item in inputs
        )
        tools = payload.get('tools') or []
        tool_mode = getattr(self.server, 'tool_mode', 'auto')
        emit_tool = should_emit_tool(tool_mode, payload, has_tool_output)
        effective_text = 'FARO_TOOL_ROUNDTRIP_OK' if (tool_mode == 'prompt-trigger' and has_tool_output) else body_text

        base_response = {
            'id': resp_id,
            'object': 'response',
            'created_at': created_at,
            'status': 'in_progress',
            'model': model,
            'output': [],
        }
        usage = {
            'input_tokens': 14,
            'output_tokens': 6,
            'total_tokens': 20,
            'input_tokens_details': {'cached_tokens': 2},
            'output_tokens_details': {'reasoning_tokens': 0},
        }

        events = []

        def push(event_type, extra):
            seq = len(events)
            obj = {'type': event_type, 'sequence_number': seq}
            obj.update(extra)
            events.append((event_type, obj))

        push('response.created', {'response': dict(base_response)})
        push('response.in_progress', {'response': dict(base_response)})

        if emit_tool:
            fn = tools[0] if isinstance(tools[0], dict) else {}
            name = fn.get('name') or (fn.get('function') or {}).get('name') or 'mock_tool'
            arguments = json.dumps({'command': 'echo mock'}, separators=(',', ':'))
            mid = max(1, len(arguments) // 2)
            item_id = 'fc_mock_1'
            call_id = 'call_mock_1'
            item_in_progress = {
                'id': item_id,
                'type': 'function_call',
                'status': 'in_progress',
                'call_id': call_id,
                'name': name,
                'arguments': '',
            }
            item_done = dict(item_in_progress, status='completed', arguments=arguments)
            push('response.output_item.added', {'output_index': 0, 'item': item_in_progress})
            push('response.function_call_arguments.delta', {'item_id': item_id, 'output_index': 0, 'delta': arguments[:mid]})
            push('response.function_call_arguments.delta', {'item_id': item_id, 'output_index': 0, 'delta': arguments[mid:]})
            push('response.function_call_arguments.done', {'item_id': item_id, 'output_index': 0, 'arguments': arguments})
            push('response.output_item.done', {'output_index': 0, 'item': item_done})
            completed = dict(base_response, status='completed', output=[item_done], usage=usage)
            push('response.completed', {'response': completed})
        else:
            item_id = 'msg_mock_1'
            mid = max(1, len(effective_text) // 2)
            part_empty = {'type': 'output_text', 'text': '', 'annotations': []}
            part_done = {'type': 'output_text', 'text': effective_text, 'annotations': []}
            msg_in_progress = {
                'id': item_id,
                'type': 'message',
                'status': 'in_progress',
                'role': 'assistant',
                'content': [],
            }
            msg_done = {
                'id': item_id,
                'type': 'message',
                'status': 'completed',
                'role': 'assistant',
                'content': [part_done],
            }
            push('response.output_item.added', {'output_index': 0, 'item': msg_in_progress})
            push('response.content_part.added', {'item_id': item_id, 'output_index': 0, 'content_index': 0, 'part': part_empty})
            for chunk_text in (effective_text[:mid], effective_text[mid:]):
                if chunk_text:
                    push('response.output_text.delta', {'item_id': item_id, 'output_index': 0, 'content_index': 0, 'delta': chunk_text})
            push('response.output_text.done', {'item_id': item_id, 'output_index': 0, 'content_index': 0, 'text': effective_text})
            push('response.content_part.done', {'item_id': item_id, 'output_index': 0, 'content_index': 0, 'part': part_done})
            push('response.output_item.done', {'output_index': 0, 'item': msg_done})
            completed = dict(base_response, status='completed', output=[msg_done], usage=usage)
            push('response.completed', {'response': completed})

        raw = ''.join(
            f'event: {etype}\r\ndata: {json.dumps(obj, ensure_ascii=False)}\r\n\r\n'
            for etype, obj in events
        ).encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
        self.send_header('Cache-Control', 'no-cache')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        for offset in range(0, len(raw), 29):
            self.wfile.write(raw[offset:offset + 29])
            self.wfile.flush()

    def respond_gemini_sse(self, body_text):
        mid = max(1, len(body_text) // 2)
        chunks = [
            {
                'candidates': [{
                    'index': 0,
                    'content': {
                        'role': 'model',
                        'parts': [{'text': body_text[:mid]}],
                    },
                }],
                'usageMetadata': {
                    'promptTokenCount': 100,
                    'cachedContentTokenCount': 40,
                    'candidatesTokenCount': 4,
                    'thoughtsTokenCount': 10,
                    'totalTokenCount': 114,
                },
            },
            {
                'candidates': [{
                    'index': 0,
                    'content': {
                        'role': 'model',
                        'parts': [{'text': body_text[mid:] or '!'}],
                    },
                    'finishReason': 'STOP',
                }],
                'usageMetadata': {
                    'promptTokenCount': 100,
                    'cachedContentTokenCount': 40,
                    'candidatesTokenCount': 12,
                    'thoughtsTokenCount': 20,
                    'totalTokenCount': 132,
                },
            },
        ]
        raw = ''.join(
            f'data: {json.dumps(chunk, ensure_ascii=False)}\r\n\r\n'
            for chunk in chunks
        ).encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
        self.send_header('Cache-Control', 'no-cache')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        for offset in range(0, len(raw), 19):
            self.wfile.write(raw[offset:offset + 19])
            self.wfile.flush()


def payload_contains_sentinel(payload, sentinel):
    try:
        return sentinel in json.dumps(payload, ensure_ascii=False)
    except Exception:
        return False


def should_emit_tool(tool_mode, payload, has_tool_output):
    tools = payload.get('tools') or []
    if not tools or has_tool_output:
        return False
    if tool_mode == 'never':
        return False
    if tool_mode == 'prompt-trigger':
        return payload_contains_sentinel(payload, 'FARO_TRIGGER_TOOL')
    return True


def build_chat_body(body_text, request_body):
    model = 'unknown'
    try:
        payload = json.loads(request_body.decode('utf-8')) if request_body else {}
        model = payload.get('model') or model
    except Exception:
        payload = {}
    return {
        'id': 'chatcmpl-mock',
        'object': 'chat.completion',
        'created': int(time.time()),
        'model': model,
        'choices': [
            {
                'index': 0,
                'finish_reason': 'stop',
                'message': {
                    'role': 'assistant',
                    'content': body_text,
                },
            }
        ],
        'usage': {
            'prompt_tokens': 12,
            'completion_tokens': 5,
            'total_tokens': 17,
            'prompt_tokens_details': {
                'cached_tokens': 2,
                'cache_creation_tokens': 1,
            },
        },
    }


def build_messages_body(body_text, request_body):
    model = 'unknown'
    try:
        payload = json.loads(request_body.decode('utf-8')) if request_body else {}
        model = payload.get('model') or model
    except Exception:
        payload = {}
    return {
        'id': 'msg_mock',
        'type': 'message',
        'role': 'assistant',
        'model': model,
        'content': [{'type': 'text', 'text': body_text}],
        'stop_reason': 'end_turn',
        'stop_sequence': None,
        'usage': {
            'input_tokens': 10,
            'output_tokens': 5,
            'cache_read_input_tokens': 90,
            'cache_creation_input_tokens': 3,
            'output_tokens_details': {'thinking_tokens': 2},
        },
    }


def build_responses_body(body_text, request_body):
    model = 'unknown'
    try:
        payload = json.loads(request_body.decode('utf-8')) if request_body else {}
        model = payload.get('model') or model
    except Exception:
        payload = {}
    return {
        'id': 'resp-mock',
        'object': 'response',
        'created_at': int(time.time()),
        'model': model,
        'output': [
            {
                'type': 'message',
                'role': 'assistant',
                'content': [
                    {
                        'type': 'output_text',
                        'text': body_text,
                    }
                ],
            }
        ],
        'usage': {
            'input_tokens': 9,
            'output_tokens': 4,
            'input_tokens_details': {
                'cached_tokens': 1,
                'cache_creation_tokens': 1,
            },
        },
    }


def build_gemini_body(body_text):
    return {
        'candidates': [
            {
                'index': 0,
                'content': {
                    'role': 'model',
                    'parts': [{'text': body_text}],
                },
                'finishReason': 'STOP',
            }
        ],
        'usageMetadata': {
            'promptTokenCount': 120,
            'cachedContentTokenCount': 50,
            'candidatesTokenCount': 15,
            'thoughtsTokenCount': 25,
            'totalTokenCount': 160,
        },
    }


def build_gemini_stream_array(body_text):
    mid = max(1, len(body_text) // 2)
    return [
        {
            'candidates': [
                {
                    'index': 0,
                    'content': {
                        'role': 'model',
                        'parts': [{'text': body_text[:mid]}],
                    },
                }
            ],
        },
        {
            'candidates': [
                {
                    'index': 0,
                    'content': {
                        'role': 'model',
                        'parts': [{'text': body_text[mid:] or '!'}],
                    },
                    'finishReason': 'STOP',
                }
            ],
            'usageMetadata': {
                'promptTokenCount': 90,
                'cachedContentTokenCount': 30,
                'candidatesTokenCount': 10,
                'thoughtsTokenCount': 5,
                'totalTokenCount': 105,
            },
        },
    ]


def parse_models(raw):
    out = []
    for item in raw.split(','):
        model = item.strip()
        if model:
            out.append(model)
    return out


def main():
    args = parse_args()
    host, port = args.listen.rsplit(':', 1)
    default_route = RouteConfig(
        '/',
        args.default_status,
        args.default_body_text,
        args.default_auth,
        args.default_delay_ms,
        args.default_format,
        '',
    )
    routes = [parse_route(item, args.default_format) for item in args.route]
    server = ThreadingHTTPServer((host, int(port)), MockHandler)
    server.state = MockState(default_route, routes)
    server.default_model_format = args.default_format
    server.chat_models = parse_models(args.models_chat)
    server.responses_models = parse_models(args.models_responses)
    server.messages_models = parse_models(args.models_messages)
    server.gemini_models = parse_models(args.models_gemini)
    server.tool_mode = args.tool_mode
    print(f'mock upstream listening on http://{args.listen}', flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
