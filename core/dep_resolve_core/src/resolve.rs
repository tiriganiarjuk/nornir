//! The symbol-level engine: from an entry, follow references until nothing
//! project-local is left, then order the result canonically.
//!
//! A reference inside a definition resolves, in this order, to
//!   a top-level definition in the same file,
//!   a name the file imports with `from … import …` (alias-aware),
//!   a public name of a module the file imports with `from … import *`.
//! Anything else — builtins, locals, third-party names — is not followed.
//!
//! A name imported from a package is what the package's `__init__.py` binds, and
//! where it binds no such name, the package's submodule: Python's own order. A
//! module is followed through what is taken from it, `module.name`; where it is
//! used by itself nothing says what is used, so everything public in it is.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tree_sitter::{Node, Tree};

use crate::extract::{extract_all_top_level_names, extract_symbols, find_top_level};
use crate::order::canonical_order;
use crate::references::{attribute_paths, collect_references};
use crate::ts::{
    extract_import_bindings, extract_module_info, extract_plain_import_modules,
    find_nodes_by_type, parse_python,
};
use crate::{Closure, Finding, ResolveError, ResolveMode, ResolvedSymbol};

/// Configuration for dependency resolution.
pub struct ResolveConfig {
    /// What to render: signatures, hybrid or full bodies.
    pub mode: ResolveMode,
    /// Reference hops followed from the entry; `usize::MAX` follows everything.
    /// Symbols at this depth are included and their references are not followed:
    /// where that leaves something out, the closure carries a finding.
    pub max_depth: usize,
}

/// The file an entry starts from, as the caller already holds it.
pub struct Target<'a> {
    /// Absolute path of the file.
    pub file_path: &'a str,
    /// Its bytes.
    pub source: &'a [u8],
    /// Absolute path of the project root that module paths resolve under.
    pub project_root: &'a str,
}

/// The attributes Python gives every module, defined in none.
const MODULE_ATTRIBUTES: [&str; 9] = [
    "__cached__", "__dict__", "__doc__", "__file__", "__loader__", "__name__", "__package__", "__path__", "__spec__",
];

/// Where a name imported into a file comes from.
#[derive(Debug)]
enum ImportTarget {
    /// `name` in `file`. Where `file` binds no such name, `submodule` is what is
    /// imported, if there is a module of that name beneath it.
    Name { file: PathBuf, name: String, submodule: Option<PathBuf> },
    /// A module in a directory that has no file of its own.
    Module { file: PathBuf },
}

impl ImportTarget {
    fn is_among(&self, names: &BTreeSet<(PathBuf, String)>) -> bool {
        match self {
            ImportTarget::Name { file, name, .. } => names.contains(&(file.to_path_buf(), name.to_string())),
            ImportTarget::Module { .. } => false,
        }
    }
}

/// What an imported name turns out to be.
enum Binding {
    /// A definition, or a name nothing defines: walking it tells which.
    Definition(Reference),
    /// The module in this file.
    Module(PathBuf),
}

/// A parsed file and its import table, loaded once per resolution.
struct LoadedFile {
    relative_path: String,
    source: Vec<u8>,
    tree: Tree,
    /// local name → where it comes from, for `from … import …`
    imports: HashMap<String, ImportTarget>,
    /// files imported with `from … import *`, in source order
    star_imports: Vec<PathBuf>,
}

impl LoadedFile {
    fn defines(&self, name: &str) -> bool {
        find_top_level(&self.tree, &self.source, name).is_some()
    }

    fn public_names(&self) -> Vec<String> {
        extract_all_top_level_names(&self.source, &self.tree)
    }
}

/// A reference resolved to the symbol it names.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Reference {
    file: PathBuf,
    name: String,
}

struct Engine<'a, F: Fn(&str) -> Option<Vec<u8>>> {
    project_root: &'a Path,
    read_file: &'a F,
    config: &'a ResolveConfig,
    /// Loaded files; `None` records a file that could not be read or parsed.
    files: HashMap<PathBuf, Option<Rc<LoadedFile>>>,
    visited: BTreeSet<(PathBuf, String)>,
    symbols: Vec<ResolvedSymbol>,
    edges: Vec<(String, String)>,
    /// The symbols at the maximum depth, whose references are not followed.
    at_limit: Vec<Reference>,
    findings: Vec<Finding>,
}

/// Resolve the closure of one top-level definition: the definition itself
/// (depth 0), what it references (depth 1), and so on.
pub fn resolve_function<F>(
    target: &Target,
    name: &str,
    read_file: F,
    config: &ResolveConfig,
) -> Result<Closure, ResolveError>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let mut engine = Engine::new(Path::new(target.project_root), &read_file, config);
    let target_path = PathBuf::from(target.file_path);
    let loaded = engine.load_entry(&target_path, target.source)?;
    if !loaded.defines(name) {
        return Err(ResolveError::NotTopLevel {
            file: loaded.relative_path.to_string(),
            name: name.to_string(),
        });
    }
    engine.walk(vec![Reference { file: target_path, name: name.to_string() }], 0);
    Ok(engine.finish(format!("{}::{name}", loaded.relative_path)))
}

/// Resolve the closure of a file's imports: every name it imports, and what it
/// uses of every module it imports (depth 1), what those reference (depth 2),
/// and so on. The file's own definitions are not part of the result.
pub fn resolve_file<F>(
    target: &Target,
    read_file: F,
    config: &ResolveConfig,
) -> Result<Closure, ResolveError>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let mut engine = Engine::new(Path::new(target.project_root), &read_file, config);
    let target_path = PathBuf::from(target.file_path);
    let loaded = engine.load_entry(&target_path, target.source)?;
    let mut entries: Vec<Reference> = Vec::new();
    for (local, import) in &loaded.imports {
        entries.extend(engine.references_through(import, local, loaded.tree.root_node(), &loaded.source));
    }
    for star_file in &loaded.star_imports {
        entries.extend(engine.public_references(star_file));
    }
    entries.sort();
    engine.walk(entries, 1);
    Ok(engine.finish(loaded.relative_path.to_string()))
}

impl<'a, F: Fn(&str) -> Option<Vec<u8>>> Engine<'a, F> {
    fn new(project_root: &'a Path, read_file: &'a F, config: &'a ResolveConfig) -> Self {
        Engine {
            project_root,
            read_file,
            config,
            files: HashMap::new(),
            visited: BTreeSet::new(),
            symbols: Vec::new(),
            edges: Vec::new(),
            at_limit: Vec::new(),
            findings: Vec::new(),
        }
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(self.project_root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| path.to_string_lossy().to_string())
    }

    /// Load the entry file from bytes the caller already has.
    fn load_entry(&mut self, path: &Path, source: &[u8]) -> Result<Rc<LoadedFile>, ResolveError> {
        let loaded = self
            .parse_loaded(path, source.to_vec())
            .ok_or_else(|| ResolveError::Parse { file: self.relative(path) })?;
        let loaded = Rc::new(loaded);
        self.files.insert(path.to_path_buf(), Some(Rc::clone(&loaded)));
        Ok(loaded)
    }

    /// Load a dependency file through the callback; `None` (once, with a
    /// finding) when it cannot be read or parsed.
    fn load(&mut self, path: &Path) -> Option<Rc<LoadedFile>> {
        if !self.files.contains_key(path) {
            let bytes = (self.read_file)(&path.to_string_lossy());
            let loaded = bytes.and_then(|b| self.parse_loaded(path, b)).map(Rc::new);
            if loaded.is_none() {
                self.findings.push(Finding::Unreadable { file: self.relative(path) });
            }
            self.files.insert(path.to_path_buf(), loaded);
        }
        self.files.get(path).and_then(|entry| entry.as_ref().map(Rc::clone))
    }

    fn parse_loaded(&mut self, path: &Path, source: Vec<u8>) -> Option<LoadedFile> {
        let tree = parse_python(&source).ok()?;
        let relative_path = self.relative(path);
        let (imports, star_imports) = self.import_table(path, &source, &tree);
        self.note_plain_project_imports(&relative_path, &source, &tree);
        Some(LoadedFile { relative_path, source, tree, imports, star_imports })
    }

    fn import_table(
        &self,
        file_path: &Path,
        source: &[u8],
        tree: &Tree,
    ) -> (HashMap<String, ImportTarget>, Vec<PathBuf>) {
        let mut imports = HashMap::new();
        let mut star_imports = Vec::new();
        for node in find_nodes_by_type(tree.root_node(), "import_from_statement") {
            let (module_path, level) = extract_module_info(node, source);
            let dotted = if level > 0 {
                resolve_relative_module(file_path, &module_path, level)
            } else {
                module_path
            };
            let package = resolve_module_to_file(&dotted, self.project_root);
            for binding in extract_import_bindings(node, source) {
                if binding.local == "*" {
                    star_imports.extend(package.as_deref().map(Path::to_path_buf));
                    continue;
                }
                let submodule = exact_module_file(&format!("{dotted}.{}", binding.original), self.project_root);
                let import = match (&package, submodule) {
                    (Some(file), submodule) => {
                        ImportTarget::Name { file: file.to_path_buf(), name: binding.original, submodule }
                    }
                    (None, Some(file)) => ImportTarget::Module { file },
                    (None, None) => continue,
                };
                imports.insert(binding.local, import);
            }
        }
        (imports, star_imports)
    }

    fn note_plain_project_imports(&mut self, relative_path: &str, source: &[u8], tree: &Tree) {
        for node in find_nodes_by_type(tree.root_node(), "import_statement") {
            for module in extract_plain_import_modules(node, source) {
                if resolve_module_to_file(&module, self.project_root).is_some() {
                    self.findings.push(Finding::PlainProjectImport {
                        file: relative_path.to_string(),
                        line: node.start_position().row + 1,
                        module,
                    });
                }
            }
        }
    }

    /// Walk from `entries`, which are at `depth`, nearest first: a definition is met by
    /// its shortest way from the entry, so the depth it is recorded at is its distance.
    fn walk(&mut self, entries: Vec<Reference>, depth: usize) {
        let (mut nearest, mut depth) = (entries, depth);
        while !nearest.is_empty() {
            let mut one_further = Vec::new();
            for reference in &nearest {
                one_further.extend(self.visit(&reference.file, &reference.name, depth));
            }
            nearest = one_further;
            depth += 1;
        }
    }

    /// Record `name` from `file` at `depth`, and return what it references, which is
    /// one step further. Nothing is returned for a definition recorded before.
    fn visit(&mut self, file: &Path, name: &str, depth: usize) -> Vec<Reference> {
        if !self.visited.insert((file.to_path_buf(), name.to_string())) {
            return Vec::new();
        }
        let Some(loaded) = self.load(file) else {
            return Vec::new();
        };
        if !loaded.defines(name) {
            return self.follow_reexport_or_report(&loaded, name, depth);
        }
        let mode = self.config.mode.at_depth(depth);
        let mut definitions = extract_symbols(&loaded.source, &loaded.tree, &[name.to_string()], mode);
        let Some(definition) = definitions.pop() else {
            self.findings.push(Finding::Unresolved {
                file: loaded.relative_path.to_string(),
                name: name.to_string(),
            });
            return Vec::new();
        };
        let symbol = ResolvedSymbol {
            file: loaded.relative_path.to_string(),
            name: name.to_string(),
            kind: definition.kind,
            depth,
            rendered: definition.rendered,
        };
        let key = symbol.key();
        self.symbols.push(symbol);
        if depth >= self.config.max_depth {
            self.at_limit.push(Reference { file: file.to_path_buf(), name: name.to_string() });
            return Vec::new();
        }
        let mut references = self.references_of(&loaded, name);
        references.retain(|reference| reference.file != file || reference.name != name);
        for reference in &references {
            let referenced_key = format!("{}::{}", self.relative(&reference.file), reference.name);
            self.edges.push((key.to_string(), referenced_key));
        }
        references
    }

    /// A name imported from a file that does not define it: visit it where the file
    /// imports it from, at the same depth, otherwise report it.
    fn follow_reexport_or_report(&mut self, loaded: &LoadedFile, name: &str, depth: usize) -> Vec<Reference> {
        match loaded.imports.get(name) {
            Some(ImportTarget::Name { file, name, .. }) => self.visit(file, name, depth),
            Some(ImportTarget::Module { .. }) | None => {
                self.findings.push(Finding::Unresolved {
                    file: loaded.relative_path.to_string(),
                    name: name.to_string(),
                });
                Vec::new()
            }
        }
    }

    /// The project-local symbols the definition of `name` references, in a
    /// deterministic order.
    fn references_of(&mut self, loaded: &LoadedFile, name: &str) -> Vec<Reference> {
        let Some(node) = find_top_level(&loaded.tree, &loaded.source, name) else {
            return Vec::new();
        };
        let own_file = self.project_root.join(&loaded.relative_path);
        let mut references = Vec::new();
        for referenced in collect_references(node, &loaded.source) {
            if loaded.defines(&referenced) {
                references.push(Reference { file: own_file.to_path_buf(), name: referenced });
            } else if let Some(import) = loaded.imports.get(&referenced) {
                references.extend(self.references_through(import, &referenced, node, &loaded.source));
            } else if let Some(star_file) = self.star_source_of(loaded, &referenced) {
                references.push(Reference { file: star_file, name: referenced });
            }
        }
        references
    }

    /// What `code` references through an import it knows as `local`: the
    /// definition imported, or, for a module, what the code uses of it.
    fn references_through(&mut self, import: &ImportTarget, local: &str, code: Node, source: &[u8]) -> Vec<Reference> {
        match self.binding_of(import) {
            Binding::Definition(reference) => vec![reference],
            Binding::Module(module) => attribute_paths(code, source, local)
                .iter()
                .flat_map(|path| self.references_in_module(&module, path))
                .collect(),
        }
    }

    /// What `module.a.b` references, given the path `["a", "b"]`: the definition
    /// `a`, or `b` of the submodule `a`. A module at the end of its path is used
    /// by itself, and stands for everything public in it.
    fn references_in_module(&mut self, module: &Path, path: &[String]) -> Vec<Reference> {
        let Some((name, rest)) = path.split_first() else {
            return self.public_references(module);
        };
        let defined = self.load(module).is_some_and(|loaded| loaded.defines(name));
        if !defined && MODULE_ATTRIBUTES.contains(&name.as_str()) {
            return Vec::new();
        }
        let member = ImportTarget::Name {
            file: module.to_path_buf(),
            name: name.to_string(),
            submodule: submodule_file(module, name),
        };
        match self.binding_of(&member) {
            Binding::Definition(reference) => vec![reference],
            Binding::Module(submodule) => self.references_in_module(&submodule, rest),
        }
    }

    fn public_references(&mut self, module: &Path) -> Vec<Reference> {
        let names = self.load(module).map(|loaded| loaded.public_names()).unwrap_or_default();
        names.into_iter().map(|name| Reference { file: module.to_path_buf(), name }).collect()
    }

    /// What an import binds: a module, or else the name it states.
    fn binding_of(&mut self, import: &ImportTarget) -> Binding {
        match import {
            ImportTarget::Module { file } => Binding::Module(file.to_path_buf()),
            ImportTarget::Name { file, name, .. } => match self.module_of(import, &mut BTreeSet::new()) {
                Some(module) => Binding::Module(module),
                None => Binding::Definition(Reference { file: file.to_path_buf(), name: name.to_string() }),
            },
        }
    }

    /// The module an import leads to, if it leads to one, in Python's order:
    /// what the file it names defines, what that file imports in turn, and only
    /// then a submodule of that name. `seen` holds the names already asked for:
    /// `from . import sub` in a package's own `__init__.py` leads back to itself.
    fn module_of(&mut self, import: &ImportTarget, seen: &mut BTreeSet<(PathBuf, String)>) -> Option<PathBuf> {
        let (file, name, submodule) = match import {
            ImportTarget::Name { file, name, submodule } => (file, name, submodule),
            ImportTarget::Module { file } => return Some(file.to_path_buf()),
        };
        seen.insert((file.to_path_buf(), name.to_string()));
        let loaded = self.load(file)?;
        if loaded.defines(name) {
            return None;
        }
        if let Some(next) = loaded.imports.get(name).filter(|next| !next.is_among(seen)) {
            return self.module_of(next, seen);
        }
        let module = submodule.as_deref()?;
        self.star_source_of(&loaded, name).is_none().then(|| module.to_path_buf())
    }

    /// The first `from … import *` module of `loaded` that defines `name`.
    fn star_source_of(&mut self, loaded: &LoadedFile, name: &str) -> Option<PathBuf> {
        loaded
            .star_imports
            .iter()
            .find(|star_file| self.load(star_file).is_some_and(|star| star.defines(name)))
            .map(|star_file| star_file.to_path_buf())
    }

    /// Account for the references not followed at the maximum depth. One whose
    /// definition is in the closure all the same, reached another way, is an
    /// edge like any other; the rest are left out, which is a finding.
    fn settle_limit(&mut self) {
        let found = self.findings.len();
        let mut left_out: BTreeSet<Reference> = BTreeSet::new();
        for symbol in std::mem::take(&mut self.at_limit) {
            let Some(loaded) = self.load(&symbol.file) else {
                continue;
            };
            let key = format!("{}::{}", loaded.relative_path, symbol.name);
            for reference in self.references_of(&loaded, &symbol.name) {
                let referenced_key = format!("{}::{}", self.relative(&reference.file), reference.name);
                self.edges.push((key.to_string(), referenced_key));
                if !self.is_walked(&reference.file, &reference.name, &mut BTreeSet::new()) {
                    left_out.insert(reference);
                }
            }
        }
        // Looking up what is left out reads files that are not part of the closure.
        self.findings.truncate(found);
        if !left_out.is_empty() {
            self.findings.push(Finding::CutAtDepth { max_depth: self.config.max_depth, left_out: left_out.len() });
        }
    }

    /// Whether the definition a name leads to has been walked, under this name
    /// or under one that a file importing it in turn gives it.
    fn is_walked(&mut self, file: &Path, name: &str, seen: &mut BTreeSet<(PathBuf, String)>) -> bool {
        let asked = (file.to_path_buf(), name.to_string());
        if self.visited.contains(&asked) {
            return true;
        }
        let Some(loaded) = self.load(file).filter(|loaded| seen.insert(asked) && !loaded.defines(name)) else {
            return false;
        };
        match loaded.imports.get(name) {
            Some(ImportTarget::Name { file, name, .. }) => self.is_walked(file, name, seen),
            Some(ImportTarget::Module { .. }) | None => false,
        }
    }

    fn finish(mut self, entry: String) -> Closure {
        self.settle_limit();
        let (symbols, mut cycle_findings) = canonical_order(self.symbols, &self.edges);
        let mut findings = self.findings;
        findings.append(&mut cycle_findings);
        findings.sort_by_key(ToString::to_string);
        findings.dedup();
        Closure { entry, symbols, findings }
    }
}

// ── Module path → file path resolution ──────────────────────────

/// The file of a module, or of the nearest package above it that has one.
/// Modules are looked for under the project root, then under its `src`.
fn resolve_module_to_file(dotted: &str, project_root: &Path) -> Option<PathBuf> {
    let parts: Vec<&str> = dotted.split('.').collect();
    source_roots(project_root)
        .iter()
        .find_map(|root| (1..=parts.len()).rev().find_map(|split| module_file_at(root, &parts[..split])))
}

/// The file of exactly this module, with nothing above it standing in.
fn exact_module_file(dotted: &str, project_root: &Path) -> Option<PathBuf> {
    let parts: Vec<&str> = dotted.split('.').collect();
    source_roots(project_root).iter().find_map(|root| module_file_at(root, &parts))
}

/// The file of the submodule `name` of the package whose `__init__.py` this is.
fn submodule_file(package: &Path, name: &str) -> Option<PathBuf> {
    let directory = package.parent().filter(|_| package.ends_with("__init__.py"))?;
    module_file_at(directory, &[name])
}

fn source_roots(project_root: &Path) -> [PathBuf; 2] {
    [project_root.to_path_buf(), project_root.join("src")]
}

fn module_file_at(root: &Path, parts: &[&str]) -> Option<PathBuf> {
    let stem = root.join(parts.iter().collect::<PathBuf>());
    [stem.with_extension("py"), stem.join("__init__.py")].into_iter().find(|candidate| candidate.is_file())
}

fn resolve_relative_module(file_path: &Path, module: &str, level: usize) -> String {
    let parent = file_path.parent().unwrap_or(Path::new(""));

    // Walk up `level` directories (level=1 means current package)
    let mut base = parent.to_path_buf();
    for _ in 1..level {
        base = base.parent().unwrap_or(Path::new("")).to_path_buf();
    }

    let base_dotted = base
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(".");

    if module.is_empty() {
        base_dotted
    } else if base_dotted.is_empty() {
        module.to_string()
    } else {
        format!("{base_dotted}.{module}")
    }
}
