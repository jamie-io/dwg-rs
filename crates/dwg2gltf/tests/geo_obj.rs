// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! `.geo` and `.obj` output, chosen by the output file's extension.

use dwg2gltf::dwg::{Data, Handle, Shape};
use dwg2gltf::{Converter, Document, Options};

mod common;
use common::{Doc, tempdir};

fn geo_opts() -> Options {
    Options {
        units: Some(6),
        lines: false,
        block_origin: true,
        ..Options::default()
    }
}

fn square_face() -> Shape {
    Shape::Face3d([
        [0.0, 0.0, 0.0],
        [1000.0, 0.0, 0.0],
        [1000.0, 1000.0, 0.0],
        [0.0, 1000.0, 0.0],
    ])
}

fn insert(block: Handle, x: f64) -> Shape {
    Shape::Insert {
        block,
        ins_pt: [x, 0.0, 0.0],
        scale: [1.0; 3],
        rotation: 0.0,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    }
}

/// One 3DFACE in model space.
fn face_document() -> Document {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(model, "3DFACE", square_face());
    Document::new(doc.drawing, None)
}

/// A series DWG: empty model space, one block per article that nothing
/// inserts; the articles share an inserted PART.
fn series_doc() -> Doc {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", square_face());
    let a = doc.block("Chair A", [0.0; 3]);
    doc.put(a, "3DFACE", square_face());
    doc.put(a, "INSERT", insert(part, 2000.0));
    // the same file name as "Chair A" on case-insensitive file systems
    let b = doc.block("chair a", [0.0; 3]);
    doc.put(b, "3DFACE", square_face());
    doc.block("EMPTY", [0.0; 3]);
    let anon = doc.block("*U1", [0.0; 3]);
    doc.put(anon, "3DFACE", square_face());
    doc
}

#[test]
fn geo_file_for_model_space() {
    let document = face_document();
    let dst = tempdir().join("part.geo");
    dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap();
    let text = std::fs::read_to_string(&dst).unwrap();
    assert!(text.starts_with("4 4 1\r\n"), "{text}");
    assert!(text.ends_with("\r\n"));
    assert_eq!(text.lines().count(), 1 + 4 + 4);
}

#[test]
fn geo_file_is_never_compressed() {
    let document = face_document();
    let dir = tempdir();
    let (plain, compressed) = (dir.join("plain.geo"), dir.join("compressed.geo"));
    dwg2gltf::write_document(&document, &plain, &geo_opts()).unwrap();
    let compress = Options {
        compress: true,
        ..geo_opts()
    };
    dwg2gltf::write_document(&document, &compressed, &compress).unwrap();
    assert_eq!(
        std::fs::read_to_string(&compressed).unwrap(),
        std::fs::read_to_string(&plain).unwrap()
    );
}

#[test]
fn obj_file_has_normals() {
    let document = face_document();
    let dst = tempdir().join("part.OBJ"); // extension in any case
    dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap();
    let text = std::fs::read_to_string(&dst).unwrap();
    assert_eq!(text.lines().filter(|l| l.starts_with("v ")).count(), 4);
    assert_eq!(text.lines().filter(|l| l.starts_with("vn ")).count(), 4);
    assert_eq!(text.lines().filter(|l| l.starts_with("f ")).count(), 2);
    assert!(
        text.lines()
            .filter(|l| l.starts_with("f "))
            .all(|l| l.contains("//"))
    );
}

#[test]
fn lines_only_drawing_is_empty() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    let line = Shape::Line {
        start: [0.0; 3],
        end: [2.0, 1.0, 0.0],
    };
    doc.put(model, "LINE", line);
    let document = Document::new(doc.drawing, None);
    let dst = tempdir().join("lines.geo");
    let _ = std::fs::remove_file(&dst);
    let err = dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap_err();
    assert!(matches!(err, dwg2gltf::Error::Empty(_)));
    assert!(!dst.exists());
    let allow = Options {
        allow_empty: true,
        ..geo_opts()
    };
    dwg2gltf::write_document(&document, &dst, &allow).unwrap();
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "0 0 1\r\n");
}

#[test]
fn series_writes_one_geo_per_block() {
    let doc = Document::new(series_doc().drawing, None);
    let dir = tempdir().join("series-geo");
    let stats = dwg2gltf::write_series(&doc, &dir, "geo", &[], &geo_opts()).unwrap();
    let files: Vec<_> = stats
        .written
        .iter()
        .map(|(n, p)| (n.as_str(), p.clone()))
        .collect();
    assert_eq!(
        files,
        [
            ("PART", dir.join("PART.geo")),
            ("Chair A", dir.join("Chair A.geo")),
            ("chair a", dir.join("chair a~2.geo"))
        ]
    );
    // Chair A: its own face and the inserted PART, flattened
    let text = std::fs::read_to_string(&files[1].1).unwrap();
    assert!(text.starts_with("8 8 1\r\n"), "{text}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn block_origin_keeps_the_block_coordinates() {
    // block "A" with base point (5, 0, 0) and a unit face from x = 0 to 1
    let mut doc = Doc::new(6);
    let blk = doc.block("A", [5.0, 0.0, 0.0]);
    let face = Shape::Face3d([
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
    ]);
    doc.put(blk, "3DFACE", face);
    let document = Document::new(doc.drawing, None);
    let block = document
        .objects
        .iter()
        .position(|o| o.handle == blk)
        .unwrap();
    let x_range = |options: Options| {
        let (gltf, _) = Converter::new(&document, options).run_block(block);
        let mesh = dwg2gltf::flat::flatten(&gltf.unwrap());
        let xs = mesh.positions.iter().map(|p| p[0]);
        let lo = xs.clone().fold(f64::INFINITY, f64::min);
        let hi = xs.fold(f64::NEG_INFINITY, f64::max);
        (lo, hi)
    };
    assert_eq!(x_range(geo_opts()), (0.0, 1.0));
    assert_eq!(
        x_range(Options {
            block_origin: false,
            ..geo_opts()
        }),
        (-5.0, -4.0)
    );
}

#[test]
fn lines_are_never_written_to_geo() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    let line = Shape::Line {
        start: [0.0; 3],
        end: [2.0, 1.0, 0.0],
    };
    doc.put(model, "LINE", line);
    let document = Document::new(doc.drawing, None);
    let dst = tempdir().join("with-lines.geo");
    let _ = std::fs::remove_file(&dst);
    let with_lines = Options {
        lines: true,
        ..geo_opts()
    };
    let err = dwg2gltf::write_document(&document, &dst, &with_lines).unwrap_err();
    assert!(matches!(err, dwg2gltf::Error::Empty(_)));
    assert!(!dst.exists());
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn block_name(doc: &Document, block: usize) -> String {
    match &doc.objects[block].data {
        Data::BlockHeader(b) => b.name.clone(),
        _ => unreachable!(),
    }
}

#[test]
fn named_blocks_include_inserted_ones() {
    let doc = Document::new(series_doc().drawing, None);
    let listed: Vec<String> = doc
        .named_blocks()
        .iter()
        .map(|&i| block_name(&doc, i))
        .collect();
    assert_eq!(listed, ["PART", "Chair A", "chair a"]); // not EMPTY, not *U1
}

#[test]
fn chosen_blocks_are_written_whether_inserted_or_not() {
    let doc = Document::new(series_doc().drawing, None);
    let dir = tempdir().join("chosen");
    // given twice and in another case: once
    let stats =
        dwg2gltf::write_series(&doc, &dir, "geo", &names(&["part", "PART"]), &geo_opts()).unwrap();
    assert_eq!(stats.written.len(), 1);
    assert_eq!(stats.written[0].1, dir.join("PART.geo"));
}

#[test]
fn a_chosen_block_without_content_is_listed_not_failed() {
    let doc = Document::new(series_doc().drawing, None);
    let dir = tempdir().join("empty");
    let stats =
        dwg2gltf::write_series(&doc, &dir, "geo", &names(&["EMPTY", "PART"]), &geo_opts()).unwrap();
    assert_eq!(stats.empty, ["EMPTY"]);
    assert_eq!(stats.written.len(), 1);
}

#[test]
fn an_unknown_block_is_an_error() {
    let doc = Document::new(series_doc().drawing, None);
    let err = dwg2gltf::write_series(
        &doc,
        &tempdir().join("x"),
        "geo",
        &names(&["Nope"]),
        &geo_opts(),
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "no block named \"Nope\" in the drawing (--list-blocks shows them)"
    );
}

/// A block with its base point at x = 1e200, inserted with scale 1e200:
/// every number in the drawing is finite, the instance's translation
/// (-scale times base point) is not.
fn overflowing_document() -> Document {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [1e200, 0.0, 0.0]);
    doc.put(part, "3DFACE", square_face());
    let model = doc.model;
    let huge = Shape::Insert {
        block: part,
        ins_pt: [0.0; 3],
        scale: [1e200; 3],
        rotation: 0.0,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    };
    doc.put(model, "INSERT", huge);
    Document::new(doc.drawing, None)
}

#[test]
fn non_finite_geometry_is_an_error_not_a_file() {
    let document = overflowing_document();
    for name in ["overflow.geo", "overflow.obj", "overflow.glb"] {
        let dst = tempdir().join(name);
        let _ = std::fs::remove_file(&dst);
        let err = dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap_err();
        assert!(matches!(err, dwg2gltf::Error::NonFinite), "{name}: {err}");
        assert!(!dst.exists(), "{name}");
        assert_eq!(
            err.to_string(),
            "non-finite number in the converted geometry"
        );
    }
}
