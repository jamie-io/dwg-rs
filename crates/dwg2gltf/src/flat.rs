// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! A flat triangle list in world coordinates, written as OFML GEO or OBJ.

use std::fmt::Write;

use crate::geom::Vec3;

/// Triangles with one normal per vertex, ready to be written.
#[derive(Default, Debug)]
pub struct FlatMesh {
    /// World coordinates, as written to the file.
    pub positions: Vec<Vec3>,
    /// One per position, unit length.
    pub normals: Vec<Vec3>,
    /// 0-based indices into `positions`.
    pub triangles: Vec<[u32; 3]>,
}

impl FlatMesh {
    /// Whether every position and normal component is finite.
    pub fn is_finite(&self) -> bool {
        self.positions
            .iter()
            .chain(&self.normals)
            .flatten()
            .all(|v| v.is_finite())
    }

    /// The OFML GEO text: 5 decimals, every triangle also written reversed,
    /// 1-based indices, CRLF line ends.
    pub fn to_geo(&self) -> String {
        let mut s = String::new();
        let _ = write!(
            s,
            "{} {} 1\r\n",
            self.positions.len(),
            2 * self.triangles.len()
        );
        for p in &self.positions {
            let _ = write!(s, "{} {} {}\r\n", num(p[0], 5), num(p[1], 5), num(p[2], 5));
        }
        for &[a, b, c] in &self.triangles {
            let (a, b, c) = (a + 1, b + 1, c + 1);
            let _ = write!(s, "3 {a} {b} {c}\r\n3 {c} {b} {a}\r\n");
        }
        s
    }

    /// The OBJ text: vertices, then normals, then faces, 6 decimals, LF line
    /// ends.
    pub fn to_obj(&self) -> String {
        let mut s = String::new();
        for (tag, list) in [("v", &self.positions), ("vn", &self.normals)] {
            for p in list {
                let _ = writeln!(
                    s,
                    "{tag} {} {} {}",
                    num(p[0], 6),
                    num(p[1], 6),
                    num(p[2], 6)
                );
            }
        }
        for &[a, b, c] in &self.triangles {
            let (a, b, c) = (a + 1, b + 1, c + 1);
            let _ = writeln!(s, "f {a}//{a} {b}//{b} {c}//{c}");
        }
        s
    }
}

/// `v` with `decimals` decimals, never as negative zero.
fn num(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    match s.strip_prefix('-') {
        Some(rest) if rest.bytes().all(|b| b == b'0' || b == b'.') => rest.to_string(),
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri() -> FlatMesh {
        FlatMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, -2.5]],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            triangles: vec![[0, 1, 2]],
        }
    }

    #[test]
    fn geo_text_is_exact() {
        assert_eq!(
            tri().to_geo(),
            "3 2 1\r\n\
             0.00000 0.00000 0.00000\r\n\
             1.00000 0.00000 0.00000\r\n\
             1.00000 0.00000 -2.50000\r\n\
             3 1 2 3\r\n\
             3 3 2 1\r\n"
        );
    }

    #[test]
    fn geo_never_writes_negative_zero() {
        let mut m = tri();
        m.positions[0] = [-0.0, -0.000001, 0.0];
        assert!(m.to_geo().contains("\r\n0.00000 0.00000 0.00000\r\n"));
    }

    #[test]
    fn empty_geo_is_only_the_header() {
        assert_eq!(FlatMesh::default().to_geo(), "0 0 1\r\n");
    }

    #[test]
    fn obj_text_is_exact() {
        assert_eq!(
            tri().to_obj(),
            "v 0.000000 0.000000 0.000000\n\
             v 1.000000 0.000000 0.000000\n\
             v 1.000000 0.000000 -2.500000\n\
             vn 0.000000 1.000000 0.000000\n\
             vn 0.000000 1.000000 0.000000\n\
             vn 0.000000 1.000000 0.000000\n\
             f 1//1 2//2 3//3\n"
        );
    }

    #[test]
    fn empty_obj_is_empty() {
        assert_eq!(FlatMesh::default().to_obj(), "");
    }

    #[test]
    fn non_finite_is_detected() {
        let mut m = tri();
        assert!(m.is_finite());
        m.positions[1][2] = f64::NAN;
        assert!(!m.is_finite());
    }
}
