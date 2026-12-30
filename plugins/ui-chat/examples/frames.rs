//! Measures the frames of a long conversation, see `src/frames.rs`.

use ui_chat::frames::{LIMIT, measure};

fn main() {
    let (streaming, scrolling) = measure();
    let is_fine = streaming < LIMIT && scrolling < LIMIT;
    println!(
        "limit {LIMIT} ms: {}",
        if is_fine { "kept" } else { "not kept" }
    );
    if !is_fine {
        std::process::exit(1);
    }
}
