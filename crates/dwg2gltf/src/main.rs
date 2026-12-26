// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Command line entry point: dwg2gltf INPUT... [-o OUTPUT]

use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::builder::PossibleValuesParser;
use clap::{Parser, ValueEnum};
use dwg2gltf::files::{self, batch, batch_reported, has_ext, same_file};
use dwg2gltf::model::UNIT_NAMES;
use dwg2gltf::{Options, QuadSplit};

mod report;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Glb,
    Gltf,
    Geo,
    Obj,
    Dwg,
    Egms,
}

impl Format {
    fn ext(self) -> &'static str {
        match self {
            Format::Glb => "glb",
            Format::Gltf => "gltf",
            Format::Geo => "geo",
            Format::Obj => "obj",
            Format::Dwg => "dwg",
            Format::Egms => "egms",
        }
    }
}

/// The file extensions -o can end in to name a file.
const OUT_EXTS: [&str; 6] = ["glb", "gltf", "geo", "obj", "dwg", "egms"];

/// Convert AutoCAD DWG files to glTF 2.0 (.glb/.gltf), OFML (.geo/.obj,
/// 2D symbols .egms) or single-block DWGs of their triangles.
#[derive(Parser)]
#[command(version = concat!(env!("CARGO_PKG_VERSION"), env!("DWG2GLTF_BUILD")))]
struct Args {
    /// DWG files or directories (searched recursively)
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Output file (single input) or directory
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Output format (default glb); an -o file ending in .glb, .gltf, .geo,
    /// .obj, .dwg or .egms picks it from the extension. geo and obj: OFML
    /// meshes, coordinates taken as meters unless --units is given, no
    /// lines. dwg: the GEO's triangles once each as a MESH, in meters (a
    /// single-block DWG). egms: the 2D content (lines, arcs, circles,
    /// ellipses, points, text) as an OFML 2D symbol, coordinates as for geo
    #[arg(long, value_enum)]
    format: Option<Format>,
    /// Drop wire geometry (lines, arcs, polylines)
    #[arg(long)]
    no_lines: bool,
    /// Keep OFML 2D plan symbols (outlines on "..._D2_..." layers),
    /// which are skipped by default
    #[arg(long)]
    plan_symbols: bool,
    /// Override drawing units (INSUNITS). auto: the drawing's units, but
    /// meters when it would be less than 1 cm across in millimeters,
    /// centimeters, decimeters, inches, feet or yards (OFML geometry stored
    /// in meters)
    #[arg(long, value_parser = PossibleValuesParser::new(UNIT_NAMES.map(|(name, _)| name).into_iter().chain(["auto"])))]
    units: Option<String>,
    /// Keep DWG Z-up axes instead of glTF Y-up
    #[arg(long)]
    z_up: bool,
    /// Compress: quantized, meshopt-coded geometry and WebP textures (for
    /// three.js, Babylon.js, model-viewer; not Blender 4.2)
    #[arg(long)]
    compress: bool,
    /// Series DWG (block library): write one file per named block with
    /// content (the blocks --list-blocks prints, also those other blocks
    /// insert), into a folder named after the drawing
    #[arg(long, visible_alias = "blocks")]
    seriesdwg: bool,
    /// With --seriesdwg: convert this block instead of all of them;
    /// repeatable, names compare ignoring case
    #[arg(long, value_name = "NAME", requires = "seriesdwg")]
    block: Vec<String>,
    /// With --seriesdwg: convert the blocks named in this file instead of
    /// all of them: UTF-8, one name per line as --list-blocks prints them
    /// (LF or CRLF, empty lines skipped)
    #[arg(
        long,
        value_name = "FILE",
        requires = "seriesdwg",
        conflicts_with = "block"
    )]
    blocks_file: Option<PathBuf>,
    /// With --seriesdwg: write a JSON report to this file at the end of the
    /// run, per drawing and per block (files, counts, warnings); see README
    #[arg(long, value_name = "FILE", requires = "seriesdwg")]
    report: Option<PathBuf>,
    /// With --seriesdwg and --format geo or obj: also write each block's
    /// single-block DWG (as --format dwg does) next to its file,
    /// <block>.dwg; with --format egms its 2D single-block DWG (the
    /// block's 2D entities as they are). A block gets both files or neither
    #[arg(long, requires = "seriesdwg")]
    with_dwg: bool,
    /// With --format obj: write the UVs the drawing stores on its meshes
    /// (EDWG_TEX_COORDS_2D, as gltf2dwg --keep-uvs writes them) as vt
    /// lines, unchanged (v upwards, no projection, no material transform),
    /// and faces f v/vt/vn. Only when every triangle has stored UVs; else
    /// the OBJ is written without vt and a warning on stderr names it
    #[arg(long)]
    obj_uvs: bool,
    /// With glb and gltf output: write the UVs the drawing stores on its
    /// meshes (as gltf2dwg --keep-uvs writes them) as TEXCOORD_0 also
    /// without a texture, for meshes whose triangles all have them. Without
    /// this option only textured materials get UVs
    #[arg(long)]
    glb_uvs: bool,
    /// Print the names of the drawing's named blocks with content, one per
    /// line, and write nothing
    #[arg(long, conflicts_with_all = ["seriesdwg", "output", "block", "format", "compress", "with_dwg", "blocks_file", "report", "quad_split", "obj_uvs", "glb_uvs"])]
    list_blocks: bool,
    /// Write the output even when nothing could be converted (by default
    /// that is an error and exit code 3)
    #[arg(long)]
    allow_empty: bool,
    /// How 4-cornered faces of 3DFACE, polyface, polygon mesh and MESH
    /// entities become two triangles. auto: along the diagonal that suits
    /// the face's shape best. fixed: as BricsCAD does, polyface, polygon
    /// mesh and MESH faces from their first to their third corner, 3DFACEs
    /// from the second to the fourth (the other diagonal only where that
    /// would turn a triangle over or leave one without area)
    #[arg(long, value_enum, default_value = "auto")]
    quad_split: QuadSplitArg,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum QuadSplitArg {
    Auto,
    Fixed,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(report) = &args.report
        && let Err(e) = report_path(report, &args)
    {
        eprintln!("error: --report {}: {e}", report.display());
        return ExitCode::from(2);
    }
    // a report left from an earlier run must not pass for this one's, also
    // when this one ends at its arguments
    if let Some(report) = &args.report
        && let Err(e) = std::fs::remove_file(report)
        && e.kind() != ErrorKind::NotFound
    {
        eprintln!("error: cannot remove {}: {e}", report.display());
        return ExitCode::from(2);
    }
    // known before converting, not after: a folder missing or read-only
    if let Some(report) = &args.report
        && let Err(e) = files::can_write(report)
    {
        eprintln!("error: cannot write {}: {e}", report.display());
        return ExitCode::from(2);
    }
    if args.list_blocks {
        return list_blocks(&args.inputs);
    }
    let out_format = args
        .output
        .as_deref()
        .filter(|o| has_ext(o, &OUT_EXTS))
        .and_then(|o| Format::from_str(&o.extension()?.to_string_lossy(), true).ok());
    let format = match (out_format, args.format) {
        (Some(o), Some(f)) if o != f => {
            eprintln!(
                "error: --format {} contradicts the output file {}",
                f.ext(),
                args.output.as_deref().unwrap().display()
            );
            return ExitCode::from(2);
        }
        (Some(f), _) | (None, Some(f)) => f,
        (None, None) => Format::Glb,
    };
    let egms = format == Format::Egms;
    if egms && let Some(e) = egms_refusal(&args) {
        eprintln!("error: {e}");
        return ExitCode::from(2);
    }
    let ofml = matches!(format, Format::Geo | Format::Obj | Format::Dwg);
    if ofml && args.compress {
        eprintln!("error: --compress does not apply to geo, obj and dwg output");
        return ExitCode::from(2);
    }
    if args.with_dwg && !matches!(format, Format::Geo | Format::Obj | Format::Egms) {
        eprintln!(
            "error: --with-dwg writes a DWG next to each .geo, .obj or .egms; \
             use --format geo, obj or egms"
        );
        return ExitCode::from(2);
    }
    if args.obj_uvs && format != Format::Obj {
        eprintln!("error: --obj-uvs writes vt lines to an OBJ; use --format obj");
        return ExitCode::from(2);
    }
    if args.glb_uvs && format != Format::Glb && format != Format::Gltf {
        eprintln!("error: --glb-uvs writes TEXCOORD_0 to a glTF; use --format glb or gltf");
        return ExitCode::from(2);
    }
    let units = args
        .units
        .as_deref()
        .and_then(|u| UNIT_NAMES.iter().find(|(name, _)| *name == u))
        .map(|&(_, v)| v);
    let options = Options {
        lines: !args.no_lines && !ofml,
        plan_symbols: args.plan_symbols,
        // OFML drawings hold meters whatever INSUNITS says
        units: if (ofml || egms) && args.units.is_none() {
            Some(6)
        } else {
            units
        },
        auto_units: args.units.as_deref() == Some("auto"),
        y_up: !args.z_up,
        compress: args.compress,
        allow_empty: args.allow_empty,
        block_origin: ofml || egms,
        with_dwg: args.with_dwg,
        obj_uvs: args.obj_uvs,
        glb_uvs: args.glb_uvs,
        quad_split: match args.quad_split {
            QuadSplitArg::Auto => QuadSplit::Auto,
            QuadSplitArg::Fixed => QuadSplit::Fixed,
        },
        ..Options::default()
    };
    let ext = format.ext();
    if args.seriesdwg {
        if args
            .output
            .as_deref()
            .is_some_and(|o| has_ext(o, &OUT_EXTS))
        {
            eprintln!("error: --seriesdwg writes a folder per drawing; -o must be a directory");
            return ExitCode::from(2);
        }
        let blocks = match &args.blocks_file {
            Some(file) => match blocks_file(file) {
                Ok(names) => names,
                Err(e) => {
                    eprintln!("error: --blocks-file {}: {e}", file.display());
                    return ExitCode::from(2);
                }
            },
            None => args.block.clone(),
        };
        let mut drawings = vec![];
        let code = batch_reported(
            &args.inputs,
            &["dwg"],
            args.output.as_deref(),
            &[],
            "",
            |src, dir| dwg2gltf::convert_series(src, dir, ext, &blocks, &options),
            is_empty,
            remove_series,
            |src, dir, outcome| {
                if args.report.is_some() {
                    drawings.push(report::drawing(src, dir, outcome));
                }
            },
        );
        // exit code 2 (no input, -o not usable) converted nothing: no report
        if let Some(path) = &args.report
            && code != ExitCode::from(2)
            && let Err(e) = report::write(path, drawings)
        {
            eprintln!("error: cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        return code;
    }
    batch(
        &args.inputs,
        &["dwg"],
        args.output.as_deref(),
        &OUT_EXTS,
        ext,
        |src, dst| dwg2gltf::convert(src, dst, &options),
        is_empty,
    )
}

/// Why the arguments do not go with `--format egms`, if they do not.
fn egms_refusal(args: &Args) -> Option<&'static str> {
    if args.compress {
        Some("--compress does not apply to egms output")
    } else if args.z_up {
        Some("--z-up does not apply to egms output (it is 2D)")
    } else if args.units.as_deref() == Some("auto") {
        Some("--units auto does not apply to egms output; name the drawing's unit")
    } else if args.quad_split != QuadSplitArg::Auto {
        Some("--quad-split does not apply to egms output (it has no triangles)")
    } else {
        None
    }
}

/// --list-blocks: the named blocks of the one drawing in `inputs`, one per
/// line on stdout. A closed stdout (`| head`) ends the listing quietly.
fn list_blocks(inputs: &[PathBuf]) -> ExitCode {
    let src = match inputs {
        [src] if src.is_file() => src,
        _ => {
            eprintln!("error: --list-blocks takes one drawing");
            return ExitCode::from(2);
        }
    };
    match dwg2gltf::list_blocks(src) {
        Ok(names) => {
            let mut out = std::io::stdout().lock();
            let written = names
                .iter()
                .try_for_each(|name| writeln!(out, "{name}"))
                .and_then(|()| out.flush());
            match written {
                Err(e) if e.kind() != ErrorKind::BrokenPipe => {
                    eprintln!("FAILED {}: {e}", src.display());
                    ExitCode::FAILURE
                }
                _ => ExitCode::SUCCESS,
            }
        }
        Err(e) => {
            eprintln!("FAILED {}: {e}", src.display());
            ExitCode::FAILURE
        }
    }
}

/// Refuse a `--report` path the run must not remove or write over: one
/// not ending in .json (which no output does), an input, the
/// `--blocks-file`.
fn report_path(report: &std::path::Path, args: &Args) -> Result<(), &'static str> {
    if !has_ext(report, &["json"]) {
        return Err("the report's name must end in .json");
    }
    if args.inputs.iter().any(|i| same_file(i, report)) {
        return Err("it is an input");
    }
    if args
        .blocks_file
        .as_deref()
        .is_some_and(|b| same_file(b, report))
    {
        return Err("it is the --blocks-file");
    }
    Ok(())
}

/// The block names in a `--blocks-file`: UTF-8 (a byte order mark is
/// skipped), one per line, LF or CRLF, empty lines skipped; at least one.
fn blocks_file(path: &std::path::Path) -> Result<Vec<String>, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data);
    let text = std::str::from_utf8(data).map_err(|e| format!("not UTF-8: {e}"))?;
    let names: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if names.is_empty() {
        return Err("names no block".into());
    }
    Ok(names)
}

/// Remove the files a series drawing wrote (its summary could not be
/// written), and its folder when that is empty then.
fn remove_series(dir: &std::path::Path, stats: &dwg2gltf::SeriesStats) -> String {
    for f in stats.blocks.iter().flat_map(|b| &b.files) {
        let _ = files::remove_retrying(f);
    }
    if std::fs::remove_dir(dir).is_ok() {
        format!("{} removed", dir.display())
    } else {
        format!("the files written in {} removed", dir.display())
    }
}

fn is_empty(e: &dwg2gltf::Error) -> bool {
    matches!(
        e,
        dwg2gltf::Error::Empty(_) | dwg2gltf::Error::EmptySeries(_)
    )
}
