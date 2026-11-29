//! Every model call an avatar makes goes through Sothoth (the router's own routes, with a
//! service key when one is set): chat (streamed), speech, transcription and vision.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct Sothoth {
    pub base: String,
    key: Option<String>,
    http: reqwest::Client,
}

/// One piece of a streamed answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    Text(String),
    /// The tool calls the model made (sent once, at the end of the stream).
    Tools(Vec<ToolCall>),
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

impl std::fmt::Debug for Sothoth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sothoth")
            .field("base", &self.base)
            .field("key", &self.key.as_ref().map(|_| "***"))
            .finish()
    }
}

impl Sothoth {
    pub fn new(base: &str, key: Option<String>) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            key: key.filter(|k| !k.trim().is_empty()),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_nodelay(true)
                .build()
                .expect("http client"),
        }
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("x-abhoth-client", "nyarlathotep");
        if let Some(k) = &self.key {
            r = r.bearer_auth(k);
        }
        r
    }

    /// Stream a chat completion. Thinking is switched off (speed); the deltas arrive on the
    /// channel as they come.
    pub async fn chat(
        &self,
        model: &str,
        messages: &[Value],
        tools: &[Value],
        max_tokens: u32,
    ) -> mpsc::Receiver<Delta> {
        let (tx, rx) = mpsc::channel(256);
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": true,
            "max_tokens": max_tokens,
            "temperature": 0.4,
            "chat_template_kwargs": {"enable_thinking": false},
        });
        if !tools.is_empty() {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        let r = self
            .req(reqwest::Method::POST, "/v1/chat/completions")
            .timeout(Duration::from_secs(120))
            .json(&body)
            .send()
            .await;
        tokio::spawn(async move {
            let r = match r {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    let code = r.status();
                    let t = r.text().await.unwrap_or_default();
                    let _ = tx
                        .send(Delta::Error(format!(
                            "Sothoth answered {code}: {}",
                            t.chars().take(200).collect::<String>()
                        )))
                        .await;
                    return;
                }
                Err(e) => {
                    let _ = tx
                        .send(Delta::Error(format!("Sothoth: {}", e.without_url())))
                        .await;
                    return;
                }
            };
            let mut stream = r.bytes_stream();
            let mut buf = String::new();
            let mut calls: Vec<ToolCall> = Vec::new();
            let mut think = ThinkFilter::default();
            'outer: while let Some(chunk) = stream.next().await {
                let Ok(chunk) = chunk else {
                    let _ = tx.send(Delta::Error("the stream broke".into())).await;
                    return;
                };
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(i) = buf.find('\n') {
                    let line = buf[..i].trim().to_string();
                    buf.drain(..=i);
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let data = data.trim();
                    if data == "[DONE]" {
                        break 'outer;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(data) else {
                        continue;
                    };
                    let d = &v["choices"][0]["delta"];
                    if let Some(t) = d["content"].as_str() {
                        let t = think.push(t);
                        if !t.is_empty() && tx.send(Delta::Text(t)).await.is_err() {
                            return;
                        }
                    }
                    for tc in d["tool_calls"].as_array().into_iter().flatten() {
                        let i = tc["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
                        while calls.len() <= i {
                            calls.push(ToolCall {
                                id: String::new(),
                                name: String::new(),
                                arguments: String::new(),
                            });
                        }
                        if let Some(id) = tc["id"].as_str() {
                            calls[i].id = id.to_string();
                        }
                        if let Some(n) = tc["function"]["name"].as_str() {
                            calls[i].name.push_str(n);
                        }
                        if let Some(a) = tc["function"]["arguments"].as_str() {
                            calls[i].arguments.push_str(a);
                        }
                    }
                }
            }
            calls.retain(|c| !c.name.is_empty());
            for (n, c) in calls.iter_mut().enumerate() {
                if c.id.is_empty() {
                    c.id = format!("call_{n}");
                }
            }
            if !calls.is_empty() {
                let _ = tx.send(Delta::Tools(calls)).await;
            }
        });
        rx
    }

    /// One whole (not streamed) chat answer's text.
    pub async fn chat_text(
        &self,
        model: &str,
        messages: &[Value],
        max_tokens: u32,
    ) -> Result<String, String> {
        let mut rx = self.chat(model, messages, &[], max_tokens).await;
        let mut out = String::new();
        while let Some(d) = rx.recv().await {
            match d {
                Delta::Text(t) => out.push_str(&t),
                Delta::Error(e) => return Err(e),
                Delta::Tools(_) => {}
            }
        }
        Ok(out.trim().to_string())
    }

    /// Speak `text`; WAV bytes.
    pub async fn speech(&self, model: &str, voice: &str, text: &str) -> Result<Vec<u8>, String> {
        let mut body = json!({"input": text, "response_format": "wav"});
        if !model.is_empty() && model != "auto" {
            body["model"] = json!(model);
        }
        if !voice.is_empty() {
            body["voice"] = json!(voice);
        }
        let r = self
            .req(reqwest::Method::POST, "/v1/audio/speech")
            .timeout(Duration::from_secs(60))
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Sothoth speech: {}", e.without_url()))?;
        if !r.status().is_success() {
            return Err(format!("Sothoth speech answered {}", r.status()));
        }
        r.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| e.without_url().to_string())
    }

    /// Transcribe WAV audio.
    pub async fn transcribe(
        &self,
        model: &str,
        language: &str,
        wav: &[u8],
    ) -> Result<String, String> {
        let boundary = "nyarlathotep-7d1f0c2a";
        let mut body: Vec<u8> = Vec::with_capacity(wav.len() + 512);
        let mut field = |name: &str, value: &str| {
            body.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                    .as_bytes(),
            );
        };
        if !model.is_empty() && model != "auto" {
            field("model", model);
        }
        if !language.is_empty() {
            field("language", language);
        }
        field("response_format", "json");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(wav);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let r = self
            .req(reqwest::Method::POST, "/v1/audio/transcriptions")
            .timeout(Duration::from_secs(60))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| format!("Sothoth transcription: {}", e.without_url()))?;
        if !r.status().is_success() {
            return Err(format!("Sothoth transcription answered {}", r.status()));
        }
        let v: Value = r.json().await.map_err(|e| e.without_url().to_string())?;
        Ok(v["text"].as_str().unwrap_or("").trim().to_string())
    }

    /// Describe a JPEG frame with a vision model.
    pub async fn vision(&self, model: &str, question: &str, jpeg: &[u8]) -> Result<String, String> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
        let messages = [
            json!({"role": "system", "content": "You see one frame from a home camera. Answer the question in one or two short spoken sentences. Say only what you can see."}),
            json!({"role": "user", "content": [
                {"type": "text", "text": question},
                {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}
            ]}),
        ];
        self.chat_text(model, &messages, 200).await
    }

    /// GET a JSON path (model lists for the page's pickers).
    pub async fn get_json(&self, path: &str) -> Result<Value, String> {
        let r = self
            .req(reqwest::Method::GET, path)
            .header("x-abhoth-no-switch", "1")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("Sothoth: {}", e.without_url()))?;
        if !r.status().is_success() {
            return Err(format!("Sothoth answered {}", r.status()));
        }
        r.json().await.map_err(|e| e.without_url().to_string())
    }

    /// The models of one kind (`llm`, `stt`, `tts`) and which LLMs take images.
    pub async fn models(&self) -> Value {
        let ids = |v: &Value| -> Vec<String> {
            v["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect()
        };
        let llm = self
            .get_json("/v1/models")
            .await
            .map(|v| ids(&v))
            .unwrap_or_default();
        let stt = self
            .get_json("/v1/models?kind=stt")
            .await
            .map(|v| ids(&v))
            .unwrap_or_default();
        let tts = self
            .get_json("/v1/models?kind=tts")
            .await
            .map(|v| ids(&v))
            .unwrap_or_default();
        let vision: Vec<String> = self
            .get_json(orca_core::router_mode::MODELS_PATH)
            .await
            .map(|v| {
                v["models"]
                    .as_array()
                    .or(v["data"].as_array())
                    .into_iter()
                    .flatten()
                    .filter(|m| m["vision"] == true)
                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        json!({"llm": llm, "stt": stt, "tts": tts, "vision": vision})
    }
}

/// Drops `<think>...</think>` from streamed text (a model that thinks anyway).
#[derive(Default)]
pub struct ThinkFilter {
    inside: bool,
    held: String,
}

impl ThinkFilter {
    pub fn push(&mut self, t: &str) -> String {
        self.held.push_str(t);
        let mut out = String::new();
        loop {
            if self.inside {
                match self.held.find("</think>") {
                    Some(i) => {
                        self.held.drain(..i + 8);
                        self.inside = false;
                    }
                    None => {
                        // keep a tail that could be the start of the closing tag
                        let keep = self.held.len().min(7);
                        let cut = floor_char(&self.held, self.held.len() - keep);
                        self.held.drain(..cut);
                        return out;
                    }
                }
            } else {
                match self.held.find("<think>") {
                    Some(i) => {
                        out.push_str(&self.held[..i]);
                        self.held.drain(..i + 7);
                        self.inside = true;
                    }
                    None => {
                        // hold back a possible partial "<think"
                        let mut cut = self.held.len();
                        if let Some(lt) = self.held.rfind('<')
                            && "<think>".starts_with(&self.held[lt..])
                        {
                            cut = lt;
                        }
                        out.push_str(&self.held[..cut]);
                        self.held.drain(..cut);
                        return out;
                    }
                }
            }
        }
    }
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_filter_drops_thoughts_across_chunks() {
        let mut f = ThinkFilter::default();
        let mut out = String::new();
        for c in [
            "Hel",
            "lo <thi",
            "nk>secret",
            " stuff</th",
            "ink> world",
            "<",
            "b>",
        ] {
            out.push_str(&f.push(c));
        }
        assert_eq!(out, "Hello  world<b>");
    }
}
