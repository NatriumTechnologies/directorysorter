use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize)]
struct CompletionResponse {
    choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: MessageContent,
}

#[derive(Debug, Deserialize)]
struct MessageContent {
    content: Option<String>,
}

pub fn chat_json(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    system: &str,
    user: &str,
    is_openrouter: bool,
) -> Result<String> {
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(45))
        .build();

    let mut use_json_mode = true;
    let mut attempt = 0u32;

    loop {
        attempt += 1;
        let mut payload = json!({
            "model": model,
            "temperature": 0.1,
            "max_tokens": 350,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ]
        });
        if use_json_mode {
            payload["response_format"] = json!({ "type": "json_object" });
        }

        let mut req = agent.post(&url).set("Content-Type", "application/json");
        if let Some(key) = api_key {
            req = req.set("Authorization", &format!("Bearer {}", key));
        }
        if is_openrouter {
            req = req
                .set("HTTP-Referer", "https://github.com/NatriumTechnologies/directorysorter")
                .set("X-Title", "dirsort");
        }

        match req.send_json(payload) {
            Ok(resp) => {
                let parsed: CompletionResponse =
                    resp.into_json().context("Invalid OpenAI-compatible JSON response")?;
                let text = parsed
                    .choices
                    .into_iter()
                    .next()
                    .and_then(|c| c.message.content)
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    bail!("Model returned empty content");
                }
                return Ok(text);
            }
            Err(ureq::Error::Status(400, resp)) if use_json_mode => {
                // Some free models reject response_format: json_object; retry cleanly without it
                let _ = resp.into_string();
                use_json_mode = false;
                continue;
            }
            Err(ureq::Error::Status(code @ (429 | 502 | 503), resp)) if attempt < 3 => {
                let retry_secs = resp
                    .header("retry-after")
                    .and_then(|h| h.parse::<u64>().ok())
                    .unwrap_or(2 * attempt as u64)
                    .min(12);
                thread::sleep(Duration::from_secs(retry_secs));
                let _ = code;
                continue;
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                bail!("HTTP {} from {}: {}", code, url, body.chars().take(180).collect::<String>());
            }
            Err(e) => bail!("Transport error calling {}: {}", url, e),
        }
    }
}
