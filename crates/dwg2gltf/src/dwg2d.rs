// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! The 2D single-block DWG of a block: what a series run with `--with-dwg`
//! writes next to each EGMS symbol, as the old BricsCAD route stored the
//! block (written out after its INSERTs were exploded).
//!
//! Every entity is written as the same kind with its own values: LINE,
//! ARC, CIRCLE, ELLIPSE, LWPOLYLINE (bulges, widths), POLYLINE_2D/3D with
//! their vertices, SPLINE (control or fit points), POINT, TEXT and solid
//! HATCHes with polyline boundaries; nothing is turned into segments. Each
//! keeps its layer, color, linetype, linetype scale, lineweight and
//! visibility, and the layers, linetypes and text styles it uses are
//! carried over (the drawing's Standard text style always). INSERTs are
//! exploded in the order the EGMS symbol takes their content
//! ([`crate::egms`]), so the DWG converted to EGMS gives the same file.
//! Coordinates are the block's, in meters as the symbol's (the drawing's
//! numbers unless [`Options::units`] says otherwise), declared as meters
//! (INSUNITS 6) as the 3D single-block DWG; everything else (3D entities, MTEXT, DIMENSION, ATTRIB, pattern or
//! gradient fills, ...) is left out with a skip label that says "not in
//! the 2D DWG".

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use crate::convert::{Options, STRUCTURAL};
use crate::dwg::{Data, Entity, Extra, Handle, Shape};
use crate::dwg_writer::{
    Block, DrawColor, DwgBuilder, DwgVersion, LayerDef, Pen, Plane, Vertex2d, WriteError,
};
use crate::geom::{
    IDENTITY, Mat, Vec2, Vec3, apply, chain, cross, dot, length, mat_mul, mul, normalize,
    ocs_matrix, rotate_z, scale, translate,
};
use crate::limits::MAX_NESTING;
use crate::model::{Document, unit_to_meters};

/// The suffix of the skip labels of what the 2D DWG leaves out.
const NOT_WRITTEN: &str = "not in the 2D DWG";

/// What [`write`] left out (skip labels and counts) and its warnings.
#[derive(Debug, Default)]
pub struct Report {
    pub skipped: BTreeMap<String, usize>,
    pub warnings: Vec<String>,
}

/// The block `root` (or model space) as a 2D single-block DWG (R2018,
/// meters, dated 2000-01-01 so that the same block gives the same bytes).
/// As for its EGMS symbol, the coordinates are scaled to meters by
/// [`Options::units`] (none: the drawing's numbers as meters) and the base
/// point is moved to the origin unless [`Options::block_origin`] is set.
pub fn write(
    doc: &Document,
    root: usize,
    options: &Options,
) -> Result<(Vec<u8>, Report), WriteError> {
    // meters, as the 3D single-block DWG and the symbol: OFML drawings
    // hold meters whatever their INSUNITS says
    let mut b = DwgBuilder::new(DwgVersion::R2018, 6)?;
    // Julian day of 2000-01-01, midnight
    b.set_date(2_451_545, 0);
    // the point display and measurement of the old route's drawings
    b.set_display(2, 0.0, true);
    let ms = b.model_space();
    let mut w = Writer {
        doc,
        options,
        ms,
        b,
        layers: HashMap::new(),
        ltypes: HashMap::new(),
        styles: HashMap::new(),
        report: Report::default(),
        instances: 0,
        bounds: None,
    };
    // what every drawing has, as the drawing has it (also unused, as the
    // old route kept it): layer 0, the ByLayer, ByBlock and Continuous
    // linetypes and the Standard text style
    for o in &doc.objects {
        match &o.data {
            Data::Layer(l) if l.name == "0" => {
                w.layer(o.handle)?;
            }
            Data::Ltype(l)
                if ["ByLayer", "ByBlock", "Continuous"]
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&l.name)) =>
            {
                w.ltype(o.handle)?;
            }
            Data::TextStyle(s) if s.name.eq_ignore_ascii_case("Standard") => {
                w.style(o.handle)?;
            }
            _ => {}
        }
    }
    // as the symbol (egms::symbol); IDENTITY itself without a change, so
    // that the values are copied to the bit
    let unit = unit_to_meters(options.units.unwrap_or(6));
    let mut m = if unit == 1.0 {
        IDENTITY
    } else {
        scale([unit; 3])
    };
    if let Data::BlockHeader(bh) = &doc.objects[root].data
        && !options.block_origin
        && Some(root) != doc.model_space
    {
        m = mat_mul(&m, &translate(mul(bh.base_pt, -1.0)));
    }
    for node in w.flatten(root, m) {
        if let Node::Entity { index, m, .. } = node {
            w.entity(index, &m)?;
        }
    }
    if let Some((lo, hi)) = w.bounds {
        w.b.set_extents(lo, hi);
    }
    let Writer { b, report, .. } = w;
    Ok((b.encode()?, report))
}

/// An entity of the flattened block: `m` maps its block's coordinates to
/// the output's; `inherited` is the layer an INSERT hands down to layer-0
/// content (for whether a nested INSERT is shown); `path` the blocks it is
/// inside.
enum Node {
    Entity {
        index: usize,
        m: Mat,
        inherited: Option<Handle>,
        path: Rc<Vec<usize>>,
    },
    Gone,
}

struct Writer<'a> {
    doc: &'a Document,
    options: &'a Options,
    ms: Block,
    b: DwgBuilder,
    /// Source handle to the written one.
    layers: HashMap<Handle, Handle>,
    ltypes: HashMap<Handle, Handle>,
    styles: HashMap<Handle, Handle>,
    report: Report,
    instances: usize,
    bounds: Option<(Vec3, Vec3)>,
}

/// The linear part of `m` applied to `v`.
fn lin(m: &Mat, v: Vec3) -> Vec3 {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[4] * v[0] + m[5] * v[1] + m[6] * v[2],
        m[8] * v[0] + m[9] * v[1] + m[10] * v[2],
    ]
}

/// `m` applied to `p`; `p` itself, to the bit (-0.0 too), for the
/// identity.
fn at(m: &Mat, p: Vec3) -> Vec3 {
    if *m == IDENTITY { p } else { apply(m, p) }
}

/// The inverse of a rotation (no translation): its transpose.
fn transpose(m: &Mat) -> Mat {
    let mut t = IDENTITY;
    for r in 0..3 {
        for c in 0..3 {
            t[r * 4 + c] = m[c * 4 + r];
        }
    }
    t
}

/// How the plane of an entity with OCS normal `n` is placed by `m`: the new
/// normal, the map from old to new OCS coordinates, its scale and its
/// rotation in the plane. Orientation is kept (a mirror turns the plane
/// over), so arcs stay counter-clockwise. None where `m` is not a
/// similarity in the plane (an INSERT scaled unevenly).
struct Planar {
    n: Vec3,
    o: Mat,
    s: f64,
    theta: f64,
}

fn planar(m: &Mat, n: Vec3) -> Option<Planar> {
    if *m == IDENTITY {
        // as stored, to the bit
        return Some(Planar {
            n,
            o: IDENTITY,
            s: 1.0,
            theta: 0.0,
        });
    }
    let w = mat_mul(m, &ocs_matrix(Some(n)));
    let (v1, v2) = (lin(&w, [1.0, 0.0, 0.0]), lin(&w, [0.0, 1.0, 0.0]));
    let (l1, l2) = (length(v1), length(v2));
    if !(l1 > 0.0 && l1.is_finite())
        || (l1 - l2).abs() > 1e-9 * l1
        || dot(v1, v2).abs() > 1e-9 * l1 * l2
    {
        return None;
    }
    let n2 = normalize(cross(v1, v2));
    let o = mat_mul(&transpose(&ocs_matrix(Some(n2))), &w);
    Some(Planar {
        n: n2,
        o,
        s: l1,
        theta: o[4].atan2(o[0]),
    })
}

impl Planar {
    fn point(&self, p: Vec3) -> Vec3 {
        if self.o == IDENTITY {
            p
        } else {
            apply(&self.o, p)
        }
    }

    fn point2(&self, p: Vec2, z: f64) -> Vec2 {
        let q = self.point([p[0], p[1], z]);
        [q[0], q[1]]
    }

    fn elevation(&self, z: f64) -> f64 {
        self.point([0.0, 0.0, z])[2]
    }
}

/// Points of the arc around `c` from `a0` counter-clockwise to `a1` that
/// bound it: its ends and the quadrant points it passes.
fn arc_bounds(c: Vec3, r: f64, a0: f64, a1: f64) -> Vec<Vec3> {
    let at = |a: f64| [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]];
    let mut sweep = (a1 - a0).rem_euclid(TAU);
    if sweep == 0.0 {
        sweep = TAU;
    }
    let mut out = vec![at(a0), at(a0 + sweep)];
    let first = (a0 / FRAC_PI_2).ceil() as i64;
    for k in first..first + 5 {
        let a = k as f64 * FRAC_PI_2;
        if a - a0 <= sweep {
            out.push(at(a));
        }
    }
    out
}

/// The bounding points of a polyline segment from `p0` to `p1` with
/// `bulge` (its ends for a straight one).
fn bulge_bounds(p0: Vec3, p1: Vec3, bulge: f64) -> Vec<Vec3> {
    let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
    let c = dx.hypot(dy);
    if bulge == 0.0 || c == 0.0 || !bulge.is_finite() {
        return vec![p0, p1];
    }
    let th = 4.0 * bulge.atan();
    let h = (c / 2.0) / (th / 2.0).tan();
    let center = [
        (p0[0] + p1[0]) / 2.0 - dy / c * h,
        (p0[1] + p1[1]) / 2.0 + dx / c * h,
        p0[2],
    ];
    let r = c / (2.0 * (th / 2.0).sin().abs());
    let ang = |p: Vec3| (p[1] - center[1]).atan2(p[0] - center[0]);
    if bulge > 0.0 {
        arc_bounds(center, r, ang(p0), ang(p1))
    } else {
        arc_bounds(center, r, ang(p1), ang(p0))
    }
}

impl Writer<'_> {
    /// Count `kind` as left out, `why` saying why (or nothing).
    fn skip(&mut self, kind: &str, why: &str) {
        let label = if why.is_empty() {
            format!("{kind} ({NOT_WRITTEN})")
        } else {
            format!("{kind} ({why}, {NOT_WRITTEN})")
        };
        *self.report.skipped.entry(label).or_default() += 1;
    }

    fn warn(&mut self, w: String) {
        if !self.report.warnings.contains(&w) {
            self.report.warnings.push(w);
        }
    }

    fn grow(&mut self, p: Vec3) {
        if !p.iter().all(|v| v.is_finite()) {
            return;
        }
        let (lo, hi) = self.bounds.get_or_insert((p, p));
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }

    /// Grow the bounds by OCS points of the plane with normal `n`.
    fn grow_ocs(&mut self, n: Vec3, pts: &[Vec3]) {
        let m = ocs_matrix(Some(n));
        for &p in pts {
            self.grow(apply(&m, p));
        }
    }

    /// The entities of `root` with every INSERT exploded, in the order the
    /// EGMS symbol takes them: each pass takes the INSERTs from the end of
    /// the list and appends their content.
    fn flatten(&mut self, root: usize, m: Mat) -> Vec<Node> {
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
            let picked: Vec<usize> = (0..nodes.len())
                .rev()
                .filter(|&i| match &nodes[i] {
                    Node::Entity { index, .. } => matches!(
                        &self.doc.objects[*index].data,
                        Data::Entity(e) if matches!(e.shape, Shape::Insert { .. })
                    ),
                    Node::Gone => false,
                })
                .collect();
            if picked.is_empty() {
                return nodes;
            }
            for i in picked {
                let node = std::mem::replace(&mut nodes[i], Node::Gone);
                let content = self.insert(node);
                nodes.extend(content);
            }
        }
    }

    /// An INSERT or MINSERT exploded: its block's entities for each cell;
    /// nothing for one the EGMS symbol leaves out.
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
        let layer_h = match inherited {
            Some(h) if doc.is_layer_zero(ent.layer) => h,
            _ => ent.layer,
        };
        if ent.invisible || doc.layers.get(&layer_h).is_some_and(|l| l.frozen) {
            self.skip(kind, "hidden");
            return vec![];
        }
        let Some(bi) = doc
            .index(*block)
            .filter(|&i| matches!(doc.objects[i].data, Data::BlockHeader(_)))
        else {
            self.skip(kind, "missing block");
            return vec![];
        };
        let Data::BlockHeader(b) = &doc.objects[bi].data else {
            unreachable!()
        };
        if s.contains(&0.0) {
            self.skip(kind, "zero scale");
            return vec![];
        }
        if path.contains(&bi) || path.len() > MAX_NESTING {
            self.skip(kind, "nesting");
            return vec![];
        }
        if b.xref.is_some() {
            self.skip(kind, "xref");
            return vec![];
        }
        let (cols, rows) = ((*cols).max(1), (*rows).max(1));
        let cells = cols as usize * rows as usize;
        if self.instances + cells > self.options.limits.instances {
            self.skip(kind, "instance limit reached");
            return vec![];
        }
        self.instances += cells;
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

    /// The written LTYPE of the source LTYPE `h` (0 when it has none).
    fn ltype(&mut self, h: Handle) -> Result<Handle, WriteError> {
        if let Some(&done) = self.ltypes.get(&h) {
            return Ok(done);
        }
        let Some(Data::Ltype(lt)) = self.doc.get(h).map(|o| &o.data) else {
            return Ok(0);
        };
        let written = match self.b.standard_ltype(&lt.name, &lt.description)? {
            Some(std) => std,
            None => {
                if lt.dashes.iter().any(|d| d.shape_flag != 0) {
                    self.warn(format!(
                        "the linetype {} has shapes or text, which the 2D DWG leaves out \
                         (its dashes are kept)",
                        lt.name
                    ));
                }
                let dashes: Vec<f64> = lt.dashes.iter().map(|d| d.length).collect();
                self.b
                    .ltype(&lt.name, &lt.description, lt.pattern_len, &dashes)?
            }
        };
        self.ltypes.insert(h, written);
        Ok(written)
    }

    /// The written LAYER of the source layer `h`; layer 0 for none.
    fn layer(&mut self, h: Handle) -> Result<Handle, WriteError> {
        if let Some(&done) = self.layers.get(&h) {
            return Ok(done);
        }
        let written = match self.doc.get(h).map(|o| &o.data) {
            Some(Data::Layer(l)) => {
                let mut ltype = self.ltype(l.style.ltype)?;
                if ltype == 0 {
                    ltype = self
                        .b
                        .standard_ltype("Continuous", "Solid line")?
                        .unwrap_or(0);
                }
                self.b.layer_2d(&LayerDef {
                    name: &l.name,
                    color: DrawColor::of(&l.color),
                    off: l.off,
                    frozen: l.frozen,
                    locked: l.style.locked,
                    plot: l.style.plot,
                    linewt: l.style.linewt,
                    ltype,
                })?
            }
            _ => self.b.layer_zero(),
        };
        self.layers.insert(h, written);
        Ok(written)
    }

    /// The written STYLE of the source text style `h` (0 for the default).
    fn style(&mut self, h: Handle) -> Result<Handle, WriteError> {
        if let Some(&done) = self.styles.get(&h) {
            return Ok(done);
        }
        let written = match self.doc.get(h).map(|o| &o.data) {
            Some(Data::TextStyle(s)) => self.b.text_style(s)?,
            _ => 0,
        };
        self.styles.insert(h, written);
        Ok(written)
    }

    fn pen(&mut self, e: &Entity) -> Result<Pen, WriteError> {
        if e.line.raw_color.flag & 0x20 != 0 {
            self.warn("entity transparency is not kept in the 2D DWG".into());
        }
        if e.line.raw_color.flag & 0x40 != 0 {
            self.warn("color book colors are kept as their color index in the 2D DWG".into());
        }
        let mut ltype_flags = e.line.ltype_flags;
        let mut ltype = 0;
        if ltype_flags == 3 {
            ltype = self.ltype(e.line.ltype)?;
            if ltype == 0 {
                // a linetype the file does not have: the layer's
                ltype_flags = 0;
            }
        }
        Ok(Pen {
            layer: self.layer(e.layer)?,
            color: DrawColor::Raw(e.line.raw_color),
            ltype_flags,
            ltype,
            ltype_scale: e.line.ltype_scale,
            linewt: e.line.linewt,
            invisible: e.invisible,
        })
    }

    fn entity(&mut self, index: usize, m: &Mat) -> Result<(), WriteError> {
        let doc = self.doc;
        let obj = &doc.objects[index];
        let kind = obj.kind.as_str();
        let Data::Entity(e) = &obj.data else {
            return Ok(());
        };
        if STRUCTURAL.contains(&kind) {
            return Ok(());
        }
        // files leave the default normal out of some kinds (LWPOLYLINE)
        let n = match e.extrusion {
            Some(n) if n != [0.0; 3] => n,
            _ => [0.0, 0.0, 1.0],
        };
        let ms = self.ms;
        let pl = planar(m, n);
        // the thickness along the new normal
        let thick = |p: &Planar| {
            if p.o == IDENTITY {
                e.thickness
            } else {
                e.thickness * dot(p.n, lin(m, normalize(n)))
            }
        };
        match (&e.shape, kind, e.extra.as_deref()) {
            (Shape::Line { start, end }, _, _) => {
                let (a, b) = (at(m, *start), at(m, *end));
                let (n2, t) = if *m == IDENTITY {
                    (n, e.thickness)
                } else {
                    let v = lin(m, normalize(n));
                    (normalize(v), e.thickness * length(v))
                };
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: n2,
                    thickness: t,
                    elevation: 0.0,
                };
                self.b.line_2d(ms, a, b, plane, &pen)?;
                self.grow(a);
                self.grow(b);
            }
            (Shape::Point(p), _, extra) => {
                let q = at(m, *p);
                let x_ang = match extra {
                    Some(Extra::Point { x_ang }) => *x_ang,
                    _ => 0.0,
                };
                let (n2, t, rot) = match &pl {
                    Some(p) => (p.n, thick(p), p.theta),
                    None => (n, e.thickness, 0.0),
                };
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: n2,
                    thickness: t,
                    elevation: 0.0,
                };
                self.b.point(
                    ms,
                    q,
                    if rot == 0.0 { x_ang } else { x_ang + rot },
                    plane,
                    &pen,
                )?;
                self.grow(q);
            }
            (Shape::Circle { center, radius }, _, _) => {
                let Some(p) = pl else {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                };
                let c = p.point(*center);
                let r = radius * p.s;
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: p.n,
                    thickness: thick(&p),
                    elevation: 0.0,
                };
                self.b.circle(ms, c, r, plane, &pen)?;
                self.grow_ocs(p.n, &arc_bounds(c, r, 0.0, TAU));
            }
            (
                Shape::Arc {
                    center,
                    radius,
                    start_angle,
                    end_angle,
                },
                _,
                _,
            ) => {
                let Some(p) = pl else {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                };
                let c = p.point(*center);
                let r = radius * p.s;
                let a = if p.o == IDENTITY {
                    [*start_angle, *end_angle]
                } else {
                    [start_angle + p.theta, end_angle + p.theta]
                };
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: p.n,
                    thickness: thick(&p),
                    elevation: 0.0,
                };
                self.b.arc(ms, c, r, a, plane, &pen)?;
                self.grow_ocs(p.n, &arc_bounds(c, r, a[0], a[1]));
            }
            (
                Shape::Ellipse {
                    center,
                    major,
                    ratio,
                    start_angle,
                    end_angle,
                },
                _,
                _,
            ) => {
                if pl.is_none() {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                }
                let (c, mj, n2) = if *m == IDENTITY {
                    (*center, *major, n)
                } else {
                    let minor = cross(normalize(n), *major);
                    let (mj, mn) = (lin(m, *major), lin(m, minor));
                    (apply(m, *center), mj, normalize(cross(mj, mn)))
                };
                let pen = self.pen(e)?;
                let params = [*start_angle, *end_angle];
                self.b.ellipse(ms, c, mj, *ratio, params, n2, &pen)?;
                // the box around the whole ellipse
                let mn = mul(cross(normalize(n2), mj), *ratio);
                for (a, b) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
                    let q = [
                        c[0] + a * mj[0] + b * mn[0],
                        c[1] + a * mj[1] + b * mn[1],
                        c[2] + a * mj[2] + b * mn[2],
                    ];
                    self.grow(q);
                }
            }
            (
                Shape::LwPolyline {
                    flag,
                    elevation,
                    points,
                    bulges,
                    const_width,
                    widths,
                },
                _,
                _,
            ) => {
                let Some(p) = pl else {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                };
                let pts: Vec<Vec2> = points.iter().map(|&q| p.point2(q, *elevation)).collect();
                let elev = p.elevation(*elevation);
                let ws: Vec<[f64; 2]> = widths.iter().map(|w| [w[0] * p.s, w[1] * p.s]).collect();
                let t = thick(&p);
                let cw = const_width * p.s;
                let mut flag = *flag;
                // moved: store what the new values need
                if p.o != IDENTITY {
                    for (bit, set) in [
                        (8, elev != 0.0),
                        (2, t != 0.0),
                        (1, p.n != [0.0, 0.0, 1.0]),
                        (4, cw != 0.0),
                    ] {
                        if set {
                            flag |= bit;
                        }
                    }
                }
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: p.n,
                    thickness: t,
                    elevation: elev,
                };
                self.b
                    .lwpolyline(ms, flag, &pts, bulges, cw, &ws, plane, &pen)?;
                let closed = flag & 512 != 0;
                self.grow_polyline(p.n, &pts, elev, bulges, closed);
            }
            (
                Shape::Polyline {
                    flag,
                    elevation,
                    widths,
                    ..
                },
                "POLYLINE_2D",
                extra,
            ) => {
                let Some(p) = pl else {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                };
                let mut verts = vec![];
                for i in doc.sub_entities(index, "VERTEX_2D") {
                    let Data::Entity(v) = &doc.objects[i].data else {
                        continue;
                    };
                    let Shape::Vertex {
                        point,
                        bulge,
                        flag,
                        widths,
                    } = v.shape
                    else {
                        continue;
                    };
                    verts.push(Vertex2d {
                        point: if p.o == IDENTITY {
                            point
                        } else {
                            p.point([point[0], point[1], *elevation])
                        },
                        bulge,
                        flag,
                        widths: [widths[0] * p.s, widths[1] * p.s],
                        pen: self.pen(v)?,
                    });
                }
                if verts.is_empty() {
                    self.skip(kind, "no vertices");
                    return Ok(());
                }
                let curve = match extra {
                    Some(Extra::Polyline { curve_type }) => *curve_type,
                    _ => 0,
                };
                let elev = p.elevation(*elevation);
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: p.n,
                    thickness: thick(&p),
                    elevation: elev,
                };
                let ws = [widths[0] * p.s, widths[1] * p.s];
                self.b
                    .polyline_2d(ms, *flag, curve, ws, &verts, plane, &pen)?;
                let pts: Vec<Vec2> = verts.iter().map(|v| [v.point[0], v.point[1]]).collect();
                let bulges: Vec<f64> = verts.iter().map(|v| v.bulge).collect();
                self.grow_polyline(p.n, &pts, elev, &bulges, *flag & 1 != 0);
            }
            (Shape::Polyline { flag, .. }, "POLYLINE_3D", extra) => {
                let mut verts = vec![];
                for i in doc.sub_entities(index, "VERTEX_3D") {
                    if let Data::Entity(v) = &doc.objects[i].data
                        && let Shape::Vertex { point, flag, .. } = v.shape
                    {
                        verts.push((at(m, point), flag, self.pen(v)?));
                    }
                }
                if verts.is_empty() {
                    self.skip(kind, "no vertices");
                    return Ok(());
                }
                let curve = match extra {
                    Some(Extra::Polyline { curve_type }) => *curve_type as u8,
                    _ => 0,
                };
                let pen = self.pen(e)?;
                self.b.polyline_3d(ms, *flag as u8, curve, &verts, &pen)?;
                for v in verts {
                    self.grow(v.0);
                }
            }
            (
                Shape::Spline {
                    degree,
                    ctrl,
                    weights,
                    knots,
                    fit,
                    ..
                },
                _,
                Some(Extra::Spline(x)),
            ) => {
                let ctrl: Vec<Vec3> = ctrl.iter().map(|&q| at(m, q)).collect();
                let fit: Vec<Vec3> = fit.iter().map(|&q| at(m, q)).collect();
                let mut x = x.clone();
                if *m != IDENTITY {
                    x.beg_tangent = lin(m, x.beg_tangent);
                    x.end_tangent = lin(m, x.end_tangent);
                }
                let pen = self.pen(e)?;
                self.b
                    .spline(ms, *degree, &ctrl, weights, knots, &fit, &x, &pen)?;
                // the control polygon holds the curve
                for &q in ctrl.iter().chain(&fit) {
                    self.grow(q);
                }
            }
            (Shape::Text(t), "TEXT", extra) => {
                let Some(p) = pl else {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                };
                let (style, generation) = match extra {
                    Some(Extra::Text { style, generation }) => (*style, *generation),
                    _ => (0, 0),
                };
                let mut t2 = (**t).clone();
                let mut elev = t.elevation;
                if p.o != IDENTITY {
                    t2.insertion = p.point2(t.insertion, t.elevation);
                    t2.alignment = t.alignment.map(|a| p.point2(a, t.elevation));
                    t2.height = t.height * p.s;
                    t2.rotation = t.rotation + p.theta;
                    elev = p.elevation(t.elevation);
                }
                let style = self.style(style)?;
                let pen = self.pen(e)?;
                let plane = Plane {
                    extrusion: p.n,
                    thickness: thick(&p),
                    elevation: elev,
                };
                self.b.text(ms, &t2, style, generation, plane, &pen)?;
                let a = t2.alignment.unwrap_or(t2.insertion);
                let pts = [[t2.insertion[0], t2.insertion[1], elev], [a[0], a[1], elev]];
                self.grow_ocs(p.n, &pts);
            }
            (_, "HATCH", Some(Extra::Hatch(h))) => {
                if h.gradient {
                    self.skip("HATCH", "gradient");
                    return Ok(());
                }
                if !h.solid {
                    self.skip("HATCH", "pattern");
                    return Ok(());
                }
                if h.paths.iter().any(|p| p.edges) {
                    self.skip("HATCH", "edge boundary");
                    return Ok(());
                }
                let Some(p) = pl else {
                    self.skip(kind, "uneven INSERT scale");
                    return Ok(());
                };
                let mut h2 = h.clone();
                for path in &mut h2.paths {
                    for q in &mut path.points {
                        *q = p.point2(*q, h.elevation);
                    }
                }
                h2.elevation = p.elevation(h.elevation);
                let pen = self.pen(e)?;
                self.b.hatch(ms, &h2, p.n, &pen)?;
                for path in &h2.paths {
                    let pts: Vec<Vec3> = path
                        .points
                        .iter()
                        .map(|q| [q[0], q[1], h2.elevation])
                        .collect();
                    self.grow_ocs(p.n, &pts);
                }
            }
            _ => self.skip(kind, ""),
        }
        Ok(())
    }

    /// Grow the bounds by a 2D polyline (OCS points at `elevation`).
    fn grow_polyline(
        &mut self,
        n: Vec3,
        pts: &[Vec2],
        elevation: f64,
        bulges: &[f64],
        closed: bool,
    ) {
        let p3 = |q: Vec2| [q[0], q[1], elevation];
        let count = if closed {
            pts.len()
        } else {
            pts.len().saturating_sub(1)
        };
        let mut out = pts.iter().map(|&q| p3(q)).collect::<Vec<_>>();
        for i in 0..count {
            let b = bulges.get(i).copied().unwrap_or(0.0);
            if b != 0.0 {
                out.extend(bulge_bounds(p3(pts[i]), p3(pts[(i + 1) % pts.len()]), b));
            }
        }
        self.grow_ocs(n, &out);
    }
}
