// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! A flat triangle list in world coordinates, written as OFML GEO or OBJ,
//! or as a single-block DWG.

use std::collections::HashMap;
use std::fmt::Write;

use serde_json::Value;

use crate::dwg_writer::WriteError;
use crate::export::{self, WriteOptions};
use crate::geom::{IDENTITY, Mat, Vec2, Vec3, apply, cross, dot, mat_mul, normalize};
use crate::gltf::{FLOAT, GltfWriter, TRIANGLES, UINT16, UINT32};
use crate::input::{Mesh, Node, Primitive, Scene};

/// Triangles with one normal per vertex, ready to be written.
#[derive(Default, Debug)]
pub struct FlatMesh {
    /// World coordinates, as written to the file.
    pub positions: Vec<Vec3>,
    /// One per position, unit length.
    pub normals: Vec<Vec3>,
    /// 0-based indices into `positions`.
    pub triangles: Vec<[u32; 3]>,
    /// One per position: the UVs the drawing stores with the triangles
    /// (EDWG_TEX_COORDS_2D), as stored (v upwards). Only with
    /// [`crate::Options::obj_uvs`], and only when every triangle has them.
    pub uvs: Option<Vec<Vec2>>,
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

    /// The OFML GEO text: 5 decimals without trailing zeros, every triangle
    /// also written reversed, 1-based indices, CRLF line ends. Positions
    /// that print the same are written once, in the order they first
    /// occur; a triangle with two corners at one position is left out.
    pub fn to_geo(&self) -> String {
        let (lines, welded) = self.weld();
        let triangles: Vec<[u32; 3]> = self
            .triangles
            .iter()
            .map(|t| t.map(|v| welded[v as usize]))
            .filter(|&[a, b, c]| a != b && b != c && a != c)
            .collect();
        let mut s = String::new();
        let _ = write!(s, "{} {} 1\r\n", lines.len(), 2 * triangles.len());
        for line in &lines {
            let _ = write!(s, "{line}\r\n");
        }
        for &[a, b, c] in &triangles {
            let (a, b, c) = (a + 1, b + 1, c + 1);
            let _ = write!(s, "3 {a} {b} {c}\r\n3 {c} {b} {a}\r\n");
        }
        s
    }

    /// The positions as GEO prints them: each distinct text once, in the
    /// order they first occur, and for every position the index of its text.
    fn weld(&self) -> (Vec<String>, Vec<u32>) {
        let mut lines: Vec<String> = Vec::new();
        let mut seen: HashMap<String, u32> = HashMap::new();
        let welded = self
            .positions
            .iter()
            .map(|p| {
                let line = format!("{} {} {}", geo_num(p[0]), geo_num(p[1]), geo_num(p[2]));
                *seen.entry(line).or_insert_with_key(|line| {
                    lines.push(line.clone());
                    lines.len() as u32 - 1
                })
            })
            .collect();
        (lines, welded)
    }

    /// The triangles [`FlatMesh::to_geo`] writes, by their indices into
    /// `positions`: those whose three corners print as three positions.
    pub fn geo_triangles(&self) -> Vec<[u32; 3]> {
        let (_, welded) = self.weld();
        self.triangles
            .iter()
            .copied()
            .filter(|t| {
                let [a, b, c] = t.map(|v| welded[v as usize]);
                a != b && b != c && a != c
            })
            .collect()
    }

    /// A single-block DWG (R2018) of the triangles [`FlatMesh::to_geo`]
    /// writes, each once (GEO writes both windings): one MESH (more above
    /// 2^20 faces) on layer 0 with these vertex normals, and no
    /// double-sided record, which OFML reads as double-sided. INSUNITS is
    /// meters and the coordinates are written unchanged, as Z-up: turned
    /// back from Y-up when `y_up` (DWG (X, Y, Z) for GEO (X, Z, -Y)). The
    /// drawing `--format obj` followed by `gltf2dwg` writes, without OBJ's
    /// rounding to 6 decimals.
    pub fn to_dwg(&self, y_up: bool) -> Result<Vec<u8>, WriteError> {
        let faces = self
            .geo_triangles()
            .into_iter()
            .flat_map(|[a, b, c]| [3, a, b, c])
            .collect();
        let scene = Scene {
            meshes: vec![Mesh {
                name: "mesh".into(),
                primitives: vec![Primitive {
                    positions: self.positions.clone(),
                    normals: Some(self.normals.clone()),
                    faces,
                    ..Primitive::default()
                }],
            }],
            nodes: vec![Node {
                name: "mesh".into(),
                matrix: IDENTITY,
                mesh: 0,
            }],
            y_up,
            meters_per_unit: Some(1.0),
            ..Scene::default()
        };
        // R2018, meters, the same bytes each time
        let options = WriteOptions {
            fixed_date: true,
            ..WriteOptions::default()
        };
        let (data, _) = export::write(&scene, &options)?;
        Ok(data)
    }

    /// The OBJ text: vertices, then normals, then faces, 6 decimals, LF line
    /// ends. With [`FlatMesh::uvs`], `vt` lines after the normals, one per
    /// vertex, and faces `f a/a/a`.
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
        for uv in self.uvs.iter().flatten() {
            let _ = writeln!(s, "vt {} {}", num(uv[0], 6), num(uv[1], 6));
        }
        for &[a, b, c] in &self.triangles {
            let (a, b, c) = (a + 1, b + 1, c + 1);
            let _ = if self.uvs.is_some() {
                writeln!(s, "f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}")
            } else {
                writeln!(s, "f {a}//{a} {b}//{b} {c}//{c}")
            };
        }
        s
    }
}

/// The triangles of a converted scene in world coordinates: every node's
/// matrices applied, lines left out, nothing merged; with the UVs the
/// converter kept ([`GltfWriter::set_stored_uvs`]) when every triangle
/// primitive has them. Call it before [`GltfWriter::compress`]. Panics on a
/// document the converter cannot have written.
pub fn flatten(gltf: &GltfWriter) -> FlatMesh {
    let doc = gltf.document();
    let mut out = FlatMesh::default();
    // None from the first primitive without stored UVs
    let mut uvs = Some(vec![]);
    let mut stack: Vec<(usize, Mat)> = doc["scenes"][0]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .map(|n| (index(n), IDENTITY))
        .collect();
    while let Some((i, parent)) = stack.pop() {
        let node = &doc["nodes"][i];
        let world = match node["matrix"].as_array() {
            Some(cols) => {
                let cols: Vec<f64> = cols
                    .iter()
                    .map(|c| c.as_f64().unwrap_or_else(|| panic!("node {i}: matrix {c}")))
                    .collect();
                assert_eq!(cols.len(), 16, "node {i}: matrix of {} numbers", cols.len());
                // stored column-major
                mat_mul(&parent, &std::array::from_fn(|k| cols[(k % 4) * 4 + k / 4]))
            }
            None => parent,
        };
        if let Some(mesh) = node.get("mesh") {
            let prims = doc["meshes"][index(mesh)]["primitives"].as_array();
            for p in prims.into_iter().flatten() {
                if p["mode"].as_u64() == Some(TRIANGLES as u64) {
                    add_primitive(gltf, p, &world, &mut out, &mut uvs);
                }
            }
        }
        // depth first, children in order
        for c in node["children"].as_array().into_iter().flatten().rev() {
            stack.push((index(c), world));
        }
    }
    out.uvs = uvs.filter(|_| !out.triangles.is_empty());
    out
}

/// Append one triangle primitive drawn with matrix `m`, and its stored UVs
/// to `uvs` (None when it has none).
fn add_primitive(
    gltf: &GltfWriter,
    p: &Value,
    m: &Mat,
    out: &mut FlatMesh,
    uvs: &mut Option<Vec<Vec2>>,
) {
    let col = |j: usize| [m[j], m[4 + j], m[8 + j]];
    let (a, b, c) = (col(0), col(1), col(2));
    let det = dot(cross(a, b), c);
    // inverse transpose of the 3x3 part: rows are the cross products / det;
    // only the sign of det matters once normalized (dividing by a det that
    // underflows would give inf)
    let (r0, r1, r2) = (cross(b, c), cross(c, a), cross(a, b));
    let sign = det.signum();
    let normal = |n: Vec3| {
        normalize(std::array::from_fn(|k| {
            (r0[k] * n[0] + r1[k] * n[1] + r2[k] * n[2]) * sign
        }))
    };
    let positions = floats(gltf, &p["attributes"]["POSITION"]);
    let normals = floats(gltf, &p["attributes"]["NORMAL"]);
    assert_eq!(
        positions.len(),
        normals.len(),
        "POSITION and NORMAL counts differ"
    );
    // UVs do not change with the matrix, mirrored or not
    let stored = gltf
        .stored_uvs(index(&p["attributes"]["POSITION"]))
        .filter(|s| s.len() == positions.len());
    match (uvs.as_mut(), stored) {
        (Some(list), Some(stored)) => list.extend_from_slice(stored),
        _ => *uvs = None,
    }
    let base = out.positions.len() as u32;
    out.positions.extend(positions.iter().map(|&v| apply(m, v)));
    out.normals.extend(normals.into_iter().map(normal));
    let indices = indices(gltf, &p["indices"]);
    assert!(indices.len() % 3 == 0, "{} indices", indices.len());
    for t in indices.chunks_exact(3) {
        assert!(
            t.iter().all(|&v| (v as usize) < positions.len()),
            "index out of range"
        );
        let [a, b, c] = [t[0] + base, t[1] + base, t[2] + base];
        // a mirroring matrix turns the winding around
        out.triangles
            .push(if det < 0.0 { [a, c, b] } else { [a, b, c] });
    }
}

fn index(v: &Value) -> usize {
    v.as_u64().unwrap_or_else(|| panic!("not an index: {v}")) as usize
}

/// The bytes of accessor `acc`, its component type and count.
fn accessor<'a>(gltf: &'a GltfWriter, acc: &Value) -> (&'a [u8], u64, usize) {
    let doc = gltf.document();
    let acc = &doc["accessors"][index(acc)];
    let view = &doc["bufferViews"][index(&acc["bufferView"])];
    assert!(view.get("byteStride").is_none(), "strided buffer view");
    let start = view["byteOffset"].as_u64().unwrap_or(0) as usize
        + acc["byteOffset"].as_u64().unwrap_or(0) as usize;
    let len = index(&view["byteLength"]);
    let bytes = gltf
        .binary()
        .get(start..start + len)
        .unwrap_or_else(|| panic!("buffer view {start}+{len} out of range"));
    let ctype = acc["componentType"].as_u64().unwrap_or(0);
    (bytes, ctype, index(&acc["count"]))
}

/// A float32 VEC3 accessor.
fn floats(gltf: &GltfWriter, acc: &Value) -> Vec<Vec3> {
    let (bytes, ctype, count) = accessor(gltf, acc);
    assert!(
        ctype == FLOAT as u64 && bytes.len() >= count * 12,
        "accessor {acc} is not float VEC3"
    );
    bytes[..count * 12]
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64)
        .collect::<Vec<f64>>()
        .chunks_exact(3)
        .map(|v| [v[0], v[1], v[2]])
        .collect()
}

/// A uint16 or uint32 index accessor.
fn indices(gltf: &GltfWriter, acc: &Value) -> Vec<u32> {
    let (bytes, ctype, count) = accessor(gltf, acc);
    match ctype {
        c if c == UINT16 as u64 && bytes.len() >= count * 2 => bytes[..count * 2]
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32)
            .collect(),
        c if c == UINT32 as u64 && bytes.len() >= count * 4 => bytes[..count * 4]
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
        _ => panic!("accessor {acc} is not an index list"),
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

/// `v` as GEO writes it: 5 decimals, trailing zeros and a trailing point
/// left out (`0.5`, `1`, `0`), never negative zero.
fn geo_num(v: f64) -> String {
    let mut s = num(v, 5);
    if s.contains('.') {
        let len = s.trim_end_matches('0').trim_end_matches('.').len();
        s.truncate(len);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri() -> FlatMesh {
        FlatMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, -2.5]],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            triangles: vec![[0, 1, 2]],
            uvs: None,
        }
    }

    #[test]
    fn geo_text_is_exact() {
        assert_eq!(
            tri().to_geo(),
            "3 2 1\r\n\
             0 0 0\r\n\
             1 0 0\r\n\
             1 0 -2.5\r\n\
             3 1 2 3\r\n\
             3 3 2 1\r\n"
        );
    }

    #[test]
    fn geo_text_of_two_triangles() {
        let mut m = tri();
        m.positions
            .extend([[2.0, 0.0, 0.0], [3.0, 0.0, 0.0], [3.0, 0.0, -1.0]]);
        m.normals.extend([[0.0, 1.0, 0.0]; 3]);
        m.triangles.push([3, 4, 5]);
        let text = m.to_geo();
        assert!(text.starts_with("6 4 1\r\n"), "{text}");
        let faces: Vec<&str> = text.split("\r\n").skip(1 + 6).collect();
        assert_eq!(faces, ["3 1 2 3", "3 3 2 1", "3 4 5 6", "3 6 5 4", ""]);
    }

    #[test]
    fn geo_never_writes_negative_zero() {
        let mut m = tri();
        m.positions[0] = [-0.0, -0.000001, 0.0];
        assert!(m.to_geo().contains("\r\n0 0 0\r\n"));
    }

    #[test]
    fn geo_numbers_have_no_trailing_zeros() {
        let mut m = tri();
        m.positions = vec![
            [0.5, 1.0, -2.0],
            [0.123456, -0.10001, 10.000004],
            [1.000006, 120.0, -0.000004],
        ];
        let text = m.to_geo();
        let verts: Vec<&str> = text.split("\r\n").skip(1).take(3).collect();
        assert_eq!(verts, ["0.5 1 -2", "0.12346 -0.10001 10", "1.00001 120 0"]);
    }

    #[test]
    fn geo_welds_positions_that_print_the_same() {
        // two triangles of a square, each with its own corners (as glTF
        // splits them per normal); 1.000001 prints as 1
        let m = FlatMesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.000001, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0]]
                .into_iter()
                .flat_map(|n| [n; 3])
                .collect(),
            triangles: vec![[0, 1, 2], [3, 5, 4]],
            uvs: None,
        };
        assert_eq!(
            m.to_geo(),
            "4 4 1\r\n\
             0 0 0\r\n\
             1 0 0\r\n\
             1 1 0\r\n\
             0 1 0\r\n\
             3 1 2 3\r\n\
             3 3 2 1\r\n\
             3 2 3 4\r\n\
             3 4 3 2\r\n"
        );
        // OBJ keeps a vertex per normal
        assert_eq!(
            m.to_obj().lines().filter(|l| l.starts_with("v ")).count(),
            6
        );
    }

    #[test]
    fn geo_drops_triangles_whose_corners_weld_together() {
        let m = FlatMesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 0.000001],
                [5.0, 5.0, 5.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 5],
            triangles: vec![[0, 1, 2], [3, 0, 4]],
            uvs: None,
        };
        // the second triangle has two corners at 0 0 0; its third corner
        // stays in the vertex list
        assert_eq!(
            m.to_geo(),
            "4 2 1\r\n\
             0 0 0\r\n\
             1 0 0\r\n\
             0 1 0\r\n\
             5 5 5\r\n\
             3 1 2 3\r\n\
             3 3 2 1\r\n"
        );
    }

    #[test]
    fn geo_drops_a_triangle_whose_first_and_last_corners_weld() {
        // corners 0 and 2 print the same, corner 1 differs: only `a != c`
        // catches it
        let m = FlatMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 0.000001]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            triangles: vec![[0, 1, 2]],
            uvs: None,
        };
        assert_eq!(m.to_geo(), "2 0 1\r\n0 0 0\r\n1 0 0\r\n");
    }

    #[test]
    fn geo_keeps_a_collinear_triangle_with_three_printed_corners() {
        let m = FlatMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            triangles: vec![[0, 1, 2]],
            uvs: None,
        };
        assert_eq!(
            m.to_geo(),
            "3 2 1\r\n0 0 0\r\n1 0 0\r\n2 0 0\r\n3 1 2 3\r\n3 3 2 1\r\n"
        );
    }

    #[test]
    fn geo_welds_a_corner_at_negative_zero_with_zero() {
        let m = FlatMesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-0.0, -0.000004, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 6],
            triangles: vec![[0, 1, 2], [3, 4, 5]],
            uvs: None,
        };
        assert_eq!(
            m.to_geo(),
            "4 4 1\r\n0 0 0\r\n1 0 0\r\n0 1 0\r\n0 0 1\r\n\
             3 1 2 3\r\n3 3 2 1\r\n3 1 4 3\r\n3 3 4 1\r\n"
        );
    }

    #[test]
    fn geo_num_rounds_carries_ties_and_large_values() {
        for (v, want) in [
            (0.999996, "1"),
            (-0.999996, "-1"),
            (-0.000005, "-0.00001"),
            // exactly half way: rounded to even, as `num` does
            (0.015625, "0.01562"),
            (1e20, "100000000000000000000"),
            (f32::MAX as f64, "340282346638528859811704183484516925440"),
        ] {
            assert_eq!(geo_num(v), want, "{v}");
        }
    }

    #[test]
    fn geo_num_reads_back_as_the_padded_text() {
        // xorshift: values from 2^-60 to 2^63, both signs
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let v = (x as i64 as f64) * 2f64.powi(-((x % 124) as i32));
            let (trimmed, padded) = (geo_num(v), num(v, 5));
            assert_eq!(
                trimmed.parse::<f64>().unwrap(),
                padded.parse::<f64>().unwrap(),
                "{v}: {trimmed} vs {padded}"
            );
            assert!(
                !trimmed.ends_with('.') && !(trimmed.contains('.') && trimmed.ends_with('0')),
                "{v}: {trimmed}"
            );
        }
    }

    #[test]
    fn geo_triangles_are_those_the_geo_writes() {
        // the second triangle's corners 0 and 3 print the same
        let m = FlatMesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 0.000001],
                [5.0, 5.0, 5.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 5],
            triangles: vec![[0, 1, 2], [3, 0, 4], [4, 1, 2]],
            uvs: None,
        };
        assert_eq!(m.geo_triangles(), [[0, 1, 2], [4, 1, 2]]);
        assert!(m.to_geo().starts_with("4 4 1\r\n"));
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
    fn obj_text_with_uvs_is_exact() {
        let mut m = tri();
        m.uvs = Some(vec![[0.0, 1.0], [-0.3712344, 1.8], [-0.0000001, 2.5]]);
        assert_eq!(
            m.to_obj(),
            "v 0.000000 0.000000 0.000000\n\
             v 1.000000 0.000000 0.000000\n\
             v 1.000000 0.000000 -2.500000\n\
             vn 0.000000 1.000000 0.000000\n\
             vn 0.000000 1.000000 0.000000\n\
             vn 0.000000 1.000000 0.000000\n\
             vt 0.000000 1.000000\n\
             vt -0.371234 1.800000\n\
             vt 0.000000 2.500000\n\
             f 1/1/1 2/2/2 3/3/3\n"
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
