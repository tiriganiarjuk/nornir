//! Refusing a document that gives one key twice.
//!
//! The YAML and JSON parsers keep the last value of a repeated key and say nothing, so
//! the value given first is lost without a word. Here a document is walked before it is
//! parsed, and the first repeated key found is refused with both of its places.
//!
//! The walk uses the parser of the format itself, and refuses inside the key, which is
//! what makes the parser report the place of that key. A document that is not valid in
//! its format is not refused here: the parse that follows says what is wrong with it.
//!
//! TOML, TOMLX and XML attributes need no walk: their parsers refuse a repeated name.

use std::collections::HashMap;
use std::fmt;

use error_core::{FormatError, TextPlace};
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};

/// Refuse a YAML document that gives a key twice in one mapping. `lines_above` is how
/// many lines of the file stand before `content`, so that the places are the file's.
pub fn refuse_in_yaml(content: &str, lines_above: usize) -> Result<(), FormatError> {
    refuse(|walk| {
        let error = ValueWalk { walk }.deserialize(serde_yaml::Deserializer::from_str(content)).err()?;
        let location = error.location()?;
        Some(TextPlace { line: lines_above + location.line(), column: location.column() })
    })
}

/// Refuse a JSON document that gives a key twice in one object.
pub fn refuse_in_json(content: &str) -> Result<(), FormatError> {
    refuse(|walk| {
        let error = ValueWalk { walk }.deserialize(&mut serde_json::Deserializer::from_str(content)).err()?;
        Some(json_key_place(content, error.line(), error.column()))
    })
}

/// The place of the key `name` in a YAML document, however it is quoted there: of its
/// first appearance, or of a later one when `skipping` of them are passed by.
pub(crate) fn yaml_key_place(content: &str, name: &'static str, skipping: usize) -> Option<TextPlace> {
    let mut walk = Walk { sought: Some(Sought { name, skipping }), ..Walk::default() };
    let error = ValueWalk { walk: &mut walk }.deserialize(serde_yaml::Deserializer::from_str(content)).err()?;
    if walk.sought.is_some() {
        return None; // The walk ended at something else.
    }
    error.location().map(|location| TextPlace { line: location.line(), column: location.column() })
}

/// Walk once to find a repeated key, and once more to stop at its first appearance.
/// `walk_document` walks the whole document and gives the place it stopped at, if it did.
fn refuse(walk_document: impl Fn(&mut Walk) -> Option<TextPlace>) -> Result<(), FormatError> {
    let mut walk = Walk::default();
    let again = walk_document(&mut walk);
    let Some(repeated) = walk.repeated else {
        return Ok(());
    };
    let mut to_first = Walk { stop_at: Some(repeated.first), ..Walk::default() };
    let first = walk_document(&mut to_first);
    let key = path_text(&repeated.steps);
    // A repeated key is refused whether or not the parser says where it is. For a YAML
    // key written as an alias it gives the place of the text the alias stands for, which
    // can be the first key's own: one place is then no answer to where the two are.
    match (first, again) {
        (Some(first), Some(again)) if first != again => Err(FormatError::KeyRepeated { key, first, again }),
        _ => Err(FormatError::Educational { message: format!("the key '{key}' is given twice") }),
    }
}

/// The place of a JSON key, from the one the parser reports: how much it has read, in
/// bytes of the last line, which is the key and the blank space after it.
fn json_key_place(content: &str, line: usize, bytes_read: usize) -> TextPlace {
    let line_start: usize = content.split_inclusive('\n').take(line.saturating_sub(1)).map(str::len).sum();
    let read = content.get(..line_start + bytes_read).unwrap_or(content).trim_end();
    let up_to_closing_quote = read.strip_suffix('"').unwrap_or(read);
    let before_key = up_to_closing_quote
        .rmatch_indices('"')
        .map(|(position, _)| &up_to_closing_quote[..position])
        .find(|before| !is_escaped(before))
        .unwrap_or("");
    let line_before_key = before_key.rsplit('\n').next().unwrap_or("");
    TextPlace { line: before_key.matches('\n').count() + 1, column: line_before_key.chars().count() + 1 }
}

/// Whether what follows `before` in a JSON string is escaped: an odd run of backslashes.
fn is_escaped(before: &str) -> bool {
    before.chars().rev().take_while(|character| *character == '\\').count() % 2 == 1
}

// =============================================================================
// The walk
// =============================================================================

/// The state of one walk over a document. Keys are numbered in the order they are met.
#[derive(Default)]
struct Walk {
    keys_met: usize,
    /// The number of the key to stop at.
    stop_at: Option<usize>,
    /// The key to stop at by its name; taken away once the walk has stopped at it.
    sought: Option<Sought>,
    repeated: Option<Repeated>,
}

/// A key looked for by its name, and how many of its appearances to pass by first.
struct Sought {
    name: &'static str,
    skipping: usize,
}

/// A repeated key: the number of its first appearance, and the way to it from the
/// innermost step outwards.
struct Repeated {
    first: usize,
    steps: Vec<Step>,
}

enum Step {
    Key(String),
    Item(usize),
}

impl Walk {
    /// Note the step a repeated key was found beneath, on the way out of the document.
    fn leave(&mut self, step: Step) {
        if let Some(repeated) = &mut self.repeated {
            repeated.steps.push(step);
        }
    }

    /// Whether `key` is the one to stop at by its name.
    fn stops_at_sought(&mut self, key: &str) -> bool {
        match &mut self.sought {
            Some(sought) if sought.name == key && sought.skipping > 0 => sought.skipping -= 1,
            Some(sought) if sought.name == key => {
                self.sought = None;
                return true;
            }
            _ => {}
        }
        false
    }
}

/// `a.b[2].c`, from steps given innermost first.
fn path_text(steps: &[Step]) -> String {
    let mut text = String::new();
    for step in steps.iter().rev() {
        match step {
            Step::Key(key) if text.is_empty() => text.push_str(key),
            Step::Key(key) => text.push_str(&format!(".{key}")),
            Step::Item(index) => text.push_str(&format!("[{index}]")),
        }
    }
    text
}

/// Walks one value and everything beneath it.
struct ValueWalk<'walk> {
    walk: &'walk mut Walk,
}

impl<'de> DeserializeSeed<'de> for ValueWalk<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ValueWalk<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a value")
    }

    fn visit_bool<E>(self, _value: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _value: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _value: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _value: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _value: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        for index in 0.. {
            match items.next_element_seed(ValueWalk { walk: &mut *self.walk }) {
                Ok(Some(())) => {}
                Ok(None) => break,
                Err(error) => {
                    self.walk.leave(Step::Item(index));
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<(), A::Error> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        while let Some((key, number)) = entries.next_key_seed(KeyWalk { walk: &mut *self.walk, seen: &seen })? {
            if let Err(error) = entries.next_value_seed(ValueWalk { walk: &mut *self.walk }) {
                self.walk.leave(Step::Key(key));
                return Err(error);
            }
            seen.insert(key, number);
        }
        Ok(())
    }
}

/// Walks one key, and refuses it when its mapping holds it already. The key is taken as
/// the text JSON gives it, so that YAML's `1` and `"1"` are the one key they become.
struct KeyWalk<'walk> {
    walk: &'walk mut Walk,
    seen: &'walk HashMap<String, usize>,
}

impl<'de> DeserializeSeed<'de> for KeyWalk<'_> {
    type Value = (String, usize);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(String, usize), D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for KeyWalk<'_> {
    type Value = (String, usize);

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a key")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<(String, usize), E> {
        self.walk.keys_met += 1;
        let number = self.walk.keys_met;
        if self.walk.stop_at == Some(number) || self.walk.stops_at_sought(key) {
            return Err(E::custom("the key looked for"));
        }
        if let Some(first) = self.seen.get(key) {
            self.walk.repeated = Some(Repeated { first: *first, steps: vec![Step::Key(key.to_string())] });
            return Err(E::custom("a key given twice"));
        }
        Ok((key.to_string(), number))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path of the repeated key, and the line and column of both its places.
    type Found = Option<(String, (usize, usize), (usize, usize))>;

    fn found(outcome: Result<(), FormatError>) -> Found {
        match outcome {
            Err(FormatError::KeyRepeated { key, first, again }) => {
                Some((key, (first.line, first.column), (again.line, again.column)))
            }
            _ => None,
        }
    }

    fn yaml(content: &str) -> Found {
        found(refuse_in_yaml(content, 0))
    }

    fn json(content: &str) -> Found {
        found(refuse_in_json(content))
    }

    fn at(path: &str, first: (usize, usize), again: (usize, usize)) -> Found {
        Some((path.to_string(), first, again))
    }

    // ── YAML ────────────────────────────────────────────────────

    #[test]
    fn a_yaml_key_given_twice_is_found_at_every_depth() {
        assert_eq!(yaml("k: 1\nother: 3\nk: 2\n"), at("k", (1, 1), (3, 1)));
        assert_eq!(yaml("a:\n  b:\n    k: 1\n    k: 2\n"), at("a.b.k", (3, 5), (4, 5)));
        assert_eq!(yaml("a:\n  - x: 0\n  - b:\n      k: 1\n      k: 2\n"), at("a[1].b.k", (4, 7), (5, 7)));
        assert_eq!(yaml("a: {k: 1, k: 2}\n"), at("a.k", (1, 5), (1, 11)));
        assert_eq!(yaml("- - k: 1\n    k: 2\n"), at("[0][0].k", (1, 5), (2, 5)));
    }

    #[test]
    fn a_yaml_key_is_the_same_key_quoted_or_bare() {
        assert_eq!(yaml("k: 1\n\"k\": 2\n"), at("k", (1, 1), (2, 1)));
        assert_eq!(yaml("'k': 1\nk: 2\n"), at("k", (1, 1), (2, 1)));
        assert_eq!(yaml("1: a\n\"1\": b\n"), at("1", (1, 1), (2, 1)));
        assert_eq!(yaml("true: a\n\"true\": b\n"), at("true", (1, 1), (2, 1)));
    }

    #[test]
    fn yaml_columns_count_characters() {
        assert_eq!(yaml("{å😀: 0, k: 1, \"é\": 0, k: 2}\n"), at("k", (1, 9), (1, 23)));
        assert_eq!(yaml("é: 1\né: 2\n"), at("é", (1, 1), (2, 1)));
    }

    #[test]
    fn a_whole_mapping_given_twice_is_found() {
        assert_eq!(yaml("m:\n  a: 1\nn: 0\nm:\n  b: 2\n"), at("m", (1, 1), (4, 1)));
    }

    #[test]
    fn the_place_is_the_file_s_when_lines_stand_above() {
        assert_eq!(found(refuse_in_yaml("k: 1\nk: 2\n", 1)), at("k", (2, 1), (3, 1)));
    }

    // ── JSON ────────────────────────────────────────────────────

    #[test]
    fn a_json_key_given_twice_is_found_at_every_depth() {
        assert_eq!(json(r#"{"k": 1, "other": 3, "k": 2}"#), at("k", (1, 2), (1, 22)));
        assert_eq!(json("{\"a\": [0, {\n  \"k\": 1,\n    \"k\": 2}]}"), at("a[1].k", (2, 3), (3, 5)));
        assert_eq!(json("[[{\"k\":1,\"k\":2}]]"), at("[0][0].k", (1, 4), (1, 10)));
    }

    #[test]
    fn a_json_key_s_place_is_its_own_with_blank_space_before_the_colon() {
        assert_eq!(json("{\"k\"  : 1, \"k\"\t: 2}"), at("k", (1, 2), (1, 12)));
        assert_eq!(json("{\r\n\"k\"\r\n: 1,\r\n  \"k\"\r\n\r\n: 2}"), at("k", (2, 1), (4, 3)));
    }

    #[test]
    fn a_json_key_is_the_same_key_however_it_is_escaped() {
        assert_eq!(json(r#"{"k": 1, "\u006b": 2}"#), at("k", (1, 2), (1, 10)));
        assert_eq!(json(r#"{"a\"b\\": 1, "a\"b\\": 2}"#), at(r#"a"b\"#, (1, 2), (1, 15)));
        assert_eq!(json(r#"{"": 1, "": 2}"#), at("", (1, 2), (1, 9)));
    }

    #[test]
    fn json_columns_count_characters() {
        assert_eq!(json(r#"{"å😀": "é", "k": 1, "é": "k", "k": 2}"#), at("k", (1, 13), (1, 31)));
        assert_eq!(json(r#"{"é": 1, "é": 2}"#), at("é", (1, 2), (1, 10)));
    }

    // ── Nothing to refuse ───────────────────────────────────────

    #[test]
    fn one_key_in_different_mappings_is_not_given_twice() {
        assert_eq!(yaml("a: {k: 1}\nb: {k: 2}\nk: 3\nl: [{k: 4}, {k: 5}]\n"), None);
        assert_eq!(json(r#"{"a": {"k": 1}, "b": {"k": 2}, "k": 3, "l": [{"k": 4}, {"k": 5}]}"#), None);
        assert_eq!(yaml("k: 1\nK: 2\nk : 3 # not k twice in another case\n").map(|repeated| repeated.0), Some("k".to_string()));
    }

    #[test]
    fn a_yaml_mapping_used_again_through_its_anchor_is_not_a_repeated_key() {
        assert_eq!(yaml("a: &shared {k: 1}\nb: *shared\n"), None);
    }

    #[test]
    fn a_yaml_key_given_again_through_its_alias_is_refused_without_a_place() {
        let error = refuse_in_yaml("&name k: 1\nother: 0\n*name : 2\n", 0).unwrap_err();
        assert_eq!(error.to_string(), "the key 'k' is given twice");
    }

    #[test]
    fn a_repeated_key_without_a_known_place_is_refused_all_the_same() {
        let outcome = refuse(|walk| {
            walk.repeated = Some(Repeated { first: 1, steps: vec![Step::Key("k".to_string())] });
            None
        });
        assert_eq!(outcome.unwrap_err().to_string(), "the key 'k' is given twice");
    }

    #[test]
    fn every_kind_of_value_is_walked_past() {
        assert_eq!(yaml("a: 1\nb: -1\nc: 1.5\nd: true\ne: null\nf: ~\ng:\nh: text\ni: [1, x]\nk: 1\nk: 2\n").map(|repeated| repeated.1), Some((10, 1)));
        assert_eq!(json(r#"{"a": -1, "b": 1.5e3, "c": true, "d": null, "e": [1], "k": 1, "k": 2}"#).map(|repeated| repeated.0), Some("k".to_string()));
    }

    #[test]
    fn a_document_that_is_not_valid_is_left_to_the_parser() {
        for content in ["a: [1", "a: b: c", "? [1, 2]\n: x\n", ""] {
            assert_eq!(yaml(content), None, "{content}");
        }
        for content in ["{\"a\": 1,}", "{", "", "nothing"] {
            assert_eq!(json(content), None, "{content}");
        }
    }
}
