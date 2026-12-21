//! `api serve`, `api get`, `api follow`: the read-only API from the terminal.
use crate::cli::Options;
use crate::term::{paint, DIM};

pub fn serve(options: &Options) -> Result<bool, String> {
    let socket = options.socket();
    orcharness_kernel_api::serve_blocking(&options.data_dir(), Some(&socket), |path| {
        eprintln!(
            "Read-only API on {} · e.g. curl --unix-socket {} http://orcharness/v1/tasks · Ctrl-C to stop",
            path.display(),
            path.display()
        )
    })
    .map(|_| true)
    .map_err(|e| e.to_string())
}

pub fn get(options: &Options, target: &str) -> Result<bool, String> {
    if !target.starts_with('/') {
        return Err(format!("api get: a path that starts with /, not {target}"));
    }
    let response = orcharness_kernel_api::get_blocking(&options.socket(), target).map_err(|e| {
        format!(
            "{e} (is the API running? `orcharness-kernel api serve`, socket {})",
            options.socket().display()
        )
    })?;
    print!("{}", response.body);
    Ok(response.status < 400)
}

pub fn follow(options: &Options) -> Result<(), String> {
    let socket = options.socket();
    let mut after = match options.after {
        Some(after) => after,
        None => orcharness_kernel_api::get_blocking(&socket, "/v1/health")
            .and_then(|r| r.json())
            .map_err(|e| format!("{e} (socket {})", socket.display()))?["lastSeq"]
            .as_i64()
            .unwrap_or(0),
    };
    eprintln!(
        "{}",
        paint(
            DIM,
            &format!("following after event {after} · Ctrl-C to stop")
        )
    );
    loop {
        let page = orcharness_kernel_api::get_blocking(
            &socket,
            &format!("/v1/events?after={after}&wait=30"),
        )
        .and_then(|r| r.json())
        .map_err(|e| e.to_string())?;
        for event in page["events"].as_array().into_iter().flatten() {
            println!("{event}");
        }
        after = page["nextAfter"].as_i64().unwrap_or(after);
    }
}
