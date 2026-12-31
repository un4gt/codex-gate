//! Cloud catalog ingestion. Routing inventory and manually managed prices are independent.
use crate::{
    http::{self, HttpResponse},
    pricing::{ContextPriceTier, PriceCard, PriceRates},
    state::SharedState,
    util,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    str::FromStr,
    time::Duration,
};

pub const DEFAULT_SOURCE: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SyncConfig {
    pub enabled: bool,
    pub source_url: String,
    pub interval_minutes: u32,
}
impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            source_url: DEFAULT_SOURCE.into(),
            interval_minutes: 30,
        }
    }
}
impl SyncConfig {
    pub fn from_env() -> Self {
        Self {
            enabled: std::env::var("PRICE_SYNC_ENABLED")
                .map(|v| v != "false" && v != "0")
                .unwrap_or(true),
            source_url: std::env::var("PRICE_SYNC_SOURCE_URL")
                .unwrap_or_else(|_| DEFAULT_SOURCE.into()),
            interval_minutes: std::env::var("PRICE_SYNC_INTERVAL_MINUTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        let url = url::Url::parse(&self.source_url).map_err(|e| e.to_string())?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("source_url must be an HTTP(S) URL without credentials".into());
        }
        if !(5..=10080).contains(&self.interval_minutes) {
            return Err("interval_minutes must be between 5 and 10080".into());
        }
        Ok(())
    }
}
fn deserialize_compact_metadata<'de, D>(deserializer: D) -> Result<Value, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct CompactMetaVisitor;

    impl<'de> serde::de::Visitor<'de> for CompactMetaVisitor {
        type Value = Value;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("any JSON metadata value")
        }

        fn visit_unit<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_none<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_some<D2>(self, deserializer: D2) -> Result<Value, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_bool<E>(self, _: bool) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_i64<E>(self, _: i64) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_u64<E>(self, _: u64) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_f64<E>(self, _: f64) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_str<E>(self, _: &str) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(Value::Null)
        }

        fn visit_map<A>(self, mut map: A) -> Result<Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut matched_from: Option<String> = None;
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                if key == "matched_from" {
                    matched_from = map.next_value::<Option<String>>()?;
                } else {
                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(match matched_from {
                Some(origin) => json!({ "matched_from": origin }),
                None => Value::Null,
            })
        }
    }

    deserializer.deserialize_any(CompactMetaVisitor)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogModel {
    pub model_name: String,
    pub display_name: String,
    pub brand: String,
    pub aliases: Vec<String>,
    pub price_data: Option<Value>,
    pub quote_provider: String,
    pub source_version: String,
    pub adaptation: String,
    #[serde(
        default,
        skip_serializing_if = "Value::is_null",
        deserialize_with = "deserialize_compact_metadata"
    )]
    pub metadata: Value,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Counts {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub manual_preserved: usize,
    pub failed: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Conflict {
    pub model_name: String,
    pub local_id: i64,
    pub local_price: Value,
    pub cloud_price: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub status: String,
    pub kind: String,
    pub source_url: String,
    pub source_version: String,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub error: Option<String>,
    pub counts: Counts,
    pub conflicts: Vec<Conflict>,
    pub models: Vec<CatalogModel>,
    pub expected: BTreeMap<String, i64>,
    #[serde(default)]
    pub catalog_generation: i64,
}
impl Job {
    pub fn view(&self) -> Value {
        json!({"id":self.id,"status":self.status,"source_url":self.source_url,"source_version":self.source_version,"created_at_ms":self.created_at_ms,"finished_at_ms":self.finished_at_ms,"error":self.error,"counts":self.counts,"conflicts":self.conflicts})
    }
}
fn decimal(v: &Value) -> Result<Decimal, String> {
    let raw = v
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string());
    let d = Decimal::from_str(&raw)
        .or_else(|_| Decimal::from_scientific(&raw))
        .map_err(|e| e.to_string())?;
    if d.is_sign_negative() {
        return Err("negative price".into());
    }
    Ok(d)
}
const CHARGES: [&str; 4] = ["prompt", "completion", "cache_read", "cache_write"];
fn rates(values: [Option<Decimal>; 4]) -> PriceRates {
    PriceRates {
        input: values[0],
        output: values[1],
        cache_read: values[2],
        cache_write: values[3],
    }
}
fn quote(p: &Value) -> Result<(PriceCard, bool), String> {
    let charges = p["charges"].as_object().ok_or("missing charges")?;
    let mut values = [None; 4];
    let mut partial = charges.keys().any(|k| !CHARGES.contains(&k.as_str()));
    for (i, key) in CHARGES.iter().enumerate() {
        if let Some(c) = charges.get(*key) {
            if c["unit"] == "per_M_tokens" {
                values[i] = Some(decimal(&c["price"])?);
            } else {
                partial = true;
            }
        }
    }
    if values.iter().all(Option::is_none) {
        return Err("no supported token prices".into());
    }
    let mut tiers = BTreeMap::new();
    for track in p["tracks"].as_array().into_iter().flatten() {
        let triggers = track["triggers"]
            .as_array()
            .ok_or("invalid track triggers")?;
        if triggers.is_empty() {
            continue;
        }
        if triggers.len() != 1 || triggers[0]["kind"] != "input_tokens_above" {
            partial = true;
            continue;
        }
        let trigger = &triggers[0];
        let threshold = trigger["threshold"]
            .as_i64()
            .and_then(|value| {
                value.checked_sub(i64::from(trigger["inclusive"].as_bool().unwrap_or(false)))
            })
            .ok_or("invalid context threshold")?;
        if threshold <= 0 {
            return Err("invalid context threshold".into());
        }
        let factor = track
            .get("factor")
            .map(decimal)
            .transpose()?
            .unwrap_or(Decimal::ONE);
        let mut tier_values = values;
        for (i, key) in CHARGES.iter().enumerate() {
            let f = track["charge_factors"]
                .get(*key)
                .map(decimal)
                .transpose()?
                .unwrap_or(factor);
            tier_values[i] = values[i]
                .map(|v| v.checked_mul(f).ok_or("price overflow"))
                .transpose()?;
        }
        if tiers.insert(threshold, rates(tier_values)).is_some() {
            return Err("ambiguous context tiers".into());
        }
    }
    Ok((
        PriceCard {
            base: rates(values),
            tiers: tiers
                .into_iter()
                .map(|(over_total_input_tokens, rates)| ContextPriceTier {
                    over_total_input_tokens,
                    rates,
                })
                .collect(),
        },
        partial,
    ))
}
pub fn parse(bytes: &[u8]) -> Result<(String, Vec<CatalogModel>, usize), String> {
    let hash = blake3::hash(bytes).to_hex().to_string();
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return parse_toml(bytes, &hash);
    }
    #[derive(Deserialize)]
    struct SchemaProbe {
        #[serde(default)]
        schema: Option<String>,
    }
    let probe: SchemaProbe = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if probe.schema.is_none() {
        return parse_litellm_streaming(bytes, &hash);
    }
    let root: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if root["schema"] != "cchp.pricing-table/v1" || root["currency"] != "USD" {
        return Err("unsupported pricing schema or currency".into());
    }
    let version = root["version"].as_str().unwrap_or(&hash).to_string();
    let rows = root["models"].as_array().ok_or("models must be an array")?;
    let mut out = Vec::new();
    let mut failed = 0;
    for row in rows {
        let Some(name) = row["model_name"].as_str().filter(|n| !n.is_empty()) else {
            failed += 1;
            continue;
        };
        let offers = row["pricing"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let selected = [true, false].into_iter().find_map(|official| {
            offers
                .iter()
                .filter(|p| p["official"].as_bool().unwrap_or(false) == official)
                .find_map(|p| quote(p).ok().map(|q| (p, q)))
        });
        let (price_data, quote_provider, adaptation) = if let Some((p, (card, partial))) = selected
        {
            (
                Some(card.to_json()),
                p["provider"].as_str().unwrap_or_default().to_string(),
                if partial { "partial" } else { "supported" },
            )
        } else {
            failed += 1;
            (None, String::new(), "unsupported")
        };
        out.push(CatalogModel {
            model_name: name.into(),
            display_name: row["display_name"].as_str().unwrap_or(name).into(),
            brand: row["vendor"].as_str().unwrap_or_default().into(),
            aliases: row["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            price_data,
            quote_provider,
            source_version: version.clone(),
            adaptation: adaptation.into(),
            metadata: Value::Null,
        });
    }
    finalize(version, out, failed)
}
const LITELLM_RATES: [&str; 4] = [
    "input_cost_per_token",
    "output_cost_per_token",
    "cache_read_input_token_cost",
    "cache_creation_input_token_cost",
];

fn per_million(value: &Value) -> Result<Decimal, String> {
    decimal(value)?
        .checked_mul(Decimal::from(1_000_000))
        .ok_or_else(|| "price overflow".into())
}

fn litellm_card(row: &Value) -> Result<(PriceCard, bool), String> {
    let fields = row.as_object().ok_or("invalid LiteLLM model")?;
    let mut values = [None; 4];
    for (i, key) in LITELLM_RATES.iter().enumerate() {
        values[i] = fields
            .get(*key)
            .filter(|v| !v.is_null())
            .map(per_million)
            .transpose()?;
    }
    if values.iter().all(Option::is_none) {
        return Err("no supported token prices".into());
    }
    let base = rates(values);
    let mut tiers = BTreeMap::new();
    let mut partial = false;
    for (key, value) in fields {
        if LITELLM_RATES.contains(&key.as_str()) || value.is_null() {
            continue;
        }
        let mut supported = false;
        for (i, base_key) in LITELLM_RATES.iter().enumerate() {
            if let Some(threshold) = key
                .strip_prefix(&format!("{base_key}_above_"))
                .and_then(|suffix| suffix.strip_suffix("_tokens"))
            {
                let (digits, multiplier) = threshold
                    .strip_suffix('k')
                    .map(|n| (n, 1000_i64))
                    .unwrap_or((threshold, 1));
                // Duration-qualified prices are not pure context tiers.
                if !digits.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let threshold = digits
                    .parse::<i64>()
                    .ok()
                    .and_then(|n| n.checked_mul(multiplier))
                    .filter(|n| *n > 0)
                    .ok_or("invalid LiteLLM context threshold")?;
                tiers.entry(threshold).or_insert([None; 4])[i] = Some(per_million(value)?);
                supported = true;
                break;
            }
        }
        if !supported && key.contains("cost") {
            partial = true;
        }
    }
    Ok((
        PriceCard {
            base,
            tiers: tiers
                .into_iter()
                .map(|(over_total_input_tokens, updates)| {
                    for (current, update) in values.iter_mut().zip(updates) {
                        if update.is_some() {
                            *current = update;
                        }
                    }
                    ContextPriceTier {
                        over_total_input_tokens,
                        rates: rates(values),
                    }
                })
                .collect(),
        },
        partial,
    ))
}

fn parse_litellm_entry(name: String, row: &Value, version: &str) -> (Option<CatalogModel>, bool) {
    if name == "sample_spec" {
        return (None, false);
    }
    if name.is_empty() || !row.is_object() {
        return (None, true);
    }
    let (price_data, adaptation, failed) = match litellm_card(row) {
        Ok((card, partial)) => (
            Some(card.to_json()),
            if partial { "partial" } else { "supported" },
            false,
        ),
        Err(_) => (None, "unsupported", true),
    };
    let provider = row["litellm_provider"].as_str().unwrap_or_default();
    let display_name = row["display_name"].as_str().unwrap_or(&name).to_owned();
    (
        Some(CatalogModel {
            model_name: name,
            display_name,
            // Hosting providers do not necessarily identify the model's manufacturer.
            brand: String::new(),
            aliases: vec![],
            price_data,
            quote_provider: provider.into(),
            source_version: version.into(),
            adaptation: adaptation.into(),
            metadata: Value::Null,
        }),
        failed,
    )
}

fn parse_litellm_streaming(
    bytes: &[u8],
    version: &str,
) -> Result<(String, Vec<CatalogModel>, usize), String> {
    struct LiteLlmMapVisitor<'a> {
        version: &'a str,
        out: Vec<CatalogModel>,
        failed: usize,
    }

    impl<'de> serde::de::Visitor<'de> for LiteLlmMapVisitor<'_> {
        type Value = (Vec<CatalogModel>, usize);

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("LiteLLM catalog JSON object")
        }

        fn visit_map<A>(mut self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            while let Some((name, row)) = map.next_entry::<String, Value>()? {
                let (model, failed) = parse_litellm_entry(name, &row, self.version);
                if failed {
                    self.failed += 1;
                }
                if let Some(m) = model {
                    self.out.push(m);
                }
            }
            Ok((self.out, self.failed))
        }
    }

    let mut de = serde_json::Deserializer::from_slice(bytes);
    let (out, failed) = serde::Deserializer::deserialize_map(
        &mut de,
        LiteLlmMapVisitor {
            version,
            out: Vec::new(),
            failed: 0,
        },
    )
    .map_err(|e| e.to_string())?;
    finalize(version.into(), out, failed)
}

fn finalize(
    version: String,
    models: Vec<CatalogModel>,
    mut failed: usize,
) -> Result<(String, Vec<CatalogModel>, usize), String> {
    let mut grouped: BTreeMap<String, Vec<CatalogModel>> = BTreeMap::new();
    for m in models {
        grouped.entry(m.model_name.clone()).or_default().push(m);
    }
    let canonical: HashSet<_> = grouped.keys().cloned().collect();
    let mut out = Vec::new();
    for (_, mut group) in grouped {
        if group.len() == 1 {
            out.push(group.remove(0));
        } else {
            failed += group.len();
        }
    }
    if out.is_empty() || out.iter().all(|m| m.price_data.is_none()) {
        return Err("catalog contains no valid token prices".into());
    }
    // Only explicit, unique aliases can become price keys; canonical IDs always win.
    let mut aliases: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, m) in out.iter().enumerate() {
        for a in &m.aliases {
            if !a.is_empty() && !canonical.contains(a) {
                aliases.entry(a.clone()).or_default().push(i);
            }
        }
    }
    for (alias, mut indices) in aliases {
        indices.sort_unstable();
        indices.dedup();
        if indices.len() == 1 {
            let mut m = out[indices[0]].clone();
            m.model_name = alias;
            out.push(m);
        }
    }
    Ok((version, out, failed))
}

const KNOWN_VENDOR_HYPHEN_PREFIXES: &[&str] = &[
    "",
    "amazon-",
    "anthropic-",
    "openai-",
    "google-",
    "meta-",
    "mistral-",
    "cloudflare-",
    "deepseek-",
    "qwen-",
    "moonshot-",
    "minimax-",
    "zai-",
];

pub fn is_synthesized_catalog_model(model: &CatalogModel) -> bool {
    model.metadata.get("matched_from").is_some()
}

fn push_unique_index(bucket: &mut Vec<usize>, index: usize) {
    if !bucket.contains(&index) {
        bucket.push(index);
    }
}

fn strip_context_bracket_suffix(lower: &str) -> &str {
    let Some(without_close) = lower.strip_suffix(']') else {
        return lower;
    };
    let Some((prefix, bracket_inner)) = without_close.rsplit_once('[') else {
        return lower;
    };
    if prefix.is_empty() {
        return lower;
    }
    let Some(digits) = bracket_inner
        .strip_suffix('k')
        .or_else(|| bracket_inner.strip_suffix('m'))
    else {
        return lower;
    };
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        prefix
    } else {
        lower
    }
}

fn is_free_tier_model_name(lower: &str) -> bool {
    lower.ends_with(":free")
        || lower.ends_with("-free")
        || lower.contains(":free-")
        || lower.ends_with("/free")
}

fn strip_bedrock_revision(lower: &str) -> &str {
    let Some((before_colon, rev_digits)) = lower.rsplit_once(':') else {
        return lower;
    };
    if rev_digits.is_empty() || !rev_digits.bytes().all(|b| b.is_ascii_digit()) {
        return lower;
    }
    let Some((stem, ver_digits)) = before_colon.rsplit_once("-v") else {
        return lower;
    };
    if !stem.is_empty() && !ver_digits.is_empty() && ver_digits.bytes().all(|b| b.is_ascii_digit())
    {
        stem
    } else {
        lower
    }
}

fn strip_vendor_dot_prefixes(leaf: &str) -> Vec<&str> {
    let mut out = vec![leaf];
    let mut cur = leaf;
    while let Some((head, tail)) = cur.split_once('.') {
        let valid_head = !head.is_empty()
            && head.as_bytes()[0].is_ascii_alphabetic()
            && (head
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
                || head == "ai21");
        let valid_tail = !tail.is_empty() && tail.as_bytes()[0].is_ascii_alphabetic();
        if valid_head && valid_tail {
            out.push(tail);
            cur = tail;
        } else {
            break;
        }
    }
    out
}

fn strip_runtime_mode_tag(leaf: &str) -> &str {
    let Some((stem, tag)) = leaf.rsplit_once(':') else {
        return leaf;
    };
    if !stem.is_empty()
        && matches!(
            tag,
            "latest" | "cloud" | "online" | "exacto" | "nitro" | "extended" | "thinking"
        )
    {
        stem
    } else {
        leaf
    }
}

fn normalize_compact_key(input: &str) -> String {
    let s = strip_bedrock_revision(input);
    let bytes = s.as_bytes();
    let mut step = String::with_capacity(bytes.len());
    for i in 0..bytes.len() {
        let ch = bytes[i];
        if ch == b':'
            || ch == b'@'
            || (ch == b'.'
                && i > 0
                && i + 1 < bytes.len()
                && bytes[i - 1].is_ascii_digit()
                && bytes[i + 1].is_ascii_digit())
        {
            step.push('-');
        } else {
            step.push(char::from(ch));
        }
    }
    let step_bytes = step.as_bytes();
    let alpha_len = step_bytes
        .iter()
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    if alpha_len > 0
        && step_bytes.get(alpha_len) == Some(&b'-')
        && step_bytes
            .get(alpha_len + 1)
            .is_some_and(u8::is_ascii_digit)
    {
        let mut collapsed = String::with_capacity(step.len() - 1);
        collapsed.push_str(&step[..alpha_len]);
        collapsed.push_str(&step[alpha_len + 1..]);
        collapsed
    } else {
        step
    }
}

fn is_valid_date_token(token: &str) -> bool {
    match token.len() {
        4 if token.bytes().all(|b| b.is_ascii_digit()) => {
            let mm = token[..2].parse::<u32>().unwrap_or(0);
            let dd = token[2..].parse::<u32>().unwrap_or(0);
            (1..=12).contains(&mm) && (1..=31).contains(&dd)
        }
        6 if token.bytes().all(|b| b.is_ascii_digit()) => {
            let yyyy = token[..4].parse::<u32>().unwrap_or(0);
            let mm = token[4..].parse::<u32>().unwrap_or(0);
            (2020..=2039).contains(&yyyy) && (1..=12).contains(&mm)
        }
        8 if token.bytes().all(|b| b.is_ascii_digit()) => {
            let yyyy = token[..4].parse::<u32>().unwrap_or(0);
            let mm = token[4..6].parse::<u32>().unwrap_or(0);
            let dd = token[6..].parse::<u32>().unwrap_or(0);
            (2020..=2039).contains(&yyyy) && (1..=12).contains(&mm) && (1..=31).contains(&dd)
        }
        10 => {
            let bytes = token.as_bytes();
            if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
                return false;
            }
            let yyyy = token[..4].parse::<u32>().unwrap_or(0);
            let mm = token[5..7].parse::<u32>().unwrap_or(0);
            let dd = token[8..10].parse::<u32>().unwrap_or(0);
            (2020..=2039).contains(&yyyy) && (1..=12).contains(&mm) && (1..=31).contains(&dd)
        }
        _ => false,
    }
}

fn strip_validated_date_suffix(input: &str) -> Option<&str> {
    for len in [10_usize, 8, 6, 4] {
        if input.len() > len + 1 {
            let split_at = input.len() - len;
            let sep = input.as_bytes()[split_at - 1];
            if matches!(sep, b'-' | b':' | b'@') && is_valid_date_token(&input[split_at..]) {
                return Some(&input[..split_at - 1]);
            }
        }
    }
    None
}

fn is_number_b_token(token: &str) -> bool {
    let Some(num) = token.strip_suffix('b') else {
        return false;
    };
    if num.is_empty() {
        return false;
    }
    let mut dots = 0_usize;
    let mut digits = 0_usize;
    for b in num.bytes() {
        if b.is_ascii_digit() {
            digits += 1;
        } else if b == b'.' {
            dots += 1;
        } else {
            return false;
        }
    }
    digits > 0 && dots <= 1 && !num.starts_with('.') && !num.ends_with('.')
}

fn is_param_size_tag(tag: &str) -> bool {
    if let Some((total, active)) = tag.split_once("-a") {
        is_number_b_token(total) && is_number_b_token(active)
    } else {
        is_number_b_token(tag)
    }
}

fn starts_with_param_size(remainder: &str) -> bool {
    let token = remainder.split(['-', ':']).next().unwrap_or_default();
    is_number_b_token(token)
}

fn is_pure_numeric_version(token: &str) -> bool {
    let clean = token.strip_prefix('v').unwrap_or(token);
    !clean.is_empty()
        && clean
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn first_party_makers(leaf: &str) -> &'static [&'static str] {
    if leaf.starts_with("gpt-")
        || leaf.starts_with("chatgpt-")
        || leaf == "o1"
        || leaf.starts_with("o1-")
        || leaf == "o3"
        || leaf.starts_with("o3-")
        || leaf == "o4"
        || leaf.starts_with("o4-")
    {
        &["openai"]
    } else if leaf.starts_with("claude") {
        &["anthropic", "anthropic_google_cloud"]
    } else if leaf.starts_with("gemini") || leaf.starts_with("gemma") {
        &["gemini", "vertex_ai-language-models"]
    } else if leaf.starts_with("deepseek") {
        &["deepseek"]
    } else if leaf.starts_with("qwen") || leaf.starts_with("qwq") || leaf.starts_with("qvq") {
        &["dashscope", "qwencloud", "qwen_ai_platform"]
    } else if leaf.starts_with("glm") || leaf.starts_with("chatglm") {
        &["zai"]
    } else if leaf.starts_with("kimi") || leaf.starts_with("moonshot") {
        &["moonshot"]
    } else if leaf.starts_with("minimax") {
        &["minimax"]
    } else if leaf.starts_with("grok") {
        &["xai"]
    } else if leaf.starts_with("mistral")
        || leaf.starts_with("mixtral")
        || leaf.starts_with("codestral")
        || leaf.starts_with("pixtral")
        || leaf.starts_with("ministral")
    {
        &["mistral"]
    } else if leaf.starts_with("doubao") {
        &["volcengine"]
    } else if leaf.starts_with("clef") {
        &["cloudflare"]
    } else if leaf.starts_with("ergo") || leaf.starts_with("nova") {
        &["bedrock", "bedrock_converse"]
    } else {
        &[]
    }
}

struct IndexedCatalogEntry<'a> {
    model: &'a CatalogModel,
    card: PriceCard,
    leaf_lower: String,
}

pub struct CatalogMatcher<'a> {
    entries: Vec<IndexedCatalogEntry<'a>>,
    exact_lower: HashMap<String, Vec<usize>>,
    tail_lower: HashMap<String, Vec<usize>>,
    compact_map: HashMap<String, Vec<usize>>,
}

type EntryRankKey<'a> = (bool, bool, usize, usize, &'a str);
type QuoteGroupScore<'a> = (
    usize,
    bool,
    bool,
    std::cmp::Reverse<EntryRankKey<'a>>,
    usize,
);

impl<'a> CatalogMatcher<'a> {
    pub fn new(models: &'a [CatalogModel]) -> Self {
        let mut entries = Vec::new();
        let mut exact_lower: HashMap<String, Vec<usize>> = HashMap::new();
        let mut tail_lower: HashMap<String, Vec<usize>> = HashMap::new();
        let mut compact_map: HashMap<String, Vec<usize>> = HashMap::new();

        for model in models {
            if is_synthesized_catalog_model(model) {
                continue;
            }
            let Some(card) = model
                .price_data
                .as_ref()
                .and_then(|value| PriceCard::from_json(value).ok())
            else {
                continue;
            };
            let lower = model.model_name.trim().to_ascii_lowercase();
            if lower.is_empty() {
                continue;
            }
            let leaf_raw = lower.rsplit('/').next().unwrap_or(lower.as_str());
            let stripped_dots = strip_vendor_dot_prefixes(leaf_raw);
            let leaf_lower = stripped_dots
                .last()
                .copied()
                .unwrap_or(leaf_raw)
                .to_string();

            let idx = entries.len();
            entries.push(IndexedCatalogEntry {
                model,
                card,
                leaf_lower,
            });

            push_unique_index(exact_lower.entry(lower.clone()).or_default(), idx);

            let mut rest = lower.as_str();
            loop {
                push_unique_index(tail_lower.entry(rest.to_string()).or_default(), idx);
                let Some((_, next)) = rest.split_once('/') else {
                    break;
                };
                rest = next;
            }

            for sv in stripped_dots {
                push_unique_index(tail_lower.entry(sv.to_string()).or_default(), idx);
                let br = strip_bedrock_revision(sv);
                if br != sv {
                    push_unique_index(tail_lower.entry(br.to_string()).or_default(), idx);
                }
                push_unique_index(
                    compact_map.entry(normalize_compact_key(sv)).or_default(),
                    idx,
                );
            }
        }

        Self {
            entries,
            exact_lower,
            tail_lower,
            compact_map,
        }
    }

    fn entry_rank_key(&self, idx: usize) -> EntryRankKey<'_> {
        let entry = &self.entries[idx];
        let has_cache =
            entry.card.base.cache_read.is_some() || entry.card.base.cache_write.is_some();
        let has_tiers = !entry.card.tiers.is_empty();
        let slash_count = entry
            .model
            .model_name
            .bytes()
            .filter(|&b| b == b'/')
            .count();
        (
            !has_cache,
            !has_tiers,
            slash_count,
            entry.model.model_name.len(),
            entry.model.model_name.as_str(),
        )
    }

    fn select_best_quote(
        &self,
        candidates: &[usize],
        allow_zero_only: bool,
    ) -> Option<&'a CatalogModel> {
        let mut pool = Vec::with_capacity(candidates.len());
        for &idx in candidates {
            push_unique_index(&mut pool, idx);
        }
        if pool.is_empty() {
            return None;
        }

        if !allow_zero_only {
            let has_positive = pool.iter().any(|&idx| {
                let base = &self.entries[idx].card.base;
                base.input.is_some_and(|d| d > Decimal::ZERO)
                    || base.output.is_some_and(|d| d > Decimal::ZERO)
            });
            if has_positive {
                pool.retain(|&idx| {
                    let base = &self.entries[idx].card.base;
                    base.input.is_some_and(|d| d > Decimal::ZERO)
                        || base.output.is_some_and(|d| d > Decimal::ZERO)
                });
            }
        }

        let makers = first_party_makers(&self.entries[pool[0]].leaf_lower);
        if !makers.is_empty()
            && pool
                .iter()
                .any(|&idx| makers.contains(&self.entries[idx].model.quote_provider.as_str()))
        {
            pool.retain(|&idx| makers.contains(&self.entries[idx].model.quote_provider.as_str()));
        }

        let bare: Vec<usize> = pool
            .iter()
            .copied()
            .filter(|&idx| !self.entries[idx].model.model_name.contains('/'))
            .collect();
        if bare.len() == 1 {
            return Some(self.entries[bare[0]].model);
        }

        let mut groups: BTreeMap<(Option<Decimal>, Option<Decimal>), Vec<usize>> = BTreeMap::new();
        for idx in pool {
            let base = &self.entries[idx].card.base;
            let key = (
                base.input.map(|d| d.normalize()),
                base.output.map(|d| d.normalize()),
            );
            groups.entry(key).or_default().push(idx);
        }

        let mut best_rep: Option<QuoteGroupScore<'_>> = None;

        for indices in groups.into_values() {
            let Some(&rep_idx) = indices.iter().min_by_key(|&&idx| self.entry_rank_key(idx)) else {
                continue;
            };
            let has_bare = indices
                .iter()
                .any(|&idx| !self.entries[idx].model.model_name.contains('/'));
            let has_cache = indices.iter().any(|&idx| {
                let base = &self.entries[idx].card.base;
                base.cache_read.is_some() || base.cache_write.is_some()
            });
            let score = (
                indices.len(),
                has_bare,
                has_cache,
                std::cmp::Reverse(self.entry_rank_key(rep_idx)),
                rep_idx,
            );
            if best_rep.as_ref().is_none_or(|current| score > *current) {
                best_rep = Some(score);
            }
        }

        best_rep.map(|(_, _, _, _, idx)| self.entries[idx].model)
    }

    pub fn resolve(&self, raw_model: &str) -> Option<&'a CatalogModel> {
        let trimmed = raw_model.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        if is_free_tier_model_name(&lower) {
            let mut free_cands = Vec::new();
            if let Some(exact) = self.exact_lower.get(&lower) {
                free_cands.extend_from_slice(exact);
            }
            if let Some(tail) = self.tail_lower.get(&lower) {
                free_cands.extend_from_slice(tail);
            }
            return self.select_best_quote(&free_cands, true);
        }

        let ml = strip_context_bracket_suffix(&lower);
        if let Some(exact) = self.exact_lower.get(ml) {
            return self.select_best_quote(exact, false);
        }

        let leaf = ml.rsplit('/').next().unwrap_or(ml);
        let stripped_leaves = strip_vendor_dot_prefixes(leaf);
        let clean_leaf = stripped_leaves.last().copied().unwrap_or(leaf);

        let mut tail_cands = Vec::new();
        if let Some(rows) = self.tail_lower.get(ml) {
            tail_cands.extend_from_slice(rows);
        }
        for sv in &stripped_leaves {
            if let Some(rows) = self.tail_lower.get(*sv) {
                tail_cands.extend_from_slice(rows);
            }
        }
        if !tail_cands.is_empty() {
            let makers = first_party_makers(clean_leaf);
            if !makers.is_empty()
                && !tail_cands
                    .iter()
                    .any(|&idx| makers.contains(&self.entries[idx].model.quote_provider.as_str()))
                && let Some(compact_rows) = self.compact_map.get(&normalize_compact_key(clean_leaf))
            {
                for &idx in compact_rows {
                    if makers.contains(&self.entries[idx].model.quote_provider.as_str()) {
                        push_unique_index(&mut tail_cands, idx);
                    }
                }
            }
            return self.select_best_quote(&tail_cands, false);
        }

        let base_leaf = strip_runtime_mode_tag(clean_leaf);
        if base_leaf != clean_leaf
            && let Some(rows) = self.tail_lower.get(base_leaf)
        {
            return self.select_best_quote(rows, false);
        }

        let colon_dash = base_leaf.replace([':', '@'], "-");
        if let Some(rows) = self.tail_lower.get(&colon_dash) {
            return self.select_best_quote(rows, false);
        }

        let compact = normalize_compact_key(base_leaf);
        if let Some(rows) = self.compact_map.get(&compact) {
            return self.select_best_quote(rows, false);
        }
        for suffix in ["-instruct", "-it"] {
            let candidate = format!("{compact}{suffix}");
            if let Some(rows) = self.compact_map.get(&candidate) {
                return self.select_best_quote(rows, false);
            }
        }

        if let Some(date_stripped) = strip_validated_date_suffix(base_leaf)
            .or_else(|| strip_validated_date_suffix(&colon_dash))
        {
            if let Some(rows) = self.tail_lower.get(date_stripped) {
                return self.select_best_quote(rows, false);
            }
            let date_compact = normalize_compact_key(date_stripped);
            if let Some(rows) = self.compact_map.get(&date_compact) {
                return self.select_best_quote(rows, false);
            }
        }

        if let Some((stem, tag)) = base_leaf.split_once(':')
            && !stem.is_empty()
            && is_param_size_tag(tag)
            && let Some(rows) = self.tail_lower.get(stem)
        {
            let sized_prefix = format!("{stem}-");
            let has_distinct_sized_variants = self.tail_lower.keys().any(|key| {
                !key.contains('/')
                    && key
                        .strip_prefix(&sized_prefix)
                        .is_some_and(starts_with_param_size)
            });
            if !has_distinct_sized_variants {
                return self.select_best_quote(rows, false);
            }
        }

        let mut ver_cands = Vec::new();
        let mut majors = HashSet::new();
        for (key_tail, rows) in &self.tail_lower {
            if key_tail.contains('/') {
                continue;
            }
            for vendor_prefix in KNOWN_VENDOR_HYPHEN_PREFIXES {
                let prefix = format!("{vendor_prefix}{colon_dash}-");
                if let Some(remainder) = key_tail.strip_prefix(&prefix)
                    && is_pure_numeric_version(remainder)
                {
                    let major = remainder
                        .strip_prefix('v')
                        .unwrap_or(remainder)
                        .split('.')
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    majors.insert(major);
                    ver_cands.extend_from_slice(rows);
                }
            }
        }
        if !ver_cands.is_empty() && majors.len() == 1 {
            return self.select_best_quote(&ver_cands, false);
        }

        None
    }

    pub fn synthesize_for(&self, local_model_name: &str) -> Option<CatalogModel> {
        let trimmed = local_model_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let matched = self.resolve(trimmed)?;
        let metadata = json!({
            "matched_from": matched.model_name,
        });
        let display_name = if matched.display_name == matched.model_name {
            trimmed.to_string()
        } else {
            matched.display_name.clone()
        };
        Some(CatalogModel {
            model_name: trimmed.to_string(),
            display_name,
            brand: matched.brand.clone(),
            aliases: vec![],
            price_data: matched.price_data.clone(),
            quote_provider: matched.quote_provider.clone(),
            source_version: matched.source_version.clone(),
            adaptation: matched.adaptation.clone(),
            metadata,
        })
    }
}
fn legacy_rate(item: &toml_edit::Item) -> Result<Decimal, String> {
    let mut value = item.as_value().ok_or("invalid TOML price")?.clone();
    value.decor_mut().clear();
    let raw = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string().replace('_', ""));
    decimal(&Value::String(raw))?
        .checked_mul(Decimal::from(1_000_000))
        .ok_or_else(|| "price overflow".into())
}
fn parse_toml(bytes: &[u8], hash: &str) -> Result<(String, Vec<CatalogModel>, usize), String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| e.to_string())?;
    let version = doc
        .get("metadata")
        .and_then(|m| m.get("version"))
        .and_then(toml_edit::Item::as_str)
        .unwrap_or(hash);
    let table = doc
        .get("models")
        .and_then(toml_edit::Item::as_table)
        .unwrap_or(doc.as_table());
    let keys = [
        "input_cost_per_token",
        "output_cost_per_token",
        "cache_read_input_token_cost",
        "cache_creation_input_token_cost",
    ];
    let mut out = Vec::new();
    let mut failed = 0;
    for (name, item) in table {
        if name == "metadata" {
            continue;
        }
        let parsed = (|| -> Result<PriceCard, String> {
            let mut values = [None; 4];
            for (i, key) in keys.iter().enumerate() {
                values[i] = item.get(key).map(legacy_rate).transpose()?;
            }
            if values.iter().all(Option::is_none) {
                return Err("no prices".into());
            }
            let mut tiers = BTreeMap::new();
            for (key, value) in item.as_table_like().ok_or("invalid model table")?.iter() {
                for (i, base_key) in keys.iter().enumerate() {
                    if let Some(suffix) = key.strip_prefix(&format!("{base_key}_above_"))
                        && let Some(threshold) = suffix.strip_suffix("_tokens")
                    {
                        let (digits, multiplier) = threshold
                            .strip_suffix('k')
                            .map(|n| (n, 1000_i64))
                            .unwrap_or((threshold, 1));
                        let threshold = digits
                            .parse::<i64>()
                            .ok()
                            .and_then(|n| n.checked_mul(multiplier))
                            .filter(|n| *n > 0)
                            .ok_or("invalid legacy context threshold")?;
                        tiers.entry(threshold).or_insert([None; 4])[i] = Some(legacy_rate(value)?);
                    }
                }
            }
            Ok(PriceCard {
                base: rates(values),
                tiers: tiers
                    .into_iter()
                    .map(|(over_total_input_tokens, updates)| {
                        for (current, update) in values.iter_mut().zip(updates) {
                            if update.is_some() {
                                *current = update;
                            }
                        }
                        ContextPriceTier {
                            over_total_input_tokens,
                            rates: rates(values),
                        }
                    })
                    .collect(),
            })
        })();
        let price_data = match parsed {
            Ok(card) => Some(card.to_json()),
            Err(_) => {
                failed += 1;
                None
            }
        };
        out.push(CatalogModel {
            model_name: name.into(),
            display_name: item
                .get("display_name")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or(name)
                .into(),
            brand: String::new(),
            aliases: vec![],
            adaptation: if price_data.is_some() {
                "partial"
            } else {
                "unsupported"
            }
            .into(),
            price_data,
            quote_provider: item
                .get("litellm_provider")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or("legacy")
                .into(),
            source_version: version.into(),
            metadata: Value::Null,
        });
    }
    finalize(version.into(), out, failed)
}

static TASK_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
async fn download(
    client: &crate::upstream::UpstreamClient,
    source: &str,
    proxy_url: Option<&str>,
) -> Result<Vec<u8>, String> {
    download_limited(
        client,
        source,
        Duration::from_secs(60),
        64 * 1024 * 1024,
        proxy_url,
    )
    .await
}
async fn download_limited(
    client: &crate::upstream::UpstreamClient,
    source: &str,
    timeout: Duration,
    max_bytes: usize,
    proxy_url: Option<&str>,
) -> Result<Vec<u8>, String> {
    tokio::time::timeout(timeout, async {
        let req = Request::builder()
            .method(Method::GET)
            .uri(source)
            .header("Accept", "application/json, application/toml, text/plain")
            .body(Full::new(Bytes::new()))
            .map_err(|e| e.to_string())?;
        let response = client.request_with_proxy(req, proxy_url).await?;
        if !response.status().is_success() {
            return Err(format!("pricing source returned {}", response.status()));
        }
        if response
            .headers()
            .get(hyper::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|size| size > max_bytes as u64)
        {
            return Err("pricing response exceeds size limit".into());
        }
        let bytes = Limited::new(response.into_body(), max_bytes)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok(bytes.to_vec())
    })
    .await
    .map_err(|_| {
        format!(
            "pricing download timed out after {} seconds",
            timeout.as_secs()
        )
    })?
}
struct LeaseHeartbeat(tokio::task::JoinHandle<()>);
impl Drop for LeaseHeartbeat {
    fn drop(&mut self) {
        self.0.abort();
    }
}
fn heartbeat(state: SharedState, owner: String) -> LeaseHeartbeat {
    LeaseHeartbeat(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match state.db.sync_renew(&owner, util::now_ms()).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    log::warn!("price sync lease renewal failed: {e}");
                    break;
                }
            }
        }
    }))
}
async fn start(state: SharedState, preview: bool) -> Result<String, String> {
    let _guard = TASK_GATE.lock().await;
    let config = state.runtime_settings.snapshot().price_sync;
    config.validate()?;
    let id = ulid::Ulid::new().to_string();
    let now = util::now_ms();
    if !state
        .db
        .sync_lease(&id, &id, now)
        .await
        .map_err(|e| e.to_string())?
    {
        let status = state.db.sync_status().await.map_err(|e| e.to_string())?;
        if let Some(id) = status["last_job_id"].as_str()
            && let Some(job) = state.db.sync_job(id).await.map_err(|e| e.to_string())?
            && job.status == "running"
            && job.kind == if preview { "preview" } else { "automatic" }
            && job.source_url == config.source_url
        {
            return Ok(id.to_owned());
        }
        return Err("a price sync task is already running".into());
    }
    let job = Job {
        id: id.clone(),
        status: "running".into(),
        kind: if preview { "preview" } else { "automatic" }.into(),
        source_url: config.source_url,
        source_version: String::new(),
        created_at_ms: now,
        finished_at_ms: None,
        error: None,
        counts: Counts::default(),
        conflicts: vec![],
        models: vec![],
        expected: BTreeMap::new(),
        catalog_generation: 0,
    };
    if let Err(e) = state.db.save_sync_job(&job).await {
        let _ = state.db.sync_release(&id).await;
        return Err(e.to_string());
    }
    tokio::spawn(async move {
        let _heartbeat = heartbeat(state.clone(), job.id.clone());
        let mut job = job;
        let result = async {
            let global_proxy = state.runtime_settings.outbound_proxy_url();
            let bytes = download(&state.upstream, &job.source_url, global_proxy.as_deref()).await?;
            let (version, models, failed) = tokio::task::spawn_blocking(move || parse(&bytes))
                .await
                .map_err(|e| e.to_string())??;
            job.source_version = version;
            job.models = models;
            job.counts.failed = failed;
            state
                .db
                .prepare_sync(&mut job)
                .await
                .map_err(|e| e.to_string())?;
            if preview {
                job.status = "preview".into();
            } else {
                job.counts = state
                    .db
                    .apply_sync(&job, &HashSet::new(), &job.id)
                    .await
                    .map_err(|e| e.to_string())?;
                job.status = "applied".into();
                state.caches.upstream.invalidate();
                if let Err(e) =
                    crate::admin::reconcile_unpriced_usage(&state, i64::MIN, i64::MAX).await
                {
                    job.error = Some(format!("history reconciliation pending: {e}"));
                }
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(e) = result {
            job.status = "failed".into();
            job.error = Some(e);
            job.counts.failed += 1;
        }
        job.finished_at_ms = Some(util::now_ms());
        if job.status != "preview" {
            job.models.clear();
            job.expected.clear();
            job.conflicts.clear();
        }
        if let Err(e) = state.db.save_sync_job(&job).await {
            log::error!("save price sync result: {e}");
        }
        if let Err(e) = state.db.sync_release(&job.id).await {
            log::error!("release price sync lease: {e}");
        }
        drop(job);
        util::trim_allocator_memory();
    });
    Ok(id)
}
pub async fn reconcile_inventory_prices(state: &SharedState) {
    let now = util::now_ms();
    match state.db.auto_match_missing_models_from_catalog(now).await {
        Ok(matched) if matched > 0 => {
            state.caches.upstream.invalidate();
            if let Err(error) =
                crate::admin::reconcile_unpriced_usage(state, i64::MIN, i64::MAX).await
            {
                log::warn!("price auto-match usage reconciliation pending: {error}");
            }
        }
        Ok(_) => {}
        Err(error) => {
            log::warn!("auto-match inventory prices from cloud catalog failed: {error}");
        }
    }

    let config = state.runtime_settings.snapshot().price_sync;
    if config.enabled
        && let Ok(status) = state.db.sync_status().await
        && status["running"] != true
    {
        let catalog_version = status["catalog_version"].as_str().unwrap_or_default();
        let last_attempt = status["last_attempt_ms"].as_i64().unwrap_or(0);
        let catalog_empty = catalog_version.is_empty();
        let cooldown_elapsed = now - last_attempt >= 30_000;
        if (catalog_empty
            || (cooldown_elapsed
                && state
                    .db
                    .sync_has_missing(catalog_version)
                    .await
                    .unwrap_or(false)))
            && let Err(error) = start(state.clone(), false).await
        {
            log::debug!("background price sync trigger skipped: {error}");
        }
    }
}

pub fn spawn(state: SharedState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        let mut cache_generation = -1;
        let mut first = true;
        loop {
            interval.tick().await;
            if first {
                match state
                    .db
                    .auto_match_missing_models_from_catalog(util::now_ms())
                    .await
                {
                    Ok(matched) if matched > 0 => {
                        state.caches.upstream.invalidate();
                        if let Err(error) =
                            crate::admin::reconcile_unpriced_usage(&state, i64::MIN, i64::MAX).await
                        {
                            log::warn!("startup price auto-match reconciliation pending: {error}");
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::warn!("startup price auto-match failed: {error}");
                    }
                }
                util::trim_allocator_memory();
            }
            // Reload persisted settings so other instances observe administrator changes.
            if let Ok(settings) =
                crate::runtime_settings::RuntimeSettings::load(&state.config, &state.db).await
            {
                state
                    .runtime_settings
                    .replace_price_sync(settings.snapshot().price_sync);
            }
            let config = state.runtime_settings.snapshot().price_sync;
            let Ok(status) = state.db.sync_status().await else {
                continue;
            };
            let generation = status["catalog_generation"].as_i64().unwrap_or(0);
            if generation != cache_generation {
                state.caches.upstream.invalidate();
                cache_generation = generation;
            }
            if !config.enabled {
                continue;
            }
            if status["running"] == true {
                continue;
            }
            let now = util::now_ms();
            let last = status["last_attempt_ms"].as_i64().unwrap_or(0);
            let due = (first && now - last >= 300_000)
                || now - last >= i64::from(config.interval_minutes) * 60_000;
            first = false;
            let version = status["catalog_version"].as_str().unwrap_or_default();
            let missing = !due
                && now - last >= 300_000
                && state.db.sync_has_missing(version).await.unwrap_or(false);
            if (due || missing)
                && let Err(e) = start(state.clone(), false).await
            {
                log::warn!("price sync: {e}");
            }
        }
    });
}
#[derive(Deserialize)]
struct ApplyRequest {
    source_version: String,
    #[serde(default)]
    use_cloud: HashSet<String>,
}
pub async fn handle(req: Request<hyper::body::Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let result: Result<Value, String> = async {
        match (method, path.as_str()) {
            (Method::GET, "/api/v1/price-sync") => {
                let mut status = state.db.sync_status().await.map_err(|e| e.to_string())?;
                let config = state.runtime_settings.snapshot().price_sync;
                status["next_run_ms"] = if config.enabled {
                    json!(
                        status["last_attempt_ms"].as_i64().unwrap_or(util::now_ms())
                            + i64::from(config.interval_minutes) * 60_000
                    )
                } else {
                    Value::Null
                };
                status["config"] = json!(config);
                if let Some(id) = status["last_job_id"].as_str()
                    && let Some(job) = state.db.sync_job(id).await.map_err(|e| e.to_string())?
                {
                    status["last_job"] = job.view();
                }
                Ok(status)
            }
            (Method::PUT, "/api/v1/price-sync/config") => {
                let (_, config, _) = http::read_json_limited::<SyncConfig>(req, 16384)
                    .await
                    .map_err(|_| "invalid sync configuration".to_string())?;
                config.validate()?;
                state
                    .runtime_settings
                    .update(&state.db, "price_sync", json!(config), util::now_ms())
                    .await?;
                Ok(json!(config))
            }
            (Method::POST, "/api/v1/price-sync/preview") => {
                Ok(json!({"id":start(state.clone(),true).await?}))
            }
            (Method::GET, _) if path.starts_with("/api/v1/price-sync/jobs/") => {
                let id = path.trim_start_matches("/api/v1/price-sync/jobs/");
                let mut job = state
                    .db
                    .sync_job(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("job not found or expired")?;
                if job.status == "running"
                    && util::now_ms() - job.created_at_ms > 300_000
                    && !state.db.sync_status().await.map_err(|e| e.to_string())?["running"]
                        .as_bool()
                        .unwrap_or(false)
                {
                    job.status = "failed".into();
                    job.error = Some("worker lease expired; retry synchronization".into());
                }
                Ok(job.view())
            }
            (Method::POST, _) if path.starts_with("/api/v1/price-sync/apply/") => {
                let (_, body, _) =
                    http::read_json_limited::<ApplyRequest>(req, state.config.max_request_bytes)
                        .await
                        .map_err(|_| "invalid apply request".to_string())?;
                let id = path.trim_start_matches("/api/v1/price-sync/apply/");
                let mut job = state
                    .db
                    .sync_job(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("preview not found or expired")?;
                if job.status != "preview"
                    || job.source_version != body.source_version
                    || util::now_ms() - job.created_at_ms > 86_400_000
                {
                    return Err("preview version is stale; create a new preview".into());
                }
                if body
                    .use_cloud
                    .iter()
                    .any(|name| !job.conflicts.iter().any(|c| &c.model_name == name))
                {
                    return Err("unknown manual conflict selection".into());
                }
                let owner = ulid::Ulid::new().to_string();
                if !state
                    .db
                    .sync_lease(&owner, &job.id, util::now_ms())
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Err("a price sync task is already running".into());
                }
                job.status = "running".into();
                job.kind = "apply".into();
                job.finished_at_ms = None;
                if let Err(e) = state.db.save_sync_job(&job).await {
                    let _ = state.db.sync_release(&owner).await;
                    return Err(e.to_string());
                }
                let view = job.view();
                tokio::spawn(async move {
                    let _heartbeat = heartbeat(state.clone(), owner.clone());
                    match state.db.apply_sync(&job, &body.use_cloud, &owner).await {
                        Ok(counts) => {
                            job.counts = counts;
                            job.status = "applied".into();
                            state.caches.upstream.invalidate();
                            if let Err(e) =
                                crate::admin::reconcile_unpriced_usage(&state, i64::MIN, i64::MAX)
                                    .await
                            {
                                job.error = Some(format!("history reconciliation pending: {e}"));
                            }
                        }
                        Err(e) => {
                            job.status = "failed".into();
                            job.error = Some(e.to_string());
                        }
                    }
                    job.finished_at_ms = Some(util::now_ms());
                    job.models.clear();
                    job.expected.clear();
                    job.conflicts.clear();
                    if let Err(e) = state.db.save_sync_job(&job).await {
                        log::error!("save applied sync job: {e}");
                    }
                    if let Err(e) = state.db.sync_release(&owner).await {
                        log::error!("release sync lease: {e}");
                    }
                    drop(job);
                    util::trim_allocator_memory();
                });
                Ok(view)
            }
            _ => Err("unknown price sync endpoint".into()),
        }
    }
    .await;
    match result {
        Ok(value) => http::json(
            if path.ends_with("/preview") || path.starts_with("/api/v1/price-sync/apply/") {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            },
            &value,
        ),
        Err(e) => http::json_error(StatusCode::CONFLICT, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn document(models: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({"schema":"cchp.pricing-table/v1","currency":"USD","version":"test-v1","models":models})).unwrap()
    }
    fn offer(price: &str, official: bool) -> Value {
        json!({"provider":if official {"maker"} else {"reseller"},"official":official,"charges":{"prompt":{"unit":"per_M_tokens","price":price},"completion":{"unit":"per_M_tokens","price":"2"}}})
    }
    #[test]
    fn parses_published_catalog_fixture() {
        let bytes = std::env::var("PRICE_SYNC_TEST_CATALOG")
            .ok()
            .map(|path| std::fs::read(path).unwrap())
            .unwrap_or_else(|| include_bytes!("../tests/fixtures/litellm-pricing.json").to_vec());
        let (version, models, failed) = parse(&bytes).unwrap();
        assert!(!version.is_empty());
        assert!(!models.is_empty());
        for model in &models {
            if let Some(card) = &model.price_data {
                PriceCard::from_json(card).unwrap();
            }
        }
        println!(
            "parsed {} model IDs including unambiguous aliases; {} unsupported/invalid rows",
            models.len(),
            failed
        );
    }
    #[test]
    fn litellm_prices_preserve_units_tiers_and_provider_ids() {
        let (_, models, failed) = parse(
            br#"{
            "sample_spec": {"input_cost_per_token": 0},
            "provider/model": {
                "litellm_provider": "provider",
                "input_cost_per_token": 0.000000123456789012345678,
                "output_cost_per_token": 2e-6,
                "cache_read_input_token_cost": 0,
                "cache_creation_input_token_cost": null,
                "input_cost_per_token_above_200k_tokens": 2.5e-6,
                "output_cost_per_token_above_400k_tokens": 4e-6,
                "input_cost_per_token_above_200k_tokens_priority": 9e-6,
                "cache_creation_input_token_cost_above_1hr_above_200k_tokens": 9e-6
            },
            "image": {"output_cost_per_image": 0.04},
            "negative": {"input_cost_per_token": -1},
            "malformed": {"input_cost_per_token": "nope"}
        }"#,
        )
        .unwrap();
        assert_eq!(failed, 3);
        assert_eq!(models.len(), 4);
        let model = models
            .iter()
            .find(|m| m.model_name == "provider/model")
            .unwrap();
        assert_eq!(model.quote_provider, "provider");
        assert!(model.aliases.is_empty());
        assert_eq!(model.adaptation, "partial");
        let card = PriceCard::from_json(model.price_data.as_ref().unwrap()).unwrap();
        assert_eq!(
            card.base.input.unwrap().normalize().to_string(),
            "0.123456789012345678"
        );
        assert_eq!(card.base.output, Some(Decimal::from(2)));
        assert_eq!(card.base.cache_read, Some(Decimal::ZERO));
        assert_eq!(card.base.cache_write, None);
        assert_eq!(card.tiers.len(), 2);
        assert_eq!(card.tiers[0].over_total_input_tokens, 200_000);
        assert_eq!(
            card.tiers[0].rates.input.unwrap().normalize().to_string(),
            "2.5"
        );
        assert_eq!(card.tiers[0].rates.output, Some(Decimal::from(2)));
        assert_eq!(card.tiers[1].over_total_input_tokens, 400_000);
        assert_eq!(card.tiers[1].rates.input, card.tiers[0].rates.input);
        assert_eq!(card.tiers[1].rates.output, Some(Decimal::from(4)));
        assert!(
            models
                .iter()
                .filter(|m| m.model_name != "provider/model")
                .all(|m| m.price_data.is_none())
        );
    }

    #[test]
    fn litellm_rejects_catalogs_without_real_token_prices() {
        assert!(parse(br#"{"sample_spec":{"input_cost_per_token":0}}"#).is_err());
        assert!(parse(br#"{"error":"upstream unavailable"}"#).is_err());
    }

    #[test]
    fn legacy_context_tiers_and_comments_are_exact() {
        let (_, models, _) = parse(
            br#"[metadata]
version = "legacy-v1"
[models."test"]
input_cost_per_token = 1e-6 # one dollar per million
output_cost_per_token = 2e-6
input_cost_per_token_above_200k_tokens = 2.5e-6
output_cost_per_token_above_400k_tokens = 4e-6
"#,
        )
        .unwrap();
        let card = PriceCard::from_json(models[0].price_data.as_ref().unwrap()).unwrap();
        assert_eq!(models[0].source_version, "legacy-v1");
        assert_eq!(card.tiers[0].over_total_input_tokens, 200000);
        assert_eq!(
            card.tiers[0].rates.input.unwrap().normalize().to_string(),
            "2.5"
        );
        assert_eq!(
            card.tiers[0].rates.output.unwrap().normalize().to_string(),
            "2"
        );
        assert_eq!(
            card.tiers[1].rates.input.unwrap().normalize().to_string(),
            "2.5"
        );
        assert_eq!(
            card.tiers[1].rates.output.unwrap().normalize().to_string(),
            "4"
        );
    }
    #[test]
    fn numeric_json_prices_keep_decimal_precision() {
        let (_,models,_) = parse(br#"{"schema":"cchp.pricing-table/v1","currency":"USD","models":[{"model_name":"precise","pricing":[{"charges":{"prompt":{"unit":"per_M_tokens","price":0.123456789012345678}}}]}]}"#).unwrap();
        assert_eq!(
            models[0].price_data.as_ref().unwrap()["base"]["input"],
            "0.123456789012345678"
        );
    }
    #[test]
    fn aliases_cannot_replace_ambiguous_canonical_ids() {
        let (_, models, _) = parse(&document(json!([
            {"model_name":"a","aliases":["duplicate"],"pricing":[offer("1",true)]},
            {"model_name":"duplicate","pricing":[offer("1",true)]},
            {"model_name":"duplicate","pricing":[offer("2",true)]}
        ])))
        .unwrap();
        assert!(!models.iter().any(|model| model.model_name == "duplicate"));
    }
    #[tokio::test]
    async fn migration_labels_existing_price_versions_manual() {
        use sqlx::Row;
        let db = crate::db::Database::connect("sqlite::memory:", 1)
            .await
            .unwrap();
        let crate::db::Database::Sqlite(pool) = &db else {
            unreachable!()
        };
        sqlx::raw_sql("CREATE TABLE model_prices (id INTEGER PRIMARY KEY); INSERT INTO model_prices(id) VALUES(1),(2);").execute(pool).await.unwrap();
        db.migrate_price_sync().await.unwrap();
        db.migrate_price_sync().await.unwrap();
        let rows = sqlx::query("SELECT source,source_version FROM model_prices")
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|row| row.get::<String, _>("source") == "manual"
                    && row.get::<Option<String>, _>("source_version").is_none())
        );
    }
    #[test]
    fn selects_first_valid_official_quote_and_preserves_unknown_rates() {
        let bytes = document(
            json!([{"model_name":"m","pricing":[offer("9",false),offer("-1",true),offer("0.123456789012345678",true),offer("3",true)]}]),
        );
        let (_, models, _) = parse(&bytes).unwrap();
        assert_eq!(models[0].quote_provider, "maker");
        let card = PriceCard::from_json(models[0].price_data.as_ref().unwrap()).unwrap();
        assert_eq!(card.base.input.unwrap().to_string(), "0.123456789012345678");
        assert_eq!(card.base.cache_read, None);
    }
    #[test]
    fn adapts_only_pure_context_tracks_with_exact_inclusive_boundaries() {
        let mut p = offer("1.25", true);
        p["tracks"] = json!([
            {"factor":"1","charge_factors":{"prompt":"2"},"triggers":[{"kind":"input_tokens_above","threshold":200000,"inclusive":true}]},
            {"factor":"0.5","triggers":[{"kind":"body_matches","field":"service_tier","pattern":"batch"}]}
        ]);
        let (card, partial) = quote(&p).unwrap();
        assert!(partial);
        assert_eq!(card.tiers[0].over_total_input_tokens, 199999);
        assert_eq!(card.tiers[0].rates.input.unwrap().to_string(), "2.50");
        assert_eq!(
            card.tier_index_for_usage(&crate::types::Usage {
                input_tokens: 199999,
                ..Default::default()
            }),
            0
        );
        assert_eq!(
            card.tier_index_for_usage(&crate::types::Usage {
                input_tokens: 200000,
                ..Default::default()
            }),
            1
        );
    }
    #[test]
    fn legacy_toml_converts_per_token_without_float_rounding() {
        let (_, models, _) = parse(
            br#"["test-model"]
input_cost_per_token = 0.000000123456789
output_cost_per_token = 2e-6
"#,
        )
        .unwrap();
        let card = PriceCard::from_json(models[0].price_data.as_ref().unwrap()).unwrap();
        assert_eq!(
            card.base.input.unwrap().normalize().to_string(),
            "0.123456789"
        );
        assert_eq!(card.base.output.unwrap().normalize().to_string(), "2");
    }
    #[test]
    fn invalid_rows_do_not_abort_valid_catalog_and_ambiguous_aliases_are_ignored() {
        let (_,models,failed)=parse(&document(json!([
            {"model_name":"a","aliases":["common","unique","b"],"pricing":[offer("1",true)]},
            {"model_name":"b","aliases":["common"],"pricing":[offer("2",true)]},
            {"model_name":"image","pricing":[{"charges":{"image":{"unit":"per_image","price":"3"}}}]},
            {"pricing":[]}
        ]))).unwrap();
        assert_eq!(failed, 2);
        assert!(!models.iter().any(|m| m.model_name == "common"));
        assert_eq!(models.iter().filter(|m| m.model_name == "b").count(), 1);
        assert!(models.iter().any(|m| m.model_name == "unique"));
        assert!(
            models
                .iter()
                .find(|m| m.model_name == "image")
                .unwrap()
                .price_data
                .is_none()
        );
    }
    #[test]
    fn rejects_empty_and_wrong_currency_documents() {
        assert!(parse(&document(json!([]))).is_err());
        assert!(
            parse(br#"{"schema":"cchp.pricing-table/v1","currency":"CNY","models":[]}"#).is_err()
        );
    }
    #[tokio::test]
    async fn sync_preserves_manual_prices_versions_and_inventory_and_rejects_stale_preview() {
        let dsn = std::env::var("PRICE_SYNC_TEST_DB").unwrap_or_else(|_| "sqlite::memory:".into());
        let db = crate::db::Database::connect(&dsn, 1).await.unwrap();
        db.migrate().await.unwrap();
        db.migrate().await.unwrap();
        let (_,models,_)=parse(&document(json!([{"model_name":"m","pricing":[offer("1",true)]},{"model_name":"n","pricing":[offer("2",true)]}]))).unwrap();
        let manual = db
            .insert_model_price(
                None,
                "m",
                &models[1].price_data.as_ref().unwrap().to_string(),
                1,
            )
            .await
            .unwrap();
        let make_job = || Job {
            id: ulid::Ulid::new().to_string(),
            status: "preview".into(),
            kind: "preview".into(),
            source_url: DEFAULT_SOURCE.into(),
            source_version: "v1".into(),
            created_at_ms: util::now_ms(),
            finished_at_ms: None,
            error: None,
            counts: Counts::default(),
            conflicts: vec![],
            models: models.clone(),
            expected: BTreeMap::new(),
            catalog_generation: 0,
        };
        let mut first = make_job();
        db.prepare_sync(&mut first).await.unwrap();
        assert_eq!(first.conflicts[0].local_id, manual);
        assert!(
            db.sync_lease("worker", "test-job", util::now_ms())
                .await
                .unwrap()
        );
        assert!(
            !db.sync_lease("other", "test-job", util::now_ms())
                .await
                .unwrap()
        );
        let counts = db
            .apply_sync(&first, &HashSet::new(), "worker")
            .await
            .unwrap();
        assert_eq!(counts.manual_preserved, 1);
        assert_eq!(counts.added, 1);
        assert!(db.list_all_provider_models().await.unwrap().is_empty());
        let prices = db.list_latest_model_prices().await.unwrap();
        assert_eq!(
            prices.iter().find(|p| p.model_name == "m").unwrap().id,
            manual
        );
        let cloud_id = prices.iter().find(|p| p.model_name == "n").unwrap().id;
        let mut unchanged = make_job();
        db.prepare_sync(&mut unchanged).await.unwrap();
        assert_eq!(
            db.apply_sync(&unchanged, &HashSet::new(), "worker")
                .await
                .unwrap()
                .unchanged,
            1
        );
        assert_eq!(
            db.list_latest_model_prices()
                .await
                .unwrap()
                .iter()
                .find(|p| p.model_name == "n")
                .unwrap()
                .id,
            cloud_id
        );
        let mut concurrent_edit = make_job();
        db.prepare_sync(&mut concurrent_edit).await.unwrap();
        db.update_model_price(
            manual,
            &models[0].price_data.as_ref().unwrap().to_string(),
            3,
        )
        .await
        .unwrap();
        assert!(
            db.apply_sync(&concurrent_edit, &HashSet::from(["m".into()]), "worker")
                .await
                .is_err()
        );
        assert_eq!(db.list_price_versions(&[manual]).await.unwrap().len(), 1);
        // Explicitly selected manual conflicts become cloud versions; older previews are fenced.
        let mut selected = make_job();
        db.prepare_sync(&mut selected).await.unwrap();
        db.apply_sync(&selected, &HashSet::from(["m".into()]), "worker")
            .await
            .unwrap();
        assert!(
            db.apply_sync(&selected, &HashSet::new(), "worker")
                .await
                .is_err()
        );
        let ids = db
            .list_latest_model_prices()
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>();
        let mut metadata_only = make_job();
        metadata_only.models[0].display_name = "Updated display".into();
        db.prepare_sync(&mut metadata_only).await.unwrap();
        assert_eq!(
            db.apply_sync(&metadata_only, &HashSet::new(), "worker")
                .await
                .unwrap()
                .unchanged,
            2
        );
        assert_eq!(
            ids,
            db.list_latest_model_prices()
                .await
                .unwrap()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>()
        );
        let mut missing_source = make_job();
        missing_source.models.retain(|m| m.model_name != "n");
        db.prepare_sync(&mut missing_source).await.unwrap();
        db.apply_sync(&missing_source, &HashSet::new(), "worker")
            .await
            .unwrap();
        assert_eq!(db.cloud_display().await.unwrap()["n"]["present"], false);
        assert_eq!(db.list_latest_model_prices().await.unwrap().len(), 2);
        // Negative results are shared across workers and invalidated by new model IDs.
        let provider = db
            .insert_upstream_provider(
                "negative-cache-test",
                "openai_compatible",
                true,
                100,
                1,
                true,
                false,
                &[],
                &crate::request_overrides::RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30000,
                2,
                util::now_ms(),
            )
            .await
            .unwrap();
        db.upsert_provider_models(provider, &["unknown-one".into()], util::now_ms())
            .await
            .unwrap();
        assert!(db.sync_has_missing("v1").await.unwrap());
        let mut negative = make_job();
        db.prepare_sync(&mut negative).await.unwrap();
        db.apply_sync(&negative, &HashSet::new(), "worker")
            .await
            .unwrap();
        assert!(!db.sync_has_missing("v1").await.unwrap());
        assert!(db.sync_has_missing("new-version").await.unwrap());
        db.upsert_provider_models(
            provider,
            &["unknown-one".into(), "unknown-two".into()],
            util::now_ms(),
        )
        .await
        .unwrap();
        assert!(db.sync_has_missing("v1").await.unwrap());
        db.sync_release("worker").await.unwrap();
        assert!(
            db.sync_lease("recovered", "test-job", util::now_ms())
                .await
                .unwrap()
        );
    }
    #[tokio::test]
    async fn download_rejects_http_failures_oversized_bodies_and_timeouts() {
        use std::io::{Read, Write};
        let client =
            crate::upstream::new_upstream_client(Duration::from_secs(1), Duration::from_secs(1), 1)
                .unwrap();
        for (response, delay, expected) in [
            (
                "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n",
                0,
                "503",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n",
                0,
                "size limit",
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\n12345678901234567890123456789012xx\r\n0\r\n\r\n",
                0,
                "length limit",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
                200,
                "timed out",
            ),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/catalog", listener.local_addr().unwrap());
            let worker = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = [0; 1024];
                let _ = socket.read(&mut request);
                std::thread::sleep(Duration::from_millis(delay));
                let _ = socket.write_all(response.as_bytes());
            });
            let error = download_limited(&client, &url, Duration::from_millis(100), 16, None)
                .await
                .unwrap_err();
            assert!(error.contains(expected), "{error}");
            worker.join().unwrap();
        }
    }
    #[tokio::test]
    async fn expired_worker_is_fenced_and_lease_can_be_recovered() {
        let db = crate::db::Database::connect("sqlite::memory:", 1)
            .await
            .unwrap();
        db.migrate().await.unwrap();
        assert!(db.sync_lease("old", "test-job", 1).await.unwrap());
        assert!(db.sync_lease("new", "test-job", 300_002).await.unwrap());
        db.sync_release("old").await.unwrap();
        assert!(!db.sync_lease("third", "test-job", 300_003).await.unwrap());
    }

    #[test]
    fn litellm_matcher_resolves_prefixed_colon_tagged_versioned_and_official_maker_models() {
        let (_, models, _) = parse(
            br#"{
            "gpt-4o": {
                "litellm_provider": "openai",
                "input_cost_per_token": 2.5e-6,
                "output_cost_per_token": 10e-6,
                "cache_read_input_token_cost": 1.25e-6
            },
            "gmi/openai/gpt-4o": {
                "litellm_provider": "gmi",
                "input_cost_per_token": 3.0e-6,
                "output_cost_per_token": 12e-6
            },
            "claude-sonnet-4-5": {
                "litellm_provider": "anthropic",
                "input_cost_per_token": 3e-6,
                "output_cost_per_token": 15e-6,
                "cache_read_input_token_cost": 0.3e-6,
                "cache_creation_input_token_cost": 3.75e-6
            },
            "replicate/anthropic/claude-sonnet-4.5": {
                "litellm_provider": "replicate",
                "input_cost_per_token": 3.75e-6,
                "output_cost_per_token": 18.75e-6
            },
            "deepseek-v4-pro": {
                "litellm_provider": "deepseek",
                "input_cost_per_token": 1.32e-6,
                "output_cost_per_token": 3.96e-6,
                "cache_read_input_token_cost": 0.044e-6
            },
            "dashscope/deepseek-v4-pro-0813": {
                "litellm_provider": "dashscope",
                "input_cost_per_token": 1.32e-6,
                "output_cost_per_token": 3.96e-6,
                "cache_read_input_token_cost": 0.132e-6
            },
            "sail/deepseek-ai/DeepSeek-V4.1-Flash": {
                "litellm_provider": "sail",
                "input_cost_per_token": 0.09e-6,
                "output_cost_per_token": 0.3e-6
            },
            "dashscope/deepseek-v4.1-flash": {
                "litellm_provider": "dashscope",
                "input_cost_per_token": 0.3e-6,
                "output_cost_per_token": 1.2e-6,
                "cache_read_input_token_cost": 0.006e-6
            },
            "azure_ai/deepseek-v4.1-flash": {
                "litellm_provider": "azure_ai",
                "input_cost_per_token": 0.3e-6,
                "output_cost_per_token": 1.2e-6,
                "cache_read_input_token_cost": 0.006e-6
            },
            "dashscope/deepseek-v4.1-flash-1017": {
                "litellm_provider": "dashscope",
                "input_cost_per_token": 0.3e-6,
                "output_cost_per_token": 1.2e-6,
                "cache_read_input_token_cost": 0.006e-6
            },
            "together_ai/deepseek-ai/DeepSeek-V4.1-Flash-1214": {
                "litellm_provider": "together_ai",
                "input_cost_per_token": 0.3e-6,
                "output_cost_per_token": 1.2e-6,
                "cache_read_input_token_cost": 0.006e-6
            },
            "cloudflare/clef": {
                "litellm_provider": "cloudflare",
                "input_cost_per_token": 0.24e-6,
                "output_cost_per_token": 0.0
            },
            "openrouter/cloudflare/clef": {
                "litellm_provider": "openrouter",
                "input_cost_per_token": 0.192e-6,
                "output_cost_per_token": 0.0
            },
            "databricks/system.ai.amazon-ergo-1-0": {
                "litellm_provider": "databricks",
                "input_cost_per_token": 0.0,
                "output_cost_per_token": 0.0
            },
            "global.amazon.ergo-1.0": {
                "litellm_provider": "bedrock_converse",
                "input_cost_per_token": 1.0e-6,
                "output_cost_per_token": 3.0e-6,
                "cache_read_input_token_cost": 0.03e-6
            },
            "google.gemma-3-27b-it": {
                "litellm_provider": "bedrock_converse",
                "input_cost_per_token": 0.23e-6,
                "output_cost_per_token": 0.38e-6
            }
        }"#,
        )
        .unwrap();

        let matcher = CatalogMatcher::new(&models);
        let rate = |name: &str| {
            matcher.resolve(name).map(|m| {
                let card = PriceCard::from_json(m.price_data.as_ref().unwrap()).unwrap();
                (
                    m.quote_provider.clone(),
                    card.base.input.unwrap().normalize().to_string(),
                    card.base.output.unwrap().normalize().to_string(),
                )
            })
        };

        assert_eq!(
            rate("deepseek-v4.1-flash"),
            Some(("azure_ai".into(), "0.3".into(), "1.2".into()))
        );
        assert_eq!(
            rate("deepseek-v4.1-flash:1017"),
            Some(("dashscope".into(), "0.3".into(), "1.2".into()))
        );
        assert_eq!(
            rate("deepseek-v4.1-flash:1214"),
            Some(("together_ai".into(), "0.3".into(), "1.2".into()))
        );
        assert_eq!(
            rate("deepseek-v4-pro:0813"),
            Some(("dashscope".into(), "1.32".into(), "3.96".into()))
        );
        assert_eq!(
            rate("deepseek-v4-pro:0520"),
            Some(("deepseek".into(), "1.32".into(), "3.96".into()))
        );
        assert_eq!(
            rate("deepseek-v4-pro[1m]"),
            Some(("deepseek".into(), "1.32".into(), "3.96".into()))
        );
        assert_eq!(
            rate("clef:27b"),
            Some(("cloudflare".into(), "0.24".into(), "0".into()))
        );
        assert_eq!(rate("clef-2:35b-a3b"), None);
        assert_eq!(
            rate("ergo"),
            Some(("bedrock_converse".into(), "1".into(), "3".into()))
        );
        assert_eq!(
            rate("gemma3:27b"),
            Some(("bedrock_converse".into(), "0.23".into(), "0.38".into()))
        );
        assert_eq!(
            rate("claude-sonnet-4.5"),
            Some(("anthropic".into(), "3".into(), "15".into()))
        );
        assert_eq!(
            rate("openai/gpt-4o"),
            Some(("openai".into(), "2.5".into(), "10".into()))
        );
        assert_eq!(rate("deepseek-v4.1-flash:free"), None);
        assert_eq!(rate("gpt-4o-4096"), None);

        let synth = matcher.synthesize_for("deepseek-v4-pro:0813").unwrap();
        assert_eq!(synth.model_name, "deepseek-v4-pro:0813");
        assert_eq!(synth.display_name, "deepseek-v4-pro:0813");
        assert_eq!(
            synth.metadata["matched_from"],
            "dashscope/deepseek-v4-pro-0813"
        );
    }

    #[tokio::test]
    async fn sync_and_model_additions_auto_match_litellm_catalog_preserving_manual_and_deleted() {
        let db = crate::db::Database::connect("sqlite::memory:", 1)
            .await
            .unwrap();
        db.migrate().await.unwrap();

        let provider = db
            .insert_upstream_provider(
                "relay-test",
                "openai_compatible",
                true,
                100,
                1,
                true,
                false,
                &[],
                &crate::request_overrides::RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                util::now_ms(),
            )
            .await
            .unwrap();

        db.upsert_provider_models(
            provider,
            &[
                "deepseek-v4-pro:0813".into(),
                "deepseek-v4.1-flash".into(),
                "clef:27b".into(),
                "clef-2:35b-a3b".into(),
                "ergo".into(),
            ],
            util::now_ms(),
        )
        .await
        .unwrap();

        let (_, models, failed) = parse(
            br#"{
            "dashscope/deepseek-v4-pro-0813": {
                "litellm_provider": "dashscope",
                "input_cost_per_token": 1.32e-6,
                "output_cost_per_token": 3.96e-6
            },
            "dashscope/deepseek-v4.1-flash": {
                "litellm_provider": "dashscope",
                "input_cost_per_token": 0.3e-6,
                "output_cost_per_token": 1.2e-6
            },
            "together_ai/deepseek-ai/DeepSeek-V4.1-Flash-1214": {
                "litellm_provider": "together_ai",
                "input_cost_per_token": 0.3e-6,
                "output_cost_per_token": 1.2e-6
            },
            "cloudflare/clef": {
                "litellm_provider": "cloudflare",
                "input_cost_per_token": 0.24e-6,
                "output_cost_per_token": 0.0
            },
            "global.amazon.ergo-1.0": {
                "litellm_provider": "bedrock_converse",
                "input_cost_per_token": 1.0e-6,
                "output_cost_per_token": 3.0e-6
            }
        }"#,
        )
        .unwrap();

        let mut job = Job {
            id: ulid::Ulid::new().to_string(),
            status: "preview".into(),
            kind: "preview".into(),
            source_url: DEFAULT_SOURCE.into(),
            source_version: "litellm-v1".into(),
            created_at_ms: util::now_ms(),
            finished_at_ms: None,
            error: None,
            counts: Counts {
                failed,
                ..Counts::default()
            },
            conflicts: vec![],
            models,
            expected: BTreeMap::new(),
            catalog_generation: 0,
        };

        db.prepare_sync(&mut job).await.unwrap();
        assert!(
            db.sync_lease("worker", &job.id, util::now_ms())
                .await
                .unwrap()
        );
        db.apply_sync(&job, &HashSet::new(), "worker")
            .await
            .unwrap();
        db.sync_release("worker").await.unwrap();

        let active_names: HashSet<String> = db
            .list_latest_model_prices()
            .await
            .unwrap()
            .into_iter()
            .filter(|p| p.provider_id.is_none())
            .map(|p| p.model_name)
            .collect();
        for expected in [
            "deepseek-v4-pro:0813",
            "deepseek-v4.1-flash",
            "clef:27b",
            "ergo",
        ] {
            assert!(
                active_names.contains(expected),
                "expected {expected} to be priced after sync"
            );
        }
        assert!(!active_names.contains("clef-2:35b-a3b"));
        assert!(!db.sync_has_missing("litellm-v1").await.unwrap());

        // Adding a new model after sync immediately matches from cached cloud_model_catalog.
        let manual_card = r#"{"schema_version":2,"unit":"usd_per_million_tokens","base":{"input":"9.9","output":"19.9","cache_read":"0","cache_write":"0"},"tiers":[]}"#;
        let manual_id = db
            .insert_model_price(
                None,
                "manual-deepseek-v4.1-flash",
                manual_card,
                util::now_ms(),
            )
            .await
            .unwrap();
        let flash_id = db
            .list_latest_model_prices()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.model_name == "deepseek-v4.1-flash")
            .unwrap()
            .id;
        db.deactivate_model_price(flash_id, util::now_ms())
            .await
            .unwrap();

        db.add_provider_models(
            provider,
            &[
                "deepseek-v4.1-flash:1214".into(),
                "manual-deepseek-v4.1-flash".into(),
            ],
            util::now_ms(),
        )
        .await
        .unwrap();

        let auto_matched = db
            .auto_match_missing_models_from_catalog(util::now_ms())
            .await
            .unwrap();
        assert_eq!(auto_matched, 1);

        let after_add = db.list_latest_model_prices().await.unwrap();
        assert!(
            after_add
                .iter()
                .any(|p| p.model_name == "deepseek-v4.1-flash:1214" && p.provider_id.is_none())
        );
        // Manual price is untouched and deactivated price is not resurrected behind operator's back.
        assert_eq!(
            after_add
                .iter()
                .find(|p| p.model_name == "manual-deepseek-v4.1-flash")
                .unwrap()
                .id,
            manual_id
        );
        assert!(
            !after_add
                .iter()
                .any(|p| p.model_name == "deepseek-v4.1-flash")
        );
    }
}
