//! `secret set|remove|list`: the values of the secret broker's identities (flag
//! `secrets.broker`), in the machine's vault (keychain on macOS, else private files of
//! the data directory). A value is read from standard input, or typed without echo at
//! a terminal: never from the command line, which `ps` and the shell history would keep.
//! With the flag off the three commands do nothing and say which flag to turn on:
//! neither the identities file nor the vault is read, and no value is asked.
use crate::cli::Options;
use crate::term::{paint, DIM, GREEN};
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::flags::{Flag, Flags};
use orcharness_kernel_host::providers::vault::Vault;
use orcharness_kernel_host::secret_identities;
use std::io::{IsTerminal, Read};

/// A value is a few hundred bytes; the vault refuses more than 8 KiB.
const MAX_INPUT: u64 = 16 * 1024;

/// The broker is experimental: off, its commands touch nothing.
fn require_broker(flags: &Flags) -> Result<(), String> {
    if flags.on(Flag::SecretsBroker) {
        return Ok(());
    }
    let name = Flag::SecretsBroker.name();
    Err(format!(
        "the secret broker is experimental and off on this machine: turn on the flag {name} \
         (orcharness-kernel flags set {name} on)"
    ))
}

pub fn set(options: &Options, name: &str) -> Result<(), String> {
    require_broker(&options.flags()?)?;
    let data = options.data_dir();
    let vault = Vault::for_machine(&data);
    // Declared first: nothing is asked for an identity the file does not have.
    secret_identities::declared(&data, name)?;
    let stdin = std::io::stdin();
    let value = if stdin.is_terminal() {
        prompt_hidden(&format!(
            "Value of the identity {name} (nothing is shown): "
        ))?
    } else {
        read_value(&mut stdin.lock())?
    };
    secret_identities::store(&data, &vault, name, &value)?;
    println!(
        "{} identity {name}: value stored ({})",
        paint(GREEN, "✓"),
        backend(&vault)
    );
    Ok(())
}

pub fn remove(options: &Options, name: &str) -> Result<(), String> {
    require_broker(&options.flags()?)?;
    let vault = Vault::for_machine(&options.data_dir());
    match secret_identities::remove(&vault, name)? {
        true => println!("{} identity {name}: value removed", paint(GREEN, "✓")),
        false => println!("identity {name}: no value stored"),
    }
    Ok(())
}

pub fn list(options: &Options) -> Result<(), String> {
    require_broker(&options.flags()?)?;
    let data = options.data_dir();
    let vault = Vault::for_machine(&data);
    println!(
        "{}",
        paint(
            DIM,
            &format!(
                "File: {} · vault: {}",
                data.join(orcharness_kernel_core::harness::SECRET_IDENTITIES_FILE)
                    .display(),
                backend(&vault)
            )
        )
    );
    for identity in secret_identities::list(&data, &vault)? {
        let state = match &identity.stored {
            Ok(true) => paint(GREEN, "value stored"),
            Ok(false) => paint(DIM, "no value"),
            Err(error) => format!("vault unreadable: {error}"),
        };
        println!("{}  {}  {state}", identity.name, identity.hosts.join(", "));
    }
    Ok(())
}

fn backend(vault: &Vault) -> &'static str {
    match vault.backend() {
        orcharness_kernel_host::providers::vault::Backend::Keychain => "session keychain",
        orcharness_kernel_host::providers::vault::Backend::File => "private files, not encrypted",
    }
}

/// The value piped in: everything read, without the line break that ends it.
fn read_value(input: &mut impl Read) -> Result<SecretValue, String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("unreadable input: {e}"))?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err("value of more than 16 KiB on the input".into());
    }
    let mut text = String::from_utf8(bytes).map_err(|_| "value that is not UTF-8")?;
    for end in ["\r\n", "\n"] {
        if let Some(stripped) = text.strip_suffix(end) {
            text.truncate(stripped.len());
            break;
        }
    }
    if text.is_empty() {
        return Err("no value on the input".into());
    }
    Ok(SecretValue::new(text))
}

/// One line typed at the terminal, echo off; the echo comes back whatever happens.
#[cfg(unix)]
fn prompt_hidden(prompt: &str) -> Result<SecretValue, String> {
    use std::io::{BufRead, Write};
    use std::os::fd::AsRawFd;
    let stdin = std::io::stdin();
    let fd = stdin.as_raw_fd();
    // SAFETY: `termios` is plain data filled by `tcgetattr` on a valid descriptor.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
        return Err("unreadable terminal: pass the value on standard input".into());
    }
    let mut quiet = saved;
    quiet.c_lflag &= !libc::ECHO;
    quiet.c_lflag |= libc::ECHONL;
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
        return Err("cannot turn the terminal's echo off: pass the value on standard input".into());
    }
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    // SAFETY: restores the attributes read above on the same descriptor.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    read.map_err(|e| format!("unreadable typing: {e}"))?;
    let value = read_value(&mut line.as_bytes())?;
    line.replace_range(.., &"\0".repeat(line.len()));
    Ok(value)
}

#[cfg(not(unix))]
fn prompt_hidden(_: &str) -> Result<SecretValue, String> {
    Err("masked typing unavailable here: pass the value on standard input (e.g. Get-Content file | orcharness-kernel secret set <name>)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_the_flag_off_the_commands_are_refused_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let flags = |env: Option<&str>| Flags::load(dir.path(), env, &[]).unwrap();
        let refused = require_broker(&flags(None)).unwrap_err();
        assert!(refused.contains("secrets.broker"), "{refused}");
        assert!(require_broker(&flags(Some("secrets.broker=on"))).is_ok());
    }

    #[test]
    fn a_piped_value_loses_its_line_break_and_nothing_else() {
        let read = |text: &[u8]| read_value(&mut &text[..]).map(|v| v.expose().to_owned());
        assert_eq!(read(b"tok-12345678\n").unwrap(), "tok-12345678");
        assert_eq!(read(b"tok-12345678\r\n").unwrap(), "tok-12345678");
        assert_eq!(read(b"tok-12345678").unwrap(), "tok-12345678");
        // Kept as given: the vault and `store` refuse what is wrong, never retouched here.
        assert_eq!(read(b"two\nlines\n").unwrap(), "two\nlines");
        assert!(read(b"").unwrap_err().contains("no value"));
        assert!(read(b"\n").unwrap_err().contains("no value"));
        assert!(read(&[0xff, 0xfe]).unwrap_err().contains("UTF-8"));
        let big = vec![b'a'; (MAX_INPUT + 1) as usize];
        assert!(read(&big).unwrap_err().contains("16 KiB"));
    }
}
