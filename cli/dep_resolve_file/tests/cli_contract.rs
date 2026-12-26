//! The tool as a shell runs it: how far it follows, and when it gives a digest.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

type TestResult = Result<(), Box<dyn Error>>;

/// A project whose `main.py` imports `step_0`, which calls `step_1`, and so on
/// through `step_30`.
fn chain_project(test_name: &str) -> Result<PathBuf, Box<dyn Error>> {
    let root = std::env::temp_dir().join(format!("dep_resolve_file_{test_name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    fs::write(root.join("pyproject.toml"), "[project]\nname = \"chain\"\n")?;
    fs::write(root.join("main.py"), "from chain import step_0\n")?;
    let steps: String = (0..30).map(|step| format!("def step_{step}():\n    return step_{}()\n\n", step + 1)).collect();
    fs::write(root.join("chain.py"), format!("{steps}def step_30():\n    return 1\n"))?;
    Ok(root)
}

fn run(root: &Path, args: &[&str]) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new(env!("CARGO_BIN_EXE_dep_resolve_file")).arg(root.join("main.py")).args(args).output()?)
}

#[test]
fn everything_is_followed_when_no_depth_is_asked_for() -> TestResult {
    let root = chain_project("everything")?;
    let output = run(&root, &[])?;
    fs::remove_dir_all(&root)?;
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8(output.stdout)?.contains("── chain.py::step_30 ──"));
    Ok(())
}

#[test]
fn a_depth_that_cuts_says_so_and_gives_no_digest() -> TestResult {
    let root = chain_project("cut")?;
    let text = run(&root, &["--max-depth", "5"])?;
    let digest = run(&root, &["--max-depth", "5", "--digest"])?;
    fs::remove_dir_all(&root)?;
    assert_eq!(text.status.code(), Some(1));
    assert!(String::from_utf8(text.stdout)?.contains("cut at depth 5"));
    assert_eq!(digest.status.code(), Some(1));
    assert!(digest.stdout.is_empty());
    assert!(String::from_utf8(digest.stderr)?.contains("cut at depth 5"));
    Ok(())
}

#[test]
fn a_depth_that_cuts_nothing_gives_the_digest_of_the_whole() -> TestResult {
    let root = chain_project("cuts_nothing")?;
    let whole = run(&root, &["--digest"])?;
    let limited = run(&root, &["--max-depth", "31", "--digest"])?;
    fs::remove_dir_all(&root)?;
    assert_eq!(limited.status.code(), Some(0));
    assert!(!whole.stdout.is_empty());
    assert_eq!(limited.stdout, whole.stdout);
    Ok(())
}
