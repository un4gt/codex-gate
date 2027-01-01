use std::collections::{HashMap, HashSet};

use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::affinity::AffinityIdentity;

const MAX_TOOL_NAME_LEN: usize = 64;

#[derive(Clone, Debug)]
enum ToolKind {
    Function { name: String },
    Custom { name: String },
    Namespace { namespace: String, name: String },
}

#[derive(Clone, Debug, Default)]
pub struct ConversionContext {
    tool_by_chat_name: HashMap<String, ToolKind>,
    chat_name_by_response_name: HashMap<String, String>,
    pub warnings: Vec<String>,
}

impl ConversionContext {
    fn warn(&mut self, code: &'static str) {
        if !self.warnings.iter().any(|warning| warning == code) {
            self.warnings.push(code.to_string());
        }
    }

    fn response_tool_name(&self, name: &str) -> String {
        self.chat_name_by_response_name
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct ConvertedRequest {
    pub body: Bytes,
    pub context: ConversionContext,
}

pub fn has_previous_response_id(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct PreviousResponseProbe {
        #[serde(default)]
        previous_response_id: Option<String>,
    }

    serde_json::from_slice::<PreviousResponseProbe>(body)
        .ok()
        .and_then(|root| {
            root.previous_response_id
                .as_deref()
                .map(str::trim)
                .map(|value| !value.is_empty())
        })
        .unwrap_or(false)
}

pub fn responses_request_to_chat(
    body: &[u8],
    upstream_model: &str,
    affinity_identity: Option<&AffinityIdentity>,
) -> Result<ConvertedRequest, String> {
    use serde_json::value::{RawValue, to_raw_value};
    use std::collections::BTreeMap;

    let borrowed: BTreeMap<String, &RawValue> = match serde_json::from_slice(body) {
        Ok(map) => map,
        Err(error) => {
            if serde_json::from_slice::<serde::de::IgnoredAny>(body).is_ok() {
                return Err("responses request must be a JSON object".to_string());
            }
            return Err(format!("invalid responses request JSON: {error}"));
        }
    };

    let mut meta = Map::new();
    for (key, raw) in &borrowed {
        if matches!(
            key.as_str(),
            "input" | "instructions" | "tools" | "additional_tools"
        ) {
            continue;
        }
        let parsed: Value = serde_json::from_str(raw.get())
            .map_err(|error| format!("invalid responses request JSON: {error}"))?;
        meta.insert(key.clone(), parsed);
    }
    let root = Value::Object(meta);
    let Some(object) = root.as_object() else {
        return Err("responses request must be a JSON object".to_string());
    };
    if object
        .get("previous_response_id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Err("previous_response_id requires a native Responses upstream".to_string());
    }

    let mut context = ConversionContext::default();
    let mut chat = Map::new();
    chat.insert(
        "model".to_string(),
        Value::String(upstream_model.to_string()),
    );
    chat.insert(
        "stream".to_string(),
        Value::Bool(
            object
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
    );

    let tools = convert_tools_raw(
        borrowed.get("tools").copied(),
        borrowed.get("additional_tools").copied(),
        &mut context,
    )?;

    let mut messages: Vec<Box<RawValue>> = Vec::new();
    if let Some(instructions_raw) = borrowed.get("instructions")
        && instructions_raw.get().trim() != "null"
    {
        let instructions: Value = serde_json::from_str(instructions_raw.get())
            .map_err(|error| format!("invalid responses request JSON: {error}"))?;
        let sys_msg = json!({
            "role": "system",
            "content": response_content_to_chat(&instructions, &mut context),
        });
        drop(instructions);
        messages.push(
            to_raw_value(&sys_msg)
                .map_err(|error| format!("failed to encode chat request: {error}"))?,
        );
    }
    let mut conversion_warnings = Vec::new();
    convert_input_raw(
        borrowed.get("input").copied(),
        &context,
        &mut messages,
        &mut conversion_warnings,
    )?;
    for warning in conversion_warnings {
        push_warning(&mut context.warnings, &warning);
    }

    copy_field(object, &mut chat, "temperature", "temperature");
    copy_field(object, &mut chat, "top_p", "top_p");
    copy_field(
        object,
        &mut chat,
        "parallel_tool_calls",
        "parallel_tool_calls",
    );
    copy_field(object, &mut chat, "user", "user");
    copy_field(object, &mut chat, "seed", "seed");
    copy_field(object, &mut chat, "service_tier", "service_tier");
    copy_field(object, &mut chat, "prompt_cache_key", "prompt_cache_key");
    copy_field(
        object,
        &mut chat,
        "prompt_cache_retention",
        "prompt_cache_retention",
    );
    copy_field(object, &mut chat, "cache_control", "cache_control");
    copy_field(object, &mut chat, "retention", "retention");

    if !chat.contains_key("prompt_cache_key")
        && let Some(identity) = affinity_identity
    {
        chat.insert(
            "prompt_cache_key".to_string(),
            Value::String(identity.derived_prompt_cache_key()),
        );
    }
    if let Some(max_tokens) = object.get("max_output_tokens") {
        chat.insert("max_tokens".to_string(), max_tokens.clone());
    }
    if let Some(reasoning) = object.get("reasoning").and_then(Value::as_object)
        && let Some(effort) = reasoning.get("effort")
    {
        chat.insert("reasoning_effort".to_string(), effort.clone());
    }
    if let Some(stream_options) = object.get("stream_options") {
        chat.insert("stream_options".to_string(), stream_options.clone());
    }
    convert_text_format(object, &mut chat, &mut context);
    let mut tool_choice_warnings = Vec::new();
    convert_tool_choice(object, &mut chat, &context, &mut tool_choice_warnings);
    for warning in tool_choice_warnings {
        push_warning(&mut context.warnings, &warning);
    }
    record_unsupported_fields(object, &mut context);

    let mut chat_raw: BTreeMap<String, Box<RawValue>> = BTreeMap::new();
    for (key, val) in chat {
        chat_raw.insert(
            key,
            to_raw_value(&val)
                .map_err(|error| format!("failed to encode chat request: {error}"))?,
        );
    }
    if !tools.is_empty() {
        chat_raw.insert(
            "tools".to_string(),
            to_raw_value(&tools)
                .map_err(|error| format!("failed to encode chat request: {error}"))?,
        );
    }
    chat_raw.insert(
        "messages".to_string(),
        to_raw_value(&messages)
            .map_err(|error| format!("failed to encode chat request: {error}"))?,
    );

    let mut encoded = Vec::with_capacity(body.len() + 256);
    serde_json::to_writer(&mut encoded, &chat_raw)
        .map_err(|error| format!("failed to encode chat request: {error}"))?;
    Ok(ConvertedRequest {
        body: Bytes::from(encoded),
        context,
    })
}

fn copy_field(source: &Map<String, Value>, target: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(value) = source.get(from) {
        target.insert(to.to_string(), value.clone());
    }
}

fn response_content_to_chat(value: &Value, context: &mut ConversionContext) -> Value {
    if value.is_string() {
        return value.clone();
    }
    let Some(parts) = value.as_array() else {
        return value.clone();
    };
    let converted = parts
        .iter()
        .filter_map(|part| convert_content_part(part, context))
        .collect::<Vec<_>>();
    Value::Array(converted)
}

fn convert_content_part(part: &Value, context: &mut ConversionContext) -> Option<Value> {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "input_text" | "output_text" | "text" => Some(with_cache_control(
            json!({
                "type": "text",
                "text": part.get("text").and_then(Value::as_str).unwrap_or_default(),
            }),
            part,
        )),
        "input_image" | "image_url" => {
            let image_url = part
                .get("image_url")
                .or_else(|| part.get("url"))
                .cloned()
                .unwrap_or(Value::Null);
            let image_url = if image_url.is_string() {
                let mut image = Map::new();
                image.insert("url".to_string(), image_url);
                if let Some(detail) = part.get("detail") {
                    image.insert("detail".to_string(), detail.clone());
                }
                Value::Object(image)
            } else {
                image_url
            };
            Some(with_cache_control(
                json!({ "type": "image_url", "image_url": image_url }),
                part,
            ))
        }
        "cache_breakpoint" => Some(json!({
            "type": "text",
            "text": "",
            "cache_control": part.get("cache_control").cloned().unwrap_or_else(|| json!({ "type": "ephemeral" })),
        })),
        "input_file" | "file" => {
            context.warn("dropped_file_content");
            None
        }
        "input_audio" | "audio" => {
            context.warn("dropped_audio_content");
            None
        }
        _ => {
            context.warn("dropped_unknown_content_part");
            None
        }
    }
}

fn with_cache_control(mut converted: Value, source: &Value) -> Value {
    if let Some(cache_control) = source.get("cache_control")
        && let Some(object) = converted.as_object_mut()
    {
        object.insert("cache_control".to_string(), cache_control.clone());
    }
    converted
}

fn convert_input_raw(
    input: Option<&serde_json::value::RawValue>,
    context: &ConversionContext,
    messages: &mut Vec<Box<serde_json::value::RawValue>>,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    use serde_json::value::{RawValue, to_raw_value};

    let Some(input_raw) = input else {
        return Ok(());
    };
    let trimmed = input_raw.get().trim();
    if trimmed == "null" {
        return Ok(());
    }
    if trimmed.starts_with('"') {
        let text: String = serde_json::from_str(trimmed)
            .map_err(|error| format!("invalid responses request JSON: {error}"))?;
        messages.push(
            to_raw_value(&json!({ "role": "user", "content": text }))
                .map_err(|error| format!("failed to encode chat request: {error}"))?,
        );
        return Ok(());
    }
    let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(trimmed) else {
        push_warning(warnings, "dropped_unknown_input");
        return Ok(());
    };

    let mut pending_calls = Vec::new();
    for item_raw in items {
        let item: Value = serde_json::from_str(item_raw.get())
            .map_err(|error| format!("invalid responses request JSON: {error}"))?;
        let kind = item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("message");
        if matches!(kind, "function_call" | "custom_tool_call") {
            pending_calls.push(convert_call_input(&item, context));
            continue;
        }
        flush_calls_raw(messages, &mut pending_calls)?;
        match kind {
            "message" => {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                let mut local_context = ConversionContext::default();
                let content = response_content_to_chat(
                    item.get("content").unwrap_or(&Value::Null),
                    &mut local_context,
                );
                for warning in local_context.warnings {
                    push_warning(warnings, &warning);
                }
                messages.push(
                    to_raw_value(&json!({ "role": role, "content": content }))
                        .map_err(|error| format!("failed to encode chat request: {error}"))?,
                );
            }
            "function_call_output" | "custom_tool_call_output" => {
                let call_id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("call_missing");
                let output = item
                    .get("output")
                    .or_else(|| item.get("input"))
                    .cloned()
                    .unwrap_or(Value::String(String::new()));
                messages.push(
                    to_raw_value(&json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": stringify_tool_output(&output),
                    }))
                    .map_err(|error| format!("failed to encode chat request: {error}"))?,
                );
            }
            "reasoning" => {
                let text = reasoning_summary_text(&item);
                if !text.is_empty() {
                    messages.push(
                        to_raw_value(&json!({ "role": "assistant", "content": text }))
                            .map_err(|error| format!("failed to encode chat request: {error}"))?,
                    );
                }
            }
            "item_reference" => push_warning(warnings, "dropped_item_reference"),
            _ => push_warning(warnings, "dropped_unknown_input_item"),
        }
    }
    flush_calls_raw(messages, &mut pending_calls)?;
    Ok(())
}

fn convert_call_input(item: &Value, context: &ConversionContext) -> Value {
    let call_id = item
        .get("call_id")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("call_missing");
    let response_name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("unknown_tool");
    let name = context.response_tool_name(response_name);
    let arguments = if item.get("type").and_then(Value::as_str) == Some("custom_tool_call") {
        serde_json::to_string(&json!({
            "input": item.get("input").and_then(Value::as_str).unwrap_or_default()
        }))
        .unwrap_or_else(|_| "{\"input\":\"\"}".to_string())
    } else {
        item.get("arguments")
            .and_then(Value::as_str)
            .unwrap_or("{}")
            .to_string()
    };
    json!({
        "id": call_id,
        "type": "function",
        "function": { "name": name, "arguments": arguments },
    })
}

fn flush_calls_raw(
    messages: &mut Vec<Box<serde_json::value::RawValue>>,
    pending_calls: &mut Vec<Value>,
) -> Result<(), String> {
    if pending_calls.is_empty() {
        return Ok(());
    }
    let msg = json!({
        "role": "assistant",
        "content": Value::Null,
        "tool_calls": std::mem::take(pending_calls),
    });
    messages.push(
        serde_json::value::to_raw_value(&msg)
            .map_err(|error| format!("failed to encode chat request: {error}"))?,
    );
    Ok(())
}

fn stringify_tool_output(value: &Value) -> String {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default())
}

fn reasoning_summary_text(item: &Value) -> String {
    item.get("summary")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn convert_tools_raw(
    tools: Option<&serde_json::value::RawValue>,
    additional_tools: Option<&serde_json::value::RawValue>,
    context: &mut ConversionContext,
) -> Result<Vec<Box<serde_json::value::RawValue>>, String> {
    use serde_json::value::{RawValue, to_raw_value};

    #[derive(serde::Deserialize)]
    struct ToolKindNameProbe {
        #[serde(rename = "type", default)]
        kind: Option<String>,
        #[serde(default)]
        name: Option<String>,
    }

    let mut definitions: Vec<&RawValue> = Vec::new();
    if let Some(raw) = tools
        && let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(raw.get())
    {
        definitions.extend(items);
    }
    if let Some(raw) = additional_tools
        && let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(raw.get())
    {
        definitions.extend(items);
    }
    if definitions.is_empty() {
        return Ok(Vec::new());
    }

    let probes: Vec<Option<ToolKindNameProbe>> = definitions
        .iter()
        .map(|raw| serde_json::from_str::<ToolKindNameProbe>(raw.get()).ok())
        .collect();

    let reserved_function_names = probes
        .iter()
        .flatten()
        .filter(|tool| tool.kind.as_deref() == Some("function"))
        .filter_map(|tool| tool.name.as_deref())
        .map(normalize_tool_name)
        .collect::<HashSet<_>>();
    let mut used = HashSet::new();
    let mut converted: Vec<Box<RawValue>> = Vec::with_capacity(definitions.len());
    for (index, (tool_raw, probe)) in definitions.into_iter().zip(probes).enumerate() {
        let kind = probe.as_ref().and_then(|p| p.kind.as_deref()).unwrap_or("");
        match kind {
            "function" => {
                let name = probe
                    .as_ref()
                    .and_then(|p| p.name.as_deref())
                    .unwrap_or("unknown_tool")
                    .to_string();
                let chat_name = unique_tool_name(&name, index, &mut used);
                context
                    .tool_by_chat_name
                    .insert(chat_name.clone(), ToolKind::Function { name: name.clone() });
                context
                    .chat_name_by_response_name
                    .insert(name, chat_name.clone());
                converted.push(chat_function_raw(tool_raw, &chat_name, None)?);
            }
            "custom" => {
                let name = probe
                    .as_ref()
                    .and_then(|p| p.name.as_deref())
                    .unwrap_or("custom_tool")
                    .to_string();
                let chat_name = unique_generated_tool_name(
                    &format!("lg_custom_{name}"),
                    index,
                    &mut used,
                    &reserved_function_names,
                );
                context
                    .tool_by_chat_name
                    .insert(chat_name.clone(), ToolKind::Custom { name: name.clone() });
                context
                    .chat_name_by_response_name
                    .insert(name, chat_name.clone());
                let forced = to_raw_value(&json!({
                    "type": "object",
                    "properties": { "input": { "type": "string" } },
                    "required": ["input"],
                    "additionalProperties": false,
                }))
                .map_err(|error| format!("failed to encode chat request: {error}"))?;
                converted.push(chat_function_raw(tool_raw, &chat_name, Some(&forced))?);
            }
            "namespace" => convert_namespace_raw(
                tool_raw,
                index,
                &mut used,
                &reserved_function_names,
                context,
                &mut converted,
            )?,
            "web_search"
            | "web_search_preview"
            | "file_search"
            | "computer"
            | "computer_use_preview"
            | "code_interpreter"
            | "image_generation"
            | "mcp"
            | "shell"
            | "local_shell" => context.warn("dropped_hosted_tool"),
            _ => context.warn("dropped_unknown_tool"),
        }
    }
    Ok(converted)
}

fn convert_namespace_raw(
    tool_raw: &serde_json::value::RawValue,
    namespace_index: usize,
    used: &mut HashSet<String>,
    reserved_function_names: &HashSet<String>,
    context: &mut ConversionContext,
    converted: &mut Vec<Box<serde_json::value::RawValue>>,
) -> Result<(), String> {
    use serde_json::value::RawValue;

    let Ok(fields) =
        serde_json::from_str::<std::collections::BTreeMap<String, &RawValue>>(tool_raw.get())
    else {
        context.warn("dropped_empty_namespace");
        return Ok(());
    };
    let namespace = fields
        .get("name")
        .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        .unwrap_or_else(|| "namespace".to_string());
    let Some(nested_raw) = fields.get("tools") else {
        context.warn("dropped_empty_namespace");
        return Ok(());
    };
    let Ok(nested_tools) = serde_json::from_str::<Vec<&RawValue>>(nested_raw.get()) else {
        context.warn("dropped_empty_namespace");
        return Ok(());
    };
    for (tool_index, nested) in nested_tools.into_iter().enumerate() {
        let name =
            serde_json::from_str::<std::collections::BTreeMap<String, &RawValue>>(nested.get())
                .ok()
                .and_then(|m| {
                    m.get("name")
                        .and_then(|r| serde_json::from_str::<String>(r.get()).ok())
                })
                .unwrap_or_else(|| "tool".to_string());
        let response_name = format!("{namespace}.{name}");
        let chat_name = unique_generated_tool_name(
            &format!("lg_ns_{namespace}_{name}"),
            namespace_index
                .saturating_mul(1000)
                .saturating_add(tool_index),
            used,
            reserved_function_names,
        );
        context.tool_by_chat_name.insert(
            chat_name.clone(),
            ToolKind::Namespace {
                namespace: namespace.clone(),
                name: name.clone(),
            },
        );
        context
            .chat_name_by_response_name
            .insert(response_name, chat_name.clone());
        converted.push(chat_function_raw(nested, &chat_name, None)?);
    }
    Ok(())
}

fn chat_function_raw(
    tool_raw: &serde_json::value::RawValue,
    name: &str,
    forced_parameters: Option<&serde_json::value::RawValue>,
) -> Result<Box<serde_json::value::RawValue>, String> {
    use serde_json::value::{RawValue, to_raw_value};

    #[derive(serde::Serialize)]
    struct ChatFnInner<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<&'a RawValue>,
        name: &'a str,
        parameters: &'a RawValue,
        #[serde(skip_serializing_if = "Option::is_none")]
        strict: Option<&'a RawValue>,
    }

    #[derive(serde::Serialize)]
    struct ChatFnOuter<'a> {
        function: ChatFnInner<'a>,
        #[serde(rename = "type")]
        kind: &'static str,
    }

    let fields: std::collections::BTreeMap<String, &RawValue> =
        serde_json::from_str(tool_raw.get()).unwrap_or_default();
    let default_params = RawValue::from_string(r#"{"properties":{},"type":"object"}"#.to_string())
        .map_err(|error| format!("failed to encode chat request: {error}"))?;
    let parameters = forced_parameters
        .or_else(|| fields.get("parameters").copied())
        .unwrap_or(&default_params);
    to_raw_value(&ChatFnOuter {
        function: ChatFnInner {
            description: fields.get("description").copied(),
            name,
            parameters,
            strict: fields.get("strict").copied(),
        },
        kind: "function",
    })
    .map_err(|error| format!("failed to encode chat request: {error}"))
}

fn unique_tool_name(base: &str, index: usize, used: &mut HashSet<String>) -> String {
    let sanitized = normalize_tool_name(base);
    let mut candidate = sanitized.clone();
    if candidate.is_empty() {
        candidate = format!("lg_tool_{index}");
    }
    if used.insert(candidate.clone()) {
        return candidate;
    }
    for suffix in 1..=10_000usize {
        let tail = format!("_{index}_{suffix}");
        let keep = MAX_TOOL_NAME_LEN.saturating_sub(tail.len());
        let prefix = sanitized.chars().take(keep).collect::<String>();
        let candidate = format!("{prefix}{tail}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    format!("lg_tool_{index}")
}

fn unique_generated_tool_name(
    base: &str,
    index: usize,
    used: &mut HashSet<String>,
    reserved: &HashSet<String>,
) -> String {
    let mut blocked = used.clone();
    blocked.extend(reserved.iter().cloned());
    let generated = unique_tool_name(base, index, &mut blocked);
    used.insert(generated.clone());
    generated
}

fn normalize_tool_name(name: &str) -> String {
    let sanitized = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    truncate_tool_name(&sanitized)
}

fn truncate_tool_name(name: &str) -> String {
    name.chars().take(MAX_TOOL_NAME_LEN).collect()
}

fn convert_text_format(
    object: &Map<String, Value>,
    chat: &mut Map<String, Value>,
    context: &mut ConversionContext,
) {
    let Some(format) = object
        .get("text")
        .and_then(|text| text.get("format"))
        .and_then(Value::as_object)
    else {
        return;
    };
    match format.get("type").and_then(Value::as_str) {
        Some("json_object") => {
            chat.insert(
                "response_format".to_string(),
                json!({ "type": "json_object" }),
            );
        }
        Some("json_schema") => {
            let mut schema = format.clone();
            schema.remove("type");
            chat.insert(
                "response_format".to_string(),
                json!({ "type": "json_schema", "json_schema": schema }),
            );
        }
        Some("text") | None => {}
        Some(_) => context.warn("dropped_unknown_text_format"),
    }
}

fn convert_tool_choice(
    object: &Map<String, Value>,
    chat: &mut Map<String, Value>,
    context: &ConversionContext,
    warnings: &mut Vec<String>,
) {
    let Some(choice) = object.get("tool_choice") else {
        return;
    };
    if choice.is_string() {
        chat.insert("tool_choice".to_string(), choice.clone());
        return;
    }
    let Some(choice_object) = choice.as_object() else {
        push_warning(warnings, "dropped_unknown_tool_choice");
        return;
    };
    if choice_object.get("type").and_then(Value::as_str) == Some("allowed_tools") {
        push_warning(warnings, "dropped_allowed_tools_choice");
        chat.insert(
            "tool_choice".to_string(),
            Value::String("required".to_string()),
        );
        return;
    }
    let Some(name) = choice_object.get("name").and_then(Value::as_str) else {
        push_warning(warnings, "dropped_unknown_tool_choice");
        return;
    };
    chat.insert(
        "tool_choice".to_string(),
        json!({
            "type": "function",
            "function": { "name": context.response_tool_name(name) },
        }),
    );
}

fn record_unsupported_fields(object: &Map<String, Value>, context: &mut ConversionContext) {
    for (field, code) in [
        ("store", "dropped_store"),
        ("background", "dropped_background"),
        ("conversation", "dropped_conversation"),
        ("include", "dropped_include"),
        ("truncation", "dropped_truncation"),
    ] {
        if object.get(field).is_some_and(|value| match value {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Array(values) => !values.is_empty(),
            Value::String(value) => !value.is_empty(),
            _ => true,
        }) {
            context.warn(code);
        }
    }
}

fn push_warning(warnings: &mut Vec<String>, code: &str) {
    if !warnings.iter().any(|warning| warning == code) {
        warnings.push(code.to_string());
    }
}

pub fn chat_response_to_responses(
    body: &[u8],
    context: &ConversionContext,
) -> Result<Bytes, String> {
    let chat = serde_json::from_slice::<Value>(body)
        .map_err(|error| format!("invalid Chat Completions response: {error}"))?;
    if let Some(error) = chat.get("error").filter(|error| !error.is_null()) {
        return Err(format!("upstream Chat Completions error: {error}"));
    }
    let choice = chat
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| "Chat Completions response has no choice".to_string())?;
    let message = choice
        .get("message")
        .ok_or_else(|| "Chat Completions response has no message".to_string())?;
    let response_id = response_id(chat.get("id").and_then(Value::as_str));
    let mut output = Vec::new();
    if message
        .get("content")
        .is_some_and(|content| !content.is_null())
    {
        output.push(response_message_item(message, &response_id));
    }
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (index, tool_call) in tool_calls.iter().enumerate() {
            output.push(response_tool_item(tool_call, index, context));
        }
    }
    let finish_reason = choice.get("finish_reason").and_then(Value::as_str);
    let incomplete_details =
        incomplete_reason(finish_reason).map(|reason| json!({"reason":reason}));
    if incomplete_details.is_some() {
        for item in &mut output {
            item["status"] = json!("incomplete");
        }
    }
    let response = json!({
        "id": response_id,
        "object": "response",
        "created_at": chat.get("created").and_then(Value::as_i64).unwrap_or(0),
        "status": if incomplete_details.is_some() { "incomplete" } else { "completed" },
        "completed_at": chat.get("created").and_then(Value::as_i64),
        "error": Value::Null,
        "incomplete_details": incomplete_details,
        "instructions": Value::Null,
        "max_output_tokens": Value::Null,
        "model": chat.get("model").cloned().unwrap_or(Value::Null),
        "service_tier": chat.get("service_tier").cloned().unwrap_or(Value::Null),
        "output": output,
        "parallel_tool_calls": true,
        "previous_response_id": Value::Null,
        "reasoning": { "effort": Value::Null, "summary": Value::Null },
        "store": false,
        "temperature": Value::Null,
        "text": { "format": { "type": "text" } },
        "tool_choice": "auto",
        "tools": [],
        "top_p": Value::Null,
        "truncation": "disabled",
        "usage": chat.get("usage").map(chat_usage_to_responses).unwrap_or(Value::Null),
        "user": Value::Null,
        "metadata": {},
    });
    serde_json::to_vec(&response)
        .map(Bytes::from)
        .map_err(|error| format!("failed to encode Responses response: {error}"))
}

fn response_message_item(message: &Value, response_id: &str) -> Value {
    let content = match message.get("content") {
        Some(Value::String(text)) => vec![json!({
            "type": "output_text", "text": text, "annotations": [], "logprobs": [],
        })],
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())?;
                Some(json!({
                    "type": "output_text", "text": text, "annotations": [], "logprobs": [],
                }))
            })
            .collect(),
        _ => Vec::new(),
    };
    json!({
        "id": format!("msg_{}", short_hash(response_id.as_bytes())),
        "type": "message",
        "status": "completed",
        "role": "assistant",
        "content": content,
    })
}

fn response_tool_item(tool_call: &Value, index: usize, context: &ConversionContext) -> Value {
    let call_id = tool_call
        .get("id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("call_{}", short_hash(index.to_string().as_bytes())));
    let name = tool_call
        .pointer("/function/name")
        .and_then(Value::as_str)
        .unwrap_or("unknown_tool");
    let arguments = tool_call
        .pointer("/function/arguments")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    match context.tool_by_chat_name.get(name) {
        Some(ToolKind::Custom { name }) => json!({
            "id": format!("ctc_{}", short_hash(call_id.as_bytes())),
            "type": "custom_tool_call",
            "status": "completed",
            "call_id": call_id,
            "name": name,
            "input": custom_input(arguments),
        }),
        Some(ToolKind::Namespace { namespace, name }) => json!({
            "id": format!("fc_{}", short_hash(call_id.as_bytes())),
            "type": "function_call",
            "status": "completed",
            "call_id": call_id,
            "name": format!("{namespace}.{name}"),
            "arguments": arguments,
        }),
        Some(ToolKind::Function { name }) => function_call_item(&call_id, name, arguments),
        None => function_call_item(&call_id, name, arguments),
    }
}

fn function_call_item(call_id: &str, name: &str, arguments: &str) -> Value {
    json!({
        "id": format!("fc_{}", short_hash(call_id.as_bytes())),
        "type": "function_call",
        "status": "completed",
        "call_id": call_id,
        "name": name,
        "arguments": arguments,
    })
}

fn custom_input(arguments: &str) -> String {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|value| {
            value
                .get("input")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| arguments.to_string())
}

fn chat_usage_to_responses(usage: &Value) -> Value {
    let input_tokens = usage
        .get("prompt_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output_tokens = usage
        .get("completion_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cached_tokens = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_i64)
        .or_else(|| usage.get("cached_tokens").and_then(Value::as_i64))
        .unwrap_or(0);
    let cache_creation_tokens = usage
        .pointer("/prompt_tokens_details/cache_creation_tokens")
        .and_then(Value::as_i64)
        .or_else(|| usage.get("cache_creation_tokens").and_then(Value::as_i64))
        .or_else(|| usage.get("cached_creation_tokens").and_then(Value::as_i64))
        .unwrap_or(0);
    let reasoning_tokens = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    json!({
        "input_tokens": input_tokens,
        "input_tokens_details": {
            "cached_tokens": cached_tokens,
            "cache_creation_tokens": cache_creation_tokens,
        },
        "output_tokens": output_tokens,
        "output_tokens_details": { "reasoning_tokens": reasoning_tokens },
        "total_tokens": usage
            .get("total_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(input_tokens.saturating_add(output_tokens)),
    })
}

fn response_id(chat_id: Option<&str>) -> String {
    match chat_id {
        Some(id) if id.starts_with("resp_") => id.to_string(),
        Some(id) => format!("resp_{}", short_hash(id.as_bytes())),
        None => format!("resp_{}", short_hash(b"missing-response-id")),
    }
}

fn short_hash(value: &[u8]) -> String {
    let hash = blake3::hash(value);
    hex::encode(&hash.as_bytes()[..12])
}

fn incomplete_reason(finish_reason: Option<&str>) -> Option<&'static str> {
    match finish_reason {
        Some("length") => Some("max_output_tokens"),
        Some("content_filter") => Some("content_filter"),
        _ => None,
    }
}

#[derive(Default)]
struct SseDecoder {
    buffer: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    event_bytes: usize,
}

impl SseDecoder {
    fn push_line(&mut self, fragment: &[u8], max_bytes: usize) -> Result<Option<SseEvent>, String> {
        if self
            .event_bytes
            .saturating_add(self.buffer.len())
            .saturating_add(fragment.len())
            > max_bytes
        {
            return Err(format!("SSE conversion buffer exceeded {max_bytes} bytes"));
        }
        let Some(line) = fragment.strip_suffix(b"\n") else {
            self.buffer.extend_from_slice(fragment);
            return Ok(None);
        };
        let mut buffer = std::mem::take(&mut self.buffer);
        let line = if buffer.is_empty() {
            line
        } else {
            buffer.extend_from_slice(line);
            &buffer
        };
        let event = self.process_line(line.strip_suffix(b"\r").unwrap_or(line));
        buffer.clear();
        if buffer.capacity() > 32 * 1024 {
            buffer.shrink_to(8 * 1024);
        }
        self.buffer = buffer;
        Ok(event)
    }

    fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            events.extend(self.process_line(&line));
        }
        events.extend(self.dispatch());
        events
    }

    fn process_line(&mut self, line: &[u8]) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.first() == Some(&b':') {
            return None;
        }
        let (field, value) =
            line.iter()
                .position(|byte| *byte == b':')
                .map_or((line, &[][..]), |position| {
                    let field = &line[..position];
                    let value = &line[position + 1..];
                    (field, value.strip_prefix(b" ").unwrap_or(value))
                });
        match field {
            b"event" => self.event_name = Some(String::from_utf8_lossy(value).into_owned()),
            b"data" => {
                self.event_bytes += line.len() + 1;
                self.data_lines
                    .push(String::from_utf8_lossy(value).into_owned());
            }
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        if self.data_lines.is_empty() && self.event_name.is_none() {
            return None;
        }
        let event = SseEvent {
            event_name: self.event_name.take(),
            data: self.data_lines.join("\n"),
        };
        self.data_lines.clear();
        if self.data_lines.capacity() > 64 {
            self.data_lines.shrink_to(16);
        }
        self.event_bytes = 0;
        Some(event)
    }
}

struct SseEvent {
    event_name: Option<String>,
    data: String,
}

#[derive(Clone, Debug)]
struct StreamToolCall {
    call_id: String,
    name: String,
    arguments: String,
    output_index: usize,
    emitted: bool,
    emitted_arguments_len: usize,
}

pub struct ChatSseToResponses {
    decoder: SseDecoder,
    context: ConversionContext,
    max_bytes: usize,
    response_id: String,
    model: Value,
    created_at: i64,
    created: bool,
    sequence: i64,
    output: Vec<Value>,
    message_index: Option<usize>,
    message_id: String,
    text: String,
    text_started: bool,
    tools: HashMap<usize, StreamToolCall>,
    tool_order: Vec<usize>,
    usage: Value,
    service_tier: Option<String>,
    finish_reason: Option<String>,
    terminal: bool,
    retained_output_bytes: usize,
}

impl ChatSseToResponses {
    pub fn new(context: ConversionContext, max_bytes: usize) -> Self {
        Self {
            decoder: SseDecoder::default(),
            context,
            max_bytes: max_bytes.max(1024),
            response_id: response_id(None),
            model: Value::Null,
            created_at: 0,
            created: false,
            sequence: 0,
            output: Vec::new(),
            message_index: None,
            message_id: format!("msg_{}", short_hash(b"stream-message")),
            text: String::new(),
            text_started: false,
            tools: HashMap::new(),
            tool_order: Vec::new(),
            usage: Value::Null,
            service_tier: None,
            finish_reason: None,
            terminal: false,
            retained_output_bytes: 0,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Bytes> {
        if self.terminal {
            return Vec::new();
        }
        let mut output = Vec::new();
        for fragment in bytes.split_inclusive(|byte| *byte == b'\n') {
            match self.decoder.push_line(fragment, self.max_bytes) {
                Ok(Some(event)) => output.extend(self.process_event(event)),
                Ok(None) => {}
                Err(error) => output.extend(self.fail(&error)),
            }
            if self.terminal {
                break;
            }
        }
        output
    }

    pub fn finish(&mut self) -> Vec<Bytes> {
        if self.terminal {
            return Vec::new();
        }
        let events = self.decoder.finish();
        let mut output: Vec<_> = events
            .into_iter()
            .flat_map(|event| self.process_event(event))
            .collect();
        if !self.terminal {
            output.extend(self.fail("upstream Chat Completions stream ended before [DONE]"));
        }
        output
    }

    pub fn fail_stream(&mut self, message: &str) -> Vec<Bytes> {
        self.fail(message)
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn process_event(&mut self, event: SseEvent) -> Vec<Bytes> {
        if self.terminal {
            return Vec::new();
        }
        if event
            .event_name
            .as_deref()
            .is_some_and(|name| name == "error" || name.ends_with(".error"))
        {
            return self.fail(&event.data);
        }
        if event.data.trim() == "[DONE]" {
            if !self.created {
                return self.fail("upstream Chat Completions stream contained no completion chunk");
            }
            return self.complete();
        }
        if event.data.is_empty() {
            return Vec::new();
        }
        let value = match serde_json::from_str::<Value>(&event.data) {
            Ok(value) => value,
            Err(_) => {
                return self.fail("invalid JSON in upstream Chat Completions stream");
            }
        };
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            return self.fail(&error.to_string());
        }
        self.process_chunk(&value)
    }

    fn process_chunk(&mut self, chunk: &Value) -> Vec<Bytes> {
        if let Some(tier) = crate::response_events::service_tier(chunk) {
            self.service_tier = Some(tier);
        }
        let mut events = Vec::new();
        if !self.created {
            if let Some(id) = chunk.get("id").and_then(Value::as_str) {
                self.response_id = response_id(Some(id));
                self.message_id = format!("msg_{}", short_hash(self.response_id.as_bytes()));
            }
            self.model = chunk.get("model").cloned().unwrap_or(Value::Null);
            self.created_at = chunk.get("created").and_then(Value::as_i64).unwrap_or(0);
            events.extend(self.start_events());
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = chat_usage_to_responses(usage);
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return events;
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_string());
        }
        let Some(delta) = choice.get("delta").and_then(Value::as_object) else {
            return events;
        };
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            events.extend(self.append_text(content));
        }
        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tool_call in tool_calls {
                if self.terminal {
                    break;
                }
                events.extend(self.append_tool_delta(tool_call));
            }
        }
        events
    }

    fn start_events(&mut self) -> Vec<Bytes> {
        self.created = true;
        let response = self.response_snapshot("in_progress");
        vec![
            self.event("response.created", json!({
                "type": "response.created", "response": response,
            })),
            self.event("response.in_progress", json!({
                "type": "response.in_progress", "response": self.response_snapshot("in_progress"),
            })),
        ]
    }

    fn ensure_message(&mut self) -> Vec<Bytes> {
        if self.message_index.is_some() {
            return Vec::new();
        }
        let output_index = self.output.len();
        self.message_index = Some(output_index);
        let item = json!({
            "id": self.message_id,
            "type": "message",
            "status": "in_progress",
            "role": "assistant",
            "content": [],
        });
        self.output.push(item.clone());
        vec![self.event(
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": output_index,
                "item": item,
            }),
        )]
    }

    fn append_text(&mut self, delta: &str) -> Vec<Bytes> {
        self.retained_output_bytes = self.retained_output_bytes.saturating_add(delta.len());
        if self.retained_output_bytes > self.max_bytes {
            return self.fail("converted text and tools exceeded the output buffer limit");
        }
        let mut events = self.ensure_message();
        let output_index = self.message_index.unwrap_or(0);
        if !self.text_started {
            self.text_started = true;
            events.push(self.event("response.content_part.added", json!({
                "type": "response.content_part.added",
                "item_id": self.message_id,
                "output_index": output_index,
                "content_index": 0,
                "part": { "type": "output_text", "text": "", "annotations": [], "logprobs": [] },
            })));
        }
        self.text.push_str(delta);
        events.push(self.event(
            "response.output_text.delta",
            json!({
                "type": "response.output_text.delta",
                "item_id": self.message_id,
                "output_index": output_index,
                "content_index": 0,
                "delta": delta,
                "logprobs": [],
            }),
        ));
        events
    }

    fn append_tool_delta(&mut self, delta: &Value) -> Vec<Bytes> {
        let index = delta.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let call_id_delta = delta.get("id").and_then(Value::as_str).unwrap_or("");
        let name_delta = delta
            .pointer("/function/name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let arguments_delta = delta
            .pointer("/function/arguments")
            .and_then(Value::as_str)
            .unwrap_or("");
        let new_tool = !self.tools.contains_key(&index);
        self.retained_output_bytes = self
            .retained_output_bytes
            .saturating_add(call_id_delta.len() + name_delta.len() + arguments_delta.len());
        if new_tool {
            self.retained_output_bytes = self
                .retained_output_bytes
                .saturating_add(std::mem::size_of::<StreamToolCall>());
        }
        if self.retained_output_bytes > self.max_bytes {
            return self.fail("converted text and tools exceeded the output buffer limit");
        }
        if new_tool {
            self.tool_order.push(index);
            self.tools.insert(
                index,
                StreamToolCall {
                    call_id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                    output_index: 0,
                    emitted: false,
                    emitted_arguments_len: 0,
                },
            );
        }
        let Some(tool) = self.tools.get_mut(&index) else {
            return Vec::new();
        };
        if !tool.emitted {
            tool.call_id.push_str(call_id_delta);
            tool.name.push_str(name_delta);
        } else if (!call_id_delta.is_empty() && call_id_delta != tool.call_id)
            || (!name_delta.is_empty() && name_delta != tool.name)
        {
            return self.fail("upstream changed tool identity after emitting arguments");
        }
        tool.arguments.push_str(arguments_delta);
        self.emit_tool(index, false)
    }

    fn emit_tool(&mut self, index: usize, force: bool) -> Vec<Bytes> {
        let Some(mut tool) = self.tools.remove(&index) else {
            return Vec::new();
        };
        if force {
            if tool.call_id.is_empty() {
                tool.call_id = format!(
                    "call_{}",
                    short_hash(format!("{}:{index}", self.response_id).as_bytes())
                );
            }
            if tool.name.is_empty() {
                tool.name = format!("unknown_tool_{index}");
            }
        }
        if tool.name.is_empty() || tool.call_id.is_empty() || (!force && tool.arguments.is_empty())
        {
            self.tools.insert(index, tool);
            return Vec::new();
        }
        let mut events = Vec::new();
        if !tool.emitted {
            tool.emitted = true;
            let mut item = response_tool_item(
                &json!({
                    "id": tool.call_id,
                    "function": { "name": tool.name, "arguments": "" },
                }),
                index,
                &self.context,
            );
            if let Some(item) = item.as_object_mut() {
                item.insert(
                    "status".to_string(),
                    Value::String("in_progress".to_string()),
                );
            }
            tool.output_index = self.output.len();
            self.output.push(item.clone());
            events.push(self.event(
                "response.output_item.added",
                json!({
                    "type": "response.output_item.added",
                    "output_index": tool.output_index,
                    "item": item,
                }),
            ));
        }
        let item = &self.output[tool.output_index];
        let is_custom = item["type"] == "custom_tool_call";
        if !is_custom && tool.arguments.len() > tool.emitted_arguments_len {
            let delta = tool.arguments[tool.emitted_arguments_len..].to_string();
            tool.emitted_arguments_len = tool.arguments.len();
            events.push(self.event(
                "response.function_call_arguments.delta",
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": item["id"],
                    "output_index": tool.output_index,
                    "delta": delta,
                }),
            ));
        }
        self.tools.insert(index, tool);
        events
    }

    fn complete(&mut self) -> Vec<Bytes> {
        if self.terminal {
            return Vec::new();
        }
        let mut events = Vec::new();
        let incomplete = incomplete_reason(self.finish_reason.as_deref()).is_some();
        let status = if incomplete {
            "incomplete"
        } else {
            "completed"
        };
        let tool_order = self.tool_order.clone();
        for index in tool_order {
            events.extend(self.emit_tool(index, true));
        }
        if let Some(output_index) = self.message_index {
            if self.text_started {
                events.push(self.event(
                    "response.output_text.done",
                    json!({
                        "type": "response.output_text.done",
                        "item_id": self.message_id,
                        "output_index": output_index,
                        "content_index": 0,
                        "text": self.text,
                        "logprobs": [],
                    }),
                ));
                events.push(self.event("response.content_part.done", json!({
                    "type": "response.content_part.done",
                    "item_id": self.message_id,
                    "output_index": output_index,
                    "content_index": 0,
                    "part": { "type": "output_text", "text": self.text, "annotations": [], "logprobs": [] },
                })));
            }
            let item = json!({
                "id": self.message_id,
                "type": "message",
                "status": status,
                "role": "assistant",
                "content": if self.text_started {
                    vec![json!({ "type": "output_text", "text": self.text, "annotations": [], "logprobs": [] })]
                } else { Vec::<Value>::new() },
            });
            if let Some(slot) = self.output.get_mut(output_index) {
                *slot = item.clone();
            }
            events.push(self.event(
                "response.output_item.done",
                json!({
                    "type": "response.output_item.done", "output_index": output_index, "item": item,
                }),
            ));
        }
        for index in self.tool_order.clone() {
            let Some(tool) = self.tools.get(&index).cloned() else {
                continue;
            };
            let mut item = response_tool_item(
                &json!({
                    "id": tool.call_id,
                    "function": { "name": tool.name, "arguments": tool.arguments },
                }),
                index,
                &self.context,
            );
            item["status"] = json!(status);
            if let Some(slot) = self.output.get_mut(tool.output_index) {
                *slot = item.clone();
            }
            let is_custom = item.get("type").and_then(Value::as_str) == Some("custom_tool_call");
            if is_custom
                && item["input"]
                    .as_str()
                    .is_some_and(|input| !input.is_empty())
            {
                events.push(self.event(
                    "response.custom_tool_call_input.delta",
                    json!({
                        "type": "response.custom_tool_call_input.delta", "item_id": item["id"],
                        "output_index": tool.output_index, "delta": item["input"],
                    }),
                ));
            }
            let done_type = if is_custom {
                "response.custom_tool_call_input.done"
            } else {
                "response.function_call_arguments.done"
            };
            events.push(self.event(
                done_type,
                json!({
                    "type": done_type,
                    "item_id": item.get("id"),
                    "output_index": tool.output_index,
                    if is_custom { "input" } else { "arguments" }:
                        if is_custom { item.get("input") } else { item.get("arguments") },
                }),
            ));
            events.push(self.event("response.output_item.done", json!({
                "type": "response.output_item.done", "output_index": tool.output_index, "item": item,
            })));
        }
        self.terminal = true;
        let event_type = if incomplete {
            "response.incomplete"
        } else {
            "response.completed"
        };
        events.push(self.event(
            event_type,
            json!({
                "type": event_type, "response": self.response_snapshot(status),
            }),
        ));
        events
    }

    fn fail(&mut self, message: &str) -> Vec<Bytes> {
        if self.terminal {
            return Vec::new();
        }
        let mut events = if self.created {
            Vec::new()
        } else {
            self.start_events()
        };
        let mut response = self.response_snapshot("failed");
        response["error"] = json!({"code": "server_error", "message": message});
        response["incomplete_details"] = Value::Null;
        if let Some(index) = self.message_index {
            response["output"][index]["status"] = json!("incomplete");
            response["output"][index]["content"] =
                json!([{"type":"output_text","text":self.text,"annotations":[],"logprobs":[]}]);
        }
        for tool in self.tools.values().filter(|tool| tool.emitted) {
            let item = &mut response["output"][tool.output_index];
            item["status"] = json!("incomplete");
            if item["type"] == "function_call" {
                item["arguments"] = json!(tool.arguments);
            }
        }
        self.terminal = true;
        events.push(self.event(
            "response.failed",
            json!({
                "type": "response.failed",
                "response": response,
            }),
        ));
        events
    }

    fn response_snapshot(&self, status: &str) -> Value {
        json!({
            "id": self.response_id,
            "object": "response",
            "created_at": self.created_at,
            "status": status,
            "error": Value::Null,
            "incomplete_details": incomplete_reason(self.finish_reason.as_deref()).map(|reason| json!({"reason":reason})),
            "model": self.model,
            "output": self.output,
            "parallel_tool_calls": true,
            "usage": self.usage,
            "service_tier": self.service_tier,
            "metadata": {},
        })
    }

    fn event(&mut self, event_name: &str, mut value: Value) -> Bytes {
        if let Some(object) = value.as_object_mut() {
            object.insert("sequence_number".to_string(), Value::from(self.sequence));
        }
        self.sequence = self.sequence.saturating_add(1);
        let data = serde_json::to_string(&value).unwrap_or_else(|_| {
            "{\"type\":\"error\",\"code\":\"conversion_encode_failed\"}".to_string()
        });
        Bytes::from(format!("event: {event_name}\ndata: {data}\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_conversion_preserves_order_and_adjacency() {
        let converted = responses_request_to_chat(
            br#"{
                "model":"codex",
                "instructions":"be precise",
                "input":[
                    {"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]},
                    {"type":"function_call","call_id":"call_1","name":"lookup","arguments":"{\"q\":1}"},
                    {"type":"custom_tool_call","call_id":"call_2","name":"shell","input":"pwd"},
                    {"type":"function_call_output","call_id":"call_1","output":"ok"},
                    {"type":"custom_tool_call_output","call_id":"call_2","output":"/tmp"}
                ],
                "tools":[
                    {"type":"function","name":"lookup","parameters":{"type":"object"}},
                    {"type":"custom","name":"shell"}
                ]
            }"#,
            "upstream-codex",
            None,
        )
        .expect("convert request");
        let chat: Value = serde_json::from_slice(&converted.body).expect("chat JSON");
        let messages = chat["messages"].as_array().expect("messages");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[2]["tool_calls"].as_array().map(Vec::len), Some(2));
        assert_eq!(messages[3]["tool_call_id"], "call_1");
        assert_eq!(messages[4]["tool_call_id"], "call_2");
    }

    #[test]
    fn request_conversion_maps_images_and_warns_for_files() {
        let converted = responses_request_to_chat(
            br#"{
                "model":"vision",
                "input":[{"type":"message","role":"user","content":[
                    {"type":"input_text","text":"inspect"},
                    {"type":"input_image","image_url":"https://example.test/a.png","detail":"high"},
                    {"type":"input_file","file_id":"file_1"}
                ]}]
            }"#,
            "vision",
            None,
        )
        .expect("convert request");
        let chat: Value = serde_json::from_slice(&converted.body).expect("chat JSON");
        assert_eq!(chat["messages"][0]["content"][1]["type"], "image_url");
        assert!(
            converted
                .context
                .warnings
                .contains(&"dropped_file_content".to_string())
        );
    }

    #[test]
    fn function_tool_name_remains_stable_without_collision() {
        let converted = responses_request_to_chat(
            br#"{
                "model":"codex",
                "input":"hello",
                "tools":[{"type":"function","name":"lookup","parameters":{"type":"object"}}]
            }"#,
            "codex",
            None,
        )
        .expect("convert request");
        let chat: Value = serde_json::from_slice(&converted.body).expect("chat JSON");

        assert_eq!(chat["tools"][0]["function"]["name"], "lookup");
    }

    #[test]
    fn generated_tool_name_avoids_later_reserved_function_name() {
        let converted = responses_request_to_chat(
            br#"{
                "model":"codex",
                "input":"hello",
                "tools":[
                    {"type":"custom","name":"shell"},
                    {"type":"function","name":"lg_custom_shell","parameters":{"type":"object"}}
                ]
            }"#,
            "codex",
            None,
        )
        .expect("convert request");
        let chat: Value = serde_json::from_slice(&converted.body).expect("chat JSON");
        let names = chat["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["function"]["name"].as_str().expect("tool name"))
            .collect::<Vec<_>>();

        assert_eq!(names, vec!["lg_custom_shell_0_1", "lg_custom_shell"]);
    }

    #[test]
    fn previous_response_id_is_rejected() {
        let error = responses_request_to_chat(
            br#"{"model":"x","previous_response_id":"resp_1","input":"hi"}"#,
            "x",
            None,
        )
        .expect_err("previous response must fail");
        assert!(error.contains("native Responses"));
    }

    #[test]
    fn non_stream_response_restores_custom_tool() {
        let converted = responses_request_to_chat(
            br#"{"model":"x","input":"hi","tools":[{"type":"custom","name":"shell"}]}"#,
            "x",
            None,
        )
        .expect("request");
        let chat_name = converted
            .context
            .chat_name_by_response_name
            .get("shell")
            .expect("mapped name");
        let body = serde_json::to_vec(&json!({
            "id":"chatcmpl_1",
            "created":1,
            "model":"x",
            "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{
                "id":"call_1","type":"function","function":{"name":chat_name,"arguments":"{\"input\":\"pwd\"}"}
            }]}}],
            "usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}
        }))
        .expect("chat response");
        let response = chat_response_to_responses(&body, &converted.context).expect("response");
        let response: Value = serde_json::from_slice(&response).expect("response JSON");
        assert_eq!(response["output"][0]["type"], "custom_tool_call");
        assert_eq!(response["output"][0]["name"], "shell");
        assert_eq!(response["output"][0]["input"], "pwd");
    }

    #[test]
    fn stream_decoder_handles_crlf_multiline_and_parallel_tools() {
        let context = ConversionContext::default();
        let mut stream = ChatSseToResponses::new(context, 64 * 1024);
        let first = b": keepalive\r\ndata: {\"id\":\"chatcmpl_1\",\"created\":1,\"model\":\"x\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"one\",\"arguments\":\"{\"}},{\"index\":1,\"function\":{\"arguments\":\"{\\\"x\\\":\"}}]},\"finish_reason\":null}]}\r\n\r\n";
        let split = first.len() / 2;
        assert!(stream.push(&first[..split]).is_empty());
        let mut output = stream.push(&first[split..]);
        output.extend(stream.push(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\"function\":{\"name\":\"two\",\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\r\n\r\ndata: [DONE]\r\n\r\n"));
        let joined = output
            .iter()
            .map(|chunk| String::from_utf8_lossy(chunk))
            .collect::<String>();
        assert!(joined.contains("response.created"));
        assert!(joined.contains("response.function_call_arguments.delta"));
        assert!(joined.contains("response.completed"));
        assert!(joined.contains("call_b"));
    }

    #[test]
    fn interrupted_stream_fails_without_completed() {
        let mut stream = ChatSseToResponses::new(ConversionContext::default(), 4096);
        let mut output = stream.push(
            b"data: {\"id\":\"chatcmpl_1\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        );
        output.extend(stream.finish());
        let joined = output
            .iter()
            .map(|chunk| String::from_utf8_lossy(chunk))
            .collect::<String>();
        assert!(joined.contains("response.failed"));
        assert!(!joined.contains("event: response.completed"));
    }

    fn event_values(frames: Vec<Bytes>) -> Vec<Value> {
        frames
            .into_iter()
            .map(|frame| {
                let text = std::str::from_utf8(&frame).unwrap();
                let (event, data) = text.trim_end().split_once("\ndata: ").unwrap();
                let value: Value = serde_json::from_str(data).unwrap();
                assert_eq!(event.strip_prefix("event: ").unwrap(), value["type"]);
                value
            })
            .collect()
    }

    #[test]
    fn truncated_tool_call_is_incomplete_not_a_success_or_bad_gateway() {
        for (finish, reason) in [
            ("length", "max_output_tokens"),
            ("content_filter", "content_filter"),
        ] {
            let chunk = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1",
                "function":{"name":"lookup","arguments":"{\"recap\": \""}}]}, "finish_reason":finish}]});
            let mut stream = ChatSseToResponses::new(ConversionContext::default(), 4096);
            let events =
                event_values(stream.push(format!("data: {chunk}\n\ndata: [DONE]\n\n").as_bytes()));
            let terminal = events.last().unwrap();
            assert_eq!(terminal["type"], "response.incomplete");
            assert_eq!(terminal["response"]["output"][0]["status"], "incomplete");
            assert_eq!(terminal["response"]["incomplete_details"]["reason"], reason);
            let (status, _, detail) = crate::response_events::terminal_status(terminal);
            assert_eq!(status, hyper::StatusCode::OK);
            assert_eq!(detail.as_deref(), Some(reason));
        }
    }

    #[test]
    fn stream_limit_bounds_live_state_instead_of_total_wire_bytes() {
        let small_event = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n";
        let many_events = small_event.repeat(100);
        let mut stream = ChatSseToResponses::new(ConversionContext::default(), 1024);
        let events = event_values(stream.push(format!("{many_events}data: [DONE]\n\n").as_bytes()));
        let response = &events.last().unwrap()["response"];
        assert_eq!(response["status"], "completed");
        assert_eq!(response["output"][0]["content"][0]["text"], "x".repeat(100));

        let mut stream = ChatSseToResponses::new(ConversionContext::default(), 1024);
        let events = event_values(stream.push(small_event.repeat(1025).as_bytes()));
        assert_eq!(events.last().unwrap()["type"], "response.failed");
        let mut stream = ChatSseToResponses::new(ConversionContext::default(), 1024);
        let events = event_values(stream.push("data: x\n".repeat(200).as_bytes()));
        assert_eq!(events.last().unwrap()["type"], "response.failed");
    }

    #[test]
    fn malformed_chunk_fails_once_and_ignores_trailing_frames() {
        let mut stream = ChatSseToResponses::new(ConversionContext::default(), 4096);
        let events = event_values(stream.push(b"data: {bad\n\ndata: [DONE]\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n"));
        let types: Vec<_> = events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            [
                "response.created",
                "response.in_progress",
                "response.failed"
            ]
        );
        assert!(stream.finish().is_empty());
    }

    #[test]
    fn custom_tool_deltas_reconstruct_the_decoded_input() {
        let request = responses_request_to_chat(
            br#"{"input":"hi","tools":[{"type":"custom","name":"shell"}]}"#,
            "model",
            None,
        )
        .unwrap();
        let name = request.context.response_tool_name("shell");
        let input = "echo \"hi\"\n中文";
        let wrapper = json!({"input":input}).to_string();
        let (first, second) = wrapper.split_at(8);
        let mut stream = ChatSseToResponses::new(request.context, 4096);
        let mut frames = Vec::new();
        for delta in [
            json!({"index":0,"id":"call_1","function":{"name":name,"arguments":first}}),
            json!({"index":0,"function":{"arguments":second}}),
        ] {
            let chunk = json!({"choices":[{"delta":{"tool_calls":[delta]}}]});
            frames.extend(stream.push(format!("data: {chunk}\n\n").as_bytes()));
        }
        frames.extend(stream.push(b"data: [DONE]\n\n"));
        let events = event_values(frames);
        let mut combined = String::new();
        for (seq, event) in events.iter().enumerate() {
            assert_eq!(event["sequence_number"], seq);
            if event["type"] == "response.custom_tool_call_input.delta" {
                combined.push_str(event["delta"].as_str().unwrap());
            }
        }
        assert_eq!(combined, input);
        assert_eq!(
            events.last().unwrap()["response"]["output"][0]["input"],
            input
        );
    }
}
