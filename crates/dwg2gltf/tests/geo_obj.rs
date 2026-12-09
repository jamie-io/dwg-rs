// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! `.geo` and `.obj` output, chosen by the output file's extension.

use dwg2gltf::dwg::{Data, Handle, Shape};
use dwg2gltf::{Converter, Document, Options};

mod common;
use common::{Doc, tempdir};

fn geo_opts() -> Options {
    Options {
        units: Some(6),
        lines: false,
        block_origin: true,
        ..Options::default()
    }
}

fn square_face() -> Shape {
    Shape::Face3d([
        [0.0, 0.0, 0.0],
        [1000.0, 0.0, 0.0],
        [1000.0, 1000.0, 0.0],
        [0.0, 1000.0, 0.0],
    ])
}

fn insert(block: Handle, x: f64) -> Shape {
    Shape::Insert {
        block,
        ins_pt: [x, 0.0, 0.0],
        scale: [1.0; 3],
        rotation: 0.0,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    }
}

/// One 3DFACE in model space.
fn face_document() -> Document {
    let mut doc = Doc::new(6);
    let model = doc.model;
    doc.put(model, "3DFACE", square_face());
    Document::new(doc.drawing, None)
}

/// A series DWG: empty model space, one block per article that nothing
/// inserts; the articles share an inserted PART.
fn series_doc() -> Doc {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", square_face());
    let a = doc.block("Chair A", [0.0; 3]);
    doc.put(a, "3DFACE", square_face());
    doc.put(a, "INSERT", insert(part, 2000.0));
    // the same file name as "Chair A" on case-insensitive file systems
    let b = doc.block("chair a", [0.0; 3]);
    doc.put(b, "3DFACE", square_face());
    doc.block("EMPTY", [0.0; 3]);
    let anon = doc.block("*U1", [0.0; 3]);
    doc.put(anon, "3DFACE", square_face());
    doc
}

#[test]
fn geo_file_for_model_space() {
    let document = face_document();
    let dst = tempdir().join("part.geo");
    dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap();
    let text = std::fs::read_to_string(&dst).unwrap();
    assert!(text.starts_with("4 4 1\r\n"), "{text}");
    assert!(text.ends_with("\r\n"));
    assert_eq!(text.lines().count(), 1 + 4 + 4);
}

#[test]
fn geo_file_is_never_compressed() {
    let document = face_document();
    let dir = tempdir();
    let (plain, compressed) = (dir.join("plain.geo"), dir.join("compressed.geo"));
    dwg2gltf::write_document(&document, &plain, &geo_opts()).unwrap();
    let compress = Options {
        compress: true,
        ..geo_opts()
    };
    dwg2gltf::write_document(&document, &compressed, &compress).unwrap();
    assert_eq!(
        std::fs::read_to_string(&compressed).unwrap(),
        std::fs::read_to_string(&plain).unwrap()
    );
}

#[test]
fn obj_file_has_normals() {
    let document = face_document();
    let dst = tempdir().join("part.OBJ"); // extension in any case
    dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap();
    let text = std::fs::read_to_string(&dst).unwrap();
    assert_eq!(text.lines().filter(|l| l.starts_with("v ")).count(), 4);
    assert_eq!(text.lines().filter(|l| l.starts_with("vn ")).count(), 4);
    assert_eq!(text.lines().filter(|l| l.starts_with("f ")).count(), 2);
    assert!(
        text.lines()
            .filter(|l| l.starts_with("f "))
            .all(|l| l.contains("//"))
    );
}

#[test]
fn lines_only_drawing_is_empty() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    let line = Shape::Line {
        start: [0.0; 3],
        end: [2.0, 1.0, 0.0],
    };
    doc.put(model, "LINE", line);
    let document = Document::new(doc.drawing, None);
    let dst = tempdir().join("lines.geo");
    let _ = std::fs::remove_file(&dst);
    let err = dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap_err();
    assert!(matches!(err, dwg2gltf::Error::Empty(_)));
    assert!(!dst.exists());
    let allow = Options {
        allow_empty: true,
        ..geo_opts()
    };
    dwg2gltf::write_document(&document, &dst, &allow).unwrap();
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "0 0 1\r\n");
}

#[test]
fn series_writes_one_geo_per_block() {
    let doc = Document::new(series_doc().drawing, None);
    let dir = tempdir().join("series-geo");
    let stats = dwg2gltf::write_series(&doc, &dir, "geo", &[], &geo_opts()).unwrap();
    let files: Vec<_> = stats
        .written
        .iter()
        .map(|(n, p)| (n.as_str(), p.clone()))
        .collect();
    assert_eq!(
        files,
        [
            ("PART", dir.join("PART.geo")),
            ("Chair A", dir.join("Chair A.geo")),
            ("chair a", dir.join("chair a~2.geo"))
        ]
    );
    // Chair A: its own face and the inserted PART, flattened
    let text = std::fs::read_to_string(&files[1].1).unwrap();
    assert!(text.starts_with("8 8 1\r\n"), "{text}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn block_origin_keeps_the_block_coordinates() {
    // block "A" with base point (5, 0, 0) and a unit face from x = 0 to 1
    let mut doc = Doc::new(6);
    let blk = doc.block("A", [5.0, 0.0, 0.0]);
    let face = Shape::Face3d([
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
    ]);
    doc.put(blk, "3DFACE", face);
    let document = Document::new(doc.drawing, None);
    let block = document
        .objects
        .iter()
        .position(|o| o.handle == blk)
        .unwrap();
    let x_range = |options: Options| {
        let (gltf, _) = Converter::new(&document, options).run_block(block);
        let mesh = dwg2gltf::flat::flatten(&gltf.unwrap());
        let xs = mesh.positions.iter().map(|p| p[0]);
        let lo = xs.clone().fold(f64::INFINITY, f64::min);
        let hi = xs.fold(f64::NEG_INFINITY, f64::max);
        (lo, hi)
    };
    assert_eq!(x_range(geo_opts()), (0.0, 1.0));
    assert_eq!(
        x_range(Options {
            block_origin: false,
            ..geo_opts()
        }),
        (-5.0, -4.0)
    );
}

#[test]
fn lines_are_never_written_to_geo() {
    let mut doc = Doc::new(6);
    let model = doc.model;
    let line = Shape::Line {
        start: [0.0; 3],
        end: [2.0, 1.0, 0.0],
    };
    doc.put(model, "LINE", line);
    let document = Document::new(doc.drawing, None);
    let dst = tempdir().join("with-lines.geo");
    let _ = std::fs::remove_file(&dst);
    let with_lines = Options {
        lines: true,
        ..geo_opts()
    };
    let err = dwg2gltf::write_document(&document, &dst, &with_lines).unwrap_err();
    assert!(matches!(err, dwg2gltf::Error::Empty(_)));
    assert!(!dst.exists());
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn block_name(doc: &Document, block: usize) -> String {
    match &doc.objects[block].data {
        Data::BlockHeader(b) => b.name.clone(),
        _ => unreachable!(),
    }
}

#[test]
fn named_blocks_include_inserted_ones() {
    let doc = Document::new(series_doc().drawing, None);
    let listed: Vec<String> = doc
        .named_blocks()
        .iter()
        .map(|&i| block_name(&doc, i))
        .collect();
    assert_eq!(listed, ["PART", "Chair A", "chair a"]); // not EMPTY, not *U1
}

#[test]
fn chosen_blocks_are_written_whether_inserted_or_not() {
    let doc = Document::new(series_doc().drawing, None);
    let dir = tempdir().join("chosen");
    // given twice and in another case: once
    let stats =
        dwg2gltf::write_series(&doc, &dir, "geo", &names(&["part", "PART"]), &geo_opts()).unwrap();
    assert_eq!(stats.written.len(), 1);
    assert_eq!(stats.written[0].1, dir.join("PART.geo"));
}

#[test]
fn a_chosen_block_without_content_is_listed_not_failed() {
    let doc = Document::new(series_doc().drawing, None);
    let dir = tempdir().join("empty");
    let stats =
        dwg2gltf::write_series(&doc, &dir, "geo", &names(&["EMPTY", "PART"]), &geo_opts()).unwrap();
    assert_eq!(stats.empty, ["EMPTY"]);
    assert_eq!(stats.written.len(), 1);
}

#[test]
fn an_unknown_block_is_an_error() {
    let doc = Document::new(series_doc().drawing, None);
    let err = dwg2gltf::write_series(
        &doc,
        &tempdir().join("x"),
        "geo",
        &names(&["Nope"]),
        &geo_opts(),
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "no block named \"Nope\" in the drawing (--list-blocks shows them)"
    );
}

/// A block with its base point at x = 1e200, inserted with scale 1e200:
/// every number in the drawing is finite, the instance's translation
/// (-scale times base point) is not.
fn overflowing_document() -> Document {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [1e200, 0.0, 0.0]);
    doc.put(part, "3DFACE", square_face());
    let model = doc.model;
    let huge = Shape::Insert {
        block: part,
        ins_pt: [0.0; 3],
        scale: [1e200; 3],
        rotation: 0.0,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    };
    doc.put(model, "INSERT", huge);
    Document::new(doc.drawing, None)
}

#[test]
fn non_finite_geometry_is_an_error_not_a_file() {
    let document = overflowing_document();
    for name in ["overflow.geo", "overflow.obj", "overflow.glb"] {
        let dst = tempdir().join(name);
        let _ = std::fs::remove_file(&dst);
        let err = dwg2gltf::write_document(&document, &dst, &geo_opts()).unwrap_err();
        assert!(matches!(err, dwg2gltf::Error::NonFinite), "{name}: {err}");
        assert!(!dst.exists(), "{name}");
        assert_eq!(
            err.to_string(),
            "non-finite number in the converted geometry"
        );
    }
}

/// The MESHes of a written DWG (vertices, faces as vertex count and
/// indices, the vertex normals record) and its INSUNITS.
type DwgMesh = (Vec<[f64; 3]>, Vec<u32>, Vec<f64>);

fn dwg_meshes(path: &std::path::Path) -> (i32, Vec<DwgMesh>) {
    use dwg2gltf::dwg::XValue;
    let drawing = dwg2gltf::dwg::read(path).unwrap();
    let get = |h: Handle| drawing.objects.iter().find(|o| o.handle == h);
    let meshes = drawing
        .objects
        .iter()
        .filter(|o| o.kind == "MESH")
        .map(|o| {
            let Data::Entity(e) = &o.data else {
                panic!("MESH without entity data")
            };
            let Shape::Mesh { vertices, faces } = &e.shape else {
                panic!("MESH shape {:?}", e.shape)
            };
            let Some(Data::Dictionary(items)) = get(o.xdic).map(|x| &x.data) else {
                panic!("MESH without extension dictionary")
            };
            let keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
            assert_eq!(keys, [dwg2gltf::ofml::VERTEX_NORMALS], "records");
            let Some(Data::XRecord(values)) = get(items[0].1).map(|x| &x.data) else {
                panic!("no normals record")
            };
            let normals = values
                .iter()
                .map(|(_, v)| match v {
                    XValue::Real(r) => *r,
                    other => panic!("normal value {other:?}"),
                })
                .collect();
            (vertices.clone(), faces.clone(), normals)
        })
        .collect();
    (drawing.insunits, meshes)
}

/// Faces of a MESH face list (vertex count, indices), as corner positions.
fn mesh_triangles(m: &DwgMesh) -> Vec<[[f64; 3]; 3]> {
    assert!(m.1.len() % 4 == 0 && m.1.iter().step_by(4).all(|&n| n == 3));
    m.1.chunks(4)
        .map(|f| [1, 2, 3].map(|k| m.0[f[k] as usize]))
        .collect()
}

fn series_with_dwg(doc: Doc, dir: &str, options: &Options) -> (std::path::PathBuf, Vec<String>) {
    let doc = Document::new(doc.drawing, None);
    let dir = tempdir().join(dir);
    let _ = std::fs::remove_dir_all(&dir);
    let with_dwg = Options {
        with_dwg: true,
        ..options.clone()
    };
    let stats = dwg2gltf::write_series(&doc, &dir, "geo", &[], &with_dwg).unwrap();
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files.len(), 2 * stats.written.len(), "{files:?}");
    (dir, files)
}

/// With `with_dwg` every block's GEO gets a DWG next to it that holds the
/// GEO's triangles once each (the GEO has both windings): one MESH with a
/// normal per vertex and nothing else on it.
#[test]
fn series_dwg_holds_the_geo_triangles_once() {
    let (dir, files) = series_with_dwg(series_doc(), "with-dwg", &geo_opts());
    assert_eq!(
        files,
        [
            "Chair A.dwg",
            "Chair A.geo",
            "PART.dwg",
            "PART.geo",
            "chair a~2.dwg",
            "chair a~2.geo"
        ]
    );
    for stem in ["Chair A", "PART", "chair a~2"] {
        let geo = std::fs::read_to_string(dir.join(format!("{stem}.geo"))).unwrap();
        let geo_faces: usize = geo.split(' ').nth(1).unwrap().parse().unwrap();
        let (units, meshes) = dwg_meshes(&dir.join(format!("{stem}.dwg")));
        assert_eq!(units, 6, "{stem}: INSUNITS meters");
        assert_eq!(meshes.len(), 1, "{stem}");
        let (vertices, _, normals) = &meshes[0];
        assert_eq!(normals.len(), 3 * vertices.len(), "{stem}");
        let tris = mesh_triangles(&meshes[0]);
        assert_eq!(2 * tris.len(), geo_faces, "{stem}");
        // no triangle twice, in either winding
        let mut keys: Vec<String> = tris
            .iter()
            .map(|t| {
                let mut c: Vec<String> = t.iter().map(|p| format!("{p:?}")).collect();
                c.sort();
                c.join(" ")
            })
            .collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), tris.len(), "{stem}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The DWG keeps the block's own coordinates (its base point is not moved
/// to the origin, as in the GEO) in meters with Z up, whether the GEO is
/// Y-up (OFML) or Z-up (`--z-up`).
#[test]
fn series_dwg_is_z_up_meters_in_block_coordinates() {
    for y_up in [true, false] {
        // block "A" with base point (5, 0, 0) and an upright face
        let mut doc = Doc::new(6);
        let blk = doc.block("A", [5.0, 0.0, 0.0]);
        let face = Shape::Face3d([
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 2.0],
            [0.0, 0.0, 2.0],
        ]);
        doc.put(blk, "3DFACE", face);
        let options = Options { y_up, ..geo_opts() };
        let (dir, _) = series_with_dwg(doc, "dwg-axes", &options);
        let (units, meshes) = dwg_meshes(&dir.join("A.dwg"));
        assert_eq!(units, 6);
        let (lo, hi) = common::bounds(&meshes[0].0);
        assert_eq!((lo, hi), ([0.0; 3], [1.0, 0.0, 2.0]), "y_up {y_up}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A mirrored INSERT (scale -1 in X) turns the faces' winding in the DWG
/// too: every face's normal by its winding agrees with its vertices'
/// normals.
#[test]
fn series_dwg_of_a_mirrored_insert_keeps_its_outside() {
    let mut doc = Doc::new(6);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", square_face());
    let m = doc.block("MIRRORED", [0.0; 3]);
    let mirrored = Shape::Insert {
        block: part,
        ins_pt: [0.0; 3],
        scale: [-1.0, 1.0, 1.0],
        rotation: 0.0,
        cols: 0,
        rows: 0,
        col_spacing: 0.0,
        row_spacing: 0.0,
    };
    doc.put(m, "INSERT", mirrored);
    let (dir, _) = series_with_dwg(doc, "dwg-mirror", &geo_opts());
    for stem in ["PART", "MIRRORED"] {
        let (_, meshes) = dwg_meshes(&dir.join(format!("{stem}.dwg")));
        let (vertices, faces, normals) = &meshes[0];
        for f in faces.chunks(4) {
            let [a, b, c] = [1, 2, 3].map(|k| vertices[f[k] as usize]);
            let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let w = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let n = [
                u[1] * w[2] - u[2] * w[1],
                u[2] * w[0] - u[0] * w[2],
                u[0] * w[1] - u[1] * w[0],
            ];
            for &v in &f[1..] {
                let vn = &normals[3 * v as usize..3 * v as usize + 3];
                let d = n[0] * vn[0] + n[1] * vn[1] + n[2] * vn[2];
                assert!(d > 0.0, "{stem}: face {f:?} against its normals");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A block with only lines (2D) or nothing gets neither a GEO nor a DWG; it
/// is listed as without geometry.
#[test]
fn series_block_with_only_lines_gets_no_dwg() {
    let mut doc = Doc::new(6);
    let plan = doc.block("PLAN", [0.0; 3]);
    let line = Shape::Line {
        start: [0.0; 3],
        end: [2.0, 1.0, 0.0],
    };
    doc.put(plan, "LINE", line);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", square_face());
    let document = Document::new(doc.drawing, None);
    let dir = tempdir().join("dwg-2d");
    let _ = std::fs::remove_dir_all(&dir);
    let options = Options {
        with_dwg: true,
        ..geo_opts()
    };
    let stats = dwg2gltf::write_series(&document, &dir, "geo", &names(&["PLAN", "PART"]), &options)
        .unwrap();
    assert_eq!(stats.empty, ["PLAN"]);
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["PART.dwg", "PART.geo"]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// More than 2^20 triangles are split into MESHes of at most 2^20 faces
/// (LibreDWG writes bigger lists as an empty MESH), none lost.
#[test]
fn dwg_above_a_million_faces_is_split() {
    let n = 726; // 2 x 725^2 = 1,051,250 triangles
    let mut mesh = dwg2gltf::flat::FlatMesh::default();
    for i in 0..n * n {
        let (x, y) = ((i % n) as f64, (i / n) as f64);
        mesh.positions.push([x * 0.001, 0.0, y * 0.001]);
        mesh.normals.push([0.0, 1.0, 0.0]);
    }
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let v = (y * n + x) as u32;
            let n = n as u32;
            mesh.triangles.push([v, v + 1, v + n + 1]);
            mesh.triangles.push([v, v + n + 1, v + n]);
        }
    }
    let dst = tempdir().join("split.dwg");
    std::fs::write(&dst, mesh.to_dwg(true).unwrap()).unwrap();
    let (_, meshes) = dwg_meshes(&dst);
    let faces: Vec<usize> = meshes.iter().map(|m| m.1.len() / 4).collect();
    assert_eq!(faces, [1 << 20, 1_051_250 - (1 << 20)]);
    std::fs::remove_file(dst).unwrap();
}

/// A series conversion keeps each block's own counts and the files written
/// for it, in the order converted, those without anything to show included;
/// with nothing to show at all, the error still has them.
#[test]
fn series_blocks_have_their_own_counts_and_files() {
    let mut doc = Doc::new(6);
    let plan = doc.block("PLAN", [0.0; 3]);
    let line = Shape::Line {
        start: [0.0; 3],
        end: [2.0, 1.0, 0.0],
    };
    doc.put(plan, "LINE", line);
    let part = doc.block("PART", [0.0; 3]);
    doc.put(part, "3DFACE", square_face());
    let two = doc.block("TWO", [0.0; 3]);
    doc.put(two, "3DFACE", square_face());
    doc.put(two, "INSERT", insert(part, 2000.0));
    let document = Document::new(doc.drawing, None);
    let dir = tempdir().join("per-block");
    let _ = std::fs::remove_dir_all(&dir);
    let options = Options {
        with_dwg: true,
        ..geo_opts()
    };
    let stats = dwg2gltf::write_series(
        &document,
        &dir,
        "geo",
        &names(&["TWO", "PLAN", "PART"]),
        &options,
    )
    .unwrap();
    let blocks: Vec<_> = stats
        .blocks
        .iter()
        .map(|b| {
            (
                b.name.as_str(),
                b.written,
                b.files.clone(),
                b.stats.triangles,
            )
        })
        .collect();
    assert_eq!(
        blocks,
        [
            (
                "TWO",
                true,
                vec![dir.join("TWO.geo"), dir.join("TWO.dwg")],
                4
            ),
            ("PLAN", false, vec![], 0),
            (
                "PART",
                true,
                vec![dir.join("PART.geo"), dir.join("PART.dwg")],
                2
            ),
        ]
    );
    assert_eq!(stats.blocks[0].stats.instances, 1);
    assert_eq!(stats.blocks[1].stats.skipped.len(), 1);
    assert_eq!(stats.stats.triangles, 6);
    let err =
        dwg2gltf::write_series(&document, &dir, "geo", &names(&["PLAN"]), &options).unwrap_err();
    let dwg2gltf::Error::EmptySeries(empty) = err else {
        panic!("{err}")
    };
    assert_eq!(empty.blocks.len(), 1);
    assert_eq!(empty.blocks[0].name, "PLAN");
    assert_eq!(empty.blocks[0].stats.skipped.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
