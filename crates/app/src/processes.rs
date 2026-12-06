//! A folder's saved processes: the commands in `.macaroni/processes.toml`, which a processes
//! tab runs, each in its own terminal (`view/processes_tab.rs`).
//!
//! ```toml
//! [[process]]
//! name = "web"
//! command = "npm run dev"
//! dir = "web"
//! start = true
//! ```
//!
//! `dir` is relative to the folder (blank or left out: the folder itself), and `start` runs the
//! command when a processes tab for the folder opens, macaroni starting included. The tab
//! writes the file back whole, so comments in it don't survive an edit made in the tab.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file's folder, in the folder the processes belong to.
const DIR: &str = ".macaroni";

/// The file's name, in [`DIR`].
const FILE_NAME: &str = "processes.toml";

/// What's written above the processes, so the file explains itself.
const HEADER: &str = "# macaroni's processes for this folder: each runs in its own terminal in a \
                      processes tab.\n# dir is relative to this folder; start runs it when the \
                      tab opens.\n\n";

/// One saved command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    /// What it's called in the tab; unique in its file.
    pub name: String,
    /// What's typed into its shell.
    pub command: String,
    /// Where it runs, relative to the folder; `None` for the folder itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Runs when a processes tab for the folder opens.
    #[serde(default)]
    pub start: bool,
}

impl Process {
    /// The folder it runs in: `dir` under `folder`, or `folder` itself.
    pub fn cwd(&self, folder: &Path) -> PathBuf {
        match self.dir.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            Some(dir) => folder.join(dir),
            None => folder.to_path_buf(),
        }
    }
}

/// The file as written: its processes in order.
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    /// Every `[[process]]` table.
    #[serde(default, rename = "process")]
    processes: Vec<Process>,
}

/// Where `folder`'s processes are kept.
pub fn path(folder: &Path) -> PathBuf {
    folder.join(DIR).join(FILE_NAME)
}

/// The file's text, or `None` when there's no file yet.
pub fn read_text(folder: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path(folder)) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// The processes in a file's text, or what's wrong with it.
pub fn parse(text: &str) -> Result<Vec<Process>, String> {
    let file: File = toml::from_str(text).map_err(|e| e.message().to_owned())?;
    let mut seen = std::collections::HashSet::new();
    for p in &file.processes {
        if p.name.trim().is_empty() {
            return Err("a process has no name".to_owned());
        }
        if !seen.insert(p.name.as_str()) {
            return Err(format!("two processes are named {}", p.name));
        }
    }
    Ok(file.processes)
}

/// The text [`write()`] saves for `processes`.
pub fn to_text(processes: &[Process]) -> String {
    let file = File {
        processes: processes.to_vec(),
    };
    let body = toml::to_string(&file).unwrap_or_default();
    format!("{HEADER}{body}")
}

/// Saves `processes` as `folder`'s file, making its folder if needed, and returns the text
/// written.
pub fn write(folder: &Path, processes: &[Process]) -> std::io::Result<String> {
    let path = path(folder);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = to_text(processes);
    std::fs::write(&path, &text)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process named `name` running `command`.
    fn process(name: &str, command: &str) -> Process {
        Process {
            name: name.to_owned(),
            command: command.to_owned(),
            dir: None,
            start: false,
        }
    }

    #[test]
    fn written_processes_read_back() {
        let mut web = process("web", "npm run dev");
        web.dir = Some("web".to_owned());
        web.start = true;
        let processes = vec![web, process("tests", "cargo watch -x test")];
        assert_eq!(parse(&to_text(&processes)).unwrap(), processes);
    }

    #[test]
    fn dir_and_start_are_optional() {
        let parsed = parse("[[process]]\nname = \"a\"\ncommand = \"ls\"\n").unwrap();
        assert_eq!(parsed, vec![process("a", "ls")]);
        assert_eq!(parse("").unwrap(), Vec::new());
    }

    #[test]
    fn names_must_be_there_and_unique() {
        assert!(parse("[[process]]\nname = \" \"\ncommand = \"ls\"\n").is_err());
        let twice = "[[process]]\nname = \"a\"\ncommand = \"ls\"\n\
                     [[process]]\nname = \"a\"\ncommand = \"pwd\"\n";
        assert!(parse(twice).is_err());
        assert!(parse("[[process]]\nname = \"a\"\n").is_err(), "no command");
    }

    #[test]
    fn a_process_runs_in_its_dir_under_the_folder() {
        let folder = Path::new("/repo");
        let mut p = process("a", "ls");
        assert_eq!(p.cwd(folder), PathBuf::from("/repo"));
        p.dir = Some("  ".to_owned());
        assert_eq!(p.cwd(folder), PathBuf::from("/repo"));
        p.dir = Some("web".to_owned());
        assert_eq!(p.cwd(folder), Path::new("/repo").join("web"));
    }

    #[test]
    fn writing_makes_the_folder() {
        let folder =
            std::env::temp_dir().join(format!("macaroni-processes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(read_text(&folder).unwrap(), None);
        let text = write(&folder, &[process("a", "ls")]).unwrap();
        assert_eq!(read_text(&folder).unwrap(), Some(text));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
