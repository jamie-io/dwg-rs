# Implementation notes

Reference for maintaining dwg2gltf. The Rust implementation in `crates/` is
the only one. It is a port of an earlier Python implementation (not
included here), which gave the same results
until the geometry review of section 12, whose fixes exist in Rust only. This file records what the code
alone doesn't tell you: file-format facts, why things are done a certain
way, bugs already hit, and how results were verified.

## 1. Pipeline

```
DWG ──LibreDWG decoder (crates/libredwg-sys, patched)──► Dwg_Data
    ──dwg::read──► Drawing: plain objects, entities, raw AcDs section
    ──model::Document──► handles, layers, blocks, materials, ACIS streams
    ──convert::Converter──► per block × inherited style: triangles/lines
    ──gltf::GltfWriter──► GLB / .gltf
```

The Python version differed in the first two steps only: it ran `dwgread`
and read its JSON (plus the AcDs section dumped to a file) into dicts.

The reverse direction (Rust only, the `gltf2dwg` command) is described in
section 9.

| Rust (`crates/dwg2gltf/src/`) | Python (removed) | Owns |
| --- | --- | --- |
| `libredwg-sys` crate | `libredwg.py` | decoding (Rust: in process; Python: `dwgread` subprocess, JSON repair) |
| `dwg.rs` | (JSON dicts) | copying `Dwg_Data` into plain data, LibreDWG quirks |
| `model.rs` | `model.py` | document access, colors (ACI table), units, layers, materials (DWG MATERIAL + embedded OFML material archive), material refs, ACIS data lookup |
| `convert.rs` | `convert.py` | entity → geometry, block instancing, style inheritance, glTF materials |
| `mesh.rs` | `mesh.py` | triangle welding, normals, UVs; line batches |
| `geom.rs` | `geom.py` | vectors, 4×4 matrices, OCS, arc/bulge/B-spline sampling, ear clipping with holes |
| `gltf.rs` | `gltf.py` | glTF 2.0 document + binary buffer, GLB container |
| `acis/sab.rs` | `acis/sab.py` | SAB (binary) and SAT (text) tokenizer → records |
| `acis/brep.rs` | `acis/brep.py` | records → bodies/faces/loops/edges, curve and surface evaluators |
| `acis/tessellate.rs` | `acis/tessellate.py` | face triangulation in the uv domain |
| `acis/acds.rs` | `acis/acds.py` | ACIS streams from the R2013+ data-storage section |
| `acis/nurbs.rs` | `acis/nurbs.py` | B-spline curve/surface evaluation |

## 2. Reading DWG with LibreDWG 0.14

The Python version ran `dwgread -O JSON -o out.json file.dwg`; its patched
build also wrote the decompressed `AcDsPrototype_1b` section to
`$LIBREDWG_ACDS_DUMP`.

JSON quirks (all handled in the Python `libredwg.py` / `model.py`):

- Non-finite doubles appear as bare `nan`, `-nan`, `inf` tokens; huge doubles
  with a trailing dot (`5957…712.`). Both are invalid JSON and must be repaired
  before parsing.
- Handle references are `[code, size, value, absolute]`; use the last element.
  An object's own handle is `[0, size, value]`.
- Block contents: `BLOCK_HEADER.entities` (R2004+). Fallback: entity
  `entmode` 2 = model space, 1 = paper space, 0 = `ownerhandle`. Polyline
  vertices: `vertex` refs, else owner, else `first_vertex..last_vertex`.
- Colors: `{"index", "rgb", "flag"}`. `rgb` is 8 hex digits; top byte is
  the method: C2 = true color, C3 = ACI (low byte), C0 = ByLayer,
  C1 = ByBlock. `index` 256 = ByLayer, 0 = ByBlock. A color without `index`
  is ByBlock. Pre-R2004 files give a bare integer.
- ACI 7 is the foreground color (white on dark, black on light backgrounds,
  black when plotted). The converter writes it black, as OFML viewers on
  their light background show it; true color 255,255,255 stays white, and a
  material with its own diffuse color wins over both.
- Layers: `flag0` bit 0 frozen, bit 1 off; negative color index also means off.
- **Flag swap (R2007+)**: LibreDWG 0.14 reads the plot-style and material
  flag bits in swapped order. A flag value of 3 in `plotstyle_flags` comes
  with a `plotstyle` handle that points to a MATERIAL. Every AutoCAD- and
  ODA-written file seen shows this. `Document.material_ref` resolves the
  material by object type, so it keeps working with a fixed LibreDWG (master
  since 76cf0d750, which the Rust build vendors, section 11).
- **Materials before R2007**: entities have no material handle; AutoCAD
  stores it as XDATA of the APPID `ACAD`: 1000 `RTMaterial`, then 1005 the
  MATERIAL's handle (also `ByBlock`/`ByLayer`). The reader uses it when the
  entity has no material handle.
- **MESH bug**: DXF 91 is the subdivision level, but LibreDWG reads it as
  the size of a vertex array, so every MESH with level > 0 decodes as
  garbage. Fixed upstream (PR #1435, in the vendored LibreDWG); the Python
  build patched its LibreDWG 0.14.
- `version` in `FILEHEADER` (AC1015 = R2000 … AC1032 = R2018).
- Entity graphics (`preview`) of MESH entities only hold edges (proxy
  graphics opcodes 6/19), not faces. Not usable as a fallback.

Known LibreDWG errors that don't matter here: `Invalid MESH.edges rcount1`
on very large meshes (data still decodes), `Invalid preview_size` on DXF import.

### 2.1 Reading `Dwg_Data` directly (Rust)

`dwg.rs` copies what the converter needs out of LibreDWG's structs and frees
them. What the JSON hid:

- LibreDWG keeps decoder and encoder state in static variables (the `REPEAT`
  loop counters `rcount1`/`rcount2` in decode.c, encode.c and free.c, the
  current version, error counts). Two tests reading in parallel
  threads corrupted each other (`NoModelSpace` on a valid file), so every
  read and every `DwgBuilder` holds `libredwg_sys::lock()` until its
  `Dwg_Data` is freed.
- `dwg2gltf_decode` (in `libredwg-sys/shim`) does what `dwg_read_file` does
  after reading the file: Rust reads the file, so any path works on any
  platform. A result of `DWG_ERR_CRITICAL` (128) or more is a failed decode,
  the same rule as `dwgread`'s.
- Text fields (`BITCODE_T`) are UCS-2 in R2007+ files and codepage strings
  before; `dwg2gltf_text` converts both to UTF-8.
- Entity colors of R2004+ files are stored as ENC: `index` (0..511) plus an
  RGB only when flag 0x80 is set, `method` unset. Table colors are CMC: the
  method is the top byte of `rgb` and `index` is recomputed by palette lookup.
  `dwg::Color` reproduces what the JSON printed (index if non-zero; RGB only
  when it carries a method byte), so `parse_color` is the same as in Python.
- `LAYER.off` / `frozen` are decoded for every version (the JSON `flag0` is
  R2000+ only); pre-R13 off layers also have a negative color index.
- `BLOCK_HEADER.entities` exists for R2004+ only; older files fall back to
  the owner handles, as in Python.
- `SPLINE.ctrl_pts[].w` is 0 unless `weighted` is set; the weight is then 1.
- `3DSOLID.version` < 2: `acis_data` is the decrypted SAT text; otherwise
  `sab_size` bytes of SAB. The R2013+ copy of the AcDs data is ignored, as in
  Python (section 4.1).
- The JSON prints doubles as `%.14f`, so Python sees coordinates rounded to
  14 decimals; Rust reads the exact values. That explains the triangle count
  differences between the two: with its input rounded the same way, Rust gives
  Python's counts.

## 3. Scene conversion

- **Units**: INSUNITS → meters (table in `model.py`, 0 = unitless → 1.0).
  Some OFML drawings say millimeters for meter coordinates: a warning,
  and `--units auto` (section 14).
  Root node: scale × (Z-up → Y-up), row-major
  `[[s,0,0,0],[0,0,s,0],[0,-s,0,0],[0,0,0,1]]`. glTF matrices are column-major.
- **Deviation**: 0.1 mm (`1e-4 m / unit`). Arc segments from the sagitta,
  clamped to 8..256 per full circle.
- **INSERT**: `M = OCS(extrusion) · T(ins_pt) · Rz(rotation) · [T(col·dx, row·dy)] · S(scale) · T(−base_pt)`;
  `ins_pt` is in OCS. MINSERT repeats over rows/columns. OCS uses the
  AutoCAD arbitrary-axis algorithm (|n.x|,|n.y| < 1/64 → Y × n, else Z × n).
- **Inheritance**: an INSERT hands down (color, layer, material). Entities on
  layer "0" take the INSERT's layer; ByBlock color/material take the
  INSERT's. Geometry is cached per (block, inherited style), so a block is
  one shared glTF mesh as long as the inherited style is the same.
- **MESH** is drawn as its level-0 cage; no
  Catmull-Clark. Vertex normals from XRecord `ADSK_XREC_SUBDVERTEXNORMALS`
  (doubles, groups 10..59), UVs from `EDWG_TEX_COORDS_2D` (310 binary chunks of
  little-endian OdGePoint2d; NaN → 0; used only if count == vertex count),
  else from AutoCAD's `ADSK_XREC_SUBDVERTEXTEXCOORDS` (reals 43/44/45 = u/v/w
  per vertex, same rules). Many OFML meshes carry only the latter; a box
  projection in their place gave the wrong grain.
  Without normals, a MESH is smoothed at its `EDWG_NORMAL_SMOOTHNESS` angle
  (group 50, degrees) or at 53 degrees.
- **Normals**: area-weighted, merged across faces within 30 degrees (other
  entities), and exactly flipped neighbours are merged too.
  Positions within 1 um of each other are welded (searching the neighbouring
  grid cells too: rounding to a 1 um grid alone split points that straddle
  a cell border). Triangles that are collinear, collapse after welding, or
  would collapse or turn over when stored as float32, are dropped
  (otherwise glTF zero-length normals).
- **Orientation** (`TriangleBuilder::orient`, per block and material): the
  winding is made consistent within each piece joined by edges that exactly
  two triangles share. A closed piece faces outwards (signed volume). An
  open piece follows its triangles of known orientation: stored MESH
  normals first, then ACIS faces. Without those, it keeps the orientation
  of most of its area (an equal split, as in a thin panel of two sheets, is
  a coin flip; that is why ACIS faces anchor).
  - A MESH triangle whose winding disagrees with its stored normals is turned
    to face them first.
  - A triangle with stored normals on the wrong side of its piece is turned
    with its normals negated, unless its normals agree with its neighbours'.
    The exception is a fold in the source: triangles lying back over their
    neighbour, which then keep facing their normals.
  - Polygons are triangulated without backward triangles. A bow-tie quad
    takes the diagonal whose worse triangle faces the quad's normal most. A
    non-planar n-gon (up to 32 corners) gets the least-area triangulation
    (dynamic programming, backward triangles counted tenfold) instead of an
    ear clip of its projection, which left a sliver standing upright in a
    table leg.
  - Every repair is counted in the summary under `repaired:`.
- **Precision**: a block whose coordinates are so large that float32
  would round them by more than the weld distance is written relative to
  the centre of its bounds, with the offset moved into the nodes. Curve
  deviation and weld distance are divided by the largest scale a block is
  inserted at (nested scales multiplied), so a scaled-up block keeps 0.1 mm
  in the world.
- **Materials** (`Document.material`):
  - DWG MATERIAL: `diffuse_color.flag == 1` → `diffuse_color.rgb`
    (C2 method byte); `opacity_percent`; `diffusemap.transmatrix` (2×3 of it
    is the UV transform); `diffusemap.filename`.
  - The exporter that writes the material archive (below) folds its
    `scale sx sy`, `offset ox oy` and `rotate 0 0 θ` (degrees) into
    `diffusemap.transmatrix` as
    M = S·T·R(θ), R = [cos −sin; sin cos] (rotate first, then offset, then
    scale, as OMATS 2.2 §3 orders them), for `import`, `auto` and
    no-mapping materials with a diffuse map; `prjx|y|z` materials keep the
    identity. With both an offset and a rotation the matrix is mostly
    S·R(θ)·T instead (the offset turns with the texture; a few such
    materials match S·T·R, or neither). The transmatrix is therefore used
    as is and the archive values are not applied again (doing so rotated a
    `rotate 0 0 90` texture by 180°). Derived materials have their own
    transmatrix; the base's archive transform does not apply to them.
  - Embedded OFML material archive ("material archive" or "archive"
    below): a zip per material name in an XRECORD (310 chunks) under the
    named-object dictionary `PXCAD_DICT → EDWG_MATERIAL_DICT`. Contents:
    `id.txt`, `material.mat` (lines: `dif r g b`, `metallic`, `roughness`,
    `tex image <ext> <name>`, `bumps`, `scale`, `rotate rx ry rz`, mapping
    `auto` / `prjx|prjy|prjz` / `import`), plus the textures. Archives made
    by other tools name the spec after its material (`diffuse.mat`,
    `chrom.mat`): without `material.mat` the first
    `*.mat` is read. The image is the spec's `tex image` file, else the
    MATERIAL's `diffusemap.filename`, else that name without its
    `<material name>_` prefix (zip entry names compared ignoring case).
  - Alpha: the archive's `tra S` (OMATS transparency, alpha = 1 − S) when
    present, else the DWG `opacity_percent`. Many glass materials have
    `opacity_percent` at 100 % while their archive says `tra 0.87`.
  - Alpha mode (glTF `alphaMode`): the archive's `alphamode opaque|blend|mask
    [cutoff]` (written by `gltf2dwg`, not OMATS). Without it, the texture's
    alpha channel decides: only fully transparent and opaque pixels make
    `MASK` (cutoff 0.5), any pixel in between `BLEND` (a net texture whose
    holes are half transparent), all opaque or an image that does not
    decode leaves the material opaque. An opaque material with a base color
    alpha below 1 is written as `BLEND`.
  - Block mapping `auto <triple> [<word>]` (OMATS 2.2 §3.2: U direction on
    the front, right and top sides) is kept as `MaterialDef::auto_mapping`,
    from the archive or from the modifiers in a derived material's name
    (`base; auto xzx yz; rotate 0 0 90`), which win. The word after the
    triple (`yz`, `z`, `xz`) is not in OMATS 2.2. The box
    projection does not use it yet.
  - Embedded images without an archive: XRECORDs (310 chunks) under
    `PXCAD_DICT → EDWG_TEXTURE_DICT`, keyed by the file name the MATERIAL's
    `diffusemap.filename` gives (matched without case). They are used
    before image files next to the drawing.
  - Derived materials have no material archive of their own. Their extension
    dictionary has `EDWG_BASE_MATERIAL` (340 → base MATERIAL); use the base's
    archive.
  - UVs: explicit UVs win; otherwise box (`auto`) or planar projection of
    block-local coordinates in meters (in drawing units for a material
    without a material archive, whose transmatrix AutoCAD applies to drawing
    units: 0.001 in a millimeter drawing is one repeat per meter); then `v = 1 − v` for glTF; then the
    material's 2×3 transform, as it goes into KHR_texture_transform:
    scale and offset as they are, the rotation conjugated by the flip
    (`u' = a·u − b·v + tx`, `v' = −c·u + d·v + ty`). Applying the transform
    before the flip shifted a scaled texture by (1 − scale) mod 1.
  - Box (`auto`, OMATS 3.2 block mapping): each face by its dominant normal
    axis; U along Y on the X sides and along X on the Y and Z sides (DWG
    axes), V along Z resp. Y. Seen from outside, U runs the same way round
    the block, so U is negated on the back (+Y), left (-X) and bottom (-Z)
    sides. This is OFML's default triple `xzx`. Not yet
    honoured: other U-axis triples of `auto <front><right><top>` (parsed
    into `MaterialDef::auto_mapping`). The materials seen with other triples
    (yyz, xyx, xzz, yyx ...) have stored UVs on their faces, so the per-side
    signs for those triples are not checked yet.
  - Normal maps: the archive's `bumps <ext> <stem>` is a tangent-space normal map
    (OMATS 2.2 §2.4; no strength parameter, so no `normalTexture.scale`).
    The image is passed through as the archive holds it.
    It uses the base color's UVs; `nscale`/`noffset`/`nrotate` (each falling
    back to `scale`/`offset`/`rotate`) change it relative to them: with B and
    N the S·T·R transforms of the two key sets, the normal map takes
    M·B⁻¹·N where the base color takes M (the material's 2×3 transform,
    both applied after the v flip as above), so its UVs are
    G(M·B⁻¹·N)·G(M)⁻¹ of the glTF UVs (G: a 2×3 map as it acts on the
    flipped UVs, `mesh::gltf_uv_affine`), written as the normalTexture's
    `KHR_texture_transform`
    (omitted when it is the identity, the usual case; dropped when it
    shears, which `KHR_texture_transform` cannot express). A material with a
    normal map but no base color texture and an identity transmatrix takes
    N as its UV transform: the exporter mostly folds the archive transform
    into the DWG diffuse map only, so such a normal map (a `scale 20 20`
    metal grain) has its transform only in the archive; when such a
    material has a transmatrix, that stays.
    `MaterialDef::has_maps` says whether faces need UVs (base color or
    normal map); `convert::normal_transform` gives the transform (not
    `MaterialDef::normal_transform`, which assumes the flip after M); the
    converter registers the image with `GltfWriter::add_image_texture`
    and passes it as `MaterialDesc::normal`.
  - OFML geometry scale: the exporter that writes these records stretches a
    block with the INSERT's scale and records it in the INSERT's
    `EDWG_OFML_MAPPING_INFO` XRECORD (300 text `geoscale sx sy sz`). OFML
    maps textures on the scaled geometry, so the projection uses block
    coordinates times that scale (a sofa body at 1.2 and its cushions at 0.6
    in X keep one 0.4 m weave). Only its size counts: a mirrored instance
    (`geoscale -1 1 1`) keeps sharing the mesh and shows the texture
    mirrored. Without that record an enlarged block is mapped on its scaled
    geometry too, so the projection scale is the product of the |INSERT
    scales| below the nearest record, taking only INSERTs that scale by >= 1
    on every axis (blocks in meters inserted x100 into a centimeter drawing:
    3.3 repeats per meter instead of 0.03). Shrunk blocks are not
    consistent: some files need block coordinates (blocks in mm inserted
    x0.001/x0.01), others the scale, at times two materials under the same
    INSERT disagree; nothing in the MATERIAL or INSERT tells them apart, so
    shrinking INSERTs keep block coordinates. A block shown at several such
    scales gets one mesh per scale only when it has projected textures
    (faces without stored UVs); otherwise its instances share one mesh.
  - AutoCAD material mapper (2026-11-06): DWGs can carry the
    AcGiMapper of an entity or INSERT as XDATA under APPID
    `ACAD_MATERIAL_MAPPER` (LibreDWG raw EED codes): three 70s (projection
    1 planar, 2 box, 3 cylinder, 4 sphere; tiling 0 inherit, 1 tile, 2 crop,
    3 clamp, 4 mirror; auto-transform 1 none, 2 object, 4 model), then four
    11 points: origin O and the ends of the X, Y, Z axes (axes
    `a = end − O`). Faces without stored UVs whose mapper applies are
    projected in the mapper's unit frame `p' = A⁻¹(p − O)` (A = [ax ay az]),
    planar as (x', y'), box as the OFML box above (side by the normal in that
    frame, same mirroring), with no unit or geometry scale; then the v flip
    and the material transform as usual. Which mapper applies: it goes
    with the material. An entity with a ByBlock material takes the mapper
    of the INSERT its material comes from (an INSERT with a ByBlock
    material passes on the one it got; an identity mapper counts too),
    else its own; an entity with any other material its own. An identity
    mapper (O = 0, unit axes) is the entity's coordinates, one repeat per
    drawing unit. Without a mapper the material's projection in meters as
    before. The points are in the coordinates of the entity that carries
    the mapper (for an INSERT: its block's); an INSERT's mapper is applied
    unchanged to the coordinates of whichever block the faces are in, also
    below further INSERTs, not carried through their transforms (not
    checked against AutoCAD). Carried through, a 1000 mm mapper on an
    INSERT in a meter block over faces in millimeter blocks inserted x0.001
    would give one repeat per km instead of one per meter. Texture offset
    and the box sides under nested rotated INSERTs are not checked. Not
    followed: cylindrical and spherical mappers (counted as skipped
    "material mapper (cylindrical, not followed)" with a warning; projected
    as without a mapper), the tiling modes (crop, clamp, mirror are drawn
    tiled) and the auto-transform flag. Mappers on VERTEX_PFACE(_FACE)
    sub-entities are not read (the POLYLINE_PFACE carries one too in the
    files seen).
  - Colors are sRGB; glTF `baseColorFactor` is linear → convert.
  - All triangle materials are double-sided. Lines use KHR_materials_unlit.
  - 2D plan symbols: OFML articles carry their plan view as wire geometry
    on layers `72_<program>_D2_*` / `72_<program>_D2DETAIL_*` (layer-0
    content inheriting such a layer included) and in blocks `PEC_GFJ_GEO*`
    (and blocks nested in them), meant for plan views only. Their lines,
    arcs, circles, polylines and ACIS isolines are left out (counted as
    skipped "2D plan symbol"); faces, thick curves and wide polylines on
    those layers stay. Other wire geometry is still exported unless
    `--no-lines`.
- **Entities LibreDWG does not decode** arrive as `UNKNOWN_ENT` with only
  their common data; they are named by their class (`dwg.rs`).
- **Plain surfaces**: the `SURFACE` class (`AcDbSurface`, e.g. the round
  face of an exploded cylinder) is an ACIS entity with the fields of a
  PLANESURFACE; `libredwg-surface-acis.patch` decodes it as one, and it is
  still named `SURFACE`. Its data is in the AcDs section from R2013 on and
  inside the entity before (section 4.1), so it converts like a 3DSOLID.
  One wall panel has 80 of them: the rounded rim of the panel, a third of
  its triangles. Like the other ACIS entities, a SURFACE whose ACIS data
  gives no triangles is counted as skipped and, with lines on, its stored
  isolines are drawn instead. Before the patch it was an `UNKNOWN_ENT`
  without wires, so in R2013+ drawings, where the data was read before
  too, such a surface now shows its isolines where nothing was drawn; this
  is intended.
- **2D entities**: `SOLID`/`TRACE` corners are 1-2-4-3; given around the
  perimeter the outline crosses itself and fills two triangles meeting at
  the crossing (as AutoCAD draws it). With thickness a SOLID is a prism, a
  CIRCLE a closed cylinder; walls of other closed curves face outwards.
  2D polylines with a width (constant or per segment) become filled bands,
  mitred at the vertices, slabs with thickness. Faces of 2D entities point
  along the extrusion direction.
- **Off and frozen**: an INSERT on a frozen layer hides the block; on an off
  layer it hides only what inherits that layer (layer-0 content).
- Annotation (text, dimensions, hatches, leaders, viewports, lights…) is
  skipped and reported. HELIX is unsupported. A drawing without units
  (INSUNITS 0) is taken as meters, with a warning.
- **Losses that are reported** (2026-11-05): each skipped entity is counted
  once with one reason (before, a missing-block or zero-scale INSERT was
  also counted as converted, and unreadable ACIS data twice). ACIS
  reasons: `no ACIS data`, `unreadable ACIS data`, `ACIS data gave no
  triangles`, `triangle limit reached`. Warnings, one line each per file:
  LibreDWG's recoverable error bits (`dwg2gltf_decode` already returned
  them; `dwg::read` used to drop everything below `DWG_ERR_CRITICAL`),
  paper-space entities that would be
  geometry in model space (`*Paper_Space*` block entities, and in pre-R2004
  files entities with `entmode` 1), and INSERTs of xref blocks
  (`BLOCK_HEADER.blkisxref` / `xrefoverlaid` / flag bits 4 and 8; the
  block has no entities, its content is in the other drawing). A drawing
  with no triangles and no lines is `Error::Empty` (exit code 3) unless
  `--allow-empty` (drawings with only text, points, rays, helices, MLINEs,
  an unsupported 2D polyline).

### 3.1 Limits against crafted input (`limits.rs`)

An audit with crafted and mutated files (2026-11) found ways to abort the
process: a block inserting itself twice (2^64 instance paths: OOM), a
MINSERT of 65535 x 65535 cells (a 4.9 GB allocation), an arc with a sweep of
1e300 ("capacity overflow"), a SAT `@<len>` string length that wrapped
`usize`, ACIS subtype blocks nested a million deep (stack overflow while
reading, walking or freeing them), a spline surface whose knot
multiplicities sized a 960 GB control net from 854 bytes. Fixed by:

- **Structural checks, no limit**: a block on the current insert path is not
  inserted again (`INSERT (block inserts itself)`; checked when a block's
  geometry is built, and again on emitting as a fallback). Arc and ellipse
  sweeps are at most one turn (`geom::arc_end`), non-finite angles give no
  geometry. SAT string lengths
  saturate. Knot vectors longer than the remaining tokens, and control nets
  whose `nu * nv * 3` exceeds them, are rejected before allocating.
- **Measured limits** (`examples/limit_probe.rs` builds scaled synthetic
  input in-process; each run under `systemd-run --user --scope -p
  MemoryMax=8G -p MemorySwapMax=0` and `timeout`, peak RSS from `VmHWM`):

| Input | Curve | Kill/overflow point | Limit |
| --- | --- | --- | --- |
| nested INSERT fan-out | 2.45 KB/instance, 2.1 M = 5.1 GB / 7 s | 4.2 M (killed at 8 GB) | 1 M instances |
| MINSERT cells | 5.8 KB/cell, 1 M = 5.8 GB / 9 s | 2 M (killed) | same 1 M budget |
| MESH triangles | ~600 B and ~4 us per triangle; 8 M = 4.8 GB / 33 s, 12 M = 7.0 GB / 55 s | 16 M (killed) | 10 M triangles |
| arc points | ~82 B/point; 25.6 M = 2.1 GB | 256 M (killed), ~95 M estimated | 60 M points |
| SPLINE degree d | O(d^3): 300 = 0.25 s, 1000 = 8.5 s, 2000 = 82 s | (time) | 100 |
| ACIS `{` nesting | linear, 200 000 = 58 MB | 2 MiB thread: 20 000-40 000; 8 MiB main: 200 000-250 000 | 10 000 |
| INSERT chain depth (distinct blocks) | 20 000 = 99 MB / 0.4 s | 2 MiB thread: 2 000-5 000; 8 MiB main: 20 000-50 000 | 1 000 (was 64) |

  The memory limits share a budget of about 6 GB per drawing. They are
  counted once per block definition (instancing adds no triangles), against
  `Options::limits` (`Limits::default()` = the constants; tests pass small
  ones). The entity that crosses a limit is skipped with `(triangle limit
  reached)`, `(line limit reached)` or `(instance limit reached)` and the
  drawing gets one warning per limit. For ACIS the remaining triangle
  budget goes to `Tessellator::budget`, which stops between faces.
- **Per file in a batch**: `files::batch` runs each conversion under
  `catch_unwind`, so a panic is `FAILED <file>: internal error: <msg>` and
  the run continues (exit code 1). OOM and stack overflow abort the
  process; only the limits prevent those.
- `dwg.rs` checks `tio.object` data pointers for NULL as it did for
  entities (a damaged object read as `Data::Other`).

Not covered: tessellation time. A face that reaches the 100 000-triangle
refinement cap takes about 0.15 s; a face whose boundary polygon has many
points takes longer before refinement starts (ear clipping and flips grow
faster than the square of the points: 32 768 points 3.6 s, 65 536 points
27 s, bounded only by 4097 points per edge, `MAX_SAMPLE_DEPTH`), so a crafted file with many
such faces can still run for minutes or more (within the memory limits).

## 4. ACIS (3DSOLID, BODY, REGION, surfaces)

### 4.1 Where the data is

| Files | Location | Format |
| --- | --- | --- |
| R2000 to R2004 | entity `acis_data`, list of text lines (LibreDWG decrypts) | SAT 4.0 text |
| R2007 to R2010 | entity `acis_data` = `["ACIS BinaryFile", hex]` | SAB |
| R2013+ | `AcDsPrototype_1b` section (`has_ds_data: 1`), read by the converter (section 4.2); LibreDWG's copy is not used | SAB, ASM ≥ 21800 |

The procedural surfaces (EXTRUDEDSURFACE, LOFTEDSURFACE, REVOLVEDSURFACE,
SWEPTSURFACE) keep their ACIS data in the entity up to R2010 too. Upstream
LibreDWG decodes EXTRUDEDSURFACE, REVOLVEDSURFACE, SWEPTSURFACE and
NURBSURFACE (since the `0459dc33` snapshot); LOFTEDSURFACE is still a
debugging class, UNKNOWN_ENT without `DEBUG_CLASSES`, with its data in the
unread bits. `libredwg-surface-acis.patch` decodes it as far as the ACIS
data (2026-11-06; before, R14 to R2010 surfaces were skipped with `no ACIS
data`). In the R2010 BricsCAD surfaces LibreDWG takes the SAB size to run
to the end of the entity and then reads the surface fields past it, so
those files report recoverable decode errors (0x40); the ACIS data is
complete. Since 2026-12-09 the converter warns only for bits other than
0x4 (DWG_ERR_UNHANDLEDCLASS) and 0x40 (DWG_ERR_VALUEOUTOFBOUNDS); the word
stays in `Drawing::decode_error`. 0x4 is set when LibreDWG reads an
object of a class it does not decode with its common data only (its
entities are counted as skipped by their class; the objects carry no
geometry). 0x40 is set wherever a count, size or offset runs past its
data: in section and page sanity checks, where LibreDWG clamps and goes
on, and in an object's field readers, where that object's decoding stops
at the field, so one entity can come out short; the word does not say
which. On 300 drawings of the comparison 68 carried only these two bits
(19 0x4, 46 0x40, 3 0x44) and none another; on 900, area off by more
than 1 % was as rare with them as without (7 of 255, 17 of 495).

R2007 REGIONs and 3DSOLIDs saved by an ODA library (Teigha 25.1, ASM
218) report 0x40 too: LibreDWG reads the SAB, the wireframe and the point
as written, then takes the next 32 bits as the R2007 `num_materials`
(1.76e9 and 2.76e9 in a drawing of 5 regions and 4 solids) and rejects
them (`Invalid REGION.materials`). The objects, their ACIS data and their
wires are delivered; nothing is lost (2026-12-09, by a trace of the
objects section: its SAB streams are exactly those of the delivered
entities, and the handle map lists every object that decodes). Of the
comparison's drawings that looked as if the reader dropped objects, none
did: the handles missing between the first and last were never in the
files' own handle maps, a block found empty is empty in its header
(first and last entity 0), and parts the reference has were in the
drawing only as their edges' LINEs, or not at all.

The plain SURFACE (`AcDbSurface`) has no class entry in LibreDWG at all, so
before R2013 its ACIS data was lost the same way: 15 R2007 drawings of the
real-drawing comparison lost 1 to 249 surfaces each (2026-12-07). Its fields
are those of a PLANESURFACE (the ACIS data, the wireframe, the isolines), and
`libredwg-surface-acis.patch` maps its DXF name to that type, as LibreDWG's
DXF importer does (`entity_alias`). The BricsCAD drawing `surface_plain`
(an exploded cylinder's round face, saved from R14 to 2018) shows that
layout in every version, SAT and SAB, with nothing left over after the
fields; the real R2007 and R2013 drawings decode the same way.

### 4.2 AcDs section (`acis/acds.py`)

- Segments: header of 48 bytes starting `AC D5`, 6-char name
  (`segidx`, `datidx`, `_data_`, `schidx`, `schdat`, `search`, `blob01`,
  `prvsav`, `freesp`), then `RL segment_index` at offset 8.
- `_data_` segments: index records `RL 20, RL 1, RLL handle, RL offset`, then
  `0x62` padding bytes, then the data area, which starts 16 × (RL at byte 36
  of the segment header) bytes after the segment start. `offset` is relative
  to the data area. Entries can belong to other schemas (the first is often
  a PNG thumbnail). Finding the data area by skipping the padding also
  skips the first entry's size when its low byte is 0x62, and then every
  stream of the segment was lost (fixed 2026-11-26: the header offset is
  used when the gap before it is padding).
- Entry at `offset`: either `RL size` + data, or a blob reference:
  `RL 0xBB106BB1, RLL total, RL pages, RL ref_size`, 16 unknown bytes, then
  `(RL segment_index, RL page_size) × pages`; `ref_size` counts the bytes
  after the magic.
- `blob01` segments: after the 48-byte header, `RLL total, RLL offset,
  RL page, RL pages, RLL page_size`, then the page data. Concatenate pages in
  order; the result length must equal `total`.
- LibreDWG `4f2aef33` searched the section for `ACIS BinaryFile` ...
  `End-of-ASM-data` and gave the matches to the R2013+ solids in the order
  it had read them; the converter fell back to that copy where its own
  parser found nothing. Since `0459dc33` LibreDWG reads the layout above through the
  `datidx` segment and attaches each stream to its entity's `acis_data`
  (3DSOLID, REGION, BODY and the surfaces it decodes). The converter
  ignores that copy and keeps its own parser: LibreDWG attaches nothing
  when it rejects the segment index. It checks the index
  against 16 bytes per entry (`sizeof (Dwg_AcDs_SegmentIndex)`, padded),
  while an entry has 12 bytes in the file, so it fails on sections where
  fewer than 16 bytes per entry follow the start of the index. Where both
  find a stream, the bytes are the same.
- The BricsCAD test drawings have no stream big enough for a paged
  (`blob01`) stream, which is used above 256 KB; the parser's unit tests
  cover that layout and the padding case.

### 4.3 SAB/SAT tokens (`acis/sab.py`)

- SAB header: `ACIS BinaryFile` + 4 × int32 (version, records, entities,
  history), or `ASM BinaryFile4` (AutoCAD 2018+) + int64 version + 2 × int32
  (entities, history). Both put the entity count at byte 23 (said to
  match how ezdxf reads the ASM header, as 4 × int32; not checked). Then
  strings (product, ACIS version, date) and 3 doubles (units in mm, resabs,
  resnor). The declared unit is not reliable; ignore it. The entities are
  the stream's first records (the ODA builder counts its `asmheader`
  record: 2 for one body). Only body records among
  them are read: some hanging-frame streams carry 2 or 5 more bodies after
  the first, which nothing points to and the reference does not show
  (they were drawn until 2026-12-07, up to 10 times the area). Left-out
  bodies are counted (`ACIS body outside the stream's entity list`); a
  header that lists no body keeps them all. That the listed entities
  come first is assumed (no stream with two listed bodies seen); a header
  that counted bodies only (1, the `asmheader`) would list no body and
  keep all, so that failure draws a body too many, never loses one. SAT:
  the same counts on the first line.
- SAB tags: 0x04 int32, 0x06 double, 0x07/0x08/0x09/0x12 string with 1/2/4/4
  byte length, 0x0A true, 0x0B false, 0x0C pointer (int32), 0x0D ident
  (ends a type name), 0x0E sub-ident (type-name prefix, joined with "-"),
  0x0F `{`, 0x10 `}`, 0x11 end of record, 0x13/0x14 position/vector (3
  doubles), 0x15 enum (int32), 0x16 int64, 0x17 8 bytes. Stream ends at the
  `End-of-ACIS-data` / `End-of-ASM-data` record. 0x17 holds the value of
  the `int64_attrib` records the ODA ACIS builder writes (ACIS 218 and
  223); it was read as a 2D vector of 16 bytes, which made 71 solids of
  42 drawings unreadable (2026-12-07). ezdxf reads it as a double; it is
  kept as an integer, the record's name, and no value is used. No stream
  seen holds 0x16: its size (8 bytes) is unproven, and ezdxf does not
  know it either.
- SAT: whitespace tokens; `$n` pointer, `@n str` counted string, `#` end of
  record; an optional `-n` record number before the type name. Inside `{ }`
  words become `("type", word)` to match SAB.

### 4.4 Record layouts

Every record starts with a common prefix: 3 fields in ASM ≥ 21500
(attrib, history id, one more pointer), 1 field in SAT 4.0. **`transform`
records have only 2 (attrib, history)**: missing that dropped the mm→m
transform of bodies stored in millimeters. Fields after the prefix:

| Record | Fields |
| --- | --- |
| body | lump, wire, transform |
| lump | next, shell, body |
| shell | next, subshell, face, wire, lump |
| face | next, loop, shell, subshell, surface, sense (reversed?), double-sided |
| spline-surface | sense (reversed?), then the subtype block |
| loop | next, coedge, face |
| coedge | next, prev, partner, edge, sense (reversed?), loop, pcurve |
| edge | v0, t0, v1, t1, coedge, curve, sense, convexity (SAT 4.0: no t0/t1) |
| vertex | edge, int, point |
| point | position |
| straight-curve | root, direction (P = root + t·dir) |
| ellipse-curve | center, normal, major axis, ratio (P = c + major·cos t + ratio·(n×major)·sin t) |
| plane-surface | root, normal, u-direction, flags |
| cone-surface | center, axis, major axis, ratio, …, sin(half angle), cos(half angle), scale |
| sphere-surface | center, radius, u-direction, pole |
| torus-surface | center, axis, major radius, minor radius, u-direction |
| spline-surface / intcurve-curve | subtype block `{…}` with bs3 data |
| transform | text: 9 matrix values (row-vector convention) + translation + scale + `rotate/no_rotate …`; `p' = scale·(p·A) + t` |

`tedge-edge`, `tcoedge-coedge` and `tvertex-vertex` (tolerant variants) share the
leading fields. In SAT, logicals are words (`forward`/`reversed`,
`single`/`double`) and vectors are loose numbers (grouped per type, see
`_SAT_LAYOUT`).

Edge parameters: if the edge sense is reversed, the curve parameter is the
negated edge parameter. Always validate against the vertex positions; when
there are no parameters (SAT 4.0), project the vertices onto the curve.

### 4.5 bs3 curves/surfaces (in subtype blocks)

- Curve: `nubs|nurbs, degree, closure, n_knots, (knot, multiplicity)×n, control points (x y z [w])`.
- Surface: `nubs|nurbs, deg_u, deg_v, [rational: both|u|v], closure_u, closure_v, sing_u, sing_v, n_knots_u, n_knots_v, knots_u, knots_v, control points`.
- End multiplicities are stored as `degree`; a clamped knot vector needs
  one more at each end. Control points: **u varies fastest**.
- The closure words (`open`, `closed`, `periodic`; enums 0/1/2 in SAB)
  matter: a closed direction has the period of its domain, and evaluation
  and the inverse wrap there. Without that, faces on extruded ovals and
  revolved splines were triangulated across the seam (a hole in a
  table's fabric and a wedge on its top). Poles of splines are found
  geometrically (a boundary row of control points that is one point).
- `ref n` points to the n-th subtype block in the stream (pre-order, refs
  excluded).
- An intcurve's own 3D curve is the bs3 right after its subtype's header
  (name, then in newer streams a version and an approximation enum:
  `exact_int_cur 21500 E0 nubs ...`). A subtype whose slot holds no
  B-spline (`par_int_cur`, `blend_int_cur` written with knots only, enum
  1) has no 3D curve of its own; a `nubs` further on is a 2D curve, a
  support or a blend's centre curve. Until 2026-12-08 the first `nubs`
  anywhere was taken: 23 edges of inline blends in three drawings got a
  wrong curve, drawn without a note (a cable pass-through's faces filled from
  their boundary only, 0.88 mm off the reference).
- Procedural surfaces (`rb_blend_spl_sur`, `VBL_SURF`, `sweep_spl_sur`,
  `sum_spl_sur`, …) embed their support geometry's bs3 data too, and may store
  `nullbs` (no approximation). Taking the first bs3 found was wrong for ~60 %
  of the spline faces of Autodesk's condominium example drawing. Now all
  candidates are tried and the one that fits the face boundary is used (`SplineChoice`); if none fits
  within 10× tolerance, use the fallback. The fit is measured on every
  boundary point: on a sample of about 24 of them, whether a point that
  misses the spline counted depended on how the boundary was sampled (a
  cable grommet's two spline faces 1.06 mm off at one vertex were used
  once short edges had fewer points, refinement stalled against the
  boundary and the part grew by 38 %; until 2026-12-08). Pipes take
  their radius from a sample of about 48 points (the mean distance from
  the spine); the spine is chosen, and the fit checked, on every point
  (on the sample alone until 2026-12-08).
- Pipes (`pipe_spl_sur`) and rolling-ball blends (`rb_blend_spl_sur`) saved
  with `nullbs` only (51 faces of one chair) are evaluated as a
  `Pipe`: a circle swept along a spine. For a blend the spine is the ball
  centre curve (the `off_int_cur`, offset intersection of the supports) and
  the face is the part of the pipe between the contact curves. Every bs3
  curve in the subtype (nested `ref`s resolved) is a candidate spine
  (`PipeChoice`); the radius is the boundary's mean distance from it, and
  the candidate is used if the boundary stays within 10× tolerance of that
  radius. u is arc length along the spine, v the angle times r from a
  rotation-minimising frame; past its ends the spine runs on along the end
  tangents, unless the spine is closed (ends where it starts, in the same
  direction, by end tangents of second order: first-order differences
  differ by the curvature times their step, and a seam on a tight corner
  counted as open until 2026-12-08): then u is periodic. Round a closed spine that does not lie
  in a plane the frame comes back turned about the tangent (its
  holonomy); that turn is taken back evenly along the spine, so v is
  periodic too. Until 2026-12-07 such a spine counted as open and a round
  all along a non-planar edge (a cylinder-cylinder junction) folded. A
  blend all round a ring has a seam edge, the cross-section at the
  spine's start, twice in its loop; with u open both mapped to u = 0 and
  the face came out as overlapping layers of the tube (a lock's ring
  until 2026-12-07; an elliptic plate band's round was triangulated with
  a fallback). Since a pipe's side is not known, a loop on a pipe that
  does not wrap is always the patch inside it, never a hole in the whole
  tube (a face that really is a closed pipe minus a patch would be
  drawn as the patch, without a note; none seen). ACIS's normal convention
  for these is not in the file, so the triangles are oriented by the coedge
  loops (the face lies to their left).
- Curves on surfaces (`par_int_cur`): the ODA ACIS builder reduces their
  3D curve to its knots, so they are the surface along a 2D curve. The
  subtype holds version, an enum, the knots, the fit tolerance, an enum,
  two surface slots (a surface written inline, or `null_surface`) and two
  2D curve slots (`nubs`/`nurbs`, or `nullbs`); the first surface with a
  2D curve is used, in ACIS's own parameterisation: plane root + u U +
  v (N x U) with U as written; cone the base ellipse at angle v (minor
  = ratio (A x M)) moved u times the u scale along the ruling (radially
  by sin, along the axis by cos), u negated where the third logical
  (reverse_u) is set; sphere latitude u and longitude v from the u
  direction round the pole; torus u round the tube from outside towards
  the axis, v round the axis; splines every B-spline surface of the
  subtype. An intcurve marked reversed is the curve at -t. The edge is
  the surface at 512 points even in the 2D curve's parameter, joined
  straight; between them nothing is checked, so a 2D curve of very
  uneven speed could leave the edge more than the tolerance off,
  unreported (none seen). The curve is used only where it runs from the
  edge's start vertex to its end vertex within ten times its fit tolerance
  (at least 1e-5 of its size: the
  tolerance is written as 0 too, and vertices lie up to 1.5e-6 of the
  size off). A closed curve may be run from anywhere once round, past
  its end (a hole in a front panel started 0.0019 into its curve of
  36.95 and was dropped). Checked on 3,276 edges of real
  drawings (2026-12-07): every edge that fit, fit with these conventions
  (cones with and without reverse_u); no other logical was set, and a
  surface with one set is not used. Before, such edges were drawn
  straight: 3,110 faces in 72 drawings, a panel's curved profile flat at
  one end and the panel twisted. A `blend_int_cur` has the same slots;
  its surface is a rolling-ball blend (`rb_blend_spl_sur`, by reference),
  whose u runs across from its first support (u = 0) to its second
  (u = 1) and v along the ball centre curve. Where the 2D curve keeps u
  at 0 or 1 it is a contact curve: the foot of the centre curve's point
  at v on that support (supports written inline after the string
  `blend_support_surface`: planes, cylinders also elliptic, circular
  cones, spheres, tori; a support that is a curve, after
  `blend_support_curve`, is counted in the order but not read: until
  2026-12-07 a blend between a circle and a torus, a lock's rounded ring,
  lost its torus contact and the torus face was filled flat). The centre curve (the intcurve after the
  supports) is an approximation: on an elliptic plate's band it is up
  to 0.6 mm off the 3 mm ball's true centre, but its foot stays on the
  support; a foot farther than a quarter of the radius from the ball's
  radius is refused. That is the only check along the edge (its
  vertices are checked to the tolerance): a foot on either support
  passes it, so a contact curve can be off along its support by the
  centre curve's error (0.6 mm seen) without a note; the blend face uses
  the same centre curve, so face and edge still meet. Other u (the
  cross-section's parameterisation is not in the data) and
  `off_surf_int_cur` are not read; their faces keep
  the note.
- Sum surfaces (`sum_spl_sur`) are S(u, v) = C1(u) + C2(v) - P. Subtype:
  version, then for C1 and C2 each a curve and its interval (per end
  `bounded value`), then P, then the data every spline surface carries
  (closure, discontinuities; not read). The surface record's u and v
  ranges follow the subtype. Read are a `straight` (root, direction; the
  point at t is root + t·direction, the direction not of unit length:
  0.01 in the one drawing seen, with v near 3.7) and an `intcurve`
  with an `exact_int_cur` (its bs3 curve; with the intcurve's reverse
  flag the curve at u is the bs3 curve's at -u, interval [-1, 0]), or
  a `par_int_cur` (its surface along its 2D curve, see above; a panel's
  profile, whose four faces were filled from their boundary as twisted
  Coons grids, 3.2 mm off, until 2026-12-07). A closed curve closes
  its direction (an ellipse swept along a line: a plate band's inner
  wall, whose loop cut along its seam had no area in uv and gave no
  triangles, without a note, until 2026-12-07). They
  become an exact B-spline surface: control points the sums of the two
  curves' less P, weights their products; a line is bounded by the
  surface's range. Other curves are not read: such a face (an
  `int_int_cur` C1, 42 faces in the comparison) takes the spline
  approximations stored in the surface record, each used only within
  10× tolerance of the boundary, else the fallback.
- Surfaces of revolution (`rot_spl_sur`; SAT 4.0 writes `rotsur`, without
  the version) turn a profile about an axis, ACIS's u along the profile
  (its own parameter), v the angle, right-handed about the axis
  direction (checked on 27 comparison rows with the angle range as given,
  before the surface became the whole turn: the other hand left every
  face filled from its boundary; for the whole turn the point set is the
  same either hand, only the normal and the seam's place differ). Subtype: version (SAB), the profile, a
  `straight` (root, direction) or an `ellipse` (centre, normal, major
  axis, ratio), its interval (per end `bounded value`; SAT `I`/`F`), the
  axis (root, direction), then in SAB an enum, 2 where no approximating
  B-spline follows; then the u and v ranges, which a SAB record with an
  approximation (`nurbs` …, not read) has after the subtype instead.
  Read as an exact rational B-spline with u and v swapped (u the angle,
  backwards, so Su × Sv is still ACIS's normal), the angle a whole turn
  from the start of its range and closed, as a torus is round its axis:
  the grid start of a torus face (`torus_grid`) then takes a face bounded
  by its parameter lines on it too, unless the profile touches the axis.
  The arcs are pieces of at most an eighth of a turn: a rational arc's
  parameter runs unevenly, and on quarter turns refinement (which splits
  at parameter midpoints) gave up to 1.75 times a torus face's triangles.
  The inverse starts at the point's own angle about the axis (where the
  nearest point of a whole turn lies), from the profile sample nearest the
  point in its half-plane through the axis, and tries the next nearest
  samples where it ends more than 1e-6 of the surface's size off. From the
  start grid's nearest point it could end on the far side of a thin tube
  turned far from its axis (a tilted profile circle swept round is a
  flattened tube, whose far side is a nearest point of its own: 3 mm off,
  the face filled from its boundary); a grid as dense along the turn as
  along the profile (5286fd9) still missed from about 33 times the tube's
  radius on, and a tube thinner than ten tolerances would pass the
  surface's fit with its boundary mapped to the far side. Until 2026-12-08
  these faces kept the fallback, unless an approximation was saved.

### 4.6 Tessellation (`acis/tessellate.rs`)

1. Sample every edge once (cached per edge, so shared edges match). Straight
   edges are just their two ends; curves are subdivided adaptively to the
   deviation, into at least eight segments, except that a piece no longer
   than the absolute tolerance (0.1 mm, and within it) is one segment: an
   open curve that short is a single segment, a closed one keeps four. Not
   the body's tolerance, which is 0.1 % of a large body's size: a door's
   rounded rim (radius 0.88 mm, tolerance 1.85 mm) came out flat. (With
   eight always, a face filled from its boundary only got a Coons grid of 9
   x 9 points, 162 triangles, however small it was.) The edge's sense picks
   the curve parameter's sign; the other sign only when it fits the vertices
   clearly better: both fit a half circle from angle -pi, but trace opposite
   halves. A closed spline edge whose parameters do not fit starts at its
   vertex and wraps. An edge whose range runs across an end of a closed
   spline's knots (2.75 to 6 on knots 0 to 4, as ACIS gives a periodic
   curve's parameter) takes its parameter modulo the knots' span. That is
   decided for each sign on the range evaluated, sign times the edge's: a
   reversed edge's parameters are negated (-6 to -2.75 evaluated from 6
   to 2.75), and decided on the edge's own range it was not wrapped (the
   grommet below given reversed was still a flat disc; 9 edges in 4
   drawings were drawn by extrapolating the last span, up to 0.25 mm
   off). A range wholly past an end (-4 to 0, sense not set) is the curve
   run backwards, which the other sign finds; wrapped, both signs fit a
   closed edge's vertex and the sense drew 8 elliptical plates' rims
   forwards. Only a closed spline is wrapped. Unwrapped, such an edge stopped at the spline's end and came
   out the short way round: a cable grommet's 0.7 mm wall, given as one
   loop over its seam, did not close in the surface's parameters and was
   filled from its boundary as a flat 29 mm disc (2026-12-09: 22 such
   faces in 11 drawings; nine went from 13 % over the reference's area to
   0.25 %). Before any face of a body is triangulated, the curved
   edges whose points make a planar face's loops cross are sampled finer (a
   quarter of the tolerance a round, at most 4 rounds): two curves closer
   than their sagittas, each sampled on its own, crossed (a glide's hole
   0.025 mm inside its 5 mm rim, sampled as a 16-gon), ear clipping degraded
   and the face covered part of its hole. A face whose loops still cross
   after that (two arcs on one circle bounding a face of no width) is
   reported (`ACIS face loops left crossing each other`; ear clipping over
   crossing loops usually degrades, so such a face mostly carries
   `ACIS face triangulated with a fallback` as well), and every edge
   sampled finer for it goes back to its first sampling; so does every edge
   sampled finer for a face for which one of those edges was sampled finer
   too, and so on (one edge back, its fixed neighbour still fine, crossed
   again). A face that never crossed can cross in between (one of its
   edges back for another face, one kept) and is reported too. Later rounds
   look only at the faces of the edges just resampled.
2. Map loop points to the surface's own (u, v): plane = projection; cone =
   (arc length on the base, axial distance); sphere/torus = angles times
   radius; splines their own parameters. A point on a pole (sphere pole,
   cone apex, the two points where a spindle torus, its tube wider than its
   ring, meets its axis) has no u of its own and becomes a pole segment from
   its predecessor's u to its successor's (a point is on the pole when
   turning it round the axis a quarter period moves it by at most 1e-6 of
   its loop's size: vertices of bodies a little off their own centres lie
   1e-8 of it off the pole, and at 1e-9 a sphere's slot ends crossed
   themselves in uv and 138 sphere faces of one series drawing were filled
   from their boundary only, and at 1e-7 faces of five parts (armrests, a
   cushion) went wrong; refinement uses the same test, its step not
   shrinking with the face: with a hundredth of the face's u range, points
   of a narrow lune up to about the tolerance off the axis counted); a loop
   through a pole never runs around the axis, the pole segment takes the
   other way round instead. A loop that ends on a pole closes to its first
   point's u taken within half a period of the pole's predecessor (until
   2026-12-07 the correction went the wrong way: a hemisphere bounded by a
   great circle through both poles, a knob's tip, became the whole sphere
   plus the hemisphere, half of it inside out).
3. Unwrap periodic parameters. Loops that wrap around the seam are closed:
   two wrapping loops form a band (cut both at the same u, at a vertex
   that is not on a u-constant piece of either loop: cut along a ruling of
   the second, a tap's body ran down the cut and back up the ruling and
   ear clipping degraded; on a torus B is moved by
   whole periods in v to the face's side of A); one wrapping loop is closed
   over the pole/apex on the face's side. Loops that wrap in v only (a
   torus elbow) are closed the same way with u and v swapped. The seam cut
   and the meridians to a pole are boundary but no edge: they are sampled to
   the deviation too. Faces without loops cover the whole periodic domain
   (splines: their parameter domain). A whole torus or sphere starts from a
   grid as fine as the tolerance needs: the deviation of a 16 x 16 grid's
   sides in each direction, scaled with the square of the step, gives the
   fewest cells whose two sides together deviate at most the tolerance
   (which bounds the cells' diagonals where the surface curves the same way
   both ways); never fewer than 16 x 16 on a sphere and 32 steps a turn on
   a torus. Other surfaces start from their domain split in four forced
   rounds (16 x 16). The forced rounds on a slender torus refined its tube
   along with its ring (the diagonals' midpoints added tube rows each round
   the ring was split): a full torus with a ring 30 times its tube came out
   128 x 72 cells at 0.1 mm where 151 x 27 keep it. A torus face (not a
   spindle torus) bounded by its own parameter lines starts from a grid in
   (u, v) the same way, for the same reason (elbows had about three times
   the triangles their tolerance needs): two loops that each wrap once
   along one parameter at a constant other one (a band between two tube
   circles or two ring circles), or one loop round a uv rectangle whose
   sides are parameter lines; every loop point within about a thousandth of
   the tolerance of its line (the points only: a boundary drawn straight
   between points on the lines enters too, and refinement reports it as
   stopped converging, as on the ear-clipped path). One or both of a
   rectangle's sides across the tube may instead be a cut (any curve whose
   v rises along it, as where a handle's bend meets its straight part):
   the grid's columns end at the parameter line the cut first touches, the
   strip next to the cut is narrowed by the cut's spread in u, and the
   ladder joins the cut's own points to that column (such faces were
   refined from their ear-clipped boundary to 2,000 to 2,800 triangles
   where the grid keeps the tolerance with about 740; in a hand-made tube
   face 2,004 against 520). Only a cut whose spread in u is at most the
   grid's width, on a face ten tolerances across the tube: a cut slanting
   across most of the face makes its ladder long slivers, and on a strip
   a tolerance or two across the tolerance holds triangles standing up to
   45 degrees off the surface; both folded (a handle part's faces 7 to
   12 % larger than the surface, edge bandings' rounded strips up to 50 %,
   a strip 4 micrometres across 12 times; the hand-made cases came out
   0.2 and 1.7 % off from their ear-clipped boundary, 31 and 22 % from
   the grid). Its cells are sized so
   that their sides and diagonals keep the tolerance, measured as
   refinement measures them (the surface at the uv midpoint against the
   chord) at 33 places along the tube, the ends of the tube's range and the
   equators within it among them (a second-order estimate, or samples that
   missed the range's ends, left ladder diagonals 0.06 % over the
   tolerance; refinement split them and the splits kept splitting: a column
   foot's rim went from 1,282 to 6,912 triangles). The loops' own points
   are the grid's outer rows: lines along a band have a multiple of the
   first loop's points, aligned with them, a rectangle's inner rows and
   columns are multiples or divisors of its sides' steps; a ladder of
   triangles joins each loop to the grid's first line, that strip narrowed
   where the loop's points lie further apart than the grid's (to a quarter
   step where the loop's own chords leave no room). Refinement only splits
   the start (it rarely needs to), never flips it towards Delaunay, before
   or after a round: a flip can join points further apart than a cell, and
   after one split edge the flips re-diagonalised the whole face and grew
   it (d6bb28f's cascade from 1,282 to 6,912 triangles was this; a
   hand-made ladder with two edges over the tolerance went from 260 to 448,
   split only it is 262). The floors are a rectangle's two steps each
   way (so its inner grid has a point; on a 3 mm round at 1.58 mm the
   tolerance alone would take one step across the tube) and the round's
   (`ROUND_STEPS`): across the tube (a band's lines, a rectangle's rows)
   at least as many steps as the surface's normal turns in sixteenths of
   a turn, measured on 33 points at several places along the face (on a
   torus exactly the tube angle, on a surface of revolution its
   profile's), wherever the tolerance alone would take fewer: at a large
   body's tolerance a 3 mm rounded edge was one step across, a 45 degree
   chamfer 0.88 mm inside the round (0.90 of its area). The floor stops
   at the steps the absolute tolerance needs (a 1 mm round two a quarter,
   one under 0.35 mm one): on parts at 0.1 to 0.25 mm, rounds a few
   tenths of a millimetre across took four rows on strips narrower than
   their sides' sag along the ring, 45 faces came out up to 1.21 times
   their area, one with 14 triangles turned against the surface, and the
   floor grew the output by 0.7 % (the sum of triangles squared by 1.2 %)
   for deviations already under 0.1 mm. Faces of spheres and tori that
   start from their boundary (no grid: a rounded box's corner ball, a
   round cut obliquely) get a floor inside too, at a twelfth of a turn
   (`ROUND_STEPS_INSIDE`): refinement also splits an edge further off the
   surface than the absolute tolerance whose ends' normals (Su x Sv, next
   to a pole towards the other end) turn more than that. A twelfth of a
   turn sags 0.1 mm on a 3 mm ball, and almost all corner balls of the
   comparison are 1 to 3 mm. Before, a 3 mm corner ball at 0.5 mm was its
   24 boundary points ear-clipped into flat triangles, up to 0.48 mm
   inside (2026-12-09: 6,791 sphere faces in 897 files and 303 non-grid
   torus faces with a triangle across more than 80 degrees and more than
   0.1 mm off; after, 107 in 35 and 34 in 19, and 25 in 2 and 14 in 14
   once triangles without width are dropped, whose stored normals at a
   pole made the rest count). Of those left, every inner edge keeps
   0.1 mm or a twelfth of a turn: the spheres are 0.5 mm balls (24 of
   one drawing at a 0.46 mm tolerance, one at 0.1 mm), 0.13 to 0.15 mm
   off; the tori are small ones (r 0.5 to 1.25 mm) up to 0.21 mm off,
   most beside points their parameters miss, and one 0.37 mm off (see
   the notes below on output off its surface). A cushion's lemon
   tori (major radius below zero) once measured 1.6 mm off lie within
   their 0.47 mm tolerance: the 1.6 mm is measured from the tube on the
   point's own side of the axis; from the tube across the axis, which
   draws a lemon torus, they are 0.28 mm off. The rule costs 1.7 % more triangles (sum of squares +0.7 %,
   one more part over 20,000); four thin edge bands on curved plates move
   to a worse class against the reference while coming closer to the
   near-true mesh (largest distance 0.43 to 0.27-0.29 mm), the reference
   being 1.6 to 7 % short. At a sixteenth of a turn it cost 2.2 % and
   took one manufacturer to 0.967 of the reference's bytes, and it split
   edges spanning one boundary step of a face narrower than its boundary
   chords sag: the new points stood outside the frozen chords (a sphere
   lune 0.09 mm wide came out 3.15 times its area, folded; a tube's bend,
   R 7.5 mm r 3 mm, whose tube circle's eight samples lie on one line in
   uv, split slivers along that line until its 64 rounds were used up,
   for which an exception for edges on the boundary's uv line was added
   and is no longer needed). Without the 0.1 mm condition the output grew
   8.5 %; on every curved kind (cylinders, cones, splines too) 3.4 %. A rectangle that
   the floor gives more rows than the tolerance gets rows evenly across,
   those nearer the bottom at the bottom's u, those nearer the top at the
   top's (every cell a quad whose sides along u sag as the bottom's or the
   top's chords do), its left and right sides joined to the rows' ends,
   and is not refined: rows put at the grid's columns, between the sides'
   points where those chords sag up to the tolerance along the ring,
   folded an oval plate's rounded edge to 1.46 times its area, and
   refinement of the aligned rows measured their sag along the ring,
   which only the sides' points could remove, and tented the cells (2.16
   times). Where the bottom's and top's points are not at the same u, one
   ladder joins the two sets: between the rows (or a row and a side)
   where the fewest of its triangles turn against the surface, and among
   those where the rows' chords sag least along the strip (most off the
   surface); its diagonals are taken the other way where that turns a
   triangle less. A chord sagging along the strip widens or narrows the
   ladder's triangles by the two sides' difference in sag (a 3 mm round
   at 0.5 mm, its sides 24 uneven and 32 even steps: 0.8 % over and 2.1 %
   under its area with the ladder at the wrong end, 0.2 to 0.7 % under at
   the right one). The same rows (as many as the tolerance asks for,
   if more) go on a strip under 20 tolerances across where the tolerance
   alone gives the round as many rows or more, wherever rows at either
   side's points keep the tolerance along u: there the tolerance's rows
   stood at the grid's columns, between the sides' points, and
   refinement tented them where the sides' chords sag (3 mm rounds on
   plates 0.8 to 1.6 m long at 0.5 mm: 1.04 to 1.07 times their area, 4
   faces with 20 triangles turned; of 740 such strips 63 were over 1 %,
   13 are now, 0.2 to 3.5 %). Frozen, the cells' diagonals lie up to 8 %
   further off than the tolerance (0.54 mm at 0.5 mm), 14 % where a row
   at the coarser side's points runs near the other side. The 13 left
   over have sides sampled to different counts (a half ring in 10 and
   in 18 points: the bisection just over the tolerance on the larger
   radius): the coarse side's chords sag along the tube nearly a row's
   step, and the ladders next to it stand a little. Wider strips keep
   the grid: 20 to 50 tolerances across, the rows took 6 faces from 1.4 %
   over to within 1 % but lay up to 20 % off; wider, nothing for 36 %.
   Otherwise the loops' own points bound the steps along them (they are
   the neighbours' points) and the tolerance decides across a band. Other torus faces start
   from their ear-clipped boundary: a boundary that is not on parameter
   lines and cuts as above, and a rectangle less than
   ten tolerances wide along the ring (its ladders fanned a tube arc's
   points to one inner point: fins in the tube's cross-section, 1.34 times
   the area at one tolerance, 1.02 at five).
4. Outer loop = largest area; holes are bridged into it (a bridge must leave
   both rings into the region and touch no edge, not even at a vertex); ear
   clipping. Ears need a clearly positive area (near-collinear corners would
   be zero-area triangles, dropped later, leaving cracks), and a reflex
   corner on an ear's side, to the same rounding, blocks it (a notch's
   corner on the diagonal of a rectangle, a rounding error outside it, let
   the ear cut across the notch and the face was filled whole until
   2026-12-07); a remainder without ears is split along an inner diagonal,
   fanned only as the last resort and then only with forward triangles;
   boundary vertices left over on a straight run are inserted into the
   triangle edge they lie on (only one they lie on: the tip of a spike the
   boundary runs out and back along was put into whatever side it projected
   onto, which added a triangle outside the face, until 2026-12-07). Such a
   tip stays out and the face is reported (`ACIS face with a boundary point
   left out of its triangles`, since 2026-12-07; 106 faces in 40 drawings of
   the comparison): a neighbour that uses the point has a crack there. A
   zero-area loop (out and back along itself) gives nothing. Torus, spline
   and pipe faces are ear-clipped in the surface's metric (the mean first
   fundamental form of the boundary points), and a corner whose sine is at
   most 1e-5 counts as straight: it is no ear tip, and no ear side or
   diagonal may run along the boundary from it. A spline's domain edge is
   straight in uv but carries rounding noise of about 1e-9 after inversion;
   clipped by the sign of that noise, it became a fan of zero-area uv
   triangles, on the surface fins folding across the curved edge (gaps along
   a seat's front edge). The bounded triangulation is used only where it
   covers the polygon at least as fully as the plain one (not degraded, as
   many triangles); a sub-polygon whose corners are all straight is clipped
   without the bound.
5. Lawson edge flips to Delaunay (planes too), run until no flip is left: an
   edge flipped away is made again at most 4 times, which ends the flipping
   (in one plane metric Lawson flipping never makes it again anyway, so the
   flips are bounded by the pairs of points; with a metric that varies from
   quad to quad it can go round in circles). Never making it again left pipe
   faces reported that one return made Delaunay. A face left with a quad
   that is not Delaunay is reported (`ACIS face triangulation not flipped to
   Delaunay`); the test leaves out what its own rounding decides, else a
   nearly cocircular quad failed it with either diagonal. The flips had a
   budget of 30 per triangle: an ear-clipped fan between two long sampled
   arcs (a cylinder wall 1 m high and 2.8 m round, the 29 mm band round a
   plate of 1 m) needs flips growing with the square of the points to become
   their ladder, the budget ran out, and the fan's diagonals, up to 1 m off
   the surface, were bisected: walls with facets 12-17 mm into them at a
   tolerance of 1-1.4 mm, or a band of 35,612 triangles where its ladder has
   512. Then split interior edges whose surface midpoint lies further than
   the tolerance from the edge (less the distance the end points lie off the
   surface: a spline that only approximates the face would otherwise refine
   its border forever), flip again; at most 64 rounds (`MAX_REFINE_ROUNDS`) and 100,000 triangles
   per face, and refinement stops when the largest deviation has not halved
   in 8 rounds (a smooth surface quarters it every round; a face whose uv
   triangles do not follow the surface, where the parameterisation folds or
   jumps, kept the same deviation until it reached the triangle limit). Each
   of these is reported, each apart: `ACIS face refined to the triangle
   limit`, `ACIS face left coarser than the tolerance (refinement stopped
   converging)`, and, for a face that used up the 64 rounds, `ACIS face left
   coarser than the tolerance (refinement rounds used up)`. A start that
   refinement keeps as it is (a narrow strip one step across, or a round's
   rows on one: every edge in `boundary`) is measured once, each edge two
   triangles share as refinement measures it and each triangle at its uv
   centre (the surface there from the triangle's plane: on a surface
   curved both ways a triangle's middle lies further off than its sides'
   midpoints); with one further off the surface than the tolerance the
   face is reported as `ACIS face left coarser than the tolerance
   (rounded strip kept as built)` (a ladder's diagonal runs across the
   round and along the strip at once, and lies further off than the
   round's chord). The start is kept on purpose: split, such strips grew
   tents and folds (see `rect_grid`); the faces noted lie a few
   hundredths of a millimetre over the tolerance (2026-12-09: 98 faces,
   median 0.026 mm, at most 0.069 mm or 1.56 tolerances). A refined face
   (from a grid, see `torus_grid`, or from its boundary) with a triangle
   turned against its surface is reported as
   `ACIS face with triangles turned against its surface`: its normal
   against Su x Sv at its uv centre (the grid's triangles run
   counter-clockwise in uv), or, on a torus, against the normal at the
   torus point nearest to its centre. A round narrower than its long
   sides' chords sag (a 0.3 mm round at 0.5 mm, its sides' points not at
   the same places) runs past the tube's centre line; its triangles there
   face the round at their uv centre but not where they lie, and no
   ladder of the sides' points avoids that (2026-12-09: 57 faces in 19
   files of the comparison, rounds of 0.04 to 1 mm). A face started from
   its boundary does the same where it is narrower than its frozen
   boundary chords sag: its inner points, on the surface, stand outside
   them (until 2026-12-09 only grids were counted; since, 221 faces: the
   57 grid strips and 164 others, 106 spline, 39 cone, 12 sphere and 7
   torus faces, all but four tori the same without the turn rule; the
   four, one triangle each in tube faces of R 61-76 mm, r 2 mm at
   0.5 mm, come from the rule at a twelfth). Since then a face is
   counted only where two of its triangles sharing an edge fold by more
   than a right angle: a turned triangle that differs from its
   neighbours by less is not seen at normal size, and 84 of the 221
   faces had no such pair (2026-12-09: 135 faces in 80 files, 13 of the
   57 grid strips and 122 of the others, 65 spline, 39 cone, 11 sphere
   and 7 torus faces). Refinement drops
   its triangles without width (three points on one line in space, to
   1e-9 of the face's size: a pole's two corners, a point put on a
   boundary chord's line) before counting turned ones; their normals are
   noise (a whole sphere's 32 pole triangles were counted as turned), and
   the convert stage's `degenerate triangle dropped` note now counts only
   what other paths leave (2026-12-09: 264 to 213). Refinement measures
   an edge from its ends' own offsets (the surface at a point's uv from
   the point), so beside a point its surface parameters miss by more
   than the tolerance it cannot see how far its triangles lie off the
   surface. A refined face of a cone, sphere or torus with such a point
   is measured: each triangle's centre and edge midpoints, in closed
   form (a cone from the nearer of its two lines through the axis, an
   elliptic one from the point at the parameters; a torus from the
   nearer of the tube's two sides of the axis, as a lemon torus is drawn
   by the tube across it). Where one lies further off than the tolerance
   it is reported as `ACIS face whose output lies off its surface by
   more than the tolerance`. Among them the faces found far off without
   a note: a panel's tube faces (r 2 mm at 0.5 mm, 1.9 and 1.45 mm off)
   whose boundary points lie 1.5 mm off the torus they name, and a small
   torus (r 1.25 mm, 0.37 mm off at 0.1 mm) with a boundary point 3
   degrees off along the ring in uv. Counting every face with such a
   point, as at first, noted 577 faces in 242 files (435 cone, 109
   spline, 25 torus, 6 sphere, 2 pipe); of the 466 analytic ones the
   output of 359 lies within the tolerance (the cone faces' points are on
   the surface but at other parameters), so the note said nothing there.
   Measured, 107 faces in 67 files (81 cone, 24 torus, 2 sphere). Spline
   and pipe faces are not noted: their boundary points miss the spline
   that only approximates the face by design, and measured against that
   spline from the code's own inverse (80 of their 111 faces over the
   tolerance, 0.5 s over the comparison) the distance says how far the
   output lies off the approximation, not off the face. These notes
   count faces, and one face can carry more than one of them (a face not
   flipped to Delaunay can also stall, or have been triangulated with a
   fallback), so their counts do not add up to the faces with any note. An
   edge from a pole is measured along the meridian of its other end; the uv
   midpoint follows a spiral that never converges. On curved surfaces the
   flips are Delaunay in the surface's own metric: the uv points of each
   quad are mapped by the mean first fundamental form (E, F, G from
   differences) of its corners. In plain uv a stretched parameterisation
   (most spline surfaces; a torus whose tube is wider than its ring) gave
   triangles that were round in uv but slivers on the surface, and refining
   slivers until their long edges met the tolerance took many times the
   triangles, often up to the per-face limit. A cone or cylinder face is
   flipped in uv with v squashed tenfold, and a face longer than round
   further, until it is ten times wider round than long (v times 0.1 min(1,
   u extent / v extent)): there an edge deviates by how far it turns round
   the axis, not by its length, and a cone's normal is the same all along a
   ruling. In plain uv the Delaunay triangles joined points far apart round
   the axis and refinement went round until the stall rule stopped it: a rod
   90 times longer than round got rows of points joined across it, round
   after round, its largest deviation near the diameter, and stretches of it
   stayed a polygon of a few sides; a short wide face with a notch in one
   side (a lock barrel, 92 x 17 mm) kept twice the tolerance. Squashing only
   faces longer than round (v extent > u extent) left the second kind, and
   squashing only up to ten to one left the same face in plain uv once it
   ran round more than 4.6 rad; a factor of 0.01 instead of 0.1 gave the
   same triangles in the series drawings but more slivers that weld away.
   The deviation is measured from the edge, not from its midpoint: where the
   parameter runs unevenly, the uv midpoint lies to one side along the
   surface, an offset that shrinks only with the edge length.
6. The tolerance is per body: `max(0.1 mm / body scale, 0.1 % of the body
   diagonal)`, but at most `max(0.5 mm / body scale, 0.02 % of the body
   diagonal)`: 0.1 mm up to 0.1 m, 0.1 % of the size up to 0.5 m, 0.5 mm up
   to 2.5 m, 0.02 % of the size above (continuous and never falling with the
   size). The 0.5 mm (`COARSEST_M` in `convert.rs`, converted to drawing
   units like the 0.1 mm) keeps large bodies' rounds and arcs close: at
   0.1 % a 2.2 m plate's outline arcs were 2.3 mm inside the arc and a 3 mm
   rounded edge on it one chord. The 0.02 % is for drawings in millimetres
   whose coordinates are read as metres (OFML geometry is in metres; their
   references are just as large): 16 drawings of the comparison measure 43
   to 1,759 "m" (9 of them ACIS solids), and at 0.5 mm their parts came out
   with 5 to 54 times the triangles of their references (186,364 against
   7,298 on a 260 m part). The share does not keep them at what the 0.1 %
   rule gave them: it is five times finer than that, so the 260 m part has
   20,368 triangles (8,064 before the cap) and a 94 m one 4,200 (2,408;
   its reference 2,628), and a body of such a drawing 14.4 "m" across
   (14.4 mm) is drawn to 2.9 micrometres; whole drawings would have to be
   taken as millimetres to spare them, a decision left open. The body
   transform scale matters because bodies are often in mm.
   The diagonal is taken over the loop vertices, seven points along each
   curved edge (as the edge is sampled, its curve matched to its vertices
   at the absolute tolerance) and, for faces without loops, over a 16 x 16
   grid of their surface (before, a body of one whole torus had no size
   and got the 0.1 mm floor; until 2026-12-08 a disc's one vertex and a
   tube's two, one above the other, gave a size of nothing or of the
   tube's length, and such bodies were finer than the rule). The points
   lie on the body, so the tolerance never exceeds the rule's.
7. Orientation: the uv triangulation winds around Su x Sv; it is turned
   where `face.reversed XOR surface reversed` (cone with cos < 0, sphere
   with radius < 0, torus with minor radius < 0, spline-surface marked
   reversed), and everything is turned for a mirroring body transform.
   Coedge loops run counter-clockwise around the outward normal, so the
   boundary-only fallbacks and pipes are oriented by them. Ignoring the
   sense left many faces inside out.
8. An edge whose curve record was not read (an intcurve with no 3D curve
   the reader can use) or whose curve does not fit its vertices is drawn
   straight; a closed one shrinks to its vertex and its loop is dropped
   (a hole bounded by it is filled). Its faces are reported (`ACIS face
   with an edge curve not read (edge drawn straight or dropped)`): an
   elliptic plate's band lost its outer edge that way and its bottom ring
   came out as the full disc, with no note (2026-12-07). A spline curve
   fits its vertices if it passes within 20 times the body tolerance of
   both (projected onto it where its parameters are its own); a correct
   edge on an approximation coarser than that is drawn as a chord, or
   dropped if closed, and reported (none in the comparison drawings).
   Until 2026-12-08 the vertices were projected onto any spline curve and
   the edge drawn along it, without a note.
9. Fallbacks (reported as `ACIS face filled from its boundary only`): a 3- or
   4-edge face without a usable surface gets a Coons patch over its edges;
   anything else a triangulation of its boundary. Two faces of the
   condominium drawing (VBL_SURF without NURBS data) still need it. Flat
   fills of curved blends show as fans of creases (a chair seat before
   pipes were evaluated).
10. A face whose triangles have about no area (at most 1e-12 of the
    square of its boundary's size) although its boundary spans more than
    the tolerance is reported (`ACIS face drawn without area (its
    boundary spans more than the tolerance)`). A uv mapping that folds a
    face flat (a closure that was missed: a pipe round a closed spine
    taken as open, a sum surface swept from a closed curve) gives a
    zero-area polygon, ear clipping rightly gives nothing for it, and the
    face vanished without a note. Over the 15,121 drawings of the
    comparison the faces below 1e-7 either had no area at all or were
    real slivers (the thinnest 1.3e-9: a 2.4 um strip on a 477 mm plate);
    a face within the tolerance may vanish, its edges being a segment
    each (2026-12-07).

Normals come from the surfaces: at every corner the tessellator inverts
the point to (u, v) and takes Su x Sv (turned with the triangles). Smoothing
the facets instead (`mesh.rs`, as for meshes) shaded a chair's coarse
and sliver triangles in visible patches. Where the surface has no normal
(pole, apex) a corner takes its triangle's other corners' normals; faces
filled from their boundary only are smoothed by `mesh.rs` as before.

## 5. glTF output

- One node per INSERT instance, meshes shared per (block, style). Node
  `extras`: block name and handle.
- Accessors: float32 positions with exact float32 min/max; uint16 indices
  when ≤ 65535 vertices, else uint32. Buffers padded to 4 bytes.
- `json.dumps(..., allow_nan=False)`: a non-finite value is a bug upstream
  (it happened with garbage ACIS wire points ≈ 1e300).
- Empty drawings get a scene without `nodes` (an empty array is invalid).
- Equal texture images are stored once (files often give several MATERIALs
  the same texture).
- A block whose mesh is written relative to an offset (section 3,
  precision) gets the offset in its node matrix, or in a child node holding
  the mesh when the node also has block instances below it.

### 5.1 Compression (`--compress`, `compress.rs`)

A pass over the finished document, like gltfpack or glTF-Transform's
`optimize`; it relies on the writer's layout (one packed view per accessor).

- **Quantization** (`KHR_mesh_quantization`): positions as uint16 relative to
  the mesh's bounds, one step for all axes (extent / 65535), so the
  dequantization `T(min) * S(step)` is uniform and normals stay valid. Every
  node showing the mesh multiplies it into its matrix; a node with children
  hands the mesh to a new child instead. Normals are int16 normalized: with
  int8 (gltfpack's default) large smooth upholstery surfaces showed
  blotchy shading in Blender. UVs stay float32: they often leave 0..1
  (glTF-Transform's `quantize` skips them for the same reason).
- **Order**: meshoptimizer's vertex cache optimization for triangles, then
  vertices in first-use order (unused ones dropped). Triangles that
  collapse or turn over on the quantization grid are left out first (up to
  half the triangles of thin polyline bands in a 30 m drawing; slivers
  below 1/65535 of the mesh size elsewhere).
- **Coding** (`EXT_meshopt_compression`): vertex codec version 0
  (ATTRIBUTES, strides 8/8/8 for positions/normals/UVs), index codec
  version 1 (TRIANGLES, or INDICES for lines). The views point into a
  fallback buffer without data; the extensions are required.
- **Textures** (`EXT_texture_webp`): decoded with the `image` crate,
  encoded with libwebp at quality 85 (normal maps losslessly: they are
  data, and lossy coding bends the normals), kept only when smaller.
- Libraries: `meshopt-rs` (a pure Rust port of meshoptimizer 0.15, encoder
  and decoder), `libwebp-sys` (libwebp's C sources, compiled with `cc`), and
  `image` (pure Rust PNG/JPEG/WebP decoders). Draco and KTX2 would need C++
  encoders.
- Compatibility: Blender 4.2 reads quantization and WebP but not meshopt.
  Hence opt-in.
- The glTF reader (`input/gltf.rs`, for `gltf2dwg`) decodes meshopt views
  (with the octahedral, quaternion and exponential filters, strides up to 64
  bytes), reads quantized accessors, and turns WebP textures into PNG for
  the material archive.

Tests: `tests/convert.rs` checks a textured mesh, a block and a circle
(faces, lines, every vertex within one step, UVs, the WebP texture back as
PNG). The Windows build writes the same bytes.
Through `gltf2dwg` and back, slivers narrower than one step can collapse
when the DWG is read again (up to 1 % of the triangles of a dense chair).

## 6. Verification workflow

- `cargo test --release`: unit tests and the tests in
  `crates/dwg2gltf/tests/`, among them the BricsCAD shapes a fix was made
  for (`bricscad.rs`, section 10).
- Khronos validator: `npm install gltf-validator`, `node tools/qa/validate.js out/*.glb`.
- Visual check: `blender -b -P tools/qa/render.py -- in.glb out.png`, tile
  with `tools/qa/sheet.py`. Rendering with backface culling shows faces
  that point away from the viewer as holes.
- Cross-check: LibreDWG's `example_2000.dwg` (SAT text) and
  `example_2018.dwg` (ASM v4 in AcDs) are the same drawing and give the same
  35 triangles.

Triangle counts depend on the tolerance and refinement order; a change of
more than a few percent means a decoding bug.

## 7. Open issues

- Normals don't use the analytic surface normals; very coarse curved faces
  can show facets at the 30 degree crease.
- Source faults that stay visible to a topology check (they render
  correctly): folded MESH triangles lying back over a neighbour that faces
  the same way, and REGION and SURFACE sheets covering the same area. The
  condominium drawing's two VBL_SURF faces without NURBS data are filled
  from their boundary.
- `EDWG_DOUBLE_SIDED_FACES` is read for nothing: every glTF material is
  double-sided, which shows MESHes marked single-sided from both sides.
- Not exported: text, dimensions, hatches, leaders, images, lights,
  viewports, HELIX, MLINE, proxy entities.
- Shells that come out inside out because the source says so (kept, as
  every material is double-sided): a MESH whose stored normals point
  inwards, and a box split over three 3DSOLIDs that are not closed each.
- Speed: the Python version needed up to ~30 s for big ACIS files; the
  Rust version is about 20 times faster (single thread, Apple M-series).

## 8. The Rust port

- LibreDWG is linked in as a static library and `Dwg_Data` is read directly:
  no JSON, no JSON repair, no subprocess. GPL-3.0 stays required.
- Anyone with Rust and a C compiler can build it. `crates/libredwg-sys`
  vendors the decoder and encoder sources of a LibreDWG master snapshot
  (section 11; `vendor.sh` recreates them from the commit's archive and
  checks its SHA-256), and `build.rs` compiles them with
  the `cc` crate after writing `config.h` for the target, so autotools,
  network access and an installed LibreDWG are not needed. The bindings are
  generated once (`gen-bindings.sh`, bindgen) and checked in; their layout
  assertions hold on 64-bit little-endian targets, the only ones supported.
- The AcDs section is no longer dumped to a file: `libredwg-acds-keep-
  section.patch` keeps it in `Dwg_Data.acds.raw`. The MESH fix is upstream
  in the vendored snapshot (section 11).
- The module boundaries are the Python ones (section 1). The converter works
  on plain Rust data (`dwg::Drawing`), so its tests build drawings in memory,
  as the Python tests build JSON.
- The port keeps the Python semantics where they decide results: rounding
  half to even (`round`), the first element on ties (`min`, `max`), and the
  iteration order of the Delaunay flips. Python math errors mark a face as
  failed; in Rust `round` of NaN does the same, and so does a face whose
  triangles come out non-finite (a division by zero).
- Deliberate differences: exact coordinates instead of JSON-rounded ones
  (section 2.1); NURBS data with fewer control points than degree + 1 is
  rejected (Python evaluated it with wrapped negative indices); an ACIS edge,
  arc or ellipse whose start angle is so large that adding 2 pi changes
  nothing stops after 1000 turns (Python looped forever).
- Not yet tested: building with MSVC (`x86_64-pc-windows-msvc`).
  `config.h` has the MSVC settings and LibreDWG supports MSVC upstream.

## 9. DWG output (`gltf2dwg`)

```
glTF/GLB, OBJ, STL ──input::load──► Scene: meshes, materials, nodes
    ──export::write──► dwg_writer::DwgBuilder ──LibreDWG encoder──► DWG
```

| Rust (`crates/dwg2gltf/src/`) | Owns |
| --- | --- |
| `input/` | glTF/GLB (own reader on serde_json), OBJ + MTL, STL into one `Scene` |
| `export.rs` | instancing, transforms (Y-up to Z-up, units), layers, materials, material archives, stats |
| `dwg_writer.rs` | the only writing code that touches LibreDWG |
| `ofml.rs` | EDWG names and chunk sizes shared with the reader, material archives |

Output: r2010, r2013 or r2018 (default). Textures need MESH (r2010+) and
MATERIAL (r2007+); LibreDWG's r2007 writer (new in the `0459dc33`
snapshot) is not offered. Each primitive becomes a MESH
(level-0 cage, faces as given, unwelded vertices, only the vertices the
faces use); a mesh used by several nodes becomes a block with one INSERT per
node when the node matrix splits into OCS extrusion, rotation and scale
(`export::decompose`, checked against the reader's insert matrix), else a
transformed copy. Each material becomes a layer (its color), a MATERIAL
(diffuse color, opacity) and an embedded OFML material archive.

- Primitives above 2^20 faces are split into several MESHes: past 16M list
  values LibreDWG's object encoder returns early and writes an empty MESH
  without the error reaching the caller (`dwg_writer` refuses such sizes).
- Reading: a file that requires an extension outside the supported list is
  refused; `EXT_mesh_gpu_instancing` instances become nodes;
  `KHR_texture_transform` (and its `texCoord`) is applied to the UVs; morph
  targets at the mesh's default weights; `alphaMode` and `alphaCutoff` go
  into the material archive. Faces without normals get flat
  ones (glTF, STL) or, for OBJ, flat or smoothed per `s` group; a MESH
  without normals would otherwise be smoothed at 53 degrees (section 3).
  Partial `vt` keeps the others (the
  rest get 0, 0, reported). STL is binary unless the text starts with
  `solid` (after a byte order mark or blank lines), has a `facet` and no NUL
  bytes; the binary triangle count is taken from the header.
- OBJ and STL carry no units: `--input-units`, else meters with a warning.
  A primitive without a material is single-sided for glTF (its default
  material is).

### 9.1 What the written records contain

- The material archive is found by MATERIAL name only: NOD → `PXCAD_DICT` →
  `EDWG_MATERIAL_DICT` → XRECORD (310 chunks of any size, joined).
- `id.txt` holds an id that starts with `::`. We write
  `::gltf2dwg::<name>_<content hash>`, so equally named materials of
  different files stay apart.
- `material.mat` starts with `type common`; `dif r g b` (sRGB), `metallic`,
  `roughness`, `tex image png|jpg <stem>`. Transparency is `tra S` (OMATS 2.2:
  alpha = 1 − S); the writer does not emit it. `alphamode opaque|blend|mask
  <cutoff>` carries the glTF alpha mode; it is written for every textured
  material, so the reader tells opaque from unknown.
  `import` keeps the UVs stored on the mesh; `prjz` and the other mappings
  compute new ones.
- Each MESH gets its MATERIAL explicitly, not ByLayer.
- `EDWG_TEX_COORDS_2D`: chunks of whole u/v pairs (we write 112 bytes), one
  pair per vertex, v upwards. `ADSK_XREC_SUBDVERTEXNORMALS` (40/41/42 per
  vertex) applies at subdivision level 0 only; without normals a MESH is
  smoothed at `EDWG_NORMAL_SMOOTHNESS` degrees (default 53).
  `EDWG_DOUBLE_SIDED_FACES` 0 means single-sided; absent means double-sided.
- MESHes in files with these records have `dlevel` 2, `is_watertight` 0,
  level 0, `unknown_b1` 1, `unknown_b2` 0 and one zero crease per edge.

### 9.2 LibreDWG's encoder

`patches/libredwg-add-mesh-material.patch` in `crates/libredwg-sys`:

- Add API: `dwg_add_MESH` (edges derived from the faces), `dwg_add_MATERIAL`
  (creates `ACAD_MATERIAL` with ByLayer/ByBlock/Global and the header
  handles), `dwg_add_xdictionary`, and bulk `dwg_add_XRECORD_chunks` /
  `_reals` (the existing ones walk the whole value list per value).
  `dwg_add_XRECORD` now sets the owner handle and reactor.
- `dwg_add_Document` marks a drawing as a DXF import (0.14 also as a JSON
  import). Under the DXF flag 0.14's encoder replaced every MATERIAL with a
  placeholder; upstream no longer does. The patch also marks drawings made
  by the add API with `DWG_OPTS_ADDAPI` (see the material flags below). The
  JSON flag converts text from UTF-8 and keeps layer flags as given (0.14
  also cut XRECORD data at 32 KB), so the shim clears it while encoding.
  The DXF flag stays: it fills the r2004+ file header.
- The encoder rejected vectors of more than 0xff00 values, point lists of
  more than 65534 and repeats of more than 20000; real files exceed all three
  (one file: 115866 face values, 47596 edges). The bound is now 16M
  (`tests/to_dwg.rs` fails without each of the three).
- Objects over 0x7fff bytes: the size field grows from one word to two and
  the encoder moves the object 2 bytes. 0.14 moved `size + 3` bytes, but the
  placeholder header is 6 bytes (a 0 handle-stream size is written as 4-byte
  UMC), so the last 3 bytes, the handles, were lost: big MESHes lost their
  layer and material. Upstream now moves the whole object (from its start
  to `address + size`), and the patch's own fix is gone;
  `tests/to_dwg.rs` writes MESHes just over 0x7fff bytes.
- The encoder drops `material_flags` 3 unless built with `DEBUG_CLASSES`.
  With 0.14 the writer put the material into LibreDWG's plotstyle slot,
  which was the file's material slot (the flag swap, section 2). Upstream
  fixed the swap, so `patches/libredwg-entity-material.patch` keeps
  `material_flags` 3 for drawings made by the add API and the writer sets
  `material`. The entity bits in the file are the same as before;
  `tests/to_dwg.rs` checks that the MESHes read back with flags 3 and the
  MATERIAL as their first handle, as in files that carry EDWG records.
- Moving from 0.14 to master left MESH/MATERIAL output byte for byte the
  same (apart from the header timestamps). LINEs differ: 0.14's
  `bit_write_DD` compared the wrong words and always wrote the end point as
  a full double; master picks the shorter default-relative forms, which
  decode to the same values.
- Header values (shim `dwg2gltf_new`): `zero_one_or_three` 3 and the
  writer's `dwg_version`/`maint_version` as AutoCAD 2010 (29/37), ODA for
  r2013 (33/55) and AutoCAD 2018 (33/4). With `maint_version` 0 an r2013
  file had no `hsize` in its classes section while readers expect one.
- r2004+ data pages are LZ77-compressed (since the `0459dc33` snapshot;
  before, they were written uncompressed in zero-padded pages and every file
  was at least about 300 KB). The test inputs' DWGs went from a median of
  about 540 KB to about 21 KB and read back to the same GLBs.
- R2010+ header variables and classes sections are `sentinel, RL size, RL
  high size word, data, CRC-16 (seed 0xC0C1 over size, high word and data),
  end sentinel`, and AutoCAD/ODA count only the data in `size` and write 0
  as the high word. LibreDWG 0.14 counted the high word too (and wrote
  bitsize/8 into it for the classes), so ODA read the CRC 4 bytes too late
  and refused every file ("CRC does not match"). This was
  `libredwg-r2010-section-sizes.patch`; upstream now writes the same bytes.
  LibreDWG's reader does not check these CRCs, so the files read back fine
  here either way.

### 9.3 Verification

- `tests/to_dwg.rs`: a textured glTF with a block, two INSERTs and a sheared
  copy round-trips for r2010, r2013 and r2018 (world bounds, UVs, texture
  bytes, MATERIAL and PBR values); OBJ + MTL and STL inputs.
- Building the encoder into the library left reading unchanged: the GLBs
  were byte-identical before and after.
- `tests/to_dwg.rs` checks the header and classes sections byte by byte the
  way ODA reads them (size, high word, CRC, end sentinel) for every version,
  in the decompressed data pages. ODA File Converter 26 (Linux) opened the
  files of the previous snapshot; before the section size fix it refused
  all of them. The compressed files of `0459dc33` are not yet checked with
  it.
- Validation in AutoCAD/TrueView and BricsCAD is manual.
- Review cases (section 12): mirrored instances and copies, shear,
  non-uniform scale, strips, fans, sparse and strided accessors, UV set 1,
  instancing, morph targets, missing normals, far from the origin. Each
  triangle comes back with its winding, and normals within 1e-4.

### 9.4 Single-block DWG (`dwg2gltf --format dwg`, `--with-dwg`)

PDC2 keeps a single-block DWG next to each block's GEO; the BricsCAD chain
wrote it with WBLOCK (R2018, the original solids, exploded INSERTs). In
December 2026 pCon.planner showed the mesh re-encodings of eight parts
(`--format obj`, then `gltf2dwg`, R2018 and R2010) like the BricsCAD files,
without log errors, so `dwg2gltf` writes that mesh drawing directly:

- `FlatMesh::to_dwg` builds an `input::Scene` of one mesh (the flat
  positions and normals, the GEO's triangles once each:
  `FlatMesh::geo_triangles`, the triangles whose corners print as three
  positions) and hands it to `export::write`, the `gltf2dwg` path: Y-up
  turned to Z-up, MESH split above 2^20 faces, `ADSK_XREC_SUBDVERTEXNORMALS`
  per vertex, no material (layer `0`), no double-sided record (OFML:
  double-sided). The mesh-drawing test files carried exactly these records;
  whether the planner shades by the stored normals or by its own smoothing
  (53 degrees without normals) was not separated, so both inputs stay as
  they were.
- One conversion feeds both files; the DWG goes first, then the GEO, each
  through a short temporary name in the folder and a rename
  (`files::write_atomic`, used for every output); a GEO that cannot be
  written removes the DWG again, and a series drawing that fails removes
  the files of its earlier blocks (a guard in `write_series` that also
  runs when a panic unwinds). A temporary `<name>.dwg.tmp` was given up
  because it made block names of 247 to 251 bytes fail only with
  `--with-dwg`.
- Reproducible bytes: LibreDWG dates a new drawing with the time it is
  made (TDUCREATE/TDUUPDATE from `time()`, plus the local zone offset);
  `to_dwg` sets all four dates to 2000-01-01 (`WriteOptions::fixed_date`).
  Decoded, the drawing differs from the dated one only in those dates.
- Size: on the 145 blocks with a BricsCAD single-block DWG, 3.06 MB against
  3.48 MB (0.88x; three curved parts 3.1x to 4.4x, median 0.79x); over
  1,643 blocks of 23 series drawings 0.87x the bytes of their GEOs.
- Checked: `dwg2gltf <block>.dwg --format geo` returns the block's GEO byte
  for byte for 1,574 of the 1,643 blocks; the other 69 have the same
  triangle count, bounds and area, where the reader's 1 um weld moved a
  position across a rounding step of the fifth decimal. LibreDWG decodes
  all with no error bits; the header and classes sections are as ODA reads
  them (test and corpus).

## 10. Test drawings

`tests/bricscad`: DWG files made by BricsCAD from scripts, one known shape
in each drawing, in every DWG version from R14 to 2018, each with a right
answer in `expected.json` (from a formula where a shape has one, otherwise
from BricsCAD after reopening, never from the converter).
`tests/bricscad/measure.py` converts each file and compares bounds, area,
volume and facing with the right answer; `crates/dwg2gltf/tests/bricscad.rs`
checks the files a fix was made for. See `tests/bricscad/README.md`.

`tools/qa` compares the converter's GLBs with reference GLBs of the same
drawings, of any origin, over a folder of DWGs.

## 11. Upstream (LibreDWG)

The Rust build vendors master
[`0459dc33`](https://github.com/LibreDWG/libredwg/commit/0459dc33eb97c676e5fb702298eed91cc8a833b0)
(2026-11-26, nightly 0.14.9324) instead of a release: `NEWS` lists its
changes under "0.15 beta", among them the security fixes in the R2004/R2007
section readers and the 3DSOLID double free. The removed Python build
stayed on the 0.14 tarball with its own patches, as it needed a configure
script, which the master archive does not have.

Moving from `4f2aef33` (2026-11-05) to `0459dc33` changed no GLB of the
BricsCAD corpus; the R2010 extruded, revolved and swept surfaces now report
recoverable decode errors (section 4.1). DWGs written from the same inputs
read back to the same GLBs with both builds.

- MESH fix: PR https://github.com/LibreDWG/libredwg/pull/1435, merged
  2026-10-12. In the snapshot; the Rust build no longer applies the patch.
- Flag swap: issue https://github.com/LibreDWG/libredwg/issues/1436, fixed by
  76cf0d750 (2026-10-12, issue closed 2026-10-29). In the snapshot: the
  reader takes `material_flags` as decoded, and the writer sets `material`
  (section 9.2).
- Issue #1411 (AcDs section not read): upstream now reads the section and
  attaches the SAB data to the entities. The converter keeps its own parser
  and `libredwg-acds-keep-section.patch` (section 4.2).
- Upstream now does what these writer patches did: the overlarge-object
  length, the R2010+ header/classes section sizes and keeping MATERIALs of
  imports (no placeholders).
- Candidates from the DWG writer (section 9.2), not yet offered upstream:
  the MESH/MATERIAL/xdictionary add functions, the XRECORD owner, the bulk
  XRECORD appends, the encoder bounds and keeping explicit entity materials
  (`libredwg-entity-material.patch`).
- Found while moving to master, not yet reported upstream: the new embedded
  MTEXT decoding of R2010+ ATTRIB/ATTDEF reads `num_reactors` handles
  without checking the end of the stream, so a corrupt count hangs the
  decoder (`libredwg-embedded-mtext-reactors.patch` stops the loop; still
  unchecked in `0459dc33`).
- Not reported upstream: LOFTEDSURFACE is still a debugging class, so R14 to
  R2010 lofted surfaces lose their ACIS data without `DEBUG_CLASSES`
  (`libredwg-surface-acis.patch` decodes only that part); the plain SURFACE
  (AcDbSurface) has no class entry, so it loses its ACIS data before R2013
  (the same patch decodes it as a PLANESURFACE); the SAB size of
  R2010 surfaces runs to the end of the entity (section 4.1); the AcDs
  reader's segment index bound counts 16 bytes per entry instead of 12
  (section 4.2); R2007 REGIONs and 3DSOLIDs saved by an ODA library read
  `num_materials` from the wrong bits and report 0x40, losing nothing
  (section 4.1).
- `dwg_write_stream_file` calls the DXF writers even when they are not
  compiled (`DISABLE_DXF`), an implicit declaration that GCC 14 rejects;
  `libredwg-disable-dxf-build.patch` leaves the calls out.
- Upstream changed the add API's import flag from DXF + JSON to DXF only
  (GH #1499); the shim clears the JSON flag before encoding either way.

## 12. Geometry review (2026-10-11)

What a full review of the conversion's geometry found, and how. Tools (not
in the repository): a mesh checker over GLBs (welds by float32 position;
counts triangles whose normals oppose their winding, edges that two
neighbours run the same way, closed shells with negative volume), a
Blender ray test (a triangle whose front sees nothing of the outside while
its back does faces inwards; a closed room's floor is a false positive), a
per-face ACIS loop check (each coedge must run along its face's triangles
in their winding), and the Khronos validator.

- Missing faces: 80 `SURFACE` entities of a wall panel were
  skipped (section 3); ear clipping fell back to fans over self-crossing
  loops and dropped holes it could not bridge; boundary vertices left over
  on straight runs cracked shells open.
- Inside out: ACIS face and surface sense were ignored (10 to 39 % of the
  surface area of the ACIS files faced inwards); sphere caps always closed
  over the north pole; torus bands could take the other part of the tube;
  noise could mirror a cone's apex.
- Garbage: periodic NURBS faces triangulated across their seam, semicircle
  edges sampled along the wrong half.
- MESH: stored normals against the winding (18 triangles), slivers turning
  over in float32, the `EDWG_NORMAL_SMOOTHNESS` angle ignored, bow-tie and non-planar
  polygons with backward triangles, source winding faults.
- gltf2dwg: batch outputs overwriting each other, instancing and large
  meshes dropped silently, STL misdetection, smoothed instead of flat
  normals, unitless OBJ/STL.

## 13. WebAssembly build (three.js loader, 2026-10-13)

`crates/dwg2gltf-wasm` builds the converter for `wasm32-wasip1`, and
`packages/three-dwg-loader` runs it in the browser (`DWGLoader`, a module
worker per conversion slot).

- **Toolchain**: Rust's `wasm32-wasip1` target, with wasi-sdk 34 (clang 23)
  compiling LibreDWG. The vendored `cc` crate finds
  `$WASI_SDK_PATH/bin/wasm32-wasip1-clang` and the sysroot by itself.
  wasi-libc has everything the decoder uses. iconv and `USE_TRACING` are
  off, and LibreDWG uses no setjmp, threads, signals or mmap.
- **Rejected**:
  - Emscripten: a large SDK, JS glue, and a Rust target that changes often.
  - `wasm32-unknown-unknown`: no libc.
- **The module** imports only `wasi_snapshot_preview1` (12 functions,
  `src/wasi.js` implements them) and exports `memory` and the `dgl_*` C ABI.
  It is 5.9 MB after `wasm-opt -O3` (`-Oz` is smaller raw but larger with
  brotli: 940 KB against 913 KB).
- **Linking**: `-zstack-size=8388608 --stack-first`, because ACIS recursion
  needs more than the 1 MiB default, and a stack overflow should trap
  rather than overwrite statics.
- **Bindings**: wasm32 has 32-bit pointers and `size_t`, so
  `src/bindings_wasm32.rs` is generated separately. `gen-bindings.sh wasm32`
  needs:
  - `-fvisibility=default`. Without it, clang's wasm targets default to
    hidden visibility, and bindgen silently drops every hidden function,
    which here means all of the shim's.
  - With wasi-sdk's libclang, `--target=<host>` and `--sysroot=/` for the
    host file. Its default target is wasm32 and it has no glibc headers.
    Host regeneration with that libclang reproduces `bindings.rs` byte for
    byte. `config.h` takes `SIZEOF_SIZE_T` from the target.
- **One instance per file**: LibreDWG keeps state in statics, wasm memory
  never shrinks, and a trap leaves an instance unusable, so `core.js`
  instantiates the compiled module afresh for every conversion. That takes a
  few milliseconds. Panics abort; `core.js` turns traps into `DWGError`s
  (`panic`, `out-of-memory`, `crash`) using the captured stderr.
- **Results against native** (Node tests, `packages/three-dwg-loader/test`):
  - The summaries are identical.
  - The GLBs are byte-identical, except that an ACIS file can have float
    components one float32 ulp apart (at most 6e-8 m in the files tested)
    with identical JSON and indices: glibc and wasi-libc (musl) differ in
    the last bit of some `sin`, `cos` and `atan2` results.
  - Output is deterministic although `HashMap` seeds come from `random_get`.
- **Speed**: Node takes 1.3 to 1.5 times the native time, including
  instantiation. Memory is 10 to 75 MB per file on the files tested.

## 14. Drawings in meters that declare millimeters (2026-10-28)

OFML article geometry is often stored in meters in DWGs that declare
millimeters (INSUNITS 4), so INSUNITS makes it 1000x too small. Other
parts are genuine millimeters, also next to meter parts, and meters appear
under INSUNITS 1 and 5 too. No header variable (INSUNITS, MEASUREMENT,
LUNITS, extents, limits, text sizes, about 60 in all), writer (AppInfo: ODA
Teigha and AutoCAD in both groups), class list, dictionary, layer name or
ACIS header unit separates the two groups, and their sizes overlap.

So the shown units only change on request.

- Warning (`convert::tiny_drawing`): INSUNITS 1, 2, 4, 5, 10 or 14, no
  `units` given, and the scene less than 1 cm across (largest side of the
  world bounding box from the POSITION accessors' min/max through the node
  matrices, `GltfWriter::bounds`, before compression). Series DWGs: the
  largest of all series blocks, also when only some are converted (the
  loader's `only`); blocks are measured until one is 1 cm or more across.
- `--units auto` (`Options::auto_units`; wasm and three.js `units: 'auto'`):
  converts such a drawing again in meters (the curve deviation depends on
  the unit), so its output equals `--units m`; every other file's equals the
  default.

## 15. C interface and visible edges (2026-11-06)

`crates/dwg2gltf-capi` is the converter as a shared library for native
viewers (`include/dwg2gltf.h`, `bindings/delphi/Dwg2Gltf.pas`).

- **No second conversion path**: a scene is `convert_document` as for a
  GLB file (never compressed); the crate then copies the `GltfWriter`'s
  document and binary buffer into flat arrays. So the scene and the GLB
  (`dwg_scene_to_glb`, made from a clone of the writer on first use)
  cannot disagree, and the GLB is byte for byte the command's.
  `GltfWriter` only gained `Clone` and `binary()`.
- **Meshes**: the primitives of one glTF mesh go into one vertex buffer,
  one submesh each, indices widened to uint32 and made absolute. Line
  primitives have no normals or UVs: those are zero. UVs are present
  when any triangle submesh is textured (zero for the others). A base
  color texture's transform is already in the UVs (section 3); only a
  normal map can have its own `KHR_texture_transform`, which the material
  carries.
- **Nodes** are the glTF nodes in depth-first order from the root, so a
  parent comes before its children. World matrices are computed in double
  from the column-major glTF matrices; instances carry them as float.
  The unit scale is the length of the root matrix's first column (the
  units `--units auto` chose included).
- **Options**: `DwgOptions` begins with its `size`; fields past the
  caller's size take their defaults, so the struct can grow. All flags
  clear and all fields zero is the default (lines on, edges on, an empty
  drawing is an empty scene, as in the WebAssembly module). Units 0 is
  "the drawing's"; overriding with INSUNITS 0 would mean meters, which
  code 6 says as well. The curve deviation (0.1 mm) is a constant, not an
  option.
- **Errors and panics**: every function runs inside `catch_unwind` and
  reports a status code, with the message in a thread-local string.
  Conversion runs on a thread with a 256 MiB stack (reserved address
  space): a host thread may have only 1 MiB, and recursion over nested
  blocks and ACIS subtypes needs more (section 3.1).
- **Layout**: every struct field sits at a multiple of its size, so C,
  Rust `repr(C)` and Delphi (`{$ALIGN 8}`) agree without packing. A test
  prints `sizeof`/`offsetof` of every field from the header with the C
  compiler and compares them, and the `#define`s, with the Rust structs;
  another does the same for the Delphi unit with Free Pascal (Delphi
  mode), when installed, and runs `examples/delphi/SceneInfo.dpr` against
  the Linux library. `scripts/test-delphi.sh` repeats that with
  the Delphi compiler under Wine against the Windows DLL.
- **Visible edges** (`edges.rs`), per mesh over all its triangle
  submeshes:
  - Weld positions within 1e-5 of the mesh's bounding box diagonal (grid
    of that cell size, neighbouring cells searched), so vertices split for
    normals, UVs or materials are one. Edge indices point at the first
    vertex at a position.
  - Drop triangles that collapse, have collinear corners, or repeat
    another (also with the opposite winding, as a back face would).
  - An edge with one triangle is a boundary, with three or more
    non-manifold; with two it is a crease when the face normals differ by
    more than the crease angle (30 degrees by default) and the vertex
    normals of the two triangles differ along the edge (by more than about
    2.6 degrees at either end). The face normals are compared as if the two
    triangles were wound consistently (a pair running along the edge in
    the same direction has one normal negated), because triangles of
    different materials are oriented separately and a flat pair wound
    oppositely must not count as a 180 degree fold.
  - The vertex normals are the converter's own decision between smooth and
    hard (ACIS surface normals, MESH normals or smoothing, 30 degree
    smoothing elsewhere): a curved surface tessellated more coarsely than
    the crease angle but shaded smooth shows no facet edges (a helix sweep
    of a small circle had 174 edges by face angle alone, 32 with the
    normals: its two end rims).
  - A coplanar split therefore gives no edge, a smooth seam (cylinder)
    none. BricsCAD solids at 30 degrees: box 12, wedge 9, cylinder 128
    (two rims of 64 segments), cone 64 (its base rim), sphere and torus 0;
    every one of them welds closed (no boundary edges). Two cylindrical
    fillets meeting at a mitre show that seam (their faces fold by more
    than 30 degrees there; at 60 degrees it goes).
  - The meshes are shared out over the available cores.

## 16. GEO and OBJ output (2026-12-07)

`--format geo|obj` (or an `-o` ending in `.geo`/`.obj`) writes OFML mesh
files, so that PDC2 can convert DWGs without BricsCAD.

- **The GEO format** has no written specification; the Delphi sources are
  the definition: written by `Unit_DWGConvert.pas` /
  `Unit_DWGConvertEntities.pas` (PDC2's BricsCAD path), `ConvertObjToGeo`
  and `Dateilader3ds`, read by `GEO_Utils.LoadGeo` (the BlockViewer PDC2
  runs after every conversion), `CorrectGeos` and
  `OCDImporter/UnitGeoToObj.pas`. Line 1 is `<vertices> <face lines> 1`
  (readers ignore the `1`), then `x y z` per vertex (decimal point, 5
  decimals, no exponent, never `-0.00000`), then `3 a b c` per face with
  indices from 1. No normals, UVs, materials or comments; ASCII, CRLF after
  every line including the last.
- **Every triangle is written twice**, as `3 a b c` and directly after it
  `3 c b a`, and the face count says so. All existing writers do this,
  `CorrectGeos` repairs files that do not, and the viewer drops the
  duplicates again on load; a GEO with single faces would differ from
  every other one PDC2 handles.
- **Meters and block origin by default**: PDC2 runs the BricsCAD chain and
  dwg-rs side by side for a while, so the GEO has to land where BricsCAD's
  does. That chain writes the drawing's coordinates unchanged (OFML
  drawings hold meters whatever INSUNITS says) and reads the entities
  straight from the block definition without subtracting the base point.
  So the command line sets `Options::units` to meters unless `--units` is
  given (which also keeps the 0.1 mm tessellation tolerance right) and
  `Options::block_origin`, which leaves a series block at its own origin.
  The axes are glTF's Y-up rotation, (X, Y, Z) -> (X, Z, -Y), which is
  also the GEO convention.
- **Written from the finished scene** (`flat.rs`): the converter builds the
  glTF scene as for a GLB, then `flatten` walks the nodes, applies their
  world matrices and collects one triangle list; nothing is merged. So
  everything the GLB converts (ACIS solids, nested blocks, hidden layers,
  repairs) comes out the same. It reads the plain accessors, so it must run
  before `compress` (`flat_options` turns compression off for these
  extensions and the command line refuses `--compress`). Line primitives
  are skipped (the formats hold triangles only; `flat_options` turns lines
  off, so a lines-only drawing has nothing to convert). Under a mirroring
  matrix (negative determinant) the winding is reversed and normals use the
  inverse transpose, so triangles still face outwards.
- **OBJ** (`v`, `vn`, `f a//n`, 6 decimals, each triangle once, LF): OFML
  OBJs from Blender, Rhino and pCon.planner carry normals, and a graphic
  must not look different in pCon.planner than in PDC, so the OBJ has the
  converter's normals. It has no `vt`: PDC and the GEO have no UVs, both
  viewers project textures themselves, and UVs from the drawing would make
  pCon.planner map textures differently from PDC. No `.mtl`: materials come
  from `odb3d.csv`.
- **pCon.planner reads the OBJ**: a Process Monitor capture of
  pCon.planner ME 8.15 on 2026-12-07 showed that where `name.geo` and
  `name.obj` lie in the same OFML series folder, the planner opens only the
  `.obj` (8 of 8 names in the series checked), never the `.geo`. So the
  OBJ decides how an article looks in pCon.planner, while PDC2's own
  preview is built from the GEO. Whether the planner projects textures on
  an OBJ without `vt` lines the same way as on a GEO is not yet tested.
- **UVs on request** (2026-12-18): some parts need their texture to follow
  the shape, which no projection does (wood grain along an arc-shaped table
  top: u = arc length, v = radius). Since the planner reads the OBJ, an
  OBJ with `vt` gives them that; the default stays without `vt` for the
  reasons above (PDC and the GEO cannot follow, and stored UVs would make
  the planner map differently from PDC for every other part). Two opt-in
  steps:
  - `gltf2dwg --keep-uvs` (`WriteOptions::keep_uvs`): `export.rs` writes a
    primitive's UVs as `EDWG_TEX_COORDS_2D` also when its material has no
    texture (without it only textured materials get them). The UVs are
    those `input/gltf.rs` reads: the set the base color texture would use
    (`texCoord`, default 0) after `KHR_texture_transform`, v flipped as for
    textured meshes (v_dwg = 1 - v_gltf).
  - `dwg2gltf --format obj --obj-uvs` (`Options::obj_uvs`, kept only for
    `.obj` by `flat_options`; the command line refuses it for other
    formats): `TriangleBuilder::build` hands out the stored UVs as they
    are (`MeshData::stored_uvs`, no v flip, no material transform) beside
    the glTF ones, only when every triangle of the builder has them;
    `Converter::build_mesh` keeps them as doubles beside the document
    (`GltfWriter::set_stored_uvs`, by POSITION accessor; through a float32
    accessor the 6th decimal of a `vt` could differ from the stored
    double's);
    `flatten` collects them (`FlatMesh::uvs`) when every triangle primitive
    has them, else none; `to_obj` writes `vt` after `vn` and faces
    `f a/a/a`. So `v` and `vn` are byte for byte those without the option.
    Without stored UVs on every triangle, `write_scene` writes the OBJ
    without `vt` and warns on stderr with the file name. Stored UVs are
    the reader's (`EDWG_TEX_COORDS_2D`, else
    `ADSK_XREC_SUBDVERTEXTEXCOORDS`); an INSERT's matrix (mirrored too) and
    its geoscale do not change them.
  - Output vertices are still merged by position, normal and the glTF UV
    rounded to 1e-6 (`VertexKey`); a merged vertex keeps the stored UV of
    its first corner. Under a material transform that squeezes UVs
    together (scale far below 1) two different stored UVs could share a
    vertex; the UVs written by `--keep-uvs` are untransformed.
  - **glTF**: `Converter::build_mesh` writes `TEXCOORD_0` for textured
    materials (projected or stored, material transform applied), and with
    `--glb-uvs` (`Options::glb_uvs`, 2026-12-26) for untextured ones when
    every triangle has stored UVs, then (u, 1 - v) untransformed. Opt-in, so
    that output does not grow for those who do not map by UVs; the builder
    already splits vertices at their seams, so only the attribute is added.
  - GEO has no UVs and is unchanged; the `--with-dwg` single-block DWG
    (`FlatMesh::to_dwg`) carries none either. A DWG with stored UVs splits
    vertices at UV seams in the glTF (as before for textured materials),
    which GEO's welding by printed position undoes.
- **Command line**: `--list-blocks` prints `list_blocks` (named blocks with
  content, inserted or not, file order), the list PDC2's block selection
  shows; `--block` (repeatable, with `--seriesdwg`) passes names to
  `convert_series`, compared ignoring case, the first block in file order
  winning among names equal apart from case.
- **Which blocks `--seriesdwg` picks** (2026-12-08): named blocks with
  content that no INSERT outside model space uses. The first rule (no
  INSERT at all) took block libraries with an empty model space only; the
  customer's series drawings lay every article out in model space, an
  INSERT of each next to labels (in 50 such drawings every named block
  is inserted that way), and none of their articles is inserted by
  another block. Blocks
  that another block or a layout inserts stayed out. Owner decision the
  same day: every named block with content, exactly the `--list-blocks`
  list (not anonymous, not an xref), those other blocks insert included:
  a part used inside another block can be an article graphic of its own,
  and a missing graphic is worse than an extra file. Such a block stays
  an instance in the blocks that insert it.
