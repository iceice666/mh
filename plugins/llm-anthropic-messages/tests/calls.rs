//! Calls against a server in this process that sends recorded shapes.

use contract_llm::{
    Block, Effort, LlmError, LlmErrorKind, LlmSink, Message, Protocol, ProtocolReply, StopReason,
    ToolSpec,
};
use contract_session::{SessionId, ToolCallId};
use llm_anthropic_messages::LlmAnthropicMessages;
use llm_testkit::{http, request, serve, sse, start};
use serde_json::{Value, json};

async fn call(answer: String) -> (Result<ProtocolReply, LlmError>, String) {
    llm_testkit::call(LlmAnthropicMessages, Protocol::AnthropicMessages, answer).await
}

fn end(reason: &str) -> [Value; 2] {
    [
        json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 20}}),
        json!({"type": "message_stop"}),
    ]
}

fn text(text: &str) -> Block {
    Block::Text {
        text: text.into(),
        phase: None,
    }
}

fn tool(id: &str, name: &str, arguments: &str) -> Block {
    Block::ToolCall {
        id: ToolCallId::new(id),
        name: name.into(),
        arguments: arguments.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_is_put_together() {
    let start = |index, block| json!({"type": "content_block_start", "index": index, "content_block": block});
    let delta =
        |index, delta| json!({"type": "content_block_delta", "index": index, "delta": delta});
    let mut events = vec![
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 10,
            "cache_read_input_tokens": 60, "cache_creation_input_tokens": 30, "output_tokens": 1}}}),
        // The text of the thinking can be empty. The signature counts.
        start(
            0,
            json!({"type": "thinking", "thinking": "", "signature": ""}),
        ),
        json!({"type": "ping"}),
        delta(0, json!({"type": "thinking_delta", "thinking": ""})),
        delta(0, json!({"type": "signature_delta", "signature": "si"})),
        delta(0, json!({"type": "signature_delta", "signature": "g"})),
        json!({"type": "content_block_stop", "index": 0}),
        start(1, json!({"type": "redacted_thinking", "data": "x"})),
        start(2, json!({"type": "text", "text": ""})),
        delta(2, json!({"type": "text_delta", "text": "I'll "})),
        delta(2, json!({"type": "text_delta", "text": "read"})),
        start(
            3,
            json!({"type": "tool_use", "id": "a", "name": "read_file", "input": {}}),
        ),
        delta(
            3,
            json!({"type": "input_json_delta", "partial_json": "{\"path\""}),
        ),
        delta(
            3,
            json!({"type": "input_json_delta", "partial_json": ": 1}"}),
        ),
        start(
            4,
            json!({"type": "tool_use", "id": "b", "name": "list_dir", "input": {}}),
        ),
    ];
    events.extend(end("tool_use"));
    let (result, shown) = call(sse(&events)).await;
    let reply = result.unwrap();
    assert_eq!(shown, "I'll read");
    assert_eq!(reply.stop, StopReason::Done);
    let u = reply.usage;
    assert_eq!(
        (u.input, u.output, u.cache_read, u.cache_write),
        (100, 20, 60, 30)
    );
    let expected = [
        Block::Reasoning {
            data: json!({"type": "thinking", "thinking": "", "signature": "sig"}),
            summary: String::new(),
        },
        Block::Reasoning {
            data: json!({"type": "redacted_thinking", "data": "x"}),
            summary: String::new(),
        },
        text("I'll read"),
        tool("a", "read_file", "{\"path\": 1}"),
        tool("b", "list_dir", "{}"),
    ];
    assert_eq!(reply.content, expected);
}

/// The shape that Claude sends with `display: summarized`, see `plans/milestones.md`,
/// "推理的強度和摘要的結果".
#[tokio::test(flavor = "multi_thread")]
async fn the_thinking_can_be_read() {
    let start = |index, block| json!({"type": "content_block_start", "index": index, "content_block": block});
    let delta =
        |index, delta| json!({"type": "content_block_delta", "index": index, "delta": delta});
    let thinking = || json!({"type": "thinking", "thinking": "", "signature": ""});
    let mut events = vec![
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
        start(0, thinking()),
        delta(
            0,
            json!({"type": "thinking_delta", "thinking": "The user "}),
        ),
        delta(0, json!({"type": "thinking_delta", "thinking": "asks."})),
        delta(0, json!({"type": "signature_delta", "signature": "s1"})),
        json!({"type": "content_block_stop", "index": 0}),
        start(1, json!({"type": "text", "text": ""})),
        delta(1, json!({"type": "text_delta", "text": "Hi"})),
        start(2, thinking()),
        delta(2, json!({"type": "thinking_delta", "thinking": "Again."})),
    ];
    events.extend(end("end_turn"));
    let answer = sse(&events);
    let (result, shown, thought) =
        llm_testkit::call_all(LlmAnthropicMessages, Protocol::AnthropicMessages, answer).await;
    assert_eq!(shown, "Hi");
    assert_eq!(thought, "The user asks.\n\nAgain.");
    let summaries: Vec<String> = result
        .unwrap()
        .content
        .into_iter()
        .filter_map(|block| match block {
            Block::Reasoning { summary, .. } => Some(summary),
            _ => None,
        })
        .collect();
    assert_eq!(summaries, ["The user asks.", "Again."]);
}

/// Only a model that is known to reason gets `thinking`, and only with a level
/// `output_config`.
#[tokio::test(flavor = "multi_thread")]
async fn the_effort_is_sent() {
    let (runtime, run) = start(LlmAnthropicMessages, Protocol::AnthropicMessages).await;
    let mut bodies = Vec::new();
    for (reasoning, effort) in [(false, Some("high")), (true, None), (true, Some("high"))] {
        let (url, server) = serve(sse(&end("end_turn")), false).await;
        let mut request = request(url);
        request.reasoning = reasoning;
        request.effort = effort.map(|effort| Effort(effort.to_string()));
        let sent = run.call((request, LlmSink::new(|_| {}))).await;
        sent.unwrap().unwrap();
        let (_, body) = server.await.unwrap();
        bodies.push((body["thinking"].clone(), body["output_config"].clone()));
    }
    let thinking = json!({"type": "adaptive", "display": "summarized"});
    assert_eq!(bodies[0], (Value::Null, Value::Null));
    assert_eq!(bodies[1], (thinking.clone(), Value::Null));
    assert_eq!(bodies[2], (thinking, json!({"effort": "high"})));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_is_sent_back() {
    let (runtime, run) = start(LlmAnthropicMessages, Protocol::AnthropicMessages).await;
    let (url, server) = serve(sse(&end("end_turn")), false).await;
    let mut request = request(url);
    let thinking = json!({"type": "thinking", "thinking": "", "signature": "sig"});
    let result = |call: &str, is_error| Message::ToolResult {
        call: ToolCallId::new(call),
        content: "out".into(),
        is_error,
    };
    request.messages = vec![
        Message::User { text: "hi".into() },
        Message::Assistant {
            origin: None,
            content: vec![
                Block::Reasoning {
                    data: thinking.clone(),
                    summary: "for the user only".into(),
                },
                // The API refuses a text without anything in it.
                text("\n\n"),
                tool("a", "n", "{\"x\": 1}"),
                tool("b", "n", "{broken"),
            ],
        },
        result("a", false),
        result("b", true),
        // From another protocol, and nothing else.
        Message::Assistant {
            origin: None,
            content: vec![Block::Reasoning {
                data: json!({"reasoning": "r"}),
                summary: String::new(),
            }],
        },
        Message::User { text: "go".into() },
    ];
    request.tools = vec![ToolSpec {
        name: "n".into(),
        description: "d".into(),
        parameters: json!({"type": "object"}),
    }];
    request.max_output = Some(500);
    let reply = run.call((request, LlmSink::new(|_| {}))).await.unwrap();
    reply.unwrap();
    let (head, body) = server.await.unwrap();
    assert!(head.starts_with("post /v1/messages "), "{head}");
    assert!(head.contains("anthropic-version: 2023-06-01"));
    assert!(head.contains("authorization: bearer the-key"));
    assert!(!head.contains("anthropic-beta"));
    let expected = json!({
        "model": "m", "stream": true, "max_tokens": 500, "system": "sys",
        "cache_control": {"type": "ephemeral"},
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            {"role": "assistant", "content": [
                thinking,
                {"type": "tool_use", "id": "a", "name": "n", "input": {"x": 1}},
                {"type": "tool_use", "id": "b", "name": "n", "input": {}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "a", "content": "out", "is_error": false},
                {"type": "tool_result", "tool_use_id": "b", "content": "out", "is_error": true},
                {"type": "text", "text": "go"},
            ]},
        ],
        "tools": [{"name": "n", "description": "d", "input_schema": {"type": "object"}}],
    });
    assert_eq!(body, expected);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thinking_that_does_not_fit_is_dropped() {
    let (runtime, run) = start(LlmAnthropicMessages, Protocol::AnthropicMessages).await;
    let send = async |session: &str, answer: String| {
        let (url, server) = serve(answer, false).await;
        let mut request = request(url);
        request.session = SessionId::new(session);
        let result = run.call((request, LlmSink::new(|_| {}))).await.unwrap();
        (result, server.await.unwrap())
    };
    let message = "messages.1.content.0: Invalid `signature` in `thinking` block. \
                   The block is bound to a different conversation. Remove the block.";
    let body =
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}});
    let refused = http("400 Bad Request", "", &body.to_string());

    // The server answers only once, so the second try cannot connect.
    let (result, (_, body)) = send("s", refused).await;
    assert_eq!(result.unwrap_err().kind, LlmErrorKind::Temporary);
    assert_eq!(body["thinking"], Value::Null);

    // From now on this session asks for it, and no other one.
    let (result, (head, body)) = send("s", sse(&end("end_turn"))).await;
    result.unwrap();
    assert!(head.contains("anthropic-beta: thinking-binding-controls-2026-08-01"));
    let expected = json!({"type": "adaptive",
        "block_binding": {"prefix_mismatch_behavior": "drop_block"}});
    assert_eq!(body["thinking"], expected);
    let (_, (head, body)) = send("other", sse(&end("end_turn"))).await;
    assert!(!head.contains("anthropic-beta"));
    assert_eq!(body["thinking"], Value::Null);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_told_apart() {
    let error = |kind: &str, message: &str| json!({"type": "error", "error": {"type": kind, "message": message}});
    let long = error("invalid_request_error", "prompt is too long: 3 > 2").to_string();
    for (answer, kind) in [
        (
            http("400 Bad Request", "", &long),
            LlmErrorKind::ContextOverflow,
        ),
        (http("529 Overloaded", "", ""), LlmErrorKind::Temporary),
        (
            sse(&[error("overloaded_error", "busy")]),
            LlmErrorKind::Temporary,
        ),
        (
            sse(&[error("invalid_request_error", "no")]),
            LlmErrorKind::Refused,
        ),
        (
            sse(&[json!({"type": "message_stop"})]),
            LlmErrorKind::Temporary,
        ),
        (sse(&end("end_turn")[..1]), LlmErrorKind::Temporary),
    ] {
        let got = call(answer.clone()).await.0.unwrap_err();
        assert_eq!(got.kind, kind, "{answer}");
    }
    for (reason, stop) in [
        ("max_tokens", StopReason::MaxTokens),
        ("refusal", StopReason::Other("refusal".into())),
    ] {
        assert_eq!(call(sse(&end(reason))).await.0.unwrap().stop, stop);
    }
}
