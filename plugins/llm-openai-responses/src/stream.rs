use std::collections::BTreeMap;

use contract_llm::{
    Block, LlmError, LlmEvent, LlmSink, ProtocolReply, SearchStatus, StopReason, Usage,
};
use contract_session::ToolCallId;
use llm_http::{citation, error};
use serde_json::Value;

/// Puts a stream together.
#[derive(Default)]
pub struct Reader {
    /// The finished items by `output_index`. Two items can be open at the same time, so
    /// they can finish in another order.
    items: BTreeMap<u64, Block>,
    /// Message phases arrive before the text deltas, which carry only the index.
    phases: BTreeMap<u64, String>,
    /// Some servers send URL annotations only as events, others on the item too.
    citations: BTreeMap<u64, Vec<Value>>,
    /// Keep the first id even when only some events carry one.
    search_ids: BTreeMap<u64, String>,
    searches: BTreeMap<String, (SearchStatus, Option<String>)>,
    /// Readable reasoning went to the sink already.
    has_reasoned: bool,
}

impl Reader {
    /// Takes one event. Returns the reply when this was the last one.
    pub fn read(
        &mut self,
        event: &Value,
        sink: &LlmSink,
    ) -> Result<Option<ProtocolReply>, LlmError> {
        let response = &event["response"];
        let index = event["output_index"].as_u64().unwrap_or(u64::MAX);
        let stop = match event["type"].as_str().unwrap_or_default() {
            "response.output_item.added" if event["item"]["type"] == "message" => {
                if let Some(phase) = event["item"]["phase"].as_str() {
                    self.phases.insert(index, phase.to_owned());
                }
                return Ok(None);
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(text) = event["delta"].as_str() {
                    sink.send(delta(text, self.phases.get(&index)));
                }
                return Ok(None);
            }
            // A summary, or the reasoning itself from a model that shows it. A reply
            // can have many parts, and the item at the end joins them like this.
            "response.reasoning_summary_part.added" | "response.reasoning_text.added"
                if self.has_reasoned =>
            {
                sink.send(LlmEvent::Reasoning(PARTS.to_string()));
                return Ok(None);
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(text) = event["delta"].as_str().filter(|text| !text.is_empty()) {
                    self.has_reasoned = true;
                    sink.send(LlmEvent::Reasoning(text.to_string()));
                }
                return Ok(None);
            }
            "response.output_text.annotation.added" => {
                let annotation = &event["annotation"];
                if annotation["type"] == "url_citation" {
                    self.citations
                        .entry(index)
                        .or_default()
                        .push(annotation.clone());
                }
                return Ok(None);
            }
            kind @ ("response.output_item.added" | "response.output_item.done")
                if event["item"]["type"] == "web_search_call" =>
            {
                let status = event["item"]["status"].as_str().unwrap_or(match kind {
                    "response.output_item.added" => "in_progress",
                    _ => "completed",
                });
                self.search(event, status, sink);
                return Ok(None);
            }
            "response.output_item.done" => {
                let item = &event["item"];
                if let Some(mut block) = block(item) {
                    if let Block::Text { text, phase } = &mut block {
                        *phase = phase.take().or(self.phases.remove(&index));
                        let pending = self.citations.remove(&index).unwrap_or_default();
                        let parts = item["content"].as_array().into_iter().flatten();
                        let annotations = parts
                            .flat_map(|part| part["annotations"].as_array().into_iter().flatten());
                        let before = text.len();
                        for annotation in annotations.chain(&pending) {
                            append_citation(text, annotation);
                        }
                        if text.len() > before {
                            sink.send(delta(&text[before..], phase.as_ref()));
                        }
                    }
                    self.items.insert(index, block);
                }
                return Ok(None);
            }
            "response.completed" => StopReason::Done,
            "response.incomplete" => match response["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => StopReason::MaxTokens,
                reason => StopReason::Other(reason.unwrap_or("unknown").to_string()),
            },
            // The status was 200, but the request can still be refused.
            "error" => return Err(error(event)),
            "response.failed" => return Err(error(response)),
            kind => {
                if let Some(status) = kind.strip_prefix("response.web_search_call.") {
                    self.search(event, status, sink);
                }
                return Ok(None);
            }
        };
        Ok(Some(ProtocolReply {
            content: std::mem::take(&mut self.items).into_values().collect(),
            stop,
            usage: usage(&response["usage"]),
        }))
    }

    /// Progress and output items can report the same step. The final item may
    /// add the query even after the provider has reported completion.
    fn search(&mut self, event: &Value, status: &str, sink: &LlmSink) {
        let status = match status {
            "in_progress" => SearchStatus::Starting,
            "searching" => SearchStatus::Searching,
            "completed" => SearchStatus::Completed,
            "failed" | "incomplete" => SearchStatus::Failed,
            _ => return,
        };
        let item = &event["item"];
        let id = event["item_id"]
            .as_str()
            .or_else(|| item["id"].as_str())
            .filter(|id| !id.is_empty());
        let id = match event["output_index"].as_u64() {
            Some(index) => self
                .search_ids
                .entry(index)
                .or_insert_with(|| {
                    id.map(str::to_owned)
                        .unwrap_or_else(|| format!("web_search_{index}"))
                })
                .clone(),
            None => match id {
                Some(id) => id.to_owned(),
                None => return,
            },
        };
        let action = item.get("action").unwrap_or(&event["action"]);
        let previous = self.searches.get(&id);
        let query = [&action["query"], &action["queries"][0], &event["query"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|q| !q.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| previous.and_then(|(_, query)| query.clone()));
        if previous.is_some_and(|(last, text)| *last == status && *text == query) {
            return;
        }
        self.searches
            .insert(id.clone(), (status.clone(), query.clone()));
        sink.send(LlmEvent::WebSearch { id, status, query });
    }
}

fn delta(text: &str, phase: Option<&String>) -> LlmEvent {
    match phase {
        Some(phase) => LlmEvent::PhasedText {
            text: text.to_owned(),
            phase: phase.clone(),
        },
        None => LlmEvent::Text(text.to_owned()),
    }
}

/// A search can return Markdown links in the text already. The sink only appends,
/// so put any missing links at the end of the same message.
fn append_citation(text: &mut String, annotation: &Value) {
    if annotation["type"] != "url_citation" {
        return;
    }
    let url = annotation["url"].as_str().unwrap_or_default();
    let title = annotation["title"].as_str().unwrap_or_default();
    if let Some(link) = citation(url, title)
        && !text.contains(&format!("]({url})"))
        && !text.contains(&link)
    {
        text.push(' ');
        text.push_str(&link);
    }
}

/// Between two parts of the readable reasoning.
const PARTS: &str = "\n\n";

/// The readable text of a reasoning item: its summary, or its content when the model
/// shows the reasoning itself.
fn summary(item: &Value) -> String {
    let texts = |field: &str| -> Vec<&str> {
        let parts = item[field].as_array().into_iter().flatten();
        let texts = parts.filter_map(|part| part["text"].as_str());
        texts.filter(|text| !text.is_empty()).collect()
    };
    let summary = texts("summary");
    match summary.is_empty() {
        true => texts("content").join(PARTS),
        false => summary.join(PARTS),
    }
}

fn block(item: &Value) -> Option<Block> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    match item["type"].as_str()? {
        "message" => {
            let parts = item["content"].as_array().into_iter().flatten();
            let part = |part: &Value| match part["type"].as_str() {
                Some("refusal") => text(&part["refusal"]),
                _ => text(&part["text"]),
            };
            Some(Block::Text {
                text: parts.map(part).collect(),
                phase: item["phase"].as_str().map(str::to_string),
            })
        }
        "function_call" => Some(Block::ToolCall {
            id: ToolCallId(text(&item["call_id"])),
            name: text(&item["name"]),
            arguments: text(&item["arguments"]),
        }),
        "reasoning" => Some(Block::Reasoning {
            data: item.clone(),
            summary: summary(item),
        }),
        kind => {
            tracing::warn!(kind, "the reply has an item of an unknown kind");
            None
        }
    }
}

fn usage(usage: &Value) -> Usage {
    let tokens = |value: &Value| value.as_u64().unwrap_or(0);
    let details = &usage["input_tokens_details"];
    Usage {
        input: tokens(&usage["input_tokens"]),
        output: tokens(&usage["output_tokens"]),
        cache_read: tokens(&details["cached_tokens"]),
        cache_write: tokens(&details["cache_write_tokens"]),
        cost: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SearchStatus::{Completed, Failed, Searching, Starting};
    use serde_json::json;

    fn stream(events: &[Value]) -> (Vec<LlmEvent>, Vec<Block>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = LlmSink::new(move |event| tx.send(event).unwrap());
        let mut reader = Reader::default();
        for event in events {
            assert!(reader.read(event, &sink).unwrap().is_none());
        }
        let done = json!({"type":"response.completed", "response":{}});
        let reply = reader.read(&done, &sink).unwrap().unwrap();
        (rx.try_iter().collect(), reply.content)
    }

    fn progress(events: &[Value]) -> Vec<LlmEvent> {
        let (events, content) = stream(events);
        assert!(content.is_empty());
        events
    }

    #[test]
    fn interleaved_messages_keep_their_phases_through_citations_and_completion() {
        let (events, content) = stream(&[
            json!({"type":"response.output_item.added", "output_index":0,
                "item":{"type":"message", "phase":"commentary"}}),
            json!({"type":"response.output_item.added", "output_index":1,
                "item":{"type":"message", "phase":"final_answer"}}),
            json!({"type":"response.output_text.delta", "output_index":0, "delta":"Checking"}),
            json!({"type":"response.refusal.delta", "output_index":1, "delta":"No"}),
            json!({"type":"response.output_text.annotation.added", "output_index":1,
                "annotation":{"type":"url_citation", "title":"Source", "url":"https://example.org"}}),
            json!({"type":"response.output_item.done", "output_index":1, "item":{
                "type":"message", "content":[{"type":"refusal", "refusal":"No"}]}}),
            json!({"type":"response.output_item.done", "output_index":0, "item":{
                "type":"message", "content":[{"type":"output_text", "text":"Checking"}]}}),
            json!({"type":"response.output_text.delta", "output_index":2, "delta":"Plain"}),
        ]);
        let link = " [Source](https://example.org/)";
        assert_eq!(
            events,
            [
                LlmEvent::PhasedText {
                    text: "Checking".into(),
                    phase: "commentary".into()
                },
                LlmEvent::PhasedText {
                    text: "No".into(),
                    phase: "final_answer".into()
                },
                LlmEvent::PhasedText {
                    text: link.into(),
                    phase: "final_answer".into()
                },
                LlmEvent::Text("Plain".into()),
            ]
        );
        assert_eq!(
            content,
            [
                Block::Text {
                    text: "Checking".into(),
                    phase: Some("commentary".into())
                },
                Block::Text {
                    text: format!("No{link}"),
                    phase: Some("final_answer".into())
                },
            ]
        );
    }

    fn search(id: &str, status: SearchStatus, query: Option<&str>) -> LlmEvent {
        LlmEvent::WebSearch {
            id: id.into(),
            status,
            query: query.map(str::to_owned),
        }
    }

    #[test]
    fn search_progress_keeps_a_query_reported_only_on_the_final_item() {
        let events = progress(&[
            json!({"type":"response.output_item.added", "output_index":0,
                "item":{"type":"web_search_call", "id":"ws_1", "status":"in_progress"}}),
            json!({"type":"response.web_search_call.in_progress", "output_index":0, "item_id":"ws_1"}),
            json!({"type":"response.web_search_call.searching", "output_index":0}),
            json!({"type":"response.web_search_call.completed", "item_id":"ws_1"}),
            json!({"type":"response.output_item.done", "output_index":0, "item":{
                "type":"web_search_call", "id":"ws_1", "status":"completed",
                "action":{"type":"search", "query":"weather"}}}),
        ]);
        assert_eq!(
            events,
            [
                search("ws_1", Starting, None),
                search("ws_1", Searching, None),
                search("ws_1", Completed, None),
                search("ws_1", Completed, Some("weather")),
            ]
        );
    }

    #[test]
    fn interleaved_searches_keep_their_ids_and_queries_on_failure() {
        let events = progress(&[
            json!({"type":"response.output_item.added", "output_index":2, "item":{
                "type":"web_search_call", "action":{"type":"search", "queries":["rain"]}}}),
            json!({"type":"response.web_search_call.searching", "output_index":3, "item_id":"ws_3"}),
            json!({"type":"response.web_search_call.failed", "output_index":3}),
            json!({"type":"response.output_item.done", "output_index":2,
                "item":{"type":"web_search_call", "id":"late", "status":"failed"}}),
        ]);
        assert_eq!(
            events,
            [
                search("web_search_2", Starting, Some("rain")),
                search("ws_3", Searching, None),
                search("ws_3", Failed, None),
                search("web_search_2", Failed, Some("rain")),
            ]
        );
    }
}
