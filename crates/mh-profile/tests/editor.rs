use std::fs;
use std::os::unix::fs::symlink;

use mh_profile::Profiles;

const KNOWN: &[&str] = &["llm-core", "agent-default", "other"];
const BASE: &str = r#"[profile]
plugins = ["llm-core", "agent-default"]

[plugin.llm-core]
providers = ["local"]
[plugin.llm-core.provider.local]
url = "https://example.org"
"#;

fn profiles() -> (tempfile::TempDir, Profiles) {
    let dir = tempfile::tempdir().unwrap();
    let profiles = Profiles {
        builtin: &[("desktop", BASE)],
        dir: dir.path().join("mh"),
    };
    (dir, profiles)
}

#[test]
fn save_only_the_overrides_and_refuse_stale_edits() {
    let (_dir, profiles) = profiles();
    let doc = profiles.document("desktop").unwrap();
    assert!(!doc.path.exists());
    let mut form = profiles.form("desktop", &doc.text, KNOWN).unwrap();
    assert_eq!(form.providers, ["local"]);
    form.default_model = "local/large".into();
    form.small_model = "local/small".into();
    form.plugins.push("other".into());
    let draft = profiles.edit("desktop", &doc.text, KNOWN, &form).unwrap();
    assert!(!draft.contains("providers"));
    assert_eq!(profiles.form("desktop", &draft, KNOWN).unwrap(), form);
    let saved = profiles.save(&doc, &draft).unwrap();
    assert_eq!(profiles.document("desktop").unwrap(), saved);
    let settings = profiles.read("desktop").unwrap().settings(KNOWN).unwrap();
    assert_eq!(
        settings["llm-core"]["provider"]["local"]["url"].as_str(),
        Some("https://example.org")
    );
    assert_eq!(
        settings["agent-default"]["small_model"].as_str(),
        Some("local/small")
    );
    assert!(profiles.save(&doc, &doc.text).is_err());
    assert!(profiles.save(&saved, "[").is_err());
    assert_eq!(fs::read_to_string(&saved.path).unwrap(), draft);
    let next = profiles.save(&saved, &doc.text).unwrap();
    fs::write(&saved.path, &draft).unwrap();
    assert!(profiles.save(&next, &doc.text).is_err());
    assert_eq!(fs::read_to_string(&saved.path).unwrap(), draft);
}

#[test]
fn edit_an_extension_and_preserve_unrelated_fields_and_comments() {
    let (_dir, profiles) = profiles();
    let text = r#"[profile]
extends = "desktop"
add = ["other"]
remove = ["agent-default"]

[plugin.llm-core]
default_model = "local/a"
# Keep me
extra = true

[plugin.other]
key = 7
"#;
    let mut form = profiles.form("mine", text, KNOWN).unwrap();
    assert_eq!(profiles.edit("mine", text, KNOWN, &form).unwrap(), text);
    form.plugins = vec!["llm-core".into(), "agent-default".into()];
    form.providers = vec!["different".into()];
    form.default_model.clear();
    let draft = profiles.edit("mine", text, KNOWN, &form).unwrap();
    assert!(draft.contains("# Keep me\nextra = true"));
    assert!(!draft.contains("plugin.other"));
    assert!(!draft.contains("default_model"));
    assert!(!draft.contains("remove"));
    assert!(!draft.contains("add"));
    assert_eq!(profiles.form("mine", &draft, KNOWN).unwrap(), form);
    form.plugins = vec!["agent-default".into()];
    let draft = profiles.edit("mine", &draft, KNOWN, &form).unwrap();
    assert!(draft.contains("remove = [\"llm-core\"]"));
    assert!(!draft.contains("plugin.llm-core"));
}

#[test]
fn full_profile_and_inline_tables_keep_their_shape() {
    let (_dir, profiles) = profiles();
    let text = r#"profile = { plugins = ["llm-core", "other"] }
plugin = { llm-core = { providers = ["p"] }, other = { x = 1 } }
"#;
    let mut form = profiles.form("mine", text, KNOWN).unwrap();
    form.plugins.pop();
    form.plugins.push("agent-default".into());
    form.small_model = "p/m".into();
    let draft = profiles.edit("mine", text, KNOWN, &form).unwrap();
    assert!(!draft.contains("extends"));
    assert_eq!(profiles.form("mine", &draft, KNOWN).unwrap(), form);
}

#[test]
fn managed_files_cannot_be_replaced_even_if_the_link_appears_while_editing() {
    let (dir, profiles) = profiles();
    let original = profiles.document("desktop").unwrap();
    let local = profiles.save(&original, &original.text).unwrap();
    let managed = dir.path().join("managed");
    fs::rename(&local.path, &managed).unwrap();
    symlink(&managed, &local.path).unwrap();
    let linked = profiles.document("desktop").unwrap();
    assert!(linked.readonly);
    assert!(profiles.save(&linked, BASE).is_err());
    assert!(profiles.save(&local, BASE).is_err());
    assert!(local.path.is_symlink());
    assert_eq!(fs::read_to_string(&managed).unwrap(), original.text);
    fs::remove_file(&managed).unwrap();
    assert!(profiles.save(&original, BASE).is_err());
    assert!(local.path.is_symlink());
    assert!(profiles.document("../desktop").is_err());
}
