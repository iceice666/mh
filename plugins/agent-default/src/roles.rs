//! The roles that the user writes in markdown files: `agents/<id>.md` in the config
//! directory, and `.mh/agents/<id>.md` at the top of a repository. The file name is the
//! id, the frontmatter between `+++` is TOML, and the body is the system prompt.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use contract_agent::{AgentDef, AgentId, RoleInfo, RoleProblem, RoleTool, Roles};
use contract_tools::ToolFilter;
use serde::{Deserialize, Serialize};

/// The directory of the roles in the config directory.
pub const DIR: &str = "agents";
/// The directory of the roles in a repository.
pub const PROJECT_DIR: &str = ".mh/agents";
/// The longest id of a role, in bytes.
const MAX_ID: usize = 64;

/// What the frontmatter of a role file has.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Front {
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<String>>,
}

/// Why an id cannot name a role.
pub fn check_id(id: &AgentId) -> Result<(), String> {
    let name = id.as_str();
    let first = name.chars().next();
    let is_good = first.is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    match is_good && name.len() <= MAX_ID {
        true => Ok(()),
        false => Err(format!(
            "`{name}` is not an id: use 1 to {MAX_ID} ASCII letters, digits, `-` or `_`, \
             starting with a letter or a digit"
        )),
    }
}

/// The frontmatter and the body of a role file.
fn split(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end_matches(['\r', '\n']) != "+++" {
        return None;
    }
    let rest = &text[first.len()..];
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "+++" {
            return Some((&rest[..at], &rest[at + line.len()..]));
        }
        at += line.len();
    }
    None
}

/// A role from the text of its file.
pub fn parse(id: &AgentId, text: &str) -> Result<RoleInfo, String> {
    check_id(id)?;
    let (front, body) =
        split(text).ok_or("the file does not begin and end its frontmatter with `+++`")?;
    let front: Front =
        toml::from_str(front).map_err(|e| format!("the frontmatter is wrong: {e}"))?;
    let description = front.description.trim().to_string();
    if description.is_empty() {
        return Err("`description` is empty".to_string());
    }
    let model = match front.model.as_deref().map(str::trim) {
        None => None,
        Some(text) => Some(text.parse().map_err(|e| format!("`model` is wrong: {e}"))?),
    };
    let tools = match front.tools {
        None => None,
        Some(names) => {
            let mut names = names
                .into_iter()
                .map(|name| name.trim().to_string())
                .collect::<Vec<_>>();
            if names.iter().any(String::is_empty) {
                return Err("`tools` names an empty tool".to_string());
            }
            names.sort();
            names.dedup();
            Some(names)
        }
    };
    let prompt = body.trim().to_string();
    if prompt.is_empty() {
        return Err("the prompt is empty".to_string());
    }
    Ok(RoleInfo {
        id: id.clone(),
        description,
        model,
        tools,
        prompt,
    })
}

/// The text of the file of a role.
pub fn render(role: &RoleInfo) -> String {
    let front = Front {
        description: role.description.trim().to_string(),
        model: role.model.as_ref().map(ToString::to_string),
        tools: role.tools.clone(),
    };
    let front = toml::to_string(&front).expect("a role is plain data, and TOML writes it");
    format!("+++\n{}+++\n\n{}\n", front, role.prompt.trim())
}

/// The definition for the agent loop.
pub fn def(role: &RoleInfo) -> AgentDef {
    AgentDef {
        id: role.id.clone(),
        description: role.description.clone(),
        system_prompt: role.prompt.clone(),
        model: role.model.clone(),
        tools: match &role.tools {
            None => ToolFilter::All,
            Some(names) => ToolFilter::Only(names.clone()),
        },
    }
}

/// The roles in one directory of roles, and the files that cannot be used.
pub fn read_dir(dir: &Path) -> io::Result<(Vec<RoleInfo>, Vec<RoleProblem>)> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()));
        }
        Err(error) => return Err(error),
    };
    let mut roles = Vec::new();
    let mut problems = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let file = entry.file_name();
        let name = file.to_string_lossy();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let id = AgentId::new(stem);
        let text = match fs::read_to_string(entry.path()) {
            Ok(text) => text,
            Err(error) => {
                problems.push(RoleProblem {
                    file: name.to_string(),
                    problem: error.to_string(),
                });
                continue;
            }
        };
        match parse(&id, &text) {
            Ok(role) => roles.push(role),
            Err(problem) => problems.push(RoleProblem {
                file: name.to_string(),
                problem,
            }),
        }
    }
    roles.sort_by(|a, b| a.id.cmp(&b.id));
    problems.sort_by(|a, b| a.file.cmp(&b.file));
    Ok((roles, problems))
}

/// Where the roles of a directory are: the top of its repository, or the directory
/// itself when it is in no repository.
pub fn project_root(cwd: &Path) -> PathBuf {
    let has_git = |dir: &Path| dir.join(".git").exists();
    match cwd.ancestors().find(|dir| has_git(dir)) {
        Some(root) => root.to_path_buf(),
        None => cwd.to_path_buf(),
    }
}

/// The role of a project, for the directory of a session.
fn of_project(cwd: &Path, id: &AgentId) -> Result<Option<RoleInfo>, String> {
    let file = project_root(cwd).join(PROJECT_DIR).join(format!("{id}.md"));
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    parse(id, &text).map(Some)
}

/// The role of the config directory.
fn of_config(config: &Path, id: &AgentId) -> Result<Option<RoleInfo>, String> {
    let file = config.join(DIR).join(format!("{id}.md"));
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    parse(id, &text).map(Some)
}

/// The role that a session in `cwd` uses for `id`. The project comes first. A file
/// that cannot be used is skipped, with a warning.
pub fn resolve(config: &Path, id: &AgentId, cwd: &Path) -> Option<RoleInfo> {
    if check_id(id).is_err() {
        return None;
    }
    for (where_, role) in [
        ("project role", of_project(cwd, id)),
        ("role", of_config(config, id)),
    ] {
        match role {
            Ok(Some(role)) => return Some(role),
            Ok(None) => {}
            Err(problem) => tracing::warn!("the {where_} `{id}` cannot be used: {problem}"),
        }
    }
    None
}

/// The roles in one directory, by id. Files that cannot be used are skipped, with a
/// warning.
pub fn map_of(dir: &Path) -> BTreeMap<AgentId, RoleInfo> {
    match read_dir(dir) {
        Ok((roles, problems)) => {
            for problem in problems {
                tracing::warn!(
                    "the role file {} cannot be used: {}",
                    problem.file,
                    problem.problem
                );
            }
            roles
                .into_iter()
                .map(|role| (role.id.clone(), role))
                .collect()
        }
        Err(error) => {
            tracing::warn!("the roles in {} cannot be read: {error}", dir.display());
            BTreeMap::new()
        }
    }
}

/// The roles of the config directory and of the project of `cwd`, sorted by id. A role
/// of the project takes the place of the one of the config directory with the same id.
/// Files that cannot be used are skipped.
pub fn list_for(config: &Path, cwd: &Path) -> Vec<RoleInfo> {
    let mut roles = map_of(&config.join(DIR));
    roles.extend(map_of(&project_root(cwd).join(PROJECT_DIR)));
    roles.into_values().collect()
}

/// What the settings page shows: the roles of the config directory, its broken files,
/// and the tools of the agent.
pub fn settings(config: &Path, tools: Vec<RoleTool>) -> io::Result<Roles> {
    let (roles, problems) = read_dir(&config.join(DIR))?;
    Ok(Roles {
        roles,
        problems,
        tools,
    })
}

/// Checks what can be checked without the agent: the id, the words, the tools' names.
pub fn check(role: &RoleInfo) -> Result<(), String> {
    check_id(&role.id)?;
    if role.description.trim().is_empty() {
        return Err("`description` is empty".to_string());
    }
    if role.prompt.trim().is_empty() {
        return Err("the prompt is empty".to_string());
    }
    if let Some(tools) = &role.tools
        && tools.iter().any(|name| name.trim().is_empty())
    {
        return Err("`tools` names an empty tool".to_string());
    }
    Ok(())
}

/// Writes `agents/<id>.md` in the config directory. A reader sees the old file or the
/// new one, never a half. Blocks on the disk.
pub fn write(config: &Path, role: &RoleInfo) -> io::Result<()> {
    let dir = config.join(DIR);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let file = dir.join(format!("{}.md", role.id));
    let new = dir.join(format!(".{}.{}.new", role.id, uuid::Uuid::new_v4()));
    let bytes = render(role);
    let mut options = OpenOptions::new();
    let mut file_handle = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    let written = file_handle
        .write_all(bytes.as_bytes())
        .and_then(|()| file_handle.sync_all())
        .and_then(|()| fs::rename(&new, &file));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

/// Removes `agents/<id>.md` from the config directory. One that is not there is no
/// error. Blocks on the disk.
pub fn delete(config: &Path, id: &AgentId) -> io::Result<()> {
    let file = config.join(DIR).join(format!("{id}.md"));
    match fs::remove_file(&file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> AgentId {
        AgentId::new(name)
    }

    const GOOD: &str = "\
+++
description = \"Reviews a change.\"
model = \"openai/gpt-6\"
tools = [\"read_file\", \"grep\"]
+++

You are a reviewer.
";

    #[test]
    fn a_role_is_read_from_the_file() {
        let role = parse(&id("reviewer"), GOOD).unwrap();
        assert_eq!(role.id, id("reviewer"));
        assert_eq!(role.description, "Reviews a change.");
        assert_eq!(role.model, Some("openai/gpt-6".parse().unwrap()));
        assert_eq!(
            role.tools,
            Some(vec!["grep".to_string(), "read_file".to_string()])
        );
        assert_eq!(role.prompt, "You are a reviewer.");

        // Only a description is needed.
        let plain = "+++\ndescription = \"Looks\"\n+++\n\nLook.\n";
        let role = parse(&id("looker"), plain).unwrap();
        assert_eq!((&role.model, &role.tools), (&None, &None));
        let made = def(&role);
        assert_eq!(made.tools, ToolFilter::All);
        assert_eq!(made.system_prompt, "Look.");

        // Without tools it has none.
        let none = parse(
            &id("quiet"),
            "+++\ndescription = \"Quiet\"\ntools = []\n+++\n\nShh.\n",
        )
        .unwrap();
        assert_eq!(def(&none).tools, ToolFilter::Only(Vec::new()));

        // What it writes reads back the same.
        let text = render(&role);
        assert_eq!(parse(&id("looker"), &text).unwrap(), role);
        let text = render(&none);
        assert_eq!(parse(&id("quiet"), &text).unwrap(), none);
    }

    #[test]
    fn a_broken_role_says_why() {
        let is_err = |text: &str| parse(&id("r"), text).unwrap_err();
        assert!(is_err("description = \"No frontmatter\"\n").contains("+++"));
        assert!(is_err("+++\ndescription = \"x\"\n+++\n").contains("prompt"));
        assert!(is_err("+++\ntools = []\n+++\n\nx\n").contains("description"));
        assert!(is_err("+++\ndescription = \"\"\n+++\n\nx\n").contains("description"));
        assert!(is_err("+++\ndescription = \"x\"\nwhat = 1\n+++\n\nx\n").contains("frontmatter"));
        assert!(is_err("+++\ndescription = \"x\"\nmodel = \"nope\"\n+++\n\nx\n").contains("model"));
        assert!(is_err("+++\ndescription = \"x\"\ntools = [\"\"]\n+++\n\nx\n").contains("tools"));
        // The id is the name of the file.
        assert!(parse(&id("has space"), GOOD).is_err());
        assert!(parse(&id(""), GOOD).is_err());
        assert!(parse(&id("-starts-with-dash"), GOOD).is_err());
        assert!(parse(&id(&"a".repeat(MAX_ID + 1)), GOOD).is_err());
        assert!(parse(&id("ok-id_1"), GOOD).is_ok());
        // A file of DOS line endings still works.
        let dos = GOOD.replace('\n', "\r\n");
        assert!(parse(&id("reviewer"), &dos).is_ok());
    }

    #[test]
    fn a_directory_of_roles_skips_what_it_cannot_use() {
        let dir = tempfile::tempdir().unwrap();
        let roles = dir.path().join(DIR);
        fs::create_dir_all(&roles).unwrap();
        fs::write(roles.join("reviewer.md"), GOOD).unwrap();
        fs::write(roles.join("broken.md"), "+++\n+++\n").unwrap();
        fs::write(roles.join("notes.txt"), GOOD).unwrap();
        fs::write(roles.join(".hidden.md"), GOOD).unwrap();

        let (found, problems) = read_dir(&roles).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, id("reviewer"));
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].file, "broken.md");

        // A directory that is not there has no roles, and no problem.
        let none = read_dir(&dir.path().join("elsewhere")).unwrap();
        assert_eq!(none, (Vec::new(), Vec::new()));
    }

    #[test]
    fn writing_and_removing_a_role_stays_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let role = parse(&id("reviewer"), GOOD).unwrap();
        write(&config, &role).unwrap();
        let file = config.join(DIR).join("reviewer.md");
        let mode = fs::metadata(&file).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(mode.mode() & 0o777, 0o600);
        let (found, problems) = read_dir(&config.join(DIR)).unwrap();
        assert!(problems.is_empty());
        assert_eq!(found, vec![role.clone()]);

        // A new file takes the place of the old one, and nothing else is left.
        let mut next = role.clone();
        next.description = "Looks again.".to_string();
        write(&config, &next).unwrap();
        let (found, _) = read_dir(&config.join(DIR)).unwrap();
        assert_eq!(found, vec![next]);
        assert_eq!(fs::read_dir(config.join(DIR)).unwrap().count(), 1);

        delete(&config, &id("reviewer")).unwrap();
        delete(&config, &id("reviewer")).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn the_project_comes_before_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let repo = dir.path().join("repo");
        let nested = repo.join("a/b");
        fs::create_dir_all(&nested).unwrap();
        fs::write(repo.join(".git"), "gitdir: elsewhere").unwrap();
        fs::create_dir_all(repo.join(PROJECT_DIR)).unwrap();

        let global = "+++\ndescription = \"Global.\"\n+++\n\nFrom the config.\n";
        let project = "+++\ndescription = \"Project.\"\n+++\n\nFrom the repo.\n";
        fs::create_dir_all(config.join(DIR)).unwrap();
        fs::write(config.join(DIR).join("reviewer.md"), global).unwrap();
        fs::write(repo.join(PROJECT_DIR).join("reviewer.md"), project).unwrap();
        fs::write(config.join(DIR).join("only-global.md"), global).unwrap();

        // The file is at the top of the repository, not next to the working directory.
        let read = resolve(&config, &id("reviewer"), &nested).unwrap();
        assert_eq!(read.description, "Project.");
        let read = list_for(&config, &nested);
        assert_eq!(
            read.iter()
                .map(|r| r.description.as_str())
                .collect::<Vec<_>>(),
            ["Global.", "Project."]
        );

        // Without a project role the one of the config is used.
        let read = resolve(&config, &id("only-global"), &nested).unwrap();
        assert_eq!(read.description, "Global.");
        assert!(resolve(&config, &id("nobody"), &nested).is_none());

        // Outside a repository the working directory itself is the top.
        let plain = dir.path().join("plain");
        fs::create_dir_all(plain.join(PROJECT_DIR)).unwrap();
        fs::write(plain.join(PROJECT_DIR).join("local.md"), project).unwrap();
        assert_eq!(project_root(&plain), plain);
        assert!(resolve(&config, &id("local"), &plain).is_some());

        // A broken project file does not hide the one of the config.
        fs::write(repo.join(PROJECT_DIR).join("reviewer.md"), "nope").unwrap();
        let read = resolve(&config, &id("reviewer"), &nested).unwrap();
        assert_eq!(read.description, "Global.");
    }
}
