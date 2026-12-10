// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! EGMS output (2D symbols) of small synthetic drawings: what each entity
//! becomes, the order and layer of the records, and the file's text.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use dwg2gltf::dwg::{Handle, Shape, Text};
use dwg2gltf::egms::{Record, Symbol, TextRecord, symbol};
use dwg2gltf::{Document, Options, Stats};

mod common;
use common::{Doc, entity};

/// The OFML defaults of the command line: the drawing's numbers, block
/// coordinates kept.
fn options() -> Options {
    Options {
        units: Some(6),
        block_origin: true,
        ..Options::default()
    }
}

fn model_symbol(doc: Doc) -> (Option<Symbol>, Stats) {
    let doc = Document::new(doc.drawing, None);
    symbol(&doc, doc.model_space.unwrap(), &options())
}

fn block_symbol(doc: Doc, name: &str) -> (Option<Symbol>, Stats) {
    let doc = Document::new(doc.drawing, None);
    let block = doc.blocks_named(&[name.to_string()]).unwrap()[0];
    symbol(&doc, block, &options())
}

fn line(a: [f64; 2], b: [f64; 2]) -> Shape {
    Shape::Line {
        start: [a[0], a[1], 0.0],
        end: [b[0], b[1], 0.0],
    }
}

fn arc(c: [f64; 2], r: f64, a0: f64, a1: f64) -> Shape {
    Shape::Arc {
        center: [c[0], c[1], 0.0],
        radius: r,
        start_angle: a0,
        end_angle: a1,
    }
}

fn lwpolyline(points: &[[f64; 2]], bulges: &[f64], closed: bool) -> Shape {
    Shape::LwPolyline {
        flag: if closed { 512 } else { 0 },
        elevation: 0.0,
        points: points.to_vec(),
        bulges: bulges.to_vec(),
        const_width: 0.0,
        widths: vec![],
    }
}

fn insert(block: Handle, at: [f64; 2], scale: [f64; 3], rotation: f64) -> Shape {
    Shape::Insert {
        block,
        ins_pt: [at[0], at[1], 0.0],
        scale,
        rotation,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// The arc record's numbers.
fn arc_of(r: &Record) -> ([f64; 2], f64, f64, f64) {
    match r {
        Record::Arc {
            center,
            radius,
            start,
            end,
        } => (*center, *radius, *start, *end),
        r => panic!("not an arc: {r:?}"),
    }
}

#[test]
fn records_come_in_the_old_routes_order_with_the_first_layer() {
    let mut doc = Doc::new(6);
    let (model, red) = (doc.model, doc.red);
    doc.put_entity(model, "LINE", entity(red, line([0.0, 0.0], [1.0, 0.0])));
    doc.put(model, "POINT", Shape::Point([0.5, 0.5, 0.0]));
    doc.put(
        model,
        "LWPOLYLINE",
        lwpolyline(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], &[], false),
    );
    let (s, stats) = model_symbol(doc);
    let s = s.unwrap();
    // the block's list read from its end, an exploded polyline's pieces
    // before the rest, last segment first
    assert_eq!(
        s.records,
        vec![
            Record::Line([1.0, 0.0, 1.0, 1.0]),
            Record::Line([0.0, 0.0, 1.0, 0.0]),
            Record::Point([0.5, 0.5]),
            Record::Line([0.0, 0.0, 1.0, 0.0]),
        ]
    );
    // the first record's entity is the polyline, on layer 0; the layers
    // in the order of first use
    assert_eq!(s.layer, "0");
    assert_eq!(s.layers, ["0", "RED"]);
    assert_eq!(stats.lines, 4);
    assert_eq!(stats.converted["LWPOLYLINE"], 1);
    assert_eq!(stats.converted["POINT"], 1);
}

#[test]
fn arc_turned_over_is_written_as_drawn() {
    // extrusion -Z: OCS x is -X, so the arc from OCS angle 0 to 90 degrees
    // runs clockwise in the drawing, from 180 down to 90 degrees
    let mut doc = Doc::new(6);
    let model = doc.model;
    let h = doc.put(model, "ARC", arc([1.0, 0.0], 1.0, 0.0, FRAC_PI_2));
    doc.entity_mut(h).extrusion = Some([0.0, 0.0, -1.0]);
    let (s, _) = model_symbol(doc);
    let (c, r, a0, a1) = arc_of(&s.unwrap().records[0]);
    assert!(close(c[0], -1.0) && close(c[1], 0.0), "{c:?}");
    assert!(close(r, 1.0));
    assert!(close(a0, FRAC_PI_2) && close(a1, PI), "{a0} {a1}");
}

#[test]
fn bulges_become_arcs_counter_clockwise() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    // a half circle below the chord (+1), and one above it (-1)
    doc.put(
        model,
        "LWPOLYLINE",
        lwpolyline(&[[0.0, 0.0], [2.0, 0.0]], &[1.0], false),
    );
    doc.put(
        model,
        "LWPOLYLINE",
        lwpolyline(&[[0.0, 5.0], [2.0, 5.0]], &[-1.0], false),
    );
    let (s, _) = model_symbol(doc);
    let s = s.unwrap();
    // exploded polylines' pieces in drawing order
    let (c, r, a0, a1) = arc_of(&s.records[0]);
    assert!(close(c[0], 1.0) && close(c[1], 0.0) && close(r, 1.0));
    assert!(close(a0, PI) && close(a1, 0.0), "{a0} {a1}");
    let (c, _, a0, a1) = arc_of(&s.records[1]);
    assert!(close(c[0], 1.0) && close(c[1], 5.0));
    assert!(close(a0, 0.0) && close(a1, PI), "{a0} {a1}");
}

#[test]
fn closed_polyline_keeps_its_closing_and_empty_segments() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    // the last point repeats the first: the closing segment has length 0,
    // as the old route's exploded polylines have it
    doc.put(
        model,
        "LWPOLYLINE",
        lwpolyline(&[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.0, 0.0]], &[], true),
    );
    let (s, _) = model_symbol(doc);
    let s = s.unwrap();
    assert_eq!(s.records.len(), 4);
    assert_eq!(s.records[0], Record::Line([0.0, 0.0, 0.0, 0.0]));
}

#[test]
fn mirrored_insert_mirrors_its_arcs() {
    let mut doc = Doc::new(6);
    let (model, red) = (doc.model, doc.red);
    let b = doc.block("Part", [0.0; 3]);
    doc.put_entity(b, "ARC", entity(red, arc([1.0, 0.0], 1.0, 0.0, FRAC_PI_2)));
    let sym = doc.block("Sym", [0.0; 3]);
    doc.put(sym, "INSERT", insert(b, [10.0, 0.0], [-1.0, 1.0, 1.0], 0.0));
    let _ = model;
    let (s, stats) = block_symbol(doc, "Sym");
    let s = s.unwrap();
    // the arc's own layer, as an exploded INSERT leaves it
    assert_eq!(s.layer, "RED");
    let (c, r, a0, a1) = arc_of(&s.records[0]);
    assert!(
        close(c[0], 9.0) && close(c[1], 0.0) && close(r, 1.0),
        "{c:?}"
    );
    assert!(close(a0, FRAC_PI_2) && close(a1, PI), "{a0} {a1}");
    assert_eq!(stats.converted["INSERT"], 1);
    assert_eq!(stats.instances, 1);
}

#[test]
fn turned_and_scaled_insert_keeps_arcs_and_circles() {
    let mut doc = Doc::new(6);
    let b = doc.block("Part", [1.0, 0.0, 0.0]);
    doc.put(b, "ARC", arc([2.0, 0.0], 1.0, 0.0, FRAC_PI_2));
    doc.put(
        b,
        "CIRCLE",
        Shape::Circle {
            center: [1.0, 0.0, 0.0],
            radius: 0.5,
        },
    );
    let sym = doc.block("Sym", [0.0; 3]);
    // base point (1, 0) to (0, 0), turned 90 degrees, twice the size
    doc.put(sym, "INSERT", insert(b, [0.0, 0.0], [2.0; 3], FRAC_PI_2));
    let (s, _) = block_symbol(doc, "Sym");
    let s = s.unwrap();
    assert_eq!(
        s.records[0],
        Record::Circle {
            center: [0.0, 0.0],
            radius: 1.0
        }
    );
    let (c, r, a0, a1) = arc_of(&s.records[1]);
    assert!(
        close(c[0], 0.0) && close(c[1], 2.0) && close(r, 2.0),
        "{c:?}"
    );
    assert!(close(a0, FRAC_PI_2) && close(a1, PI), "{a0} {a1}");
}

#[test]
fn unevenly_scaled_insert_gives_ellipses_and_lines() {
    let mut doc = Doc::new(6);
    let b = doc.block("Part", [0.0; 3]);
    doc.put(b, "ARC", arc([0.0, 0.0], 1.0, 0.0, PI));
    doc.put(
        b,
        "CIRCLE",
        Shape::Circle {
            center: [0.0, 0.0, 0.0],
            radius: 1.0,
        },
    );
    let sym = doc.block("Sym", [0.0; 3]);
    doc.put(sym, "INSERT", insert(b, [0.0, 0.0], [1.0, 2.0, 1.0], 0.0));
    let (s, _) = block_symbol(doc, "Sym");
    let s = s.unwrap();
    // the circle (read last) first: an ellipse 1 wide, 2 high
    match &s.records[0] {
        Record::Ellipse {
            center,
            radii,
            rotation,
        } => {
            assert!(close(center[0], 0.0) && close(center[1], 0.0));
            assert!(close(radii[0], 2.0) && close(radii[1], 1.0), "{radii:?}");
            assert!(close(rotation.rem_euclid(PI), FRAC_PI_2), "{rotation}");
        }
        r => panic!("{r:?}"),
    }
    // the arc as lines on the half ellipse, within 0.1 mm
    let lines: Vec<[f64; 4]> = s.records[1..]
        .iter()
        .map(|r| match r {
            Record::Line(l) => *l,
            r => panic!("{r:?}"),
        })
        .collect();
    assert!(lines.len() > 50);
    for l in &lines {
        let (x, y) = ((l[0] + l[2]) / 2.0, (l[1] + l[3]) / 2.0);
        let on = (x * x + y * y / 4.0).sqrt();
        assert!((1.0 - on).abs() < 1e-4, "{l:?}");
        assert!(y >= 0.0);
    }
}

#[test]
fn ellipses_full_and_partial() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    let ellipse = |t1: f64| Shape::Ellipse {
        center: [1.0, 1.0, 0.0],
        major: [0.0, 2.0, 0.0],
        ratio: 0.5,
        start_angle: 0.0,
        end_angle: t1,
    };
    doc.put(model, "ELLIPSE", ellipse(TAU));
    doc.put(model, "ELLIPSE", ellipse(PI));
    let (s, stats) = model_symbol(doc);
    let s = s.unwrap();
    let n = s.records.len();
    assert_eq!(
        s.records[n - 1],
        Record::Ellipse {
            center: [1.0, 1.0],
            radii: [2.0, 1.0],
            rotation: FRAC_PI_2
        }
    );
    assert!(n > 20);
    assert!(
        s.records[..n - 1]
            .iter()
            .all(|r| matches!(r, Record::Line(_)))
    );
    assert_eq!(stats.converted["ELLIPSE"], 2);
}

#[test]
fn spline_lines_stay_within_a_tenth_of_a_millimetre() {
    // a quadratic Bezier arch (0,0) (1,2) (2,0): its top is (1, 1)
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(
        model,
        "SPLINE",
        Shape::Spline {
            flag: 8,
            degree: 2,
            ctrl: vec![[0.0, 0.0, 0.0], [1.0, 2.0, 0.0], [2.0, 0.0, 0.0]],
            weights: vec![1.0; 3],
            knots: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            fit: vec![],
        },
    );
    let (s, _) = model_symbol(doc);
    let s = s.unwrap();
    let on_curve = |x: f64, y: f64| {
        // x = 2t, y = 4t(1 - t)
        let t = x / 2.0;
        (y - 4.0 * t * (1.0 - t)).abs()
    };
    for r in &s.records {
        let Record::Line(l) = r else { panic!("{r:?}") };
        assert!(on_curve(l[0], l[1]) < 1e-9 && on_curve(l[2], l[3]) < 1e-9);
        // the chord's middle is at most 0.1 mm below the curve
        assert!(on_curve((l[0] + l[2]) / 2.0, (l[1] + l[3]) / 2.0) <= 1e-4);
    }
}

/// The `lines` records of a file whose two points print the same.
fn printed_zero_length(s: &Symbol) -> usize {
    String::from_utf8(s.to_egms())
        .unwrap()
        .lines()
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.get(1) == Some(&"lines") && f[4..6] == f[6..8]
        })
        .count()
}

#[test]
fn spline_samples_that_print_alike_are_one() {
    // an arch 0.2 mm wide: its samples lie closer than the printed digits
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(
        model,
        "SPLINE",
        Shape::Spline {
            flag: 8,
            degree: 2,
            ctrl: vec![[0.0, 0.0, 0.0], [1e-4, 1e-4, 0.0], [2e-4, 0.0, 0.0]],
            weights: vec![1.0; 3],
            knots: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            fit: vec![],
        },
    );
    // a polyline keeps its segments of length 0, as an explode does
    doc.put(
        model,
        "LWPOLYLINE",
        lwpolyline(&[[0.0, 0.0], [0.0, 0.0], [1.0, 0.0]], &[], false),
    );
    let (s, _) = model_symbol(doc);
    let s = s.unwrap();
    assert_eq!(printed_zero_length(&s), 1, "{:?}", s.records);
    assert!(s.records.len() >= 3, "{:?}", s.records);
}

#[test]
fn points_alone_make_a_symbol() {
    let mut doc = Doc::new(6);
    let b = doc.block("Snap", [0.0; 3]);
    doc.put(b, "POINT", Shape::Point([0.0, 0.0, 0.0]));
    let (s, stats) = block_symbol(doc, "Snap");
    assert_eq!(s.unwrap().records, vec![Record::Point([0.0, 0.0])]);
    assert_eq!(stats.lines, 1);
}

#[test]
fn three_d_and_fills_are_left_out() {
    let mut doc = Doc::new(6);
    let b = doc.block("Solid", [0.0; 3]);
    doc.put(
        b,
        "3DFACE",
        Shape::Face3d([
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ]),
    );
    doc.put(b, "HATCH", Shape::Other);
    let (s, stats) = block_symbol(doc, "Solid");
    assert!(s.is_none());
    assert_eq!(stats.skipped["3DFACE (3D in a 2D symbol)"], 1);
    assert_eq!(stats.skipped["HATCH (not in EGMS)"], 1);
    assert_eq!(stats.lines, 0);
}

#[test]
fn hidden_layers_are_left_out() {
    let mut doc = Doc::new(6);
    let (model, red) = (doc.model, doc.red);
    if let dwg2gltf::dwg::Data::Layer(l) = &mut doc.get(red).data {
        l.off = true;
    }
    doc.put_entity(model, "LINE", entity(red, line([0.0, 0.0], [1.0, 0.0])));
    doc.put(model, "LINE", line([0.0, 0.0], [0.0, 1.0]));
    let (s, stats) = model_symbol(doc);
    assert_eq!(s.unwrap().records.len(), 1);
    assert_eq!(stats.skipped["LINE (hidden layer)"], 1);
}

fn text(value: &str, width_factor: f64) -> Shape {
    Shape::Text(Box::new(Text {
        value: value.into(),
        insertion: [0.5, -0.25],
        alignment: None,
        elevation: 0.0,
        height: 0.1,
        rotation: 0.0,
        width_factor,
        oblique: 0.0,
        h_align: 0,
        v_align: 0,
    }))
}

#[test]
fn text_is_written_as_pdc2_writes_it() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(model, "TEXT", text("H \"74\"", 0.8));
    doc.put(model, "TEXT", text("Ø", 1.0));
    let (s, stats) = model_symbol(doc);
    let s = s.unwrap();
    assert_eq!(stats.converted["TEXT"], 2);
    assert_eq!(
        s.records[1],
        Record::Text(TextRecord {
            at: [0.5, -0.25],
            rotation: 0.0,
            height: 0.1,
            aspect: 0.8,
            value: "H \"74\"".into(),
        })
    );
    let file = String::from_utf8_lossy(&s.to_egms()).into_owned();
    // width: characters times height; the quotes escaped
    assert!(
        file.ends_with(
            "    gr2dobj font_height 0 0.100000\r\n\
             \x20   gr2dobj text 0 0.500000 -0.250000 0.000000 0.100000 \"\u{FFFD}\"\r\n\
             \x20   gr2dobj font_height 0 0.100000\r\n\
             \x20   gr2dobj font_aspect_ratio 0 0.800000\r\n\
             \x20   gr2dobj text 0 0.500000 -0.250000 0.000000 0.600000 \"H \\\"74\\\"\"\r\n\
             end gr2dobj compound 0\r\n"
        ),
        "{file}"
    );
    // Windows-1252
    assert!(s.to_egms().contains(&0xD8));
}

#[test]
fn file_is_the_pdc2_dialect() {
    let s = Symbol {
        layer: "72_X_D2_A".into(),
        layers: vec!["72_X_D2_A".into()],
        records: vec![
            Record::Line([0.0, -0.000_04, 1.234_56, 2.0]),
            Record::Point([-0.000_01, 0.5]),
            Record::Arc {
                center: [0.25, 0.5],
                radius: 0.1,
                start: 0.0,
                end: FRAC_PI_2,
            },
            Record::Circle {
                center: [0.0, 0.0],
                radius: 0.012_345,
            },
            Record::Ellipse {
                center: [0.0, 0.0],
                radii: [1.2, 0.6],
                rotation: PI,
            },
        ],
    };
    assert_eq!(
        String::from_utf8(s.to_egms()).unwrap(),
        "EGM version 1 0\r\n\
         common egm_type 0 x2DSYMBOL\r\n\
         begin gr2dobj compound 0\r\n\
         \x20   gr2dobj layer 0 72_X_D2_A\r\n\
         \x20   gr2dobj color 0 0 0 0\r\n\
         \x20   gr2dobj lines 0 1 0.000000 0.000000 1.234600 2.000000\r\n\
         \x20   gr2dobj points 0 1 0.000000 0.500000\r\n\
         \x20   gr2dobj arc 0 0.250000 0.500000 0.100000 0.000000 1.570800\r\n\
         \x20   gr2dobj circle 0 0.000000 0.000000 0.012300\r\n\
         \x20   gr2dobj ellipse 0 0.000000 0.000000 1.200000 0.600000 3.141593\r\n\
         end gr2dobj compound 0\r\n"
    );
}

/// Numbers are rounded as the old route rounded them: the 15 significant
/// digits a double prints as, then half away from zero.
#[test]
fn numbers_round_as_the_old_route_did() {
    let s = Symbol {
        layer: "0".into(),
        layers: vec!["0".into()],
        records: vec![
            Record::Line([
                -0.037_250_000_000_000_026,
                -0.037_249_999_999_999_76,
                0.275_749_999_999_999_94,
                0.0,
            ]),
            Record::Point([0.000_05, -0.000_05]),
            Record::Point([-0.000_049_999_999_9, 0.000_049_999_999_9]),
            Record::Point([1_234.567_85, -0.019_85]),
        ],
    };
    let file = String::from_utf8(s.to_egms()).unwrap();
    assert!(
        file.contains(
            "    gr2dobj lines 0 1 -0.037300 -0.037200 0.275800 0.000000\r\n\
             \x20   gr2dobj points 0 1 0.000100 -0.000100\r\n\
             \x20   gr2dobj points 0 1 0.000000 0.000000\r\n\
             \x20   gr2dobj points 0 1 1234.567900 -0.019900\r\n"
        ),
        "{file}"
    );
}

/// A TEXT in a block, "AB", 0.1 high, at (1, 0).
fn label(doc: &mut Doc) -> Handle {
    let b = doc.block("Label", [0.0; 3]);
    let mut t = text("AB", 1.0);
    if let Shape::Text(t) = &mut t {
        t.insertion = [1.0, 0.0];
    }
    doc.put(b, "TEXT", t);
    b
}

fn text_of(s: &Symbol) -> &TextRecord {
    match &s.records[0] {
        Record::Text(t) => t,
        r => panic!("{r:?}"),
    }
}

/// A mirrored text cannot be drawn mirrored: it is written readable over
/// the extent the mirrored one covers, on the same side of its baseline.
#[test]
fn mirrored_text_reads_forwards_over_the_same_extent() {
    for (rotation, at, turned) in [
        // mirrored in x: the baseline runs from (-1, 0) to (-1.2, 0); the
        // text from (-1.2, 0) to the right, upright
        (0.0, [-1.2, 0.0], 0.0),
        // and turned 90 degrees: the baseline from (0, -1) down to
        // (0, -1.2), the glyphs' tops to -x; the text from (0, -1.2) up
        (FRAC_PI_2, [0.0, -1.2], FRAC_PI_2),
    ] {
        let mut doc = Doc::new(6);
        let b = label(&mut doc);
        let sym = doc.block("Sym", [0.0; 3]);
        doc.put(
            sym,
            "INSERT",
            insert(b, [0.0, 0.0], [-1.0, 1.0, 1.0], rotation),
        );
        let (s, _) = block_symbol(doc, "Sym");
        let s = s.unwrap();
        let t = text_of(&s);
        assert!(
            close(t.at[0], at[0]) && close(t.at[1], at[1]),
            "{rotation}: {t:?}"
        );
        assert!(close(t.rotation, turned), "{rotation}: {t:?}");
        assert!(close(t.height, 0.1) && close(t.aspect, 1.0), "{t:?}");
    }
    // not mirrored, turned: from the insertion point, as it is
    let mut doc = Doc::new(6);
    let b = label(&mut doc);
    let sym = doc.block("Sym", [0.0; 3]);
    doc.put(sym, "INSERT", insert(b, [0.0, 0.0], [1.0; 3], FRAC_PI_2));
    let (s, _) = block_symbol(doc, "Sym");
    let s = s.unwrap();
    let t = text_of(&s);
    assert!(
        close(t.at[0], 0.0) && close(t.at[1], 1.0) && close(t.rotation, FRAC_PI_2),
        "{t:?}"
    );
}

/// The control codes of a TEXT are written as the characters they show;
/// what Windows-1252 lacks is written as '?' and counted.
#[test]
fn text_control_codes_become_characters() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(
        model,
        "TEXT",
        text("%%c50 %%p1%%%%%D90 %%u%%Ox%%u%%177\\U+20AC\\u+03a9%%z", 1.0),
    );
    let (s, stats) = model_symbol(doc);
    let s = s.unwrap();
    let t = text_of(&s);
    assert_eq!(
        t.value,
        "\u{D8}50 \u{B1}1%\u{B0}90 x\u{B1}\u{20AC}\u{3A9}%%z"
    );
    assert_eq!(
        stats.repaired["TEXT character not in Windows-1252, written as ?"],
        1
    );
    let file = s.to_egms();
    let line = file
        .split(|&b| b == b'\n')
        .find(|l| l.windows(4).any(|w| w == b"text"))
        .unwrap();
    assert!(
        line.ends_with(b"\"\xD850 \xB11%\xB090 x\xB1\x80?%%z\"\r"),
        "{}",
        String::from_utf8_lossy(line)
    );
}
