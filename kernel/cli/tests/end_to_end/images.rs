//! Images shown to the model (DEV-ESC-34): `orcharness.show`, figures left open,
//! MCP images. Through the real kernel, with an engine that keeps what the
//! harness hands it back.
use super::support::{harness_with_flags, python, repo, tempdir, Collect};
use orcharness_kernel::engine::{
    render_result, Engine, EngineError, EngineStep, ScriptedEngine, ToolResult,
};
use orcharness_kernel::image::ToolImage;
use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::{Harness, HarnessConfig};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// A complete PNG of `width` x `height` as far as the harness checks one
/// (chunks, sizes), without valid pixels: for the fake MCP server.
pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], body: &[u8]| {
        data.extend_from_slice(&(body.len() as u32).to_be_bytes());
        data.extend_from_slice(kind);
        data.extend_from_slice(body);
        data.extend_from_slice(&[0; 4]);
    };
    let mut header = width.to_be_bytes().to_vec();
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &[0; 4]);
    chunk(b"IEND", &[]);
    data
}

/// A real PNG, built in the cell without Pillow.
pub(crate) const PNG: &str = r#"import struct, zlib
def png(w, h, rgb=(255, 0, 0)):
    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body) & 0xffffffff)
    rows = (b'\x00' + bytes(rgb) * w) * h
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(rows)) + chunk(b'IEND', b''))
"#;

/// Plays its cells and keeps every result the harness hands back.
pub(crate) struct Recording {
    inner: ScriptedEngine,
    results: Arc<Mutex<Vec<ToolResult>>>,
}

impl Recording {
    pub(crate) fn new(cells: &[String]) -> (Self, Arc<Mutex<Vec<ToolResult>>>) {
        let results = Arc::default();
        let engine = Self {
            inner: ScriptedEngine::from_cells(cells),
            results: Arc::clone(&results),
        };
        (engine, results)
    }
}

impl Engine for Recording {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.inner.start_turn(consigne)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = &last {
            self.results.lock().unwrap().push(result.clone());
        }
        self.inner.next(last)
    }
}

pub(crate) fn cell(code: &str) -> String {
    format!("{PNG}{code}")
}

fn images(result: &ToolResult) -> Vec<ToolImage> {
    result.images().to_vec()
}

fn output(harness: &Harness, task: &str) -> String {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
        .collect()
}

/// No event holds the base64 of a PNG (its signature starts `iVBORw0KGgo`).
pub(crate) fn assert_no_base64(harness: &Harness, task: &str) {
    for event in harness.journal().task_events(task).unwrap() {
        let text = event.payload.to_string();
        assert!(!text.contains("iVBORw0KGgo"), "{}: {text}", event.kind);
    }
}

#[test]
fn orcharness_kernel_show_hands_the_image_to_the_engine_and_the_journal_keeps_its_hash() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness_with_flags(dir.path(), &[], Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "img-1", "HEAD").unwrap();
    let code = cell(
        r#"print(orcharness.show(png(40, 30), label='plot'))
import os
path = os.path.join(os.environ['TMPDIR'], 'shot.png')
open(path, 'wb').write(png(20, 10, (0, 0, 255)))
orcharness.show(path)
class Figure:
    dpi = 100
    number = 7
    def get_size_inches(self):
        return (0.32, 0.24)
    def savefig(self, buffer, format, dpi):
        buffer.write(png(round(32 * dpi / 100), round(24 * dpi / 100)))
orcharness.show(Figure())"#,
    );
    let (mut engine, results) = Recording::new(&[code]);
    harness.run_turn(&mut task, "Montre", &mut engine).unwrap();

    let results = results.lock().unwrap();
    let shown = images(&results[0]);
    let found: Vec<(u32, u32, &str)> = shown
        .iter()
        .map(|i| (i.width, i.height, i.mime_type))
        .collect();
    assert_eq!(
        found,
        [
            (40, 30, "image/png"),
            (20, 10, "image/png"),
            (32, 24, "image/png")
        ]
    );
    assert_eq!(shown[0].label, "plot");
    assert!(shown[1].label.ends_with("shot.png"), "{}", shown[1].label);
    assert_eq!(shown[2].label, "figure 7");
    let (ok, text) = render_result(&results[0]);
    assert!(ok, "{text}");
    assert!(
        text.contains("--- images attached (3) ---\nplot (40x30 PNG, 1 KB)"),
        "{text}"
    );
    assert!(
        text.contains("<image shown to the model: figure 7, 32x24 image/png, sha256 "),
        "{text}"
    );
    assert!(output(&harness, "img-1").contains("<image shown to the model: plot, 40x30 image/png"));

    // Journaled by its sha256, kept once under it, never in base64.
    let events = harness.journal().task_events("img-1").unwrap();
    let journaled: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == "kernel.image")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(journaled.len(), 3);
    for (event, image) in journaled.iter().zip(&shown) {
        assert_eq!(event["sha256"], image.sha256.as_str());
        assert_eq!(event["toolId"], "cell-1");
        assert_eq!(event["source"], "show");
        let kept = dir
            .path()
            .join("data/scratch/img-1/images")
            .join(format!("{}.png", image.sha256));
        assert_eq!(event["path"].as_str(), kept.to_str());
        assert_eq!(std::fs::read(kept).unwrap(), &image.data[..]);
    }
    let call = events
        .iter()
        .find(|e| e.kind == "host.call" && e.payload["method"] == "image.show")
        .unwrap();
    assert!(call.payload["params"].get("data").is_none());
    assert!(call.payload["params"]["base64Chars"].as_u64().unwrap() > 0);
    assert_no_base64(&harness, "img-1");
    // The transcript names them in the result of the cell, for the window.
    let refs: Vec<(String, u32)> = orcharness_kernel::transcript::project(&events)
        .into_iter()
        .flat_map(|e| e.content)
        .flat_map(|block| match block {
            orcharness_kernel::transcript::Block::ToolResult { images, .. } => images,
            _ => Vec::new(),
        })
        .map(|image| (image.sha256, image.width))
        .collect();
    let expected: Vec<(String, u32)> = shown.iter().map(|i| (i.sha256.clone(), i.width)).collect();
    assert_eq!(refs, expected);
    harness.close_task(task).unwrap();
}

#[test]
fn images_are_bounded_per_cell_and_per_turn_and_the_model_is_told() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness_with_flags(dir.path(), &[], Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "img-2", "HEAD").unwrap();
    let shows = |count: usize| {
        cell(&format!(
            "for i in range({count}):\n    try:\n        orcharness.show(png(8, 8, (i, 0, 0)), label=f'n{{i}}')\n    except HostError as error:\n        print('refused:', error)"
        ))
    };
    let (mut engine, results) = Recording::new(&[shows(5), shows(4), shows(4)]);
    harness.run_turn(&mut task, "Montre", &mut engine).unwrap();
    let counts: Vec<usize> = results
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.images().len())
        .collect();
    assert_eq!(counts, [4, 4, 2]);
    let text = output(&harness, "img-2");
    assert_eq!(
        text.matches("limit of 4 images per cell reached").count(),
        1,
        "{text}"
    );
    assert_eq!(
        text.matches("limit of 10 images per turn reached").count(),
        2,
        "{text}"
    );

    // The next turn starts with a full budget.
    let (mut engine, results) = Recording::new(&[shows(1)]);
    harness.run_turn(&mut task, "Encore", &mut engine).unwrap();
    assert_eq!(results.lock().unwrap()[0].images().len(), 1);
    harness.close_task(task).unwrap();
}

#[test]
fn an_image_over_the_limits_is_shrunk_with_pillow_and_refused_without() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness_with_flags(dir.path(), &[], Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "img-3", "HEAD").unwrap();
    let code = cell(
        r#"import importlib.util
print('pillow', importlib.util.find_spec('PIL') is not None)
try:
    orcharness.show(png(2000, 10), label='wide')
except HostError as error:
    print('refused:', error)
try:
    orcharness.show(b'<svg/>', label='svg')
except HostError as error:
    print('refused:', error)"#,
    );
    let (mut engine, results) = Recording::new(&[code]);
    harness.run_turn(&mut task, "Montre", &mut engine).unwrap();
    let text = output(&harness, "img-3");
    let shown = images(&results.lock().unwrap()[0]);
    if text.contains("pillow True") {
        assert_eq!(shown.len(), 1, "{text}");
        assert_eq!((shown[0].width, shown[0].height), (1568, 8));
    } else {
        assert!(shown.is_empty(), "{text}");
        assert!(
            text.contains("image of 2000x10 px, over the 1568 px limit")
                && text.contains("Pillow is not installed"),
            "{text}"
        );
    }
    assert!(
        text.contains("refused: not a complete PNG, JPEG, GIF or WebP image"),
        "{text}"
    );
    harness.close_task(task).unwrap();
}

#[test]
fn matplotlib_figures_reach_the_model_through_show_and_at_the_end_of_a_cell() {
    let Some(python) = python() else {
        return;
    };
    let has = std::process::Command::new(&python)
        .args(["-c", "import matplotlib"])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !has {
        orcharness_kernel::sandbox::testing::skip(format_args!(
            "matplotlib missing from {} (ORCHARNESS_KERNEL_PYTHON to give one)",
            python.display()
        ));
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness_with_flags(dir.path(), &[], Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "img-4", "HEAD").unwrap();
    let cells = [
        // Shown, then closed: plt.show() sends it at once.
        "import matplotlib.pyplot as plt\nplt.plot([1, 3, 2])\nplt.show()\nplt.close('all')".to_owned(),
        // Left open: sent at the end of the cell, then closed.
        "fig, ax = plt.subplots(figsize=(4, 3))\nax.bar(['a', 'b'], [2, 5])\nprint(plt.get_fignums())".to_owned(),
        "print('open', plt.get_fignums())".to_owned(),
    ];
    let (mut engine, results) = Recording::new(&cells);
    harness.run_turn(&mut task, "Trace", &mut engine).unwrap();
    let results = results.lock().unwrap();
    let sizes: Vec<Vec<(u32, u32)>> = results
        .iter()
        .map(|r| r.images().iter().map(|i| (i.width, i.height)).collect())
        .collect();
    assert_eq!(sizes, [vec![(640, 480)], vec![(400, 300)], vec![]]);
    assert_eq!(results[0].images()[0].label, "figure 1");
    let text = output(&harness, "img-4");
    assert!(text.contains("open []"), "{text}");
    assert!(!text.contains("non-interactive"), "{text}");
    assert_no_base64(&harness, "img-4");
    harness.close_task(task).unwrap();
}

#[test]
fn the_images_of_an_mcp_result_follow_the_same_path() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.mcp_servers =
        vec![
            orcharness_kernel::mcp::ServerSpec::parse(&super::search_mcp::fake_mcp_server())
                .unwrap(),
        ];
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "img-5", "HEAD").unwrap();
    let (mut engine, results) = Recording::new(&["print(tools.db.shot())".to_owned()]);
    harness.run_turn(&mut task, "Capture", &mut engine).unwrap();

    let shown = images(&results.lock().unwrap()[0]);
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].width, shown[0].height), (64, 48));
    assert_eq!(shown[0].label, "db/shot image 1");
    let text = output(&harness, "img-5");
    assert!(text.contains("screenshot"), "{text}");
    assert!(text.contains("base64 chars, shown to the model]"), "{text}");
    assert!(
        text.contains("not shown to the model: image of 4000x10 px, over the 1568 px limit"),
        "{text}"
    );
    let events = harness.journal().task_events("img-5").unwrap();
    let image = events.iter().find(|e| e.kind == "kernel.image").unwrap();
    assert_eq!(image.payload["source"], "mcp");
    assert_eq!(image.payload["sha256"], shown[0].sha256.as_str());
    let result = events
        .iter()
        .find(|e| e.kind == "host.result" && e.payload["method"] == "mcp.call")
        .unwrap();
    assert_eq!(
        result.payload["summary"]["orcharnessImages"][0]["sent"],
        true
    );
    assert_eq!(
        result.payload["summary"]["orcharnessImages"][1]["sent"],
        false
    );
    assert_no_base64(&harness, "img-5");
    harness.close_task(task).unwrap();
}
