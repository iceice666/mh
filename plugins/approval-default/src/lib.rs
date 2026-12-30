//! Asks the user before a tool with a side effect runs.

use contract_agent::{Answer, ApprovalRequest, Approvals};
use contract_tools::{APPROVAL_PRIORITY, ToolBefore};
use mh_core::{Context, HandlerOpts, Intercept, Manifest, Plugin, async_trait};

const NAME: &str = "approval-default";

pub struct ApprovalDefault;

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
                // Another handler can have approved the call already.
                if !event.side_effect || event.is_approved() {
                    return Ok(Intercept::Continue(event));
                }
                let request = ApprovalRequest {
                    session: event.session.clone(),
                    turn: event.turn.clone(),
                    call: event.call.clone(),
                    parent: event.parent.clone(),
                };
                // An error is not an answer: the turn fails with it.
                match approvals.request(request).await? {
                    Answer::Approve => {
                        event.approve(NAME);
                        Ok(Intercept::Continue(event))
                    }
                    Answer::Reject => Ok(Intercept::Reject(
                        "the user did not approve this call".to_string(),
                    )),
                }
            }
        })?;
        Ok(())
    }
}
