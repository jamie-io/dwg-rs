// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! EGMS output: a drawing's model space or one block as an OFML 2D symbol
//! ("The 2D vector file format", OFML 2.0, Appendix C), written as the
//! PDC2 data tool's BricsCAD route writes it, so that its readers take
//! the file as they took the old ones.
//!
//! What the old route did, and what is kept: the block is flattened
//! (INSERTs exploded, also mirrored and scaled ones), polylines are
//! exploded into lines and arcs, splines become lines, and the entities
//! are written one record each in the order that route dumped them (see
//! [`Walker::chain`]); coordinates are the drawing's X and Y (the base
//! point not subtracted, Z dropped), rounded to 4 decimals and printed with
//! 6; one `layer` record (the first entity's layer) and black for all.
//! Arcs are written as the drawing has them, also where their plane is
//! turned over (the old route wrote these mirrored). Fills (HATCH, SOLID),
//! 3D geometry and other annotation are left out, with a skip label each.

use std::f64::consts::{PI, TAU};
use std::rc::Rc;

use crate::convert::{
    ACIS_ENTITIES, ANNOTATION, DEVIATION_M, Options, QUIET_DECODE_ERRORS, STRUCTURAL, Stats,
};
use crate::dwg::{Data, Entity, Handle, Shape, Text};
use crate::geom::{
    Mat, Vec3, apply, arc_end, arc_segments, bspline_points, catmull_rom, chain, cross, length,
    mat_mul, mul, normalize, ocs_axes, ocs_matrix, rotate_z, scale, translate,
};
use crate::limits::{MAX_NESTING, MAX_SPLINE_DEGREE};
use crate::model::{Document, unit_to_meters};

/// Entities that are 3D geometry: left out of a 2D symbol, as the old
/// route left them ("Vielflächennetz ist keine gültige 2D-Entität").
const SOLID_3D: &[&str] = &["3DFACE", "POLYLINE_PFACE", "POLYLINE_MESH", "MESH"];

/// One drawing record of an EGMS file, in output coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// `lines`: one segment.
    Line([f64; 4]),
    /// `points`: a snap point.
    Point([f64; 2]),
    /// `arc`: counter-clockwise from `start` to `end` (radians in 0..2 pi).
    Arc {
        center: [f64; 2],
        radius: f64,
        start: f64,
        end: f64,
    },
    Circle {
        center: [f64; 2],
        radius: f64,
    },
    /// A full ellipse; `rotation`: the angle of the first radius's axis.
    Ellipse {
        center: [f64; 2],
        radii: [f64; 2],
        rotation: f64,
    },
    /// `text` with its `font_height` (and `font_aspect_ratio`).
    Text(TextRecord),
}

/// A `text` record and the attributes written before it.
#[derive(Debug, Clone, PartialEq)]
pub struct TextRecord {
    /// The reference point: the start of the baseline.
    pub at: [f64; 2],
    pub rotation: f64,
    pub height: f64,
    /// The width factor (`font_aspect_ratio`), 1 for none.
    pub aspect: f64,
    pub value: String,
}

/// The content of one EGMS file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Symbol {
    /// The layer of the first record's entity.
    pub layer: String,
    pub records: Vec<Record>,
    /// The layers of the entities that gave records, in the order of
    /// their first record (`layer` first); not written to the file.
    pub layers: Vec<String>,
}

impl Symbol {
    /// Whether every number in it is finite.
    pub fn is_finite(&self) -> bool {
        self.records.iter().all(|r| match r {
            Record::Line(v) => v.iter().all(|x| x.is_finite()),
            Record::Point(v) => v.iter().all(|x| x.is_finite()),
            Record::Arc {
                center,
                radius,
                start,
                end,
            } => [center[0], center[1], *radius, *start, *end]
                .iter()
                .all(|x| x.is_finite()),
            Record::Circle { center, radius } => [center[0], center[1], *radius]
                .iter()
                .all(|x| x.is_finite()),
            Record::Ellipse {
                center,
                radii,
                rotation,
            } => [center[0], center[1], radii[0], radii[1], *rotation]
                .iter()
                .all(|x| x.is_finite()),
            Record::Text(t) => [t.at[0], t.at[1], t.rotation, t.height, t.aspect]
                .iter()
                .all(|x| x.is_finite()),
        })
    }

    /// The file: the PDC2 dialect of EGMS (one compound, one layer, black,
    /// 4-space indent, CRLF, Windows-1252 text).
    pub fn to_egms(&self) -> Vec<u8> {
        let mut out = String::new();
        let mut line = |s: &str| {
            out.push_str(s);
            out.push_str("\r\n");
        };
        line("EGM version 1 0");
        line("common egm_type 0 x2DSYMBOL");
        line("begin gr2dobj compound 0");
        line(&format!("    gr2dobj layer 0 {}", self.layer));
        line("    gr2dobj color 0 0 0 0");
        for r in &self.records {
            for l in record_lines(r) {
                line(&format!("    gr2dobj {l}"));
            }
        }
        line("end gr2dobj compound 0");
        cp1252(&out)
    }
}

/// `v` rounded to 4 decimals as the old route rounded it: its 15
/// significant digits (what a double prints as), then half away from zero.
/// -0.037250000000000026 becomes -0.0373, -0.03724999999999976 -0.0372 and
/// 0.27574999999999994 (0.275750000000000) 0.2758.
fn round4(v: f64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    // d.dddddddddddddde<exp>: the 15 digits as an integer times 10^(exp-14)
    let s = format!("{:.14e}", v.abs());
    let (mantissa, exp) = s.split_once('e').expect("exponent");
    let digits: i64 = mantissa.replace('.', "").parse().expect("digits");
    let exp: i32 = exp.parse().expect("exponent");
    // v * 1e4 = digits * 10^(exp - 10)
    let shift = exp - 10;
    let q = if shift >= 0 {
        if shift > 4 {
            return v; // above 1e15: no decimals to round
        }
        digits as f64 * 10f64.powi(shift)
    } else if shift < -16 {
        0.0
    } else {
        let p = 10i64.pow((-shift) as u32);
        ((digits + p / 2) / p) as f64
    };
    v.signum() * q / 1e4
}

/// A number as the old route printed it: rounded to 4 decimals
/// ([`round4`]), then with 6, never "-0.000000".
fn num(v: f64) -> String {
    let r = round4(v);
    let r = if r == 0.0 { 0.0 } else { r };
    format!("{r:.6}")
}

/// A number printed with 6 decimals, never "-0.000000".
fn fixed6(v: f64) -> String {
    let s = format!("{v:.6}");
    if s == "-0.000000" {
        "0.000000".into()
    } else {
        s
    }
}

fn nums(vs: &[f64]) -> String {
    vs.iter().map(|&v| num(v)).collect::<Vec<_>>().join(" ")
}

/// The text of a record (several lines for text: its attributes first).
fn record_lines(r: &Record) -> Vec<String> {
    match r {
        Record::Line(p) => vec![format!("lines 0 1 {}", nums(p))],
        Record::Point(p) => vec![format!("points 0 1 {}", nums(p))],
        Record::Arc {
            center,
            radius,
            start,
            end,
        } => vec![format!(
            "arc 0 {}",
            nums(&[center[0], center[1], *radius, *start, *end])
        )],
        Record::Circle { center, radius } => {
            vec![format!(
                "circle 0 {}",
                nums(&[center[0], center[1], *radius])
            )]
        }
        // the rotation as PDC2 computed it, from the rounded axis, not
        // rounded again
        Record::Ellipse {
            center,
            radii,
            rotation,
        } => vec![format!(
            "ellipse 0 {} {}",
            nums(&[center[0], center[1], radii[0], radii[1]]),
            fixed6(*rotation)
        )],
        Record::Text(t) => text_lines(t),
    }
}

/// A text record as PDC2's own writer has it: `font_height`, then
/// `font_aspect_ratio` unless 1, then `text x y rotation width "string"`
/// with the width taken as the string's length times the height (the
/// fonts' widths are not known). The string is quoted with C escapes, as
/// the format defines.
fn text_lines(t: &TextRecord) -> Vec<String> {
    let height = round4(t.height);
    let mut out = vec![format!("font_height 0 {}", num(height))];
    if round4(t.aspect) != 1.0 {
        out.push(format!("font_aspect_ratio 0 {}", num(t.aspect)));
    }
    let width = t.value.chars().count() as f64 * height;
    let mut quoted = String::new();
    for c in t.value.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if (c as u32) < 0x20 => quoted.push(' '),
            c => quoted.push(c),
        }
    }
    out.push(format!(
        "text 0 {} \"{quoted}\"",
        nums(&[t.at[0], t.at[1], t.rotation, width])
    ));
    out
}

/// The characters of Windows-1252's codes 0x80 to 0x9F (the five unused
/// codes as the C1 controls).
const HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// Windows-1252 bytes; characters it lacks become '?'.
fn cp1252(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c as u32 {
            0..0x80 | 0xA0..0x100 => c as u32 as u8,
            _ => HIGH
                .iter()
                .position(|&h| h == c)
                .map_or(b'?', |i| 0x80 + i as u8),
        })
        .collect()
}

/// An entity of a block chain, as the old route held it while it
/// flattened and exploded the block (see [`Walker::chain`]).
enum Node {
    /// An entity of the drawing: `m` maps its block's coordinates to the
    /// output's; `inherited` is the layer an INSERT hands down to layer-0
    /// content (for whether it is shown); `path` the blocks it is inside.
    Entity {
        index: usize,
        m: Mat,
        inherited: Option<Handle>,
        path: Rc<Vec<usize>>,
    },
    /// What an exploded polyline left: lines and arcs, with its layer.
    Pieces(Vec<Record>, Handle),
    /// A spline turned into a polyline, exploded in the next pass.
    Spline(Vec<Record>, Handle),
    /// Taken out by a pass.
    Gone,
}

/// Convert model space (`root` its index) or a block as a 2D symbol; None
/// when nothing in it is drawn in EGMS. Coordinates in meters as the
/// options' units say, without units the drawing's own numbers (as OFML
/// takes them); a block's base point is moved to the origin unless
/// [`Options::block_origin`] is set.
pub fn symbol(doc: &Document, root: usize, options: &Options) -> (Option<Symbol>, Stats) {
    let unit = unit_to_meters(options.units.unwrap_or(6));
    let mut m = scale([unit; 3]);
    if let Data::BlockHeader(b) = &doc.objects[root].data
        && !options.block_origin
        && Some(root) != doc.model_space
    {
        m = mat_mul(&m, &translate(mul(b.base_pt, -1.0)));
    }
    let mut w = Walker {
        doc,
        opt: options,
        stats: Stats::default(),
        instances: 0,
        instance_limit_hits: 0,
        line_points: 0,
        line_limit_hits: 0,
    };
    let nodes = w.chain(root, m);
    let mut records = vec![];
    let mut layers: Vec<Handle> = vec![];
    // the old route dumped the block's entity list from its end
    for node in nodes.into_iter().rev() {
        let (recs, layer_h) = match node {
            Node::Entity {
                index,
                m,
                inherited,
                ..
            } => match w.entity(index, &m, inherited) {
                Some(done) => done,
                None => continue,
            },
            // the pieces were appended in order, and read from the end
            Node::Pieces(mut recs, l) | Node::Spline(mut recs, l) => {
                recs.reverse();
                (recs, l)
            }
            Node::Gone => continue,
        };
        if recs.is_empty() {
            continue;
        }
        if !layers.contains(&layer_h) {
            layers.push(layer_h);
        }
        records.extend(recs);
    }
    w.finish();
    let mut stats = w.stats;
    stats.lines = records.len();
    if records.is_empty() {
        return (None, stats);
    }
    let name = |h: &Handle| {
        doc.layers
            .get(h)
            .map_or_else(|| "0".to_string(), |l| l.name.clone())
    };
    let mut names: Vec<String> = vec![];
    for n in layers.iter().map(name) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    let layer = names[0].clone();
    if !layer.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        stats.warnings.push(format!(
            "the layer name \"{layer}\" has characters other than ASCII letters, digits \
             and underscores, which EGMS readers may not accept"
        ));
    }
    (
        Some(Symbol {
            layer,
            records,
            layers: names,
        }),
        stats,
    )
}

struct Walker<'a> {
    doc: &'a Document,
    opt: &'a Options,
    stats: Stats,
    instances: usize,
    instance_limit_hits: usize,
    line_points: usize,
    line_limit_hits: usize,
}

impl Walker<'_> {
    fn finish(&mut self) {
        for (hits, what, limit) in [
            (
                self.instance_limit_hits,
                "block instances",
                self.opt.limits.instances,
            ),
            (
                self.line_limit_hits,
                "line points",
                self.opt.limits.line_points,
            ),
        ] {
            if hits > 0 {
                self.warn(format!(
                    "the drawing needs more than {limit} {what} (the limit); \
                     the rest is left out"
                ));
            }
        }
        if self.doc.decode_error & !QUIET_DECODE_ERRORS != 0 {
            self.warn(format!(
                "LibreDWG reported recoverable decode errors (0x{:x}): output may be incomplete",
                self.doc.decode_error
            ));
        }
    }

    fn warn(&mut self, w: String) {
        if !self.stats.warnings.contains(&w) {
            self.stats.warnings.push(w);
        }
    }

    fn skip(&mut self, what: String) {
        *self.stats.skipped.entry(what).or_default() += 1;
    }

    fn converted(&mut self, kind: &str) {
        *self.stats.converted.entry(kind.into()).or_default() += 1;
    }

    /// The entities of `root` in the order the old route dumped them,
    /// reversed: it read a block's entity list from the end, and each pass
    /// replaced the entities it exploded by their pieces at the list's end.
    /// First INSERTs are exploded until none is left (the flattening),
    /// then polylines into lines and arcs, splines into polylines, and in a
    /// second pass these into lines.
    fn chain(&mut self, root: usize, m: Mat) -> Vec<Node> {
        let path = Rc::new(vec![root]);
        let mut nodes: Vec<Node> = self
            .doc
            .block_entities(root)
            .into_iter()
            .map(|index| Node::Entity {
                index,
                m,
                inherited: None,
                path: path.clone(),
            })
            .collect();
        loop {
            let inserts = self.pass(
                &mut nodes,
                |w, n| w.is_shape(n, |s| matches!(s, Shape::Insert { .. })),
                Self::insert,
            );
            if !inserts {
                break;
            }
        }
        self.pass(
            &mut nodes,
            |w, n| w.is_kind(n, &["LWPOLYLINE", "POLYLINE_2D", "POLYLINE_3D", "SPLINE"]),
            Self::explode,
        );
        self.pass(
            &mut nodes,
            |_, n| matches!(n, Node::Spline(..)),
            |_, n| match n {
                Node::Spline(recs, l) => vec![Node::Pieces(recs, l)],
                n => vec![n],
            },
        );
        nodes
    }

    /// One pass over the list from its end: each node `explodable` picks is
    /// taken out and what `explode` makes of it appended. Whether any was.
    fn pass(
        &mut self,
        nodes: &mut Vec<Node>,
        explodable: impl Fn(&Self, &Node) -> bool,
        mut explode: impl FnMut(&mut Self, Node) -> Vec<Node>,
    ) -> bool {
        let picked: Vec<usize> = (0..nodes.len())
            .rev()
            .filter(|&i| explodable(self, &nodes[i]))
            .collect();
        for &i in &picked {
            let node = std::mem::replace(&mut nodes[i], Node::Gone);
            let pieces = explode(self, node);
            nodes.extend(pieces);
        }
        !picked.is_empty()
    }

    fn is_shape(&self, n: &Node, f: impl Fn(&Shape) -> bool) -> bool {
        match n {
            Node::Entity { index, .. } => {
                matches!(&self.doc.objects[*index].data, Data::Entity(e) if f(&e.shape))
            }
            _ => false,
        }
    }

    fn is_kind(&self, n: &Node, kinds: &[&str]) -> bool {
        match n {
            Node::Entity { index, .. } => {
                let o = &self.doc.objects[*index];
                matches!(o.data, Data::Entity(_)) && kinds.contains(&o.kind.as_str())
            }
            _ => false,
        }
    }

    /// The layer that decides whether an entity is shown, and whether it
    /// is: hidden by its layer (an INSERT only by a frozen one), or
    /// invisible.
    fn shown(&mut self, kind: &str, ent: &Entity, inherited: Option<Handle>) -> bool {
        if ent.invisible || STRUCTURAL.contains(&kind) {
            return false;
        }
        let layer_h = match inherited {
            Some(h) if self.doc.is_layer_zero(ent.layer) => h,
            _ => ent.layer,
        };
        let hidden = match (&ent.shape, self.doc.layers.get(&layer_h)) {
            (Shape::Insert { .. }, Some(l)) => l.frozen,
            (_, Some(l)) => !l.visible,
            (_, None) => false,
        };
        if hidden {
            self.skip(format!("{kind} (hidden layer)"));
        }
        !hidden
    }

    /// An INSERT or MINSERT exploded: its block's entities for each cell.
    fn insert(&mut self, node: Node) -> Vec<Node> {
        let Node::Entity {
            index,
            m,
            inherited,
            path,
        } = node
        else {
            return vec![];
        };
        let doc = self.doc;
        let obj = &doc.objects[index];
        let kind = obj.kind.as_str();
        let Data::Entity(ent) = &obj.data else {
            return vec![];
        };
        let Shape::Insert {
            block,
            ins_pt,
            scale: s,
            rotation,
            cols,
            rows,
            col_spacing,
            row_spacing,
        } = &ent.shape
        else {
            return vec![];
        };
        if !self.shown(kind, ent, inherited) {
            return vec![];
        }
        let Some(bi) = doc
            .index(*block)
            .filter(|&i| matches!(doc.objects[i].data, Data::BlockHeader(_)))
        else {
            self.skip(format!("{kind} (missing block)"));
            return vec![];
        };
        let Data::BlockHeader(b) = &doc.objects[bi].data else {
            unreachable!()
        };
        if s.contains(&0.0) {
            self.skip(format!("{kind} (zero scale)"));
            return vec![];
        }
        if path.contains(&bi) {
            self.skip(format!("{kind} (block inserts itself)"));
            return vec![];
        }
        if path.len() > MAX_NESTING {
            self.skip(format!("{kind} (nesting too deep)"));
            return vec![];
        }
        if b.xref.is_some() {
            self.warn(format!(
                "INSERT of external reference {} (not resolved)",
                b.name
            ));
            self.skip(format!("{kind} (xref)"));
            return vec![];
        }
        let (cols, rows) = ((*cols).max(1), (*rows).max(1));
        let cells = cols as usize * rows as usize;
        if self.instances + cells > self.opt.limits.instances {
            self.instance_limit_hits += 1;
            self.skip(format!("{kind} (instance limit reached)"));
            return vec![];
        }
        self.instances += cells;
        self.stats.instances += cells;
        self.converted(kind);
        let layer_h = match inherited {
            Some(h) if doc.is_layer_zero(ent.layer) => h,
            _ => ent.layer,
        };
        let head = chain(&[
            m,
            ocs_matrix(ent.extrusion),
            translate(*ins_pt),
            rotate_z(*rotation),
        ]);
        let tail = chain(&[scale(*s), translate(mul(b.base_pt, -1.0))]);
        let mut inner = (*path).clone();
        inner.push(bi);
        let inner = Rc::new(inner);
        let entities = doc.block_entities(bi);
        let mut out = vec![];
        for r in 0..rows {
            for c in 0..cols {
                let cell = chain(&[
                    head,
                    translate([c as f64 * col_spacing, r as f64 * row_spacing, 0.0]),
                    tail,
                ]);
                out.extend(entities.iter().map(|&index| Node::Entity {
                    index,
                    m: cell,
                    inherited: Some(layer_h),
                    path: inner.clone(),
                }));
            }
        }
        out
    }

    /// A polyline exploded into lines and arcs, a spline into a polyline
    /// (lines).
    fn explode(&mut self, node: Node) -> Vec<Node> {
        let Node::Entity {
            index,
            m,
            inherited,
            ..
        } = node
        else {
            return vec![];
        };
        let doc = self.doc;
        let obj = &doc.objects[index];
        let kind = obj.kind.as_str();
        let Data::Entity(ent) = &obj.data else {
            return vec![];
        };
        if !self.shown(kind, ent, inherited) {
            return vec![];
        }
        let ocs = mat_mul(&m, &ocs_matrix(ent.extrusion));
        let mut recs = vec![];
        let spline = match &ent.shape {
            Shape::LwPolyline {
                flag,
                elevation,
                points,
                bulges,
                ..
            } => {
                let pts: Vec<Vec3> = points.iter().map(|p| [p[0], p[1], *elevation]).collect();
                self.bulged(&ocs, &pts, bulges, flag & 512 != 0, &mut recs);
                false
            }
            Shape::Polyline {
                flag, elevation, ..
            } if kind == "POLYLINE_2D" => {
                let verts = self.vertices(index, "VERTEX_2D");
                let pts: Vec<Vec3> = verts.iter().map(|v| [v.0[0], v.0[1], *elevation]).collect();
                let bulges: Vec<f64> = verts.iter().map(|v| v.1).collect();
                self.bulged(&ocs, &pts, &bulges, flag & 1 != 0, &mut recs);
                false
            }
            Shape::Polyline { flag, .. } => {
                let pts: Vec<Vec3> = self
                    .vertices(index, "VERTEX_3D")
                    .into_iter()
                    .map(|v| v.0)
                    .collect();
                self.lines(&m, &pts, flag & 1 != 0, &mut recs);
                false
            }
            Shape::Spline {
                flag,
                degree,
                ctrl,
                weights,
                knots,
                fit,
            } => {
                if *degree > MAX_SPLINE_DEGREE {
                    self.skip(format!("{kind} (degree too high)"));
                    return vec![];
                }
                let tol = self.tolerance(&m);
                let pts = spline_points(*degree, ctrl, weights, knots, fit, tol);
                let closed = flag & 1 != 0 && pts.len() > 2 && pts[0] != pts[pts.len() - 1];
                self.lines(&m, &pts, closed, &mut recs);
                // samples closer than the printed digits would print as
                // lines of length 0
                recs.retain(|r| {
                    !matches!(r, Record::Line(l)
                        if round4(l[0]) == round4(l[2]) && round4(l[1]) == round4(l[3]))
                });
                true
            }
            _ => return vec![],
        };
        if recs.is_empty() {
            self.skip(format!("{kind} (no geometry)"));
            return vec![];
        }
        self.converted(kind);
        if spline {
            vec![Node::Spline(recs, ent.layer)]
        } else {
            vec![Node::Pieces(recs, ent.layer)]
        }
    }

    /// (point, bulge) of a POLYLINE's vertices that are not spline frame
    /// control points.
    fn vertices(&self, parent: usize, kind_prefix: &str) -> Vec<(Vec3, f64)> {
        self.doc
            .sub_entities(parent, kind_prefix)
            .into_iter()
            .filter_map(|i| match &self.doc.objects[i].data {
                Data::Entity(v) => match v.shape {
                    Shape::Vertex {
                        point, bulge, flag, ..
                    } => (flag & 16 == 0).then_some((point, bulge)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// Output tolerance (0.1 mm) in the coordinates `m` maps from.
    fn tolerance(&self, m: &Mat) -> f64 {
        let k = (0..3)
            .map(|c| length([m[c], m[4 + c], m[8 + c]]))
            .fold(0.0, f64::max);
        if k > 0.0 {
            DEVIATION_M / k
        } else {
            DEVIATION_M
        }
    }

    /// Take `n` tessellated points from the limit.
    fn budget(&mut self, n: usize) -> bool {
        if self.line_points + n > self.opt.limits.line_points {
            self.line_limit_hits += 1;
            return false;
        }
        self.line_points += n;
        true
    }

    /// Segments between successive points (and back to the first when
    /// `closed`), also of length 0 (as an exploded polyline has them).
    fn lines(&mut self, m: &Mat, pts: &[Vec3], closed: bool, out: &mut Vec<Record>) {
        if pts.len() < 2 || !self.budget(pts.len()) {
            return;
        }
        let n = if closed { pts.len() } else { pts.len() - 1 };
        for i in 0..n {
            let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
            let (a, b) = (apply(m, p), apply(m, q));
            out.push(Record::Line([a[0], a[1], b[0], b[1]]));
        }
    }

    /// A 2D polyline's segments (OCS points mapped by `m`): lines, also
    /// of length 0, and arcs where a segment has a bulge.
    fn bulged(
        &mut self,
        m: &Mat,
        pts: &[Vec3],
        bulges: &[f64],
        closed: bool,
        out: &mut Vec<Record>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let n = if closed { pts.len() } else { pts.len() - 1 };
        for i in 0..n {
            let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
            let chord = (q[0] - p[0]).hypot(q[1] - p[1]);
            let b = bulges.get(i).copied().unwrap_or(0.0);
            if b.abs() < 1e-12 || !b.is_finite() || chord < 1e-12 {
                let (a, c) = (apply(m, p), apply(m, q));
                out.push(Record::Line([a[0], a[1], c[0], c[1]]));
                continue;
            }
            // the centre lies left of p -> q for a counter-clockwise arc
            let f = (1.0 - b * b) / (4.0 * b);
            let center = [
                (p[0] + q[0]) / 2.0 - (q[1] - p[1]) * f,
                (p[1] + q[1]) / 2.0 + (q[0] - p[0]) * f,
                p[2],
            ];
            let radius = chord * (1.0 + b * b) / (4.0 * b.abs());
            let ang = |v: Vec3| (v[1] - center[1]).atan2(v[0] - center[0]);
            let sweep = 4.0 * b.abs().atan();
            let (a0, a1) = if b > 0.0 {
                (ang(p), ang(p) + sweep)
            } else {
                (ang(q), ang(q) + sweep)
            };
            self.arc(m, center, radius, a0, a1, false, out);
        }
    }

    /// A circle or an arc of the plane whose x and y axes `m` maps into
    /// the output: an arc or circle where `m` keeps its shape (turned,
    /// mirrored or scaled alike in x and y), else a full ellipse for a
    /// circle and lines for an arc.
    #[allow(clippy::too_many_arguments)]
    fn arc(
        &mut self,
        m: &Mat,
        c: Vec3,
        r: f64,
        a0: f64,
        a1: f64,
        full: bool,
        out: &mut Vec<Record>,
    ) {
        if !(r > 0.0 && r.is_finite()) {
            return;
        }
        let (ex, ey) = ([m[0], m[4]], [m[1], m[5]]);
        let o = apply(m, c);
        let center = [o[0], o[1]];
        if let Some(s) = similarity(ex, ey) {
            let radius = r * s;
            if full {
                out.push(Record::Circle { center, radius });
                return;
            }
            let plain = ex[1] == 0.0 && ey[0] == 0.0 && ex[0] > 0.0 && ey[1] > 0.0;
            let image = |a: f64| {
                let (sn, cs) = a.sin_cos();
                (ex[1] * cs + ey[1] * sn).atan2(ex[0] * cs + ey[0] * sn)
            };
            let (start, end) = if plain {
                (a0, a1)
            } else if ex[0] * ey[1] - ex[1] * ey[0] > 0.0 {
                (image(a0), image(a1))
            } else {
                // a mirror turns the arc's direction round
                (image(a1), image(a0))
            };
            out.push(Record::Arc {
                center,
                radius,
                start: start.rem_euclid(TAU),
                end: end.rem_euclid(TAU),
            });
            return;
        }
        if full {
            if let Some(e) = ellipse_of(center, mul2(ex, r), mul2(ey, r), false) {
                out.push(e);
            }
            return;
        }
        let Some(end) = arc_end(a0, a1) else { return };
        let n = arc_segments(r, end - a0, self.tolerance(m));
        let pts: Vec<Vec3> = (0..=n)
            .map(|i| {
                let a = a0 + (end - a0) * i as f64 / n as f64;
                [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]]
            })
            .collect();
        self.lines(m, &pts, false, out);
    }

    /// The records of an entity that is not exploded, and its layer; None
    /// when it is left out (the reason counted).
    fn entity(
        &mut self,
        index: usize,
        m: &Mat,
        inherited: Option<Handle>,
    ) -> Option<(Vec<Record>, Handle)> {
        let doc = self.doc;
        let obj = &doc.objects[index];
        let kind = obj.kind.as_str();
        let Data::Entity(ent) = &obj.data else {
            return None;
        };
        if !self.shown(kind, ent, inherited) {
            return None;
        }
        let ocs = || mat_mul(m, &ocs_matrix(ent.extrusion));
        let mut recs = vec![];
        match &ent.shape {
            Shape::Line { start, end } => {
                let (a, b) = (apply(m, *start), apply(m, *end));
                recs.push(Record::Line([a[0], a[1], b[0], b[1]]));
            }
            Shape::Point(p) => {
                let a = apply(m, *p);
                recs.push(Record::Point([a[0], a[1]]));
            }
            Shape::Circle { center, radius } => {
                self.arc(&ocs(), *center, *radius, 0.0, TAU, true, &mut recs)
            }
            Shape::Arc {
                center,
                radius,
                start_angle,
                end_angle,
            } => self.arc(
                &ocs(),
                *center,
                *radius,
                *start_angle,
                *end_angle,
                false,
                &mut recs,
            ),
            Shape::Ellipse {
                center,
                major,
                ratio,
                start_angle,
                end_angle,
            } => self.ellipse(
                m,
                ent,
                *center,
                *major,
                *ratio,
                *start_angle,
                *end_angle,
                &mut recs,
            ),
            Shape::Text(t) => {
                let (value, lost) = text_value(&t.value);
                if lost > 0 {
                    *self
                        .stats
                        .repaired
                        .entry("TEXT character not in Windows-1252, written as ?".into())
                        .or_default() += lost;
                }
                recs.extend(text(&ocs(), t, value));
            }
            _ => {
                let why = if SOLID_3D.contains(&kind) || ACIS_ENTITIES.contains(&kind) {
                    "3D in a 2D symbol"
                } else if ANNOTATION.contains(&kind) || matches!(kind, "SOLID" | "TRACE") {
                    "not in EGMS"
                } else {
                    "unsupported"
                };
                self.skip(format!("{kind} ({why})"));
                return None;
            }
        }
        if recs.is_empty() {
            self.skip(format!("{kind} (no geometry)"));
            return None;
        }
        self.converted(kind);
        Some((recs, ent.layer))
    }

    /// An ELLIPSE (centre and major axis in WCS): `ellipse` when full, else
    /// lines.
    #[allow(clippy::too_many_arguments)]
    fn ellipse(
        &mut self,
        m: &Mat,
        ent: &Entity,
        center: Vec3,
        major: Vec3,
        ratio: f64,
        t0: f64,
        t1: f64,
        out: &mut Vec<Record>,
    ) {
        // a stored 0 means the default, as in DXF
        let ratio = if ratio != 0.0 { ratio } else { 1.0 };
        let t1 = if t1 != 0.0 { t1 } else { TAU };
        let normal = ocs_axes(ent.extrusion)[2];
        let minor = mul(normalize(cross(normal, major)), length(major) * ratio);
        let Some(t1) = arc_end(t0, t1) else { return };
        if (t1 - t0 - TAU).abs() < 1e-9 {
            let o = apply(m, center);
            let lin = |v: Vec3| {
                let a = apply(m, v);
                [a[0] - m[3], a[1] - m[7]]
            };
            if let Some(e) = ellipse_of([o[0], o[1]], lin(major), lin(minor), true) {
                out.push(e);
            }
            return;
        }
        let n = arc_segments(length(major), t1 - t0, self.tolerance(m));
        let pts: Vec<Vec3> = (0..=n)
            .map(|i| {
                let t = t0 + (t1 - t0) * i as f64 / n as f64;
                crate::geom::add(
                    center,
                    crate::geom::add(mul(major, t.cos()), mul(minor, t.sin())),
                )
            })
            .collect();
        self.lines(m, &pts, false, out);
    }
}

fn mul2(v: [f64; 2], s: f64) -> [f64; 2] {
    [v[0] * s, v[1] * s]
}

/// The scale of a 2D linear map with column images `ex`, `ey` when it
/// keeps shapes (a rotation, a mirror, the same scale in x and y).
fn similarity(ex: [f64; 2], ey: [f64; 2]) -> Option<f64> {
    let (lx, ly) = (ex[0].hypot(ex[1]), ey[0].hypot(ey[1]));
    let k = lx.max(ly);
    if !(k > 0.0 && k.is_finite()) {
        return None;
    }
    let dot = ex[0] * ey[0] + ex[1] * ey[1];
    ((lx - ly).abs() <= 1e-9 * k && dot.abs() <= 1e-9 * k * k).then_some((lx + ly) / 2.0)
}

/// The ellipse whose conjugate semi-diameters are `u` and `v`. `direct`:
/// they are its axes as the drawing gives them (perpendicular), written
/// as the old route did (radii |u|, |v|, the angle of u as PDC2 computes
/// it); otherwise found by a singular value decomposition.
fn ellipse_of(center: [f64; 2], u: [f64; 2], v: [f64; 2], direct: bool) -> Option<Record> {
    let (lu, lv) = (u[0].hypot(u[1]), v[0].hypot(v[1]));
    if !(lu > 0.0 && lv > 0.0 && lu.is_finite() && lv.is_finite()) {
        return None;
    }
    let dot = u[0] * v[0] + u[1] * v[1];
    if direct && dot.abs() <= 1e-9 * lu * lv {
        // GetAngleByVector of PDC2's writer, on the axis as the old route
        // dumped it (4 decimals)
        let r = u.map(round4);
        let lr = r[0].hypot(r[1]);
        let mut a = if lr > 0.0 { (r[1] / lr).asin() } else { 0.0 };
        if r[0] < 0.0 {
            a = PI - a;
        }
        return Some(Record::Ellipse {
            center,
            radii: [lu, lv],
            rotation: a,
        });
    }
    // A = [u v] = R(phi) diag(s1, s2) R(theta)
    let (a, b, c, d) = (u[0], v[0], u[1], v[1]);
    let (e, f, g, h) = ((a + d) / 2.0, (a - d) / 2.0, (c + b) / 2.0, (c - b) / 2.0);
    let (q, r) = (e.hypot(h), f.hypot(g));
    let (s1, s2) = (q + r, (q - r).abs());
    if s2.is_nan() || s2 <= 0.0 {
        return None;
    }
    let phi = (h.atan2(e) + g.atan2(f)) / 2.0;
    Some(Record::Ellipse {
        center,
        radii: [s1, s2],
        rotation: phi.rem_euclid(PI),
    })
}

/// Points along a SPLINE within `tol` of the curve: uniform in the
/// parameter, doubled until the midpoints lie within `tol` of the chords.
fn spline_points(
    degree: usize,
    ctrl: &[Vec3],
    weights: &[f64],
    knots: &[f64],
    fit: &[Vec3],
    tol: f64,
) -> Vec<Vec3> {
    let degree = if degree != 0 { degree } else { 3 };
    let sample = |n: usize| {
        if !ctrl.is_empty() && !knots.is_empty() {
            bspline_points(degree, ctrl, knots, weights, n)
        } else {
            catmull_rom(fit, n.div_ceil(fit.len().max(1)).max(1))
        }
    };
    let mut n = (8 * ctrl.len().max(fit.len())).max(16);
    let mut pts = sample(n);
    while n < 1 << 16 {
        let finer = sample(2 * n);
        if finer.len() != 2 * pts.len() - 1 {
            return finer;
        }
        let off = (0..pts.len() - 1)
            .map(|i| chord_distance(finer[2 * i + 1], pts[i], pts[i + 1]))
            .fold(0.0, f64::max);
        if off <= tol {
            return pts;
        }
        (n, pts) = (2 * n, finer);
    }
    pts
}

/// Distance of `p` from the segment a-b.
fn chord_distance(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let ab = crate::geom::sub(b, a);
    let l2 = crate::geom::dot(ab, ab);
    let t = if l2 > 0.0 {
        (crate::geom::dot(crate::geom::sub(p, a), ab) / l2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    length(crate::geom::sub(p, crate::geom::add(a, mul(ab, t))))
}

/// TEXT as a `text` record. As PDC2's writer: the insertion point as the
/// reference point (the justification is not applied), the rotation, the
/// height and the width factor as stored, mapped by `m` (its OCS). `value`:
/// the string with its control codes resolved ([`text_value`]).
///
/// Under a mirroring `m` the glyphs would read backwards, which a `text`
/// record cannot draw: the text is written readable over the same extent,
/// from the far end of its mirrored baseline (the insertion point plus the
/// record's width along it), turned by half a turn against the mirrored
/// direction, so that it stays on the same side of the baseline.
fn text(m: &Mat, t: &Text, value: String) -> Option<Record> {
    if !(t.height > 0.0 && t.height.is_finite()) || value.is_empty() {
        return None;
    }
    let o = apply(m, [t.insertion[0], t.insertion[1], t.elevation]);
    let (ex, ey) = ([m[0], m[4]], [m[1], m[5]]);
    let map = |v: [f64; 2]| [ex[0] * v[0] + ey[0] * v[1], ex[1] * v[0] + ey[1] * v[1]];
    let (sn, cs) = t.rotation.sin_cos();
    let (along, up) = (map([cs, sn]), map([-sn, cs]));
    let up_len = up[0].hypot(up[1]);
    let along_len = along[0].hypot(along[1]);
    if up_len.is_nan() || up_len <= 0.0 || along_len.is_nan() || along_len <= 0.0 {
        return None;
    }
    let height = t.height * up_len;
    let factor = if t.width_factor > 0.0 {
        t.width_factor
    } else {
        1.0
    };
    let plain = ex[1] == 0.0 && ey[0] == 0.0 && ex[0] == ey[1] && ex[0] > 0.0;
    let mirrored = ex[0] * ey[1] - ex[1] * ey[0] < 0.0;
    let (at, rotation) = if plain {
        ([o[0], o[1]], t.rotation)
    } else if mirrored {
        // the width the record states (characters x height), along the
        // mirrored baseline
        let w = value.chars().count() as f64 * round4(height) / along_len;
        (
            [o[0] + along[0] * w, o[1] + along[1] * w],
            (-along[1]).atan2(-along[0]),
        )
    } else {
        ([o[0], o[1]], along[1].atan2(along[0]))
    };
    Some(Record::Text(TextRecord {
        at,
        rotation: rotation.rem_euclid(TAU),
        height,
        aspect: factor * along_len / up_len,
        value,
    }))
}

/// A TEXT string as it is shown: the control codes `%%d` (degree), `%%c`
/// (diameter), `%%p` (plus/minus), `%%%`, `%%nnn` (the character of code
/// nnn) and `\U+xxxx` resolved, the over- and underline toggles `%%o`,
/// `%%u` dropped. Also the number of characters Windows-1252 has not
/// (written as '?').
fn text_value(s: &str) -> (String, usize) {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '%' && cs.get(i + 1) == Some(&'%') {
            if let Some(&c) = cs.get(i + 2) {
                let code = match c.to_ascii_lowercase() {
                    'd' => Some(Some('\u{B0}')),
                    'c' => Some(Some('\u{D8}')),
                    'p' => Some(Some('\u{B1}')),
                    '%' => Some(Some('%')),
                    'o' | 'u' => Some(None),
                    _ => None,
                };
                if let Some(c) = code {
                    out.extend(c);
                    i += 3;
                    continue;
                }
                let digits: String = cs[i + 2..].iter().take(3).collect();
                if digits.len() == 3 && digits.chars().all(|c| c.is_ascii_digit()) {
                    let n: u32 = digits.parse().expect("three digits");
                    if let Some(c) = cp1252_char(n) {
                        out.push(c);
                        i += 5;
                        continue;
                    }
                }
            }
        }
        if cs[i] == '\\'
            && cs.get(i + 1).is_some_and(|c| c.eq_ignore_ascii_case(&'u'))
            && cs.get(i + 2) == Some(&'+')
        {
            let hex: String = cs[i + 3..].iter().take(4).collect();
            if hex.len() == 4
                && let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
            {
                out.push(c);
                i += 7;
                continue;
            }
        }
        out.push(cs[i]);
        i += 1;
    }
    let lost = cp1252(&out)
        .iter()
        .zip(out.chars())
        .filter(|(b, c)| **b == b'?' && *c != '?')
        .count();
    (out, lost)
}

/// The character of a Windows-1252 code (as `%%nnn` names it), if any.
fn cp1252_char(n: u32) -> Option<char> {
    match n {
        1..0x80 | 0xA0..0x100 => char::from_u32(n),
        0x80..0xA0 => {
            let c = HIGH[(n - 0x80) as usize];
            (!matches!(n, 0x81 | 0x8D | 0x8F | 0x90 | 0x9D)).then_some(c)
        }
        _ => None,
    }
}
