use serde_json::{Value, json};

use super::convert::{Prepared, Translator, prepare, refuse, thread_params, turn_params};
use super::*;
use crate::claude::convert::{Collector, Out, Usage};

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn weather_body() -> Value {
    json!({
        "model": "gpt-6.3-astra",
        "messages": [
            {"role": "system", "content": "Be terse."},
            {"role": "user", "content": [
                {"type": "text", "text": "What is this?"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
            ]}
        ],
        "tools": [{"type": "function", "function": {"name": "get_weather",
            "description": "Weather by city",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}}],
        "reasoning_effort": "ultra",
        "stream": true,
        "stream_options": {"include_usage": true}
    })
}

#[test]
fn prepare_maps_input_tools_and_effort() {
    let p = prepare(&obj(weather_body())).unwrap();
    assert_eq!(p.model, "gpt-6.3-astra");
    assert_eq!(p.codex_model(), Some("gpt-6.3-astra"));
    assert_eq!(p.system.as_deref(), Some("Be terse."));
    assert_eq!(
        p.input,
        vec![
            json!({"type": "text", "text": "What is this?", "text_elements": []}),
            json!({"type": "image", "url": "data:image/png;base64,AAAA"}),
            json!({"type": "image", "url": "https://example.com/a.png"}),
        ]
    );
    assert_eq!(
        p.tools,
        vec![
            json!({"type": "function", "name": "get_weather", "description": "Weather by city",
            "inputSchema": {"type": "object", "properties": {"city": {"type": "string"}}}})
        ]
    );
    assert_eq!(p.effort.as_deref(), Some("ultra"));
    assert!(p.stream && p.include_usage);
}

#[test]
fn prepare_history_is_one_transcript_turn_and_refusals() {
    let p = prepare(&obj(json!({
        "model": "default",
        "messages": [
            {"role": "user", "content": "Weather in Paris?"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "18C, sunny"}
        ]
    })))
    .unwrap();
    assert_eq!(p.codex_model(), None, "`default` leaves the model to Codex");
    assert_eq!(p.input.len(), 1);
    let t = p.input[0]["text"].as_str().unwrap();
    assert!(t.contains("<tool_result id=\"call_1\">\n18C, sunny"));
    assert!(t.contains("<tool_call id=\"call_1\" name=\"get_weather\">"));

    let bad = |extra: Value| {
        let mut b = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        prepare(&obj(b)).unwrap_err()
    };
    assert!(bad(json!({"reasoning_effort": "turbo"})).contains("reasoning_effort"));
    assert!(bad(json!({"n": 2})).contains("n > 1"));
    assert!(bad(json!({"tools": [{"type": "web_search"}]})).contains("web_search"));
}

fn prepared() -> Prepared {
    prepare(&obj(weather_body())).unwrap()
}

#[test]
fn thread_params_make_a_plain_model() {
    let mut extra = Map::new();
    extra.insert("model_reasoning_summary".into(), json!("concise"));
    let t = thread_params(
        &prepared(),
        "/tmp/work",
        "Be terse.",
        &["shell_tool".to_string(), "apps".to_string()],
        &extra,
    );
    assert_eq!(t["cwd"], "/tmp/work");
    assert_eq!(t["model"], "gpt-6.3-astra");
    assert_eq!(t["baseInstructions"], "Be terse.");
    assert_eq!(t["ephemeral"], true);
    assert_eq!(t["sandbox"], "read-only");
    assert_eq!(t["approvalPolicy"], "untrusted");
    let c = &t["config"];
    assert_eq!(c["features.shell_tool"], false);
    assert_eq!(c["features.apps"], false);
    assert_eq!(c["web_search"], "disabled");
    assert_eq!(c["mcp_servers"], json!({}));
    assert_eq!(c["project_doc_max_bytes"], 0);
    assert_eq!(c["model_reasoning_summary"], "concise");
    assert_eq!(t["dynamicTools"][0]["name"], "get_weather");

    // no tools, Codex's default model: neither key is sent
    let mut p = prepared();
    p.tools.clear();
    p.model = DEFAULT_MODEL.into();
    let t = thread_params(&p, "/w", "s", &[], &Map::new());
    assert!(t.get("dynamicTools").is_none() && t.get("model").is_none());

    let turn = turn_params(&prepared(), "th-1");
    assert_eq!(turn["threadId"], "th-1");
    assert_eq!(turn["effort"], "ultra");
    assert_eq!(turn["input"].as_array().unwrap().len(), 3);
}

#[test]
fn approvals_are_declined() {
    for m in [
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
    ] {
        assert_eq!(refuse(m).unwrap(), json!({"decision": "decline"}));
    }
    assert_eq!(
        refuse("applyPatchApproval").unwrap(),
        json!({"decision": "denied"})
    );
    assert!(refuse("mcpServer/elicitation/request").is_err());
}

fn note(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

fn usage_note(input: u64, cached: u64, output: u64) -> Value {
    note(
        "thread/tokenUsage/updated",
        json!({"threadId": "t", "turnId": "u", "tokenUsage": {
            "total": {"totalTokens": input + output, "inputTokens": input,
                      "cachedInputTokens": cached, "cacheWriteInputTokens": 0,
                      "outputTokens": output, "reasoningOutputTokens": 2},
            "last": {"totalTokens": 0, "inputTokens": 0, "cachedInputTokens": 0,
                     "cacheWriteInputTokens": 0, "outputTokens": 0, "reasoningOutputTokens": 0},
            "modelContextWindow": 272000}}),
    )
}

fn feed(tr: &mut Translator, lines: &[Value]) -> Vec<Out> {
    lines.iter().flat_map(|l| tr.push(l, 1000)).collect()
}

#[test]
fn translator_text_reasoning_usage() {
    let mut tr = Translator::default();
    let outs = feed(
        &mut tr,
        &[
            note(
                "item/started",
                json!({"item": {"type": "reasoning", "id": "r1"}}),
            ),
            note(
                "item/reasoning/summaryTextDelta",
                json!({"itemId": "r1", "delta": "Thinking."}),
            ),
            note(
                "item/agentMessage/delta",
                json!({"itemId": "m1", "delta": "Hello"}),
            ),
            note(
                "item/agentMessage/delta",
                json!({"itemId": "m1", "delta": " there."}),
            ),
            // the whole message again at its end: already passed on
            note(
                "item/completed",
                json!({"item": {"type": "agentMessage", "id": "m1", "text": "Hello there."}}),
            ),
            // a second message that came whole
            note(
                "item/completed",
                json!({"item": {"type": "agentMessage", "id": "m2", "text": "Bye."}}),
            ),
            usage_note(100, 40, 12),
            note(
                "turn/completed",
                json!({"threadId": "t", "turn": {"id": "u", "status": "completed", "error": null}}),
            ),
        ],
    );
    let usage = Usage {
        input: 60,
        cache_creation: 0,
        cache_read: 40,
        output: 12,
    };
    assert_eq!(
        outs,
        vec![
            Out::Reasoning("Thinking.".into()),
            Out::Text("Hello".into()),
            Out::Text(" there.".into()),
            Out::Text("\n\nBye.".into()),
            Out::Finish {
                reason: "stop".into(),
                usage
            },
        ]
    );
    assert!(tr.done());
    let mut c = Collector::default();
    outs.iter().for_each(|o| c.push(o));
    let v = c.completion("id", 1, "gpt");
    assert_eq!(
        v["choices"][0]["message"]["content"],
        "Hello there.\n\nBye."
    );
    assert_eq!(v["choices"][0]["message"]["reasoning_content"], "Thinking.");
    assert_eq!(v["usage"]["prompt_tokens"], 100);
    assert_eq!(v["usage"]["prompt_tokens_details"]["cached_tokens"], 40);
    assert_eq!(v["usage"]["completion_tokens"], 12);
}

#[test]
fn translator_tool_calls() {
    let mut tr = Translator::default();
    let mut outs = feed(
        &mut tr,
        &[note(
            "item/agentMessage/delta",
            json!({"itemId": "m1", "delta": "Checking."}),
        )],
    );
    outs.extend(
        tr.tool_call(&json!({"threadId": "t", "turnId": "u", "callId": "call_a",
        "namespace": null, "tool": "get_weather", "arguments": {"city": "Paris"}})),
    );
    outs.extend(
        tr.tool_call(&json!({"callId": "call_b", "tool": "get_weather",
        "arguments": "{\"city\":\"Rome\"}"})),
    );
    outs.extend(feed(&mut tr, &[usage_note(50, 0, 9)]));
    outs.extend(tr.finish_tools());
    assert!(tr.done());
    assert!(tr.finish_tools().is_empty(), "finishes once");
    let mut c = Collector::default();
    outs.iter().for_each(|o| c.push(o));
    let v = c.completion("id", 1, "gpt");
    let m = &v["choices"][0]["message"];
    assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(m["content"], "Checking.");
    assert_eq!(m["tool_calls"][0]["id"], "call_a");
    assert_eq!(m["tool_calls"][0]["function"]["name"], "get_weather");
    assert_eq!(
        m["tool_calls"][0]["function"]["arguments"],
        "{\"city\":\"Paris\"}"
    );
    assert_eq!(m["tool_calls"][1]["id"], "call_b");
    assert_eq!(
        m["tool_calls"][1]["function"]["arguments"],
        "{\"city\":\"Rome\"}"
    );
    assert_eq!(v["usage"]["completion_tokens"], 9);
}

fn failed_turn(info: Value, message: &str) -> Value {
    note(
        "turn/completed",
        json!({"threadId": "t", "turn": {"id": "u", "status": "failed",
            "error": {"message": message, "codexErrorInfo": info, "additionalDetails": null}}}),
    )
}

#[test]
fn translator_errors_and_rate_limits() {
    // the usage limit, with the reset from the rate-limit notification
    let mut tr = Translator::default();
    let outs = feed(
        &mut tr,
        &[
            note(
                "account/rateLimits/updated",
                json!({"rateLimits": {"primary": {"usedPercent": 100.0, "windowDurationMins": 300,
                "resetsAt": 1600}, "secondary": {"usedPercent": 20.0, "resetsAt": 9000}}}),
            ),
            failed_turn(json!("usageLimitExceeded"), "You've hit your usage limit."),
        ],
    );
    assert_eq!(
        outs,
        vec![Out::RateLimited {
            retry_after: Some(600),
            message: "You've hit your usage limit.".into()
        }]
    );

    let one = |info: Value, msg: &str| {
        let mut tr = Translator::default();
        feed(&mut tr, &[failed_turn(info, msg)]).remove(0)
    };
    let status = |o: Out| match o {
        Out::Error { status, kind, .. } => (status, kind),
        o => panic!("{o:?}"),
    };
    assert_eq!(
        status(one(json!("unauthorized"), "401")),
        (503, "upstream_auth_error".into())
    );
    assert_eq!(
        status(one(
            json!({"httpConnectionFailed": {"httpStatusCode": 502}}),
            "x"
        )),
        (503, "upstream_error".into())
    );
    assert_eq!(
        status(one(json!("contextWindowExceeded"), "too long")),
        (400, "context_length_exceeded".into())
    );
    assert_eq!(
        status(one(json!("other"), "boom")),
        (502, "upstream_error".into())
    );
    assert!(matches!(
        one(json!("rateLimitExceeded"), "slow down"),
        Out::RateLimited {
            retry_after: None,
            ..
        }
    ));

    // an error that will be retried is not the end; one that will not is
    let mut tr = Translator::default();
    let e = json!({"message": "stream disconnected", "codexErrorInfo": null});
    assert!(
        tr.push(&note("error", json!({"error": e, "willRetry": true})), 1000)
            .is_empty()
    );
    let o = tr.push(
        &note("error", json!({"error": e, "willRetry": false})),
        1000,
    );
    assert!(matches!(o[0], Out::Error { status: 502, .. }));
    assert!(tr.done());

    // an RPC error and the CLI's own exit, classified by their text
    let mut tr = Translator::default();
    let o = tr.rpc_error(
        "thread/start",
        &json!({"code": -32600, "message": "model not supported"}),
        0,
    );
    assert!(
        matches!(&o, Out::Error { status: 502, message, .. } if message.contains("thread/start"))
    );
    let o = Translator::default().exit_error("error: not logged in, run codex login", 0);
    assert!(matches!(o, Out::Error { status: 503, .. }));

    // Codex's own tools showing up anyway are noted
    let mut tr = Translator::default();
    tr.push(
        &note(
            "item/started",
            json!({"item": {"type": "commandExecution", "id": "c"}}),
        ),
        0,
    );
    assert_eq!(tr.own_tools, vec!["commandExecution".to_string()]);
}

fn enabled() -> RouterConfig {
    serde_json::from_value(json!({"codex": {"enabled": true}})).unwrap()
}

#[test]
fn expand_adds_the_virtual_card_once() {
    if !cfg!(feature = "codex-engine") {
        return;
    }
    let mut c = enabled();
    expand(&mut c).unwrap();
    expand(&mut c).unwrap();
    let u = &c.upstreams["codex"];
    assert_eq!(u.url, VIRTUAL_URL);
    assert_eq!(u.engine, ENGINE);
    assert_eq!(u.lanes, 32);
    assert!(u.is_virtual());
    let d: Vec<_> = c
        .deployments
        .iter()
        .filter(|d| d.name == "codex-gpt")
        .collect();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].served_id, DEFAULT_MODEL);
    assert_eq!(d[0].model_info["access"], "admins");
    assert!(c.on_demand.exclude_cards.contains(&"codex".to_string()));
    crate::config::Snapshot::build(enabled(), None).unwrap();
}

#[test]
fn expand_refuses_bad_configs() {
    if !cfg!(feature = "codex-engine") {
        return;
    }
    let bad = |v: Value| {
        let mut c: RouterConfig = serde_json::from_value(v).unwrap();
        expand(&mut c).unwrap_err()
    };
    assert!(bad(json!({"codex": {"enabled": true, "maxSessions": 0}})).contains("maxSessions"));
    assert!(bad(json!({"codex": {"enabled": true, "access": "everyone"}})).contains("access"));
    assert!(bad(json!({"codex": {"enabled": true, "routes": {"x": " "}}})).contains("empty"));
    assert!(
        bad(json!({"codex": {"enabled": true},
                   "upstreams": {"codex": {"url": "http://a:1", "engine": "vllm"}}}))
        .contains("already")
    );
    // a virtual codex card without the codex block is refused by validation
    let c: RouterConfig = serde_json::from_value(
        json!({"upstreams": {"x": {"url": VIRTUAL_URL, "engine": "codex-cli"}}}),
    )
    .unwrap();
    assert!(
        crate::config::Snapshot::build(c, None)
            .err()
            .unwrap()
            .contains("Codex")
    );
}

#[test]
fn without_the_feature_the_section_is_refused() {
    if cfg!(feature = "codex-engine") {
        return;
    }
    let e = crate::config::Snapshot::build(enabled(), None)
        .err()
        .unwrap();
    assert!(e.contains("codex-engine"), "{e}");
}

#[test]
fn the_default_config_is_not_written() {
    let c = RouterConfig::default();
    let v = serde_json::to_value(&c).unwrap();
    assert!(v.get("codex").is_none());
}
