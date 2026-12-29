//! The model adapters against a local mock server that answers the way each
//! API does (SSE streams, error bodies), and their request bodies against
//! what the Python adapters build (`fixtures/python.json`). No real API is
//! called; every URL is http://127.0.0.1.

mod common;

use std::sync::Arc;

use common::{Reply, error, serve, serve_full, sse};
use serde_json::{Value, json};
use skynet_brain::decider::{
    DecideError, Decider, JevDecider, NemotronDecider, OpenAIDecisions, StructuredDecider, risk, step_done, structured_payload, target,
};
use skynet_brain::http::CallError;
use skynet_brain::provider::{
    Anthropic, ChatCompletions, Cut, Gemini, Image, Message, OpenAIResponses, Provider, Request, Served, anthropic_payload,
    chat_payload, default_thinking, gemini_payload, model_space, responses_inputs,
};

const JPEG: &[u8] = b"\xff\xd8fake-jpeg\xff\xd9";
const KEY: &str = "sk-test-0123456789abcdefghij";

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/python.json")).unwrap()
}

fn image() -> Image {
    Image {
        jpeg: Arc::new(JPEG.to_vec()),
        width: 1280,
        height: 720,
    }
}

fn request() -> Request {
    Request {
        messages: vec![Message::new("system", "SYS"), Message::new("user", "do it")],
        images: vec![image()],
        max_tokens: 600,
        timeout: None,
    }
}

fn run(p: &mut dyn Provider) -> Result<String, String> {
    let mut out = String::new();
    for piece in p.stream(&request())? {
        out.push_str(&piece?.text);
    }
    Ok(out)
}

/// `run`, with the error as it is.
fn call(p: &mut dyn Provider) -> Result<String, CallError> {
    let mut out = String::new();
    for piece in p.stream(&request())? {
        out.push_str(&piece?.text);
    }
    Ok(out)
}

/// One of each adapter, against `base`.
fn adapters(base: &str) -> Vec<(&'static str, Box<dyn Provider>)> {
    let key = || Some(KEY.to_string());
    vec![
        ("chat", Box::new(ChatCompletions::new("ollama", "m", None, base, false, ""))),
        ("vercel", Box::new(ChatCompletions::new("vercel", "m", key(), base, false, ""))),
        ("responses", Box::new(OpenAIResponses::new("m", key(), base))),
        ("anthropic", Box::new(Anthropic::new("m", key(), base))),
        ("gemini", Box::new(Gemini::new("m", key(), base))),
        ("groq", Box::new(ChatCompletions::new("groq", "m", key(), base, false, ""))),
        ("mistral", Box::new(ChatCompletions::new("mistral", "m", key(), base, false, ""))),
    ]
}

/// A reply of `text` that ends for `why` in each API's own words ("": it
/// just stops, with no end marker).
fn ending(api: &str, text: &str, why: &str) -> Reply {
    let mut ev = match api {
        "responses" => vec![json!({"type": "response.output_text.delta", "delta": text})],
        "anthropic" => vec![json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}})],
        "gemini" => vec![json!({"candidates": [{"content": {"parts": [{"text": text}]}}]})],
        _ => vec![json!({"choices": [{"delta": {"content": text}, "finish_reason": null}]})],
    };
    if !why.is_empty() {
        ev.extend(match api {
            "responses" if why == "completed" => vec![json!({"type": "response.completed"})],
            "responses" => vec![json!({"type": "response.incomplete", "response": {"incomplete_details": {"reason": why}}})],
            "anthropic" => vec![json!({"type": "message_delta", "delta": {"stop_reason": why}}), json!({"type": "message_stop"})],
            "gemini" => vec![json!({"candidates": [{"finishReason": why}]})],
            _ => vec![json!({"choices": [{"delta": {}, "finish_reason": why}]})],
        });
    }
    sse(&ev, false)
}

#[test]
fn every_adapter_says_when_its_reply_was_cut_off() {
    let words = |api: &str| match api {
        "responses" => ("completed", "max_output_tokens", "content_filter"),
        "anthropic" => ("end_turn", "max_tokens", "refusal"),
        "gemini" => ("STOP", "MAX_TOKENS", "SAFETY"),
        "mistral" => ("stop", "model_length", "content_filter"),
        _ => ("stop", "length", "content_filter"),
    };
    for i in 0..adapters("").len() {
        let api = adapters("")[i].0;
        let (whole, length, blocked) = words(api);
        let half = "wait 1\nclick 640 35";
        let m = serve(vec![
            ending(api, half, length),
            ending(api, half, whole),
            ending(api, half, blocked),
            ending(api, half, ""),
            ending(api, half, whole),
        ]);
        let p = &mut *adapters(&m.base)[i].1;
        for cut in [Some(Cut::Length), None, Some(Cut::Blocked)] {
            assert_eq!(call(p).unwrap(), half, "{api}: what came is passed on");
            assert_eq!(p.cut(), cut, "{api}");
        }
        // No end marker: these two always send one, and fail without it.
        match call(p) {
            Err(e) => assert!(["responses", "anthropic"].contains(&api) && e.ended && e.transient(), "{api}: {e:?}"),
            Ok(text) => assert_eq!((text.as_str(), p.cut()), (half, Some(Cut::Closed)), "{api}"),
        }
        assert_eq!((call(p).unwrap().as_str(), p.cut()), (half, None), "{api}: the last reply's end is forgotten");
    }
}

#[test]
fn every_adapter_says_whether_a_failed_call_can_be_made_again() {
    for i in 0..adapters("").len() {
        let api = adapters("")[i].0;
        let body = r#"{"error": {"message": "no"}}"#;
        let m = serve_full(vec![
            (error(429, body), "Retry-After: 7\r\n", false),
            (error(503, body), "", false),
            (error(401, body), "Retry-After: 7\r\n", false),
            (ending(api, "wait 1\n", ""), "", true),
        ]);
        let p = &mut *adapters(&m.base)[i].1;
        let e = call(p).unwrap_err();
        assert_eq!((e.status, e.retry_after.map(|t| t.as_secs()), e.transient()), (Some(429), Some(7), true), "{api}");
        let e = call(p).unwrap_err();
        assert_eq!((e.status, e.retry_after, e.transient()), (Some(503), None, true), "{api}");
        let e = call(p).unwrap_err();
        assert!(!e.transient() && e.text.starts_with("HTTP 401 from 127.0.0.1: no"), "{api}: {e:?}");
        let e = call(p).unwrap_err();
        assert!(e.transient() && e.status.is_none() && !e.ended, "{api}: {e:?}");
        assert_eq!(m.requests.lock().unwrap().len(), 4, "{api}: the adapter itself tries once");
    }
}

/// Gemini asks for a wait in the body: google.rpc.RetryInfo in `details`.
#[test]
fn gemini_says_how_long_to_wait_in_the_body() {
    let body = |delay: &str| {
        json!({"error": {"code": 429, "message": "quota", "status": "RESOURCE_EXHAUSTED", "details": [
            {"@type": "type.googleapis.com/google.rpc.QuotaFailure"},
            {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay}]}})
    };
    let m = serve_full(vec![
        (error(429, &body("34.5s").to_string()), "", false),
        (error(429, &json!([body("2s")]).to_string()), "Retry-After: 1\r\n", false),
        (error(429, &body("soon").to_string()), "Retry-After: 7\r\n", false),
        (sse(&[body("8s")], false), "", false),
    ]);
    let p = &mut *adapters(&m.base)[4].1;
    for want in [34.5, 2.0, 7.0, 8.0] {
        let e = call(p).unwrap_err();
        assert_eq!((e.status, e.retry_after.map(|t| t.as_secs_f64())), (Some(429), Some(want)), "{e:?}");
    }
}

/// An error event inside a stream that began well stands for a status too.
#[test]
fn an_error_event_says_whether_the_call_can_be_made_again() {
    let cases = [
        (0, json!({"error": {"code": 429, "message": "slow"}}), Some(429)),
        (0, json!({"error": {"code": "502", "message": "bad gateway"}}), Some(502)),
        (0, json!({"error": {"code": null, "type": "api_error", "message": "runner stopped"}}), Some(500)),
        (0, json!({"error": {"code": 400, "type": "api_error", "message": "bad"}}), Some(400)),
        (0, json!({"error": "just words"}), None),
        // Mistral's own error object is the event itself.
        (6, json!({"object": "error", "message": "x", "type": "rate_limited", "code": "1300"}), Some(429)),
        (6, json!({"object": "error", "error": {"message": "x", "code": 429}}), Some(429)),
        (6, json!({"object": "error", "message": "x", "type": "backend_out_of_capacity", "code": "3505"}), Some(429)),
        (6, json!({"object": "error", "message": "x", "type": "unreachable_backend", "code": "1100"}), Some(503)),
        (6, json!({"object": "error", "message": "x", "type": "y", "code": "1000", "raw_status_code": 503}), Some(503)),
        (2, json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "x"}}}), Some(500)),
        (2, json!({"type": "error", "code": "rate_limit_exceeded", "message": "x"}), Some(429)),
        (3, json!({"type": "error", "error": {"type": "overloaded_error", "message": "x"}}), Some(529)),
        (4, json!({"error": {"code": 503, "status": "UNAVAILABLE", "message": "x"}}), Some(503)),
        (4, json!({"error": {"status": "RESOURCE_EXHAUSTED", "message": "x"}}), Some(429)),
        (4, json!({"error": {"status": "INVALID_ARGUMENT", "message": "x"}}), None),
    ];
    for (i, event, status) in cases {
        let m = serve(vec![sse(std::slice::from_ref(&event), false)]);
        let e = call(&mut *adapters(&m.base)[i].1).unwrap_err();
        assert_eq!((e.status, e.transient()), (status, status.is_some_and(|s| s != 400)), "{event}");
    }
}

/// Some gateways put `"error": null` in every chunk: that is no error.
#[test]
fn an_error_of_null_in_an_event_is_no_error() {
    let m = serve(vec![
        sse(&[json!({"error": null, "choices": [{"delta": {"content": "wait 1\n"}, "finish_reason": "stop"}]})], true),
        sse(&[json!({"error": null, "candidates": [{"content": {"parts": [{"text": "wait 1\n"}]}, "finishReason": "STOP"}]})], false),
    ]);
    let mut all = adapters(&m.base);
    for i in [0, 4] {
        let (api, p) = &mut all[i];
        assert_eq!(call(&mut **p).as_deref(), Ok("wait 1\n"), "{api}");
        assert_eq!(p.cut(), None, "{api}");
    }
}

/// A redirect (a sign-in page, a moved address) and a page that is no event
/// stream say what they are, not "the model said nothing".
#[test]
fn a_redirect_and_a_reply_that_is_no_stream_are_clear_errors() {
    for i in 0..5 {
        let api = adapters("")[i].0;
        let page = |status, content_type| Reply { status, content_type, body: "<html>Sign in</html>".into(), chunk: 4096 };
        let m = serve_full(vec![
            (page(302, "text/html"), "Location: https://login.example/?token=abcdefghijklmnop1234567890\r\n", false),
            (page(307, "text/html"), "", false),
            (page(200, "text/html; charset=utf-8"), "", false),
            (Reply { body: String::new(), ..page(200, "application/json") }, "", false),
        ]);
        let p = &mut *adapters(&m.base)[i].1;
        for status in [302, 307] {
            let e = call(p).unwrap_err();
            assert_eq!((e.status, e.transient()), (Some(status), false), "{api}");
            assert!(e.text.starts_with(&format!("HTTP {status} from 127.0.0.1")) && e.text.contains("redirect"), "{api}: {e:?}");
            assert!(!e.text.contains("token") && !e.text.contains("<html>"), "{api}: {e:?}");
        }
        for kind in ["text/html", "application/json"] {
            let e = call(p).unwrap_err();
            assert_eq!(e.text, format!("127.0.0.1 sent no stream events (reply type {kind})"), "{api}");
            assert!(!e.transient(), "{api}: {e:?}");
        }
        assert_eq!(m.requests.lock().unwrap().len(), 4, "{api}: nothing is followed or sent again");
    }
}

/// The decider services say it as clearly.
#[test]
fn a_decider_says_that_it_was_redirected() {
    for kind in ["openai", "jev", "nemotron"] {
        let page = Reply { status: 302, content_type: "text/html", body: "<html>Sign in</html>".into(), chunk: 4096 };
        let m = serve_full(vec![(page, "Location: https://login.example/?token=abcdefghijklmnop1234567890\r\n", false)]);
        let mut d: Box<dyn Decider> = match kind {
            "openai" => Box::new(OpenAIDecisions { key: Some(KEY.into()), base_url: m.base.clone() }),
            "jev" => Box::new(JevDecider::new("m", Some(KEY.into()), &m.base, false)),
            _ => Box::new(NemotronDecider::new("m", &m.base)),
        };
        let e = d.decide(&[step_done()], "x", &[], None).unwrap_err();
        // An answer of no use from Nemotron makes the gate ask, whatever it is.
        assert_eq!(matches!(e, DecideError::Malformed(_)), kind == "nemotron", "{kind}: {e}");
        let e = e.to_string();
        assert!(e.contains("HTTP 302 from 127.0.0.1: a redirect") && !e.contains("login"), "{kind}: {e}");
    }
}

/// A server that sends its stream under another name is read all the same,
/// and an event stream with nothing in it stays what it was: a cut reply.
#[test]
fn only_a_reply_with_no_event_at_all_is_judged_by_its_type() {
    let as_plain = |r: Reply| Reply { content_type: "text/plain", ..r };
    let m = serve(vec![as_plain(ending("chat", "wait 1\n", "stop")), ending("chat", "", "stop"), sse(&[], false), as_plain(sse(&[], true))]);
    let p = &mut *adapters(&m.base)[0].1;
    assert_eq!((call(p).as_deref(), p.cut()), (Ok("wait 1\n"), None));
    assert_eq!((call(p).as_deref(), p.cut()), (Ok(""), None));
    assert_eq!((call(p).as_deref(), p.cut()), (Ok(""), Some(Cut::Closed)));
    assert_eq!((call(p).as_deref(), p.cut()), (Ok(""), None), "it said [DONE]");
}

#[test]
fn a_tool_call_cut_in_its_arguments_is_no_command() {
    let call_part = |i: u32, name: &str, args: &str| {
        json!({"choices": [{"delta": {"tool_calls": [{"index": i, "function": {"name": name, "arguments": args}}]}}]})
    };
    let end = json!({"choices": [{"delta": {}, "finish_reason": "length"}]});
    let m = serve(vec![sse(&[call_part(0, "wait", r#"{"ms": 5}"#), call_part(1, "click", r#"{"x": 640, "y": 35"#), end], true)]);
    let p = &mut *adapters(&m.base)[1].1;
    assert_eq!((call(p).unwrap().as_str(), p.cut()), ("\nwait 5\n", Some(Cut::Length)));
}

#[test]
fn a_tool_call_never_ends_a_text_line_that_broke_off() {
    let ev = [
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"name": "wait", "arguments": "{\"ms\": 5}"}}]}}]}),
        json!({"choices": [{"delta": {"content": "wait 1\nclick 640 35"}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "length"}]}),
    ];
    let m = serve(vec![sse(&ev, true)]);
    assert_eq!(call(&mut *adapters(&m.base)[1].1).unwrap(), "wait 1\nclick 640 35");
}

#[test]
fn a_responses_stream_that_closes_inside_an_event_broke_off() {
    let part = |more: &str| Reply { body: format!("data: {{\"type\": \"response.output_te{more}"), ..sse(&[], false) };
    let m = serve(vec![part(""), part("\n\n")]);
    let p = &mut *adapters(&m.base)[2].1;
    let e = call(p).unwrap_err();
    assert!(e.ended && e.transient(), "{e:?}");
    let e = call(p).unwrap_err();
    assert!(!e.transient() && e.text.ends_with("sent a reply that is not valid JSON"), "{e:?}");
}

#[test]
fn request_bodies_match_python() {
    let f = fixtures();
    assert_eq!(f["jpeg_b64"], json!(image().b64()));
    for case in f["payloads"].as_array().unwrap() {
        let messages: Vec<Message> = case["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| Message::new(m[0].as_str().unwrap(), m[1].as_str().unwrap()))
            .collect();
        let images: Vec<Image> = (0..case["images"].as_u64().unwrap()).map(|_| image()).collect();
        let got = match case["adapter"].as_str().unwrap() {
            "openai_responses" => json!({"input": responses_inputs(&messages, &images)}),
            "openai_compatible" => chat_payload("m1", &messages, &images, 600),
            "anthropic" => anthropic_payload("m1", &messages, &images, 600),
            "gemini" => gemini_payload(&messages, &images, 600, default_thinking("gemini-2.5-flash").as_ref()),
            other => panic!("{other}"),
        };
        assert_eq!(got, case["payload"], "{}", case["adapter"]);
    }
    for c in f["model_space"].as_array().unwrap() {
        assert_eq!(model_space(c[0].as_str().unwrap()), c[1].as_str().unwrap(), "{c}");
    }
    for c in f["default_thinking"].as_array().unwrap() {
        assert_eq!(default_thinking(c[0].as_str().unwrap()).unwrap_or(Value::Null), c[1], "{c}");
    }
}

#[test]
fn openai_responses_streams_text_and_scrubs_errors() {
    let m = serve(vec![
        sse(
            &[
                json!({"type": "response.created"}),
                json!({"type": "response.output_text.delta", "delta": "click 1 2\n"}),
                json!({"type": "response.output_text.delta", "delta": "done \"ok\"\n"}),
                json!({"type": "response.completed", "response": {"usage": {"input_tokens": 9, "output_tokens": 3}}}),
            ],
            false,
        ),
        error(401, &format!(r#"{{"error": {{"message": "Incorrect API key provided: {KEY}", "code": "invalid_api_key"}}}}"#)),
        sse(&[json!({"type": "response.output_text.delta", "delta": "x"})], false),
        sse(&[json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "boom"}}})], false),
    ]);
    let mut p = OpenAIResponses::new("gpt-x", Some(KEY.into()), &format!("{}/v1", m.base));
    assert_eq!(run(&mut p).unwrap(), "click 1 2\ndone \"ok\"\n");
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/v1/responses"));
    assert_eq!(r.header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    let body = r.json();
    assert_eq!((body["model"].clone(), body["stream"].clone(), body["store"].clone()), (json!("gpt-x"), json!(true), json!(false)));
    assert_eq!(body["max_output_tokens"], 600);
    assert_eq!(body["input"], responses_inputs(&request().messages, &request().images));

    let e = run(&mut p).unwrap_err();
    assert_eq!(e, "HTTP 401 from 127.0.0.1: Incorrect API key provided: [redacted] (invalid_api_key)");
    assert!(!e.contains(KEY));
    assert_eq!(run(&mut p).unwrap_err(), "Responses stream ended prematurely");
    assert_eq!(run(&mut p).unwrap_err(), "OpenAI Responses: response.failed: boom (server_error)");
    let mut nokey = OpenAIResponses::new("gpt-x", None, &m.base);
    assert_eq!(run(&mut nokey).unwrap_err(), "no OpenAI API key (set OPENAI_API_KEY)");
}

#[test]
fn chat_completions_for_ollama_openrouter_and_deepseek() {
    let chunks = |texts: &[&str]| -> Reply {
        let mut ev: Vec<Value> = texts
            .iter()
            .map(|t| json!({"choices": [{"index": 0, "delta": {"content": t}}]}))
            .collect();
        ev.push(json!({"choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}));
        sse(&ev, true)
    };
    let m = serve(vec![
        chunks(&["move 3 4", "\nclick 3 4\n"]),
        chunks(&["wait 100\n"]),
        chunks(&["done\n"]),
        sse(&[json!({"error": {"message": "XML syntax error on line 3: unexpected EOF"}})], false),
    ]);
    let base = format!("{}/v1", m.base);
    let mut ollama = ChatCompletions::new("ollama", "qwen3-vl:8b", None, &base, true, "");
    assert_eq!(ollama.coordinate_space(), "norm1000");
    assert_eq!(run(&mut ollama).unwrap(), "move 3 4\nclick 3 4\n");
    let mut openrouter = ChatCompletions::new("openrouter", "google/gemini-2.5-flash", Some(KEY.into()), &base, false, "high");
    assert_eq!(run(&mut openrouter).unwrap(), "wait 100\n");
    let mut deepseek = ChatCompletions::new("deepseek", "deepseek-flash", Some(KEY.into()), &base, false, "");
    assert_eq!(run(&mut deepseek).unwrap(), "done\n");
    let e = run(&mut ollama).unwrap_err();
    assert_eq!(e, "ollama error: XML syntax error on line 3: unexpected EOF");
    assert!(skynet_brain::provider::unreadable_reply(&e));

    let reqs = m.requests.lock().unwrap().clone();
    assert!(reqs.iter().all(|r| r.path == "/v1/chat/completions"));
    let (o, or, ds) = (reqs[0].json(), reqs[1].json(), reqs[2].json());
    assert_eq!(reqs[0].header("authorization"), None);
    assert_eq!((o["reasoning_effort"].clone(), o["think"].clone()), (json!("none"), json!(false)));
    assert_eq!(o["messages"], chat_payload("x", &request().messages, &request().images, 600)["messages"]);
    assert_eq!(reqs[1].header("x-title"), Some("SkyNet"));
    assert_eq!(or["reasoning"], json!({"enabled": false}));
    assert_eq!(or["usage"], json!({"include": true}));
    assert!(or.get("reasoning_effort").is_none(), "OpenRouter never sends the config effort");
    assert_eq!(ds["thinking"], json!({"type": "disabled"}));
    let mut missing = ChatCompletions::new("openrouter", "x", None, &base, false, "");
    assert_eq!(run(&mut missing).unwrap_err(), "no OpenRouter API key (set OPENROUTER_API_KEY)");
}

#[test]
fn anthropic_messages_stream() {
    let m = serve(vec![
        sse(
            &[
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
                json!({"type": "content_block_start", "index": 0}),
                json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "say \"hi\"\n"}}),
                json!({"type": "content_block_delta", "delta": {"type": "input_json_delta", "partial_json": "{"}}),
                json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "done\n"}}),
                json!({"type": "message_delta", "usage": {"output_tokens": 4}}),
                json!({"type": "message_stop"}),
            ],
            false,
        ),
        sse(&[json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}})], false),
        sse(&[json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "x"}})], false),
    ]);
    let mut p = Anthropic::new("test-model", Some(KEY.into()), &format!("{}/v1", m.base));
    assert_eq!(run(&mut p).unwrap(), "say \"hi\"\ndone\n");
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!(r.path, "/v1/messages");
    assert_eq!(r.header("x-api-key"), Some(KEY));
    assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(r.json(), anthropic_payload("test-model", &request().messages, &request().images, 600));
    assert_eq!(run(&mut p).unwrap_err(), "Anthropic error: overloaded_error");
    assert_eq!(run(&mut p).unwrap_err(), "Anthropic stream ended before message_stop");
}

#[test]
fn gemini_stream_and_the_thinking_retry() {
    let m = serve(vec![
        error(400, r#"{"error": {"code": 400, "message": "thinking level is not supported", "status": "INVALID_ARGUMENT"}}"#),
        sse(
            &[
                json!({"candidates": [{"content": {"parts": [{"text": "plan", "thought": true}, {"text": "click 500 500\n"}]}}]}),
                json!({"candidates": [{"content": {"parts": [{"text": "done\n"}]}}], "usageMetadata": {"promptTokenCount": 7}}),
            ],
            false,
        ),
        sse(&[json!({"error": {"status": "RESOURCE_EXHAUSTED", "message": "quota"}})], false),
    ]);
    let mut p = Gemini::new("models/gemini-3.1-flash-lite", Some(KEY.into()), &format!("{}/v1beta", m.base));
    assert_eq!(p.name(), "gemini:gemini-3.1-flash-lite");
    assert_eq!(p.coordinate_space(), "norm1000");
    assert_eq!(run(&mut p).unwrap(), "click 500 500\ndone\n");
    assert_eq!(run(&mut p).unwrap_err(), "Gemini error: RESOURCE_EXHAUSTED: quota");
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs[0].path, "/v1beta/models/gemini-3.1-flash-lite:streamGenerateContent?alt=sse");
    assert_eq!(reqs[0].header("x-goog-api-key"), Some(KEY));
    assert_eq!(reqs[0].json()["generationConfig"]["thinkingConfig"], json!({"thinkingLevel": "minimal"}));
    assert!(reqs[1].json()["generationConfig"].get("thinkingConfig").is_none(), "retried without thinking");
    assert!(reqs[2].json()["generationConfig"].get("thinkingConfig").is_none(), "and kept it off");
    assert_eq!(reqs[1].json()["systemInstruction"], json!({"parts": [{"text": "SYS"}]}));
}

/// Gemini keys of both shapes (classic "AIza", and AI Studio's newer auth
/// keys, "AQ."): sent in the x-goog-api-key header, never in the URL, and
/// never in an error.
#[test]
fn gemini_keys_of_both_shapes_go_in_the_header_never_the_url() {
    for key in ["AIzaSyA1234567890abcdefghijklmnopqrstu", "AQ.Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6Xe0Ua2Io9Kl3By7Tw1Zv5Rs"] {
        let bad_key = error(400, &format!(r#"{{"error": {{"code": 400, "message": "API key not valid: {key}", "status": "INVALID_ARGUMENT"}}}}"#));
        let m = serve(vec![
            sse(&[json!({"candidates": [{"content": {"parts": [{"text": "done\n"}]}}]})], false),
            // A 400 is tried once more without the thinking setting.
            bad_key.clone(),
            bad_key,
            error(200, r#"{"candidates": [{"content": {"parts": [{"text": "open the menu"}]}, "finishReason": "STOP"}]}"#),
        ]);
        let base = format!("{}/v1beta", m.base);
        let mut p = Gemini::new("gemini-3.1-flash-lite", Some(key.into()), &base);
        assert_eq!(run(&mut p).unwrap(), "done\n");
        let e = run(&mut p).unwrap_err();
        assert!(e.contains("API key not valid: [redacted]") && !e.contains(&key[3..20]), "{e}");
        // Speech to text through Gemini.
        let stt = skynet_brain::stt::GeminiTranscription::new("gemini-3.5-flash-lite", Some(key.into()), &base, "");
        let pcm: Vec<u8> = (0..4800i16).flat_map(|i| (i % 300 * 30).to_le_bytes()).collect();
        assert_eq!(skynet_brain::stt::Stt::transcribe(&stt, &pcm, 24_000).unwrap(), "open the menu");
        let reqs = m.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[3].path, "/v1beta/models/gemini-3.5-flash-lite:generateContent");
        for r in &reqs {
            assert_eq!(r.header("x-goog-api-key"), Some(key), "{}", r.path);
            assert!(!r.path.contains(&key[3..20]) && !r.path.contains("key="), "the key is in the URL: {}", r.path);
            assert!(r.header("authorization").is_none());
        }
    }
}

#[test]
fn structured_decisions_from_any_provider() {
    let answer = |text: &str| sse(&[json!({"choices": [{"delta": {"content": text}}]})], true);
    let m = serve(vec![
        answer("```json\n{\"answers\": [{\"name\": \"risk\", \"type\": \"score\", \"score\": 3}, {\"name\": \"step_done\", \"type\": \"predicate\", \"probability\": 0.8}]}\n```"),
        answer("I think it is fine."),
        answer("{\"answers\": [{\"name\": \"risk\", \"type\": \"score\", \"score\": 9}]}"),
    ]);
    let p = ChatCompletions::new("ollama", "qwen3-vl:8b", None, &format!("{}/v1", m.base), true, "");
    let mut d = StructuredDecider::new(Box::new(p));
    assert_eq!(d.name(), "structured:ollama:qwen3-vl:8b");
    let qs = [risk(5), step_done()];
    let a = d.decide(&qs, "Proposed action: click 1 2", &[image()], None).unwrap();
    assert_eq!((a[0].score, a[1].probability), (Some(3.0), Some(0.8)));
    assert!(matches!(d.decide(&qs, "x", &[], None), Err(skynet_brain::decider::DecideError::Malformed(_))));
    assert!(matches!(d.decide(&[risk(5)], "x", &[], None), Err(skynet_brain::decider::DecideError::Malformed(_))));
    let r = m.requests.lock().unwrap()[0].json();
    assert_eq!(r["messages"][0]["content"], skynet_brain::decide_text::STRUCTURED_PROMPT);
    assert_eq!(r["max_tokens"], 4000);
    // The user message is Python's json.dumps of the same questions.
    let qs3 = [risk(5), step_done(), target(vec!["Send".into(), "Cancel".into()])];
    assert_eq!(
        structured_payload(&qs3, "Proposed action: click 1 2\nTask: envoyer \u{e0} Ana"),
        fixtures()["structured_payload"].as_str().unwrap()
    );
}

#[test]
fn groq_and_mistral_answer_decisions() {
    let answer = r#"{"answers": [{"name": "step_done", "type": "predicate", "probability": 0.8}]}"#;
    for (vendor, model, limit) in
        [("groq", "qwen/qwen3.8-27b", "max_completion_tokens"), ("mistral", "mistral-small-latest", "max_tokens")]
    {
        let m = serve(vec![sse(&[json!({"choices": [{"delta": {"content": answer}, "finish_reason": "stop"}]})], true)]);
        let cfg = skynet_brain::Config {
            base_urls: [(vendor.to_string(), format!("{}/v1", m.base))].into_iter().collect(),
            // Cargo sets this for every test run; the mock server ignores the key.
            key_envs: [(vendor.to_string(), vec!["CARGO_PKG_NAME".to_string()])].into_iter().collect(),
            ..Default::default()
        };
        let mut d = skynet_brain::decider::get_decider(&format!("structured:{vendor}:{model}"), &cfg).unwrap();
        assert_eq!(d.decide(&[step_done()], "t", &[image()], None).unwrap()[0].probability, Some(0.8));
        let body = m.requests.lock().unwrap()[0].json();
        assert_eq!((body[limit].clone(), body["reasoning_effort"].clone()), (json!(4000), json!("none")), "{vendor}");
        assert!(body.get("stream_options").is_none());
    }
}

#[test]
fn vercel_gateway_tool_calls_and_payloads_match_python() {
    let f = fixtures();
    let click: &[&str] = &["x", "y"];
    for c in f["vercel"]["tool_call_line"].as_array().unwrap() {
        let tools: &[(&str, &[&str])] = if c[2] == true { &[("click", click)] } else { &[] };
        let got = skynet_brain::provider::tool_call_line(c[0].as_str().unwrap(), c[1].as_str().unwrap(), tools);
        assert_eq!(got, c[3].as_str().unwrap(), "{c}");
    }
    let base = format!("{}/v1", "http://127.0.0.1:9");
    let p = ChatCompletions::new("vercel", "google/gemini-3.1-flash-lite", Some(KEY.into()), &base, true, "high");
    let mut i = 0;
    for m in [request().messages, vec![Message::new("system", "SYS")]] {
        for images in [vec![], vec![image()]] {
            let req = Request { messages: m.clone(), images, max_tokens: 600, timeout: None };
            assert_eq!(p.payload(&req), f["vercel"]["payload"][i], "{i}");
            i += 1;
        }
    }
}

/// What `payload` builds for the fixtures' messages and images (`_bodies` in gen_fixtures.py).
fn bodies(p: &ChatCompletions) -> Vec<Value> {
    let five: Vec<Image> =
        (0..5).map(|i| Image { jpeg: Arc::new(i.to_string().into_bytes()), width: 1280, height: 720 }).collect();
    let mut out = vec![];
    for messages in [request().messages, vec![Message::new("system", "SYS")]] {
        for images in [vec![], vec![image()], five.clone()] {
            out.push(p.payload(&Request { messages: messages.clone(), images, max_tokens: 600, timeout: None }));
        }
    }
    out
}

#[test]
fn groq_payloads_match_python() {
    let f = fixtures()["groq"].clone();
    assert_eq!(f.as_object().unwrap().len(), 2);
    for (model, want) in f.as_object().unwrap() {
        let p = ChatCompletions::new("groq", model, Some(KEY.into()), "http://127.0.0.1:9/v1", true, "high");
        assert_eq!(json!(bodies(&p)), *want, "{model}");
        // Which images to leave out is the planner's to say, in its text.
        assert_eq!(p.max_images(), Some(3));
    }
}

#[test]
fn mistral_payloads_match_python() {
    let f = &fixtures()["mistral"];
    for (model, want) in f["payload"].as_object().unwrap() {
        let p = ChatCompletions::new("mistral", model, Some(KEY.into()), "http://127.0.0.1:9/v1", true, "high");
        assert_eq!(json!(bodies(&p)), *want, "{model}");
    }
    assert_eq!(f["payload"].as_object().unwrap().len(), 3);
    for c in f["effort"].as_array().unwrap() {
        let model = c[0].as_str().unwrap();
        let p = ChatCompletions::new("mistral", model, None, "http://127.0.0.1:9/v1", false, "");
        assert_eq!(p.payload(&request()).get("reasoning_effort").cloned().unwrap_or_default(), c[1], "{model}");
    }
}

/// Mistral's stream: chunks while the model reasons, then plain text; the
/// counts on the last event, though none were asked for.
#[test]
fn mistral_streams_its_answer_and_never_its_reasoning() {
    let think = json!({"type": "thinking", "thinking": [{"type": "text", "text": "click 9 9\n"}]});
    let delta = |content: Value| json!({"choices": [{"index": 0, "delta": {"content": content}, "finish_reason": null}], "usage": null});
    let m = serve(vec![sse(
        &[
            delta(json!("")),
            delta(json!([think])),
            delta(json!([think, {"type": "reference", "text": "click 8 8\n"}, {"type": "text", "text": "click 1 "}])),
            json!({"choices": [{"index": 0, "delta": {"content": "2\n"}, "finish_reason": "stop"}],
                   "usage": {"prompt_tokens": 19, "completion_tokens": 7, "total_tokens": 26}}),
        ],
        true,
    )]);
    let mut p = ChatCompletions::new("mistral", "mistral-large-4-0", Some(KEY.into()), &format!("{}/v1", m.base), false, "");
    assert_eq!(run(&mut p).unwrap(), "click 1 2\n");
    let served = p.served();
    assert_eq!((p.cut(), served.input_tokens, served.output_tokens), (None, Some(19), Some(7)));
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!((r.path.as_str(), r.header("authorization")), ("/v1/chat/completions", Some(format!("Bearer {KEY}").as_str())));
    // Mistral refuses a request with a field it does not know.
    let body = r.json();
    let fields: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(fields, ["max_tokens", "messages", "model", "reasoning_effort", "stream", "temperature"]);
}

/// A "-latest" name moves to newer models, which may refuse the effort.
#[test]
fn mistral_is_asked_again_without_an_effort_the_model_refuses() {
    let refused = || error(400, r#"{"object": "error", "message": "reasoning_effort none is not supported", "code": "3051"}"#);
    let done = || sse(&[json!({"choices": [{"delta": {"content": "done\n"}, "finish_reason": "stop"}]})], true);
    // Refused both times: not the effort's fault, so the next turn tries it again.
    // Nor when the second try fails for a moment: nobody knows whose fault it was.
    let busy = error(429, r#"{"object": "error", "message": "Rate limit exceeded", "type": "rate_limited", "code": "1300"}"#);
    let field = error(422, r#"{"detail": [{"loc": ["body", "reasoning_effort"], "msg": "Input should be 'low'"}]}"#);
    let m = serve(vec![refused(), refused(), refused(), busy, field, done(), done()]);
    let mut p = ChatCompletions::new("mistral", "mistral-small-latest", Some(KEY.into()), &m.base, false, "");
    let e = call(&mut p).unwrap_err();
    assert!(e.text.contains("3051") && !e.transient(), "{e:?}");
    assert!(call(&mut p).unwrap_err().transient());
    assert_eq!((run(&mut p).unwrap(), run(&mut p).unwrap()), ("done\n".into(), "done\n".into()));
    let sent: Vec<Value> = m.requests.lock().unwrap().iter().map(|r| r.json()["reasoning_effort"].clone()).collect();
    let none = json!("none");
    assert_eq!(sent, [none.clone(), Value::Null, none.clone(), Value::Null, none, Value::Null, Value::Null]);
}

#[test]
fn vercel_gateway_streams_text_then_tool_call_lines() {
    let args = r#"{"x": 120, "y": 340}"#;
    let (a, b) = args.split_at(args.len() / 2);
    let call = |part: Value| json!({"choices": [{"delta": {"tool_calls": [part]}}]});
    let m = serve(vec![
        sse(
            &[
                json!({"choices": [{"delta": {"role": "assistant", "content": "Clicking Apply."}}]}),
                call(json!({"index": 0, "id": "call_1", "type": "function", "function": {"name": "click", "arguments": a}})),
                call(json!({"index": 0, "function": {"arguments": b}})),
                json!({"choices": [], "usage": {"prompt_tokens": 900, "completion_tokens": 12}}),
            ],
            true,
        ),
        error(401, &format!(r#"{{"error": {{"message": "invalid key {KEY} (Authorization: Bearer {KEY})", "type": "auth"}}}}"#)),
        sse(&[json!({"error": {"message": format!("invalid key {KEY}"), "type": "auth"}})], false),
    ]);
    let cfg = skynet_brain::Config {
        base_urls: [("vercel".to_string(), format!("{}/v1", m.base))].into_iter().collect(),
        key_envs: [("vercel".to_string(), vec!["SKYNET_TEST_VERCEL_KEY_UNSET".to_string()])].into_iter().collect(),
        ..Default::default()
    };
    let mut p = ChatCompletions::new("vercel", "google/gemini-3.1-flash-lite", Some(KEY.into()), &format!("{}/v1", m.base), false, "");
    let out = run(&mut p).unwrap();
    assert!(out.starts_with("Clicking Apply."), "{out}");
    assert_eq!(out.lines().last(), Some("click 120 340"));
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!(r.path, "/v1/chat/completions");
    assert_eq!(r.header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    let body = r.json();
    assert_eq!((body["model"].clone(), body["stream"].clone()), (json!("google/gemini-3.1-flash-lite"), json!(true)));
    let parts = &body["messages"].as_array().unwrap().last().unwrap()["content"];
    assert!(parts[0]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));
    assert_eq!(parts[1], json!({"type": "text", "text": "do it"}));
    // Errors never carry the key, in the HTTP status or in the stream.
    let e = run(&mut p).unwrap_err();
    assert!(e.contains("401") && !e.contains(KEY), "{e}");
    let e = run(&mut p).unwrap_err();
    assert!(e.starts_with("vercel error: ") && !e.contains(KEY), "{e}");
    // A named model and a key are needed; the gateway's URL is the default.
    assert!(skynet_brain::provider::get_provider("vercel:", &cfg).err().unwrap().contains("needs a model"));
    let mut nokey = skynet_brain::provider::get_provider("vercel:openai/gpt-6-luna", &cfg).unwrap();
    assert_eq!(run(&mut *nokey).unwrap_err(), "no Vercel AI Gateway key (set AI_GATEWAY_API_KEY)");
    assert_eq!(skynet_brain::Config::default().base_url("vercel").unwrap(), "https://ai-gateway.vercel.sh/v1");
}

/// The newer Claude and GPT models think before every answer, at medium or
/// high effort unless told: slow, and it used up the whole reply.
#[test]
fn models_that_think_first_are_asked_to_be_quick() {
    let done = || sse(&[json!({"type": "message_stop"})], false);
    let refused = || error(400, r#"{"error": {"message": "output_config is not supported"}}"#);
    let m = serve(vec![done(), refused(), done(), done()]);
    let base = format!("{}/v1", m.base);
    let mut p = Anthropic::new("claude-haiku-5-5", Some(KEY.into()), &base);
    run(&mut p).unwrap();
    // A model that will not take it is asked plainly, once and from then on.
    run(&mut p).unwrap();
    run(&mut p).unwrap();
    let sent: Vec<Value> = m.requests.lock().unwrap().iter().map(|r| r.json()).collect();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0]["output_config"], json!({"effort": "low"}));
    assert_eq!(sent[0]["system"][0]["cache_control"], json!({"type": "ephemeral"}));
    let plain = anthropic_payload("claude-haiku-5-5", &request().messages, &request().images, 600);
    assert_eq!(sent[0]["messages"], plain["messages"]);
    assert_eq!((sent[1]["output_config"].is_null(), &sent[2], &sent[3]), (false, &plain, &plain));

    for (model, takes) in [
        ("claude-haiku-5-5", true),
        ("claude-sonnet-5-5", true),
        ("claude-opus-5-5", true),
        ("claude-fable-5-2", true),
        ("claude-opus-4-5-20251101", true),
        ("claude-haiku-4-5-20251001", false),
        ("claude-sonnet-4-5", false),
        ("claude-opus-4-20250514", false),
        ("test-model", false),
    ] {
        assert_eq!(skynet_brain::provider::claude_takes_effort(model), takes, "{model}");
    }

    let ok = || sse(&[json!({"type": "response.output_text.delta", "delta": "done\n"}), json!({"type": "response.completed"})], false);
    let m = serve(vec![ok(), refused(), ok(), ok()]);
    let mut p = OpenAIResponses::new("gpt-6-luna", Some(KEY.into()), &format!("{}/v1", m.base));
    for _ in 0..3 {
        assert_eq!(run(&mut p).unwrap(), "done\n");
    }
    let sent: Vec<Value> = m.requests.lock().unwrap().iter().map(|r| r.json()["reasoning"].clone()).collect();
    assert_eq!(sent, [json!({"effort": "low"}), json!({"effort": "low"}), Value::Null, Value::Null]);
    assert!(skynet_brain::Config::default().max_tokens >= 4000, "room to think and still answer");
}

/// The request body `spec` really sends, as text, with `openrouter_providers`
/// set to `order`.
fn sent_body(spec: &str, order: &[&str]) -> String {
    let m = serve(vec![sse(&[json!({"choices": [{"delta": {"content": "done\n"}}]})], true)]);
    let (vendor, _) = spec.split_once(':').unwrap();
    let cfg = skynet_brain::Config {
        base_urls: [(vendor.to_string(), format!("{}/v1", m.base))].into_iter().collect(),
        // Cargo sets this for every test run; the mock server ignores the key.
        key_envs: [(vendor.to_string(), vec!["CARGO_PKG_NAME".to_string()])].into_iter().collect(),
        openrouter_providers: order.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let mut p = skynet_brain::provider::get_provider(spec, &cfg).unwrap();
    assert_eq!(run(&mut *p).unwrap(), "done\n");
    let r = m.requests.lock().unwrap();
    assert_eq!(r.len(), 1);
    r[0].body.clone()
}

/// What each OpenAI-compatible provider is sent when nothing is configured,
/// byte for byte: `extra` is what sorts between `model` and `stream`.
fn default_body(model: &str, limit: &str, extra: &str, tail: &str) -> String {
    format!(
        "{{\"{limit}\":600,\"messages\":[{{\"content\":\"SYS\",\"role\":\"system\"}},{{\"content\":[{{\"image_url\":\
         {{\"url\":\"data:image/jpeg;base64,{}\"}},\"type\":\"image_url\"}},{{\"text\":\"do it\",\"type\":\"text\"}}],\
         \"role\":\"user\"}}],\"model\":\"{model}\",{extra}\"stream\":true,{tail}}}",
        image().b64()
    )
}

const OPENROUTER_EXTRA: &str = "\"reasoning\":{\"enabled\":false},";
const OPENROUTER_TAIL: &str = "\"stream_options\":{\"include_usage\":true},\"temperature\":0.2,\"usage\":{\"include\":true}";

#[test]
fn with_no_provider_order_the_openrouter_body_is_unchanged() {
    assert_eq!(
        sent_body("openrouter:google/gemini-3.1-flash-lite", &[]),
        default_body("google/gemini-3.1-flash-lite", "max_tokens", OPENROUTER_EXTRA, OPENROUTER_TAIL)
    );
}

#[test]
fn a_provider_order_is_sent_to_openrouter_in_order_and_nothing_else_changes() {
    let with = |list: &str| format!("\"provider\":{{\"order\":[{list}]}},{OPENROUTER_EXTRA}");
    let spec = "openrouter:google/gemini-3.1-flash-lite";
    for (order, list) in [
        (["google-ai-studio", "google-vertex/global"], "\"google-ai-studio\",\"google-vertex/global\""),
        (["google-vertex/global", "google-ai-studio"], "\"google-vertex/global\",\"google-ai-studio\""),
    ] {
        assert_eq!(
            sent_body(spec, &order),
            default_body("google/gemini-3.1-flash-lite", "max_tokens", &with(list), OPENROUTER_TAIL)
        );
    }
}

#[test]
fn a_provider_order_is_never_sent_to_another_service() {
    let order = ["google-ai-studio", "google-vertex/global"];
    let plain = "\"stream_options\":{\"include_usage\":true},\"temperature\":0.2";
    assert_eq!(sent_body("groq:m1", &order), default_body("m1", "max_completion_tokens", "", "\"temperature\":0.2"));
    assert_eq!(sent_body("mistral:m1", &order), default_body("m1", "max_tokens", "", "\"temperature\":0.2"));
    assert_eq!(
        sent_body("ollama:m1", &order),
        default_body("m1", "max_tokens", "", plain).replace("\"stream\":true", "\"reasoning_effort\":\"none\",\"stream\":true")
            .replace("\"temperature\":0.2", "\"temperature\":0.2,\"think\":false")
    );
    for spec in ["lmstudio:m1", "vllm:m1", "openai-compatible:m1", "vercel:m1"] {
        assert_eq!(sent_body(spec, &order), default_body("m1", "max_tokens", "", plain), "{spec}");
    }
    let deepseek = format!("{plain},\"thinking\":{{\"type\":\"disabled\"}}");
    assert_eq!(sent_body("deepseek:m1", &order), default_body("m1", "max_tokens", "", &deepseek));
    // OpenAI's own adapter does not share the builder: the same body with and without the setting.
    let openai = |order: &[&str]| {
        let m = serve(vec![sse(&[json!({"type": "response.completed"})], false)]);
        let cfg = skynet_brain::Config {
            base_urls: [("openai".to_string(), format!("{}/v1", m.base))].into_iter().collect(),
            key_envs: [("openai".to_string(), vec!["CARGO_PKG_NAME".to_string()])].into_iter().collect(),
            openrouter_providers: order.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        run(&mut *skynet_brain::provider::get_provider("openai:m1", &cfg).unwrap()).unwrap();
        m.requests.lock().unwrap()[0].body.clone()
    };
    assert_eq!(openai(&order), openai(&[]));
    assert!(!openai(&order).contains("google-ai-studio"));
}

/// What a stream says about who answered and how much it read and wrote, in
/// the shape OpenRouter sends: `provider` on every event, the counts on the last.
#[test]
fn the_backend_and_token_counts_of_a_reply_are_kept() {
    let text = |t: &str| json!({"provider": "Made Up Cloud", "choices": [{"index": 0, "delta": {"content": t}}], "usage": null});
    let last = |provider: Value, usage: Value| json!({"provider": provider, "choices": [], "usage": usage});
    let good = json!({"prompt_tokens": 2100, "completion_tokens": 31, "cost": 0.0004,
                      "prompt_tokens_details": {"cached_tokens": 1900}, "completion_tokens_details": {"reasoning_tokens": 0}});
    let m = serve(vec![
        sse(&[text("wait 1\n"), text("done\n"), last(json!("Made Up Cloud"), good.clone())], true),
        // Nothing of the last reply is left when the next one says nothing.
        sse(&[json!({"choices": [{"delta": {"content": "wait 1\ndone\n"}}]})], true),
        // Malformed: the text is the same and nothing is recorded.
        sse(&[json!({"provider": 7, "choices": [{"delta": {"content": "wait 1\ndone\n"}}], "usage": "many"})], true),
        sse(
            &[
                json!({"provider": "x".repeat(65), "choices": [{"delta": {"content": "wait 1\n"}}]}),
                json!({"provider": "a\nb", "choices": [{"delta": {"content": "done\n"}}]}),
                last(json!(" "), json!({"prompt_tokens": -5, "completion_tokens": 3})),
                last(json!(null), json!({"prompt_tokens": 5})),
            ],
            true,
        ),
        // Counts with no (or a bad) cached count: that one alone stays unknown.
        sse(
            &[
                json!({"choices": [{"delta": {"content": "wait 1\ndone\n"}}]}),
                last(json!("Made Up Cloud"), json!({"prompt_tokens": 5, "completion_tokens": 0, "prompt_tokens_details": {"cached_tokens": "2"}})),
            ],
            true,
        ),
    ]);
    let base = format!("{}/v1", m.base);
    let served = |by: Option<&str>, input, output, cached| Served {
        by: by.map(str::to_string),
        input_tokens: input,
        output_tokens: output,
        cached_tokens: cached,
    };
    let mut p = ChatCompletions::new("openrouter", "x/y", Some(KEY.into()), &base, false, "");
    assert_eq!(p.served(), Served::default());
    for want in [
        served(Some("Made Up Cloud"), Some(2100), Some(31), Some(1900)),
        Served::default(),
        Served::default(),
        Served::default(),
        served(Some("Made Up Cloud"), Some(5), Some(0), None),
    ] {
        assert_eq!(run(&mut p).unwrap(), "wait 1\ndone\n");
        assert_eq!(p.served(), want);
    }
    // Another server's own `provider` field means nothing here; its counts do.
    let m = serve(vec![sse(&[text("done\n"), last(json!("Made Up Cloud"), good)], true)]);
    let mut local = ChatCompletions::new("vllm", "m1", None, &format!("{}/v1", m.base), false, "");
    assert_eq!(run(&mut local).unwrap(), "done\n");
    assert_eq!(local.served(), served(None, Some(2100), Some(31), Some(1900)));
}
