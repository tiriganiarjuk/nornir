//! Format parsers — convert source format strings to serde_json::Value.
//!
//! All parsers produce serde_json::Value as the universal intermediate representation.

use error_core::FormatError;
use serde_json::Value;

use crate::{merge_key, repeated_key};

/// Parse JSON string to Value. A document that gives a key twice is refused.
pub fn json(content: &str) -> Result<Value, FormatError> {
    repeated_key::refuse_in_json(content)?;
    serde_json::from_str(content).map_err(|e| FormatError::JsonParse(e.to_string()))
}

/// Parse YAML string to Value. A document that gives a key twice is refused, and so is
/// one that holds a merge key (`<<`), which the parser does not apply, or `.inf` or
/// `.nan`, for which JSON has no form.
pub fn yaml(content: &str) -> Result<Value, FormatError> {
    yaml_below(content, 0)
}

/// Parse the YAML that stands in a file below `lines_above` other lines.
fn yaml_below(content: &str, lines_above: usize) -> Result<Value, FormatError> {
    merge_key::refuse_in_yaml(content, lines_above)?;
    repeated_key::refuse_in_yaml(content, lines_above)?;
    let value = serde_yaml::from_str(content).map_err(|e| FormatError::YamlParse(e.to_string()))?;
    if may_hold_non_finite(content) {
        let typed: serde_yaml::Value =
            serde_yaml::from_str(content).map_err(|e| FormatError::YamlParse(e.to_string()))?;
        refuse_non_finite(&typed)?;
    }
    Ok(value)
}

/// Whether the text spells an infinity or a not-a-number anywhere — the cheap test that
/// decides whether the document is examined value by value.
fn may_hold_non_finite(content: &str) -> bool {
    let lowered = content.to_ascii_lowercase();
    lowered.contains(".inf") || lowered.contains(".nan")
}

fn refuse_non_finite(value: &serde_yaml::Value) -> Result<(), FormatError> {
    match value {
        serde_yaml::Value::Number(number) if number.is_nan() || number.is_infinite() => Err(
            FormatError::ValueNotJson(format!("the float {number} is not a finite number")),
        ),
        serde_yaml::Value::Sequence(items) => items.iter().try_for_each(refuse_non_finite),
        serde_yaml::Value::Mapping(map) => map.iter().try_for_each(|(key, item)| {
            refuse_non_finite(key)?;
            refuse_non_finite(item)
        }),
        serde_yaml::Value::Tagged(tagged) => refuse_non_finite(&tagged.value),
        _ => Ok(()),
    }
}

/// Parse TOML string to Value (via toml::Value intermediate). A date-time, an infinity or
/// a not-a-number is refused: JSON has no form for any of them.
pub fn toml(content: &str) -> Result<Value, FormatError> {
    let toml_value: toml::Value =
        toml::from_str(content).map_err(|e| FormatError::TomlParse(e.to_string()))?;
    toml_value_to_json_value(toml_value, "")
}

/// Parse TOON string to Value.
///
/// A key given twice in one object is not refused: the last value is kept and the first
/// is lost without a word. The TOON decoder hands over a finished map and no sight of
/// the keys, so `repeated_key` cannot walk a TOON document as it does YAML and JSON.
pub fn toon(content: &str) -> Result<Value, FormatError> {
    toon_format::decode_default(content).map_err(|e| FormatError::ToonParse(e.to_string()))
}

/// Parse XML string to Value using @attr/#text convention.
///
/// Convention:
/// - Attributes become `@attr_name` keys
/// - Text content becomes `#text` (or bare string if no attrs/children)
/// - Repeated same-name siblings become arrays
/// - Root element becomes the top-level key: `{"root": {...}}`
pub fn xml(content: &str) -> Result<Value, FormatError> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);

    // Parse expects a single root element → {"root_name": {...}}
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let attrs = parse_xml_attributes(e)
                    .map_err(|e| FormatError::XmlParse(e))?;
                let children = parse_xml_children(&mut reader, &tag)
                    .map_err(|e| FormatError::XmlParse(e))?;
                return xml_document(&mut reader, tag, build_xml_element(attrs, children));
            }
            Ok(Event::Empty(ref e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let attrs = parse_xml_attributes(e)
                    .map_err(|e| FormatError::XmlParse(e))?;
                return xml_document(&mut reader, tag, build_xml_element(attrs, (vec![], None)));
            }
            Ok(Event::Decl(_)) | Ok(Event::Comment(_)) | Ok(Event::PI(_)) => continue,
            Ok(Event::Eof) => {
                return Err(FormatError::XmlParse("Empty XML document".to_string()));
            }
            Ok(event) => {
                return Err(FormatError::XmlParse(format!(
                    "Unexpected event at document root: {:?}", event
                )));
            }
            Err(e) => return Err(FormatError::XmlParse(e.to_string())),
        }
    }
}

/// The document `{"root_name": element}`, once nothing but comments and processing
/// instructions follows the root element. Anything else after it is refused: a document
/// has one root, and content past it would be read by no one.
fn xml_document(
    reader: &mut quick_xml::Reader<&[u8]>,
    root_name: String,
    element: Value,
) -> Result<Value, FormatError> {
    use quick_xml::events::Event;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Comment(_)) | Ok(Event::PI(_)) => continue,
            Ok(_) => {
                return Err(FormatError::XmlParse(format!("content after the root element <{root_name}>")));
            }
            Err(e) => return Err(FormatError::XmlParse(e.to_string())),
        }
    }
    let mut root = serde_json::Map::new();
    root.insert(root_name, element);
    Ok(Value::Object(root))
}

/// Parse attributes from an XML start element into a vec of (@key, value) pairs.
fn parse_xml_attributes(
    start: &quick_xml::events::BytesStart,
) -> Result<Vec<(String, String)>, String> {
    let mut attrs = Vec::new();
    for attr in start.attributes() {
        let attr = attr.map_err(|e| format!("Attribute error: {}", e))?;
        let key = format!("@{}", String::from_utf8_lossy(attr.key.as_ref()));
        let val = attr
            .unescape_value()
            .map_err(|e| format!("Attribute decode error: {}", e))?
            .to_string();
        attrs.push((key, val));
    }
    Ok(attrs)
}

/// Parse children of an XML element until its closing tag.
/// Returns a list of (tag_name, Value) pairs for child elements,
/// plus any accumulated text content.
fn parse_xml_children(
    reader: &mut quick_xml::Reader<&[u8]>,
    parent_tag: &str,
) -> Result<(Vec<(String, Value)>, Option<String>), String> {
    use quick_xml::events::Event;

    let mut children: Vec<(String, Value)> = Vec::new();
    let mut text_parts: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let attrs = parse_xml_attributes(e)?;
                let (sub_children, sub_text) = parse_xml_children(reader, &tag)?;
                let element = build_xml_element(attrs, (sub_children, sub_text));
                children.push((tag, element));
            }
            Ok(Event::Empty(ref e)) => {
                // Self-closing element: <foo bar="baz"/>
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let attrs = parse_xml_attributes(e)?;
                let element = build_xml_element(attrs, (vec![], None));
                children.push((tag, element));
            }
            Ok(Event::Text(ref e)) => {
                let text = e.unescape()
                    .map_err(|e| format!("Text decode error: {}", e))?
                    .to_string();
                if !text.is_empty() {
                    text_parts.push(text);
                }
            }
            Ok(Event::CData(ref e)) => {
                let text = String::from_utf8_lossy(e.as_ref()).to_string();
                if !text.is_empty() {
                    text_parts.push(text);
                }
            }
            Ok(Event::End(ref e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if tag == parent_tag {
                    let text = if text_parts.is_empty() {
                        None
                    } else {
                        Some(text_parts.join(""))
                    };
                    return Ok((children, text));
                }
                return Err(format!(
                    "Mismatched closing tag: expected </{}>, got </{}>",
                    parent_tag, tag
                ));
            }
            Ok(Event::Comment(_)) | Ok(Event::PI(_)) | Ok(Event::Decl(_)) | Ok(Event::DocType(_)) => continue,
            Ok(Event::Eof) => {
                return Err(format!("Unexpected EOF inside <{}>", parent_tag));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Build a serde_json::Value from attributes and parsed children.
///
/// Rules:
/// - Text-only, no attrs, no children → bare string
/// - Has attrs or children → object with @attr keys, #text for text, child elements as keys
/// - Repeated same-name children → array
fn build_xml_element(
    attrs: Vec<(String, String)>,
    children: (Vec<(String, Value)>, Option<String>),
) -> Value {
    let (child_elements, text) = children;

    // Simple case: text-only leaf with no attributes and no child elements
    if attrs.is_empty() && child_elements.is_empty() {
        return match text {
            Some(t) => Value::String(t),
            None => Value::Object(serde_json::Map::new()),
        };
    }

    let mut map = serde_json::Map::new();

    // Insert attributes first (preserves visual order: attrs, then children)
    for (key, val) in attrs {
        map.insert(key, Value::String(val));
    }

    // Insert text content
    if let Some(t) = text {
        map.insert("#text".to_string(), Value::String(t));
    }

    // Insert child elements — group repeated names into arrays, each name keeping the
    // place of its first appearance. A name seen once holds its element; seen again, the
    // array of them.
    let mut repeated: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (name, value) in child_elements {
        match map.get_mut(&name) {
            Some(Value::Array(items)) if repeated.contains(&name) => items.push(value),
            Some(existing) => {
                let first = existing.take();
                *existing = Value::Array(vec![first, value]);
                repeated.insert(name);
            }
            None => {
                map.insert(name, value);
            }
        }
    }

    Value::Object(map)
}

// =============================================================================
// Markdown with YAML frontmatter
// =============================================================================

/// Parse a Markdown document with optional YAML frontmatter to Value.
///
/// Envelope: `{"frontmatter": {...}, "body": "..."}`.
/// - The frontmatter is the YAML block between an opening `---` line at the
///   very start of the document and the next `---` line, parsed with [`yaml`].
/// - No opening fence → `frontmatter` is an empty object, `body` is the whole
///   document. An empty block is also an empty object.
/// - An opening fence with no closing fence is a parse error.
/// - The body is everything after the closing fence line, verbatim.
pub fn markdown(content: &str) -> Result<Value, FormatError> {
    let (frontmatter_text, body) = split_frontmatter(content)?;
    let frontmatter = match frontmatter_text {
        None => Value::Object(serde_json::Map::new()),
        // The opening fence is the one line above the frontmatter.
        Some(text) => frontmatter_object(yaml_below(text, 1)?),
    };
    let mut envelope = serde_json::Map::new();
    envelope.insert("frontmatter".to_string(), frontmatter);
    envelope.insert("body".to_string(), Value::String(body.to_string()));
    Ok(Value::Object(envelope))
}

/// Split a document into (frontmatter YAML text, body). `None` frontmatter
/// means no opening fence. The fences are `---` lines, ended by a line feed or
/// by a carriage return and a line feed: the opening one at byte 0, the closing
/// one the first subsequent line equal to `---`. The YAML text is every line
/// between them, each with its line break: a block scalar that closes the
/// frontmatter keeps the trailing line breaks it was written with.
fn split_frontmatter(content: &str) -> Result<(Option<&str>, &str), FormatError> {
    let Some(after_open) = content.strip_prefix("---\n").or_else(|| content.strip_prefix("---\r\n")) else {
        return Ok((None, content));
    };
    let mut yaml_end = 0;
    for line in after_open.split_inclusive('\n') {
        if matches!(line, "---" | "---\n" | "---\r\n") {
            return Ok((Some(&after_open[..yaml_end]), &after_open[yaml_end + line.len()..]));
        }
        yaml_end += line.len();
    }
    Err(FormatError::MarkdownParse(
        "opening frontmatter fence without a closing fence".to_string(),
    ))
}

/// An empty or whitespace-only block parses as YAML null; the envelope
/// promises an object, so null becomes `{}`. Any other shape passes through
/// for the schema to judge.
fn frontmatter_object(parsed: Value) -> Value {
    match parsed {
        Value::Null => Value::Object(serde_json::Map::new()),
        other => other,
    }
}

// =============================================================================
// TOML → JSON value conversion
// =============================================================================

/// `path` names where the value sits, for the refusal of one JSON cannot carry.
fn toml_value_to_json_value(value: toml::Value, path: &str) -> Result<Value, FormatError> {
    Ok(match value {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::Number(i.into()),
        toml::Value::Float(f) => Value::Number(serde_json::Number::from_f64(f).ok_or_else(|| {
            FormatError::ValueNotJson(format!("the float {f} at '{path}' is not a finite number"))
        })?),
        toml::Value::Boolean(b) => Value::Bool(b),
        toml::Value::Datetime(dt) => {
            return Err(FormatError::ValueNotJson(format!(
                "'{path}' is the date-time {dt}, a type of its own in TOML"
            )));
        }
        toml::Value::Array(arr) => {
            let items: Result<Vec<Value>, FormatError> = arr
                .into_iter()
                .enumerate()
                .map(|(index, item)| toml_value_to_json_value(item, &format!("{path}[{index}]")))
                .collect();
            Value::Array(items?)
        }
        toml::Value::Table(table) => {
            let mut map = serde_json::Map::new();
            for (k, v) in table {
                let below = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                map.insert(k, toml_value_to_json_value(v, &below)?);
            }
            Value::Object(map)
        }
    })
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_json() {
        let result = json(r#"{"key": "value"}"#).unwrap();
        assert_eq!(result["key"], "value");
    }

    #[test]
    fn test_parse_yaml() {
        let result = yaml("key: value").unwrap();
        assert_eq!(result["key"], "value");
    }

    #[test]
    fn test_parse_toml() {
        let result = toml("key = \"value\"").unwrap();
        assert_eq!(result["key"], "value");
    }

    #[test]
    fn test_parse_toon() {
        // TOON with simple key-value
        let result = toon("key: value").unwrap();
        assert_eq!(result["key"], "value");
    }

    #[test]
    fn test_parse_json_error() {
        let err = json("not valid json").unwrap_err();
        assert!(matches!(err, FormatError::JsonParse(_)));
    }

    #[test]
    fn test_parse_yaml_error() {
        let err = yaml("invalid: yaml: [unterminated").unwrap_err();
        assert!(matches!(err, FormatError::YamlParse(_)));
    }

    #[test]
    fn test_parse_toml_error() {
        let err = toml("this is not [valid toml").unwrap_err();
        assert!(matches!(err, FormatError::TomlParse(_)));
    }

    #[test]
    fn test_parse_markdown_with_frontmatter() {
        let input = "---\ntitle: Nunavut\ntags: [Arctic]\n---\n\nThe body.\n";
        let result = markdown(input).unwrap();
        assert_eq!(result["frontmatter"]["title"], "Nunavut");
        assert_eq!(result["frontmatter"]["tags"][0], "Arctic");
        assert_eq!(result["body"], "\nThe body.\n");
    }

    #[test]
    fn test_parse_markdown_without_frontmatter() {
        let result = markdown("Just prose.\n").unwrap();
        assert_eq!(result["frontmatter"], serde_json::json!({}));
        assert_eq!(result["body"], "Just prose.\n");
    }

    #[test]
    fn test_parse_markdown_empty_block() {
        let result = markdown("---\n---\nbody").unwrap();
        assert_eq!(result["frontmatter"], serde_json::json!({}));
        assert_eq!(result["body"], "body");
    }

    #[test]
    fn test_parse_markdown_closing_fence_at_eof() {
        let result = markdown("---\ntitle: x\n---").unwrap();
        assert_eq!(result["frontmatter"]["title"], "x");
        assert_eq!(result["body"], "");
    }

    #[test]
    fn test_parse_markdown_unterminated_fence() {
        let err = markdown("---\ntitle: x\nno closing fence\n").unwrap_err();
        assert!(matches!(err, FormatError::MarkdownParse(_)));
    }

    #[test]
    fn test_parse_markdown_date_stays_string() {
        let result = markdown("---\noccurrence/effective: 1999-04-01\n---\n").unwrap();
        assert_eq!(result["frontmatter"]["occurrence/effective"], "1999-04-01");
    }

    #[test]
    fn test_markdown_block_scalar_closing_the_frontmatter_keeps_its_line_breaks() {
        for text in ["l1\n", "l1\n\n", "\n", "l1\nl2"] {
            let envelope = serde_json::json!({"frontmatter": {"title": "x", "note": text}, "body": "The body.\n"});
            let document = crate::serialize::to_markdown_document(&envelope).unwrap();
            assert_eq!(markdown(&document).unwrap(), envelope, "{document}");
        }
        let at_end_of_file = markdown("---\nnote: |\n  l1\n---").unwrap();
        assert_eq!(at_end_of_file["frontmatter"]["note"], "l1\n");
    }

    #[test]
    fn test_markdown_fences_ended_by_carriage_return_and_line_feed() {
        let result = markdown("---\r\ntitle: Nunavut\r\ntags:\r\n- Arctic\r\n---\r\nThe body.\r\n").unwrap();
        assert_eq!(result["frontmatter"], serde_json::json!({"title": "Nunavut", "tags": ["Arctic"]}));
        assert_eq!(result["body"], "The body.\r\n");
    }

    #[test]
    fn test_markdown_empty_block_at_end_of_file() {
        let result = markdown("---\n---").unwrap();
        assert_eq!(result["frontmatter"], serde_json::json!({}));
        assert_eq!(result["body"], "");
    }

    #[test]
    fn test_markdown_body_that_is_only_a_fence_reads_back() {
        for body in ["---", "---\n", "---\r\nx", "---\n---"] {
            let envelope = serde_json::json!({"frontmatter": {}, "body": body});
            let document = crate::serialize::to_markdown_document(&envelope).unwrap();
            assert_eq!(markdown(&document).unwrap(), envelope, "{document:?}");
        }
    }

    #[test]
    fn test_a_key_given_twice_is_refused_in_yaml_and_frontmatter() {
        for (error, first_line, again_line) in [
            (yaml("min_length: 20\nother: 1\nmin_length: 5\n").unwrap_err(), 1, 3),
            (yaml("note: x.nan\nmin_length: 20\nmin_length: 5\n").unwrap_err(), 2, 3),
            (markdown("---\r\nmin_length: 20\r\nmin_length: 5\r\n---\r\nbody\r\n").unwrap_err(), 2, 3),
        ] {
            let FormatError::KeyRepeated { key, first, again } = error else {
                panic!("expected a repeated key, got {error:?}");
            };
            assert_eq!((key.as_str(), first.line, again.line), ("min_length", first_line, again_line));
        }
    }

    #[test]
    fn test_yaml_infinity_and_not_a_number_are_refused() {
        for text in ["v: .inf", "v: -.INF", "- .nan", "a:\n  b: [1, .NaN]"] {
            assert!(matches!(yaml(text).unwrap_err(), FormatError::ValueNotJson(_)), "{text}");
        }
        assert_eq!(yaml("v: \".inf\"\nw: x.info").unwrap(), serde_json::json!({"v": ".inf", "w": "x.info"}));
    }

    #[test]
    fn test_toml_values_json_cannot_carry_are_refused() {
        for text in ["when = 1979-05-27T07:32:00Z", "day = 1979-05-27", "at = 07:32:00", "v = nan", "[a]\nb = [1.0, inf]"] {
            assert!(matches!(toml(text).unwrap_err(), FormatError::ValueNotJson(_)), "{text}");
        }
        let error = toml("[a]\nb = [1.0, inf]").unwrap_err();
        assert!(error.to_string().contains("a.b[1]"), "{error}");
        assert_eq!(toml("when = \"1979-05-27\"").unwrap(), serde_json::json!({"when": "1979-05-27"}));
    }

    #[test]
    fn test_xml_self_closing_root() {
        assert_eq!(xml("<root/>").unwrap(), serde_json::json!({"root": {}}));
        assert_eq!(xml("<?xml version=\"1.0\"?>\n<root id=\"7\"/>\n").unwrap(), serde_json::json!({"root": {"@id": "7"}}));
    }

    #[test]
    fn test_xml_content_after_the_root_is_refused() {
        for text in ["<a>x</a><b>y</b>", "<a/><b/>", "<a>x</a>trailing"] {
            assert!(matches!(xml(text).unwrap_err(), FormatError::XmlParse(_)), "{text}");
        }
        assert_eq!(xml("<a>x</a>\n<!-- after -->\n").unwrap(), serde_json::json!({"a": "x"}));
    }

    #[test]
    fn test_xml_repeated_siblings_keep_the_order_of_first_appearance() {
        let result = xml("<r><a>1</a><b>2</b><c>3</c><a>4</a><a>5</a></r>").unwrap();
        let keys: Vec<&String> = result["r"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["a", "b", "c"]);
        assert_eq!(result["r"]["a"], serde_json::json!(["1", "4", "5"]));
    }

    #[test]
    fn test_parse_toml_nested() {
        let input = r#"
[metadata]
name = "test"
version = "1.0"

[[items]]
id = 1
label = "first"
"#;
        let result = toml(input).unwrap();
        assert_eq!(result["metadata"]["name"], "test");
        assert_eq!(result["items"][0]["id"], 1);
    }
}
