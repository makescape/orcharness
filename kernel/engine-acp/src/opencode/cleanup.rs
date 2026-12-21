//! Remove barred sessions from OpenCode's own database, never the user's installation.
use super::{setup, AcpConfig, OPENCODE};
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

/// Remove only the supplied barred sessions from the owned OpenCode store.
/// Other engines and an absent database leave the installation untouched.
pub fn cleanup_sessions(
    data: &Path,
    engine: &str,
    sessions: &BTreeSet<&str>,
) -> Result<(), String> {
    if engine != OPENCODE.id || sessions.is_empty() {
        return Ok(());
    }
    let data = orcharness_kernel_platform::canonicalize(data).map_err(|error| error.to_string())?;
    let database = data.join("acp/opencode/xdg/data/opencode/opencode.db");
    if !regular_file(&database)? {
        return Ok(());
    }
    let manifest = orcharness_kernel_core::compat::offline(Some(&data), |engine| {
        (engine == OPENCODE.id).then(|| super::CONTRACT.digest())
    })
    .manifest;
    let (config, _) = super::on_machine(&data, &manifest);
    remove(&config, &database, sessions)
}

fn regular_file(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta)
            if meta.is_file()
                && orcharness_kernel_platform::canonicalize(path)
                    .is_ok_and(|resolved| resolved == path) =>
        {
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err("refusing a database file outside OpenCode's private directory".into()),
    }
}

fn remove(config: &AcpConfig, database: &Path, sessions: &BTreeSet<&str>) -> Result<(), String> {
    // The pinned program can resolve release-specific paths and must agree with the
    // app-owned database before any deletion. The host's own OpenCode never runs here.
    let located = side(config, &["debug", "paths", "db"])?;
    if !located.status.success()
        || Path::new(String::from_utf8_lossy(&located.stdout).trim()) != database
    {
        return Err("OpenCode did not confirm the app-owned database path".into());
    }
    for extension in ["db-wal", "db-shm", "db-journal"] {
        regular_file(&database.with_extension(extension))?;
    }
    let connection = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sqlite_error)?;
    connection
        .busy_timeout(config.request_timeout)
        .map_err(sqlite_error)?;
    connection
        .execute_batch("PRAGMA trusted_schema=OFF")
        .map_err(sqlite_error)?;
    for session in sessions {
        if !stored(&connection, session).map_err(sqlite_error)? {
            continue;
        }
        if !session.starts_with("ses_")
            || !session
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err("refusing an invalid OpenCode session identifier".into());
        }
        let deleted = side(config, &["session", "delete", session, "--standalone"])?;
        if !deleted.status.success() || stored(&connection, session).map_err(sqlite_error)? {
            return Err("OpenCode could not delete a barred session".into());
        }
    }
    // Repack pages freed by the CLI and truncate the WAL, which can retain an earlier
    // page even after the update. Repeat on reopen if another connection held a lock.
    connection.execute_batch("VACUUM").map_err(sqlite_error)?;
    let busy: i64 = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(sqlite_error)?;
    if busy != 0 {
        return Err("OpenCode database journal is busy; session cleanup is incomplete".into());
    }
    Ok(())
}

fn stored(db: &Connection, session: &str) -> rusqlite::Result<bool> {
    // Current OpenCode uses session_v2. An in-place OpenCode upgrade may retain
    // rows in the old table as well: confirm both have released the session.
    let mut recognized = false;
    for table in ["session_v2", "session"] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
            [table],
            |row| row.get(0),
        )?;
        recognized |= exists;
        if exists
            && db.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)"),
                [session],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(true);
        }
    }
    if recognized {
        Ok(false)
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}

fn side(config: &AcpConfig, args: &[&str]) -> Result<std::process::Output, String> {
    let command = config
        .side_command(args)
        .map_err(|error| error.to_string())?;
    setup::run(command, config.request_timeout).map_err(|error| error.to_string())
}

fn sqlite_error(error: rusqlite::Error) -> String {
    format!(
        "could not clean up the OpenCode database ({})",
        error
            .sqlite_error_code()
            .map_or_else(|| "invalid database".into(), |code| format!("{code:?}"))
    )
}
