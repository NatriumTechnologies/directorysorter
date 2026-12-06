use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize)]
struct TagsResponse {
    models: Option<Vec<TagModel>>,
}

#[derive(Debug, Deserialize)]
struct TagModel {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    message: Option<ChatMessage>,
    response: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    content: String,
}

pub fn list_models(base_url: &str) -> Result<Vec<String>> {
    let url = format!("{}/api/tags", base_url.trim_end_matches('/'));
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(1200))
        .timeout_read(Duration::from_secs(3))
        .build();

    let resp: TagsResponse = agent.get(&url).call()?.into_json()?;
    Ok(resp
        .models
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.name)
        .collect())
}

/// Ranks locally installed Ollama models from smartest to oldest so we automatically
/// pick e.g. `qwen3:8b` or `qwen2.5-coder:7b` over legacy `llama3:8b`.
pub fn pick_smartest_model(models: &[String]) -> Option<String> {
    if models.is_empty() {
        return None;
    }
    let score = |name: &str| -> i32 {
        let lower = name.to_lowercase();
        let family_score = if lower.starts_with("qwen3-coder") {
            100
        } else if lower.starts_with("qwen3") {
            95
        } else if lower.starts_with("qwen2.5-coder") {
            90
        } else if lower.starts_with("qwen2.5") {
            85
        } else if lower.starts_with("gemma4") {
            84
        } else if lower.starts_with("gemma3") {
            80
        } else if lower.starts_with("deepseek-r1") || lower.starts_with("deepseek-v3") {
            78
        } else if lower.starts_with("gpt-oss") {
            76
        } else if lower.starts_with("llama4") {
            75
        } else if lower.starts_with("llama3.3") || lower.starts_with("llama3.2") || lower.starts_with("llama3.1") {
            70
        } else if lower.starts_with("phi4") || lower.starts_with("mistral") || lower.starts_with("codestral") {
            65
        } else if lower.starts_with("llama3") {
            55
        } else {
            40
        };
        // Avoid embedding-only models
        if lower.contains("embed") || lower.contains("nomic") || lower.contains("bge-") {
            return -100;
        }
        family_score
    };

    models
        .iter()
        .filter(|m| score(m) > 0)
        .max_by_key(|m| score(m))
        .cloned()
}

pub fn chat_json(base_url: &str, model: &str, system: &str, user: &str) -> Result<String> {
    let url = format!("{}/api/chat", base_url.trim_end_matches('/'));
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(90))
        .build();

    let body_with_think = json!({
        "model": model,
        "stream": false,
        "format": "json",
        "think": false,
        "options": {
            "temperature": 0.1,
            "num_predict": 320
        },
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ]
    });

    let resp = match agent.post(&url).send_json(body_with_think) {
        Ok(r) => r,
        Err(ureq::Error::Status(400, _)) => {
            // Older Ollama versions may not recognize `"think": false`; retry without it
            let body_compat = json!({
                "model": model,
                "stream": false,
                "format": "json",
                "options": {
                    "temperature": 0.1,
                    "num_predict": 320
                },
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": user }
                ]
            });
            agent
                .post(&url)
                .send_json(body_compat)
                .with_context(|| format!("Ollama request failed for model '{}'", model))?
        }
        Err(e) => bail!("Ollama error ({}): {}", model, e),
    };

    let parsed: ChatResponse = resp.into_json().context("Invalid JSON from Ollama")?;
    if let Some(msg) = parsed.message {
        return Ok(msg.content);
    }
    if let Some(r) = parsed.response {
        return Ok(r);
    }
    bail!("Empty Ollama response")
}
