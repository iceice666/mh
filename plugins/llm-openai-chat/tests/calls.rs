//! Calls against a server in this process that sends recorded shapes.

use contract_llm::{
    Block, Effort, LlmError, LlmErrorKind, LlmSink, Message, Protocol, ProtocolReply, StopReason,
    ToolSpec,
};
use contract_session::ToolCallId;
use llm_openai_chat::LlmOpenaiChat;
use llm_testkit::{http, request, serve, start};
use serde_json::{Value, json};

async fn call(answer: String) -> (Result<ProtocolReply, LlmError>, String) {
    llm_testkit::call(LlmOpenaiChat, Protocol::OpenaiChat, answer).await
}

/// The stream of this protocol ends with something that is not JSON.
fn sse(events: &[Value]) -> String {
    format!("{}data: [DONE]\n\n", llm_testkit::sse(events))
}

fn delta(delta: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]})
}

fn finish(reason: &str) -> Value {
    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]})
}

fn tool(id: &str, name: &str, arguments: &str) -> Block {
    Block::ToolCall {
        id: ToolCallId::new(id),
        name: name.into(),
        arguments: arguments.into(),
    }
}

fn text(text: &str) -> Block {
    Block::Text {
        text: text.into(),
        phase: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_is_put_together() {
    let part = |index, id: Value, name: Value, arguments| {
        let function = json!({"name": name, "arguments": arguments});
        delta(json!({"tool_calls": [{"index": index, "id": id, "function": function}]}))
    };
    let answer = sse(&[
        delta(json!({"role": "assistant", "content": null, "reasoning_content": "Let "})),
        delta(json!({"content": "I'll "})),
        // The reasoning goes on after the text began.
        delta(json!({"reasoning_content": "me", "content": ""})),
        delta(json!({"reasoning_details": [{"n": 1}]})),
        delta(json!({"reasoning_details": [{"n": 2}]})),
        delta(json!({"content": "read"})),
        part(0, json!("a"), json!("read_file"), "{\"path\""),
        part(1, json!("b"), json!("list_dir"), ""),
        part(0, Value::Null, Value::Null, ": 1"),
        part(1, json!("b"), json!("list_dir"), "{}"),
        finish("tool_calls"),
        json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": 20,
            "prompt_tokens_details": {"cached_tokens": 60}}}),
    ]);
    let (result, shown, thought) =
        llm_testkit::call_all(LlmOpenaiChat, Protocol::OpenaiChat, answer).await;
    let reply = result.unwrap();
    assert_eq!(shown, "I'll read");
    assert_eq!(thought, "Let me");
    assert_eq!(reply.stop, StopReason::Done);
    let u = reply.usage;
    assert_eq!((u.input, u.output, u.cache_read), (100, 20, 60));
    let expected = [
        Block::Reasoning {
            data: json!({"reasoning_content": "Let me", "reasoning_details": [{"n": 1}, {"n": 2}]}),
            summary: "Let me".into(),
        },
        text("I'll read"),
        tool("a", "read_file", "{\"path\": 1"),
        tool("b", "list_dir", "{}"),
    ];
    assert_eq!(reply.content, expected);
}

/// Some gateways send the same reasoning in two fields. The user reads it once.
#[tokio::test(flavor = "multi_thread")]
async fn reasoning_in_two_fields_is_shown_once() {
    let answer = sse(&[
        delta(json!({"reasoning": "Hm", "reasoning_content": "Hm"})),
        delta(json!({"reasoning": ".", "reasoning_content": "."})),
        delta(json!({"content": "ok"})),
        finish("stop"),
    ]);
    let (result, _, thought) =
        llm_testkit::call_all(LlmOpenaiChat, Protocol::OpenaiChat, answer).await;
    assert_eq!(thought, "Hm.");
    let expected = Block::Reasoning {
        data: json!({"reasoning": "Hm.", "reasoning_content": "Hm."}),
        summary: "Hm.".into(),
    };
    assert_eq!(result.unwrap().content, [expected, text("ok")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_effort_is_sent() {
    let (runtime, run) = start(LlmOpenaiChat, Protocol::OpenaiChat).await;
    let mut sent = Vec::new();
    for effort in [None, Some("high")] {
        let (url, server) = serve(sse(&[finish("stop")]), false).await;
        let mut request = request(url);
        request.reasoning = true;
        request.effort = effort.map(|effort| Effort(effort.to_string()));
        let result = run.call((request, LlmSink::new(|_| {}))).await;
        result.unwrap().unwrap();
        sent.push(server.await.unwrap().1["reasoning_effort"].clone());
    }
    assert_eq!(sent, [Value::Null, json!("high")]);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_without_an_index_are_kept_apart() {
    let part = |id: &str, arguments: &str| {
        let function = json!({"name": "n", "arguments": arguments});
        delta(json!({"tool_calls": [{"id": id, "function": function}]}))
    };
    let answer = sse(&[
        part("a", "{"),
        part("", "}"),
        part("b", "{}"),
        finish("stop"),
    ]);
    let reply = call(answer).await.0.unwrap();
    assert_eq!(reply.content, [tool("a", "n", "{}"), tool("b", "n", "{}")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_is_sent_back() {
    let (runtime, run) = start(LlmOpenaiChat, Protocol::OpenaiChat).await;
    let (url, server) = serve(sse(&[finish("stop")]), false).await;
    let mut request = request(url);
    let reasoning = |data| Block::Reasoning {
        data,
        summary: "for the user only".into(),
    };
    request.messages = vec![
        Message::User { text: "hi".into() },
        Message::Assistant {
            origin: None,
            content: vec![
                reasoning(json!({"reasoning": "r", "reasoning_details": [1]})),
                text("t"),
                tool("c", "n", "{}"),
            ],
        },
        Message::ToolResult {
            call: ToolCallId::new("c"),
            content: "no".into(),
            is_error: true,
        },
        // From another protocol, and nothing else.
        Message::Assistant {
            origin: None,
            content: vec![reasoning(json!({"type": "reasoning"}))],
        },
        Message::User { text: "go".into() },
    ];
    request.tools = vec![ToolSpec {
        name: "n".into(),
        description: "d".into(),
        parameters: json!({"type": "object"}),
    }];
    let reply = run.call((request, LlmSink::new(|_| {}))).await.unwrap();
    reply.unwrap();
    let (head, body) = server.await.unwrap();
    assert!(head.starts_with("post /v1/chat/completions "), "{head}");
    assert!(head.contains("authorization: bearer the-key"));
    assert!(head.contains("x-extra: 1"));
    let expected = json!({
        "model": "m", "stream": true, "stream_options": {"include_usage": true},
        "messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "t", "reasoning": "r", "reasoning_details": [1],
             "tool_calls": [{"id": "c", "type": "function",
                "function": {"name": "n", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "c", "content": "Error: no"},
            {"role": "user", "content": "go"},
        ],
        "tools": [{"type": "function", "function":
            {"name": "n", "description": "d", "parameters": {"type": "object"}}}],
    });
    assert_eq!(body, expected);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_reply() {
    for (reason, stop) in [
        ("length", StopReason::MaxTokens),
        ("content_filter", StopReason::Other("content_filter".into())),
    ] {
        let reply = call(sse(&[finish(reason)])).await.0.unwrap();
        assert_eq!(reply.stop, stop);
    }

    let overflow = json!({"error": {"message": "why", "code": "context_length_exceeded"}});
    let text = delta(json!({"content": "x"}));
    for (answer, kind) in [
        // Without `[DONE]`, and without a reason.
        (
            llm_testkit::sse(&[text.clone(), finish("stop")]),
            LlmErrorKind::Temporary,
        ),
        (sse(&[text]), LlmErrorKind::Temporary),
        (
            http("400 Bad Request", "", &overflow.to_string()),
            LlmErrorKind::ContextOverflow,
        ),
        (sse(&[overflow]), LlmErrorKind::ContextOverflow),
        (
            http("200 OK", "", "data: {\"choices\": [\n\n"),
            LlmErrorKind::Temporary,
        ),
    ] {
        assert_eq!(call(answer).await.0.unwrap_err().kind, kind);
    }
}
