//! `api serve`, `api get`, `api follow`: the read-only API from the terminal.
use crate::cli::Options;
use crate::term::{paint, DIM};

pub fn serve(options: &Options) -> Result<bool, String> {
    let socket = options.socket.clone();
    termorcharness_api::serve_blocking(&options.data_dir(), socket.as_deref(), |path| {
        eprintln!(
            "API en lecture seule sur {} · ex. curl --unix-socket {} http://termorcharness/v1/tasks · Ctrl-C pour arrêter",
            path.display(),
            path.display()
        )
    })
    .map(|_| true)
    .map_err(|e| e.to_string())
}

pub fn get(options: &Options, target: &str) -> Result<bool, String> {
    if !target.starts_with('/') {
        return Err(format!(
            "api get : un chemin qui commence par /, pas {target}"
        ));
    }
    let response = termorcharness_api::get_blocking(&options.socket(), target).map_err(|e| {
        format!(
            "{e} (l'API tourne-t-elle ? `termorcharness api serve`, socket {})",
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
        None => termorcharness_api::get_blocking(&socket, "/v1/health")
            .and_then(|r| r.json())
            .map_err(|e| format!("{e} (socket {})", socket.display()))?["lastSeq"]
            .as_i64()
            .unwrap_or(0),
    };
    eprintln!(
        "{}",
        paint(
            DIM,
            &format!("suivi après l'événement {after} · Ctrl-C pour arrêter")
        )
    );
    loop {
        let page =
            termorcharness_api::get_blocking(&socket, &format!("/v1/events?after={after}&wait=30"))
                .and_then(|r| r.json())
                .map_err(|e| e.to_string())?;
        for event in page["events"].as_array().into_iter().flatten() {
            println!("{event}");
        }
        after = page["nextAfter"].as_i64().unwrap_or(after);
    }
}
