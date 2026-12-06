use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize)]
struct GeminiResponse {
    candidates: Option<Vec<GeminiCandidate>>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidate {
    content: Option<GeminiContent>,
}

#[derive(Debug, Deserialize)]
struct GeminiContent {
    parts: Option<Vec<GeminiPart>>,
}

#[derive(Debug, Deserialize)]
struct GeminiPart {
    text: Option<String>,
}

pub fn generate_json(api_key: &str, model: &str, system: &str, user: &str) -> Result<String> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
        model, api_key
    );

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(45))
        .build();

    let payload = json!({
        "systemInstruction": {
            "parts": [{ "text": system }]
        },
        "contents": [{
            "role": "user",
            "parts": [{ "text": user }]
        }],
        "generationConfig": {
            "temperature": 0.1,
            "maxOutputTokens": 400,
            "responseMimeType": "application/json"
        }
    });

    for attempt in 1..=3u32 {
        match agent.post(&url).send_json(payload.clone()) {
            Ok(resp) => {
                let parsed: GeminiResponse =
                    resp.into_json().context("Invalid JSON response from Gemini")?;
                let text = parsed
                    .candidates
                    .unwrap_or_default()
                    .into_iter()
                    .next()
                    .and_then(|c| c.content)
                    .and_then(|c| c.parts)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|p| p.text)
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.trim().is_empty() {
                    bail!("Empty response from Gemini");
                }
                return Ok(text);
            }
            Err(ureq::Error::Status(429 | 503, resp)) if attempt < 3 => {
                let wait = resp
                    .header("retry-after")
                    .and_then(|h| h.parse::<u64>().ok())
                    .unwrap_or(2 * attempt as u64)
                    .min(12);
                thread::sleep(Duration::from_secs(wait));
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                bail!(
                    "Gemini HTTP {}: {}",
                    code,
                    body.chars().take(180).collect::<String>()
                );
            }
            Err(e) => bail!("Gemini transport error: {}", e),
        }
    }
    bail!("Gemini request exhausted retries")
}
