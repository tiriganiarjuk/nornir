//! The hook as Claude Code runs it: a Read of a Python file on stdin, and the
//! reply on stdout. Each test has a home directory and a project of its own.

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

type TestResult = Result<(), Box<dyn Error>>;

/// The length above which Claude Code saves a hook's text instead of showing it.
const CLAUDE_CODE_CAP: usize = 10_000;

/// A fresh home directory holding a Python project of these files, unique per test.
fn home_with_project(test_name: &str, files: &[(&str, String)]) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let home = std::env::temp_dir().join(format!("hook_post_llm_read_contract_{test_name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let project = home.join("project");
    fs::create_dir_all(project.join("app"))?;
    fs::write(project.join("pyproject.toml"), "[project]\nname = \"app\"\n")?;
    for (path, content) in files {
        fs::write(project.join(path), content)?;
    }
    Ok((home, project))
}

/// The context the hook gives with a Read of `file`; `None` when it gives none.
fn context_for(home: &Path, file: &Path) -> Result<Option<String>, Box<dyn Error>> {
    let mut hook = Command::new(env!("CARGO_BIN_EXE_hook_post_llm_read"))
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let payload = serde_json::json!({ "tool_name": "Read", "tool_input": { "file_path": file } }).to_string();
    hook.stdin.take().ok_or("the hook has no stdin")?.write_all(payload.as_bytes())?;
    let output = hook.wait_with_output()?;
    assert_eq!(output.status.code(), Some(0));
    if output.stdout.is_empty() {
        return Ok(None);
    }
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    Ok(reply["hookSpecificOutput"]["additionalContext"].as_str().map(ToString::to_string))
}

#[test]
fn the_imports_of_a_file_come_with_it() -> TestResult {
    let (home, project) = home_with_project(
        "small",
        &[
            ("app/main.py", "from app.one import one\n".to_string()),
            ("app/one.py", "def one() -> int:\n    return 1\n".to_string()),
        ],
    )?;
    let context = context_for(&home, &project.join("app/main.py"))?.ok_or("the hook gives context")?;
    fs::remove_dir_all(&home)?;
    assert!(context.contains("def one() -> int:\n    return 1"), "{context}");
    Ok(())
}

#[test]
fn imports_far_too_large_stay_within_the_cap_and_each_is_named() -> TestResult {
    let names: Vec<String> = (0..40).map(|number| format!("step_{number}")).collect();
    let body = "    total = count + 1\n".repeat(60);
    let steps: String = names.iter().map(|name| format!("def {name}(count: int) -> int:\n{body}    return total\n\n")).collect();
    let main = format!("from app.steps import {}\n", names.join(", "));
    let (home, project) = home_with_project("large", &[("app/main.py", main), ("app/steps.py", steps)])?;
    let context = context_for(&home, &project.join("app/main.py"))?.ok_or("the hook gives context")?;
    fs::remove_dir_all(&home)?;
    assert!(context.encode_utf16().count() <= CLAUDE_CODE_CAP);
    for name in &names {
        assert!(context.contains(&format!("app/steps.py::{name} ")), "{name} is not in the text");
    }
    Ok(())
}

#[test]
fn the_lock_file_turns_the_hook_off() -> TestResult {
    let (home, project) = home_with_project(
        "disabled",
        &[
            ("app/main.py", "from app.one import one\n".to_string()),
            ("app/one.py", "def one() -> int:\n    return 1\n".to_string()),
        ],
    )?;
    fs::create_dir_all(home.join("ai/control"))?;
    fs::write(home.join("ai/control/DEP_RESOLVE_DISABLE.lock"), "")?;
    let context = context_for(&home, &project.join("app/main.py"))?;
    fs::remove_dir_all(&home)?;
    assert_eq!(context, None);
    Ok(())
}
