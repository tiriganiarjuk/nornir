mod assembly;
mod library;
mod model;
mod permissions;
mod profiles;
mod resume;
mod tui;

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process;

use clap::Parser;

use model::{AppState, TuiOutcome};

#[derive(Parser)]
#[command(
    name = "cc_launch",
    about = "TUI launcher for Claude Code with composable prompt library"
)]
struct Cli {
    /// Update system prompt for an existing session (no launch)
    #[arg(long)]
    update: bool,

    /// Target session ID (with --update)
    #[arg(long, requires = "update")]
    session: Option<String>,

    /// Target workspace path (with --update); resolves to latest session
    #[arg(long, requires = "update")]
    workspace: Option<PathBuf>,

    /// Phase 1 of the shell-integrated launch: run the TUI, assemble the
    /// prompt, write the launch spec — but do NOT launch. Exit 0 means a spec
    /// is ready; the shell function then cds to the workspace and runs --go.
    #[arg(long, conflicts_with_all = ["go", "spec_workspace"])]
    pick: bool,

    /// Phase 2: consume the launch spec and exec claude in the current
    /// directory (the shell has already cd'd to the workspace).
    #[arg(long, conflicts_with_all = ["pick", "spec_workspace"])]
    go: bool,

    /// Print the workspace path from the pending launch spec (for the shell
    /// function's cd step). Prints nothing if the spec has no workspace.
    #[arg(long, conflicts_with_all = ["pick", "go"])]
    spec_workspace: bool,

    /// Resume a session cc_launch started, with its persona's grant: the session
    /// given, or the latest of the workspace the current directory is in. Refused
    /// unless the session's stored prompt, its directory, the registry and its
    /// workspace profile all agree.
    #[arg(long, num_args = 0..=1, value_name = "SESSION_ID",
          conflicts_with_all = ["update", "pick", "go", "spec_workspace"])]
    resume: Option<Option<String>>,

    /// Flags passed through to claude (e.g., --continue, --resume)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    claude_args: Vec<String>,
}

/// How a run that did not fail ended.
enum Finished {
    /// The work asked for is done.
    Done,
    /// `--pick` ended with nothing to launch: the TUI was quit, or an update
    /// completed. The shell function stops silently on any nonzero exit.
    NothingToLaunch,
}

impl Finished {
    fn exit_code(&self) -> i32 {
        match self {
            Finished::Done => 0,
            Finished::NothingToLaunch => 3,
        }
    }
}

fn main() {
    let arguments = Cli::parse();
    match run(arguments) {
        Ok(finished) => process::exit(finished.exit_code()),
        Err(error) => {
            eprintln!("cc_launch: {error}");
            process::exit(1);
        }
    }
}

fn run(arguments: Cli) -> Result<Finished, String> {
    // Spec-only modes need no library scan and no TUI.
    if arguments.spec_workspace {
        return print_spec_workspace().map(|()| Finished::Done);
    }
    if arguments.go {
        return exec_from_spec().map(|()| Finished::Done);
    }

    let ai_home = write_engine::ai_home();
    let library_path = ai_home.join("control/library");
    let profiles_path = ai_home.join("control/cc_launch_profiles.toml");

    if let Some(session) = &arguments.resume {
        return resume_session(session.as_deref(), &ai_home, &profiles_path, &arguments.claude_args)
            .map(|()| Finished::Done);
    }

    let update_mode = arguments.update;
    let update_session = arguments.session;
    let update_workspace = arguments.workspace;
    let pick_mode = arguments.pick;

    let library = library::scan_library(&library_path)?;
    let workspace_profiles = profiles::load_profiles(&profiles_path)?;
    // Where the launcher was invoked. With no profile selected this IS the
    // workspace — without it, "Auto" resolves to no directory at all and every
    // path-dependent behaviour silently no-ops.
    let launch_directory = std::env::current_dir()
        .map_err(|error| format!("get current directory: {error}"))?;

    let mut state = AppState::new(
        library,
        workspace_profiles,
        arguments.claude_args,
        update_mode,
        launch_directory,
    );

    match tui::run_tui(&mut state)? {
        TuiOutcome::Launch => {
            if update_mode {
                run_update(&state, &update_session, &update_workspace)?;
                // In pick mode an update leaves nothing to launch.
                Ok(if pick_mode { Finished::NothingToLaunch } else { Finished::Done })
            } else {
                let prompt_path = assembly::write_prompt_file(&state)?;
                if pick_mode {
                    assembly::write_launch_spec(&state, &prompt_path)?;
                    Ok(Finished::Done) // exit 0: spec ready — shell cds, then runs --go
                } else {
                    exec_claude(&prompt_path, &state).map(|()| Finished::Done)
                }
            }
        }
        TuiOutcome::Quit => {
            if pick_mode {
                assembly::discard_launch_spec();
                return Ok(Finished::NothingToLaunch);
            }
            Ok(Finished::Done)
        }
    }
}

/// Print the workspace path from the pending spec (shell cd step).
/// Prints nothing (still exit 0) when no workspace was selected.
fn print_spec_workspace() -> Result<(), String> {
    let spec_path = assembly::launch_spec_path();
    let raw = std::fs::read_to_string(&spec_path)
        .map_err(|_| "no launch spec found — run `cc_launch --pick` first".to_string())?;
    let table: toml::Table = raw.parse().map_err(|e| format!("parse launch spec: {e}"))?;
    if let Some(workspace) = table.get("workspace_path").and_then(|value| value.as_str()) {
        println!("{workspace}");
    }
    Ok(())
}

/// Consume the launch spec and exec claude in the current directory.
fn exec_from_spec() -> Result<(), String> {
    let spec = assembly::consume_launch_spec()?;

    // Persona-bound permission grant (see permissions.rs).
    if let Some(persona_id) = &spec.persona_id {
        if let Some(allow_paths) = permissions::allow_paths_for_persona(persona_id) {
            std::env::set_var("HOOK_LLM_ALLOW_PATHS", allow_paths);
        }
    }

    let mut command = std::process::Command::new("claude");
    command
        .arg("--system-prompt-file")
        .arg(&spec.prompt_path)
        .args(&spec.claude_args);

    // The shell has already cd'd; set current_dir anyway so a bare `--go`
    // (run without the shell function) still lands in the right place.
    if let Some(workspace_path) = &spec.workspace_path {
        if workspace_path.is_dir() {
            command.current_dir(workspace_path);
        }
    }

    let error = command.exec();
    Err(format!("exec claude: {error}"))
}

fn run_update(
    state: &AppState,
    session_arg: &Option<String>,
    workspace_arg: &Option<PathBuf>,
) -> Result<(), String> {
    // Resolve workspace name and session ID
    let (workspace_name, session_id) = resolve_update_target(session_arg, workspace_arg)?;

    let target = assembly::write_update_file(state, &session_id, &workspace_name)?;
    eprintln!("Updated: {}", target.display());
    eprintln!("Session: {session_id}");
    eprintln!("Workspace: {workspace_name}");
    eprintln!("Next compact/resume will inject the new prompt.");
    Ok(())
}

/// Resolve the target session for --update.
/// Three modes:
///   --session <id>        → look up workspace from session
///   --workspace <path>    → resolve workspace name, find latest session
///   (neither)             → use cwd to resolve workspace, find latest session
fn resolve_update_target(
    session_arg: &Option<String>,
    workspace_arg: &Option<PathBuf>,
) -> Result<(String, String), String> {
    if let Some(session_id) = session_arg {
        // Explicit session — look up its workspace
        let workspace_name = workspace_registry::workspace_from_session(session_id)?
            .ok_or_else(|| format!("No workspace found for session: {session_id}"))?;
        return Ok((workspace_name, session_id.clone()));
    }

    // Resolve workspace name from --workspace path or cwd
    let resolve_path = match workspace_arg {
        Some(path) => path.to_string_lossy().to_string(),
        None => std::env::current_dir()
            .map_err(|e| format!("get cwd: {e}"))?
            .to_string_lossy()
            .to_string(),
    };

    let workspace_name = workspace_registry::resolve_workspace_from_path(&resolve_path)?
        .ok_or_else(|| format!("No registered workspace for path: {resolve_path}"))?;

    let session_id = workspace_registry::latest_session_for_workspace(&workspace_name)?
        .ok_or_else(|| format!("No sessions found for workspace: {workspace_name}"))?;

    Ok((workspace_name, session_id))
}

/// `--resume`: check the session's four records agree, then exec `claude --resume`
/// with the persona's grant. The SessionStart hook reloads the stored prompt.
fn resume_session(
    session: Option<&str>,
    ai_home: &Path,
    profiles_path: &Path,
    claude_args: &[String],
) -> Result<(), String> {
    let resume_directory = std::env::current_dir().map_err(|error| format!("get current directory: {error}"))?;
    let session_id = match session {
        Some(given) => given.to_string(),
        None => latest_session_here(&resume_directory)?,
    };
    let profiles = profiles::load_profiles(profiles_path)?;
    let workspaces_root = ai_home.join("control/workspaces");
    let records = resume::gather_records(&session_id, &workspaces_root, &profiles, &resume_directory)?;
    let agreed = match resume::agreed_resume(&records) {
        Ok(agreed) => agreed,
        Err(refusal) => {
            resume::alert_refused_resume(&refusal);
            return Err(format!("resume refused — {refusal}"));
        }
    };

    if let Some(allow_paths) = permissions::allow_paths_for_persona(&agreed.persona) {
        std::env::set_var("HOOK_LLM_ALLOW_PATHS", allow_paths);
    }
    let error = std::process::Command::new("claude")
        .arg("--resume")
        .arg(&session_id)
        .args(claude_args)
        .current_dir(&agreed.workspace_path)
        .exec();
    Err(format!("exec claude: {error}"))
}

/// The latest session of the workspace a directory lies in.
fn latest_session_here(directory: &Path) -> Result<String, String> {
    let workspace = workspace_registry::resolve_workspace_from_path(&directory.to_string_lossy())?
        .ok_or_else(|| format!("no registered workspace for {}", directory.display()))?;
    workspace_registry::latest_session_for_workspace(&workspace)?
        .ok_or_else(|| format!("no session recorded for workspace {workspace}"))
}

fn exec_claude(prompt_path: &Path, state: &AppState) -> Result<(), String> {
    // Set the hook exemption env var if the selected persona carries a permission
    // (persona-bound: Tyr always, everyone else never — see permissions.rs)
    if let Some(allow_paths) = assembly::build_allow_paths(state) {
        std::env::set_var("HOOK_LLM_ALLOW_PATHS", allow_paths);
    }

    let mut command = std::process::Command::new("claude");
    command
        .arg("--system-prompt-file")
        .arg(prompt_path)
        .args(&state.passthrough_flags);

    // cd to the workspace before launching (the selected profile's path, or the
    // directory cc_launch was invoked from)
    let workspace_path = state.workspace_path();
    if workspace_path.is_dir() {
        command.current_dir(workspace_path);
    }

    // exec replaces this process — only returns on error
    let error = command.exec();
    Err(format!("exec claude: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_takes_a_session_or_none() {
        let given = Cli::try_parse_from(["cc_launch", "--resume", "cb6dddb9"]).unwrap();
        assert_eq!(given.resume, Some(Some("cb6dddb9".to_string())));
        let latest = Cli::try_parse_from(["cc_launch", "--resume"]).unwrap();
        assert_eq!(latest.resume, Some(None));
        let none = Cli::try_parse_from(["cc_launch"]).unwrap();
        assert_eq!(none.resume, None);
    }

    #[test]
    fn resume_passes_further_flags_through_to_claude() {
        let parsed = Cli::try_parse_from(["cc_launch", "--resume", "cb6dddb9", "--", "--verbose"]).unwrap();
        assert_eq!(parsed.claude_args, vec!["--verbose".to_string()]);
    }

    #[test]
    fn resume_is_refused_with_another_mode() {
        for other in ["--update", "--pick", "--go", "--spec-workspace"] {
            assert!(Cli::try_parse_from(["cc_launch", "--resume", other]).is_err(), "{other}");
        }
    }
}
