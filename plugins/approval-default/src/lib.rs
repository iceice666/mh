//! Asks the user before a tool with a side effect runs, unless the mode of the session
//! or a rule of the user allows the call. Plugin changes always need a fresh answer
//! outside plan mode, where they are rejected.

use contract_agent::{Answer, ApprovalRequest, Approvals};
use contract_tools::{
    APPROVAL_PRIORITY, Effect, Mode, Rule, SHELL, ToolBefore, ToolCall, is_plugin_change,
    plain_command,
};
use mh_core::{Context, HandlerOpts, Intercept, Manifest, Plugin, async_trait};

const NAME: &str = "approval-default";

/// Programs that run what their arguments say. A rule for `sh -c` would allow every
/// command, so the user is not offered one.
const RUNNERS: [&str; 14] = [
    "sh", "bash", "zsh", "fish", "dash", "env", "sudo", "doas", "xargs", "eval", "exec", "nohup",
    "time", "command",
];

/// The most words of a command that a rule has.
const PREFIX_WORDS: usize = 2;

pub struct ApprovalDefault;

/// The rules that the user can keep with an approval of this call.
fn offers(call: &ToolCall) -> Vec<Rule> {
    if is_plugin_change(&call.name) {
        return Vec::new();
    }
    if call.name != SHELL {
        return vec![Rule {
            tool: call.name.clone(),
            prefix: None,
        }];
    }
    let words = plain_command(call).map(|command| command.split_whitespace());
    let words: Vec<&str> = words.into_iter().flatten().take(PREFIX_WORDS).collect();
    // A word with a quote or a variable is not the same text when the shell has read it.
    let is_plain = |word: &&str| !word.contains(['"', '\'', '\\', '$', '=', '*', '?', '~']);
    let program = words
        .first()
        .map(|word| word.rsplit('/').next().unwrap_or(word));
    match program {
        Some(program) if !RUNNERS.contains(&program) && words.iter().all(is_plain) => {
            vec![Rule {
                tool: SHELL.to_string(),
                prefix: Some(words.join(" ")),
            }]
        }
        _ => Vec::new(),
    }
}

/// How to handle the call after earlier handlers have seen it.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Continue,
    Approve,
    Reject(&'static str),
    Ask,
}

fn decide(event: &ToolBefore) -> Decision {
    // A handler may have changed the name even if the original tool had no effect.
    let plugin_change = is_plugin_change(&event.call.name);
    if !plugin_change && (!event.effect.is_some() || event.is_approved()) {
        return Decision::Continue;
    }
    let allowed_by_mode = match event.mode {
        // Nothing is changed while a plan is made, whatever the user allowed before.
        Mode::Plan => {
            return Decision::Reject(
                "the session is in plan mode, so nothing can be changed. Describe the change \
                 in the plan instead.",
            );
        }
        _ if plugin_change => return Decision::Ask,
        Mode::Full => true,
        Mode::AcceptEdits => event.effect == Effect::Files,
        Mode::Ask => false,
    };
    match allowed_by_mode || event.rules.iter().any(|rule| rule.allows(&event.call)) {
        true => Decision::Approve,
        false => Decision::Ask,
    }
}

#[async_trait]
impl Plugin for ApprovalDefault {
    fn manifest(&self) -> Manifest {
        Manifest::new(NAME).requires::<dyn Approvals>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let approvals = ctx.require::<dyn Approvals>()?;
        let opts = HandlerOpts {
            // After the handlers that change calls, so the user sees what will run.
            priority: APPROVAL_PRIORITY,
            // The user can take any time.
            timeout: None,
        };
        ctx.on_with::<ToolBefore>(opts, move |mut event: ToolBefore| {
            let approvals = approvals.clone();
            async move {
                match decide(&event) {
                    Decision::Continue => return Ok(Intercept::Continue(event)),
                    Decision::Approve => {
                        event.approve(NAME);
                        return Ok(Intercept::Continue(event));
                    }
                    Decision::Reject(reason) => return Ok(Intercept::Reject(reason.to_string())),
                    Decision::Ask => {}
                }
                let request = ApprovalRequest {
                    session: event.session.clone(),
                    turn: event.turn.clone(),
                    call: event.call.clone(),
                    parent: event.parent.clone(),
                    offers: offers(&event.call),
                };
                // An error is not an answer: the turn fails with it.
                match approvals.request(request).await? {
                    Answer::Approve { .. } => {
                        event.approve(NAME);
                        Ok(Intercept::Continue(event))
                    }
                    Answer::Reject { note } => {
                        let note = note.as_deref().map(str::trim).filter(|n| !n.is_empty());
                        Ok(Intercept::Reject(match note {
                            Some(note) => {
                                format!("the user did not approve this call, and says: {note}")
                            }
                            None => "the user did not approve this call".to_string(),
                        }))
                    }
                }
            }
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use contract_session::{AgentId, SessionId, ToolCallId, TurnId};
    use contract_tools::Approval;
    use serde_json::json;

    use super::*;

    fn shell(command: &str) -> ToolCall {
        ToolCall {
            id: ToolCallId::new("c"),
            name: SHELL.into(),
            arguments: json!({"command": command}),
        }
    }

    fn rule(tool: &str, prefix: Option<&str>) -> Rule {
        Rule {
            tool: tool.into(),
            prefix: prefix.map(str::to_string),
        }
    }

    #[test]
    fn a_command_offers_its_first_words() {
        for (command, prefix) in [
            ("cargo test --all", Some("cargo test")),
            ("  ls  ", Some("ls")),
            ("/usr/bin/git status -s", Some("/usr/bin/git status")),
            // These would allow anything, or are not what the shell runs.
            ("cargo test; rm -rf ~", None),
            ("sh -c ls", None),
            ("/bin/bash script", None),
            ("sudo ls", None),
            ("FOO=1 ls", None),
            ("echo \"a b\"", None),
            ("ls $HOME", None),
            ("", None),
        ] {
            let call = shell(command);
            let expected: Vec<Rule> = prefix.map(|p| rule(SHELL, Some(p))).into_iter().collect();
            assert_eq!(offers(&call), expected, "{command:?}");
            // What is offered allows the call that it was offered for.
            assert!(
                expected.iter().all(|rule| rule.allows(&call)),
                "{command:?}"
            );
        }
        let write = ToolCall {
            name: "write_file".into(),
            ..shell("x")
        };
        assert_eq!(offers(&write), [rule("write_file", None)]);
    }

    fn event(mode: Mode, effect: Effect, call: ToolCall, rules: Vec<Rule>) -> ToolBefore {
        ToolBefore {
            session: SessionId::new("s"),
            agent: AgentId::new("a"),
            turn: TurnId::new("t"),
            call,
            parent: None,
            effect,
            approval: Approval::Undecided,
            mode,
            rules: rules.into(),
        }
    }

    #[test]
    fn plugin_changes_require_a_fresh_answer_and_offer_no_rules() {
        for name in ["plugin_load", "plugin_save", "plugin_unload"] {
            let call = ToolCall {
                id: ToolCallId::new("c"),
                name: name.into(),
                arguments: json!({}),
            };
            assert!(offers(&call).is_empty());
            let mut change = event(Mode::Ask, Effect::Any, call, vec![rule(name, None)]);
            for mode in [Mode::Ask, Mode::AcceptEdits, Mode::Full] {
                change.mode = mode;
                change.approval = Approval::Undecided;
                assert_eq!(decide(&change), Decision::Ask, "{name} {mode:?}");
                change.approve("earlier");
                assert_eq!(decide(&change), Decision::Ask, "{name} {mode:?}");
            }
            change.mode = Mode::Plan;
            assert!(matches!(decide(&change), Decision::Reject(_)), "{name}");
        }
    }

    #[test]
    fn a_rewritten_call_uses_the_final_name_even_without_an_original_effect() {
        let mut call = event(Mode::Full, Effect::None, shell("ls"), vec![]);
        assert_eq!(decide(&call), Decision::Continue);
        call.call.name = "plugin_load".into();
        assert_eq!(decide(&call), Decision::Ask);
    }

    #[test]
    fn earlier_approval_still_counts_for_other_tools() {
        let mut call = event(Mode::Ask, Effect::Any, shell("ls"), vec![]);
        call.approve("earlier");
        assert_eq!(decide(&call), Decision::Continue);
    }

    #[test]
    fn the_mode_and_the_rules_decide_before_the_user() {
        let test = || vec![rule(SHELL, Some("cargo test"))];
        let decision = |mode, effect, command: &str, rules| {
            let decision = decide(&event(mode, effect, shell(command), rules));
            match decision {
                Decision::Continue => "continue",
                Decision::Reject(_) => "reject",
                Decision::Approve => "approve",
                Decision::Ask => "ask",
            }
        };
        use Effect::{Any, Files};
        for (mode, effect, command, rules, expected) in [
            (Mode::Ask, Any, "ls", vec![], "ask"),
            (Mode::Ask, Files, "ls", vec![], "ask"),
            (Mode::AcceptEdits, Files, "ls", vec![], "approve"),
            (Mode::AcceptEdits, Any, "ls", vec![], "ask"),
            (Mode::Full, Any, "ls", vec![], "approve"),
            (Mode::Plan, Any, "ls", vec![], "reject"),
            (Mode::Plan, Files, "ls", vec![], "reject"),
            (Mode::Ask, Any, "cargo test -p x", test(), "approve"),
            (Mode::Plan, Any, "cargo test", test(), "reject"),
            (Mode::Ask, Any, "cargo test; rm -rf ~", test(), "ask"),
            (Mode::Ask, Any, "cargo build", test(), "ask"),
            // A rule for another tool.
            (Mode::Ask, Any, "ls", vec![rule("write_file", None)], "ask"),
        ] {
            let got = decision(mode, effect, command, rules);
            assert_eq!(got, expected, "{mode:?} {effect:?} {command:?}");
        }
    }
}
