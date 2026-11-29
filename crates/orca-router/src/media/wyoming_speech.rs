//! A Wyoming TTS port backed by Sothoth's own speech route (`--wyoming speech=ADDR@MODEL@VOICES`):
//! Home Assistant's Wyoming integration sees a TTS service whose voices are `VOICES`, and each
//! sentence is made by `POST /v1/audio/speech` on this router (so any TTS model the router has,
//! Kokoro first, becomes a Wyoming voice). It streams: with `synthesize-start` /
//! `synthesize-chunk` the text is cut into sentences as it comes and each is spoken at once, so
//! the first sentence plays while the rest is still being written.
//!
//! The same peers as the other Wyoming ports may use it (wyoming_listen.rs `allowed`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::state::AppState;

#[derive(Debug, Clone, PartialEq)]
pub struct Speech {
    pub addr: String,
    pub model: String,
    pub voices: Vec<String>,
}

/// `speech=ADDR@MODEL[@VOICE,VOICE…]`.
pub fn parse_flag(v: &str) -> Option<Speech> {
    let rest = v.strip_prefix("speech=")?;
    let mut it = rest.split('@');
    let addr = it.next()?.trim().to_string();
    let model = it.next()?.trim().to_string();
    let voices = it
        .next()
        .map(|vs| {
            vs.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    (!addr.is_empty() && !model.is_empty()).then_some(Speech {
        addr,
        model,
        voices,
    })
}

/// One Wyoming event: header JSON, optional data JSON, optional payload.
#[derive(Debug, Default)]
pub struct WyEvent {
    pub kind: String,
    pub data: Value,
    pub payload: Vec<u8>,
}

pub async fn read_event<R: tokio::io::AsyncBufRead + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<WyEvent>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let h: Value = serde_json::from_str(line.trim()).unwrap_or_default();
    let mut ev = WyEvent {
        kind: h["type"].as_str().unwrap_or("").to_string(),
        data: h.get("data").cloned().unwrap_or(Value::Null),
        payload: Vec::new(),
    };
    if let Some(n) = h["data_length"].as_u64().filter(|n| *n > 0) {
        let mut b = vec![0u8; n as usize];
        r.read_exact(&mut b).await?;
        if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&b) {
            let mut d = ev.data.as_object().cloned().unwrap_or_default();
            d.extend(m);
            ev.data = Value::Object(d);
        }
    }
    if let Some(n) = h["payload_length"].as_u64().filter(|n| *n > 0) {
        let mut b = vec![0u8; n as usize];
        r.read_exact(&mut b).await?;
        ev.payload = b;
    }
    Ok(Some(ev))
}

pub fn event_bytes(kind: &str, data: &Value, payload: &[u8]) -> Vec<u8> {
    let d = data.to_string();
    let mut h = json!({"type": kind, "data_length": d.len()});
    if !payload.is_empty() {
        h["payload_length"] = json!(payload.len());
    }
    let mut out = format!("{h}\n{d}").into_bytes();
    out.extend_from_slice(payload);
    out
}

pub fn info(s: &Speech) -> Value {
    let attribution = json!({"name": "Sothoth", "url": "https://github.com/madninjaskillz/abhoth"});
    let voices: Vec<Value> = s
        .voices
        .iter()
        .map(|v| {
            json!({"name": v, "description": format!("{} {v}", s.model), "attribution": attribution,
                   "installed": true, "version": null, "languages": ["en"]})
        })
        .collect();
    json!({
        "asr": [], "handle": [], "intent": [], "wake": [], "mic": [], "snd": [],
        "tts": [{
            "name": format!("sothoth-{}", s.model),
            "description": format!("Sothoth {} (through the router)", s.model),
            "attribution": attribution,
            "installed": true,
            "version": env!("CARGO_PKG_VERSION"),
            "voices": voices,
            "supports_synthesize_streaming": true,
        }],
    })
}

/// Accept Wyoming connections until the process ends; speech goes to `http_base` (this router).
pub async fn serve(l: TcpListener, st: Arc<AppState>, s: Speech, http_base: String) {
    let s = Arc::new(s);
    loop {
        let (sock, peer) = match l.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("wyoming speech: accept: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let (st, s, base) = (st.clone(), s.clone(), http_base.clone());
        tokio::spawn(async move {
            if let Err(why) = one(&st, &s, &base, sock, peer).await {
                tracing::info!("wyoming speech from {peer}: {why}");
            }
        });
    }
}

struct Out {
    started: bool,
    rate: u32,
}

/// Say one sentence: the router's speech route, then audio-start (once), chunks.
async fn say<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    s: &Speech,
    base: &str,
    voice: &str,
    text: &str,
    out: &mut Out,
) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let r = crate::media::client()
        .post(format!("{base}/v1/audio/speech"))
        .header("x-abhoth-caller", "wyoming-speech")
        .json(&json!({"model": s.model, "voice": voice, "input": text, "response_format": "wav"}))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| format!("speech: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("speech: HTTP {}", r.status()));
    }
    let wav = r.bytes().await.map_err(|e| format!("speech: {e}"))?;
    let (rate, ch, width, pcm) =
        orca_avatars::listen::parse_wav(&wav).ok_or("speech: not a WAV")?;
    if !out.started {
        out.started = true;
        out.rate = rate;
        let fmt = json!({"rate": rate, "width": width, "channels": ch});
        w.write_all(&event_bytes("audio-start", &fmt, &[]))
            .await
            .map_err(|e| e.to_string())?;
    }
    let fmt = json!({"rate": rate, "width": width, "channels": ch});
    let step = (rate as usize / 10).max(1) * width as usize * ch as usize; // 100 ms
    for c in pcm.chunks(step) {
        w.write_all(&event_bytes("audio-chunk", &fmt, c))
            .await
            .map_err(|e| e.to_string())?;
    }
    w.flush().await.map_err(|e| e.to_string())
}

async fn stop<W: AsyncWriteExt + Unpin>(w: &mut W, out: &mut Out) -> Result<(), String> {
    if !out.started {
        // nothing was said: an empty stream is still a stream
        let fmt = json!({"rate": 24000, "width": 2, "channels": 1});
        w.write_all(&event_bytes("audio-start", &fmt, &[]))
            .await
            .map_err(|e| e.to_string())?;
    }
    w.write_all(&event_bytes("audio-stop", &json!({}), &[]))
        .await
        .map_err(|e| e.to_string())?;
    *out = Out {
        started: false,
        rate: out.rate,
    };
    Ok(())
}

fn voice_of(s: &Speech, data: &Value) -> String {
    data["voice"]["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| s.voices.first().cloned())
        .unwrap_or_default()
}

async fn one(
    st: &AppState,
    s: &Speech,
    base: &str,
    sock: TcpStream,
    peer: SocketAddr,
) -> Result<(), String> {
    if let Err(why) = super::wyoming_listen::allowed(st, peer).await {
        let mut sock = sock;
        let d = json!({"text": "this address may not use the router's Wyoming port", "code": "forbidden"});
        let _ = sock.write_all(&event_bytes("error", &d, &[])).await;
        return Err(why);
    }
    let _ = sock.set_nodelay(true);
    let (r, mut w) = sock.into_split();
    let mut r = BufReader::new(r);
    let mut streaming: Option<(String, orca_avatars::chunk::Chunker)> = None;
    let mut out = Out {
        started: false,
        rate: 24000,
    };
    while let Some(ev) = read_event(&mut r).await.map_err(|e| e.to_string())? {
        match ev.kind.as_str() {
            "describe" => {
                w.write_all(&event_bytes("info", &info(s), &[]))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            "synthesize-start" => {
                streaming = Some((
                    voice_of(s, &ev.data),
                    orca_avatars::chunk::Chunker::default(),
                ));
            }
            "synthesize-chunk" => {
                if let Some((voice, ch)) = streaming.as_mut() {
                    let voice = voice.clone();
                    for sentence in ch.push(ev.data["text"].as_str().unwrap_or("")) {
                        say(&mut w, s, base, &voice, &sentence, &mut out).await?;
                    }
                }
            }
            "synthesize" => {
                // inside a stream this is the whole text again, for old servers: ignored
                if streaming.is_none() {
                    let voice = voice_of(s, &ev.data);
                    let mut ch = orca_avatars::chunk::Chunker::default();
                    let mut parts = ch.push(ev.data["text"].as_str().unwrap_or(""));
                    parts.extend(ch.finish());
                    for sentence in parts {
                        say(&mut w, s, base, &voice, &sentence, &mut out).await?;
                    }
                    stop(&mut w, &mut out).await?;
                }
            }
            "synthesize-stop" => {
                if let Some((voice, mut ch)) = streaming.take() {
                    if let Some(rest) = ch.finish() {
                        say(&mut w, s, base, &voice, &rest, &mut out).await?;
                    }
                    stop(&mut w, &mut out).await?;
                    w.write_all(&event_bytes("synthesize-stopped", &json!({}), &[]))
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            "ping" => {
                w.write_all(&event_bytes("pong", &json!({}), &[]))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_and_info() {
        let s = parse_flag("speech=0.0.0.0:10223@kokoro@bm_fable,bf_emma").unwrap();
        assert_eq!(s.addr, "0.0.0.0:10223");
        assert_eq!(s.model, "kokoro");
        assert_eq!(s.voices, vec!["bm_fable", "bf_emma"]);
        assert_eq!(parse_flag("speech=:1"), None);
        assert_eq!(parse_flag("tts=:1"), None);
        let i = info(&s);
        assert_eq!(i["tts"][0]["supports_synthesize_streaming"], true);
        assert_eq!(i["tts"][0]["voices"][1]["name"], "bf_emma");
    }

    #[tokio::test]
    async fn events_round_trip() {
        let b = event_bytes("audio-chunk", &json!({"rate": 24000}), &[1, 2, 3]);
        let mut r = BufReader::new(&b[..]);
        let ev = read_event(&mut r).await.unwrap().unwrap();
        assert_eq!(ev.kind, "audio-chunk");
        assert_eq!(ev.data["rate"], 24000);
        assert_eq!(ev.payload, vec![1, 2, 3]);
        assert!(read_event(&mut r).await.unwrap().is_none());
    }
}
