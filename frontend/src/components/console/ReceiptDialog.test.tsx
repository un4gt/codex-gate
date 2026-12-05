import { StrictMode, type ReactNode } from 'react';
import { StyledEngineProvider, ThemeProvider } from '@mui/material/styles';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, rs } from '@rstest/core';

import { ReceiptDialog } from '@/components/console/ReceiptDialog';
import { initializeI18n } from '@/lib/i18n';
import { theme } from '@/theme';

function renderWithTheme(children: ReactNode) {
  return render(
    <StrictMode>
      <StyledEngineProvider enableCssLayer>
        <ThemeProvider theme={theme}>{children}</ThemeProvider>
      </StyledEngineProvider>
    </StrictMode>,
  );
}

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('ReceiptDialog', () => {
  const fetchRequest = rs.spyOn(globalThis, 'fetch');
  const consoleError = rs.spyOn(console, 'error');

  beforeEach(() => {
    window.localStorage.clear();
    window.localStorage.setItem('little_gate_locale', 'en');
    initializeI18n();
    fetchRequest.mockReset();
    consoleError.mockReset();
    consoleError.mockImplementation(() => undefined);
  });

  afterEach(() => {
    cleanup();
    fetchRequest.mockReset();
    consoleError.mockReset();
  });

  it('loads receipt preview PNGs, expands text details, and requests custom date ranges', async () => {
    const requestedUrls: string[] = [];
    fetchRequest.mockImplementation(async (input) => {
      const url = new URL(String(input));
      requestedUrls.push(`${url.pathname}${url.search}`);
      const from = url.searchParams.get('from') ?? '2026-12-05';
      const to = url.searchParams.get('to') ?? from;
      return jsonResponse({
        receipt: {
          from,
          to,
          issued_at_ms: 1_796_486_400_000,
          outside_retention: from !== to,
          totals: {
            requests: 12,
            failed: 1,
            missing_usage: 1,
            unpriced: 2,
            input: 120_000,
            output: 30_000,
            cache_read: 50_000,
            cache_write: 10_000,
            cost_usd: '1.234',
          },
          providers: [
            {
              id: 1,
              name: 'Alpha',
              totals: {
                requests: 12,
                failed: 1,
                missing_usage: 1,
                unpriced: 2,
                input: 120_000,
                output: 30_000,
                cache_read: 50_000,
                cache_write: 10_000,
                cost_usd: '1.234',
              },
              models: [
                {
                  model: 'gpt-5',
                  totals: {
                    requests: 12,
                    failed: 1,
                    missing_usage: 1,
                    unpriced: 2,
                    input: 120_000,
                    output: 30_000,
                    cache_read: 50_000,
                    cache_write: 10_000,
                    cost_usd: '1.234',
                  },
                },
              ],
            },
          ],
        },
        pages: ['iVBORw0KGgo='],
      });
    });

    renderWithTheme(
      <ReceiptDialog
        settings={{ apiBase: 'http://127.0.0.1:8080', adminToken: 'test-token' }}
        onClose={() => undefined}
      />,
    );

    const img = await screen.findByRole('img', { name: 'Receipt page 1' });
    expect(img.getAttribute('src')).toBe('data:image/png;base64,iVBORw0KGgo=');
    const download = screen.getByRole('link', { name: 'Download PNG' });
    expect(download.getAttribute('download')).toMatch(/^little-gate-\d{4}-\d{2}-\d{2}-\d{4}-\d{2}-\d{2}-1\.png$/);

    fireEvent.click(screen.getByRole('button', { name: 'View receipt as text' }));
    expect(await screen.findByText('Alpha')).toBeDefined();
    expect(screen.getByText('gpt-5')).toBeDefined();
    expect(screen.getByText(/API-equivalent estimate.*\$1\.23\*/)).toBeDefined();
    expect(screen.getByText(/Missing usage for 1 requests and prices for 2/)).toBeDefined();

    fireEvent.change(screen.getByLabelText(/Start date/), { target: { value: '2026-12-01' } });
    fireEvent.change(screen.getByLabelText(/End date/), { target: { value: '2026-12-05' } });
    expect((screen.getByRole('button', { name: 'Print receipt' }) as HTMLButtonElement).disabled).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: 'Generate receipt' }));
    await waitFor(() =>
      expect(requestedUrls).toContain('/api/v1/stats/receipt?from=2026-12-01&to=2026-12-05&lang=en&format=preview'),
    );
    expect(await screen.findByText('This period extends beyond retention. Only retained records are included.')).toBeDefined();
    expect((screen.getByRole('button', { name: 'Print receipt' }) as HTMLButtonElement).disabled).toBe(false);
    expect(consoleError).not.toHaveBeenCalled();
  });
});
