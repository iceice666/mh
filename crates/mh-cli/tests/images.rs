//! Pictures in what the user says.

mod common;

use base64::Engine as _;
use common::{FakeLlm, PromptNow, Step, app, key, opts, text};
use contract_agent::{AgentError, Image, ModelInfo, SessionEvent, UserInput, WhenBusy};
use contract_llm::Message;
use tokio::sync::mpsc;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR and so on";
const GIF: &[u8] = b"GIF89a and so on";

fn image(media_type: &str, bytes: &[u8]) -> Image {
    Image {
        media_type: media_type.to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

fn with(text: &str, images: Vec<Image>) -> UserInput {
    UserInput {
        text: text.to_string(),
        images,
    }
}

fn models() -> Vec<ModelInfo> {
    let model = |id: &str, images: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: None,
        efforts: Vec::new(),
        images: Some(images.iter().map(|kind| kind.to_string()).collect()),
    };
    vec![
        model("fake/default", &["image/png", "image/jpeg"]),
        model("fake/blind", &[]),
    ]
}

/// The pictures that the model got with each of its messages of the user.
fn seen(llm: &FakeLlm) -> Vec<(String, Vec<String>)> {
    let request = llm.last_request();
    let user = |message: &Message| match message {
        Message::User { text, images } => {
            let kinds = images.iter().map(|image| image.media_type.clone());
            Some((text.clone(), kinds.collect()))
        }
        _ => None,
    };
    request.messages.iter().filter_map(user).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_goes_to_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = models();
    let (slow, parts) = mpsc::unbounded_channel();
    llm.push([
        Step::Reply(vec![text("A red half and a blue half.")]),
        Step::Slow(parts),
        Step::Reply(vec![text("Three.")]),
        Step::Reply(vec![text("I cannot see it.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;

    // The name of the file said JPEG. The bytes say PNG, and that is what counts.
    let input = with("What is this?", vec![image("image/jpeg", PNG)]);
    let turn = a
        .agent
        .prompt_now(session.clone(), input.clone(), key("one"));
    let turn = turn.await.unwrap();
    a.ended(&session, &turn).await;
    let png = vec!["image/png".to_string()];
    assert_eq!(seen(&llm), [("What is this?".to_string(), png.clone())]);
    let log = a.log(&session).await;
    let kept = log.iter().find_map(|event| match event {
        SessionEvent::UserMessage { input, .. } => Some(input),
        _ => None,
    });
    let expected = with("What is this?", vec![image("image/png", PNG)]);
    assert_eq!(kept, Some(&expected));
    // The same request again is the same turn, with the kind as the client named it.
    let again = a.agent.prompt_now(session.clone(), input, key("one")).await;
    assert_eq!(again, Ok(turn));

    // A picture can wait in the queue like a text.
    let running = a.prompt(&session, "two").await;
    let later = with("And this one?", vec![image("image/png", PNG)]);
    let queued = a
        .agent
        .prompt(session.clone(), later, key("three"), WhenBusy::Queue);
    queued.await.unwrap();
    slow.send("Two.".to_string()).unwrap();
    drop(slow);
    a.ended(&session, &running).await;
    common::soon(async {
        while llm.requests.lock().unwrap().len() < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(seen(&llm).last().unwrap().1, png);

    // Another model that takes no pictures gets a note in their place.
    common::soon(async {
        while a
            .agent
            .set_model(session.clone(), Some("fake/blind".parse().unwrap()), None)
            .await
            == Err(AgentError::SessionBusy)
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    let turn = a.prompt(&session, "four").await;
    a.ended(&session, &turn).await;
    let seen = seen(&llm);
    assert!(seen.iter().all(|(_, kinds)| kinds.is_empty()), "{seen:?}");
    let note = "What is this?\n(A picture was here. This model cannot see it.)";
    assert_eq!(seen[0].0, note);
    assert_eq!(seen[1].0, "two");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_the_model_does_not_take() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = models();
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    let before = a.log(&session).await;
    let refused = |input: UserInput, name: &'static str| {
        let (agent, session) = (a.agent.clone(), session.clone());
        async move {
            match agent.prompt_now(session, input, key(name)).await {
                Err(AgentError::NoImages(why)) => why,
                other => panic!("{other:?}"),
            }
        }
    };
    // A kind that the list of the model does not have.
    let why = refused(with("x", vec![image("image/gif", GIF)]), "gif").await;
    assert!(why.contains("image/gif"), "{why}");
    // Not a picture at all, whatever its name says.
    let why = refused(with("x", vec![image("image/png", b"%PDF-1.7")]), "pdf").await;
    assert!(why.contains("not a PNG"), "{why}");
    // One good picture does not help the other one.
    let both = vec![image("image/png", PNG), image("image/gif", GIF)];
    refused(with("x", both), "both").await;
    // More than an input can have.
    let large = image("image/png", &[PNG, &vec![0; 4 * 1024 * 1024]].concat());
    let too_large = a
        .agent
        .prompt_now(session.clone(), with("x", vec![large]), key("large"));
    assert_eq!(too_large.await, Err(AgentError::TooLarge));

    llm.models.lock().unwrap()[0].images = None;
    let why = refused(with("x", vec![image("image/png", PNG)]), "unknown").await;
    assert!(why.contains("picture support is unknown"), "{why}");

    // A session with a model that takes none.
    let blind = contract_agent::SessionOpts {
        model: Some("fake/blind".parse().unwrap()),
        ..opts()
    };
    let other = a.agent.create_session(blind, key("blind")).await.unwrap();
    let input = with("x", vec![image("image/png", PNG)]);
    let why = match a.agent.prompt_now(other.clone(), input, key("blind")).await {
        Err(AgentError::NoImages(why)) => why,
        other => panic!("{other:?}"),
    };
    assert!(why.contains("fake/blind does not take pictures"), "{why}");

    // Nothing of all this is in a log, and no model was asked.
    assert_eq!(a.log(&session).await, before);
    assert!(
        a.log(&other)
            .await
            .iter()
            .all(|e| !matches!(e, SessionEvent::UserMessage { .. }))
    );
    assert!(llm.requests.lock().unwrap().is_empty());
    a.stop().await;
}
