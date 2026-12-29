//! Which croft the window runs, where, and how.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// The program to run in the window.
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub folder: Option<PathBuf>,
}

/// How to run croft with `args`, the ones the window was given.
pub fn launch(args: Vec<OsString>) -> Result<Launch> {
    let croft = find_croft().context(
        "no `croft` was found beside this program or on the PATH; set CROFT_BIN to where it is",
    )?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // The Dock and a desktop's menu start programs in `/` or at home.
    let folder = std::env::current_dir()
        .ok()
        .filter(|dir| dir != Path::new("/"))
        .or(home);
    // Started from there, this has none of what the user's shell sets up, and
    // croft would not find their git, their compilers or their keys.
    let shell = std::env::var_os("TERM")
        .is_none()
        .then(|| std::env::var_os("SHELL"))
        .flatten()
        .filter(|shell| !shell.is_empty());
    Ok(match shell {
        Some(shell) => Launch {
            program: shell.into(),
            args: through_shell(&croft, &args),
            folder,
        },
        None => Launch {
            program: croft,
            args,
            folder,
        },
    })
}

/// The arguments that have a shell read the user's files, then become croft.
fn through_shell(croft: &Path, args: &[OsString]) -> Vec<OsString> {
    let mut line = format!("exec {}", quoted(croft.as_os_str()));
    for arg in args {
        line.push(' ');
        line.push_str(&quoted(arg));
    }
    ["-l", "-i", "-c", &line].map(OsString::from).to_vec()
}

/// `word` as one word of a shell, bash, zsh and fish alike.
pub fn quoted(word: &OsStr) -> String {
    let word = word.to_string_lossy();
    let plain = |c: char| c.is_alphanumeric() || "/._-+:@%,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.into_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

fn find_croft() -> Option<PathBuf> {
    if let Some(set) = std::env::var_os("CROFT_BIN").filter(|bin| !bin.is_empty()) {
        return Some(set.into());
    }
    let beside = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("croft"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(|home| Path::new(&home).join(".cargo/bin/croft"));
    beside
        .into_iter()
        .chain(std::env::split_paths(&path).map(|dir| dir.join("croft")))
        .chain(home)
        .find(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments reach croft as they were, whatever is in them.
    #[test]
    fn a_shell_passes_the_arguments_on() {
        let args = ["it's here", "$HOME", "", "a b", "/plain.rs"].map(OsString::from);
        let line = through_shell("printf".as_ref(), &["%s|".into()])
            .into_iter()
            .chain([])
            .last()
            .unwrap();
        let mut line = line.into_string().unwrap();
        for arg in &args {
            line.push(' ');
            line.push_str(&quoted(arg));
        }
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&line)
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out, "it's here|$HOME||a b|/plain.rs|", "{line}");
    }
}
