# The dependency rules of plans/architecture.md, section "Repository 結構".
# Input: the output of `cargo metadata --no-deps`. Output: one line per broken rule.
#
# The rules look at direct dependencies of every kind (normal, dev, build).

.workspace_root as $root

# Where a directory is in the repository: {layer: "plugins", dir: "tool-fs"}.
| def place: ltrimstr($root + "/") | split("/") | {layer: .[0], dir: .[1]};

# The contracts that each contract may depend on. `auth` and `session` are at the
# bottom, `tools` and `llm` are in the middle and do not depend on each other, `agent`
# is at the top.
def allowed_contracts: {
  auth: [],
  session: [],
  remote: [],
  ui: ["session"],
  workspace: ["session"],
  terminal: ["session"],
  tools: ["auth", "session"],
  llm: ["auth", "session"],
  agent: ["auth", "session", "tools", "llm"]
};

def is($layer; $dir): .layer == $layer and .dir == $dir;

# The broken rules of one package as a whole.
def package_rules:
  .where as $p
  | if $p.layer == "contracts" and (allowed_contracts[$p.dir] | not) then
      "has no rule yet: add contracts/\($p.dir) to allowed_contracts in ci/check-deps.jq and to plans/architecture.md"
    else empty end;

# The broken rules of one dependency `$d` of the package at `$p`.
def dependency_rules($p; $d):
  ($d.where // {}) as $to
  | "\($to.layer)/\($to.dir)" as $target
  | (
      if $d.name == "gpui"
         and ($p | is("crates"; "ui-native-api") | not)
         and ($p.layer == "plugins" and ($p.dir | startswith("ui-")) | not)
      then "depends on gpui: only crates/ui-native-api and the plugins named ui-* may" else empty end
    ),
    (
      if $d.name == "gpui_platform" and ($p | is("crates"; "ui-native-api") | not)
      then "depends on gpui_platform: only crates/ui-native-api may" else empty end
    ),
    (
      # No crate of the workspace at all: a library in crates/ can depend on contracts,
      # so the core would reach a contract through it.
      if ($p | is("crates"; "mh-core")) and $to.layer != null
      then "depends on \($target): the core depends on no other crate of the workspace" else empty end
    ),
    (
      if ($p | is("crates"; "siwc")) and $to.layer != null and ($to | is("contracts"; "auth") | not)
      then "depends on \($target): siwc may depend only on contracts/auth" else empty end
    ),
    (
      if $p.layer == "crates" and $p.dir != "mh-cli" and $p.dir != "mh-core" and $to.layer == "plugins"
      then "depends on \($target): only crates/mh-cli may depend on plugins" else empty end
    ),
    (
      if $p.layer == "contracts" and $to.layer == "plugins"
      then "depends on \($target): a contract depends on no plugin" else empty end
    ),
    (
      if $p.layer == "contracts" and $to.layer == "crates" and $to.dir != "mh-core"
      then "depends on \($target): of crates/, a contract may depend only on mh-core" else empty end
    ),
    (
      if ($p | is("contracts"; "auth")) and ($to | is("crates"; "mh-core"))
      then "depends on \($target): contracts/auth must stay usable from crates/siwc, without the core" else empty end
    ),
    (
      if $p.layer == "contracts" and $to.layer == "contracts"
         and ((allowed_contracts[$p.dir] // []) | index($to.dir) | not)
      then "depends on \($target): contracts/\($p.dir) may depend only on these contracts: \(allowed_contracts[$p.dir] // [] | join(", ") | if . == "" then "none" else . end)" else empty end
    ),
    (
      if $p.layer == "plugins" and $to.layer == "plugins"
      then "depends on \($target): plugins depend on contracts, not on each other" else empty end
    );

.packages[]
| {
    name,
    where: (.manifest_path | rtrimstr("/Cargo.toml") | place),
    deps: [.dependencies[] | {name, where: (if .path then .path | place else null end)}]
  }
| "\(.where.layer)/\(.where.dir)" as $label
| (package_rules, (.where as $p | .deps[] as $d | dependency_rules($p; $d)))
| "\($label) \(.)"
