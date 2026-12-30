//! Profiles, checked by where the errors point.

use std::collections::BTreeMap;

use mh_profile::{NoSettings, Profile, Profiles};
use serde::Deserialize;

const BASE: &str = r#"[profile]
plugins = ["alpha", "beta"]

[plugin.alpha]
size = 1
names = ["a", "b"]

[plugin.alpha.inner]
x = 1
y = 2

[plugin.beta]
"#;

const BUILTIN: &[(&str, &str)] = &[
    ("base", BASE),
    (
        "broken",
        "[profile]\nplugins = [\"alpha\"]\n\n[plugin.alpha]\nsise = 1\n",
    ),
];

const KNOWN: [&str; 3] = ["alpha", "beta", "gamma"];

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Alpha {
    size: u32,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    inner: BTreeMap<String, u32>,
}

struct Case {
    _dir: tempfile::TempDir,
    profile: Result<Profile, String>,
}

fn read(name: &str, user: Option<&str>) -> Case {
    let dir = tempfile::tempdir().unwrap();
    if let Some(text) = user {
        std::fs::write(dir.path().join(format!("{name}.toml")), text).unwrap();
    }
    let profiles = Profiles {
        builtin: BUILTIN,
        dir: dir.path().to_path_buf(),
    };
    let profile = profiles.read(name).map_err(|e| e.to_string());
    Case { _dir: dir, profile }
}

/// The errors of a profile of the user, without the directory in front of the file.
fn errors(user: &str) -> Vec<String> {
    let case = read("mine", Some(user));
    let short = |e: String| e.rsplit_once('/').map_or(e.clone(), |(_, e)| e.to_string());
    let profile = match case.profile {
        Ok(profile) => profile,
        Err(e) => return vec![short(e)],
    };
    let plugins = match profile.plugins(&KNOWN) {
        Ok(plugins) => plugins,
        Err(all) => return all.iter().map(|e| short(e.to_string())).collect(),
    };
    let mut out = Vec::new();
    for plugin in plugins {
        let error = match plugin.name.as_str() {
            "alpha" => plugin.config.parse::<Alpha>().err(),
            _ => plugin.config.parse::<NoSettings>().err(),
        };
        out.extend(error.map(|e| short(e.to_string())));
    }
    out
}

#[test]
fn a_profile_can_extend_a_built_in_one() {
    let user = r#"[profile]
extends = "base"
add = ["gamma"]
remove = ["beta"]

[plugin.alpha]
names = ["c"]
inner = { y = 3, z = 4 }
"#;
    let case = read("base", Some(user));
    let profile = case.profile.unwrap();
    let plugins = profile.plugins(&KNOWN).unwrap();
    let names: Vec<&str> = plugins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["alpha", "gamma"]);
    // Tables are merged, arrays are replaced, and the rest stays.
    let alpha: Alpha = plugins[0].config.parse().unwrap();
    assert_eq!(alpha.size, 1);
    assert_eq!(alpha.names, ["c"]);
    let inner = [("x", 1), ("y", 3), ("z", 4)].map(|(k, v)| (k.to_string(), v));
    assert_eq!(alpha.inner, BTreeMap::from(inner));
}

#[test]
fn a_profile_without_extends_stands_alone() {
    let case = read("base", Some("[profile]\nplugins = [\"beta\"]\n"));
    let profile = case.profile.unwrap();
    let plugins = profile.plugins(&KNOWN).unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].name, "beta");
}

#[test]
fn a_missing_file_falls_back_to_the_built_in_profile() {
    let case = read("base", None);
    assert_eq!(case.profile.unwrap().plugins(&KNOWN).unwrap().len(), 2);
    let error = read("nothing", None).profile.unwrap_err();
    assert!(error.contains("there is no profile `nothing`"), "{error}");
    // A name cannot lead out of the directory.
    assert!(read("../base", None).profile.is_err());
}

#[test]
fn errors_point_at_the_line() {
    let extends = "[profile]\nextends = \"base\"\n";
    for (user, expected) in [
        ("[profile\n", "mine.toml:1:"),
        (
            "[plugin.alpha]\nsize = 1\n",
            "mine.toml:1:1: missing table `profile`",
        ),
        (
            "[profile]\nplugins = []\n[other]\n",
            "mine.toml:3:2: unknown field `other`",
        ),
        (
            "[profile]\nplugin = []\n",
            "mine.toml:2:1: unknown field `plugin`",
        ),
        ("[profile]\n", "mine.toml:1:1: missing field `plugins`"),
        (
            "[profile]\nplugins = [\n  \"alpha\",\n  \"nope\",\n]\n[plugin.alpha]\nsize = 1\n",
            "mine.toml:4:3: there is no plugin `nope`",
        ),
        (
            "[profile]\nplugins = [\"beta\", \"beta\"]\n",
            "mine.toml:2:20: the plugin `beta` is listed twice",
        ),
        (
            "[profile]\nplugins = [\"beta\"]\nadd = [\"alpha\"]\n",
            "mine.toml:3:8: `add` and `remove` need `extends`",
        ),
        (
            "[profile]\nextends = \"nope\"\n",
            "mine.toml:2:11: there is no built-in profile `nope`",
        ),
        (
            "[profile]\nextends = \"base\"\nplugins = []\n",
            "mine.toml:3:11: `plugins` cannot be used with `extends`",
        ),
        (
            "[profile]\nextends = \"base\"\nremove = [\"gamma\"]\n",
            "mine.toml:3:11: `gamma` is not in the profile",
        ),
        (
            &format!("{extends}\n[plugin.gamma]\n"),
            "mine.toml:4:9: the plugin `gamma` is not enabled",
        ),
        (
            &format!("{extends}\n[plugin.alpha]\nsise = 2\n"),
            "mine.toml:5:1: unknown field `sise`",
        ),
        (
            &format!("{extends}\n[plugin.alpha]\nsize = \"2\"\n"),
            "mine.toml:5:8: invalid type",
        ),
        (
            "[profile]\nplugins = [\"alpha\"]\n",
            "mine.toml:2:12: missing field `size`",
        ),
        (
            "[profile]\nextends = \"broken\"\n",
            "broken.toml:5:1: unknown field `sise`",
        ),
    ] {
        let got = errors(user);
        assert_eq!(got.len(), 1, "{user}\n{got:?}");
        assert!(
            got[0].starts_with(expected),
            "{user}\n{got:?}\nexpected {expected}"
        );
    }
}

#[test]
fn all_mistakes_in_the_lists_are_reported() {
    let got = errors("[profile]\nplugins = [\"x\", \"y\"]\n[plugin.beta]\n");
    assert_eq!(got.len(), 3, "{got:?}");
}
