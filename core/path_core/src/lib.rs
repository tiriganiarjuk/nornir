//! Extract the paths that must exist from data, using the schema as a map.
//!
//! Pure function — no filesystem access, extraction only. Walks the schema
//! recursively through `$ref`, `properties`, `allOf`, `oneOf`, `anyOf`,
//! `if/then/else`, and `items` to find every field whose `format` says its path
//! must exist, then extracts the corresponding values from the data using JSON
//! pointers. The formats are the ones Verdandi's `element` files declare: `exists`,
//! and `exists_schema` for a path to a JSON Schema file.
//!
//! Also the two rules about paths every tool shares: what makes a name one
//! plain path segment (`validate_path_segment`), and where the ai home is under
//! a home directory (`ai_home_under`).

use error_core::{PathField, SchemaError};
use serde_json::Value;

/// Extract every path field whose `format` says the path must exist, using the
/// schema as a map to locate them in the data.
///
/// Returns a `Vec<PathField>` containing each field's JSON pointer and value, each
/// field once. Fields that exist in the schema but are missing from the data are
/// silently skipped (the schema validator catches missing required fields
/// separately). A `$ref` that leads nowhere in the schema is an error.
pub fn extract_path_fields(
    schema_json: &str,
    data_json: &str,
) -> Result<Vec<PathField>, SchemaError> {
    let schema: Value = serde_json::from_str(schema_json)
        .map_err(|e| SchemaError::InvalidInput(format!("Invalid schema JSON: {}", e)))?;
    let data: Value = serde_json::from_str(data_json)
        .map_err(|e| SchemaError::InvalidInput(format!("Invalid data JSON: {}", e)))?;

    let mut fields = Vec::new();
    walk_schema(&schema, &schema, &data, "", &mut fields)?;
    Ok(fields)
}

/// Recursively walk the schema, accumulating path fields found in the data.
/// `root` is the whole schema document, which a `$ref` points into. A branch ends
/// where the data does, so a schema that refers to itself ends with its data.
fn walk_schema(
    root: &Value,
    schema: &Value,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> Result<(), SchemaError> {
    let schema_map = match schema.as_object() {
        Some(m) => m,
        None => return Ok(()),
    };
    if resolve_pointer(data, pointer).is_none() {
        return Ok(());
    }

    if try_extract_leaf(schema_map, data, pointer, fields) {
        return Ok(());
    }

    walk_reference(root, schema_map, data, pointer, fields)?;
    walk_properties(root, schema_map, data, pointer, fields)?;
    walk_combinators(root, schema_map, data, pointer, fields)?;
    walk_conditionals(root, schema_map, data, pointer, fields)?;
    walk_items(root, schema_map, data, pointer, fields)
}

/// Whether a schema `format` says the path it marks must exist.
fn path_must_exist(format: &str) -> bool {
    matches!(format, "exists" | "exists_schema")
}

/// Walk `$ref` — same pointer, the definition the reference names in this schema.
fn walk_reference(
    root: &Value,
    schema_map: &serde_json::Map<String, Value>,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> Result<(), SchemaError> {
    let reference = match schema_map.get("$ref").and_then(|v| v.as_str()) {
        Some(r) => r,
        None => return Ok(()),
    };
    let definition = reference
        .strip_prefix('#')
        .and_then(|target| root.pointer(target))
        .ok_or_else(|| SchemaError::InvalidInput(format!("$ref leads nowhere in this schema: {reference}")))?;
    walk_schema(root, definition, data, pointer, fields)
}

/// If this schema node marks a path that must exist, extract the value, once per field.
/// Returns true if it was a leaf (caller should stop recursing).
fn try_extract_leaf(
    schema_map: &serde_json::Map<String, Value>,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> bool {
    let fmt = match schema_map.get("format").and_then(|v| v.as_str()) {
        Some(f) => f,
        None => return false,
    };
    if !path_must_exist(fmt) {
        return false;
    }
    if let Some(Value::String(path_value)) = resolve_pointer(data, pointer) {
        let json_pointer = if pointer.is_empty() { "/" } else { pointer };
        if fields.iter().any(|field| field.json_pointer == json_pointer) {
            return true;
        }
        fields.push(PathField {
            json_pointer: json_pointer.to_string(),
            value: path_value.to_string(),
        });
    }
    true
}

/// Walk `properties` — each property gets a child pointer segment.
fn walk_properties(
    root: &Value,
    schema_map: &serde_json::Map<String, Value>,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> Result<(), SchemaError> {
    let props = match schema_map.get("properties").and_then(|v| v.as_object()) {
        Some(p) => p,
        None => return Ok(()),
    };
    for (key, prop_schema) in props {
        let child_pointer = format!("{}/{}", pointer, key);
        walk_schema(root, prop_schema, data, &child_pointer, fields)?;
    }
    Ok(())
}

/// Walk `allOf`, `oneOf`, `anyOf` — same pointer, multiple sub-schemas.
fn walk_combinators(
    root: &Value,
    schema_map: &serde_json::Map<String, Value>,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> Result<(), SchemaError> {
    for key in &["allOf", "oneOf", "anyOf"] {
        if let Some(Value::Array(schemas)) = schema_map.get(*key) {
            for sub_schema in schemas {
                walk_schema(root, sub_schema, data, pointer, fields)?;
            }
        }
    }
    Ok(())
}

/// Walk `if/then/else` — same pointer through conditional branches.
fn walk_conditionals(
    root: &Value,
    schema_map: &serde_json::Map<String, Value>,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> Result<(), SchemaError> {
    if let Some(then_schema) = schema_map.get("then") {
        walk_schema(root, then_schema, data, pointer, fields)?;
    }
    if let Some(else_schema) = schema_map.get("else") {
        walk_schema(root, else_schema, data, pointer, fields)?;
    }
    Ok(())
}

/// Walk `items` — each array element gets an indexed pointer segment.
fn walk_items(
    root: &Value,
    schema_map: &serde_json::Map<String, Value>,
    data: &Value,
    pointer: &str,
    fields: &mut Vec<PathField>,
) -> Result<(), SchemaError> {
    let items_schema = match schema_map.get("items") {
        Some(s) => s,
        None => return Ok(()),
    };
    let data_items = match resolve_pointer(data, pointer).and_then(|v| v.as_array()) {
        Some(arr) => arr,
        None => return Ok(()),
    };
    match items_schema {
        Value::Object(_) => {
            for (i, _item) in data_items.iter().enumerate() {
                let item_pointer = format!("{}/{}", pointer, i);
                walk_schema(root, items_schema, data, &item_pointer, fields)?;
            }
        }
        Value::Array(item_schemas) => {
            for (i, item_schema) in item_schemas.iter().enumerate() {
                if i < data_items.len() {
                    let item_pointer = format!("{}/{}", pointer, i);
                    walk_schema(root, item_schema, data, &item_pointer, fields)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Resolve a JSON pointer path against a Value.
/// Returns `None` if the path doesn't exist in the data.
fn resolve_pointer<'a>(data: &'a Value, pointer: &str) -> Option<&'a Value> {
    if pointer.is_empty() {
        return Some(data);
    }
    data.pointer(pointer)
}

// =============================================================================
// Filename component validation
// =============================================================================

/// Validate an untrusted filename component (single path segment).
///
/// Rejects path traversal (`..`, `/`, `\`, null bytes), hidden files
/// (leading `.`), flag injection (leading `-`), and empty strings.
///
/// Use this for any LLM-provided or user-provided filename, directory name,
/// or path segment that will be joined into a filesystem path.
pub fn validate_path_segment(input: &str) -> Result<(), String> {
    if input.is_empty() {
        return Err("name cannot be empty".to_string());
    }
    if input.contains("..") {
        return Err(format!("\"..\" forbidden in name: \"{input}\""));
    }
    if input.contains('/') || input.contains('\\') {
        return Err(format!("path separators forbidden in name: \"{input}\""));
    }
    if input.contains('\0') {
        return Err(format!("null byte in name: \"{input}\""));
    }
    if input.starts_with('.') {
        return Err(format!("name cannot start with \".\" (no hidden files): \"{input}\""));
    }
    if input.starts_with('-') {
        return Err(format!("name cannot start with \"-\" (no flag injection): \"{input}\""));
    }
    Ok(())
}

// =============================================================================
// The ai home
// =============================================================================

/// The ai home, `~/ai`, under the home directory `home`.
///
/// `home` is the value of `$HOME` as the caller read it. With none, or an empty
/// one, the ai home is under `/tmp`.
pub fn ai_home_under(home: Option<&str>) -> std::path::PathBuf {
    let home = home.filter(|named| !named.is_empty()).unwrap_or("/tmp");
    std::path::Path::new(home).join("ai")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ai_home_is_under_the_home_directory() {
        assert_eq!(ai_home_under(Some("/Users/u")), std::path::Path::new("/Users/u/ai"));
    }

    #[test]
    fn without_a_home_directory_the_ai_home_is_under_tmp() {
        assert_eq!(ai_home_under(None), std::path::Path::new("/tmp/ai"));
        assert_eq!(ai_home_under(Some("")), std::path::Path::new("/tmp/ai"));
    }

    #[test]
    fn test_simple_flat_path_field() {
        let schema = r#"{
            "type": "object",
            "properties": {
                "config_path": {
                    "type": "string",
                    "format": "exists"
                }
            }
        }"#;
        let data = r#"{"config_path": "/etc/config.json"}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].json_pointer, "/config_path");
        assert_eq!(fields[0].value, "/etc/config.json");
    }

    #[test]
    fn test_nested_properties() {
        let schema = r#"{
            "type": "object",
            "properties": {
                "security": {
                    "type": "object",
                    "properties": {
                        "schemas": {
                            "type": "object",
                            "properties": {
                                "input_schema": {
                                    "type": "string",
                                    "format": "exists"
                                }
                            }
                        }
                    }
                }
            }
        }"#;
        let data = r#"{"security": {"schemas": {"input_schema": "/path/to/schema.json"}}}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(
            fields[0].json_pointer,
            "/security/schemas/input_schema"
        );
        assert_eq!(fields[0].value, "/path/to/schema.json");
    }

    #[test]
    fn test_allof_traversal() {
        let schema = r#"{
            "type": "object",
            "allOf": [
                {
                    "properties": {
                        "path_a": {
                            "type": "string",
                            "format": "exists"
                        }
                    }
                },
                {
                    "properties": {
                        "path_b": {
                            "type": "string",
                            "format": "exists"
                        }
                    }
                }
            ]
        }"#;
        let data = r#"{"path_a": "/a/path", "path_b": "/b/path"}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        assert_eq!(fields.len(), 2);
    }

    #[test]
    fn test_oneof_traversal() {
        let schema = r#"{
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "items": {
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "include": {
                                        "type": "string",
                                        "format": "exists"
                                    }
                                }
                            },
                            {
                                "type": "object",
                                "properties": {
                                    "inline": {"type": "string"}
                                }
                            }
                        ]
                    }
                }
            }
        }"#;
        let data = r#"{"items": [{"include": "/path/to/file.md"}, {"inline": "text"}]}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].json_pointer, "/items/0/include");
        assert_eq!(fields[0].value, "/path/to/file.md");
    }

    #[test]
    fn test_if_then_else_traversal() {
        let schema = r#"{
            "type": "object",
            "allOf": [
                {
                    "if": {
                        "properties": {"type": {"const": "file"}}
                    },
                    "then": {
                        "properties": {
                            "source": {
                                "type": "string",
                                "format": "exists"
                            }
                        }
                    },
                    "else": {
                        "properties": {
                            "url": {"type": "string"}
                        }
                    }
                }
            ]
        }"#;
        let data = r#"{"type": "file", "source": "/data/input.csv"}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].json_pointer, "/source");
    }

    #[test]
    fn test_missing_data_fields_skipped() {
        let schema = r#"{
            "type": "object",
            "properties": {
                "required_path": {
                    "type": "string",
                    "format": "exists"
                },
                "optional_path": {
                    "type": "string",
                    "format": "exists"
                }
            }
        }"#;
        let data = r#"{"required_path": "/exists"}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].value, "/exists");
    }

    #[test]
    fn test_real_schema_structure() {
        // Mimics the real agent-paths-resolved schema structure:
        // top-level properties -> nested objects -> allOf with if/then/else
        let schema = r#"{
            "type": "object",
            "properties": {
                "security": {
                    "type": "object",
                    "properties": {
                        "schemas": {
                            "type": "object",
                            "properties": {
                                "security_input_schema": {
                                    "type": "string",
                                    "format": "exists"
                                },
                                "security_output_schema": {
                                    "type": "string",
                                    "format": "exists"
                                }
                            }
                        }
                    },
                    "allOf": [
                        {
                            "if": {
                                "properties": { "has_tools": { "const": true } }
                            },
                            "then": {
                                "properties": {
                                    "tool_config": {
                                        "type": "string",
                                        "format": "exists"
                                    }
                                }
                            },
                            "else": {}
                        }
                    ]
                },
                "execution": {
                    "type": "object",
                    "properties": {
                        "instructions": {
                            "type": "array",
                            "items": {
                                "oneOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "include": {
                                                "type": "string",
                                                "format": "exists"
                                            }
                                        }
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "text": { "type": "string" }
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }
            }
        }"#;
        let data = r#"{
            "security": {
                "has_tools": true,
                "schemas": {
                    "security_input_schema": "/schemas/input.json",
                    "security_output_schema": "/schemas/output.json"
                },
                "tool_config": "/config/tools.json"
            },
            "execution": {
                "instructions": [
                    {"include": "/instructions/step1.md"},
                    {"text": "inline instruction"},
                    {"include": "/instructions/step3.md"}
                ]
            }
        }"#;
        let fields = extract_path_fields(schema, data).unwrap();
        // Should find: input_schema, output_schema, tool_config, step1.md, step3.md
        assert_eq!(fields.len(), 5);
        let values: Vec<&str> = fields.iter().map(|f| f.value.as_str()).collect();
        assert!(values.contains(&"/schemas/input.json"));
        assert!(values.contains(&"/schemas/output.json"));
        assert!(values.contains(&"/config/tools.json"));
        assert!(values.contains(&"/instructions/step1.md"));
        assert!(values.contains(&"/instructions/step3.md"));
    }

    #[test]
    fn a_field_behind_a_reference_is_found() {
        let schema = r##"{
            "type": "object",
            "properties": {
                "workspace": {"$ref": "#/$defs/existing", "description": "The workspace."},
                "tool_schema": {"type": "string", "format": "exists_schema"}
            },
            "$defs": {"existing": {"type": "string", "format": "exists"}}
        }"##;
        let data = r#"{"workspace": "/w", "tool_schema": "/s.json"}"#;
        let fields = extract_path_fields(schema, data).unwrap();
        let mut values: Vec<&str> = fields.iter().map(|f| f.value.as_str()).collect();
        values.sort_unstable();
        assert_eq!(values, ["/s.json", "/w"]);
    }

    #[test]
    fn a_field_two_branches_mark_is_found_once() {
        let schema = r#"{"properties": {"path": {"anyOf": [
            {"type": "string", "format": "exists", "pattern": "^\\./"},
            {"type": "string", "format": "exists", "pattern": "^/"}
        ]}}}"#;
        let fields = extract_path_fields(schema, r#"{"path": "/p"}"#).unwrap();
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn a_schema_that_refers_to_itself_ends_with_its_data() {
        let schema = r##"{
            "properties": {"path": {"type": "string", "format": "exists"}, "child": {"$ref": "#"}}
        }"##;
        let fields = extract_path_fields(schema, r#"{"path": "/a", "child": {"path": "/b"}}"#).unwrap();
        assert_eq!(fields.len(), 2);
    }

    #[test]
    fn a_reference_that_leads_nowhere_is_an_error() {
        let schema = r##"{"properties": {"path": {"$ref": "#/$defs/absent"}}}"##;
        let error = extract_path_fields(schema, r#"{"path": "/p"}"#).unwrap_err();
        assert!(error.to_string().contains("#/$defs/absent"));
    }

    // ── validate_path_segment ───────────────────────────────────────

    #[test]
    fn path_segment_valid() {
        assert!(super::validate_path_segment("entry-123").is_ok());
        assert!(super::validate_path_segment("my_file_name").is_ok());
        assert!(super::validate_path_segment("report2024").is_ok());
    }

    #[test]
    fn path_segment_empty() {
        assert!(super::validate_path_segment("").is_err());
    }

    #[test]
    fn path_segment_traversal() {
        assert!(super::validate_path_segment("..").is_err());
        assert!(super::validate_path_segment("../etc/passwd").is_err());
        assert!(super::validate_path_segment("foo/../bar").is_err());
    }

    #[test]
    fn path_segment_separators() {
        assert!(super::validate_path_segment("foo/bar").is_err());
        assert!(super::validate_path_segment("foo\\bar").is_err());
    }

    #[test]
    fn path_segment_null() {
        assert!(super::validate_path_segment("foo\0bar").is_err());
    }

    #[test]
    fn path_segment_hidden() {
        assert!(super::validate_path_segment(".hidden").is_err());
        assert!(super::validate_path_segment(".").is_err());
    }

    #[test]
    fn path_segment_flag_injection() {
        assert!(super::validate_path_segment("-flag").is_err());
        assert!(super::validate_path_segment("--verbose").is_err());
    }
}
