//! `ask_user`: the model asks the user something, and goes on with the reply.

use contract_agent::{Question, QuestionOption, Questions};
use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use mh_core::{Context, Manifest, Plugin, async_trait};
use serde::Deserialize;
use serde_json::json;

/// More options than this are a list to read, not a choice.
const MAX_OPTIONS: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    question: String,
    #[serde(default)]
    options: Vec<Choice>,
    #[serde(default)]
    multiple: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    label: String,
    description: Option<String>,
}

/// The question, or why the model has to ask in another way.
fn question(args: Args) -> Result<Question, String> {
    if args.question.trim().is_empty() {
        return Err("the question is empty".to_string());
    }
    if args.options.len() > MAX_OPTIONS {
        return Err(format!("a question has {MAX_OPTIONS} options at most"));
    }
    if args
        .options
        .iter()
        .any(|option| option.label.trim().is_empty())
    {
        return Err("an option has no label".to_string());
    }
    let option = |choice: Choice| QuestionOption {
        label: choice.label,
        description: choice.description,
    };
    Ok(Question {
        text: args.question,
        options: args.options.into_iter().map(option).collect(),
        multiple: args.multiple,
    })
}

pub struct ToolAsk;

#[async_trait]
impl Plugin for ToolAsk {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-ask")
            .requires::<dyn ToolRegistry>()
            .requires::<dyn Questions>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let questions = ctx.require::<dyn Questions>()?;
        let tool = ToolDef {
            name: "ask_user".to_string(),
            description: "Asks the user a question and waits for the reply. Use it when the \
                          request can mean different things, or when a decision is the user's. \
                          Give options when the answers are known: the user can also write \
                          something else. Ask one thing at a time."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "options": {
                        "type": "array",
                        "maxItems": MAX_OPTIONS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": {"type": "string", "description": "A few words."},
                                "description": {"type": "string", "description": "What this choice means."},
                            },
                            "required": ["label"],
                            "additionalProperties": false,
                        },
                    },
                    "multiple": {"type": "boolean", "description": "The user can choose more than one option. The default is false."},
                },
                "required": ["question"],
                "additionalProperties": false,
            }),
            effect: Effect::None,
            concurrent: false,
            run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                let questions = questions.clone();
                async move {
                    let args: Args = match serde_json::from_value(call.arguments) {
                        Ok(args) => args,
                        Err(e) => {
                            return ToolOutput::error(format!("the arguments are wrong: {e}"));
                        }
                    };
                    let question = match question(args) {
                        Ok(question) => question,
                        Err(why) => return ToolOutput::error(why),
                    };
                    match questions.ask(&cx, question.clone()).await {
                        Ok(reply) => ToolOutput::ok(question.said(&reply)),
                        Err(error) => ToolOutput::error(error.to_string()),
                    }
                }
            }),
        };
        ctx.require::<dyn ToolRegistry>()?.register(&ctx, tool)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_that_cannot_be_asked() {
        let args = |value| serde_json::from_value::<Args>(value).map_err(|e| e.to_string());
        let asked = question(args(json!({"question": "Which one?"})).unwrap()).unwrap();
        assert!(asked.options.is_empty() && !asked.multiple);
        let options: Vec<_> = (0..9).map(|n| json!({"label": format!("{n}")})).collect();
        let many = args(json!({"question": "?", "options": options})).unwrap();
        assert!(question(many).unwrap_err().contains("8 options"));
        let empty = args(json!({"question": " "})).unwrap();
        assert!(question(empty).is_err());
        let no_label = args(json!({"question": "?", "options": [{"label": ""}]})).unwrap();
        assert!(question(no_label).is_err());
        assert!(args(json!({"question": "?", "more": 1})).is_err());
    }
}
