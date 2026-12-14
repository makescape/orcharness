//! Images a cell shows the model (DEV-ESC-34): `orcharness.show`, the figures it
//! leaves open (sent by the kernel through `orcharness.show` too), and the images
//! of an MCP result. Each one is checked from its bytes ([`crate::image`]),
//! kept by its sha256 in the task's scratch directory, journaled without its
//! bytes (`kernel.image`), and bounded per cell and per turn. The engine gets
//! it with the result of `run_code`, after the text.
//!
//! An image is neither redacted nor read: a secret it shows reaches the model's
//! provider, like the pixels of any render. What orcharness judges is where it came
//! from (DEV-ESC-88): an image that leaves a secret context taints its task
//! ([`TaintSource::Image`], [`CellImages`]); see docs/agents/images.md.
use super::host::TurnHandler;
use crate::image::{decode_base64, ToolImage, MAX_IMAGES_PER_CELL, MAX_IMAGES_PER_TURN};
use crate::taint::{ImageFrom, TaintSource};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Images already attached in the turn that runs.
#[derive(Debug, Default)]
pub(super) struct ImageBudget {
    turn: u32,
    sent: usize,
}

impl ImageBudget {
    fn sent_in(&self, turn: u32) -> usize {
        if self.turn == turn {
            self.sent
        } else {
            0
        }
    }

    fn spend(&mut self, turn: u32) {
        self.sent = self.sent_in(turn) + 1;
        self.turn = turn;
    }
}

/// What one cell met of secrets, and the images it showed: an image shown by a
/// cell that met a secret, before or after it, came from a secret context.
#[derive(Debug, Default)]
pub(super) struct CellImages {
    /// The sources this cell met, known to the task before or not.
    met: Vec<TaintSource>,
    /// An image of this cell went to the model through `orcharness.show`.
    shown: bool,
    /// The image sources this cell added.
    added: Vec<TaintSource>,
}

impl CellImages {
    /// `named`: the files marked secret the cell's code names.
    pub(super) fn new(named: Vec<TaintSource>) -> Self {
        Self {
            met: named,
            ..Self::default()
        }
    }

    pub(super) fn met(&mut self, source: &TaintSource) {
        if !matches!(source, TaintSource::Image { .. }) && !self.met.contains(source) {
            self.met.push(source.clone());
        }
    }

    pub(super) fn shown(&mut self) {
        self.shown = true;
    }

    pub(super) fn added(&mut self, source: &TaintSource) {
        self.added.push(source.clone());
    }

    /// The source the cell rule asks for now, once per cell: an image was shown
    /// and a secret met, and no image of the cell is already a source.
    pub(super) fn due(&self) -> Option<TaintSource> {
        if !self.shown || !self.added.is_empty() || self.met.is_empty() {
            return None;
        }
        let file = self.met.iter().find_map(TaintSource::file);
        Some(TaintSource::Image {
            from: ImageFrom::Cell,
            file: file.map(str::to_owned),
        })
    }

    /// What the model reads after the cell's output when one of its images
    /// tainted the task.
    pub(super) fn note(&self) -> Option<String> {
        (!self.added.is_empty()).then(|| format!("[{}]", crate::taint::model_note(&self.added)))
    }
}

/// Where the images of a task are kept, by sha256: in its scratch directory,
/// out of the kernel's HOME (`scratch/home`), deleted with the task.
pub(super) fn images_dir(scratch: &Path) -> PathBuf {
    scratch.join("images")
}

/// `orcharness.show` params as the journal and the secret scan see them: the base64
/// itself is neither journaled nor scanned (four random letters of it can read
/// as an `AKIA` key).
pub(super) fn show_params_summary(params: &Value) -> Value {
    let mut summary = params.clone();
    if let Some(map) = summary.as_object_mut() {
        if let Some(data) = map.remove("data") {
            let chars = data.as_str().map_or(0, str::len);
            map.insert("base64Chars".into(), json!(chars));
        }
    }
    summary
}

/// An MCP result without the base64 of its image parts, for the secret scan.
pub(super) fn without_image_data(value: &Value) -> Value {
    let mut value = value.clone();
    for part in value["content"].as_array_mut().into_iter().flatten() {
        if part["type"] == "image" {
            if let Some(map) = part.as_object_mut() {
                map.remove("data");
            }
        }
    }
    value
}

impl TurnHandler<'_> {
    /// `orcharness.show`: `data` (base64 of the encoded image) and `label`.
    pub(super) fn show_image(&mut self, params: &Value) -> Result<Value, String> {
        let label = params
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("image");
        let data = params
            .get("data")
            .and_then(Value::as_str)
            .ok_or("missing `data` parameter")?;
        let image = ToolImage::check(decode_base64(data)?, label)?;
        let shown = self.attach(image, "show")?;
        // The kernel sends the path it read; the label is the path unless the
        // code chose one.
        let secret = ["path", "label"]
            .iter()
            .filter_map(|key| params.get(*key).and_then(Value::as_str))
            .find_map(crate::taint::secret_location);
        if let Some(file) = secret {
            self.taint_image(TaintSource::Image {
                from: ImageFrom::Path,
                file: Some(file),
            });
        }
        self.cell_images.shown();
        self.cell_image_due();
        Ok(shown)
    }

    /// An image of an MCP result whose parameters named a file marked secret:
    /// the server may have rendered it. Without that, the server's image is its
    /// own, whatever the task already met.
    pub(super) fn taint_mcp_images(&mut self, named: &[String], value: &Value) {
        let sent = value["orcharnessImages"]
            .as_array()
            .is_some_and(|outcomes| outcomes.iter().any(|o| o["sent"] == true));
        if !sent {
            return;
        }
        for file in named {
            self.taint_image(TaintSource::Image {
                from: ImageFrom::McpParams,
                file: Some(file.clone()),
            });
        }
    }

    /// The cell rule, as soon as it applies: a host call later in this cell is
    /// asked with the image named on its card.
    pub(super) fn cell_image_due(&mut self) {
        if let Some(source) = self.cell_images.due() {
            self.taint_image(source);
        }
    }

    fn taint_image(&mut self, source: TaintSource) {
        self.cell_images.added(&source);
        self.taint(source);
    }

    /// The images of an MCP result go to the model like `orcharness.show`'s; the
    /// kernel learns in `orcharnessImages` which ones did, and why not the others.
    pub(super) fn attach_mcp_images(&mut self, server: &str, tool: &str, value: &mut Value) {
        let mut outcomes = Vec::new();
        let parts = value["content"].as_array().cloned().unwrap_or_default();
        for (index, part) in parts.iter().enumerate() {
            if part["type"] != "image" {
                continue;
            }
            let label = format!("{server}/{tool} image {}", outcomes.len() + 1);
            let attached = part["data"]
                .as_str()
                .ok_or_else(|| "image part without `data`".to_owned())
                .and_then(decode_base64)
                .and_then(|data| ToolImage::check(data, &label))
                .and_then(|image| self.attach(image, "mcp"));
            outcomes.push(match attached {
                Ok(shown) => json!({ "part": index, "sent": true, "sha256": shown["sha256"] }),
                Err(reason) => json!({ "part": index, "sent": false, "reason": reason }),
            });
        }
        if !outcomes.is_empty() {
            value["orcharnessImages"] = json!(outcomes);
        }
    }

    /// Within the limits, kept on disk, journaled, then attached to the cell.
    fn attach(&mut self, image: ToolImage, source: &str) -> Result<Value, String> {
        if self.images.len() >= MAX_IMAGES_PER_CELL {
            return Err(format!(
                "limit of {MAX_IMAGES_PER_CELL} images per cell reached: show the others from a later cell"
            ));
        }
        if self.image_budget.sent_in(self.turn) >= MAX_IMAGES_PER_TURN {
            return Err(format!(
                "limit of {MAX_IMAGES_PER_TURN} images per turn reached: describe what is left in words"
            ));
        }
        let path = keep(&self.images_dir, &image)
            .map_err(|e| format!("the harness could not keep the image: {e}"))?;
        let mut payload = serde_json::to_value(&image).unwrap_or(Value::Null);
        payload["toolId"] = json!(self.tool_id);
        payload["source"] = json!(source);
        payload["path"] = json!(path);
        if !self.record("kernel.image", payload) {
            return Err("journal unavailable: image not sent".into());
        }
        self.image_budget.spend(self.turn);
        let reply = json!({
            "sha256": image.sha256, "mimeType": image.mime_type, "width": image.width,
            "height": image.height, "bytes": image.bytes, "label": image.label,
        });
        self.images.push(image);
        Ok(reply)
    }
}

/// Writes `images/<sha256>.<ext>` once, through a temporary file: a reader
/// never sees half an image, and the same image shown twice is kept once.
fn keep(dir: &Path, image: &ToolImage) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("{}.{}", image.sha256, image.format.extension()));
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(dir)?;
    let partial = dir.join(format!("{}.partial", image.sha256));
    let mut file = orcharness_kernel_platform::private_file(
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true),
    )
    .open(&partial)?;
    file.write_all(&image.data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_of_a_turn_starts_again_at_the_next_one() {
        let mut budget = ImageBudget::default();
        budget.spend(1);
        budget.spend(1);
        assert_eq!(budget.sent_in(1), 2);
        assert_eq!(budget.sent_in(2), 0);
        budget.spend(2);
        assert_eq!(budget.sent_in(2), 1);
    }

    #[test]
    fn an_image_of_a_cell_is_tied_to_a_secret_it_met_before_or_after_once() {
        let env = TaintSource::File {
            path: ".env".into(),
        };
        // A secret and no image, an image and no secret: nothing.
        let mut cell = CellImages::new(vec![env.clone()]);
        assert_eq!(cell.due(), None);
        let mut clean = CellImages::default();
        clean.shown();
        assert_eq!(clean.due(), None);
        assert_eq!(clean.note(), None);
        // The image first, the secret after: due then, without a file for a redaction.
        clean.met(&TaintSource::redacted("cell", None));
        assert_eq!(
            clean.due(),
            Some(TaintSource::Image {
                from: ImageFrom::Cell,
                file: None
            })
        );
        cell.shown();
        let due = cell.due().unwrap();
        assert_eq!(
            due,
            TaintSource::Image {
                from: ImageFrom::Cell,
                file: Some(".env".into())
            }
        );
        cell.added(&due);
        assert_eq!(cell.due(), None, "once per cell");
        assert!(cell.note().unwrap().starts_with(
            "[this task's context is tainted by an image shown to the model by a cell tainted by `.env`"
        ));
        // An image source is not a secret the cell met.
        let mut other = CellImages::default();
        other.met(&due);
        other.shown();
        assert_eq!(other.due(), None);
    }

    #[test]
    fn neither_the_journal_nor_the_secret_scan_sees_the_base64() {
        let params = json!({ "data": "QUtJQUFBQUFBQUFBQUFBQUFBQUE=", "label": "figure 1" });
        assert_eq!(
            show_params_summary(&params),
            json!({ "base64Chars": 28, "label": "figure 1" })
        );
        let result = json!({ "content": [
            { "type": "text", "text": "shot" },
            { "type": "image", "data": "AKIAAAAAAAAAAAAAAAAAAAAA", "mimeType": "image/png" },
        ] });
        let scanned = without_image_data(&result);
        assert!(scanned["content"][1].get("data").is_none());
        assert_eq!(scanned["content"][0]["text"], "shot");
        assert!(!crate::taint::value_holds_secret(&scanned));
    }

    #[test]
    fn an_image_is_kept_once_under_its_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let image = ToolImage::check(crate::image::tests::png_of(4, 4), "figure 1").unwrap();
        let images = images_dir(dir.path());
        keep(&images, &image).unwrap();
        keep(&images, &image).unwrap();
        let names: Vec<String> = std::fs::read_dir(&images)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [format!("{}.png", image.sha256)]);
        assert_eq!(
            std::fs::read(images.join(&names[0])).unwrap(),
            &image.data[..]
        );
    }
}
