// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Triangulate B-rep faces.
//!
//! Per face: sample the boundary edges in 3D (shared edges are sampled once,
//! so neighbouring faces stay watertight), map the loops into the surface's
//! uv domain, close loops that run around a periodic seam (cylinder bands,
//! sphere caps), triangulate the uv polygon with its holes, then split
//! interior edges until the surface deviates less than the tolerance from
//! the triangles. A face on a torus (a rounded edge or corner) starts from
//! a grid of rows and steps instead (`Tessellator::torus_grid`), with
//! the fewest steps a round must keep (`ROUND_STEPS`). Faces whose
//! surface cannot be evaluated fall back to a Coons patch over the boundary
//! (3/4-sided blends) or a flat triangulation of the boundary. What falls
//! short of the tolerance or needs a fallback is counted per face, for the
//! conversion's `repaired:` notes.

use std::collections::{HashMap, HashSet};

use super::brep::{Body, Curve, Edge, Face, Loop, Surface, SurfaceDef, best_pipe, best_spline};
use crate::geom::{
    Vec2, Vec3, ZERO, add, cross, dist2, dot, length, mul, newell_normal, normalize, sub,
    triangulate_2d, triangulate_2d_flat,
};
use crate::limits::MAX_TRIANGLES_PER_FACE;

const RELATIVE_DEVIATION: f64 = 1e-3;

/// The share of a body's size its tolerance may still take above
/// [`Tessellator::coarsest`]: from 2.5 m on at 0.5 mm. Drawings in
/// millimetres whose coordinates are read as metres (OFML takes geometry
/// as metres, and the comparison's references do the same: 16 drawings
/// measure 43 to 1,759 "m") would otherwise be drawn to 0.5 mm of a part
/// hundreds of metres across: with the cap alone a 260 m part came out
/// with 186,364 triangles, a 94 m one with 95,302. The share does not
/// keep them at what the 0.1 % rule gave: it is five times finer than
/// that, and they come out with 20,368 (8,064 before the cap, its
/// reference 7,298) and 4,200 (2,408; 2,628); a body of such a drawing
/// 14.4 "m" across (14.4 mm) is drawn to 2.9 micrometres.
const LARGE_BODY_DEVIATION: f64 = 2e-4;

/// How far a point may lie off a pole, relative to the size of the points
/// it is tested among (a loop's, or the whole face's in refinement), and
/// still be the pole. A handle's slot ends had their pole vertex 1.5e-8 of
/// their size off the sphere's pole (the body a little off its own
/// centres): at 1e-9 it was not the pole, its u came from the atan2 of
/// almost nothing, and the face spilled over its meridian. At 1e-7 faces
/// of five parts (armrests, a cushion) went wrong: three filled from their
/// boundary only, two triangulated with a fallback, two left coarse.
const POLE_DISTANCE: f64 = 1e-6;

/// Rounds of finer sampling for edges whose points make a planar face's
/// loops cross (each quarters their tolerance).
const CROSSING_ROUNDS: usize = 4;

/// Refinement rounds in which the largest deviation must at least halve.
/// On a smooth surface every round quarters it (halves it at a crease); a
/// face whose uv triangles do not follow its surface (a parameterisation
/// that folds or jumps) keeps the same deviation however often it is split.
const STALL_ROUNDS: usize = 8;

/// Refinement rounds at most; a face still over the tolerance after them
/// is noted ("refinement rounds used up").
const MAX_REFINE_ROUNDS: usize = 64;

/// Halvings of an edge's (or a seam's) parameter range at most: an edge
/// has at most 2^12 + 1 = 4097 points.
const MAX_SAMPLE_DEPTH: u32 = 12;

/// Bisections [`Tessellator::widest`] takes to find the widest step: to
/// 2^-16 of the widest one tried.
const WIDEST_BISECTIONS: usize = 16;

/// Corners of a curved face's uv boundary whose sine (in the surface's
/// metric) is at most this count as straight when the face is ear-clipped:
/// no ear tips, no diagonal along them. A straight boundary run in uv (a
/// spline's domain edge, curved on the surface) carries rounding noise of
/// about 1e-9; clipped by its sign it became fans of zero-area uv
/// triangles, on the surface fins folding across the boundary curve and
/// showing as gaps. A sampled arc's corners stay far above it (the sine of
/// the angle step, 1.5e-3 at 4096 steps per turn).
const FLAT_CORNER: f64 = 1e-5;

pub type Tri = [Vec3; 3];

/// A loop in the uv domain with its 3D points.
type UvPolygon = (Vec<Vec2>, Vec<Vec3>);

/// A loop that wraps around a periodic direction: uv, xyz, wraps in (u, v).
type WrapLoop<'a> = (&'a [Vec2], &'a [Vec3], (bool, bool));

/// A face's start for refinement: uv points, their xyz, triangles, and the
/// edges refinement must not split.
type Start = (
    Vec<Vec2>,
    Vec<Vec3>,
    Vec<[usize; 3]>,
    HashSet<(usize, usize)>,
);

/// Tolerances a torus face bounded by parameter lines must be wide along
/// its ring to start from a grid.
const NARROW_TOLS: f64 = 10.0;

/// Tolerances across below which a strip joined from side to side is left
/// as it is by refinement (see [`Tessellator::rect_grid`]).
const FROZEN_TOLS: f64 = 5.0;

/// The widest strip (in tolerances across the tube) whose round takes rows
/// at its long sides' points where the tolerance alone asks for enough
/// rows (see [`Tessellator::rect_grid`]). Such rows, frozen, keep the area
/// (strips under 20 tolerances across that came out more than 1 % over
/// their surface: 63 of 740 in the comparison, 13 with these rows), but
/// the cells' diagonals, which refinement no longer splits, lie up to 8 %
/// further off than the tolerance (14 % where a row stands at the coarser
/// side's points near the other side). Strips 20 to 50 tolerances across
/// gained 6 faces within 1 % of their area for up to 20 % further off,
/// wider ones nothing for up to 36 %.
const SIDE_ROWS_TOLS: f64 = 20.0;

/// The fewest steps a full turn of the surface's normal across a torus
/// face's grid takes: a quarter round at least four, where the tolerance
/// alone would take fewer (see [`round_steps`]), but no more than the
/// absolute tolerance would. At a large body's tolerance a 3 mm rounded
/// edge was one step across, its chord: a 45 degree chamfer 0.88 mm
/// inside the round, 0.90 of its area. Rounds a few tenths of a
/// millimetre across on parts at 0.1 to 0.25 mm took four rows on strips
/// narrower than their sides' sag (up to 1.21 times their area, one with
/// 14 triangles turned against the surface) and grew the parts by up to
/// a third: within the absolute tolerance a round is drawn as it was (a
/// 3 mm round in four steps, a 1 mm round in two, one under 0.35 mm in one).
const ROUND_STEPS: f64 = 16.0;

/// The fewest steps a full turn of the surface's normal takes inside a
/// sphere's or torus's face that starts from its boundary (no grid),
/// where an edge lies further off than the absolute tolerance: a twelfth
/// of a turn sags 0.1 mm on a 3 mm ball, and the corner balls of the
/// drawings compared are almost all 1 to 3 mm. At a sixteenth the rule
/// split edges that span one boundary step of a narrow face, whose new
/// points stood outside the frozen boundary chords (a sphere lune 0.09 mm
/// wide came out 3.15 times its area, folded), and the output of one
/// manufacturer grew to 0.967 of the reference's.
const ROUND_STEPS_INSIDE: f64 = 12.0;

/// A face that cannot be tessellated (where the reference implementation
/// hits a math error).
#[derive(Debug)]
pub struct Failed;

/// Python's round(): NaN and infinities are errors.
fn round(x: f64) -> Result<f64, Failed> {
    if x.is_finite() {
        Ok(x.round_ties_even())
    } else {
        Err(Failed)
    }
}

pub struct Tessellator {
    base_tol: f64,
    tol: f64,
    /// The absolute tolerance in the body's units (`tol` may be coarser:
    /// 0.1 % of a large body's size).
    abs_tol: f64,
    edge_pts: HashMap<usize, Vec<Vec3>>,
    /// Edges sampled finer than the body's tolerance, and to what (see
    /// [`Tessellator::separate_crossing_edges`]).
    edge_tol: HashMap<usize, f64>,
    /// Faces that produced no triangles (a math error).
    pub failed_faces: usize,
    /// Faces filled from their boundary only: no usable surface, or a seam
    /// layout the uv mapping does not handle.
    pub approximated_faces: usize,
    /// Faces whose boundary polygon could not be ear-clipped cleanly.
    pub degraded_faces: usize,
    /// Faces whose refinement hit [`MAX_TRIANGLES_PER_FACE`], stopped
    /// converging ([`STALL_ROUNDS`]) or used up its rounds before reaching
    /// the tolerance.
    pub capped_faces: usize,
    /// Of those, the faces that hit [`MAX_TRIANGLES_PER_FACE`].
    pub limited_faces: usize,
    /// Of those, the faces that stopped converging ([`STALL_ROUNDS`]).
    pub stalled_faces: usize,
    /// Of those, the faces that used up their rounds.
    pub rounds_faces: usize,
    /// Faces whose start refinement keeps as it is (a narrow strip one
    /// step across, or a round's rows on one) with an edge inside them
    /// further off the surface than the tolerance.
    pub unrefined_faces: usize,
    /// Refined faces with a triangle turned against the surface: a strip
    /// started from a grid (see [`Tessellator::torus_grid`]) whose long
    /// sides' chords sag across it by more than it is wide, where neither
    /// diagonal of a ladder faces it; a face narrower than its boundary
    /// chords sag, whose inner points stand outside them. Counted where
    /// two triangles sharing an edge fold by more than a right angle.
    pub turned_faces: usize,
    /// Refined faces on a cone, sphere or torus with a point whose
    /// parameters miss it by more than the tolerance (a boundary point off
    /// the surface, or put at the wrong parameters), whose triangles lie
    /// off the surface by more than the tolerance at a centre or an edge's
    /// midpoint: refinement measures an edge from its ends' own offsets
    /// and cannot tell how far the triangles there lie off it. Spline and
    /// pipe faces are not counted: their boundary points miss the spline
    /// that approximates the face by design, and there is no closed form
    /// to measure their triangles against.
    pub off_surface_faces: usize,
    /// Faces whose uv triangles could not all be flipped to Delaunay (the
    /// metric varies across the face and the flips would go round).
    pub unflipped_faces: usize,
    /// Planar faces whose loops still cross after
    /// [`Tessellator::separate_crossing_edges`]: sampled as before.
    pub crossing_faces: usize,
    /// Faces with an edge whose curve was not read or does not fit its
    /// vertices: the edge is drawn straight (closed: dropped).
    pub lost_curve_faces: usize,
    /// Faces whose triangles have (about) no area although their boundary
    /// spans more than the tolerance: a uv mapping that folded the face
    /// flat (a closure that was missed) leaves nothing else behind.
    pub vanished_faces: usize,
    /// Faces with a boundary point in none of their triangles and on none
    /// of their sides (the tip of a spike the boundary runs out and back
    /// along): rightly left out, but a crack where a neighbour uses it.
    pub left_out_faces: usize,
    /// Per triangle of the last [`Tessellator::body`]: the surface's unit
    /// normals at its corners (None for faces without a surface).
    pub normals: Vec<Option<[Vec3; 3]>>,
    /// The same for the last [`Tessellator::face`].
    face_normals: Option<Vec<[Vec3; 3]>>,
    /// The coarsest a body's tolerance gets (drawing units, before the
    /// body's transform; none by default), unless it is over 2.5 m across
    /// (see [`LARGE_BODY_DEVIATION`]).
    pub coarsest: f64,
    /// Triangles [`Tessellator::body`] may return; a body that needs more
    /// is cut short and `over_budget` set.
    pub budget: usize,
    pub over_budget: bool,
}

/// What the uv mapping of a face gave.
enum UvFace {
    Tris(Vec<Tri>),
    /// The loops cannot be closed in the uv domain.
    Unmapped,
}

impl Tessellator {
    pub fn new(tolerance: f64) -> Self {
        Tessellator {
            base_tol: tolerance,
            tol: tolerance,
            abs_tol: tolerance,
            edge_pts: HashMap::new(),
            edge_tol: HashMap::new(),
            failed_faces: 0,
            approximated_faces: 0,
            degraded_faces: 0,
            capped_faces: 0,
            limited_faces: 0,
            stalled_faces: 0,
            rounds_faces: 0,
            unrefined_faces: 0,
            turned_faces: 0,
            off_surface_faces: 0,
            unflipped_faces: 0,
            crossing_faces: 0,
            lost_curve_faces: 0,
            vanished_faces: 0,
            left_out_faces: 0,
            normals: vec![],
            face_normals: None,
            coarsest: f64::INFINITY,
            budget: usize::MAX,
            over_budget: false,
        }
    }

    // -- edges -------------------------------------------------------------------
    fn edge_points(&mut self, edge: &Edge) -> Vec<Vec3> {
        if let Some(pts) = self.edge_pts.get(&edge.index) {
            return pts.clone();
        }
        let pts = self.sample_edge(edge);
        self.edge_pts.insert(edge.index, pts.clone());
        pts
    }

    fn sample_edge(&self, e: &Edge) -> Vec<Vec3> {
        let Some(curve) = &e.curve else {
            return vec![e.start, e.end];
        };
        if matches!(curve, Curve::Straight { .. }) {
            // inner points would only be collinear: zero-area triangles that
            // leave T-junctions (cracks) once they are dropped
            return vec![e.start, e.end];
        }
        let Some((f, a, b, sign)) = self.edge_param_fn(e, curve) else {
            return vec![e.start, e.end];
        };
        let tol = self.edge_tol.get(&e.index).copied().unwrap_or(self.tol);
        let mut pts = vec![(a, e.start)];
        // a closed edge is no shorter than its halves
        let short_from = if e.start == e.end { 2 } else { 0 };
        self.adaptive(&*f, a, b, f(a), f(b), tol, short_from, &mut pts, 0);
        // an open arc's points include where it reaches furthest along an
        // axis: bisected from its ends they could stop inside it by up to
        // the tolerance, and the part came out that much smaller (a closed
        // circle keeps its even steps, which grids along it take); not next
        // to a point within a tenth of the tolerance, which is as good and
        // would leave a sliver of a segment
        if e.start != e.end {
            let dir = if b < a { -1.0 } else { 1.0 };
            for t in extremes(curve, sign, a, b) {
                let (i, p) = (pts.partition_point(|&(s, _)| dir * s < dir * t), f(t));
                let near = |k: usize| {
                    pts.get(k)
                        .is_some_and(|&(_, q)| length(sub(p, q)) < 0.1 * tol)
                };
                if !(near(i) || (i > 0 && near(i - 1))) {
                    pts.insert(i, (t, p));
                }
            }
        }
        let mut pts: Vec<Vec3> = pts.into_iter().map(|(_, p)| p).collect();
        *pts.last_mut().unwrap() = e.end;
        pts
    }

    /// The edge as `f(t)` for t in a..b, and the sign `f` runs the curve's
    /// parameter with (`f(t)` is the curve at sign * t; 1 for a spline,
    /// whose own range is projected). ACIS negates the curve parameter of
    /// edges whose sense is reversed; validated against the vertex positions,
    /// taking the sign that fits them best.
    #[allow(clippy::type_complexity)]
    fn edge_param_fn<'c>(
        &self,
        e: &Edge,
        c: &'c Curve,
    ) -> Option<(Box<dyn Fn(f64) -> Vec3 + 'c>, f64, f64, f64)> {
        let tol = (self.tol * 20.0).max(1e-9 + 1e-6 * length(sub(e.start, e.end)));
        // a closed spline's parameter runs on past its ends: ACIS gives an
        // edge on one from 2.75 to 6 where its knots run from 0 to 4
        // (evaluated as it stood, the edge ended at the spline's end and
        // came out the short way round). Decided on the range evaluated,
        // `sign` times the edge's (a reversed edge's is negated), and only
        // for a range across an end: one wholly past an end (-4 to 0 with
        // the sense not set) is the curve run backwards, which the other
        // sign finds; wrapped, both signs would fit
        let wrap = |sign: f64| match c {
            Curve::Spline(bs) => {
                let span = bs.t1 - bs.t0;
                let (a, b) = (sign * e.t0, sign * e.t1);
                let (lo, hi) = (a.min(b), a.max(b));
                let eps = 1e-9 * span;
                let across = |end: f64| lo < end - eps && hi > end + eps;
                let closed = length(sub(bs.eval(bs.t0), bs.eval(bs.t1))) <= 1e-3 * self.abs_tol;
                (span > 0.0 && closed && (across(bs.t0) || across(bs.t1))).then_some((bs.t0, span))
            }
            _ => None,
        };
        // the curve at sign * t
        let curve_at = move |w: Option<(f64, f64)>, sign: f64, t: f64| match w {
            Some((t0, span)) => c.eval(t0 + (sign * t - t0).rem_euclid(span)),
            None => c.eval(sign * t),
        };
        let at = |sign: f64, t: f64| curve_at(wrap(sign), sign, t);
        let err = |sign: f64| {
            length(sub(at(sign, e.t0), e.start)).max(length(sub(at(sign, e.t1), e.end)))
        };
        // the sense decides; the other sign only when it fits clearly better
        // (both fit a half circle from angle -pi, but trace different halves)
        let preferred = if e.reversed { -1.0 } else { 1.0 };
        let (e1, e2) = (err(preferred), err(-preferred));
        let sign = if e2 < e1 - 1e-3 * tol {
            -preferred
        } else {
            preferred
        };
        // parameters from the file that are not finite fit nothing (the
        // distances' max would pass over the NaN at that end, and the edge
        // came out with NaN points)
        let finite = e.t0.is_finite() && e.t1.is_finite();
        if finite && e1.min(e2) <= tol {
            let w = wrap(sign);
            return Some((Box::new(move |t| curve_at(w, sign, t)), e.t0, e.t1, sign));
        }
        // bs3 approximations may use their own parameter range: project the
        // vertices; a curve that does not pass through them is not the edge's
        if let Curve::Spline(bs) = c {
            let a = project(c, bs.t0, bs.t1, e.start);
            let span = bs.t1 - bs.t0;
            if length(sub(c.eval(a), e.start)) > tol {
                return None;
            }
            if e.start == e.end && span > 0.0 {
                // closed: once around, starting at the vertex
                let dir = if e.reversed { -1.0 } else { 1.0 };
                let f = move |t: f64| c.eval(bs.t0 + (t - bs.t0).rem_euclid(span));
                return Some((Box::new(f), a, a + dir * span, 1.0));
            }
            let b = project(c, bs.t0, bs.t1, e.end);
            if length(sub(c.eval(b), e.end)) > tol {
                return None;
            }
            return Some((Box::new(move |t| c.eval(t)), a, b, 1.0));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn adaptive(
        &self,
        f: &dyn Fn(f64) -> Vec3,
        a: f64,
        b: f64,
        pa: Vec3,
        pb: Vec3,
        tol: f64,
        short_from: u32,
        out: &mut Vec<(f64, Vec3)>,
        depth: u32,
    ) {
        let m = (a + b) / 2.0;
        let pm = f(m);
        let (q1, q3) = (f((a + m) / 2.0), f((m + b) / 2.0));
        let mid = mul(add(pa, pb), 0.5);
        let dev = length(sub(pm, mid))
            .max(seg_dist(q1, pa, pm))
            .max(seg_dist(q3, pm, pb));
        // at least eight segments, so that a feature between the samples is
        // not missed; but a piece no longer than the absolute tolerance is
        // one segment (from `short_from` levels down: a closed edge keeps a
        // polygon). Not the body's: 0.1 % of a door's height is 1.85 mm,
        // and its rounded rim of 0.88 mm radius came out flat.
        let short_tol = tol.min(self.abs_tol);
        let short = depth >= short_from && dev <= short_tol && length(sub(pb, pa)) <= short_tol;
        if (depth < 3 && !short) || (dev > tol && depth < MAX_SAMPLE_DEPTH) {
            self.adaptive(f, a, m, pa, pm, tol, short_from, out, depth + 1);
            self.adaptive(f, m, b, pm, pb, tol, short_from, out, depth + 1);
        } else {
            out.push((b, pb));
        }
    }

    // -- faces -------------------------------------------------------------------

    /// Triangles in drawing units; the tolerance applies after the body
    /// transform (some exporters write bodies in mm with a 0.001 scale).
    pub fn body(&mut self, body: &Body) -> Vec<Tri> {
        let scale = match body.transform {
            Some((_, _, s)) if s != 0.0 => s.abs(),
            _ => 1.0,
        };
        // absolute deviation, but never finer than 0.1 % of the body size,
        // and never coarser than `coarsest` unless 0.02 % of the size is
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut any = false;
        // a face without loops (a whole torus or sphere) adds its surface
        let whole = body.faces.iter().filter(|f| f.loops.is_empty());
        let surface_pts: Vec<Vec3> = whole
            .filter_map(|f| match &f.surface {
                Some(SurfaceDef::Analytic(s)) => full_rect(s).map(|r| (s, r)),
                _ => None,
            })
            .flat_map(|(s, [u0, u1, v0, v1])| {
                let n = 16;
                (0..=n).flat_map(move |i| {
                    (0..=n).map(move |j| {
                        let (a, b) = (i as f64 / n as f64, j as f64 / n as f64);
                        s.eval(u0 + (u1 - u0) * a, v0 + (v1 - v0) * b)
                    })
                })
            })
            .collect();
        // and points along the edges' curves, not their vertices only: a
        // disc's one vertex is a point of its rim, and a tube's two lie one
        // above the other (both bodies took the absolute tolerance however
        // big they were); the curves as the edges will be sampled, matched
        // to their vertices at the absolute tolerance. A point outside the
        // box the curve's own data spans (a spline's control points, an
        // ellipse's axes) or not finite is left out: a spline with a
        // negative weight runs off through infinity and sized a 10 mm body
        // at 3.7 mm (ACIS writes no such weights; the guard is for broken
        // data)
        self.abs_tol = self.base_tol / scale;
        self.tol = self.abs_tol;
        let curve_pts: Vec<Vec3> = body
            .faces
            .iter()
            .flat_map(|f| &f.loops)
            .flatten()
            .filter(|(e, _)| !matches!(e.curve, None | Some(Curve::Straight { .. })))
            .filter_map(|(e, _)| {
                let c = e.curve.as_ref()?;
                let (f, a, b, _) = self.edge_param_fn(e, c)?;
                let (lo, hi) = reach(c);
                Some(
                    (1..8)
                        .map(move |i| f(a + (b - a) * i as f64 / 8.0))
                        .filter(move |p| {
                            (0..3).all(|k| p[k].is_finite() && p[k] >= lo[k] && p[k] <= hi[k])
                        }),
                )
            })
            .flatten()
            .collect();
        for p in body
            .faces
            .iter()
            .flat_map(|f| &f.loops)
            .flatten()
            .map(|(e, _)| e.start)
            .chain(surface_pts)
            .chain(curve_pts)
        {
            any = true;
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        let diag = if any { length(sub(hi, lo)) } else { 0.0 };
        self.tol = self
            .abs_tol
            .max(RELATIVE_DEVIATION * diag)
            .min((self.coarsest / scale).max(LARGE_BODY_DEVIATION * diag));
        self.edge_pts.clear();
        self.edge_tol.clear();
        self.separate_crossing_edges(body);
        let mut tris = vec![];
        let mut normals = vec![];
        for face in &body.faces {
            if tris.len() > self.budget {
                self.over_budget = true;
                break;
            }
            match self.face(face) {
                // a math error in the reference implementation shows up as NaN here
                Ok(t) if t.iter().flatten().flatten().all(|c| c.is_finite()) => {
                    if self.vanished(face, &t) {
                        self.vanished_faces += 1;
                    }
                    match self.face_normals.take() {
                        Some(n) if n.iter().flatten().flatten().all(|c| c.is_finite()) => {
                            normals.extend(n.into_iter().map(Some))
                        }
                        _ => normals.extend(t.iter().map(|_| None)),
                    }
                    tris.extend(t);
                }
                _ => self.failed_faces += 1,
            }
        }
        if tris.len() > self.budget {
            self.over_budget = true;
        }
        if let Some((rot, trans, s)) = body.transform {
            // a mirroring transform turns every face inside out
            let det = rot[0] * (rot[4] * rot[8] - rot[5] * rot[7])
                - rot[1] * (rot[3] * rot[8] - rot[5] * rot[6])
                + rot[2] * (rot[3] * rot[7] - rot[4] * rot[6]);
            if det * s * s * s < 0.0 {
                for t in &mut tris {
                    t.swap(1, 2);
                }
                for n in normals.iter_mut().flatten() {
                    n.swap(1, 2);
                }
            }
            // rotation (or mirroring) only: normals keep facing out
            let xn = |[x, y, z]: Vec3| -> Vec3 {
                normalize(mul(
                    [
                        x * rot[0] + y * rot[3] + z * rot[6],
                        x * rot[1] + y * rot[4] + z * rot[7],
                        x * rot[2] + y * rot[5] + z * rot[8],
                    ],
                    s.signum(),
                ))
            };
            for n in normals.iter_mut().flatten() {
                *n = n.map(xn);
            }
            let xf = |[x, y, z]: Vec3| -> Vec3 {
                [
                    s * (x * rot[0] + y * rot[3] + z * rot[6]) + trans[0],
                    s * (x * rot[1] + y * rot[4] + z * rot[7]) + trans[1],
                    s * (x * rot[2] + y * rot[5] + z * rot[8]) + trans[2],
                ]
            };
            for t in &mut tris {
                *t = t.map(xf);
            }
        }
        self.normals = normals;
        tris
    }

    /// Whether a face's triangles have about no area (at most 1e-12 of
    /// the square of its boundary's size) though its boundary spans more
    /// than the tolerance. Over all 15,121 drawings of the comparison the
    /// faces below 1e-7 had either no area at all (67) or were real
    /// slivers, the thinnest at 1.3e-9 (a 2.4 um strip on a 477 mm plate).
    /// A face within the tolerance may vanish: its edges are a segment
    /// each. A face without loops (a whole sphere) has no boundary to go
    /// by.
    fn vanished(&mut self, face: &Face, tris: &[Tri]) -> bool {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in face.loops.iter().flat_map(|l| self.loop_points(l)) {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        if lo[0] > hi[0] {
            return false;
        }
        let size = length(sub(hi, lo));
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(sub(*b, *a), sub(*c, *a))) / 2.0)
            .sum();
        size > self.tol && area <= 1e-12 * size * size
    }

    /// Samples finer the curved edges whose points make a planar face's
    /// loops cross, before any face is triangulated (an edge's points are
    /// shared by its two faces). Two curves closer than their sagittas, each
    /// sampled on its own, cross: a hole's arc 0.025 mm inside a rim of 5 mm
    /// sampled as a 16-gon, or the two arcs of a sliver. Ear clipping then
    /// degraded and the face covered part of its hole. Each round quarters
    /// the tolerance of the edges that still cross. A face that still
    /// crosses after [`CROSSING_ROUNDS`] (two arcs on one circle, a sliver
    /// of no width) is counted in `crossing_faces`, and every edge sampled
    /// finer for it goes back to its first sampling, so the face is
    /// triangulated as before; so does every edge sampled finer for a face
    /// for which one of those edges was sampled finer too, and so on. A
    /// face that crossed for none of its edges can still cross with some
    /// of them back and others kept (one edge reset for another face, one
    /// kept); it is counted too, though its first sampling did not cross.
    fn separate_crossing_edges(&mut self, body: &Body) {
        // the planar faces each edge belongs to
        let mut faces_of: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, face) in body.faces.iter().enumerate() {
            for (edge, _) in face.loops.iter().flatten() {
                faces_of.entry(edge.index).or_default().push(i);
            }
        }
        let affected = |edges: &HashSet<usize>| -> HashSet<usize> {
            edges
                .iter()
                .flat_map(|e| faces_of.get(e).into_iter().flatten().copied())
                .collect()
        };
        let all: HashSet<usize> = (0..body.faces.len()).collect();
        let mut crossing = self.crossing_edges(body, &all);
        // per face, the edges sampled finer because of it
        let mut refined: HashMap<usize, HashSet<usize>> = HashMap::new();
        for _ in 0..CROSSING_ROUNDS {
            if crossing.is_empty() {
                return;
            }
            let edges: HashSet<usize> = crossing.values().flatten().copied().collect();
            for (&f, es) in &crossing {
                refined.entry(f).or_default().extend(es);
            }
            for &e in &edges {
                let tol = self.edge_tol.get(&e).copied().unwrap_or(self.tol);
                self.edge_tol.insert(e, tol / 4.0);
                self.edge_pts.remove(&e);
            }
            // only the faces of a resampled edge can have changed
            crossing = self.crossing_edges(body, &affected(&edges));
        }
        // back to the first sampling, face by face, until none is left half
        // refined (a face's edge going back may make it cross again)
        let mut reset: HashSet<usize> = HashSet::new();
        while !crossing.is_empty() {
            let before = reset.len();
            for f in crossing.keys() {
                reset.extend(refined.get(f).into_iter().flatten());
            }
            loop {
                let n = reset.len();
                for es in refined.values() {
                    if !es.is_disjoint(&reset) {
                        reset.extend(es);
                    }
                }
                if reset.len() == n {
                    break;
                }
            }
            if reset.len() == before {
                break;
            }
            for e in &reset {
                self.edge_tol.remove(e);
                self.edge_pts.remove(e);
            }
            crossing = self.crossing_edges(body, &affected(&reset));
        }
        self.crossing_faces += crossing.len();
    }

    /// Of the given faces, the planar ones whose loops cross, each with the
    /// curved edges whose segments cross a segment of another edge.
    fn crossing_edges(
        &mut self,
        body: &Body,
        faces: &HashSet<usize>,
    ) -> HashMap<usize, HashSet<usize>> {
        let mut found: HashMap<usize, HashSet<usize>> = HashMap::new();
        for (i, face) in body.faces.iter().enumerate() {
            if !faces.contains(&i) {
                continue;
            }
            let Some(SurfaceDef::Analytic(surf @ Surface::Plane(_))) = &face.surface else {
                continue;
            };
            // segments with their edge and whether it is curved
            let mut segs: Vec<(Vec2, Vec2, usize, bool)> = vec![];
            for (edge, _) in face.loops.iter().flatten() {
                let curved = !matches!(edge.curve, None | Some(Curve::Straight { .. }));
                let q: Vec<Vec2> = self
                    .edge_points(edge)
                    .iter()
                    .map(|&p| surf.inverse(p))
                    .collect();
                segs.extend(q.windows(2).map(|w| (w[0], w[1], edge.index, curved)));
            }
            let lo = |s: &(Vec2, Vec2, usize, bool), k: usize| s.0[k].min(s.1[k]);
            let hi = |s: &(Vec2, Vec2, usize, bool), k: usize| s.0[k].max(s.1[k]);
            // swept along x; a pair is tested only where its boxes overlap
            // in y too, and only with a curved edge in it
            segs.sort_by(|a, b| lo(a, 0).total_cmp(&lo(b, 0)));
            for (j, a) in segs.iter().enumerate() {
                for b in &segs[j + 1..] {
                    if lo(b, 0) > hi(a, 0) {
                        break;
                    }
                    if a.2 != b.2
                        && (a.3 || b.3)
                        && lo(b, 1) <= hi(a, 1)
                        && lo(a, 1) <= hi(b, 1)
                        && crosses(a.0, a.1, b.0, b.1)
                    {
                        let es = found.entry(i).or_default();
                        es.extend([(a.2, a.3), (b.2, b.3)].iter().filter(|e| e.1).map(|e| e.0));
                    }
                }
            }
        }
        found
    }

    fn loop_points(&mut self, lp: &Loop) -> Vec<Vec3> {
        let mut pts: Vec<Vec3> = vec![];
        for (edge, rev) in lp {
            let mut seg = self.edge_points(edge);
            if *rev {
                seg.reverse();
            }
            let skip = usize::from(pts.last().is_some_and(|&last| dist2(last, seg[0]) < 1e-24));
            pts.extend_from_slice(&seg[skip..]);
        }
        if pts.len() > 1 && dist2(pts[0], pts[pts.len() - 1]) < 1e-24 {
            pts.pop();
        }
        pts
    }

    /// Triangles wound counter-clockwise around the face's outward normal.
    /// Coedge loops run counter-clockwise around it (the face lies to their
    /// left), so the boundary-only fallbacks keep the loop order; the uv
    /// triangulation follows the surface's parametric normal Su x Sv and is
    /// flipped where the face or its surface is reversed.
    pub fn face(&mut self, face: &Face) -> Result<Vec<Tri>, Failed> {
        self.face_normals = None;
        if face.loops.iter().flatten().any(|(e, _)| {
            e.curve_lost
                || e.curve.as_ref().is_some_and(|c| {
                    !matches!(c, Curve::Straight { .. }) && self.edge_param_fn(e, c).is_none()
                })
        }) {
            self.lost_curve_faces += 1;
        }
        let all_loops: Vec<Vec<Vec3>> = face.loops.iter().map(|l| self.loop_points(l)).collect();
        // single-vertex loops (a cone apex) take no part in the triangulation
        let loops: Vec<Vec<Vec3>> = all_loops.iter().filter(|l| l.len() >= 2).cloned().collect();
        let mut surf = match &face.surface {
            None => None,
            Some(SurfaceDef::Analytic(s)) => Some(s.clone()),
            Some(SurfaceDef::SplineChoice(cands)) => {
                // procedural surfaces: use the embedded NURBS only if it really
                // passes through this face's boundary
                let all: Vec<Vec3> = loops.iter().flatten().copied().collect();
                // the first that passes within a thousandth of the
                // tolerance (as the grid start takes a point to be on a
                // line), else the closest
                let (best, err) = best_spline(cands, &all, 1e-3 * self.tol);
                let limit = (10.0 * self.tol).max(1e-9);
                best.filter(|_| err <= limit || err.is_nan())
                    .map(|s| Surface::Spline(Box::new(s)))
            }
            Some(SurfaceDef::PipeChoice(spines)) => {
                let all: Vec<Vec3> = loops.iter().flatten().copied().collect();
                let (best, err) = best_pipe(spines, &all);
                let limit = (10.0 * self.tol).max(1e-9);
                best.filter(|_| err <= limit).map(Surface::Pipe)
            }
        };
        let Some(surf) = surf.as_mut() else {
            self.approximated_faces += 1;
            return self.fallback(face, &loops);
        };
        if let Surface::Cone(cone) = surf {
            // including the apex vertex, which decides the sign
            cone.fit_slope_sign(&all_loops.concat(), self.tol);
        }
        // a pipe's normal convention is not in the file: orient by the loops
        let pipe = matches!(surf, Surface::Pipe(_));
        let flip = !pipe && face.reversed != face.surface_reversed;
        let mut tris = if loops.is_empty() {
            self.full_surface(surf)?
        } else {
            match self.uv_face(surf, &loops, flip)? {
                UvFace::Tris(t) => t,
                UvFace::Unmapped => {
                    self.approximated_faces += 1;
                    return Ok(self.fallback_loops(&loops));
                }
            }
        };
        let turned = flip || (pipe && against_loops(&tris, &loops));
        if turned {
            for t in &mut tris {
                t.swap(1, 2);
            }
        }
        self.face_normals = Some(surface_normals(surf, &tris, turned));
        Ok(tris)
    }

    /// Triangles wound around Su x Sv. `flip`: the face lies on the side of
    /// -(Su x Sv), which decides where seam-wrapping loops are closed.
    fn uv_face(
        &mut self,
        surf: &Surface,
        loops: &[Vec<Vec3>],
        flip: bool,
    ) -> Result<UvFace, Failed> {
        let (pu, pv) = (surf.period_u(), surf.period_v());
        let mut uv_loops = vec![];
        let mut wraps = vec![];
        let mut xyz_loops: Vec<Vec<Vec3>> = vec![];
        for pts in loops {
            let (uv, pts) = map_loop(surf, pts)?;
            xyz_loops.push(pts);
            let (first, last) = (uv[0], uv[uv.len() - 1]);
            let du = last[0] - first[0] + wrap_step(last[0], first[0], pu)?;
            let dv = last[1] - first[1] + wrap_step(last[1], first[1], pv)?;
            wraps.push((
                pu != 0.0 && du.abs() > pu / 2.0,
                pv != 0.0 && dv.abs() > pv / 2.0,
            ));
            uv_loops.push(uv);
        }
        if let Some(start) = self.torus_grid(surf, &uv_loops, &xyz_loops, &wraps, flip) {
            return Ok(UvFace::Tris(self.refine(surf, start, 0, true)));
        }
        let loops = &xyz_loops;

        let mut polys: Vec<UvPolygon> = vec![];
        let wrapping: Vec<usize> = (0..wraps.len())
            .filter(|&i| wraps[i].0 || wraps[i].1)
            .collect();
        // where a seam can be cut without running through a loop that does
        // not wrap (a hole in a band or cap), per periodic direction
        let others: Vec<&[Vec2]> = (0..uv_loops.len())
            .filter(|i| !wrapping.contains(i))
            .map(|i| uv_loops[i].as_slice())
            .collect();
        let gaps = [0, 1].map(|k| {
            let spans: Vec<(f64, f64)> = others.iter().map(|uv| range(uv, k)).collect();
            free_gap(&spans, [pu, pv][k])
        });
        if !wrapping.is_empty() {
            let items: Vec<WrapLoop> = wrapping
                .iter()
                .map(|&i| (uv_loops[i].as_slice(), loops[i].as_slice(), wraps[i]))
                .collect();
            match self.close_wrapping(surf, &items, flip, gaps)? {
                Some(band) => polys.push(band),
                None => return Ok(UvFace::Unmapped),
            }
        } else if !others.is_empty()
            // a pipe's loops do not tell its side (its normal convention is
            // not in the file): a loop on one is the patch inside it
            && !matches!(surf, Surface::Pipe(_))
            && others
                .iter()
                .all(|uv| (if flip { -area(uv) } else { area(uv) }) < 0.0)
        {
            // every loop runs round a hole (the face lies to its left): the
            // face is the whole closed surface but for them, like a sphere
            // a cylinder runs through
            if let Some(domain) = self.full_domain(surf, gaps) {
                polys.push(domain);
            }
        }
        for i in (0..uv_loops.len()).filter(|i| !wrapping.contains(i)) {
            polys.push((uv_loops[i].clone(), loops[i].clone()));
        }

        // outer boundary = largest |area|; others are holes (shifted by periods into it)
        polys.sort_by(|a, b| area(&b.0).abs().total_cmp(&area(&a.0).abs()));
        let mut polys = polys.into_iter();
        let (mut outer_uv, mut outer_xyz) = polys.next().ok_or(Failed)?;
        if area(&outer_uv) < 0.0 {
            outer_uv.reverse();
            outer_xyz.reverse();
        }
        let mut holes_uv = vec![];
        let mut xyz_all = outer_xyz;
        for (uv, mut xyz) in polys {
            let mut uv = shift_into(&uv, &outer_uv, pu, pv)?;
            if area(&uv) > 0.0 {
                uv.reverse();
                xyz.reverse();
            }
            holes_uv.push(uv);
            xyz_all.extend(xyz);
        }
        let (uv_all, mut tri) = triangulate_2d(&outer_uv, &holes_uv);
        if let Some(l) = stretched(surf)
            .then(|| uv_metric(surf, &outer_uv))
            .flatten()
        {
            // again in the surface's metric, with straight runs kept out of
            // ears and diagonals (the triangles index the same rings); taken
            // where it covers the polygon at least as fully
            let map = |ring: &[Vec2]| -> Vec<Vec2> { ring.iter().map(|&q| l(q)).collect() };
            let holes: Vec<Vec<Vec2>> = holes_uv.iter().map(|h| map(h)).collect();
            let (_, flat) = triangulate_2d_flat(&map(&outer_uv), &holes, FLAT_CORNER);
            if !flat.degraded && flat.tris.len() >= tri.tris.len() {
                tri = flat;
            }
        }
        if tri.degraded {
            self.degraded_faces += 1;
        }
        if tri.left_out > 0 {
            self.left_out_faces += 1;
        }
        let tri_idx = tri.tris;
        let mut boundary = HashSet::new();
        let mut start = 0;
        for ring in std::iter::once(&outer_uv).chain(&holes_uv) {
            let n = ring.len();
            for k in 0..n {
                let (a, b) = (start + k, start + (k + 1) % n);
                boundary.insert((a.min(b), a.max(b)));
            }
            start += n;
        }
        if let Surface::Plane(_) = surf {
            // no refinement, but Delaunay flips remove the slivers ear clipping leaves
            let (tris, delaunay) = delaunay_flips(&uv_all, None, tri_idx, &boundary);
            self.unflipped_faces += usize::from(!delaunay);
            return Ok(UvFace::Tris(
                tris.iter().map(|t| t.map(|i| xyz_all[i])).collect(),
            ));
        }
        Ok(UvFace::Tris(self.refine(
            surf,
            (uv_all, xyz_all, tri_idx, boundary),
            0,
            false,
        )))
    }

    /// Turn loops that run around the seam into one closed uv polygon: two
    /// loops bound a band, one loop is closed over the pole on the face's
    /// side. Loops that wrap in v (a torus elbow) are handled with u and v
    /// swapped.
    fn close_wrapping(
        &mut self,
        surf: &Surface,
        items: &[WrapLoop],
        flip: bool,
        gaps: [Option<(f64, f64)>; 2],
    ) -> Result<Option<UvPolygon>, Failed> {
        let swap = if items.iter().all(|w| w.2.0 && !w.2.1) {
            false
        } else if items.iter().all(|w| w.2.1 && !w.2.0) {
            true
        } else {
            return Ok(None);
        };
        let sw = |q: Vec2| if swap { [q[1], q[0]] } else { q };
        let (p, p_other) = if swap {
            (surf.period_v(), surf.period_u())
        } else {
            (surf.period_u(), surf.period_v())
        };
        // A loop running towards +u has the face on its left, at larger v,
        // unless the face lies on the -(Su x Sv) side; swapping u and v
        // mirrors the domain, which swaps the sides once more.
        let side_flip = flip != swap;
        let gap = gaps[usize::from(swap)];
        let loops: Vec<(Vec<Vec2>, &[Vec3])> = items
            .iter()
            .map(|(uv, xyz, _)| (uv.iter().map(|&q| sw(q)).collect(), *xyz))
            .collect();
        let eval = |q: Vec2| {
            let q = sw(q);
            surf.eval(q[0], q[1])
        };
        let closed = match loops.as_slice() {
            [(a_uv, a_xyz), (b_uv, b_xyz)] => {
                let uc = cut_u(a_uv, gap, p, b_uv);
                let (Some(mut a), Some(mut b)) =
                    (cut_at(a_uv, a_xyz, uc, p)?, cut_at(b_uv, b_xyz, uc, p)?)
                else {
                    return Ok(None);
                };
                if p_other != 0.0 {
                    // periodic across too (torus): B on A's face side, less
                    // than one period away
                    let up = (a.0[a.0.len() - 1][0] > a.0[0][0]) != side_flip;
                    let mean = |q: &[Vec2]| q.iter().map(|x| x[1]).sum::<f64>() / q.len() as f64;
                    let (va, vb) = (mean(&a.0), mean(&b.0));
                    let d = (vb - va).rem_euclid(p_other);
                    let target = if up { d } else { d - p_other };
                    for q in &mut b.0 {
                        q[1] += va + target - vb;
                    }
                }
                // A runs uc -> uc+P, B back uc+P -> uc
                if a.0[a.0.len() - 1][0] < a.0[0][0] {
                    a.0.reverse();
                    a.1.reverse();
                }
                if b.0[b.0.len() - 1][0] > b.0[0][0] {
                    b.0.reverse();
                    b.1.reverse();
                }
                // B must run back from where A ends (uc + P) to uc
                let shift = round((a.0[a.0.len() - 1][0] - b.0[0][0]) / p)? * p;
                let b_uv: Vec<Vec2> = b.0.iter().map(|q| [q[0] + shift, q[1]]).collect();
                let (mut uv, mut xyz) = a;
                self.seam(&eval, uv[uv.len() - 1], b_uv[0], &mut uv, &mut xyz, 0);
                uv.extend(b_uv);
                xyz.extend(b.1);
                self.seam(&eval, uv[uv.len() - 1], uv[0], &mut uv, &mut xyz, 0);
                (uv, xyz)
            }
            [(uv, xyz)] => {
                let uc = cut_u(uv, gap, p, &[]);
                let Some((mut auv, mut axyz)) = cut_at(uv, xyz, uc, p)? else {
                    return Ok(None);
                };
                let up = (auv[auv.len() - 1][0] > auv[0][0]) != side_flip;
                if auv[auv.len() - 1][0] < auv[0][0] {
                    auv.reverse();
                    axyz.reverse();
                }
                // close over the pole/apex on the face's side
                let pole = |upper: bool| {
                    if swap {
                        surf.pole_u(upper)
                    } else {
                        surf.pole_v(upper)
                    }
                };
                let pole = match (pole(up), pole(!up)) {
                    (Some(v), _) => v,
                    (None, Some(v)) => {
                        // no pole where the face should be: keep the shape
                        // closed, but report it
                        self.approximated_faces += 1;
                        v
                    }
                    (None, None) => return Ok(None),
                };
                // along a meridian to the pole, across it, back down
                let [end, start] = [[auv[auv.len() - 1][0], pole], [auv[0][0], pole]];
                self.seam(&eval, auv[auv.len() - 1], end, &mut auv, &mut axyz, 0);
                for q in [end, start] {
                    auv.push(q);
                    axyz.push(eval(q));
                }
                self.seam(&eval, start, auv[0], &mut auv, &mut axyz, 0);
                (auv, axyz)
            }
            _ => return Ok(None),
        };
        let (uv, xyz) = closed;
        Ok(Some((uv.into_iter().map(sw).collect(), xyz)))
    }

    /// Append the points strictly between uv points `a` and `b` that make
    /// the straight uv segment follow the surface within the tolerance (seam
    /// cuts and pole meridians, which are face boundary but no edge).
    #[allow(clippy::too_many_arguments)]
    fn seam(
        &self,
        eval: &dyn Fn(Vec2) -> Vec3,
        a: Vec2,
        b: Vec2,
        uv: &mut Vec<Vec2>,
        xyz: &mut Vec<Vec3>,
        depth: u32,
    ) {
        let m = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let pm = eval(m);
        if depth < MAX_SAMPLE_DEPTH && length(sub(pm, mul(add(eval(a), eval(b)), 0.5))) > self.tol {
            self.seam(eval, a, m, uv, xyz, depth + 1);
            uv.push(m);
            xyz.push(pm);
            self.seam(eval, m, b, uv, xyz, depth + 1);
        }
    }

    /// The whole domain of a closed surface (periodic in u, and periodic in
    /// v or closed by poles) as one uv polygon, cut open along the middle of
    /// the free gaps so no hole crosses its border.
    fn full_domain(&self, surf: &Surface, gaps: [Option<(f64, f64)>; 2]) -> Option<UvPolygon> {
        let (pu, pv) = (surf.period_u(), surf.period_v());
        let mid = |g: Option<(f64, f64)>| g.map(|(lo, hi)| (lo + hi) / 2.0);
        if pu == 0.0 {
            return None;
        }
        let u0 = mid(gaps[0])?;
        let (v0, v1) = if pv != 0.0 {
            let v0 = mid(gaps[1])?;
            (v0, v0 + pv)
        } else {
            (surf.pole_v(false)?, surf.pole_v(true)?)
        };
        let corners = [[u0, v0], [u0 + pu, v0], [u0 + pu, v1], [u0, v1]];
        let eval = |q: Vec2| surf.eval(q[0], q[1]);
        let (mut uv, mut xyz) = (vec![], vec![]);
        for k in 0..4 {
            let (a, b) = (corners[k], corners[(k + 1) % 4]);
            uv.push(a);
            xyz.push(eval(a));
            // meridians and seams; a side along a pole stays one edge
            self.seam(&eval, a, b, &mut uv, &mut xyz, 0);
        }
        Some((uv, xyz))
    }

    /// A face without loops covers the whole (closed) surface. A torus or
    /// a sphere starts from [`Tessellator::start_grid`]; any other surface
    /// from its domain split in four rounds (16 x 16), so that no edge
    /// spans so much of a period that its midpoint test means nothing.
    fn full_surface(&mut self, surf: &Surface) -> Result<Vec<Tri>, Failed> {
        let Some([u0, u1, lo, hi]) = full_rect(surf) else {
            return Ok(vec![]);
        };
        if matches!(surf, Surface::Torus(_) | Surface::Sphere(_)) {
            let (uv, xyz, tris) = self.start_grid(surf, [u0, u1, lo, hi]);
            return Ok(self.refine(surf, (uv, xyz, tris, HashSet::new()), 0, false));
        }
        let rect = [[u0, lo], [u1, lo], [u1, hi], [u0, hi]];
        let xyz: Vec<Vec3> = rect.iter().map(|q| surf.eval(q[0], q[1])).collect();
        let (uv_all, tri) = triangulate_2d(&rect, &[]);
        Ok(self.refine(surf, (uv_all, xyz, tri.tris, HashSet::new()), 4, false))
    }

    /// A grid over a whole torus or sphere, as fine as the tolerance needs
    /// and no coarser than the 16 x 16 of four forced rounds for a sphere,
    /// 32 steps a turn for a torus (the reference files draw whole tori
    /// with 12 to 34 steps round the tube, where the tolerance can need
    /// fewer than 16). Forced rounds and then bisection refined a slender
    /// torus's tube along with its ring: the midpoints of the cells'
    /// diagonals added tube rows each round the ring was split (a full
    /// torus with a ring 30 times its tube came out 128 x 72 where 151 x 27
    /// keep 0.1 mm). Here the deviation of a 16 x 16 grid's sides in each
    /// direction, scaled with the square of the step, gives the counts: the
    /// fewest cells whose two sides together deviate at most the
    /// tolerance, which bounds a cell's diagonal where the surface curves
    /// the same way in both directions. The grid's cells are refined
    /// further where they still need it.
    #[allow(clippy::type_complexity)]
    fn start_grid(
        &self,
        surf: &Surface,
        [u0, u1, v0, v1]: [f64; 4],
    ) -> (Vec<Vec2>, Vec<Vec3>, Vec<[usize; 3]>) {
        const MIN: usize = 16;
        let floor = if matches!(surf, Surface::Torus(_)) {
            32
        } else {
            MIN
        };
        let at = |i: usize, nu: usize, j: usize, nv: usize| {
            [
                u0 + (u1 - u0) * i as f64 / nu as f64,
                v0 + (v1 - v0) * j as f64 / nv as f64,
            ]
        };
        let dev = |a: Vec2, b: Vec2| {
            let m = surf.eval((a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0);
            seg_dist(m, surf.eval(a[0], a[1]), surf.eval(b[0], b[1]))
        };
        let (mut du, mut dv) = (0.0f64, 0.0f64);
        for i in 0..MIN {
            for j in 0..=MIN {
                du = du.max(dev(at(i, MIN, j, MIN), at(i + 1, MIN, j, MIN)));
                dv = dv.max(dev(at(j, MIN, i, MIN), at(j, MIN, i + 1, MIN)));
            }
        }
        // steps a side for a deviation d at 16 steps to come down to t
        let steps = |d: f64, t: f64| -> Option<usize> {
            let n = (MIN as f64 * (d / t).sqrt()).ceil();
            (n.is_finite() && t > 0.0).then(|| (n as usize).max(floor))
        };
        let cap = MAX_TRIANGLES_PER_FACE / 2;
        let mut best = (floor, floor);
        let mut fewest = usize::MAX;
        for nv in floor..=cap / floor {
            let rest = self.tol - dv * (MIN as f64 / nv as f64).powi(2);
            let Some(nu) = steps(du, rest) else { continue };
            if nu * nv < fewest {
                fewest = nu * nv;
                best = (nu, nv);
            }
            if nu == floor || (nv + 1) * floor >= fewest {
                break;
            }
        }
        let (nu, nv) = best;
        let (nu, nv) = if nu * nv > cap {
            (floor, floor)
        } else {
            (nu, nv)
        };
        let mut uv = Vec::with_capacity((nu + 1) * (nv + 1));
        for j in 0..=nv {
            for i in 0..=nu {
                uv.push(at(i, nu, j, nv));
            }
        }
        let xyz = uv.iter().map(|q| surf.eval(q[0], q[1])).collect();
        let id = |i: usize, j: usize| j * (nu + 1) + i;
        let mut tris = Vec::with_capacity(2 * nu * nv);
        for j in 0..nv {
            for i in 0..nu {
                tris.push([id(i, j), id(i + 1, j), id(i + 1, j + 1)]);
                tris.push([id(i, j), id(i + 1, j + 1), id(i, j + 1)]);
            }
        }
        (uv, xyz, tris)
    }

    /// A torus face bounded by its surface's parameter lines starts from a
    /// grid in (u, v) instead of from its ear-clipped boundary; refinement
    /// then only checks it. Bisecting the boundary's triangles refined such
    /// a face about equally both ways, and the midpoints of edges along the
    /// ring but offset round the tube added tube rows each round the ring
    /// was split: pipe elbows came out with about three times the
    /// triangles their tolerance needs. Two shapes qualify: a band between two loops
    /// that each run once round the surface along a constant parameter
    /// line (an elbow between two tube circles, a rounded edge between two
    /// ring circles), and one loop round a uv rectangle whose sides are
    /// parameter lines (the rounded corner of an edge band). Their points
    /// lie on those lines to about a thousandth of the tolerance (the points
    /// only: a boundary drawn straight between such points qualifies, and
    /// refinement reports it as stopped converging, as it does from the
    /// ear-clipped boundary). Anything else, and a spindle torus, starts
    /// from its ear-clipped boundary.
    ///
    /// The grid's steps come from the deviation of chords measured along
    /// the tube (a torus is the same all round its axis) the way refinement
    /// measures them, at their uv midpoint: a cell is as large as keeps its
    /// sides and both diagonals within the tolerance wherever along the
    /// tube it lies, and so are the grid's triangles' sides. The loops'
    /// points are used as they are; between a loop and the grid's first
    /// line runs a ladder of triangles, each within one step of either
    /// along the loop, and that strip is narrowed where the loop's points
    /// lie further apart than the grid's. Like refinement, this bounds
    /// the sides' midpoints, not a triangle's inside: for the grid's right
    /// triangles that is the same to second order, a ladder's slanted
    /// triangle can lie up to a third further off. Refinement only
    /// splits the start, never flips it towards Delaunay: a flip could join
    /// points further apart than a cell.
    fn torus_grid(
        &self,
        surf: &Surface,
        uv_loops: &[Vec<Vec2>],
        xyz_loops: &[Vec<Vec3>],
        wraps: &[(bool, bool)],
        flip: bool,
    ) -> Option<Start> {
        // a surface of revolution is the same all round its axis too; one
        // that meets its axis is left to the ear-clipped start
        let revolved = matches!(surf, Surface::Spline(s) if s.revolved())
            && [true, false]
                .iter()
                .all(|&up| surf.pole_u(up).is_none() && surf.pole_v(up).is_none());
        if !(matches!(surf, Surface::Torus(_)) || revolved) || surf.pole_v(true).is_some() {
            return None;
        }
        // on a parameter line to a thousandth of the tolerance: a torus's
        // parameters are lengths, a revolved spline's are angles (and its
        // profile's own parameter), so there the distance is divided by
        // how fast the surface moves with each, on average over the loops
        let eps = if revolved {
            let pts = uv_loops.iter().flatten();
            let n = pts.clone().count().max(1) as f64;
            [0, 1].map(|k| {
                let ext = range_all(uv_loops, k);
                let h = 1e-6 * ext.max(1e-9);
                let speed = pts
                    .clone()
                    .map(|&q| {
                        let mut r = q;
                        r[k] += h;
                        length(sub(surf.eval(r[0], r[1]), surf.eval(q[0], q[1]))) / h
                    })
                    .sum::<f64>()
                    / n;
                1e-3 * self.tol / speed
            })
        } else {
            [1e-3 * self.tol; 2]
        };
        if !eps.iter().all(|e| e.is_finite() && *e > 0.0) {
            return None;
        }
        match (uv_loops, wraps) {
            ([a, b], [w, w2]) if w.0 != w.1 && w == w2 => {
                let loops = [(&a[..], &xyz_loops[0][..]), (&b[..], &xyz_loops[1][..])];
                self.band_grid(surf, loops, usize::from(w.1), flip, eps)
            }
            ([ring], [(false, false)]) => self.rect_grid(surf, ring, &xyz_loops[0], flip, eps),
            _ => None,
        }
    }

    /// A band between two loops A and B that run once round the periodic
    /// direction `k` (t) at a constant other parameter (s): lines of
    /// constant s from A to B, each with points evenly along t (A's count
    /// or a multiple of it, aligned with A's points), and between each two
    /// lines a ladder of triangles. The band is cut open at A's first
    /// point; the cut's edges (a point and its copy a period on) are kept
    /// from refinement like the loops'. B's uv points are its own: the cut
    /// of a band moved them along t by up to half a step.
    fn band_grid(
        &self,
        surf: &Surface,
        loops: [(&[Vec2], &[Vec3]); 2],
        k: usize,
        flip: bool,
        eps: [f64; 2],
    ) -> Option<Start> {
        let s = 1 - k;
        let (p, ps) = if k == 0 {
            (surf.period_u(), surf.period_v())
        } else {
            (surf.period_v(), surf.period_u())
        };
        // a loop's s, its points in increasing t, and whether it runs that way
        let line = |(uv, xyz): (&[Vec2], &[Vec3])| {
            let n = uv.len();
            let mean = uv.iter().map(|q| q[s]).sum::<f64>() / n as f64;
            let up = uv[n - 1][k] > uv[0][k];
            let span = (uv[n - 1][k] - uv[0][k]).abs();
            let ok = n >= 3
                && span < p
                && uv.iter().all(|q| (q[s] - mean).abs() <= eps[s])
                && uv
                    .windows(2)
                    .all(|w| w[1][k] != w[0][k] && (w[1][k] > w[0][k]) == up);
            let mut pts: Vec<(Vec2, Vec3)> = uv.iter().copied().zip(xyz.iter().copied()).collect();
            if !up {
                pts.reverse();
            }
            ok.then_some((mean, pts, up))
        };
        let (sa, a, a_up) = line(loops[0])?;
        let (sb, mut b, b_up) = line(loops[1])?;
        // the face lies to the left of both loops, so between them they
        // run opposite ways
        if a_up == b_up {
            return None;
        }
        // B at larger s than A if the face lies there (see close_wrapping)
        let above = a_up != (flip != (k == 1));
        let d = (sb - sa).rem_euclid(ps);
        if d <= eps[s] || ps - d <= eps[s] {
            return None;
        }
        let shift_s = sa + if above { d } else { d - ps } - sb;
        // B from its point nearest A's first in t, increasing
        let t0 = a[0].0[k];
        let off = |t: f64| ((t - t0) / p - ((t - t0) / p).round()).abs();
        let first = (0..b.len()).min_by(|&i, &j| off(b[i].0[k]).total_cmp(&off(b[j].0[k])))?;
        b.rotate_left(first);
        let shift_t = ((t0 - b[0].0[k]) / p).round() * p;
        let mut last = f64::NEG_INFINITY;
        for (q, _) in &mut b {
            q[k] += shift_t;
            while q[k] < last {
                q[k] += p;
            }
            last = q[k];
            q[s] += shift_s;
        }
        let sb = sb + shift_s;
        let (lo, hi) = (sa.min(sb), sa.max(sb));
        // each loop as a chain a period long, its first point again at the end
        let closed = |pts: &[(Vec2, Vec3)]| {
            let mut c = pts.to_vec();
            let (mut q, x) = c[0];
            q[k] += p;
            c.push((q, x));
            c
        };
        let (a, b) = (closed(&a), closed(&b));
        let ext = hi - lo;
        let shape = if k == 0 {
            Shape {
                surf,
                u: t0,
                v: (lo, hi),
                round: false,
            }
        } else {
            Shape {
                surf,
                u: lo,
                v: (t0, t0 + p),
                round: true,
            }
        };
        // a cell `along` t by `across` s
        let cell = |along: f64, across: f64| {
            if k == 0 {
                shape.cell(along, across)
            } else {
                shape.cell(across, along)
            }
        };
        let (gap_a, gap_b) = (spacing(&a, k), spacing(&b, k));
        // across a round, at least as many lines as it turns in sixteenths,
        // or as the absolute tolerance needs if fewer (see [`ROUND_STEPS`])
        let at: Vec<f64> = (0..4).map(|i| t0 + p * i as f64 / 4.0).collect();
        let size = if k == 0 { [p, ext] } else { [ext, p] };
        let round = round_steps(surf, s, lo, hi, &at, size);
        let round = (1..round)
            .find(|&n| cell(0.0, ext / n as f64) <= self.abs_tol)
            .unwrap_or(round);
        // points per line (a multiple of A's) and the lines' s, for the
        // fewest triangles
        let mut best = None;
        let mut fewest = usize::MAX;
        let mut m = a.len() - 1;
        while m <= MAX_TRIANGLES_PER_FACE && 2 * m < fewest {
            let c = p / m as f64;
            let step = self.widest(ext, |w| cell(c, w)).min(ext / round as f64);
            if step > 0.0 {
                let width = |gap: f64| self.strip(step, |w| cell(c.max(gap), w));
                let (first, last) = if above {
                    (width(gap_a), width(gap_b))
                } else {
                    (width(gap_b), width(gap_a))
                };
                let pos = grid_lines(lo, hi, step, first, last);
                let tris = a.len() + b.len() + 2 * m * (pos.len() - 2);
                if tris < fewest {
                    fewest = tris;
                    best = Some((m, pos));
                }
            }
            m += a.len() - 1;
        }
        let (m, mut pos) = best.filter(|_| fewest <= MAX_TRIANGLES_PER_FACE)?;
        if !above {
            pos.reverse();
        }
        let n = pos.len() - 1;
        let (mut uv, mut xyz) = (vec![], vec![]);
        // each line from A to B: its points' indices, the first one again a
        // period on
        let mut lines: Vec<Vec<usize>> = vec![];
        for (i, &sv) in pos.iter().enumerate() {
            let pts: Vec<(Vec2, Vec3)> = if i == 0 {
                a.clone()
            } else if i == n {
                b.clone()
            } else {
                (0..=m)
                    .map(|j| {
                        let mut q = [0.0; 2];
                        q[k] = t0 + p * j as f64 / m as f64;
                        q[s] = sv;
                        (q, surf.eval(q[0], q[1]))
                    })
                    .collect()
            };
            let start = uv.len();
            for (j, &(q, x)) in pts.iter().enumerate() {
                uv.push(q);
                // the copy a period on is the same point
                xyz.push(if j + 1 == pts.len() { pts[0].1 } else { x });
            }
            lines.push((start..uv.len()).collect());
        }
        let mut boundary = HashSet::new();
        let mut edge = |x: usize, y: usize| {
            boundary.insert((x.min(y), x.max(y)));
        };
        for l in [&lines[0], &lines[n]] {
            for w in l.windows(2) {
                edge(w[0], w[1]);
            }
        }
        let mut tris = vec![];
        for w in lines.windows(2) {
            let (lower, upper) = if above {
                (&w[0], &w[1])
            } else {
                (&w[1], &w[0])
            };
            edge(lower[0], upper[0]);
            edge(lower[lower.len() - 1], upper[upper.len() - 1]);
            ladder(lower, upper, |i| uv[i][k], &mut tris);
        }
        if k == 1 {
            // t runs along v: the ladders' (t, s) is uv mirrored
            for t in &mut tris {
                t.swap(1, 2);
            }
        }
        Some((uv, xyz, tris, boundary))
    }

    /// One loop round a uv rectangle whose sides are parameter lines, the
    /// face inside it: an inner grid, and between each side and the grid's
    /// outer row or column a ladder of triangles; the corners join the
    /// grid's corners. At least two steps each way, so the grid has a
    /// point. The grid's columns and rows are even multiples or divisors
    /// of the steps of the sides along them, except for a narrowed first or
    /// last one.
    fn rect_grid(
        &self,
        surf: &Surface,
        uv: &[Vec2],
        xyz: &[Vec3],
        flip: bool,
        eps: [f64; 2],
    ) -> Option<Start> {
        let a = area(uv);
        // the face lies left of its loop: inside it, or round it (a hole)
        if (if flip { -a } else { a }) <= 0.0 {
            return None;
        }
        let mut ring: Vec<(Vec2, Vec3)> = uv.iter().copied().zip(xyz.iter().copied()).collect();
        if a < 0.0 {
            ring.reverse();
        }
        let (v0, v1) = range(uv, 1);
        let h = v1 - v0;
        let n = ring.len();
        let on = |i: usize, v: f64| (ring[i % n].0[1] - v).abs() <= eps[1];
        // the bottom side: the points on v0 from where they start, counter-
        // clockwise; then the right side up to the top's points, the top,
        // and the left side down to the start
        let start = (0..n).find(|&i| on(i, v0) && !on(i + n - 1, v0))?;
        ring.rotate_left(start);
        let on = |i: usize, v: f64| (ring[i % n].0[1] - v).abs() <= eps[1];
        let br = (0..n).take_while(|&i| on(i, v0)).last()?;
        let tr = (br + 1..n).find(|&i| on(i, v1))?;
        let tl = (tr..n).take_while(|&i| on(i, v1)).last()?;
        if !(0 < br && br < tr && tr < tl) || h <= eps[1] {
            return None;
        }
        // the sides as chains of indices: bottom and top along u, left and
        // right along v
        let bottom: Vec<usize> = (0..=br).collect();
        let right: Vec<usize> = (br..=tr).collect();
        let top: Vec<usize> = (tr..=tl).rev().collect();
        let left: Vec<usize> = std::iter::once(0).chain((tl..n).rev()).collect();
        let rises =
            |ids: &[usize], k: usize| ids.windows(2).all(|p| ring[p[1]].0[k] > ring[p[0]].0[k]);
        if !(rises(&bottom, 0) && rises(&right, 1) && rises(&left, 1))
            || top.windows(2).any(|p| ring[p[1]].0[0] <= ring[p[0]].0[0])
            || (tl + 1..n).any(|i| on(i, v0) || on(i, v1))
        {
            return None;
        }
        // a side along v is a parameter line, or a cut across the face
        // (where a handle's bend meets its straight part): the grid's
        // columns stay short of it, and its ladder takes its spread in u
        let extent = |ids: &[usize]| {
            ids.iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &i| {
                    (lo.min(ring[i].0[0]), hi.max(ring[i].0[0]))
                })
        };
        let ((l_lo, l_hi), (r_lo, r_hi)) = (extent(&left), extent(&right));
        let (spread_l, spread_r) = (l_hi - l_lo, r_hi - r_lo);
        let (cut_l, cut_r) = (spread_l > eps[0], spread_r > eps[0]);
        let (lo, hi) = range(uv, 0);
        let (u0, u1) = (if cut_l { l_hi } else { lo }, if cut_r { r_lo } else { hi });
        let w = u1 - u0;
        if w <= eps[0] {
            return None;
        }
        // a few tolerances wide along the ring, the ladders fan a tube
        // arc's points to an inner point beside it: triangles standing in
        // the tube's cross-section (on a 3 mm round 1.34 times the area at
        // one tolerance, 1.02 at five, 1.002 at ten)
        // (along the ring, not straight across: a face round the whole
        // ring has the same points at both ends)
        let wide = |v: f64| {
            let d = 1e-3 * w;
            w * length(sub(surf.eval(u0 + d, v), surf.eval(u0, v))) / d
        };
        if [v0, (v0 + v1) / 2.0, v1]
            .iter()
            .any(|&v| wide(v) < NARROW_TOLS * self.tol)
        {
            return None;
        }
        // a cut only within half the face's width (a cut slanting across
        // most of the face makes its ladder long slivers, which folded: a
        // handle part's face came out 7 to 12 % larger than the surface;
        // spreading over 0.8 to 0.99 of it, 0.6 to 1.4 %), and on a
        // face as wide across the tube (on a strip a tolerance or two
        // across, the tolerance holds triangles standing up to 45 degrees
        // off it: an edge banding's rounded strips came out up to 50 %
        // larger, a strip 4 micrometres across 12 times)
        let across = |u: f64| {
            (0..8)
                .map(|k| {
                    let v = |k: usize| v0 + h * k as f64 / 8.0;
                    length(sub(surf.eval(u, v(k + 1)), surf.eval(u, v(k))))
                })
                .sum::<f64>()
        };
        if (cut_l || cut_r)
            && (spread_l.max(spread_r) > w / 2.0
                || [u0, (u0 + u1) / 2.0, u1]
                    .iter()
                    .any(|&u| across(u) < NARROW_TOLS * self.tol))
        {
            return None;
        }
        let gap = |ids: &[usize], k: usize| {
            let pts: Vec<(Vec2, Vec3)> = ids.iter().map(|&i| ring[i]).collect();
            spacing(&pts, k)
        };
        let (gap_b, gap_r, gap_t, gap_l) =
            (gap(&bottom, 0), gap(&right, 1), gap(&top, 0), gap(&left, 1));
        let shape = Shape {
            surf,
            u: u0,
            v: (v0, v1),
            round: false,
        };
        // a strip that one step across keeps within the tolerance (an edge
        // banding's round at a large body's tolerance): bottom and top
        // joined directly, as `band_grid` joins its loops. A row forced
        // between them stood on the surface at the grid's columns, between
        // the sides' points, where their chords sag up to the tolerance:
        // triangles a tolerance high on a strip a fraction of that wide
        // (a strip 0.04 tolerances across came out 26 times its area).
        // Narrower than [`FROZEN_TOLS`] across, refinement leaves the
        // ladder as it is: what it finds there is mostly the sides' own sag
        // (the long sides' chords, sampled to the tolerance), which no
        // point inside removes, and the points it adds halfway across and
        // a quarter in stand on the surface where the sides' chords have
        // sagged away from it: tents and folds (edge bands' quarter rounds
        // at 2 mm came out up to 18 % larger than their surface). The ladder
        // alone kept the probe's round within 1.04 tolerances, but not every
        // strip: up to 1.56 in the comparison, and a strip five tolerances
        // across on a 0.5 mm tube 1.6; refinement measures such a start once
        // and reports it (see `unrefined_faces`)
        // a round across the strip (on a torus: as many steps as it turns
        // in sixteenths, or as the absolute tolerance needs if fewer, see
        // [`ROUND_STEPS`]): rows at the long sides' points, frozen (see
        // `side_rows_start`)
        let round = round_steps(surf, 1, v0, v1, &[u0, (u0 + u1) / 2.0, u1], [w, h]);
        let round = (1..round)
            .find(|&n| shape.step(0.0, h / n as f64) <= self.abs_tol)
            .unwrap_or(round);
        let side_rows = round > 1 && bottom.len() >= 3 && top.len() >= 3 && !(cut_l || cut_r);
        let one_step = shape.step(0.0, h) <= self.tol;
        if one_step && side_rows {
            let (sides, span) = ((&bottom, &top, &left, &right), (v0, h));
            return side_rows_start(
                surf, ring, sides.0, sides.1, sides.2, sides.3, span, round, eps[0],
            );
        }
        let steps = [w, h].map(|x| 1e-6 * x.abs().max(1e-12));
        let facing = |t: [usize; 3]| faces_surface(surf, t.map(|i| ring[i]), steps);
        if one_step && let Some(tris) = across_one_step(&ring, &bottom, &top, &left, &right, facing)
        {
            let mut boundary = HashSet::new();
            for i in 0..n {
                let j = (i + 1) % n;
                boundary.insert((i.min(j), i.max(j)));
            }
            if [u0, (u0 + u1) / 2.0, u1]
                .iter()
                .any(|&u| across(u) < FROZEN_TOLS * self.tol)
            {
                for t in &tris {
                    for k in 0..3 {
                        let (a, b) = (t[k], t[(k + 1) % 3]);
                        boundary.insert((a.min(b), a.max(b)));
                    }
                }
            }
            let (uv, xyz) = ring.into_iter().unzip();
            return Some((uv, xyz, tris, boundary));
        }
        // at least two steps: the inner grid has a point
        let two = |mut l: Vec<f64>| {
            if l.len() == 2 {
                l.insert(1, (l[0] + l[1]) / 2.0);
            }
            l
        };
        // rows aligned with a side along v that is a parameter line, and
        // columns with the bottom where it runs between two such sides
        let steps_v = match (cut_l, cut_r) {
            (false, _) => left.len() - 1,
            (true, false) => right.len() - 1,
            (true, true) => 0,
        };
        let steps_u = if cut_l || cut_r { 0 } else { bottom.len() - 1 };
        // the strip next to a cut: its triangles reach across the cut's
        // spread too (a quarter step where that leaves no room)
        let next_to = |width: f64, spread: f64| {
            if spread > 0.0 {
                (width - spread).max(width / 4.0)
            } else {
                width
            }
        };
        let (spread_l, spread_r) = (
            if cut_l { spread_l } else { 0.0 },
            if cut_r { spread_r } else { 0.0 },
        );
        let mut best = None;
        let mut fewest = usize::MAX;
        let mut nv = snap(2, steps_v);
        while nv <= MAX_TRIANGLES_PER_FACE && 4 * nv < fewest {
            let hv = h / nv as f64;
            let most = self.widest(w, |a| shape.cell(a, hv));
            if most > 0.0 {
                let nu = snap(((w / most - 1e-9).ceil() as usize).max(2), steps_u);
                let hu = w / nu as f64;
                let cw = |gap: f64| self.strip(hu, |a| shape.cell(a, hv.max(gap)));
                let rw = |gap: f64| self.strip(hv, |b| shape.cell(hu.max(gap), b));
                let (first, last) = (next_to(cw(gap_l), spread_l), next_to(cw(gap_r), spread_r));
                let cols = two(grid_lines(u0, u1, hu, first, last));
                let rows = two(grid_lines(v0, v1, hv, rw(gap_b), rw(gap_t)));
                let tris = 2 * (cols.len() - 1) * (rows.len() - 1);
                if tris < fewest {
                    fewest = tris;
                    best = Some((cols, rows));
                }
            }
            nv = snap(nv + 1, steps_v);
        }
        let (cols, rows) = best.filter(|_| fewest <= MAX_TRIANGLES_PER_FACE)?;
        // rows at the long sides' points also where the tolerance asks for
        // as many rows as the round or more, on a strip narrower than
        // [`SIDE_ROWS_TOLS`] across whose rows keep the tolerance along u at
        // either side's points: rows at the grid's columns, between the
        // sides' points, were tented by refinement where the sides' chords
        // sag (a 3 mm round along a 0.4 m half ring at 0.5 mm came out 1.05
        // times its area)
        let fit = |rows: usize| {
            [u0, (u0 + u1) / 2.0, u1]
                .iter()
                .all(|&u| across(u) < SIDE_ROWS_TOLS * self.tol)
                && (1..rows).all(|j| {
                    let v = v0 + h * j as f64 / rows as f64;
                    [&bottom, &top].iter().any(|side| {
                        side.windows(2).all(|p| {
                            let (a, b) = (ring[p[0]].0[0], ring[p[1]].0[0]);
                            let chord = mul(add(surf.eval(a, v), surf.eval(b, v)), 0.5);
                            length(sub(surf.eval((a + b) / 2.0, v), chord)) <= self.tol
                        })
                    })
                })
        };
        let nv = rows.len() - 1;
        if side_rows && (nv < round || fit(nv)) {
            let span = (v0, h);
            return side_rows_start(
                surf,
                ring,
                &bottom,
                &top,
                &left,
                &right,
                span,
                round.max(nv),
                eps[0],
            );
        }
        let (nu, nv) = (cols.len() - 1, rows.len() - 1);
        let (mut uv, mut xyz): (Vec<Vec2>, Vec<Vec3>) = ring.into_iter().unzip();
        let mut boundary = HashSet::new();
        for i in 0..n {
            let j = (i + 1) % n;
            boundary.insert((i.min(j), i.max(j)));
        }
        // inner point (i, j), 1 <= i < nu, 1 <= j < nv
        let id = |i: usize, j: usize| n + (j - 1) * (nu - 1) + (i - 1);
        for &v in &rows[1..nv] {
            for &u in &cols[1..nu] {
                uv.push([u, v]);
                xyz.push(surf.eval(u, v));
            }
        }
        let row = |j: usize| -> Vec<usize> { (1..nu).map(|i| id(i, j)).collect() };
        let column = |i: usize| -> Vec<usize> { (1..nv).map(|j| id(i, j)).collect() };
        let mut tris = vec![];
        ladder(&bottom, &row(1), |i| uv[i][0], &mut tris);
        ladder(&row(nv - 1), &top, |i| uv[i][0], &mut tris);
        // along v the ladders' (t, s) is uv mirrored
        let mirrored = tris.len();
        ladder(&left, &column(1), |i| uv[i][1], &mut tris);
        ladder(&column(nu - 1), &right, |i| uv[i][1], &mut tris);
        for t in &mut tris[mirrored..] {
            t.swap(1, 2);
        }
        for j in 1..nv - 1 {
            for i in 1..nu - 1 {
                tris.push([id(i, j), id(i + 1, j), id(i + 1, j + 1)]);
                tris.push([id(i, j), id(i + 1, j + 1), id(i, j + 1)]);
            }
        }
        Some((uv, xyz, tris, boundary))
    }

    /// The width of a strip next to a loop, at most `step`: the widest
    /// within the tolerance by `dev`. Where none is (the loop's own chords
    /// deviate the whole tolerance, and no strip beside them can do
    /// better), a quarter step.
    fn strip(&self, step: f64, dev: impl Fn(f64) -> f64) -> f64 {
        match self.widest(step, dev) {
            w if w > 0.0 => w,
            _ => step / 4.0,
        }
    }

    /// The widest step, at most `most`, whose cells deviate at most the
    /// tolerance by `dev`; 0 where none does.
    fn widest(&self, most: f64, dev: impl Fn(f64) -> f64) -> f64 {
        let tol = self.tol;
        if dev(most) <= tol {
            return most;
        }
        let (mut lo, mut hi) = (0.0, most);
        for _ in 0..WIDEST_BISECTIONS {
            let mid = (lo + hi) / 2.0;
            if dev(mid) <= tol {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Splits the start's edges at their uv midpoints until the surface there
    /// lies within the tolerance of them, `force` rounds splitting every
    /// edge. A `grid` start (a torus face's grid) is only split; any other
    /// is flipped towards Delaunay before the first round and after each.
    fn refine(&mut self, surf: &Surface, start: Start, force: usize, grid: bool) -> Vec<Tri> {
        let (mut uv, mut xyz, tris, boundary) = start;
        let boundary = &boundary;
        let tol = self.tol;
        // how far the given points lie off the surface (boundary points of a
        // spline that only approximates the face): no refinement removes that
        let mut off: Vec<f64> = uv
            .iter()
            .zip(&xyz)
            .map(|(q, &p)| length(sub(surf.eval(q[0], q[1]), p)))
            .collect();
        // poles (cone apex, sphere pole): moving along u leaves the point
        let extent = |k: usize, pts: &[Vec2]| {
            let (lo, hi) = pts
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
                    (lo.min(q[k]), hi.max(q[k]))
                });
            hi - lo
        };
        let pole = on_pole(surf, &uv, &xyz);
        // the surface's own metric where uv may be stretched. A cone or
        // cylinder face is squashed along its axis tenfold, and a face longer
        // than round further, until it is ten times wider round than long:
        // an edge there deviates by how far it turns round the axis, not by
        // its length. In plain uv the Delaunay triangles joined points far
        // apart round the axis (a long rod's rows across it, a short wide
        // face's points either side of a notch), and refinement went round
        // until the stall rule stopped it. (Squashing only to ten to one
        // left a face already wider than that in plain uv, and it stalled.)
        let squash = match surf {
            Surface::Cone(_) => Some(0.1 * (extent(0, &uv) / extent(1, &uv)).min(1.0)),
            _ => None,
        };
        let stretched = stretched(surf) || squash.is_some();
        let h = [1e-6 * extent(0, &uv), 1e-6 * extent(1, &uv)];
        let measure = |q: Vec2| match squash {
            Some(s) => [1.0, 0.0, s * s],
            None => surface_metric(surf, q, h),
        };
        let mut metric: Vec<[f64; 3]> = if stretched {
            uv.iter().map(|&q| measure(q)).collect()
        } else {
            vec![]
        };
        let (mut tris, mut delaunay) = if !grid {
            delaunay_flips(&uv, stretched.then_some(&metric[..]), tris, boundary)
        } else {
            (tris, true)
        };
        // an edge's uv midpoint, the surface there, and how far the surface
        // lies off the edge
        let deviation = |uv: &[Vec2], xyz: &[Vec3], off: &[f64], x: usize, y: usize| {
            let muv = [(uv[x][0] + uv[y][0]) / 2.0, (uv[x][1] + uv[y][1]) / 2.0];
            let p = surf.eval(muv[0], muv[1]);
            let chord = mul(add(xyz[x], xyz[y]), 0.5);
            // an edge from a pole runs along the meridian of its other
            // end; the uv midpoint would measure a spiral instead
            let test = match (pole.get(x) == Some(&true), pole.get(y) == Some(&true)) {
                (true, true) => chord,
                (true, false) => surf.eval(uv[y][0], muv[1]),
                (false, true) => surf.eval(uv[x][0], muv[1]),
                (false, false) => p,
            };
            // the distance from the segment, not from its midpoint: where
            // the parameter runs unevenly along the edge, the uv midpoint
            // lies to one side along the surface, an offset that only
            // shrinks with the edge length (not with its square, as the
            // deviation does)
            (
                muv,
                p,
                seg_dist(test, xyz[x], xyz[y]) - (off[x] + off[y]) / 2.0,
            )
        };
        // a start whose every edge is kept (a narrow strip one step
        // across, or a round's rows on one, see `rect_grid`) is measured
        // once: its edges inside the face, as refinement would, and its
        // triangles at their uv centres (the surface there from the
        // triangle's plane), where a triangle between two long chords can
        // lie further off than any of its edges' midpoints
        let edges = |t: &[usize; 3]| [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])];
        let key = |(x, y): (usize, usize)| (x.min(y), x.max(y));
        if tris
            .iter()
            .all(|t| edges(t).iter().all(|&e| boundary.contains(&key(e))))
        {
            let mut uses: HashMap<(usize, usize), usize> = HashMap::new();
            for e in tris.iter().flat_map(edges) {
                *uses.entry(key(e)).or_default() += 1;
            }
            let inside = |t: &[usize; 3]| {
                let q = [0, 1].map(|k| (uv[t[0]][k] + uv[t[1]][k] + uv[t[2]][k]) / 3.0);
                let n = normalize(cross(sub(xyz[t[1]], xyz[t[0]]), sub(xyz[t[2]], xyz[t[0]])));
                dot(sub(surf.eval(q[0], q[1]), xyz[t[0]]), n).abs()
                    - (off[t[0]] + off[t[1]] + off[t[2]]) / 3.0
            };
            let over = uses
                .iter()
                .any(|(&(x, y), &n)| n == 2 && deviation(&uv, &xyz, &off, x, y).2 > tol)
                || tris.iter().any(|t| inside(t) > tol);
            self.unrefined_faces += usize::from(over);
        }
        // a sphere's or a torus's face started from its boundary (a rounded
        // box's corner, a round cut obliquely) is split also where an edge
        // further off than the absolute tolerance turns the surface's
        // normal more than a [`ROUND_STEPS_INSIDE`]th of a turn: at a large
        // body's tolerance a 3 mm corner ball came out a few flat triangles
        let rounded = !grid && matches!(surf, Surface::Sphere(_) | Surface::Torus(_));
        let min_cos = (std::f64::consts::TAU / ROUND_STEPS_INSIDE).cos();
        // the normal at a point, next to a pole towards `to`
        let normal_at = |uv: &[Vec2], x: usize, to: usize| {
            let q = if pole.get(x) == Some(&true) {
                [0, 1].map(|k| uv[x][k] + 1e-3 * (uv[to][k] - uv[x][k]))
            } else {
                uv[x]
            };
            normalize(surface_normal(surf, q, h))
        };
        let turns = |uv: &[Vec2], x: usize, y: usize| {
            let (a, b) = (normal_at(uv, x, y), normal_at(uv, y, x));
            a != ZERO && b != ZERO && dot(a, b) < min_cos
        };
        let mut done = false;
        let (mut limited, mut stalled) = (false, false);
        // the largest deviation found in each round
        let mut worst: Vec<f64> = vec![];
        for it in 0..MAX_REFINE_ROUNDS {
            let mut split: HashMap<(usize, usize), usize> = HashMap::new();
            let mut round_worst: f64 = 0.0;
            for &[a, b, c] in &tris {
                for (x, y) in [(a, b), (b, c), (c, a)] {
                    let key = (x.min(y), x.max(y));
                    if split.contains_key(&key) || boundary.contains(&key) {
                        continue;
                    }
                    let (muv, p, dev) = deviation(&uv, &xyz, &off, x, y);
                    if dev > tol {
                        round_worst = round_worst.max(dev);
                    }
                    if it < force || dev > tol || rounded && dev > self.abs_tol && turns(&uv, x, y)
                    {
                        split.insert(key, uv.len());
                        uv.push(muv);
                        xyz.push(p);
                        off.push(0.0);
                        if stretched {
                            metric.push(measure(muv));
                        }
                    }
                }
            }
            if split.is_empty() {
                done = true;
                break;
            }
            if tris.len() > MAX_TRIANGLES_PER_FACE {
                limited = true;
                break;
            }
            worst.push(round_worst);
            if it >= force + STALL_ROUNDS && round_worst > 0.5 * worst[it - STALL_ROUNDS] {
                stalled = true;
                break;
            }
            let new: Vec<[usize; 3]> = tris.iter().flat_map(|&t| split_tri(t, &split)).collect();
            // a grid start is only split: flipped towards Delaunay, its
            // cells joined points further apart than a cell, which split in
            // turn (one edge over the tolerance grew a face fivefold)
            if !grid {
                let flipped = delaunay_flips(&uv, stretched.then_some(&metric[..]), new, boundary);
                tris = flipped.0;
                delaunay &= flipped.1;
            } else {
                tris = new;
            }
        }
        if !done {
            self.capped_faces += 1;
            self.limited_faces += usize::from(limited);
            self.stalled_faces += usize::from(stalled);
            self.rounds_faces += usize::from(!limited && !stalled);
        }
        self.unflipped_faces += usize::from(!delaunay);
        // the triangles run counter-clockwise in uv, as the surface's
        // normal Su x Sv does; on a torus also against the normal where
        // the triangle lies (a strip whose sides' chords sag past the
        // tube's centre line has triangles beyond it that face the round
        // at their uv centre). Grid or not: refinement puts its points on
        // the surface between frozen boundary chords, which on a face
        // narrower than they sag stand outside them
        let turned = |t: &[usize; 3]| {
            let n = cross(sub(xyz[t[1]], xyz[t[0]]), sub(xyz[t[2]], xyz[t[0]]));
            facing(surf, t.map(|i| (uv[i], xyz[i])), h) < 0.0
                || matches!(surf, Surface::Torus(_)) && {
                    let c = mul(add(add(xyz[t[0]], xyz[t[1]]), xyz[t[2]]), 1.0 / 3.0);
                    dot(n, surface_normal(surf, surf.inverse(c), h)) < 0.0
                }
        };
        // triangles without width (three points on a line in space: a
        // pole's two corners, a point put on a boundary chord's line), which
        // a viewer draws as nothing and whose normals are noise
        let (lo, hi) = xyz
            .iter()
            .fold(([f64::MAX; 3], [f64::MIN; 3]), |(lo, hi), p| {
                (
                    [0, 1, 2].map(|k| lo[k].min(p[k])),
                    [0, 1, 2].map(|k| hi[k].max(p[k])),
                )
            });
        let thin = 1e-9 * length(sub(hi, lo));
        tris.retain(|t| {
            let [a, b, c] = t.map(|i| xyz[i]);
            let long = length(sub(b, a))
                .max(length(sub(c, b)))
                .max(length(sub(a, c)));
            length(cross(sub(b, a), sub(c, a))) > thin * long
        });
        // counted where two of them sharing an edge fold by more than a
        // right angle; a turned triangle beside ones turned alike is not seen
        self.turned_faces += usize::from(tris.iter().any(turned) && folds(&tris, &xyz));
        // given points off their parameters: how far the output lies off
        let far = |t: &[usize; 3]| {
            let [a, b, c] = t.map(|i| xyz[i]);
            let mid = |p: Vec3, q: Vec3| mul(add(p, q), 0.5);
            let centre = mul(add(add(a, b), c), 1.0 / 3.0);
            [centre, mid(a, b), mid(b, c), mid(c, a)]
                .into_iter()
                .any(|p| surf.distance(p).is_some_and(|d| d > tol))
        };
        self.off_surface_faces += usize::from(off.iter().any(|&o| o > tol) && tris.iter().any(far));
        tris.iter().map(|t| t.map(|i| xyz[i])).collect()
    }

    // -- fallbacks ---------------------------------------------------------------
    fn fallback(&mut self, face: &Face, loops: &[Vec<Vec3>]) -> Result<Vec<Tri>, Failed> {
        if face.loops.len() == 1 && matches!(face.loops[0].len(), 3 | 4) {
            let sides: Vec<Vec<Vec3>> = face.loops[0]
                .iter()
                .map(|(edge, rev)| {
                    let mut seg = self.edge_points(edge);
                    if *rev {
                        seg.reverse();
                    }
                    seg
                })
                .collect();
            return Ok(coons(sides));
        }
        Ok(self.fallback_loops(loops))
    }

    fn fallback_loops(&mut self, loops: &[Vec<Vec3>]) -> Vec<Tri> {
        if loops.is_empty() {
            return vec![];
        }
        let mut loops: Vec<&Vec<Vec3>> = loops.iter().collect();
        loops.sort_by(|a, b| length(newell_normal(b)).total_cmp(&length(newell_normal(a))));
        let n = normalize(newell_normal(loops[0]));
        if n == ZERO {
            return vec![];
        }
        let u = normalize(cross(
            n,
            if n[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            },
        ));
        let v = cross(n, u);
        let proj =
            |l: &[Vec3]| -> Vec<Vec2> { l.iter().map(|&p| [dot(p, u), dot(p, v)]).collect() };
        let mut outer = proj(loops[0]);
        let mut xyz_all = loops[0].clone();
        if area(&outer) > 0.0 {
            // counter-clockwise already
        } else {
            outer.reverse();
            xyz_all.reverse();
        }
        let mut holes = vec![];
        for l in &loops[1..] {
            let (mut p2, mut p3) = (proj(l), (*l).clone());
            if area(&p2) > 0.0 {
                p2.reverse();
                p3.reverse();
            }
            holes.push(p2);
            xyz_all.extend(p3);
        }
        let (_, tri) = triangulate_2d(&outer, &holes);
        if tri.degraded {
            self.degraded_faces += 1;
        }
        if tri.left_out > 0 {
            self.left_out_faces += 1;
        }
        tri.tris.iter().map(|t| t.map(|i| xyz_all[i])).collect()
    }
}

// -- helpers --------------------------------------------------------------------

/// The parameters strictly between `a` and `b` where the ellipse `c`, run
/// as c(sign * t) (see [`Tessellator::edge_param_fn`]), reaches furthest
/// along an axis (each once, sorted). None for other curves. (Telling the
/// sign from the curve at the range's middle failed where the range is
/// symmetric about 0: both signs give the same point there.)
fn extremes(c: &Curve, sign: f64, a: f64, b: f64) -> Vec<f64> {
    let Curve::Ellipse { major, minor, .. } = c else {
        return vec![];
    };
    let (lo, hi) = (a.min(b), a.max(b));
    // the parameters come from the file unchecked. Not finite, or so large
    // that adding a turn no longer moves them (from 2^56, about 7.2e16,
    // the search below never ended): none. Below 1e15 a parameter's last place is
    // under 0.125, so every turn moves it. The extremes repeat every turn:
    // those of the first are all an arc needs (a range of a million turns
    // added 800,000 points to one edge)
    if !(lo.abs() < 1e15 && hi.abs() < 1e15) {
        return vec![];
    }
    let hi = hi.min(lo + std::f64::consts::TAU);
    let margin = 1e-6 * (hi - lo);
    let mut out = vec![];
    for k in 0..3 {
        if major[k].hypot(minor[k]) <= 1e-9 * (length(*major) + length(*minor)) {
            continue;
        }
        let first = minor[k].atan2(major[k]);
        for half in 0..2 {
            let t = sign * (first + std::f64::consts::PI * half as f64);
            let mut t = t + ((lo - t) / std::f64::consts::TAU).ceil() * std::f64::consts::TAU;
            while t < hi - margin {
                if t > lo + margin {
                    out.push(t);
                }
                t += std::f64::consts::TAU;
            }
        }
    }
    out.sort_by(f64::total_cmp);
    out.dedup_by(|x, y| (*x - *y).abs() <= margin);
    out
}

/// The box a curve's own data spans, a little widened: a spline's control
/// points (which hold the curve where its weights are positive), an
/// ellipse's centre plus and minus its axes. A line has none (everything).
fn reach(c: &Curve) -> (Vec3, Vec3) {
    let (lo, hi) = match c {
        Curve::Straight { .. } => return ([f64::NEG_INFINITY; 3], [f64::INFINITY; 3]),
        Curve::Ellipse {
            center,
            major,
            minor,
        } => {
            let r = [0, 1, 2].map(|k| major[k].hypot(minor[k]));
            (
                [0, 1, 2].map(|k| center[k] - r[k]),
                [0, 1, 2].map(|k| center[k] + r[k]),
            )
        }
        Curve::Spline(bs) => bs.ctrl.iter().fold(
            ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
            |(lo, hi), p| {
                (
                    [0, 1, 2].map(|k| lo[k].min(p[k])),
                    [0, 1, 2].map(|k| hi[k].max(p[k])),
                )
            },
        ),
    };
    let pad = 1e-9 + 1e-6 * length(sub(hi, lo));
    (lo.map(|x| x - pad), hi.map(|x| x + pad))
}

/// The uv rectangle a face without loops covers: a bounded surface's
/// domain, else one period in u by one period in v or pole to pole.
fn full_rect(surf: &Surface) -> Option<[f64; 4]> {
    if let Some(d) = surf.domain() {
        return Some(d);
    }
    let (pu, pv) = (surf.period_u(), surf.period_v());
    if pu == 0.0 {
        return None;
    }
    let (lo, hi) = if pv != 0.0 {
        (0.0, pv)
    } else {
        (surf.pole_v(false)?, surf.pole_v(true)?)
    };
    Some([0.0, pu, lo, hi])
}

/// Unit normals of the surface at the triangles' corners, Su x Sv or (when
/// `turned`) its opposite. Where the surface has none (a pole or apex) a
/// corner takes its triangle's other corners' normals, else the facet's;
/// so does a corner whose normal faces away from its triangle (a point the
/// inverse put on the wrong sheet).
fn surface_normals(surf: &Surface, tris: &[Tri], turned: bool) -> Vec<[Vec3; 3]> {
    let sign = if turned { -1.0 } else { 1.0 };
    let mut cache: HashMap<[u64; 3], Option<Vec3>> = HashMap::new();
    let mut at = |p: Vec3| -> Option<Vec3> {
        *cache.entry(p.map(f64::to_bits)).or_insert_with(|| {
            let [u, v] = surf.inverse(p);
            let (hu, hv) = (1e-6 * u.abs().max(1.0), 1e-6 * v.abs().max(1.0));
            let su = sub(surf.eval(u + hu, v), surf.eval(u - hu, v));
            let sv = sub(surf.eval(u, v + hv), surf.eval(u, v - hv));
            let n = cross(su, sv);
            let size = length(su) * length(sv);
            (size > 0.0 && length(n) > 1e-6 * size).then(|| mul(normalize(n), sign))
        })
    };
    tris.iter()
        .map(|t| {
            let facet = normalize(cross(sub(t[1], t[0]), sub(t[2], t[0])));
            let ns = t.map(|p| at(p).filter(|&n| dot(n, facet) > 0.0));
            let known: Vec<Vec3> = ns.iter().flatten().copied().collect();
            let fill = if known.is_empty() {
                facet
            } else {
                normalize(known.iter().fold(ZERO, |a, &n| add(a, n)))
            };
            ns.map(|n| n.unwrap_or(fill))
        })
        .collect()
}

/// The triangles run against the loops: the face lies left of its coedge
/// loops, so a triangle on a boundary edge a -> b has it in the same order.
fn against_loops(tris: &[Tri], loops: &[Vec<Vec3>]) -> bool {
    let key = |p: Vec3| p.map(f64::to_bits);
    let mut directed = HashSet::new();
    for t in tris {
        for k in 0..3 {
            directed.insert((key(t[k]), key(t[(k + 1) % 3])));
        }
    }
    let (mut with, mut against) = (0, 0);
    for l in loops {
        for k in 0..l.len() {
            let (a, b) = (key(l[k]), key(l[(k + 1) % l.len()]));
            with += usize::from(directed.contains(&(a, b)));
            against += usize::from(directed.contains(&(b, a)));
        }
    }
    against > with
}

fn project(c: &Curve, t0: f64, t1: f64, p: Vec3) -> f64 {
    let n = 64;
    let at = |i: usize| t0 + (t1 - t0) * i as f64 / n as f64;
    let mut best = 0;
    for i in 1..=n {
        if dist2(c.eval(at(i)), p) < dist2(c.eval(at(best)), p) {
            best = i;
        }
    }
    let (mut lo, mut hi) = (at(best.saturating_sub(1)), at((best + 1).min(n)));
    for _ in 0..40 {
        // golden-section refine
        let (m1, m2) = (lo + (hi - lo) * 0.382, lo + (hi - lo) * 0.618);
        if dist2(c.eval(m1), p) < dist2(c.eval(m2), p) {
            hi = m2;
        } else {
            lo = m1;
        }
    }
    (lo + hi) / 2.0
}

fn seg_dist(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    let t = if l2 == 0.0 {
        0.0
    } else {
        (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0)
    };
    length(sub(p, add(a, mul(ab, t))))
}

fn area(poly: &[Vec2]) -> f64 {
    let n = poly.len();
    (0..n)
        .map(|i| poly[i][0] * poly[(i + 1) % n][1] - poly[(i + 1) % n][0] * poly[i][1])
        .sum::<f64>()
        / 2.0
}

/// Whether two triangles sharing an edge fold by more than a right angle
/// (their normals point apart).
fn folds(tris: &[[usize; 3]], xyz: &[Vec3]) -> bool {
    let mut by_edge: HashMap<(usize, usize), Vec3> = HashMap::new();
    tris.iter().any(|t| {
        let n = cross(sub(xyz[t[1]], xyz[t[0]]), sub(xyz[t[2]], xyz[t[0]]));
        (0..3).any(|k| {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            match by_edge.insert((a.min(b), a.max(b)), n) {
                Some(m) => dot(m, n) < 0.0,
                None => false,
            }
        })
    })
}

/// Which of the points (uv on the surface, and xyz) lie on a pole: moving a
/// quarter period along u (a quarter of the points' u range where u is not
/// periodic) leaves them where they are, to [`POLE_DISTANCE`] of their size.
/// Both ways: a clamped spline domain ends at the face border too. Where u
/// is periodic the step does not shrink with the face: with a hundredth of
/// the face's u range a point up to about the tolerance off the axis of a
/// narrow lune counted.
fn on_pole(surf: &Surface, uv: &[Vec2], xyz: &[Vec3]) -> Vec<bool> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in xyz {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let size = length(sub(hi, lo));
    let (ulo, uhi) = uv
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), q| {
            (a.min(q[0]), b.max(q[0]))
        });
    let pu = surf.period_u();
    let du = if pu != 0.0 {
        pu / 4.0
    } else {
        (uhi - ulo) / 4.0
    };
    uv.iter()
        .zip(xyz)
        .map(|(&[u, v], &p)| {
            du > 0.0
                && size > 0.0
                && [du, -du]
                    .iter()
                    .all(|d| length(sub(surf.eval(u + d, v), p)) <= POLE_DISTANCE * size)
        })
        .collect()
}

/// A loop's points in the surface's uv domain, unwrapped across periodic
/// seams. A point on a pole (sphere pole, cone apex) has no u of its own:
/// it becomes a pole segment from its predecessor's u to its successor's,
/// so the loop neither seems to wrap nor crosses itself there.
fn map_loop(surf: &Surface, pts: &[Vec3]) -> Result<(Vec<Vec2>, Vec<Vec3>), Failed> {
    let (pu, pv) = (surf.period_u(), surf.period_v());
    let n = pts.len();
    let raw: Vec<Vec2> = pts.iter().map(|&p| surf.inverse(p)).collect();
    let pole = on_pole(surf, &raw, pts);
    let Some(first) = (0..n).find(|&k| !pole[k]) else {
        return Ok((unwrap(&raw, pu, pv)?, pts.to_vec()));
    };
    // start at a regular point; a pole takes its predecessor's u for now
    let order: Vec<usize> = (0..n).map(|i| (first + i) % n).collect();
    let mut seq: Vec<Vec2> = vec![];
    for &k in &order {
        let q = if pole[k] {
            [seq.last().map_or(raw[k][0], |l: &Vec2| l[0]), raw[k][1]]
        } else {
            raw[k]
        };
        seq.push(q);
    }
    let seq = unwrap(&seq, pu, pv)?;
    let (mut uv, mut xyz) = (vec![], vec![]);
    let mut after_pole = None;
    for (i, &k) in order.iter().enumerate() {
        if pole[k] {
            // the successor (after the last point: the first, a period on)
            let next = if i + 1 < n {
                seq[i + 1][0]
            } else {
                seq[0][0] + wrap_step(seq[i][0], seq[0][0], pu)?
            };
            for u in [seq[i][0], next] {
                uv.push([u, seq[i][1]]);
                xyz.push(pts[k]);
            }
            after_pole.get_or_insert(uv.len() - 1);
        } else {
            uv.push(seq[i]);
            xyz.push(pts[k]);
        }
    }
    // a loop through a pole never runs around the axis: its pole segment
    // goes the other way round instead
    if let (Some(j), true) = (after_pole, pu != 0.0) {
        let (first, last) = (uv[0][0], uv[uv.len() - 1][0]);
        // the closing step taken the short way: what the loop winds in total
        let net = wrap_step(last, first, pu)?;
        if net != 0.0 {
            for q in &mut uv[j..] {
                q[0] -= net;
            }
        }
    }
    Ok((uv, xyz))
}

/// Correction so a -> b is the short way round a periodic parameter.
fn wrap_step(a: f64, b: f64, period: f64) -> Result<f64, Failed> {
    if period == 0.0 {
        return Ok(0.0);
    }
    Ok(-round((b - a) / period)? * period)
}

fn unwrap(uv: &[Vec2], pu: f64, pv: f64) -> Result<Vec<Vec2>, Failed> {
    let mut out = vec![uv[0]];
    for &[mut u, mut v] in &uv[1..] {
        let [lu, lv] = out[out.len() - 1];
        if pu != 0.0 {
            u += round((lu - u) / pu)? * pu;
        }
        if pv != 0.0 {
            v += round((lv - v) / pv)? * pv;
        }
        out.push([u, v]);
    }
    Ok(out)
}

/// Where to cut a seam-wrapping loop open: at a vertex whose neighbours
/// both differ from it in u, so the seam cut never runs along the loop's own
/// u-constant pieces (that would retrace them). With a `gap` (mod `p`) free
/// of holes, at such a vertex inside it, nearest its middle: a cut through
/// a hole leaves the hole half outside the band. Nor along the u-constant
/// pieces of the `other` loop of a band, cut at the same u.
fn cut_u(uv: &[Vec2], gap: Option<(f64, f64)>, p: f64, other: &[Vec2]) -> f64 {
    let n = uv.len();
    let step = |k: usize| (uv[k][0] - uv[(k + n - 1) % n][0]).abs();
    let m = other.len();
    let along_other = |u: f64| {
        (0..m).any(|j| {
            let (a, b) = (other[j][0], other[(j + 1) % m][0]);
            let same = |x: f64| {
                ((x - u) / p)
                    .fract()
                    .abs()
                    .min(1.0 - ((x - u) / p).fract().abs())
            };
            (a - b).abs() <= 1e-9 * p && same(a) <= 1e-9
        })
    };
    let min_step = |k: usize| {
        if along_other(uv[k][0]) {
            0.0
        } else {
            step(k).min(step((k + 1) % n))
        }
    };
    let mut best = 0;
    let mut best_gap = -1.0;
    for k in 0..n {
        let gap = min_step(k);
        if gap > best_gap {
            (best, best_gap) = (k, gap);
        }
    }
    if let Some((lo, hi)) = gap {
        let at = |k: usize| lo + (uv[k][0] - lo).rem_euclid(p);
        let inside: Vec<usize> = (0..n).filter(|&k| at(k) > lo && at(k) < hi).collect();
        let widest = inside.iter().map(|&k| min_step(k)).fold(0.0, f64::max);
        let centre = (lo + hi) / 2.0;
        if let Some(k) = inside
            .into_iter()
            .filter(|&k| min_step(k) >= 0.5 * widest && widest > 0.0)
            .min_by(|&a, &b| (at(a) - centre).abs().total_cmp(&(at(b) - centre).abs()))
        {
            best = k;
        }
    }
    uv[best][0]
}

/// The extent of a polyline in u (k = 0) or v (k = 1).
fn range(pts: &[Vec2], k: usize) -> (f64, f64) {
    pts.iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
            (lo.min(q[k]), hi.max(q[k]))
        })
}

/// The widest interval of a periodic parameter (period `p`) outside all
/// `spans`, as lo..hi with lo < hi (hi may pass a period on). None when
/// there are no spans to avoid, the parameter is not periodic, or the spans
/// cover it all.
fn free_gap(spans: &[(f64, f64)], p: f64) -> Option<(f64, f64)> {
    if p == 0.0 || spans.is_empty() {
        return None;
    }
    let mut spans: Vec<(f64, f64)> = spans
        .iter()
        .map(|&(lo, hi)| {
            let s = lo.rem_euclid(p);
            (s, s + (hi - lo))
        })
        .collect();
    if spans
        .iter()
        .any(|&(lo, hi)| hi - lo >= p || (hi - lo).is_nan())
    {
        return None;
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best: Option<(f64, f64)> = None;
    let mut end = spans[0].1;
    for &(lo, hi) in &spans[1..] {
        if lo > end && best.is_none_or(|(a, b)| lo - end > b - a) {
            best = Some((end, lo));
        }
        end = end.max(hi);
    }
    // round the period, back to the first span
    let first = spans[0].0 + p;
    if first > end && best.is_none_or(|(a, b)| first - end > b - a) {
        best = Some((end, first));
    }
    best
}

/// Re-open a seam-wrapping loop as a polyline from uc to uc +/- P.
fn cut_at(uv: &[Vec2], xyz: &[Vec3], uc: f64, p: f64) -> Result<Option<UvPolygon>, Failed> {
    let n = uv.len();
    // unwrap two turns so any crossing is found
    let mut ext_uv: Vec<Vec2> = Vec::with_capacity(2 * n + 1);
    for k in 0..=2 * n {
        let mut q = uv[k % n];
        if let Some(prev) = ext_uv.last() {
            q[0] += round((prev[0] - q[0]) / p)? * p;
        }
        ext_uv.push(q);
    }
    // the start index whose u is closest to uc (mod P)
    let dist = |k: usize| ((ext_uv[k][0] - uc + p / 2.0).rem_euclid(p) - p / 2.0).abs();
    let mut k0 = 0;
    for k in 1..n {
        if dist(k) < dist(k0) {
            k0 = k;
        }
    }
    let shift = ext_uv[k0][0] - uc;
    let mut seg_uv: Vec<Vec2> = ext_uv[k0..=k0 + n]
        .iter()
        .map(|q| [q[0] - shift, q[1]])
        .collect();
    let seg_xyz: Vec<Vec3> = (k0..=k0 + n).map(|k| xyz[k % n]).collect();
    let (first, last) = (seg_uv[0][0], seg_uv[n][0]);
    if ((last - first).abs() - p).abs() > p * 0.25 {
        return Ok(None);
    }
    // force exact seam coordinates at both ends
    let sgn = if last > first { 1.0 } else { -1.0 };
    seg_uv[n][0] = first + sgn * p;
    Ok(Some((seg_uv, seg_xyz)))
}

/// Move a hole by whole periods so it lies inside the outer loop's range:
/// their middles less than half a period apart. (The mean of the outer
/// loop's points leans to where they are dense, and a hole half a period
/// from it, as on a band cut open beside a hole, stayed outside.)
fn shift_into(hole: &[Vec2], outer: &[Vec2], pu: f64, pv: f64) -> Result<Vec<Vec2>, Failed> {
    if pu == 0.0 && pv == 0.0 {
        return Ok(hole.to_vec());
    }
    let mid = |pts: &[Vec2], k: usize| {
        let (lo, hi) = range(pts, k);
        (lo + hi) / 2.0
    };
    let du = if pu != 0.0 {
        round((mid(outer, 0) - mid(hole, 0)) / pu)? * pu
    } else {
        0.0
    };
    let dv = if pv != 0.0 {
        round((mid(outer, 1) - mid(hole, 1)) / pv)? * pv
    } else {
        0.0
    };
    Ok(hole.iter().map(|q| [q[0] + du, q[1] + dv]).collect())
}

/// How often an edge flipped away may be made again (in a varying metric).
/// Never (once flipped away, kept away) left 11 and 13 pipe faces of two
/// series drawings reported where Lawson flipping ended Delaunay after an
/// edge came back; of 7400 random fans in strongly varying metrics whose
/// flips stopped early that way, one return left 1 reported wrongly,
/// three none. Four is a margin over those three.
const FLIP_RETURNS: usize = 4;

/// Lawson flips in the uv domain: ear clipping leaves slivers that make
/// midpoint refinement explode; flipping to Delaunay keeps triangles round.
/// Also whether the result is Delaunay: no convex quad left whose diagonal
/// fails the test.
///
/// In one plane metric (plain uv, or one linear map of it) Lawson flipping
/// never makes an edge again once it is flipped away, and that bounds the
/// flips by the pairs of points (counted down, against rounding). With a
/// metric that varies from quad to quad it can go round in circles: there
/// an edge flipped away is made again at most [`FLIP_RETURNS`] times, which
/// ends it after at most 1 + FLIP_RETURNS flips per pair (and the count
/// per edge is kept only there).
/// (A budget of 30 flips per triangle ran out on ear-clipped fans: turning
/// the fan of two long sampled arcs into their ladder needs flips growing
/// with the square of the points, and the diagonals left across a cylinder
/// wall were 0.6 m off it.)
/// The flips [`delaunay_flips`] may make in one metric: the pairs of
/// `points`, saturated (on a 32-bit target it overflowed above 65,536).
fn flip_budget(points: usize) -> usize {
    let n = points as u128;
    (n * n.saturating_sub(1) / 2).min(usize::MAX as u128) as usize
}

fn delaunay_flips(
    uv: &[Vec2],
    metric: Option<&[[f64; 3]]>,
    mut tris: Vec<[usize; 3]>,
    boundary: &HashSet<(usize, usize)>,
) -> (Vec<[usize; 3]>, bool) {
    // directed edge -> triangle, and the edges in first-insertion order
    let mut owner: HashMap<(usize, usize), usize> = HashMap::new();
    let mut order = vec![];
    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        for e in [(a, b), (b, c), (c, a)] {
            if owner.insert(e, ti).is_none() {
                order.push(e);
            }
        }
    }
    let turn = |a: usize, b: usize, c: usize| orient(uv[a], uv[b], uv[c]);
    // Delaunay in the surface's own metric where it is known: a
    // parameterisation that stretches one direction (most splines, a torus
    // whose tube is wider than its ring) would otherwise give triangles
    // that are round in uv but slivers on the surface, and refining those
    // takes many times the triangles
    let not_delaunay = |a: usize, b: usize, c: usize, d: usize| {
        let map = metric.and_then(|m| quad_metric(m, [a, b, c, d]));
        let q = |i: usize| map.as_ref().map_or(uv[i], |l| l(uv[i]));
        let (qa, qb, qc, qd) = (q(a), q(b), q(c), q(d));
        // and clear of the rounding of the test itself: a nearly cocircular
        // quad failed it with either diagonal and flipped back and forth
        let (inc, size) = incircle(qa, qb, qc, qd);
        inc > 1e-12 * (orient(qa, qb, qc).powi(2) + size + 1e-300)
    };
    let apex = |t: [usize; 3], a: usize, b: usize| {
        let [x, y, z] = t;
        if (x, y) == (a, b) {
            z
        } else if (y, z) == (a, b) {
            x
        } else {
            y
        }
    };

    let interior: Vec<(usize, usize)> = order
        .into_iter()
        .filter(|&(a, b)| a < b && owner.contains_key(&(b, a)))
        .collect();
    // the quad round an interior edge a -> b, if its diagonal should flip
    let flippable =
        |owner: &HashMap<(usize, usize), usize>, tris: &[[usize; 3]], a: usize, b: usize| {
            // seen from one side always: the test's tolerance scales with
            // the triangle left of the edge, and a nearly cocircular quad
            // (a ladder's rectangles) failed it from one side only
            let (a, b) = (a.min(b), a.max(b));
            if boundary.contains(&(a, b)) {
                return None;
            }
            let (&t1, &t2) = (owner.get(&(a, b))?, owner.get(&(b, a))?);
            let (c, d) = (apex(tris[t1], a, b), apex(tris[t2], b, a));
            // a non-convex quad keeps its diagonal
            (not_delaunay(a, b, c, d) && turn(a, d, c) > 0.0 && turn(d, b, c) > 0.0)
                .then_some((a, b, t1, t2, c, d))
        };
    // how often each edge was flipped away, kept only where the metric
    // varies; in one metric the flips are bounded by the pairs of points
    // (a count, kept against rounding)
    let varies = metric.is_some_and(|m| m.windows(2).any(|w| w[0] != w[1]));
    let mut removed: Option<HashMap<(usize, usize), usize>> = varies.then(HashMap::new);
    let mut flips_left = flip_budget(uv.len());
    let mut stack = interior;
    while let Some((a, b)) = stack.pop() {
        let Some((a, b, t1, t2, c, d)) = flippable(&owner, &tris, a, b) else {
            continue;
        };
        match removed.as_mut() {
            Some(removed) => {
                if removed.get(&(c.min(d), c.max(d))) > Some(&FLIP_RETURNS) {
                    continue;
                }
                *removed.entry((a.min(b), a.max(b))).or_default() += 1;
            }
            None if flips_left == 0 => break,
            None => flips_left -= 1,
        }
        tris[t1] = [a, d, c];
        tris[t2] = [d, b, c];
        owner.remove(&(a, b));
        owner.remove(&(b, a));
        for e in [(a, d), (d, c), (c, a)] {
            owner.insert(e, t1);
        }
        for e in [(d, b), (b, c), (c, d)] {
            owner.insert(e, t2);
        }
        stack.extend([(a, d), (d, b), (b, c), (c, a)]);
    }
    let delaunay = owner
        .keys()
        .all(|&(a, b)| flippable(&owner, &tris, a, b).is_none());
    (tris, delaunay)
}

/// Whether segments ab and cd cross at a point inside both (not at an end).
fn crosses(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
    orient(a, b, c) * orient(a, b, d) < 0.0 && orient(c, d, a) * orient(c, d, b) < 0.0
}

fn orient(a: Vec2, b: Vec2, c: Vec2) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Positive when d lies inside the circle through a, b, c (counter-clockwise),
/// and the size of its terms (what its rounding error scales with).
fn incircle(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> (f64, f64) {
    let (ax, ay) = (a[0] - d[0], a[1] - d[1]);
    let (bx, by) = (b[0] - d[0], b[1] - d[1]);
    let (cx, cy) = (c[0] - d[0], c[1] - d[1]);
    let terms = [
        (ax * ax + ay * ay) * (bx * cy - cx * by),
        -(bx * bx + by * by) * (ax * cy - cx * ay),
        (cx * cx + cy * cy) * (ax * by - bx * ay),
    ];
    (terms.iter().sum(), terms.iter().map(|t| t.abs()).sum())
}

/// The surface's first fundamental form [E, F, G] = [Su.Su, Su.Sv, Sv.Sv]
/// at a uv point, from differences of step h. Each derivative takes the
/// longer of the forward and the backward difference: at a clamped end of
/// a spline domain one of them is zero.
fn surface_metric(surf: &Surface, q: Vec2, h: Vec2) -> [f64; 3] {
    let p = surf.eval(q[0], q[1]);
    let derivative = |k: usize| {
        let diff = |sign: f64| {
            let mut r = q;
            r[k] += sign * h[k];
            mul(sub(surf.eval(r[0], r[1]), p), sign / h[k])
        };
        let (fwd, back) = (diff(1.0), diff(-1.0));
        if dot(fwd, fwd) >= dot(back, back) {
            fwd
        } else {
            back
        }
    };
    let (su, sv) = (derivative(0), derivative(1));
    [dot(su, su), dot(su, sv), dot(sv, sv)]
}

/// Whether uv may be stretched against the surface, so that triangulating
/// and refining in it needs the surface's own metric: a torus's u is the
/// angle times the ring radius (the tube may be far wider), a spline's
/// parameters can be anything. A cone's and a sphere's u and v are lengths
/// on the surface (stretched only towards an apex or a pole, which costs a
/// few triangles there); a sphere keeps plain uv, a cone is refined with
/// its axis squashed (see [`Tessellator::refine`]).
fn stretched(surf: &Surface) -> bool {
    matches!(
        surf,
        Surface::Torus(_) | Surface::Spline(_) | Surface::Pipe(_)
    )
}

/// The map from uv to lengths on the surface for a whole face: by the mean
/// first fundamental form at its boundary points.
fn uv_metric(surf: &Surface, ring: &[Vec2]) -> Option<impl Fn(Vec2) -> Vec2> {
    let extent = |k: usize| {
        let (lo, hi) = ring
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
                (lo.min(q[k]), hi.max(q[k]))
            });
        hi - lo
    };
    let h = [1e-6 * extent(0), 1e-6 * extent(1)];
    let mut m = [0.0; 3];
    for &q in ring {
        let f = surface_metric(surf, q, h);
        for k in 0..3 {
            m[k] += f[k] / ring.len() as f64;
        }
    }
    metric_map(m)
}

/// The linear map that takes uv to lengths on the surface around four
/// points: by their mean first fundamental form.
fn quad_metric(metric: &[[f64; 3]], ids: [usize; 4]) -> Option<impl Fn(Vec2) -> Vec2> {
    let mut m = [0.0; 3];
    for i in ids {
        for k in 0..3 {
            m[k] += metric[i][k] / 4.0;
        }
    }
    metric_map(m)
}

/// The upper triangular factor L of a first fundamental form M = [E, F, G]
/// as a map (|L q|^2 = q^T M q). None where M is degenerate (at a pole).
fn metric_map(m: [f64; 3]) -> Option<impl Fn(Vec2) -> Vec2> {
    let [e, f, g] = m;
    if !(e > 0.0 && g > 0.0) {
        return None;
    }
    let det = g - f * f / e;
    if !(det > 1e-12 * e.max(g) && det.is_finite()) {
        return None;
    }
    let (l00, l01, l11) = (e.sqrt(), f / e.sqrt(), det.sqrt());
    Some(move |q: Vec2| [l00 * q[0] + l01 * q[1], l11 * q[1]])
}

/// How far the chords of a torus deviate, measured along v (the torus is
/// the same all round its axis) at 33 points from v0 to v1. `round`:
/// v0..v1 is a whole turn of the tube.
struct Shape<'a> {
    surf: &'a Surface,
    u: f64,
    v: (f64, f64),
    round: bool,
}

impl Shape<'_> {
    /// How far, at most, the surface at the uv midpoint of a step (a, b)
    /// inside v0..v1 lies off its chord, as refinement measures it.
    fn step(&self, a: f64, b: f64) -> f64 {
        let (v0, v1) = self.v;
        let half = b.abs() / 2.0;
        // midpoints whose step stays inside v0..v1, the steps at its ends
        // among them (the middle one where none fits)
        let (lo, hi) = if self.round {
            (v0, v1)
        } else if 2.0 * half < v1 - v0 {
            (v0 + half, v1 - half)
        } else {
            ((v0 + v1) / 2.0, (v0 + v1) / 2.0)
        };
        // and the equators within them, where the ring curves most and
        // least: on a torus at multiples of half its tube's turn; a
        // revolved profile need not start at its outer point, and there
        // the 33 even samples stand for them. A profile without a period
        // (a line) has none
        let half_turn = self.surf.period_v() / 2.0;
        let equators = (half_turn > 0.0)
            .then(|| (lo / half_turn).ceil() as i64..=(hi / half_turn).floor() as i64)
            .into_iter()
            .flatten()
            .map(|k| k as f64 * half_turn);
        let mids = (0..=32)
            .map(|i| lo + (hi - lo) * i as f64 / 32.0)
            .chain(equators);
        let (u, f) = (self.u, |u: f64, v: f64| self.surf.eval(u, v));
        mids.map(|v| seg_dist(f(u + a / 2.0, v), f(u, v - b / 2.0), f(u + a, v + b / 2.0)))
            .fold(0.0, f64::max)
    }

    /// The most a cell a x b's sides and diagonals deviate.
    fn cell(&self, a: f64, b: f64) -> f64 {
        [(a, 0.0), (0.0, b), (a, b), (a, -b)]
            .iter()
            .map(|&(x, y)| self.step(x, y))
            .fold(0.0, f64::max)
    }
}

/// How far the loops' points spread along parameter `k`.
fn range_all(loops: &[Vec<Vec2>], k: usize) -> f64 {
    let (lo, hi) = loops
        .iter()
        .flatten()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
            (lo.min(q[k]), hi.max(q[k]))
        });
    hi - lo
}

/// The longest step along parameter `k` between a chain's points.
fn spacing(pts: &[(Vec2, Vec3)], k: usize) -> f64 {
    pts.windows(2)
        .map(|w| (w[1].0[k] - w[0].0[k]).abs())
        .fold(0.0, f64::max)
}

/// Lines across lo..hi at even steps of at most `step` between a first
/// and a last step of at most `first` and `last` from the ends.
fn grid_lines(lo: f64, hi: f64, step: f64, first: f64, last: f64) -> Vec<f64> {
    let ext = hi - lo;
    let inner = ext - first - last;
    if inner <= 1e-9 * ext {
        return if ext <= first.min(last) * (1.0 + 1e-9) {
            vec![lo, hi]
        } else {
            vec![lo, lo + ext * first / (first + last), hi]
        };
    }
    let k = (inner / step - 1e-9).ceil().max(1.0) as usize;
    let mut out = vec![lo];
    out.extend((0..=k).map(|i| lo + first + inner * i as f64 / k as f64));
    out.push(hi);
    out
}

/// The fewest steps, at least `n`, that are a multiple or a divisor of a
/// side's `steps` (any where it has none), so a grid's lines run through
/// the side's points where they are even.
fn snap(n: usize, steps: usize) -> usize {
    if steps == 0 {
        n
    } else if n >= steps {
        n.div_ceil(steps) * steps
    } else {
        (1..=steps)
            .rev()
            .filter(|d| steps % d == 0)
            .map(|d| steps / d)
            .find(|&k| k >= n)
            .unwrap_or(steps)
    }
}

/// The steps across `lo..hi` of parameter `k` that keep each within a
/// [`ROUND_STEPS`]th of a turn of the surface's normal, at the other
/// parameter's values `at` (the most of them); `size` is the face's
/// extent in (u, v), for the derivatives' steps.
fn round_steps(surf: &Surface, k: usize, lo: f64, hi: f64, at: &[f64], size: [f64; 2]) -> usize {
    const SAMPLES: usize = 32;
    let h = size.map(|x| 1e-6 * x.abs().max(1e-12));
    let mut most: f64 = 0.0;
    for &o in at {
        let normal = |x: f64| {
            let mut q = [0.0; 2];
            q[k] = x;
            q[1 - k] = o;
            normalize(surface_normal(surf, q, h))
        };
        let mut turn = 0.0;
        let mut last = normal(lo);
        for i in 1..=SAMPLES {
            let n = normal(lo + (hi - lo) * i as f64 / SAMPLES as f64);
            if n != ZERO && last != ZERO {
                turn += length(cross(last, n)).atan2(dot(last, n));
            }
            last = n;
        }
        most = most.max(turn);
    }
    let steps = most / (std::f64::consts::TAU / ROUND_STEPS) - 1e-6;
    if steps.is_finite() {
        steps.ceil().max(1.0) as usize
    } else {
        1
    }
}

/// Su x Sv at `q`, by central differences of steps `h`.
fn surface_normal(surf: &Surface, q: Vec2, h: [f64; 2]) -> Vec3 {
    let su = sub(surf.eval(q[0] + h[0], q[1]), surf.eval(q[0] - h[0], q[1]));
    let sv = sub(surf.eval(q[0], q[1] + h[1]), surf.eval(q[0], q[1] - h[1]));
    cross(su, sv)
}

/// Whether the triangle (its corners in uv and 3D, counter-clockwise in
/// uv) faces the surface's side: its normal against Su x Sv at its uv
/// centre (see [`surface_normal`]).
fn faces_surface(surf: &Surface, t: [(Vec2, Vec3); 3], h: [f64; 2]) -> bool {
    facing(surf, t, h) > 0.0
}

/// The triangle's normal (its sides' cross product) dotted with Su x Sv
/// at its uv centre (see [`faces_surface`]): negative where it is turned
/// against the surface, 0 where it has no area or the surface no normal
/// (a pole).
fn facing(surf: &Surface, t: [(Vec2, Vec3); 3], h: [f64; 2]) -> f64 {
    let q = [0, 1].map(|k| (t[0].0[k] + t[1].0[k] + t[2].0[k]) / 3.0);
    let n = cross(sub(t[1].1, t[0].1), sub(t[2].1, t[0].1));
    dot(n, surface_normal(surf, q, h))
}

/// A strip along u across a round that the tolerance would take in fewer
/// steps than the round needs (`rows`, see [`ROUND_STEPS`]): rows evenly
/// across it, those nearer the bottom with a point at each of the
/// bottom's u, those nearer the top at the top's, so that every cell but
/// one row of them is a quad whose sides along u sag the way the bottom's
/// or the top's chords do; the left and right sides' points joined to the
/// rows' ends. Rows between the sides' points instead stood where the
/// sides' chords sag (up to the tolerance along the ring) and folded an
/// oval plate's rounded edge to 1.46 times its area. Where the bottom's
/// and top's points are not at the same u (within `eps`), the one ladder
/// from the bottom's u to the top's is put between the two rows (or a row
/// and a side) where the fewest of its triangles turn against the surface
/// (where a chord sags towards the next row by more than the rows lie
/// apart, they can), and among those where the rows' chords sag least
/// along the strip and most off the surface: sagging along it, the two
/// sides' different sag widens or narrows the ladder's triangles (a 3 mm
/// round at 0.5 mm came out 0.8 % over and 2.1 % under its area with the
/// ladder at the wrong end, 0.2 to 0.7 % under at the right one); each of
/// its diagonals is taken the other way where that turns a triangle less.
/// Refinement leaves it as it is: it measured the rows' sag along the
/// ring, which only the sides' points could remove, and its points
/// tented the cells (2.16 times). None where the bottom or the top has
/// no point between its ends.
#[allow(clippy::too_many_arguments)]
fn side_rows_start(
    surf: &Surface,
    ring: Vec<(Vec2, Vec3)>,
    bottom: &[usize],
    top: &[usize],
    left: &[usize],
    right: &[usize],
    (v0, h): (f64, f64),
    rows: usize,
    eps: f64,
) -> Option<Start> {
    if bottom.len() < 3 || top.len() < 3 {
        return None;
    }
    let (mut uv, mut xyz): (Vec<Vec2>, Vec<Vec3>) = ring.into_iter().unzip();
    let inner = |side: &[usize]| -> Vec<f64> {
        side[1..side.len() - 1].iter().map(|&i| uv[i][0]).collect()
    };
    let (bu, tu) = (inner(bottom), inner(top));
    let aligned = bu.len() == tu.len() && bu.iter().zip(&tu).all(|(a, b)| (a - b).abs() <= eps);
    // each inner row's points at the bottom's u and (unless the same) at
    // the top's
    let mut at_bottom: Vec<Vec<usize>> = vec![];
    let mut at_top: Vec<Vec<usize>> = vec![];
    for j in 1..rows {
        let v = v0 + h * j as f64 / rows as f64;
        for (top, us, chains) in [(false, &bu, &mut at_bottom), (true, &tu, &mut at_top)] {
            if aligned && top {
                continue;
            }
            chains.push((0..us.len()).map(|i| uv.len() + i).collect());
            for &u in us {
                uv.push([u, v]);
                xyz.push(surf.eval(u, v));
            }
        }
    }
    let (lo, hi) = range(&uv, 0);
    let steps = [hi - lo, h].map(|x| 1e-6 * x.abs().max(1e-12));
    let facing = |t: [usize; 3]| faces_surface(surf, t.map(|i| (uv[i], xyz[i])), steps);
    let mirrored = |t: [usize; 3]| facing([t[0], t[2], t[1]]);
    let key_u = |i: usize| uv[i][0];
    // the triangles with the rows up to `g` at the bottom's u, the others
    // at the top's
    let build = |g: usize| {
        let chains: Vec<&Vec<usize>> = (1..rows)
            .map(|j| {
                if j <= g || aligned {
                    &at_bottom[j - 1]
                } else {
                    &at_top[j - 1]
                }
            })
            .collect();
        let mut tris = vec![];
        ladder_facing(bottom, chains[0], key_u, facing, &mut tris);
        for c in chains.windows(2) {
            ladder_facing(c[0], c[1], key_u, facing, &mut tris);
        }
        ladder_facing(chains[chains.len() - 1], top, key_u, facing, &mut tris);
        let along = tris.len();
        let firsts: Vec<usize> = chains.iter().map(|c| c[0]).collect();
        let lasts: Vec<usize> = chains.iter().map(|c| c[c.len() - 1]).collect();
        ladder_facing(left, &firsts, |i| uv[i][1], mirrored, &mut tris);
        ladder_facing(&lasts, right, |i| uv[i][1], mirrored, &mut tris);
        for t in &mut tris[along..] {
            t.swap(1, 2);
        }
        tris
    };
    // how much the rows' chords along u sag along the strip (towards the
    // next row) at the middle of gap `g`, rather than off the surface:
    // the cosine between the u line's bend and the v direction there
    let along = |g: usize| {
        let (u, v) = ((lo + hi) / 2.0, v0 + h * (g as f64 + 0.5) / rows as f64);
        let du = 1e-3 * (hi - lo);
        let bend = sub(
            add(surf.eval(u - du, v), surf.eval(u + du, v)),
            mul(surf.eval(u, v), 2.0),
        );
        let sv = sub(surf.eval(u, v + steps[1]), surf.eval(u, v - steps[1]));
        (dot(bend, sv) / (length(bend) * length(sv))).abs()
    };
    // the gap is chosen by turned triangles and `along` only, not by which
    // side's points keep the tolerance along each row (as `rect_grid`
    // counted the rows): rows at the side that keeps it can stand along
    // the strip (see `round_with_enough_tolerance_rows_has_rows_at_its_sides_points`:
    // 1.057 times the area instead of 1.03, for 0.58 tolerances off
    // instead of 1.04, a face then noted)
    let tris = if aligned {
        build(rows / 2)
    } else {
        (0..rows)
            .map(|g| {
                let tris = build(g);
                let turned = tris.iter().filter(|&&t| !facing(t)).count();
                (turned, along(g), tris)
            })
            .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .map(|(_, _, tris)| tris)?
    };
    let mut boundary = HashSet::new();
    for t in &tris {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            boundary.insert((a.min(b), a.max(b)));
        }
    }
    Some((uv, xyz, tris, boundary))
}

/// A rectangle's triangles with no point inside: a ladder from its bottom
/// to its top (both running towards +u), the points of its left and right
/// sides (running towards +v) fanned to the bottom's or top's point next
/// to them, whichever lies nearer the side. None where a side has a point
/// at or beyond that point in u (a cut slanting over it) or the bottom or
/// top has no point between its corners. Each diagonal is taken the
/// other way where that keeps a triangle facing the surface (`facing`):
/// where a long side's chords sag towards the other side by more than
/// the strip is wide, the diagonal by the next point along u could turn
/// a triangle over (a 0.1 mm round at 0.25 mm turned 3 of its 24).
fn across_one_step(
    ring: &[(Vec2, Vec3)],
    bottom: &[usize],
    top: &[usize],
    left: &[usize],
    right: &[usize],
    facing: impl Fn([usize; 3]) -> bool,
) -> Option<Vec<[usize; 3]>> {
    let (nb, nt) = (bottom.len(), top.len());
    if nb < 3 || nt < 3 {
        return None;
    }
    let u = |i: usize| ring[i].0[0];
    let mut tris = vec![];
    let (mut b0, mut t0, mut b1, mut t1) = (0, 0, nb - 1, nt - 1);
    if left.len() > 2 {
        let from_bottom = u(bottom[1]) <= u(top[1]);
        let apex = if from_bottom { bottom[1] } else { top[1] };
        if left.iter().any(|&i| u(i) >= u(apex)) {
            return None;
        }
        for w in left.windows(2) {
            tris.push([w[0], apex, w[1]]);
        }
        (b0, t0) = if from_bottom { (1, 0) } else { (0, 1) };
    }
    if right.len() > 2 {
        let from_bottom = u(bottom[nb - 2]) >= u(top[nt - 2]);
        let apex = if from_bottom {
            bottom[nb - 2]
        } else {
            top[nt - 2]
        };
        if right.iter().any(|&i| u(i) <= u(apex)) {
            return None;
        }
        for w in right.windows(2) {
            tris.push([w[0], w[1], apex]);
        }
        (b1, t1) = if from_bottom {
            (nb - 2, nt - 1)
        } else {
            (nb - 1, nt - 2)
        };
    }
    if b0 > b1 || t0 > t1 {
        return None;
    }
    ladder_facing(&bottom[b0..=b1], &top[t0..=t1], u, facing, &mut tris);
    Some(tris)
}

/// Triangles between two chains of points that run the same way along
/// `key`, `lower` to the right of that direction in uv: from the edge
/// between their first points to the one between their last, taking the
/// next point from the chain whose next point comes first.
fn ladder(
    lower: &[usize],
    upper: &[usize],
    key: impl Fn(usize) -> f64,
    tris: &mut Vec<[usize; 3]>,
) {
    ladder_facing(lower, upper, key, |_| true, tris);
}

/// [`ladder`], but taking the next point from the other chain where the
/// triangle that makes fails `facing` and the other's passes it.
fn ladder_facing(
    lower: &[usize],
    upper: &[usize],
    key: impl Fn(usize) -> f64,
    facing: impl Fn([usize; 3]) -> bool,
    tris: &mut Vec<[usize; 3]>,
) {
    let (mut i, mut j) = (0, 0);
    while i + 1 < lower.len() || j + 1 < upper.len() {
        let mut low =
            j + 1 == upper.len() || (i + 1 < lower.len() && key(lower[i + 1]) <= key(upper[j + 1]));
        if i + 1 < lower.len() && j + 1 < upper.len() {
            let (by_low, by_up) = (
                [lower[i], lower[i + 1], upper[j]],
                [lower[i], upper[j + 1], upper[j]],
            );
            let (this, other) = if low {
                (by_low, by_up)
            } else {
                (by_up, by_low)
            };
            // the other way only while its triangle reaches at most one of
            // either chain's next steps along `key`: taken again and again,
            // it fanned one chain's point along the other
            let step = (key(lower[i + 1]) - key(lower[i])).max(key(upper[j + 1]) - key(upper[j]));
            let reach = if low { upper[j + 1] } else { lower[i + 1] };
            let within = key(reach) - key(lower[i]).min(key(upper[j])) <= step;
            if within && !facing(this) && facing(other) {
                low = !low;
            }
        }
        if low {
            tris.push([lower[i], lower[i + 1], upper[j]]);
            i += 1;
        } else {
            tris.push([lower[i], upper[j + 1], upper[j]]);
            j += 1;
        }
    }
}

fn split_tri(t: [usize; 3], split: &HashMap<(usize, usize), usize>) -> Vec<[usize; 3]> {
    let [mut a, mut b, mut c] = t;
    let mid = |x: usize, y: usize| split.get(&(x.min(y), x.max(y))).copied();
    let mut ms = [mid(a, b), mid(b, c), mid(c, a)];
    let k = ms.iter().filter(|m| m.is_some()).count();
    if k == 0 {
        return vec![t];
    }
    if k == 3 {
        let [mab, mbc, mca] = ms.map(Option::unwrap);
        return vec![[a, mab, mca], [mab, b, mbc], [mca, mbc, c], [mab, mbc, mca]];
    }
    // rotate so the split edges come first
    for _ in 0..3 {
        if (k == 1 && ms[0].is_some()) || (k == 2 && ms[2].is_none()) {
            break;
        }
        (a, b, c) = (b, c, a);
        ms.rotate_left(1);
    }
    if k == 1 {
        let m = ms[0].unwrap();
        return vec![[a, m, c], [m, b, c]];
    }
    let (mab, mbc) = (ms[0].unwrap(), ms[1].unwrap());
    vec![[mab, b, mbc], [a, mab, mbc], [a, mbc, c]]
}

/// Bilinearly blended Coons patch over 3 or 4 boundary polylines.
fn coons(mut sides: Vec<Vec<Vec3>>) -> Vec<Tri> {
    if sides.len() == 3 {
        let side = vec![sides[2][sides[2].len() - 1], sides[0][0]]; // degenerate 4th side
        sides.push(side);
    }
    let at = |poly: &[Vec3], s: f64| -> Vec3 {
        if poly.len() == 1 {
            return poly[0];
        }
        let mut lens = vec![0.0];
        for i in 1..poly.len() {
            lens.push(lens[i - 1] + length(sub(poly[i], poly[i - 1])));
        }
        let total = nonzero(lens[lens.len() - 1]);
        let target = s * total;
        for i in 1..poly.len() {
            if lens[i] >= target {
                let seg = nonzero(lens[i] - lens[i - 1]);
                let f = (target - lens[i - 1]) / seg;
                return add(poly[i - 1], mul(sub(poly[i], poly[i - 1]), f));
            }
        }
        poly[poly.len() - 1]
    };
    // c0: P00->P10, c1: P10->P11, c2: P11->P01, c3: P01->P00
    let (c0, c1, c2, c3) = (&sides[0], &sides[1], &sides[2], &sides[3]);
    let n = sides.iter().map(Vec::len).max().unwrap().clamp(2, 32);
    let (p00, p10, p11, p01) = (c0[0], c0[c0.len() - 1], c2[0], c2[c2.len() - 1]);
    let mut grid = vec![];
    for i in 0..=n {
        let s = i as f64 / n as f64;
        let mut row = vec![];
        for j in 0..=n {
            let t = j as f64 / n as f64;
            let (bottom, top) = (at(c0, s), at(c2, 1.0 - s));
            let (left, right) = (at(c3, 1.0 - t), at(c1, t));
            let p = add(
                add(mul(bottom, 1.0 - t), mul(top, t)),
                add(mul(left, 1.0 - s), mul(right, s)),
            );
            let corr = add(
                add(mul(p00, (1.0 - s) * (1.0 - t)), mul(p10, s * (1.0 - t))),
                add(mul(p01, (1.0 - s) * t), mul(p11, s * t)),
            );
            row.push(sub(p, corr));
        }
        grid.push(row);
    }
    let mut tris = vec![];
    for i in 0..n {
        for j in 0..n {
            let (a, b, c, d) = (
                grid[i][j],
                grid[i + 1][j],
                grid[i + 1][j + 1],
                grid[i][j + 1],
            );
            tris.push([a, b, c]);
            tris.push([a, c, d]);
        }
    }
    tris
}

/// `x or 1.0`
fn nonzero(x: f64) -> f64 {
    if x != 0.0 { x } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_6, PI, TAU};
    use std::rc::Rc;

    use super::*;
    use crate::acis::brep::{Cone, Pipe, Plane, Sphere, Torus};
    use crate::acis::nurbs::{BSplineCurve, BSplineSurface};

    fn total_area(tris: &[Tri]) -> f64 {
        tris.iter()
            .map(|[a, b, c]| length(cross(sub(*b, *a), sub(*c, *a))) / 2.0)
            .sum()
    }

    fn circle_edge(index: usize, z: f64, r: f64) -> Rc<Edge> {
        let p = [r, 0.0, z];
        Rc::new(Edge {
            index,
            start: p,
            end: p,
            t0: 0.0,
            t1: TAU,
            curve: Some(Curve::ellipse(
                [0.0, 0.0, z],
                [0.0, 0.0, 1.0],
                [r, 0.0, 0.0],
                1.0,
            )),
            reversed: false,
            curve_lost: false,
        })
    }

    fn line_edge(index: usize, a: Vec3, b: Vec3) -> Rc<Edge> {
        Rc::new(Edge {
            index,
            start: a,
            end: b,
            t0: 0.0,
            t1: 1.0,
            curve: Some(Curve::straight(a, sub(b, a))),
            reversed: false,
            curve_lost: false,
        })
    }

    fn face(surface: Surface, loops: Vec<Loop>) -> Face {
        Face {
            surface: Some(SurfaceDef::Analytic(surface)),
            surface_type: String::new(),
            reversed: false,
            surface_reversed: false,
            loops,
        }
    }

    fn square(size: f64) -> Loop {
        let sq = [
            [0.0, 0.0, 0.0],
            [size, 0.0, 0.0],
            [size, size, 0.0],
            [0.0, size, 0.0],
        ];
        (0..4)
            .map(|i| (line_edge(i, sq[i], sq[(i + 1) % 4]), false))
            .collect()
    }

    #[test]
    fn cylinder_band() {
        let surf = Surface::Cone(Cone::new(
            [0.0; 3],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            1.0,
            0.0,
            1.0,
        ));
        let f = face(
            surf,
            vec![
                vec![(circle_edge(0, 0.0, 1.0), false)],
                vec![(circle_edge(1, 1.0, 1.0), true)],
            ],
        );
        let tris = Tessellator::new(1e-3).face(&f).unwrap();
        assert!((total_area(&tris) - TAU).abs() < 0.01 * TAU);
        for p in tris.iter().flatten() {
            assert!((p[0].hypot(p[1]) - 1.0).abs() < 1e-6);
            assert!(-1e-9 <= p[2] && p[2] <= 1.0 + 1e-9);
        }
    }

    fn arc_edge(index: usize, z: f64, r: f64, t1: f64) -> Rc<Edge> {
        Rc::new(Edge {
            index,
            start: [r, 0.0, z],
            end: [r * t1.cos(), r * t1.sin(), z],
            t0: 0.0,
            t1,
            curve: Some(Curve::ellipse(
                [0.0, 0.0, z],
                [0.0, 0.0, 1.0],
                [r, 0.0, 0.0],
                1.0,
            )),
            reversed: false,
            curve_lost: false,
        })
    }

    /// A strip 1.3 x 1 tolerance on a surface that was not read (as the
    /// clip's sum surfaces were): two arcs and two lines. Every curved edge
    /// had eight segments whatever its size, so the Coons patch over it was
    /// a 9 x 9 grid of 162 triangles. An edge no longer than the absolute
    /// tolerance (and within it) is now one segment, one up to two or four
    /// times that two or four, longer ones eight, a closed one at least four.
    #[test]
    fn small_face_filled_from_its_boundary_has_few_triangles() {
        let (r, t1) = (1e-3, 0.13);
        let tol = 1e-4;
        let inner = arc_edge(0, 0.0, r, t1);
        let outer = arc_edge(1, 0.0, r + tol, t1);
        let f = Face {
            surface: None,
            surface_type: String::new(),
            reversed: false,
            surface_reversed: false,
            loops: vec![vec![
                (inner.clone(), false),
                (line_edge(2, inner.end, outer.end), false),
                (outer.clone(), true),
                (line_edge(3, outer.start, inner.start), false),
            ]],
        };
        let mut tess = Tessellator::new(tol);
        let tris = tess.face(&f).unwrap();
        assert!(tris.len() <= 18, "{} triangles", tris.len());
        assert!((total_area(&tris) - 0.5 * t1 * ((r + tol).powi(2) - r * r)).abs() < 1e-10);
        // an arc shorter than the tolerance: one segment
        let short = arc_edge(4, 0.0, r, 0.05);
        assert_eq!(tess.sample_edge(&short).len(), 2);
        // a long one and a small closed one keep the minimum
        assert!(tess.sample_edge(&arc_edge(5, 0.0, 1.0, 0.1)).len() >= 9);
        assert!(tess.sample_edge(&circle_edge(6, 0.0, 1e-5)).len() >= 5);
    }

    /// A ring whose inner edge has a curve the reader could not use (an
    /// intcurve without a 3D curve, as an elliptic plate's band had): the
    /// closed edge shrinks to its vertex, its loop is dropped and the ring
    /// comes out as the full square. That face is reported now; it was not.
    #[test]
    fn face_with_an_unread_edge_curve_is_reported() {
        let p = [0.5, 0.25, 0.0];
        let hole = Rc::new(Edge {
            index: 9,
            start: p,
            end: p,
            t0: 0.0,
            t1: TAU,
            curve: None,
            reversed: false,
            curve_lost: true,
        });
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let mut tess = Tessellator::new(1e-4);
        tess.face(&face(plane.clone(), vec![square(1.0)])).unwrap();
        assert_eq!(tess.lost_curve_faces, 0);
        tess.face(&face(plane, vec![square(1.0), vec![(hole, true)]]))
            .unwrap();
        assert_eq!(tess.lost_curve_faces, 1);
    }

    /// A spline edge curve that does not run through its vertices (a 3D
    /// curve taken from the wrong place in its record): the square's top
    /// edge given a curve 0.5 above it, and a hole whose closed curve
    /// lies 0.1 off its vertex; and one through its start that misses its
    /// end. The vertices were projected onto the curve and the edge drawn
    /// along it, without a note; such an edge is reported now and drawn
    /// straight (closed: dropped).
    #[test]
    fn spline_edge_that_misses_its_vertices_is_reported() {
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let spline_edge = |index: usize, start: Vec3, end: Vec3, pts: Vec<Vec3>| {
            let m = pts.len() - 1;
            let mut knots = vec![0.0];
            knots.extend((0..=m).map(|k| k as f64 / m as f64));
            knots.push(1.0);
            Rc::new(Edge {
                index,
                start,
                end,
                t0: 0.0,
                t1: 1.0,
                curve: Some(Curve::Spline(BSplineCurve::new(1, knots, pts, None))),
                reversed: false,
                curve_lost: false,
            })
        };
        // the top edge runs from (1, 1) to (0, 1)
        let mut lp = square(1.0);
        let (a, b) = ([1.0, 1.0, 0.0], [0.0, 1.0, 0.0]);
        let high = spline_edge(2, a, b, vec![[1.0, 1.5, 0.0], [0.0, 1.5, 0.0]]);
        let mut tess = Tessellator::new(1e-4);
        lp[2].0 = spline_edge(2, a, b, vec![a, b]);
        let tris = tess.face(&face(plane.clone(), vec![lp.clone()])).unwrap();
        assert_eq!(tess.lost_curve_faces, 0);
        assert!((total_area(&tris) - 1.0).abs() < 1e-9);
        let mut tess = Tessellator::new(1e-4);
        lp[2].0 = high;
        let tris = tess.face(&face(plane.clone(), vec![lp])).unwrap();
        assert_eq!(tess.lost_curve_faces, 1);
        assert!(
            (total_area(&tris) - 1.0).abs() < 1e-9,
            "{}",
            total_area(&tris)
        );
        // a curve through the start vertex that misses the end by 0.5
        let mut lp = square(1.0);
        lp[2].0 = spline_edge(2, a, b, vec![a, [0.0, 1.5, 0.0]]);
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.face(&face(plane.clone(), vec![lp])).unwrap();
        assert_eq!(tess.lost_curve_faces, 1);
        assert!(
            (total_area(&tris) - 1.0).abs() < 1e-9,
            "{}",
            total_area(&tris)
        );
        // a closed curve round (0.5, 0.5) of radius 0.2, its vertex at 0.3
        let ring: Vec<Vec3> = (0..=64)
            .map(|k| {
                let t = TAU * k as f64 / 64.0;
                [0.5 + 0.2 * t.cos(), 0.5 + 0.2 * t.sin(), 0.0]
            })
            .collect();
        let v = [0.8, 0.5, 0.0];
        let mut tess = Tessellator::new(1e-4);
        let hole = spline_edge(9, v, v, ring);
        let tris = tess
            .face(&face(plane, vec![square(1.0), vec![(hole, true)]]))
            .unwrap();
        assert_eq!(tess.lost_curve_faces, 1);
        assert!(
            (total_area(&tris) - 1.0).abs() < 1e-9,
            "{}",
            total_area(&tris)
        );
    }

    /// A flat face whose boundary runs up its left side past the top
    /// corner and back down: the spike's tip is rightly in no triangle,
    /// and was left out without a note; it is a point the neighbouring
    /// face may still use (a crack).
    #[test]
    fn boundary_point_left_out_of_the_triangles_is_reported() {
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let ring = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 1.5, 0.0],
        ];
        let lp: Loop = (0..5)
            .map(|i| (line_edge(i, ring[i], ring[(i + 1) % 5]), false))
            .collect();
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.face(&face(plane.clone(), vec![lp])).unwrap();
        assert!((total_area(&tris) - 1.0).abs() < 1e-12);
        assert_eq!(tess.left_out_faces, 1);
        let mut tess = Tessellator::new(1e-4);
        tess.face(&face(plane, vec![square(1.0)])).unwrap();
        assert_eq!(tess.left_out_faces, 0);
    }

    /// A large body's tolerance is 0.1 % of its size: 1.85 mm for a door
    /// 1.85 m high, whose rounded rim (a half circle of 0.88 mm radius)
    /// was within it and became one segment; the rim came out flat. An
    /// edge is short only against the absolute tolerance.
    #[test]
    fn short_edge_is_short_against_the_absolute_tolerance() {
        let mut tess = Tessellator::new(1e-4);
        tess.tol = 1.85e-3;
        let rim = arc_edge(0, 0.0, 0.88e-3, PI);
        assert!(tess.sample_edge(&rim).len() >= 9);
    }

    #[test]
    fn pipe_inverse_round_trips_on_a_curved_spine() {
        // a quadratic Bezier bend
        let spine = BSplineCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.5]],
            None,
        );
        let pipe = Pipe::new(spine, 0.2);
        let len = 1.6;
        for i in 1..8 {
            for j in -3..4 {
                let (u, v) = (len * i as f64 / 8.0, 0.2 * j as f64 * 0.9);
                let p = pipe.eval(u, v);
                assert!((pipe.spine_distance(p) - 0.2).abs() < 1e-6);
                let [u2, v2] = pipe.inverse(p);
                assert!(length(sub(pipe.eval(u2, v2), p)) < 1e-6);
            }
        }
    }

    /// A blend all round a ring: a pipe of radius 0.5 round a closed
    /// spine (the circle of radius 2 in z = 0), its face the quarter of
    /// the tube between the circle of radius 2.5 at z = 0 and the circle
    /// of radius 2 at z = 0.5. The loop crosses the spine's start twice,
    /// along the same cross-section arc (a seam edge, as on a lock's
    /// rounded ring). With the pipe open in u both crossings mapped to
    /// u = 0 and the face came out as overlapping layers of the tube.
    #[test]
    fn pipe_round_a_closed_spine_is_closed() {
        let f = ring_seam_face();
        let mut tess = Tessellator::new(1e-3);
        let tris = tess.face(&f).unwrap();
        assert_eq!((tess.approximated_faces, tess.degraded_faces), (0, 0));
        let want = PI * (PI + 0.5);
        let area = total_area(&tris);
        assert!(
            (area - want).abs() < 0.01 * want,
            "area {area}, want {want}"
        );
        for p in tris.iter().flatten() {
            // on the tube's outer upper quarter
            let rho = p[0].hypot(p[1]);
            assert!(((rho - 2.0).hypot(p[2]) - 0.5).abs() < 1e-6);
            assert!(rho >= 2.0 - 1e-9 && p[2] >= -1e-9, "{p:?}");
        }
    }

    /// A face on an embedded spline that one of its boundary points
    /// misses by 2 mm, twice the 10 x tolerance a spline must fit within.
    /// The fit was measured on about 24 of the points, so whether the
    /// spline was used depended on where the outlier fell among them: a
    /// cable grommet's two spline faces were filled from their boundary,
    /// and once short edges had fewer points the sample missed the
    /// outlier, the spline was used, refinement stalled against the
    /// boundary and the part grew by 38 %. Every boundary point counts now.
    #[test]
    fn spline_fit_is_checked_on_every_boundary_point() {
        let plane = BSplineSurface::new(
            1,
            1,
            vec![0.0, 0.0, 1.0, 1.0],
            vec![0.0, 0.0, 1.0, 1.0],
            vec![
                vec![[0.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![[1.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
            ],
            None,
        );
        let n = 60;
        let mut used = vec![];
        for k in 0..n {
            let pts: Vec<Vec3> = (0..n)
                .map(|i| {
                    let a = TAU * i as f64 / n as f64;
                    let z = if i == k { 2e-3 } else { 0.0 };
                    [0.5 + 0.4 * a.cos(), 0.5 + 0.4 * a.sin(), z]
                })
                .collect();
            let lp: Loop = (0..n)
                .map(|i| (line_edge(i, pts[i], pts[(i + 1) % n]), false))
                .collect();
            let f = Face {
                surface: Some(SurfaceDef::SplineChoice(vec![plane.clone()])),
                surface_type: "spline-surface".into(),
                reversed: false,
                surface_reversed: false,
                loops: vec![lp],
            };
            let mut tess = Tessellator::new(1e-4);
            tess.face(&f).unwrap();
            if tess.approximated_faces == 0 {
                used.push(k);
            }
        }
        assert!(used.is_empty(), "spline used with the outlier at {used:?}");
    }

    /// The same for a pipe (a blend saved as its spine only): its spine and
    /// radius were chosen, and its fit checked, on about 48 of the
    /// boundary points. A patch on a tube of radius 0.1 round a straight
    /// spine, 120 points, one of them 2 mm off the tube: with every
    /// second point in the sample, the outlier at an odd position was not
    /// seen and the pipe was used.
    #[test]
    fn pipe_fit_is_checked_on_every_boundary_point() {
        let spine = BSplineCurve::new(
            1,
            vec![0.0, 0.0, 1.0, 1.0],
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            None,
        );
        let n = 120;
        let mut used = vec![];
        for k in 0..n {
            let pts: Vec<Vec3> = (0..n)
                .map(|i| {
                    let a = TAU * i as f64 / n as f64;
                    let (x, th) = (0.5 + 0.3 * a.cos(), 0.6 * a.sin());
                    let r = if i == k { 0.1 + 2e-3 } else { 0.1 };
                    [x, r * th.cos(), r * th.sin()]
                })
                .collect();
            let lp: Loop = (0..n)
                .map(|i| (line_edge(i, pts[i], pts[(i + 1) % n]), false))
                .collect();
            let f = Face {
                surface: Some(SurfaceDef::PipeChoice(vec![spine.clone()])),
                surface_type: "spline-surface".into(),
                reversed: false,
                surface_reversed: false,
                loops: vec![lp],
            };
            let mut tess = Tessellator::new(1e-4);
            tess.face(&f).unwrap();
            if tess.approximated_faces == 0 {
                used.push(k);
            }
        }
        assert!(used.is_empty(), "pipe used with the outlier at {used:?}");
    }

    /// A closed spine whose seam lies where a tight corner (about 1 mm
    /// round on a 100 mm square, a ring blend round a rounded rectangle)
    /// meets a straight side: smooth there, so the pipe is closed. The
    /// tangents at the two ends were one-sided differences over 1e-6 of
    /// the parameter range, which differ by about the curvature times that
    /// step (here some 1e-4 rad, 1 - cos 5e-9), above the 1e-9 the test
    /// allows: the spine was taken as open.
    #[test]
    fn closed_spine_with_its_seam_at_a_tight_corner_is_closed() {
        let (a, b) = (50.0, 48.0);
        let mut ctrl: Vec<Vec3> = vec![
            [a, -a, 0.0],
            [a, -b, 0.0],
            [a, b, 0.0],
            [a, a, 0.0],
            [b, a, 0.0],
            [-b, a, 0.0],
            [-a, a, 0.0],
            [-a, b, 0.0],
            [-a, -b, 0.0],
            [-a, -a, 0.0],
            [-b, -a, 0.0],
            [b, -a, 0.0],
        ];
        // periodic quadratic: the first two points again; knots spaced by
        // the control polygon's sides, so the parameter runs about evenly
        // along the curve (1e-6 of the range is then about 0.4 um)
        ctrl.extend([ctrl[0], ctrl[1]]);
        let n = ctrl.len();
        // periodic knots too: the span before the domain repeats its last
        let mut knots = vec![0.0, length(sub(ctrl[0], ctrl[n - 3]))];
        for k in 0..n + 1 {
            let side = length(sub(ctrl[(k + 1) % (n - 2)], ctrl[k % (n - 2)]));
            knots.push(knots[knots.len() - 1] + side);
        }
        let spine = BSplineCurve::new(2, knots, ctrl, None);
        // smooth across the seam: the curve's own end tangents (exact for
        // a quadratic span: P'(t0) = (4 P(t0 + h) - 3 P(t0) - P(t0 + 2h)) / 2h)
        let (t0, t1, h) = (spine.t0, spine.t1, 1e-3);
        let p = |t: f64| spine.eval(t);
        let d0 = sub(sub(mul(p(t0 + h), 4.0), mul(p(t0), 3.0)), p(t0 + 2.0 * h));
        let d1 = sub(
            sub(mul(p(t1), 3.0), mul(p(t1 - h), 4.0)),
            mul(p(t1 - 2.0 * h), -1.0),
        );
        assert!(dot(normalize(d0), normalize(d1)) > 1.0 - 1e-12);
        assert!(length(sub(p(t0), p(t1))) < 1e-9);
        let pipe = Pipe::new(spine, 1.0);
        assert!(pipe.closed);
    }

    /// The face of [`pipe_round_a_closed_spine_is_closed`].
    fn ring_seam_face() -> Face {
        let w = FRAC_1_SQRT_2;
        let ring = [
            (2.0, 0.0, 1.0),
            (2.0, 2.0, w),
            (0.0, 2.0, 1.0),
            (-2.0, 2.0, w),
            (-2.0, 0.0, 1.0),
            (-2.0, -2.0, w),
            (0.0, -2.0, 1.0),
            (2.0, -2.0, w),
            (2.0, 0.0, 1.0),
        ];
        let spine = BSplineCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0],
            ring.iter().map(|&(x, y, _)| [x, y, 0.0]).collect(),
            Some(ring.iter().map(|&(_, _, w)| w).collect()),
        );
        let edge = |index: usize, centre: Vec3, normal: Vec3, major: Vec3, t1: f64| {
            let curve = Curve::ellipse(centre, normal, major, 1.0);
            Rc::new(Edge {
                index,
                start: curve.eval(0.0),
                end: curve.eval(t1),
                t0: 0.0,
                t1,
                curve: Some(curve),
                reversed: false,
                curve_lost: false,
            })
        };
        // the cross-section arc at the spine's start, up and in
        let seam = edge(
            0,
            [2.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.5, 0.0, 0.0],
            FRAC_PI_2,
        );
        // the upper circle clockwise, the lower one counter-clockwise (seen
        // from above): the face on the left, seen from outside the tube
        let upper = edge(1, [0.0, 0.0, 0.5], [0.0, 0.0, -1.0], [2.0, 0.0, 0.0], TAU);
        let lower = edge(2, [0.0; 3], [0.0, 0.0, 1.0], [2.5, 0.0, 0.0], TAU);
        Face {
            surface: Some(SurfaceDef::PipeChoice(vec![spine])),
            surface_type: "spline-surface".into(),
            reversed: false,
            surface_reversed: false,
            loops: vec![vec![
                (seam.clone(), false),
                (upper, false),
                (seam, true),
                (lower, false),
            ]],
        }
    }

    /// A face that comes out without area although its boundary is
    /// large: the ring face above on a pipe taken as open (a closure the
    /// reader misses), whose seam edge maps to u = 0 twice. Every closure
    /// test can miss a case; the face must not vanish silently. A face
    /// within the tolerance may come out empty without a note, and a thin
    /// sliver with its area is no case for it.
    #[test]
    fn face_without_area_inside_its_boundary_is_reported() {
        let mut f = ring_seam_face();
        let Some(SurfaceDef::PipeChoice(spines)) = f.surface.take() else {
            unreachable!()
        };
        let mut pipe = Pipe::new(spines[0].clone(), 0.5);
        pipe.closed = false;
        f.surface = Some(SurfaceDef::Analytic(Surface::Pipe(pipe)));
        let body = |f: &Face| Body {
            faces: vec![f.clone()],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-3);
        let tris = tess.body(&body(&f));
        assert!(total_area(&tris) < 1e-9);
        assert_eq!(tess.vanished_faces, 1);
        // the same face on the closed pipe has its area and no note
        let mut tess = Tessellator::new(1e-3);
        assert!(total_area(&tess.body(&body(&ring_seam_face()))) > 10.0);
        assert_eq!(tess.vanished_faces, 0);
        // a whole sphere has no boundary: no note
        let ball = Surface::Sphere(Sphere::new(
            [0.0; 3],
            1e-3,
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        ));
        let mut tess = Tessellator::new(1e-4);
        assert!(!tess.body(&body(&face(ball, vec![]))).is_empty());
        assert_eq!(tess.vanished_faces, 0);
        // two edges between the same two points: no area; a note only if
        // the face spans more than the tolerance
        let plane = || Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        for (len, notes) in [(5e-4, 0), (2e-3, 1)] {
            let (a, b) = ([0.0; 3], [len, 0.0, 0.0]);
            let lp = vec![(line_edge(0, a, b), false), (line_edge(1, a, b), true)];
            let mut tess = Tessellator::new(1e-3);
            assert!(total_area(&tess.body(&body(&face(plane(), vec![lp])))) < 1e-18);
            assert_eq!(tess.vanished_faces, notes, "{len}");
        }
        // a real sliver, 1 long and 2e-9 wide (area 2e-9 of its size
        // squared): its area, and no note
        let ring = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 2e-9, 0.0],
            [0.0, 2e-9, 0.0],
        ];
        let lp: Loop = (0..4)
            .map(|i| (line_edge(i, ring[i], ring[(i + 1) % 4]), false))
            .collect();
        let mut tess = Tessellator::new(1e-3);
        let area = total_area(&tess.body(&body(&face(plane(), vec![lp]))));
        assert!((area - 2e-9).abs() < 1e-15, "{area}");
        assert_eq!(tess.vanished_faces, 0);
    }

    /// The same quarter tube round a closed spine that does not lie in a
    /// plane (a ring that goes up and down unevenly, as a round all along
    /// a cylinder-cylinder junction does). A rotation-minimising frame
    /// carried once round such a spine comes back turned: the pipe was
    /// taken as open, the seam edge mapped to u = 0 twice and the face
    /// came out with no area and no note. The edges come from a frame
    /// that is periodic by construction (the normal nearest to +z), not
    /// from the pipe's own.
    #[test]
    fn pipe_round_a_closed_twisted_spine_is_closed() {
        let (r, n, lift) = (0.5, 16, 0.3);
        let mut ctrl: Vec<Vec3> = (0..n)
            .map(|k| {
                let a = TAU * k as f64 / n as f64;
                let z = (2.0 * a).cos() + (3.0 * a).sin() + 0.7 * (5.0 * a).cos();
                [2.0 * a.cos(), 2.0 * a.sin(), lift * z]
            })
            .collect();
        ctrl.extend_from_within(..3);
        let knots: Vec<f64> = (0..ctrl.len() + 4).map(|k| k as f64).collect();
        let spine = BSplineCurve::new(3, knots, ctrl, None);
        let (t0, t1) = (spine.t0, spine.t1);
        // the frame comes back to itself: v is periodic across the seam
        let pipe = Pipe::new(spine.clone(), r);
        assert!(pipe.closed);
        for v in [0.0, 0.4, 1.3, -2.0] {
            let gap = length(sub(pipe.eval(pipe.length() - 1e-9, v), pipe.eval(0.0, v)));
            assert!(gap < 1e-5, "v {v}: {gap}");
        }
        // spine point, the normal nearest to +z and the binormal at t
        let frame = |t: f64| {
            let h = 1e-6;
            let tan = normalize(sub(spine.eval(t + h), spine.eval(t - h)));
            let up = normalize(sub([0.0, 0.0, 1.0], mul(tan, tan[2])));
            (spine.eval(t), up, cross(tan, up))
        };
        // the tube at angle a from the normal towards the binormal
        let at = |t: f64, a: f64| {
            let (c, up, out) = frame(t);
            add(c, mul(add(mul(up, a.cos()), mul(out, a.sin())), r))
        };
        let polyline = |index: usize, f: &dyn Fn(f64) -> Vec3| {
            let m = 4096;
            let ts: Vec<f64> = (0..=m).map(|k| k as f64 / m as f64).collect();
            let mut knots = vec![0.0];
            knots.extend(&ts);
            knots.push(1.0);
            let pts: Vec<Vec3> = ts.iter().map(|&s| f(s)).collect();
            Rc::new(Edge {
                index,
                start: pts[0],
                end: pts[m],
                t0: 0.0,
                t1: 1.0,
                curve: Some(Curve::Spline(BSplineCurve::new(1, knots, pts, None))),
                reversed: false,
                curve_lost: false,
            })
        };
        let along = |s: f64| t0 + (t1 - t0) * s;
        // the cross-section at the spine's start, out and up; the upper
        // rail backwards, the outer one forwards: the face on the left,
        // seen from outside the tube
        let seam = polyline(0, &|s| at(t0, FRAC_PI_2 * (1.0 - s)));
        let upper = polyline(1, &|s| at(along(s), 0.0));
        let outer = polyline(2, &|s| at(along(s), FRAC_PI_2));
        let f = Face {
            surface: Some(SurfaceDef::PipeChoice(vec![spine.clone()])),
            surface_type: "spline-surface".into(),
            reversed: false,
            surface_reversed: false,
            loops: vec![vec![
                (seam.clone(), false),
                (upper, true),
                (seam, true),
                (outer, false),
            ]],
        };
        // the band's area: |S_t x S_a| summed over a fine grid
        let (nt, na) = (4000, 64);
        let (dt, da) = ((t1 - t0) / nt as f64, FRAC_PI_2 / na as f64);
        let mut want = 0.0;
        for i in 0..nt {
            for j in 0..na {
                let (t, a) = (t0 + (i as f64 + 0.5) * dt, (j as f64 + 0.5) * da);
                let h = 1e-5;
                let st = mul(sub(at(t + h, a), at(t - h, a)), 0.5 / h);
                let sa = mul(sub(at(t, a + h), at(t, a - h)), 0.5 / h);
                want += length(cross(st, sa)) * dt * da;
            }
        }
        let body = Body {
            faces: vec![f],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-3);
        let tris = tess.body(&body);
        assert_eq!(
            (
                tess.approximated_faces,
                tess.degraded_faces,
                tess.vanished_faces
            ),
            (0, 0, 0)
        );
        let area = total_area(&tris);
        assert!(
            (area - want).abs() < 0.01 * want,
            "area {area}, want {want}"
        );
        // every corner on the band: on the tube, above and outside the spine
        let spine_pts: Vec<(Vec3, Vec3, Vec3)> =
            (0..8000).map(|k| frame(along(k as f64 / 8000.0))).collect();
        for p in tris.iter().flatten() {
            let (c, up, out) = spine_pts
                .iter()
                .min_by(|a, b| dist2(a.0, *p).total_cmp(&dist2(b.0, *p)))
                .unwrap();
            let d = sub(*p, *c);
            assert!((length(d) - r).abs() < 2e-3, "{p:?} off the tube");
            assert!(
                dot(d, *up) >= -2e-3 && dot(d, *out) >= -2e-3,
                "{p:?} off the band"
            );
        }
    }

    /// A patch of a pipe round a closed spine: a quarter of the tube's
    /// cross-section along a quarter of the ring. A pipe's normal
    /// convention is not in the file, so the loop's direction does not
    /// say which side is the face: either way the face is the patch. Once
    /// the pipe was closed both ways round, a loop running clockwise in uv
    /// was taken as a hole in the whole tube (28 times the patch's area,
    /// on a clip's small rounded ring).
    #[test]
    fn patch_of_a_closed_pipe_is_the_patch_either_way_round() {
        let w = FRAC_1_SQRT_2;
        let ring = [
            (2.0, 0.0, 1.0),
            (2.0, 2.0, w),
            (0.0, 2.0, 1.0),
            (-2.0, 2.0, w),
            (-2.0, 0.0, 1.0),
            (-2.0, -2.0, w),
            (0.0, -2.0, 1.0),
            (2.0, -2.0, w),
            (2.0, 0.0, 1.0),
        ];
        let spine = BSplineCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0],
            ring.iter().map(|&(x, y, _)| [x, y, 0.0]).collect(),
            Some(ring.iter().map(|&(_, _, w)| w).collect()),
        );
        let edge = |index: usize, centre: Vec3, normal: Vec3, major: Vec3| {
            let curve = Curve::ellipse(centre, normal, major, 1.0);
            Rc::new(Edge {
                index,
                start: curve.eval(0.0),
                end: curve.eval(FRAC_PI_2),
                t0: 0.0,
                t1: FRAC_PI_2,
                curve: Some(curve),
                reversed: false,
                curve_lost: false,
            })
        };
        let across0 = edge(0, [2.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.5, 0.0, 0.0]);
        let upper = edge(1, [0.0, 0.0, 0.5], [0.0, 0.0, 1.0], [2.0, 0.0, 0.0]);
        let across1 = edge(2, [0.0, 2.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.5, 0.0]);
        let lower = edge(3, [0.0; 3], [0.0, 0.0, 1.0], [2.5, 0.0, 0.0]);
        let forward: Loop = vec![
            (across0, false),
            (upper, false),
            (across1, true),
            (lower, true),
        ];
        let backward: Loop = forward.iter().rev().map(|(e, r)| (e.clone(), !r)).collect();
        // the face lies left of its loop: forward runs clockwise seen
        // from outside the tube (the ring face above the other way
        // round), so it faces into the tube, backward out of it
        for (lp, out) in [(forward, false), (backward, true)] {
            let f = Face {
                surface: Some(SurfaceDef::PipeChoice(vec![spine.clone()])),
                surface_type: "spline-surface".into(),
                reversed: false,
                surface_reversed: false,
                loops: vec![lp],
            };
            let mut tess = Tessellator::new(1e-3);
            let tris = tess.face(&f).unwrap();
            let want = PI * (PI + 0.5) / 4.0;
            let area = total_area(&tris);
            assert!(
                (area - want).abs() < 0.01 * want,
                "area {area}, want {want}"
            );
            for p in tris.iter().flatten() {
                assert!(p[0] >= -1e-9 && p[1] >= -1e-9 && p[2] >= -1e-9, "{p:?}");
            }
            for [a, b, c] in &tris {
                let n = cross(sub(*b, *a), sub(*c, *a));
                let m = mul(add(add(*a, *b), *c), 1.0 / 3.0);
                let centre = mul(normalize([m[0], m[1], 0.0]), 2.0);
                assert_eq!(dot(n, sub(m, centre)) > 0.0, out, "outward {out}: {a:?}");
            }
        }
    }

    #[test]
    fn pipe_blend_face_follows_the_surface_and_its_loop() {
        // a quarter of a unit pipe around the z axis between z = 0 and 1,
        // like a fillet strip; the loop runs counter-clockwise seen from
        // outside (+x+y), so the face's normal points away from the axis
        let spine = BSplineCurve::new(
            1,
            vec![0.0, 0.0, 1.0, 1.0],
            vec![[0.0, 0.0, -0.5], [0.0, 0.0, 1.5]],
            None,
        );
        let (a, b) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let (c, d) = ([0.0, 1.0, 1.0], [1.0, 0.0, 1.0]);
        let lp: Loop = vec![
            (arc_edge(0, 0.0, 1.0, FRAC_PI_2), false),
            (line_edge(1, b, c), false),
            (arc_edge(2, 1.0, 1.0, FRAC_PI_2), true),
            (line_edge(3, d, a), false),
        ];
        let mut f = Face {
            surface: Some(SurfaceDef::PipeChoice(vec![spine])),
            surface_type: "spline-surface".into(),
            reversed: false,
            surface_reversed: false,
            loops: vec![lp.clone()],
        };
        let radial = |tris: &[Tri]| -> Vec<f64> {
            tris.iter()
                .map(|[a, b, c]| {
                    let n = cross(sub(*b, *a), sub(*c, *a));
                    let m = mul(add(add(*a, *b), *c), 1.0 / 3.0);
                    dot(n, [m[0], m[1], 0.0])
                })
                .collect()
        };
        let mut tess = Tessellator::new(1e-3);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.approximated_faces, 0);
        assert!((total_area(&tris) - FRAC_PI_2).abs() < 0.01);
        for p in tris.iter().flatten() {
            assert!((p[0].hypot(p[1]) - 1.0).abs() < 1e-6);
        }
        assert!(radial(&tris).iter().all(|&d| d > 0.0));
        // the same strip with the loop the other way round faces the axis
        f.loops = vec![lp.iter().rev().map(|(e, r)| (e.clone(), !r)).collect()];
        let tris = Tessellator::new(1e-3).face(&f).unwrap();
        assert!(radial(&tris).iter().all(|&d| d < 0.0));
    }

    #[test]
    fn normals_come_from_the_surface() {
        // a coarse cylinder band: facet normals would be off by half a
        // segment angle, the surface's are radial at every corner
        let surf = Surface::Cone(Cone::new(
            [0.0; 3],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            1.0,
            0.0,
            1.0,
        ));
        let mut f = face(
            surf,
            vec![
                vec![(circle_edge(0, 0.0, 1.0), false)],
                vec![(circle_edge(1, 1.0, 1.0), true)],
            ],
        );
        for (reversed, sign) in [(false, 1.0), (true, -1.0)] {
            f.reversed = reversed;
            let body = Body {
                faces: vec![f.clone()],
                transform: None,
            };
            let mut tess = Tessellator::new(0.05);
            let tris = tess.body(&body);
            assert_eq!(tess.normals.len(), tris.len());
            for (t, n) in tris.iter().zip(&tess.normals) {
                let n = n.expect("a face with a surface has normals");
                for (p, n) in t.iter().zip(n) {
                    let radial = normalize([p[0], p[1], 0.0]);
                    assert!(dot(n, radial) * sign > 1.0 - 1e-6);
                }
            }
        }
    }

    #[test]
    fn plane_with_hole() {
        let sq = [
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ];
        let outer: Loop = (0..4)
            .map(|i| (line_edge(i, sq[i], sq[(i + 1) % 4]), false))
            .collect();
        let hole = vec![(circle_edge(9, 0.0, 0.5), true)];
        let f = face(
            Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])),
            vec![outer, hole],
        );
        let tris = Tessellator::new(1e-4).face(&f).unwrap();
        assert!((total_area(&tris) - (4.0 - PI * 0.25)).abs() < 0.005);
    }

    #[test]
    fn full_sphere() {
        let f = face(
            Surface::Sphere(Sphere::new([0.0; 3], 1.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0])),
            vec![],
        );
        let tris = Tessellator::new(1e-3).face(&f).unwrap();
        assert!((total_area(&tris) - 4.0 * PI).abs() < 0.02 * 4.0 * PI);
    }

    /// The largest distance of the triangles from a torus round the z axis
    /// (8 x 8 samples per triangle), and the distinct tube angles of their
    /// corners.
    fn torus_fit(tris: &[Tri], big_r: f64, small_r: f64) -> (f64, usize) {
        let dist = |p: Vec3| ((p[0].hypot(p[1]) - big_r).hypot(p[2]) - small_r).abs();
        let mut worst: f64 = 0.0;
        let mut tube = HashSet::new();
        for [a, b, c] in tris {
            for i in 0..=8 {
                for j in 0..=8 - i {
                    let (s, t) = (i as f64 / 8.0, j as f64 / 8.0);
                    let p = add(*a, add(mul(sub(*b, *a), s), mul(sub(*c, *a), t)));
                    worst = worst.max(dist(p));
                }
            }
            for p in [a, b, c] {
                let phi = p[2].atan2(p[0].hypot(p[1]) - big_r);
                tube.insert((phi * 1e6).round() as i64);
            }
        }
        (worst, tube.len())
    }

    fn whole_torus(big_r: f64, small_r: f64) -> Body {
        let surf = Torus::new([0.0; 3], [0.0, 0.0, 1.0], big_r, small_r, [1.0, 0.0, 0.0]);
        Body {
            faces: vec![face(Surface::Torus(surf), vec![])],
            transform: None,
        }
    }

    #[test]
    fn whole_torus_takes_its_tolerance_from_its_size() {
        // a face without loops has no loop vertices: the body's size must
        // come from its surface, not be taken as zero
        let (big_r, small_r) = (0.2232, 0.007);
        let mut tess = Tessellator::new(1e-4);
        tess.body(&whole_torus(big_r, small_r));
        let side = 2.0 * (big_r + small_r);
        let want = 1e-3 * (2.0 * side * side + 4.0 * small_r * small_r).sqrt();
        assert!(
            (tess.tol - want).abs() < 0.02 * want,
            "tolerance {} want {want}",
            tess.tol
        );
    }

    #[test]
    fn whole_torus_is_refined_to_its_tolerance_only() {
        // R 20 mm, r 4 mm at 0.1 mm (more than 0.1 % of its size): with 32
        // steps round the tube, 39 along the ring keep the sides and the
        // diagonals of the cells within 0.1 mm (four forced rounds and
        // bisection made it 3,264 triangles)
        let (big_r, small_r) = (0.02, 0.004);
        let tris = Tessellator::new(1e-4).body(&whole_torus(big_r, small_r));
        let (worst, tube) = torus_fit(&tris, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        // never fewer than 32 steps a turn
        assert!(tube >= 32, "{tube} tube angles");
        assert!(tris.len() <= 2 * 32 * 40, "{} triangles", tris.len());
    }

    #[test]
    fn whole_small_sphere_keeps_sixteen_steps_a_side() {
        // a 2 mm ball at 0.1 mm would need far fewer; the reference draws
        // such balls finer than that, so the forced rounds' 16 x 16 stays
        // (less the triangles without width at the poles, two corners of
        // each in the pole)
        let f = face(
            Surface::Sphere(Sphere::new(
                [0.0; 3],
                0.001,
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
            )),
            vec![],
        );
        let tris = Tessellator::new(1e-4).body(&Body {
            faces: vec![f],
            transform: None,
        });
        assert_eq!(tris.len(), 2 * 16 * 16 - 2 * 16);
        assert!(
            tris.iter()
                .all(|t| length(cross(sub(t[1], t[0]), sub(t[2], t[0]))) > 0.0)
        );
    }

    #[test]
    fn stretched_parameters_refine_on_the_surface() {
        // a torus whose ring (0.05) is far smaller than its tube (10): u is
        // the angle times 0.05, so the surface is 200 times longer in u than
        // its uv; round uv triangles would be slivers on it
        let f = face(
            Surface::Torus(Torus::new(
                [0.0; 3],
                [0.0, 0.0, 1.0],
                0.05,
                10.0,
                [1.0, 0.0, 0.0],
            )),
            vec![],
        );
        let mut tess = Tessellator::new(0.01);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.capped_faces, 0);
        // about 29 000 (both sheets of what is nearly a sphere of radius 10);
        // stretched uv triangles reached the per-face limit
        assert!(tris.len() < 40_000, "{} triangles", tris.len());
    }

    #[test]
    fn reversed_face_faces_down() {
        let mut f = face(
            Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])),
            vec![square(1.0)],
        );
        let up = |tris: &[Tri]| {
            tris.iter()
                .all(|[a, b, c]| cross(sub(*b, *a), sub(*c, *a))[2] > 0.0)
        };
        assert!(up(&Tessellator::new(1e-4).face(&f).unwrap()));
        // a reversed face (its loop then runs the other way round in ACIS,
        // but the sense alone decides here)
        f.reversed = true;
        let tris = Tessellator::new(1e-4).face(&f).unwrap();
        assert!(
            tris.iter()
                .all(|[a, b, c]| cross(sub(*b, *a), sub(*c, *a))[2] < 0.0)
        );
    }

    #[test]
    fn sphere_cap_closes_on_the_face_side() {
        let sphere =
            || Surface::Sphere(Sphere::new([0.0; 3], 1.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
        let r = 0.75f64.sqrt();
        // the loop runs counter-clockwise seen from above: the face is the
        // cap inside it, the north one (area 2 pi r h, h = 0.5)
        let north = face(sphere(), vec![vec![(circle_edge(0, 0.5, r), false)]]);
        let tris = Tessellator::new(1e-4).face(&north).unwrap();
        assert!(
            (total_area(&tris) - PI).abs() < 0.01 * PI,
            "{}",
            total_area(&tris)
        );
        assert!(tris.iter().flatten().all(|p| p[2] >= 0.5 - 1e-9));
        // run the other way: everything south of it
        let south = face(sphere(), vec![vec![(circle_edge(1, 0.5, r), true)]]);
        let tris = Tessellator::new(1e-4).face(&south).unwrap();
        assert!(
            (total_area(&tris) - 3.0 * PI).abs() < 0.01 * 3.0 * PI,
            "{}",
            total_area(&tris)
        );
        // outward: the triangles face away from the centre
        for [a, b, c] in &tris {
            let n = cross(sub(*b, *a), sub(*c, *a));
            assert!(dot(n, add(add(*a, *b), *c)) > 0.0);
        }
    }

    /// A spindle torus (tube radius 2 > ring radius 1) meets its axis in two
    /// points, at z = +-sqrt(3). A face bounded by a circle near one of them
    /// and ending in it (a vertex-only loop), on the outer part, as in a
    /// glide's dome (minor radius negative: the surface is reversed). It
    /// was filled flat from its circle: the torus had no pole to close over.
    ///
    /// At 1e-4 (a quarter of a thousandth of the dome's width) refinement
    /// stalls at about twice the tolerance near the apex, where the
    /// torus's metric, which the flips use quad by quad, shrinks to nothing
    /// round the axis; in plain uv it converges. 1e-3 converges.
    #[test]
    fn spindle_torus_cap_closes_at_its_apex() {
        let (big_r, small_r, tol) = (1.0f64, 2.0f64, 1e-3);
        // the lower pole, the loop counter-clockwise seen from above; the
        // upper one mirrored, the loop the other way round
        for (sign, index) in [(-1.0f64, 0), (1.0, 2)] {
            let z = 1.9 * sign;
            let ph0 = sign * (-((small_r * small_r - z * z).sqrt()) / small_r).acos();
            let r = big_r + small_r * ph0.cos();
            let apex = [0.0, 0.0, sign * 3.0f64.sqrt()];
            let point = Rc::new(Edge {
                index: index + 1,
                start: apex,
                end: apex,
                t0: 0.0,
                t1: 0.0,
                curve: None,
                reversed: false,
                curve_lost: false,
            });
            let mut f = face(
                Surface::Torus(Torus::new(
                    [0.0; 3],
                    [0.0, 0.0, 1.0],
                    big_r,
                    -small_r,
                    [1.0, 0.0, 0.0],
                )),
                vec![
                    vec![(circle_edge(index, z, r), sign > 0.0)],
                    vec![(point, false)],
                ],
            );
            f.surface_reversed = true;
            // at 1e-4 the face stalls (see above), which is told apart
            // from the triangle limit. This pins the known weakness of the
            // metric at a torus pole, not wanted behaviour: once the face
            // converges at 1e-4, this has to change (and the test can run
            // at 1e-4 instead)
            let mut fine = Tessellator::new(1e-4);
            fine.face(&f).unwrap();
            let counts = (fine.limited_faces, fine.stalled_faces, fine.rounds_faces);
            assert_eq!((fine.capped_faces, counts), (1, (0, 1, 0)));
            let mut tess = Tessellator::new(tol);
            let tris = tess.face(&f).unwrap();
            assert_eq!((tess.approximated_faces, tess.capped_faces), (0, 0));
            let tip = tris
                .iter()
                .flatten()
                .map(|p| p[2] * -sign)
                .fold(f64::MIN, f64::max);
            assert!((tip + sign * apex[2]).abs() < 1e-9, "tip {tip}");
            // 2 pi r * integral of (R + r cos ph) dph from the apex to the circle
            let ph_apex = (-big_r / small_r).acos();
            let prim = |ph: f64| big_r * ph + small_r * ph.sin();
            let want = TAU * small_r * (prim(ph0.abs()) - prim(ph_apex)).abs();
            let got = total_area(&tris);
            assert!((got - want).abs() < 0.01 * want, "{got} != {want}");
            let (lo, hi) = (z.min(apex[2]), z.max(apex[2]));
            for p in tris.iter().flatten() {
                let rho = p[0].hypot(p[1]);
                let on = (rho - (big_r + small_r * p[2].atan2(rho - big_r).cos())).abs();
                assert!(on < 1e-9 && p[2] >= lo - 1e-9 && p[2] <= hi + 1e-9);
            }
        }
    }

    /// A circle (or arc from angle t0 to t1) round `normal` through
    /// `center + major`.
    fn ring(index: usize, center: Vec3, normal: Vec3, major: Vec3, t0: f64, t1: f64) -> Rc<Edge> {
        let curve = Curve::ellipse(center, normal, major, 1.0);
        Rc::new(Edge {
            index,
            start: curve.eval(t0),
            end: curve.eval(t1),
            t0,
            t1,
            curve: Some(curve),
            reversed: false,
            curve_lost: false,
        })
    }

    /// A hemisphere bounded by a great circle through the sphere's poles:
    /// two half circles, each from one pole to the other (a knob's tip on
    /// a pin across the sphere's axis). The loop ends on a pole, and that
    /// pole's segment ran to the first point's u corrected the wrong way
    /// round (by a period too far whenever the meridians were more than
    /// half a period apart, after unwrapping): the face became the whole
    /// sphere plus the hemisphere (three times the area), half inside out.
    /// In many orientations: where the seam falls decides.
    #[test]
    fn hemisphere_bounded_through_the_poles() {
        let r = 2.4;
        let c = [2.0, -1.6, 550.0];
        let mut bad = vec![];
        for k in 0..24 {
            let (a, b, phi) = (k as f64 * 0.37, k as f64 * 0.23, k as f64 * 0.61);
            let z = [a.sin() * b.cos(), a.sin() * b.sin(), a.cos()];
            let x0 = normalize(cross(
                z,
                if z[0].abs() < 0.9 {
                    [1.0, 0.0, 0.0]
                } else {
                    [0.0, 1.0, 0.0]
                },
            ));
            let sphere = Surface::Sphere(Sphere::new(c, r, x0, z));
            // the circle's plane holds the axis; the face lies towards `n`
            let x1 = add(mul(x0, phi.cos()), mul(cross(z, x0), phi.sin()));
            let n = cross(z, x1);
            let curve = Curve::ellipse(c, n, mul(z, r), 1.0);
            let half = |index: usize, t0: f64| {
                Rc::new(Edge {
                    index,
                    start: curve.eval(t0),
                    end: curve.eval(t0 + PI),
                    t0,
                    t1: t0 + PI,
                    curve: Some(curve.clone()),
                    reversed: false,
                    curve_lost: false,
                })
            };
            let f = face(
                sphere,
                vec![vec![(half(0, 0.0), false), (half(1, PI), false)]],
            );
            let tris = Tessellator::new(1e-2).face(&f).unwrap();
            let area = total_area(&tris);
            let side = tris.iter().flatten().all(|p| dot(sub(*p, c), n) >= -1e-6);
            let outward = tris.iter().all(|[p, q, s]| {
                let m = cross(sub(*q, *p), sub(*s, *p));
                length(m) < 1e-12 || dot(m, sub(add(add(*p, *q), *s), mul(c, 3.0))) > 0.0
            });
            let want = TAU * r * r;
            if (area - want).abs() > 0.01 * want || !side || !outward {
                bad.push((k, area / want, side, outward));
            }
        }
        assert!(
            bad.is_empty(),
            "(case, area / hemisphere, side, outward): {bad:?}"
        );
    }

    /// A sphere a cylinder of radius a runs through along x: the face has
    /// two holes and no outer loop, and the hole round -x lies across the
    /// sphere's seam. The holes were taken for the face: one cap was left.
    #[test]
    fn sphere_with_two_holes_and_no_outer_loop() {
        let (r, a) = (1.0f64, 0.25f64);
        let x = (r * r - a * a).sqrt();
        // seen from outside, a hole runs clockwise: round the inward axis
        let holes = [1.0, -1.0].map(|s| {
            vec![(
                ring(
                    usize::from(s < 0.0),
                    [s * x, 0.0, 0.0],
                    [-s, 0.0, 0.0],
                    [0.0, 0.0, a],
                    0.0,
                    TAU,
                ),
                false,
            )]
        });
        let f = face(
            Surface::Sphere(Sphere::new([0.0; 3], r, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0])),
            holes.to_vec(),
        );
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.face(&f).unwrap();
        assert_eq!((tess.degraded_faces, tess.approximated_faces), (0, 0));
        let want = 4.0 * PI * r * r - 2.0 * TAU * r * (r - x);
        let got = total_area(&tris);
        assert!((got - want).abs() < 0.005 * want, "{got} != {want}");
        for [p, q, s] in &tris {
            let n = cross(sub(*q, *p), sub(*s, *p));
            assert!(dot(n, add(add(*p, *q), *s)) > -1e-12, "facing in");
            // nothing inside a hole
            assert!([p, q, s].iter().any(|c| c[0].abs() <= x + 1e-9));
        }
        let top = tris.iter().flatten().map(|p| p[2]).fold(f64::MIN, f64::max);
        assert!((top - r).abs() < 1e-9);
    }

    /// A cylinder band with a hole that covers the band's widest-sampled
    /// stretch (a short arc of its bottom loop, where the seam was cut): the
    /// cut must go round the hole, or the hole comes out half outside the
    /// band and is lost.
    #[test]
    fn band_is_not_cut_open_through_a_hole() {
        let deg = PI / 180.0;
        let (z, axis, major) = ([0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
        let at = |h: f64| [0.0, 0.0, h];
        let ruling = |i: usize, ang: f64, h0: f64, h1: f64| {
            let (c, s) = (ang.cos(), ang.sin());
            line_edge(i, [c, s, h0], [c, s, h1])
        };
        // bottom runs counter-clockwise seen from above, the top back
        let bottom: Loop = vec![
            (
                ring(0, at(0.0), axis, major, -15.0 * deg, 15.0 * deg),
                false,
            ),
            (
                ring(1, at(0.0), axis, major, 15.0 * deg, 345.0 * deg),
                false,
            ),
        ];
        let top: Loop = vec![
            (ring(3, at(1.0), z, major, 15.0 * deg, 345.0 * deg), true),
            (ring(2, at(1.0), z, major, -15.0 * deg, 15.0 * deg), true),
        ];
        // u -20..20 degrees, height 0.4..0.6; clockwise seen from outside
        let (u0, u1) = (-20.0 * deg, 20.0 * deg);
        let hole: Loop = vec![
            (ring(4, at(0.6), axis, major, u0, u1), false),
            (ruling(5, u1, 0.6, 0.4), false),
            (ring(6, at(0.4), axis, major, u0, u1), true),
            (ruling(7, u0, 0.4, 0.6), false),
        ];
        let surf = Surface::Cone(Cone::new([0.0; 3], z, major, 1.0, 0.0, 1.0));
        let f = face(surf, vec![bottom, top, hole]);
        let mut tess = Tessellator::new(1e-3);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.degraded_faces, 0);
        let want = TAU - 40.0 * deg * 0.2;
        let got = total_area(&tris);
        assert!((got - want).abs() < 0.002 * want, "{got} != {want}");
        for t in &tris {
            let c = mul(add(add(t[0], t[1]), t[2]), 1.0 / 3.0);
            let ang = c[1].atan2(c[0]);
            assert!(!(ang.abs() < 18.0 * deg && (0.42..0.58).contains(&c[2])));
        }
    }

    /// A torus round the z axis, R `big_r`, r `small_r`.
    fn torus_surf(big_r: f64, small_r: f64) -> Surface {
        Surface::Torus(Torus::new(
            [0.0; 3],
            [0.0, 0.0, 1.0],
            big_r,
            small_r,
            [1.0, 0.0, 0.0],
        ))
    }

    /// The tube circle (or arc from tube angle p0 to p1) at ring angle
    /// `theta`, running the way the tube angle grows.
    fn tube_arc(index: usize, big_r: f64, small_r: f64, theta: f64, p0: f64, p1: f64) -> Rc<Edge> {
        let (c, s) = (theta.cos(), theta.sin());
        closing(ring(
            index,
            [big_r * c, big_r * s, 0.0],
            [s, -c, 0.0],
            [small_r * c, small_r * s, 0.0],
            p0,
            p1,
        ))
    }

    /// The edge, a closed one ending in its start (one vertex, as read).
    fn closing(e: Rc<Edge>) -> Rc<Edge> {
        if e.t1 - e.t0 < TAU - 1e-12 {
            return e;
        }
        let mut e = (*e).clone();
        e.end = e.start;
        Rc::new(e)
    }

    /// The ring circle (or arc from ring angle t0 to t1) at tube angle
    /// `phi`, running the way the ring angle grows.
    fn ring_arc(index: usize, big_r: f64, small_r: f64, phi: f64, t0: f64, t1: f64) -> Rc<Edge> {
        let z = [0.0, 0.0, 1.0];
        let rad = big_r + small_r * phi.cos();
        closing(ring(
            index,
            [0.0, 0.0, small_r * phi.sin()],
            z,
            [rad, 0.0, 0.0],
            t0,
            t1,
        ))
    }

    /// The mesh's edges used by one triangle only, both ends passing `on`,
    /// as the bits of their ends (in order).
    fn open_edges(tris: &[Tri], on: impl Fn(Vec3) -> bool) -> HashSet<[[u64; 3]; 2]> {
        let mut uses: HashMap<[[u64; 3]; 2], usize> = HashMap::new();
        for t in tris {
            for i in 0..3 {
                let (a, b) = (t[i].map(f64::to_bits), t[(i + 1) % 3].map(f64::to_bits));
                *uses.entry(if a < b { [a, b] } else { [b, a] }).or_default() += 1;
            }
        }
        uses.into_iter()
            .filter(|(e, n)| *n == 1 && e.iter().all(|p| on(p.map(f64::from_bits))))
            .map(|(e, _)| e)
            .collect()
    }

    /// A pipe elbow, R 40 mm, r 11 mm, 81 degrees round, at 0.1 mm: the
    /// band between two tube circles. Started from its boundary, bisection
    /// split the ring and the tube alike, adding rows round the tube where
    /// only the ring needed them: 3,238 triangles. A grid in the face's
    /// parameters, its rows and columns sized for the tolerance each way,
    /// needs a third of that (1,088).
    #[test]
    fn torus_band_between_tube_circles_is_a_grid() {
        let (big_r, small_r, sweep) = (0.04, 0.011, 81f64.to_radians());
        let f = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(tube_arc(0, big_r, small_r, 0.0, 0.0, TAU), true)],
                vec![(tube_arc(1, big_r, small_r, sweep, 0.0, TAU), false)],
            ],
        );
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.degraded_faces, 0);
        let want = sweep * big_r * TAU * small_r;
        let got = total_area(&tris);
        assert!((got - want).abs() < 0.005 * want, "{got} != {want}");
        let (worst, _) = torus_fit(&tris, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        assert!(tris.len() <= 1_300, "{} triangles", tris.len());
    }

    /// The elbow and the pipe it continues share their circle: the band's
    /// grid ends in exactly the circle's points, and each of its segments
    /// is a side of one triangle on either face.
    #[test]
    fn torus_band_and_its_pipe_share_their_circle() {
        let (big_r, small_r, sweep) = (0.04, 0.011, 81f64.to_radians());
        let circle = tube_arc(0, big_r, small_r, 0.0, 0.0, TAU);
        let band = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(circle.clone(), true)],
                vec![(tube_arc(1, big_r, small_r, sweep, 0.0, TAU), false)],
            ],
        );
        // the pipe runs from the circle (in the plane y = 0) to y = -0.1
        let far = closing(ring(
            2,
            [big_r, -0.1, 0.0],
            [0.0, -1.0, 0.0],
            [small_r, 0.0, 0.0],
            0.0,
            TAU,
        ));
        let pipe = face(
            Surface::Cone(Cone::new(
                [big_r, 0.0, 0.0],
                [0.0, -1.0, 0.0],
                [small_r, 0.0, 0.0],
                1.0,
                0.0,
                1.0,
            )),
            vec![vec![(circle, false)], vec![(far, true)]],
        );
        let mut tess = Tessellator::new(1e-4);
        let a = tess.face(&band).unwrap();
        let b = tess.face(&pipe).unwrap();
        let want = 0.1 * TAU * small_r;
        assert!(
            (total_area(&b) - want).abs() < 0.005 * want,
            "pipe area {}",
            total_area(&b)
        );
        let on = |p: Vec3| p[1].abs() < 1e-12;
        let (ea, eb) = (open_edges(&a, on), open_edges(&b, on));
        assert!(ea.len() >= 8);
        assert_eq!(ea, eb);
    }

    /// The round of a table top's edge, R 0.5 m, r 3 mm, 60 degrees of it
    /// at 0.1 mm: bounded by two ring arcs and two tube arcs. Bisection left
    /// it 0.102 mm off the torus; gridded, it keeps the 0.1 mm (512
    /// triangles) and shares its top arc with the flat top exactly.
    #[test]
    fn torus_patch_between_parameter_lines_is_a_grid() {
        let (big_r, small_r, sweep) = (0.5, 0.003, 60f64.to_radians());
        let top = ring_arc(2, big_r, small_r, FRAC_PI_2, 0.0, sweep);
        let patch = face(
            torus_surf(big_r, small_r),
            vec![vec![
                (ring_arc(0, big_r, small_r, 0.0, 0.0, sweep), false),
                (tube_arc(1, big_r, small_r, sweep, 0.0, FRAC_PI_2), false),
                (top.clone(), true),
                (tube_arc(3, big_r, small_r, 0.0, 0.0, FRAC_PI_2), true),
            ]],
        );
        let (c, s) = (sweep.cos(), sweep.sin());
        let at = [0.0, 0.0, small_r];
        let flat = face(
            Surface::Plane(Plane::new(at, [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])),
            vec![vec![
                (line_edge(4, at, [big_r, 0.0, small_r]), false),
                (top, false),
                (line_edge(5, [big_r * c, big_r * s, small_r], at), false),
            ]],
        );
        let mut tess = Tessellator::new(1e-4);
        let a = tess.face(&patch).unwrap();
        let b = tess.face(&flat).unwrap();
        assert_eq!(tess.degraded_faces, 0);
        let want = sweep * small_r * (big_r * FRAC_PI_2 + small_r);
        let got = total_area(&a);
        assert!((got - want).abs() < 0.005 * want, "{got} != {want}");
        let (worst, _) = torus_fit(&a, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        assert!(a.len() <= 600, "{} triangles", a.len());
        let want = sweep / 2.0 * big_r * big_r;
        assert!(
            (total_area(&b) - want).abs() < 0.005 * want,
            "top area {}",
            total_area(&b)
        );
        let on = |p: Vec3| (p[2] - small_r).abs() < 1e-12 && p[0].hypot(p[1]) > 0.99 * big_r;
        let (ea, eb) = (open_edges(&a, on), open_edges(&b, on));
        assert!(ea.len() >= 8);
        assert_eq!(ea, eb);
    }

    /// A disc's rounded rim, R 0.3 m, r 5 mm, a quarter round the tube
    /// at 0.1 mm: the band between two ring circles, sharing its top
    /// circle with the disc. Bisection: 7,420 triangles; gridded: 2,852.
    #[test]
    fn torus_band_between_ring_circles_is_a_grid() {
        let (big_r, small_r) = (0.3, 0.005);
        let top = ring_arc(1, big_r, small_r, FRAC_PI_2, 0.0, TAU);
        let rim = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(ring_arc(0, big_r, small_r, 0.0, 0.0, TAU), false)],
                vec![(top.clone(), true)],
            ],
        );
        let disc = face(
            Surface::Plane(Plane::new(
                [0.0, 0.0, small_r],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
            )),
            vec![vec![(top, false)]],
        );
        let mut tess = Tessellator::new(1e-4);
        let a = tess.face(&rim).unwrap();
        let b = tess.face(&disc).unwrap();
        assert_eq!(tess.degraded_faces, 0);
        let want = TAU * small_r * (big_r * FRAC_PI_2 + small_r);
        let got = total_area(&a);
        assert!((got - want).abs() < 0.005 * want, "{got} != {want}");
        let (worst, _) = torus_fit(&a, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        assert!(a.len() <= 3_400, "{} triangles", a.len());
        let on = |p: Vec3| (p[2] - small_r).abs() < 1e-12 && p[0].hypot(p[1]) > 0.99 * big_r;
        let (ea, eb) = (open_edges(&a, on), open_edges(&b, on));
        assert!(ea.len() >= 8);
        assert_eq!(ea, eb);
    }

    /// A column foot's rounded rim, R 248 mm, r 2 mm, a quarter round the
    /// tube at 0.1 mm. The grid's cells were sized to the tolerance by a
    /// second-order estimate; the ladders' diagonals came out 0.06 % over
    /// it, refinement split them, and the splits' new triangles went on
    /// splitting: 6,912 triangles from a start of 1,282.
    #[test]
    fn torus_grid_start_is_not_split_by_refinement() {
        let (big_r, small_r) = (0.248, 0.002);
        let rim = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(ring_arc(0, big_r, small_r, 0.0, 0.0, TAU), false)],
                vec![(ring_arc(1, big_r, small_r, FRAC_PI_2, 0.0, TAU), true)],
            ],
        );
        let tris = Tessellator::new(1e-4).face(&rim).unwrap();
        let (worst, _) = torus_fit(&tris, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        assert!(tris.len() <= 2_000, "{} triangles", tris.len());
    }

    /// A rim (R 0.3 m, r 5 mm, a quarter round the tube, 0.1 mm) whose top
    /// loop is given as `top`, against the disc that shares it: the
    /// triangles, checked within the tolerance, of the area, and sharing
    /// the disc's points on the circle exactly.
    fn rim_with_top(top: Vec<Rc<Edge>>, finer: bool) -> Vec<Tri> {
        let (big_r, small_r) = (0.3, 0.005);
        let rim = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(ring_arc(0, big_r, small_r, 0.0, 0.0, TAU), false)],
                top.iter().rev().map(|e| (e.clone(), true)).collect(),
            ],
        );
        let disc = face(
            Surface::Plane(Plane::new(
                [0.0, 0.0, small_r],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
            )),
            vec![top.iter().map(|e| (e.clone(), false)).collect()],
        );
        let mut tess = Tessellator::new(1e-4);
        if finer {
            for e in &top {
                tess.edge_tol.insert(e.index, 1e-4 / 16.0);
            }
        }
        let a = tess.face(&rim).unwrap();
        let b = tess.face(&disc).unwrap();
        assert_eq!((tess.degraded_faces, tess.capped_faces), (0, 0));
        let want = TAU * small_r * (big_r * FRAC_PI_2 + small_r);
        let got = total_area(&a);
        assert!((got - want).abs() < 0.005 * want, "{got} != {want}");
        let (worst, _) = torus_fit(&a, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        let on = |p: Vec3| (p[2] - small_r).abs() < 1e-12 && p[0].hypot(p[1]) > 0.99 * big_r;
        assert_eq!(open_edges(&a, on), open_edges(&b, on));
        a
    }

    /// The rim's top circle starting 0.3 rad round from the bottom one's
    /// start: its points fall between the grid's, and the ladder to it is
    /// sized for that. A start flipped towards Delaunay grew to 6,400.
    #[test]
    fn torus_rim_with_its_loops_out_of_phase_is_a_grid() {
        let (big_r, small_r) = (0.3, 0.005);
        let top = vec![ring_arc(1, big_r, small_r, FRAC_PI_2, 0.3, 0.3 + TAU)];
        let n = rim_with_top(top, false).len();
        assert!(n <= 3_000, "{n} triangles");
    }

    /// The rim's top loop in three arcs (other points than the bottom
    /// circle's); flipped, the start grew to 8,730.
    #[test]
    fn torus_rim_with_a_loop_of_three_arcs_is_a_grid() {
        let (big_r, small_r) = (0.3, 0.005);
        let first = ring_arc(1, big_r, small_r, FRAC_PI_2, 0.0, 2.1);
        let mut last = (*ring_arc(3, big_r, small_r, FRAC_PI_2, 4.0, TAU)).clone();
        last.end = first.start;
        let top = vec![
            first,
            ring_arc(2, big_r, small_r, FRAC_PI_2, 2.1, 4.0),
            Rc::new(last),
        ];
        let n = rim_with_top(top, false).len();
        assert!(n <= 3_000, "{n} triangles");
    }

    /// The rim's top circle sampled 16 times finer than the bottom one (as
    /// a neighbour's tighter tolerance makes it); flipped, 13,440.
    #[test]
    fn torus_rim_with_a_finer_loop_is_a_grid() {
        let (big_r, small_r) = (0.3, 0.005);
        let top = vec![ring_arc(1, big_r, small_r, FRAC_PI_2, 0.0, TAU)];
        let n = rim_with_top(top, true).len();
        assert!(n <= 3_400, "{n} triangles");
    }

    /// The elbow of `torus_band_between_tube_circles_is_a_grid` with its
    /// circles starting half a radian round the tube from the outer
    /// equator: the cells' deviation is measured at the equators too, so
    /// refinement has nothing to split.
    #[test]
    fn torus_elbow_starting_off_the_equator_is_not_refined() {
        let (big_r, small_r, sweep) = (0.04, 0.011, 81f64.to_radians());
        let f = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(tube_arc(0, big_r, small_r, 0.0, 0.5, 0.5 + TAU), true)],
                vec![(tube_arc(1, big_r, small_r, sweep, 0.5, 0.5 + TAU), false)],
            ],
        );
        let tris = Tessellator::new(1e-4).face(&f).unwrap();
        let (worst, _) = torus_fit(&tris, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
        assert!(tris.len() <= 1_088, "{} triangles", tris.len());
    }

    /// A grid start (ladders between rows whose points are offset half a
    /// step, as between two loops out of phase; R 248 mm, r 2 mm, a quarter
    /// of the ring by a quarter of the tube at 0.1 mm) with two edges just
    /// over the tolerance. Refinement split them, then flipped the whole face
    /// towards Delaunay, which joined points further apart than a cell, and
    /// those split in turn: 260 triangles became 448. Split only, it keeps
    /// the grid: 262.
    #[test]
    fn grid_start_is_refined_by_splitting_only() {
        let (big_r, small_r) = (0.248, 0.002);
        let surf = torus_surf(big_r, small_r);
        let (nu, nv) = (32, 4);
        let (w, h) = (big_r * TAU / 4.0, small_r * FRAC_PI_2);
        let (mut uv, mut rows) = (vec![], vec![]);
        for j in 0..=nv {
            let first = uv.len();
            let v = h * j as f64 / nv as f64;
            let off = if j % 2 == 1 { 0.5 } else { 0.0 };
            uv.push([0.0, v]);
            for i in 0..nu {
                let x = (i as f64 + off) / nu as f64;
                if x > 0.0 {
                    uv.push([w * x, v]);
                }
            }
            uv.push([w, v]);
            rows.push((first..uv.len()).collect::<Vec<usize>>());
        }
        let xyz: Vec<Vec3> = uv.iter().map(|q| surf.eval(q[0], q[1])).collect();
        let (mut tris, mut boundary) = (vec![], HashSet::new());
        let mut side = |x: usize, y: usize| {
            boundary.insert((x.min(y), x.max(y)));
        };
        for r in [&rows[0], &rows[nv]] {
            for p in r.windows(2) {
                side(p[0], p[1]);
            }
        }
        for p in rows.windows(2) {
            side(p[0][0], p[1][0]);
            side(p[0][p[0].len() - 1], p[1][p[1].len() - 1]);
            ladder(&p[0], &p[1], |i| uv[i][0], &mut tris);
        }
        assert_eq!(tris.len(), 260);
        let mut tess = Tessellator::new(1e-4);
        let out = tess.refine(&surf, (uv, xyz, tris, boundary), 0, true);
        assert_eq!(tess.capped_faces, 0);
        assert!(out.len() <= 270, "{} triangles", out.len());
    }

    /// The rounded edge of a plate's curved outline (R 0.8 m, 2.3 rad of
    /// it, r 3 mm, a quarter round the tube) at the 2.24 mm tolerance of a
    /// 2.2 m plate: one step across keeps the round's chord within it, so
    /// the two ring arcs are joined directly. Refined, the ladder's
    /// diagonals measured the ring arcs' own sag, and the points added
    /// across the strip folded it: 18 % (upper quarter) and 17 % (lower)
    /// larger than the surface. Left as it is: the round's chord (0.90 of
    /// its area), within 1.05 tolerances of the torus.
    #[test]
    fn narrow_round_strip_is_not_refined_into_folds() {
        let (big_r, small_r, sweep, tol) = (0.8, 0.003, 2.3, 2.24e-3);
        for (p0, p1) in [(0.0, FRAC_PI_2), (-FRAC_PI_2, 0.0)] {
            let f = face(
                torus_surf(big_r, small_r),
                vec![vec![
                    (ring_arc(0, big_r, small_r, p0, 0.0, sweep), false),
                    (tube_arc(1, big_r, small_r, sweep, p0, p1), false),
                    (ring_arc(2, big_r, small_r, p1, 0.0, sweep), true),
                    (tube_arc(3, big_r, small_r, 0.0, p0, p1), true),
                ]],
            );
            let mut tess = Tessellator::new(tol);
            let tris = tess.face(&f).unwrap();
            assert_eq!(tess.capped_faces, 0);
            let want = small_r * sweep * (big_r * (p1 - p0) + small_r * (p1.sin() - p0.sin()));
            let ratio = total_area(&tris) / want;
            assert!((0.89..=1.001).contains(&ratio), "{p0}..{p1}: area {ratio}");
            let (worst, _) = torus_fit(&tris, big_r, small_r);
            assert!(worst <= 1.05 * tol, "{p0}..{p1}: {}", worst / tol);
        }
    }

    /// A quarter round of a torus round the z axis (R `big_r`, r `small_r`,
    /// tube angles `p0..p1`, ring angles 0..`sweep`) as one face at `tol`
    /// (a body's, the absolute tolerance 0.1 mm): its triangles, and their
    /// area over the round's.
    fn round_strip(
        big_r: f64,
        small_r: f64,
        sweep: f64,
        (p0, p1): (f64, f64),
        tol: f64,
        finer_top: bool,
    ) -> (Vec<Tri>, f64, Tessellator) {
        let f = face(
            torus_surf(big_r, small_r),
            vec![vec![
                (ring_arc(0, big_r, small_r, p0, 0.0, sweep), false),
                (tube_arc(1, big_r, small_r, sweep, p0, p1), false),
                (ring_arc(2, big_r, small_r, p1, 0.0, sweep), true),
                (tube_arc(3, big_r, small_r, 0.0, p0, p1), true),
            ]],
        );
        let mut tess = Tessellator::new(1e-4);
        tess.tol = tol;
        if finer_top {
            tess.edge_tol.insert(2, tol / 3.0);
        }
        let tris = tess.face(&f).unwrap();
        let want = small_r * sweep * (big_r * (p1 - p0) + small_r * (p1.sin() - p0.sin()));
        let ratio = total_area(&tris) / want;
        (tris, ratio, tess)
    }

    /// Triangles of a torus face whose normal turns against the surface's
    /// (away from the tube's centre line, or towards it, whichever fewer
    /// triangles do).
    fn turned_on_torus(tris: &[Tri], big_r: f64) -> usize {
        let (mut out, mut inward) = (0, 0);
        for [a, b, c] in tris {
            let m = mul(add(add(*a, *b), *c), 1.0 / 3.0);
            let phi = m[1].atan2(m[0]);
            let centre = [big_r * phi.cos(), big_r * phi.sin(), 0.0];
            if dot(cross(sub(*b, *a), sub(*c, *a)), sub(m, centre)) > 0.0 {
                out += 1;
            } else {
                inward += 1;
            }
        }
        out.min(inward)
    }

    /// The mesh cut by the half plane at ring angle `theta` (a torus round
    /// the z axis): the steps the cut takes across the tube, and how far
    /// the cut lies off the tube at most.
    fn tube_section(tris: &[Tri], big_r: f64, small_r: f64, theta: f64) -> (usize, f64) {
        let n = [-theta.sin(), theta.cos(), 0.0];
        let e = [theta.cos(), theta.sin(), 0.0];
        let mut pts: Vec<[i64; 3]> = vec![];
        let mut worst: f64 = 0.0;
        for t in tris {
            let d: Vec<f64> = t.iter().map(|p| dot(*p, n)).collect();
            let mut cut = vec![];
            for k in 0..3 {
                let (a, b) = (k, (k + 1) % 3);
                if (d[a] < 0.0) != (d[b] < 0.0) {
                    let p = add(t[a], mul(sub(t[b], t[a]), d[a] / (d[a] - d[b])));
                    if dot(p, e) > 0.0 {
                        cut.push(p);
                    }
                }
            }
            if let [p, q] = cut[..] {
                for i in 0..=16 {
                    let x = add(p, mul(sub(q, p), i as f64 / 16.0));
                    worst = worst.max(((x[0].hypot(x[1]) - big_r).hypot(x[2]) - small_r).abs());
                }
                pts.extend([p, q].map(|x| x.map(|c| (c * 1e9).round() as i64)));
            }
        }
        pts.sort();
        pts.dedup();
        // in order round the tube, straight runs counted as one step
        let mut pts: Vec<Vec3> = pts.iter().map(|p| p.map(|c| c as f64 * 1e-9)).collect();
        let phi = |p: &Vec3| p[2].atan2(p[0].hypot(p[1]) - big_r);
        pts.sort_by(|a, b| phi(a).total_cmp(&phi(b)));
        let dirs: Vec<Vec3> = pts
            .windows(2)
            .map(|w| normalize(sub(w[1], w[0])))
            .filter(|d| *d != ZERO)
            .collect();
        let steps = 1 + dirs.windows(2).filter(|d| dot(d[0], d[1]) < 0.9995).count();
        (steps.min(dirs.len()), worst)
    }

    /// A 3 mm rounded edge on a 2.5 m body (R 0.8 m, 2.3 rad of it, at the
    /// body's 0.5 mm): the tolerance alone takes it in two steps across
    /// (45 degrees each); it takes four, its middle within the tolerance
    /// of the round, its area within 1 % of the round's, no triangle
    /// turned.
    #[test]
    fn small_round_on_a_large_body_takes_four_steps_a_quarter() {
        let (big_r, small_r, sweep, tol) = (0.8, 0.003, 2.3, 5e-4);
        for quarter in [(0.0, FRAC_PI_2), (-FRAC_PI_2, 0.0)] {
            let (tris, ratio, _) = round_strip(big_r, small_r, sweep, quarter, tol, false);
            let (steps, sag) = tube_section(&tris, big_r, small_r, sweep / 2.0 + 0.0123);
            assert!(steps >= 4, "{quarter:?}: {steps} steps");
            assert!(sag <= tol, "{quarter:?}: {} mm off", sag * 1e3);
            assert!((0.99..=1.0).contains(&ratio), "{quarter:?}: area {ratio}");
            assert_eq!(turned_on_torus(&tris, big_r), 0, "{quarter:?}");
        }
    }

    /// The rounded edge of an oval plate (R 0.8 m, r 3 mm) at a 2.24 mm
    /// tolerance, its long sides' points at the same ring angles: one step
    /// across, the round's chord (0.90 of its area); with the round's
    /// rows put between the sides' points (where their chords sag 2.2 mm
    /// along the ring, the rows 1.2 mm apart across) it folded to 1.46
    /// times. At the sides' points: within 1 % under the round's area, no
    /// triangle turned.
    #[test]
    fn small_round_at_a_coarse_tolerance_has_rows_at_its_sides_points() {
        let (big_r, small_r, sweep, tol) = (0.8, 0.003, 2.3, 2.24e-3);
        for quarter in [(0.0, FRAC_PI_2), (-FRAC_PI_2, 0.0)] {
            let (tris, ratio, tess) = round_strip(big_r, small_r, sweep, quarter, tol, false);
            assert_eq!(tess.capped_faces, 0);
            let (steps, _) = tube_section(&tris, big_r, small_r, sweep / 2.0 + 0.0123);
            assert!(steps >= 4, "{quarter:?}: {steps} steps");
            assert!((0.99..=1.0).contains(&ratio), "{quarter:?}: area {ratio}");
            assert_eq!(turned_on_torus(&tris, big_r), 0, "{quarter:?}");
        }
    }

    /// A 0.3 mm round on a part at 0.25 mm (R 0.1 m): one step across
    /// keeps it within the absolute tolerance (0.09 mm), so it stays the
    /// one step the tolerance gives. Four rows on such a strip (0.47 mm
    /// across, its sides' chords sagging up to 0.25 mm along the ring) were
    /// a cost without a gain, and on the narrowest strips folded.
    #[test]
    fn round_within_the_absolute_tolerance_keeps_its_steps() {
        let (big_r, small_r, sweep, tol) = (0.1, 0.0003, 1.2, 2.5e-4);
        let (tris, ratio, tess) = round_strip(big_r, small_r, sweep, (0.0, FRAC_PI_2), tol, false);
        let (steps, sag) = tube_section(&tris, big_r, small_r, sweep / 2.0 + 0.0123);
        assert_eq!(steps, 1);
        assert!(sag <= tol, "{} mm", sag * 1e3);
        assert!(ratio > 0.89, "area {ratio}");
        assert_eq!(tess.capped_faces, 0);
    }

    /// The tube angles `p0..p1` of a torus face (ring angles 0..`sweep`)
    /// whose long sides do not have their points at the same places: the
    /// bottom in two arcs split unevenly (at 0.37 of the sweep), the top
    /// sampled three times finer, as a neighbour's tighter tolerance makes
    /// it. At `tol`, the absolute tolerance 0.1 mm: its triangles, their
    /// area over the round's, and the tessellator.
    fn unaligned_strip(
        big_r: f64,
        small_r: f64,
        sweep: f64,
        (p0, p1): (f64, f64),
        tol: f64,
    ) -> (Vec<Tri>, f64, Tessellator) {
        let split = 0.37 * sweep;
        let f = face(
            torus_surf(big_r, small_r),
            vec![vec![
                (ring_arc(0, big_r, small_r, p0, 0.0, split), false),
                (ring_arc(4, big_r, small_r, p0, split, sweep), false),
                (tube_arc(1, big_r, small_r, sweep, p0, p1), false),
                (ring_arc(2, big_r, small_r, p1, 0.0, sweep), true),
                (tube_arc(3, big_r, small_r, 0.0, p0, p1), true),
            ]],
        );
        let mut tess = Tessellator::new(1e-4);
        tess.tol = tol;
        tess.edge_tol.insert(2, tol / 3.0);
        let tris = tess.face(&f).unwrap();
        let want = small_r * sweep * (big_r * (p1 - p0) + small_r * (p1.sin() - p0.sin()));
        let ratio = total_area(&tris) / want;
        (tris, ratio, tess)
    }

    /// A 3 mm round along a half ring (R 0.3 m) in a body 1 m and one
    /// 2.5 m across (the round and a square plate), its tolerance from the
    /// body's size by the conversion's own constants: 0.5 mm, the cap. On
    /// each quarter of the tube the round takes four steps, its section
    /// stays within the tolerance, its area within 1 %, and it turns no
    /// triangle; a change of the deviations, the cap or the round's steps
    /// shows here, not only where the tests set the tolerance by hand.
    #[test]
    fn round_on_a_body_takes_its_tolerance_from_the_body_size() {
        use crate::convert::{COARSEST_M, DEVIATION_M};
        let (big_r, small_r, sweep) = (0.3, 0.003, PI);
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        for size in [1.0, 2.5] {
            // a square plate round the round, its diagonal `size`
            let h = size / 2f64.sqrt() / 2.0;
            let sq = [[-h, -h, 0.0], [h, -h, 0.0], [h, h, 0.0], [-h, h, 0.0]];
            let plate: Loop = (0..4)
                .map(|i| (line_edge(10 + i, sq[i], sq[(i + 1) % 4]), false))
                .collect();
            for q in 0..4 {
                let p0 = -FRAC_PI_2 + q as f64 * FRAC_PI_2;
                let p1 = p0 + FRAC_PI_2;
                let round = face(
                    torus_surf(big_r, small_r),
                    vec![vec![
                        (ring_arc(0, big_r, small_r, p0, 0.0, sweep), false),
                        (tube_arc(1, big_r, small_r, sweep, p0, p1), false),
                        (ring_arc(2, big_r, small_r, p1, 0.0, sweep), true),
                        (tube_arc(3, big_r, small_r, 0.0, p0, p1), true),
                    ]],
                );
                let mut tess = Tessellator::new(DEVIATION_M);
                tess.coarsest = COARSEST_M;
                tess.body(&Body {
                    faces: vec![face(plane.clone(), vec![plate.clone()])],
                    transform: None,
                });
                let what = format!("{size} m, quarter {q}");
                assert!(
                    (tess.tol - 5e-4).abs() < 1e-3 * 5e-4,
                    "{what}: {}",
                    tess.tol
                );
                let tris = tess.body(&Body {
                    faces: vec![face(plane.clone(), vec![plate.clone()]), round],
                    transform: None,
                });
                assert!(
                    (tess.tol - 5e-4).abs() < 1e-3 * 5e-4,
                    "{what}: {}",
                    tess.tol
                );
                // the round's triangles: those off the plate's plane
                let tris: Vec<Tri> = tris
                    .into_iter()
                    .filter(|t| t.iter().any(|p| p[2].abs() > 1e-9))
                    .collect();
                let (steps, off) = tube_section(&tris, big_r, small_r, sweep / 2.0 + 0.0123);
                // (the cut crosses the cells' diagonals: one more)
                assert!((4..=5).contains(&steps), "{what}: {steps} steps");
                assert!(off <= tess.tol, "{what}: {off}");
                let want = small_r * sweep * (big_r * (p1 - p0) + small_r * (p1.sin() - p0.sin()));
                let ratio = total_area(&tris) / want;
                assert!((ratio - 1.0).abs() <= 0.01, "{what}: area {ratio}");
                assert_eq!(turned_on_torus(&tris, big_r), 0, "{what}");
            }
        }
    }

    /// A 3 mm round along a half ring (R 0.397 m, the rounded edge of a
    /// plate's semicircular end) at 0.5 mm, on both outer quarters of the
    /// tube, and along a 0.6 m half ring with its sides sampled differently
    /// (see [`unaligned_strip`]). The tolerance alone asks for as many rows
    /// as the round's steps or more, and the rows stood at the grid's
    /// columns between the sides' points: refined, they came out 1.06 and
    /// 1.05 times the round's area (the unaligned one 0.96). Rows at the
    /// sides' points keep them within 1 %, four steps across, no triangle
    /// turned.
    #[test]
    fn round_with_enough_tolerance_rows_has_rows_at_its_sides_points() {
        let tol = 5e-4;
        for (big_r, q, aligned) in [(0.397, 0, true), (0.397, 1, true), (0.6, 1, false)] {
            let p0 = -FRAC_PI_2 + q as f64 * FRAC_PI_2;
            let span = (p0, p0 + FRAC_PI_2);
            let (tris, ratio) = if aligned {
                let (t, r, _) = round_strip(big_r, 0.003, PI, span, tol, false);
                (t, r)
            } else {
                let (t, r, _) = unaligned_strip(big_r, 0.003, PI, span, tol);
                (t, r)
            };
            let what = format!("R {big_r} quarter {q}");
            let (steps, _) = tube_section(&tris, big_r, 0.003, FRAC_PI_2 + 0.0123);
            assert!(steps >= 4, "{what}: {steps} steps");
            assert!((ratio - 1.0).abs() <= 0.01, "{what}: area {ratio}");
            assert_eq!(turned_on_torus(&tris, big_r), 0, "{what}");
        }
        // a 2 mm round along a 77 mm arc, its outer quarter: the inner
        // side's chords keep the tolerance in 8 steps, the outer side's
        // need 16, and rows at the inner side's points would not keep it
        // near the outer side (rows at the grid's columns: 1.06 times the
        // area, 6 triangles turned). The coarse side's chords sag half a
        // millimetre along the tube, nearly a row's step: the ladders next
        // to it stand a little (1.03)
        let (tris, ratio, tess) = round_strip(0.077, 0.002, 1.81, (-FRAC_PI_2, 0.0), tol, false);
        assert_eq!(turned_on_torus(&tris, 0.077), 0);
        assert!((ratio - 1.0).abs() <= 0.04, "area {ratio}");
        // the ladder puts every row at the inner side's points (the rows
        // there sag least along the strip), the two next to the outer
        // side too, whose chords there keep the tolerance only at the
        // outer side's points: the face lies 1.04 tolerances off and is
        // noted. Rows at the points that keep it (two at the inner
        // side's, two at the outer side's) lie 0.58 tolerances off but
        // stand: 1.057 times the area, 136 triangles instead of 104
        let (worst, _) = torus_fit(&tris, 0.077, 0.002);
        assert!(worst > tol && worst < 1.05 * tol, "{}", worst / tol);
        assert_eq!(tris.len(), 104);
        assert_eq!(tess.unrefined_faces, 1);
    }
    /// A rim round a ring (R 0.4 m unless given) between ring circles at
    /// tube angles `p0` and `p1`, at `tol` (the absolute tolerance 0.1 mm):
    /// the steps a cut across the tube takes, and how far it lies off.
    fn rim_steps(big_r: f64, small_r: f64, (p0, p1): (f64, f64), tol: f64) -> (usize, f64) {
        let rim = face(
            torus_surf(big_r, small_r),
            vec![
                vec![(ring_arc(0, big_r, small_r, p0, 0.0, TAU), false)],
                vec![(ring_arc(1, big_r, small_r, p1, 0.0, TAU), true)],
            ],
        );
        let mut tess = Tessellator::new(1e-4);
        tess.tol = tol;
        let tris = tess.face(&rim).unwrap();
        tube_section(&tris, big_r, small_r, 0.4123)
    }

    /// A rim's quarter round the tube takes a step per sixteenth of a turn
    /// (four) where the tolerance alone would take fewer: a 3 mm round at
    /// 2.24 mm (one step without the floor) and a 10 mm round's inner
    /// quarter at 0.5 mm (six with thirty-seconds); unless a step's chord
    /// keeps the absolute tolerance with fewer: a 0.3 mm round at 0.25 mm
    /// takes one.
    #[test]
    fn rim_takes_a_step_per_sixteenth_turn_within_the_absolute_tolerance() {
        let inner = (FRAC_PI_2, PI);
        assert_eq!(rim_steps(0.4, 0.003, inner, 2.24e-3).0, 4);
        assert_eq!(rim_steps(0.4, 0.01, inner, 5e-4).0, 4);
        let (steps, off) = rim_steps(0.1, 0.0003, (0.0, FRAC_PI_2), 2.5e-4);
        assert_eq!(steps, 1);
        assert!(off <= 2.5e-4, "{off}");
    }

    /// A 10 mm round along a 0.8 m ring at 0.5 mm, either outer quarter of
    /// its tube: 15.7 mm across, more than [`SIDE_ROWS_TOLS`] tolerances,
    /// so the grid's own rows: five steps, the fifth from the ring's sag
    /// (four at the sides' points without the width limit, 0.31 mm off;
    /// six with thirty-seconds of a turn).
    #[test]
    fn wide_round_keeps_the_grids_rows() {
        for q in [(0.0, FRAC_PI_2), (-FRAC_PI_2, 0.0)] {
            let (tris, _, _) = round_strip(0.8, 0.01, 2.3, q, 5e-4, false);
            let (steps, off) = tube_section(&tris, 0.8, 0.01, 2.3 / 2.0 + 0.0123);
            assert_eq!(steps, 5, "{q:?}");
            assert!(off <= 2.5e-4, "{q:?}: {off}");
        }
    }

    /// A 0.5 mm round along a 0.3 m ring at 1 mm, its outer upper quarter,
    /// its sides sampled differently (see [`unaligned_strip`]): narrower
    /// than its sides' chords sag, it keeps triangles turned against the
    /// round whichever way its ladders go (see
    /// [`strip_with_triangles_turned_but_not_folded_is_not_counted`]), but
    /// the side rows' ladders taking the diagonal that faces the surface
    /// turn 11 of its 128, without that 15.
    #[test]
    fn side_rows_ladders_take_the_diagonal_that_faces_the_surface() {
        let (tris, _, _) = unaligned_strip(0.3, 0.0005, 1.9, (0.0, FRAC_PI_2), 1e-3);
        assert_eq!(tris.len(), 128);
        assert!(
            turned_on_torus(&tris, 0.3) <= 11,
            "{}",
            turned_on_torus(&tris, 0.3)
        );
    }

    /// Rounded edges whose long sides do not have their points at the same
    /// places (see [`unaligned_strip`]): rows nearer each side at that
    /// side's points, one ladder between them; on all four quarters of the
    /// tube (the inner ones, where the sides' chords sag towards the face,
    /// too), at two tolerances: four steps across, within 1 % of the
    /// round's area (2 % where the sides' sag is large against the round),
    /// no triangle turned against the surface.
    #[test]
    fn small_round_with_unaligned_sides_has_rows_without_folds() {
        let (big_r, sweep) = (0.3, 1.9);
        for (small_r, tol) in [(0.003, 5e-4), (0.003, 2.24e-3)] {
            for q in 0..4 {
                let p0 = -FRAC_PI_2 + q as f64 * FRAC_PI_2;
                let (tris, ratio, _) =
                    unaligned_strip(big_r, small_r, sweep, (p0, p0 + FRAC_PI_2), tol);
                let what = format!("r {small_r} at {tol}, quarter {q}");
                let (steps, _) = tube_section(&tris, big_r, small_r, sweep / 2.0 + 0.0123);
                assert!(steps >= 4, "{what}: {steps} steps");
                let within = if small_r / tol > 5.0 { 0.01 } else { 0.02 };
                assert!((ratio - 1.0).abs() <= within, "{what}: area {ratio}");
                assert_eq!(turned_on_torus(&tris, big_r), 0, "{what}");
            }
        }
    }

    /// A 0.1 mm round at 0.25 mm, one step across (see [`unaligned_strip`],
    /// R 0.1 m, 0.6 radians of the tube from its bottom outwards): the
    /// sides' chords sag across the strip by more than it is wide, and the
    /// ladder's diagonals by the next point along the ring turned three
    /// triangles against the surface; the other diagonals keep them facing.
    #[test]
    fn one_step_ladder_takes_the_diagonal_that_faces_the_surface() {
        let (tris, _, tess) =
            unaligned_strip(0.1, 1e-4, 0.5, (-FRAC_PI_2, 0.6 - FRAC_PI_2), 2.5e-4);
        assert_eq!(tris.len(), 24, "one step across");
        assert_eq!(tess.unrefined_faces, 0);
        assert_eq!(turned_on_torus(&tris, 0.1), 0);
    }

    /// A round (R `big_r`, r `small_r`, tube angles `p0..p1`, ring angles
    /// 0..2.3) in one body with a square plate whose diagonal is `size`,
    /// its tolerance from the body's size by the conversion's own
    /// constants; `split`: its bottom in two arcs, split at 0.37 of the
    /// sweep (its sides' points then not at the same places). The round's
    /// triangles, the body's tolerance, and their area over the round's.
    fn round_on_plate(
        size: f64,
        big_r: f64,
        small_r: f64,
        (p0, p1): (f64, f64),
        split: bool,
    ) -> (Vec<Tri>, Tessellator, f64) {
        use crate::convert::{COARSEST_M, DEVIATION_M};
        let sweep = 2.3;
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let h = size / 2f64.sqrt() / 2.0;
        let sq = [[-h, -h, 0.0], [h, -h, 0.0], [h, h, 0.0], [-h, h, 0.0]];
        let plate: Loop = (0..4)
            .map(|i| (line_edge(10 + i, sq[i], sq[(i + 1) % 4]), false))
            .collect();
        let mut lp = if split {
            vec![
                (ring_arc(0, big_r, small_r, p0, 0.0, 0.37 * sweep), false),
                (ring_arc(4, big_r, small_r, p0, 0.37 * sweep, sweep), false),
            ]
        } else {
            vec![(ring_arc(0, big_r, small_r, p0, 0.0, sweep), false)]
        };
        lp.extend([
            (tube_arc(1, big_r, small_r, sweep, p0, p1), false),
            (ring_arc(2, big_r, small_r, p1, 0.0, sweep), true),
            (tube_arc(3, big_r, small_r, 0.0, p0, p1), true),
        ]);
        let mut tess = Tessellator::new(DEVIATION_M);
        tess.coarsest = COARSEST_M;
        let tris: Vec<Tri> = tess
            .body(&Body {
                faces: vec![
                    face(plane, vec![plate]),
                    face(torus_surf(big_r, small_r), vec![lp]),
                ],
                transform: None,
            })
            .into_iter()
            .filter(|t| t.iter().any(|p| p[2].abs() > 1e-12))
            .collect();
        let want = small_r * sweep * (big_r * (p1 - p0) + small_r * (p1.sin() - p0.sin()));
        let ratio = total_area(&tris) / want;
        (tris, tess, ratio)
    }

    /// A 0.1 mm round on a 5 m body (R 1.6 m, at 1 mm), its sides' points
    /// not at the same places: one step across, a strip 0.14 mm wide
    /// whose sides' chords sag 1 mm along the ring. Both of a ladder's
    /// diagonals can turn against the surface there, and where only the
    /// one by the other side's next point did not, it was taken again and
    /// again: the ladder ran ahead along one side and fanned a point
    /// across the ring, 649 tolerances off the round and 4,040 times its
    /// area. Taken only up to the side's point after next, every triangle
    /// stays within the tolerance of the round.
    #[test]
    fn ladder_does_not_run_ahead_along_one_side() {
        let (tris, tess, ratio) = round_on_plate(5.0, 1.6, 1e-4, (0.0, FRAC_PI_2), true);
        assert!((tess.tol - 1e-3).abs() < 1e-6, "{}", tess.tol);
        let (worst, _) = torus_fit(&tris, 1.6, 1e-4);
        assert!(worst <= tess.tol, "{} tolerances", worst / tess.tol);
        assert!(ratio < 2.0, "area {ratio}");
    }

    /// A 0.3 mm round on a 1 m body (R 0.3 m, at 0.5 mm), one step
    /// across, a strip 0.42 mm wide whose sides' chords sag 0.5 mm along
    /// the ring: with its sides' points at the same places the ladder's
    /// triangles face the round; with them apart both diagonals of some
    /// cells turn against it, and no ladder of the sides' points avoids
    /// that. But no two of its triangles fold against each other (the
    /// turned ones differ from their neighbours by less than a right
    /// angle), and only a face where two fold by more is counted: neither
    /// is.
    #[test]
    fn strip_with_triangles_turned_but_not_folded_is_not_counted() {
        for split in [false, true] {
            let (tris, tess, _) = round_on_plate(1.0, 0.3, 3e-4, (0.0, FRAC_PI_2), split);
            assert_eq!(folded_pairs(&tris), 0, "split {split}");
            assert_eq!(tess.turned_faces, 0, "split {split}");
        }
    }

    /// A face of `surf` with loop `lp` in a body with a 1 m square plate
    /// (0.5 mm, the absolute tolerance 0.1 mm), its triangles only.
    fn on_metre_body(surf: Surface, lp: Loop) -> (Vec<Tri>, Tessellator) {
        use crate::convert::{COARSEST_M, DEVIATION_M};
        let plane = Surface::Plane(Plane::new(
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
        ));
        let h = 1.0 / 2f64.sqrt() / 2.0;
        let sq = [[-h, -h, -1.0], [h, -h, -1.0], [h, h, -1.0], [-h, h, -1.0]];
        let plate: Loop = (0..4)
            .map(|i| (line_edge(10 + i, sq[i], sq[(i + 1) % 4]), false))
            .collect();
        let mut tess = Tessellator::new(DEVIATION_M);
        tess.coarsest = COARSEST_M;
        let tris: Vec<Tri> = tess
            .body(&Body {
                faces: vec![face(plane, vec![plate]), face(surf, vec![lp])],
                transform: None,
            })
            .into_iter()
            .filter(|t| t.iter().any(|p| p[2] > -0.5))
            .collect();
        (tris, tess)
    }

    /// The edges of `tris` not on the face's boundary (`on_boundary` for
    /// both ends) whose ends' surface normals (`normal`) turn more than a
    /// twelfth of a turn though the edge lies more than 0.1 mm off
    /// (`off`, at its middle).
    fn coarse_inner_edges(
        tris: &[Tri],
        normal: impl Fn(Vec3) -> Vec3,
        off: impl Fn(Vec3) -> f64,
        on_boundary: impl Fn(Vec3, Vec3) -> bool,
    ) -> usize {
        let mut seen = HashSet::new();
        let mut n = 0;
        for t in tris {
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                let (x, y) = (a.map(f64::to_bits), b.map(f64::to_bits));
                if !seen.insert(if x < y { [x, y] } else { [y, x] }) || on_boundary(a, b) {
                    continue;
                }
                let turn = dot(normal(a), normal(b)).clamp(-1.0, 1.0).acos();
                if turn > TAU / 12.0 + 1e-9 && off(mul(add(a, b), 0.5)) > 1e-4 {
                    n += 1;
                }
            }
        }
        n
    }

    /// A rounded box's corner: an eighth of a sphere, r 3 mm, between the
    /// ends of three rounded edges, on a 1 m body (0.5 mm). Its boundary
    /// arcs are the rounds' ends, eight chords each; at 0.5 mm nothing
    /// inside needed splitting and its 24 points made 27 triangles with
    /// none inside, 0.94 of its area: a faceted corner. Inside, each edge
    /// more than 0.1 mm off turns at most a twelfth of a turn of the
    /// surface's normal.
    #[test]
    fn corner_ball_inside_takes_a_step_per_twelfth_turn() {
        let r = 0.003;
        let c = [0.0; 3];
        let ball = Surface::Sphere(Sphere::new(c, r, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
        let lp: Loop = vec![
            (
                ring(0, c, [0.0, 0.0, 1.0], [r, 0.0, 0.0], 0.0, FRAC_PI_2),
                false,
            ),
            (
                ring(1, c, [1.0, 0.0, 0.0], [0.0, r, 0.0], 0.0, FRAC_PI_2),
                false,
            ),
            (
                ring(2, c, [0.0, -1.0, 0.0], [r, 0.0, 0.0], 0.0, FRAC_PI_2),
                true,
            ),
        ];
        let (tris, tess) = on_metre_body(ball, lp);
        assert_eq!(tess.tol, 5e-4);
        let coarse = coarse_inner_edges(
            &tris,
            normalize,
            |p| r - length(p),
            |a, b| (0..3).any(|k| a[k].abs() < 1e-12 && b[k].abs() < 1e-12),
        );
        assert_eq!(coarse, 0, "{} triangles", tris.len());
        let want = PI * r * r / 2.0;
        assert!(
            (total_area(&tris) / want - 1.0).abs() < 0.05,
            "{}",
            total_area(&tris) / want
        );
    }

    /// A 3 mm round along a 50 mm ring (the outer lower quarter of its tube)
    /// cut obliquely by a plane through the ring's centre, on a 1 m body
    /// (0.5 mm): the cut is a circle on the torus (Villarceau's), from the
    /// outer equator at ring angle 0 to the tube's bottom near a quarter
    /// round. The face is no grid; inside, each edge more than 0.1 mm off
    /// turns at most a twelfth of a turn of the surface's normal.
    #[test]
    fn obliquely_cut_round_inside_takes_a_step_per_twelfth_turn() {
        let (big_r, small_r): (f64, f64) = (0.05, 0.003);
        let tilt = (small_r / big_r).asin();
        let th1 = (big_r * tilt.cos()).atan2(small_r);
        let cut = ring(
            1,
            [small_r, 0.0, 0.0],
            [0.0, tilt.sin(), tilt.cos()],
            [big_r, 0.0, 0.0],
            0.0,
            FRAC_PI_2,
        );
        let lp: Loop = vec![
            (ring_arc(0, big_r, small_r, -FRAC_PI_2, 0.0, th1), false),
            (cut, true),
            (tube_arc(2, big_r, small_r, 0.0, -FRAC_PI_2, 0.0), true),
        ];
        let (tris, _) = on_metre_body(torus_surf(big_r, small_r), lp);
        let centre = |p: Vec3| mul(normalize([p[0], p[1], 0.0]), big_r);
        let coarse = coarse_inner_edges(
            &tris,
            |p| normalize(sub(p, centre(p))),
            |p| small_r - length(sub(p, centre(p))),
            |a, b| {
                let bottom = |p: Vec3| (p[2] + small_r).abs() < 1e-9;
                let start = |p: Vec3| p[1].abs() < 1e-12;
                let on_cut = |p: Vec3| dot(p, [0.0, tilt.sin(), tilt.cos()]).abs() < 1e-9;
                (bottom(a) && bottom(b)) || (start(a) && start(b)) || (on_cut(a) && on_cut(b))
            },
        );
        assert_eq!(coarse, 0, "{} triangles", tris.len());
    }

    /// Pairs of triangles sharing an edge whose normals differ by more
    /// than 90 degrees (a fold).
    fn folded_pairs(tris: &[Tri]) -> usize {
        let mut by_edge: HashMap<[[u64; 3]; 2], Vec<Vec3>> = HashMap::new();
        for t in tris {
            let n = normalize(cross(sub(t[1], t[0]), sub(t[2], t[0])));
            for k in 0..3 {
                let (a, b) = (t[k].map(f64::to_bits), t[(k + 1) % 3].map(f64::to_bits));
                by_edge
                    .entry(if a < b { [a, b] } else { [b, a] })
                    .or_default()
                    .push(n);
            }
        }
        by_edge
            .values()
            .filter(|ns| ns.len() == 2 && dot(ns[0], ns[1]) < 0.0)
            .count()
    }

    /// A quarter round of a cylinder and of a cone (r 3 mm, 10 mm long) on
    /// a 1 m body (0.5 mm), started from its boundary, whose top arc's
    /// curve was not read and is drawn as one straight chord: its nine
    /// triangles fan from the chord's end to the bottom arc's points, their
    /// edges turning up to 45 degrees about the axis but at most 0.23 mm
    /// off, within the tolerance. The rule that splits inside at a twelfth
    /// of a turn is for spheres' and tori's faces; on a cylinder or cone
    /// it split this fan into 176 and 75 triangles.
    #[test]
    fn cylinder_and_cone_rounds_are_not_split_for_their_turn() {
        let r = 0.003;
        let z = [0.0, 0.0, 1.0];
        for (sin_a, cos_a) in [(0.0, 1.0), (-0.1, 0.995)] {
            let top_r = r + 0.01 * sin_a / cos_a;
            let lost = Rc::new(Edge {
                index: 2,
                start: [top_r, 0.0, 0.01],
                end: [0.0, top_r, 0.01],
                t0: 0.0,
                t1: 1.0,
                curve: None,
                reversed: false,
                curve_lost: true,
            });
            let lp: Loop = vec![
                (ring(0, [0.0; 3], z, [r, 0.0, 0.0], 0.0, FRAC_PI_2), false),
                (line_edge(1, [0.0, r, 0.0], [0.0, top_r, 0.01]), false),
                (lost, true),
                (line_edge(3, [top_r, 0.0, 0.01], [r, 0.0, 0.0]), false),
            ];
            let surf = Surface::Cone(Cone::new([0.0; 3], z, [r, 0.0, 0.0], 1.0, sin_a, cos_a));
            let (tris, tess) = on_metre_body(surf, lp);
            assert_eq!(tess.tol, 5e-4);
            assert_eq!(tris.len(), 9, "{top_r}");
        }
    }

    /// A sector of a ball (r 3 mm, on a 1 m body) from its pole down to 30
    /// degrees latitude, 120 degrees wide: its inner edges from the pole
    /// (60 degrees down the meridian, 0.4 mm off) are split once for their
    /// turn and stop at 30 degrees, a twelfth of a turn. At the pole Su is
    /// zero and Su x Sv is noise; taken there, it split those halves again
    /// (to 15 degrees). The normal is taken a little towards the edge's
    /// other end.
    #[test]
    fn edge_from_a_pole_is_split_by_its_own_turn() {
        let (r, a, l): (f64, f64, f64) = (0.003, 120f64.to_radians(), 30f64.to_radians());
        let c = [0.0; 3];
        let z = [0.0, 0.0, 1.0];
        let meridian = |i: usize, ang: f64| {
            let (s, co) = ang.sin_cos();
            ring(i, c, [s, -co, 0.0], [co * r, s * r, 0.0], l, FRAC_PI_2)
        };
        let ball = Surface::Sphere(Sphere::new(c, r, [1.0, 0.0, 0.0], z));
        let lp: Loop = vec![
            (
                ring(
                    0,
                    [0.0, 0.0, r * l.sin()],
                    z,
                    [r * l.cos(), 0.0, 0.0],
                    0.0,
                    a,
                ),
                false,
            ),
            (meridian(1, a), false),
            (meridian(2, 0.0), true),
        ];
        let (tris, _) = on_metre_body(ball, lp);
        let at_pole = |p: Vec3| p[0].hypot(p[1]) < 1e-12;
        let on_side = |p: Vec3| {
            let ang = p[1].atan2(p[0]);
            ang.abs() < 1e-9 || (ang - a).abs() < 1e-9
        };
        let reach: Vec<f64> = tris
            .iter()
            .flat_map(|t| (0..3).map(move |k| (t[k], t[(k + 1) % 3])))
            .filter_map(|(p, q)| match (at_pole(p), at_pole(q)) {
                (true, false) => Some(q),
                (false, true) => Some(p),
                _ => None,
            })
            .filter(|&p| !on_side(p))
            .map(|p| 90.0 - (p[2] / r).clamp(-1.0, 1.0).asin().to_degrees())
            .collect();
        assert!(!reach.is_empty());
        assert!(reach.iter().all(|&d| (d - 30.0).abs() < 1e-6), "{reach:?}");
    }

    /// A sphere's lune between two great half circles through its poles
    /// half a degree apart, r 10 mm (0.09 mm wide), on a 1 m body: the
    /// half circles' chords (eight each) sag 0.19 mm, twice the lune's
    /// width. At a sixteenth of a turn the rule split the edges across
    /// the lune, and the new points on the sphere stood outside the
    /// chords: 3.15 times the lune's area, folded where its axis was
    /// tilted. At a twelfth it is left as its chords give it.
    #[test]
    fn narrow_lune_is_not_split_outside_its_chords() {
        let r = 0.01;
        let c = [0.0; 3];
        let a: f64 = 0.5f64.to_radians();
        let half =
            |i: usize, ang: f64| ring(i, c, [-ang.sin(), ang.cos(), 0.0], [0.0, 0.0, -r], 0.0, PI);
        for (axis, udir) in [
            ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
            ([0.2, 0.1, 1.0], [1.0, 0.0, -0.2]),
        ] {
            let ball = Surface::Sphere(Sphere::new(c, r, udir, axis));
            let lp: Loop = vec![(half(0, 0.0), true), (half(1, a), false)];
            let (tris, _) = on_metre_body(ball, lp);
            let ratio = total_area(&tris) / (2.0 * r * r * a);
            assert!((0.95..1.02).contains(&ratio), "{ratio}");
            assert_eq!(folded_pairs(&tris), 0);
        }
    }

    /// A sphere's band (r 10 mm, between 30 and 60 degrees latitude) on a
    /// 1 m body (0.5 mm) whose upper circle is drawn at 0.7 of its radius,
    /// 0.66 mm inside the sphere: its points' parameters (the sphere point
    /// nearest each) miss them by more than the tolerance, and refinement,
    /// which measures an edge from its ends' own offsets, cannot tell how
    /// far the triangles beside them lie off the sphere. Noted; the band
    /// with its circle on the sphere is not.
    #[test]
    fn boundary_off_its_surface_is_noted() {
        let r = 0.01;
        let z = [0.0, 0.0, 1.0];
        for (shrink, noted) in [(1.0, 0), (0.7, 1)] {
            let circle = |lat: f64, k: f64| {
                let l: f64 = lat.to_radians();
                ([0.0, 0.0, r * l.sin()], [k * r * l.cos(), 0.0, 0.0])
            };
            let ((cb, mb), (ct, mt)) = (circle(30.0, 1.0), circle(60.0, shrink));
            let lp: Loop = vec![
                (closing(ring(0, cb, z, mb, -PI, PI)), false),
                (closing(ring(1, ct, z, mt, -PI, PI)), true),
            ];
            let ball = Surface::Sphere(Sphere::new([0.0; 3], r, [1.0, 0.0, 0.0], z));
            let (_, tess) = on_metre_body(ball, lp);
            assert_eq!(tess.off_surface_faces, noted, "{shrink}");
        }
    }

    /// A sphere's band 0.09 mm wide (r 10 mm, between 60 and 60.5 degrees
    /// latitude) whose two circles are sampled at different angles (the
    /// lower one in two arcs): eight chords of the upper circle sag
    /// 0.38 mm across the band, and triangles from one circle's chord to
    /// the other's points turn against the sphere. Counted, as on a grid.
    #[test]
    fn narrow_band_with_triangles_turned_against_the_sphere_is_counted() {
        use crate::convert::{COARSEST_M, DEVIATION_M};
        let r = 0.01;
        let z = [0.0, 0.0, 1.0];
        let circle = |lat: f64| {
            let l: f64 = lat.to_radians();
            ([0.0, 0.0, r * l.sin()], [r * l.cos(), 0.0, 0.0])
        };
        let ((cb, mb), (ct, mt)) = (circle(60.0), circle(60.5));
        let a = TAU * 0.37;
        let bottom: Loop = vec![
            (ring(0, cb, z, mb, 0.0, a), false),
            (ring(1, cb, z, mb, a, TAU), false),
        ];
        let top: Loop = vec![(closing(ring(2, ct, z, mt, -PI, PI)), true)];
        let ball = Surface::Sphere(Sphere::new([0.0; 3], r, [1.0, 0.0, 0.0], z));
        let plane = Surface::Plane(Plane::new([0.0, 0.0, -1.0], z, [1.0, 0.0, 0.0]));
        let h = 1.0 / 2f64.sqrt() / 2.0;
        let sq = [[-h, -h, -1.0], [h, -h, -1.0], [h, h, -1.0], [-h, h, -1.0]];
        let plate: Loop = (0..4)
            .map(|i| (line_edge(10 + i, sq[i], sq[(i + 1) % 4]), false))
            .collect();
        let mut tess = Tessellator::new(DEVIATION_M);
        tess.coarsest = COARSEST_M;
        let tris: Vec<Tri> = tess
            .body(&Body {
                faces: vec![face(plane, vec![plate]), face(ball, vec![bottom, top])],
                transform: None,
            })
            .into_iter()
            .filter(|t| t.iter().any(|p| p[2] > -0.5))
            .collect();
        let turned = tris
            .iter()
            .filter(|t| {
                dot(
                    cross(sub(t[1], t[0]), sub(t[2], t[0])),
                    add(add(t[0], t[1]), t[2]),
                ) < 0.0
            })
            .count();
        assert!(turned > 0);
        assert_eq!(tess.turned_faces, 1);
    }

    /// A tube's bend (torus R 7.5 mm, r 3 mm) on a 1 m body, given as one
    /// loop: a ring arc, a wavy line round the tube, the ring arc back and
    /// a whole tube circle, whose eight samples (45 degrees apart) lie on
    /// one straight line in uv. Ear clipping leaves slivers along that
    /// line; at a sixteenth of a turn the rule split them, each new point
    /// lay on the line beside the frozen boundary, the Delaunay flips
    /// joined it to the next, and the face used up its 64 rounds (4
    /// triangles more each round, left not Delaunay). At a twelfth a
    /// split leaves halves turning 22.5 degrees, which the rule leaves.
    #[test]
    fn round_beside_a_straight_boundary_run_finishes_refining() {
        let (big_r, small_r): (f64, f64) = (0.0075, 0.003);
        let (u0, u1) = (FRAC_PI_2, 2.5);
        let at = |th: f64, ph: f64| {
            let rad = big_r + small_r * ph.cos();
            [rad * th.cos(), rad * th.sin(), small_r * ph.sin()]
        };
        let seam = ring_arc(0, big_r, small_r, 0.0, u0, u1);
        let mut lp: Loop = vec![(seam.clone(), false)];
        let n = 96;
        let wave = |k: usize| {
            let t = TAU * k as f64 / n as f64;
            at(u1 + 0.15 * t.sin(), t)
        };
        for k in 0..n {
            lp.push((line_edge(100 + k, wave(k), wave(k + 1)), false));
        }
        lp.push((seam, true));
        lp.push((tube_arc(1, big_r, small_r, u0, 0.0, TAU), true));
        let (tris, tess) = on_metre_body(torus_surf(big_r, small_r), lp);
        assert_eq!(tess.tol, 5e-4);
        assert_eq!(tess.capped_faces, 0, "{} triangles", tris.len());
        assert_eq!(tess.unflipped_faces, 0);
    }

    /// A circle of radius `r` at height `h` as a closed rational quadratic
    /// spline, parameter 0..4 from angle 0 counter-clockwise (one per
    /// quarter); `quarters` 2 gives the open half circle 0..2.
    fn circle_spline(r: f64, h: f64, quarters: usize) -> Curve {
        let w = FRAC_1_SQRT_2;
        let circle = [
            (r, 0.0, 1.0),
            (r, r, w),
            (0.0, r, 1.0),
            (-r, r, w),
            (-r, 0.0, 1.0),
            (-r, -r, w),
            (0.0, -r, 1.0),
            (r, -r, w),
            (r, 0.0, 1.0),
        ];
        let n = 2 * quarters + 1;
        let q = quarters as f64;
        let mut knots = vec![0.0; 3];
        for k in 1..quarters {
            knots.extend([k as f64; 2]);
        }
        knots.extend([q; 3]);
        Curve::Spline(BSplineCurve::new(
            2,
            knots,
            circle[..n].iter().map(|&(x, y, _)| [x, y, h]).collect(),
            Some(circle[..n].iter().map(|&(_, _, w)| w).collect()),
        ))
    }

    /// An edge on `curve` from parameter `t0` to `t1`, its ends where the
    /// curve is at sign * t (sign -1 for `reversed`) taken round the
    /// closed curve's period `period`.
    fn spline_edge(
        index: usize,
        curve: &Curve,
        t0: f64,
        t1: f64,
        reversed: bool,
        period: f64,
    ) -> Rc<Edge> {
        let sign = if reversed { -1.0 } else { 1.0 };
        let at = |t: f64| curve.eval((sign * t).rem_euclid(period));
        Rc::new(Edge {
            index,
            start: at(t0),
            end: at(t1),
            t0,
            t1,
            curve: Some(curve.clone()),
            reversed,
            curve_lost: false,
        })
    }

    /// A cable grommet's wall: a cylinder band, r 29 mm and 0.7 mm tall,
    /// given as one loop that starts part way along its top, runs down the
    /// seam, round the bottom, back up the seam and along the rest of the
    /// top (`long`, from the seam's top round to the start); its top lies on
    /// a closed spline (`circle_spline`). Area over the band's.
    fn grommet(long: (Rc<Edge>, bool)) -> (f64, Tessellator) {
        let (r, h) = (0.029, 0.0007);
        let top = circle_spline(r, h, 4);
        let z = [0.0, 0.0, 1.0];
        let seam = line_edge(1, [-r, 0.0, h], [-r, 0.0, 0.0]);
        let lp: Loop = vec![
            (spline_edge(2, &top, 2.0, 2.75, false, 4.0), true),
            (seam.clone(), false),
            (closing(ring(0, [0.0; 3], z, [r, 0.0, 0.0], -PI, PI)), false),
            (seam, true),
            long,
        ];
        let surf = Surface::Cone(Cone::new([0.0; 3], z, [r, 0.0, 0.0], 1.0, 0.0, 1.0));
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.face(&face(surf, vec![lp])).unwrap();
        (total_area(&tris) / (TAU * r * h), tess)
    }

    /// The grommet's top edge for the longer part runs past its closed
    /// spline's end, from 2.75 to 6 on knots 0 to 4, as ACIS gives a
    /// closed curve's parameter. Evaluated without wrapping, that edge came
    /// out the short way round, the loop did not close in the surface's
    /// parameters, and the face was filled from its boundary as a flat
    /// disc (a 29 mm disc in place of a 0.13 cm^2 band, 290 tolerances
    /// off the surface).
    #[test]
    fn band_with_an_edge_past_its_closed_splines_end_is_mapped() {
        let top = circle_spline(0.029, 0.0007, 4);
        let (ratio, tess) = grommet((spline_edge(3, &top, 2.75, 6.0, false, 4.0), true));
        assert_eq!(tess.approximated_faces, 0);
        assert!((ratio - 1.0).abs() < 0.01, "{ratio}");
    }

    /// The same edge with its sense reversed: ACIS negates its parameters
    /// (-6 to -2.75), and the curve is evaluated from 6 to 2.75, across
    /// the knots' end. Decided on the edge's own range (wholly before the
    /// knots), it was not wrapped and the face was again a flat disc.
    #[test]
    fn reversed_edge_past_its_closed_splines_end_is_mapped() {
        let top = circle_spline(0.029, 0.0007, 4);
        let (ratio, tess) = grommet((spline_edge(3, &top, -6.0, -2.75, true, 4.0), false));
        assert_eq!(tess.approximated_faces, 0);
        assert!((ratio - 1.0).abs() < 0.01, "{ratio}");
    }

    /// A whole closed spline given from -4 to 0 with its sense not set.
    /// It stands for some drawings' elliptical plates' rims: an edge from
    /// -16 to 0 forwards on an intcurve marked reversed (ACIS's curve(t) is
    /// the spline at -t), whose sense the reader does not carry into the
    /// spline it builds and leaves to the sign fit. The curve runs
    /// backwards, which the other sign finds. Wrapped, both signs fit its
    /// vertex and the sense drew it forwards: the plates' faces turned.
    #[test]
    fn closed_edge_wholly_before_its_splines_knots_runs_backwards() {
        let curve = circle_spline(1.0, 0.0, 4);
        let e = spline_edge(0, &curve, -4.0, 0.0, false, 4.0);
        let mut tess = Tessellator::new(1e-4);
        let pts = tess.edge_points(&e);
        assert!(pts.len() > 8);
        // from (1, 0) clockwise: the second point below the x axis
        assert!(pts[1][1] < -1e-3, "{:?}", pts[1]);
    }

    /// An open spline (a half circle, knots 0 to 2) is not wrapped: an
    /// edge reaching a little before its first knot keeps to the curve's
    /// own continuation, not to the far end of the half circle.
    #[test]
    fn edge_on_an_open_spline_is_not_wrapped() {
        let curve = circle_spline(1.0, 0.0, 2);
        let e = Rc::new(Edge {
            index: 0,
            start: curve.eval(-0.05),
            end: curve.eval(2.0),
            t0: -0.05,
            t1: 2.0,
            curve: Some(curve.clone()),
            reversed: false,
            curve_lost: false,
        });
        let mut tess = Tessellator::new(1e-4);
        let pts = tess.edge_points(&e);
        assert!(pts.len() > 8);
        for w in pts.windows(2) {
            assert!(length(sub(w[1], w[0])) < 0.3, "{:?}", w);
        }
    }

    /// A start refinement keeps as it is, two triangles of a sphere (r 1)
    /// 0.2 apart along its equator, equilateral in their parameters,
    /// their shared edge 0.005 off the sphere at its middle, their
    /// centres 0.0067: at 0.006 the face lies further off than the
    /// tolerance only inside its triangles, and is counted.
    #[test]
    fn kept_start_off_its_surface_inside_its_triangles_is_counted() {
        let surf = Surface::Sphere(Sphere::new([0.0; 3], 1.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
        let h = 0.2 * 3f64.sqrt() / 2.0;
        let uv = vec![[0.0, 0.0], [0.2, 0.0], [0.1, h], [0.1, -h]];
        let xyz: Vec<Vec3> = uv.iter().map(|q| surf.eval(q[0], q[1])).collect();
        let tris = vec![[0, 1, 2], [0, 3, 1]];
        let boundary: HashSet<(usize, usize)> = [(0, 1), (1, 2), (0, 2), (0, 3), (1, 3)]
            .into_iter()
            .collect();
        let mid = mul(add(xyz[0], xyz[1]), 0.5);
        assert!(1.0 - length(mid) < 0.006, "{}", 1.0 - length(mid));
        let mut tess = Tessellator::new(0.006);
        let out = tess.refine(&surf, (uv, xyz, tris, boundary), 0, true);
        assert_eq!(out.len(), 2);
        assert_eq!(tess.unrefined_faces, 1);
    }

    /// Two triangles of `surf` `side` apart along u from `at`, equilateral
    /// in their parameters, their points at `place(surface point)` and
    /// their parameters moved by `du`, refined at `tol` as a kept start:
    /// whether the face is noted as lying off its surface.
    fn noted_off(
        surf: &Surface,
        [at, side]: [Vec2; 2],
        du: f64,
        place: impl Fn(Vec3) -> Vec3,
        tol: f64,
    ) -> usize {
        let (s, h) = (side[0], side[0] * 3f64.sqrt() / 2.0);
        let uv: Vec<Vec2> = [[0.0, 0.0], [s, 0.0], [s / 2.0, h], [s / 2.0, -h]]
            .iter()
            .map(|q| [at[0] + q[0], at[1] + q[1]])
            .collect();
        let xyz: Vec<Vec3> = uv.iter().map(|q| place(surf.eval(q[0], q[1]))).collect();
        let uv = uv.iter().map(|q| [q[0] + du, q[1]]).collect();
        let tris = vec![[0, 1, 2], [0, 3, 1]];
        let boundary: HashSet<(usize, usize)> = [(0, 1), (1, 2), (0, 2), (0, 3), (1, 3)]
            .into_iter()
            .collect();
        let mut tess = Tessellator::new(tol);
        tess.refine(surf, (uv, xyz, tris, boundary), 0, true);
        tess.off_surface_faces
    }

    /// A face is noted as lying off its surface where its points miss
    /// their parameters and its output, measured in closed form at each
    /// triangle's centre and edge midpoints, lies further off than the
    /// tolerance. Two triangles of a sphere (r 1, 0.2 a side) whose
    /// centres lie 0.0067 inside it, at 0.006, their points on it at their
    /// parameters: not noted (left coarser is another note); their
    /// parameters 0.05 along u from them: noted. The same at 0.01: missed,
    /// but on the sphere, not noted. Pushed out 2 %: noted. Lemon and
    /// spindle tori (R -0.2 and 0.2, r 1, 0.02 a side) the same way, their
    /// points on the tube across the axis (0.4 off the tube on their own
    /// side): not noted. A 45 degree cone (r 1), its points 0.012 further
    /// from the axis, 0.0085 off it: not noted; on its other nappe, past
    /// the apex, at other parameters: not noted. An elliptic cylinder
    /// (ratio 0.5), its points on it at other parameters where it is
    /// furthest from the circle of its major radius: not noted; pushed out
    /// 2 %: noted.
    #[test]
    fn output_off_its_surface_is_noted_not_points_at_other_parameters() {
        let z = [0.0, 0.0, 1.0];
        let x = [1.0, 0.0, 0.0];
        let (big, small) = ([[0.0, 0.0], [0.2, 0.0]], [[0.0, 0.0], [0.02, 0.0]]);
        let ball = Surface::Sphere(Sphere::new([0.0; 3], 1.0, x, z));
        assert_eq!(noted_off(&ball, big, 0.0, |p| p, 0.006), 0);
        assert_eq!(noted_off(&ball, big, 0.05, |p| p, 0.006), 1);
        assert_eq!(noted_off(&ball, big, 0.05, |p| p, 0.01), 0);
        assert_eq!(noted_off(&ball, big, 0.0, |p| mul(p, 1.02), 0.01), 1);
        let lemon = Surface::Torus(Torus::new([0.0; 3], z, -0.2, 1.0, x));
        assert_eq!(noted_off(&lemon, small, 0.05, |p| p, 0.01), 0);
        // the spindle's part inside, where R + r cos(v) < 0
        let spindle = Surface::Torus(Torus::new([0.0; 3], z, 0.2, 1.0, x));
        let inner = [[0.0, 2.8], [0.02, 0.0]];
        assert_eq!(noted_off(&spindle, inner, 0.05, |p| p, 0.01), 0);
        let s = FRAC_1_SQRT_2;
        let cone = Surface::Cone(Cone::new([0.0; 3], z, x, 1.0, s, s));
        let wider = |p: Vec3| {
            let rho = p[0].hypot(p[1]);
            [p[0] * (rho + 0.012) / rho, p[1] * (rho + 0.012) / rho, p[2]]
        };
        assert_eq!(noted_off(&cone, big, 0.0, wider, 0.01), 0);
        assert_eq!(noted_off(&cone, big, 0.0, |p| mul(p, 1.02), 0.01), 1);
        let past = [[0.0, -1.5], [0.2, 0.0]];
        assert_eq!(noted_off(&cone, past, 0.05, |p| p, 0.01), 0);
        let oval = Surface::Cone(Cone::new([0.0; 3], z, x, 0.5, 0.0, 1.0));
        let diagonal = [[0.7, 0.0], [0.2, 0.0]];
        assert_eq!(noted_off(&oval, diagonal, 0.05, |p| p, 0.01), 0);
        assert_eq!(noted_off(&oval, diagonal, 0.0, |p| mul(p, 1.02), 0.01), 1);
    }

    /// A triangle of a sphere (r 1, at 0.01) and one beside it across a
    /// shared side, turned about that side so that their normals differ by
    /// 100 degrees: the second faces into the sphere and the two fold by
    /// more than a right angle. Counted (a fold of 100 degrees is one).
    #[test]
    fn fold_of_a_hundred_degrees_is_counted_as_turned() {
        let surf = Surface::Sphere(Sphere::new([0.0; 3], 1.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
        let h = 0.2 * 3f64.sqrt() / 2.0;
        let uv = vec![[0.0, 0.0], [0.2, 0.0], [0.1, h], [0.1, -h]];
        let mut xyz: Vec<Vec3> = uv.iter().map(|q| surf.eval(q[0], q[1])).collect();
        // the fourth point turned about the shared side by 100 degrees,
        // from below the side's middle towards outside the sphere
        let mid = mul(add(xyz[0], xyz[1]), 0.5);
        let (down, out) = (
            sub(xyz[3], mid),
            mul(normalize(mid), length(sub(xyz[3], mid))),
        );
        let a = 100f64.to_radians();
        xyz[3] = add(mid, add(mul(down, a.cos()), mul(out, a.sin())));
        let tris = vec![[0, 1, 2], [0, 3, 1]];
        let boundary: HashSet<(usize, usize)> = [(0, 1), (1, 2), (0, 2), (0, 3), (1, 3)]
            .into_iter()
            .collect();
        let mut tess = Tessellator::new(0.01);
        let out = tess.refine(&surf, (uv, xyz, tris, boundary), 0, true);
        let n: Vec<Vec3> = out
            .iter()
            .map(|t| normalize(cross(sub(t[1], t[0]), sub(t[2], t[0]))))
            .collect();
        let fold = dot(n[0], n[1]).acos().to_degrees();
        assert!((95.0..105.0).contains(&fold), "{fold}");
        assert_eq!(tess.turned_faces, 1);
    }

    /// A triangle of a sphere (r 1, at 0.01) with a sliver along one side
    /// whose middle point lies 1e-13 to the other side of the chord in
    /// space than in its parameters: the sliver faces into the sphere and
    /// folds against the triangle, but has no width and is dropped before
    /// triangles turned against the surface are counted. Not counted.
    #[test]
    fn triangle_without_width_is_not_counted_as_turned() {
        let surf = Surface::Sphere(Sphere::new([0.0; 3], 1.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
        let h = 0.2 * 3f64.sqrt() / 2.0;
        let mut uv = vec![[0.0, 0.0], [0.2, 0.0], [0.1, h]];
        let mut xyz: Vec<Vec3> = uv.iter().map(|q| surf.eval(q[0], q[1])).collect();
        let mid = mul(add(xyz[0], xyz[1]), 0.5);
        let up = normalize(sub(xyz[2], mid));
        uv.push([0.1, -1e-6]);
        xyz.push(add(mid, mul(up, 1e-13)));
        let tris = vec![[0, 1, 2], [0, 3, 1]];
        let boundary: HashSet<(usize, usize)> = [(0, 1), (1, 2), (0, 2), (0, 3), (1, 3)]
            .into_iter()
            .collect();
        let mut tess = Tessellator::new(0.01);
        let out = tess.refine(&surf, (uv, xyz, tris, boundary), 0, true);
        assert_eq!(out.len(), 1);
        assert_eq!(tess.turned_faces, 0);
    }

    /// A 0.3 mm round at 0.1 mm, one step across (0.088 mm deviation; see
    /// [`unaligned_strip`], R 0.1 m): the outer quarters' ladder diagonals,
    /// running across the round and along the ring, lie further off it
    /// than the tolerance, and the face is counted as left coarser; the
    /// inner ones stay within it.
    #[test]
    fn one_step_ladder_over_the_tolerance_is_counted() {
        for (q, over) in [(0, 1), (1, 1), (2, 0), (3, 0)] {
            let p0 = -FRAC_PI_2 + q as f64 * FRAC_PI_2;
            let (_, _, tess) = unaligned_strip(0.1, 3e-4, 1.2, (p0, p0 + FRAC_PI_2), 1e-4);
            assert_eq!(tess.unrefined_faces, over, "quarter {q}");
            assert_eq!(tess.capped_faces, 0, "quarter {q}");
        }
    }

    /// A strip of a 3 mm round a tolerance wide along the ring (0.1 mm by
    /// a quarter round the tube, at 0.1 mm). The grid fanned each tube
    /// arc's nine points to its one inner point: triangles standing in the
    /// tube's cross-section, 1.34 times the face's area. So narrow a face
    /// starts from its boundary.
    #[test]
    fn narrow_torus_patch_has_no_fins() {
        let (big_r, small_r, th) = (0.5, 0.003, 0.1e-3 / 0.5);
        let f = face(
            torus_surf(big_r, small_r),
            vec![vec![
                (ring_arc(0, big_r, small_r, 0.0, 0.0, th), false),
                (tube_arc(1, big_r, small_r, th, 0.0, FRAC_PI_2), false),
                (ring_arc(2, big_r, small_r, FRAC_PI_2, 0.0, th), true),
                (tube_arc(3, big_r, small_r, 0.0, 0.0, FRAC_PI_2), true),
            ]],
        );
        let tris = Tessellator::new(1e-4).face(&f).unwrap();
        let want = small_r * th * (big_r * FRAC_PI_2 + small_r);
        let got = total_area(&tris);
        assert!((got - want).abs() < 0.01 * want, "{got} != {want}");
    }

    /// A rounded rim (R 16 mm, r 1 mm, a quarter round the tube, 0.1 mm)
    /// as one loop round the whole ring: the ring circles and the seam's
    /// tube arc twice. Its ends along the ring are the same points: taken
    /// as its width, the distance between them sent it to the ear-clipped
    /// boundary, 1.19 tolerances off the torus.
    #[test]
    fn torus_patch_round_the_whole_ring_is_a_grid() {
        let (big_r, small_r) = (0.016, 0.001);
        let seam = tube_arc(1, big_r, small_r, 0.0, 0.0, FRAC_PI_2);
        let f = face(
            torus_surf(big_r, small_r),
            vec![vec![
                (ring_arc(0, big_r, small_r, 0.0, 0.0, TAU), false),
                (seam.clone(), false),
                (ring_arc(2, big_r, small_r, FRAC_PI_2, 0.0, TAU), true),
                (seam, true),
            ]],
        );
        let tris = Tessellator::new(1e-4).face(&f).unwrap();
        let want = TAU * small_r * (big_r * FRAC_PI_2 + small_r);
        let got = total_area(&tris);
        assert!((got - want).abs() < 0.02 * want, "{got} != {want}");
        let (worst, _) = torus_fit(&tris, big_r, small_r);
        assert!(worst <= 1e-4, "{worst}");
    }

    /// A cylinder wall 1 m high and 4.4 rad round (r 0.6, a cabinet's round
    /// side) at 1.4 mm: two sampled arcs and two rulings. Ear clipping fans
    /// it with diagonals across the whole wall; turning the fan into the
    /// ladder between the arcs takes more flips than the old budget of
    /// 30 per triangle, and the diagonals left over (0.6 m off the surface)
    /// were bisected into rows whose facets cut 12 mm into the wall until
    /// the stall rule stopped it at about 1600 triangles.
    #[test]
    fn wide_cylinder_wall_starts_from_its_delaunay_ladder() {
        let (r, h, arc, tol) = (0.6f64, 1.0, 4.4f64, 1.4e-3);
        let (z, x) = ([0.0, 0.0, 1.0], [r, 0.0, 0.0]);
        let end = [r * arc.cos(), r * arc.sin()];
        let lp: Loop = vec![
            (ring(0, [0.0; 3], z, x, 0.0, arc), false),
            (
                line_edge(1, [end[0], end[1], 0.0], [end[0], end[1], h]),
                false,
            ),
            (ring(2, [0.0, 0.0, h], z, x, 0.0, arc), true),
            (line_edge(3, [r, 0.0, h], [r, 0.0, 0.0]), false),
        ];
        let f = face(
            Surface::Cone(Cone::new([0.0; 3], z, x, 1.0, 0.0, 1.0)),
            vec![lp],
        );
        let mut tess = Tessellator::new(tol);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.capped_faces, 0);
        let worst = tris
            .iter()
            .flat_map(|t| (0..3).map(move |k| mul(add(t[k], t[(k + 1) % 3]), 0.5)))
            .map(|m| r - m[0].hypot(m[1]))
            .fold(0.0, f64::max);
        assert!(
            worst <= tol * 1.01,
            "edge midpoints {worst} inside the surface"
        );
        // the ladder between the two sampled arcs, nothing split
        let ring_pts = tess.edge_pts[&0].len();
        assert_eq!(tris.len(), 2 * (ring_pts - 1), "{} triangles", tris.len());
    }

    /// A rod of radius 2.5 mm and 1.4 m length, in meters, at 0.1 mm, its
    /// ends cut at an angle (ellipses). On a cylinder an edge deviates by
    /// how far it turns round the axis, however long it is; Delaunay in
    /// plain uv on a face 90 times longer than round made rows of points
    /// joined across the band, the largest deviation stayed near the
    /// diameter, refinement was taken for stalled after 8 rounds, and parts
    /// of the rod were left a polygon of a few sides.
    #[test]
    fn slender_cylinder_refines_to_the_tolerance() {
        let (r, len, tol) = (2.5e-3, 1.4, 1e-4);
        let (c, s) = (0.3f64.cos(), 0.3f64.sin());
        let cut = |index: usize, z: f64| {
            let curve = Curve::ellipse([0.0, 0.0, z], [s, 0.0, c], [r, 0.0, -r * s / c], c);
            let p = curve.eval(0.0);
            Rc::new(Edge {
                index,
                start: p,
                end: p,
                t0: 0.0,
                t1: TAU,
                curve: Some(curve),
                reversed: false,
                curve_lost: false,
            })
        };
        let f = face(
            Surface::Cone(Cone::new(
                [0.0; 3],
                [0.0, 0.0, 1.0],
                [r, 0.0, 0.0],
                1.0,
                0.0,
                1.0,
            )),
            vec![vec![(cut(0, 0.0), false)], vec![(cut(1, len), true)]],
        );
        let mut tess = Tessellator::new(tol);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.capped_faces, 0);
        let worst = tris
            .iter()
            .flat_map(|t| (0..3).map(move |k| mul(add(t[k], t[(k + 1) % 3]), 0.5)))
            .map(|m| r - m[0].hypot(m[1]))
            .fold(0.0, f64::max);
        assert!(
            worst <= tol * 1.01,
            "edge midpoints {worst} inside the surface"
        );
        // a ladder of long triangles does (32); it stopped at 6554
        assert!(tris.len() < 500, "{} triangles", tris.len());
    }

    /// The rod as a cone, its radius growing from 2.5 to 5 mm over 1.4 m,
    /// at 0.1 mm, its ends cut at an angle (ellipses, off the cone by the
    /// slope times their rise, 1.5 um).
    #[test]
    fn slender_cone_refines_to_the_tolerance() {
        let (r0, r1, len, tol) = (2.5e-3f64, 5e-3f64, 1.4f64, 1e-4);
        let slope = (r1 - r0) / len;
        let (sin, cos) = (slope / slope.hypot(1.0), 1.0 / slope.hypot(1.0));
        let (c, s) = (0.3f64.cos(), 0.3f64.sin());
        let cut = |index: usize, z: f64, r: f64| {
            let curve = Curve::ellipse([0.0, 0.0, z], [s, 0.0, c], [r, 0.0, -r * s / c], c);
            let p = curve.eval(0.0);
            Rc::new(Edge {
                index,
                start: p,
                end: p,
                t0: 0.0,
                t1: TAU,
                curve: Some(curve),
                reversed: false,
                curve_lost: false,
            })
        };
        let f = face(
            Surface::Cone(Cone::new(
                [0.0; 3],
                [0.0, 0.0, 1.0],
                [r0, 0.0, 0.0],
                1.0,
                sin,
                cos,
            )),
            vec![
                vec![(cut(0, 0.0, r0), false)],
                vec![(cut(1, len, r1), true)],
            ],
        );
        let mut tess = Tessellator::new(tol);
        let tris = tess.face(&f).unwrap();
        assert_eq!(tess.capped_faces, 0);
        let worst = tris
            .iter()
            .flat_map(|t| (0..3).map(move |k| mul(add(t[k], t[(k + 1) % 3]), 0.5)))
            .map(|m| r0 + slope * m[2] - m[0].hypot(m[1]))
            .fold(0.0, f64::max);
        assert!(
            worst <= tol * 1.01,
            "edge midpoints {worst} inside the surface"
        );
        assert!(tris.len() < 500, "{} triangles", tris.len());
    }

    /// A short wide cylinder face (r 36.5 mm, 17 mm high, 92 mm round)
    /// with a half-round notch of 8.5 mm in one side, as on a lock's
    /// barrel. In plain uv its refinement went round at twice the
    /// tolerance until the stall rule stopped it.
    #[test]
    fn notched_cylinder_face_converges() {
        // and the same face round 4 to 6 rad, ten times wider round than
        // high and more (squashed at 0.1 still: plain uv stalled there)
        for a1 in [2.53f64, 4.0, 4.6, 5.0, 6.0] {
            let mut tess = Tessellator::new(1e-4);
            tess.face(&notched_cylinder_face(a1)).unwrap();
            assert_eq!(tess.capped_faces, 0, "round {a1} rad");
        }
    }

    /// A cylinder face of r 36.5 mm, 17 mm high, from angle 0 to `a1`, with
    /// a half-round notch of 8.5 mm into its side at angle 0.
    fn notched_cylinder_face(a1: f64) -> Face {
        let (r, h) = (0.0365f64, 0.017f64);
        let (z, x) = ([0.0, 0.0, 1.0], [r, 0.0, 0.0]);
        let a0 = 0.0f64;
        let at = |ang: f64, zz: f64| [r * ang.cos(), r * ang.sin(), zz];
        // the notch: a half circle of 8.5 mm (in arc length and height)
        // into the face from its side at angle a0, as straight pieces
        let n = 8;
        let notch: Vec<Vec3> = (0..=n)
            .map(|k| {
                let t = std::f64::consts::PI * k as f64 / n as f64;
                at(a0 + 0.0085 * t.sin() / r, h / 2.0 + 0.0085 * t.cos())
            })
            .collect();
        let mut lp: Loop = vec![
            (ring(0, [0.0; 3], z, x, a0, a1), false),
            (line_edge(1, at(a1, 0.0), at(a1, h)), false),
            (ring(2, [0.0, 0.0, h], z, x, a0, a1), true),
        ];
        for k in 0..n {
            lp.push((line_edge(3 + k, notch[k], notch[k + 1]), false));
        }
        face(
            Surface::Cone(Cone::new([0.0; 3], z, x, 1.0, 0.0, 1.0)),
            vec![lp],
        )
    }

    type Fan = (Vec<Vec2>, Vec<[usize; 3]>, HashSet<(usize, usize)>);

    /// Points on the unit circle at multiples of 1/64 of a turn, their
    /// fan from the first, and the circle's edges as the boundary.
    fn circle_fan(steps: &[f64]) -> Fan {
        let n = steps.len();
        let uv = steps
            .iter()
            .map(|k| [(k * TAU / 64.0).cos(), (k * TAU / 64.0).sin()])
            .collect();
        let tris = (1..n - 1).map(|i| [0, i, i + 1]).collect();
        let boundary = (0..n)
            .map(|i| (i.min((i + 1) % n), i.max((i + 1) % n)))
            .collect();
        (uv, tris, boundary)
    }

    /// The fan of 400 points on a circle in one fixed metric (stretched 20
    /// to 1 along a diagonal) becomes Delaunay: Lawson flipping ends there.
    #[test]
    fn large_fan_flips_to_delaunay_in_a_fixed_metric() {
        let steps: Vec<f64> = (0..400).map(|k| k as f64 * 64.0 / 400.0).collect();
        let (uv, tris, boundary) = circle_fan(&steps);
        let (c, s, k) = (0.6f64, 0.8f64, 20.0f64);
        let m = [c * c + k * s * s, (1.0 - k) * c * s, s * s + k * c * c];
        let metric = vec![m; uv.len()];
        let (tris, delaunay) = delaunay_flips(&uv, Some(&metric), tris, &boundary);
        assert!(delaunay);
        assert_eq!(tris.len(), 398);
    }

    /// A metric that varies from corner to corner can make the flips go
    /// round: five points where Lawson flipping never ends. The flips stop
    /// and the face is reported as not Delaunay.
    #[test]
    fn flips_that_go_round_stop_and_are_reported() {
        let (uv, tris, boundary) = circle_fan(&[17.0, 29.0, 41.0, 48.0, 61.0]);
        let metric = [
            [2.17157287525381, -2.8284271247461903, 7.828427124746189],
            [11.0, 0.0, 1.0],
            [1.0, 0.0, 13.0],
            [5.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
        ];
        let (tris, delaunay) = delaunay_flips(&uv, Some(&metric), tris, &boundary);
        assert!(!delaunay);
        assert_eq!(tris.len(), 3);
    }

    /// In a varying metric an edge may have to come back once: Lawson
    /// flipping ends Delaunay here after an edge flipped away is made
    /// again. Never making it again left the face reported.
    #[test]
    fn flips_may_make_an_edge_again() {
        let (uv, tris, boundary) = circle_fan(&[5.0, 16.0, 17.0, 28.0, 40.0, 41.0]);
        let metric = [
            [14.0, 0.0, 1.0],
            [5.1005050633883355, -9.899494936611665, 24.899494936611664],
            [1.2928932188134525, -FRAC_1_SQRT_2, 2.707106781186547],
            [1.8786796564403576, -2.1213203435596424, 6.121320343559642],
            [20.631727983645295, -8.131727983645298, 4.368272016354704],
            [2.0, -1.0, 2.0],
        ];
        let (_, delaunay) = delaunay_flips(&uv, Some(&metric), tris, &boundary);
        assert!(delaunay);
    }

    /// A full sphere at a millionth of its radius runs into the triangle
    /// limit (in about 0.15 s), told apart from a stall.
    #[test]
    fn sphere_too_fine_reaches_the_triangle_limit() {
        let f = face(
            Surface::Sphere(Sphere::new([0.0; 3], 1.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0])),
            vec![],
        );
        let mut tess = Tessellator::new(1e-6);
        let tris = tess.face(&f).unwrap();
        assert!(tris.len() > MAX_TRIANGLES_PER_FACE);
        let counts = (tess.limited_faces, tess.stalled_faces, tess.rounds_faces);
        assert_eq!((tess.capped_faces, counts), (1, (1, 0, 0)));
    }

    /// A disc of r 5 with a hole whose arc runs 0.025 inside the rim (a
    /// glide's base), at 0.1: the rim's 16-gon and the arc's points,
    /// sampled each on their own, crossed, ear clipping degraded and the
    /// face covered part of the hole. The two edges are sampled finer
    /// until they no longer cross.
    #[test]
    fn hole_close_to_the_rim_keeps_out_of_it() {
        let (r, rh, a0, a1) = (5.0f64, 4.975f64, 0.3f64, 2.8f64);
        let z = [0.0, 0.0, 1.0];
        let at = |a: f64| [rh * a.cos(), rh * a.sin(), 0.0];
        let f = face(
            Surface::Plane(Plane::new([0.0; 3], z, [1.0, 0.0, 0.0])),
            vec![
                vec![(circle_edge(0, 0.0, r), false)],
                vec![
                    (line_edge(1, at(a0), at(a1)), false),
                    (ring(2, [0.0; 3], z, [rh, 0.0, 0.0], a0, a1), true),
                ],
            ],
        );
        let mut tess = Tessellator::new(0.1);
        let tris = tess.body(&Body {
            faces: vec![f],
            transform: None,
        });
        assert_eq!(tess.degraded_faces, 0);
        let hole = rh * rh / 2.0 * ((a1 - a0) - (a1 - a0).sin());
        let want = PI * r * r - hole;
        let got = total_area(&tris);
        assert!((got - want).abs() < 0.01 * want, "{got} != {want}");
    }

    /// The disc with the hole close to its rim, and the cylinder wall
    /// standing on the rim: the rim is sampled finer for the disc, and the
    /// wall takes the same points (no crack between them).
    #[test]
    fn resampled_edge_is_shared_with_a_curved_neighbour() {
        let (r, rh, a0, a1) = (5.0f64, 4.975f64, 0.3f64, 2.8f64);
        let z = [0.0, 0.0, 1.0];
        let at = |a: f64| [rh * a.cos(), rh * a.sin(), 0.0];
        let rim = circle_edge(0, 0.0, r);
        let disc = face(
            Surface::Plane(Plane::new([0.0; 3], z, [1.0, 0.0, 0.0])),
            vec![
                vec![(rim.clone(), false)],
                vec![
                    (line_edge(1, at(a0), at(a1)), false),
                    (ring(2, [0.0; 3], z, [rh, 0.0, 0.0], a0, a1), true),
                ],
            ],
        );
        let wall = face(
            Surface::Cone(Cone::new([0.0; 3], z, [r, 0.0, 0.0], 1.0, 0.0, 1.0)),
            vec![
                vec![(rim.clone(), true)],
                vec![(circle_edge(3, 1.0, r), false)],
            ],
        );
        let mut tess = Tessellator::new(0.1);
        let tris = tess.body(&Body {
            faces: vec![disc, wall],
            transform: None,
        });
        let first = Tessellator::new(0.1).sample_edge(&rim).len();
        let pts = tess.edge_points(&rim);
        assert!(pts.len() > first, "{} points, {first} at first", pts.len());
        // the wall's triangles have every rim point, and no other point on z = 0
        let key = |p: Vec3| p.map(|c| (c * 1e9).round() as i64);
        let on_rim: HashSet<_> = pts.iter().map(|&p| key(p)).collect();
        let wall_bottom: HashSet<_> = tris
            .iter()
            .flatten()
            .filter(|p| p[2].abs() < 1e-12 && (p[0].hypot(p[1]) - r).abs() < 1e-9)
            .map(|&p| key(p))
            .collect();
        assert_eq!(wall_bottom, on_rim);
    }

    /// A planar face whose arc A crosses B, which finer sampling separates,
    /// and C, an arc on A's own circle that crosses it however fine (the
    /// edges as one list: only their points matter here). A and C went
    /// back to their first sampling, B kept its finer one: coarse A against
    /// fine B crossed as before, and B's other face changed for nothing.
    /// Now every edge sampled finer for the face goes back with them, and
    /// the face is reported.
    #[test]
    fn crossing_left_in_a_face_resets_all_its_edges() {
        let z = [0.0, 0.0, 1.0];
        let x = [1.0, 0.0, 0.0];
        let f = face(
            Surface::Plane(Plane::new([0.0; 3], z, x)),
            vec![vec![
                (ring(0, [0.0; 3], z, x, 0.0, 1.0), false),
                (
                    ring(1, [0.0; 3], z, [1.0 - 3e-4, 0.0, 0.0], 0.2, 0.8),
                    false,
                ),
                (ring(2, [0.0; 3], z, x, 0.45, 1.5), false),
            ]],
        );
        let body = Body {
            faces: vec![f],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-3);
        let first: Vec<usize> = (0..3)
            .map(|i| tess.edge_points(&body.faces[0].loops[0][i].0).len())
            .collect();
        tess.edge_pts.clear();
        tess.separate_crossing_edges(&body);
        let after: Vec<usize> = (0..3)
            .map(|i| tess.edge_points(&body.faces[0].loops[0][i].0).len())
            .collect();
        assert_eq!(after, first);
        assert!(tess.edge_tol.is_empty(), "{:?}", tess.edge_tol);
        assert_eq!(tess.crossing_faces, 1);
    }

    /// As above, and B also bounds a second face with D, an arc on A's
    /// circle that B crosses until both are sampled finer. When B goes
    /// back for the first face, D, sampled finer for the second face only,
    /// must go back too: the second face would be left half refined. Both
    /// faces must still cross at the end, and D must cross B with the
    /// second face on its own (else nothing is refined and the test passes
    /// whatever the reset does).
    #[test]
    fn crossing_reset_reaches_the_faces_of_the_edges_it_resets() {
        let z = [0.0, 0.0, 1.0];
        let x = [1.0, 0.0, 0.0];
        let b = (
            ring(1, [0.0; 3], z, [1.0 - 3e-4, 0.0, 0.0], 0.2, 0.8),
            false,
        );
        let plane = || Surface::Plane(Plane::new([0.0; 3], z, x));
        let body = Body {
            faces: vec![
                face(
                    plane(),
                    vec![vec![
                        (ring(0, [0.0; 3], z, x, 0.0, 1.0), false),
                        b.clone(),
                        (ring(2, [0.0; 3], z, x, 0.45, 1.5), false),
                    ]],
                ),
                face(
                    plane(),
                    vec![vec![b, (ring(3, [0.0; 3], z, x, 0.1, 0.9), false)]],
                ),
            ],
            transform: None,
        };
        let edges: Vec<&Rc<Edge>> = body
            .faces
            .iter()
            .flat_map(|f| f.loops[0].iter().map(|(e, _)| e))
            .collect();
        let mut tess = Tessellator::new(1e-3);
        let first: Vec<usize> = edges.iter().map(|e| tess.edge_points(e).len()).collect();
        tess.edge_pts.clear();
        tess.separate_crossing_edges(&body);
        let after: Vec<usize> = edges.iter().map(|e| tess.edge_points(e).len()).collect();
        assert_eq!(after, first);
        assert!(tess.edge_tol.is_empty(), "{:?}", tess.edge_tol);
        // both faces are back at their first sampling, and cross
        assert_eq!(tess.crossing_faces, 2);
        // the second face alone: B and D cross and are sampled finer
        let second = Body {
            faces: vec![body.faces[1].clone()],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-3);
        tess.separate_crossing_edges(&second);
        assert_eq!(tess.crossing_faces, 0);
        assert!(tess.edge_tol.contains_key(&3), "{:?}", tess.edge_tol);
    }

    /// Points beside a sphere's pole are not on it; one 2e-8 of the size
    /// off it is (as on a handle's slot ends). Refinement turned a point by
    /// a hundredth of the face's u range: on a lune 0.001 wide that took a
    /// corner 0.01 off the axis (1e-4 for a lune 0.1 wide) for the pole.
    #[test]
    fn regular_point_beside_a_pole_is_not_the_pole() {
        let (x, z) = ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        let surf = Surface::Sphere(Sphere::new([0.0; 3], 1.0, x, z));
        let du = 0.001f64;
        // a lune from the equator up to 0.01 off the axis, and two points
        // near the pole
        let at = |rho: f64, a: f64| [rho * a.cos(), rho * a.sin(), (1.0 - rho * rho).sqrt()];
        let xyz = [
            [1.0, 0.0, 0.0],
            [du.cos(), du.sin(), 0.0],
            at(0.01, du),
            at(0.01, 0.0),
            at(2e-5, 0.0),
            at(2e-8, 0.0),
        ];
        let uv: Vec<Vec2> = xyz.iter().map(|&p| surf.inverse(p)).collect();
        assert_eq!(
            on_pole(&surf, &uv, &xyz),
            [false, false, false, false, false, true]
        );
    }

    /// A quarter of a hemisphere, from the equator up two meridians to the
    /// pole, whose vertex there lies 3e-8 off the sphere's pole (as bodies
    /// a little off their own centres have it). The vertex was not taken
    /// for the pole: its u came from the atan2 of almost nothing, the uv
    /// polygon crossed itself, and the face spilled over its meridian (the
    /// slot ends of a handle).
    #[test]
    fn pole_vertex_a_hair_off_the_pole_is_the_pole() {
        let (x, y, z) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        let quarter = FRAC_PI_2;
        let f = face(
            Surface::Sphere(Sphere::new([3e-8, 0.0, 0.0], 1.0, x, z)),
            vec![vec![
                (ring(0, [0.0; 3], z, x, 0.0, quarter), false),
                (ring(1, [0.0; 3], x, y, 0.0, quarter), false),
                (ring(2, [0.0; 3], [0.0, -1.0, 0.0], x, 0.0, quarter), true),
            ]],
        );
        let mut tess = Tessellator::new(1e-3);
        let tris = tess.face(&f).unwrap();
        assert_eq!((tess.degraded_faces, tess.capped_faces), (0, 0));
        let got = total_area(&tris);
        assert!((got - PI / 2.0).abs() < 0.01 * PI / 2.0, "{got}");
    }

    /// A band's cut goes through a vertex of its first loop and cuts the
    /// second at the same u. Where the second runs along that u (a ruling,
    /// as on a tap's body where the outlet meets it), the band's polygon
    /// ran down the cut and back up the ruling, and ear clipping degraded.
    #[test]
    fn band_cut_avoids_the_other_loops_rulings() {
        let p = TAU;
        let top: Vec<Vec2> = [0.0, 1.0, 2.0, 2.5, 3.0, 3.5, 4.0, 4.5, 5.0, 5.5, 6.0]
            .iter()
            .map(|&u| [u, 1.0])
            .collect();
        // the first loop alone is cut at u 0
        assert_eq!(cut_u(&top, None, p, &[]), 0.0);
        let bottom = [[0.0, 0.0], [0.0, 0.3], [3.0, 0.3], [3.0, 0.0], [5.0, 0.0]];
        assert_eq!(cut_u(&top, None, p, &bottom), 1.0);
    }

    #[test]
    fn free_gap_goes_round_the_period() {
        let p = 10.0;
        assert_eq!(free_gap(&[], p), None);
        assert_eq!(free_gap(&[(1.0, 2.0)], 0.0), None);
        assert_eq!(free_gap(&[(1.0, 2.0)], p), Some((2.0, 11.0)));
        // the widest of two, one across the seam
        assert_eq!(free_gap(&[(-1.0, 1.0), (4.0, 5.0)], p), Some((5.0, 9.0)));
        // overlapping spans merge
        assert_eq!(free_gap(&[(2.0, 4.0), (3.0, 8.0)], p), Some((8.0, 12.0)));
        assert_eq!(free_gap(&[(0.0, 10.0)], p), None);
    }

    /// An arc from -109 to 57 degrees (r 1 m) at 1 mm: bisected from its
    /// ends, its points passed the angles 0 and -90 degrees, where it
    /// reaches furthest along x and -y, by up to the tolerance (the part's
    /// extent came out up to 1 mm short). Its points include them now, and
    /// it keeps its eight segments at least.
    #[test]
    fn arc_points_include_its_extremes() {
        let (t0, t1) = (-1.9, 1.0);
        let at = |t: f64| [t.cos(), t.sin(), 0.0];
        let curve = Curve::ellipse([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 1.0);
        for reversed in [false, true] {
            // a reversed edge runs the curve backwards: ACIS negates its
            // parameters
            let (a, b) = if reversed { (t1, t0) } else { (t0, t1) };
            let edge = Edge {
                index: 0,
                start: at(a),
                end: at(b),
                t0: if reversed { -a } else { a },
                t1: if reversed { -b } else { b },
                curve: Some(curve.clone()),
                reversed,
                curve_lost: false,
            };
            let pts = Tessellator::new(1e-3).sample_edge(&edge);
            let most = |k: usize, s: f64| pts.iter().map(|p| s * p[k]).fold(f64::MIN, f64::max);
            assert!(
                most(0, 1.0) >= 1.0 - 1e-12,
                "{reversed}: x {}",
                most(0, 1.0)
            );
            assert!(
                most(1, -1.0) >= 1.0 - 1e-12,
                "{reversed}: y {}",
                -most(1, -1.0)
            );
            assert!(pts.len() >= 9, "{reversed}: {} points", pts.len());
            assert_eq!((pts[0], pts[pts.len() - 1]), (edge.start, edge.end));
        }
    }

    /// A reversed edge whose parameter range is symmetric about 0 (r 1 m,
    /// parameters -1.2 to 1.2 from a major axis 30 degrees off x, at 1 mm):
    /// the curve's direction cannot be told from the range's middle, where
    /// running it forwards and backwards meet. Its points include where it
    /// reaches furthest along x (parameter -30 degrees) and y (60 degrees),
    /// not their mirror images.
    #[test]
    fn reversed_symmetric_arc_points_include_its_extremes() {
        let major = [FRAC_PI_6.cos(), FRAC_PI_6.sin(), 0.0];
        let curve = Curve::ellipse([0.0; 3], [0.0, 0.0, 1.0], major, 1.0);
        let (a, b) = (1.2, -1.2);
        let edge = Edge {
            index: 0,
            start: curve.eval(a),
            end: curve.eval(b),
            t0: -a,
            t1: -b,
            curve: Some(curve.clone()),
            reversed: true,
            curve_lost: false,
        };
        let pts = Tessellator::new(1e-3).sample_edge(&edge);
        let most = |k: usize| pts.iter().map(|p| p[k]).fold(f64::MIN, f64::max);
        assert!(most(0) >= 1.0 - 1e-12, "x {}", most(0));
        assert!(most(1) >= 1.0 - 1e-12, "y {}", most(1));
        assert_eq!((pts[0], pts[pts.len() - 1]), (edge.start, edge.end));
    }

    /// An arc edge of r 1 whose parameters come from the file as they
    /// are (vertices at the curve's points there, so its curve is taken).
    fn raw_arc_edge(t0: f64, t1: f64) -> Edge {
        let curve = Curve::ellipse([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 1.0);
        Edge {
            index: 0,
            start: curve.eval(t0),
            end: curve.eval(t1),
            t0,
            t1,
            curve: Some(curve),
            reversed: false,
            curve_lost: false,
        }
    }

    /// Hostile arc parameters: at 1e17, past 2^56 (about 7.2e16) where
    /// adding a turn no longer changes a parameter, the search for the
    /// arc's extremes never ended; over 1,000 turns it added every turn's extremes (8,097
    /// points, a million turns 804,096). Now an edge has at most the
    /// sampling's 4,097 points and the extremes of one turn.
    #[test]
    fn hostile_arc_parameters_stay_bounded() {
        let tess = Tessellator::new(1e-4);
        for (t0, t1) in [
            (1e17, 1e17 + 1e12),
            (0.0, 1000.0 * TAU + 1.0),
            (-3e15, 3e15),
        ] {
            let pts = tess.sample_edge(&raw_arc_edge(t0, t1));
            assert!(pts.len() <= 4097 + 6, "{t0}..{t1}: {} points", pts.len());
        }
        for (t0, t1) in [
            (f64::NAN, 1.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, f64::NAN),
        ] {
            let mut e = raw_arc_edge(0.0, 1.0);
            (e.t0, e.t1) = (t0, t1);
            let pts = tess.sample_edge(&e);
            assert!(pts.len() <= 4097 + 6, "{t0}..{t1}: {} points", pts.len());
            assert!(
                pts.iter().flatten().all(|c| c.is_finite()),
                "{t0}..{t1}: {pts:?}"
            );
        }
    }

    /// The flip budget is the pairs of points; on a 32-bit target (wasm)
    /// it overflowed above 65,536 points (a panic, or wrapped to a small
    /// budget). It saturates now.
    #[test]
    fn flip_budget_saturates() {
        assert_eq!(flip_budget(0), 0);
        assert_eq!(flip_budget(70_000), 2_449_965_000);
        assert_eq!(flip_budget(usize::MAX), usize::MAX);
    }

    /// An arc (r 1 m, at 1 mm) whose range runs 0.1 mm further on one side
    /// than the other: bisected from its ends, its middle point lies 0.05 mm
    /// from where it reaches furthest along x. That point is as good as the
    /// extreme (x short by about a nanometre) and no extreme is added next
    /// to it: a segment of 0.05 mm, a sliver the grids along the arc would
    /// take.
    #[test]
    fn arc_extreme_next_to_a_point_is_left_out() {
        let curve = Curve::ellipse([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 1.0);
        let (a, b) = (-1.0, 1.0 + 1e-4);
        let edge = Edge {
            index: 0,
            start: curve.eval(a),
            end: curve.eval(b),
            t0: a,
            t1: b,
            curve: Some(curve.clone()),
            reversed: false,
            curve_lost: false,
        };
        let tol = 1e-3;
        let pts = Tessellator::new(tol).sample_edge(&edge);
        let most = pts.iter().map(|p| p[0]).fold(f64::MIN, f64::max);
        assert!(most >= 1.0 - 0.1 * tol, "x {most}");
        for w in pts.windows(2) {
            assert!(length(sub(w[1], w[0])) > 0.1 * tol, "{:?}", w);
        }
    }

    #[test]
    fn body_size_spans_its_edge_curves() {
        // a disc's only vertex is one point of its rim, a tube's two are one
        // above the other: the size comes from the curves, not the vertices
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let disc = face(plane, vec![vec![(circle_edge(0, 0.0, 1.0), false)]]);
        let tube = face(
            Surface::Cone(Cone::new(
                [0.0; 3],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
                1.0,
                0.0,
                1.0,
            )),
            vec![
                vec![(circle_edge(1, 0.0, 1.0), true)],
                vec![(circle_edge(2, 1.0, 1.0), false)],
            ],
        );
        for (f, diag) in [(disc, 8f64.sqrt()), (tube, 3.0)] {
            let mut t = Tessellator::new(1e-4);
            t.body(&Body {
                faces: vec![f],
                transform: None,
            });
            assert!(
                (t.tol - 1e-3 * diag).abs() < 1e-3 * t.tol,
                "tol {} for a body {diag} across",
                t.tol
            );
        }
    }

    /// A spline edge with a negative weight (1, -1, 1) runs off through
    /// infinity between its vertices (3.75 m off at a quarter of the way
    /// from its middle): its points outside its control points' box are
    /// left out of the body's size, which stays within that box (1 m by
    /// 0.5 m), not 4 m.
    #[test]
    fn body_size_skips_curve_points_outside_the_curve() {
        let (a, b) = ([0.0; 3], [1.0, 0.0, 0.0]);
        let bs = BSplineCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            vec![a, [0.5, 0.5, 0.0], b],
            Some(vec![1.0, -1.0, 1.0]),
        );
        let arc = Rc::new(Edge {
            index: 0,
            start: a,
            end: b,
            t0: 0.0,
            t1: 1.0,
            curve: Some(Curve::Spline(bs)),
            reversed: false,
            curve_lost: false,
        });
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let f = face(plane, vec![vec![(arc, false), (line_edge(1, b, a), false)]]);
        let mut t = Tessellator::new(1e-4);
        t.body(&Body {
            faces: vec![f],
            transform: None,
        });
        assert!(t.tol <= 1e-3 * 1.25f64.sqrt(), "tol {}", t.tol);
    }

    /// The tolerance by body size: 0.1 % of it, at least the absolute
    /// tolerance (0.1 mm), at most `coarsest` (0.5 mm) unless 0.02 % of
    /// the size is more; the same in a drawing in metres, millimetres and
    /// inches (all three in the drawing's units, as the conversion gives
    /// them).
    #[test]
    fn body_tolerance_by_size_is_capped() {
        use crate::convert::COARSEST_M;
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        // a square plate whose diagonal is `diag` drawing units
        let tol_for = |diag: f64, unit: f64| {
            let mut t = Tessellator::new(1e-4 / unit);
            t.coarsest = COARSEST_M / unit;
            t.body(&Body {
                faces: vec![face(plane.clone(), vec![square(diag / 2f64.sqrt())])],
                transform: None,
            });
            t.tol * unit
        };
        // size in metres, tolerance in metres
        let want = [
            (0.05, 1e-4),
            (0.1, 1e-4),
            (0.4, 4e-4),
            (0.5, 5e-4),
            (1.0, 5e-4),
            (2.5, 5e-4),
            (2.6, 5.2e-4),
            (400.0, 0.08),
        ];
        for unit in [1.0, 0.001, 0.0254] {
            let mut last = 0.0;
            for (size, tol) in want {
                let got = tol_for(size / unit, unit);
                assert!(
                    (got - tol).abs() < 1e-9 * tol.max(1.0),
                    "{size} m in units of {unit} m: {got} m, not {tol}"
                );
                assert!(got >= last);
                last = got;
            }
        }
        // a body in millimetres with a 0.001 scale in a drawing in metres
        let mut t = Tessellator::new(1e-4);
        t.coarsest = COARSEST_M;
        t.body(&Body {
            faces: vec![face(plane, vec![square(1000.0 / 2f64.sqrt())])],
            transform: Some((
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                [0.0; 3],
                0.001,
            )),
        });
        assert!((t.tol - 0.5).abs() < 1e-9, "{} mm", t.tol);
    }

    /// A plate 2 m long whose long side is a shallow arc (R 10 m over its
    /// 2 m): at 0.1 % of its size (2.2 mm) the arc was eight segments, 0.78
    /// mm inside it; at the 0.5 mm cap it is within that (16 segments,
    /// 0.2 mm).
    #[test]
    fn large_plate_arc_keeps_the_capped_tolerance() {
        use crate::convert::COARSEST_M;
        let (r, t) = (10.0, 0.1002);
        let arc = ring(0, [0.0; 3], [0.0, 0.0, 1.0], [r, 0.0, 0.0], -t, t);
        let (a, b) = (arc.start, arc.end);
        let (c, d) = ([b[0] - 1.0, b[1], 0.0], [a[0] - 1.0, a[1], 0.0]);
        let plane = Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]));
        let f = face(
            plane,
            vec![vec![
                (arc, false),
                (line_edge(1, b, c), false),
                (line_edge(2, c, d), false),
                (line_edge(3, d, a), false),
            ]],
        );
        let mut t = Tessellator::new(1e-4);
        t.coarsest = COARSEST_M;
        t.body(&Body {
            faces: vec![f],
            transform: None,
        });
        let pts = &t.edge_pts[&0];
        let mut sag: f64 = 0.0;
        for w in pts.windows(2) {
            for i in 0..=32 {
                let p = add(w[0], mul(sub(w[1], w[0]), i as f64 / 32.0));
                sag = sag.max(r - p[0].hypot(p[1]));
            }
        }
        assert!(sag <= 5e-4, "{} mm inside the arc", sag * 1e3);
    }

    #[test]
    fn body_transform_scales_tolerance() {
        let f = face(
            Surface::Plane(Plane::new([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])),
            vec![square(1000.0)],
        );
        let mm_to_m = (
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            [0.0; 3],
            0.001,
        );
        let tris = Tessellator::new(1e-4).body(&Body {
            faces: vec![f],
            transform: Some(mm_to_m),
        });
        assert!((total_area(&tris) - 1.0).abs() < 1e-9);
    }
}
