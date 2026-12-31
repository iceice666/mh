use std::path::{Path, PathBuf};

/// The app bundle of macOS that this program was started from. Some things of the system
/// are only for an app, like notifications.
pub fn app_bundle() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    let bundle = bundle_of(&program).filter(|_| cfg!(target_os = "macos"))?;
    let is_there = bundle.join("Contents/Info.plist").is_file();
    is_there.then(|| bundle.to_path_buf())
}

fn bundle_of(program: &Path) -> Option<&Path> {
    let programs = program.parent()?;
    let contents = programs.parent()?;
    let is_one = programs.ends_with("Contents/MacOS");
    is_one.then(|| contents.parent()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_program_of_an_app_has_a_bundle() {
        let of = |program| bundle_of(Path::new(program));
        assert_eq!(
            of("/Applications/mh.app/Contents/MacOS/mh"),
            Some(Path::new("/Applications/mh.app"))
        );
        assert_eq!(of("/code/target/debug/mh"), None);
        assert_eq!(of("/mh"), None);
    }
}
