//! The real git, with the settings of nobody.

use std::path::Path;
use std::process::Command;

/// The settings of git for the tests: nothing of the person who runs them.
pub fn git_env(dir: &Path) -> Vec<(String, String)> {
    let config = dir.join("gitconfig");
    let excludes = dir.join("excludes");
    std::fs::write(&excludes, "*.swp\n").unwrap();
    let text = format!(
        "[user]\n\tname = Test\n\temail = test@example.invalid\n[core]\n\texcludesFile = {}\n\
         [init]\n\tdefaultBranch = main\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n\
         [commit]\n\tgpgsign = false\n",
        excludes.display()
    );
    std::fs::write(&config, text).unwrap();
    vec![
        (
            "GIT_CONFIG_GLOBAL".to_string(),
            config.display().to_string(),
        ),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
    ]
}

/// Runs git like the user does, and returns what it printed.
pub fn git(dir: &Path, env: &[(String, String)], args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.current_dir(dir).args(args);
    command.envs(env.iter().map(|(name, value)| (name, value)));
    let output = command.output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {said}");
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string()
}

/// A repository with these files in its first commit.
pub fn repo(dir: &Path, env: &[(String, String)], files: &[(&str, &str)]) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, env, &["init", "--quiet"]);
    for (name, content) in files {
        let file = dir.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    git(dir, env, &["add", "--all"]);
    git(dir, env, &["commit", "--quiet", "--message", "first"]);
}
