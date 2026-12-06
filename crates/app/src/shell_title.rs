//! Shortening the titles shells give their tabs. Many set the title to their directory with
//! something in front: Git Bash sends `MINGW64:/c/Users/me/code`, bash and zsh on Linux often
//! `me@host: ~/code`. [`shorten`] drops the parts `[tab_items]` turns off and writes the home
//! directory as `~`; any other title passes through untouched.

use std::sync::OnceLock;

use macaroni_config::TabItemSettings;

/// A title that names a directory, split into what the shell put in front of it and the
/// directory. Each prefix keeps its separator, so joining the parts gives back the title.
#[derive(Debug, PartialEq)]
struct DirTitle<'a> {
    /// The shell's environment and its colon, like `MINGW64:`.
    system: Option<&'a str>,
    /// `user@host:` and any space after it.
    host: Option<&'a str>,
    /// The directory.
    path: &'a str,
}

impl<'a> DirTitle<'a> {
    /// Splits `title` when what follows its prefixes looks like a directory; `None` for any
    /// other title, like a program's name.
    fn parse(title: &'a str) -> Option<Self> {
        let mut rest = title;
        let system = system_prefix(rest).map(|len| {
            let (system, after) = rest.split_at(len);
            rest = after;
            system
        });
        let host = host_prefix(rest).map(|len| {
            let (host, after) = rest.split_at(len);
            rest = after;
            host
        });
        is_path(rest).then_some(Self {
            system,
            host,
            path: rest,
        })
    }
}

/// `title` as a tab shows it under `items`: unchanged with `full_title` on or when it isn't a
/// directory, else without the prefixes turned off and with the home directory as `~`.
pub fn shorten(title: &str, items: &TabItemSettings) -> String {
    shorten_with(title, items, homes())
}

/// [`shorten`], with the spellings of the home directory to replace passed in so that tests
/// don't depend on the machine.
fn shorten_with(title: &str, items: &TabItemSettings, homes: &[String]) -> String {
    if items.full_title {
        return title.to_owned();
    }
    let Some(parts) = DirTitle::parse(title) else {
        return title.to_owned();
    };
    let mut out = String::new();
    if items.title_system {
        out.push_str(parts.system.unwrap_or_default());
    }
    if items.title_host {
        out.push_str(parts.host.unwrap_or_default());
    }
    match homes
        .iter()
        .find_map(|home| strip_home(parts.path, home))
        .filter(|_| items.title_home)
    {
        Some(rest) => {
            out.push('~');
            out.push_str(rest);
        }
        None => out.push_str(parts.path),
    }
    out
}

/// The length of an MSYS environment prefix (`MINGW64:`, `UCRT64:`, `MSYS:`) at the start of
/// `title`. Two characters at least, so a drive like `C:` isn't taken for one.
fn system_prefix(title: &str) -> Option<usize> {
    let colon = title.find(':')?;
    let name = &title[..colon];
    (name.len() >= 2
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    .then_some(colon + 1)
}

/// The length of a `user@host:` prefix, with any spaces after the colon, at the start of
/// `title`.
fn host_prefix(title: &str) -> Option<usize> {
    let colon = title.find(':')?;
    let (user, host) = title[..colon].split_once('@')?;
    let word = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c == '/');
    if !word(user) || !word(host) || host.contains('@') {
        return None;
    }
    let spaces = title[colon + 1..].len() - title[colon + 1..].trim_start().len();
    Some(colon + 1 + spaces)
}

/// Whether `text` starts like a directory: `/`, `~`, or a drive (`C:\`, `C:/`).
fn is_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    match bytes {
        [b'/' | b'~', ..] => true,
        [drive, b':', b'\\' | b'/', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// What follows `home` in `path` when `path` is `home` or inside it. Case-insensitive on
/// Windows, whose paths are.
fn strip_home<'p>(path: &'p str, home: &str) -> Option<&'p str> {
    let head = path.get(..home.len())?;
    let same = if cfg!(windows) {
        head.eq_ignore_ascii_case(home)
    } else {
        head == home
    };
    let rest = &path[home.len()..];
    (same && (rest.is_empty() || rest.starts_with(['/', '\\']))).then_some(rest)
}

/// The ways a shell might write the home directory, found once: as the system has it and, on
/// Windows, with forward slashes and as MSYS (`/c/Users/me`) and Cygwin (`/cygdrive/c/...`)
/// write it.
fn homes() -> &'static [String] {
    static HOMES: OnceLock<Vec<String>> = OnceLock::new();
    HOMES.get_or_init(|| {
        crate::home_dir()
            .map(|home| spellings(&home.to_string_lossy()))
            .unwrap_or_default()
    })
}

/// [`homes`] for a home directory written `home`.
fn spellings(home: &str) -> Vec<String> {
    let home = home.trim_end_matches(['/', '\\']);
    let mut all = vec![home.to_owned()];
    let bytes = home.as_bytes();
    if let [drive, b':', b'\\' | b'/', ..] = bytes {
        let rest = home[3..].replace('\\', "/");
        let drive = drive.to_ascii_lowercase() as char;
        all.push(home.replace('\\', "/"));
        all.push(format!("/{drive}/{rest}"));
        all.push(format!("/cygdrive/{drive}/{rest}"));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults, with a Windows home in all its spellings.
    fn short(title: &str) -> String {
        shorten_with(
            title,
            &TabItemSettings::default(),
            &spellings(r"C:\Users\me"),
        )
    }

    #[test]
    fn git_bash_title_loses_its_environment_and_home() {
        assert_eq!(short("MINGW64:/c/Users/me/code/app"), "~/code/app");
        assert_eq!(short("MINGW64:/c/Users/me"), "~");
        assert_eq!(short("UCRT64:/d/work"), "/d/work");
    }

    #[test]
    fn host_prefix_is_dropped() {
        assert_eq!(short("me@box: ~/code"), "~/code");
        assert_eq!(short("me@box:/etc"), "/etc");
    }

    #[test]
    fn other_titles_pass_through() {
        for title in [
            "vim",
            "Claude Code",
            "npm run dev",
            "me@box",
            "C:",
            "NOTE: hi",
        ] {
            assert_eq!(short(title), title);
        }
    }

    #[test]
    fn home_must_end_at_a_separator() {
        assert_eq!(short("/c/Users/meg/code"), "/c/Users/meg/code");
        assert_eq!(short(r"C:\Users\me\code"), r"~\code");
    }

    #[test]
    fn settings_keep_parts() {
        let homes = spellings(r"C:\Users\me");
        let full = TabItemSettings {
            full_title: true,
            ..TabItemSettings::default()
        };
        let title = "MINGW64:/c/Users/me/code";
        assert_eq!(shorten_with(title, &full, &homes), title);
        let kept = TabItemSettings {
            title_system: true,
            title_host: true,
            title_home: false,
            ..TabItemSettings::default()
        };
        assert_eq!(shorten_with(title, &kept, &homes), title);
        assert_eq!(
            shorten_with("me@box: /c/Users/me", &kept, &homes),
            "me@box: /c/Users/me"
        );
    }
}
