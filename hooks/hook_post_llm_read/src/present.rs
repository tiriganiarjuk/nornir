//! The text a reader gets: the tiers, each definition in the form chosen for it.
//!
//! A definition is there with its body unless the text says otherwise where it
//! stands: a signature in its heading, a name in the heading of its list, and
//! what is only counted in the closing lines. An import says in its own heading,
//! or beside its name, when what it uses could not be resolved. Where anything is
//! left out or shortened, the text ends with the command that shows one
//! definition and all it uses.

use crate::tiers::{Definition, Import, Tiers};

/// What the text is for and how to read it, said once at its start.
const PREFACE: &str = "The following are the resolved dependencies of the file being read: what it \
imports, then what those imports use. Read them to understand the interfaces before modifying the \
code. A definition has its body, without docstrings and comments, unless it is marked \"signature \
only\" or listed under \"names only\". A definition not shown whole is in the file named before \
`::`. A findings block, if present, names dependency problems in these files that need fixing.";

/// How a definition the file imports is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportForm {
    Body,
    Signature,
    Name,
    Counted,
}

/// How a definition those imports use is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseForm {
    Body,
    Name,
    Counted,
}

/// The form of every definition, in the order of the tiers it belongs to, and
/// how many of the findings are written out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub direct: Vec<ImportForm>,
    pub second: Vec<UseForm>,
    pub findings: usize,
}

/// The whole text for one file.
pub fn context_text(tiers: &Tiers, layout: &Layout) -> String {
    let sections = [
        PREFACE.to_string(),
        section("\u{2550}\u{2550} imported by this file \u{2550}\u{2550}", import_blocks(tiers, layout), "\n\n"),
        section("\u{2550}\u{2550} names only, imported by this file \u{2550}\u{2550}", import_names(tiers, layout), "\n"),
        section("\u{2550}\u{2550} used by those imports \u{2550}\u{2550}", use_blocks(tiers, layout), "\n\n"),
        section("\u{2550}\u{2550} names only, used by those imports \u{2550}\u{2550}", use_names(tiers, layout), "\n"),
        section("\u{2550}\u{2550} findings \u{2550}\u{2550}", finding_lines(&tiers.findings, layout.findings), "\n"),
        counted_line(tiers, layout),
        more_line(tiers, layout),
    ];
    let present: Vec<String> = sections.into_iter().filter(|text| !text.is_empty()).collect();
    present.join("\n\n")
}

/// The imports shown as a body or a signature.
fn import_blocks(tiers: &Tiers, layout: &Layout) -> Vec<String> {
    tiers.direct.iter().zip(&layout.direct).filter_map(|(import, form)| import_block(import, *form)).collect()
}

/// The keys of the imports shown as a name.
fn import_names(tiers: &Tiers, layout: &Layout) -> Vec<String> {
    let named = tiers.direct.iter().zip(&layout.direct).filter(|(_, form)| **form == ImportForm::Name);
    named.map(|(import, _)| format!("{}{}", import.definition.key, uses_note(import))).collect()
}

/// What the imports use, where it is shown with its body.
fn use_blocks(tiers: &Tiers, layout: &Layout) -> Vec<String> {
    let shown = tiers.second.iter().zip(&layout.second).filter(|(_, form)| **form == UseForm::Body);
    shown.map(|(used, _)| block(&used.key, &used.body)).collect()
}

/// The keys of what the imports use, where it is shown as a name.
fn use_names(tiers: &Tiers, layout: &Layout) -> Vec<String> {
    let named = tiers.second.iter().zip(&layout.second).filter(|(_, form)| **form == UseForm::Name);
    named.map(|(used, _)| used.key.to_string()).collect()
}

/// A heading and its entries; empty when there are none.
fn section(heading: &str, entries: Vec<String>, separator: &str) -> String {
    if entries.is_empty() {
        return String::new();
    }
    format!("{heading}\n{}", entries.join(separator))
}

fn import_block(import: &Import, form: ImportForm) -> Option<String> {
    let Definition { key, body } = &import.definition;
    let note = uses_note(import);
    match form {
        ImportForm::Body => Some(block(&format!("{key}{note}"), body)),
        ImportForm::Signature if signature_is_whole(import) => Some(block(&format!("{key}{note}"), body)),
        ImportForm::Signature => Some(block(&format!("{key} \u{2014} signature only{note}"), &import.signature)),
        ImportForm::Name | ImportForm::Counted => None,
    }
}

/// One definition under its heading.
fn block(heading: &str, text: &str) -> String {
    format!("\u{2500}\u{2500} {heading} \u{2500}\u{2500}\n{text}")
}

/// What follows an import's key when what it uses is not known; empty otherwise.
fn uses_note(import: &Import) -> &'static str {
    if import.uses_resolved {
        ""
    } else {
        " \u{2014} what it uses could not be resolved"
    }
}

/// Whether the signature holds every line the body does, as for a constant or
/// a model that has only fields. Blank lines are not counted.
fn signature_is_whole(import: &Import) -> bool {
    let signature = import.signature.lines().filter(|line| !line.trim().is_empty());
    let body = import.definition.body.lines().filter(|line| !line.trim().is_empty());
    signature.eq(body)
}

/// The findings written out, then how many more there are.
fn finding_lines(findings: &[String], shown: usize) -> Vec<String> {
    let mut lines: Vec<String> = findings.iter().take(shown).map(ToString::to_string).collect();
    let more = findings.len().saturating_sub(shown);
    if more > 0 {
        lines.push(format!("{more} more not shown"));
    }
    lines
}

/// What is neither shown nor named, as counts. Empty when nothing is left out.
fn counted_line(tiers: &Tiers, layout: &Layout) -> String {
    let imports = layout.direct.iter().filter(|form| **form == ImportForm::Counted).count();
    let uses = layout.second.iter().filter(|form| **form == UseForm::Counted).count();
    let beyond = if tiers.direct.iter().all(|import| import.uses_resolved) {
        "further out"
    } else {
        "further out or used by an import whose uses could not be resolved"
    };
    let counts: Vec<String> = [
        (imports, "more imported by this file"),
        (uses, "more used by those imports"),
        (tiers.further, beyond),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, place)| format!("{count} {place}"))
    .collect();
    if counts.is_empty() {
        return String::new();
    }
    format!("Definitions left out: {}.", counts.join(", "))
}

/// How the reader gets one definition whole, with what it uses. The path is
/// absolute, so the command runs from any folder. Empty when everything is shown.
fn more_line(tiers: &Tiers, layout: &Layout) -> String {
    if shows_everything(tiers, layout) {
        return String::new();
    }
    format!(
        "For one definition PATH::NAME with everything it uses, run `dep_resolve_function \"{}/PATH\" NAME`.",
        tiers.project_root
    )
}

/// Whether every definition the file depends on is in the text with its body.
fn shows_everything(tiers: &Tiers, layout: &Layout) -> bool {
    let imports_shown = tiers.direct.iter().zip(&layout.direct).all(|(import, form)| match form {
        ImportForm::Body => true,
        ImportForm::Signature => signature_is_whole(import),
        ImportForm::Name | ImportForm::Counted => false,
    });
    imports_shown && layout.second.iter().all(|form| *form == UseForm::Body) && tiers.further == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import(name: &str, body: &str, signature: &str) -> Import {
        Import { definition: used(name, body), signature: signature.to_string(), uses_resolved: true }
    }

    fn used(name: &str, body: &str) -> Definition {
        Definition { key: format!("app/{name}.py::{name}"), body: body.to_string() }
    }

    fn tiers(direct: Vec<Import>, second: Vec<Definition>, further: usize) -> Tiers {
        Tiers { project_root: "/a project".to_string(), direct, second, further, findings: Vec::new() }
    }

    /// The last line of a text that leaves something out or shortens it.
    const MORE: &str = "For one definition PATH::NAME with everything it uses, run \
                        `dep_resolve_function \"/a project/PATH\" NAME`.";

    #[test]
    fn a_body_stands_under_a_plain_heading() {
        let tiers = tiers(vec![import("one", "def one():\n    return 1", "def one()")], Vec::new(), 0);
        let text = context_text(&tiers, &Layout { direct: vec![ImportForm::Body], second: Vec::new(), findings: 0 });
        assert!(text.ends_with("── app/one.py::one ──\ndef one():\n    return 1"), "{text}");
    }

    #[test]
    fn a_signature_is_marked_as_one() {
        let tiers = tiers(vec![import("one", "def one():\n    return 1", "def one()")], Vec::new(), 0);
        let layout = Layout { direct: vec![ImportForm::Signature], second: Vec::new(), findings: 0 };
        let text = context_text(&tiers, &layout);
        assert!(text.contains("── app/one.py::one — signature only ──\ndef one()"), "{text}");
        assert!(!text.contains("return 1"));
    }

    #[test]
    fn a_signature_that_leaves_nothing_out_is_not_marked() {
        let model = import("Row", "class Row(BaseModel):\n\n    count: int", "class Row(BaseModel):\n    count: int");
        let layout = Layout { direct: vec![ImportForm::Signature], second: Vec::new(), findings: 0 };
        let text = context_text(&tiers(vec![model], Vec::new(), 0), &layout);
        assert!(text.contains("── app/Row.py::Row ──\n"), "{text}");
    }

    #[test]
    fn names_are_listed_by_the_tier_they_are_in() {
        let tiers = tiers(vec![import("one", "ONE = 1", "ONE = 1")], vec![used("two", "TWO = 2")], 0);
        let layout = Layout { direct: vec![ImportForm::Name], second: vec![UseForm::Name], findings: 0 };
        let text = context_text(&tiers, &layout);
        assert!(text.contains("══ names only, imported by this file ══\napp/one.py::one"), "{text}");
        assert!(text.contains("══ names only, used by those imports ══\napp/two.py::two"), "{text}");
        assert!(!text.contains("ONE = 1") && !text.contains("TWO = 2"));
    }

    #[test]
    fn an_import_whose_uses_could_not_be_resolved_says_so_in_every_form() {
        for (form, expected) in [
            (ImportForm::Body, "── app/one.py::one — what it uses could not be resolved ──\ndef one():\n    return 1"),
            (ImportForm::Signature, "── app/one.py::one — signature only — what it uses could not be resolved ──"),
            (ImportForm::Name, "\napp/one.py::one — what it uses could not be resolved"),
        ] {
            let mut one = import("one", "def one():\n    return 1", "def one()");
            one.uses_resolved = false;
            let text = context_text(
                &tiers(vec![one], Vec::new(), 4),
                &Layout { direct: vec![form], second: Vec::new(), findings: 0 },
            );
            assert!(text.contains(expected), "{text}");
            assert!(text.contains("4 further out or used by an import whose uses could not be resolved."), "{text}");
        }
    }

    #[test]
    fn what_is_left_out_is_counted() {
        let tiers = tiers(vec![import("one", "ONE = 1", "ONE = 1")], vec![used("two", "TWO = 2")], 7);
        let layout = Layout { direct: vec![ImportForm::Body], second: vec![UseForm::Counted], findings: 0 };
        let text = context_text(&tiers, &layout);
        assert!(text.contains("Definitions left out: 1 more used by those imports, 7 further out."), "{text}");
    }

    #[test]
    fn whatever_is_left_out_or_shortened_the_text_ends_with_how_to_get_more() {
        for (direct, second, further) in [
            (ImportForm::Signature, UseForm::Body, 0),
            (ImportForm::Name, UseForm::Body, 0),
            (ImportForm::Counted, UseForm::Body, 0),
            (ImportForm::Body, UseForm::Name, 0),
            (ImportForm::Body, UseForm::Counted, 0),
            (ImportForm::Body, UseForm::Body, 1),
        ] {
            let one = import("one", "def one():\n    return 1", "def one()");
            let tiers = tiers(vec![one], vec![used("two", "TWO = 2")], further);
            let text = context_text(&tiers, &Layout { direct: vec![direct], second: vec![second], findings: 0 });
            assert!(text.ends_with(MORE), "{direct:?} {second:?} {further}: {text}");
        }
    }

    #[test]
    fn nothing_left_out_is_nothing_said_about_it() {
        let tiers = tiers(vec![import("one", "ONE = 1", "ONE = 1")], vec![used("two", "TWO = 2")], 0);
        for direct in [ImportForm::Body, ImportForm::Signature] {
            let layout = Layout { direct: vec![direct], second: vec![UseForm::Body], findings: 0 };
            let text = context_text(&tiers, &layout);
            assert!(!text.contains("left out") && !text.contains("dep_resolve_function"), "{text}");
        }
    }

    #[test]
    fn findings_not_written_out_are_counted() {
        let mut tiers = tiers(Vec::new(), Vec::new(), 0);
        tiers.findings = vec!["first".to_string(), "second".to_string(), "third".to_string()];
        let text = context_text(&tiers, &Layout { direct: Vec::new(), second: Vec::new(), findings: 1 });
        assert!(text.ends_with("══ findings ══\nfirst\n2 more not shown"), "{text}");
    }
}
