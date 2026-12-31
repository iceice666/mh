//! Pictures in the window: the user pastes one, and the model gets it.

mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, text};
use contract_agent::{Effort, ModelInfo};
use contract_llm::Message;
use mh_cli::launch;
use ui_native_api::testing::Screen;
use window::Test;

/// The smallest PNG: one pixel.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

fn models() -> Vec<ModelInfo> {
    let model = |id: &str, images: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: Some(200_000),
        efforts: Vec::<Effort>::new(),
        images: Some(images.iter().map(|kind| kind.to_string()).collect()),
    };
    vec![
        model("fake/default", &["image/png", "image/jpeg"]),
        model("fake/blind", &[]),
    ]
}

#[test]
fn a_picture_that_the_user_pastes() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = models();
    llm.push([
        Step::Reply(vec![text("One pixel.")]),
        Step::Reply(vec![text("Again one pixel.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("New session");

    // A text from the clipboard goes into the input, as always.
    test.screen.copy("What is ");
    test.screen.press("secondary-v");
    test.screen.shows("What is ");
    // A picture goes next to it, and can be taken out again.
    test.screen.copy_picture(PNG);
    test.screen.press("secondary-v");
    test.screen.press("secondary-v");
    test.screen.shows("Picture 2: PNG, 0 KB");
    test.screen.click("Remove picture 2");
    test.screen
        .until("one picture", |screen| !screen.has("Picture 2"));
    assert!(test.screen.has("Picture 1: PNG, 0 KB"));

    // A model that takes no pictures: the window says so before the user sends it.
    test.screen.click("Default model");
    test.screen.click("fake/blind");
    test.screen
        .shows("The model of this session does not take these pictures.");
    test.screen.click("fake/blind");
    test.screen.click("fake/default");
    test.screen.until("a model that sees", |screen| {
        !screen.has("does not take these pictures")
    });

    test.screen.click("Message");
    test.screen.write("this?");
    test.screen.press("enter");
    test.screen.shows("You: What is this?");
    test.screen.shows("With 1 picture");
    test.screen.shows("Answer: One pixel.");
    // The model got the bytes, and the picture is not waiting any more.
    let request = llm.last_request();
    let Some(Message::User { text, images }) = request.messages.first() else {
        panic!("{:?}", request.messages);
    };
    assert_eq!(text, "What is this?");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].media_type, "image/png");
    use base64::Engine as _;
    let sent = base64::engine::general_purpose::STANDARD.decode(&images[0].data);
    assert_eq!(sent.unwrap(), PNG);
    assert!(!test.screen.has("Picture 1"));

    // A picture alone is a message.
    test.screen.copy_picture(PNG);
    test.screen.press("secondary-v");
    test.screen.shows("Picture 1: PNG, 0 KB");
    test.screen.press("enter");
    test.screen.shows("Answer: Again one pixel.");
    assert_eq!(llm.requests.lock().unwrap().len(), 2);

    // What is no picture stays out, with a word about it.
    test.screen.copy_picture(b"%PDF-1.7 and so on");
    test.screen.press("secondary-v");
    test.screen
        .shows("Only PNG, JPEG, GIF and WebP pictures can go to a model.");
    assert!(!test.screen.has("Picture 1"));
    test.wait(async move { runtime.shutdown().await });
}
