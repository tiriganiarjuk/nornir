//! Refusing a YAML merge key.
//!
//! `<<: *base` asks a YAML reader to copy the keys of the mapping `base` in beside it. The
//! YAML parser used here does not do that: it hands `<<` over as a key like any other, and
//! the keys it stood for are missing without a word. So the document is refused, and the
//! refusal says what to write in its place.
//!
//! A plain anchor and alias (`copy: *base`) is applied by the parser and is not refused. A
//! quoted `"<<"` is an ordinary key: YAML gives the meaning to the bare form alone.

use error_core::{FormatError, TextPlace};

use crate::repeated_key::yaml_key_place;

const MERGE_KEY: &str = "<<";

/// Refuse a YAML document that holds a merge key. `lines_above` is how many lines of the
/// file stand before `content`, so that the place is the file's.
pub(crate) fn refuse_in_yaml(content: &str, lines_above: usize) -> Result<(), FormatError> {
    if !content.contains(MERGE_KEY) {
        return Ok(());
    }
    let places = (0..).map_while(|skipping| yaml_key_place(content, MERGE_KEY, skipping));
    match places.into_iter().find(|place| is_bare(content, place)) {
        None => Ok(()),
        Some(place) => Err(FormatError::MergeKey {
            at: TextPlace { line: lines_above + place.line, column: place.column },
        }),
    }
}

/// Whether the merge key at `place` is written bare. An anchor (`&name`) or YAML's own tag
/// for it (`!!merge`) may stand before it; a quote or another tag makes it ordinary text.
fn is_bare(content: &str, place: &TextPlace) -> bool {
    let line = content.lines().nth(place.line - 1).unwrap_or("");
    let from_key: String = line.chars().skip(place.column - 1).collect();
    from_key
        .split_whitespace()
        .find(|word| !word.starts_with('&') && *word != "!!merge")
        .is_some_and(|word| word.starts_with(MERGE_KEY))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line and column of the merge key the document is refused for.
    fn refused_at(content: &str) -> Option<(usize, usize)> {
        match refuse_in_yaml(content, 0) {
            Err(FormatError::MergeKey { at }) => Some((at.line, at.column)),
            _ => None,
        }
    }

    #[test]
    fn a_merge_key_is_refused_wherever_it_stands() {
        for (content, place) in [
            ("base: &b {k: 1}\nother:\n  <<: *b\n  m: 2\n", (3, 3)),
            ("base: &b {k: 1}\nother: {m: 2, <<: *b}\n", (2, 15)),
            ("- &b {k: 1}\n- é: 0\n  <<: [*b]\n", (3, 3)),
            ("a: &a {k: 1}\nb: &b {m: 1}\nc:\n  <<: *a\n  <<: *b\n", (4, 3)),
            ("base: &b {k: 1}\nother:\n  !!merge <<: *b\n", (3, 3)),
            ("base: &b {k: 1}\nother:\n  &x <<: *b\n", (3, 3)),
            ("base: &b {k: 1}\nother:\n  ? <<\n  : *b\n", (3, 5)),
            ("\"<<\": 1\nbase: &b {k: 1}\nother:\n  <<: *b\n", (4, 3)),
        ] {
            assert_eq!(refused_at(content), Some(place), "{content}");
        }
    }

    #[test]
    fn a_quoted_one_is_an_ordinary_key() {
        for content in ["\"<<\": 1\n", "'<<': 1\n", "a: {\"<<\": 1, b: 2}\n", "!!str <<: 1\n"] {
            assert_eq!(refused_at(content), None, "{content}");
        }
    }

    #[test]
    fn a_plain_anchor_and_alias_is_not_refused() {
        let content = "base: &b {k: 1}\ncopy: *b\nlist: [*b, *b]\n";
        assert_eq!(refused_at(content), None);
        assert_eq!(crate::parse::yaml(content).unwrap()["copy"]["k"], 1);
    }

    #[test]
    fn two_shifts_that_are_no_key_are_not_refused() {
        for content in ["a: <<\n", "a: |\n  <<: *b\n", "# <<: *b\na: 1\n", "<<x: 1\n", "- <<\n"] {
            assert_eq!(refused_at(content), None, "{content}");
        }
    }

    #[test]
    fn the_place_is_the_file_s_in_frontmatter() {
        let error = crate::parse::markdown("---\nbase: &b {k: 1}\n<<: *b\n---\n<<: body\n").unwrap_err();
        assert!(matches!(error, FormatError::MergeKey { at: TextPlace { line: 3, column: 1 } }), "{error}");
    }

    #[test]
    fn what_the_yaml_writer_writes_is_read_back() {
        let data = serde_json::json!({"<<": {"k": "<<"}});
        assert_eq!(crate::parse::yaml(&crate::serialize::to_yaml(&data).unwrap()).unwrap(), data);
    }
}
