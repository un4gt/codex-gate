//! Gateway authorization comes first. Local metadata and preferences only shape the picker.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::client::{BootstrapInfo, BootstrapModel, CodexCatalog, FaroClient};
use crate::config::read_preferences;
use crate::error::{CliError, CliResult};
use crate::runner::EphemeralDir;

/// Older menus could persist "none" when Astra had no advertised efforts.
pub fn has_invalid_astra_effort(config: &toml_edit::DocumentMut, requested: Option<&str>) -> bool {
    let selected = requested.or_else(|| config.get("model")?.as_str());
    selected == Some("gpt-6.3-astra")
        && config
            .get("model_reasoning_effort")
            .and_then(|v| v.as_str())
            == Some("none")
}

fn bundled_models(program: &Path) -> CliResult<Vec<Value>> {
    let home = EphemeralDir::create("codex-probe")?;
    let output = Command::new(program)
        .args(["debug", "models", "--bundled"])
        .current_dir(home.path())
        .env("CODEX_HOME", home.path())
        .env_remove("FARO_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .output()?;
    if !output.status.success() {
        return Err(CliError::new("Codex did not return its bundled models"));
    }
    Ok(serde_json::from_slice::<CodexCatalog>(&output.stdout)?.models)
}

pub fn prepare(
    base_v1: &str,
    api_key: &str,
    bootstrap: &BootstrapInfo,
    program: Option<&Path>,
) -> CliResult<Option<Vec<u8>>> {
    let preferences = read_preferences("codex")?;
    let local = program
        .and_then(|path| bundled_models(path).ok())
        .unwrap_or_default();
    if local.is_empty() && preferences.is_empty() {
        return Ok(None);
    }
    let version = program.and_then(crate::doctor::probe_version);
    let version = version
        .as_deref()
        .and_then(|s| s.split_whitespace().last())
        .unwrap_or("unknown");
    let gateway = match FaroClient::new(5).fetch_codex_models(base_v1, api_key, version) {
        Ok(catalog) => catalog.models,
        Err(err)
            if preferences.is_empty()
                && !err.message.contains("HTTP 401")
                && !err.message.contains("HTTP 403") =>
        {
            eprintln!("Warning: {err}. Falling back to Codex provider discovery.");
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let models = merge(&bootstrap.models, gateway, local, &preferences)?;
    Ok(Some(serde_json::to_vec(&CodexCatalog { models })?))
}

fn merge(
    bootstrap: &[BootstrapModel],
    gateway: Vec<Value>,
    local: Vec<Value>,
    preferences: &[String],
) -> CliResult<Vec<Value>> {
    let authorized: HashMap<_, _> = bootstrap
        .iter()
        .filter(|model| model.protocols.iter().any(|p| p == "responses"))
        .map(|model| (model.id.as_str(), model))
        .collect();
    let mut bundled: HashMap<_, _> = local
        .into_iter()
        .filter_map(|model| {
            let slug = model["slug"].as_str()?.to_owned();
            Some((slug, model))
        })
        .collect();
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for mut model in gateway {
        let Some(slug) = model["slug"].as_str().map(str::to_owned) else {
            continue;
        };
        let Some(info) = authorized.get(slug.as_str()) else {
            continue;
        };
        if !seen.insert(slug.clone()) || model["supported_in_api"] == false {
            continue;
        }
        // A newer gateway can recognize a model the installed Codex doesn't know yet.
        let mut rank = if model["context_window"].is_number() {
            model["priority"].as_u64().unwrap_or(u64::MAX)
        } else {
            u64::MAX
        };
        // Keep the gateway's metadata for aliases, bridges and ambiguous routes.
        if !info.is_route_rule
            && model["faro_allow_local_metadata"] != false
            && let Some(mut native) = bundled.remove(&slug)
        {
            rank = native["priority"].as_u64().unwrap_or(u64::MAX);
            if model["visibility"] == "hide" {
                native["visibility"] = json!("hide");
            }
            native["supported_in_api"] = json!(true);
            adapt_efforts(&mut native, &model);
            model = native;
        }
        if !preferences.is_empty() {
            if let Some(index) = preferences.iter().position(|id| id == &slug) {
                rank = index as u64;
            } else {
                // Explicit --model can still use the authorized model's metadata.
                model["visibility"] = json!("hide");
                rank = u64::MAX;
            }
        }
        rows.push((rank, model));
    }
    if !preferences.is_empty() && !rows.iter().any(|(_, model)| model["visibility"] == "list") {
        return Err(CliError::new(
            "none of your Codex picker models are visible and authorized. Check `faro models --protocol responses` or run `faro models codex --reset`",
        ));
    }
    rows.sort_by_key(|(rank, _)| *rank);
    Ok(rows
        .into_iter()
        .enumerate()
        .map(|(index, (_, mut model))| {
            model["priority"] = json!(index);
            model
        })
        .collect())
}

fn adapt_efforts(native: &mut Value, gateway: &Value) {
    let default = native["default_reasoning_level"].clone();
    let Some(levels) = native["supported_reasoning_levels"].as_array_mut() else {
        return;
    };
    let allowed = gateway["supported_reasoning_levels"].as_array();
    levels.retain(|level| {
        // Older gateways do not yet advertise Astra's API efforts.
        if gateway["slug"] == "gpt-6.3-astra"
            && !matches!(
                level["effort"].as_str(),
                Some("low" | "medium" | "high" | "xhigh" | "max")
            )
        {
            return false;
        }
        allowed.is_none_or(|list| {
            list.is_empty() || list.iter().any(|item| item["effort"] == level["effort"])
        })
    });
    if !levels.iter().any(|level| level["effort"] == default) {
        native["default_reasoning_level"] = levels
            .first()
            .map(|level| level["effort"].clone())
            .unwrap_or(Value::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn granted(name: &str) -> BootstrapModel {
        BootstrapModel {
            id: name.into(),
            protocols: vec!["responses".into()],
            is_route_rule: false,
        }
    }

    #[test]
    fn old_gateway_gets_native_astra_efforts_and_hidden_review() {
        let id = "gpt-6.3-astra";
        let review = "codex-auto-review";
        let models = merge(
            &[granted(id), granted(review)],
            vec![
                json!({"slug":review, "visibility":"list"}),
                json!({"slug":id, "visibility":"list", "supported_reasoning_levels":[]}),
            ],
            vec![
                json!({"slug":review, "visibility":"hide", "priority":43}),
                json!({"slug":id, "visibility":"list", "priority":1, "default_reasoning_level":"low",
                       "supported_reasoning_levels":[{"effort":"low"},{"effort":"max"},{"effort":"persistent"}]}),
            ],
            &[],
        ).unwrap();
        assert_eq!(models[0]["slug"], id);
        assert_eq!(models[0]["default_reasoning_level"], "low");
        assert_eq!(
            models[0]["supported_reasoning_levels"],
            json!([{"effort":"low"},{"effort":"max"}])
        );
        assert_eq!(models[1]["visibility"], "hide");
    }

    #[test]
    fn preferences_only_reorder_visible_authorized_responses_models() {
        let mut chat = granted("chat");
        chat.protocols = vec!["chat_completions".into()];
        let allowed = [granted("a"), granted("b"), granted("bridge"), chat];
        let gateway = vec![
            json!({"slug":"a","visibility":"list"}),
            json!({"slug":"b","visibility":"list"}),
            json!({"slug":"chat","visibility":"list"}),
            json!({"slug":"bridge","visibility":"list","faro_allow_local_metadata":false}),
            json!({"slug":"denied","visibility":"list"}),
        ];
        let native = vec![json!({"slug":"bridge","context_window":123})];
        assert!(merge(&allowed, gateway.clone(), vec![], &["denied".into()]).is_err());
        let models = merge(
            &allowed,
            gateway,
            native,
            &["bridge".into(), "denied".into(), "b".into(), "chat".into()],
        )
        .unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["slug"], "bridge");
        assert!(models[0].get("context_window").is_none());
        assert_eq!(models[1]["slug"], "b");
        assert_eq!(models[1]["priority"], 1);
        assert_eq!(models[2]["slug"], "a");
        assert_eq!(models[2]["visibility"], "hide");
    }
}
