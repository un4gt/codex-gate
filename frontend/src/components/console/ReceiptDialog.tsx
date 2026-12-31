import { Fragment, useCallback, useState } from 'react';
import Decimal from 'decimal.js-light';
import { Accordion, AccordionSummary, AccordionDetails, Alert, Box, Button, Dialog, DialogActions, DialogContent, DialogTitle, Divider,
  GlobalStyles, LinearProgress, Stack, Table, TableBody, TableCell, TableContainer,
  TableHead, TableRow, TextField, Typography } from '@mui/material';
import DownloadOutlined from '@mui/icons-material/DownloadOutlined';
import ExpandMoreOutlined from '@mui/icons-material/ExpandMoreOutlined';
import PrintOutlined from '@mui/icons-material/PrintOutlined';
import { loadStatsReceipt } from '@/lib/api';
import { formatCompactInteger } from '@/lib/format';
import { getIntlLocale, useI18n } from '@/lib/i18n';
import type { ConnectionSettings, ReceiptTotals, StatsReceipt } from '@/lib/types';
import { useRemoteResource } from '@/lib/useRemoteResource';

const timezone = 'Asia/Shanghai';
const dashed = <Divider sx={{ my: 2, borderStyle: 'dashed' }} />;

function tokenCount(row: ReceiptTotals) {
  return row.input + row.output + row.cache_read + row.cache_write;
}

function compactTokens(n: number) {
  return formatCompactInteger(n).toUpperCase();
}

function amount(row: ReceiptTotals) {
  const unknown = row.unpriced + row.missing_usage;
  if (unknown > 0 && unknown === row.requests) return '—';
  const cost = new Decimal(row.cost_usd);
  const value = cost.isPositive() && cost.lessThan('0.01') ? '< $0.01' : `$${cost.toFixed(2)}`;
  return unknown ? `${value}*` : value;
}

function ReceiptPaper({ receipt }: { receipt: StatsReceipt }) {
  const { t } = useI18n();
  const locale = getIntlLocale();
  const { totals } = receipt;
  const integer = (n: number) => n.toLocaleString(locale);
  const observed = totals.requests === 0 || totals.missing_usage < totals.requests;
  const measured = (n: number) => observed ? compactTokens(n) : '—';
  const prompt = totals.input + totals.cache_read + totals.cache_write;
  const byTokens = (a: { totals: ReceiptTotals }, b: { totals: ReceiptTotals }) => tokenCount(b.totals) - tokenCount(a.totals);
  const issued = new Date(receipt.issued_at_ms).toLocaleString(locale, { timeZone: timezone, dateStyle: 'short', timeStyle: 'short' });
  const facts = [
    [t('普通输入 Token'), measured(totals.input)],
    [t('输出 Token'), measured(totals.output)],
    [t('缓存读取'), measured(totals.cache_read)],
    [t('缓存写入'), measured(totals.cache_write)],
    [t('缓存命中率'), prompt > 0 ? (totals.cache_read / prompt).toLocaleString(locale, { style: 'percent', maximumFractionDigits: 1 }) : '—'],
    [t('请求次数'), integer(totals.requests)],
    [t('失败请求'), integer(totals.failed)],
  ];
  return <Box component="article" sx={{
    mx: 'auto', maxWidth: 520, px: { xs: 2, sm: 4 }, py: 4,
    bgcolor: 'background.paper', backgroundImage: 'linear-gradient(color-mix(in srgb, var(--mui-palette-warning-light) 5%, transparent) 0 100%)',
    mask: 'linear-gradient(#000 0 0) center / 100% calc(100% - 12px) no-repeat, conic-gradient(from 135deg at 50% 0, #000 90deg, transparent 0) top / 12px 7px repeat-x, conic-gradient(from -45deg at 50% 100%, #000 90deg, transparent 0) bottom / 12px 7px repeat-x',
    '@media print': { mask: 'none', backgroundImage: 'none', maxWidth: 'none' },
  }}>
    <Stack spacing={0.75} sx={{ textAlign: 'center', alignItems: 'center' }}>
      <Typography variant="overline">FARO</Typography>
      <Typography variant="h1" component="h2">{t(receipt.from === receipt.to ? '每日 Token 小票' : 'Token 小票')}</Typography>
      <Typography>{receipt.from}{receipt.from !== receipt.to && ` — ${receipt.to}`}</Typography>
      <Typography variant="caption" color="text.secondary">{t('开具于北京时间 {{time}}', { time: issued })}</Typography>
    </Stack>
    {dashed}
    <Stack spacing={0.5} sx={{ textAlign: 'center' }}>
      <Typography color="text.secondary">{t('Token 总量')}</Typography>
      <Typography variant="h4" component="p" sx={{ fontWeight: 'bold', overflowWrap: 'anywhere' }}>{observed ? integer(tokenCount(totals)) : '—'}</Typography>
      <Typography variant="subtitle1">{t('等量 API 估算')} · {amount(totals)}</Typography>
    </Stack>
    {dashed}
    <Box component="dl" sx={{ display: 'grid', gridTemplateColumns: '1fr auto', rowGap: 0.75 }}>
      {facts.map(([label, value]) => <Fragment key={label}>
        <Typography component="dt" color="text.secondary">{label}</Typography>
        <Typography component="dd" sx={{ textAlign: 'right' }}>{value}</Typography>
      </Fragment>)}
    </Box>
    {dashed}
    {receipt.providers.length > 0 ? <TableContainer>
      <Table size="small" aria-label={t('渠道与模型用量')} sx={{ '& .MuiTableCell-root': { px: 0.5, py: 0.75, border: 0 }, '& tr': { breakInside: 'avoid' } }}>
        <TableHead><TableRow>
          <TableCell>{t('渠道 / 模型')}</TableCell><TableCell align="right">Token</TableCell><TableCell align="right">USD</TableCell>
        </TableRow></TableHead>
        <TableBody>{receipt.providers.slice().sort(byTokens).map(provider => <Fragment key={provider.id ?? 'unknown'}>
          <TableRow sx={{ '& > *': { fontWeight: 'bold' }, breakAfter: 'avoid' }}>
            <TableCell component="th" scope="row" sx={{ overflowWrap: 'anywhere' }}>{provider.name ?? (provider.id === null ? t('未知渠道') : `#${provider.id}`)}</TableCell>
            <TableCell align="right">{provider.totals.requests > 0 && provider.totals.requests === provider.totals.missing_usage ? '—' : compactTokens(tokenCount(provider.totals))}</TableCell>
            <TableCell align="right">{amount(provider.totals)}</TableCell>
          </TableRow>
          {provider.models.slice().sort(byTokens).map(line => <TableRow key={JSON.stringify(line.model)}>
            <TableCell component="th" scope="row" sx={{ overflowWrap: 'anywhere' }}>
              <Box sx={{ pl: 1.5, color: 'text.secondary' }}>{line.model ?? t('未知模型')}</Box>
            </TableCell>
            <TableCell align="right">{line.totals.requests > 0 && line.totals.requests === line.totals.missing_usage ? '—' : compactTokens(tokenCount(line.totals))}</TableCell>
            <TableCell align="right">{amount(line.totals)}</TableCell>
          </TableRow>)}
        </Fragment>)}</TableBody>
      </Table>
    </TableContainer> : <Typography align="center">{t('所选区间没有保留的请求记录。')}</Typography>}
    {dashed}
    <Stack spacing={0.5}>
      <Typography variant="caption">{t('按请求绑定的 API 价格折算，金额为美元。')}</Typography>
      {(totals.missing_usage > 0 || totals.unpriced > 0) && <Typography variant="caption">{t('缺用量 {{missing}} 次，缺价格 {{unpriced}} 次；金额仅含已计价请求。', { missing: totals.missing_usage, unpriced: totals.unpriced })}</Typography>}
      {receipt.outside_retention && <Typography variant="caption">{t('所选日期超出明细保留期，小票仅含仍保留的记录。')}</Typography>}
    </Stack>
  </Box>;
}

export function ReceiptDialog({ settings, onClose }: { settings: ConnectionSettings; onClose: () => void }) {
  const { locale, t } = useI18n();
  const today = new Intl.DateTimeFormat('sv-SE', { timeZone: timezone }).format(new Date());
  const [range, setRange] = useState({ from: today, to: today });
  const [from, setFrom] = useState(today);
  const [to, setTo] = useState(today);
  const load = useCallback((connection: ConnectionSettings) => loadStatsReceipt(connection, range.from, range.to, locale), [range, locale]);
  const { data, error, loading } = useRemoteResource(settings, load);
  const receipt = !error && !loading && data?.receipt.from === range.from && data.receipt.to === range.to ? data.receipt : null;
  const displayData = !error ? data : null;
  const displayReceipt = displayData?.receipt ?? null;
  const dirty = from !== range.from || to !== range.to;
  const canExport = Boolean(receipt) && !dirty;
  const singlePageDownload =
    receipt && data && data.pages.length === 1
      ? {
          href: `data:image/png;base64,${data.pages[0]}`,
          filename: `faro-${receipt.from}-${receipt.to}-1.png`,
        }
      : null;
  return <Dialog open onClose={onClose} aria-labelledby="receipt-title" sx={{
    '@media print': {
      position: 'static', '& .MuiBackdrop-root': { display: 'none' },
      '& .MuiDialog-container, & .MuiDialog-paper, & .MuiDialogContent-root': {
        display: 'block', position: 'static', overflow: 'visible', maxHeight: 'none', height: 'auto', width: '100%', maxWidth: 'none', m: 0, p: 0, boxShadow: 'none',
      },
    },
  }}>
    <GlobalStyles styles={{ '@media print': { '#root': { display: 'none' }, body: { overflow: 'visible !important' } } }} />
    <DialogTitle id="receipt-title" sx={{ displayPrint: 'none', py: 1.75 }}>{t('每日小票')}</DialogTitle>
    <DialogContent dividers sx={{ py: 2 }}>
      <Box component="form" onSubmit={event => { event.preventDefault(); if (!from || !to || from > to) return; setRange({ from, to }); }}
        sx={{
          display: 'flex',
          flexWrap: 'wrap',
          alignItems: 'stretch',
          gap: 1,
          mb: 2,
          displayPrint: 'none',
          '& .MuiInputBase-root': { height: 36 },
        }}>
        <TextField type="date" label={t('开始日期')} value={from} onChange={event => {
          const nextFrom = event.target.value;
          setFrom(nextFrom);
          if (nextFrom && to && nextFrom > to) setTo(nextFrom);
        }} required
          slotProps={{ htmlInput: { max: today }, inputLabel: { shrink: true } }} sx={{ flex: '1 1 140px' }} />
        <TextField type="date" label={t('结束日期')} value={to} onChange={event => setTo(event.target.value)} required
          slotProps={{ htmlInput: { min: from, max: today }, inputLabel: { shrink: true } }} sx={{ flex: '1 1 140px' }} />
        <Button type="submit" disabled={!from || !to || from > to} sx={{ minHeight: 36, px: 2, flex: { xs: '1 1 100%', sm: '0 0 auto' } }}>
          {t('生成小票')}
        </Button>
      </Box>
      <Box sx={{ minHeight: 4, mb: loading ? 1.5 : 0, displayPrint: 'none' }}>
        {loading && <LinearProgress aria-label={t('正在生成小票')} />}
      </Box>
      {error && <Alert severity="error">{error}</Alert>}
      {!displayData && loading && (
        <Box sx={{ minHeight: 260, display: 'grid', placeItems: 'center', color: 'text.secondary', fontSize: 12.5 }}>
          {t('正在生成小票')}
        </Box>
      )}
      {displayReceipt && displayData && <Stack
        spacing={1.5}
        sx={{
          opacity: loading ? 0.55 : 1,
          transition: 'opacity 150ms ease',
        }}
      >
        {displayData.pages.map((png, index) => {
          const image = "data:image/png;base64," + png;
          return <Stack key={index} spacing={1} sx={{ alignItems: 'center', bgcolor: 'background.default', borderRadius: 2, p: 1.5, '@media print': { breakInside: 'avoid', p: 0, bgcolor: 'transparent' } }}>
            <Box component="img" src={image} alt={t('小票第 {{page}} 页', { page: index + 1 })} sx={{ display: 'block', width: '100%', maxWidth: 480, borderRadius: 1, '@media print': { maxWidth: '120mm', height: 'auto' } }} />
            {displayData.pages.length > 1 ? (
              <Button
                component="a"
                variant="outlined"
                size="small"
                disabled={!canExport}
                startIcon={<DownloadOutlined />}
                href={canExport ? image : undefined}
                download={canExport ? `faro-${displayReceipt.from}-${displayReceipt.to}-${index + 1}.png` : undefined}
                sx={{ displayPrint: 'none' }}
              >
                {t('下载 PNG')} ({index + 1})
              </Button>
            ) : null}
          </Stack>;
        })}
        <Accordion sx={{ displayPrint: 'none' }}>
          <AccordionSummary expandIcon={<ExpandMoreOutlined />}>{t('查看小票文字明细')}</AccordionSummary>
          <AccordionDetails><ReceiptPaper receipt={displayReceipt} /></AccordionDetails>
        </Accordion>
      </Stack>}
    </DialogContent>
    <DialogActions sx={{ displayPrint: 'none', px: 3, py: 1.5 }}>
      <Button variant="text" onClick={onClose}>{t('关闭')}</Button>
      {singlePageDownload ? (
        <Button
          component="a"
          variant="outlined"
          disabled={!canExport}
          startIcon={<DownloadOutlined />}
          href={canExport ? singlePageDownload.href : undefined}
          download={canExport ? singlePageDownload.filename : undefined}
        >
          {t('下载 PNG')}
        </Button>
      ) : null}
      <Button disabled={!canExport} startIcon={<PrintOutlined />} onClick={() => window.print()}>{t('打印小票')}</Button>
    </DialogActions>
  </Dialog>;
}
