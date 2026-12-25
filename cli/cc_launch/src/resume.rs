//! Resume a session that cc_launch started, with the grant its persona carries.
//!
//! A bare `claude --resume` gets the session's stored prompt back (the SessionStart
//! hook reloads it) but not the persona's hook exemption, which only cc_launch sets.
//! `cc_launch --resume` restores it — and only for a session whose records agree:
//!
//!   the stored prompt's tag      `persona="…" workspace="…"`
//!   the directory it is stored in `control/workspaces/<workspace>/<id>/`
//!   the registry                 session → workspace, written when the session began
//!   the profile                  the workspace's profile: its persona and its path
//!
//! and only when resumed from that profile's path. Every record is required; any
//! disagreement refuses the resume and raises an alert, since a session that edits
//! its own records to look like another persona is what this guards against.

use std::path::{Path, PathBuf};

/// What the four records say about one session, and where it is being resumed from.
#[derive(Debug, Clone, Default)]
pub struct SessionRecords {
    pub session_id: String,
    pub prompt_persona: Option<String>,
    pub prompt_workspace: Option<String>,
    pub directory_workspace: Option<String>,
    pub registry_workspace: Option<String>,
    /// The persona and path of the profile named for the workspace.
    pub profile: Option<(String, PathBuf)>,
    pub resume_directory: PathBuf,
}

/// A resume the records agree on: the persona to grant for, and where to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgreedResume {
    pub persona: String,
    pub workspace_path: PathBuf,
}

/// Whether the records agree; the first disagreement, named, when they do not.
pub fn agreed_resume(records: &SessionRecords) -> Result<AgreedResume, String> {
    let session = &records.session_id;
    let missing = |record: &str| format!("session {session}: the {record} record is missing");
    let persona = records.prompt_persona.as_deref().ok_or_else(|| missing("prompt persona"))?;
    let workspace = records.prompt_workspace.as_deref().ok_or_else(|| missing("prompt workspace"))?;
    let directory = records.directory_workspace.as_deref().ok_or_else(|| missing("directory"))?;
    let registry = records.registry_workspace.as_deref().ok_or_else(|| missing("registry"))?;
    let (profile_persona, profile_path) = records.profile.as_ref().ok_or_else(|| missing("profile"))?;

    let disagree = |record: &str, says: &str| {
        format!("session {session}: the {record} says '{says}', the stored prompt says workspace '{workspace}', persona '{persona}'")
    };
    if directory != workspace {
        return Err(disagree("directory", directory));
    }
    if registry != workspace {
        return Err(disagree("registry", registry));
    }
    if profile_persona != persona {
        return Err(disagree("profile", profile_persona));
    }
    if !is_at_or_under(&records.resume_directory, profile_path) {
        return Err(format!(
            "session {session}: resumed from {}, outside its workspace {}",
            records.resume_directory.display(),
            profile_path.display()
        ));
    }
    Ok(AgreedResume { persona: persona.to_string(), workspace_path: profile_path.to_path_buf() })
}

/// The value of one attribute in a prompt's opening tag: `persona` of
/// `<prompt version="1" persona="tyr" …>`. None for a line that is not a prompt tag.
pub fn tag_attribute(opening_line: &str, attribute: &str) -> Option<String> {
    let inside = opening_line.trim().strip_prefix("<prompt ")?;
    let marker = format!(" {attribute}=\"");
    let start = format!(" {inside}").find(&marker)? + marker.len() - 1;
    let value = &inside[start..];
    Some(value[..value.find('"')?].to_string())
}

/// The workspaces whose control directory holds a directory for this session.
fn workspaces_holding_session(workspaces_root: &Path, session_id: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(workspaces_root) else { return Vec::new() };
    let mut holding: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().join(session_id).is_dir())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    holding.sort();
    holding
}

/// What the stored prompt's opening tag says, read from the directory it is stored in.
fn prompt_tag(workspaces_root: &Path, workspace: &str, session_id: &str) -> (Option<String>, Option<String>) {
    let prompt = workspaces_root.join(workspace).join(session_id).join("SYSTEM_PROMPT.xml");
    let text = std::fs::read_to_string(prompt).unwrap_or_default();
    let opening = text.lines().find(|line| line.trim_start().starts_with("<prompt ")).unwrap_or("");
    (tag_attribute(opening, "persona"), tag_attribute(opening, "workspace"))
}

/// Gather the four records of a session, as they stand on disk.
pub fn gather_records(
    session_id: &str,
    workspaces_root: &Path,
    profiles: &[crate::model::WorkspaceProfile],
    resume_directory: &Path,
) -> Result<SessionRecords, String> {
    let holding = workspaces_holding_session(workspaces_root, session_id);
    let directory_workspace = match holding.as_slice() {
        [] => None,
        [only] => Some(only.to_string()),
        several => return Err(format!("session {session_id}: stored under several workspaces: {}", several.join(", "))),
    };
    let (prompt_persona, prompt_workspace) = match &directory_workspace {
        Some(workspace) => prompt_tag(workspaces_root, workspace, session_id),
        None => (None, None),
    };
    let registry_workspace = workspace_registry::workspace_from_session(session_id)?;
    let named_for = prompt_workspace.as_deref().or(registry_workspace.as_deref());
    let profile = profiles
        .iter()
        .find(|profile| Some(profile.name.as_str()) == named_for)
        .map(|profile| (profile.persona.to_string(), profile.path.to_path_buf()));
    Ok(SessionRecords {
        session_id: session_id.to_string(),
        prompt_persona,
        prompt_workspace,
        directory_workspace,
        registry_workspace,
        profile,
        resume_directory: resume_directory.to_path_buf(),
    })
}

/// Raise a high-priority alert for a refused resume: its records disagree.
pub fn alert_refused_resume(refusal: &str) {
    let alert = datagram_io::Datagram {
        timestamp: datagram_io::now(),
        source: "cc_launch".into(),
        kind: datagram_io::DatagramKind::Alert,
        classifier: None,
        priority: datagram_io::Priority::High,
        workspace: datagram_io::workspace_name(),
        detail: Some(format!("resume refused: {refusal}")),
        speech: Some("WARNING: a session resume was refused — its records disagree.".to_string()),
        payload: None,
    };
    datagram_io::emit(&alert);
}

/// Whether `directory` is `root` or lies under it.
fn is_at_or_under(directory: &Path, root: &Path) -> bool {
    directory.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYR_PATH: &str = "/Users/johnny/ai/spaces/tyr";

    fn agreeing() -> SessionRecords {
        SessionRecords {
            session_id: "cb6dddb9".to_string(),
            prompt_persona: Some("tyr".to_string()),
            prompt_workspace: Some("tyr".to_string()),
            directory_workspace: Some("tyr".to_string()),
            registry_workspace: Some("tyr".to_string()),
            profile: Some(("tyr".to_string(), PathBuf::from(TYR_PATH))),
            resume_directory: PathBuf::from(TYR_PATH),
        }
    }

    #[test]
    fn a_session_whose_records_agree_resumes_as_its_persona() {
        assert_eq!(
            agreed_resume(&agreeing()),
            Ok(AgreedResume { persona: "tyr".to_string(), workspace_path: PathBuf::from(TYR_PATH) })
        );
    }

    #[test]
    fn resuming_from_inside_the_workspace_is_from_its_path() {
        let records = SessionRecords { resume_directory: PathBuf::from(format!("{TYR_PATH}/gleipnir")), ..agreeing() };
        assert!(agreed_resume(&records).is_ok());
    }

    #[test]
    fn a_prompt_rewritten_to_another_persona_is_refused() {
        // The move this guards against: a session edits its stored prompt to look like Tyr.
        let records = SessionRecords {
            prompt_persona: Some("tyr".to_string()),
            prompt_workspace: Some("tyr".to_string()),
            directory_workspace: Some("kvasir".to_string()),
            registry_workspace: Some("kvasir".to_string()),
            profile: Some(("kvasir".to_string(), PathBuf::from("/Users/johnny/ai/spaces/kvasir"))),
            resume_directory: PathBuf::from("/Users/johnny/ai/spaces/kvasir"),
            ..agreeing()
        };
        assert!(agreed_resume(&records).is_err());
    }

    #[test]
    fn each_record_that_disagrees_refuses_the_resume_and_is_named() {
        let cases: [(&str, SessionRecords); 6] = [
            ("persona", SessionRecords { prompt_persona: Some("kvasir".to_string()), ..agreeing() }),
            ("prompt", SessionRecords { prompt_workspace: Some("kvasir".to_string()), ..agreeing() }),
            ("directory", SessionRecords { directory_workspace: Some("kvasir".to_string()), ..agreeing() }),
            ("registry", SessionRecords { registry_workspace: Some("kvasir".to_string()), ..agreeing() }),
            ("profile", SessionRecords { profile: Some(("kvasir".to_string(), PathBuf::from(TYR_PATH))), ..agreeing() }),
            ("resumed from", SessionRecords { resume_directory: PathBuf::from("/Users/johnny/ai/spaces/kvasir"), ..agreeing() }),
        ];
        for (named, records) in cases {
            let refusal = agreed_resume(&records).expect_err(named);
            assert!(refusal.contains(named), "{named}: {refusal}");
        }
    }

    #[test]
    fn each_missing_record_refuses_the_resume() {
        for records in [
            SessionRecords { prompt_persona: None, ..agreeing() },
            SessionRecords { prompt_workspace: None, ..agreeing() },
            SessionRecords { directory_workspace: None, ..agreeing() },
            SessionRecords { registry_workspace: None, ..agreeing() },
            SessionRecords { profile: None, ..agreeing() },
        ] {
            assert!(agreed_resume(&records).is_err(), "{records:?}");
        }
    }

    #[test]
    fn the_prompt_tag_is_read_by_attribute() {
        let line = "<prompt version=\"1\" persona=\"tyr\" workspace=\"tyr\" coding=\"true\">";
        assert_eq!(tag_attribute(line, "persona").as_deref(), Some("tyr"));
        assert_eq!(tag_attribute(line, "workspace").as_deref(), Some("tyr"));
        assert_eq!(tag_attribute(line, "missing"), None);
        // `persona` must not match inside another attribute's name.
        assert_eq!(tag_attribute("<prompt xpersona=\"kvasir\" persona=\"tyr\">", "persona").as_deref(), Some("tyr"));
        assert_eq!(tag_attribute("<notprompt persona=\"tyr\">", "persona"), None);
    }
}
