// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! glTF/OBJ/STL -> DWG, checked by reading the DWG back with the converter.

use std::path::{Path, PathBuf};

use dwg2gltf::dwg::{Data, Entity};
use dwg2gltf::gltf::srgb_to_linear;
use dwg2gltf::{DwgVersion, Options, WriteOptions};
use serde_json::{Value, json};

fn tempdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dwg2gltf-to-dwg-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn b64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() {
                A[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// A GLB file: its JSON and binary chunk.
struct Glb {
    json: Value,
    bin: Vec<u8>,
}

impl Glb {
    fn read(path: &Path) -> Glb {
        let b = std::fs::read(path).unwrap();
        let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let jlen = word(12);
        let json = serde_json::from_slice(&b[20..20 + jlen]).unwrap();
        let bin = b.get(28 + jlen..).unwrap_or_default().to_vec();
        Glb { json, bin }
    }

    fn floats(&self, accessor: &Value) -> Vec<f32> {
        let view = &self.json["bufferViews"][accessor["bufferView"].as_u64().unwrap() as usize];
        let start = view["byteOffset"].as_u64().unwrap_or(0) as usize;
        let len = view["byteLength"].as_u64().unwrap() as usize;
        self.bin[start..start + len]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    }

    /// Every vertex position in world coordinates, and every UV pair.
    fn world_points_and_uvs(&self) -> (Vec<[f64; 3]>, Vec<[f32; 2]>) {
        let (mut pts, mut uvs) = (vec![], vec![]);
        let nodes = self.json["nodes"].as_array().unwrap();
        let mut stack: Vec<(usize, [f64; 16])> = self.json["scenes"][0]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n.as_u64().unwrap() as usize, identity()))
            .collect();
        while let Some((i, parent)) = stack.pop() {
            let node = &nodes[i];
            let local = node["matrix"].as_array().map_or_else(identity, |m| {
                let v: Vec<f64> = m.iter().map(|x| x.as_f64().unwrap()).collect();
                std::array::from_fn(|k| v[(k % 4) * 4 + k / 4]) // column-major
            });
            let world = mul(&parent, &local);
            if let Some(mesh) = node["mesh"].as_u64() {
                for p in self.json["meshes"][mesh as usize]["primitives"]
                    .as_array()
                    .unwrap()
                {
                    let acc = &self.json["accessors"];
                    let pos =
                        self.floats(&acc[p["attributes"]["POSITION"].as_u64().unwrap() as usize]);
                    for c in pos.chunks_exact(3) {
                        let v = [c[0] as f64, c[1] as f64, c[2] as f64];
                        pts.push(std::array::from_fn(|r| {
                            (0..3).map(|k| world[r * 4 + k] * v[k]).sum::<f64>() + world[r * 4 + 3]
                        }));
                    }
                    if let Some(t) = p["attributes"]["TEXCOORD_0"].as_u64() {
                        uvs.extend(
                            self.floats(&acc[t as usize])
                                .chunks_exact(2)
                                .map(|c| [c[0], c[1]]),
                        );
                    }
                }
            }
            for c in node["children"].as_array().into_iter().flatten() {
                stack.push((c.as_u64().unwrap() as usize, world));
            }
        }
        (pts, uvs)
    }
}

fn identity() -> [f64; 16] {
    std::array::from_fn(|k| if k % 5 == 0 { 1.0 } else { 0.0 })
}

fn mul(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    std::array::from_fn(|k| (0..4).map(|i| a[k / 4 * 4 + i] * b[i * 4 + k % 4]).sum())
}

fn bounds(pts: &[[f64; 3]]) -> ([f64; 3], [f64; 3]) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in pts {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

/// A textured quad used by three nodes: two plain transforms (one block,
/// two INSERTs) and one sheared (written out as a transformed copy).
fn quad_gltf(texture: &[u8]) -> String {
    let f32s = |v: &[f32]| v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
    let mut bin = f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0]);
    bin.extend(f32s(&[0.0, 0.0, 1.0].repeat(4)));
    bin.extend(f32s(&[0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0]));
    bin.extend([0u16, 1, 2, 0, 2, 3].iter().flat_map(|i| i.to_le_bytes()));
    let h = std::f64::consts::FRAC_1_SQRT_2;
    json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0, 1, 2]}],
        "nodes": [
            {"name": "a", "mesh": 0, "translation": [1, 0, 0]},
            {"name": "b", "mesh": 0, "translation": [3, 0, 0], "rotation": [0, h, 0, h], "scale": [2, 2, 2]},
            {"name": "c", "mesh": 0, "matrix": [1, 0, 0, 0, 0.5, 1, 0, 0, 0, 0, 1, 0, 0, 0, 5, 1]}
        ],
        "meshes": [{"name": "quad", "primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2},
            "indices": 3, "material": 0}]}],
        "materials": [{"name": "checker",
            "pbrMetallicRoughness": {"baseColorFactor": [0.5, 0.25, 0.125, 1],
                "metallicFactor": 0.1, "roughnessFactor": 0.8, "baseColorTexture": {"index": 0}}}],
        "textures": [{"source": 0}],
        "images": [{"uri": format!("data:image/png;base64,{}", b64(texture))}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
             "min": [0, 0, 0], "max": [1, 1, 0]},
            {"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2"},
            {"bufferView": 3, "componentType": 5123, "count": 6, "type": "SCALAR"}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 48},
            {"buffer": 0, "byteOffset": 48, "byteLength": 48},
            {"buffer": 0, "byteOffset": 96, "byteLength": 32},
            {"buffer": 0, "byteOffset": 128, "byteLength": 12}],
        "buffers": [{"byteLength": bin.len(),
            "uri": format!("data:application/octet-stream;base64,{}", b64(&bin))}]
    })
    .to_string()
}

#[test]
fn textured_gltf_round_trip() {
    let dir = tempdir("gltf");
    // only the signature matters to the writer and the reader
    let texture = b"\x89PNG\r\n\x1a\nnot really an image".to_vec();
    let src = dir.join("quad.gltf");
    std::fs::write(&src, quad_gltf(&texture)).unwrap();
    let source = dwg2gltf::input::load(&src).unwrap();
    let (src_pts, _) = {
        // world positions of the source, by the same traversal as the output
        let pts: Vec<[f64; 3]> = source
            .nodes
            .iter()
            .flat_map(|n| {
                source.meshes[n.mesh].primitives[0]
                    .positions
                    .iter()
                    .map(|&p| dwg2gltf::geom::apply(&n.matrix, p))
            })
            .collect();
        (pts, ())
    };
    for (name, version) in DwgVersion::NAMES {
        let dwg = dir.join(format!("quad_{name}.dwg"));
        let stats = dwg2gltf::convert_to_dwg(
            &src,
            &dwg,
            &WriteOptions {
                version,
                ..WriteOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            (stats.meshes, stats.blocks, stats.inserts, stats.textures),
            (2, 1, 2, 1),
            "{name}"
        );

        // every MESH has its MATERIAL in the file's material slot (flags 3,
        // first handle), not in the plot style slot where ODA ignores it
        let drawing = dwg2gltf::dwg::read(&dwg).unwrap();
        let materials: Vec<u64> = drawing
            .objects
            .iter()
            .filter(|o| matches!(&o.data, Data::Material(m) if m.name == "checker"))
            .map(|o| o.handle)
            .collect();
        assert_eq!(materials.len(), 1, "{name}");
        let meshes: Vec<&Entity> = drawing
            .objects
            .iter()
            .filter(|o| o.kind == "MESH")
            .filter_map(|o| match &o.data {
                Data::Entity(e) => Some(&**e),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 2, "{name}");
        for e in meshes {
            assert_eq!(
                (e.material_flags, e.material_refs),
                (3, [materials[0], 0]),
                "{name}"
            );
        }

        let glb = dir.join(format!("quad_{name}.glb"));
        let back = dwg2gltf::convert(&dwg, &glb, &Options::default()).unwrap();
        // the block's triangles count once
        assert_eq!((back.triangles, back.instances), (4, 2), "{name}");
        let out = Glb::read(&glb);
        // the MATERIAL resolves, and its material archive brings the texture and
        // the PBR values back
        let mat = &out.json["materials"][0];
        assert_eq!(mat["name"], "checker", "{name}");
        assert_eq!(
            mat["pbrMetallicRoughness"]["roughnessFactor"]
                .as_f64()
                .unwrap(),
            0.8
        );
        let image = &out.json["images"][0];
        let view = &out.json["bufferViews"][image["bufferView"].as_u64().unwrap() as usize];
        let start = view["byteOffset"].as_u64().unwrap() as usize;
        assert_eq!(&out.bin[start..start + texture.len()], &texture[..]);

        let (pts, uvs) = out.world_points_and_uvs();
        let (lo, hi) = bounds(&pts);
        let (slo, shi) = bounds(&src_pts);
        for k in 0..3 {
            assert!(
                (lo[k] - slo[k]).abs() < 1e-5 && (hi[k] - shi[k]).abs() < 1e-5,
                "{name}: {lo:?} {hi:?} vs {slo:?} {shi:?}"
            );
        }
        let mut uvs: Vec<[f32; 2]> = uvs;
        uvs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        uvs.dedup();
        assert_eq!(
            uvs,
            vec![[0.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0]],
            "{name}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn alpha_mode_round_trip() {
    // a net texture whose holes the alpha channel makes (alphaMode BLEND),
    // and a cut-out one (MASK); the base colour alpha stays 1
    let dir = tempdir("alphamode");
    let texture = b"\x89PNG\r\n\x1a\nnot really an image".to_vec();
    for (mode, expect) in [
        (json!({"alphaMode": "BLEND"}), json!({"alphaMode": "BLEND"})),
        (
            json!({"alphaMode": "MASK", "alphaCutoff": 0.3}),
            json!({"alphaMode": "MASK", "alphaCutoff": 0.3}),
        ),
        (json!({"alphaMode": "MASK"}), json!({"alphaMode": "MASK"})),
        (json!({}), json!({})),
    ] {
        let mut gltf: Value = serde_json::from_str(&quad_gltf(&texture)).unwrap();
        for (k, v) in mode.as_object().unwrap() {
            gltf["materials"][0][k] = v.clone();
        }
        let src = dir.join("quad.gltf");
        std::fs::write(&src, gltf.to_string()).unwrap();
        let dwg = dir.join("quad.dwg");
        dwg2gltf::convert_to_dwg(&src, &dwg, &WriteOptions::default()).unwrap();
        let glb = dir.join("quad.glb");
        dwg2gltf::convert(&dwg, &glb, &Options::default()).unwrap();
        let mat = &Glb::read(&glb).json["materials"][0];
        for key in ["alphaMode", "alphaCutoff"] {
            assert_eq!(mat.get(key), expect.get(key), "{mode}: {key}");
        }
        assert_eq!(
            mat["pbrMetallicRoughness"]["baseColorFactor"][3], 1.0,
            "{mode}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn obj_and_stl_inputs() {
    let dir = tempdir("objstl");
    std::fs::write(dir.join("m.mtl"), "newmtl blue\nKd 0.2 0.4 0.6\n").unwrap();
    std::fs::write(
        dir.join("q.obj"),
        "mtllib m.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nusemtl blue\nf 1 2 3 4\n",
    )
    .unwrap();
    let options = WriteOptions::default();
    let stats = dwg2gltf::convert_to_dwg(&dir.join("q.obj"), &dir.join("q.dwg"), &options).unwrap();
    assert_eq!((stats.meshes, stats.faces, stats.materials), (1, 1, 1));
    let back =
        dwg2gltf::convert(&dir.join("q.dwg"), &dir.join("q.glb"), &Options::default()).unwrap();
    assert_eq!(back.triangles, 2); // the quad stays one MESH face
    let out = Glb::read(&dir.join("q.glb"));
    let factor = &out.json["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"];
    for (k, c) in [0.2, 0.4, 0.6].into_iter().enumerate() {
        // 8-bit sRGB in the DWG
        let expect = srgb_to_linear((c * 255.0f64).round() / 255.0);
        assert!(
            (factor[k].as_f64().unwrap() - expect).abs() < 1e-4,
            "{factor}"
        );
    }

    let mut stl = vec![0u8; 80];
    stl.extend(2u32.to_le_bytes());
    for tri in [
        [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        [1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0],
    ] {
        stl.extend([0u8; 12]);
        stl.extend(tri.iter().flat_map(|f| f.to_le_bytes()));
        stl.extend([0, 0]);
    }
    std::fs::write(dir.join("t.stl"), stl).unwrap();
    let stats = dwg2gltf::convert_to_dwg(&dir.join("t.stl"), &dir.join("t.dwg"), &options).unwrap();
    assert_eq!((stats.meshes, stats.faces, stats.materials), (1, 2, 0));
    let back =
        dwg2gltf::convert(&dir.join("t.dwg"), &dir.join("t.glb"), &Options::default()).unwrap();
    assert_eq!(back.triangles, 2);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A `side` x `side` grid of quads with normals and UVs as one MESH on its
/// own layer with a MATERIAL, encoded and read back. Every vertex has full
/// precision coordinates (no default-relative shortcuts), so the entity
/// takes at least 24 bytes per vertex.
fn grid_mesh_round_trip(side: u32) {
    use dwg2gltf::dwg_writer::{DwgBuilder, MeshData, Style};
    use dwg2gltf::ofml;
    let n = side as usize;
    let vertices: Vec<[f64; 3]> = (0..n * n)
        .map(|i| {
            let (x, y) = ((i % n) as f64, (i / n) as f64);
            [
                x * 0.731 + 0.017,
                y * 0.593 + 0.029,
                (x * 0.37).sin() + (y * 0.21).cos(),
            ]
        })
        .collect();
    let mut faces = vec![];
    for y in 0..side - 1 {
        for x in 0..side - 1 {
            let v = y * side + x;
            faces.extend([4, v, v + 1, v + side + 1, v + side]);
        }
    }
    let normals: Vec<[f64; 3]> = (0..n * n)
        .map(|i| {
            let a = i as f64 * 0.001;
            [a.sin() * 0.6, a.cos() * 0.6, 0.8]
        })
        .collect();
    let uvs: Vec<[f64; 2]> = (0..n * n)
        .map(|i| [(i % n) as f64 / n as f64, (i / n) as f64 / n as f64])
        .collect();
    let uv_bytes: Vec<u8> = uvs.iter().flatten().flat_map(|c| c.to_le_bytes()).collect();
    for (name, version) in DwgVersion::NAMES {
        let (bytes, layer, material) = {
            let mut b = DwgBuilder::new(version, 6).unwrap();
            let layer = b.layer("grid", [10, 20, 30]).unwrap();
            let material = b.material("grid", [40, 50, 60], 1.0).unwrap();
            let ms = b.model_space();
            b.mesh(
                ms,
                &MeshData {
                    vertices: &vertices,
                    faces: &faces,
                    normals: Some(&normals),
                    uvs: Some(&uvs),
                    double_sided: Some(true),
                },
                Style {
                    layer,
                    material: Some(material),
                },
            )
            .unwrap();
            (b.encode().unwrap(), layer, material)
        };
        let drawing = dwg2gltf::dwg::read_bytes(bytes, name).unwrap();
        let get = |h| drawing.objects.iter().find(|o| o.handle == h);
        assert!(
            matches!(get(layer).map(|o| &o.data), Some(Data::Layer(l)) if l.name == "grid"),
            "{name}: layer"
        );
        assert!(
            matches!(get(material).map(|o| &o.data), Some(Data::Material(m)) if m.name == "grid"),
            "{name}: material"
        );
        let meshes: Vec<_> = drawing
            .objects
            .iter()
            .filter(|o| o.kind == "MESH")
            .collect();
        assert_eq!(meshes.len(), 1, "{name}");
        let Data::Entity(e) = &meshes[0].data else {
            panic!("{name}: MESH without entity data");
        };
        // the handles come last in the object: lost when the object grows
        // past 0x7fff bytes and is moved short
        assert_eq!(e.layer, layer, "{name}: MESH layer");
        assert_eq!(
            (e.material_flags, e.material_refs),
            (3, [material, 0]),
            "{name}: MESH material"
        );
        let dwg2gltf::dwg::Shape::Mesh {
            vertices: back_vertices,
            faces: back_faces,
        } = &e.shape
        else {
            panic!("{name}: MESH shape {:?}", e.shape);
        };
        assert_eq!(back_vertices.len(), vertices.len(), "{name}: vertices");
        assert!(back_vertices == &vertices, "{name}: vertex coordinates");
        assert_eq!(back_faces.len(), faces.len(), "{name}: face values");
        assert!(back_faces == &faces, "{name}: faces");
        // the extension dictionary with the normals and the UVs
        let Some(Data::Dictionary(items)) = get(meshes[0].xdic).map(|o| &o.data) else {
            panic!("{name}: no extension dictionary");
        };
        let record = |key: &str| {
            let h = items.iter().find(|(k, _)| k == key).map(|&(_, h)| h);
            match h.and_then(get).map(|o| &o.data) {
                Some(Data::XRecord(values)) => values,
                _ => panic!("{name}: no {key}"),
            }
        };
        let back_uvs: Vec<u8> = record(ofml::TEX_COORDS)
            .iter()
            .flat_map(|(_, v)| match v {
                dwg2gltf::dwg::XValue::Binary(b) => b.clone(),
                other => panic!("{name}: UV value {other:?}"),
            })
            .collect();
        assert!(back_uvs == uv_bytes, "{name}: UVs");
        let back_normals: Vec<f64> = record(ofml::VERTEX_NORMALS)
            .iter()
            .map(|(_, v)| match v {
                dwg2gltf::dwg::XValue::Real(r) => *r,
                other => panic!("{name}: normal value {other:?}"),
            })
            .collect();
        assert!(
            back_normals == normals.iter().flatten().copied().collect::<Vec<f64>>(),
            "{name}: normals"
        );
        assert_eq!(
            record(ofml::DOUBLE_SIDED),
            &vec![(290, dwg2gltf::dwg::XValue::Int(1))],
            "{name}: double sided"
        );
    }
}

/// MESHes of 3249 to 4096 vertices: each object is more than 0x7fff bytes
/// (at least 78 KB of coordinates), so the encoder widens the size field and
/// moves the object by 2 bytes. It used to move 3 bytes too few, which cut
/// off the end of the handle stream (layer and material). Several sizes, so
/// that the object ends at different bit offsets.
#[test]
fn mesh_object_over_0x7fff_bytes_keeps_its_handles() {
    for side in 57..=64 {
        grid_mesh_round_trip(side);
    }
}

/// A MESH beyond the encoder's former sanity bounds: 67600 vertices (more
/// than 65534 points), 335405 face values and 134680 creases (more than
/// 0xff00 vector values), 134680 edges (more than 20000 repeats). Real
/// drawings have meshes this big; the encoder refused them.
#[test]
fn mesh_beyond_the_former_encoder_count_limits() {
    grid_mesh_round_trip(260);
}

/// DWG's CRC-16 (reflected 0xA001) as the header and classes sections use it.
fn crc16(data: &[u8], seed: u16) -> u16 {
    data.iter().fold(seed, |mut crc, &b| {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                crc >> 1 ^ 0xA001
            } else {
                crc >> 1
            };
        }
        crc
    })
}

/// A reader of an R2004+ LZ77 stream (as LibreDWG's
/// decompress_R2004_section reads it).
struct Lz77<'a> {
    src: &'a [u8],
    pos: usize,
    out: Vec<u8>,
}

impl Lz77<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.src.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    /// A count of `low` (the opcode bits) plus 0xFF per zero byte plus the
    /// first non-zero byte, if `low` is 0.
    fn count(&mut self, low: u32, bits: u32) -> Option<u32> {
        if low != 0 {
            return Some(low);
        }
        let mut n = 0;
        loop {
            match self.byte()? {
                0 => n += 0xFF,
                b => return Some(n + b as u32 + bits),
            }
        }
    }

    /// Copies `n` literal bytes and returns the next opcode.
    fn literal(&mut self, n: u32) -> Option<u8> {
        for _ in 0..n {
            let b = self.byte()?;
            self.out.push(b);
        }
        self.byte()
    }

    fn two_byte_offset(&mut self, offset: &mut usize, plus: usize) -> Option<u8> {
        let (first, second) = (self.byte()?, self.byte()?);
        *offset |= (first >> 2) as usize | (second as usize) << 6;
        *offset += plus;
        Some(first)
    }
}

/// An R2004+ section page decompressed to `size` bytes, or None if `src`
/// is no valid LZ77 stream.
fn decompress_page(src: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut z = Lz77 {
        src,
        pos: 0,
        out: Vec::with_capacity(size),
    };
    let mut op = z.byte()?;
    if op & 0xF0 == 0 {
        let n = z.count(op as u32 & 0xF, 0xF)? + 3;
        op = z.literal(n)?;
    }
    while op != 0x11 && z.out.len() < size {
        let mut offset = 0;
        let bytes = match op {
            0x40.. => {
                let op2 = z.byte()?;
                offset = ((op as usize >> 2) & 3 | (op2 as usize) << 2) + 1;
                (op >> 4) as u32 - 1
            }
            0x20..=0x3F => {
                let n = z.count(op as u32 & 0x1F, 0x1F)? + 2;
                op = z.two_byte_offset(&mut offset, 1)?;
                n
            }
            0x10 | 0x12..=0x1F => {
                let n = z.count(op as u32 & 7, 7)? + 2;
                offset = (op as usize & 8) << 11;
                op = z.two_byte_offset(&mut offset, 0x4000)?;
                n
            }
            _ => return None,
        };
        let start = z.out.len().checked_sub(offset)?;
        if z.out.len() + bytes as usize > size {
            return None;
        }
        for i in 0..bytes as usize {
            let b = z.out[start + i];
            z.out.push(b);
        }
        let mut n = op as u32 & 3;
        if n == 0 {
            op = z.byte()?;
            if op & 0xF0 == 0 {
                n = z.count(op as u32 & 0xF, 0xF)? + 3;
            }
        }
        if n > 0 {
            op = z.literal(n)?;
        }
    }
    // 0x11 ends the stream, unless the page is full first
    (op == 0x11 || z.out.len() == size).then(|| {
        z.out.resize(size, 0);
        z.out
    })
}

/// The data pages of an R2004+ file, decompressed where they are LZ77
/// streams: every 32-byte data page header (XOR-encrypted with its file
/// offset), followed by its compressed data.
fn data_pages(file: &[u8]) -> Vec<Vec<u8>> {
    let rl = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
    (0x100..file.len().saturating_sub(32))
        .filter_map(|at| {
            let mask = 0x4164_536B ^ at as u32;
            if rl(at) ^ mask != 0x4163_043B {
                return None;
            }
            let data_size = (rl(at + 8) ^ mask) as usize;
            let data = file.get(at + 32..at + 32 + data_size)?;
            // the sections' max_decomp_size (the page size field is the
            // page's size in the file)
            decompress_page(data, 0x7400)
        })
        .collect()
}

/// The header variables and classes sections as ODA-based readers and
/// AutoCAD read them: sentinel, RL size, RL high size word (0), size bytes of
/// data, CRC-16 over size, high word and data, end sentinel. ODA refused
/// every file with "CRC does not match" when the size counted the high word.
fn assert_sections_as_oda_reads_them(name: &str, file: &[u8]) {
    const SECTIONS: [(&str, &str, &str); 2] = [
        (
            "header",
            "cf7b1f23fdde38a95f7c68b84e6d335f",
            "3084e0dc0221c756a0839747b192cca0",
        ),
        (
            "classes",
            "8da1c4b8c4a9f8c5c0dcf45fe7cfb68a",
            "725e3b473b56073a3f230ba018304975",
        ),
    ];
    let hex = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    };
    let rl = |d: &[u8], at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize;
    let pages = data_pages(file);
    for (section, begin, end) in SECTIONS {
        // the section in its decompressed page, else in the file itself
        // (a page stored uncompressed; no data page is encrypted)
        let begin = hex(begin);
        let find = |d: &[u8]| d.windows(16).position(|w| w == begin);
        let (data, at) = pages
            .iter()
            .map(Vec::as_slice)
            .chain([file])
            .find_map(|d| Some((d, find(d)?)))
            .unwrap_or_else(|| panic!("{name}: no {section} section"));
        let at = at + 16;
        let size = rl(data, at);
        assert_eq!(rl(data, at + 4), 0, "{name}: {section} high size word");
        let crc_at = at + 8 + size;
        let stored = u16::from_le_bytes([data[crc_at], data[crc_at + 1]]);
        assert_eq!(
            stored,
            crc16(&data[at..crc_at], 0xC0C1),
            "{name}: {section} CRC"
        );
        assert_eq!(
            &data[crc_at + 2..crc_at + 18],
            &hex(end)[..],
            "{name}: {section} end"
        );
    }
}

#[test]
fn header_and_classes_sections_as_oda_reads_them() {
    let dir = tempdir("sections");
    let src = dir.join("quad.gltf");
    std::fs::write(&src, quad_gltf(b"\x89PNG\r\n\x1a\nnot really an image")).unwrap();
    for (name, version) in DwgVersion::NAMES {
        let dwg = dir.join(format!("quad_{name}.dwg"));
        let options = WriteOptions {
            version,
            ..WriteOptions::default()
        };
        dwg2gltf::convert_to_dwg(&src, &dwg, &options).unwrap();
        assert_sections_as_oda_reads_them(name, &std::fs::read(&dwg).unwrap());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same for the single-block DWG that `--format dwg` and `--with-dwg`
/// write (here of a drawing written from the quad).
#[test]
fn single_block_dwg_sections_as_oda_reads_them() {
    let dir = tempdir("single-block-sections");
    let src = dir.join("quad.gltf");
    std::fs::write(&src, quad_gltf(b"\x89PNG\r\n\x1a\nnot really an image")).unwrap();
    let quad = dir.join("quad.dwg");
    dwg2gltf::convert_to_dwg(&src, &quad, &WriteOptions::default()).unwrap();
    let single = dir.join("single.dwg");
    let options = dwg2gltf::Options {
        units: Some(6),
        lines: false,
        block_origin: true,
        ..dwg2gltf::Options::default()
    };
    dwg2gltf::convert(&quad, &single, &options).unwrap();
    assert_sections_as_oda_reads_them("single block", &std::fs::read(&single).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

/// The UVs of quad `i` in [`uv_quads_gltf`], as glTF stores them (v down).
fn quad_uvs(i: usize) -> [[f32; 2]; 4] {
    let i = i as f32;
    [
        [0.25, 0.125],
        [0.75 + i, 0.125],
        [0.75 + i, 0.5],
        [0.25, 0.625],
    ]
}

/// A glTF of one mesh with a unit quad per entry of `with_uv` (quad `i` at
/// x = 2i), all with one untextured material; the quads whose entry is
/// true have TEXCOORD_0 ([`quad_uvs`]).
fn uv_quads_gltf(with_uv: &[bool]) -> String {
    let f32s = |v: &[f32]| v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
    let (mut bin, mut accessors, mut views, mut prims) = (vec![], vec![], vec![], vec![]);
    let mut add = |bin: &mut Vec<u8>, data: Vec<u8>, acc: Value| {
        views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": data.len()}));
        bin.extend(data);
        let mut acc = acc;
        acc["bufferView"] = json!(views.len() - 1);
        accessors.push(acc);
        accessors.len() - 1
    };
    for (i, &uv) in with_uv.iter().enumerate() {
        let x = 2.0 * i as f32;
        let corners = [
            [x, 0.0, 0.0],
            [x + 1.0, 0.0, 0.0],
            [x + 1.0, 1.0, 0.0],
            [x, 1.0, 0.0],
        ];
        let pos = f32s(&corners.concat());
        let max = [x + 1.0, 1.0, 0.0];
        let position = add(
            &mut bin,
            pos,
            json!({"componentType": 5126, "count": 4, "type": "VEC3", "min": [x, 0, 0], "max": max}),
        );
        let normal = add(
            &mut bin,
            f32s(&[0.0, 0.0, 1.0].repeat(4)),
            json!({"componentType": 5126, "count": 4, "type": "VEC3"}),
        );
        let mut attributes = json!({"POSITION": position, "NORMAL": normal});
        if uv {
            let data = f32s(&quad_uvs(i).concat());
            let t = add(
                &mut bin,
                data,
                json!({"componentType": 5126, "count": 4, "type": "VEC2"}),
            );
            attributes["TEXCOORD_0"] = json!(t);
        }
        let indices = add(
            &mut bin,
            [0u16, 1, 2, 0, 2, 3, 0, 0]
                .iter()
                .flat_map(|i| i.to_le_bytes())
                .collect(),
            json!({"componentType": 5123, "count": 6, "type": "SCALAR"}),
        );
        prims.push(json!({"attributes": attributes, "indices": indices, "material": 0}));
    }
    json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": "quads", "mesh": 0}],
        "meshes": [{"name": "quads", "primitives": prims}],
        "materials": [{"name": "oak",
            "pbrMetallicRoughness": {"baseColorFactor": [0.6, 0.4, 0.2, 1]}}],
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": bin.len(),
            "uri": format!("data:application/octet-stream;base64,{}", b64(&bin))}]
    })
    .to_string()
}

/// Per MESH of the drawing, in file order, its EDWG_TEX_COORDS_2D pairs.
fn mesh_tex_coords(dwg: &Path) -> Vec<Option<Vec<[f64; 2]>>> {
    let drawing = dwg2gltf::dwg::read(dwg).unwrap();
    let get = |h| drawing.objects.iter().find(|o| o.handle == h);
    drawing
        .objects
        .iter()
        .filter(|o| o.kind == "MESH")
        .map(|mesh| {
            let Some(Data::Dictionary(items)) = get(mesh.xdic).map(|o| &o.data) else {
                return None;
            };
            let h = items
                .iter()
                .find(|(k, _)| k == dwg2gltf::ofml::TEX_COORDS)?
                .1;
            let Some(Data::XRecord(values)) = get(h).map(|o| &o.data) else {
                panic!("{} is not an XRECORD", dwg2gltf::ofml::TEX_COORDS);
            };
            let bytes: Vec<u8> = values
                .iter()
                .flat_map(|(_, v)| match v {
                    dwg2gltf::dwg::XValue::Binary(b) => b.clone(),
                    other => panic!("UV value {other:?}"),
                })
                .collect();
            Some(
                bytes
                    .chunks_exact(16)
                    .map(|c| {
                        let f = |b: &[u8]| f64::from_le_bytes(b.try_into().unwrap());
                        [f(&c[..8]), f(&c[8..])]
                    })
                    .collect(),
            )
        })
        .collect()
}

/// UVs of an untextured material are written only with `keep_uvs`, then
/// as for a textured one: (u, 1 - v), v upwards.
#[test]
fn keep_uvs_writes_uvs_of_untextured_materials() {
    let dir = tempdir("keep-uvs");
    let src = dir.join("quads.gltf");
    std::fs::write(&src, uv_quads_gltf(&[true])).unwrap();
    let (plain, kept) = (dir.join("plain.dwg"), dir.join("kept.dwg"));
    let stats = dwg2gltf::convert_to_dwg(&src, &plain, &WriteOptions::default()).unwrap();
    assert_eq!((stats.meshes, stats.textures), (1, 0));
    assert_eq!(mesh_tex_coords(&plain), [None]);
    let keep = WriteOptions {
        keep_uvs: true,
        ..WriteOptions::default()
    };
    dwg2gltf::convert_to_dwg(&src, &kept, &keep).unwrap();
    let want: Vec<[f64; 2]> = quad_uvs(0)
        .iter()
        .map(|&[u, v]| [u as f64, 1.0 - v as f64])
        .collect();
    assert_eq!(mesh_tex_coords(&kept), [Some(want)]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The TEXCOORD_0 of the only primitive of a glTF, as the reader decodes it.
fn glb_uvs(path: &Path) -> Option<Vec<[f32; 2]>> {
    let scene = dwg2gltf::input::load(path).unwrap();
    let uvs = scene.meshes[0].primitives[0].uvs.as_ref()?;
    Some(uvs.iter().map(|uv| uv.map(|c| c as f32)).collect())
}

/// glTF -> DWG with `keep_uvs` -> glTF with `glb_uvs`: an untextured mesh
/// gets the input's UVs back, also compressed. Without stored UVs or without
/// the option it gets none.
#[test]
fn stored_uvs_of_untextured_meshes_reach_the_gltf() {
    let dir = tempdir("uvs-untextured");
    let src = dir.join("quads.gltf");
    std::fs::write(&src, uv_quads_gltf(&[true])).unwrap();
    let want = quad_uvs(0);
    for keep_uvs in [false, true] {
        let dwg = dir.join(format!("{keep_uvs}.dwg"));
        let options = WriteOptions {
            keep_uvs,
            ..WriteOptions::default()
        };
        dwg2gltf::convert_to_dwg(&src, &dwg, &options).unwrap();
        for (compress, glb_uvs_on) in [(false, true), (true, true), (false, false)] {
            let glb = dwg.with_extension(format!("{compress}-{glb_uvs_on}.glb"));
            let options = Options {
                compress,
                glb_uvs: glb_uvs_on,
                ..Options::default()
            };
            dwg2gltf::convert(&dwg, &glb, &options).unwrap();
            let got = glb_uvs(&glb);
            if !keep_uvs || !glb_uvs_on {
                assert_eq!(got, None);
                continue;
            }
            // compression reorders the vertices
            let sorted = |uvs: &[[f32; 2]]| {
                let mut v = uvs.to_vec();
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                v
            };
            assert_eq!(sorted(&got.unwrap()), sorted(&want), "compress {compress}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The options the command line sets for `--format obj`, and `obj_uvs`.
fn obj_options(obj_uvs: bool) -> Options {
    Options {
        units: Some(6),
        lines: false,
        block_origin: true,
        obj_uvs,
        ..Options::default()
    }
}

/// `dwg` converted to `name` (`.obj` or `.geo`) in its folder, as text.
fn ofml_text(dwg: &Path, name: &str, obj_uvs: bool) -> String {
    let dst = dwg.with_file_name(name);
    dwg2gltf::convert(dwg, &dst, &obj_options(obj_uvs)).unwrap();
    std::fs::read_to_string(dst).unwrap()
}

/// The lines of `text` that start with `tag` and a space, without it.
fn tagged<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    text.lines()
        .filter_map(|l| l.strip_prefix(tag)?.strip_prefix(' '))
        .collect()
}

/// glTF -> DWG with `keep_uvs` -> OBJ with `obj_uvs`: each vertex's `vt` is
/// the UV stored in the DWG, printed as `v` is; the rest of the OBJ is the
/// OBJ without `obj_uvs`, and so is the GEO.
#[test]
fn obj_uvs_writes_the_stored_uvs_as_vt() {
    let dir = tempdir("obj-uvs");
    let src = dir.join("quads.gltf");
    std::fs::write(&src, uv_quads_gltf(&[true, true])).unwrap();
    let (plain, kept) = (dir.join("plain.dwg"), dir.join("kept.dwg"));
    dwg2gltf::convert_to_dwg(&src, &plain, &WriteOptions::default()).unwrap();
    let keep = WriteOptions {
        keep_uvs: true,
        ..WriteOptions::default()
    };
    dwg2gltf::convert_to_dwg(&src, &kept, &keep).unwrap();

    let obj = ofml_text(&kept, "kept.obj", true);
    let (v, vt, f) = (tagged(&obj, "v"), tagged(&obj, "vt"), tagged(&obj, "f"));
    assert_eq!((v.len(), vt.len(), f.len()), (8, 8, 4), "{obj}");
    // the OBJ is Y-up as the glTF: its positions are the glTF's
    let corners: Vec<(String, String)> = (0..2)
        .flat_map(|i| {
            let x = 2.0 * i as f64;
            let pos = [[x, 0.0], [x + 1.0, 0.0], [x + 1.0, 1.0], [x, 1.0]];
            pos.into_iter().zip(quad_uvs(i)).map(|(p, [u, w])| {
                let v = format!("{:.6} {:.6} 0.000000", p[0], p[1]);
                (v, format!("{:.6} {:.6}", u, 1.0 - w as f64))
            })
        })
        .collect();
    for face in &f {
        for corner in face.split(' ') {
            let [a, t, n]: [usize; 3] = corner
                .split('/')
                .map(|k| k.parse().unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert!(a == t && t == n, "{face}");
            let want = corners.iter().find(|(p, _)| *p == v[a - 1]).unwrap();
            assert_eq!(vt[t - 1], want.1, "{}", v[a - 1]);
        }
    }
    // without vt lines and with f a//n faces, the OBJ without obj_uvs
    let stripped: String = obj
        .lines()
        .filter(|l| !l.starts_with("vt "))
        .map(|l| match l.strip_prefix("f ") {
            Some(face) => {
                let corners: Vec<String> = face
                    .split(' ')
                    .map(|c| {
                        let k: Vec<&str> = c.split('/').collect();
                        format!("{}//{}", k[0], k[2])
                    })
                    .collect();
                format!("f {}\n", corners.join(" "))
            }
            None => format!("{l}\n"),
        })
        .collect();
    let without = ofml_text(&kept, "kept-plain.obj", false);
    assert_eq!(stripped, without);
    assert!(tagged(&without, "vt").is_empty() && without.contains("//"));
    // a DWG without stored UVs: the same OBJ with obj_uvs as without
    let plain_obj = ofml_text(&plain, "plain.obj", false);
    assert!(tagged(&plain_obj, "vt").is_empty());
    assert_eq!(ofml_text(&plain, "plain-uvs.obj", true), plain_obj);
    // the GEO is the same with and without stored UVs, obj_uvs or not
    let geo = ofml_text(&plain, "plain.geo", false);
    for (dwg, obj_uvs) in [(&kept, false), (&kept, true), (&plain, true)] {
        assert_eq!(ofml_text(dwg, "other.geo", obj_uvs), geo, "{obj_uvs}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A triangle without stored UVs: the OBJ is written as without
/// `obj_uvs`, no `vt` at all.
#[test]
fn obj_uvs_needs_stored_uvs_on_every_triangle() {
    let dir = tempdir("obj-uvs-partial");
    let src = dir.join("quads.gltf");
    std::fs::write(&src, uv_quads_gltf(&[true, false])).unwrap();
    let dwg = dir.join("partial.dwg");
    let keep = WriteOptions {
        keep_uvs: true,
        ..WriteOptions::default()
    };
    dwg2gltf::convert_to_dwg(&src, &dwg, &keep).unwrap();
    let stored = mesh_tex_coords(&dwg);
    assert_eq!(stored.len(), 2);
    assert!(stored[0].is_some() && stored[1].is_none());
    let obj = ofml_text(&dwg, "partial.obj", true);
    assert!(tagged(&obj, "vt").is_empty(), "{obj}");
    assert_eq!(obj, ofml_text(&dwg, "partial-plain.obj", false));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The two options on the command line, with the warning for an OBJ
/// written without `vt`, and `--obj-uvs` refused for other formats.
#[test]
fn keep_uvs_and_obj_uvs_on_the_command_line() {
    use std::process::Command;
    let dir = tempdir("uv-cli");
    let run = |exe: &str, args: &[&str]| {
        Command::new(exe)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap()
    };
    let (gltf2dwg, dwg2gltf) = (
        env!("CARGO_BIN_EXE_gltf2dwg"),
        env!("CARGO_BIN_EXE_dwg2gltf"),
    );
    std::fs::write(dir.join("full.gltf"), uv_quads_gltf(&[true, true])).unwrap();
    std::fs::write(dir.join("partial.gltf"), uv_quads_gltf(&[false, true])).unwrap();
    for name in ["full", "partial"] {
        let out = run(gltf2dwg, &[&format!("{name}.gltf"), "--keep-uvs"]);
        assert!(out.status.success(), "{out:?}");
    }
    let full = run(dwg2gltf, &["full.dwg", "--format", "obj", "--obj-uvs"]);
    assert!(full.status.success(), "{full:?}");
    assert!(full.stderr.is_empty(), "{full:?}");
    let text = std::fs::read_to_string(dir.join("full.obj")).unwrap();
    assert_eq!(tagged(&text, "vt").len(), tagged(&text, "v").len());
    assert!(tagged(&text, "f").iter().all(|f| !f.contains("//")));

    let partial = run(dwg2gltf, &["partial.dwg", "-o", "partial.obj", "--obj-uvs"]);
    assert!(partial.status.success(), "{partial:?}");
    let stderr = String::from_utf8_lossy(&partial.stderr);
    assert!(
        stderr.contains("warning: partial.obj: not every triangle has stored UVs"),
        "{stderr}"
    );
    let text = std::fs::read_to_string(dir.join("partial.obj")).unwrap();
    assert!(tagged(&text, "vt").is_empty());

    for format in ["glb", "gltf", "geo", "dwg", "egms"] {
        let out = run(dwg2gltf, &["full.dwg", "--format", format, "--obj-uvs"]);
        assert_eq!(out.status.code(), Some(2), "{format}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--obj-uvs"),
            "{format}: {out:?}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
