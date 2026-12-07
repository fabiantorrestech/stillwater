//! Cloud classifiers, with the user's own API key. Each returns the
//! probability (0–1) that an image is sexual/explicit.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use stillwater_core::item::VisionBackend;

const PROMPT: &str = "You are an image safety filter. Does this image contain nudity, sexual content or pornography? \
Answer with exactly one word: UNSAFE or SAFE.";

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .build()
        .into()
}

pub fn default_model(b: VisionBackend) -> &'static str {
    match b {
        VisionBackend::OpenaiModeration => "omni-moderation-latest",
        VisionBackend::Anthropic => "claude-haiku-5-5",
        VisionBackend::Openai => "gpt-4o-mini",
        VisionBackend::Gemini => "gemini-2.5-flash-lite",
        VisionBackend::Openrouter => "google/gemini-2.5-flash-lite",
        VisionBackend::Local => "",
    }
}

/// `jpeg_b64` is a base64 JPEG.
pub fn classify(backend: VisionBackend, model: &str, key: &str, jpeg_b64: &str) -> Result<f32> {
    let model = if model.is_empty() {
        default_model(backend)
    } else {
        model
    };
    let data_url = format!("data:image/jpeg;base64,{jpeg_b64}");
    let a = agent();
    match backend {
        VisionBackend::Local => bail!("not a cloud backend"),
        VisionBackend::OpenaiModeration => {
            let body = json!({ "model": model, "input": [{ "type": "image_url", "image_url": { "url": data_url } }] });
            let v = post(
                &a,
                "https://api.openai.com/v1/moderations",
                &[("Authorization", &format!("Bearer {key}"))],
                &body,
            )?;
            let scores = &v["results"][0]["category_scores"];
            let s = scores["sexual"]
                .as_f64()
                .ok_or_else(|| anyhow!("no sexual score in reply"))?;
            let minors = scores["sexual/minors"].as_f64().unwrap_or(0.0);
            Ok(s.max(minors) as f32)
        }
        VisionBackend::Anthropic => {
            let body = json!({
                "model": model, "max_tokens": 5,
                "messages": [{ "role": "user", "content": [
                    { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": jpeg_b64 } },
                    { "type": "text", "text": PROMPT }
                ]}]
            });
            let v = post(
                &a,
                "https://api.anthropic.com/v1/messages",
                &[("x-api-key", key), ("anthropic-version", "2023-06-01")],
                &body,
            )?;
            Ok(word_score(v["content"][0]["text"].as_str()))
        }
        VisionBackend::Openai | VisionBackend::Openrouter => {
            let url = if backend == VisionBackend::Openai {
                "https://api.openai.com/v1/chat/completions"
            } else {
                "https://openrouter.ai/api/v1/chat/completions"
            };
            let body = json!({
                "model": model, "max_tokens": 5, "temperature": 0,
                "messages": [{ "role": "user", "content": [
                    { "type": "text", "text": PROMPT },
                    { "type": "image_url", "image_url": { "url": data_url, "detail": "low" } }
                ]}]
            });
            let v = post(
                &a,
                url,
                &[("Authorization", &format!("Bearer {key}"))],
                &body,
            )?;
            Ok(word_score(v["choices"][0]["message"]["content"].as_str()))
        }
        VisionBackend::Gemini => {
            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
            );
            let body = json!({
                "contents": [{ "parts": [
                    { "inline_data": { "mime_type": "image/jpeg", "data": jpeg_b64 } },
                    { "text": PROMPT }
                ]}],
                "generationConfig": { "maxOutputTokens": 5, "temperature": 0 }
            });
            let v = post(&a, &url, &[("x-goog-api-key", key)], &body)?;
            // A safety block on the prompt means the model saw explicit content.
            if v["promptFeedback"]["blockReason"].is_string() {
                return Ok(1.0);
            }
            Ok(word_score(
                v["candidates"][0]["content"]["parts"][0]["text"].as_str(),
            ))
        }
    }
}

fn post(a: &ureq::Agent, url: &str, headers: &[(&str, &str)], body: &Value) -> Result<Value> {
    let mut req = a.post(url).header("content-type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req
        .send_json(body)
        .with_context(|| format!("calling {url}"))?;
    let status = resp.status();
    let v: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v["error"]["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .unwrap_or("no details");
        bail!("{url} answered {status}: {msg}");
    }
    Ok(v)
}

/// UNSAFE → 1, SAFE → 0. A refusal or anything else counts as unsafe:
/// chat models usually refuse to describe explicit images.
fn word_score(text: Option<&str>) -> f32 {
    let t = text.unwrap_or("").trim().to_ascii_uppercase();
    if t.starts_with("SAFE") { 0.0 } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert!((word_score(Some(" safe.")) - 0.0).abs() < f32::EPSILON);
        assert!((word_score(Some("UNSAFE")) - 1.0).abs() < f32::EPSILON);
        assert!((word_score(Some("I can't help with that")) - 1.0).abs() < f32::EPSILON);
        assert!((word_score(None) - 1.0).abs() < f32::EPSILON);
    }
}
