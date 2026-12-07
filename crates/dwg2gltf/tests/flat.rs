// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flattening a converted scene into one world-space triangle list.

mod common;

use common::Doc;
use dwg2gltf::dwg::{Handle, Shape};
use dwg2gltf::flat::{FlatMesh, flatten};
use dwg2gltf::geom::{cross, dot, length, sub};
use dwg2gltf::{Converter, Document, Options};

fn flat(doc: Doc, options: Options) -> FlatMesh {
    let document = Document::new(doc.drawing, None);
    let (gltf, _) = Converter::new(&document, options).run().unwrap();
    flatten(&gltf)
}

fn meters() -> Options {
    Options {
        units: Some(6),
        ..Options::default()
    }
}

fn face(x0: f64, y0: f64, z: f64) -> Shape {
    Shape::Face3d([
        [x0, y0, z],
        [x0 + 1.0, y0, z],
        [x0 + 1.0, y0 + 1.0, z],
        [x0, y0 + 1.0, z],
    ])
}

fn insert(block: Handle, ins_pt: [f64; 3], scale: [f64; 3]) -> Shape {
    Shape::Insert {
        block,
        ins_pt,
        scale,
        rotation: 0.0,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    }
}

fn near1(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|k| near1(a[k], b[k]))
}

fn min(xs: &[f64]) -> f64 {
    xs.iter().copied().fold(f64::INFINITY, f64::min)
}

fn max(xs: &[f64]) -> f64 {
    xs.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

/// Every triangle is wound counter-clockwise around its normals, and every
/// normal has unit length.
fn facing(m: &FlatMesh) {
    for &[a, b, c] in &m.triangles {
        let p = |i: u32| m.positions[i as usize];
        let g = cross(sub(p(b), p(a)), sub(p(c), p(a)));
        assert!(dot(g, m.normals[a as usize]) > 0.0, "{a} {b} {c}");
    }
    for n in &m.normals {
        assert!((length(*n) - 1.0).abs() < 1e-6, "{n:?}");
    }
}

fn nested_inserts() -> Doc {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", face(0.0, 0.0, 0.0));
    let mid = doc.block("MID", [0.0; 3]);
    doc.put(mid, "INSERT", insert(part, [10.0, 0.0, 0.0], [1.0; 3]));
    let model = doc.model;
    doc.put(model, "INSERT", insert(mid, [100.0, 0.0, 0.0], [1.0; 3]));
    doc.put(model, "INSERT", insert(mid, [200.0, 0.0, 0.0], [1.0; 3]));
    doc
}

fn doc_with_line_and_face() -> Doc {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(
        model,
        "LINE",
        Shape::Line {
            start: [0.0, 0.0, 0.0],
            end: [0.0, 1.0, 0.0],
        },
    );
    doc.put(model, "3DFACE", face(2.0, 0.0, 0.0));
    doc
}

#[test]
fn dwg_axes_become_y_up() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(model, "3DFACE", face(1.0, 2.0, 3.0));
    let m = flat(doc, meters());
    assert_eq!(m.triangles.len(), 2);
    // DWG (1, 2, 3) -> (1, 3, -2)
    assert!(m.positions.iter().any(|p| near(*p, [1.0, 3.0, -2.0])));
    assert!(m.to_geo().contains("\r\n1.00000 3.00000 -2.00000\r\n"));
    // DWG's Z is the file's Y
    assert!(m.normals.iter().all(|n| n[1].abs() > 0.999));
    facing(&m);
}

#[test]
fn nested_inserts_are_flattened() {
    let m = flat(nested_inserts(), meters());
    assert_eq!(m.triangles.len(), 4);
    let xs: Vec<f64> = m.positions.iter().map(|p| p[0]).collect();
    assert!(near1(min(&xs), 110.0) && near1(max(&xs), 211.0));
}

#[test]
fn mirrored_and_stretched_inserts_keep_facing() {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", face(0.0, 0.0, 0.0));
    let model = doc.model;
    doc.put(model, "INSERT", insert(part, [0.0; 3], [-1.0, 1.0, 1.0]));
    doc.put(
        model,
        "INSERT",
        insert(part, [5.0, 0.0, 0.0], [3.0, 1.0, 0.5]),
    );
    // the same face without an insert, as the reference side
    doc.put(model, "3DFACE", face(20.0, 0.0, 0.0));
    let m = flat(doc, meters());
    assert_eq!(m.triangles.len(), 6);
    facing(&m);
    // all three faces look the same way
    assert!(
        m.normals
            .iter()
            .all(|n| (n[1] - m.normals[0][1]).abs() < 1e-6)
    );
}

#[test]
fn far_from_the_origin_stays_exact() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(model, "3DFACE", face(1_000_000.0, 0.0, 0.0));
    let m = flat(doc, meters());
    let xs: Vec<f64> = m.positions.iter().map(|p| p[0]).collect();
    assert!((min(&xs) - 1_000_000.0).abs() < 1e-3, "{}", min(&xs));
    assert!((max(&xs) - 1_000_001.0).abs() < 1e-3, "{}", max(&xs));
}

#[test]
fn lines_are_left_out() {
    let m = flat(doc_with_line_and_face(), meters());
    assert_eq!(m.triangles.len(), 2);
    assert_eq!(m.positions.len(), 4);
}

#[test]
fn flat_bounds_equal_scene_bounds() {
    let document = Document::new(nested_inserts().drawing, None);
    let (gltf, _) = Converter::new(&document, meters()).run().unwrap();
    let (lo, hi) = gltf.bounds().unwrap();
    let m = dwg2gltf::flat::flatten(&gltf);
    let (flo, fhi) = common::bounds(&m.positions);
    assert!(near(flo, lo) && near(fhi, hi));
}

#[test]
fn flat_area_equals_the_drawing_area() {
    // a unit square inserted with scale 2 (area 4) and mirrored with scale
    // 2 (area 4 again)
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", face(0.0, 0.0, 0.0));
    let model = doc.model;
    doc.put(model, "INSERT", insert(part, [0.0; 3], [2.0; 3]));
    doc.put(
        model,
        "INSERT",
        insert(part, [10.0, 0.0, 0.0], [-2.0, 2.0, 2.0]),
    );
    let m = flat(doc, meters());
    let area: f64 = m
        .triangles
        .iter()
        .map(|&[a, b, c]| {
            let p = |i: u32| m.positions[i as usize];
            length(cross(sub(p(b), p(a)), sub(p(c), p(a)))) / 2.0
        })
        .sum();
    assert!((area - 8.0).abs() <= 1e-9 * 8.0, "{area}");
}
