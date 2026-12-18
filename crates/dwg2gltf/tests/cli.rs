// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line: GEO and OBJ output, --list-blocks and --block, run
//! through the real binary on drawings written with the DWG writer.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use dwg2gltf::dwg_writer::{Block, DwgBuilder, DwgVersion, MeshData, Style};

/// An axis-aligned box from `lo` to `hi` (mm), faces wound outwards.
fn cuboid(b: &mut DwgBuilder, block: Block, lo: [f64; 3], hi: [f64; 3], style: Style) {
    let vertices: Vec<[f64; 3]> = (0..8)
        .map(|i| {
            [
                if i & 1 == 0 { lo[0] } else { hi[0] },
                if i & 2 == 0 { lo[1] } else { hi[1] },
                if i & 4 == 0 { lo[2] } else { hi[2] },
            ]
        })
        .collect();
    #[rustfmt::skip]
    let faces = [
        4, 0, 2, 3, 1, // bottom
        4, 4, 5, 7, 6, // top
        4, 0, 1, 5, 4, // front
        4, 2, 6, 7, 3, // back
        4, 0, 4, 6, 2, // left
        4, 1, 3, 7, 5, // right
    ];
    let mesh = MeshData {
        vertices: &vertices,
        faces: &faces,
        normals: None,
        uvs: None,
        double_sided: None,
    };
    b.mesh(block, &mesh, style).unwrap();
}

/// A new empty folder for one test.
fn folder(name: &str) -> PathBuf {
    let dir = common::tempdir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `series.dwg` in `dir`: blocks "Leg", "Table B" (inserts "Leg"),
/// "Stuhl Ä" and "Empty" (no content); model space empty.
fn series(dir: &Path) -> PathBuf {
    let mut b = DwgBuilder::new(DwgVersion::R2018, 4).unwrap(); // mm
    let style = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let leg = b.block("Leg").unwrap();
    cuboid(&mut b, leg, [0.0; 3], [40.0, 40.0, 700.0], style);
    b.end_block(leg).unwrap();
    let table = b.block("Table B").unwrap();
    cuboid(
        &mut b,
        table,
        [0.0, 0.0, 700.0],
        [1200.0, 800.0, 730.0],
        style,
    );
    b.insert(
        table,
        "Leg",
        [0.0; 3],
        [1.0; 3],
        0.0,
        [0.0, 0.0, 1.0],
        style,
    )
    .unwrap();
    b.end_block(table).unwrap();
    let chair = b.block("Stuhl Ä").unwrap();
    cuboid(&mut b, chair, [0.0; 3], [450.0, 450.0, 450.0], style);
    b.end_block(chair).unwrap();
    let empty = b.block("Empty").unwrap();
    b.end_block(empty).unwrap();
    let path = dir.join("series.dwg");
    std::fs::write(&path, b.encode().unwrap()).unwrap();
    path
}

/// `laid_out.dwg` in `dir`: a block library whose model space lays its
/// articles out, an INSERT of each ("Table B", which inserts "Leg", and
/// "Chair"), next to a line.
fn laid_out_series(dir: &Path) -> PathBuf {
    let mut b = DwgBuilder::new(DwgVersion::R2018, 4).unwrap(); // mm
    let style = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let leg = b.block("Leg").unwrap();
    cuboid(&mut b, leg, [0.0; 3], [40.0, 40.0, 700.0], style);
    b.end_block(leg).unwrap();
    let table = b.block("Table B").unwrap();
    cuboid(
        &mut b,
        table,
        [0.0, 0.0, 700.0],
        [1200.0, 800.0, 730.0],
        style,
    );
    let up = [0.0, 0.0, 1.0];
    b.insert(table, "Leg", [0.0; 3], [1.0; 3], 0.0, up, style)
        .unwrap();
    b.end_block(table).unwrap();
    let chair = b.block("Chair").unwrap();
    cuboid(&mut b, chair, [0.0; 3], [450.0, 450.0, 450.0], style);
    b.end_block(chair).unwrap();
    let ms = b.model_space();
    b.insert(ms, "Table B", [0.0; 3], [1.0; 3], 0.0, up, style)
        .unwrap();
    b.insert(ms, "Chair", [2000.0, 0.0, 0.0], [1.0; 3], 0.0, up, style)
        .unwrap();
    b.line(ms, [0.0; 3], [3000.0, 0.0, 0.0], style).unwrap();
    let path = dir.join("laid_out.dwg");
    std::fs::write(&path, b.encode().unwrap()).unwrap();
    path
}

/// `model.dwg` in `dir`: one box 1×2×3 in model space.
fn model(dir: &Path) -> PathBuf {
    let mut b = DwgBuilder::new(DwgVersion::R2018, 4).unwrap(); // mm
    let style = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let ms = b.model_space();
    cuboid(&mut b, ms, [0.0; 3], [1.0, 2.0, 3.0], style);
    let path = dir.join("model.dwg");
    std::fs::write(&path, b.encode().unwrap()).unwrap();
    path
}

/// `grid.dwg` in `dir`: an `n`×`n` grid of quads (1 mm each), in model
/// space and as block "Grid", next to block "Leg" (a box): a GEO of some
/// hundred KB from a small drawing.
#[cfg(target_os = "linux")]
fn grid(dir: &Path, n: usize) -> PathBuf {
    let mut b = DwgBuilder::new(DwgVersion::R2018, 4).unwrap(); // mm
    let style = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let vertices: Vec<[f64; 3]> = (0..=n)
        .flat_map(|i| (0..=n).map(move |j| [i as f64, j as f64, ((i * j) % 7) as f64]))
        .collect();
    let at = |i: usize, j: usize| (i * (n + 1) + j) as u32;
    let faces: Vec<u32> = (0..n)
        .flat_map(|i| {
            (0..n).flat_map(move |j| [4, at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)])
        })
        .collect();
    let mesh = MeshData {
        vertices: &vertices,
        faces: &faces,
        normals: None,
        uvs: None,
        double_sided: None,
    };
    let leg = b.block("Leg").unwrap();
    cuboid(&mut b, leg, [0.0; 3], [40.0, 40.0, 700.0], style);
    b.end_block(leg).unwrap();
    let block = b.block("Grid").unwrap();
    b.mesh(block, &mesh, style).unwrap();
    b.end_block(block).unwrap();
    let ms = b.model_space();
    b.mesh(ms, &mesh, style).unwrap();
    let path = dir.join("grid.dwg");
    std::fs::write(&path, b.encode().unwrap()).unwrap();
    path
}

/// `args` run in `dir` with files limited to `kb` KB, and writing past
/// that an error (EFBIG) rather than a signal: a full disk.
#[cfg(target_os = "linux")]
fn run_on_full_disk(dir: &Path, kb: u64, args: &[&str]) -> Output {
    Command::new("bash")
        .current_dir(dir)
        .arg("-c")
        .arg(format!("trap '' XFSZ; ulimit -f {kb}; exec \"$0\" \"$@\""))
        .arg(env!("CARGO_BIN_EXE_dwg2gltf"))
        .args(args)
        .output()
        .unwrap()
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dwg2gltf"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

/// The names of the files in `dir`, sorted (not recursive).
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether the first line of a GEO file is `<n> <m> 1`.
fn geo_header(text: &str) -> bool {
    let fields: Vec<&str> = text.lines().next().unwrap_or("").split(' ').collect();
    fields.len() == 3
        && fields[0].parse::<usize>().is_ok()
        && fields[1].parse::<usize>().is_ok()
        && fields[2] == "1"
}

/// The second number of every vertex line of a GEO file.
fn geo_ys(text: &str) -> Vec<String> {
    let mut lines = text.lines();
    let count: usize = lines
        .next()
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    lines
        .take(count)
        .map(|l| l.split(' ').nth(1).unwrap().to_string())
        .collect()
}

#[test]
fn list_blocks_prints_the_named_blocks() {
    let dir = folder("list");
    series(&dir);
    let out = run(&dir, &["--list-blocks", "series.dwg"]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let mut names: Vec<&str> = stdout.lines().collect();
    names.sort();
    assert_eq!(names, ["Leg", "Stuhl Ä", "Table B"]);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn series_geo_writes_every_named_block() {
    let dir = folder("series_geo");
    series(&dir);
    let out = run(
        &dir,
        &["--seriesdwg", "series.dwg", "--format", "geo", "-o", "out"],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let folder = dir.join("out/series");
    // Leg too, which Table B inserts; not the empty block
    for name in ["Leg.geo", "Table B.geo", "Stuhl Ä.geo"] {
        let text = std::fs::read_to_string(folder.join(name)).unwrap();
        assert!(geo_header(&text), "{name}: {text}");
        assert!(text.ends_with("\r\n"), "{name}");
    }
    assert_eq!(files(&folder).len(), 3);
}

#[test]
fn series_geo_writes_the_blocks_model_space_lays_out() {
    let dir = folder("laid_out");
    laid_out_series(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "laid_out.dwg",
            "--format",
            "geo",
            "-o",
            "out",
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(
        files(&dir.join("out/laid_out")),
        ["Chair.geo", "Leg.geo", "Table B.geo"]
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        format!("{stdout}{stderr}").contains("model space has content too"),
        "{stdout}{stderr}"
    );
}

#[test]
fn block_picks_an_inserted_block() {
    let dir = folder("block");
    series(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "series.dwg",
            "--format",
            "geo",
            "-o",
            "out",
            "--block",
            "leg",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(files(&dir.join("out/series")), ["Leg.geo"]);
}

#[test]
fn block_with_a_space_in_its_name_is_written() {
    // one argument holding the space; a caller that splits it at the
    // space passes a block name that does not exist and a stray input
    let dir = folder("block_space");
    series(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "series.dwg",
            "--format",
            "geo",
            "-o",
            "out",
            "--block",
            "table b",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(files(&dir.join("out/series")), ["Table B.geo"]);
}

#[test]
fn unknown_block_fails() {
    let dir = folder("unknown");
    series(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "series.dwg",
            "--format",
            "geo",
            "-o",
            "out",
            "--block",
            "Nope",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no block named \"Nope\""), "{stderr}");
}

#[test]
fn geo_takes_coordinates_as_meters() {
    let dir = folder("meters");
    series(&dir);
    let args = [
        "--seriesdwg",
        "series.dwg",
        "--block",
        "Leg",
        "--format",
        "geo",
    ];
    let out = run(&dir, &[&args[..], &["-o", "m"]].concat());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(dir.join("m/series/Leg.geo")).unwrap();
    assert!(geo_ys(&text).iter().any(|y| y == "700"), "{text}");

    let out = run(&dir, &[&args[..], &["-o", "mm", "--units", "mm"]].concat());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(dir.join("mm/series/Leg.geo")).unwrap();
    assert!(geo_ys(&text).iter().any(|y| y == "0.7"), "{text}");
}

#[test]
fn output_extension_picks_the_format() {
    let dir = folder("extension");
    model(&dir);
    let out = run(&dir, &["model.dwg", "-o", "x.GEO"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(dir.join("x.GEO")).unwrap();
    assert!(geo_header(&text), "{text}");

    let out = run(&dir, &["model.dwg", "-o", "y.obj"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(dir.join("y.obj")).unwrap();
    for prefix in ["v ", "vn ", "f "] {
        assert!(
            text.lines().any(|l| l.starts_with(prefix)),
            "{prefix}: {text}"
        );
    }
}

#[test]
fn argument_errors_exit_2() {
    let dir = folder("errors");
    series(&dir);
    model(&dir);
    for args in [
        &["model.dwg", "-o", "x.obj", "--format", "geo"][..],
        &["model.dwg", "--format", "geo", "--compress"],
        &["--seriesdwg", "series.dwg", "-o", "x.geo"],
        &["--list-blocks", "series.dwg", "model.dwg"],
        &["model.dwg", "--block", "Leg"],
    ] {
        let out = run(&dir, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(files(&dir), ["model.dwg", "series.dwg"], "{args:?}");
    }
}

#[test]
fn list_blocks_refuses_options_it_would_ignore() {
    let dir = folder("list_conflicts");
    series(&dir);
    for extra in [
        &["--format", "geo"][..],
        &["--compress"],
        &["--block", "Leg"],
        &["-o", "x"],
        &["--quad-split", "fixed"],
    ] {
        let args = [&["--list-blocks", "series.dwg"][..], extra].concat();
        let out = run(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    // options without a rule here are accepted
    let out = run(
        &dir,
        &["--list-blocks", "series.dwg", "--units", "mm", "--z-up"],
    );
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn quad_split_auto_is_the_default() {
    let dir = folder("quad_split");
    model(&dir);
    for (out, extra) in [
        ("plain.glb", &[][..]),
        ("auto.glb", &["--quad-split", "auto"]),
        ("fixed.glb", &["--quad-split", "fixed"]),
        ("plain.geo", &[]),
        ("fixed.geo", &["--quad-split", "fixed"]),
        ("plain.dwg", &[]),
        ("fixed.dwg", &["--quad-split", "fixed"]),
    ] {
        let args = [&["model.dwg", "-o", out][..], extra].concat();
        let o = run(&dir, &args);
        assert_eq!(o.status.code(), Some(0), "{args:?}");
    }
    let read = |f: &str| std::fs::read(dir.join(f)).unwrap();
    assert_eq!(read("plain.glb"), read("auto.glb"));
    // the cuboid's MESH squares: auto splits them along 1-3, fixed along
    // 0-2, so the option reaches every format with triangles
    for ext in ["glb", "geo", "dwg"] {
        let (plain, fixed) = (read(&format!("plain.{ext}")), read(&format!("fixed.{ext}")));
        assert_ne!(plain, fixed, "{ext}");
    }
    let o = run(&dir, &["model.dwg", "--quad-split", "diagonal"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn glb_is_still_the_default() {
    let dir = folder("default");
    model(&dir);
    let out = run(&dir, &["model.dwg"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("model.glb").exists());
}

/// A summary that cannot be written (stdout on a full disk, as the
/// production application's stdout file is on a full temp drive) fails
/// the drawing: its output is removed again, stderr says why, the exit
/// code is 1. It panicked (exit 101) after writing the output.
#[cfg(target_os = "linux")]
#[test]
fn summary_not_written_fails_the_drawing() {
    let dir = folder("stdout-full");
    model(&dir);
    let out = Command::new(env!("CARGO_BIN_EXE_dwg2gltf"))
        .current_dir(&dir)
        .args(["model.dwg", "-o", "model.geo"])
        .stdout(std::fs::File::create("/dev/full").unwrap())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("FAILED model.dwg: cannot write the summary to stdout: ")
            && stderr.contains("model.geo removed"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(files(&dir), ["model.dwg"]);
}

/// An output that cannot be written (an existing read-only file) is named
/// in the message, not only the drawing: "Permission denied" alone did
/// not say which file. The reason is the system's error.
#[cfg(unix)]
#[test]
fn output_not_writable_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("read-only");
    model(&dir);
    let geo = dir.join("model.geo");
    std::fs::write(&geo, "old").unwrap();
    std::fs::set_permissions(&geo, std::fs::Permissions::from_mode(0o444)).unwrap();
    let out = run(&dir, &["model.dwg", "-o", "model.geo"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("FAILED model.dwg: cannot write model.geo: "),
        "{stderr}"
    );
    // the system's error, not one made up
    assert!(stderr.contains("(os error "), "{stderr}");
    assert_eq!(std::fs::read_to_string(&geo).unwrap(), "old");
}

/// A block with nothing to show gets no file with `--seriesdwg`, with
/// `--allow-empty` or without: without, a series whose chosen blocks are
/// all empty is exit code 3 and leaves no folder; with it, exit code 0,
/// the block listed as without geometry and still no file.
#[test]
fn empty_series_block_gets_no_file() {
    let dir = folder("empty_block");
    series(&dir);
    let args = ["--seriesdwg", "series.dwg", "--format", "geo", "-o", "out"];
    let out = run(&dir, &[&args[..], &["--block", "Empty"]].concat());
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(files(&dir.join("out")), Vec::<String>::new());
    let out = run(
        &dir,
        &[&args[..], &["--block", "Empty", "--allow-empty"]].concat(),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.contains("blocks: 0 written, 1 without geometry (Empty)"),
        "{stdout}"
    );
    assert_eq!(files(&dir.join("out/series")), Vec::<String>::new());
}

/// Once the summary cannot be written, the run stops: the drawings after
/// it are not converted (each was converted, written and removed again),
/// and one line says how many were left.
#[cfg(target_os = "linux")]
#[test]
fn run_stops_when_stdout_cannot_be_written() {
    let dir = folder("stdout-full-many");
    let first = model(&dir);
    for name in ["b.dwg", "c.dwg"] {
        std::fs::copy(&first, dir.join(name)).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_dwg2gltf"))
        .current_dir(&dir)
        .args(["model.dwg", "b.dwg", "c.dwg", "--format", "geo"])
        .stdout(std::fs::File::create("/dev/full").unwrap())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{stderr}");
    assert!(lines[0].starts_with("FAILED model.dwg: cannot write the summary to stdout: "));
    assert_eq!(
        lines[1],
        "error: stdout cannot be written; 2 inputs not converted"
    );
    assert_eq!(files(&dir), ["b.dwg", "c.dwg", "model.dwg"]);
}

/// `--with-dwg`: every block gets its GEO and its single-block DWG, the
/// summary is the one without it, and the DWG converts back to the
/// block's GEO byte for byte (its triangles once, in block coordinates,
/// meters).
#[test]
fn series_with_dwg_writes_a_dwg_next_to_each_geo() {
    let dir = folder("with_dwg");
    series(&dir);
    let args = ["--seriesdwg", "series.dwg", "--format", "geo", "-o"];
    let plain = run(&dir, &[&args[..], &["plain"]].concat());
    let out = run(&dir, &[&args[..], &["out", "--with-dwg"]].concat());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let folder = dir.join("out/series");
    assert_eq!(
        files(&folder),
        [
            "Leg.dwg",
            "Leg.geo",
            "Stuhl Ä.dwg",
            "Stuhl Ä.geo",
            "Table B.dwg",
            "Table B.geo"
        ]
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).replace("out", "plain"),
        String::from_utf8_lossy(&plain.stdout)
    );
    let back = run(
        &dir,
        &[
            "out/series/Leg.dwg",
            "out/series/Table B.dwg",
            "out/series/Stuhl Ä.dwg",
            "--format",
            "geo",
            "-o",
            "back",
        ],
    );
    assert_eq!(back.status.code(), Some(0));
    for name in ["Leg.geo", "Table B.geo", "Stuhl Ä.geo"] {
        assert_eq!(
            std::fs::read(dir.join("back").join(name)).unwrap(),
            std::fs::read(folder.join(name)).unwrap(),
            "{name}"
        );
        // the GEOs are the ones without --with-dwg
        assert_eq!(
            std::fs::read(dir.join("plain/series").join(name)).unwrap(),
            std::fs::read(folder.join(name)).unwrap(),
            "{name}"
        );
    }
}

/// `--obj-uvs` in a series with `--with-dwg`: a block whose MESH stores
/// UVs gets `vt` lines, a block without them its OBJ as before and a
/// warning naming it; both get their DWG.
#[test]
fn series_obj_uvs_writes_vt_where_every_triangle_has_uvs() {
    let dir = folder("obj_uvs");
    let mut b = DwgBuilder::new(DwgVersion::R2018, 6).unwrap();
    let style = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let top = b.block("Top").unwrap();
    let vertices = [
        [0.0, 0.0, 0.7],
        [1.2, 0.0, 0.7],
        [1.2, 0.8, 0.7],
        [0.0, 0.8, 0.7],
    ];
    let uvs = [[-0.375, 1.0], [0.375, 1.0], [0.375, 1.8], [-0.375, 1.8]];
    let mesh = MeshData {
        vertices: &vertices,
        faces: &[4, 0, 1, 2, 3],
        normals: None,
        uvs: Some(&uvs),
        double_sided: None,
    };
    b.mesh(top, &mesh, style).unwrap();
    b.end_block(top).unwrap();
    let leg = b.block("Leg").unwrap();
    cuboid(&mut b, leg, [0.0; 3], [0.04, 0.04, 0.7], style);
    b.end_block(leg).unwrap();
    std::fs::write(dir.join("series.dwg"), b.encode().unwrap()).unwrap();
    let args = ["--seriesdwg", "series.dwg", "--format", "obj", "-o"];
    let plain = run(&dir, &[&args[..], &["plain", "--with-dwg"]].concat());
    assert_eq!(plain.status.code(), Some(0));
    let out = run(
        &dir,
        &[&args[..], &["out", "--with-dwg", "--obj-uvs"]].concat(),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let folder = dir.join("out/series");
    assert_eq!(files(&folder), ["Leg.dwg", "Leg.obj", "Top.dwg", "Top.obj"]);
    let leg_obj = folder.join("Leg.obj");
    assert!(
        stderr.contains(&format!(
            "warning: {}: not every triangle has stored UVs",
            Path::new("out/series/Leg.obj").display()
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("Top.obj"), "{stderr}");
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();
    assert_eq!(read(&leg_obj), read(&dir.join("plain/series/Leg.obj")));
    let text = read(&folder.join("Top.obj"));
    let vt: Vec<&str> = text.lines().filter(|l| l.starts_with("vt ")).collect();
    let mut vt_sorted = vt.clone();
    vt_sorted.sort();
    assert_eq!(
        vt_sorted,
        [
            "vt -0.375000 1.000000",
            "vt -0.375000 1.800000",
            "vt 0.375000 1.000000",
            "vt 0.375000 1.800000"
        ],
        "{text}"
    );
    assert_eq!(text.lines().filter(|l| l.starts_with("v ")).count(), 4);
    assert!(text.contains("\nf 1/1/1 "), "{text}");
}

/// `--format dwg` writes the single-block DWG alone, for blocks or for a
/// whole drawing; never over its own input.
#[test]
fn format_dwg_writes_only_the_dwg() {
    let dir = folder("format_dwg");
    series(&dir);
    model(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "series.dwg",
            "--format",
            "dwg",
            "--block",
            "Leg",
            "-o",
            "out",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(files(&dir.join("out/series")), ["Leg.dwg"]);
    let out = run(&dir, &["model.dwg", "-o", "box.dwg"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(dir.join("box.dwg").is_file());
    // next to the input it would be the input
    let before = std::fs::read(dir.join("model.dwg")).unwrap();
    let out = run(&dir, &["model.dwg", "--format", "dwg"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "FAILED model.dwg: the output model.dwg is the input; pass -o\n"
    );
    assert_eq!(std::fs::read(dir.join("model.dwg")).unwrap(), before);
}

#[test]
fn with_dwg_argument_errors_exit_2() {
    let dir = folder("with_dwg_errors");
    series(&dir);
    model(&dir);
    for args in [
        &["model.dwg", "--format", "geo", "--with-dwg"][..],
        &["--seriesdwg", "series.dwg", "--with-dwg"],
        &["--seriesdwg", "series.dwg", "--format", "dwg", "--with-dwg"],
        &["--seriesdwg", "series.dwg", "--format", "dwg", "--compress"],
        &["--list-blocks", "series.dwg", "--with-dwg"],
    ] {
        let out = run(&dir, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(files(&dir), ["model.dwg", "series.dwg"], "{args:?}");
    }
}

/// A block whose DWG cannot be written gets no GEO either, and the reverse:
/// the drawing fails (exit code 1) naming the file, and no part of the
/// block's pair, nor a temporary file, is left.
/// A block gets both files or neither, and a drawing that fails leaves
/// none of its files: the blocks written before the failure are removed
/// again.
#[test]
fn block_gets_both_files_or_neither() {
    for (blocked, other) in [("Leg.dwg", "Leg.geo"), ("Leg.geo", "Leg.dwg")] {
        let dir = folder(&format!("pair-{blocked}"));
        series(&dir);
        // a folder where the file would go
        let folder = dir.join("out/series");
        std::fs::create_dir_all(folder.join(blocked)).unwrap();
        let out = run(
            &dir,
            &[
                "--seriesdwg",
                "series.dwg",
                "--format",
                "geo",
                "--with-dwg",
                "--block",
                "Stuhl Ä",
                "--block",
                "Leg",
                "-o",
                "out",
            ],
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.starts_with(&format!(
                "FAILED series.dwg: cannot write {}: ",
                Path::new("out/series").join(blocked).display()
            )),
            "{stderr}"
        );
        assert!(out.stdout.is_empty());
        // the chair's pair, written before, is gone again too
        assert_eq!(files(&folder), [blocked], "{other}");
    }
}

/// The `--report` file of a run (JSON).
fn report(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `--report`: one record per drawing and, in the order asked for, per
/// block: its name as in the drawing, whether it was written, the files
/// written for it, its own counts. The selection comes from a
/// `--blocks-file` (CRLF, a byte order mark, a name in another case, a
/// non-ASCII name). Stdout is the same as without the report.
#[test]
fn report_lists_every_block_with_its_files() {
    let dir = folder("report");
    series(&dir);
    std::fs::write(
        dir.join("blocks.txt"),
        "\u{feff}table b\r\nStuhl Ä\r\n\r\nEmpty\n",
    )
    .unwrap();
    let args = [
        "--seriesdwg",
        "series.dwg",
        "--format",
        "geo",
        "--with-dwg",
        "-o",
        "out",
        "--blocks-file",
        "blocks.txt",
    ];
    let plain = run(&dir, &args);
    let out = run(&dir, &[&args[..], &["--report", "r.json"]].concat());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, plain.stdout);
    assert_eq!(files(&dir), ["blocks.txt", "out", "r.json", "series.dwg"]);
    let r = report(&dir.join("r.json"));
    assert_eq!(r["report"], "dwg2gltf series");
    assert_eq!(r["version"], 1);
    let drawings = r["drawings"].as_array().unwrap();
    assert_eq!(drawings.len(), 1);
    let d = &drawings[0];
    assert_eq!(d["input"], "series.dwg");
    assert_eq!(
        d["folder"],
        Path::new("out").join("series").display().to_string()
    );
    assert_eq!(d["status"], "converted");
    assert_eq!(d["error"], serde_json::Value::Null);
    let blocks = d["blocks"].as_array().unwrap();
    let summary: Vec<(&str, &str, Vec<&str>)> = blocks
        .iter()
        .map(|b| {
            let files = b["files"].as_array().unwrap();
            let files = files.iter().map(|f| f.as_str().unwrap()).collect();
            (
                b["name"].as_str().unwrap(),
                b["status"].as_str().unwrap(),
                files,
            )
        })
        .collect();
    let file = |name: &str| Path::new("out/series").join(name).display().to_string();
    let (table_geo, table_dwg) = (file("Table B.geo"), file("Table B.dwg"));
    let (chair_geo, chair_dwg) = (file("Stuhl Ä.geo"), file("Stuhl Ä.dwg"));
    assert_eq!(
        summary,
        [
            ("Table B", "written", vec![&table_geo[..], &table_dwg[..]]),
            ("Stuhl Ä", "written", vec![&chair_geo[..], &chair_dwg[..]]),
            ("Empty", "without geometry", vec![]),
        ]
    );
    for f in [&table_geo, &table_dwg, &chair_geo, &chair_dwg] {
        assert!(dir.join(f).is_file(), "{f}");
    }
    // Table B: its top and the Leg it inserts
    assert_eq!(blocks[0]["triangles"], 24);
    assert_eq!(blocks[0]["instances"], 1);
    assert_eq!(blocks[0]["converted"]["MESH"], 2);
    assert_eq!(blocks[1]["triangles"], 12);
    assert_eq!(blocks[2]["triangles"], 0);
    for b in blocks {
        for key in ["repaired", "skipped"] {
            assert!(b[key].is_object(), "{key}");
        }
        assert!(b["warnings"].is_array());
        // EGMS only
        assert!(b.get("layers").is_none());
    }
}

/// The report is written when nothing was converted too: a selection
/// without anything to show (exit code 3, each block without geometry) and
/// a name the drawing does not have (exit code 1, the drawing failed).
#[test]
fn report_of_runs_that_convert_nothing() {
    let dir = folder("report_nothing");
    series(&dir);
    let args = ["--seriesdwg", "series.dwg", "--format", "geo", "-o", "out"];
    let out = run(
        &dir,
        &[&args[..], &["--block", "Empty", "--report", "r.json"]].concat(),
    );
    assert_eq!(out.status.code(), Some(3));
    let d = &report(&dir.join("r.json"))["drawings"][0];
    assert_eq!(d["status"], "nothing to convert");
    assert!(
        d["error"]
            .as_str()
            .unwrap()
            .starts_with("nothing to convert")
    );
    assert_eq!(d["blocks"][0]["name"], "Empty");
    assert_eq!(d["blocks"][0]["status"], "without geometry");

    let out = run(
        &dir,
        &[
            &args[..],
            &["--block", "Leg", "--block", "Nope", "--report", "r.json"],
        ]
        .concat(),
    );
    assert_eq!(out.status.code(), Some(1));
    let d = &report(&dir.join("r.json"))["drawings"][0];
    assert_eq!(d["status"], "failed");
    assert_eq!(
        d["error"],
        "no block named \"Nope\" in the drawing (--list-blocks shows them)"
    );
    assert_eq!(d["blocks"], serde_json::json!([]));
}

/// `--blocks-file`: the selection in a UTF-8 file, one name per line (a
/// byte order mark, CRLF, empty lines, a name in another case, a
/// non-ASCII name), as `--block` gives it.
#[test]
fn blocks_file_selects_blocks() {
    let dir = folder("blocks_file");
    series(&dir);
    std::fs::write(
        dir.join("blocks.txt"),
        "\u{feff}table b\r\nStuhl Ä\r\n\r\nEmpty\n",
    )
    .unwrap();
    let args = ["--seriesdwg", "series.dwg", "--format", "geo", "-o"];
    let out = run(
        &dir,
        &[&args[..], &["out", "--blocks-file", "blocks.txt"]].concat(),
    );
    assert_eq!(out.status.code(), Some(0));
    let by_arg = [
        "--block", "table b", "--block", "Stuhl Ä", "--block", "Empty",
    ];
    let plain = run(&dir, &[&args[..], &["out"], &by_arg[..]].concat());
    assert_eq!(out.stdout, plain.stdout);
    assert_eq!(
        files(&dir.join("out/series")),
        ["Stuhl Ä.geo", "Table B.geo"]
    );
}

#[test]
fn blocks_file_errors_exit_2() {
    let dir = folder("blocks_file_errors");
    series(&dir);
    std::fs::write(dir.join("none.txt"), "\r\n\n").unwrap();
    std::fs::write(dir.join("latin1.txt"), b"Stuhl \xC4\n").unwrap();
    std::fs::write(dir.join("ok.txt"), "Leg\n").unwrap();
    let args = ["--seriesdwg", "series.dwg", "--format", "geo", "-o", "out"];
    for extra in [
        &["--blocks-file", "none.txt"][..],
        &["--blocks-file", "latin1.txt"],
        &["--blocks-file", "missing.txt"],
        &["--blocks-file", "ok.txt", "--block", "Leg"],
    ] {
        let out = run(&dir, &[&args[..], extra].concat());
        assert_eq!(out.status.code(), Some(2), "{extra:?}");
        assert!(!dir.join("out").exists(), "{extra:?}");
    }
    // a report is of a series run
    let out = run(&dir, &["model.dwg", "--report", "r.json"]);
    assert_eq!(out.status.code(), Some(2));
}

/// An output that the disk cannot take whole is not left half written
/// under its name: the GEO of a single-file run, and with `--with-dwg` a
/// block whose DWG fits and whose GEO does not gets neither.
#[cfg(target_os = "linux")]
#[test]
fn full_disk_leaves_no_partial_file() {
    let dir = folder("full-disk");
    grid(&dir, 60);
    let out = run_on_full_disk(&dir, 16, &["grid.dwg", "-o", "grid.geo"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("FAILED grid.dwg: cannot write grid.geo: "),
        "{stderr}"
    );
    assert_eq!(files(&dir), ["grid.dwg"]);
    // the DWG fits, the GEO does not
    let args = [
        "--seriesdwg",
        "grid.dwg",
        "--format",
        "geo",
        "--with-dwg",
        "--block",
        "Grid",
        "-o",
    ];
    assert!(
        run(&dir, &[&args[..], &["whole"]].concat())
            .status
            .success()
    );
    let size = |ext| {
        std::fs::metadata(dir.join("whole/grid/Grid").with_extension(ext))
            .unwrap()
            .len()
    };
    let (dwg, geo) = (size("dwg"), size("geo"));
    assert!(dwg / 1024 + 2 < geo / 1024, "{dwg} {geo}");
    let out = run_on_full_disk(&dir, dwg / 1024 + 1, &[&args[..], &["out"]].concat());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("FAILED grid.dwg: cannot write out/grid/Grid.geo: "),
        "{stderr}"
    );
    assert_eq!(files(&dir.join("out")), Vec::<String>::new());
}

/// A block name as long as a file name can be (with `.geo`) is written
/// with `--with-dwg` as without: the temporary file does not lengthen it.
#[test]
fn longest_block_name_works_with_dwg() {
    let dir = folder("long-name");
    let name = "L".repeat(250);
    let mut b = DwgBuilder::new(DwgVersion::R2018, 4).unwrap();
    let style = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let block = b.block(&name).unwrap();
    cuboid(&mut b, block, [0.0; 3], [40.0, 40.0, 700.0], style);
    b.end_block(block).unwrap();
    std::fs::write(dir.join("long.dwg"), b.encode().unwrap()).unwrap();
    for (out, with) in [("plain", &[][..]), ("both", &["--with-dwg"][..])] {
        let args = [
            &["--seriesdwg", "long.dwg", "--format", "geo", "-o", out][..],
            with,
        ]
        .concat();
        let run = run(&dir, &args);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{out}: {stderr}");
    }
    assert_eq!(
        files(&dir.join("both/long")),
        [format!("{name}.dwg"), format!("{name}.geo")]
    );
}

/// A drawing that fails part-way leaves nothing it wrote, whatever made
/// it fail: a full disk (a block before it written whole), a summary that
/// cannot be written to stdout. Its report record has no blocks, and no
/// file is on disk that the report does not list.
#[cfg(target_os = "linux")]
#[test]
fn failed_drawing_leaves_nothing() {
    let dir = folder("failed-drawing");
    grid(&dir, 60);
    let args = [
        "--seriesdwg",
        "grid.dwg",
        "--format",
        "geo",
        "--with-dwg",
        "--block",
        "Leg",
        "--block",
        "Grid",
        "--report",
        "run.json",
        "-o",
        "out",
    ];
    let out = run_on_full_disk(&dir, 16, &args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("FAILED grid.dwg: cannot write out/grid/Grid.dwg: "),
        "{stderr}"
    );
    assert_eq!(files(&dir.join("out")), Vec::<String>::new());
    let r = report(&dir.join("run.json"));
    assert_eq!(r["drawings"][0]["status"], "failed");
    assert_eq!(r["drawings"][0]["blocks"], serde_json::json!([]));
    // the summary cannot be written: the drawing's files go again
    let out = Command::new(env!("CARGO_BIN_EXE_dwg2gltf"))
        .current_dir(&dir)
        .args(&args[..args.len() - 4])
        .args(["-o", "out"])
        .stdout(std::fs::File::create("/dev/full").unwrap())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("FAILED grid.dwg: cannot write the summary to stdout: ")
            && stderr.contains("out/grid removed"),
        "{stderr}"
    );
    assert_eq!(files(&dir.join("out")), Vec::<String>::new());
}

/// A series run never writes over its input: a drawing in the output
/// folder under a block's file name fails, named, and stays as it was.
#[test]
fn series_never_writes_over_its_input() {
    let dir = folder("series-over-input");
    std::fs::create_dir_all(dir.join("out/Leg")).unwrap();
    let input = series(&dir);
    let moved = dir.join("out/Leg/Leg.dwg");
    std::fs::rename(&input, &moved).unwrap();
    let before = std::fs::read(&moved).unwrap();
    for format in [&["--format", "dwg"][..], &["--format", "geo", "--with-dwg"]] {
        let args = [&["--seriesdwg", "out/Leg/Leg.dwg", "-o", "out"][..], format].concat();
        let out = run(&dir, &args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert_eq!(
            stderr,
            "FAILED out/Leg/Leg.dwg: cannot write out/Leg/Leg.dwg: it is the input drawing\n"
        );
        assert_eq!(std::fs::read(&moved).unwrap(), before);
        assert_eq!(files(&dir.join("out/Leg")), ["Leg.dwg"]);
    }
}

/// `--report` refuses, with exit code 2 and before anything is removed or
/// written, a path that does not end in .json (an input drawing, an
/// output of the run) or that is the `--blocks-file`.
#[test]
fn report_never_replaces_another_file() {
    let dir = folder("report-path");
    series(&dir);
    let args = ["--seriesdwg", "series.dwg", "--format", "geo", "-o", "out"];
    assert!(run(&dir, &args).status.success());
    std::fs::write(dir.join("blocks.json"), "Leg\n").unwrap();
    let input = std::fs::read(dir.join("series.dwg")).unwrap();
    let geo = std::fs::read(dir.join("out/series/Leg.geo")).unwrap();
    for (report, why) in [
        ("series.dwg", "the report's name must end in .json"),
        ("out/series/Leg.geo", "the report's name must end in .json"),
        ("blocks.json", "it is the --blocks-file"),
    ] {
        let out = run(
            &dir,
            &[
                &args[..],
                &["--blocks-file", "blocks.json", "--report", report],
            ]
            .concat(),
        );
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!("error: --report {report}: {why}\n")
        );
    }
    assert_eq!(std::fs::read(dir.join("series.dwg")).unwrap(), input);
    assert_eq!(std::fs::read(dir.join("out/series/Leg.geo")).unwrap(), geo);
    assert_eq!(
        std::fs::read_to_string(dir.join("blocks.json")).unwrap(),
        "Leg\n"
    );
    // any case
    let out = run(&dir, &[&args[..], &["--report", "Run.JSON"]].concat());
    assert!(out.status.success());
    assert_eq!(report(&dir.join("Run.JSON"))["version"], 1);
}

/// A report from an earlier run is gone once the arguments name the report,
/// also when the run ends at an argument error (exit code 2, no report);
/// a run that finds no input writes none either.
#[test]
fn stale_report_never_survives() {
    let dir = folder("stale-report");
    series(&dir);
    std::fs::create_dir_all(dir.join("none")).unwrap();
    let base = ["--seriesdwg", "series.dwg", "--report", "r.json"];
    for extra in [
        &["--format", "glb", "--with-dwg"][..],
        &["--blocks-file", "missing.txt"],
        &["--format", "geo", "--compress"],
        &["-o", "file.geo"],
    ] {
        std::fs::write(dir.join("r.json"), "stale").unwrap();
        let out = run(&dir, &[&base[..], extra].concat());
        assert_eq!(out.status.code(), Some(2), "{extra:?}");
        assert!(!dir.join("r.json").exists(), "{extra:?}");
    }
    std::fs::write(dir.join("r.json"), "stale").unwrap();
    let out = run(&dir, &["--seriesdwg", "none", "--report", "r.json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "error: no input files found\n"
    );
    assert!(!dir.join("r.json").exists());
}

/// A report that cannot be written (its folder is missing) is found before
/// anything is converted: exit code 2, no output.
#[test]
fn unwritable_report_is_found_first() {
    let dir = folder("report-nowhere");
    series(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "series.dwg",
            "--format",
            "geo",
            "-o",
            "out",
            "--report",
            "no/r.json",
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.starts_with("error: cannot write no/r.json: "),
        "{stderr}"
    );
    assert!(out.stdout.is_empty());
    assert_eq!(files(&dir), ["series.dwg"]);
}

/// The single-block DWG is the same bytes each time (it carries a fixed
/// date, not the time it was written), as the GEO is.
#[test]
fn single_block_dwg_is_reproducible() {
    let dir = folder("dwg-twice");
    series(&dir);
    let args = [
        "--seriesdwg",
        "series.dwg",
        "--format",
        "dwg",
        "--block",
        "Leg",
        "-o",
    ];
    assert!(run(&dir, &[&args[..], &["a"]].concat()).status.success());
    // a second later
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(run(&dir, &[&args[..], &["b"]].concat()).status.success());
    let read = |p: &str| std::fs::read(dir.join(p)).unwrap();
    assert!(read("a/series/Leg.dwg") == read("b/series/Leg.dwg"));
}

/// `plan.dwg` in `dir` (numbers in meters): a 2D block "Plan" (two lines
/// on layer "72_PLAN"), a 3D block "Box" and a block "Both" with a line
/// and a box; model space draws a line.
fn plan(dir: &Path) -> PathBuf {
    let mut b = DwgBuilder::new(DwgVersion::R2018, 6).unwrap();
    let layer = b.layer("72_PLAN", [255, 0, 0]).unwrap();
    let style = Style {
        layer,
        material: None,
    };
    let zero = Style {
        layer: b.layer_zero(),
        material: None,
    };
    let p = b.block("Plan").unwrap();
    b.line(p, [0.0; 3], [1.0, 0.0, 0.0], style).unwrap();
    b.line(p, [1.0, 0.0, 0.0], [1.0, 0.5, 0.0], style).unwrap();
    b.end_block(p).unwrap();
    let bx = b.block("Box").unwrap();
    cuboid(&mut b, bx, [0.0; 3], [1.0; 3], zero);
    b.end_block(bx).unwrap();
    let both = b.block("Both").unwrap();
    cuboid(&mut b, both, [0.0; 3], [1.0; 3], zero);
    b.line(both, [0.0; 3], [0.0, 2.0, 0.0], zero).unwrap();
    b.end_block(both).unwrap();
    let ms = b.model_space();
    b.line(ms, [0.0; 3], [0.25, 0.0, 0.0], style).unwrap();
    let path = dir.join("plan.dwg");
    std::fs::write(&path, b.encode().unwrap()).unwrap();
    path
}

/// `--format egms`, or an output ending in `.egms`: model space as one 2D
/// symbol, the drawing's numbers as they are.
#[test]
fn egms_writes_model_space_as_a_2d_symbol() {
    let dir = folder("egms_single");
    plan(&dir);
    let out = run(&dir, &["plan.dwg", "--format", "egms", "-o", "a.egms"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let again = run(&dir, &["plan.dwg", "-o", "b.egms"]);
    assert_eq!(again.status.code(), Some(0));
    let a = std::fs::read(dir.join("a.egms")).unwrap();
    assert_eq!(a, std::fs::read(dir.join("b.egms")).unwrap());
    assert_eq!(
        String::from_utf8(a).unwrap(),
        "EGM version 1 0\r\n\
         common egm_type 0 x2DSYMBOL\r\n\
         begin gr2dobj compound 0\r\n\
         \x20   gr2dobj layer 0 72_PLAN\r\n\
         \x20   gr2dobj color 0 0 0 0\r\n\
         \x20   gr2dobj lines 0 1 0.000000 0.000000 0.250000 0.000000\r\n\
         end gr2dobj compound 0\r\n"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("LINE=1"), "{stdout}");
}

/// The options that do not apply to a 2D symbol are refused, before
/// anything is read.
#[test]
fn egms_refuses_options_it_cannot_honour() {
    let dir = folder("egms_refused");
    plan(&dir);
    for (extra, msg) in [
        (
            &["--compress"][..],
            "--compress does not apply to egms output",
        ),
        (&["--z-up"][..], "--z-up does not apply to egms output"),
        (
            &["--units", "auto"][..],
            "--units auto does not apply to egms output",
        ),
        (
            &["--quad-split", "fixed"][..],
            "--quad-split does not apply to egms output",
        ),
    ] {
        let args = [&["plan.dwg", "--format", "egms", "-o", "x.egms"][..], extra].concat();
        assert_eq!(run(&dir, &args).status.code(), Some(2), "{extra:?}");
        let series = [
            &["--seriesdwg", "plan.dwg", "--format", "egms", "-o", "out"][..],
            extra,
        ]
        .concat();
        let out = run(&dir, &series);
        assert_eq!(out.status.code(), Some(2), "{extra:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(msg), "{extra:?}: {stderr}");
    }
    assert_eq!(files(&dir), ["plan.dwg"]);
}

/// A series in EGMS: every block with 2D content gets a symbol, 3D content
/// is left out and counted; a block with nothing 2D is "without geometry".
/// The report names the `.egms` files and counts records as lines.
#[test]
fn egms_series_writes_the_2d_blocks() {
    let dir = folder("egms_series");
    plan(&dir);
    let args = [
        "--seriesdwg",
        "plan.dwg",
        "--format",
        "egms",
        "-o",
        "out",
        "--report",
        "r.json",
    ];
    let out = run(&dir, &args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(files(&dir.join("out/plan")), ["Both.egms", "Plan.egms"]);
    let plan = std::fs::read_to_string(dir.join("out/plan/Plan.egms")).unwrap();
    assert!(plan.contains("    gr2dobj layer 0 72_PLAN\r\n"), "{plan}");
    // the block's list read from its end
    assert!(
        plan.contains(
            "    gr2dobj lines 0 1 1.000000 0.000000 1.000000 0.500000\r\n\
             \x20   gr2dobj lines 0 1 0.000000 0.000000 1.000000 0.000000\r\n"
        ),
        "{plan}"
    );
    let d = &report(&dir.join("r.json"))["drawings"][0];
    assert_eq!(d["status"], "converted");
    let blocks = d["blocks"].as_array().unwrap();
    let by_name = |n: &str| blocks.iter().find(|b| b["name"] == n).unwrap();
    let file = |n: &str| Path::new("out/plan").join(n).display().to_string();
    assert_eq!(by_name("Plan")["status"], "written");
    assert_eq!(
        by_name("Plan")["files"],
        serde_json::json!([file("Plan.egms")])
    );
    assert_eq!(by_name("Plan")["lines"], 2);
    assert_eq!(by_name("Both")["lines"], 1);
    assert_eq!(by_name("Both")["skipped"]["MESH (3D in a 2D symbol)"], 1);
    assert_eq!(by_name("Box")["status"], "without geometry");
    assert_eq!(by_name("Box")["files"], serde_json::json!([]));
    assert_eq!(by_name("Box")["skipped"]["MESH (3D in a 2D symbol)"], 1);
    // the layers of the symbol's entities
    assert_eq!(by_name("Plan")["layers"], serde_json::json!(["72_PLAN"]));
    assert_eq!(by_name("Both")["layers"], serde_json::json!(["0"]));
    assert_eq!(by_name("Box")["layers"], serde_json::json!([]));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("3D in a 2D symbol"), "{stdout}");

    // one block by name; a selection without 2D content: exit code 3
    let one = ["--seriesdwg", "plan.dwg", "--format", "egms", "-o", "one"];
    let out = run(&dir, &[&one[..], &["--block", "plan"]].concat());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(files(&dir.join("one/plan")), ["Plan.egms"]);
    let out = run(&dir, &[&one[..], &["--block", "Box"]].concat());
    assert_eq!(out.status.code(), Some(3));
}

/// `--with-dwg` with EGMS: each block with 2D content gets its symbol and
/// its 2D single-block DWG, which converts back to the same symbol; the
/// symbols and stdout are those without it apart from what the DWG leaves
/// out, the report lists both files, and the same block gives the same
/// bytes. Outside series mode it is refused.
#[test]
fn egms_series_with_dwg_writes_the_2d_dwg() {
    let dir = folder("egms_with_dwg");
    plan(&dir);
    let args = ["--seriesdwg", "plan.dwg", "--format", "egms", "-o"];
    let plain = run(&dir, &[&args[..], &["plain"]].concat());
    let out = run(
        &dir,
        &[&args[..], &["out", "--with-dwg", "--report", "r.json"]].concat(),
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let folder = dir.join("out/plan");
    assert_eq!(
        files(&folder),
        ["Both.dwg", "Both.egms", "Plan.dwg", "Plan.egms"]
    );
    for name in ["Both", "Plan"] {
        let egms = folder.join(format!("{name}.egms"));
        assert_eq!(
            std::fs::read(&egms).unwrap(),
            std::fs::read(dir.join(format!("plain/plan/{name}.egms"))).unwrap()
        );
        let back = dir.join(format!("{name}.egms"));
        let dwg = folder.join(format!("{name}.dwg"));
        let rt = run(
            &dir,
            &[
                dwg.to_str().unwrap(),
                "--format",
                "egms",
                "-o",
                back.to_str().unwrap(),
            ],
        );
        assert_eq!(rt.status.code(), Some(0), "{rt:?}");
        assert_eq!(std::fs::read(&back).unwrap(), std::fs::read(&egms).unwrap());
    }
    let d = &report(&dir.join("r.json"))["drawings"][0];
    let blocks = d["blocks"].as_array().unwrap();
    let by_name = |n: &str| blocks.iter().find(|b| b["name"] == n).unwrap();
    let file = |n: &str| Path::new("out/plan").join(n).display().to_string();
    assert_eq!(
        by_name("Plan")["files"],
        serde_json::json!([file("Plan.egms"), file("Plan.dwg")])
    );
    // the MESH is in neither file
    assert_eq!(by_name("Both")["skipped"]["MESH (3D in a 2D symbol)"], 1);
    assert_eq!(by_name("Both")["skipped"]["MESH (not in the 2D DWG)"], 1);
    assert_eq!(by_name("Box")["files"], serde_json::json!([]));
    let stdout = String::from_utf8_lossy(&out.stdout).replace("-> out", "-> plain");
    let without = String::from_utf8_lossy(&plain.stdout);
    let drop_dwg = |s: &str| s.replace(", MESH (not in the 2D DWG)=1", "");
    assert_eq!(drop_dwg(&stdout), drop_dwg(&without), "{stdout}");

    let again = run(&dir, &[&args[..], &["again", "--with-dwg"]].concat());
    assert_eq!(again.status.code(), Some(0));
    assert_eq!(
        std::fs::read(dir.join("again/plan/Plan.dwg")).unwrap(),
        std::fs::read(folder.join("Plan.dwg")).unwrap()
    );

    let single = run(
        &dir,
        &["plan.dwg", "--format", "egms", "-o", "x.egms", "--with-dwg"],
    );
    assert_eq!(single.status.code(), Some(2));
    assert!(!dir.join("x.egms").exists());
}

/// `--units` scales the 2D DWG as it scales the symbol (as for the 3D
/// pair): the DWG converts back to the scaled symbol without `--units`.
#[test]
fn egms_with_dwg_units_scale_both_files() {
    let dir = folder("egms_with_dwg_units");
    plan(&dir);
    let out = run(
        &dir,
        &[
            "--seriesdwg",
            "plan.dwg",
            "--format",
            "egms",
            "--with-dwg",
            "--units",
            "mm",
            "--block",
            "Plan",
            "-o",
            "out",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let egms = std::fs::read_to_string(dir.join("out/plan/Plan.egms")).unwrap();
    assert!(
        egms.contains("    gr2dobj lines 0 1 0.001000 0.000000 0.001000 0.000500\r\n"),
        "{egms}"
    );
    let back = run(
        &dir,
        &["out/plan/Plan.dwg", "--format", "egms", "-o", "back.egms"],
    );
    assert_eq!(back.status.code(), Some(0), "{back:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("back.egms")).unwrap(),
        egms
    );
}

/// With EGMS too a block gets both files or neither, and a failing drawing
/// leaves none of its files.
#[test]
fn egms_block_gets_both_files_or_neither() {
    for (blocked, other) in [("Plan.dwg", "Plan.egms"), ("Plan.egms", "Plan.dwg")] {
        let dir = folder(&format!("egms-pair-{blocked}"));
        plan(&dir);
        let folder = dir.join("out/plan");
        std::fs::create_dir_all(folder.join(blocked)).unwrap();
        let out = run(
            &dir,
            &[
                "--seriesdwg",
                "plan.dwg",
                "--format",
                "egms",
                "--with-dwg",
                "--block",
                "Both",
                "--block",
                "Plan",
                "-o",
                "out",
            ],
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.starts_with(&format!(
                "FAILED plan.dwg: cannot write {}: ",
                Path::new("out/plan").join(blocked).display()
            )),
            "{stderr}"
        );
        assert_eq!(files(&folder), [blocked], "{other}");
    }
}

/// A series of 3D blocks only has nothing for EGMS: exit code 3, no files.
#[test]
fn egms_series_of_3d_blocks_converts_nothing() {
    let dir = folder("egms_3d");
    series(&dir);
    let out = run(
        &dir,
        &["--seriesdwg", "series.dwg", "--format", "egms", "-o", "out"],
    );
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(!dir.join("out/series").exists() || files(&dir.join("out/series")).is_empty());
}

/// `--version` names the build: the version, then the commit it was built
/// from (with "-dirty" for changed files) where the sources are a git
/// checkout.
#[test]
fn version_names_the_build() {
    let out = run(&common::tempdir(), &["--version"]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    let rest = text
        .strip_prefix(concat!("dwg2gltf ", env!("CARGO_PKG_VERSION")))
        .unwrap_or_else(|| panic!("{text}"));
    let build = rest.trim_end_matches('\n');
    if !build.is_empty() {
        let commit = build
            .strip_prefix(" (")
            .and_then(|b| b.strip_suffix(')'))
            .unwrap_or_else(|| panic!("{text}"));
        let hash = commit.strip_suffix("-dirty").unwrap_or(commit);
        assert!(
            hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit()),
            "{text}"
        );
        // the binary was built for this test run: it names the checkout as
        // git sees it now, also after an edit outside this crate (vendor/,
        // Cargo.lock, a README)
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(env!("CARGO_MANIFEST_DIR"))
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert_eq!(hash, git(&["rev-parse", "--short=7", "HEAD"]), "{text}");
        let dirty = !git(&["status", "--porcelain", "--untracked-files=no"]).is_empty();
        assert_eq!(commit.ends_with("-dirty"), dirty, "{text}");
    }
}
