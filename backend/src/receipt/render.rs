use std::{
    fmt::Write,
    sync::{Arc, LazyLock},
};

use super::{Receipt, ReceiptTotals};
use resvg::{tiny_skia, usvg};
use rust_decimal::Decimal;

const WIDTH: u32 = 720;
const ROWS_PER_PAGE: usize = 18;
static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

fn xml(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn number(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(n < 0));
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn compact_tokens(n: i64) -> String {
    let (divisor, suffix) = match n {
        1_000_000_000.. => (1_000_000_000, "B"),
        1_000_000.. => (1_000_000, "M"),
        1_000.. => (1_000, "K"),
        _ => return format!("{n} token"),
    };
    let value = (Decimal::from(n) / Decimal::from(divisor))
        .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
        .normalize();
    format!("{value}{suffix} token")
}

impl ReceiptTotals {
    fn amount(&self) -> String {
        let missing = self.missing_usage + self.unpriced;
        if missing > 0 && missing == self.requests {
            return "—".into();
        }
        let currency = if self.cost_usd > Decimal::ZERO && self.cost_usd < Decimal::new(1, 2) {
            "< $0.01".into()
        } else {
            let rounded = self
                .cost_usd
                .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
            format!("${rounded:.2}")
        };
        if missing > 0 {
            format!("{currency}*")
        } else {
            currency
        }
    }
    fn quantity(&self, format: fn(i64) -> String) -> String {
        if self.requests > 0 && self.missing_usage == self.requests {
            "—".into()
        } else {
            format(self.tokens())
        }
    }
}

struct Line {
    label: String,
    tokens: String,
    cost: String,
    provider: bool,
}
impl Line {
    fn new(label: String, totals: &ReceiptTotals, provider: bool) -> Self {
        Self {
            label,
            tokens: totals.quantity(compact_tokens),
            cost: totals.amount(),
            provider,
        }
    }
}

// Repeat the channel subtotal when its models continue on another page.
fn paginate(rows: &[Line]) -> Vec<Vec<&Line>> {
    let mut pages = Vec::new();
    let mut page = Vec::new();
    let mut provider = None;
    for row in rows {
        if page.len() == ROWS_PER_PAGE || (row.provider && page.len() == ROWS_PER_PAGE - 1) {
            pages.push(std::mem::take(&mut page));
            if !row.provider {
                page.extend(provider);
            }
        }
        if row.provider {
            provider = Some(row);
        }
        page.push(row);
    }
    pages.push(page);
    pages
}

fn text(svg: &mut String, x: u32, y: u32, size: u32, anchor: &str, bold: bool, value: &str) {
    let weight = if bold { 700 } else { 400 };
    let _ = write!(
        svg,
        r#"<text x="{x}" y="{y}" font-size="{size}" text-anchor="{anchor}" font-weight="{weight}">{}</text>"#,
        xml(value)
    );
}

impl Receipt {
    fn lines(&self, en: bool) -> Vec<Line> {
        let mut rows = Vec::new();
        for p in &self.providers {
            let name = p.name.clone().unwrap_or_else(|| {
                p.id.map(|id| format!("#{id}")).unwrap_or_else(|| {
                    if en {
                        "Unknown provider"
                    } else {
                        "未知渠道"
                    }
                    .into()
                })
            });
            rows.push(Line::new(name, &p.totals, true));
            for m in &p.models {
                rows.push(Line::new(
                    m.model
                        .clone()
                        .unwrap_or_else(|| if en { "Unknown model" } else { "未知模型" }.into()),
                    &m.totals,
                    false,
                ));
            }
        }
        rows
    }

    pub fn summary(&self, en: bool) -> String {
        let t = &self.totals;
        let period = if self.from == self.to {
            self.from.clone()
        } else if en {
            format!("{} — {}", self.from, self.to)
        } else {
            format!("{} 至 {}", self.from, self.to)
        };
        let mut s = if en {
            format!(
                "Token receipt · {} ({})\n{} tokens · API equivalent {}\n{} requests · {} failed · {} missing usage · {} unpriced",
                period,
                self.timezone,
                t.quantity(number),
                t.amount(),
                t.requests,
                t.failed,
                t.missing_usage,
                t.unpriced
            )
        } else {
            format!(
                "Token 小票 · {}（{}）\n{} Token · 等量 API {}\n{} 次请求 · {} 次失败 · {} 次缺用量 · {} 次缺价格",
                period,
                self.timezone,
                t.quantity(number),
                t.amount(),
                t.requests,
                t.failed,
                t.missing_usage,
                t.unpriced
            )
        };
        if self.outside_retention {
            s.push_str(if en {
                "\nPeriod exceeds retention."
            } else {
                "\n区间超过明细保留期。"
            });
        }
        for row in self.lines(en) {
            let _ = write!(
                s,
                "\n{}{}   {}   {}",
                if row.provider { "" } else { "  · " },
                row.label,
                row.tokens,
                row.cost
            );
        }
        s
    }

    pub fn png_pages(&self, en: bool) -> Result<Vec<Vec<u8>>, String> {
        let rows = self.lines(en);
        let (default_font, font_stack) = if cfg!(target_os = "windows") {
            (
                "Microsoft YaHei",
                "Microsoft YaHei, Noto Sans CJK SC, sans-serif",
            )
        } else if cfg!(target_os = "macos") {
            (
                "PingFang SC",
                "PingFang SC, Hiragino Sans GB, Noto Sans CJK SC, sans-serif",
            )
        } else {
            ("Noto Sans CJK SC", "Noto Sans CJK SC, sans-serif")
        };
        let options = usvg::Options {
            font_family: default_font.into(),
            fontdb: FONTS.clone(),
            ..Default::default()
        };
        if options.fontdb.faces().next().is_none() {
            return Err("no fonts available for receipt rendering".into());
        }
        let mut output = Vec::new();
        let pages = paginate(&rows);
        for (index, lines) in pages.iter().enumerate() {
            let svg = self.page_svg(en, font_stack, lines, index + 1, pages.len());
            let tree = usvg::Tree::from_str(&svg, &options).map_err(|e| e.to_string())?;
            let size = tree.size().to_int_size();
            let mut pixels = tiny_skia::Pixmap::new(size.width(), size.height())
                .ok_or("invalid receipt dimensions")?;
            resvg::render(
                &tree,
                tiny_skia::Transform::identity(),
                &mut pixels.as_mut(),
            );
            output.push(pixels.encode_png().map_err(|e| e.to_string())?);
        }
        Ok(output)
    }

    fn page_svg(&self, en: bool, font: &str, rows: &[&Line], page: usize, pages: usize) -> String {
        let l = |zh, eng| if en { eng } else { zh };
        let t = &self.totals;
        let mut body = String::new();
        let mut y = 58;
        text(&mut body, 360, y, 18, "middle", true, "LITTLE-GATE");
        y += 58;
        text(
            &mut body,
            360,
            y,
            38,
            "middle",
            true,
            if self.from == self.to {
                l("每日 Token 小票", "Daily token receipt")
            } else {
                l("区间 Token 小票", "Token receipt")
            },
        );
        y += 42;
        let dates = if self.from == self.to {
            self.from.clone()
        } else {
            format!("{} — {}", self.from, self.to)
        };
        text(&mut body, 360, y, 20, "middle", false, &dates);
        let issued = chrono::DateTime::from_timestamp_millis(self.issued_at_ms)
            .zip(self.timezone.parse::<chrono_tz::Tz>().ok())
            .map(|(time, zone)| {
                time.with_timezone(&zone)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        y += 32;
        text(
            &mut body,
            360,
            y,
            16,
            "middle",
            false,
            &format!("{} {} · {}", l("开具", "Issued"), issued, self.timezone),
        );
        let rule = |body: &mut String, y| {
            let _ = write!(
                body,
                r##"<path d="M40 {y}h640" fill="none" stroke="#abaaa4" stroke-dasharray="7 6"/>"##
            );
        };
        y += 24;
        rule(&mut body, y);
        y += 34;
        text(
            &mut body,
            360,
            y,
            18,
            "middle",
            false,
            l("TOKEN 总量", "TOTAL TOKENS"),
        );
        y += 62;
        text(&mut body, 360, y, 48, "middle", true, &t.quantity(number));
        y += 36;
        text(
            &mut body,
            360,
            y,
            22,
            "middle",
            true,
            &format!(
                "{}   {}",
                l("等量 API 费用", "API-equivalent cost"),
                t.amount()
            ),
        );
        y += 24;
        rule(&mut body, y);
        let input = t.input + t.cache_read + t.cache_write;
        let hit = if input > 0 {
            format!("{:.1}%", 100.0 * t.cache_read as f64 / input as f64)
        } else {
            "—".into()
        };
        let observed = t.requests == 0 || t.requests > t.missing_usage;
        let measured = |v| {
            if observed {
                compact_tokens(v)
            } else {
                "—".into()
            }
        };
        for (label, value) in [
            (
                l("请求 / 失败", "Requests / failed"),
                format!("{} / {}", number(t.requests), number(t.failed)),
            ),
            (
                l("普通输入 / 输出", "Uncached input / output"),
                format!("{} / {}", measured(t.input), measured(t.output)),
            ),
            (
                l("缓存读取 / 写入", "Cache read / write"),
                format!("{} / {}", measured(t.cache_read), measured(t.cache_write)),
            ),
            (l("缓存命中率", "Cache hit rate"), hit),
        ] {
            y += 34;
            text(&mut body, 42, y, 19, "start", false, label);
            text(&mut body, 678, y, 19, "end", false, &value);
        }
        y += 20;
        rule(&mut body, y);
        y += 35;
        text(
            &mut body,
            42,
            y,
            18,
            "start",
            false,
            l("渠道 / 模型", "Provider / model"),
        );
        text(&mut body, 507, y, 18, "end", false, "Token");
        text(&mut body, 678, y, 18, "end", false, "USD");
        for row in rows {
            y += 36;
            let mut label = String::new();
            let mut width = 0;
            for c in row.label.chars() {
                width += if c.is_ascii() { 1 } else { 2 };
                if width > 31 {
                    label.push('…');
                    break;
                }
                label.push(c);
            }
            text(
                &mut body,
                if row.provider { 42 } else { 58 },
                y,
                18,
                "start",
                row.provider,
                &label,
            );
            text(&mut body, 507, y, 18, "end", row.provider, &row.tokens);
            text(&mut body, 678, y, 18, "end", row.provider, &row.cost);
        }
        if rows.is_empty() {
            y += 40;
            text(
                &mut body,
                360,
                y,
                18,
                "middle",
                false,
                l(
                    "区间内没有保留的请求",
                    "No retained requests in this period",
                ),
            );
        }
        y += 24;
        rule(&mut body, y);
        y += 32;
        text(
            &mut body,
            360,
            y,
            15,
            "middle",
            false,
            &format!(
                "{} {}   ·   {} {}",
                l("缺用量", "Missing usage"),
                t.missing_usage,
                l("缺价格", "Unpriced"),
                t.unpriced
            ),
        );
        y += 26;
        text(
            &mut body,
            360,
            y,
            15,
            "middle",
            false,
            l(
                "按 API 价格折算 · * 仅含已计价请求",
                "Estimated at API rates · * priced requests only",
            ),
        );
        if self.outside_retention {
            y += 26;
            text(
                &mut body,
                360,
                y,
                15,
                "middle",
                false,
                l("区间超过明细保留期", "Period exceeds retention"),
            );
        }
        y += 32;
        text(
            &mut body,
            360,
            y,
            16,
            "middle",
            false,
            &format!("{page} / {pages}"),
        );
        let h = y + 34;
        let mut edge = format!("M0 0 H{WIDTH} V{}", h - 8);
        for _ in 0..45 {
            edge.push_str("l-8 8 -8 -8");
        }
        edge.push('Z');
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{h}"><path d="{edge}" fill="#faf6ee"/><g font-family="{font}" fill="#272422">{body}</g></svg>"##
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_detail_units_use_decimal_magnitudes() {
        for (n, expected) in [
            (0, "0 token"),
            (999, "999 token"),
            (1_000, "1K token"),
            (229_212, "229.21K token"),
            (4_645_709, "4.65M token"),
            (1_235_000_000, "1.24B token"),
        ] {
            assert_eq!(compact_tokens(n), expected);
        }
    }

    #[test]
    fn model_rows_keep_their_channel_across_pages() {
        let totals = ReceiptTotals::default();
        let mut rows = vec![Line::new("first".into(), &totals, true)];
        for i in 0..ROWS_PER_PAGE - 2 {
            rows.push(Line::new(i.to_string(), &totals, false));
        }
        rows.push(Line::new("second".into(), &totals, true));
        for i in 0..ROWS_PER_PAGE {
            rows.push(Line::new(i.to_string(), &totals, false));
        }
        let pages = paginate(&rows);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0].len(), ROWS_PER_PAGE - 1);
        assert_eq!(pages[1][0].label, "second");
        assert_eq!(pages[2][0].label, "second");
        assert_eq!(pages[2].len(), 2);
        assert_eq!(pages[2][1].label, (ROWS_PER_PAGE - 1).to_string());
    }

    #[test]
    fn currency_rounds_the_subtotal_after_aggregation() {
        let total = ReceiptTotals {
            requests: 1,
            cost_usd: Decimal::new(9375598, 7),
            ..ReceiptTotals::default()
        };
        assert_eq!(total.amount(), "$0.94");
    }

    #[test]
    fn number_formats_positive_and_negative_values_without_stray_commas() {
        assert_eq!(number(0), "0");
        assert_eq!(number(1_234_567), "1,234,567");
        assert_eq!(number(-100), "-100");
        assert_eq!(number(-1_234), "-1,234");
    }

    #[test]
    fn summary_uses_single_date_for_daily_receipts_and_range_for_multi_day() {
        let mut receipt = Receipt {
            from: "2026-12-05".into(),
            to: "2026-12-05".into(),
            timezone: "Asia/Shanghai".into(),
            issued_at_ms: 1_796_486_400_000,
            outside_retention: false,
            totals: ReceiptTotals {
                requests: 10,
                failed: 1,
                input: 1_000,
                output: 500,
                cost_usd: Decimal::new(125, 2),
                ..ReceiptTotals::default()
            },
            providers: Vec::new(),
        };
        let daily_zh = receipt.summary(false);
        assert!(daily_zh.starts_with("Token 小票 · 2026-12-05（Asia/Shanghai）"));
        let daily_en = receipt.summary(true);
        assert!(daily_en.starts_with("Token receipt · 2026-12-05 (Asia/Shanghai)"));

        receipt.from = "2026-12-01".into();
        receipt.outside_retention = true;
        let range_zh = receipt.summary(false);
        assert!(range_zh.starts_with("Token 小票 · 2026-12-01 至 2026-12-05（Asia/Shanghai）"));
        assert!(range_zh.contains("区间超过明细保留期。"));
        let range_en = receipt.summary(true);
        assert!(range_en.starts_with("Token receipt · 2026-12-01 — 2026-12-05 (Asia/Shanghai)"));
        assert!(range_en.contains("Period exceeds retention."));
    }

    #[test]
    fn png_pages_renders_valid_png_output() {
        let receipt = Receipt {
            from: "2026-12-05".into(),
            to: "2026-12-05".into(),
            timezone: "Asia/Shanghai".into(),
            issued_at_ms: 1_796_486_400_000,
            outside_retention: false,
            totals: ReceiptTotals {
                requests: 2,
                input: 1_200,
                output: 300,
                cost_usd: Decimal::new(50, 2),
                ..ReceiptTotals::default()
            },
            providers: Vec::new(),
        };
        let pages = receipt.png_pages(false).expect("render receipt PNG");
        assert_eq!(pages.len(), 1);
        assert!(pages[0].starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
