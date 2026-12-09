// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! `--report`: a series run as JSON, for callers that read a file rather
//! than parse the summary on stdout (README, "Report file").

use std::path::{Path, PathBuf};

use dwg2gltf::files::Outcome;
use dwg2gltf::{Error, SeriesBlock, SeriesStats};
use serde_json::{Value, json};

/// The report format's version; a change a reader must know about counts
/// it up.
const VERSION: u32 = 1;

/// The record of one drawing of the run.
pub fn drawing(src: &Path, folder: &Path, outcome: Outcome<&SeriesStats, &Error>) -> Value {
    let (status, error, series) = match outcome {
        Outcome::Converted(s) => ("converted", None, Some(s)),
        // its first line: the counts are the blocks'
        Outcome::Error(e @ Error::EmptySeries(s)) => (
            "nothing to convert",
            e.to_string().lines().next().map(str::to_string),
            Some(&**s),
        ),
        Outcome::Error(e) => ("failed", Some(e.to_string()), None),
        Outcome::Failed(msg) => ("failed", Some(msg), None),
    };
    let mut warnings = series.map_or(vec![], |s| s.stats.warnings.clone());
    if series.is_some_and(|s| s.model_space) {
        warnings.push("model space has content too, which --seriesdwg does not export".into());
    }
    json!({
        "input": path(src),
        "folder": path(folder),
        "status": status,
        "error": error,
        "warnings": warnings,
        "blocks": series.map_or(vec![], |s| s.blocks.iter().map(block).collect()),
    })
}

fn block(b: &SeriesBlock) -> Value {
    let s = &b.stats;
    json!({
        "name": b.name,
        "status": if b.written { "written" } else { "without geometry" },
        "files": b.files.iter().map(|f| path(f)).collect::<Vec<_>>(),
        "triangles": s.triangles,
        "lines": s.lines,
        "instances": s.instances,
        "converted": s.converted,
        "repaired": s.repaired,
        "skipped": s.skipped,
        "warnings": s.warnings,
    })
}

fn path(p: &Path) -> String {
    p.display().to_string()
}

/// Write the report to `dst` whole or not at all (through `<dst>.tmp`).
pub fn write(dst: &Path, drawings: Vec<Value>) -> std::io::Result<()> {
    let report = json!({
        "report": "dwg2gltf series",
        "version": VERSION,
        "dwg2gltf": env!("CARGO_PKG_VERSION"),
        "drawings": drawings,
    });
    let mut text = serde_json::to_string_pretty(&report)?;
    text.push('\n');
    let mut tmp = dst.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, dst))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}
