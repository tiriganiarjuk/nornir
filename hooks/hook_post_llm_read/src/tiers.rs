//! What a file depends on, in tiers by how near each definition is to it.
//!
//!   direct   — what the file imports
//!   second   — what the direct ones use, where the file does not import it itself
//!   further  — everything beyond, as a count
//!
//! Which tier a definition is in comes from resolving one step at a time: a
//! definition the file imports is direct, however else it is also reached.
//! The file's own definitions are in no tier, since the reader has the file.
//!
//! No I/O of its own: file bytes come through a callback, as in the resolver.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use dep_resolve_core::resolve::{resolve_file, resolve_function, ResolveConfig, Target};
use dep_resolve_core::{ResolveError, ResolveMode, ResolvedSymbol};

/// A definition and its body, which the resolver gives without docstrings and comments.
pub struct Definition {
    /// `path::name`, the path relative to the project root.
    pub key: String,
    pub body: String,
}

/// A definition the file imports, with the signature that can stand in for its body.
pub struct Import {
    pub definition: Definition,
    pub signature: String,
    /// Whether what it uses could be resolved. Where it could not, what it uses
    /// is among `Tiers::further`, since nothing tells how near it is.
    pub uses_resolved: bool,
}

/// The tiers of one file, each in the resolver's order, dependencies first.
pub struct Tiers {
    /// Absolute path of the directory that every key's path is relative to.
    pub project_root: String,
    pub direct: Vec<Import>,
    pub second: Vec<Definition>,
    /// How many definitions are in neither tier.
    pub further: usize,
    /// Dependency problems found on the way, one line each.
    pub findings: Vec<String>,
}

impl Tiers {
    pub fn is_empty(&self) -> bool {
        self.direct.is_empty() && self.findings.is_empty()
    }
}

/// Resolve a file's dependencies and sort them into tiers.
pub fn gather_tiers<F>(target: &Target, read_file: F) -> Result<Tiers, ResolveError>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let imported = resolve_file(target, &read_file, &one_step())?;
    let uses: HashMap<String, Option<Vec<String>>> = imported
        .symbols
        .iter()
        .map(|symbol| (symbol.key(), keys_used_by(symbol, target.project_root, &read_file)))
        .collect();
    let used: BTreeSet<&String> = uses.values().flatten().flatten().collect();
    let mut signatures: HashMap<String, String> =
        imported.symbols.into_iter().map(|symbol| (symbol.key(), symbol.rendered)).collect();

    let everything = resolve_file(target, &read_file, &every_step())?;
    let mut tiers = Tiers {
        project_root: target.project_root.to_string(),
        direct: Vec::new(),
        second: Vec::new(),
        further: 0,
        findings: everything.findings.iter().map(ToString::to_string).collect(),
    };
    for symbol in everything.symbols {
        if symbol.file == everything.entry {
            continue;
        }
        let definition = Definition { key: symbol.key(), body: symbol.rendered };
        if let Some(signature) = signatures.remove(&definition.key) {
            let uses_resolved = uses.get(&definition.key).is_some_and(Option::is_some);
            tiers.direct.push(Import { definition, signature, uses_resolved });
        } else if used.contains(&definition.key) {
            tiers.second.push(definition);
        } else {
            tiers.further += 1;
        }
    }
    Ok(tiers)
}

/// The keys of what one definition uses; `None` when it cannot be resolved on
/// its own, as when its file is replaced or removed while it is being read.
fn keys_used_by<F>(symbol: &ResolvedSymbol, project_root: &str, read_file: &F) -> Option<Vec<String>>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let file_path = Path::new(project_root).join(&symbol.file).to_string_lossy().to_string();
    let source = read_file(&file_path)?;
    let target = Target { file_path: &file_path, source: &source, project_root };
    let closure = resolve_function(&target, &symbol.name, read_file, &one_step()).ok()?;
    Some(closure.symbols.iter().map(ResolvedSymbol::key).collect())
}

/// The entry's own references and no more, as signatures.
fn one_step() -> ResolveConfig {
    ResolveConfig { mode: ResolveMode::Signatures, max_depth: 1 }
}

/// Every reference followed to its end, with bodies.
fn every_step() -> ResolveConfig {
    ResolveConfig { mode: ResolveMode::Full, max_depth: usize::MAX }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    /// The tiers of `app/main.py` in a project of these files. The resolver looks
    /// for modules on disk, so the project is written to a directory of its own.
    fn tiers_of_main(test_name: &str, files: &[(&str, &str)]) -> Result<Tiers, Box<dyn Error>> {
        tiers_of_main_read_by(test_name, files, |path| fs::read(path).ok())
    }

    /// The same, with every file read through `read_file`.
    fn tiers_of_main_read_by(
        test_name: &str,
        files: &[(&str, &str)],
        read_file: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Result<Tiers, Box<dyn Error>> {
        let root = std::env::temp_dir().join(format!("hook_post_llm_read_{test_name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, content) in files {
            let file = root.join(path);
            fs::create_dir_all(file.parent().ok_or("a file has a directory")?)?;
            fs::write(file, content)?;
        }
        let main = root.join("app/main.py");
        let source = fs::read(&main)?;
        let target = Target {
            file_path: &main.to_string_lossy(),
            source: &source,
            project_root: &root.to_string_lossy(),
        };
        let tiers = gather_tiers(&target, read_file)?;
        fs::remove_dir_all(&root)?;
        Ok(tiers)
    }

    fn direct_keys(tiers: &Tiers) -> Vec<&str> {
        tiers.direct.iter().map(|import| import.definition.key.as_str()).collect()
    }

    fn second_keys(tiers: &Tiers) -> Vec<&str> {
        tiers.second.iter().map(|definition| definition.key.as_str()).collect()
    }

    #[test]
    fn each_definition_is_in_the_tier_of_its_distance() -> TestResult {
        let tiers = tiers_of_main(
            "distance",
            &[
                ("app/main.py", "from app.one import one\n\ndef main():\n    return one()\n"),
                ("app/one.py", "from app.two import two\n\ndef one():\n    return two()\n"),
                ("app/two.py", "from app.three import three\n\ndef two():\n    return three()\n"),
                ("app/three.py", "from app.four import four\n\ndef three():\n    return four()\n"),
                ("app/four.py", "def four():\n    return 4\n"),
            ],
        )?;
        assert_eq!(direct_keys(&tiers), vec!["app/one.py::one"]);
        assert_eq!(second_keys(&tiers), vec!["app/two.py::two"]);
        assert_eq!(tiers.further, 2);
        Ok(())
    }

    #[test]
    fn an_import_also_reached_through_another_import_is_direct() -> TestResult {
        // `alpha` comes first and leads to `zeta` by two steps; `main` imports `zeta` too.
        let tiers = tiers_of_main(
            "double_reach",
            &[
                ("app/main.py", "from app.alpha import alpha\nfrom app.zeta import zeta\n"),
                ("app/alpha.py", "from app.middle import middle\n\ndef alpha():\n    return middle()\n"),
                ("app/middle.py", "from app.zeta import zeta\n\ndef middle():\n    return zeta()\n"),
                ("app/zeta.py", "from app.leaf import leaf\n\ndef zeta():\n    return leaf()\n"),
                ("app/leaf.py", "def leaf():\n    return 1\n"),
            ],
        )?;
        assert_eq!(direct_keys(&tiers), vec!["app/zeta.py::zeta", "app/alpha.py::alpha"]);
        assert_eq!(second_keys(&tiers), vec!["app/leaf.py::leaf", "app/middle.py::middle"]);
        assert_eq!(tiers.further, 0);
        Ok(())
    }

    #[test]
    fn an_import_carries_its_body_and_its_signature() -> TestResult {
        let tiers = tiers_of_main(
            "forms",
            &[
                ("app/main.py", "from app.one import one\n"),
                ("app/one.py", "def one(count: int) -> int:\n    return count + 1\n"),
            ],
        )?;
        let import = tiers.direct.first().ok_or("one import")?;
        assert_eq!(import.definition.body, "def one(count: int) -> int:\n    return count + 1");
        assert_eq!(import.signature, "def one(count: int) -> int");
        Ok(())
    }

    #[test]
    fn the_file_s_own_definitions_are_in_no_tier() -> TestResult {
        let tiers = tiers_of_main(
            "own",
            &[
                ("app/main.py", "from app.one import one\n\ndef own():\n    return 1\n"),
                ("app/one.py", "from app.main import own\n\ndef one():\n    return own()\n"),
            ],
        )?;
        assert_eq!(direct_keys(&tiers), vec!["app/one.py::one"]);
        assert!(second_keys(&tiers).is_empty());
        assert_eq!(tiers.further, 0);
        Ok(())
    }

    #[test]
    fn an_import_that_cannot_be_resolved_on_its_own_is_known_as_such() -> TestResult {
        // `one.py` holds no definition for a moment, on the read that asks what `one` uses.
        let reads_of_one = std::cell::Cell::new(0);
        let tiers = tiers_of_main_read_by(
            "unresolved_uses",
            &[
                ("app/main.py", "from app.one import one\nfrom app.other import other\n"),
                ("app/one.py", "from app.two import two\n\ndef one():\n    return two()\n"),
                ("app/two.py", "def two():\n    return 2\n"),
                ("app/other.py", "def other():\n    return 3\n"),
            ],
            |path| {
                if path.ends_with("one.py") {
                    reads_of_one.set(reads_of_one.get() + 1);
                    if reads_of_one.get() == 2 {
                        return Some(Vec::new());
                    }
                }
                fs::read(path).ok()
            },
        )?;
        let resolved: Vec<(&str, bool)> =
            tiers.direct.iter().map(|import| (import.definition.key.as_str(), import.uses_resolved)).collect();
        assert_eq!(resolved, vec![("app/other.py::other", true), ("app/one.py::one", false)]);
        assert!(second_keys(&tiers).is_empty());
        assert_eq!(tiers.further, 1);
        Ok(())
    }

    #[test]
    fn a_file_that_imports_nothing_of_the_project_has_no_tiers() -> TestResult {
        let tiers = tiers_of_main("none", &[("app/main.py", "import os\n\ndef main():\n    return os.name\n")])?;
        assert!(tiers.is_empty());
        Ok(())
    }

    #[test]
    fn a_dependency_problem_is_a_finding() -> TestResult {
        let tiers = tiers_of_main(
            "finding",
            &[("app/main.py", "from app.one import absent\n"), ("app/one.py", "def present():\n    return 1\n")],
        )?;
        assert_eq!(tiers.findings.len(), 1);
        assert!(!tiers.is_empty());
        Ok(())
    }
}
