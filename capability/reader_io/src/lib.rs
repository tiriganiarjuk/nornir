//! The one engine for "read, convert, validate".
//!
//! It reads one structured-file format from disk, converts it to JSON through
//! `format_core`, validates it against a schema, and returns the validated JSON
//! string. Where the schema comes from is the one choice a tool fixes
//! (`HOW_A_NORNIR_TOOL_IS_MADE.md` § A generated variant adds constraints): a
//! `SchemaSource::Named` schema is loaded by name from a directory at call time —
//! the readers; a `SchemaSource::Embedded` schema is compiled into the binary, and
//! may also have the paths the data names verified on disk — the gates.
//!
//! Also home to the tomlx readers. A `.tomlx` file's annotations type its values —
//! units converted, paths resolved — through `format_core::tomlx`.
//! `read_tomlx_validate_json` then validates the converted data against a named
//! schema, exactly as `read_validate_json` does for the other formats;
//! `read_tomlx_json` returns the converted data, and `read_tomlx_json_schema` adds
//! the schema derived from the annotations, which describes the file's own contents.
//!
//! Flow: read file → format→JSON → load+compile schema (cached per process) →
//! validate → JSON string, or a typed `ReaderError` with an educational message.
//! The readers hand both to Python in the gate contract:
//! `{"ok": bool, "data": str | None, "error": {"type": str, "message": str} | None}`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use jsonschema::error::ValidationErrorKind;
use jsonschema::{ReferencingError, Retrieve, Uri, ValidationError, Validator};
use serde_json::Value;

use error_core::{format_educational_message, FormatError, TextPlace, ValidationIssue};
use format_core::convert::{
    json_to_json, markdown_to_json, toml_to_json, toon_to_json, xml_to_json, yaml_to_json,
};
use format_core::parse::json;
use format_core::serialize::to_json;
use format_core::tomlx::{parse_tomlx, TomlxOutput};
use failure_mode_core::Failure;
use schema_core::EmbeddedValidator;

// =============================================================================
// Schema sources
// =============================================================================

/// Where the schema that validates the data comes from.
pub enum SchemaSource<'a> {
    /// `{dir}/{name}.schema.json`, loaded at call time and compiled once per process.
    Named { name: &'a str, dir: &'a str },
    /// A schema compiled into the binary. With `verify_paths`, every
    /// field the schema marks as a path that must exist has to name one that does.
    Embedded { validator: &'a EmbeddedValidator, verify_paths: bool },
}

// =============================================================================
// Source formats
// =============================================================================

/// Which decoder `format_core` applies before validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    Json,
    Yaml,
    Toml,
    Toon,
    Xml,
    /// A Markdown document with optional YAML frontmatter; arrives as the
    /// envelope `{"frontmatter": {...}, "body": "..."}` — the schema targets that shape.
    Markdown,
}

impl SourceFormat {
    /// Upper-case label used in error messages.
    pub fn label(self) -> &'static str {
        match self {
            SourceFormat::Json => "JSON",
            SourceFormat::Yaml => "YAML",
            SourceFormat::Toml => "TOML",
            SourceFormat::Toon => "TOON",
            SourceFormat::Xml => "XML",
            SourceFormat::Markdown => "MARKDOWN",
        }
    }

    fn to_json(self, content: &str) -> Result<String, FormatError> {
        match self {
            SourceFormat::Json => json_to_json(content),
            SourceFormat::Yaml => yaml_to_json(content),
            SourceFormat::Toml => toml_to_json(content),
            SourceFormat::Toon => toon_to_json(content),
            SourceFormat::Xml => xml_to_json(content),
            SourceFormat::Markdown => markdown_to_json(content),
        }
    }
}

// =============================================================================
// Errors
// =============================================================================

/// Every failure a reader can produce. Its class and message come from the error
/// registry (`failure_mode_core`): `error_type()` is the `error.type` a reader returns,
/// the Display string — the mode's standard message and route — is the `error.message`.
#[derive(Debug)]
pub enum ReaderError {
    ReadFailed { path: String, message: String },
    ParseFailed { format: &'static str, path: String, message: String },
    /// The file gives one key twice, at the two places named.
    KeyRepeated { path: String, key: String, first: TextPlace, again: TextPlace },
    /// The file's YAML holds a merge key, which the reader does not apply.
    MergeKey { path: String, at: TextPlace },
    /// The file is valid in its format and holds a value JSON cannot carry.
    ValueNotJson { format: &'static str, path: String, message: String },
    ConvertedJsonInvalid { format: &'static str, message: String },
    SchemaReadFailed { path: String, message: String },
    SchemaNotJson { path: String, message: String },
    /// The schema, or a schema file it refers to, gives one key twice.
    SchemaKeyRepeated { path: String, key: String, first: TextPlace, again: TextPlace },
    SchemaCompileFailed { path: String, message: String },
    /// The educational report from `error_core`: every issue, its path, and its fix.
    ValidationFailed(String),
    CachePoisoned(String),
    TomlxNoSchema { path: String },
    EmbeddedSchemaInvalid { name: String, message: String },
    /// The paths the data names that do not exist, every one at once.
    PathsMissing(String),
}

impl ReaderError {
    /// The registry's failure mode for this error, its slots filled.
    pub fn failure(&self) -> Failure {
        match self {
            ReaderError::ReadFailed { path, message } => failure_mode_core::file_unreadable(path, message),
            ReaderError::ParseFailed { format, path, message } => failure_mode_core::file_not_in_format(path, format, message),
            ReaderError::KeyRepeated { path, key, first, again } => failure_mode_core::file_key_repeated(path, key, first, again),
            ReaderError::MergeKey { path, at } => failure_mode_core::file_merge_key(path, at),
            ReaderError::ValueNotJson { format, path, message } => failure_mode_core::file_value_not_json(path, format, message),
            ReaderError::ConvertedJsonInvalid { format, message } => {
                failure_mode_core::conversion_produced_invalid_json(format, message)
            }
            ReaderError::SchemaReadFailed { path, message } => failure_mode_core::schema_unreadable(path, message),
            ReaderError::SchemaNotJson { path, message } => failure_mode_core::schema_not_json(path, message),
            ReaderError::SchemaKeyRepeated { path, key, first, again } => {
                failure_mode_core::schema_key_repeated(path, key, first, again)
            }
            ReaderError::SchemaCompileFailed { path, message } => failure_mode_core::schema_not_compilable(path, message),
            ReaderError::ValidationFailed(report) => failure_mode_core::data_not_matching_schema(report),
            ReaderError::CachePoisoned(message) => failure_mode_core::validator_cache_poisoned(message),
            ReaderError::TomlxNoSchema { path } => failure_mode_core::tomlx_without_annotations(path),
            ReaderError::EmbeddedSchemaInvalid { name, message } => failure_mode_core::embedded_schema_unusable(name, message),
            ReaderError::PathsMissing(report) => failure_mode_core::paths_missing(report),
        }
    }

    /// The failure class a caller branches on — the `error.type` of the reader result.
    pub fn error_type(&self) -> &'static str {
        self.failure().class
    }
}

impl std::fmt::Display for ReaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.failure())
    }
}

impl std::error::Error for ReaderError {}

// =============================================================================
// Schema cache (compiled once per schema path, per process)
// =============================================================================

static VALIDATOR_CACHE: Mutex<Option<HashMap<String, Validator>>> = Mutex::new(None);

/// Build the schema file path from a name and a directory:
/// `{schema_dir}/{schema_name}.schema.json`. Pass an absolute `schema_dir`.
pub fn schema_file_path(schema_name: &str, schema_dir: &str) -> String {
    format!("{}/{}.schema.json", schema_dir, schema_name)
}

/// Give a schema that declares no `$id` its own file as its identity, so a
/// `$ref` to a sibling file — `"$ref": "other.schema.json"` — resolves to the
/// file beside it. A schema that declares an `$id` keeps it.
fn located_at_its_file(mut schema: Value, schema_path: &str) -> Value {
    if let Some(fields) = schema.as_object_mut() {
        if !fields.contains_key("$id") {
            let file_uri = format!("file://{}", schema_path.replace(' ', "%20"));
            fields.insert("$id".to_string(), Value::String(file_uri));
        }
    }
    schema
}

fn compile_and_cache_schema(
    cache: &mut HashMap<String, Validator>,
    schema_path: &str,
) -> Result<(), ReaderError> {
    let schema_str = fs::read_to_string(schema_path).map_err(|io_err| ReaderError::SchemaReadFailed {
        path: schema_path.to_string(),
        message: io_err.to_string(),
    })?;

    let schema_value = located_at_its_file(parsed_schema(schema_path, &schema_str)?, schema_path);

    let validator = jsonschema::options()
        .with_retriever(SchemaFiles)
        .build(&schema_value)
        .map_err(|schema_err| schema_refusal(schema_path, schema_err))?;

    cache.insert(schema_path.to_string(), validator);
    Ok(())
}

/// Parse the text of a schema file. One that gives a key twice is refused: the rule
/// given first would be lost, and the schema would pass data it was written to refuse.
fn parsed_schema(schema_path: &str, schema_str: &str) -> Result<Value, ReaderError> {
    let path = schema_path.to_string();
    json(schema_str).map_err(|format_err| match format_err {
        FormatError::KeyRepeated { key, first, again } => ReaderError::SchemaKeyRepeated { path, key, first, again },
        FormatError::JsonParse(message) => ReaderError::SchemaNotJson { path, message },
        other => ReaderError::SchemaNotJson { path, message: other.to_string() },
    })
}

/// Read a schema file that another schema refers to. The compiler names the file when it
/// cannot be read or is not JSON, so those two hand over the reason alone.
fn referred_schema(path: &str) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    parsed_schema(path, &fs::read_to_string(path)?).map_err(|refusal| match refusal {
        ReaderError::SchemaNotJson { message, .. } => message.into(),
        other => other.into(),
    })
}

/// Reads the schema files a schema refers to with `$ref`, as strictly as the schema itself.
struct SchemaFiles;

impl Retrieve for SchemaFiles {
    fn retrieve(&self, schema_uri: &Uri<String>) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        match schema_uri.scheme().as_str() {
            "file" => referred_schema(schema_uri.path().as_str()),
            "http" | "https" => {
                Err("`resolve-http` feature or a custom resolver is required to resolve external schemas via HTTP".into())
            }
            scheme => Err(format!("Unknown scheme {scheme}").into()),
        }
    }
}

/// Why a schema does not compile. A key given twice in a schema file it refers to is
/// reported as that file's own refusal, with its path and both places.
fn schema_refusal(schema_path: &str, schema_err: ValidationError<'_>) -> ReaderError {
    let message = schema_err.to_string();
    if let ValidationErrorKind::Referencing(ReferencingError::Unretrievable { source, .. }) = schema_err.kind {
        if let Ok(refusal) = source.downcast::<ReaderError>() {
            return *refusal;
        }
    }
    ReaderError::SchemaCompileFailed { path: schema_path.to_string(), message }
}

fn read_file(path: &str) -> Result<String, ReaderError> {
    fs::read_to_string(path).map_err(|io_err| ReaderError::ReadFailed {
        path: path.to_string(),
        message: io_err.to_string(),
    })
}

// =============================================================================
// Schema-parametric read
// =============================================================================

/// Read `file_path` as `format`, convert to JSON, validate against
/// `{schema_dir}/{schema_name}.schema.json`, return the validated JSON string.
pub fn read_validate_json(
    format: SourceFormat,
    file_path: &str,
    schema_name: &str,
    schema_dir: &str,
) -> Result<String, ReaderError> {
    read_validate(format, file_path, &SchemaSource::Named { name: schema_name, dir: schema_dir })
}

/// Read `file_path` as `format`, convert to JSON, validate against `schema`,
/// return the validated JSON string.
pub fn read_validate(format: SourceFormat, file_path: &str, schema: &SchemaSource<'_>) -> Result<String, ReaderError> {
    let (json_str, data) = read_converted(format, file_path)?;
    validate_against(&data, &json_str, schema)?;
    Ok(json_str)
}

/// Read `file_path` as `format` and convert it to JSON — its text and its parsed value —
/// without validating it. For a tool that transforms the data before it is validated.
pub fn read_converted(format: SourceFormat, file_path: &str) -> Result<(String, Value), ReaderError> {
    let content = read_file(file_path)?;

    let json_str = format.to_json(&content).map_err(|format_err| match format_err {
        FormatError::ValueNotJson(message) => {
            ReaderError::ValueNotJson { format: format.label(), path: file_path.to_string(), message }
        }
        FormatError::KeyRepeated { key, first, again } => {
            ReaderError::KeyRepeated { path: file_path.to_string(), key, first, again }
        }
        FormatError::MergeKey { at } => ReaderError::MergeKey { path: file_path.to_string(), at },
        other => ReaderError::ParseFailed {
            format: format.label(),
            path: file_path.to_string(),
            message: other.to_string(),
        },
    })?;

    let data: Value = serde_json::from_str(&json_str).map_err(|json_err| ReaderError::ConvertedJsonInvalid {
        format: format.label(),
        message: json_err.to_string(),
    })?;

    Ok((json_str, data))
}

/// Validate parsed JSON — `data`, whose text is `json_str` — against `schema`.
pub fn validate_against(data: &Value, json_str: &str, schema: &SchemaSource<'_>) -> Result<(), ReaderError> {
    match schema {
        SchemaSource::Named { name, dir } => validate_against_named_schema(data, name, dir),
        SchemaSource::Embedded { validator, verify_paths } => {
            validate_against_embedded_schema(json_str, validator)?;
            if *verify_paths {
                verify_named_paths(json_str, validator)?;
            }
            Ok(())
        }
    }
}

fn validate_against_embedded_schema(json_str: &str, validator: &EmbeddedValidator) -> Result<(), ReaderError> {
    let unusable = |message: String| ReaderError::EmbeddedSchemaInvalid { name: validator.schema_name().to_string(), message };
    let result = validator.validate(json_str).map_err(|schema_err| unusable(schema_err.to_string()))?;
    if result.valid {
        Ok(())
    } else {
        Err(ReaderError::ValidationFailed(result.message))
    }
}

fn verify_named_paths(json_str: &str, validator: &EmbeddedValidator) -> Result<(), ReaderError> {
    path_verify_io::verify_paths(validator.schema_json(), json_str).map_err(|path_err| match path_err {
        error_core::NornirError::Path(missing) => ReaderError::PathsMissing(missing.to_string()),
        other => ReaderError::EmbeddedSchemaInvalid { name: validator.schema_name().to_string(), message: other.to_string() },
    })
}

/// Validate parsed JSON against `{schema_dir}/{schema_name}.schema.json`, loaded
/// by name and compiled once per process. A schema that cannot be read or
/// compiled is an error: nothing validates without one.
pub fn validate_against_named_schema(data: &Value, schema_name: &str, schema_dir: &str) -> Result<(), ReaderError> {
    let schema_path = schema_file_path(schema_name, schema_dir);

    let mut cache_guard = VALIDATOR_CACHE
        .lock()
        .map_err(|poison_err| ReaderError::CachePoisoned(poison_err.to_string()))?;
    let cache = cache_guard.get_or_insert_with(HashMap::new);

    if !cache.contains_key(&schema_path) {
        compile_and_cache_schema(cache, &schema_path)?;
    }

    let validator = cache.get(&schema_path).ok_or_else(|| ReaderError::SchemaCompileFailed {
        path: schema_path.clone(),
        message: "not in cache after compilation".to_string(),
    })?;

    let errors: Vec<_> = validator.iter_errors(data).collect();
    if errors.is_empty() {
        return Ok(());
    }

    let issues: Vec<_> = errors.iter().map(ValidationIssue::from_schema_error).collect();
    Err(ReaderError::ValidationFailed(format_educational_message(schema_name, &issues)))
}

// =============================================================================
// tomlx (typed by its annotations)
// =============================================================================

/// Read and parse a `.tomlx` file with live environment resolution. The file's
/// parent directory serves `base=config` references.
pub fn read_tomlx(file_path: &str) -> Result<TomlxOutput, ReaderError> {
    let content = read_file(file_path)?;
    let config_dir = Path::new(file_path).parent();
    let resolve_env = |name: &str| std::env::var(name).ok();
    parse_tomlx(&content, Some(file_path), config_dir, &resolve_env).map_err(|format_err| ReaderError::ParseFailed {
        format: "TOMLX",
        path: file_path.to_string(),
        message: format_err.to_string(),
    })
}

fn serialize_value(value: &Value) -> Result<String, ReaderError> {
    to_json(value).map_err(|format_err| ReaderError::ConvertedJsonInvalid {
        format: "TOMLX",
        message: format_err.to_string(),
    })
}

/// Read a `.tomlx` file and return its converted data as a JSON string. Data
/// only — the derived schema is not merged in.
pub fn read_tomlx_json(file_path: &str) -> Result<String, ReaderError> {
    let output = read_tomlx(file_path)?;
    serialize_value(&output.data)
}

/// Read a `.tomlx` file, apply its annotations, validate the converted data against
/// `{schema_dir}/{schema_name}.schema.json`, and return it as a JSON string. The
/// schema describes the data after conversion: a value annotated in minutes is
/// validated in its target unit.
pub fn read_tomlx_validate_json(file_path: &str, schema_name: &str, schema_dir: &str) -> Result<String, ReaderError> {
    let output = read_tomlx(file_path)?;
    validate_against_named_schema(&output.data, schema_name, schema_dir)?;
    serialize_value(&output.data)
}

/// Read a `.tomlx` file and return one JSON object string, `{"data": …, "schema": …}`:
/// the converted data and the JSON Schema derived from its annotations. Errors with
/// `TomlxNoSchema` when the file has no type annotations to derive a schema from.
pub fn read_tomlx_json_schema(file_path: &str) -> Result<String, ReaderError> {
    let output = read_tomlx(file_path)?;
    let schema = output.schema.as_ref().ok_or_else(|| ReaderError::TomlxNoSchema {
        path: file_path.to_string(),
    })?;
    serialize_value(&serde_json::json!({"data": output.data, "schema": schema}))
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const NAME_AGE_SCHEMA: &str = r#"{
        "type": "object",
        "required": ["name"],
        "properties": {
            "name": {"type": "string"},
            "age": {"type": "integer"}
        }
    }"#;

    /// Fresh temp dir per test. The validator cache is process-global and keyed
    /// by schema path, so every test uses its own directory AND schema name.
    fn temp_dir(test_name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nornir_reader_io_{}", test_name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_schema(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(format!("{}.schema.json", name));
        fs::write(&path, body).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn write_data(dir: &Path, file_name: &str, body: &str) -> String {
        let path = dir.join(file_name);
        fs::write(&path, body).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn dir_str(dir: &Path) -> &str {
        dir.to_str().unwrap()
    }

    // -- schema_file_path --

    #[test]
    fn schema_file_path_joins_dir_name_suffix() {
        assert_eq!(schema_file_path("atom", "/schemas"), "/schemas/atom.schema.json");
    }

    // -- read_validate_json: one valid read per format --

    #[test]
    fn valid_toml() {
        let dir = temp_dir("valid_toml");
        write_schema(&dir, "valid_toml", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "data.toml", "name = \"x\"\nage = 3\n");
        let json = read_validate_json(SourceFormat::Toml, &file, "valid_toml", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["name"], "x");
        assert_eq!(value["age"], 3);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn valid_yaml() {
        let dir = temp_dir("valid_yaml");
        write_schema(&dir, "valid_yaml", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "data.yaml", "name: x\nage: 3\n");
        let json = read_validate_json(SourceFormat::Yaml, &file, "valid_yaml", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["name"], "x");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn valid_json() {
        let dir = temp_dir("valid_json");
        write_schema(&dir, "valid_json", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "data.json", r#"{"name": "x", "age": 3}"#);
        let json = read_validate_json(SourceFormat::Json, &file, "valid_json", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["age"], 3);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn valid_toon() {
        let dir = temp_dir("valid_toon");
        write_schema(&dir, "valid_toon", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "data.toon", "name: x\n");
        let json = read_validate_json(SourceFormat::Toon, &file, "valid_toon", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["name"], "x");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn valid_xml() {
        // XML arrives as {"root": {...}} — the schema targets that shape.
        let dir = temp_dir("valid_xml");
        let schema = r#"{"type": "object", "required": ["root"], "properties": {"root": {"type": "object"}}}"#;
        write_schema(&dir, "valid_xml", schema);
        let file = write_data(&dir, "data.xml", "<root><name>x</name></root>");
        let json = read_validate_json(SourceFormat::Xml, &file, "valid_xml", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["root"]["name"], "x");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn valid_markdown() {
        // Markdown arrives as {"frontmatter": {...}, "body": "..."} — the schema targets that shape.
        let dir = temp_dir("valid_markdown");
        let schema = r#"{"type": "object", "required": ["frontmatter", "body"],
            "properties": {"frontmatter": {"type": "object", "required": ["name"]},
                           "body": {"type": "string"}}}"#;
        write_schema(&dir, "valid_markdown", schema);
        let file = write_data(&dir, "data.md", "---\nname: x\n---\nThe body.\n");
        let json = read_validate_json(SourceFormat::Markdown, &file, "valid_markdown", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["frontmatter"]["name"], "x");
        assert_eq!(value["body"], "The body.\n");
        fs::remove_dir_all(&dir).ok();
    }

    // -- read_validate_json: failures --

    #[test]
    fn schema_violation_is_educational() {
        let dir = temp_dir("schema_violation");
        write_schema(&dir, "schema_violation", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "data.toml", "name = 7\n");
        let err = read_validate_json(SourceFormat::Toml, &file, "schema_violation", dir_str(&dir)).unwrap_err();
        match err {
            ReaderError::ValidationFailed(msg) => {
                assert!(msg.starts_with("schema_violation validation failed"), "{msg}");
                assert!(msg.contains("type_mismatch"), "{msg}");
            }
            other => panic!("Expected ValidationFailed, got: {:?}", other),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn schema_may_refer_to_a_sibling_schema_file() {
        let dir = temp_dir("sibling_ref");
        write_schema(&dir, "sibling_part", r#"{"type": "object", "required": ["x"], "properties": {"x": {"type": "integer"}}}"#);
        let whole = r#"{"type": "object", "required": ["part"],
            "properties": {"part": {"$ref": "sibling_part.schema.json"}}}"#;
        write_schema(&dir, "sibling_whole", whole);

        let good = write_data(&dir, "good.json", r#"{"part": {"x": 3}}"#);
        let json = read_validate_json(SourceFormat::Json, &good, "sibling_whole", dir_str(&dir)).unwrap();
        assert!(json.contains("\"x\""));

        let bad = write_data(&dir, "bad.json", r#"{"part": {"x": "three"}}"#);
        let err = read_validate_json(SourceFormat::Json, &bad, "sibling_whole", dir_str(&dir)).unwrap_err();
        assert_eq!(err.error_type(), "validation_error");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reference_to_a_missing_sibling_schema_is_a_schema_error() {
        let dir = temp_dir("sibling_missing");
        let whole = r#"{"type": "object", "properties": {"part": {"$ref": "not_there.schema.json"}}}"#;
        write_schema(&dir, "sibling_missing", whole);
        let file = write_data(&dir, "data.json", r#"{"part": {"x": 3}}"#);
        let err = read_validate_json(SourceFormat::Json, &file, "sibling_missing", dir_str(&dir)).unwrap_err();
        assert_eq!(err.error_type(), "schema_error");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_schema_that_gives_a_key_twice_is_refused_and_named() {
        let dir = temp_dir("schema_key_twice");
        let doubled = "{\"type\": \"string\",\n \"minLength\": 20,\n \"minLength\": 5}";
        let itself = write_schema(&dir, "doubled_itself", doubled);
        let part = write_schema(&dir, "doubled_part", doubled);
        // The part is reached through one more schema file between.
        write_schema(&dir, "between", r#"{"properties": {"code": {"$ref": "doubled_part.schema.json"}}}"#);
        write_schema(&dir, "doubled_beneath", r#"{"properties": {"inner": {"$ref": "between.schema.json"}}}"#);
        for (schema, data, at_fault) in [
            ("doubled_itself", r#""sixsix""#, &itself),
            ("doubled_beneath", r#"{"inner": {"code": "sixsix"}}"#, &part),
        ] {
            let file = write_data(&dir, "data.json", data);
            let error = read_validate_json(SourceFormat::Json, &file, schema, dir_str(&dir)).unwrap_err();
            let message = error.to_string();
            assert_eq!(error.error_type(), "schema_error", "{message}");
            assert!(message.starts_with(&format!("Schema '{at_fault}' gives the key 'minLength' twice: at line 2, ")), "{message}");
            assert!(message.contains("again at line 3, "), "{message}");
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_schema_file() {
        let dir = temp_dir("missing_schema");
        let file = write_data(&dir, "data.toml", "name = \"x\"\n");
        let err = read_validate_json(SourceFormat::Toml, &file, "missing", dir_str(&dir)).unwrap_err();
        match err {
            ReaderError::SchemaReadFailed { path, .. } => assert!(path.ends_with("missing.schema.json")),
            other => panic!("Expected SchemaReadFailed, got: {:?}", other),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn schema_not_json() {
        let dir = temp_dir("schema_not_json");
        write_schema(&dir, "schema_not_json", "not json at all");
        let file = write_data(&dir, "data.toml", "name = \"x\"\n");
        let err = read_validate_json(SourceFormat::Toml, &file, "schema_not_json", dir_str(&dir)).unwrap_err();
        assert!(matches!(err, ReaderError::SchemaNotJson { .. }), "{:?}", err);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn schema_not_json_schema() {
        let dir = temp_dir("schema_bad");
        write_schema(&dir, "schema_bad", r#"{"type": 42}"#);
        let file = write_data(&dir, "data.toml", "name = \"x\"\n");
        let err = read_validate_json(SourceFormat::Toml, &file, "schema_bad", dir_str(&dir)).unwrap_err();
        assert!(matches!(err, ReaderError::SchemaCompileFailed { .. }), "{:?}", err);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bad_format_parse() {
        let dir = temp_dir("bad_parse");
        write_schema(&dir, "bad_parse", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "data.toml", "name = \"unterminated\n");
        let err = read_validate_json(SourceFormat::Toml, &file, "bad_parse", dir_str(&dir)).unwrap_err();
        match err {
            ReaderError::ParseFailed { format, .. } => assert_eq!(format, "TOML"),
            other => panic!("Expected ParseFailed, got: {:?}", other),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_key_given_twice_is_refused_with_both_places_in_every_format_read() {
        let dir = temp_dir("key_twice");
        write_schema(&dir, "key_twice", "{}");
        for (format, name, body, lines) in [
            (SourceFormat::Yaml, "data.yaml", "a:\n  k: 1\n  k: 2\n", ("line 2", "line 3")),
            (SourceFormat::Json, "data.json", "{\"a\": {\n\"k\": 1,\n\"k\": 2}}", ("line 2", "line 3")),
            (SourceFormat::Markdown, "data.md", "---\na:\n  k: 1\n  k: 2\n---\nbody\n", ("line 3", "line 4")),
        ] {
            let file = write_data(&dir, name, body);
            let error = read_validate_json(format, &file, "key_twice", dir_str(&dir)).unwrap_err();
            let message = error.to_string();
            assert_eq!(error.error_type(), "parse_error", "{message}");
            assert!(message.contains(&format!("'{file}' gives the key 'a.k' twice: at {}, ", lines.0)), "{message}");
            assert!(message.contains(&format!("again at {}, ", lines.1)), "{message}");
        }
        // TOML's own parser refuses the key.
        let file = write_data(&dir, "data.toml", "k = 1\nk = 2\n");
        let error = read_validate_json(SourceFormat::Toml, &file, "key_twice", dir_str(&dir)).unwrap_err();
        assert!(matches!(error, ReaderError::ParseFailed { .. }), "{error:?}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_merge_key_is_refused_with_its_place_in_the_file() {
        let dir = temp_dir("merge_key");
        write_schema(&dir, "merge_key", "{}");
        for (format, name, body, place) in [
            (SourceFormat::Yaml, "data.yaml", "base: &b {k: 1}\nother:\n  <<: *b\n", "line 3, column 3"),
            (SourceFormat::Markdown, "data.md", "---\nbase: &b {k: 1}\nother:\n  <<: *b\n---\n", "line 4, column 3"),
        ] {
            let file = write_data(&dir, name, body);
            let error = read_validate_json(format, &file, "merge_key", dir_str(&dir)).unwrap_err();
            let message = error.to_string();
            assert_eq!(error.error_type(), "parse_error", "{message}");
            assert!(message.starts_with(&format!("'{file}' holds a YAML merge key, '<<', at {place}. ")), "{message}");
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_data_file() {
        let dir = temp_dir("missing_data");
        write_schema(&dir, "missing_data", NAME_AGE_SCHEMA);
        let err = read_validate_json(
            SourceFormat::Toml,
            "/absolutely/does/not/exist.toml",
            "missing_data",
            dir_str(&dir),
        )
        .unwrap_err();
        match err {
            ReaderError::ReadFailed { path, .. } => assert_eq!(path, "/absolutely/does/not/exist.toml"),
            other => panic!("Expected ReadFailed, got: {:?}", other),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cache_reuse_survives_schema_file_deletion() {
        // Proves the compiled validator is reused: delete the schema file after the
        // first call; the second call against the same name/dir still validates.
        let dir = temp_dir("cache_reuse");
        let schema_path = write_schema(&dir, "cache_reuse", NAME_AGE_SCHEMA);
        let first = write_data(&dir, "first.toml", "name = \"a\"\n");
        read_validate_json(SourceFormat::Toml, &first, "cache_reuse", dir_str(&dir)).unwrap();

        fs::remove_file(&schema_path).unwrap();

        let second = write_data(&dir, "second.toml", "name = \"b\"\n");
        let json = read_validate_json(SourceFormat::Toml, &second, "cache_reuse", dir_str(&dir)).unwrap();
        assert!(json.contains("\"b\""));
        fs::remove_dir_all(&dir).ok();
    }

    // -- tomlx --

    #[test]
    fn tomlx_json_returns_data_only() {
        let dir = temp_dir("tomlx_data");
        let file = write_data(&dir, "config.tomlx", "\n[ttl]  # target=seconds\nsession = 15  # unit=minutes\n");
        let json = read_tomlx_json(&file).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["ttl"]["session"], 900);
        assert!(value.get("schema").is_none(), "{json}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tomlx_json_schema_returns_data_and_schema_object() {
        let dir = temp_dir("tomlx_schema");
        let file = write_data(&dir, "config.tomlx", "\n[features]  # type=bool\ndark_mode = true\n");
        let json = read_tomlx_json_schema(&file).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["data"]["features"]["dark_mode"], true);
        assert_eq!(value["schema"]["type"], "object");
        assert!(value["schema"]["properties"].is_object(), "{json}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tomlx_json_schema_without_annotations_errors() {
        let dir = temp_dir("tomlx_no_schema");
        let file = write_data(&dir, "plain.tomlx", "\n[metadata]\nname = \"test\"\n");
        let err = read_tomlx_json_schema(&file).unwrap_err();
        assert!(matches!(err, ReaderError::TomlxNoSchema { .. }), "{:?}", err);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tomlx_validate_json_validates_converted_values() {
        // The schema sees seconds: 15 minutes arrives as 900, which a 600-second
        // minimum accepts and the raw 15 would not.
        let dir = temp_dir("tomlx_validate_valid");
        let schema = r#"{"type": "object", "required": ["ttl"],
            "properties": {"ttl": {"type": "object", "required": ["session"],
                "properties": {"session": {"type": "integer", "minimum": 600}}}}}"#;
        write_schema(&dir, "tomlx_validate_valid", schema);
        let file = write_data(&dir, "config.tomlx", "\n[ttl]  # target=seconds\nsession = 15  # unit=minutes\n");
        let json = read_tomlx_validate_json(&file, "tomlx_validate_valid", dir_str(&dir)).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["ttl"]["session"], 900);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tomlx_validate_json_missing_required_field_is_validation_error() {
        let dir = temp_dir("tomlx_validate_missing");
        write_schema(&dir, "tomlx_validate_missing", NAME_AGE_SCHEMA);
        let file = write_data(&dir, "config.tomlx", "age = 3\n");
        let err = read_tomlx_validate_json(&file, "tomlx_validate_missing", dir_str(&dir)).unwrap_err();
        assert_eq!(err.error_type(), "validation_error");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tomlx_parse_error_maps() {
        let dir = temp_dir("tomlx_bad");
        let file = write_data(&dir, "bad.tomlx", "name = \"unterminated\n");
        let err = read_tomlx_json(&file).unwrap_err();
        match err {
            ReaderError::ParseFailed { format, .. } => assert_eq!(format, "TOMLX"),
            other => panic!("Expected ParseFailed, got: {:?}", other),
        }
        fs::remove_dir_all(&dir).ok();
    }
}
