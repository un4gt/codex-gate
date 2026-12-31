import { describe, expect, it } from '@rstest/core';
import {
  DEFAULT_LOG_COLUMNS,
  formatServiceTier,
  formatRoutingProtocol,
  formatUpstreamEndpoint,
  isAnomalyLogRow,
  rowStatus,
  sanitizeLogColumns,
  logFiltersFromSearch,
  validateLogFilters,
} from '@/components/LogsPage';
import { setLocale } from '@/lib/i18n';

describe('log links from upstream details', () => {
  it('applies linked server filters and rejects invalid IDs', () => {
    expect(logFiltersFromSearch('provider_id=7&endpoint_id=71&api_key_id=3&model=model-a'))
      .toMatchObject({providerId: '7', endpointId: '71', apiKeyId: '3', model: 'model-a'});
    expect(logFiltersFromSearch('provider_id=-1&endpoint_id=NaN&api_key_id=1.5'))
      .toMatchObject({providerId: '', endpointId: '', apiKeyId: ''});
  });

  it('parses anomaly status filters and preserves millisecond timestamps from dashboard links', () => {
    expect(
      logFiltersFromSearch(
        'status_filter=anomaly&api_key_id=3&time_from_ms=1735603200000&time_to_ms=1735689599999',
      ),
    ).toMatchObject({
      statusClass: 'anomaly',
      apiKeyId: '3',
      timeFromMs: 1735603200000,
      timeToMs: 1735689599999,
    });
    expect(logFiltersFromSearch('status_filter=2xx_anomaly').statusClass).toBe(
      '2xx_anomaly',
    );
    expect(logFiltersFromSearch('status_class=5').statusClass).toBe('5');
    expect(logFiltersFromSearch('status_filter=unknown').statusClass).toBe('');
  });
});

describe('log row status and mid-stream anomaly classification', () => {
  it('highlights HTTP 200 mid-stream disconnects and stream errors instead of showing normal 200', () => {
    setLocale('zh');
    expect(
      rowStatus({
        http_status: 200,
        error_type: 'client_disconnected',
        error_message: 'client disconnected; upstream metering collection finished',
      }),
    ).toEqual({
      tone: 'warning',
      label: '200 · 断流',
      tooltip:
        'HTTP 200 · client_disconnected: client disconnected; upstream metering collection finished',
    });

    setLocale('en');
    expect(
      rowStatus({
        http_status: 200,
        error_type: 'client_disconnected',
        error_message: null,
      }),
    ).toEqual({
      tone: 'warning',
      label: '200 · Disconnected',
      tooltip: 'HTTP 200 · client_disconnected',
    });
    setLocale('zh');

    expect(
      rowStatus({
        http_status: 200,
        error_type: 'upstream_stream_error',
        error_message: 'upstream returned a failed, incomplete or cancelled response',
      }),
    ).toEqual({
      tone: 'error',
      label: '200 · 流异常',
      tooltip:
        'HTTP 200 · upstream_stream_error: upstream returned a failed, incomplete or cancelled response',
    });

    expect(
      rowStatus({
        http_status: 200,
        error_type: 'upstream_timeout',
        error_message: 'upstream body read deadline exceeded',
      }),
    ).toMatchObject({
      tone: 'error',
      label: '200 · 流超时',
    });

    expect(
      isAnomalyLogRow({ http_status: 200, error_type: 'client_disconnected' }),
    ).toBe(true);
    expect(isAnomalyLogRow({ http_status: 200, error_type: null })).toBe(false);
  });
});

describe('log filter range validation', () => {
  const baseFilters = {
    timeFrom: '',
    timeTo: '',
    durationMin: '',
    durationMax: '',
    tokenMin: '',
    tokenMax: '',
    reasoningMin: '',
    reasoningMax: '',
  };

  it('rejects inverted date-time and numeric ranges on the frontend before submission', () => {
    setLocale('zh');
    expect(validateLogFilters(baseFilters).hasError).toBe(false);

    const invertedTime = validateLogFilters({
      ...baseFilters,
      timeFrom: '2026-12-31T16:50',
      timeTo: '2026-12-31T15:00',
    });
    expect(invertedTime.hasError).toBe(true);
    expect(invertedTime.timeToError).toBe('结束时间不能早于开始时间');

    const invertedDuration = validateLogFilters({
      ...baseFilters,
      durationMin: '500',
      durationMax: '100',
    });
    expect(invertedDuration.hasError).toBe(true);
    expect(invertedDuration.durationMaxError).toBe('上限不能小于下限');

    const nonInteger = validateLogFilters({
      ...baseFilters,
      tokenMin: '-5',
    });
    expect(nonInteger.hasError).toBe(true);
    expect(nonInteger.tokenMinError).toBe('请输入非负整数');
  });
});

describe('log column preferences', () => {
  it('preserves the exact saved order while filtering unknown and duplicate columns', () => {
    expect(sanitizeLogColumns(['provider', 'time', 'future_column', 'provider']))
      .toEqual(['provider', 'time']);
  });

  it('does not add newly available columns to an existing preference', () => {
    expect(sanitizeLogColumns(['time', 'model'])).toEqual(['time', 'model']);
  });

  it('merges legacy usage columns into one usage cell', () => {
    expect(sanitizeLogColumns(['time', 'input_tokens', 'cache_read', 'reasoning', 'model']))
      .toEqual(['time', 'total_tokens', 'model']);
  });

  it('falls back to the default columns when no valid saved columns remain', () => {
    expect(sanitizeLogColumns(['future_column'])).toEqual(DEFAULT_LOG_COLUMNS);
    expect(DEFAULT_LOG_COLUMNS).toHaveLength(7);
  });
});

describe('log endpoint formatting', () => {
  it('does not pretend an unresolved request reached the client endpoint upstream', () => {
    expect(formatUpstreamEndpoint(null)).toBe('—');
  });

  it('shows the resolved Chat Completions endpoint for protocol conversion', () => {
    expect(formatUpstreamEndpoint('chat_completions')).toBe('v1/chat/completions');
  });

  it('shows the concrete upstream endpoint and conversion mode in routing diagnostics', () => {
    expect(formatRoutingProtocol('chat_completions', 'responses_via_chat'))
      .toBe('v1/chat/completions · Responses → Chat');
    expect(formatRoutingProtocol('chat_completions', 'messages_via_chat'))
      .toBe('v1/chat/completions · Chat → Messages');
  });
});

describe('actual service tier display', () => {
  it('keeps a downgrade to Standard distinct from requested Fast', () => {
    expect(formatServiceTier('default')).toBe('Standard');
    expect(formatServiceTier('fast')).toBe('Fast');
    expect(formatServiceTier('priority')).toBe('Fast');
    expect(formatServiceTier('flex')).toBe('flex');
  });
  it('does not infer a tier when the upstream omitted it', () => {
    expect(formatServiceTier(null)).toBe('未确认');
    expect(DEFAULT_LOG_COLUMNS).toContain('cost');
  });
});
