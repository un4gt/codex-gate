//! Shared Responses event framing and metering. No model-specific protocol branches.
use crate::types::Usage;
use hyper::StatusCode;
use serde_json::Value;

pub(crate) const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const DISCONNECT_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// Extract `(reasoning_effort, service_tier)` from a JSON request payload without
/// materializing huge `input` / `messages` / `contents` / `tools` arrays into a `Value` DOM.
pub(crate) fn extract_request_telemetry_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    struct TelemetryRootVisitor;

    impl<'de> serde::de::Visitor<'de> for TelemetryRootVisitor {
        type Value = serde_json::Map<String, Value>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("JSON request object")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut selected = serde_json::Map::new();
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                match key.as_ref() {
                    "reasoning" | "reasoning_effort" | "output_config" | "thinking"
                    | "generationConfig" | "generation_config" | "response" | "service_tier"
                    | "message" | "usage" => {
                        let val = map.next_value::<Value>()?;
                        selected.insert(key.into_owned(), val);
                    }
                    _ => {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(selected)
        }
    }

    let mut de = serde_json::Deserializer::from_slice(body);
    let Ok(selected) = serde::Deserializer::deserialize_map(&mut de, TelemetryRootVisitor) else {
        return (None, None);
    };
    let root = Value::Object(selected);
    (reasoning_effort(&root), service_tier(&root))
}

/// Explicit request setting only; an omitted effort does not imply a model default.
pub(crate) fn reasoning_effort(value: &Value) -> Option<String> {
    value
        .pointer("/reasoning/effort")
        .or_else(|| value.get("reasoning_effort"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 64)
        .map(str::to_owned)
        .or_else(|| value.as_object().and_then(anthropic_reasoning_effort))
        .or_else(|| value.as_object().and_then(crate::gemini::reasoning_effort))
}

/// Anthropic Messages has no `reasoning_effort`; Claude Code sends
/// `output_config.effort` or a thinking budget instead. Map those to the same
/// effective level used when the request is converted to Chat Completions.
pub(crate) fn anthropic_reasoning_effort(
    object: &serde_json::Map<String, Value>,
) -> Option<String> {
    if let Some(effort) = object
        .get("output_config")
        .and_then(|config| config.get("effort"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 64)
    {
        return Some(effort.to_ascii_lowercase());
    }
    let thinking = object.get("thinking")?;
    match thinking.get("type").and_then(Value::as_str)? {
        "enabled" => {
            let budget = thinking
                .get("budget_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(4096);
            Some(
                if budget <= 2048 {
                    "low"
                } else if budget <= 8192 {
                    "medium"
                } else {
                    "high"
                }
                .to_string(),
            )
        }
        "adaptive" | "auto" => Some("high".to_string()),
        "disabled" => None,
        _ => None,
    }
}

fn nonempty_string(value: &Value, field: &str) -> bool {
    value
        .get(field)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

fn output_part(value: &Value) -> bool {
    nonempty_string(value, "text") || nonempty_string(value, "refusal")
}

fn output_item(value: &Value) -> bool {
    match value.get("type").and_then(Value::as_str) {
        Some("message" | "reasoning") => ["content", "summary"].iter().any(|field| {
            value
                .get(field)
                .and_then(Value::as_array)
                .is_some_and(|parts| parts.iter().any(output_part))
        }),
        Some("function_call" | "mcp_call") => nonempty_string(value, "arguments"),
        Some("custom_tool_call") => nonempty_string(value, "input"),
        Some("code_interpreter_call") => nonempty_string(value, "code"),
        Some("image_generation_call") => nonempty_string(value, "result"),
        _ => false,
    }
}

/// First observable output, including APIs that send completed items without deltas.
/// Keep the source so completed-output timing is not presented as an exact token arrival.
/// Lifecycle/usage-only/error events and opaque encrypted reasoning are not output.
pub(crate) fn output_event_kind(value: &Value) -> Option<&'static str> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return crate::gemini::has_output(value).then_some("delta");
    };
    if kind == "content_block_delta" {
        let delta = value.get("delta")?;
        let has_output = match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => nonempty_string(delta, "text"),
            Some("thinking_delta") => nonempty_string(delta, "thinking"),
            Some("input_json_delta") => nonempty_string(delta, "partial_json"),
            _ => false,
        };
        return has_output.then_some("delta");
    }
    if kind.starts_with("response.") && kind.ends_with(".delta") && nonempty_string(value, "delta")
    {
        return Some("delta");
    }
    let (has_output, source) = match kind {
        "response.audio.delta" => (nonempty_string(value, "data"), "delta"),
        "response.image_generation_call.partial_image" => {
            (nonempty_string(value, "partial_image_b64"), "delta")
        }
        "response.shell_call_command.added" | "response.shell_call_command.done" => {
            (nonempty_string(value, "command"), "output_done")
        }
        "response.output_text.done"
        | "response.reasoning_text.done"
        | "response.reasoning_summary_text.done" => (nonempty_string(value, "text"), "output_done"),
        "response.refusal.done" => (nonempty_string(value, "refusal"), "output_done"),
        "response.function_call_arguments.done" | "response.mcp_call_arguments.done" => {
            (nonempty_string(value, "arguments"), "output_done")
        }
        "response.custom_tool_call_input.done" => (nonempty_string(value, "input"), "output_done"),
        "response.code_interpreter_call_code.done" => {
            (nonempty_string(value, "code"), "output_done")
        }
        "response.content_part.done" | "response.reasoning_summary_part.done" => {
            (value.get("part").is_some_and(output_part), "output_done")
        }
        "response.output_item.done" => (value.get("item").is_some_and(output_item), "output_done"),
        "response.completed" | "response.done" | "response.incomplete" => (
            value
                .pointer("/response/output")
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(output_item)),
            "response_done",
        ),
        _ => (false, "delta"),
    };
    has_output.then_some(source)
}

const SSE_RETAINED_BUFFER_CAP: usize = 8 * 1024;
const SSE_SHRINK_THRESHOLD: usize = 32 * 1024;

fn clear_and_cap_vec(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > SSE_SHRINK_THRESHOLD {
        buf.shrink_to(SSE_RETAINED_BUFFER_CAP);
    }
}

#[derive(Default)]
pub(crate) struct SseDecoder {
    line: Vec<u8>,
    data: Vec<u8>,
    event: Option<String>,
    frame_bytes: usize,
    discarding: bool,
    pub error: Option<String>,
}

impl SseDecoder {
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<Value> {
        self.decode_bytes_with(bytes, false, parse_full_sse_json)
    }

    pub fn push_bytes_for_observation(
        &mut self,
        bytes: &[u8],
        stop_on_error: bool,
        need_output_check: bool,
    ) -> Vec<Value> {
        self.decode_bytes_with(bytes, stop_on_error, |data, kind| {
            parse_observation_sse_json(data, kind, need_output_check)
        })
    }

    pub fn push_bytes_until_error_stripping_echoes(&mut self, bytes: &[u8]) -> Vec<Value> {
        self.decode_bytes_with(bytes, true, parse_echo_stripped_sse_json)
    }

    fn decode_bytes_with(
        &mut self,
        bytes: &[u8],
        stop_on_error: bool,
        mut parser: impl FnMut(&[u8], Option<String>) -> Result<Option<Value>, &'static str>,
    ) -> Vec<Value> {
        let mut events = Vec::new();
        if stop_on_error && self.error.is_some() {
            return events;
        }
        for &byte in bytes {
            if byte == b'\n' {
                if let Some(event) = self.complete_line_with(&mut parser) {
                    events.push(event);
                }
            } else {
                self.frame_bytes = self.frame_bytes.saturating_add(1);
                if self.frame_bytes > MAX_EVENT_BYTES && !self.discarding {
                    self.error = Some("SSE frame exceeds 4 MiB parsing limit".into());
                    log::warn!("SSE frame exceeds 4 MiB parsing limit; skipping frame");
                    self.discarding = true;
                    clear_and_cap_vec(&mut self.line);
                    clear_and_cap_vec(&mut self.data);
                    self.event = None;
                }
                // Keep just enough state to recognize the next empty line after an oversized frame.
                if !self.discarding || self.line.len() < 2 {
                    self.line.push(byte);
                }
            }
            if stop_on_error && self.error.is_some() {
                break;
            }
        }
        events
    }

    fn complete_line_with(
        &mut self,
        parser: &mut impl FnMut(&[u8], Option<String>) -> Result<Option<Value>, &'static str>,
    ) -> Option<Value> {
        if self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        if self.line.is_empty() {
            let event = if self.discarding {
                None
            } else {
                self.take_event_with(parser)
            };
            self.discarding = false;
            self.frame_bytes = 0;
            clear_and_cap_vec(&mut self.line);
            return event;
        }
        if self.discarding {
            clear_and_cap_vec(&mut self.line);
            return None;
        }
        if let Some(value) = self.line.strip_prefix(b"event:") {
            self.event = Some(String::from_utf8_lossy(value).trim().to_owned());
        } else if let Some(value) = self.line.strip_prefix(b"data:") {
            if !self.data.is_empty() {
                self.data.push(b'\n');
            }
            self.data
                .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
        }
        clear_and_cap_vec(&mut self.line);
        None
    }

    fn take_event_with(
        &mut self,
        parser: &mut impl FnMut(&[u8], Option<String>) -> Result<Option<Value>, &'static str>,
    ) -> Option<Value> {
        let kind = self.event.take();
        if self.data.is_empty() || self.data == b"[DONE]" {
            clear_and_cap_vec(&mut self.data);
            return None;
        }
        let parsed = parser(&self.data, kind);
        clear_and_cap_vec(&mut self.data);
        match parsed {
            Ok(value) => value,
            Err(reason) => {
                self.error = Some(reason.into());
                None
            }
        }
    }

    pub fn finish(&mut self) -> Vec<Value> {
        self.finish_with(parse_full_sse_json)
    }

    pub fn finish_for_observation(&mut self, need_output_check: bool) -> Vec<Value> {
        self.finish_with(|data, kind| parse_observation_sse_json(data, kind, need_output_check))
    }

    pub fn finish_stripping_echoes(&mut self) -> Vec<Value> {
        self.finish_with(parse_echo_stripped_sse_json)
    }

    fn finish_with(
        &mut self,
        mut parser: impl FnMut(&[u8], Option<String>) -> Result<Option<Value>, &'static str>,
    ) -> Vec<Value> {
        let mut events = Vec::new();
        if !self.line.is_empty()
            && let Some(event) = self.complete_line_with(&mut parser)
        {
            events.push(event);
        }
        if !self.discarding
            && let Some(event) = self.take_event_with(&mut parser)
        {
            events.push(event);
        }
        self.frame_bytes = 0;
        events
    }
}

fn attach_sse_event_kind(mut value: Value, kind: Option<String>) -> Value {
    if value.get("type").and_then(Value::as_str).is_none()
        && let (Some(kind), Some(root)) = (kind, value.as_object_mut())
    {
        root.insert("type".into(), Value::String(kind));
    }
    value
}

fn parse_full_sse_json(data: &[u8], kind: Option<String>) -> Result<Option<Value>, &'static str> {
    let value: Value = serde_json::from_slice(data).map_err(|_| "SSE data is not valid JSON")?;
    Ok(Some(attach_sse_event_kind(value, kind)))
}

/// Selective SSE JSON parser for passthrough metering (`SseParser`).
/// Skips huge echoed `instructions`, `tools`, `encrypted_content`, and already-observed
/// payload bodies via `IgnoredAny` while validating the entire JSON frame strictly.
fn parse_observation_sse_json(
    data: &[u8],
    kind: Option<String>,
    need_output_check: bool,
) -> Result<Option<Value>, &'static str> {
    let trimmed = data.trim_ascii_start();
    if !trimmed.starts_with(b"{") {
        return parse_full_sse_json(data, kind);
    }

    struct NonEmptyStringFlag;
    impl<'de> serde::de::DeserializeSeed<'de> for NonEmptyStringFlag {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("any JSON value")
                }
                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(Value::String(if v.is_empty() {
                        String::new()
                    } else {
                        "1".into()
                    }))
                }
                fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                    Ok(Value::String(if v.is_empty() {
                        String::new()
                    } else {
                        "1".into()
                    }))
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Value::Null)
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    while map
                        .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                        .is_some()
                    {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationPartSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationPartSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON value")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        match key.as_ref() {
                            "text" | "refusal" => {
                                out.insert(
                                    key.into_owned(),
                                    map.next_value_seed(NonEmptyStringFlag)?,
                                );
                            }
                            _ => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationPartsArraySeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationPartsArraySeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON array or value")
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut items = Vec::new();
                    while let Some(part) = seq.next_element_seed(ObservationPartSeed)? {
                        items.push(part);
                    }
                    Ok(Value::Array(items))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    while map
                        .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                        .is_some()
                    {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationItemSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationItemSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON item")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        match key.as_ref() {
                            "type" => {
                                out.insert(key.into_owned(), map.next_value::<Value>()?);
                            }
                            "arguments" | "input" | "code" | "result" => {
                                out.insert(
                                    key.into_owned(),
                                    map.next_value_seed(NonEmptyStringFlag)?,
                                );
                            }
                            "content" | "summary" => {
                                out.insert(
                                    key.into_owned(),
                                    map.next_value_seed(ObservationPartsArraySeed)?,
                                );
                            }
                            _ => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationItemsArraySeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationItemsArraySeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON output array")
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut items = Vec::new();
                    while let Some(item) = seq.next_element_seed(ObservationItemSeed)? {
                        items.push(item);
                    }
                    Ok(Value::Array(items))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    while map
                        .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                        .is_some()
                    {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationDeltaSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationDeltaSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON delta")
                }
                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(Value::String(if v.is_empty() {
                        String::new()
                    } else {
                        "1".into()
                    }))
                }
                fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                    Ok(Value::String(if v.is_empty() {
                        String::new()
                    } else {
                        "1".into()
                    }))
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        match key.as_ref() {
                            "type" => {
                                out.insert(key.into_owned(), map.next_value::<Value>()?);
                            }
                            "text" | "thinking" | "partial_json" => {
                                out.insert(
                                    key.into_owned(),
                                    map.next_value_seed(NonEmptyStringFlag)?,
                                );
                            }
                            _ => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationMessageSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationMessageSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON message")
                }
                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(Value::String(v.to_owned()))
                }
                fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                    Ok(Value::String(v))
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        match key.as_ref() {
                            "usage" | "service_tier" => {
                                out.insert(key.into_owned(), map.next_value::<Value>()?);
                            }
                            _ => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                    Ok(Value::Bool(v))
                }
                fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(Value::Number(v.into()))
                }
                fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(Value::Number(v.into()))
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct ObservationResponseSeed {
        need_output_check: bool,
    }
    impl<'de> serde::de::DeserializeSeed<'de> for ObservationResponseSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor {
                need_output_check: bool,
            }
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON response")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        match key.as_ref() {
                            "status" | "status_code" | "code" | "service_tier" | "usage"
                            | "error" | "incomplete_details" => {
                                out.insert(key.into_owned(), map.next_value::<Value>()?);
                            }
                            "output" if self.need_output_check => {
                                out.insert(
                                    key.into_owned(),
                                    map.next_value_seed(ObservationItemsArraySeed)?,
                                );
                            }
                            _ => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Value::Null)
                }
            }
            deserializer.deserialize_any(Visitor {
                need_output_check: self.need_output_check,
            })
        }
    }

    struct ObservationRootVisitor {
        need_output_check: bool,
    }
    impl<'de> serde::de::Visitor<'de> for ObservationRootVisitor {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SSE JSON object")
        }
        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut out = serde_json::Map::new();
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                match key.as_ref() {
                    "type"
                    | "status"
                    | "status_code"
                    | "service_tier"
                    | "usage"
                    | "usageMetadata"
                    | "promptTokenCount"
                    | "toolUsePromptTokenCount"
                    | "cachedContentTokenCount"
                    | "candidatesTokenCount"
                    | "thoughtsTokenCount"
                    | "error"
                    | "incomplete_details" => {
                        out.insert(key.into_owned(), map.next_value::<Value>()?);
                    }
                    "code" => {
                        let val = map.next_value::<Value>()?;
                        let compact = match val {
                            Value::String(s) if s.len() > 16 => {
                                if self.need_output_check {
                                    Value::String("1".into())
                                } else {
                                    Value::Null
                                }
                            }
                            other => other,
                        };
                        out.insert(key.into_owned(), compact);
                    }
                    "message" => {
                        out.insert(
                            key.into_owned(),
                            map.next_value_seed(ObservationMessageSeed)?,
                        );
                    }
                    "response" => {
                        out.insert(
                            key.into_owned(),
                            map.next_value_seed(ObservationResponseSeed {
                                need_output_check: self.need_output_check,
                            })?,
                        );
                    }
                    "delta" if self.need_output_check => {
                        out.insert(key.into_owned(), map.next_value_seed(ObservationDeltaSeed)?);
                    }
                    "data" | "partial_image_b64" | "command" | "text" | "refusal" | "arguments"
                    | "input"
                        if self.need_output_check =>
                    {
                        out.insert(key.into_owned(), map.next_value_seed(NonEmptyStringFlag)?);
                    }
                    "part" if self.need_output_check => {
                        out.insert(key.into_owned(), map.next_value_seed(ObservationPartSeed)?);
                    }
                    "item" if self.need_output_check => {
                        out.insert(key.into_owned(), map.next_value_seed(ObservationItemSeed)?);
                    }
                    "choices" | "candidates" if self.need_output_check => {
                        out.insert(key.into_owned(), map.next_value::<Value>()?);
                    }
                    _ => {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(Value::Object(out))
        }
    }

    let mut de = serde_json::Deserializer::from_slice(data);
    let value =
        serde::Deserializer::deserialize_map(&mut de, ObservationRootVisitor { need_output_check })
            .map_err(|_| "SSE data is not valid JSON")?;
    de.end().map_err(|_| "SSE data is not valid JSON")?;
    Ok(Some(attach_sse_event_kind(value, kind)))
}

/// Selective SSE JSON parser for `ResponsesSseToMessages` (`messages_via_responses`),
/// skipping huge echoed `instructions`, `tools`, and `encrypted_content` payloads.
fn parse_echo_stripped_sse_json(
    data: &[u8],
    kind: Option<String>,
) -> Result<Option<Value>, &'static str> {
    let trimmed = data.trim_ascii_start();
    if !trimmed.starts_with(b"{") {
        return parse_full_sse_json(data, kind);
    }

    struct StripEncryptedItemSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for StripEncryptedItemSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON item")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        if key.as_ref() == "encrypted_content" {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        } else {
                            out.insert(key.into_owned(), map.next_value::<Value>()?);
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                    Ok(Value::Bool(v))
                }
                fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(Value::Number(v.into()))
                }
                fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(Value::Number(v.into()))
                }
                fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                    Ok(serde_json::Number::from_f64(v)
                        .map(Value::Number)
                        .unwrap_or(Value::Null))
                }
                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(Value::String(v.to_owned()))
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut items = Vec::new();
                    while let Some(item) = seq.next_element::<Value>()? {
                        items.push(item);
                    }
                    Ok(Value::Array(items))
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct StripResponseEchoesSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for StripResponseEchoesSeed {
        type Value = Value;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct OutputSeqSeed;
            impl<'de> serde::de::DeserializeSeed<'de> for OutputSeqSeed {
                type Value = Value;
                fn deserialize<D2>(self, deserializer: D2) -> Result<Self::Value, D2::Error>
                where
                    D2: serde::Deserializer<'de>,
                {
                    struct SeqVisitor;
                    impl<'de> serde::de::Visitor<'de> for SeqVisitor {
                        type Value = Value;
                        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                            f.write_str("output array")
                        }
                        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                        where
                            A: serde::de::SeqAccess<'de>,
                        {
                            let mut items = Vec::new();
                            while let Some(item) = seq.next_element_seed(StripEncryptedItemSeed)? {
                                items.push(item);
                            }
                            Ok(Value::Array(items))
                        }
                        fn visit_unit<E>(self) -> Result<Self::Value, E> {
                            Ok(Value::Null)
                        }
                        fn visit_none<E>(self) -> Result<Self::Value, E> {
                            Ok(Value::Null)
                        }
                        fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                            Ok(Value::Bool(v))
                        }
                        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                            Ok(Value::Number(v.into()))
                        }
                        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                            Ok(Value::Number(v.into()))
                        }
                        fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                            Ok(serde_json::Number::from_f64(v)
                                .map(Value::Number)
                                .unwrap_or(Value::Null))
                        }
                        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                            Ok(Value::String(v.to_owned()))
                        }
                        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                        where
                            A: serde::de::MapAccess<'de>,
                        {
                            let mut out = serde_json::Map::new();
                            while let Some((k, v)) = map.next_entry::<String, Value>()? {
                                out.insert(k, v);
                            }
                            Ok(Value::Object(out))
                        }
                    }
                    deserializer.deserialize_any(SeqVisitor)
                }
            }

            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("response object")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        match key.as_ref() {
                            "instructions" | "tools" | "input" | "metadata" => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                            "output" => {
                                out.insert(key.into_owned(), map.next_value_seed(OutputSeqSeed)?);
                            }
                            _ => {
                                out.insert(key.into_owned(), map.next_value::<Value>()?);
                            }
                        }
                    }
                    Ok(Value::Object(out))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }
                fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                    Ok(Value::Bool(v))
                }
                fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(Value::Number(v.into()))
                }
                fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(Value::Number(v.into()))
                }
                fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                    Ok(serde_json::Number::from_f64(v)
                        .map(Value::Number)
                        .unwrap_or(Value::Null))
                }
                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(Value::String(v.to_owned()))
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut items = Vec::new();
                    while let Some(item) = seq.next_element::<Value>()? {
                        items.push(item);
                    }
                    Ok(Value::Array(items))
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }

    struct RootVisitor;
    impl<'de> serde::de::Visitor<'de> for RootVisitor {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SSE JSON object")
        }
        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut out = serde_json::Map::new();
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                match key.as_ref() {
                    "response" => {
                        out.insert(
                            key.into_owned(),
                            map.next_value_seed(StripResponseEchoesSeed)?,
                        );
                    }
                    "item" => {
                        out.insert(
                            key.into_owned(),
                            map.next_value_seed(StripEncryptedItemSeed)?,
                        );
                    }
                    _ => {
                        out.insert(key.into_owned(), map.next_value::<Value>()?);
                    }
                }
            }
            Ok(Value::Object(out))
        }
    }

    let mut de = serde_json::Deserializer::from_slice(data);
    let value = serde::Deserializer::deserialize_map(&mut de, RootVisitor)
        .map_err(|_| "SSE data is not valid JSON")?;
    de.end().map_err(|_| "SSE data is not valid JSON")?;
    Ok(Some(attach_sse_event_kind(value, kind)))
}

pub(crate) fn is_terminal_response_event(value: &Value) -> bool {
    matches!(
        value
            .get("response")
            .unwrap_or(value)
            .get("status")
            .and_then(Value::as_str),
        Some("completed" | "failed" | "incomplete" | "cancelled" | "canceled")
    ) || matches!(
        value.get("type").and_then(Value::as_str),
        Some(
            "response.completed"
                | "response.done"
                | "response.failed"
                | "response.incomplete"
                | "response.cancelled"
                | "response.canceled"
                | "error"
                | "message_stop"
        )
    )
}

pub(crate) fn service_tier(value: &Value) -> Option<String> {
    value
        .get("response")
        .and_then(|r| r.get("service_tier"))
        .or_else(|| value.get("service_tier"))
        .or_else(|| value.pointer("/message/service_tier"))
        .or_else(|| value.pointer("/message/usage/service_tier"))
        .or_else(|| value.pointer("/usage/service_tier"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub(crate) fn parse_usage(value: &Value) -> Option<Usage> {
    let number = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| value.pointer(name).and_then(Value::as_i64))
            .filter(|n| *n >= 0)
    };
    let input = number(&["/input_tokens", "/prompt_tokens"])?;
    let output = number(&["/output_tokens", "/completion_tokens"])?;
    let cached = number(&[
        "/input_tokens_details/cached_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/cached_tokens",
        "/cache_read_input_tokens",
    ])
    .unwrap_or(0);
    let created = number(&[
        "/input_tokens_details/cache_creation_tokens",
        "/input_tokens_details/cache_write_tokens",
        "/prompt_tokens_details/cache_creation_tokens",
        "/prompt_tokens_details/cache_write_tokens",
        "/cache_creation_tokens",
        "/cache_creation_input_tokens",
        "/cached_creation_tokens",
        "/cache_write_tokens",
    ])
    .unwrap_or(0);
    let reasoning = number(&[
        "/output_tokens_details/reasoning_tokens",
        "/completion_tokens_details/reasoning_tokens",
        "/reasoning_tokens",
    ])
    .unwrap_or(0);
    Some(Usage {
        input_tokens: input.saturating_sub(cached).saturating_sub(created).max(0),
        output_tokens: output,
        cache_read_input_tokens: cached,
        cache_creation_input_tokens: created,
        reasoning_output_tokens: reasoning,
    })
}

pub(crate) fn event_usage(value: &Value) -> Option<Usage> {
    value
        .get("response")
        .and_then(|r| r.get("usage"))
        .and_then(parse_usage)
        .or_else(|| value.get("usage").and_then(parse_usage))
        .or_else(|| crate::gemini::parse_usage(value))
}

fn messages_usage(value: &Value) -> Option<&Value> {
    value
        .get("message")
        .and_then(|message| message.get("usage"))
        .filter(|usage| usage.is_object())
        .or_else(|| value.get("usage").filter(|usage| usage.is_object()))
        .or_else(|| value.get("input_tokens").map(|_| value))
}

/// Anthropic reports uncached, cache-read, and cache-creation input tokens as
/// separate counters. Unlike the OpenAI aliases, input_tokens must not be
/// reduced by the cache counters.
pub(crate) fn parse_messages_usage(value: &Value) -> Option<Usage> {
    let usage = messages_usage(value)?;
    let input = usage.get("input_tokens").and_then(Value::as_i64)?;
    let output = usage.get("output_tokens").and_then(Value::as_i64)?;
    if input < 0 || output < 0 {
        return None;
    }
    Some(Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_input_tokens: usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .unwrap_or(0),
        cache_creation_input_tokens: messages_cache_creation_tokens(usage),
        reasoning_output_tokens: usage
            .pointer("/output_tokens_details/thinking_tokens")
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .unwrap_or(0),
    })
}

fn messages_cache_creation_tokens(usage: &Value) -> i64 {
    usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_i64)
        .filter(|value| *value >= 0)
        .unwrap_or_else(|| {
            ["ephemeral_1h_input_tokens", "ephemeral_5m_input_tokens"]
                .iter()
                .filter_map(|field| {
                    usage
                        .pointer(&format!("/cache_creation/{field}"))
                        .and_then(Value::as_i64)
                        .filter(|value| *value >= 0)
                })
                .sum()
        })
}

fn merge_messages_usage(current: &mut Usage, value: &Value) {
    let Some(usage) = messages_usage(value) else {
        return;
    };
    for (field, target) in [
        ("input_tokens", &mut current.input_tokens),
        ("output_tokens", &mut current.output_tokens),
        (
            "cache_read_input_tokens",
            &mut current.cache_read_input_tokens,
        ),
        (
            "output_tokens_details/thinking_tokens",
            &mut current.reasoning_output_tokens,
        ),
    ] {
        if let Some(next) = usage
            .pointer(&format!("/{field}"))
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
        {
            *target = next;
        }
    }
    if usage.get("cache_creation_input_tokens").is_some() || usage.get("cache_creation").is_some() {
        current.cache_creation_input_tokens = messages_cache_creation_tokens(usage);
    }
}

fn is_messages_stream_event(value: &Value) -> bool {
    matches!(
        value.get("type").and_then(Value::as_str),
        Some(
            "message_start"
                | "message_delta"
                | "message_stop"
                | "content_block_start"
                | "content_block_delta"
                | "content_block_stop"
                | "ping"
        )
    )
}

#[derive(Default)]
pub(crate) struct Observation {
    pub first_output_kind: Option<&'static str>,
    pub usage: Option<Usage>,
    pub service_tier: Option<String>,
    pub terminal: bool,
    terminal_usage: bool,
}
impl Observation {
    pub fn observe(&mut self, value: &Value) {
        let is_messages = is_messages_stream_event(value);
        self.observe_with_responses_usage(
            value,
            if is_messages {
                None
            } else {
                event_usage(value)
            },
        );
        if is_messages && messages_usage(value).is_some() {
            let mut usage = self.usage.unwrap_or_default();
            merge_messages_usage(&mut usage, value);
            self.usage = Some(usage);
        }
    }

    pub fn observe_with_responses_usage(&mut self, value: &Value, usage: Option<Usage>) {
        if self.first_output_kind.is_none() {
            self.first_output_kind = output_event_kind(value);
        }
        let terminal = is_terminal_response_event(value);
        if let Some(usage) = usage
            && (terminal || !self.terminal_usage)
        {
            self.usage = Some(usage);
            self.terminal_usage |= terminal;
        }
        if let Some(tier) = service_tier(value) {
            self.service_tier = Some(tier);
        }
        self.terminal |= terminal;
    }
}

pub(crate) fn terminal_status(value: &Value) -> (StatusCode, Option<String>, Option<String>) {
    // A missing numeric status on a Responses error must not turn this client error into a 502 failover.
    if crate::encrypted_content::is_invalid_encrypted_content(value) {
        let error = value
            .get("error")
            .or_else(|| value.pointer("/response/error"));
        let (code, message) = error_fields(
            error,
            "invalid_encrypted_content",
            "encrypted content could not be verified",
        );
        return (StatusCode::BAD_REQUEST, Some(code), Some(message));
    }
    if value.get("type").and_then(Value::as_str) == Some("message_stop") {
        return (StatusCode::OK, None, None);
    }
    if value.get("type").and_then(Value::as_str) == Some("error")
        && let Some(status) = stream_error_status(value, value.get("error"))
    {
        let (code, message) = error_fields(value.get("error"), "api_error", "upstream error");
        return (status, Some(code), Some(message));
    }
    let status = value
        .get("response")
        .unwrap_or(value)
        .get("status")
        .and_then(Value::as_str);
    let kind = match status {
        Some("completed") => Some("response.completed"),
        Some("failed") => Some("response.failed"),
        Some("incomplete") => Some("response.incomplete"),
        Some("cancelled" | "canceled") => Some("response.cancelled"),
        _ => value.get("type").and_then(Value::as_str),
    };
    match kind {
        Some("response.completed" | "response.done") => return (StatusCode::OK, None, None),
        Some("response.failed") => {
            return response_failure_status(value, "response_failed", "response failed");
        }
        Some("response.incomplete") => {
            return response_incomplete_status(value);
        }
        Some("response.cancelled" | "response.canceled") => {
            return response_cancelled_status(value);
        }
        _ => {}
    }

    let error = value.get("error");
    let (code, message) = error_fields(
        error.or(Some(value)),
        "upstream_error",
        "upstream websocket returned an error",
    );
    let status = status_from_value(Some(value))
        .or_else(|| status_from_value(error))
        .or_else(|| stream_error_status(value, error))
        .unwrap_or(StatusCode::BAD_GATEWAY);
    (status, Some(code), Some(message))
}

fn response_failure_status(
    value: &Value,
    fallback_code: &'static str,
    fallback_message: &'static str,
) -> (StatusCode, Option<String>, Option<String>) {
    let response = value.get("response");
    let error = response
        .and_then(|response| response.get("error"))
        .or_else(|| value.get("error"));
    let (code, message) = error_fields(error, fallback_code, fallback_message);
    let status = status_from_value(response)
        .or_else(|| status_from_value(error))
        .or_else(|| status_from_value(Some(value)))
        .or_else(|| stream_error_status(value, error))
        .unwrap_or(StatusCode::BAD_GATEWAY);
    (status, Some(code), Some(message))
}

fn response_incomplete_status(value: &Value) -> (StatusCode, Option<String>, Option<String>) {
    let response = value.get("response");
    if response
        .and_then(|response| response.get("error"))
        .or_else(|| value.get("error"))
        .is_some_and(|error| !error.is_null())
    {
        return response_failure_status(value, "response_incomplete", "response incomplete");
    }

    let details = response.and_then(|response| response.get("incomplete_details"));
    let reason = details
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        .or_else(|| {
            response
                .and_then(|response| response.get("status"))
                .and_then(Value::as_str)
        })
        .unwrap_or("response incomplete");
    let status = status_from_value(response)
        .or_else(|| status_from_value(Some(value)))
        .unwrap_or(StatusCode::OK);
    (
        status,
        Some("response_incomplete".to_string()),
        Some(reason.to_string()),
    )
}

fn response_cancelled_status(value: &Value) -> (StatusCode, Option<String>, Option<String>) {
    let response = value.get("response");
    if response
        .and_then(|response| response.get("error"))
        .or_else(|| value.get("error"))
        .is_some()
    {
        return response_failure_status(value, "response_cancelled", "response cancelled");
    }

    let status = status_from_value(response)
        .or_else(|| status_from_value(Some(value)))
        .unwrap_or(StatusCode::OK);
    (
        status,
        Some("response_cancelled".to_string()),
        Some("response cancelled".to_string()),
    )
}

fn stream_error_status(root: &Value, error: Option<&Value>) -> Option<StatusCode> {
    if let Some(status) = status_from_value(error).or_else(|| status_from_value(Some(root))) {
        return Some(status);
    }
    let primary_code = error
        .and_then(|err| err.get("code"))
        .or_else(|| root.get("code"))
        .and_then(Value::as_str);
    let error_type = error
        .and_then(|err| err.get("type").or_else(|| err.get("status")))
        .and_then(Value::as_str);
    let message = error
        .and_then(|err| err.get("message"))
        .or_else(|| root.get("message"))
        .and_then(Value::as_str);
    classify_error_code_and_message(primary_code, error_type, message)
}

pub(crate) fn classify_error_code_and_message(
    code: Option<&str>,
    error_type: Option<&str>,
    message: Option<&str>,
) -> Option<StatusCode> {
    // Check explicit message-wrapped upstream status first (e.g. "Upstream HTTP 429: ...")
    // before falling back to generic wrapper types like "api_error".
    if let Some(msg) = message {
        let lower_msg = msg.to_ascii_lowercase();
        if lower_msg.contains("upstream http 429")
            || lower_msg.contains("resource exhausted")
            || lower_msg.contains("rate limit exceeded")
            || lower_msg.contains("quota exceeded")
            || lower_msg.contains("insufficient_quota")
        {
            return Some(StatusCode::TOO_MANY_REQUESTS);
        }
        if lower_msg.contains("upstream http 400") || lower_msg.contains("upstream http 422") {
            return Some(StatusCode::BAD_REQUEST);
        }
    }

    for candidate in [code, error_type].into_iter().flatten() {
        let normalized = candidate.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            continue;
        }
        let mapped = match normalized.as_str() {
            "request_too_large" | "payload_too_large" | "attachment_too_large" => {
                Some(StatusCode::PAYLOAD_TOO_LARGE)
            }
            "authentication_error"
            | "invalid_api_key"
            | "unauthorized"
            | "unauthenticated"
            | "token_expired"
            | "invalid_token" => Some(StatusCode::UNAUTHORIZED),
            "permission_error"
            | "permission_denied"
            | "forbidden"
            | "insufficient_permissions"
            | "account_deactivated"
            | "unsupported_country_region_territory" => Some(StatusCode::FORBIDDEN),
            "not_found_error"
            | "model_not_found"
            | "invalid_model"
            | "unsupported_model"
            | "model_not_supported" => Some(StatusCode::NOT_FOUND),
            "rate_limit_error"
            | "rate_limit_exceeded"
            | "insufficient_quota"
            | "quota_exceeded"
            | "billing_hard_limit_reached"
            | "tokens_exceeded"
            | "requests_exceeded"
            | "resource_exhausted"
            | "too_many_requests" => Some(StatusCode::TOO_MANY_REQUESTS),
            "timeout_error" | "deadline_exceeded" | "gateway_timeout" => {
                Some(StatusCode::GATEWAY_TIMEOUT)
            }
            "overloaded_error"
            | "server_is_overloaded"
            | "service_unavailable"
            | "engine_overloaded"
            | "slow_down" => Some(StatusCode::SERVICE_UNAVAILABLE),
            "invalid_request_error"
            | "invalid_request"
            | "bad_request"
            | "invalid_argument"
            | "failed_precondition"
            | "context_length_exceeded"
            | "context_window_exceeded"
            | "max_tokens_exceeded"
            | "string_above_max_length"
            | "string_below_min_length"
            | "array_above_max_length"
            | "invalid_prompt"
            | "invalid_value"
            | "invalid_type"
            | "invalid_parameter"
            | "unknown_parameter"
            | "unrecognized_request_argument"
            | "unsupported_parameter"
            | "missing_required_parameter"
            | "extra_forbidden"
            | "invalid_tool_call"
            | "invalid_function_parameters"
            | "invalid_json_schema"
            | "invalid_schema"
            | "invalid_image"
            | "invalid_image_url"
            | "invalid_image_format"
            | "invalid_base64"
            | "invalid_file"
            | "unsupported_file"
            | "content_policy_violation"
            | "content_filter"
            | "moderation_blocked"
            | "safety_blocked"
            | "previous_response_not_found"
            | "invalid_previous_response_id"
            | "invalid_encrypted_content" => Some(StatusCode::BAD_REQUEST),
            "server_error" | "internal_error" | "api_error" | "bad_gateway" | "upstream_error" => {
                Some(StatusCode::BAD_GATEWAY)
            }
            _ if normalized.starts_with("invalid_")
                || normalized.starts_with("unsupported_")
                || normalized.starts_with("missing_")
                || normalized.ends_with("_too_long")
                || normalized.ends_with("_too_large") =>
            {
                Some(StatusCode::BAD_REQUEST)
            }
            _ => None,
        };
        if mapped.is_some() {
            return mapped;
        }
    }

    if let Some(msg) = message {
        let lower_msg = msg.to_ascii_lowercase();
        if lower_msg.contains("context window")
            || lower_msg.contains("maximum context length")
            || lower_msg.contains("prompt is too long")
            || lower_msg.contains("no tool call found for function call output")
            || lower_msg.contains("missing required parameter")
            || lower_msg.contains("unknown parameter")
            || lower_msg.contains("unsupported parameter")
            || lower_msg.contains("unrecognized request argument")
            || lower_msg.contains("content policy")
        {
            return Some(StatusCode::BAD_REQUEST);
        }
        if lower_msg.contains("model is not supported")
            || lower_msg.contains("does not support model")
        {
            return Some(StatusCode::NOT_FOUND);
        }
    }

    None
}

fn status_from_value(value: Option<&Value>) -> Option<StatusCode> {
    let value = value?;
    let status = value
        .get("status")
        .or_else(|| value.get("status_code"))
        .or_else(|| value.get("code"))?;
    let status = status.as_u64().or_else(|| {
        status
            .as_str()
            .and_then(|status| status.parse::<u64>().ok())
    })?;
    StatusCode::from_u16(status as u16).ok()
}

fn error_fields(
    error: Option<&Value>,
    fallback_code: &'static str,
    fallback_message: &'static str,
) -> (String, String) {
    let code = error
        .and_then(|error| error.get("code").or_else(|| error.get("type")))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_code)
        .to_string();
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_message)
        .to_string();
    (code, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn first_output_covers_completed_items_without_counting_metadata_or_errors() {
        for event in [
            json!({"type":"response.created"}),
            json!({"type":"response.output_item.added","item":{"type":"message","content":[]}}),
            json!({"type":"response.output_text.delta","delta":""}),
            json!({"type":"response.output_text.delta","delta":{}}),
            json!({"type":"response.output_item.done","item":{"type":"reasoning","encrypted_content":"opaque"}}),
            json!({"type":"response.completed","response":{"usage":{"input_tokens":1,"output_tokens":5}}}),
            json!({"type":"response.failed","response":{"error":{"message":"bad"}}}),
            json!({"type":"error","error":{"message":"bad"}}),
        ] {
            assert_eq!(output_event_kind(&event), None, "{event}");
        }
        for event in [
            json!({"type":"response.output_text.done","text":"hello"}),
            json!({"type":"response.function_call_arguments.done","arguments":"{}"}),
            json!({"type":"response.custom_tool_call_input.done","input":"ls"}),
            json!({"type":"response.output_item.done","item":{"type":"message","content":[{"text":"hello"}]}}),
            json!({"type":"response.output_item.done","item":{"type":"reasoning","summary":[{"text":"thinking"}]}}),
            json!({"type":"response.output_item.done","item":{"type":"function_call","arguments":"{}"}}),
            json!({"type":"response.content_part.done","part":{"refusal":"cannot"}}),
        ] {
            assert_eq!(output_event_kind(&event), Some("output_done"), "{event}");
        }
        let delta = json!({"type":"response.reasoning_text.delta","delta":"thinking"});
        assert_eq!(output_event_kind(&delta), Some("delta"));
        assert_eq!(
            output_event_kind(&json!({"type":"response.audio.delta","data":"encoded"})),
            Some("delta")
        );
        let completed = json!({"type":"response.completed","response":{"output":[{"type":"custom_tool_call","input":"ls"}]}});
        assert_eq!(output_event_kind(&completed), Some("response_done"));
        let mut observation = Observation::default();
        observation.observe(&delta);
        observation.observe(&completed);
        assert_eq!(observation.first_output_kind, Some("delta"));
    }

    #[test]
    fn reasoning_effort_reads_anthropic_effort_and_thinking_budget() {
        assert_eq!(
            reasoning_effort(&json!({"output_config":{"effort":"max"}})).as_deref(),
            Some("max")
        );
        assert_eq!(
            reasoning_effort(&json!({"thinking":{"type":"enabled","budget_tokens":32000}}))
                .as_deref(),
            Some("high")
        );
        assert_eq!(
            reasoning_effort(&json!({"thinking":{"type":"adaptive"}})).as_deref(),
            Some("high")
        );
        assert!(reasoning_effort(&json!({"thinking":{"type":"disabled"}})).is_none());
    }

    #[test]
    fn service_tier_reads_anthropic_message_usage() {
        assert_eq!(
            service_tier(
                &json!({"type":"message_start","message":{"usage":{"service_tier":"priority"}}})
            )
            .as_deref(),
            Some("priority")
        );
        assert_eq!(
            service_tier(&json!({"type":"message_delta","usage":{"service_tier":"standard"}}))
                .as_deref(),
            Some("standard")
        );
    }

    #[test]
    fn reasoning_effort_uses_explicit_responses_or_chat_setting_only() {
        assert_eq!(
            reasoning_effort(&json!({"reasoning":{"effort":"xhigh"}})).as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            reasoning_effort(&json!({"reasoning_effort":"high"})).as_deref(),
            Some("high")
        );
        for value in [
            json!({}),
            json!({"reasoning":{"effort":" "}}),
            json!({"reasoning_effort":123}),
            json!({"reasoning_effort":"x".repeat(65)}),
        ] {
            assert!(reasoning_effort(&value).is_none());
        }
        assert_eq!(
            reasoning_effort(&json!({"reasoning":{"effort":"none"}})).as_deref(),
            Some("none")
        );
    }

    #[test]
    fn data_only_done_metering_is_independent_of_model_name() {
        for model in ["gpt-6-astra", "gpt-4.1"] {
            let event = json!({"type":"response.done", "response":{"model":model,"status":"completed","usage":{"input_tokens":10,"output_tokens":3},"service_tier":"default"}});
            let mut parser = SseDecoder::default();
            let bytes = format!("data: {event}\r\n\r\n");
            let mut observation = Observation::default();
            for chunk in bytes.as_bytes().chunks(7) {
                for value in parser.push_bytes(chunk) {
                    observation.observe(&value);
                }
            }
            assert!(observation.terminal);
            assert_eq!(observation.usage.unwrap().input_tokens, 10);
            assert_eq!(observation.service_tier.as_deref(), Some("default"));
        }
    }

    #[test]
    fn multiline_crlf_tail_and_json_type_override_sse_type() {
        let mut parser = SseDecoder::default();
        let mut values = parser.push_bytes(b"event: response.failed\r\ndata: {\"type\":\"response.done\",\r\ndata: \"response\":{\"status\":\"completed\"}}");
        values.extend(parser.finish());
        assert_eq!(values.len(), 1);
        assert_eq!(terminal_status(&values[0]).0, StatusCode::OK);
        assert!(
            parser.push_bytes(b"data: {\"delta\":\"no inherited event\"}\n\n")[0]
                .get("type")
                .is_none()
        );
    }

    #[test]
    fn large_frames_are_retained_and_oversized_frames_report_then_recover() {
        let mut parser = SseDecoder::default();
        let event = json!({"type":"response.done", "response":{"output":"x".repeat(256 * 1024),"usage":{"input_tokens":9,"output_tokens":2}}});
        let frame = format!("data: {event}\n\n");
        let mut values = Vec::new();
        for chunk in frame.as_bytes().chunks(8192) {
            values.extend(parser.push_bytes(chunk));
        }
        assert_eq!(event_usage(&values[0]).unwrap().input_tokens, 9);
        let oversized = format!(
            "data: {}\n\ndata: {{\"type\":\"response.done\"}}\n\n",
            "x".repeat(MAX_EVENT_BYTES)
        );
        let recovered = parser.push_bytes(oversized.as_bytes());
        assert_eq!(recovered.len(), 1);
        assert!(parser.error.as_deref().unwrap().contains("4 MiB"));
    }

    #[test]
    fn terminal_usage_wins_without_accumulating_duplicates_and_tier_stays_observable() {
        let mut observation = Observation::default();
        observation.observe(&json!({"usage":{"input_tokens":1,"output_tokens":1}}));
        let terminal = json!({"type":"response.failed","response":{"usage":{"input_tokens":15,"output_tokens":4}}});
        observation.observe(&terminal);
        observation.observe(&terminal);
        observation.observe(
            &json!({"usage":{"input_tokens":2,"output_tokens":2},"service_tier":"default"}),
        );
        observation.observe(&json!({"type":"response.done","response":{"usage":null}}));
        assert_eq!(observation.usage.unwrap().input_tokens, 15);
        assert_eq!(observation.service_tier.as_deref(), Some("default"));
    }

    #[test]
    fn explicit_zero_is_observed_but_missing_or_invalid_counts_are_not_inferred() {
        assert_eq!(
            event_usage(&json!({"usage":{"input_tokens":0,"output_tokens":0}}))
                .unwrap()
                .input_tokens,
            0
        );
        for value in [
            json!({}),
            json!({"usage":{}}),
            json!({"usage":{"input_tokens":2}}),
            json!({"usage":{"input_tokens":-1,"output_tokens":4}}),
        ] {
            assert!(event_usage(&value).is_none());
        }
    }

    #[test]
    fn field_aliases_preserve_cached_and_reasoning_counts() {
        let usage = parse_usage(&json!({"prompt_tokens":100,"completion_tokens":12,"cached_tokens":20,"cache_write_tokens":5,"completion_tokens_details":{"reasoning_tokens":3}})).unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_creation_input_tokens,
                usage.reasoning_output_tokens
            ),
            (75, 12, 20, 5, 3)
        );
    }

    #[test]
    fn terminal_response_status_takes_precedence_over_done_event_name() {
        for status in ["failed", "incomplete", "cancelled", "canceled"] {
            let value = json!({"type":"response.done","response":{"status":status,"usage":{"input_tokens":4,"output_tokens":0}}});
            assert!(terminal_status(&value).1.is_some());
            assert!(event_usage(&value).is_some());
        }
    }

    #[test]
    fn messages_usage_keeps_uncached_input_separate_from_cache_counters() {
        let usage = parse_messages_usage(&json!({
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_read_input_tokens": 90,
            "cache_creation_input_tokens": 3,
            "output_tokens_details": {"thinking_tokens": 2}
        }))
        .unwrap();
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 5);
        assert_eq!(usage.cache_read_input_tokens, 90);
        assert_eq!(usage.cache_creation_input_tokens, 3);
        assert_eq!(usage.reasoning_output_tokens, 2);
    }

    #[test]
    fn messages_usage_falls_back_to_cache_creation_ttl_breakdown() {
        let usage = parse_messages_usage(&json!({
            "input_tokens": 1,
            "output_tokens": 1,
            "cache_creation": {
                "ephemeral_1h_input_tokens": 4,
                "ephemeral_5m_input_tokens": 6
            }
        }))
        .unwrap();
        assert_eq!(usage.cache_creation_input_tokens, 10);
    }

    #[test]
    fn messages_stream_observation_merges_start_and_delta_usage() {
        let mut observation = Observation::default();
        observation.observe(&json!({
            "type": "message_start",
            "message": {"usage": {
                "input_tokens": 10,
                "output_tokens": 1,
                "cache_read_input_tokens": 90
            }}
        }));
        observation.observe(&json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": "hi"}
        }));
        observation.observe(&json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 7}
        }));
        observation.observe(&json!({"type": "message_stop"}));
        let usage = observation.usage.unwrap();
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.cache_read_input_tokens, 90);
        assert_eq!(observation.first_output_kind, Some("delta"));
        assert!(observation.terminal);
        assert_eq!(
            terminal_status(&json!({"type": "message_stop"})).0,
            StatusCode::OK
        );
    }

    #[test]
    fn messages_errors_map_to_retryable_http_statuses() {
        assert_eq!(
            terminal_status(
                &json!({"type":"error","error":{"type":"overloaded_error","message":"busy"}})
            )
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            terminal_status(
                &json!({"type":"error","error":{"type":"rate_limit_error","message":"slow"}})
            )
            .0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            terminal_status(
                &json!({"type":"error","error":{"type":"authentication_error","message":"bad"}})
            )
            .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn observation_decoder_skips_echoed_payloads_and_shrinks_buffers() {
        let huge_blob = "x".repeat(64 * 1024);
        let frame = format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_1",
                    "status": "completed",
                    "service_tier": "priority",
                    "instructions": huge_blob,
                    "tools": [{"type": "function", "name": "t", "parameters": {"blob": huge_blob}}],
                    "output": [
                        {"type": "reasoning", "encrypted_content": huge_blob},
                        {"type": "message", "content": [{"type": "output_text", "text": "hello"}]}
                    ],
                    "usage": {"input_tokens": 1200, "output_tokens": 34}
                }
            })
        );
        let mut decoder = SseDecoder::default();
        let events = decoder.push_bytes_for_observation(frame.as_bytes(), false, true);
        assert_eq!(events.len(), 1);
        assert!(decoder.line.capacity() <= SSE_RETAINED_BUFFER_CAP);
        assert!(decoder.data.capacity() <= SSE_RETAINED_BUFFER_CAP);
        assert!(events[0].pointer("/response/instructions").is_none());
        assert!(events[0].pointer("/response/tools").is_none());
        let mut obs = Observation::default();
        obs.observe(&events[0]);
        assert_eq!(obs.first_output_kind, Some("response_done"));
        assert_eq!(obs.service_tier.as_deref(), Some("priority"));
        assert_eq!(obs.usage.unwrap().input_tokens, 1200);
        assert!(obs.terminal);
    }

    #[test]
    fn responses_failed_client_and_quota_codes_do_not_default_to_502() {
        for (event, expected_status) in [
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "context_length_exceeded", "message": "Input exceeds context window"}
                    }
                }),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "invalid_prompt", "message": "No tool call found for function call output"}
                    }
                }),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "previous_response_not_found", "message": "Previous response not found"}
                    }
                }),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({
                    "type": "error",
                    "error": {"code": "invalid_value", "message": "Invalid parameter"}
                }),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "model_not_found", "message": "Model does not exist"}
                    }
                }),
                StatusCode::NOT_FOUND,
            ),
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "rate_limit_exceeded", "message": "Too many requests"}
                    }
                }),
                StatusCode::TOO_MANY_REQUESTS,
            ),
            (
                json!({
                    "type": "error",
                    "error": {"type": "api_error", "message": "Upstream HTTP 429: Resource exhausted"}
                }),
                StatusCode::TOO_MANY_REQUESTS,
            ),
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "server_is_overloaded", "message": "Our servers are currently overloaded"}
                    }
                }),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": {"code": "server_error", "message": "Internal failure"}
                    }
                }),
                StatusCode::BAD_GATEWAY,
            ),
        ] {
            let (status, _, _) = terminal_status(&event);
            assert_eq!(status, expected_status, "unexpected status for {event}");
        }
    }
}
