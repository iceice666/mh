//! Calls against a server in this process that sends recorded shapes.

use std::time::Duration;

use contract_auth::AuthKind;
use contract_llm::{
    Block, Effort, LlmError, LlmErrorKind, LlmSink, Message, Protocol, ProtocolReply, StopReason,
    ToolSpec,
};
use contract_session::ToolCallId;
use llm_openai_responses::LlmOpenaiResponses;
use llm_testkit::{http, request, serve, sse, start};
use serde_json::json;

async fn call(answer: String) -> (Result<ProtocolReply, LlmError>, String) {
    llm_testkit::call(LlmOpenaiResponses, Protocol::OpenaiResponses, answer).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_is_put_together() {
    let reasoning =
        json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "x"});
    let answer = sse(&[
        json!({"type": "response.created", "response": {}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
        json!({"type": "response.output_text.delta", "output_index": 1, "delta": "I'll "}),
        json!({"type": "response.output_text.delta", "output_index": 1, "delta": "read"}),
        // The items finish in another order than they began.
        json!({"type": "response.output_item.done", "output_index": 2, "item":
            {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\": 1"}}),
        json!({"type": "response.output_item.done", "output_index": 1, "item":
            {"type": "message", "phase": "commentary", "content": [{"type": "output_text", "text": "I'll read"}]}}),
        json!({"type": "response.something_new"}),
        json!({"type": "response.completed", "response": {"usage": {"input_tokens": 100, "output_tokens": 20,
            "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 4}}}}),
    ]);
    let (result, text) = call(answer).await;
    let reply = result.unwrap();
    assert_eq!(text, "I'll read");
    assert_eq!(reply.stop, StopReason::Done);
    let u = reply.usage;
    assert_eq!(
        (u.input, u.output, u.cache_read, u.cache_write),
        (100, 20, 60, 4)
    );
    let expected = [
        Block::Reasoning {
            data: reasoning,
            summary: String::new(),
        },
        Block::Text {
            text: "I'll read".into(),
            phase: Some("commentary".into()),
        },
        Block::ToolCall {
            id: ToolCallId::new("call_1"),
            name: "read_file".into(),
            arguments: "{\"path\": 1".into(),
        },
    ];
    assert_eq!(reply.content, expected);
}

/// The shape of a summary, see `plans/milestones.md`, "推理的強度和摘要的結果".
#[tokio::test(flavor = "multi_thread")]
async fn the_summary_of_the_reasoning_can_be_read() {
    let part = |index: u64| json!({"type": "response.reasoning_summary_part.added", "output_index": 0, "summary_index": index});
    let delta = |text: &str| json!({"type": "response.reasoning_summary_text.delta", "output_index": 0, "delta": text});
    let reasoning = json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "x",
        "summary": [{"type": "summary_text", "text": "First part."}, {"type": "summary_text", "text": "Second."}]});
    let answer = sse(&[
        part(0),
        delta("First "),
        delta("part."),
        part(1),
        delta("Second."),
        json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
        json!({"type": "response.output_text.delta", "output_index": 1, "delta": "Hi"}),
        json!({"type": "response.completed", "response": {}}),
    ]);
    let (result, shown, thought) =
        llm_testkit::call_all(LlmOpenaiResponses, Protocol::OpenaiResponses, answer).await;
    assert_eq!(shown, "Hi");
    assert_eq!(thought, "First part.\n\nSecond.");
    let expected = Block::Reasoning {
        data: reasoning,
        summary: "First part.\n\nSecond.".into(),
    };
    assert_eq!(result.unwrap().content, [expected]);
}

/// A model that does not reason refuses the field, so it gets none.
#[tokio::test(flavor = "multi_thread")]
async fn the_effort_is_sent() {
    let (runtime, run) = start(LlmOpenaiResponses, Protocol::OpenaiResponses).await;
    let mut sent = Vec::new();
    for (reasoning, effort) in [(false, Some("high")), (true, None), (true, Some("high"))] {
        let done = json!({"type": "response.completed", "response": {}});
        let (url, server) = serve(sse(&[done]), false).await;
        let mut request = request(url);
        request.reasoning = reasoning;
        request.effort = effort.map(|effort| Effort(effort.to_string()));
        let result = run.call((request, LlmSink::new(|_| {}))).await;
        result.unwrap().unwrap();
        sent.push(server.await.unwrap().1["reasoning"].clone());
    }
    let expected = [
        serde_json::Value::Null,
        json!({"summary": "auto"}),
        json!({"summary": "auto", "effort": "high"}),
    ];
    assert_eq!(sent, expected);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_is_sent_back() {
    let (runtime, run) = start(LlmOpenaiResponses, Protocol::OpenaiResponses).await;
    let done = json!({"type": "response.completed", "response": {}});
    let (url, server) = serve(sse(&[done]), false).await;
    let mut request = request(url);
    request.messages = vec![
        Message::user("hi"),
        Message::Assistant {
            origin: None,
            content: vec![
                // From another protocol.
                Block::Reasoning {
                    data: json!({"reasoning_content": "x"}),
                    summary: "x".into(),
                },
                Block::Reasoning {
                    data: json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "x"}),
                    summary: "for the user only".into(),
                },
                Block::Text {
                    text: "t".into(),
                    phase: Some("commentary".into()),
                },
                Block::ToolCall {
                    id: ToolCallId::new("c"),
                    name: "n".into(),
                    arguments: "{}".into(),
                },
            ],
        },
        Message::ToolResult {
            call: ToolCallId::new("c"),
            content: "no".into(),
            is_error: true,
        },
    ];
    request.tools = vec![ToolSpec {
        name: "n".into(),
        description: "d".into(),
        parameters: json!({"type": "object"}),
    }];
    run.call((request, LlmSink::new(|_| {})))
        .await
        .unwrap()
        .unwrap();
    let (head, body) = server.await.unwrap();
    assert!(head.starts_with("post /v1/responses "), "{head}");
    assert!(head.contains("authorization: bearer the-key"));
    assert!(head.contains("x-extra: 1"));
    let expected = json!({
        "model": "m", "stream": true, "store": false, "instructions": "sys",
        "input": [
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "reasoning", "encrypted_content": "x"},
            {"type": "message", "role": "assistant", "phase": "commentary",
             "content": [{"type": "output_text", "text": "t"}]},
            {"type": "function_call", "call_id": "c", "name": "n", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c", "output": "Error: no"},
        ],
        "tools": [{"type": "function", "name": "n", "description": "d",
            "parameters": {"type": "object"}, "strict": false}],
    });
    assert_eq!(body, expected);
    runtime.shutdown().await;
}

/// The limits are in `plans/llm-auth.md`, "方案額度的請求限制".
#[tokio::test(flavor = "multi_thread")]
async fn the_chatgpt_plan_gets_its_tools_in_the_input() {
    let (runtime, run) = start(LlmOpenaiResponses, Protocol::OpenaiResponses).await;
    let done = json!({"type": "response.completed", "response": {}});
    let (url, server) = serve(sse(&[done]), false).await;
    let mut request = request(url);
    request.auth = AuthKind::Siwc;
    request.messages = vec![Message::user("hi")];
    request.tools = vec![ToolSpec {
        name: "n".into(),
        description: "d".into(),
        parameters: json!({"type": "object"}),
    }];
    let reply = run.call((request, LlmSink::new(|_| {}))).await.unwrap();
    reply.unwrap();
    let (_, body) = server.await.unwrap();
    let expected = json!({
        "model": "m", "stream": true, "store": false, "instructions": "sys",
        "input": [
            {"type": "additional_tools", "role": "developer", "tools": [
                {"type": "function", "name": "n", "description": "d",
                 "parameters": {"type": "object"}, "strict": false}]},
            {"type": "message", "role": "user", "content": "hi"},
        ],
    });
    assert_eq!(body, expected);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_search_is_hosted_with_either_kind_of_authentication() {
    let (runtime, run) = start(LlmOpenaiResponses, Protocol::OpenaiResponses).await;
    for auth in [AuthKind::ApiKey, AuthKind::Siwc] {
        let done = json!({"type": "response.completed", "response": {}});
        let (url, server) = serve(sse(&[done]), false).await;
        let mut request = request(url);
        request.auth = auth;
        request.native_web_search = true;
        request.tools.push(ToolSpec {
            name: "web_fetch".into(),
            description: "Fetch one page".into(),
            parameters: json!({"type": "object"}),
        });
        run.call((request, LlmSink::new(|_| {})))
            .await
            .unwrap()
            .unwrap();
        let (_, body) = server.await.unwrap();
        let hosted = json!({"type": "web_search"});
        match auth {
            AuthKind::ApiKey => {
                assert_eq!(body["tools"][0]["name"], "web_fetch");
                assert_eq!(body["tools"][1], hosted);
            }
            AuthKind::Siwc => {
                assert_eq!(body["input"][0]["tools"][0]["name"], "web_fetch");
                assert_eq!(body["tools"], json!([hosted]));
            }
        }
    }
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hosted_search_shows_its_sources_once_and_needs_no_local_call() {
    let cite = |url: &str, title: &str| json!({"type":"url_citation", "url":url, "title":title});
    let link = cite("https://example.org/one", "One");
    let another = cite("https://example.org/two", "Two");
    let event_only = cite("https://example.org/four", "Four");
    let text = "See [the post](https://example.org/one).";
    let answer = sse(&[
        json!({"type":"response.output_item.done", "output_index":0, "item":
            {"type":"web_search_call", "status":"completed", "action":{"type":"search","query":"weather"}}}),
        json!({"type":"response.output_text.delta", "output_index":1, "delta":text}),
        json!({"type":"response.output_text.annotation.added", "output_index":1, "annotation":another}),
        json!({"type":"response.output_text.annotation.added", "output_index":1, "annotation":event_only}),
        json!({"type":"response.output_item.done", "output_index":1, "item":
        {"type":"message", "content":[{"type":"output_text", "text":text, "annotations":[
            link, another, cite("javascript:alert(1)", "bad"), cite("https://example.org/three", "Three")
        ]}]}}),
        json!({"type":"response.completed", "response":{}}),
    ]);
    let (reply, streamed) = call(answer).await;
    let expected = format!(
        "{text} [Two](https://example.org/two) [Three](https://example.org/three) [Four](https://example.org/four)"
    );
    assert_eq!(streamed, expected);
    assert_eq!(
        reply.unwrap().content,
        [Block::Text {
            text: expected,
            phase: None
        }]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_told_apart() {
    use LlmErrorKind::{Auth, ContextOverflow, Refused, Revoked, Temporary};
    let body = |code: &str| {
        json!({"error": {"message": "why", "type": "server_error", "code": code}}).to_string()
    };
    let error =
        |code: &str| sse(&[json!({"type": "error", "error": {"message": "why", "code": code}})]);
    let failed = json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "why"}}});
    for (answer, kind, message) in [
        (http("401 Unauthorized", "", &body("x")), Auth, "401: why"),
        (
            http("400 Bad Request", "", "{\"detail\": \"why\"}"),
            Refused,
            "400: why",
        ),
        (
            http("502 Bad Gateway", "", "<p>oops</p>"),
            Temporary,
            "502: <p>oops</p>",
        ),
        (
            http("429 Too Many", "retry-after: 9\r\n", &body("x")),
            Temporary,
            "429: why",
        ),
        (
            http(
                "429 Too Many",
                "",
                &body("subscription_sharing_usage_limit_exceeded"),
            ),
            Refused,
            "429: why (The ChatGPT plan is used up for now. See Usage in the settings of ChatGPT.)",
        ),
        (
            http("307 Moved", "location: http://127.0.0.1:1/\r\n", "gone"),
            Refused,
            "307: gone",
        ),
        (
            http("401 Unauthorized", "", &body("token_revoked")),
            Revoked,
            "401: why",
        ),
        (error("context_length_exceeded"), ContextOverflow, "why"),
        (error("validation_error"), Refused, "why"),
        (sse(&[failed]), Temporary, "why"),
        (
            sse(&[]),
            Temporary,
            "the stream ended before the reply was complete",
        ),
    ] {
        let got = call(answer.clone()).await.0.unwrap_err();
        assert_eq!(
            (got.kind, got.message.as_str()),
            (kind, message),
            "{answer}"
        );
        let wait = answer
            .contains("retry-after")
            .then(|| Duration::from_secs(9));
        assert_eq!(got.retry_after, wait);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_reply_says_so() {
    let cut = json!({"type": "response.incomplete", "response":
        {"incomplete_details": {"reason": "max_output_tokens"}, "usage": {"output_tokens": 5}}});
    let reply = call(sse(&[cut])).await.0.unwrap();
    assert_eq!(reply.stop, StopReason::MaxTokens);
    assert_eq!(reply.usage.output, 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_call_closes_the_connection() {
    let (runtime, run) = start(LlmOpenaiResponses, Protocol::OpenaiResponses).await;
    let delta = json!({"type": "response.output_text.delta", "delta": "x"});
    let (url, server) = serve(sse(&[delta]), true).await;
    let (started, wait) = tokio::sync::mpsc::unbounded_channel();
    let sink = LlmSink::new(move |_| {
        let _ = started.send(());
    });
    let mut wait = wait;
    let running = run.call((request(url), sink));
    tokio::select! {
        _ = running => panic!("the stream is still open"),
        _ = wait.recv() => {}
    }
    server.await.unwrap();
    runtime.shutdown().await;
}
