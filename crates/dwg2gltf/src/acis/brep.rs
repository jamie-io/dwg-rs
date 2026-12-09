// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Boundary representation built from ACIS records: faces with surfaces and
//! loops of edges with curves.
//!
//! Surfaces use their own (u, v) parameterisation with an inverse (point ->
//! u, v); faces are tessellated in that domain. Curves keep ACIS's parameter
//! so edge ranges stored in the file apply. u/v of analytic surfaces are
//! scaled to roughly arc length so the uv domain is not badly distorted.

use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, TAU};
use std::rc::Rc;

use super::nurbs::{BSplineCurve, BSplineSurface, clamp_knots};
use super::sab::{Field, Model, Record};
use crate::geom::{Vec2, Vec3, ZERO, add, cross, dist2, dot, length, mul, normalize, sub};
use crate::limits::{
    MAX_ACIS_FLAT_TOKENS, MAX_ACIS_STREAM_CONTROL_POINTS, MAX_ACIS_STREAM_TOKENS,
    MAX_SPLINE_DEGREE, MAX_SURFACE_CONTROL_POINTS,
};

// -- token helpers ---------------------------------------------------------------

/// SAB writes logicals as booleans, SAT as words (forward/reversed, ...),
/// ACIS 1.x SAT as 0/1.
fn flag(f: &Field) -> bool {
    match f {
        Field::Bool(b) => *b,
        Field::Int(i) => *i == 1,
        Field::Str(s) => matches!(s.as_str(), "reversed" | "reverse" | "double" | "in"),
        _ => false,
    }
}

fn vec3(f: &Field) -> Option<Vec3> {
    match f {
        Field::Vec3(v) => Some(*v),
        _ => None,
    }
}

/// SAT stores vectors as loose numbers; group them per geometry type.
fn sat_layout(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "point" => "v",
        "straight-curve" => "vv",
        "ellipse-curve" => "vvvn",
        "plane-surface" => "vvv",
        "cone-surface" => "vvvn",
        "sphere-surface" => "vnvv",
        "torus-surface" => "vvnnv",
        _ => return None,
    })
}

/// Python's max(): NaN-aware the way `>` comparisons are.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub(crate) fn py_max(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    values.into_iter().fold(None, |acc, x| match acc {
        Some(m) if !(x > m) => Some(m),
        _ => Some(x),
    })
}

#[derive(Debug)]
struct BadSpline;

/// Sequential reader over a flattened subtype token list.
struct Cursor<'a> {
    t: &'a [Field],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<&Field> {
        self.t.get(self.i)
    }

    fn next(&mut self) -> Option<&Field> {
        let v = self.t.get(self.i);
        self.i += 1;
        v
    }

    fn num(&mut self) -> Result<f64, BadSpline> {
        match self.next() {
            Some(Field::Enum(v)) => Ok(*v as f64),
            Some(f) => f.num().ok_or(BadSpline),
            None => Err(BadSpline),
        }
    }

    fn int(&mut self) -> Result<i64, BadSpline> {
        let v = self.num()?;
        if v.is_finite() {
            Ok(v.trunc() as i64)
        } else {
            Err(BadSpline)
        }
    }

    /// A count, degree or multiplicity; garbage values are rejected.
    fn count(&mut self) -> Result<usize, BadSpline> {
        usize::try_from(self.int()?)
            .ok()
            .filter(|&n| n < 1_000_000)
            .ok_or(BadSpline)
    }

    /// Tokens not read yet.
    fn left(&self) -> usize {
        self.t.len().saturating_sub(self.i)
    }

    fn knots(&mut self, n: usize) -> Result<Vec<f64>, BadSpline> {
        let mut pairs = vec![];
        // every knot past the first degree + 1 needs a control point, three
        // tokens or more: a vector longer than the data left is garbage (and
        // would be allocated before anything else is checked)
        let mut total = 0usize;
        for _ in 0..n {
            let value = self.num()?;
            // a negative multiplicity contributes nothing
            let mult = self.int()?.max(0);
            let mult = usize::try_from(mult)
                .ok()
                .filter(|&m| m < 1_000_000)
                .ok_or(BadSpline)?;
            total += mult;
            if total > self.t.len() {
                return Err(BadSpline);
            }
            pairs.push((value, mult));
        }
        Ok(clamp_knots(&pairs))
    }

    fn point(&mut self) -> Result<Vec3, BadSpline> {
        Ok([self.num()?, self.num()?, self.num()?])
    }
}

fn flatten(tokens: &[Field], out: &mut Vec<Field>) {
    for t in tokens {
        match t {
            Field::List(inner) => flatten(inner, out),
            // SAB vectors inside spline data
            Field::Vec3(v) => out.extend(v.iter().map(|&c| Field::Float(c))),
            _ => out.push(t.clone()),
        }
    }
}

/// A curve of a sum surface: a line (root, direction, its interval) or a
/// B-spline.
enum SumCurve {
    Straight(Vec3, Vec3, Option<[Option<f64>; 2]>),
    Spline(BSplineCurve),
}

/// An interval as SAB writes it: for each end a logical whether it is
/// bounded, then its value if it is.
fn interval(t: &[Field], i: &mut usize) -> Option<[Option<f64>; 2]> {
    let mut end = || {
        let Field::Bool(bounded) = *t.get(*i)? else {
            return None;
        };
        *i += 1;
        if !bounded {
            return Some(None);
        }
        let v = t.get(*i)?.num()?;
        *i += 1;
        Some(Some(v))
    };
    Some([end()?, end()?])
}

/// An interval as SAB or SAT writes it: per end a logical (SAB) or a
/// word `I` / `F` (SAT, infinite or finite), then its value if bounded.
fn any_interval(t: &[Field], i: &mut usize) -> Option<[Option<f64>; 2]> {
    let mut end = || {
        let bounded = match t.get(*i)? {
            Field::Bool(b) => *b,
            Field::Type(w) | Field::Str(w) if w == "I" || w == "F" => w == "F",
            _ => return None,
        };
        *i += 1;
        if !bounded {
            return Some(None);
        }
        let v = t.get(*i)?.num()?;
        *i += 1;
        Some(Some(v))
    };
    Some([end()?, end()?])
}

/// The arc `c + x cos t + y sin t`, t from `t0` to `t1` (an ellipse where
/// x and y differ), as a rational quadratic B-spline (The NURBS Book
/// A7.1): pieces of at most an eighth of a turn (see [`arc_pieces`]),
/// knots at their ends' t.
/// Knots, control points, weights; None for a zero x and y.
#[allow(clippy::type_complexity)]
fn arc(c: Vec3, x: Vec3, y: Vec3, t0: f64, t1: f64) -> Option<(Vec<f64>, Vec<Vec3>, Vec<f64>)> {
    let size = length(x).max(length(y));
    if size.is_nan() || size <= 1e-12 * length(c).max(1.0) || t0 == t1 {
        return None;
    }
    let n = arc_pieces(t0, t1);
    let step = (t1 - t0) / n as f64;
    let half = (step / 2.0).cos();
    let at = |t: f64, r: f64| add(c, mul(add(mul(x, t.cos()), mul(y, t.sin())), r));
    let mut knots = vec![t0; 3];
    let (mut ctrl, mut w) = (vec![at(t0, 1.0)], vec![1.0]);
    for k in 0..n {
        let a = t0 + step * k as f64;
        let b = if k + 1 == n { t1 } else { a + step };
        ctrl.extend([at((a + b) / 2.0, 1.0 / half), at(b, 1.0)]);
        w.extend([half, 1.0]);
        knots.extend(if k + 1 == n {
            [b; 3].to_vec()
        } else {
            vec![b; 2]
        });
    }
    Some((knots, ctrl, w))
}

/// The pieces of [`arc`] from `t0` to `t1`: at most an eighth of a turn
/// each. A rational arc's parameter runs unevenly along it, the more so
/// the longer the piece; refinement splits at parameter midpoints, and on
/// quarter turns it needed up to 1.75 times the triangles a torus face
/// does, on eighths as many.
fn arc_pieces(t0: f64, t1: f64) -> usize {
    ((t1 - t0).abs() / FRAC_PI_4 - 1e-9).ceil().max(1.0) as usize
}

enum Bs3 {
    Curve(BSplineCurve),
    Surface(BSplineSurface),
}

/// Parse an ACIS bs3_curve / bs3_surface whose 'nubs'/'nurbs' marker is at i.
fn bs3_at(tokens: &[Field], i: usize, surface: bool) -> Result<Bs3, BadSpline> {
    let mut c = Cursor { t: tokens, i };
    let rational = c.next().is_some_and(|f| f.is_type("nurbs"));
    if surface {
        let (du, dv) = (c.count()?, c.count()?);
        if du.max(dv) > MAX_SPLINE_DEGREE {
            return Err(BadSpline);
        }
        if rational && matches!(c.peek(), Some(Field::Type(_))) {
            c.next(); // which directions are rational: both / u / v
        }
        // closure u, v (open / closed / periodic), then singularity u, v
        let closed = |f: Option<&Field>| match f {
            Some(Field::Enum(v) | Field::Int(v)) => *v != 0,
            Some(Field::Type(t)) => matches!(t.as_str(), "closed" | "periodic"),
            _ => false,
        };
        let (closed_u, closed_v) = (closed(c.next()), closed(c.next()));
        c.next();
        c.next();
        let (nku, nkv) = (c.count()?, c.count()?);
        let ku = c.knots(nku)?;
        let kv = c.knots(nkv)?;
        let (nu, nv) = (
            ku.len().saturating_sub(du + 1),
            kv.len().saturating_sub(dv + 1),
        );
        if nu < 1 || nv < 1 || nu <= du || nv <= dv {
            return Err(BadSpline);
        }
        // three tokens or more per control point must still be there
        if nu
            .checked_mul(nv)
            .and_then(|n| n.checked_mul(3))
            .is_none_or(|n| n > c.left())
        {
            return Err(BadSpline);
        }
        let mut ctrl = vec![vec![ZERO; nv]; nu];
        let mut weights = vec![vec![1.0; nv]; nu];
        // ACIS writes control points with u varying fastest
        for j in 0..nv {
            for i in 0..nu {
                ctrl[i][j] = c.point()?;
                if rational {
                    weights[i][j] = c.num()?;
                }
            }
        }
        let mut srf = BSplineSurface::new(du, dv, ku, kv, ctrl, rational.then_some(weights));
        (srf.closed_u, srf.closed_v) = (closed_u, closed_v);
        return Ok(Bs3::Surface(srf));
    }
    let degree = c.count()?;
    if degree > MAX_SPLINE_DEGREE {
        return Err(BadSpline);
    }
    c.next(); // closure
    let nk = c.count()?;
    let knots = c.knots(nk)?;
    let n = knots.len().saturating_sub(degree + 1);
    if n < 2 || n <= degree || n.saturating_mul(3) > c.left() {
        return Err(BadSpline);
    }
    let mut ctrl = Vec::with_capacity(n);
    let mut weights = Vec::with_capacity(n);
    for _ in 0..n {
        ctrl.push(c.point()?);
        if rational {
            weights.push(c.num()?);
        }
    }
    Ok(Bs3::Curve(BSplineCurve::new(
        degree,
        knots,
        ctrl,
        rational.then_some(weights),
    )))
}

/// A 2D curve in a surface's parameter space (bs2_curve) whose
/// 'nubs'/'nurbs' marker is at i: (degree, knots, control points, weights).
fn bs2_at(
    tokens: &[Field],
    i: usize,
) -> Result<(usize, Vec<f64>, Vec<Vec2>, Option<Vec<f64>>), BadSpline> {
    let mut c = Cursor { t: tokens, i };
    let rational = c.next().is_some_and(|f| f.is_type("nurbs"));
    let degree = c.count()?;
    if degree > MAX_SPLINE_DEGREE {
        return Err(BadSpline);
    }
    c.next(); // closure
    let nk = c.count()?;
    let knots = c.knots(nk)?;
    let n = knots.len().saturating_sub(degree + 1);
    if n < 2 || n <= degree || n.saturating_mul(2) > c.left() {
        return Err(BadSpline);
    }
    let mut ctrl = Vec::with_capacity(n);
    let mut weights = Vec::with_capacity(n);
    for _ in 0..n {
        ctrl.push([c.num()?, c.num()?]);
        if rational {
            weights.push(c.num()?);
        }
    }
    Ok((degree, knots, ctrl, rational.then_some(weights)))
}

/// A curve given as a surface along a 2D parameter curve (ACIS `parcur`),
/// sampled into a polyline B-spline with the 2D curve's parameters. ACIS 7.0
/// files (DWG 2007, 2010) keep only the knots of such an intcurve's 3D
/// approximation, so the curve has to come from its surface.
fn curve_on_surface(srf: &BSplineSurface, uv: &BSplineCurve) -> Option<BSplineCurve> {
    curve_on(&|u, v| srf.eval(u, v), uv)
}

/// [`curve_on_surface`] for any surface given as `S(u, v)`.
fn curve_on(srf: &dyn Fn(f64, f64) -> Vec3, uv: &BSplineCurve) -> Option<BSplineCurve> {
    const SAMPLES: usize = 512;
    let (t0, t1) = (uv.t0, uv.t1);
    if !(t0.is_finite() && t1.is_finite() && t1 > t0) {
        return None;
    }
    let ts: Vec<f64> = (0..=SAMPLES)
        .map(|k| t0 + (t1 - t0) * k as f64 / SAMPLES as f64)
        .collect();
    let ctrl: Vec<Vec3> = ts
        .iter()
        .map(|&t| {
            let p = uv.eval(t);
            srf(p[0], p[1])
        })
        .collect();
    if !ctrl.iter().flatten().all(|c| c.is_finite()) {
        return None;
    }
    let mut knots = Vec::with_capacity(ts.len() + 2);
    knots.push(t0);
    knots.extend(&ts);
    knots.push(t1);
    Some(BSplineCurve::new(1, knots, ctrl, None))
}

/// An intcurve's own 3D curve: the bs3 right after its subtype's header
/// (the subtype name, then a version and an approximation enum in newer
/// streams, `exact_int_cur 21500 E0 nubs ...`, or a word such as `full`).
/// Nothing where that slot holds no B-spline (`par_int_cur` keeps only the
/// knots there): a `nubs` further on belongs to a 2D curve, a support or
/// a blend's centre curve, and taking the first one anywhere read a 2D
/// curve as the edge's 3D curve.
fn own_bs3(flat: &[Field]) -> Option<BSplineCurve> {
    let marker = |t: &Field| t.is_type("nubs") || t.is_type("nurbs");
    let mut i = 1;
    while i < 3
        && flat.get(i).is_some_and(|t| {
            t.is_num()
                || matches!(t, Field::Enum(_))
                || (matches!(t, Field::Type(_)) && !marker(t) && !t.is_type("nullbs"))
        })
    {
        i += 1;
    }
    if !flat.get(i).is_some_and(marker) {
        return None;
    }
    match bs3_at(flat, i, false) {
        Ok(Bs3::Curve(c)) => Some(c),
        _ => None,
    }
}

/// Every bs3 curve/surface definition in a subtype's token list. Procedural
/// subtypes (blends, sweeps, offsets) also embed their support geometry, so
/// the caller picks the candidate that fits the topology.
fn all_bs3(tokens: &[Field], surface: bool) -> Vec<Bs3> {
    let mut found = vec![];
    for (i, t) in tokens.iter().enumerate() {
        if t.is_type("nubs") || t.is_type("nurbs") {
            // surfaces have two degrees in a row
            let next_is_num = tokens.get(i + 2).is_some_and(Field::is_num);
            if next_is_num != surface {
                continue;
            }
            if let Ok(bs) = bs3_at(tokens, i, surface) {
                found.push(bs);
            }
        }
    }
    found
}

// -- curves -----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Curve {
    /// P = root + t * dir
    Straight {
        root: Vec3,
        dir: Vec3,
    },
    Ellipse {
        center: Vec3,
        major: Vec3,
        minor: Vec3,
    },
    Spline(BSplineCurve),
}

impl Curve {
    pub fn straight(root: Vec3, dir: Vec3) -> Curve {
        Curve::Straight { root, dir }
    }

    pub fn ellipse(center: Vec3, normal: Vec3, major: Vec3, ratio: f64) -> Curve {
        Curve::Ellipse {
            center,
            major,
            minor: mul(cross(normalize(normal), major), ratio),
        }
    }

    pub fn eval(&self, t: f64) -> Vec3 {
        match self {
            Curve::Straight { root, dir } => add(*root, mul(*dir, t)),
            Curve::Ellipse {
                center,
                major,
                minor,
            } => add(*center, add(mul(*major, t.cos()), mul(*minor, t.sin()))),
            Curve::Spline(bs) => bs.eval(t),
        }
    }

    /// The parameter of a point on the curve: exact for analytic curves, the
    /// nearest point for splines (old SAT edges carry no parameters).
    pub fn param(&self, p: Vec3) -> Option<f64> {
        match self {
            Curve::Straight { root, dir } => {
                Some(dot(sub(p, *root), *dir) / nonzero(dot(*dir, *dir)))
            }
            Curve::Ellipse {
                center,
                major,
                minor,
            } => {
                let d = sub(p, *center);
                Some(
                    (dot(d, *minor) / nonzero(dot(*minor, *minor)))
                        .atan2(dot(d, *major) / nonzero(dot(*major, *major))),
                )
            }
            Curve::Spline(bs) => spline_param(bs, p),
        }
    }

    pub fn period(&self) -> Option<f64> {
        matches!(self, Curve::Ellipse { .. }).then_some(TAU)
    }
}

/// The parameter of the point on `bs` nearest to `p`: the closest of dense
/// samples, refined by golden-section search between its neighbours.
fn spline_param(bs: &BSplineCurve, p: Vec3) -> Option<f64> {
    let (t0, t1) = (bs.t0, bs.t1);
    if !(t0.is_finite() && t1.is_finite() && t1 >= t0) {
        return None;
    }
    let n = (8 * bs.ctrl.len()).clamp(64, 4096);
    let at = |k: usize| t0 + (t1 - t0) * k as f64 / n as f64;
    let d = |t: f64| dist2(bs.eval(t), p);
    let best = (0..=n).min_by(|&a, &b| d(at(a)).total_cmp(&d(at(b))))?;
    let (mut a, mut b) = (at(best.saturating_sub(1)), at((best + 1).min(n)));
    const G: f64 = 0.618_033_988_749_894_8;
    for _ in 0..60 {
        let (x1, x2) = (b - G * (b - a), a + G * (b - a));
        if d(x1) <= d(x2) {
            b = x2;
        } else {
            a = x1;
        }
    }
    let t = 0.5 * (a + b);
    t.is_finite().then_some(t)
}

/// An edge from a vertex back to it, on a spline that is closed too.
fn closed_spline_edge(bs: &BSplineCurve, p0: Vec3, p1: Vec3) -> bool {
    let size = bs
        .ctrl
        .iter()
        .map(|&q| length(sub(q, bs.ctrl[0])))
        .fold(0.0, f64::max);
    let near = |a: Vec3, b: Vec3| length(sub(a, b)) <= 1e-6 * size;
    size > 0.0 && near(p0, p1) && near(bs.eval(bs.t0), bs.eval(bs.t1))
}

/// `x or 1.0`
fn nonzero(x: f64) -> f64 {
    if x != 0.0 { x } else { 1.0 }
}

// -- surfaces ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Plane {
    o: Vec3,
    u: Vec3,
    v: Vec3,
}

impl Plane {
    pub fn new(root: Vec3, normal: Vec3, udir: Vec3) -> Plane {
        let n = normalize(normal);
        let u = if length(udir) > 1e-12 {
            normalize(udir)
        } else {
            any_perp(n)
        };
        Plane {
            o: root,
            u,
            v: cross(n, u),
        }
    }
}

/// Elliptic cone/cylinder: base ellipse (centre, axis, major axis, ratio),
/// half angle given as sin/cos. u = arc length on the base, v = axial distance.
#[derive(Debug, Clone)]
pub struct Cone {
    c: Vec3,
    a: Vec3,
    r: f64,
    x: Vec3,
    y: Vec3,
    ratio: f64,
    slope: f64,
}

impl Cone {
    pub fn new(center: Vec3, axis: Vec3, major: Vec3, ratio: f64, sin_a: f64, cos_a: f64) -> Cone {
        let a = normalize(axis);
        let x = normalize(major);
        Cone {
            c: center,
            a,
            r: length(major),
            x,
            y: cross(a, x),
            ratio: nonzero(ratio),
            slope: if cos_a.abs() > 1e-12 {
                sin_a / cos_a
            } else {
                0.0
            },
        }
    }

    /// The sign convention of the half angle varies; take the other sign
    /// only when it reproduces the face's own boundary points clearly better
    /// (by more than `tol`). Points on the base ellipse fit either sign, so
    /// a face bounded by it alone keeps the stored sign.
    pub fn fit_slope_sign(&mut self, points: &[Vec3], tol: f64) {
        if self.slope == 0.0 || points.is_empty() {
            return;
        }
        let err = |cone: &Cone| -> f64 {
            points
                .iter()
                .map(|&p| {
                    let [u, v] = cone.inverse(p);
                    length(sub(cone.eval(u, v), p))
                })
                .sum()
        };
        let e1 = err(self);
        self.slope = -self.slope;
        if err(self) >= e1 - tol {
            self.slope = -self.slope;
        }
    }

    fn eval(&self, u: f64, v: f64) -> Vec3 {
        let ang = u / self.r;
        let r = (self.r + v * self.slope) / self.r;
        let radial = add(
            mul(self.x, self.r * r * ang.cos()),
            mul(self.y, self.r * r * self.ratio * ang.sin()),
        );
        add(self.c, add(mul(self.a, v), radial))
    }

    fn inverse(&self, p: Vec3) -> Vec2 {
        let d = sub(p, self.c);
        let ang = (dot(d, self.y) / self.ratio).atan2(dot(d, self.x));
        [ang * self.r, dot(d, self.a)]
    }

    /// Distance of `p` from the cone: from the nearer of its two lines in
    /// the plane through the axis and `p` (the nappes on both sides of the
    /// apex); an elliptic one from the point at `p`'s parameters.
    fn distance(&self, p: Vec3) -> f64 {
        if self.ratio != 1.0 {
            let [u, v] = self.inverse(p);
            return length(sub(self.eval(u, v), p));
        }
        let d = sub(p, self.c);
        let h = dot(d, self.a);
        let rho = length(sub(d, mul(self.a, h)));
        let rad = self.r + h * self.slope;
        (rho - rad).abs().min((rho + rad).abs()) / self.slope.hypot(1.0)
    }
}

#[derive(Debug, Clone)]
pub struct Sphere {
    c: Vec3,
    r: f64,
    a: Vec3,
    x: Vec3,
    y: Vec3,
}

impl Sphere {
    pub fn new(center: Vec3, radius: f64, udir: Vec3, pole: Vec3) -> Sphere {
        let a = normalize(pole);
        let x = if length(udir) > 1e-12 {
            normalize(udir)
        } else {
            any_perp(a)
        };
        Sphere {
            c: center,
            r: radius.abs(),
            a,
            x,
            y: cross(a, x),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Torus {
    c: Vec3,
    a: Vec3,
    big_r: f64,
    small_r: f64,
    x: Vec3,
    y: Vec3,
    su: f64,
    sv: f64,
}

impl Torus {
    pub fn new(center: Vec3, axis: Vec3, major: f64, minor: f64, udir: Vec3) -> Torus {
        let a = normalize(axis);
        let x = if length(udir) > 1e-12 {
            normalize(udir)
        } else {
            any_perp(a)
        };
        Torus {
            c: center,
            a,
            big_r: major,
            small_r: minor.abs(),
            x,
            y: cross(a, x),
            su: major.abs().max(1e-9),
            sv: minor.abs().max(1e-9),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Spline {
    bs: BSplineSurface,
    /// start points for the inverse: a few samples per control span,
    /// (nv + 1) per row of constant u
    grid: Vec<(Vec2, Vec3)>,
    nv: usize,
    /// how far off a point the inverse may end before it starts again
    /// from other start points: 1e-6 of the control points' extent
    far: f64,
}

/// Further starts the inverse of a surface of revolution tries where the
/// first ends far from its point (see [`Spline::inverse`]).
const RESTARTS: usize = 4;

impl Spline {
    pub fn new(bs: BSplineSurface) -> Spline {
        let (nu, nv) = ((3 * bs.nu).min(150), (3 * bs.nv).min(150));
        let mut grid = Vec::with_capacity((nu + 1) * (nv + 1));
        for i in 0..=nu {
            for j in 0..=nv {
                let uv = [
                    bs.u0 + (bs.u1 - bs.u0) * (i as f64 / nu as f64),
                    bs.v0 + (bs.v1 - bs.v0) * (j as f64 / nv as f64),
                ];
                grid.push((uv, bs.eval(uv[0], uv[1])));
            }
        }
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in bs.ctrl.iter().flatten() {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let far = 1e-6 * length(sub(hi, lo));
        Spline { bs, grid, nv, far }
    }

    /// Whether it is a surface of revolution, u the angle (see
    /// [`BSplineSurface::revolved`]).
    pub fn revolved(&self) -> bool {
        self.bs.revolved.is_some()
    }

    /// A parameter inside the domain: wrapped where the surface is closed,
    /// clamped elsewhere.
    fn domain_u(&self, u: f64) -> f64 {
        let bs = &self.bs;
        if bs.closed_u && bs.u1 > bs.u0 {
            bs.u0 + (u - bs.u0).rem_euclid(bs.u1 - bs.u0)
        } else {
            u.max(bs.u0).min(bs.u1)
        }
    }

    fn domain_v(&self, v: f64) -> f64 {
        let bs = &self.bs;
        if bs.closed_v && bs.v1 > bs.v0 {
            bs.v0 + (v - bs.v0).rem_euclid(bs.v1 - bs.v0)
        } else {
            v.max(bs.v0).min(bs.v1)
        }
    }

    fn eval(&self, u: f64, v: f64) -> Vec3 {
        self.bs.eval(self.domain_u(u), self.domain_v(v))
    }

    /// The parameter where a boundary row/column of control points collapses
    /// to one point (a pole, e.g. the tip of a dome): u (`along_u`) or v,
    /// at the upper or lower end of the domain.
    fn pole(&self, along_u: bool, upper: bool) -> Option<f64> {
        let bs = &self.bs;
        let row: Vec<Vec3> = if along_u {
            let i = if upper { bs.nu - 1 } else { 0 };
            bs.ctrl[i].clone()
        } else {
            let j = if upper { bs.nv - 1 } else { 0 };
            bs.ctrl.iter().map(|r| r[j]).collect()
        };
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in bs.ctrl.iter().flatten() {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let eps = 1e-9 * length(sub(hi, lo)).max(1e-300);
        let at = match (along_u, upper) {
            (true, true) => bs.u1,
            (true, false) => bs.u0,
            (false, true) => bs.v1,
            (false, false) => bs.v0,
        };
        row.iter()
            .all(|&p| length(sub(p, row[0])) <= eps)
            .then_some(at)
    }

    /// The parameters of the surface point nearest `p`: Gauss-Newton from
    /// the start point nearest it. On a surface of revolution the nearest
    /// point lies at `p`'s own angle about the axis: the start is the
    /// profile's sample nearest `p` in `p`'s half-plane through the axis,
    /// turned to `p`'s angle. A start point of the grid could lie on the
    /// far side of a thin tube far from its axis (its starts along the
    /// turn lie further apart than the tube is thick), and the inverse
    /// ended there, a local nearest point the tube's thickness off: on a
    /// tube 107 to 1,000 times thinner than its ring up to a tenth of the
    /// points. Where the first end lies farther from `p` than
    /// [`Spline::far`] (`p` off the surface, or a profile that comes back
    /// close to itself), it starts again from the next nearest samples
    /// that are not next to one tried, [`RESTARTS`] at most, and keeps
    /// the nearest end.
    fn inverse(&self, p: Vec3) -> Vec2 {
        let Some(axis) = self.bs.revolved else {
            let first = (0..self.grid.len())
                .min_by(|&a, &b| dist2(self.grid[a].1, p).total_cmp(&dist2(self.grid[b].1, p)))
                .unwrap_or(0);
            return self.newton(self.grid[first].0, p);
        };
        // the grid's first row (u = u0) is the profile, turned to u0
        let (o, d) = (axis[0], axis[1]);
        let meridian = |q: Vec3| {
            let w = sub(q, o);
            let z = dot(w, d);
            (sub(w, mul(d, z)), z)
        };
        let (rp, zp) = meridian(p);
        let rho_p = length(rp);
        let profile = &self.grid[..=self.nv];
        let off: Vec<f64> = profile
            .iter()
            .map(|&(_, q)| {
                let (r, z) = meridian(q);
                (length(r) - rho_p).hypot(z - zp)
            })
            .collect();
        let mut order: Vec<usize> = (0..off.len()).collect();
        order.sort_by(|&a, &b| off[a].total_cmp(&off[b]));
        // u is the angle backwards: the turn from a sample to p's angle
        let start = |j: usize| {
            let (r, _) = meridian(profile[j].1);
            let turn = dot(d, cross(r, rp)).atan2(dot(r, rp));
            [profile[j].0[0] - turn, profile[j].0[1]]
        };
        let miss = |uv: Vec2| length(sub(self.eval(uv[0], uv[1]), p));
        let mut best = self.newton(start(order[0]), p);
        let mut best_d = miss(best);
        let mut tried = vec![order[0]];
        for &j in &order[1..] {
            if best_d <= self.far || best_d.is_nan() || tried.len() > RESTARTS {
                break;
            }
            if tried.iter().any(|&t| t.abs_diff(j) <= 1) {
                continue;
            }
            tried.push(j);
            let uv = self.newton(start(j), p);
            let e = miss(uv);
            if e < best_d {
                (best, best_d) = (uv, e);
            }
        }
        best
    }

    /// Gauss-Newton on |S(u, v) - p| from `start`.
    fn newton(&self, start: Vec2, p: Vec3) -> Vec2 {
        let [mut u, mut v] = start;
        let bs = &self.bs;
        let (hu, hv) = ((bs.u1 - bs.u0) * 1e-6, (bs.v1 - bs.v0) * 1e-6);
        for _ in 0..30 {
            let s = self.eval(u, v);
            // one-sided differences that stay inside the domain (closed
            // directions wrap)
            let du_h = if bs.closed_u || u + hu <= bs.u1 {
                hu
            } else {
                -hu
            };
            let dv_h = if bs.closed_v || v + hv <= bs.v1 {
                hv
            } else {
                -hv
            };
            let su = mul(sub(self.eval(u + du_h, v), s), 1.0 / du_h);
            let sv = mul(sub(self.eval(u, v + dv_h), s), 1.0 / dv_h);
            let r = sub(s, p);
            let (a, b, c) = (dot(su, su), dot(su, sv), dot(sv, sv));
            let (gu, gv) = (dot(su, r), dot(sv, r));
            let det = a * c - b * b;
            let (du, dv) = if det.abs() > 1e-12 * (a * c).max(1e-300) {
                ((c * gu - b * gv) / det, (a * gv - b * gu) / det)
            } else {
                // degenerate direction (pole): move along the other one only
                (
                    if a > 1e-300 { gu / a } else { 0.0 },
                    if c > 1e-300 { gv / c } else { 0.0 },
                )
            };
            let (nu, nv) = (self.domain_u(u - du), self.domain_v(v - dv));
            if (nu - u).abs() < hu * 1e-2 && (nv - v).abs() < hv * 1e-2 {
                break;
            }
            (u, v) = (nu, nv);
        }
        [u, v]
    }
}

/// A circle of radius `r` swept along a spine curve. ACIS pipe surfaces are
/// this, and so are rolling-ball blends: the ball centre runs along the spine
/// and the blend is the part of the pipe between the two contact curves.
/// u: arc length along the spine, v: angle around it times `r`, measured
/// from a rotation-minimising frame. Beyond its ends the spine continues
/// along its end tangents, unless it is closed: where the spine ends at its
/// start, in the same direction (a blend all round a ring), u is periodic.
/// Round a closed spine that does not lie in a plane the frame comes back
/// turned about the tangent; that turn is taken back evenly along the
/// spine, so v is periodic too (the frame is then rotation-minimising up
/// to a constant twist).
#[derive(Debug, Clone)]
pub struct Pipe {
    spine: BSplineCurve,
    pub r: f64,
    /// (t, arc length, point, frame normal) along the spine
    samples: Vec<(f64, f64, Vec3, Vec3)>,
    /// u is periodic, with the spine's length
    pub closed: bool,
}

impl Pipe {
    pub fn new(spine: BSplineCurve, r: f64) -> Pipe {
        let n = (16 * spine.ctrl.len()).clamp(64, 1024);
        let (t0, t1) = (spine.t0, spine.t1);
        let mut samples: Vec<(f64, f64, Vec3, Vec3)> = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let t = t0 + (t1 - t0) * (i as f64 / n as f64);
            let p = spine.eval(t);
            let Some(&(_, s0, p0, n0)) = samples.last() else {
                samples.push((t, 0.0, p, any_perp(Self::tangent_of(&spine, t))));
                continue;
            };
            // double reflection (Wang et al. 2008)
            let v1 = sub(p, p0);
            let c1 = dot(v1, v1);
            let t_prev = Self::tangent_of(&spine, samples[samples.len() - 1].0);
            let t_next = Self::tangent_of(&spine, t);
            let (r_l, t_l) = if c1 > 0.0 {
                (
                    sub(n0, mul(v1, 2.0 * dot(v1, n0) / c1)),
                    sub(t_prev, mul(v1, 2.0 * dot(v1, t_prev) / c1)),
                )
            } else {
                (n0, t_prev)
            };
            let v2 = sub(t_next, t_l);
            let c2 = dot(v2, v2);
            let nn = if c2 > 0.0 {
                sub(r_l, mul(v2, 2.0 * dot(v2, r_l) / c2))
            } else {
                r_l
            };
            samples.push((t, s0 + c1.sqrt(), p, normalize(nn)));
        }
        let (first, last) = (samples[0], samples[n]);
        let size = samples
            .iter()
            .map(|s| length(sub(s.2, first.2)))
            .fold(0.0, f64::max);
        let tan0 = Self::tangent_of(&spine, t0);
        let closed = size > 0.0
            && length(sub(last.2, first.2)) <= 1e-9 * size
            && dot(
                Self::end_tangent(&spine, true),
                Self::end_tangent(&spine, false),
            ) >= 1.0 - 1e-9;
        if closed {
            // Round a spine that does not lie in a plane the frame comes
            // back turned about the tangent (its holonomy): turn it back
            // evenly along the spine, so that v is periodic as well.
            let turn = dot(cross(last.3, first.3), tan0).atan2(dot(last.3, first.3));
            for s in &mut samples {
                let a = turn * s.1 / last.1;
                let b = cross(Self::tangent_of(&spine, s.0), s.3);
                s.3 = normalize(add(mul(s.3, a.cos()), mul(b, a.sin())));
            }
        }
        Pipe {
            spine,
            r,
            samples,
            closed,
        }
    }

    /// The tangent at the start or the end of the spine, by a one-sided
    /// difference of second order. The first-order one (`tangent_of`) is
    /// off by half the curvature times its step: at the two ends of a seam
    /// on a tight corner (a ring blend round a rounded rectangle) its two
    /// estimates differed by more than the closure test allows, and the
    /// closed spine was taken as open.
    fn end_tangent(spine: &BSplineCurve, start: bool) -> Vec3 {
        let h = (spine.t1 - spine.t0) * 1e-6;
        let (t, h) = if start { (spine.t0, h) } else { (spine.t1, -h) };
        let p = |k: f64| spine.eval(t + k * h);
        normalize(mul(
            sub(sub(mul(p(1.0), 4.0), mul(p(0.0), 3.0)), p(2.0)),
            h.signum(),
        ))
    }

    fn tangent_of(spine: &BSplineCurve, t: f64) -> Vec3 {
        let h = (spine.t1 - spine.t0) * 1e-6;
        let (a, b) = ((t - h).max(spine.t0), (t + h).min(spine.t1));
        normalize(sub(spine.eval(b), spine.eval(a)))
    }

    pub fn length(&self) -> f64 {
        self.samples[self.samples.len() - 1].1
    }

    /// Spine point, tangent and frame normal at arc length u.
    fn frame(&self, u: f64) -> (Vec3, Vec3, Vec3) {
        let u = if self.closed {
            u.rem_euclid(self.length())
        } else {
            u
        };
        let last = self.samples.len() - 1;
        let (end, s_end) = if u <= 0.0 {
            (0, 0.0)
        } else if u >= self.length() {
            (last, self.length())
        } else {
            let k = self.samples.partition_point(|s| s.1 <= u).clamp(1, last);
            let (a, b) = (&self.samples[k - 1], &self.samples[k]);
            let f = (u - a.1) / (b.1 - a.1).max(1e-300);
            let t = a.0 + (b.0 - a.0) * f;
            let tan = Self::tangent_of(&self.spine, t);
            let n = add(mul(a.3, 1.0 - f), mul(b.3, f));
            let n = normalize(sub(n, mul(tan, dot(n, tan))));
            return (self.spine.eval(t), tan, n);
        };
        let (t, _, p, n) = self.samples[end];
        let tan = Self::tangent_of(&self.spine, t);
        (add(p, mul(tan, u - s_end)), tan, n)
    }

    pub fn eval(&self, u: f64, v: f64) -> Vec3 {
        let (c, tan, n) = self.frame(u);
        let b = cross(tan, n);
        let a = v / self.r;
        add(c, mul(add(mul(n, a.cos()), mul(b, a.sin())), self.r))
    }

    /// Arc length of the spine point closest to p.
    fn closest_u(&self, p: Vec3) -> f64 {
        let mut best = (f64::INFINITY, 0.0);
        for w in self.samples.windows(2) {
            let (a, b) = (w[0].2, w[1].2);
            let ab = sub(b, a);
            let l2 = dot(ab, ab);
            let f = if l2 > 0.0 {
                (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let d = dist2(add(a, mul(ab, f)), p);
            if d < best.0 {
                best = (d, w[0].1 + (w[1].1 - w[0].1) * f);
            }
        }
        // beyond an end: along the end tangent
        let mut u = best.1;
        for _ in 0..8 {
            let (c, tan, _) = self.frame(u);
            let du = dot(sub(p, c), tan);
            u += du;
            if du.abs() < 1e-12 * self.length().max(1e-300) {
                break;
            }
        }
        if self.closed {
            u.rem_euclid(self.length())
        } else {
            u
        }
    }

    pub fn inverse(&self, p: Vec3) -> Vec2 {
        let u = self.closest_u(p);
        let (c, tan, n) = self.frame(u);
        let d = sub(p, c);
        let b = cross(tan, n);
        [u, dot(d, b).atan2(dot(d, n)) * self.r]
    }

    /// Distance of p from the spine.
    pub fn spine_distance(&self, p: Vec3) -> f64 {
        let (c, _, _) = self.frame(self.closest_u(p));
        length(sub(p, c))
    }
}

/// The pipe around one of the candidate spines that the points lie on, with
/// their largest deviation from it. The radius is the mean distance of
/// about 48 of the points from the spine; the deviation is taken over all
/// of them (over the sample alone, whether a point off the tube counted
/// depended on how the boundary happened to be sampled, as it did for
/// [`best_spline`]).
pub fn best_pipe(spines: &[BSplineCurve], points: &[Vec3]) -> (Option<Pipe>, f64) {
    let (mut best, mut err) = (None, f64::INFINITY);
    let step = (points.len() / 48).max(1);
    let sample: Vec<Vec3> = points.iter().step_by(step).copied().collect();
    if sample.is_empty() {
        return (None, err);
    }
    for spine in spines {
        let pipe = Pipe::new(spine.clone(), 1.0);
        let r = sample.iter().map(|&p| pipe.spine_distance(p)).sum::<f64>() / sample.len() as f64;
        if r.is_nan() || r <= 0.0 {
            continue;
        }
        let e = py_max(points.iter().map(|&p| (pipe.spine_distance(p) - r).abs())).unwrap_or(0.0);
        if e < err {
            let mut pipe = pipe;
            pipe.r = r;
            (best, err) = (Some(pipe), e);
        }
    }
    (best, err)
}

/// A face's surface with its own (u, v) parameterisation.
#[derive(Debug, Clone)]
pub enum Surface {
    Plane(Plane),
    Cone(Cone),
    Sphere(Sphere),
    Torus(Torus),
    Spline(Box<Spline>),
    Pipe(Pipe),
}

impl Surface {
    pub fn eval(&self, u: f64, v: f64) -> Vec3 {
        match self {
            Surface::Plane(s) => add(s.o, add(mul(s.u, u), mul(s.v, v))),
            Surface::Cone(s) => s.eval(u, v),
            Surface::Sphere(s) => {
                let (lon, lat) = (u / s.r, v / s.r);
                let cl = lat.cos();
                add(
                    s.c,
                    mul(
                        add(
                            add(mul(s.x, cl * lon.cos()), mul(s.y, cl * lon.sin())),
                            mul(s.a, lat.sin()),
                        ),
                        s.r,
                    ),
                )
            }
            Surface::Torus(s) => {
                let (th, ph) = (u / s.su, v / s.sv);
                let rad = s.big_r + s.small_r * ph.cos();
                add(
                    s.c,
                    add(
                        add(mul(s.x, rad * th.cos()), mul(s.y, rad * th.sin())),
                        mul(s.a, s.small_r * ph.sin()),
                    ),
                )
            }
            Surface::Spline(s) => s.eval(u, v),
            Surface::Pipe(s) => s.eval(u, v),
        }
    }

    pub fn inverse(&self, p: Vec3) -> Vec2 {
        match self {
            Surface::Plane(s) => {
                let d = sub(p, s.o);
                [dot(d, s.u), dot(d, s.v)]
            }
            Surface::Cone(s) => s.inverse(p),
            Surface::Sphere(s) => {
                let d = sub(p, s.c);
                let z = (dot(d, s.a) / s.r).clamp(-1.0, 1.0);
                [dot(d, s.y).atan2(dot(d, s.x)) * s.r, z.asin() * s.r]
            }
            Surface::Torus(s) => {
                let d = sub(p, s.c);
                let (x, y, z) = (dot(d, s.x), dot(d, s.y), dot(d, s.a));
                [y.atan2(x) * s.su, z.atan2(x.hypot(y) - s.big_r) * s.sv]
            }
            Surface::Spline(s) => s.inverse(p),
            Surface::Pipe(s) => s.inverse(p),
        }
    }

    /// Distance of `p` from the surface, in closed form, for the curved
    /// analytic surfaces (cone, sphere, torus); `None` for the others. On a
    /// torus from the nearer of the tube's two sides of the axis: a lemon
    /// torus (major radius negative) is drawn by the tube across it, and a
    /// spindle one (tube wider than its ring) by both.
    pub fn distance(&self, p: Vec3) -> Option<f64> {
        match self {
            Surface::Cone(s) => Some(s.distance(p)),
            Surface::Sphere(s) => Some((length(sub(p, s.c)) - s.r).abs()),
            Surface::Torus(s) => {
                let d = sub(p, s.c);
                let (rho, z) = (dot(d, s.x).hypot(dot(d, s.y)), dot(d, s.a));
                let side = |big_r: f64| ((rho - big_r).hypot(z) - s.small_r).abs();
                Some(side(s.big_r).min(side(-s.big_r)))
            }
            _ => None,
        }
    }

    /// Period of u (0 = not periodic).
    pub fn period_u(&self) -> f64 {
        match self {
            Surface::Spline(s) if s.bs.closed_u => s.bs.u1 - s.bs.u0,
            Surface::Cone(s) => TAU * s.r,
            Surface::Sphere(s) => TAU * s.r,
            Surface::Torus(s) => TAU * s.su,
            Surface::Pipe(s) if s.closed => s.length(),
            _ => 0.0,
        }
    }

    /// Period of v (0 = not periodic).
    pub fn period_v(&self) -> f64 {
        match self {
            Surface::Spline(s) if s.bs.closed_v => s.bs.v1 - s.bs.v0,
            Surface::Torus(s) => TAU * s.sv,
            Surface::Pipe(s) => TAU * s.r,
            _ => 0.0,
        }
    }

    /// v of the degenerate edge (apex/pole) above or below, if any.
    pub fn pole_v(&self, upper: bool) -> Option<f64> {
        match self {
            Surface::Cone(s) if s.slope != 0.0 => {
                let v = -s.r / s.slope; // apex
                ((v > 0.0) == upper).then_some(v)
            }
            Surface::Sphere(s) => Some(if upper {
                FRAC_PI_2 * s.r
            } else {
                -FRAC_PI_2 * s.r
            }),
            // a spindle torus (tube wider than its ring) meets its axis where
            // R + r cos(v) = 0, above and below its outer part
            Surface::Torus(s) if s.small_r >= s.big_r.abs() && s.small_r > 0.0 => {
                let v = (-s.big_r / s.small_r).acos() * s.sv;
                Some(if upper { v } else { -v })
            }
            Surface::Spline(s) => s.pole(false, upper),
            _ => None,
        }
    }

    /// u of a degenerate edge at the upper or lower end, if any (splines).
    pub fn pole_u(&self, upper: bool) -> Option<f64> {
        match self {
            Surface::Spline(s) => s.pole(true, upper),
            _ => None,
        }
    }

    /// The parameter domain where it is bounded (splines), for faces without
    /// loops.
    pub fn domain(&self) -> Option<[f64; 4]> {
        match self {
            Surface::Spline(s) => Some([s.bs.u0, s.bs.u1, s.bs.v0, s.bs.v1]),
            _ => None,
        }
    }
}

/// What a face's surface record describes.
#[derive(Debug, Clone)]
pub enum SurfaceDef {
    Analytic(Surface),
    /// Candidate NURBS for a spline surface; resolved per face by fit.
    SplineChoice(Vec<BSplineSurface>),
    /// Candidate spines of a pipe or rolling-ball blend saved without an
    /// approximating NURBS; resolved per face by fit.
    PipeChoice(Vec<BSplineCurve>),
}

impl SurfaceDef {
    /// The control points it holds (its candidates' together).
    fn control_points(&self) -> usize {
        match self {
            SurfaceDef::Analytic(_) => 0,
            SurfaceDef::SplineChoice(c) => c
                .iter()
                .map(|s| s.ctrl.iter().map(Vec::len).sum::<usize>())
                .sum(),
            SurfaceDef::PipeChoice(c) => c.iter().map(|s| s.ctrl.len()).sum(),
        }
    }
}

/// The candidate that passes closest to the points, and its largest
/// deviation over all of them (over a sample of about 24, whether a point
/// that misses the surface counted depended on how the boundary happened
/// to be sampled). The first that passes within `fits` of every point is
/// taken as it is: a surface of revolution is evaluated exactly and comes
/// before the approximation saved with it, and where both pass through
/// the boundary to about 1e-10 the inverse's last digits chose between
/// them (a frame's revolved faces took the approximation or not as the
/// inverse's start changed, 1,116 or 2,442 triangles).
pub fn best_spline(cands: &[BSplineSurface], points: &[Vec3], fits: f64) -> (Option<Spline>, f64) {
    let (mut best, mut err) = (None, f64::INFINITY);
    for bs in cands {
        let s = Spline::new(bs.clone());
        let e = py_max(points.iter().map(|&p| {
            let [u, v] = s.inverse(p);
            length(sub(s.eval(u, v), p))
        }))
        .unwrap_or(0.0);
        if e <= fits {
            return (Some(s), e);
        }
        if e < err {
            (best, err) = (Some(s), e);
        }
    }
    (best, err)
}

fn any_perp(n: Vec3) -> Vec3 {
    normalize(cross(
        n,
        if n[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        },
    ))
}

// -- topology ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Edge {
    pub index: usize,
    pub start: Vec3,
    pub end: Vec3,
    pub t0: f64,
    pub t1: f64,
    pub curve: Option<Curve>,
    pub reversed: bool,
    /// The edge has a curve record that was not read (an intcurve without
    /// a 3D curve to use): `curve` is None, so the edge is drawn straight
    /// and a closed one shrinks to its vertex.
    pub curve_lost: bool,
}

/// (edge, coedge reversed)
pub type Loop = Vec<(Rc<Edge>, bool)>;

#[derive(Debug, Clone)]
pub struct Face {
    pub surface: Option<SurfaceDef>,
    pub surface_type: String,
    /// Face sense: the outward normal is opposite to the surface normal.
    pub reversed: bool,
    /// The surface record's normal is opposite to the parametric normal
    /// Su x Sv of [`Surface`] (cone with cos < 0, sphere with radius < 0,
    /// torus with minor radius < 0, spline surface marked reversed).
    pub surface_reversed: bool,
    pub loops: Vec<Loop>,
}

/// Row-vector 3x3 matrix, translation, scale: `p' = scale * (p * A) + t`.
pub type Transform = ([f64; 9], Vec3, f64);

#[derive(Debug, Clone)]
pub struct Body {
    pub faces: Vec<Face>,
    pub transform: Option<Transform>,
}

/// Reads bodies from an ACIS [`Model`].
pub struct Brep<'a> {
    m: &'a Model,
    /// number of leading fields shared by all entities (attrib, history, ...)
    pre: usize,
    subtypes: Vec<Rc<Vec<Field>>>,
    edges: HashMap<usize, Rc<Edge>>,
    pub unknown_surfaces: HashMap<String, usize>,
    /// Body records [`Brep::bodies`] left out: not among the stream's
    /// entities.
    pub unlisted_bodies: usize,
    /// Control points the faces' surfaces and the edges' curves may still
    /// keep (see [`MAX_ACIS_STREAM_CONTROL_POINTS`]).
    points_left: usize,
    /// Subtypes whose unfolding [`Brep::flatten_refs`] cut at
    /// [`MAX_ACIS_FLAT_TOKENS`]: what needed them was not read.
    pub cut_unfolds: std::cell::Cell<usize>,
    /// Tokens unfolding may still produce in this stream (see
    /// [`MAX_ACIS_STREAM_TOKENS`]).
    tokens_left: std::cell::Cell<usize>,
}

impl<'a> Brep<'a> {
    pub fn new(model: &'a Model) -> Brep<'a> {
        let mut brep = Brep {
            m: model,
            pre: 0,
            subtypes: vec![],
            edges: HashMap::new(),
            unknown_surfaces: HashMap::new(),
            unlisted_bodies: 0,
            points_left: MAX_ACIS_STREAM_CONTROL_POINTS,
            cut_unfolds: std::cell::Cell::new(0),
            tokens_left: std::cell::Cell::new(MAX_ACIS_STREAM_TOKENS),
        };
        brep.pre = brep.detect_prefix();
        fn walk(tokens: &[Field], out: &mut Vec<Rc<Vec<Field>>>) {
            for t in tokens {
                if let Field::List(list) = t {
                    if list.first().is_some_and(|f| !f.is_type("ref")) {
                        out.push(list.clone());
                    }
                    walk(list, out);
                }
            }
        }
        for r in &model.records {
            walk(&r.fields, &mut brep.subtypes);
        }
        brep
    }

    fn detect_prefix(&self) -> usize {
        // lump: <prefix> next_lump shell body
        if let Some(lump) = self.m.records.iter().find(|r| r.kind == "lump") {
            return lump.fields.len().saturating_sub(3).max(1);
        }
        if self.m.version >= 21500 {
            3
        } else if self.m.version >= 700 {
            2
        } else {
            1
        }
    }

    fn subtype(&self, rec: &Record) -> Option<Rc<Vec<Field>>> {
        let list = rec.fields.iter().find_map(|f| match f {
            Field::List(list) => Some(list),
            _ => None,
        })?;
        if list.first().is_some_and(|f| f.is_type("ref")) {
            if let Some(idx) = list.get(1).and_then(Field::num) {
                return usize::try_from(idx as i64)
                    .ok()
                    .and_then(|i| self.subtypes.get(i))
                    .cloned();
            }
        }
        Some(list.clone())
    }

    /// `tokens` with every nested `ref n` replaced by subtype n's tokens;
    /// false where that was cut at [`MAX_ACIS_FLAT_TOKENS`], or where the
    /// stream's [`MAX_ACIS_STREAM_TOKENS`] ran out (counted in
    /// `cut_unfolds`): the caller then reads nothing from `out`, which
    /// still holds references.
    fn flatten_refs(&self, tokens: &[Field], out: &mut Vec<Field>, depth: usize) -> bool {
        let (start, left) = (out.len(), self.tokens_left.get());
        let most = start + MAX_ACIS_FLAT_TOKENS.min(left);
        let cut = self.flatten_refs_upto(tokens, out, depth, most);
        self.tokens_left.set(left.saturating_sub(out.len() - start));
        if cut {
            self.cut_unfolds.set(self.cut_unfolds.get() + 1);
        }
        !cut
    }

    /// [`Self::flatten_refs`], expanding no `ref` once `out` holds `most`
    /// tokens; whether it left one so.
    fn flatten_refs_upto(
        &self,
        tokens: &[Field],
        out: &mut Vec<Field>,
        depth: usize,
        most: usize,
    ) -> bool {
        let mut cut = false;
        let mut i = 0;
        while i < tokens.len() {
            if depth < 8 && tokens[i].is_type("ref") {
                let sub = tokens
                    .get(i + 1)
                    .and_then(Field::num)
                    .and_then(|n| usize::try_from(n as i64).ok())
                    .and_then(|n| self.subtypes.get(n));
                if let Some(sub) = sub {
                    if out.len() < most {
                        let mut flat = vec![];
                        flatten(sub, &mut flat);
                        cut |= self.flatten_refs_upto(&flat, out, depth + 1, most);
                        i += 2;
                        continue;
                    }
                    cut = true;
                }
            }
            out.push(tokens[i].clone());
            i += 1;
        }
        cut
    }

    /// The fields after the common prefix; SAT vectors grouped.
    fn f(&self, rec: &Record) -> Vec<Field> {
        let fields = rec.fields.get(self.pre..).unwrap_or(&[]);
        let layout = if self.m.text {
            sat_layout(&rec.kind)
        } else {
            None
        };
        let Some(layout) = layout else {
            return fields.to_vec();
        };
        let mut out = vec![];
        let mut i = 0;
        while i < fields.len() && !fields[i].is_num() {
            out.push(fields[i].clone());
            i += 1;
        }
        for kind in layout.chars() {
            if kind == 'v' && i + 3 <= fields.len() && fields[i..i + 3].iter().all(Field::is_num) {
                out.push(Field::Vec3(std::array::from_fn(|k| {
                    fields[i + k].num().unwrap()
                })));
                i += 3;
            } else if i < fields.len() {
                out.push(fields[i].clone());
                i += 1;
            }
        }
        out.extend_from_slice(&fields[i..]);
        out
    }

    fn get(&self, f: &[Field], i: usize) -> Option<&'a Record> {
        self.m.get(f.get(i))
    }

    /// The bodies the stream lists as its entities: the header counts
    /// them, and they are its first records (ASM counts its `asmheader`
    /// record too). Further body records, which nothing points to, are
    /// left out and counted in `unlisted_bodies`; a header that lists no
    /// body keeps them all.
    pub fn bodies(&mut self) -> Vec<Body> {
        let m = self.m;
        let all: Vec<&Record> = m.records.iter().filter(|r| r.kind == "body").collect();
        let listed: Vec<&Record> = match m.entities {
            Some(n) => all.iter().copied().filter(|r| r.index < n).collect(),
            None => vec![],
        };
        let read = if listed.is_empty() {
            all.clone()
        } else {
            listed
        };
        self.unlisted_bodies = all.len() - read.len();
        read.into_iter().map(|r| self.body(r)).collect()
    }

    fn body(&mut self, rec: &Record) -> Body {
        let f = self.f(rec);
        let mut lump = self.get(&f, 0);
        let transform = if f.len() > 2 {
            self.transform(self.get(&f, 2))
        } else {
            None
        };
        let mut faces = vec![];
        let mut seen = std::collections::HashSet::new();
        while let Some(l) = lump.filter(|l| seen.insert(l.index)) {
            let lf = self.f(l);
            let mut shell = self.get(&lf, 1);
            while let Some(s) = shell.filter(|s| seen.insert(s.index)) {
                let sf = self.f(s);
                let mut face = self.get(&sf, 2);
                while let Some(fr) = face.filter(|f| seen.insert(f.index)) {
                    faces.push(self.face(fr));
                    face = self.get(&self.f(fr), 0);
                }
                shell = self.get(&sf, 0);
            }
            lump = self.get(&lf, 0);
        }
        Body { faces, transform }
    }

    /// Takes `n` control points from the stream's budget; false (and
    /// nothing taken) where fewer are left.
    fn keep_points(&mut self, n: usize) -> bool {
        let Some(left) = self.points_left.checked_sub(n) else {
            return false;
        };
        self.points_left = left;
        true
    }

    fn transform(&self, rec: Option<&Record>) -> Option<Transform> {
        let rec = rec.filter(|r| r.kind == "transform")?;
        let mut vals: Vec<f64> = vec![];
        let words = |s: &str, vals: &mut Vec<f64>| {
            vals.extend(s.split_whitespace().filter_map(|w| w.parse::<f64>().ok()))
        };
        // ASM writes the matrix as one text field; transforms have a shorter
        // common prefix than topology records, so scan all fields
        let texts: Vec<&String> = rec
            .fields
            .iter()
            .filter_map(|t| match t {
                Field::Str(s) if s.split_whitespace().count() >= 12 => Some(s),
                _ => None,
            })
            .collect();
        if !texts.is_empty() {
            for t in texts {
                words(t, &mut vals);
            }
        } else if !self.m.text {
            // SAB before ASM (ACIS 7.0, BricsCAD's DWG 2007 and 2010): typed
            // rows, translation and scale. The common prefix taken from the
            // lump is one field longer than this record's, so it would cut
            // the first row; the prefix holds only pointers and integers.
            for t in &rec.fields {
                match t {
                    Field::Vec3(v) => vals.extend(v),
                    Field::Float(x) => vals.push(*x),
                    _ => {}
                }
            }
        } else {
            for t in self.f(rec) {
                match t {
                    Field::Str(s) => words(&s, &mut vals),
                    Field::Vec3(v) => vals.extend(v),
                    other => vals.extend(other.num()),
                }
            }
        }
        if vals.len() < 12 {
            return None;
        }
        let rot: [f64; 9] = vals[..9].try_into().unwrap();
        Some((
            rot,
            [vals[9], vals[10], vals[11]],
            vals.get(12).copied().unwrap_or(1.0),
        ))
    }

    fn face(&mut self, rec: &Record) -> Face {
        let f = self.f(rec);
        let surf_rec = if f.len() > 4 { self.get(&f, 4) } else { None };
        let reversed = f.get(5).is_some_and(flag);
        // records can share one subtype: each builds it again, and every
        // face keeps its surface until it is tessellated, so the stream's
        // budget bounds them all (over it, the face is filled from its
        // boundary)
        let surface = surf_rec
            .and_then(|r| self.surface(r))
            .filter(|s| self.keep_points(s.control_points()));
        let mut face = Face {
            surface,
            surface_type: surf_rec.map_or("none".into(), |r| r.kind.clone()),
            reversed,
            surface_reversed: surf_rec.is_some_and(|r| self.surface_reversed(r)),
            loops: vec![],
        };
        let mut lp = self.get(&f, 1);
        let mut seen = std::collections::HashSet::new();
        while let Some(l) = lp.filter(|l| seen.insert(l.index)) {
            let lf = self.f(l);
            let first = self.get(&lf, 1);
            face.loops.push(self.coedges(first));
            lp = self.get(&lf, 0);
        }
        face.loops.retain(|l| !l.is_empty());
        face
    }

    fn coedges(&mut self, first: Option<&'a Record>) -> Loop {
        let mut out = vec![];
        let mut co = first;
        let mut seen = std::collections::HashSet::new();
        while let Some(c) = co.filter(|c| seen.insert(c.index)) {
            let cf = self.f(c);
            let rev = cf.get(4).is_some_and(flag);
            if let Some(edge_rec) = self.get(&cf, 3) {
                if let Some(edge) = self.edge(edge_rec) {
                    out.push((edge, rev));
                }
            }
            co = self.get(&cf, 0);
        }
        out
    }

    fn point(&self, vertex: Option<&Record>) -> Option<Vec3> {
        for t in self.f(vertex?) {
            if let Some(rec) = self.m.get(Some(&t)).filter(|r| r.kind == "point") {
                if let Some(v) = self.f(rec).iter().find_map(vec3) {
                    return Some(v);
                }
            }
        }
        None
    }

    fn edge(&mut self, rec: &Record) -> Option<Rc<Edge>> {
        if let Some(e) = self.edges.get(&rec.index) {
            return Some(e.clone());
        }
        let f = self.f(rec);
        // edge: start_vertex [t0] end_vertex [t1] coedge curve sense ...
        let ptrs: Vec<usize> = f
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t, Field::Ptr(_)))
            .map(|(i, _)| i)
            .collect();
        if ptrs.len() < 4 {
            return None;
        }
        let (v0, v1) = (self.get(&f, ptrs[0]), self.get(&f, ptrs[1]));
        let nums: Vec<f64> = f[ptrs[0]..(ptrs[1] + 2).min(f.len())]
            .iter()
            .filter_map(Field::num)
            .collect();
        let curve_rec = self.get(&f, ptrs[3]);
        let sense = f[ptrs[3] + 1..]
            .iter()
            .find(|t| matches!(t, Field::Bool(_) | Field::Str(_) | Field::Int(_)))
            .is_some_and(flag);
        let (p0, p1) = (self.point(v0)?, self.point(v1)?);
        let mut curve = curve_rec.and_then(|r| self.curve(r));
        let (t0, t1) = match (nums.first(), nums.get(1), &curve) {
            (Some(&t0), Some(&t1), _) => (t0, t1),
            // old SAT has no edge parameters: derive them from the vertices.
            // Both vertices of a closed edge have the same parameter, so on
            // a closed spline it runs once round, from t0 or (reversed) t1;
            // the tessellator projects a vertex that is not at an end.
            (_, _, Some(Curve::Spline(bs))) if closed_spline_edge(bs, p0, p1) => {
                if sense {
                    (-bs.t1, -bs.t0)
                } else {
                    (bs.t0, bs.t1)
                }
            }
            _ => match curve
                .as_ref()
                .and_then(|c| Some((c.param(p0)?, c.param(p1)?, c.period())))
            {
                None => {
                    curve = None;
                    (0.0, 0.0)
                }
                Some((a, b, period)) => {
                    let s = if sense { -1.0 } else { 1.0 };
                    let (t0, mut t1) = (s * a, s * b);
                    if let Some(period) = period {
                        // bounded: adding the period to a huge t1 changes nothing
                        let mut turns = 0;
                        while t1 <= t0 + 1e-12 && turns < 1000 {
                            t1 += period;
                            turns += 1;
                        }
                    }
                    (t0, t1)
                }
            },
        };
        if curve.is_none() && nums.len() >= 2 {
            curve = curve_rec.and_then(|r| self.curve_on_support(r, [p0, p1], [t0, t1]));
        }
        // as a face's surface: within the stream's budget, else lost
        if let Some(Curve::Spline(bs)) = &curve {
            if !self.keep_points(bs.ctrl.len()) {
                curve = None;
            }
        }
        let curve_lost = curve.is_none() && curve_rec.is_some_and(|r| r.kind != "straight-curve");
        let edge = Rc::new(Edge {
            index: rec.index,
            start: p0,
            end: p1,
            t0,
            t1,
            curve,
            reversed: sense,
            curve_lost,
        });
        self.edges.insert(rec.index, edge.clone());
        Some(edge)
    }

    fn curve(&self, rec: &Record) -> Option<Curve> {
        let f = self.f(rec);
        let vecs: Vec<Vec3> = f.iter().filter_map(vec3).collect();
        let nums: Vec<f64> = f.iter().filter_map(Field::num).collect();
        match rec.kind.as_str() {
            "straight-curve" if vecs.len() >= 2 => Some(Curve::straight(vecs[0], vecs[1])),
            "ellipse-curve" if vecs.len() >= 3 => Some(Curve::ellipse(
                vecs[0],
                vecs[1],
                vecs[2],
                nums.first().copied().unwrap_or(1.0),
            )),
            k if k.ends_with("intcurve-curve") => {
                let mut flat = vec![];
                flatten(&self.subtype(rec)?, &mut flat);
                own_bs3(&flat)
                    .map(Curve::Spline)
                    .or_else(|| self.parcur(&flat))
            }
            _ => None,
        }
    }

    /// An intcurve kept only as surface + parameter curve (`parcur` in ACIS
    /// 7.0, whose 3D approximation is reduced to its knots): the first
    /// support surface's NURBS along the first 2D curve. The support surface
    /// is usually a reference to the face's own spline surface.
    fn parcur(&self, flat: &[Field]) -> Option<Curve> {
        if !flat.first().is_some_and(|t| t.is_type("parcur")) {
            return None;
        }
        let mut resolved = vec![];
        if !self.flatten_refs(flat, &mut resolved, 0) {
            return None;
        }
        let srf = all_bs3(&resolved, true).into_iter().find_map(|b| match b {
            Bs3::Surface(s) => Some(s),
            Bs3::Curve(_) => None,
        })?;
        // The surface may be written inline, and its data also reads as a
        // 2D curve: take the first 2D curve whose points lie in the
        // surface's parameter domain.
        let (du, dv) = (
            1e-6 * (srf.u1 - srf.u0).abs().max(1.0),
            1e-6 * (srf.v1 - srf.v0).abs().max(1.0),
        );
        let inside = |p: &Vec2| {
            (srf.u0 - du..=srf.u1 + du).contains(&p[0])
                && (srf.v0 - dv..=srf.v1 + dv).contains(&p[1])
        };
        let uv = flat.iter().enumerate().find_map(|(i, t)| {
            if !(t.is_type("nubs") || t.is_type("nurbs")) {
                return None;
            }
            let (degree, knots, ctrl, weights) = bs2_at(flat, i).ok()?;
            if !ctrl.iter().all(inside) {
                return None;
            }
            let ctrl = ctrl.iter().map(|p| [p[0], p[1], 0.0]).collect();
            Some(BSplineCurve::new(degree, knots, ctrl, weights))
        })?;
        curve_on_surface(&srf, &uv).map(Curve::Spline)
    }

    /// An intcurve without a usable 3D curve, evaluated on the surface it
    /// is defined on (see [`Brep::par_int_cur`]). Used only where it runs
    /// from the edge's start vertex to its end vertex (edge parameters
    /// `t`, either sign as [`Edge`] allows) within ten times the curve's
    /// fit tolerance (at least 1e-5 of the curve's size; vertices of real
    /// drawings lie up to 1.5e-6 of it off); a closed curve may be run
    /// from anywhere once round, past its end. Else the edge stays without
    /// a curve and is reported.
    fn curve_on_support(&self, rec: &Record, ends: [Vec3; 2], t: [f64; 2]) -> Option<Curve> {
        if !rec.kind.ends_with("intcurve-curve") {
            return None;
        }
        let f = self.f(rec);
        // the intcurve's own sense: reversed, the curve at t is the
        // defining curve's at -t
        let reversed = f
            .iter()
            .take_while(|t| !matches!(t, Field::List(_)))
            .any(flag);
        let st = self.subtype(rec)?;
        // version, an enum, the 3D curve's knots, then its fit tolerance
        // (a garbage count saturates to usize::MAX: checked; a tolerance
        // that is not finite is garbage too, and an infinite one would let
        // every curve fit; a negative one counts as 0 below)
        let nk = st.get(3).and_then(Field::num)? as usize;
        let fitol = st.get(nk.checked_add(4)?).and_then(Field::num)?;
        if !fitol.is_finite() {
            return None;
        }
        self.par_int_cur(&st).into_iter().find_map(|c| {
            let c = if reversed { c.reversed() } else { c };
            // a fit tolerance of 0 is written too: then 1e-5 of the curve's size
            let (lo, hi) = c.ctrl.iter().fold(
                ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
                |(lo, hi), p| {
                    (
                        std::array::from_fn(|k| lo[k].min(p[k])),
                        std::array::from_fn(|k| hi[k].max(p[k])),
                    )
                },
            );
            let tol = (10.0 * fitol).max(1e-5 * length(sub(hi, lo)));
            // a closed curve: the edge may start anywhere and run once round
            let span = c.t1 - c.t0;
            let closed = span > 0.0 && length(sub(c.eval(c.t0), c.eval(c.t1))) <= tol;
            let wrap = |x: f64| {
                if closed && !(c.t0..=c.t1).contains(&x) {
                    c.t0 + (x - c.t0).rem_euclid(span)
                } else {
                    x
                }
            };
            let fits = |s: f64| {
                length(sub(c.eval(wrap(s * t[0])), ends[0])) <= tol
                    && length(sub(c.eval(wrap(s * t[1])), ends[1])) <= tol
            };
            let s = [1.0, -1.0].into_iter().find(|&s| fits(s))?;
            let (a, b) = (s * t[0], s * t[1]);
            if (c.t0..=c.t1).contains(&a) && (c.t0..=c.t1).contains(&b) {
                return Some(Curve::Spline(c));
            }
            // the edge's range leaves the curve's: sample it again over the edge's
            let (a, b) = (a.min(b), a.max(b));
            let around = BSplineCurve::new(
                1,
                vec![a, a, b, b],
                vec![[a, 0.0, 0.0], [b, 0.0, 0.0]],
                None,
            );
            curve_on(&|t, _| c.eval(wrap(t)), &around).map(Curve::Spline)
        })
    }

    /// A `par_int_cur`: a curve given as a 2D curve on a surface (its 3D
    /// approximation reduced to its knots, as the ODA ACIS builder writes
    /// it). After the knots and the fit tolerance come two surface slots
    /// and two 2D curve slots; the first surface that has a 2D curve is
    /// evaluated along it, in ACIS's own parameterisation:
    /// - plane: root + u U + v (N x U), U the u direction as written;
    /// - cone: the base ellipse at angle v (major M, minor ratio (A x M)),
    ///   moved u times the u scale along the ruling: radially by sin, along
    ///   the axis A by cos; reverse_u (the third logical) negates u;
    /// - sphere: latitude u, longitude v from the u direction X round the
    ///   pole Z (Y = Z x X);
    /// - torus: u round the tube (from outside, towards the axis Z), v round
    ///   the axis from the u direction X;
    /// - spline: every B-spline surface of the subtype (the caller keeps the
    ///   one that fits).
    ///
    /// The conventions were checked on 3,276 edges of real drawings (planes,
    /// cones, spheres, tori, splines): every one that fit its vertices fit
    /// with these. A surface with any other logical set (a reversed v
    /// direction, not seen) gives nothing.
    fn par_int_cur(&self, sub: &[Field]) -> Vec<BSplineCurve> {
        const SURFACES: [&str; 6] = ["null_surface", "plane", "cone", "sphere", "torus", "spline"];
        const CURVES: [&str; 3] = ["nubs", "nurbs", "nullbs"];
        if !sub
            .first()
            .is_some_and(|t| t.is_type("par_int_cur") || t.is_type("blend_int_cur"))
        {
            return vec![];
        }
        let slot = |from: usize, names: &[&str]| {
            (from..sub.len()).find(|&i| names.iter().any(|n| sub[i].is_type(n)))
        };
        let Some(s1) = slot(1, &SURFACES) else {
            return vec![];
        };
        let Some(s2) = slot(s1 + 1, &SURFACES) else {
            return vec![];
        };
        let Some(c1) = slot(s2 + 1, &CURVES) else {
            return vec![];
        };
        let c2 = slot(c1 + 1, &CURVES);
        let Some((s, end, c)) =
            [(s1, s2, Some(c1)), (s2, c1, c2)]
                .into_iter()
                .find(|&(s, _, c)| {
                    !sub[s].is_type("null_surface") && c.is_some_and(|c| !sub[c].is_type("nullbs"))
                })
        else {
            return vec![];
        };
        let Ok((degree, knots, ctrl, weights)) = bs2_at(sub, c.unwrap()) else {
            return vec![];
        };
        let ctrl = ctrl.iter().map(|p| [p[0], p[1], 0.0]).collect();
        let uv = BSplineCurve::new(degree, knots, ctrl, weights);
        let data = &sub[s + 1..end];
        let mut nums = vec![];
        let mut flags = vec![];
        for t in data {
            match t {
                Field::Vec3(v) => nums.extend(v),
                Field::Bool(b) => flags.push(*b),
                t => nums.extend(t.num()),
            }
        }
        let v3 = |i: usize| -> Vec3 { [nums[i], nums[i + 1], nums[i + 2]] };
        let set = |i: usize| flags.get(i).copied().unwrap_or(false);
        let others_unset =
            |except: Option<usize>| (0..flags.len()).all(|i| Some(i) == except || !flags[i]);
        let on = |srf: &dyn Fn(f64, f64) -> Vec3| curve_on(srf, &uv).into_iter().collect();
        match &sub[s] {
            t if t.is_type("plane") && nums.len() >= 9 && others_unset(None) => {
                let (o, n, u) = (v3(0), normalize(v3(3)), v3(6));
                let v = cross(n, u);
                on(&|a, b| add(o, add(mul(u, a), mul(v, b))))
            }
            t if t.is_type("cone") && nums.len() >= 13 && others_unset(Some(2)) => {
                let (c, ax, maj, ratio) = (v3(0), normalize(v3(3)), v3(6), nums[9]);
                let (sin, cos, scale) = (nums[10], nums[11], nums[12]);
                let rmaj = length(maj);
                let min = mul(cross(ax, maj), ratio);
                let us = if set(2) { -scale } else { scale };
                if rmaj <= 0.0 {
                    return vec![];
                }
                on(&|u, v| {
                    let d = us * u;
                    let r = add(mul(maj, v.cos()), mul(min, v.sin()));
                    add(c, add(mul(r, 1.0 + d * sin / rmaj), mul(ax, d * cos)))
                })
            }
            t if t.is_type("sphere") && nums.len() >= 10 && others_unset(None) => {
                let (c, r, x, z) = (v3(0), nums[3].abs(), normalize(v3(4)), normalize(v3(7)));
                let y = cross(z, x);
                on(&|u, v| {
                    let ring = add(mul(x, v.cos()), mul(y, v.sin()));
                    add(c, mul(add(mul(ring, u.cos()), mul(z, u.sin())), r))
                })
            }
            t if t.is_type("torus") && nums.len() >= 11 && others_unset(None) => {
                let (c, z, big, small) = (v3(0), normalize(v3(3)), nums[6], nums[7].abs());
                let x = normalize(v3(8));
                let y = cross(z, x);
                on(&|u, v| {
                    let ring = add(mul(x, v.cos()), mul(y, v.sin()));
                    add(
                        c,
                        add(mul(ring, big + small * u.cos()), mul(z, small * u.sin())),
                    )
                })
            }
            t if t.is_type("spline") => {
                let blend = data.iter().find_map(|t| match t {
                    Field::List(l) => match (l.first(), l.get(1).and_then(Field::num)) {
                        (Some(r), Some(n)) if r.is_type("ref") => self.subtypes.get(n as usize),
                        _ => Some(l),
                    },
                    _ => None,
                });
                if let Some(blend) =
                    blend.filter(|b| b.first().is_some_and(|t| t.is_type("rb_blend_spl_sur")))
                {
                    return self.blend_spring(blend, &uv).into_iter().collect();
                }
                if sub[0].is_type("blend_int_cur") {
                    return vec![];
                }
                let mut flat = vec![];
                flatten(data, &mut flat);
                let mut resolved = vec![];
                if !self.flatten_refs(&flat, &mut resolved, 0) {
                    return vec![];
                }
                all_bs3(&resolved, true)
                    .into_iter()
                    .filter_map(|b| match b {
                        Bs3::Surface(srf) => curve_on_surface(&srf, &uv),
                        Bs3::Curve(_) => None,
                    })
                    .collect()
            }
            _ => vec![],
        }
    }

    /// A contact curve (spring curve) of a rolling-ball blend
    /// (`rb_blend_spl_sur`) along the 2D curve `uv` on it: the blend's u
    /// runs across from its first support (u = 0) to its second (u = 1),
    /// v along its ball centre curve, so where u is 0 or 1 all along, the
    /// curve is the foot of the ball centre on that support. The subtype
    /// holds the two supports (each after the string
    /// `blend_support_surface`, written inline, or `blend_support_curve`
    /// for a curve, not read), then the centre curve (an
    /// intcurve with a B-spline) and the two offsets. Supports read:
    /// planes, cylinders (elliptic too), circular cones, spheres and tori.
    /// Nothing where u varies (the cross-section's parameterisation is not
    /// known), where v leaves the centre curve's range, or where a foot is
    /// not about the ball's radius (the larger offset) from the centre: the
    /// centre curve is an approximation, 0.6 mm off on a 3 mm ball of an
    /// elliptic plate's band, but a foot on the support stays on the
    /// support. The caller checks the ends against the edge's vertices,
    /// which tells the two supports apart.
    fn blend_spring(&self, rb: &[Field], uv: &BSplineCurve) -> Option<BSplineCurve> {
        let u = uv.ctrl.first()?[0];
        if uv.ctrl.iter().any(|p| p[0] != u) {
            return None;
        }
        let side = if u.abs() < 1e-9 {
            0
        } else if (u - 1.0).abs() < 1e-9 {
            1
        } else {
            return None;
        };
        // a support is a surface or a curve (the ball rolling along an edge)
        let supports: Vec<usize> = (0..rb.len())
            .filter(|&i| {
                matches!(&rb[i], Field::Str(s)
                    if s == "blend_support_surface" || s == "blend_support_curve")
            })
            .collect();
        let (&s, &last) = (supports.get(side)?, supports.get(1)?);
        if !matches!(&rb[s], Field::Str(t) if t == "blend_support_surface") {
            return None;
        }
        let name = rb.get(s + 1)?;
        // the support's data ends at its own curve slot (SAT words such as
        // `forward` or `I` are part of it)
        let end = (s + 2..rb.len()).find(|&i| {
            matches!(rb[i], Field::Str(_))
                || ["null_curve", "nullbs", "nubs", "nurbs", "intcurve"]
                    .iter()
                    .any(|n| rb[i].is_type(n))
        })?;
        let mut nums = vec![];
        for t in &rb[s + 2..end] {
            match t {
                Field::Vec3(v) => nums.extend(v),
                t => nums.extend(t.num()),
            }
        }
        let v3 = |i: usize| -> Vec3 { [nums[i], nums[i + 1], nums[i + 2]] };
        let foot: Box<dyn Fn(Vec3) -> Vec3> = if name.is_type("plane") && nums.len() >= 6 {
            let (o, n) = (v3(0), normalize(v3(3)));
            Box::new(move |p| sub(p, mul(n, dot(sub(p, o), n))))
        } else if name.is_type("cone") && nums.len() >= 12 {
            let (c, ax, maj, ratio, sin, cos) =
                (v3(0), normalize(v3(3)), v3(6), nums[9], nums[10], nums[11]);
            let a = length(maj);
            let (mx, my) = (normalize(maj), cross(ax, normalize(maj)));
            if a <= 0.0 || (sin != 0.0 && ratio != 1.0) {
                return None;
            }
            Box::new(move |p| {
                let q = sub(p, c);
                let h = dot(q, ax);
                let (x, y) = (dot(q, mx), dot(q, my));
                if sin != 0.0 {
                    // circular cone: the nearest point of the ruling in p's half-plane
                    let w = normalize(add(mul(mx, x), mul(my, y)));
                    let base = add(c, mul(w, a));
                    let dir = add(mul(w, sin), mul(ax, cos));
                    return add(base, mul(dir, dot(sub(p, base), dir)));
                }
                // cylinder: the nearest point of the (elliptic) cross-section
                let b = ratio * a;
                let mut t = (a * y).atan2(b * x);
                for _ in 0..50 {
                    let (st, ct) = t.sin_cos();
                    let f = (a * a - b * b) * st * ct - x * a * st + y * b * ct;
                    let df = (a * a - b * b) * (ct * ct - st * st) - x * a * ct - y * b * st;
                    if df == 0.0 {
                        break;
                    }
                    t -= f / df;
                }
                add(
                    add(c, mul(ax, h)),
                    add(mul(mx, a * t.cos()), mul(my, b * t.sin())),
                )
            })
        } else if name.is_type("sphere") && nums.len() >= 4 {
            let (c, r) = (v3(0), nums[3].abs());
            Box::new(move |p| add(c, mul(normalize(sub(p, c)), r)))
        } else if name.is_type("torus") && nums.len() >= 8 {
            let (c, z, big, small) = (v3(0), normalize(v3(3)), nums[6], nums[7].abs());
            Box::new(move |p| {
                let q = sub(p, c);
                let ring = add(c, mul(normalize(sub(q, mul(z, dot(q, z)))), big));
                add(ring, mul(normalize(sub(p, ring)), small))
            })
        } else {
            return None;
        };
        // the ball centre curve and the two offsets after it
        let k = (last..rb.len()).find(|&i| rb[i].is_type("intcurve"))?;
        let (list, rest) = rb[k + 1..].split_at(
            rb[k + 1..]
                .iter()
                .position(|t| matches!(t, Field::List(_)))?
                + 1,
        );
        let Field::List(list) = list.last()? else {
            return None;
        };
        let (mut flat, mut resolved) = (vec![], vec![]);
        flatten(list, &mut flat);
        if !self.flatten_refs(&flat, &mut resolved, 0) {
            return None;
        }
        let spine = all_bs3(&resolved, false)
            .into_iter()
            .find_map(|b| match b {
                Bs3::Curve(c) => Some(c),
                Bs3::Surface(_) => None,
            })?;
        let offsets: Vec<f64> = rest.iter().filter_map(Field::num).take(2).collect();
        let radius = offsets.iter().map(|o| o.abs()).fold(0.0, f64::max);
        let slack = 1e-9 * (spine.t1 - spine.t0).abs().max(1.0);
        let (v0, v1) = (uv.ctrl.first()?[1], uv.ctrl.last()?[1]);
        if radius <= 0.0
            || uv
                .ctrl
                .iter()
                .any(|p| p[1] < spine.t0 - slack || p[1] > spine.t1 + slack)
            || v0.min(v1) < spine.t0 - slack
        {
            return None;
        }
        let curve = curve_on(&|_, v| foot(spine.eval(v)), uv)?;
        let fits = curve.ctrl.iter().zip(&curve.knots[1..]).all(|(p, &t)| {
            (length(sub(*p, spine.eval(uv.eval(t)[1]))) - radius).abs() <= 0.25 * radius
        });
        fits.then_some(curve)
    }

    /// An ACIS sum surface (`sum_spl_sur`, a curve swept along another):
    /// S(u, v) = C1(u) + C2(v) - P, as the exact B-spline surface whose
    /// control points are the sums of the two curves' (less P) and whose
    /// weights are their products. The subtype holds its version, C1 and C2
    /// (each a curve and its interval), then P and the data every spline
    /// surface has (ranges, closure, discontinuities), which is not needed
    /// here. `fields` are the surface record's: its u and v ranges follow
    /// the subtype. Read are a `straight` (root, direction: the point at t
    /// is root + t direction) and an `intcurve` whose curve is exact
    /// (`exact_int_cur`, its bs3 curve; reversed, the curve at u is the bs3
    /// curve's at -u); anything else is not read (the face keeps its
    /// boundary).
    fn sum_surface(&self, st: &[Field], fields: &[Field]) -> Option<BSplineSurface> {
        if !st.first()?.is_type("sum_spl_sur") {
            return None;
        }
        let mut i = 1 + usize::from(st.get(1).is_some_and(Field::is_num));
        let c1 = self.sum_curve(st, &mut i)?;
        let c2 = self.sum_curve(st, &mut i)?;
        let p = vec3(st.get(i)?)?;
        let at = fields.iter().position(|f| matches!(f, Field::List(_)))?;
        let mut j = at + 1;
        let ranges = [interval(fields, &mut j), interval(fields, &mut j)];
        let [c1, c2] = [(c1, ranges[0]), (c2, ranges[1])].map(|(c, range)| match c {
            SumCurve::Spline(bs) => Some(bs),
            // a line needs bounds: the surface's, else its own
            SumCurve::Straight(root, dir, own) => {
                let [Some(a), Some(b)] = range.filter(|r| r.iter().all(Option::is_some)).or(own)?
                else {
                    return None;
                };
                (a < b).then(|| {
                    let at = |t: f64| add(root, mul(dir, t));
                    BSplineCurve::new(1, vec![a, a, b, b], vec![at(a), at(b)], None)
                })
            }
        });
        let (c1, c2) = (c1?, c2?);
        // the net is the product of the curves' control points: bounded,
        // and not built where the stream's budget could not keep it
        let net = c1.ctrl.len().saturating_mul(c2.ctrl.len());
        if net > MAX_SURFACE_CONTROL_POINTS || net > self.points_left {
            return None;
        }
        // a closed curve (an ellipse swept along a line) closes its direction
        let closed = |c: &BSplineCurve| {
            let size = c
                .ctrl
                .iter()
                .map(|&q| length(sub(q, c.ctrl[0])))
                .fold(0.0, f64::max);
            size > 0.0 && length(sub(c.eval(c.t0), c.eval(c.t1))) <= 1e-9 * size
        };
        let (closed_u, closed_v) = (closed(&c1), closed(&c2));
        let ctrl: Vec<Vec<Vec3>> = c1
            .ctrl
            .iter()
            .map(|&a| c2.ctrl.iter().map(|&b| sub(add(a, b), p)).collect())
            .collect();
        let w = |c: &BSplineCurve, k: usize| c.weights.as_ref().map_or(1.0, |w| w[k]);
        let weights = (c1.weights.is_some() || c2.weights.is_some()).then(|| {
            (0..c1.ctrl.len())
                .map(|a| (0..c2.ctrl.len()).map(|b| w(&c1, a) * w(&c2, b)).collect())
                .collect()
        });
        let mut srf = BSplineSurface::new(c1.degree, c2.degree, c1.knots, c2.knots, ctrl, weights);
        (srf.closed_u, srf.closed_v) = (closed_u, closed_v);
        srf.ctrl
            .iter()
            .flatten()
            .flatten()
            .all(|c| c.is_finite())
            .then_some(srf)
    }

    /// One curve of a sum surface at `st[*i]`, and its interval.
    fn sum_curve(&self, st: &[Field], i: &mut usize) -> Option<SumCurve> {
        let kind = st.get(*i)?;
        *i += 1;
        let curve = if kind.is_type("straight") {
            let (root, dir) = (vec3(st.get(*i)?)?, vec3(st.get(*i + 1)?)?);
            *i += 2;
            let own = interval(st, i)?;
            SumCurve::Straight(root, dir, Some(own))
        } else if kind.is_type("intcurve") {
            let Field::Bool(reversed) = *st.get(*i)? else {
                return None;
            };
            let Field::List(list) = st.get(*i + 1)? else {
                return None;
            };
            *i += 2;
            interval(st, i)?;
            let (mut flat, mut resolved) = (vec![], vec![]);
            flatten(list, &mut flat);
            if !self.flatten_refs(&flat, &mut resolved, 0) {
                return None;
            }
            if resolved.first()?.is_type("par_int_cur") {
                // the face's boundary decides whether it fits (SplineChoice)
                let own = match (list.first(), list.get(1).and_then(Field::num)) {
                    (Some(r), Some(n)) if r.is_type("ref") => self.subtypes.get(n as usize)?,
                    _ => list,
                };
                let bs = self.par_int_cur(own).into_iter().next()?;
                return Some(SumCurve::Spline(if reversed { bs.reversed() } else { bs }));
            }
            if !resolved.first()?.is_type("exact_int_cur") {
                return None;
            }
            let k = resolved
                .iter()
                .position(|t| t.is_type("nubs") || t.is_type("nurbs"))?;
            let Ok(Bs3::Curve(bs)) = bs3_at(&resolved, k, false) else {
                return None;
            };
            SumCurve::Spline(if reversed { bs.reversed() } else { bs })
        } else {
            return None;
        };
        Some(curve)
    }

    /// An ACIS surface of revolution (`rot_spl_sur`, SAT 4.0 `rotsur`): a
    /// profile curve turned about an axis, ACIS's u along the profile (its
    /// own parameter), v the angle (right-handed about the axis direction),
    /// as the exact rational B-spline surface (with u and v swapped). The
    /// subtype holds (SAB: after a version number) the profile, which is read as a `straight` (root,
    /// direction, interval) or an `ellipse` (centre, normal, major axis,
    /// ratio, interval), then the axis (a point and a direction), then
    /// (SAB) whether an approximating B-spline follows, and the u and v
    /// ranges when none does (SAT 4.0: always). Without them the ranges
    /// come after the subtype in `fields` (the surface record's). A u range
    /// left open is the whole ellipse (a line needs one). The surface is
    /// the whole turn from the v range's start (0 where it is open), so
    /// it is closed in its angle as a torus is.
    fn rot_surface(&self, st: &[Field], fields: &[Field]) -> Option<BSplineSurface> {
        let (mut flat, mut t) = (vec![], vec![]);
        flatten(st, &mut flat);
        if !self.flatten_refs(&flat, &mut t, 0) {
            return None;
        }
        if !t
            .first()
            .is_some_and(|f| f.is_type("rot_spl_sur") || f.is_type("rotsur"))
        {
            return None;
        }
        let mut i = 1 + usize::from(t.get(1).is_some_and(Field::is_num));
        let nums = |i: &mut usize, n: usize| -> Option<Vec<f64>> {
            let v: Option<Vec<f64>> = (0..n).map(|k| t.get(*i + k)?.num()).collect();
            *i += n;
            v
        };
        let v3 = |a: &[f64], k: usize| [a[k], a[k + 1], a[k + 2]];
        let kind = t.get(i)?.clone();
        i += 1;
        // the profile at its parameter s, over a range
        enum Profile {
            Line(Vec3, Vec3),
            Ellipse(Vec3, Vec3, Vec3),
        }
        let profile = if kind.is_type("straight") {
            let a = nums(&mut i, 6)?;
            Profile::Line(v3(&a, 0), v3(&a, 3))
        } else if kind.is_type("ellipse") {
            let a = nums(&mut i, 10)?;
            let (major, ratio) = (v3(&a, 6), a[9]);
            let minor = mul(cross(normalize(v3(&a, 3)), major), ratio);
            Profile::Ellipse(v3(&a, 0), major, minor)
        } else {
            return None;
        };
        any_interval(&t, &mut i)?;
        let axis = nums(&mut i, 6)?;
        let (origin, dir) = (v3(&axis, 0), normalize(v3(&axis, 3)));
        if !length(dir).is_finite() || length(dir) == 0.0 {
            return None;
        }
        // SAB: 2 = no approximating surface, the ranges follow
        if matches!(t.get(i), Some(Field::Enum(_))) {
            i += 1;
        }
        let ranges = match (any_interval(&t, &mut i), any_interval(&t, &mut i)) {
            (Some(u), Some(v)) => [u, v],
            _ => {
                let mut j = fields.iter().position(|f| matches!(f, Field::List(_)))? + 1;
                [any_interval(fields, &mut j)?, any_interval(fields, &mut j)?]
            }
        };
        let whole = |r: [Option<f64>; 2]| match r {
            [Some(a), Some(b)] if (b - a).abs() < TAU - 1e-9 => (a, b, false),
            [Some(a), _] | [_, Some(a)] => (a, a + TAU, true),
            _ => (0.0, TAU, true),
        };
        let curve = match profile {
            Profile::Line(root, d) => {
                let [Some(a), Some(b)] = ranges[0] else {
                    return None;
                };
                if a >= b {
                    return None;
                }
                let at = |s: f64| add(root, mul(d, s));
                BSplineCurve::new(1, vec![a, a, b, b], vec![at(a), at(b)], None)
            }
            Profile::Ellipse(c, x, y) => {
                let (a, b, _) = whole(ranges[0]);
                let (knots, ctrl, w) = arc(c, x, y, a, b)?;
                BSplineCurve::new(2, knots, ctrl, Some(w))
            }
        };
        let closed_profile = matches!(profile, Profile::Ellipse(..)) && whole(ranges[0]).2;
        // always the whole turn from the v range's start, closed, as a
        // torus is: a face on part of it is bounded by its loops
        let (a0, _, _) = whole(ranges[1]);
        let a1 = a0 + TAU;
        // u is the angle backwards (from -a1 to -a0), v the profile's
        // parameter: Su x Sv is ACIS's normal, and the surface is the same
        // all along u, as a torus is (see `BSplineSurface::revolved`)
        let mut rows: Vec<(Vec<Vec3>, Vec<f64>)> = vec![];
        let mut ku = vec![];
        for (k, &p) in curve.ctrl.iter().enumerate() {
            let w = curve.weights.as_ref().map_or(1.0, |w| w[k]);
            let o = add(origin, mul(dir, dot(sub(p, origin), dir)));
            let x = sub(p, o);
            // a point on the axis stays there (a pole), with the arc's
            // weights as every other row: with others the pole's pull
            // would change along the turn and bend the profile
            let (row, rw) = match arc(o, x, cross(x, dir), -a1, -a0) {
                Some((knots, row, rw)) => {
                    ku = knots;
                    (row, rw)
                }
                None => {
                    let pieces = arc_pieces(a0, a1);
                    let half = ((a1 - a0) / pieces as f64 / 2.0).cos();
                    let n = 2 * pieces + 1;
                    let w = (0..n).map(|k| if k % 2 == 1 { half } else { 1.0 });
                    (vec![o; n], w.collect())
                }
            };
            rows.push((row, rw.into_iter().map(|r| r * w).collect()));
        }
        if ku.is_empty() {
            return None;
        }
        let n = rows[0].0.len();
        let ctrl = (0..n)
            .map(|i| rows.iter().map(|r| r.0[i]).collect())
            .collect();
        let weights = (0..n)
            .map(|i| rows.iter().map(|r| r.1[i]).collect())
            .collect();
        let mut srf = BSplineSurface::new(2, curve.degree, ku, curve.knots, ctrl, Some(weights));
        (srf.closed_u, srf.closed_v) = (true, closed_profile);
        srf.revolved = Some([origin, dir]);
        srf.ctrl
            .iter()
            .flatten()
            .flatten()
            .all(|c| c.is_finite())
            .then_some(srf)
    }

    /// See [`Face::surface_reversed`]. The fields are those `surface` reads.
    fn surface_reversed(&self, rec: &Record) -> bool {
        let f = self.f(rec);
        let nums: Vec<f64> = f.iter().filter_map(Field::num).collect();
        match rec.kind.as_str() {
            // ratio, sin, cos, ...
            "cone-surface" => nums.get(2).is_some_and(|&cos| cos < 0.0),
            "sphere-surface" => nums.first().is_some_and(|&r| r < 0.0),
            "torus-surface" => nums.get(1).is_some_and(|&minor| minor < 0.0),
            // the sense logical comes before the subtype block
            "spline-surface" => f
                .iter()
                .take_while(|t| !matches!(t, Field::List(_)))
                .find(|t| matches!(t, Field::Bool(_) | Field::Str(_)))
                .is_some_and(flag),
            _ => false,
        }
    }

    fn surface(&mut self, rec: &Record) -> Option<SurfaceDef> {
        let f = self.f(rec);
        let vecs: Vec<Vec3> = f.iter().filter_map(vec3).collect();
        let nums: Vec<f64> = f.iter().filter_map(Field::num).collect();
        let vec_or = |i: usize, default: Vec3| vecs.get(i).copied().unwrap_or(default);
        let surface = match rec.kind.as_str() {
            "plane-surface" if vecs.len() >= 2 => Some(Surface::Plane(Plane::new(
                vecs[0],
                vecs[1],
                vec_or(2, ZERO),
            ))),
            // centre, axis, major axis, ratio, ..., sin, cos, scale
            "cone-surface" if vecs.len() >= 3 && nums.len() >= 3 => Some(Surface::Cone(Cone::new(
                vecs[0], vecs[1], vecs[2], nums[0], nums[1], nums[2],
            ))),
            "sphere-surface" if vecs.len() >= 2 && !nums.is_empty() => Some(Surface::Sphere(
                Sphere::new(vecs[0], nums[0], vecs[1], vec_or(2, [0.0, 0.0, 1.0])),
            )),
            "torus-surface" if vecs.len() >= 2 && nums.len() >= 2 => Some(Surface::Torus(
                Torus::new(vecs[0], vecs[1], nums[0], nums[1], vec_or(2, ZERO)),
            )),
            "spline-surface" => {
                let mut flat = vec![];
                let sub = self.subtype(rec);
                if let Some(sub) = &sub {
                    flatten(sub, &mut flat);
                }
                let cands: Vec<BSplineSurface> = all_bs3(&flat, true)
                    .into_iter()
                    .filter_map(|b| match b {
                        Bs3::Surface(s) => Some(s),
                        Bs3::Curve(_) => None,
                    })
                    .collect();
                if let Some(sum) = sub.as_ref().and_then(|sub| self.sum_surface(sub, &f)) {
                    return Some(SurfaceDef::SplineChoice(vec![sum]));
                }
                if let Some(rot) = sub.as_ref().and_then(|sub| self.rot_surface(sub, &f)) {
                    // the exact surface first; an approximation saved with it
                    // stays a candidate
                    let mut all = vec![rot];
                    all.extend(cands);
                    return Some(SurfaceDef::SplineChoice(all));
                }
                if !cands.is_empty() {
                    return Some(SurfaceDef::SplineChoice(cands));
                }
                if flat
                    .first()
                    .is_some_and(|t| t.is_type("pipe_spl_sur") || t.is_type("rb_blend_spl_sur"))
                {
                    // the spine is the ball centre curve, possibly shared by reference
                    let mut resolved = vec![];
                    if !self.flatten_refs(&flat, &mut resolved, 0) {
                        return None;
                    }
                    let spines: Vec<BSplineCurve> = all_bs3(&resolved, false)
                        .into_iter()
                        .filter_map(|b| match b {
                            Bs3::Curve(c) => Some(c),
                            Bs3::Surface(_) => None,
                        })
                        .collect();
                    if !spines.is_empty() {
                        return Some(SurfaceDef::PipeChoice(spines));
                    }
                }
                None
            }
            _ => None,
        };
        if surface.is_none() {
            *self.unknown_surfaces.entry(rec.kind.clone()).or_default() += 1;
        }
        surface.map(SurfaceDef::Analytic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acis::sab::{AcisData, parse};
    use crate::acis::tessellate::Tessellator;

    /// A planar triangular REGION in SAT 4.0 text (records: body, lump, shell,
    /// face, loop, plane, 3 coedges, 3 edges, 3 vertices, 3 points, 3 lines).
    const SAT: &str = "400 0 1 0
16 Autodesk AutoCAD 19 ASM 0.0.0 test 24 Thu Jan 01 00:00:00 2026
1 9.9999999999999995e-07 1e-10
body $-1 $1 $-1 $-1 #
lump $-1 $-1 $2 $0 #
shell $-1 $-1 $-1 $3 $-1 $1 #
face $-1 $-1 $4 $2 $-1 $5 forward single #
loop $-1 $-1 $6 $3 #
plane-surface $-1 0 0 0 0 0 1 1 0 0 forward_v I I I I #
coedge $-1 $7 $8 $-1 $9 forward $4 $-1 #
coedge $-1 $8 $6 $-1 $10 forward $4 $-1 #
coedge $-1 $6 $7 $-1 $11 forward $4 $-1 #
edge $-1 $12 $13 $6 $15 forward #
edge $-1 $13 $14 $7 $16 forward #
edge $-1 $14 $12 $8 $17 forward #
vertex $-1 $9 $18 #
vertex $-1 $10 $19 #
vertex $-1 $11 $20 #
straight-curve $-1 0 0 0 1 0 0 I I #
straight-curve $-1 2 0 0 -0.70710678118654746 0.70710678118654746 0 I I #
straight-curve $-1 0 2 0 0 -1 0 I I #
point $-1 0 0 0 #
point $-1 2 0 0 #
point $-1 0 2 0 #
End-of-ACIS-data
";

    /// The REGION's plane replaced by an ACIS sum surface (`sum_spl_sur`,
    /// as SAB delivers it): S(u, v) = C1(u) + C2(v) - P, C1 a curve in
    /// y = 0 whose middle is 0.02 up and not symmetric (control points
    /// (0, 0, 0), (0.5, 0, 0.02), (2, 0, 0): x = t + t^2, z = 0.04 t (1 -
    /// t)), C2 the line root + v dir with root = (0, 0.3, 0), dir = (0,
    /// 0.01, 0) over v in [-10, 190], and P = (0, 0.2, 0): S = C1(u) + (0,
    /// 0.1 + 0.01 v, 0). The triangle's corners lie on it.
    /// Variants: C1 as written over [0, 1]; reversed (an intcurve marked
    /// reversed over [-1, 0], its bs3 the curve backwards over [0, 1], so
    /// the same surface); reversed with the bs3 as written (the curve at u is the
    /// bs3's at -u: u runs the other way and the triangles turn over);
    /// and the first and last again as a 2D curve on the plane through
    /// (0.5, 0, 0) with u direction (2, 0, 0) (`par_int_cur`, as a panel's
    /// profile was written). Before the surface was read the face was
    /// filled from its boundary only; a reading that drops P or root (or
    /// both, or swaps them), normalises dir or ignores the reversal fails
    /// here.
    #[test]
    fn sum_surface_is_read_as_a_spline() {
        let (t, b, n, e) = (
            |s: &str| Field::Type(s.into()),
            Field::Bool,
            Field::Float,
            Field::Enum,
        );
        let v = Field::Vec3;
        let ctrl = [[0.0, 0.0, 0.0], [0.5, 0.0, 0.02], [2.0, 0.0, 0.0]];
        let c1 = |s: f64| [s + s * s, 0.0, 0.04 * s * (1.0 - s)];
        // (flag, control points backwards, on a plane, triangles up)
        for (rev, backwards, on_plane, up) in [
            (false, false, false, true),
            (true, true, false, true),
            (true, false, false, false),
            (false, false, true, true),
            (true, false, true, false),
        ] {
            let what = format!("reversed {rev}, backwards {backwards}, on a plane {on_plane}");
            let pts: Vec<[f64; 3]> = if backwards {
                ctrl.iter().rev().copied().collect()
            } else {
                ctrl.to_vec()
            };
            let (k0, k1) = if rev { (-1.0, 0.0) } else { (0.0, 1.0) };
            // the bs3 curve over [0, 1]
            let mut int_cur = vec![t("exact_int_cur"), Field::Int(21500), e(0), t("nubs")];
            int_cur.extend([Field::Int(2), e(0), Field::Int(2), n(0.0)]);
            int_cur.extend([Field::Int(2), n(1.0), Field::Int(2)]);
            int_cur.extend(pts.iter().map(|&c| v(c)));
            int_cur.extend([Field::Int(0), t("null_surface"), t("null_surface")]);
            int_cur.extend([t("nullbs"), t("nullbs")]);
            if on_plane {
                // root + a (2, 0, 0) + w ((0, -1, 0) x (2, 0, 0)) = (0.5 + 2a, 0, 2w)
                int_cur = vec![t("par_int_cur"), Field::Int(21500), e(1), Field::Int(2)];
                int_cur.extend([n(0.0), n(1.0), n(0.0), e(0), t("plane")]);
                int_cur.extend([v([0.5, 0.0, 0.0]), v([0.0, -1.0, 0.0]), v([2.0, 0.0, 0.0])]);
                int_cur.extend((0..5).map(|_| b(false)));
                int_cur.extend([t("null_surface"), t("nubs"), Field::Int(2), e(0)]);
                int_cur.extend([Field::Int(2), n(0.0), Field::Int(2), n(1.0), Field::Int(2)]);
                int_cur.extend(
                    pts.iter()
                        .flat_map(|c| [n((c[0] - 0.5) / 2.0), n(c[2] / 2.0)]),
                );
                int_cur.push(t("nullbs"));
            }
            let st = vec![
                t("sum_spl_sur"),
                Field::Int(20900),
                t("intcurve"),
                b(rev),
                Field::List(Rc::new(int_cur)),
                b(true),
                n(k0),
                b(true),
                n(k1),
                t("straight"),
                v([0.0, 0.3, 0.0]),
                v([0.0, 0.01, 0.0]),
                b(false),
                b(false),
                v([0.0, 0.2, 0.0]),
                e(2),
            ];
            let fields = vec![
                Field::Ptr(-1),
                b(false),
                Field::List(Rc::new(st.clone())),
                b(true),
                n(k0),
                b(true),
                n(k1),
                b(true),
                n(-10.0),
                b(true),
                n(190.0),
            ];
            // the surface itself, at points off its middle
            let mut model = parse(&AcisData::Sat(SAT.into())).unwrap();
            let srf = Brep::new(&model).sum_surface(&st, &fields[1..]).unwrap();
            for (s, w) in [(0.2, 30.0), (0.7, 150.0)] {
                // C1 at u is the curve as written at s
                let u = match (rev, backwards) {
                    (false, _) => s,
                    (true, true) => s - 1.0,
                    (true, false) => -s,
                };
                let want = add(c1(s), [0.0, 0.1 + 0.01 * w, 0.0]);
                let p = srf.eval(u, w);
                let tol = if on_plane { 1e-10 } else { 1e-20 };
                assert!(
                    dist2(p, want) < tol,
                    "{what}: S({u}, {w}) = {p:?}, want {want:?}"
                );
            }
            let plane = model
                .records
                .iter_mut()
                .find(|r| r.kind == "plane-surface")
                .unwrap();
            plane.kind = "spline-surface".into();
            plane.fields = fields;
            let bodies = Brep::new(&model).bodies();
            let mut tess = Tessellator::new(1e-4);
            let tris = tess.body(&bodies[0]);
            assert_eq!(tess.approximated_faces, 0, "{what}");
            // every corner on the surface (the curve on the plane is
            // sampled into 512 chords), wound round +z or -z
            let tol = if on_plane { 1e-7 } else { 1e-9 };
            let mut normal = ZERO;
            for [p, q, r] in &tris {
                for x in [p, q, r] {
                    let s = (-1.0 + (1.0 + 4.0 * x[0]).sqrt()) / 2.0;
                    assert!((x[2] - c1(s)[2]).abs() < tol, "{what}: {x:?}");
                }
                normal = add(normal, cross(sub(*q, *p), sub(*r, *p)));
            }
            assert_eq!(normal[2] > 0.0, up, "{what}: {normal:?}");
        }
    }

    /// ACIS splines of a degree above `MAX_SPLINE_DEGREE` (100; real ones
    /// reach 6) are not read: evaluating one costs the degree squared, and
    /// a face's refinement evaluates its surface many thousand times. A
    /// Bezier curve (3D and 2D) and surface of degree 100 are read, of 101
    /// not.
    #[test]
    fn spline_over_the_degree_limit_is_not_read() {
        let (t, n) = (|s: &str| Field::Type(s.into()), Field::Float);
        // knots 0 and 1 of multiplicity p: p + 1 control points
        let head = |p: usize| {
            let p = p as i64;
            vec![
                t("open"),
                Field::Int(2),
                n(0.0),
                Field::Int(p),
                n(1.0),
                Field::Int(p),
            ]
        };
        let pts = |count: usize, dim: usize| (0..count * dim).map(|k| n(k as f64));
        for (p, ok) in [(100, true), (101, false)] {
            let mut curve = vec![t("nubs"), Field::Int(p as i64)];
            curve.extend(head(p));
            let mut flat = curve.clone();
            flat.extend(pts(p + 1, 2));
            curve.extend(pts(p + 1, 3));
            assert_eq!(bs3_at(&curve, 0, false).is_ok(), ok, "3D curve {p}");
            assert_eq!(bs2_at(&flat, 0).is_ok(), ok, "2D curve {p}");
            let mut srf = vec![t("nubs"), Field::Int(p as i64), Field::Int(1)];
            srf.extend([t("open"), t("open"), t("none"), t("none")]);
            srf.extend([Field::Int(2), Field::Int(2), n(0.0), Field::Int(p as i64)]);
            srf.extend([n(1.0), Field::Int(p as i64), n(0.0), Field::Int(1), n(1.0)]);
            srf.push(Field::Int(1));
            srf.extend(pts(2 * (p + 1), 3));
            assert_eq!(bs3_at(&srf, 0, true).is_ok(), ok, "surface {p}");
        }
    }

    /// Subtypes that each refer to the one before several times fan out:
    /// four references a level, eight levels deep, make 152,917 tokens of
    /// a few dozen (a real drawing of 49 KB made 10 million, 360 MB). Once
    /// the output holds the limit, references are left as they are.
    #[test]
    fn flattened_references_stop_at_the_limit() {
        let model = Model {
            version: 21800,
            units_mm: 1.0,
            text: false,
            records: vec![],
            entities: None,
        };
        let mut brep = Brep::new(&model);
        let t = |s: &str| Field::Type(s.into());
        brep.subtypes
            .push(Rc::new(vec![t("leaf"), Field::Float(1.0)]));
        for k in 1..9 {
            let mut sub = vec![t("node")];
            for _ in 0..4 {
                sub.extend([t("ref"), Field::Int(k - 1)]);
            }
            brep.subtypes.push(Rc::new(sub));
        }
        let top = [t("ref"), Field::Int(8)];
        let mut all = vec![];
        assert!(!brep.flatten_refs_upto(&top, &mut all, 0, usize::MAX));
        assert_eq!(all.len(), 152_917);
        // within the limit it is whole, and said to be
        assert!(brep.flatten_refs(&top, &mut vec![], 0));
        assert_eq!(brep.cut_unfolds.get(), 0);
        let mut cut = vec![];
        assert!(brep.flatten_refs_upto(&top, &mut cut, 0, 1000));
        // the limit, and at most a subtype's tokens a level past it
        assert!(cut.len() <= 1000 + 8 * 9, "{}", cut.len());
    }

    /// A sum surface's subtype (as SAB delivers it) and its surface
    /// record's fields: two lines of `count` control points each (degree
    /// 1), along x and y, so `count` x `count` control points.
    fn sum_of_lines(count: usize) -> (Vec<Field>, Vec<Field>) {
        let (t, b, n, e, v) = (
            |s: &str| Field::Type(s.into()),
            Field::Bool,
            Field::Float,
            Field::Enum,
            Field::Vec3,
        );
        // a line of n control points (degree 1) along `dir`
        let curve = |count: usize, dir: Vec3| {
            let mut c = vec![t("exact_int_cur"), Field::Int(21500), e(0), t("nubs")];
            c.extend([Field::Int(1), e(0), Field::Int(count as i64)]);
            c.extend((0..count).flat_map(|k| [n(k as f64), Field::Int(1)]));
            c.extend((0..count).map(|k| v(mul(dir, k as f64))));
            c.extend([Field::Int(0), t("null_surface"), t("null_surface")]);
            c.extend([t("nullbs"), t("nullbs")]);
            Rc::new(c)
        };
        let ranges = |count: usize| {
            let end = (count - 1) as f64;
            [
                b(true),
                n(0.0),
                b(true),
                n(end),
                b(true),
                n(0.0),
                b(true),
                n(end),
            ]
        };
        let mut st = vec![t("sum_spl_sur"), Field::Int(20900)];
        for dir in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            st.extend([t("intcurve"), b(false), Field::List(curve(count, dir))]);
            st.extend(ranges(count)[..4].iter().cloned());
        }
        st.extend([v(ZERO), e(2)]);
        let mut fields = vec![b(false), Field::List(Rc::new(st.clone()))];
        fields.extend(ranges(count));
        (st, fields)
    }

    /// Faces whose surface records all refer to one sum surface of a
    /// million control points (a few bytes a record): each built it again
    /// and kept it, 40 MB a face, and a file of 100 KB asked for 40 GB.
    /// The stream keeps at most `MAX_ACIS_STREAM_CONTROL_POINTS` (4 M):
    /// four faces read, the others filled from their boundary.
    #[test]
    fn faces_sharing_a_sum_surface_stay_within_the_stream_budget() {
        let mut model = parse(&AcisData::Sat(SAT.into())).unwrap();
        let plane = model
            .records
            .iter_mut()
            .find(|r| r.kind == "plane-surface")
            .unwrap();
        plane.kind = "spline-surface".into();
        plane.fields = [vec![Field::Ptr(-1)], sum_of_lines(1000).1].concat();
        let face = model.records.iter().find(|r| r.kind == "face").unwrap();
        let mut brep = Brep::new(&model);
        // a record read again stands for another record sharing its subtype
        let faces: Vec<Face> = (0..6).map(|_| brep.face(face)).collect();
        let kept: Vec<usize> = faces
            .iter()
            .map(|f| f.surface.as_ref().map_or(0, SurfaceDef::control_points))
            .collect();
        assert_eq!(kept, [1_000_000, 1_000_000, 1_000_000, 1_000_000, 0, 0]);
        assert!(kept.iter().sum::<usize>() <= MAX_ACIS_STREAM_CONTROL_POINTS);
    }

    /// Edges' curves come out of the same budget: an edge whose curve
    /// would pass it has none (reported lost). 513 points a curve here.
    #[test]
    fn edge_curves_stay_within_the_stream_budget() {
        let model = parse(&AcisData::Sat(par_int_cur_region("1 0 0"))).unwrap();
        let mut brep = Brep::new(&model);
        let edge = model
            .records
            .iter()
            .filter(|r| r.kind == "edge")
            .find(|r| matches!(brep.edge(r).unwrap().curve, Some(Curve::Spline(_))))
            .unwrap();
        let mut brep = Brep::new(&model);
        brep.points_left = 1200;
        let curves: Vec<(bool, bool)> = (0..3)
            .map(|_| {
                // another edge record on the same curve
                brep.edges.clear();
                let e = brep.edge(edge).unwrap();
                (e.curve.is_some(), e.curve_lost)
            })
            .collect();
        assert_eq!(curves, [(true, false), (true, false), (false, true)]);
        assert_eq!(brep.points_left, 1200 - 2 * 513);
    }

    /// The stream's unfolding has a budget of its own: every record can
    /// unfold its subtypes once (six readers each per record), and only
    /// the caller's time limit bounded a file. A sum surface whose first
    /// curve is a reference: read within the budget, and with none left
    /// not read, counted as cut.
    #[test]
    fn unfolding_past_the_stream_budget_is_not_read() {
        let model = parse(&AcisData::Sat(SAT.into())).unwrap();
        let (mut st, fields) = sum_of_lines(3);
        let at = st.iter().position(|f| matches!(f, Field::List(_))).unwrap();
        let Field::List(curve) = st[at].clone() else {
            unreachable!()
        };
        st[at] = Field::List(Rc::new(vec![Field::Type("ref".into()), Field::Int(0)]));
        let mut brep = Brep::new(&model);
        brep.subtypes = vec![curve];
        assert_eq!(brep.tokens_left.get(), MAX_ACIS_STREAM_TOKENS);
        assert!(brep.sum_surface(&st, &fields).is_some());
        assert_eq!(brep.cut_unfolds.get(), 0);
        brep.tokens_left.set(0);
        assert!(brep.sum_surface(&st, &fields).is_none());
        assert_eq!(brep.cut_unfolds.get(), 1);
    }

    /// A sum surface of two curves of n control points each has n * n:
    /// two curves of 50,000 (2.7 MB of SAB) asked for 60 GB, and the
    /// allocation failing aborts the process. Above 1,000,000 the surface
    /// is not read, and its face is filled from its boundary with a note.
    #[test]
    fn sum_surface_over_the_control_point_limit_is_not_read() {
        let model = parse(&AcisData::Sat(SAT.into())).unwrap();
        let (st, fields) = sum_of_lines(1000);
        let srf = Brep::new(&model).sum_surface(&st, &fields).unwrap();
        assert_eq!((srf.ctrl.len(), srf.ctrl[0].len()), (1000, 1000));
        let (st, fields) = sum_of_lines(1001);
        assert!(Brep::new(&model).sum_surface(&st, &fields).is_none());
        // the face then falls back to its boundary, noted
        let mut model = model;
        let plane = model
            .records
            .iter_mut()
            .find(|r| r.kind == "plane-surface")
            .unwrap();
        plane.kind = "spline-surface".into();
        plane.fields = [vec![Field::Ptr(-1)], fields].concat();
        let bodies = Brep::new(&model).bodies();
        let mut tess = Tessellator::new(1e-4);
        assert!(!tess.body(&bodies[0]).is_empty());
        assert_eq!(tess.approximated_faces, 1);
    }

    /// A sum surface whose first curve is closed (a plate band's inner
    /// wall: an ellipse swept 3 mm along a line) is closed in u: without
    /// that the band's loop, cut along its seam, mapped to a polygon of no
    /// area and the wall got no triangles, without a note.
    #[test]
    fn sum_surface_of_a_closed_curve_is_closed() {
        let (t, b, n, e, v) = (
            |s: &str| Field::Type(s.into()),
            Field::Bool,
            Field::Float,
            Field::Enum,
            Field::Vec3,
        );
        let w = std::f64::consts::FRAC_1_SQRT_2;
        let mut int_cur = vec![t("exact_int_cur"), Field::Int(21500), e(0), t("nurbs")];
        int_cur.extend([Field::Int(2), e(0), Field::Int(5)]);
        for k in 0..5 {
            int_cur.extend([n(k as f64 * TAU / 4.0), Field::Int(2)]);
        }
        let ring = [(1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (-1.0, 1.0), (-1.0, 0.0)];
        let ring: Vec<(f64, f64)> = ring
            .iter()
            .copied()
            .chain([(-1.0, -1.0), (0.0, -1.0), (1.0, -1.0), (1.0, 0.0)])
            .collect();
        for (k, (x, y)) in ring.iter().enumerate() {
            int_cur.extend([v([*x, *y, 0.0]), n(if k % 2 == 1 { w } else { 1.0 })]);
        }
        int_cur.extend([
            Field::Int(0),
            t("null_surface"),
            t("null_surface"),
            t("nullbs"),
            t("nullbs"),
        ]);
        let sub = vec![
            t("sum_spl_sur"),
            Field::Int(20900),
            t("intcurve"),
            b(false),
            Field::List(Rc::new(int_cur)),
            b(true),
            n(0.0),
            b(true),
            n(TAU),
            t("straight"),
            v([0.0, 0.0, 0.0]),
            v([0.0, 0.0, 1.0]),
            b(false),
            b(false),
            v([0.0, 0.0, 0.0]),
            e(2),
        ];
        let fields = vec![
            b(false),
            Field::List(Rc::new(sub.clone())),
            b(true),
            n(0.0),
            b(true),
            n(TAU),
            b(true),
            n(0.0),
            b(true),
            n(0.003),
        ];
        let model = Model {
            version: 21800,
            units_mm: 1.0,
            text: false,
            records: vec![],
            entities: None,
        };
        let srf = Brep::new(&model).sum_surface(&sub, &fields).unwrap();
        assert!(dist2(srf.eval(TAU / 4.0, 0.003), [0.0, 1.0, 0.003]) < 1e-20);
        assert!(srf.closed_u && !srf.closed_v);
        // the wall between its two circles, across the seam: all of it,
        // on the cylinder, with no note
        let circle = |index: usize, z: f64| {
            let p = [1.0, 0.0, z];
            Rc::new(Edge {
                index,
                start: p,
                end: p,
                t0: 0.0,
                t1: TAU,
                curve: Some(Curve::ellipse(
                    [0.0, 0.0, z],
                    [0.0, 0.0, 1.0],
                    [1.0, 0.0, 0.0],
                    1.0,
                )),
                reversed: false,
                curve_lost: false,
            })
        };
        let body = Body {
            faces: vec![Face {
                surface: Some(SurfaceDef::SplineChoice(vec![srf])),
                surface_type: "spline-surface".into(),
                reversed: false,
                surface_reversed: false,
                loops: vec![
                    vec![(circle(0, 0.0), false)],
                    vec![(circle(1, 0.003), true)],
                ],
            }],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.body(&body);
        let notes = (
            tess.approximated_faces,
            tess.degraded_faces,
            tess.vanished_faces,
        );
        assert_eq!(notes, (0, 0, 0));
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
            .sum();
        assert!(
            (area - TAU * 0.003).abs() < 0.01 * TAU * 0.003,
            "area {area}"
        );
        for p in tris.iter().flatten() {
            assert!(
                (p[0].hypot(p[1]) - 1.0).abs() < 1e-4 && (-1e-9..=0.003 + 1e-9).contains(&p[2])
            );
        }
    }

    /// A surface of revolution whose ranges are garbage (not finite, or
    /// so large that a turn moves them by a rounding step) is not read, or
    /// keeps the net of a turn: the net does not grow with the range. At
    /// most twice the pieces of a turn from 0 each way (a turn's end can
    /// round up by a step as large as the turn: 3e16 gives 23 rows where
    /// a turn from 0 has 17), and nothing comes out not finite. Pins that
    /// no bound is needed here.
    #[test]
    fn revolution_surface_with_garbage_ranges_stays_small() {
        let (t, n) = (|s: &str| Field::Type(s.into()), Field::Float);
        let model = Model {
            version: 21800,
            units_mm: 1.0,
            text: false,
            records: vec![],
            entities: None,
        };
        let brep = Brep::new(&model);
        // a circle round (0.04, 0, 0) turned about z, its profile's or its
        // turn's range from x: the net's rows and columns, if read
        let net = |x: f64, profile: bool| {
            let mut sat = vec![t("rotsur"), t("ellipse")];
            sat.extend([0.04, 0.0, 0.0, 0.0, 1.0, 0.0, 0.005, 0.0, 0.0, 1.0].map(n));
            sat.extend([t("I"), t("I")]);
            sat.extend([0.0, 0.0, 0.0, 0.0, 0.0, 1.0].map(n));
            let (u, v) = if profile { (x, 0.0) } else { (0.0, x) };
            for y in [u, TAU, v, TAU] {
                sat.extend([t("F"), n(y)]);
            }
            sat.extend((0..6).map(|_| Field::Int(0)));
            let fields = vec![
                Field::Str("forward".into()),
                Field::List(Rc::new(sat.clone())),
            ];
            let srf = brep.rot_surface(&sat, &fields)?;
            let finite = srf.ctrl.iter().flatten().flatten().all(|c| c.is_finite());
            assert!(finite, "{x} {profile}");
            Some((srf.ctrl.len(), srf.ctrl[0].len()))
        };
        let (rows, cols) = net(0.0, true).unwrap();
        let mut read = 0;
        let garbage = [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1e15,
            1e16,
            3e16,
            1e17,
            -1e300,
        ];
        for (x, profile) in garbage.into_iter().flat_map(|x| [(x, true), (x, false)]) {
            if let Some((r, c)) = net(x, profile) {
                read += 1;
                assert!(r < 2 * rows && c < 2 * cols, "{x} {profile}: {r} x {c}");
            }
        }
        // not all of them left out: the bound is on what is read
        assert!(read > 0);
    }

    /// Surfaces of revolution (`rot_spl_sur` as SAB writes it, SAT 4.0's
    /// `rotsur`) are read as the exact rational B-spline surface: ACIS's u
    /// along the profile (a line, an ellipse) over its range, v the angle,
    /// right-handed about the axis direction, a whole turn from the start
    /// of its range (given in the subtype, or after it where an
    /// approximation was saved). Su x Sv is ACIS's normal (the profile's
    /// direction x the turn's). Before, without a saved approximation, the
    /// face was filled from its boundary only.
    #[test]
    fn revolution_surface_is_read_as_a_spline() {
        let (t, b, n, e, v) = (
            |s: &str| Field::Type(s.into()),
            Field::Bool,
            Field::Float,
            Field::Enum,
            Field::Vec3,
        );
        let model = Model {
            version: 21800,
            units_mm: 1.0,
            text: false,
            records: vec![],
            entities: None,
        };
        let brep = Brep::new(&model);
        // how far a point lies off the surface (as far as its inverse finds)
        let off = |srf: &BSplineSurface, p: Vec3| {
            let s = Spline::new(srf.clone());
            let [a, b] = s.inverse(p);
            length(super::sub(s.eval(a, b), p))
        };
        // turned by a about +z
        let turn = |p: Vec3, a: f64| {
            let (s, c) = a.sin_cos();
            [p[0] * c - p[1] * s, p[0] * s + p[1] * c, p[2]]
        };
        // a line from x = 0.03 to 0.05 at z = 0.01 (root + s dir, s in
        // [0, 2]) turned about z from 0.3 (its range to 1.8; the axis
        // direction 2 long)
        let line = vec![
            t("rot_spl_sur"),
            Field::Int(20900),
            t("straight"),
            v([0.03, 0.0, 0.01]),
            v([0.01, 0.0, 0.0]),
            b(false),
            b(false),
            v([0.0; 3]),
            v([0.0, 0.0, 2.0]),
            e(2),
            b(true),
            n(0.0),
            b(true),
            n(2.0),
            b(true),
            n(0.3),
            b(true),
            n(1.8),
            e(0),
            e(0),
            e(0),
            e(0),
        ];
        let fields = vec![b(false), Field::List(Rc::new(line.clone()))];
        let srf = brep.rot_surface(&line, &fields).unwrap();
        assert!(srf.closed_u && !srf.closed_v && srf.revolved.is_some());
        let at = |s: f64, a: f64| turn([0.03 + 0.01 * s, 0.0, 0.01], a);
        for (s, a) in [(0.0, 0.3), (2.0, 1.8), (0.7, 1.0), (1.5, 4.0), (1.0, -0.3)] {
            assert!(off(&srf, at(s, a)) < 1e-9, "({s}, {a})");
        }
        assert!(off(&srf, at(2.5, 1.0)) > 1e-3);
        // u runs against the angle, from a whole turn on back to 0.3
        let (u1, h) = (srf.u1, FRAC_PI_2);
        assert!(dist2(srf.eval(u1, srf.v0), at(0.0, 0.3)) < 1e-24);
        assert!(dist2(srf.eval(u1 - h, srf.v1), at(2.0, 0.3 + h)) < 1e-24);
        let (um, vm) = ((srf.u0 + srf.u1) / 2.0, (srf.v0 + srf.v1) / 2.0);
        let h = 1e-6;
        let su = super::sub(srf.eval(um + h, vm), srf.eval(um - h, vm));
        let sv = super::sub(srf.eval(um, vm + h), srf.eval(um, vm - h));
        assert!(normalize(cross(su, sv))[2] > 0.999);
        // a circle of 0.005 round (0.04, 0, 0) in y = 0 turned all round z:
        // a torus, closed both ways
        let (c, m, w) = ([0.04, 0.0, 0.0], [0.005, 0.0, 0.0], [0.0, 0.0, -0.005]);
        let ring = |tt: f64, a: f64| turn(add(c, add(mul(m, tt.cos()), mul(w, tt.sin()))), a);
        let mut sat = vec![t("rotsur"), t("ellipse")];
        sat.extend([0.04, 0.0, 0.0, 0.0, 1.0, 0.0, 0.005, 0.0, 0.0, 1.0].map(n));
        sat.extend([t("I"), t("I")]);
        sat.extend([0.0, 0.0, 0.0, 0.0, 0.0, 1.0].map(n));
        for x in [0.0, TAU, 0.0, TAU] {
            sat.extend([t("F"), n(x)]);
        }
        sat.extend((0..6).map(|_| Field::Int(0)));
        let fields = vec![
            Field::Str("forward".into()),
            Field::List(Rc::new(sat.clone())),
        ];
        let srf = brep.rot_surface(&sat, &fields).unwrap();
        assert!(srf.closed_u && srf.closed_v);
        for (tt, a) in [(0.0, 0.0), (1.0, 2.0), (4.0, 5.5), (2.5, 0.1)] {
            assert!(off(&srf, ring(tt, a)) < 1e-9, "({tt}, {a})");
        }
        // a circle of 0.003 round (0.032, 0, 0) tilted out of the plane
        // through the axis, turned from 0 to 3.9: found all over (with as
        // few starts along the turn as along the profile and the nearest
        // of them as the start, 3 mm off on the tube's far side)
        let tilt = normalize([0.7, 0.5, 0.5]);
        let major = mul(normalize(cross(tilt, [0.0, 0.0, 1.0])), 0.003);
        let minor = cross(tilt, major);
        let mut sat = vec![t("rotsur"), t("ellipse"), n(0.032), n(0.0), n(0.0)];
        sat.extend([tilt, major].concat().into_iter().map(n));
        sat.extend([n(1.0), t("I"), t("I")]);
        sat.extend([0.0, 0.0, 0.0, 0.0, 0.0, 1.0].map(n));
        for x in [0.0, TAU, 0.0, 3.9] {
            sat.extend([t("F"), n(x)]);
        }
        let fields = vec![Field::List(Rc::new(sat.clone()))];
        let srf = Spline::new(brep.rot_surface(&sat, &fields).unwrap());
        for k in 0..2000 {
            let (tt, a) = ((k % 40) as f64 * TAU / 40.0, (k / 40) as f64 * 3.9 / 50.0);
            let p = add(
                [0.032, 0.0, 0.0],
                add(mul(major, tt.cos()), mul(minor, tt.sin())),
            );
            let p = turn(p, a);
            let [u, v] = srf.inverse(p);
            assert!(length(super::sub(srf.eval(u, v), p)) < 1e-7, "({tt}, {a})");
        }
        // the same from 0.4 (its range to 1), the ranges after the subtype
        // (SAB with an approximation saved, which is not read)
        let mut sab = vec![t("rot_spl_sur"), Field::Int(20900), t("ellipse")];
        sab.extend([v(c), v([0.0, 1.0, 0.0]), v(m), n(1.0), b(false), b(false)]);
        sab.extend([
            v([0.0; 3]),
            v([0.0, 0.0, 1.0]),
            e(0),
            t("nurbs"),
            Field::Int(2),
        ]);
        let fields = vec![
            b(false),
            Field::List(Rc::new(sab.clone())),
            b(false),
            b(false),
            b(true),
            n(0.4),
            b(true),
            n(1.0),
        ];
        let srf = brep.rot_surface(&sab, &fields).unwrap();
        assert!(srf.closed_u && srf.closed_v);
        assert!(off(&srf, ring(2.0, 0.5)) < 1e-9);
        let u1 = srf.u1;
        assert!(dist2(srf.eval(u1, FRAC_PI_2), ring(FRAC_PI_2, 0.4)) < 1e-24);
        let half = std::f64::consts::PI;
        assert!(dist2(srf.eval(u1 - FRAC_PI_2, half), ring(half, 0.4 + FRAC_PI_2)) < 1e-24);
    }

    /// SAT 4.0 `rotsur` of a profile about an axis (root, direction), its
    /// range (None: open) and the turn's.
    fn rotsur(profile: &[Field], axis: [f64; 6], ranges: [Option<f64>; 4]) -> BSplineSurface {
        let model = Model {
            version: 400,
            units_mm: 1.0,
            text: true,
            records: vec![],
            entities: None,
        };
        let t = |s: &str| Field::Type(s.into());
        let mut sat = vec![t("rotsur")];
        sat.extend_from_slice(profile);
        sat.extend([t("I"), t("I")]);
        sat.extend(axis.map(Field::Float));
        for r in ranges {
            match r {
                Some(x) => sat.extend([t("F"), Field::Float(x)]),
                None => sat.push(t("I")),
            }
        }
        let fields = vec![Field::List(Rc::new(sat.clone()))];
        Brep::new(&model).rot_surface(&sat, &fields).unwrap()
    }

    /// An `ellipse` profile: centre, normal, major axis, ratio.
    fn ellipse_profile(c: Vec3, normal: Vec3, major: Vec3, ratio: f64) -> Vec<Field> {
        let mut v = vec![Field::Type("ellipse".into())];
        v.extend([c, normal, major].concat().into_iter().map(Field::Float));
        v.push(Field::Float(ratio));
        v
    }

    /// A profile that ends on the axis (a sphere's half circle from pole
    /// to pole, a hemisphere's quarter) leaves a row of control points on
    /// the axis; their weights are the turn's arc weights times the
    /// profile's, as on every other row. With weight 1 all along the turn
    /// the pole's pull changed with the angle and the surface left the
    /// sphere by up to 7.7e-4 of its radius.
    #[test]
    fn revolution_through_the_axis_is_exact() {
        // how far the surface strays from the sphere round c of radius r
        let off = |srf: &BSplineSurface, c: Vec3, r: f64| {
            let mut worst: f64 = 0.0;
            for i in 0..=100 {
                for j in 0..=100 {
                    let u = srf.u0 + (srf.u1 - srf.u0) * i as f64 / 100.0;
                    let v = srf.v0 + (srf.v1 - srf.v0) * j as f64 / 100.0;
                    worst = worst.max((length(super::sub(srf.eval(u, v), c)) - r).abs());
                }
            }
            worst
        };
        let half = FRAC_PI_2;
        let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let prof = ellipse_profile([0.0; 3], [0.0, 1.0, 0.0], [0.01, 0.0, 0.0], 1.0);
        let sphere = rotsur(&prof, z, [Some(-half), Some(half), None, None]);
        assert!(off(&sphere, [0.0; 3], 0.01) < 1e-15);
        let dome = rotsur(&prof, z, [Some(0.0), Some(half), Some(0.3), Some(2.0)]);
        assert!(off(&dome, [0.0; 3], 0.01) < 1e-15);
        // about a skew axis, its centre on the axis away from the root
        let (o, d) = ([0.1, 0.2, 0.3], normalize([1.0, 2.0, 3.0]));
        let c = add(o, mul(d, 0.05));
        let major = mul(normalize(cross(d, [1.0, 0.0, 0.0])), 0.02);
        let prof = ellipse_profile(c, normalize(cross(d, major)), major, 1.0);
        let axis = [o, d].concat().try_into().unwrap();
        let sphere = rotsur(&prof, axis, [Some(-half), Some(half), None, None]);
        assert!(off(&sphere, c, 0.02) < 1e-15);
    }

    /// Of two candidates that pass through the points to within `fits`,
    /// the first is taken, though the second passes closer.
    #[test]
    fn first_spline_that_fits_is_taken() {
        let patch = |z: f64| {
            BSplineSurface::new(
                1,
                1,
                vec![0.0, 0.0, 1.0, 1.0],
                vec![0.0, 0.0, 1.0, 1.0],
                vec![
                    vec![[0.0, 0.0, z], [0.0, 1.0, z]],
                    vec![[1.0, 0.0, z], [1.0, 1.0, z]],
                ],
                None,
            )
        };
        let pts = [[0.2, 0.3, 1e-9], [0.7, 0.6, 1e-9], [0.5, 0.9, 1e-9]];
        let cands = [patch(0.0), patch(1e-9)];
        let (s, e) = best_spline(&cands, &pts, 1e-7);
        let z = s.unwrap().eval(0.5, 0.5)[2];
        assert!(z == 0.0 && (e - 1e-9).abs() < 1e-12, "{z} {e}");
        // where none fits that well, the closest
        let (s, e) = best_spline(&cands, &pts, 1e-10);
        let z = s.unwrap().eval(0.5, 0.5)[2];
        assert!((z - 1e-9).abs() < 1e-20 && e < 1e-11, "{z} {e}");
    }

    /// A thin tube far from its axis, its profile circle tilted out of
    /// the plane through the axis (as real tube handles are; swept round,
    /// the tilted circle makes a flattened tube): from the grid's start
    /// point nearest a point the inverse could end on the tube's far side,
    /// a nearest point of its own 3 mm off. The start is now at the
    /// point's angle. From the grid (as dense along the turn as along the
    /// profile, capped at 150 starts) it missed 68 to 418 of these 4,000
    /// points on tubes 33 to 1,000 times thinner than their ring.
    #[test]
    fn revolution_inverse_finds_a_thin_tubes_near_side() {
        let tilt = normalize([0.7, 0.5, 0.5]);
        let major = mul(normalize(cross(tilt, [0.0, 0.0, 1.0])), 0.003);
        let minor = cross(tilt, major);
        for big in [0.1, 0.32, 1.0, 3.0] {
            let prof = ellipse_profile([big, 0.0, 0.0], tilt, major, 1.0);
            let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
            let srf = Spline::new(rotsur(&prof, z, [None, None, Some(0.0), Some(3.9)]));
            let mut misses = 0;
            for k in 0..4000 {
                let tt = (k % 40) as f64 * TAU / 40.0 + 0.013;
                let a = (k / 40) as f64 * TAU / 100.0 + 0.007;
                let p = add(
                    [big, 0.0, 0.0],
                    add(mul(major, tt.cos()), mul(minor, tt.sin())),
                );
                let (s, c) = a.sin_cos();
                let p = [p[0] * c - p[1] * s, p[0] * s + p[1] * c, p[2]];
                let [u, v] = srf.inverse(p);
                misses += usize::from(length(super::sub(srf.eval(u, v), p)) > 1e-8);
            }
            assert_eq!(misses, 0, "ring {big}");
        }
    }

    /// A profile that comes back close to itself: a flat ellipse (10 mm
    /// by 0.1 mm and by 10 um, tilted out of the meridian plane) turned
    /// about an axis 50 mm off. The profile sample nearest a point in its
    /// meridian can lie on the ellipse's other face, a nearest point of
    /// its own a thickness away; the inverse then starts again from the
    /// next nearest samples. Without that, 700 and 1,900 of 4,000 points
    /// ended on the other face.
    #[test]
    fn revolution_inverse_of_a_flat_profile_restarts() {
        let tilt = normalize([0.7, 0.5, 0.5]);
        let major = mul(normalize(cross(tilt, [0.0, 0.0, 1.0])), 0.01);
        for ratio in [1e-2, 1e-3] {
            let minor = mul(cross(tilt, normalize(major)), 0.01 * ratio);
            let prof = ellipse_profile([0.05, 0.0, 0.0], tilt, major, ratio);
            let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
            let srf = Spline::new(rotsur(&prof, z, [None, None, Some(0.0), Some(3.9)]));
            let mut misses = 0;
            for k in 0..4000 {
                let tt = (k % 80) as f64 * TAU / 80.0 + 0.013;
                let a = (k / 80) as f64 * 3.8 / 50.0 + 0.007;
                let p = add(
                    [0.05, 0.0, 0.0],
                    add(mul(major, tt.cos()), mul(minor, tt.sin())),
                );
                let (s, c) = a.sin_cos();
                let p = [p[0] * c - p[1] * s, p[0] * s + p[1] * c, p[2]];
                let [u, v] = srf.inverse(p);
                misses += usize::from(length(super::sub(srf.eval(u, v), p)) > 1e-8);
            }
            assert_eq!(misses, 0, "ratio {ratio}");
        }
    }

    /// A band of a tube thinner than ten tolerances (0.8 mm across at
    /// 0.1 mm) on a ring 750 times its radius, its profile tilted, between
    /// two profile circles: a boundary point mapped to the tube's far side
    /// passes the surface's fit, which allows ten tolerances. From the
    /// grid's starts one did, and the face came out as 6 triangles
    /// (triangulated with a fallback). All of it, on the tube.
    #[test]
    fn revolution_band_of_a_thin_tube_far_from_its_axis() {
        let (big, r, start, end) = (0.3, 0.0004, 0.1, 0.3);
        let tilt = normalize([0.7, 0.5, 0.5]);
        let major = mul(normalize(cross(tilt, [0.0, 0.0, 1.0])), r);
        let minor = cross(tilt, major);
        let prof = ellipse_profile([big, 0.0, 0.0], tilt, major, 1.0);
        let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let srf = rotsur(&prof, z, [None, None, Some(0.0), Some(end)]);
        let turn = |p: Vec3, a: f64| {
            let (s, c) = a.sin_cos();
            [p[0] * c - p[1] * s, p[0] * s + p[1] * c, p[2]]
        };
        // the edges start 0.4 round from the profile's start (a boundary
        // point there, at 0.1, was one the inverse missed)
        let from = add(mul(major, 0.4f64.cos()), mul(minor, 0.4f64.sin()));
        let circle = |index: usize, a: f64| {
            let (c, n, m) = (turn([big, 0.0, 0.0], a), turn(tilt, a), turn(from, a));
            let p = add(c, m);
            Rc::new(Edge {
                index,
                start: p,
                end: p,
                t0: 0.0,
                t1: TAU,
                curve: Some(Curve::ellipse(c, n, m, 1.0)),
                reversed: false,
                curve_lost: false,
            })
        };
        let (first, last) = (circle(0, start), circle(1, end));
        // the circles' normals point along the turn: the face runs from
        // the first forwards
        let body = Body {
            faces: vec![Face {
                surface: Some(SurfaceDef::SplineChoice(vec![srf])),
                surface_type: "spline-surface".into(),
                reversed: false,
                surface_reversed: false,
                loops: vec![vec![(first, false)], vec![(last, true)]],
            }],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.body(&body);
        let notes = (
            tess.approximated_faces,
            tess.degraded_faces,
            tess.capped_faces,
        );
        assert_eq!(notes, (0, 0, 0));
        // every point inside the band's turn (a tilted circle spans r / big
        // either way)
        for p in tris.iter().flatten() {
            let a = p[1].atan2(p[0]);
            assert!(
                (start - r / big..=end + r / big).contains(&a),
                "{p:?} at {a}"
            );
        }
        // and each triangle within the tolerance (and a little: a side's
        // midpoint is held to it, the triangle's inside is not) of the tube
        let at = |t: f64| {
            let q = add(
                [big, 0.0, 0.0],
                add(mul(major, t.cos()), mul(minor, t.sin())),
            );
            (q[0].hypot(q[1]), q[2])
        };
        let profile: Vec<(f64, f64)> = (0..2000).map(|i| at(TAU * i as f64 / 2000.0)).collect();
        for [a, b, c] in &tris {
            let m = mul(add(add(*a, *b), *c), 1.0 / 3.0);
            let (rho, z) = (m[0].hypot(m[1]), m[2]);
            let off = profile
                .iter()
                .map(|q| (q.0 - rho).hypot(q.1 - z))
                .fold(f64::INFINITY, f64::min);
            assert!(off < 1.5e-4, "{m:?} {off}");
        }
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
            .sum();
        // Pappus: the turn times the profile's moment about the axis
        let k = 20_000;
        let want: f64 = (0..k)
            .map(|i| {
                let (a, b) = (
                    at(TAU * i as f64 / k as f64),
                    at(TAU * (i + 1) as f64 / k as f64),
                );
                (a.0 + b.0) / 2.0 * (b.0 - a.0).hypot(b.1 - a.1)
            })
            .sum::<f64>()
            * (end - start);
        // (its circles are octagons: 2.6 % short of the tube's round)
        assert!(
            (area - want).abs() < 0.04 * want,
            "area {area}, want {want}"
        );
    }

    /// A quarter of a tube's turn round an axis (a pipe elbow, R 0.04, r
    /// 0.005) on a surface of revolution, between its two profile circles:
    /// all of it, on the torus, from a grid along the turn and round the
    /// tube as a torus face's. The surface is the whole turn even where
    /// its range is a quarter: only a closed surface starts from the grid.
    #[test]
    fn revolution_elbow_is_a_grid() {
        let model = Model {
            version: 400,
            units_mm: 1.0,
            text: true,
            records: vec![],
            entities: None,
        };
        let (t, n) = (|s: &str| Field::Type(s.into()), Field::Float);
        let mut sat = vec![t("rotsur"), t("ellipse")];
        sat.extend([0.04, 0.0, 0.0, 0.0, 1.0, 0.0, 0.005, 0.0, 0.0, 1.0].map(n));
        sat.extend([t("I"), t("I")]);
        sat.extend([0.0, 0.0, 0.0, 0.0, 0.0, 1.0].map(n));
        for x in [0.0, TAU, 0.0, FRAC_PI_2] {
            sat.extend([t("F"), n(x)]);
        }
        let fields = vec![Field::List(Rc::new(sat.clone()))];
        let srf = Brep::new(&model).rot_surface(&sat, &fields).unwrap();
        let circle = |index: usize, center: Vec3, normal: Vec3, major: Vec3| {
            let p = add(center, major);
            Rc::new(Edge {
                index,
                start: p,
                end: p,
                t0: 0.0,
                t1: TAU,
                curve: Some(Curve::ellipse(center, normal, major, 1.0)),
                reversed: false,
                curve_lost: false,
            })
        };
        let first = circle(0, [0.04, 0.0, 0.0], [0.0, 1.0, 0.0], [0.005, 0.0, 0.0]);
        let last = circle(1, [0.0, 0.04, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.005, 0.0]);
        let body = Body {
            faces: vec![Face {
                surface: Some(SurfaceDef::SplineChoice(vec![srf])),
                surface_type: "spline-surface".into(),
                reversed: false,
                surface_reversed: false,
                loops: vec![vec![(first, false)], vec![(last, true)]],
            }],
            transform: None,
        };
        let mut tess = Tessellator::new(1e-4);
        let tris = tess.body(&body);
        let notes = (
            tess.approximated_faces,
            tess.degraded_faces,
            tess.capped_faces,
        );
        assert_eq!(notes, (0, 0, 0));
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
            .sum();
        let want = TAU * 0.005 * 0.04 * FRAC_PI_2;
        assert!(
            (area - want).abs() < 0.01 * want,
            "area {area}, want {want}"
        );
        for p in tris.iter().flatten() {
            let off = (p[0].hypot(p[1]) - 0.04).hypot(p[2]) - 0.005;
            assert!(off.abs() < 1e-9 && p[0] > -1e-12 && p[1] > -1e-12, "{p:?}");
        }
        // and as many triangles as the same face on a torus (992; from its
        // ear-clipped boundary 2,164, on arcs of quarter turns 1,058)
        let mut body = body;
        let torus = Torus::new([0.0; 3], [0.0, 0.0, 1.0], 0.04, 0.005, [1.0, 0.0, 0.0]);
        body.faces[0].surface = Some(SurfaceDef::Analytic(Surface::Torus(torus)));
        let on_torus = Tessellator::new(1e-4).body(&body).len();
        assert!(
            tris.len() * 100 <= on_torus * 102,
            "{} triangles, {on_torus} on a torus",
            tris.len()
        );
    }

    /// A band round a surface of revolution between two circles about its
    /// axis (a rounded edge), the circles tilted so their points lie up to
    /// 1e-8 off their parameter lines, a ten-thousandth of the tolerance:
    /// on the line as the grid start measures it, as on the same torus.
    /// The grid measured that in the surface's own parameters, which on a
    /// surface of revolution are angles: on a 5 mm tube 1e-8 is 2e-6 of
    /// the profile's turn, 20 times the thousandth of the tolerance it
    /// allowed, and the band started from its boundary.
    #[test]
    fn revolution_band_a_hair_off_its_parameter_lines_is_a_grid() {
        let (big, r) = (0.04, 0.005);
        let prof = ellipse_profile([big, 0.0, 0.0], [0.0, 1.0, 0.0], [r, 0.0, 0.0], 1.0);
        let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let srf = rotsur(&prof, z, [None, None, Some(0.0), Some(TAU)]);
        let torus = Torus::new([0.0; 3], [0.0, 0.0, 1.0], big, r, [1.0, 0.0, 0.0]);
        // the ring circle at the profile's angle v, tilted to lie up to
        // `off` above and below it
        let circle = |index: usize, v: f64, off: f64| {
            let (rho, h) = (big + r * v.cos(), -r * v.sin());
            let a = off / rho;
            let start = [rho, 0.0, h];
            Rc::new(Edge {
                index,
                start,
                end: start,
                t0: 0.0,
                t1: TAU,
                curve: Some(Curve::ellipse(
                    [0.0, 0.0, h],
                    [0.0, -a.sin(), a.cos()],
                    [rho, 0.0, 0.0],
                    1.0,
                )),
                reversed: false,
                curve_lost: false,
            })
        };
        let want = TAU * r * (big + 2.0 * r * 0.5f64.sin());
        let band = |surface: SurfaceDef, off: f64| {
            let (low, high) = (circle(0, -0.5, off), circle(1, 0.5, off));
            for (a, b) in [(false, true), (true, false)] {
                let body = Body {
                    faces: vec![Face {
                        surface: Some(surface.clone()),
                        surface_type: "spline-surface".into(),
                        reversed: false,
                        surface_reversed: false,
                        loops: vec![vec![(low.clone(), a)], vec![(high.clone(), b)]],
                    }],
                    transform: None,
                };
                let tris = Tessellator::new(1e-4).body(&body);
                let area: f64 = tris
                    .iter()
                    .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
                    .sum();
                if (area - want).abs() < 0.01 * want {
                    return tris.len();
                }
            }
            panic!("no orientation gives the band");
        };
        let rev = SurfaceDef::SplineChoice(vec![srf]);
        let torus = SurfaceDef::Analytic(Surface::Torus(torus));
        let on_torus = band(torus.clone(), 1e-8);
        assert_eq!(on_torus, band(torus, 0.0));
        // (from its boundary about three times as many; the same grid
        // start, refinement splits a few more of its cells than on the
        // torus: 400 against 384 at the band's 0.126 mm)
        let tris = band(rev, 1e-8);
        assert!(
            tris * 100 <= on_torus * 105,
            "{tris} triangles, {on_torus} on the torus"
        );
    }

    /// A patch of a line turned about an axis (a cylinder wall), bounded
    /// by two arcs about the axis at the line's parameters -0.5 and 0.5
    /// and two of the line's turned copies: the grid's cells are measured
    /// at the profile's equators only where it has a period (with none,
    /// the equators from -0.5 / 0 to 0.5 / 0 ran over every 64-bit
    /// integer).
    #[test]
    fn revolution_patch_on_a_line_across_its_zero_is_a_grid() {
        let mut line = vec![Field::Type("straight".into())];
        line.extend([0.03, 0.0, 0.0, 0.0, 0.0, 0.01].map(Field::Float));
        let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let srf = rotsur(&line, z, [Some(-1.0), Some(1.0), Some(0.0), Some(TAU)]);
        let (a0, a1) = (0.2, 1.4);
        let at = |a: f64, h: f64| [0.03 * a.cos(), 0.03 * a.sin(), h];
        let arc = |index: usize, h: f64| {
            Rc::new(Edge {
                index,
                start: at(a0, h),
                end: at(a1, h),
                t0: a0,
                t1: a1,
                curve: Some(Curve::ellipse(
                    [0.0, 0.0, h],
                    [0.0, 0.0, 1.0],
                    [0.03, 0.0, 0.0],
                    1.0,
                )),
                reversed: false,
                curve_lost: false,
            })
        };
        let ruling = |index: usize, a: f64| {
            let (p, q) = (at(a, -0.005), at(a, 0.005));
            Rc::new(Edge {
                index,
                start: p,
                end: q,
                t0: 0.0,
                t1: 0.01,
                curve: Some(Curve::straight(p, [0.0, 0.0, 1.0])),
                reversed: false,
                curve_lost: false,
            })
        };
        let (low, high, left, right) =
            (arc(0, -0.005), arc(1, 0.005), ruling(2, a0), ruling(3, a1));
        let want = 0.03 * (a1 - a0) * 0.01;
        let mut found = vec![];
        for turned in [false, true] {
            let mut lp = vec![
                (low.clone(), false),
                (right.clone(), false),
                (high.clone(), true),
                (left.clone(), true),
            ];
            if turned {
                lp.reverse();
                for e in &mut lp {
                    e.1 = !e.1;
                }
            }
            let body = Body {
                faces: vec![Face {
                    surface: Some(SurfaceDef::SplineChoice(vec![srf.clone()])),
                    surface_type: "spline-surface".into(),
                    reversed: false,
                    surface_reversed: false,
                    loops: vec![lp],
                }],
                transform: None,
            };
            let tris = Tessellator::new(1e-4).body(&body);
            let area: f64 = tris
                .iter()
                .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
                .sum();
            found.push((area, tris.len()));
        }
        let (area, n) = found
            .into_iter()
            .find(|(area, _)| (area - want).abs() < 0.01 * want)
            .unwrap();
        assert!(n <= 4 * 64, "{n} triangles, area {area}");
    }

    /// The point of a tube R 0.032, r 0.003 about z at angle `phi`, `th`
    /// round the tube (0 outside, the seam of both surfaces below).
    fn tube_point(phi: f64, th: f64) -> Vec3 {
        let rho = 0.032 + 0.003 * th.cos();
        [rho * phi.cos(), rho * phi.sin(), -0.003 * th.sin()]
    }

    /// A tube edge along `curve` from `t0` to `t1`.
    fn tube_edge(index: usize, curve: Curve, t0: f64, t1: f64) -> Rc<Edge> {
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

    /// A curve on the tube through `(phi, th)` at `s` in 0..1 (a degree 1
    /// spline through 720 points), as edge `index`.
    fn tube_curve(index: usize, at: impl Fn(f64) -> (f64, f64)) -> Rc<Edge> {
        let m = 720;
        let ss: Vec<f64> = (0..=m).map(|k| k as f64 / m as f64).collect();
        let pts = ss
            .iter()
            .map(|&s| {
                let (phi, th) = at(s);
                tube_point(phi, th)
            })
            .collect();
        let mut knots = vec![0.0];
        knots.extend(ss.iter().copied());
        knots.push(1.0);
        tube_edge(
            index,
            Curve::Spline(BSplineCurve::new(1, knots, pts, None)),
            0.0,
            1.0,
        )
    }

    /// A handle's bent tube from its profile circle at angle 0 along the
    /// ring to a cut across the tube at `phi = pc + amp cos th`, its loop:
    /// the seam, the cut, the seam back, the circle.
    fn cut_tube_face(pc: f64, amp: f64) -> Vec<(usize, f64, f64, f64)> {
        let circle = Curve::ellipse([0.032, 0.0, 0.0], [0.0, 1.0, 0.0], [0.003, 0.0, 0.0], 1.0);
        let seam = Curve::ellipse([0.0; 3], [0.0, 0.0, 1.0], [0.035, 0.0, 0.0], 1.0);
        let seam = tube_edge(1, seam, 0.0, pc + amp);
        let loop_ = vec![
            (seam.clone(), false),
            (
                tube_curve(2, |s| (pc + amp * (TAU * s).cos(), TAU * s)),
                false,
            ),
            (seam, true),
            (tube_edge(0, circle, 0.0, TAU), true),
        ];
        let want = 0.003 * (TAU * 0.032 * pc + amp * 0.003 * std::f64::consts::PI);
        tube_face(loop_, 0.0, pc + amp, want)
    }

    /// The face of `loop_` (or of the loop the other way round) on the
    /// tube R 0.032, r 0.003 about z, outside, as an analytic torus and as
    /// a surface of revolution turned from `phi0` to `phi1`: for each,
    /// triangles, area against `want` (within 5 %: the others are the
    /// tube outside the face), the most a triangle's side (at its
    /// midpoint) and its centre lie off the tube.
    fn tube_face(loop_: Loop, phi0: f64, phi1: f64, want: f64) -> Vec<(usize, f64, f64, f64)> {
        let off = |p: Vec3| ((p[0].hypot(p[1]) - 0.032).hypot(p[2]) - 0.003).abs();
        let prof = ellipse_profile([0.032, 0.0, 0.0], [0.0, 1.0, 0.0], [0.003, 0.0, 0.0], 1.0);
        let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let rev = rotsur(&prof, z, [None, None, Some(phi0), Some(phi1)]);
        let torus = Torus::new([0.0; 3], [0.0, 0.0, 1.0], 0.032, 0.003, [1.0, 0.0, 0.0]);
        let back: Loop = loop_.iter().rev().map(|(e, r)| (e.clone(), !r)).collect();
        let mut out = vec![];
        for surface in [
            SurfaceDef::Analytic(Surface::Torus(torus)),
            SurfaceDef::SplineChoice(vec![rev]),
        ] {
            let ways = [loop_.clone(), back.clone()];
            // the face on the tube's outside: of the ways round and senses
            // that give its area with the normals out, the one whose loop
            // runs as its sense says (the others are filled from their
            // ear-clipped boundary, whatever their shape): the fewest
            // triangles
            let ways = ways
                .into_iter()
                .flat_map(|lp| [(lp.clone(), false), (lp, true)]);
            let found = ways.into_iter().filter_map(|(lp, reversed)| {
                let body = Body {
                    faces: vec![Face {
                        surface: Some(surface.clone()),
                        surface_type: "test".into(),
                        reversed,
                        surface_reversed: false,
                        loops: vec![lp],
                    }],
                    transform: None,
                };
                let mut tess = Tessellator::new(1e-4);
                let tris = tess.body(&body);
                let notes = (
                    tess.approximated_faces,
                    tess.degraded_faces,
                    tess.capped_faces,
                );
                let area: f64 = tris
                    .iter()
                    .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
                    .sum();
                // the triangles' normals point away from the tube's centre
                let out = tris.iter().all(|[a, b, c]| {
                    let m = mul(add(add(*a, *b), *c), 1.0 / 3.0);
                    let phi = m[1].atan2(m[0]);
                    let axis = [0.032 * phi.cos(), 0.032 * phi.sin(), 0.0];
                    let n = cross(super::sub(*b, *a), super::sub(*c, *a));
                    dot(n, super::sub(m, axis)) > 0.0
                });
                (out && (area - want).abs() < 0.05 * want).then(|| {
                    assert_eq!(notes, (0, 0, 0));
                    let mid = |p: Vec3, q: Vec3| mul(add(p, q), 0.5);
                    let side = tris
                        .iter()
                        .flat_map(|[a, b, c]| {
                            [off(mid(*a, *b)), off(mid(*b, *c)), off(mid(*c, *a))]
                        })
                        .fold(0.0, f64::max);
                    let centre = tris
                        .iter()
                        .map(|[a, b, c]| off(mul(add(add(*a, *b), *c), 1.0 / 3.0)))
                        .fold(0.0, f64::max);
                    (tris.len(), area / want, side, centre)
                })
            });
            out.push(
                found
                    .min_by_key(|f| f.0)
                    .expect("no way round gives the face"),
            );
        }
        out
    }

    /// A tube face whose far end is a cut across the tube, not a parameter
    /// line (a handle's bend ending where the straight part begins),
    /// starts from a grid up to the last line before the cut, with a
    /// ladder to the cut's points, on a torus and on a surface of
    /// revolution alike. From its ear-clipped boundary it took about
    /// 2,000 triangles, four times the 512 the same face ending on a
    /// parameter line takes; the tolerance (0.1 mm) holds at the sides'
    /// midpoints either way.
    #[test]
    fn tube_face_ending_in_a_cut_is_a_grid() {
        let straight = cut_tube_face(1.5, 0.0);
        for (pc, amp) in [(1.5, 0.05), (1.5, -0.05), (1.5, 0.01)] {
            for (k, (tris, area, side, centre)) in cut_tube_face(pc, amp).into_iter().enumerate() {
                let (plain, ..) = straight[k];
                assert!(
                    tris * 100 <= plain * 110,
                    "cut {amp}, surface {k}: {tris} triangles, {plain} on a line"
                );
                assert!(side <= 1e-4 && centre <= 1.4e-4, "{side} {centre}");
                assert!(
                    area > 0.99 && area <= 1.001,
                    "cut {amp}, surface {k}: area {area}"
                );
            }
        }
    }

    /// A tube face between two ring circles whose one end is a parameter
    /// line and whose other is a cut at a slant: running across most of
    /// the face (a handle's bend cut off), or across a strip 1.5
    /// tolerances wide (an edge banding's rounded edge, mitred). From a
    /// grid, the first had a ladder of long slivers, the second triangles
    /// standing in the tolerance: both folded, their areas 31 and 22 %
    /// too large (from their boundary 0.2 and 1.7 %). A cut spreading
    /// over 0.97 of the grid's width (30 tolerances across) still folded
    /// a little, 1.2 % (0.6 % at 0.8; the grid keeps to cuts spreading
    /// at most half its width); from its boundary 0.9 % short.
    #[test]
    fn tube_face_cut_at_a_slant_keeps_its_area() {
        for (len, top, th1, lo, hi) in [
            (0.9, 0.038, 0.6, 0.99, 1.01),
            (1.5, 1.45, 0.05, 0.97, 1.03),
            (0.985, 0.5, 1.0, 0.98, 1.001),
            (0.9, 0.5, 1.0, 0.98, 1.001),
        ] {
            tube_face_cut_at_a_slant(len, top, th1, lo, hi);
        }
    }

    /// The face from the ring circle at the outside (`th` 0) from angle
    /// `-len` to 0, the profile circle at 0 to `th1`, the ring circle
    /// there back to `-top`, and a cut back to the start: its area over
    /// the tube's between `lo` and `hi`.
    fn tube_face_cut_at_a_slant(len: f64, top: f64, th1: f64, lo: f64, hi: f64) {
        let ring = |index: usize, th: f64, from: f64| {
            let c = Curve::ellipse(
                [0.0, 0.0, -0.003 * th.sin()],
                [0.0, 0.0, 1.0],
                [0.032 + 0.003 * th.cos(), 0.0, 0.0],
                1.0,
            );
            tube_edge(index, c, from, 0.0)
        };
        let circle = Curve::ellipse([0.032, 0.0, 0.0], [0.0, 1.0, 0.0], [0.003, 0.0, 0.0], 1.0);
        let loop_ = vec![
            (ring(0, 0.0, -len), false),
            (tube_edge(1, circle, 0.0, th1), false),
            (ring(2, th1, -top), true),
            (
                tube_curve(3, |s| (-top - (len - top) * s, th1 * (1.0 - s))),
                false,
            ),
        ];
        let n = 10_000;
        let want: f64 = (0..n)
            .map(|k| {
                let th = th1 * (k as f64 + 0.5) / n as f64;
                let width = len - (len - top) * th / th1;
                0.003 * (0.032 + 0.003 * th.cos()) * width * th1 / n as f64
            })
            .sum();
        for (tris, area, side, centre) in tube_face(loop_, -len, 0.0, want) {
            assert!((lo..=hi).contains(&area), "{tris} triangles, area {area}");
            assert!(side <= 1e-4 && centre <= 1.4e-4, "{side} {centre}");
        }
    }

    /// The area of the surface `at` maps the unit square onto, integrated
    /// on a 512 x 512 grid of it (two triangles a cell: short of the true
    /// area by about a millionth on the tube).
    fn patch_area(at: impl Fn(f64, f64) -> Vec3) -> f64 {
        let n = 512;
        let p: Vec<Vec<Vec3>> = (0..=n)
            .map(|i| {
                (0..=n)
                    .map(|j| at(i as f64 / n as f64, j as f64 / n as f64))
                    .collect()
            })
            .collect();
        let tri =
            |a: Vec3, b: Vec3, c: Vec3| length(cross(super::sub(b, a), super::sub(c, a))) / 2.0;
        let mut area = 0.0;
        for i in 0..n {
            for j in 0..n {
                area += tri(p[i][j], p[i + 1][j], p[i + 1][j + 1])
                    + tri(p[i][j], p[i + 1][j + 1], p[i][j + 1]);
            }
        }
        area
    }

    /// The triangles' area over the area of the surface they stand for.
    fn area_ratio(tris: &[[Vec3; 3]], surface: f64) -> f64 {
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(super::sub(*b, *a), super::sub(*c, *a))) / 2.0)
            .sum();
        area / surface
    }

    /// The strip of the tube R 0.032, r 0.003 between its ring circles at
    /// `th0` and `th1` round the tube, from ring angle 0 to `len`, as one
    /// face at 0.1 mm on the torus and on the surface of revolution: per
    /// surface the triangles' area over the strip's, the triangles, and
    /// the notes (approximated, degraded, capped). Of the ways round and
    /// senses, the one with its normals away from the tube's centre and
    /// the area nearest the strip's (the others are the rest of the tube).
    fn tube_strip(th0: f64, th1: f64, len: f64) -> Vec<(f64, usize, (usize, usize, usize))> {
        let ring = |index: usize, th: f64| {
            let c = Curve::ellipse(
                [0.0, 0.0, -0.003 * th.sin()],
                [0.0, 0.0, 1.0],
                [0.032 + 0.003 * th.cos(), 0.0, 0.0],
                1.0,
            );
            tube_edge(index, c, 0.0, len)
        };
        let profile = |index: usize, phi: f64| {
            let (c, s) = (phi.cos(), phi.sin());
            let circle = Curve::ellipse(
                [0.032 * c, 0.032 * s, 0.0],
                [-s, c, 0.0],
                [0.003 * c, 0.003 * s, 0.0],
                1.0,
            );
            tube_edge(index, circle, th0, th1)
        };
        let loop_: Loop = vec![
            (ring(0, th0), false),
            (profile(1, len), false),
            (ring(2, th1), true),
            (profile(3, 0.0), true),
        ];
        let back: Loop = loop_.iter().rev().map(|(e, r)| (e.clone(), !r)).collect();
        let want = patch_area(|s, t| tube_point(len * s, th0 + (th1 - th0) * t));
        let prof = ellipse_profile([0.032, 0.0, 0.0], [0.0, 1.0, 0.0], [0.003, 0.0, 0.0], 1.0);
        let z = [0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let rev = rotsur(&prof, z, [None, None, Some(0.0), Some(len)]);
        let torus = Torus::new([0.0; 3], [0.0, 0.0, 1.0], 0.032, 0.003, [1.0, 0.0, 0.0]);
        let mut out = vec![];
        for surface in [
            SurfaceDef::Analytic(Surface::Torus(torus)),
            SurfaceDef::SplineChoice(vec![rev]),
        ] {
            let mut found = vec![];
            for lp in [loop_.clone(), back.clone()] {
                for reversed in [false, true] {
                    let body = Body {
                        faces: vec![Face {
                            surface: Some(surface.clone()),
                            surface_type: "test".into(),
                            reversed,
                            surface_reversed: false,
                            loops: vec![lp.clone()],
                        }],
                        transform: None,
                    };
                    let mut tess = Tessellator::new(1e-4);
                    let tris = tess.body(&body);
                    let outward = tris.iter().all(|[a, b, c]| {
                        let m = mul(add(add(*a, *b), *c), 1.0 / 3.0);
                        let phi = m[1].atan2(m[0]);
                        let axis = [0.032 * phi.cos(), 0.032 * phi.sin(), 0.0];
                        let n = cross(super::sub(*b, *a), super::sub(*c, *a));
                        dot(n, super::sub(m, axis)) > 0.0
                    });
                    let notes = (
                        tess.approximated_faces,
                        tess.degraded_faces,
                        tess.capped_faces,
                    );
                    if outward && !tris.is_empty() {
                        found.push((area_ratio(&tris, want), tris.len(), notes));
                    }
                }
            }
            out.push(
                found
                    .into_iter()
                    .min_by(|a, b| a.0.ln().abs().total_cmp(&b.0.ln().abs()))
                    .expect("no way round gives the strip"),
            );
        }
        out
    }

    /// A strip along the tube narrower across than one step needs (an
    /// edge banding's rounded edge at a large body's tolerance): its two
    /// ring circles are joined directly. A row forced between them stood
    /// on the surface at the grid's columns, between the circles' points,
    /// while the circles' chords sag up to the tolerance there: triangles
    /// a tolerance high on a strip a fraction of that wide, folding. The
    /// area came out 31 times the strip's at 0.04 tolerances across, 1.9
    /// at one, 1.2 at three; now within a thousandth over it, from 0.04
    /// to 10 tolerances across, on the torus and the revolved tube alike.
    #[test]
    fn narrow_tube_strip_keeps_its_area() {
        for tols in [0.04, 0.5, 1.0, 1.5, 2.0, 3.0, 5.0, 10.0] {
            let width = tols * 1e-4 / 0.003;
            for th0 in [0.0, 0.7] {
                for (k, (ratio, tris, notes)) in
                    tube_strip(th0, th0 + width, 0.3).into_iter().enumerate()
                {
                    assert_eq!(notes, (0, 0, 0), "{tols} tolerances, surface {k}");
                    assert!(
                        (0.99..=1.001).contains(&ratio),
                        "{tols} tolerances across at {th0}, surface {k}: area {ratio} ({tris} triangles)"
                    );
                }
            }
        }
    }

    /// Old SAT edges have no parameters; for a spline edge they come from
    /// the nearest point (BricsCAD's sweeps in DWG R14 and 2000 lost their
    /// seam edge and were tessellated to the triangle limit).
    #[test]
    fn spline_param_is_the_nearest_point() {
        let bs = BSplineCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 10.0, 10.0, 10.0],
            vec![[0.0, 0.0, 0.0], [5.0, 5.0, 0.0], [10.0, 0.0, 0.0]],
            None,
        );
        let c = Curve::Spline(bs.clone());
        for t in [0.0, 2.5, 7.0, 10.0] {
            let found = c.param(bs.eval(t)).unwrap();
            assert!((found - t).abs() < 1e-6, "{t} -> {found}");
        }
    }

    /// ACIS 7.0 keeps only the knots of a `parcur` intcurve's 3D curve; it
    /// is the support surface along the 2D curve. The surface here is
    /// written inline, before the 2D curve, as BricsCAD's helix sweep does,
    /// and its data also parses as a 2D curve.
    #[test]
    fn parcur_without_3d_points_follows_its_surface() {
        let (t, n, i, e) = (
            |s: &str| Field::Type(s.into()),
            Field::Float,
            Field::Int,
            Field::Enum,
        );
        // bilinear patch: x = 10u, y = 20v, z = 5uv on [0,1] x [0,1]
        let mut flat = vec![t("parcur"), e(1), i(2), n(0.0), n(1.0), t("spline")];
        flat.extend([t("nubs"), i(1), i(1), e(0), e(0), e(0), e(0), i(2), i(2)]);
        flat.extend([n(0.0), i(1), n(1.0), i(1), n(0.0), i(1), n(1.0), i(1)]);
        for p in [
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [0.0, 20.0, 0.0],
            [10.0, 20.0, 5.0],
        ] {
            flat.extend(p.map(n));
        }
        // 2D curve from (0,0) to (1,1) over t in [0, 1]
        flat.extend([t("nubs"), i(1), e(0), i(2), n(0.0), i(1), n(1.0), i(1)]);
        flat.extend([n(0.0), n(0.0), n(1.0), n(1.0)]);
        let model = Model {
            version: 700,
            units_mm: 1.0,
            text: false,
            records: vec![],
            entities: None,
        };
        let Some(Curve::Spline(c)) = Brep::new(&model).parcur(&flat) else {
            panic!("no curve")
        };
        let p = c.eval(0.5);
        let want = [5.0, 10.0, 1.25];
        assert!(dist2(p, want) < 1e-12, "{p:?}");
        assert_eq!((c.t0, c.t1), (0.0, 1.0));
    }

    /// ACIS 7.0 SAB (BricsCAD's DWG 2007 and 2010): the transform record
    /// holds three rotation rows, the translation and the scale as typed
    /// fields after the same two-field prefix as in later versions, while
    /// the lump (which sets the prefix) has one more. Seen on BricsCAD's box
    /// at 60,50,50, which came out centred on the origin.
    #[test]
    fn acis7_binary_transform_is_read() {
        let rec = |index, kind: &str, fields| Record {
            index,
            kind: kind.into(),
            fields,
        };
        let (p, i) = (Field::Ptr, Field::Int);
        let model = Model {
            version: 700,
            units_mm: 1.0,
            text: false,
            records: vec![
                rec(0, "body", vec![p(-1), i(-1), p(-1), p(1), p(-1), p(2)]),
                rec(1, "lump", vec![p(-1), i(-1), p(-1), p(-1), p(-1), p(0)]),
                rec(
                    2,
                    "transform",
                    vec![
                        p(-1),
                        i(-1),
                        Field::Vec3([1.0, 0.0, 0.0]),
                        Field::Vec3([0.0, 1.0, 0.0]),
                        Field::Vec3([0.0, 0.0, 1.0]),
                        Field::Vec3([60.0, 50.0, 50.0]),
                        Field::Float(2.0),
                        Field::Bool(false),
                        Field::Bool(false),
                        Field::Bool(false),
                    ],
                ),
            ],
            entities: None,
        };
        let bodies = Brep::new(&model).bodies();
        assert_eq!(
            bodies[0].transform,
            Some((
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                [60.0, 50.0, 50.0],
                2.0
            ))
        );
    }

    /// Knot multiplicities asking for a 200 000 x 200 000 control net (960 GB
    /// before any point was read) in an 854-byte SAT: rejected, the face
    /// keeps its boundary.
    #[test]
    fn spline_net_larger_than_its_data_is_rejected() {
        let spline = "spline-surface $-1 forward { exactsur nubs 1 1 open open none none \
                      1 1 0 200000 0 200000 } I I I I #";
        let sat: String = SAT
            .lines()
            .map(|l| {
                if l.starts_with("plane-surface") {
                    spline
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let model = parse(&AcisData::Sat(sat)).unwrap();
        let bodies = Brep::new(&model).bodies();
        assert_eq!(bodies.len(), 1);
        Tessellator::new(1e-4).body(&bodies[0]);
        // a knot vector longer than the data is refused before it is built
        let t = [
            Field::Int(0),
            Field::Int(999_999),
            Field::Int(1),
            Field::Int(999_999),
        ];
        let mut c = Cursor { t: &t, i: 0 };
        assert!(c.knots(2).is_err());
    }

    #[test]
    fn sat_region() {
        let model = parse(&AcisData::Sat(SAT.into())).unwrap();
        let bodies = Brep::new(&model).bodies();
        assert_eq!(bodies.len(), 1);
        let face = &bodies[0].faces[0];
        assert!(matches!(
            face.surface,
            Some(SurfaceDef::Analytic(Surface::Plane(_)))
        ));
        assert_eq!(face.loops[0].len(), 3);
        let tris = Tessellator::new(1e-4).body(&bodies[0]);
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(sub(*b, *a), sub(*c, *a))) / 2.0)
            .sum();
        assert!((area - 2.0).abs() < 1e-12);
    }

    /// The same REGION in ACIS 1.x SAT (as in R13/R14 DWGs): no product and
    /// tolerance lines, senses as 0/1, no reverse_v on the plane.
    const SAT_1X: &str = "106 0 1 0
body $-1 $1 $-1 $-1 #
lump $-1 $-1 $2 $0 #
shell $-1 $-1 $-1 $3 $1 #
face $-1 $-1 $4 $2 $-1 $5 forward single #
loop $-1 $-1 $6 $3 #
plane-surface $-1 0 0 0 0 0 1 1 0 0 I I I I #
coedge $-1 $7 $8 $-1 $9 0 $4 $-1 #
coedge $-1 $8 $6 $-1 $10 0 $4 $-1 #
coedge $-1 $6 $7 $-1 $11 0 $4 $-1 #
edge $-1 $12 $13 $6 $15 0 #
edge $-1 $13 $14 $7 $16 0 #
edge $-1 $14 $12 $8 $17 0 #
vertex $-1 $9 $18 #
vertex $-1 $10 $19 #
vertex $-1 $11 $20 #
straight-curve $-1 0 0 0 1 0 0 I I #
straight-curve $-1 2 0 0 -0.70710678118654746 0.70710678118654746 0 I I #
straight-curve $-1 0 2 0 0 -1 0 I I #
point $-1 0 0 0 #
point $-1 2 0 0 #
point $-1 0 2 0 #
End-of-ACIS-data
";

    #[test]
    fn sat_region_acis_1x() {
        let model = parse(&AcisData::Sat(SAT_1X.into())).unwrap();
        let bodies = Brep::new(&model).bodies();
        assert_eq!(bodies.len(), 1);
        let face = &bodies[0].faces[0];
        assert_eq!(face.loops[0].len(), 3);
        let tris = Tessellator::new(1e-4).body(&bodies[0]);
        let area: f64 = tris
            .iter()
            .map(|[a, b, c]| length(cross(sub(*b, *a), sub(*c, *a))) / 2.0)
            .sum();
        assert!((area - 2.0).abs() < 1e-12);
    }

    /// ACIS 1.x to 7 SAT (R14 and 2000 DWGs) has no edge parameters. A
    /// closed edge has the same vertex at both ends, so projecting them gave
    /// an empty range: the hole a cylinder leaves in another, bounded by one
    /// closed intcurve each, was dropped (`trim_cylinder_hole`). A 2 x 2
    /// square bounded by one closed spline edge, run forwards and, by a
    /// reversed edge on a reversed coedge, backwards twice.
    #[test]
    fn old_sat_spline_edge_keeps_its_curve() {
        for (edge_sense, coedge_sense) in [(0, 0), (1, 1)] {
            let sat = format!(
                "106 0 1 0
body $-1 $1 $-1 $-1 #
lump $-1 $-1 $2 $0 #
shell $-1 $-1 $-1 $3 $1 #
face $-1 $-1 $4 $2 $-1 $5 forward single #
loop $-1 $-1 $6 $3 #
plane-surface $-1 0 0 0 0 0 1 1 0 0 I I I I #
coedge $-1 $6 $6 $-1 $7 {coedge_sense} $4 $-1 #
edge $-1 $8 $8 $6 $10 {edge_sense} #
vertex $-1 $7 $9 #
point $-1 0 0 0 #
intcurve-curve $-1 0 {{exactcur nubs 1 open 5 0 1 1 1 2 1 3 1 4 1 \
0 0 0 2 0 0 2 2 0 0 2 0 0 0 0 0 nullbs nullbs }} I I #
End-of-ACIS-data
"
            );
            let model = parse(&AcisData::Sat(sat)).unwrap();
            let bodies = Brep::new(&model).bodies();
            let edge = &bodies[0].faces[0].loops[0][0].0;
            assert!(matches!(edge.curve, Some(Curve::Spline(_))));
            let tris = Tessellator::new(1e-4).body(&bodies[0]);
            let normal = tris.iter().fold(ZERO, |n, [a, b, c]| {
                add(n, mul(cross(sub(*b, *a), sub(*c, *a)), 0.5))
            });
            assert!((normal[2] - 4.0).abs() < 1e-9, "{edge_sense}: {normal:?}");
        }
    }

    /// The REGION's hypotenuse as a `par_int_cur`: a 2D curve on the plane
    /// z = 0, its 3D curve reduced to its knots (as the ODA ACIS builder
    /// writes them). A parabola from (2, 0) to (0, 2) bulging out to
    /// (1.25, 1.25) at its middle. It was drawn straight, without a note.
    /// With the plane's u direction turned round the 2D curve would run
    /// from (-2, 0) to (0, -2), off the edge's vertices: not used.
    fn par_int_cur_region(udir: &str) -> String {
        SAT.replace(
            "edge $-1 $13 $14 $7 $16 forward #",
            "edge $-1 $13 0 $14 1 $7 $16 forward #",
        )
        .replace(
            "straight-curve $-1 2 0 0 -0.70710678118654746 0.70710678118654746 0 I I #",
            &format!(
                "intcurve-curve $-1 forward {{ par_int_cur 21500 1 2 0 1 1e-06 0 \
                 plane 0 0 0 0 0 1 {udir} forward_v I I I I null_surface \
                 nubs 2 open 2 0 2 1 2 2 0 1.5 1.5 0 2 nullbs 0 0 0 0 }} I I #"
            ),
        )
    }

    #[test]
    fn par_int_cur_edge_follows_its_surface() {
        let model = parse(&AcisData::Sat(par_int_cur_region("1 0 0"))).unwrap();
        let bodies = Brep::new(&model).bodies();
        let edge = &bodies[0].faces[0].loops[0][1].0;
        assert_eq!((edge.start, edge.end), ([2.0, 0.0, 0.0], [0.0, 2.0, 0.0]));
        assert!(!edge.curve_lost);
        let Some(curve) = &edge.curve else {
            panic!("no curve")
        };
        let mid = curve.eval(0.5);
        assert!(dist2(mid, [1.25, 1.25, 0.0]) < 1e-12, "{mid:?}");
        let mut tess = Tessellator::new(1e-4);
        tess.body(&bodies[0]);
        assert_eq!(tess.lost_curve_faces, 0);

        let model = parse(&AcisData::Sat(par_int_cur_region("-1 0 0"))).unwrap();
        let bodies = Brep::new(&model).bodies();
        let edge = &bodies[0].faces[0].loops[0][1].0;
        assert!(edge.curve.is_none() && edge.curve_lost);
    }

    /// A `par_int_cur` whose header is garbage: a knot count of 1e30 (the
    /// fit tolerance's slot after it overflowed: a panic in a debug build,
    /// in a release build the count itself read as the tolerance), or a
    /// tolerance that is infinite (every curve fitted, the one whose plane
    /// is turned round too). The edge gets no curve. A negative tolerance
    /// counts as 0 (a curve fits to 1e-5 of its size): kept.
    #[test]
    fn par_int_cur_with_a_garbage_header_gives_no_curve() {
        for (udir, from, to, kept) in [
            ("1 0 0", "1 2 0 1 1e-06 0", "1 1e30 0 1 1e-06 0", false),
            ("-1 0 0", "1 2 0 1 1e-06 0", "1 2 0 1 1e400 0", false),
            ("1 0 0", "1 2 0 1 1e-06 0", "1 2 0 1 -1e-06 0", true),
            ("-1 0 0", "1 2 0 1 1e-06 0", "1 2 0 1 -1e-06 0", false),
        ] {
            let sat = par_int_cur_region(udir).replace(from, to);
            let model = parse(&AcisData::Sat(sat)).unwrap();
            let bodies = Brep::new(&model).bodies();
            let edge = &bodies[0].faces[0].loops[0][1].0;
            assert_eq!(edge.curve.is_some(), kept, "{udir}, {to}: {:?}", edge.curve);
        }
    }

    /// The hypotenuse's `par_int_cur` with its 2D curve on the second
    /// surface slot, followed by enough numbers that the 2D curve also
    /// reads as a 3D B-spline. The reader took the first `nubs` anywhere
    /// in the record for the intcurve's 3D curve: here the 2D curve, read
    /// as the points (2, 0, 1.5), (1.5, 0, 2), (0, 0, 0). Only the
    /// intcurve's own slot, right after its header, holds its 3D curve
    /// (`par_int_cur` has only knots there).
    #[test]
    fn intcurve_3d_curve_is_read_from_its_own_slot() {
        let sat = SAT
            .replace(
                "edge $-1 $13 $14 $7 $16 forward #",
                "edge $-1 $13 0 $14 1 $7 $16 forward #",
            )
            .replace(
                "straight-curve $-1 2 0 0 -0.70710678118654746 0.70710678118654746 0 I I #",
                "intcurve-curve $-1 forward { par_int_cur 21500 1 2 0 1 1e-06 0 \
                 null_surface plane 0 0 0 0 0 1 1 0 0 forward_v I I I I nullbs \
                 nubs 2 open 2 0 2 1 2 2 0 1.5 1.5 0 2 0 0 0 0 } I I #",
            );
        let model = parse(&AcisData::Sat(sat)).unwrap();
        let bodies = Brep::new(&model).bodies();
        let edge = &bodies[0].faces[0].loops[0][1].0;
        assert!(!edge.curve_lost);
        let Some(curve) = &edge.curve else {
            panic!("no curve")
        };
        let mid = curve.eval(0.5);
        assert!(dist2(mid, [1.25, 1.25, 0.0]) < 1e-12, "{mid:?}");
    }

    /// `par_int_cur` on a cone (reverse_u set and not), a sphere, a torus
    /// and a spline surface: each 2D curve a straight line in (u, v),
    /// checked at points off every symmetry plane against the surface
    /// written out by hand, and one closed curve (a parallel round the
    /// sphere) at several points. These conventions rested on a survey
    /// of real edges only; a mirrored one passed closed edges, whose
    /// only check is their one vertex. The axis is tilted, the cone
    /// elliptic and the reference directions not x, so that a reading
    /// which assumes the axis z, ignores the cone's ratio or takes a
    /// default u direction fails too.
    #[test]
    fn par_int_cur_follows_each_surface_convention() {
        let (t, b, n, e, v) = (
            |s: &str| Field::Type(s.into()),
            Field::Bool,
            Field::Float,
            Field::Enum,
            Field::Vec3,
        );
        // a par_int_cur on `surface` along the uv line a..b over t0..t1
        let curve = |surface: Vec<Field>, a: [f64; 2], b2: [f64; 2], t0: f64, t1: f64| {
            let mut sub = vec![t("par_int_cur"), Field::Int(21500), e(1), Field::Int(2)];
            sub.extend([n(t0), n(t1), n(0.0), e(0)]);
            sub.extend(surface);
            sub.extend([
                t("null_surface"),
                t("nubs"),
                Field::Int(1),
                e(0),
                Field::Int(2),
            ]);
            sub.extend([n(t0), Field::Int(1), n(t1), Field::Int(1)]);
            sub.extend([n(a[0]), n(a[1]), n(b2[0]), n(b2[1]), t("nullbs")]);
            sub
        };
        let model = Model {
            version: 21800,
            units_mm: 1.0,
            text: false,
            records: vec![],
            entities: None,
        };
        let brep = Brep::new(&model);
        let check = |sub: &[Field], want: &dyn Fn(f64) -> Vec3, ts: &[f64], what: &str| {
            let c = brep.par_int_cur(sub);
            assert_eq!(c.len(), 1, "{what}");
            for &x in ts {
                let (p, q) = (c[0].eval(x), want(x));
                assert!(dist2(p, q) < 1e-8, "{what} at {x}: {p:?}, want {q:?}");
            }
        };
        let ts = [0.1, 0.37, 0.8];
        // the axis ax, and x, y = ax x x: a right-handed frame, none of it
        // along a coordinate axis (x is perpendicular to the z axis'
        // nearest fallback guesses too)
        let (c0, ax) = ([1.0, 2.0, 3.0], [0.0, 0.6, 0.8]);
        let (x, y) = ([0.6, 0.64, -0.48], [-0.8, 0.48, -0.36]);
        let at = |a: f64, b: f64, h: f64| add(c0, add(add(mul(x, a), mul(y, b)), mul(ax, h)));
        // cone: base ellipse with semi-axes 2 along x and 1.4 along y
        // (ratio 0.7), half angle sin 0.6 / cos 0.8 (of the major axis), u
        // scale 1.5; u runs along the ruling, away from the axis and up
        // (reverse_u: towards the axis and down), the ellipse growing
        // evenly; v round from the major axis
        for rev in [false, true] {
            let mut cone = vec![t("cone"), v(c0), v(ax), v(mul(x, 2.0)), n(0.7)];
            cone.extend([b(false), b(false), n(0.6), n(0.8), n(1.5)]);
            cone.extend([b(rev), b(false), b(false), b(false), b(false)]);
            let sub = curve(cone, [0.2, 0.3], [0.9, 1.4], 0.0, 1.0);
            let s = if rev { -1.5 } else { 1.5 };
            let want = |x: f64| {
                let (u, w) = (0.2 + 0.7 * x, 0.3 + 1.1 * x);
                let r = 2.0 + 0.6 * s * u;
                at(r * w.cos(), 0.7 * r * w.sin(), 0.8 * s * u)
            };
            check(&sub, &want, &ts, &format!("cone, reverse_u {rev}"));
        }
        // sphere of radius 2: u latitude, v longitude from x round the
        // pole ax
        let sphere = vec![t("sphere"), v(c0), n(2.0), v(x), v(ax)];
        let on_sphere = |u: f64, w: f64| {
            let r = 2.0 * u.cos();
            at(r * w.cos(), r * w.sin(), 2.0 * u.sin())
        };
        let sub = curve(sphere.clone(), [0.2, 0.3], [0.9, 1.4], 0.0, 1.0);
        check(
            &sub,
            &|x| on_sphere(0.2 + 0.7 * x, 0.3 + 1.1 * x),
            &ts,
            "sphere",
        );
        // a closed parallel at latitude 0.4, once round
        let sub = curve(sphere, [0.4, 0.0], [0.4, TAU], 0.0, TAU);
        let round = [0.3, 1.9, 2.6, 4.4, 5.9];
        check(&sub, &|x| on_sphere(0.4, x), &round, "closed parallel");
        // torus, ring 3, tube 1: u round the tube from outside towards
        // ax, v round the axis from x
        let torus = vec![t("torus"), v(c0), v(ax), n(3.0), n(1.0), v(x)];
        let sub = curve(torus, [0.2, 0.3], [0.9, 1.4], 0.0, 1.0);
        let want = |t: f64| {
            let (u, w) = (0.2 + 0.7 * t, 0.3 + 1.1 * t);
            let r = 3.0 + u.cos();
            at(r * w.cos(), r * w.sin(), u.sin())
        };
        check(&sub, &want, &ts, "torus");
        // spline: the bilinear patch through (0,0,0), (2,0,1), (0,1,0), (2,1,3)
        let mut spline = vec![t("spline"), b(false)];
        let mut patch = vec![t("exact_spl_sur"), t("nubs"), Field::Int(1), Field::Int(1)];
        patch.extend([e(0), e(0), e(0), e(0), Field::Int(2), Field::Int(2)]);
        patch.extend([n(0.0), Field::Int(1), n(1.0), Field::Int(1)]);
        patch.extend([n(0.0), Field::Int(1), n(1.0), Field::Int(1)]);
        for p in [
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 1.0],
            [0.0, 1.0, 0.0],
            [2.0, 1.0, 3.0],
        ] {
            patch.extend(p.map(n));
        }
        spline.push(Field::List(Rc::new(patch)));
        let sub = curve(spline, [0.1, 0.2], [0.7, 0.9], 0.0, 1.0);
        let want = |x: f64| {
            let (u, w) = (0.1 + 0.6 * x, 0.2 + 0.7 * x);
            [2.0 * u, w, u * (1.0 - w) + 3.0 * u * w]
        };
        check(&sub, &want, &ts, "spline");
    }

    /// A hole bounded by one closed `par_int_cur` (a unit square in the
    /// plane's uv, its 2D curve over [0, 4]) whose edge starts at (0.5, 0)
    /// and runs once round, over [0.5, 4.5]: past the curve's end. Taken
    /// as it was, the end missed the vertex and the hole was dropped.
    #[test]
    fn closed_par_int_cur_edge_runs_past_its_curve() {
        let sat = "700 0 1 0
@7 unknown 12 ACIS 7.0 NT 24 Thu Jan 01 00:00:00 1970
1 9.9999999999999995e-07 1e-10
body $-1 $-1 $1 $-1 $-1 #
lump $-1 $-1 $-1 $2 $0 #
shell $-1 $-1 $-1 $-1 $3 $-1 $1 #
face $-1 $-1 $-1 $4 $2 $-1 $5 forward single #
loop $-1 $-1 $-1 $6 $3 #
plane-surface $-1 $-1 0 0 0 0 0 1 1 0 0 forward_v I I I I #
coedge $-1 $-1 $6 $6 $-1 $7 forward $4 $-1 #
edge $-1 $-1 $8 0.5 $8 4.5 $6 $10 forward #
vertex $-1 $-1 $7 $9 #
point $-1 $-1 0.5 0 0 #
intcurve-curve $-1 $-1 forward { par_int_cur 21500 1 2 0 4 0 0 \
 plane 0 0 0 0 0 1 1 0 0 forward_v I I I I null_surface \
 nubs 1 closed 5 0 1 1 1 2 1 3 1 4 1 0 0 1 0 1 1 0 1 0 0 nullbs 0 0 0 0 } I I #
End-of-ACIS-data
";
        let model = parse(&AcisData::Sat(sat.into())).unwrap();
        let bodies = Brep::new(&model).bodies();
        let edge = &bodies[0].faces[0].loops[0][0].0;
        assert!(!edge.curve_lost);
        let Some(curve) = &edge.curve else {
            panic!("no curve")
        };
        for (t, want) in [
            (0.5, [0.5, 0.0, 0.0]),
            (2.5, [0.5, 1.0, 0.0]),
            (4.25, [0.25, 0.0, 0.0]),
        ] {
            let p = curve.eval(t);
            assert!(dist2(p, want) < 1e-20, "{t}: {p:?}");
        }
    }

    /// The bottom of a round plate's band: a disc of radius 1 on the plane
    /// z = -0.1, bounded by the contact curve of a rolling-ball blend
    /// (radius 0.1, between the plane z = 0 and the cylinder of radius 1)
    /// with the cylinder: a `blend_int_cur` at u = 1 on the blend surface,
    /// which has no B-spline approximation. Its ball centre curve is the
    /// circle of radius 0.9 at z = -0.1. The edge shrank to its vertex, its
    /// loop was dropped and the face had no triangles (an elliptic band's
    /// bottom ring became the full disc of its other loop).
    #[test]
    fn blend_int_cur_edge_is_the_balls_contact_curve() {
        let w = std::f64::consts::FRAC_1_SQRT_2;
        let circle: Vec<String> = [
            (0.9, 0.0, 1.0),
            (0.9, 0.9, w),
            (0.0, 0.9, 1.0),
            (-0.9, 0.9, w),
            (-0.9, 0.0, 1.0),
            (-0.9, -0.9, w),
            (0.0, -0.9, 1.0),
            (0.9, -0.9, w),
            (0.9, 0.0, 1.0),
        ]
        .iter()
        .map(|(x, y, w)| format!("{x} {y} -0.1 {w}"))
        .collect();
        let tau = TAU;
        let (q1, q2, q3) = (TAU / 4.0, TAU / 2.0, 3.0 * TAU / 4.0);
        let sat = format!(
            "700 0 1 0
@7 unknown 12 ACIS 7.0 NT 24 Thu Jan 01 00:00:00 1970
1 9.9999999999999995e-07 1e-10
body $-1 $-1 $1 $-1 $-1 #
lump $-1 $-1 $-1 $2 $0 #
shell $-1 $-1 $-1 $-1 $3 $-1 $1 #
face $-1 $-1 $-1 $4 $2 $-1 $5 forward single #
loop $-1 $-1 $-1 $6 $3 #
spline-surface $-1 $-1 forward {{ rb_blend_spl_sur 20900 \
 @21 blend_support_surface plane 0 0 0 0 0 1 1 0 0 forward_v I I I I null_curve nullbs 0 0 0 nullbs 0 nullbs \
 @21 blend_support_surface cone 0 0 0 0 0 -1 1 0 0 1 I I 0 1 1 forward I I I I null_curve nullbs 0 0 0 nullbs 0 nullbs \
 intcurve forward {{ off_int_cur 21500 0 nurbs 2 open 5 0 2 {q1} 2 {q2} 2 {q3} 2 {tau} 2 {} \
 null_surface null_surface nullbs nullbs }} -0.1 -0.1 }} I I I I #
coedge $-1 $-1 $6 $6 $-1 $7 forward $4 $-1 #
edge $-1 $-1 $8 0 $8 {tau} $6 $10 forward #
vertex $-1 $-1 $7 $9 #
point $-1 $-1 1 0 -0.1 #
intcurve-curve $-1 $-1 forward {{ blend_int_cur 21500 1 2 0 {tau} 1e-06 2 \
 spline forward {{ ref 0 }} I I I I null_surface \
 nubs 1 open 2 0 1 {tau} 1 1 0 1 {tau} nullbs 0 0 0 0 }} I I #
plane-surface $-1 $-1 0 0 -0.1 0 0 -1 1 0 0 forward_v I I I I #
End-of-ACIS-data
",
            circle.join(" ")
        )
        .replace("face $-1 $-1 $-1 $4 $2 $-1 $5 forward single #", "face $-1 $-1 $-1 $4 $2 $-1 $11 forward single #");
        // the same with the first support a curve (the ball rolling along
        // a circle, as on a lock's rounded ring): the second support is
        // still the second, though it is the only surface
        let on_curve = sat.replace(
            "@21 blend_support_surface plane 0 0 0 0 0 1 1 0 0 forward_v I I I I null_curve nullbs 0 0 0 nullbs 0 nullbs",
            "@19 blend_support_curve null_surface ellipse 0 0 0 0 0 1 1 0 0 1 I I nullbs 0 0 0 nullbs 0 nullbs",
        );
        assert_ne!(on_curve, sat);
        let sat_first = sat.clone();
        for sat in [sat, on_curve] {
            let model = parse(&AcisData::Sat(sat)).unwrap();
            let bodies = Brep::new(&model).bodies();
            let edge = &bodies[0].faces[0].loops[0][0].0;
            assert!(!edge.curve_lost);
            let Some(curve) = &edge.curve else {
                panic!("no curve")
            };
            for (t, want) in [
                (0.0, [1.0, 0.0, -0.1]),
                (q1, [0.0, 1.0, -0.1]),
                (q2, [-1.0, 0.0, -0.1]),
            ] {
                let p = curve.eval(t);
                assert!(dist2(p, want) < 1e-20, "{t}: {p:?}");
            }
            let mut tess = Tessellator::new(1e-4);
            let tris = tess.body(&bodies[0]);
            let area: f64 = tris
                .iter()
                .map(|[a, b, c]| length(cross(sub(*b, *a), sub(*c, *a))) / 2.0)
                .sum();
            // the rim drawn at the body's tolerance, 0.1 % of its 2.8 m:
            // within the rim's length times that
            assert!((area - std::f64::consts::PI).abs() < 0.02, "{area}");
            assert_eq!(tess.lost_curve_faces, 0);
        }
        // without the two offsets after the ball centre curve the ball's
        // radius is not known: no curve, the edge's curve reported lost
        let bare = sat_first.replace("nullbs nullbs } -0.1 -0.1 }", "nullbs nullbs } }");
        assert_ne!(bare, sat_first);
        let model = parse(&AcisData::Sat(bare)).unwrap();
        let bodies = Brep::new(&model).bodies();
        let edge = &bodies[0].faces[0].loops[0][0].0;
        assert!(edge.curve.is_none() && edge.curve_lost);
    }

    /// A stream whose header lists one entity (the body at record 0) but
    /// that holds a second body after it, which nothing points to (as the
    /// ODA ACIS builder wrote up to five more into the stream of a hanging
    /// frame: the reference shows only the first). Only the listed body
    /// is read; the other is counted. Before, every body was read.
    #[test]
    fn body_outside_the_entity_list_is_left_out() {
        let extra = SAT.replace(
            "End-of-ACIS-data",
            "body $-1 $-1 $-1 $-1 #\nEnd-of-ACIS-data",
        );
        let model = parse(&AcisData::Sat(extra.clone())).unwrap();
        assert_eq!(model.entities, Some(1));
        let mut brep = Brep::new(&model);
        assert_eq!(brep.bodies().len(), 1);
        assert_eq!(brep.unlisted_bodies, 1);
        // a header that lists no entities keeps every body
        let none = extra.replacen("400 0 1 0", "400 0 0 0", 1);
        let model = parse(&AcisData::Sat(none)).unwrap();
        let mut brep = Brep::new(&model);
        assert_eq!(brep.bodies().len(), 2);
        assert_eq!(brep.unlisted_bodies, 0);
        // a count that is garbage (negative, not a number, beyond the
        // records) lists nothing or everything: every body is read
        for count in ["-3", "x", "99999999999", "4294967296"] {
            let garbage = extra.replacen("400 0 1 0", &format!("400 0 {count} 0"), 1);
            let model = parse(&AcisData::Sat(garbage)).unwrap();
            let mut brep = Brep::new(&model);
            assert_eq!(brep.bodies().len(), 2, "{count}");
            assert_eq!(brep.unlisted_bodies, 0, "{count}");
        }
    }

    #[test]
    fn integer_senses() {
        assert!(flag(&Field::Int(1)));
        assert!(!flag(&Field::Int(0)));
    }
}
