//! The minimal harness stays minimal inside the shared workspace: it may use the RPC
//! contract crate, and no other crate of this repository. A dependency on the full harness
//! (its core, its kernel, its engines) would make the bench compare one harness with itself.

const MANIFEST: &str = include_str!("../Cargo.toml");
const ALLOWED: &[&str] = &["termorcharness-rpc"];

#[test]
fn depends_on_no_crate_of_the_full_harness() {
    let mut section = "";
    let mut offending = Vec::new();
    for line in MANIFEST.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            continue;
        }
        if !section.contains("dependencies") {
            continue;
        }
        let Some((name, _)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim().trim_end_matches(".workspace");
        if name.starts_with("termorcharness") && !ALLOWED.contains(&name) {
            offending.push(format!("{section} {name}"));
        }
    }
    assert!(
        offending.is_empty(),
        "bash/Cargo.toml depends on crates of the full harness: {offending:?}; only {ALLOWED:?} is allowed"
    );
}
