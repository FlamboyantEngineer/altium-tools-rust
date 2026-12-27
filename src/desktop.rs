//! Commands for the desktop scripting system. Only an explicit operation on
//! one saved project or document can be represented. A launcher supplies the
//! private script and reply paths, and waits for the result before proceeding.

use std::path::Path;

/// The lifecycle operations available on an Altium Designer document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open unless already loaded.
    Open,
    /// Save current edits in place.
    Save,
    /// Save and close this file.
    Close,
    /// Save, close and reopen this file.
    Reopen,
}

fn literal(path: &Path) -> Result<String, &'static str> {
    let text = path.to_str().ok_or("The script needs Unicode paths.")?;
    if !path.is_absolute() || text.chars().any(char::is_control) {
        return Err("Expected an absolute path without control characters.");
    }
    Ok(format!("'{}'", text.replace('\'', "''")))
}

/// Build a `DelphiScript` unit for `ScriptingSystem:RunScriptFile`, procedure
/// `ManageDesign`. The host must restrict the target to the selected workspace
/// and create the reply inside its own private temporary directory. Only an
/// explicit `ok` reply confirms the editor performed the operation.
///
/// # Errors
/// Returns an error for an unsupported file or an invalid path.
pub fn script(target: &Path, action: Action, reply: &Path) -> Result<String, &'static str> {
    let ext = target
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let kind = match ext.as_str() {
        "prjpcb" => "Project",
        "pcbdoc" | "schdoc" | "pcblib" | "schlib" => "Document",
        _ => return Err("Expected a PCB project, board, schematic or library."),
    };
    let mode = match action {
        Action::Open => "open",
        Action::Save => "save",
        Action::Close => "close",
        Action::Reopen => "reopen",
    };
    let file = literal(target)?;
    let result = literal(reply)?;
    Ok(format!(
        "{}\nprocedure ManageDesign;\nbegin\n  Manage({file}, '{kind}', '{mode}', {result});\nend;\n",
        include_str!("desktop.pas")
    ))
}

/// The single command-line argument that executes a private script unit.
/// Paths containing the scripting system's parameter separators are rejected.
///
/// # Errors
/// Returns an error for a relative path, non-Unicode text or unsafe parameters.
pub fn run_argument(unit: &Path) -> Result<String, &'static str> {
    let path = unit.to_str().ok_or("The script needs a Unicode path.")?;
    if !unit.is_absolute()
        || !unit
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pas"))
        || path.contains(['|', '(', ')', '"'])
        || path.chars().any(char::is_control)
    {
        return Err("Invalid script unit location.");
    }
    Ok(format!(
        "-RScriptingSystem:RunScriptFile(FileName={path}|ProcName=ManageDesign)"
    ))
}

#[cfg(test)]
mod tests {
    use super::{Action, run_argument, script};
    use std::path::Path;

    // AT-DESKTOP-1.1
    #[test]
    fn only_design_paths_become_script_arguments() {
        let dir = std::env::temp_dir();
        let reply = dir.join("reply.txt");
        assert!(run_argument(&dir.join("data|bad.pas")).is_err());
        assert!(
            run_argument(&dir.join("design.pas"))
                .unwrap()
                .ends_with("design.pas|ProcName=ManageDesign)")
        );
        let file = dir.join("Jack's board.PrjPcb");
        let unit = script(&file, Action::Reopen, &reply).unwrap();
        assert!(unit.contains("Jack''s board.PrjPcb', 'Project', 'reopen'"));
        for name in ["x.SchDoc", "x.PcbDoc", "x.SchLib", "x.PcbLib"] {
            assert!(
                script(&dir.join(name), Action::Save, &reply)
                    .unwrap()
                    .contains("'Document', 'save'")
            );
        }
        for bad in [
            dir.join("x.pas"),
            dir.join("x\ny.PcbDoc"),
            Path::new("relative.SchDoc").to_owned(),
        ] {
            assert!(script(&bad, Action::Open, &reply).is_err());
        }
    }
}
