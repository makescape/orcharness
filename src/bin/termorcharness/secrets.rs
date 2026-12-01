//! `secret set|remove|list`: the values of the secret broker's identities (flag
//! `secrets.broker`), in the machine's vault (keychain on macOS, else private files of
//! the data directory). A value is read from standard input, or typed without echo at
//! a terminal: never from the command line, which `ps` and the shell history would keep.
//! With the flag off the three commands do nothing and say which flag to turn on:
//! neither the identities file nor the vault is read, and no value is asked.
use crate::cli::Options;
use crate::term::{paint, DIM, GREEN};
use std::io::{IsTerminal, Read};
use termorcharness_core::engine_env::SecretValue;
use termorcharness_core::flags::{Flag, Flags};
use termorcharness_host::providers::vault::Vault;
use termorcharness_host::secret_identities;

/// A value is a few hundred bytes; the vault refuses more than 8 KiB.
const MAX_INPUT: u64 = 16 * 1024;

/// The broker is experimental: off, its commands touch nothing.
fn require_broker(flags: &Flags) -> Result<(), String> {
    if flags.on(Flag::SecretsBroker) {
        return Ok(());
    }
    let name = Flag::SecretsBroker.name();
    Err(format!(
        "le courtier de secrets est expérimental et coupé sur cette machine : active le flag {name} \
         (termorcharness flags set {name} on)"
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
            "Valeur de l’identité {name} (rien ne s’affiche) : "
        ))?
    } else {
        read_value(&mut stdin.lock())?
    };
    secret_identities::store(&data, &vault, name, &value)?;
    println!(
        "{} identité {name} : valeur enregistrée ({})",
        paint(GREEN, "✓"),
        backend(&vault)
    );
    Ok(())
}

pub fn remove(options: &Options, name: &str) -> Result<(), String> {
    require_broker(&options.flags()?)?;
    let vault = Vault::for_machine(&options.data_dir());
    match secret_identities::remove(&vault, name)? {
        true => println!("{} identité {name} : valeur retirée", paint(GREEN, "✓")),
        false => println!("identité {name} : aucune valeur enregistrée"),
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
                "Fichier : {} · coffre : {}",
                data.join(termorcharness_core::harness::SECRET_IDENTITIES_FILE)
                    .display(),
                backend(&vault)
            )
        )
    );
    for identity in secret_identities::list(&data, &vault)? {
        let state = match &identity.stored {
            Ok(true) => paint(GREEN, "valeur enregistrée"),
            Ok(false) => paint(DIM, "sans valeur"),
            Err(error) => format!("coffre illisible : {error}"),
        };
        println!("{}  {}  {state}", identity.name, identity.hosts.join(", "));
    }
    Ok(())
}

fn backend(vault: &Vault) -> &'static str {
    match vault.backend() {
        termorcharness_host::providers::vault::Backend::Keychain => "trousseau de session",
        termorcharness_host::providers::vault::Backend::File => "fichiers privés, non chiffrés",
    }
}

/// The value piped in: everything read, without the line break that ends it.
fn read_value(input: &mut impl Read) -> Result<SecretValue, String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("entrée illisible : {e}"))?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err("valeur de plus de 16 Kio sur l’entrée".into());
    }
    let mut text = String::from_utf8(bytes).map_err(|_| "valeur qui n’est pas de l’UTF-8")?;
    for end in ["\r\n", "\n"] {
        if let Some(stripped) = text.strip_suffix(end) {
            text.truncate(stripped.len());
            break;
        }
    }
    if text.is_empty() {
        return Err("aucune valeur sur l’entrée".into());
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
        return Err("terminal illisible : passe la valeur sur l’entrée standard".into());
    }
    let mut quiet = saved;
    quiet.c_lflag &= !libc::ECHO;
    quiet.c_lflag |= libc::ECHONL;
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
        return Err(
            "écho du terminal impossible à couper : passe la valeur sur l’entrée standard".into(),
        );
    }
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    // SAFETY: restores the attributes read above on the same descriptor.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    read.map_err(|e| format!("saisie illisible : {e}"))?;
    let value = read_value(&mut line.as_bytes())?;
    line.replace_range(.., &"\0".repeat(line.len()));
    Ok(value)
}

#[cfg(not(unix))]
fn prompt_hidden(_: &str) -> Result<SecretValue, String> {
    Err("saisie masquée indisponible ici : passe la valeur sur l’entrée standard (ex. Get-Content fichier | termorcharness secret set <nom>)".into())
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
        assert!(read(b"").unwrap_err().contains("aucune valeur"));
        assert!(read(b"\n").unwrap_err().contains("aucune valeur"));
        assert!(read(&[0xff, 0xfe]).unwrap_err().contains("UTF-8"));
        let big = vec![b'a'; (MAX_INPUT + 1) as usize];
        assert!(read(&big).unwrap_err().contains("16 Kio"));
    }
}
