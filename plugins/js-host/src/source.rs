//! Reads a plugin from its directory, and turns TypeScript into JavaScript.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use js_engine::{Modules, candidates};
use oxc::allocator::Allocator;
use oxc::ast::ast::{Program, Statement};
use oxc::codegen::Codegen;
use oxc::diagnostics::{OxcDiagnostic, Severity};
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;
use oxc::transformer::{TransformOptions, Transformer};

/// The module with `reject` and `approve`.
const MH: &str = "mh";
const MH_SOURCE: &str = include_str!("mh.js");
const ENTRIES: [&str; 2] = ["index.ts", "index.js"];
/// The engine knows at least this version of the language.
const TARGET: &str = "es2023";

/// The whole program of a plugin, in JavaScript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub entry: &'static str,
    pub modules: Arc<Modules>,
}

/// Reads the entry and everything that it imports. `Ok(None)` means that the directory is
/// gone.
pub fn read(dir: &Path) -> Result<Option<Source>, String> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let found: Vec<_> = ENTRIES
        .into_iter()
        .filter(|entry| dir.join(entry).is_file())
        .collect();
    let entry = match found[..] {
        [entry] => entry,
        [] => return Err("there is no index.ts or index.js".to_string()),
        _ => return Err("there are both an index.ts and an index.js".to_string()),
    };
    let mut modules = Modules::from([(MH.to_string(), MH_SOURCE.to_string())]);
    let mut open = vec![entry.to_string()];
    while let Some(name) = open.pop() {
        if modules.contains_key(&name) {
            continue;
        }
        let text = fs::read_to_string(dir.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        let module = compile(&name, text)?;
        for import in module.imports {
            open.extend(find(dir, &name, &import)?);
        }
        modules.insert(name, module.code);
    }
    Ok(Some(Source {
        entry,
        modules: Arc::new(modules),
    }))
}

/// The file that an import means. `None` is the module `mh`.
fn find(dir: &Path, base: &str, import: &str) -> Result<Option<String>, String> {
    if import == MH {
        return Ok(None);
    }
    if !import.starts_with("./") && !import.starts_with("../") {
        return Err(format!(
            "{base}: cannot import `{import}`: only `mh` and files of the plugin can be imported"
        ));
    }
    let names = candidates(base, import)
        .ok_or_else(|| format!("{base}: `{import}` is outside of the directory of the plugin"))?;
    let is_file = |name: &String| match fs::metadata(dir.join(name)) {
        Ok(found) => found.is_file(),
        Err(error) => error.kind() == ErrorKind::PermissionDenied,
    };
    let found = names.into_iter().find(is_file);
    let found = found.ok_or_else(|| format!("{base}: there is no file `{import}`"))?;
    Ok(Some(found))
}

struct Module {
    code: String,
    /// What it imports when it is loaded, without `import()`.
    imports: BTreeSet<String>,
}

fn compile(name: &str, text: String) -> Result<Module, String> {
    let is_ts = name.ends_with(".ts");
    if !is_ts && !name.ends_with(".js") {
        return Err(format!("{name}: only .ts and .js files can be imported"));
    }
    let allocator = Allocator::default();
    let kind = if is_ts {
        SourceType::ts()
    } else {
        SourceType::mjs()
    };
    let parsed = Parser::new(&allocator, &text, kind).parse();
    check(name, &text, parsed.diagnostics)?;
    let mut program = parsed.program;
    if !is_ts {
        let imports = imports(&program);
        return Ok(Module {
            code: text,
            imports,
        });
    }
    let built = SemanticBuilder::new().with_enum_eval(true).build(&program);
    check(name, &text, built.diagnostics)?;
    let scoping = built.semantic.into_scoping();
    let options = TransformOptions::from_target(TARGET)?;
    let result = Transformer::new(&allocator, Path::new(name), &options)
        .build_with_scoping(scoping, &mut program);
    check(name, &text, result.diagnostics)?;
    Ok(Module {
        code: Codegen::new().build(&program).code,
        // An import that is only for types is gone now.
        imports: imports(&program),
    })
}

fn imports(program: &Program<'_>) -> BTreeSet<String> {
    let sources = program.body.iter().filter_map(|statement| match statement {
        Statement::ImportDeclaration(import) => Some(&import.source),
        Statement::ExportAllDeclaration(export) => Some(&export.source),
        Statement::ExportFromDeclaration(export) => Some(&export.source),
        _ => None,
    });
    let names = sources.filter_map(|source| source.value.as_str());
    names.map(String::from).collect()
}

/// The first error, with its place.
fn check(
    name: &str,
    text: &str,
    diagnostics: impl IntoIterator<Item = OxcDiagnostic>,
) -> Result<(), String> {
    let mut diagnostics = diagnostics.into_iter();
    let Some(error) = diagnostics.find(|found| found.severity == Severity::Error) else {
        return Ok(());
    };
    let offset = error.labels.first().map(|label| label.offset() as usize);
    let before = offset.and_then(|offset| text.get(..offset));
    let place = before.map(|before| {
        let line = before.matches('\n').count() + 1;
        let column = before.chars().rev().take_while(|c| *c != '\n').count() + 1;
        format!(":{line}:{column}")
    });
    let place = place.unwrap_or_default();
    Err(format!("{name}{place}: {}", error.message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn js(text: &str) -> Result<Module, String> {
        compile("a.ts", text.to_string())
    }

    #[test]
    fn types_go_away() {
        let module = js("import { reject, type Context } from 'mh';\n\
             import type { X } from './x';\n\
             import { Y } from './only-a-type';\n\
             import { z } from './z';\n\
             enum Color { Red, Green }\n\
             export const f = (c: Context, x: X, y: Y): number => z(reject(Color.Green)) as number;")
        .unwrap();
        assert!(!module.code.contains("Context"), "{}", module.code);
        assert_eq!(module.imports, ["./z", "mh"].map(String::from).into());
    }

    #[test]
    fn an_error_names_its_place() {
        let error = js("const a = 1;\nconst = 2;").err().unwrap();
        assert!(error.starts_with("a.ts:2:7: "), "{error}");
        let error = js("let a = 1;\nlet a = 2;").err().unwrap();
        assert!(error.starts_with("a.ts:"), "{error}");
    }

    #[test]
    fn imports_stay_in_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join("p").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        fs::write(dir.path().join("secret.js"), "export default 1").unwrap();
        let read = || read(&dir.path().join("p"));

        assert_eq!(read(), Ok(None));
        write("index.ts", "import './lib/a'; import './lib/b.js';");
        write("lib/a.ts", "export * from '../c'; export { x } from './b'");
        write("lib/b.js", "export const x = 1");
        assert_eq!(read(), Err("lib/a.ts: there is no file `../c`".to_string()));
        write("c.ts", "import '../secret'");
        let outside = "c.ts: `../secret` is outside of the directory of the plugin";
        assert_eq!(read(), Err(outside.to_string()));
        write("c.ts", "import 'left-pad'");
        assert!(read().unwrap_err().contains("only `mh` and files"));
        write("c.ts", "");
        let source = read().unwrap().unwrap();
        let names: Vec<_> = source.modules.keys().collect();
        assert_eq!(names, ["c.ts", "index.ts", "lib/a.ts", "lib/b.js", "mh"]);
        write("index.js", "");
        assert!(read().unwrap_err().contains("both"));
    }

    /// How long one file takes. There is no cache because of this number.
    #[test]
    #[ignore = "a measurement"]
    fn speed() {
        let one = "export function f(a: number, b: { c?: string }): string { return `${a}${b.c ?? ''}` }\n";
        for lines in [50, 500, 5000] {
            let text: String = (0..lines)
                .map(|i| one.replace("f(", &format!("f{i}(")))
                .collect();
            let size = text.len();
            let start = std::time::Instant::now();
            js(&text).unwrap();
            println!("{lines} lines, {size} bytes: {:?}", start.elapsed());
        }
    }
}
