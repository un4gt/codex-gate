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

  it('disables stale multi-page PNG download links while editing dates or loading a new range', async () => {
    let resolveSecond: ((value: Response) => void) | null = null;
    const makeReceipt = (from: string, to: string, pages: string[]) => ({
      receipt: {
        from,
        to,
        issued_at_ms: 1_796_486_400_000,
        outside_retention: false,
        totals: {
          requests: 2,
          failed: 0,
          missing_usage: 0,
          unpriced: 0,
          input: 1000,
          output: 500,
          cache_read: 0,
          cache_write: 0,
          cost_usd: '0.10',
        },
        providers: [],
      },
      pages,
    });

    fetchRequest.mockImplementation((input) => {
      const url = new URL(String(input));
      const from = url.searchParams.get('from') ?? '2026-12-06';
      const to = url.searchParams.get('to') ?? from;
      if (from === '2026-12-01' && to === '2026-12-05') {
        return new Promise<Response>((resolve) => {
          resolveSecond = resolve;
        });
      }
      return Promise.resolve(jsonResponse(makeReceipt(from, to, ['cGFnZTE=', 'cGFnZTI='])));
    });

    renderWithTheme(
      <ReceiptDialog
        settings={{ apiBase: 'http://127.0.0.1:8080', adminToken: 'test-token' }}
        onClose={() => undefined}
      />,
    );

    const page1Link = await screen.findByRole('link', { name: 'Download PNG (1)' });
    const page2Link = screen.getByRole('link', { name: 'Download PNG (2)' });
    expect(page1Link.getAttribute('href')).toBe('data:image/png;base64,cGFnZTE=');
    expect(page2Link.getAttribute('href')).toBe('data:image/png;base64,cGFnZTI=');

    fireEvent.change(screen.getByLabelText(/Start date/), { target: { value: '2026-12-01' } });
    fireEvent.change(screen.getByLabelText(/End date/), { target: { value: '2026-12-05' } });
    expect(screen.queryByRole('link', { name: 'Download PNG (1)' })).toBeNull();
    expect(screen.getByText('Download PNG (1)').closest('a')?.getAttribute('aria-disabled')).toBe('true');

    fireEvent.click(screen.getByRole('button', { name: 'Generate receipt' }));
    await waitFor(() => expect(resolveSecond).not.toBeNull());
    expect(screen.queryByRole('link', { name: 'Download PNG (1)' })).toBeNull();
    expect(screen.queryByRole('link', { name: 'Download PNG (2)' })).toBeNull();
    expect(screen.getByText('Download PNG (1)').closest('a')?.getAttribute('href')).toBeNull();
    expect(screen.getByText('Download PNG (2)').closest('a')?.getAttribute('aria-disabled')).toBe('true');

    resolveSecond!(jsonResponse(makeReceipt('2026-12-01', '2026-12-05', ['bmV3MQ==', 'bmV3Mg=='])));
    const refreshedLink = await screen.findByRole('link', { name: 'Download PNG (1)' });
    expect(refreshedLink.getAttribute('download')).toBe('little-gate-2026-12-01-2026-12-05-1.png');
    expect(refreshedLink.getAttribute('href')).toBe('data:image/png;base64,bmV3MQ==');
    expect(consoleError).not.toHaveBeenCalled();
  });
});
