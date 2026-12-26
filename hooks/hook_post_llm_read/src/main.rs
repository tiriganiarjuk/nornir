//! PreToolUse hook: dependency context injection for Python file reads.
//!
//! When the main LLM reads a Python file, resolves the symbols the file
//! imports, and what those use, and gives them as additionalContext with the
//! Read. Dependency findings (cycles, plain project imports, names a module
//! does not define) are given with them, so the reader learns what needs
//! fixing; they never block the Read.
//!
//! The text always stays within `CONTEXT_LIMIT`. What is nearest the file comes
//! first and fullest, and whatever is not shown whole is marked, named or counted:
//!
//!   tiers    — what the file depends on, by how near it is
//!   fit      — which form each definition is shown in, within the limit
//!   present  — the text itself
//!
//! Always allows — the Read proceeds normally.
//!
//! Control:
//!   DEP_RESOLVE_DISABLE.lock — disable injection (lock file in control dir)
//!
//! Usage (in ~/.claude/settings.json under PreToolUse):
//!     hook_post_llm_read

mod fit;
mod present;
mod tiers;

use std::path::Path;
use std::process::ExitCode;

use dep_resolve_core::resolve::Target;
use hook_decision_core::HookDecision;
use hook_io::{HookInput, WhenUndecided};

/// The longest text the hook gives, as `fit::text_length` measures it.
///
/// Claude Code caps each hook's additionalContext at 10,000 characters
/// (https://code.claude.com/docs/en/hooks). A longer one is saved to a file and
/// the reader gets a preview of its first 2,000. Claude Code 2.1.358 passes
/// 10,000 UTF-16 units and saves 10,001. This stays 500 below.
const CONTEXT_LIMIT: usize = 9_500;

fn main() -> ExitCode {
    hook_io::run_pre_hook(WhenUndecided::Allow, decide)
}

fn decide(input: &HookInput) -> HookDecision {
    match resolve_context(input) {
        Some(context) => HookDecision::AllowWithContext { context },
        None => HookDecision::Allow,
    }
}

fn resolve_context(input: &HookInput) -> Option<String> {
    if is_disabled() {
        return None;
    }

    let file_path = input.file_path()?;
    if !file_path.ends_with(".py") {
        return None;
    }
    if !Path::new(file_path).is_file() {
        return None;
    }

    let project_root = detect_project_root(Path::new(file_path))?
        .to_string_lossy()
        .to_string();
    let source = std::fs::read(file_path).ok()?;

    let target = Target { file_path, source: &source, project_root: &project_root };
    let tiers = tiers::gather_tiers(&target, |path| std::fs::read(path).ok()).ok()?;
    if tiers.is_empty() {
        return None;
    }
    Some(present::context_text(&tiers, &fit::fit(&tiers, CONTEXT_LIMIT)))
}

fn detect_project_root(start: &Path) -> Option<std::path::PathBuf> {
    let mut current = start.parent()?;
    loop {
        if current.join("pyproject.toml").exists() {
            return Some(current.to_path_buf());
        }
        if current.join("setup.py").exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

fn is_disabled() -> bool {
    let lock_path = write_engine::ai_home().join("control/DEP_RESOLVE_DISABLE.lock");
    lock_path.exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(tool_input: serde_json::Value) -> HookInput {
        HookInput::for_tool("Read", tool_input)
    }

    #[test]
    fn non_python_allows_silently() {
        let input = read(serde_json::json!({ "file_path": "/tmp/test.rs" }));
        assert!(matches!(decide(&input), HookDecision::Allow));
    }

    #[test]
    fn missing_file_allows_silently() {
        let input = read(serde_json::json!({ "file_path": "/nonexistent/path/file.py" }));
        assert!(matches!(decide(&input), HookDecision::Allow));
    }

    #[test]
    fn no_file_path_allows_silently() {
        assert!(matches!(decide(&read(serde_json::json!({}))), HookDecision::Allow));
    }
}
