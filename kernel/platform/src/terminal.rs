//! Opens a script in a terminal window of the user's: for what needs a TTY that orcharness
//! does not hold, such as an agent's provider login, whose key is typed there and never
//! crosses orcharness. macOS opens it with Terminal; Linux tries `$TERMINAL`, then the usual
//! emulators; elsewhere, or when none is found, the caller shows the command to run.
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A terminal and the arguments that make it run a script, which comes last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    /// Emulator program name or the path supplied in `TERMINAL`.
    pub program: OsString,
    /// Arguments before the script path, including any separator the emulator requires.
    pub args: Vec<&'static str>,
}

/// Emulators of Linux and how each runs a command, in the order they are tried.
const LINUX: [(&str, &[&str]); 10] = [
    ("x-terminal-emulator", &["-e"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("xfce4-terminal", &["-x"]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("foot", &[]),
    ("wezterm", &["start", "--"]),
    ("tilix", &["-e"]),
    ("xterm", &["-e"]),
];

/// The terminals to try on Linux: `$TERMINAL` first (`-e`, the common convention), then
/// those of [`LINUX`] found in `path`. None without a display.
pub fn linux_launchers(
    terminal: Option<OsString>,
    display: bool,
    path: &[PathBuf],
) -> Vec<Launcher> {
    if !display {
        return Vec::new();
    }
    let mut launchers: Vec<Launcher> = terminal
        .filter(|t| !t.is_empty())
        .map(|program| Launcher {
            program,
            args: vec!["-e"],
        })
        .into_iter()
        .collect();
    for (name, args) in LINUX {
        if let Some(found) = path.iter().map(|dir| dir.join(name)).find(|p| p.is_file()) {
            launchers.push(Launcher {
                program: found.into_os_string(),
                args: args.to_vec(),
            });
        }
    }
    launchers
}

/// Single quotes for `sh`: nothing inside is expanded. For the scripts a terminal runs:
/// an agent's login, and the `ssh -t` that runs it on a machine.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// What opened the script, by name; `None`: no terminal here, the caller shows the command.
pub fn open_script(script: &Path) -> io::Result<Option<String>> {
    if cfg!(target_os = "macos") {
        // Terminal runs a `.command` it is given; `open` returns once it is handed over.
        let status = Command::new("/usr/bin/open")
            .args(["-a", "Terminal"])
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        return Ok(status.success().then(|| "Terminal".to_owned()));
    }
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    let display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()));
    let path: Vec<PathBuf> = std::env::split_paths(&crate::shell_path::login_path()).collect();
    for launcher in linux_launchers(std::env::var_os("TERMINAL"), display, &path) {
        let started = Command::new(&launcher.program)
            .args(&launcher.args)
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match started {
            Ok(mut child) => {
                // Reaped when the window closes, without holding the caller.
                std::thread::spawn(move || child.wait());
                let name = Path::new(&launcher.program)
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                return Ok(Some(name));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_keeps_every_character() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("l'eau"), r"'l'\''eau'");
        assert_eq!(shell_quote("$HOME `x`"), "'$HOME `x`'");
    }

    #[test]
    fn without_a_display_no_terminal_is_tried() {
        assert!(linux_launchers(Some("kitty".into()), false, &[]).is_empty());
    }

    #[test]
    fn the_terminal_of_the_user_comes_first_then_those_found() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["xterm", "gnome-terminal"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let path = [dir.path().to_path_buf()];
        let launchers = linux_launchers(Some("foot".into()), true, &path);
        let names: Vec<_> = launchers
            .iter()
            .map(|l| {
                Path::new(&l.program)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["foot", "gnome-terminal", "xterm"]);
        assert_eq!(launchers[0].args, ["-e"]);
        assert_eq!(launchers[1].args, ["--"]);
        assert!(linux_launchers(Some("".into()), true, &[]).is_empty());
    }
}
