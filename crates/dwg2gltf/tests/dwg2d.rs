// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! The 2D single-block DWG of synthetic drawings: every kind it writes
//! comes back with the same values, layers and linetypes; INSERTs are
//! flattened; what it cannot write is counted.

use std::f64::consts::{FRAC_PI_2, PI};

use dwg2gltf::dwg::{self, Data, Extra, Hatch, HatchPath, Shape, SplineExtra, Text, TextStyle};
use dwg2gltf::dwg_writer::{
    Block, DrawColor, DwgBuilder, DwgVersion, LayerDef, MeshData, Pen, Plane, Style, Vertex2d,
};
use dwg2gltf::egms::symbol;
use dwg2gltf::{Document, Options, dwg2d};

fn options() -> Options {
    Options {
        units: Some(6),
        block_origin: true,
        ..Options::default()
    }
}

const FLAT: Plane = Plane {
    extrusion: [0.0, 0.0, 1.0],
    thickness: 0.0,
    elevation: 0.0,
};

/// A drawing (mm) with the block `Sym` holding every kind the 2D DWG
/// writes, `Inner` and `Outer` (an INSERT of `Inner`, turned and scaled
/// evenly), `Skew` (an uneven INSERT) and `Mixed` (a line and a MESH).
fn drawing() -> Vec<u8> {
    let mut b = DwgBuilder::new(DwgVersion::R2018, 4).unwrap();
    let continuous = b
        .standard_ltype("Continuous", "Solid line")
        .unwrap()
        .unwrap();
    let dash = b.ltype("DASH2", "__ __", 0.75, &[0.5, -0.25]).unwrap();
    let amber = b
        .layer_2d(&LayerDef {
            name: "72_AMBER",
            color: DrawColor::Rgb(0xFFBF00),
            off: false,
            frozen: false,
            locked: true,
            plot: false,
            linewt: 5,
            ltype: continuous,
        })
        .unwrap();
    let green = b
        .layer_2d(&LayerDef {
            name: "72_GREEN",
            color: DrawColor::Index(3),
            off: true,
            frozen: false,
            locked: false,
            plot: true,
            linewt: 31,
            ltype: dash,
        })
        .unwrap();
    let simplex = b
        .text_style(&TextStyle {
            name: "SIMPLE".into(),
            font: "simplex.shx".into(),
            bigfont: String::new(),
            height: 0.0,
            width_factor: 1.0,
            oblique: 0.0,
            generation: 0,
            last_height: 2.5,
            is_shape: false,
            is_vertical: false,
        })
        .unwrap();
    let pen = |layer, color| Pen {
        layer,
        color,
        ltype_flags: 0,
        ltype: 0,
        ltype_scale: 1.0,
        linewt: 29,
        invisible: false,
    };
    let by_layer = pen(amber, DrawColor::ByLayer);
    let dashed = Pen {
        ltype_flags: 3,
        ltype: dash,
        ltype_scale: 2.0,
        linewt: 9,
        ..pen(green, DrawColor::Index(18))
    };

    let s = b.block("Sym").unwrap();
    b.line_2d(
        s,
        [0.0; 3],
        [10.0, 0.0, 0.0],
        FLAT,
        &pen(amber, DrawColor::Rgb(0x123456)),
    )
    .unwrap();
    let below = Plane {
        extrusion: [0.0, 0.0, -1.0],
        ..FLAT
    };
    b.arc(s, [-5.0, 2.0, 0.0], 3.0, [4.0, 1.5 * PI], below, &dashed)
        .unwrap();
    b.circle(
        s,
        [1.0, 1.0, 0.0],
        0.5,
        FLAT,
        &pen(green, DrawColor::ByBlock),
    )
    .unwrap();
    b.ellipse(
        s,
        [0.0, 5.0, 0.0],
        [2.0, 0.0, 0.0],
        0.5,
        [0.0, PI],
        [0.0, 0.0, 1.0],
        &by_layer,
    )
    .unwrap();
    let lw = Plane {
        elevation: 0.25,
        ..FLAT
    };
    b.lwpolyline(
        s,
        512,
        &[[0.0, 0.0], [4.0, 0.0], [4.0, 3.0]],
        &[0.0, 0.5, 0.0],
        0.0,
        &[],
        lw,
        &by_layer,
    )
    .unwrap();
    let v = |x: f64, y: f64, bulge: f64| Vertex2d {
        point: [x, y, 0.0],
        bulge,
        flag: 0,
        widths: [0.0, 0.0],
        pen: by_layer,
    };
    b.polyline_2d(
        s,
        1,
        0,
        [0.0, 0.0],
        &[v(0.0, -1.0, 0.0), v(3.0, -1.0, -0.25), v(3.0, -4.0, 0.0)],
        FLAT,
        &by_layer,
    )
    .unwrap();
    b.polyline_3d(
        s,
        0,
        0,
        &[
            ([0.0, 0.0, 0.0], 32, by_layer),
            ([1.0, 2.0, 0.0], 32, by_layer),
        ],
        &by_layer,
    )
    .unwrap();
    let spline = SplineExtra {
        scenario: 1,
        splineflags: 0,
        knotparam: 15,
        rational: true,
        closed: false,
        periodic: false,
        weighted: true,
        knot_tol: 1e-10,
        ctrl_tol: 1e-10,
        fit_tol: 0.0,
        beg_tangent: [0.0; 3],
        end_tangent: [0.0; 3],
    };
    b.spline(
        s,
        2,
        &[[0.0, 0.0, 0.0], [1.0, 1.0, 0.0], [2.0, 0.0, 0.0]],
        &[1.0, 0.7, 1.0],
        &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        &[],
        &spline,
        &by_layer,
    )
    .unwrap();
    b.point(s, [2.0, 2.0, 0.0], 0.0, FLAT, &by_layer).unwrap();
    let text = Text {
        value: "A1".into(),
        insertion: [1.0, -2.0],
        alignment: Some([1.5, -2.0]),
        elevation: 0.0,
        height: 0.1,
        rotation: FRAC_PI_2,
        width_factor: 1.0,
        oblique: 0.0,
        h_align: 4,
        v_align: 0,
    };
    b.text(s, &text, simplex, 0, FLAT, &by_layer).unwrap();
    let hatch = Hatch {
        name: "SOLID".into(),
        solid: true,
        gradient: false,
        associative: false,
        pattern_type: 1,
        style: 0,
        elevation: 0.0,
        paths: vec![HatchPath {
            flag: 2,
            closed: true,
            points: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]],
            bulges: vec![],
            edges: false,
        }],
        pixel_size: None,
    };
    b.hatch(s, &hatch, [0.0, 0.0, 1.0], &pen(amber, DrawColor::Index(1)))
        .unwrap();
    b.end_block(s).unwrap();

    let style = Style {
        layer: amber,
        material: None,
    };
    let inner = b.block("Inner").unwrap();
    b.line_2d(inner, [0.0; 3], [1.0, 0.0, 0.0], FLAT, &by_layer)
        .unwrap();
    b.arc(
        inner,
        [1.0, 0.0, 0.0],
        1.0,
        [0.0, FRAC_PI_2],
        FLAT,
        &by_layer,
    )
    .unwrap();
    b.end_block(inner).unwrap();
    let outer = b.block("Outer").unwrap();
    b.insert(
        outer,
        "Inner",
        [1.0, 2.0, 0.0],
        [2.0; 3],
        FRAC_PI_2,
        [0.0, 0.0, 1.0],
        style,
    )
    .unwrap();
    b.line_2d(outer, [0.0; 3], [0.0, 1.0, 0.0], FLAT, &by_layer)
        .unwrap();
    b.end_block(outer).unwrap();
    let skew = b.block("Skew").unwrap();
    b.insert(
        skew,
        "Inner",
        [0.0; 3],
        [1.0, 2.0, 1.0],
        0.0,
        [0.0, 0.0, 1.0],
        style,
    )
    .unwrap();
    b.line_2d(skew, [0.0; 3], [0.0, 1.0, 0.0], FLAT, &by_layer)
        .unwrap();
    b.end_block(skew).unwrap();
    let mixed = b.block("Mixed").unwrap();
    b.line_2d(mixed, [0.0; 3], [0.0, 1.0, 0.0], FLAT, &by_layer)
        .unwrap();
    mesh(&mut b, mixed, style);
    b.end_block(mixed).unwrap();
    // a line end one step of a double from its start
    let ulp = b.block("Ulp").unwrap();
    b.line_2d(ulp, [1.0, 1.0, 0.0], [ULP_END, 1.0, 0.0], FLAT, &by_layer)
        .unwrap();
    b.end_block(ulp).unwrap();
    b.encode().unwrap()
}

/// The double after 1.0.
const ULP_END: f64 = 1.000_000_000_000_000_2;

fn mesh(b: &mut DwgBuilder, block: Block, style: Style) {
    let m = MeshData {
        vertices: &[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 1.0]],
        faces: &[3, 0, 1, 2],
        normals: None,
        uvs: None,
        double_sided: None,
    };
    b.mesh(block, &m, style).unwrap();
}

fn doc(data: Vec<u8>) -> Document {
    Document::new(dwg::read_bytes(data, "test.dwg").unwrap(), None)
}

fn block(doc: &Document, name: &str) -> usize {
    doc.blocks_named(&[name.to_string()]).unwrap()[0]
}

/// The entities of a block (vertices after their polyline), one line
/// each, with names for the layer, linetype and text style handles.
fn entities(doc: &Document, root: usize) -> Vec<String> {
    let name = |h: u64| match doc.get(h).map(|o| &o.data) {
        Some(Data::Layer(l)) => l.name.clone(),
        Some(Data::Ltype(l)) => l.name.clone(),
        Some(Data::TextStyle(s)) => s.name.clone(),
        _ => String::new(),
    };
    let mut out = vec![];
    for i in doc.block_entities(root) {
        let mut list = vec![i];
        if doc.objects[i].kind.starts_with("POLYLINE") {
            list.extend(doc.sub_entities(i, "VERTEX"));
        }
        for i in list {
            let o = &doc.objects[i];
            let Data::Entity(e) = &o.data else { continue };
            let extra = match e.extra.as_deref() {
                Some(Extra::Text { style, generation }) => format!("{} {generation}", name(*style)),
                Some(x) => format!("{x:?}"),
                None => String::new(),
            };
            let shape = match &e.shape {
                Shape::Polyline {
                    flag,
                    elevation,
                    widths,
                    ..
                } => format!("{flag} {elevation} {widths:?}"),
                s => format!("{s:?}"),
            };
            out.push(format!(
                "{} {} {:?} {:?} {} {} {} {} {} {:?} {:?} {shape} {extra}",
                o.kind,
                name(e.layer),
                e.color,
                e.line.raw_color,
                e.line.ltype_flags,
                name(e.line.ltype),
                e.line.ltype_scale,
                e.line.linewt,
                e.invisible,
                e.thickness,
                e.extrusion,
            ));
        }
    }
    out
}

/// The layers and linetypes, as they would be compared by a user.
fn tables(doc: &Document) -> Vec<String> {
    let mut out = vec![];
    for o in &doc.objects {
        match &o.data {
            Data::Layer(l) => {
                let lt = match doc.get(l.style.ltype).map(|o| &o.data) {
                    Some(Data::Ltype(t)) => t.name.clone(),
                    _ => String::new(),
                };
                out.push(format!(
                    "LAYER {} {:?} {} {} {} {} {} {lt}",
                    l.name, l.color, l.off, l.frozen, l.style.locked, l.style.plot, l.style.linewt
                ))
            }
            Data::Ltype(t) => out.push(format!(
                "LTYPE {} {} {:?}",
                t.name,
                t.pattern_len,
                t.dashes.iter().map(|d| d.length).collect::<Vec<_>>()
            )),
            Data::TextStyle(s) => out.push(format!("STYLE {s:?}")),
            _ => {}
        }
    }
    out.sort();
    out
}

/// Every kind comes back as itself with its values; the layers, the
/// linetypes and the style in use come along; the DWG says meters, as the
/// 3D single-block DWG, whatever the drawing says (here mm).
#[test]
fn every_kind_comes_back_with_its_values() {
    let src = doc(drawing());
    let (data, report) = dwg2d::write(&src, block(&src, "Sym"), &options()).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let out = doc(data);
    assert_eq!(src.insunits(), 4);
    assert_eq!(out.insunits(), 6);
    let ms = out.model_space.unwrap();
    let want = entities(&src, block(&src, "Sym"));
    let kinds: Vec<&str> = want.iter().map(|l| l.split(' ').next().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "LINE",
            "ARC",
            "CIRCLE",
            "ELLIPSE",
            "LWPOLYLINE",
            "POLYLINE_2D",
            "VERTEX_2D",
            "VERTEX_2D",
            "VERTEX_2D",
            "POLYLINE_3D",
            "VERTEX_3D",
            "VERTEX_3D",
            "SPLINE",
            "POINT",
            "TEXT",
            "HATCH"
        ]
    );
    assert_eq!(entities(&out, ms), want);
    // the source's tables less the unused: the block's own layers, the
    // linetypes and the style it uses (layer 0 aside: the builder leaves
    // it ByBlock, which a layer cannot be, and the DWG has it white)
    let src_tables = tables(&src);
    for t in tables(&out).iter().filter(|t| !t.starts_with("LAYER 0 ")) {
        assert!(src_tables.contains(t), "{t} not in {src_tables:#?}");
    }
    for t in [
        "LAYER 72_AMBER",
        "LAYER 72_GREEN",
        "LTYPE DASH2",
        "STYLE TextStyle { name: \"SIMPLE\"",
    ] {
        assert!(tables(&out).iter().any(|l| l.starts_with(t)), "{t}");
    }
    // and its 2D symbol is the block's
    assert_eq!(
        symbol(&out, ms, &options()).0.unwrap().to_egms(),
        symbol(&src, block(&src, "Sym"), &options())
            .0
            .unwrap()
            .to_egms()
    );
}

/// The same block gives the same bytes.
#[test]
fn the_same_block_gives_the_same_bytes() {
    let src = doc(drawing());
    let a = dwg2d::write(&src, block(&src, "Sym"), &options())
        .unwrap()
        .0;
    let b = dwg2d::write(&src, block(&src, "Sym"), &options())
        .unwrap()
        .0;
    assert_eq!(a, b);
}

/// INSERTs are flattened as for the EGMS symbol: no INSERT and no block
/// in the DWG, the inserted entities turned and scaled in place.
#[test]
fn inserts_are_flattened() {
    let src = doc(drawing());
    let (data, report) = dwg2d::write(&src, block(&src, "Outer"), &options()).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    let out = doc(data);
    let ms = out.model_space.unwrap();
    let kinds: Vec<String> = out
        .block_entities(ms)
        .iter()
        .map(|&i| out.objects[i].kind.clone())
        .collect();
    assert_eq!(kinds, ["LINE", "LINE", "ARC"]);
    assert!(out.named_blocks().is_empty());
    assert_eq!(
        symbol(&out, ms, &options()).0.unwrap().to_egms(),
        symbol(&src, block(&src, "Outer"), &options())
            .0
            .unwrap()
            .to_egms()
    );
}

/// What it cannot write is counted: an arc under an uneven INSERT scale
/// (a line stays a line), a MESH.
#[test]
fn what_it_cannot_write_is_counted() {
    let src = doc(drawing());
    let (data, report) = dwg2d::write(&src, block(&src, "Skew"), &options()).unwrap();
    assert_eq!(
        report.skipped.into_iter().collect::<Vec<_>>(),
        [(
            "ARC (uneven INSERT scale, not in the 2D DWG)".to_string(),
            1
        )]
    );
    let out = doc(data);
    assert_eq!(out.block_entities(out.model_space.unwrap()).len(), 2);
    let (_, report) = dwg2d::write(&src, block(&src, "Mixed"), &options()).unwrap();
    assert_eq!(
        report.skipped.into_iter().collect::<Vec<_>>(),
        [("MESH (not in the 2D DWG)".to_string(), 1)]
    );
}

/// `--units` (here mm) scales the DWG as it scales the symbol, as for the
/// 3D pair: the DWG holds meters and converts back to the same symbol.
#[test]
fn units_scale_the_dwg_as_the_symbol() {
    let src = doc(drawing());
    let mm = Options {
        units: Some(4),
        ..options()
    };
    for name in ["Sym", "Outer"] {
        let (data, _) = dwg2d::write(&src, block(&src, name), &mm).unwrap();
        let out = doc(data);
        assert_eq!(out.insunits(), 6);
        let ms = out.model_space.unwrap();
        assert_eq!(
            symbol(&out, ms, &options()).0.unwrap().to_egms(),
            symbol(&src, block(&src, name), &mm).0.unwrap().to_egms(),
            "{name}"
        );
        assert_ne!(
            symbol(&out, ms, &options()).0.unwrap().to_egms(),
            symbol(&src, block(&src, name), &options())
                .0
                .unwrap()
                .to_egms(),
            "{name}"
        );
    }
}

/// The layer settings come out as set, not as LibreDWG's encoder would
/// derive them for a drawing it counts as a DXF import (its patch
/// libredwg-add-layer-flags): a locked, not plotted layer and one that is
/// off.
#[test]
fn layer_settings_are_kept() {
    let src = doc(drawing());
    let (data, _) = dwg2d::write(&src, block(&src, "Sym"), &options()).unwrap();
    let out = doc(data);
    let layer = |name: &str| {
        out.objects
            .iter()
            .find_map(|o| match &o.data {
                Data::Layer(l) if l.name == name => Some(l),
                _ => None,
            })
            .unwrap()
    };
    let amber = layer("72_AMBER");
    assert!(amber.style.locked && !amber.style.plot && !amber.off && !amber.frozen);
    assert_eq!(amber.style.linewt, 5);
    let green = layer("72_GREEN");
    assert!(green.off && green.style.plot && !green.style.locked && !green.frozen);
}

/// A coordinate one step of a double from its default (a line end next
/// to its start) comes back as it is, not as the default (LibreDWG's
/// patch libredwg-exact-default-doubles).
#[test]
fn a_double_next_to_its_default_is_kept() {
    assert_eq!(ULP_END, 1.0f64.next_up());
    let src = doc(drawing());
    let (data, _) = dwg2d::write(&src, block(&src, "Ulp"), &options()).unwrap();
    let out = doc(data);
    let ends: Vec<f64> = out
        .block_entities(out.model_space.unwrap())
        .iter()
        .filter_map(|&i| match &out.objects[i].data {
            Data::Entity(e) => match e.shape {
                Shape::Line { end, .. } => Some(end[0]),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].to_bits(), ULP_END.to_bits());
}

/// A block whose base point is not the origin: without
/// `Options::block_origin` the DWG moves it to the origin as the symbol
/// does, so both place the block alike; with it neither moves it.
#[test]
fn a_base_point_is_moved_as_in_the_symbol() {
    let mut src = doc(drawing());
    let outer = block(&src, "Outer");
    match &mut src.objects[outer].data {
        Data::BlockHeader(b) => b.base_pt = [0.5, -2.0, 0.0],
        _ => unreachable!(),
    }
    let moved = Options {
        block_origin: false,
        ..options()
    };
    let mut symbols = vec![];
    for opt in [&moved, &options()] {
        let (data, _) = dwg2d::write(&src, outer, opt).unwrap();
        let out = doc(data);
        let written = symbol(&out, out.model_space.unwrap(), &options())
            .0
            .unwrap();
        assert_eq!(written, symbol(&src, outer, opt).0.unwrap());
        symbols.push(written);
    }
    // the move is there: the line from the block's origin now starts at
    // minus the base point
    assert_ne!(symbols[0], symbols[1]);
    let text = String::from_utf8_lossy(&symbols[0].to_egms()).into_owned();
    assert!(
        text.contains("gr2dobj lines 0 1 -0.500000 2.000000 -0.500000 3.000000"),
        "{text}"
    );
}
