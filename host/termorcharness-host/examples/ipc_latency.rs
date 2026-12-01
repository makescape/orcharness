//! Latency of the same RPC calls, harness in the process (`rpc::dispatch`, the
//! embedded path of the desktop) against harness in its own process (`termorcharnessd`,
//! reached on its Unix socket, the daemon path of the desktop).
//!
//! ipc_latency --termorcharnessd <bin> --embedded-data <dir> --daemon-data <dir>
//!             [--task <id>]... [--browse <partial>] [--iters N] [--settle S]
//!
//! Both data directories must be separate copies: each mode owns its own.
//!
//! Unix only, as the socket it measures.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};
#[cfg(unix)]
use termorcharness_host::daemon::local::{self, Connection};
use termorcharness_host::{rpc, HarnessHost};

struct Args {
    termorcharnessd: PathBuf,
    embedded_data: PathBuf,
    daemon_data: PathBuf,
    tasks: Vec<String>,
    browse: Option<String>,
    iters: usize,
    settle: u64,
}

fn parse() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let (mut termorcharnessd, mut embedded_data, mut daemon_data) = (None, None, None);
    let (mut tasks, mut browse, mut iters, mut settle) = (Vec::new(), None, 300, 30);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} attend une valeur"));
        match arg.as_str() {
            "--termorcharnessd" => termorcharnessd = Some(PathBuf::from(value()?)),
            "--embedded-data" => embedded_data = Some(PathBuf::from(value()?)),
            "--daemon-data" => daemon_data = Some(PathBuf::from(value()?)),
            "--task" => tasks.push(value()?),
            "--browse" => browse = Some(value()?),
            "--iters" => iters = value()?.parse().map_err(|e| format!("--iters : {e}"))?,
            "--settle" => settle = value()?.parse().map_err(|e| format!("--settle : {e}"))?,
            other => return Err(format!("argument inconnu : {other}")),
        }
    }
    if iters == 0 {
        return Err("--iters attend au moins 1".into());
    }
    Ok(Args {
        termorcharnessd: termorcharnessd.ok_or("--termorcharnessd manquant")?,
        embedded_data: embedded_data.ok_or("--embedded-data manquant")?,
        daemon_data: daemon_data.ok_or("--daemon-data manquant")?,
        tasks,
        browse,
        iters,
        settle,
    })
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn summary(samples: &mut [f64]) -> String {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    format!(
        "p50 {:>8.3}  p95 {:>8.3}  max {:>8.3}",
        at(0.5),
        at(0.95),
        at(1.0)
    )
}

#[cfg(not(unix))]
fn main() {
    eprintln!("ipc_latency : Unix seulement, comme le socket de termorcharnessd");
    std::process::exit(2);
}

#[cfg(unix)]
fn main() {
    let args = match parse() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };

    // Cold start: open the host and answer one call.
    let t = Instant::now();
    let host = HarnessHost::open(args.embedded_data.clone());
    let first = rpc::dispatch(&host, "harness_status", json!({}));
    println!(
        "démarrage à froid, embarqué : {:>8.1} ms ({})",
        ms(t.elapsed()),
        if first.is_ok() { "ok" } else { "erreur" }
    );
    if let Err(e) = first {
        eprintln!("  {e}");
    }

    let t = Instant::now();
    let stream =
        local::reach(&args.termorcharnessd, &args.daemon_data).expect("daemon injoignable");
    let reached = t.elapsed();
    let daemon = Connection::open(stream, |_| {}, || {}).expect("connexion au daemon");
    let first = daemon.call("harness_status", json!({}));
    println!(
        "démarrage à froid, daemon   : {:>8.1} ms (socket joignable à {:.1} ms, {})",
        ms(t.elapsed()),
        ms(reached),
        if first.is_ok() { "ok" } else { "erreur" }
    );
    if let Err(e) = first {
        eprintln!("  {e}");
    }

    // The daemon prepares the kernel's Python env in the background: do the same here,
    // then let both settle before measuring.
    host.prepare_python_env_in_background();
    std::thread::sleep(Duration::from_secs(args.settle));

    // What `harness_status` pays for the managed Python env: its whole digest, each call.
    if let Some(termorcharness_kernel::Located::Machine(base)) =
        termorcharness_kernel::locate_python()
    {
        if let Ok(probe) = termorcharness_kernel::python_env::probe(&base) {
            let lock = termorcharness_kernel::python_env::LOCK;
            let mut times = Vec::new();
            let mut ready = false;
            for _ in 0..50 {
                let t = Instant::now();
                let found =
                    termorcharness_kernel::python_env::find(&args.embedded_data, &probe, lock);
                times.push(ms(t.elapsed()));
                ready = matches!(found, termorcharness_kernel::python_env::Lookup::Ready(_));
            }
            println!(
                "python_env::find (environnement {}) : {}",
                if ready { "prêt" } else { "absent ou modifié" },
                summary(&mut times)
            );
        }
    }

    let mut cases: Vec<(String, &str, Value)> =
        vec![("harness_status".into(), "harness_status", json!({}))];
    if let Some(partial) = &args.browse {
        cases.push((
            "harness_browse".into(),
            "harness_browse",
            json!({ "partial": partial }),
        ));
    }
    for task in &args.tasks {
        cases.push((
            format!("harness_transcript {task}"),
            "harness_transcript",
            json!({ "taskId": task }),
        ));
    }

    println!(
        "\n{} itérations alternées par cas, en ms, jusqu'aux octets remis à Tauri\n",
        args.iters
    );
    for (label, method, params) in &cases {
        let reference = match rpc::dispatch(&host, method, params.clone()) {
            Ok(value) => value,
            Err(e) => {
                println!("{label} : erreur embarquée : {e}");
                continue;
            }
        };
        let bytes = serde_json::to_vec(&reference).map(|s| s.len()).unwrap_or(0);
        match daemon.call_raw(method, params.clone()) {
            Ok(raw)
                if serde_json::from_str::<Value>(raw.get()).ok().as_ref() == Some(&reference) => {}
            Ok(_) => println!("  (réponses différentes entre les deux modes)"),
            Err(e) => {
                println!("{label} : erreur daemon : {e}");
                continue;
            }
        }
        // The window hands the WebView JSON bytes: the embedded harness and the daemon's
        // parsed answer are written once more, the raw answer is only copied.
        let embedded =
            || serde_json::to_vec(&rpc::dispatch(&host, method, params.clone()).unwrap()).unwrap();
        let parsed = || serde_json::to_vec(&daemon.call(method, params.clone()).unwrap()).unwrap();
        let raw = || {
            daemon
                .call_raw(method, params.clone())
                .unwrap()
                .get()
                .as_bytes()
                .to_vec()
        };
        for _ in 0..20 {
            embedded();
            parsed();
            raw();
        }
        // The order turns at each round, so no path always runs right after another;
        // the overhead is the median of the per-round differences.
        let mut times = [Vec::new(), Vec::new(), Vec::new()];
        for round in 0..args.iters {
            for k in 0..3 {
                let path = (round + k) % 3;
                let t = Instant::now();
                std::hint::black_box(match path {
                    0 => embedded(),
                    1 => parsed(),
                    _ => raw(),
                });
                times[path].push(ms(t.elapsed()));
            }
        }
        let overhead = |path: usize| {
            let mut d: Vec<f64> = times[path]
                .iter()
                .zip(&times[0])
                .map(|(x, e)| x - e)
                .collect();
            d.sort_by(|a, b| a.partial_cmp(b).unwrap());
            d[d.len() / 2]
        };
        let (dp, dr) = (overhead(1), overhead(2));
        let [mut e, mut p, mut r] = times;
        println!("{label}  ({:.1} Kio de réponse)", bytes as f64 / 1024.0);
        println!("  embarqué          : {}", summary(&mut e));
        println!(
            "  daemon, Value     : {}   surcoût {:+.3}",
            summary(&mut p),
            dp
        );
        println!(
            "  daemon, texte brut: {}   surcoût {:+.3}\n",
            summary(&mut r),
            dr
        );
    }
    daemon.close();
}
