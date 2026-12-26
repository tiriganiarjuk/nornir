//! Which form each definition is shown in, so that the whole text stays within a limit.
//!
//! What the file imports comes first. When every import fits with its body, the
//! room that is left goes to what those imports use: names first, since knowing
//! that a definition exists and where is worth more than a few bodies, then
//! bodies in the room that remains. Names that do not fit are counted. When the
//! imports do not fit, each gives its signature, and the largest signatures give
//! way to names until the text fits.
//!
//! The size is always that of the finished text, headings and closing lines included.

use crate::present::{context_text, ImportForm, Layout, UseForm};
use crate::tiers::Tiers;

/// The fullest layout whose text is no longer than `limit`, which has to leave
/// room for the preface and the closing lines.
///
/// Everything with its body is tried before anything is left out: only a text
/// that leaves something out has closing lines, so the whole can be the shorter.
pub fn fit(tiers: &Tiers, limit: usize) -> Layout {
    let everything = uniform(tiers, ImportForm::Body, UseForm::Body);
    if fits(tiers, &everything, limit) {
        everything
    } else if fits(tiers, &uniform(tiers, ImportForm::Body, UseForm::Counted), limit) {
        fill_with_uses(tiers, limit)
    } else {
        shrink_imports(tiers, limit)
    }
}

/// The length of a text as Claude Code measures it: in UTF-16 units, which is
/// never less than its number of characters.
pub fn text_length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn fits(tiers: &Tiers, layout: &Layout, limit: usize) -> bool {
    text_length(&context_text(tiers, layout)) <= limit
}

/// Every import in one form, all that they use in one form, and every finding written out.
fn uniform(tiers: &Tiers, imports: ImportForm, uses: UseForm) -> Layout {
    Layout {
        direct: vec![imports; tiers.direct.len()],
        second: vec![uses; tiers.second.len()],
        findings: tiers.findings.len(),
    }
}

/// Every import with its body, and the room left given to what they use: names,
/// then a body in place of a name wherever one fits.
///
/// All names are tried whole first: with every one listed, none is counted, so
/// the text can fit where the same text with one name fewer does not.
fn fill_with_uses(tiers: &Tiers, limit: usize) -> Layout {
    let all_names = uniform(tiers, ImportForm::Body, UseForm::Name);
    let named = if fits(tiers, &all_names, limit) {
        all_names
    } else {
        raise_uses(tiers, uniform(tiers, ImportForm::Body, UseForm::Counted), UseForm::Name, limit)
    };
    raise_uses(tiers, named, UseForm::Body, limit)
}

/// Give what the imports use a fuller form, one after another in order, wherever it fits.
fn raise_uses(tiers: &Tiers, mut layout: Layout, form: UseForm, limit: usize) -> Layout {
    for index in 0..layout.second.len() {
        let settled = layout.second[index];
        layout.second[index] = form;
        if !fits(tiers, &layout, limit) {
            layout.second[index] = settled;
        }
    }
    layout
}

/// The imports as signatures, taking away as little as makes the text fit:
/// the largest signatures become names, then findings are left out from the
/// last, and only then are imports counted instead of named.
fn shrink_imports(tiers: &Tiers, limit: usize) -> Layout {
    let mut layout = uniform(tiers, ImportForm::Signature, UseForm::Counted);
    for index in largest_signature_first(tiers) {
        if fits(tiers, &layout, limit) {
            return layout;
        }
        layout.direct[index] = ImportForm::Name;
    }
    while layout.findings > 0 && !fits(tiers, &layout, limit) {
        layout.findings -= 1;
    }
    for index in (0..layout.direct.len()).rev() {
        if fits(tiers, &layout, limit) {
            return layout;
        }
        layout.direct[index] = ImportForm::Counted;
    }
    layout
}

/// The positions of the imports, largest signature first, equal ones in order.
///
/// Known limit: size says nothing of how much the file relies on an import, so a
/// large model at the centre of the file is among the first to become a name.
fn largest_signature_first(tiers: &Tiers) -> Vec<usize> {
    let mut positions: Vec<usize> = (0..tiers.direct.len()).collect();
    positions.sort_by_key(|index| std::cmp::Reverse(text_length(&tiers.direct[*index].signature)));
    positions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiers::{Definition, Import};

    /// Room for everything these tests make.
    const AMPLE: usize = 1_000_000;

    fn definition(name: &str, body: String) -> Definition {
        Definition { key: format!("app/{name}.py::{name}"), body }
    }

    /// A function whose signature and body have the given number of filling characters.
    fn function(name: &str, signature_size: usize, body_size: usize) -> Import {
        let signature = format!("def {name}({})", "p".repeat(signature_size));
        let body = format!("{signature}:\n    {}", "b".repeat(body_size));
        Import { definition: definition(name, body), signature, uses_resolved: true }
    }

    fn tiers(direct: Vec<Import>, second: Vec<Definition>) -> Tiers {
        Tiers { project_root: "/project".to_string(), direct, second, further: 3, findings: Vec::new() }
    }

    fn length(tiers: &Tiers, layout: &Layout) -> usize {
        text_length(&context_text(tiers, layout))
    }

    fn two_uses() -> Vec<Definition> {
        vec![definition("large", "L".repeat(2_000)), definition("small", "S".repeat(20))]
    }

    // ── The imports fit ─────────────────────────────────────────

    #[test]
    fn with_ample_room_everything_has_its_body() {
        let layout = fit(&tiers(vec![function("one", 10, 100)], two_uses()), AMPLE);
        assert_eq!(layout.direct, vec![ImportForm::Body]);
        assert_eq!(layout.second, vec![UseForm::Body, UseForm::Body]);
    }

    #[test]
    fn a_text_exactly_as_long_as_the_limit_is_shown_whole_and_one_more_is_not() {
        let tiers = tiers(vec![function("one", 10, 100)], two_uses());
        let whole = fit(&tiers, AMPLE);
        let exact = length(&tiers, &whole);
        assert_eq!(fit(&tiers, exact), whole);
        assert_ne!(fit(&tiers, exact - 1), whole);
    }

    #[test]
    fn everything_is_shown_where_only_the_closing_lines_would_not_fit() {
        let mut tiers = tiers(vec![function("one", 10, 100)], vec![definition("tiny", "T = 1".to_string())]);
        tiers.further = 0;
        let everything = Layout { direct: vec![ImportForm::Body], second: vec![UseForm::Body], findings: 0 };
        let one_counted = Layout { direct: vec![ImportForm::Body], second: vec![UseForm::Counted], findings: 0 };
        let exact = length(&tiers, &everything);
        assert!(length(&tiers, &one_counted) > exact, "the closing lines are longer than the definition");
        assert_eq!(fit(&tiers, exact), everything);
    }

    #[test]
    fn a_use_too_large_for_the_room_is_named_and_a_smaller_one_after_it_has_its_body() {
        let tiers = tiers(vec![function("one", 10, 100)], two_uses());
        let whole = length(&tiers, &fit(&tiers, AMPLE));
        let layout = fit(&tiers, whole - 1_000);
        assert_eq!(layout.direct, vec![ImportForm::Body]);
        assert_eq!(layout.second, vec![UseForm::Name, UseForm::Body]);
    }

    #[test]
    fn a_body_is_shown_only_in_the_room_that_every_name_leaves() {
        let uses = (0..10).map(|number| definition(&format!("used_{number}"), "U".repeat(150))).collect();
        let tiers = tiers(vec![function("one", 10, 100)], uses);
        let all_named = Layout { direct: vec![ImportForm::Body], second: vec![UseForm::Name; 10], findings: 0 };
        let room_for_names = length(&tiers, &all_named);
        assert_eq!(fit(&tiers, room_for_names), all_named);

        let with_more_room = fit(&tiers, room_for_names + 400);
        assert!(with_more_room.second.contains(&UseForm::Body));
        assert!(!with_more_room.second.contains(&UseForm::Counted));
    }

    #[test]
    fn names_stop_at_the_limit_too() {
        let many = (0..500).map(|number| definition(&format!("used_{number}"), "U".repeat(3_000))).collect();
        let tiers = tiers(vec![function("one", 10, 100)], many);
        let layout = fit(&tiers, 3_000);
        assert!(length(&tiers, &layout) <= 3_000);
        assert!(layout.second.contains(&UseForm::Name));
        assert!(layout.second.contains(&UseForm::Counted));
    }

    // ── The imports do not fit ──────────────────────────────────

    #[test]
    fn imports_too_large_with_their_bodies_give_their_signatures() {
        let tiers = tiers(vec![function("one", 10, 5_000), function("two", 10, 5_000)], two_uses());
        let layout = fit(&tiers, 4_000);
        assert_eq!(layout.direct, vec![ImportForm::Signature, ImportForm::Signature]);
        assert_eq!(layout.second, vec![UseForm::Counted, UseForm::Counted]);
    }

    #[test]
    fn the_largest_signature_is_the_first_to_become_a_name() {
        let imports = vec![function("one", 500, 5_000), function("two", 2_000, 5_000), function("three", 600, 5_000)];
        let layout = fit(&tiers(imports, Vec::new()), 3_000);
        assert_eq!(layout.direct, vec![ImportForm::Signature, ImportForm::Name, ImportForm::Signature]);
    }

    #[test]
    fn findings_give_way_before_an_import_loses_its_name() {
        let mut tiers = tiers(vec![function("one", 10, 5_000)], Vec::new());
        tiers.findings = vec!["f".repeat(900); 10];
        let layout = fit(&tiers, 3_000);
        assert_eq!(layout.direct, vec![ImportForm::Name]);
        assert!(layout.findings < 10);
        assert!(length(&tiers, &layout) <= 3_000);
    }

    #[test]
    fn imports_whose_names_do_not_fit_are_counted() {
        let many = (0..500).map(|number| function(&format!("import_{number}"), 10, 100)).collect();
        let tiers = tiers(many, two_uses());
        let layout = fit(&tiers, 3_000);
        assert!(length(&tiers, &layout) <= 3_000);
        assert!(layout.direct.contains(&ImportForm::Name));
        assert!(layout.direct.contains(&ImportForm::Counted));
    }

    // ── Length ──────────────────────────────────────────────────

    #[test]
    fn length_is_not_counted_in_bytes() {
        assert_eq!(text_length("──"), 2);
        assert_eq!(text_length("ab"), 2);
    }

    #[test]
    fn a_character_outside_the_basic_plane_counts_as_two() {
        assert_eq!(text_length("\u{1F600}"), 2);
    }
}
