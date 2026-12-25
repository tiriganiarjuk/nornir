//! Filesystem path verification.
//!
//! Composes `path_core` extraction with filesystem existence checks.
//! This is the only impure function in core/capability (filesystem access).

use std::path::Path;

use error_core::{NornirError, PathError, PathField};

/// Verify that every field the schema marks as a path that must exist names one
/// that does. The path must be absolute: a relative one has no base here to be
/// looked up from, so it counts as missing.
///
/// Returns `Ok(())` if all paths exist; `NornirError::Path` — the `path_error`
/// class — naming every missing one if any are missing.
pub fn verify_paths(schema_json: &str, data_json: &str) -> Result<(), NornirError> {
    let fields = path_core::extract_path_fields(schema_json, data_json)?;

    let missing: Vec<PathField> = fields
        .into_iter()
        .filter(|f| !is_existing_absolute(Path::new(&f.value)))
        .collect();

    if missing.is_empty() {
        Ok(())
    } else {
        Err(NornirError::Path(PathError { missing }))
    }
}

fn is_existing_absolute(path: &Path) -> bool {
    path.is_absolute() && path.exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The schema Draupnir compiles from Verdandi, as the gates embed it: the marker
    /// this crate looks for is the one the real schemas carry.
    #[test]
    fn the_real_paths_resolved_schema_marks_the_workspace() {
        let schema = schemas_embedded::PATHS_RESOLVED.schema_json();
        let naming = |path: &str| format!(r#"{{"security": {{"security_paths": {{"paths_workspace": "{path}"}}}}}}"#);

        let error = verify_paths(schema, &naming("/absolutely/does/not/exist")).unwrap_err();
        assert!(error.to_string().contains("/absolutely/does/not/exist"));
        assert!(verify_paths(schema, &naming("/")).is_ok());
    }

    #[test]
    fn a_relative_path_counts_as_missing() {
        let schema = r#"{"properties": {"path": {"type": "string", "format": "exists"}}}"#;
        assert!(verify_paths(schema, r#"{"path": "."}"#).is_err());
    }

    #[test]
    fn test_verify_paths_all_exist() {
        let dir = std::env::temp_dir().join("nornir_test_verify");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("exists.txt");
        let mut f = std::fs::File::create(&file).unwrap();
        f.write_all(b"test").unwrap();

        let schema = r#"{
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "format": "exists"
                }
            }
        }"#;
        let data = format!(r#"{{"path": "{}"}}"#, file.display());
        let result = verify_paths(schema, &data);
        assert!(result.is_ok());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_verify_paths_missing() {
        let schema = r#"{
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "format": "exists"
                }
            }
        }"#;
        let data = r#"{"path": "/absolutely/does/not/exist/file.txt"}"#;
        let error = verify_paths(schema, data).unwrap_err();
        assert_eq!(error.error_type(), "path_error");
        assert!(error.to_string().contains("/absolutely/does/not/exist/file.txt"));
    }

    #[test]
    fn test_verify_paths_no_path_fields() {
        let schema = r#"{
            "type": "object",
            "properties": {
                "name": {"type": "string"}
            }
        }"#;
        let data = r#"{"name": "test"}"#;
        let result = verify_paths(schema, data);
        assert!(result.is_ok());
    }
}
