# dwg-rs

A DWG <-> glTF toolkit in Rust:

- `dwg2gltf` converts AutoCAD DWG drawings to glTF 2.0 (`.glb` or `.gltf`):
  meshes, curves, block instances, materials and textures, and ACIS solids
  and surfaces, tessellated by its own B-rep reader (no ACIS kernel needed);
  or to OFML `.geo`/`.obj` triangle meshes (see
  [GEO and OBJ](#geo-and-obj-ofml)) and `.egms` 2D symbols (see
  [EGMS](#egms-ofml-2d-symbols)). It reads the OFML extension data some
  exporters store in DWG files (per-vertex UVs and normals, embedded
  material archives, texture mapping).
- `gltf2dwg` converts glTF, OBJ and STL meshes back to DWG.
- `three-dwg-loader` runs the same converter in the browser, compiled to
  WebAssembly, as a three.js loader and exporter.

Self-contained executables: DWG decoding and encoding by
[LibreDWG](https://www.gnu.org/software/libredwg/), vendored and compiled
in, so nothing else needs to be installed. Builds with just Rust and a C
compiler: no autotools, no system libraries, no network access (the Rust
crates are vendored in `vendor/` too).

## Build

Needs Rust 1.85 or later ([rustup](https://rustup.rs)) and a C compiler
(Xcode command line tools, gcc/clang, or mingw-w64).

```sh
cargo build --release                  # -> target/release/dwg2gltf, gltf2dwg
cargo install --path crates/dwg2gltf   # or install them as commands
```

All dependencies are in the repository: LibreDWG's sources (patched, in
`crates/libredwg-sys/libredwg/`) and every Rust crate (`vendor/`, used through
`.cargo/config.toml`), so a checkout builds offline (`cargo build --release
--offline`). After changing dependencies, run `cargo vendor --locked vendor`
and commit `vendor/`.

Checked on macOS (arm64), Linux (arm64 and x86_64, gcc) and Windows x64
(cross-compiled with `--target x86_64-pc-windows-gnu` and mingw-w64). The
result depends only on the system's C runtime.

`scripts/build-windows.sh` builds the Windows `dwg2gltf.exe` for passing
on: without the build machine's directories (source paths in panic
messages and LibreDWG's `__FILE__` strings start at `/dwg-rs`, `/rust` or
`/cargo`) and without a symbol table (a backtrace shows addresses).

## Usage

```sh
dwg2gltf chair.dwg                  # -> chair.glb next to the input
dwg2gltf chair.dwg -o chair.gltf    # embedded-buffer .gltf
dwg2gltf drawings/ -o out/          # whole folder, recursively (subfolders kept)
```

OFML `.geo` and `.obj` files (see [GEO and OBJ](#geo-and-obj-ofml)):

```sh
dwg2gltf part.dwg --format geo                         # -> part.geo
dwg2gltf part.dwg --format obj                         # -> part.obj
dwg2gltf part.dwg -o out/part.geo                      # format from the extension
dwg2gltf --seriesdwg lib.dwg --format geo -o out/      # -> out/lib/<block>.geo
dwg2gltf --seriesdwg lib.dwg --format geo --block A --block B
dwg2gltf --list-blocks lib.dwg                         # block names, one per line
```

Single-block DWGs of the same triangles (see [Single-block DWG](#single-block-dwg)):

```sh
dwg2gltf --seriesdwg lib.dwg --format geo --with-dwg -o out/   # out/lib/<block>.geo and .dwg
dwg2gltf --seriesdwg lib.dwg --format dwg -o out/              # out/lib/<block>.dwg only
dwg2gltf part.dwg -o out/part.dwg                              # a whole drawing
dwg2gltf --seriesdwg lib.dwg --format geo --with-dwg -o out/ \
         --blocks-file chosen.txt --report run.json            # see Report file
```

OFML 2D symbols (see [EGMS](#egms-ofml-2d-symbols)):

```sh
dwg2gltf plan.dwg -o out/plan.egms                             # model space as one symbol
dwg2gltf --seriesdwg lib.dwg --format egms -o out/             # out/lib/<block>.egms
dwg2gltf --seriesdwg lib.dwg --format egms -o out/ \
         --blocks-file chosen.txt --report run.json
dwg2gltf --seriesdwg lib.dwg --format egms --with-dwg -o out/  # and <block>.dwg, 2D
```

Options: `--no-lines` drops wire geometry, `--plan-symbols` keeps the lines
of OFML 2D plan symbols (on layers `72_*_D2*` or in blocks `PEC_GFJ_GEO*`,
left out by default), `--units mm|cm|m|in|ft|...|auto` overrides the drawing
units, `--z-up` keeps DWG axes, `--format gltf|geo|obj|dwg|egms` picks the output
format when `-o` is not a file (default `glb`). An `-o` ending in `.glb`,
`.gltf`, `.geo`, `.obj`, `.dwg` or `.egms` (any case) is a file and its extension picks the
format; a `--format` that says otherwise is an argument error. Two inputs
that would write the same output file (`chair.dwg` next to `chair.DWG`, or
`model.glb` next to `model.stl` for `gltf2dwg`) are refused instead of
overwriting each other, and an output that would be its own input
(`--format dwg` without `-o`) fails that input: `FAILED part.dwg: the
output part.dwg is the input; pass -o`.

`--quad-split fixed` splits the 4-cornered faces of `3DFACE`, polyface
mesh, polygon mesh and `MESH` entities into triangles as BricsCAD does,
for output meant to match its exports triangle for triangle (see
[Orientation](#orientation)); `--quad-split auto`, the default, keeps the
split chosen by shape. It applies to every format with triangles (glb,
gltf, geo, obj, dwg); `--format egms` refuses it (exit code 2), as EGMS
has no triangles.

`dwg2gltf --version` names the build: `dwg2gltf 0.2.0 (1a2b3c4)`, the
commit it was built from, with `-dirty` when any tracked file of the
repository differed from it, staged or not: any crate, `vendor/`,
`Cargo.lock`, also a file that does not go into the binary such as this
README (untracked files do not count). A change to a tracked file makes
cargo build the binary again, so the suffix stays true. Built from sources that are not a git checkout of this repository (a
source archive), or without git, it is `dwg2gltf 0.2.0`. Only `--version`
shows it: the files the converter writes (the glTF `generator`, the report)
name the version alone, as before.

A drawing with nothing to convert (no triangles and no lines, for example
only text or only paper space) is an error: no file is written, the summary
says what was skipped, and `--allow-empty` writes the empty file anyway. In
a folder run every file is converted regardless of the others; a file that
fails is reported as `FAILED <file>: <reason>` (an internal error, a bug, as
`FAILED <file>: internal error: <message>`) and the run goes on. Only when
stdout cannot be written does the run stop: that drawing fails (its output
removed again) and `error: stdout cannot be written; <n> inputs not
converted` follows. Lines on stdout of a drawing that also has a `FAILED`
line are void (a summary cut short by a full disk can be among them).

Every output file is written whole or not at all: into a temporary file
in its folder (`~dwg2gltf-<process>-<n>.tmp`), renamed to its name when
complete and removed again when writing fails, also on a full disk. Only
a run that is killed can leave such a temporary file; a partial file
under an output's name is never left. With `--seriesdwg` a drawing is
written whole or not at all too: when it fails (a file that cannot be
written, a full disk, an internal error, a summary that cannot be
written to stdout), the files it wrote for its earlier blocks are
removed again, and so is its folder when the run made it. Files that the
failed run wrote over are gone with it; files it did not touch stay. No
output is written over an input: a series drawing in the output folder
under a block's file name fails (`cannot write out/Leg/Leg.dwg: it is
the input drawing`).

Writing through a temporary file means: the run needs the right to
create files in the output's folder (an existing writable output in a
folder without it fails); an output that exists is replaced by a new
file, so a symbolic link at its name is replaced, not followed, and the
new file has the folder's default permissions, not the old file's; a
read-only output is refused with the system's error. On Windows a rename
that another program (a virus scanner, the indexer) blocks for a moment
is tried again for about a second.

A run that is killed (or ended by a timeout) cleans up nothing: it can
leave the blocks of the drawing it was writing that were complete,
possibly a block's DWG without its GEO, and `~dwg2gltf-<pid>-<n>.tmp`
files, which no later run removes; it writes no report. A caller should
write each run into a fresh folder, or clear the folder after a kill, a
timeout or a missing report.

Exit codes:

| Code | Meaning |
| --- | --- |
| 0 | every input converted |
| 1 | at least one input failed (unreadable, internal error, cannot write, or its summary could not be written to stdout: then its output is removed again), or the `--report` file could not be written at the end |
| 2 | bad arguments, or no input files found |
| 3 | no input failed, but at least one had nothing to convert (no file written for it) |

`--seriesdwg` follows the same rules for the drawing: a series DWG whose
blocks all have nothing to show is code 3, and no folder is written. But a
block with nothing to show never gets a file: `--allow-empty` makes such a
series code 0 and lists its blocks as without geometry, and writes no file
for them (only their empty folder).

### Warnings

Besides the `skipped:` counts (each skipped entity is counted once, with one
reason), these losses are reported as `warning:` lines:

- `LibreDWG reported recoverable decode errors (0x...): output may be
  incomplete`: LibreDWG skipped parts of the file it could not decode (the
  bits are its `DWG_ERR_*` codes). Not printed when the only bits set are
  0x4 (an object class LibreDWG does not decode; such entities appear in
  the `skipped:` counts by their class) and 0x40 (a value out of bounds,
  which LibreDWG clamps or stops that object's decoding at): a third of
  the drawings compared carry them, plain ones too, without a sign in the
  output. The word itself stays in `Drawing::decode_error`.
- `paper space has N entities that are not converted`: only model space is
  converted; layouts are not. `model space is empty, but paper space has N
  entities, which are not converted` when that is all there is.
- `INSERT of external reference <name> (not resolved)`: the block lives in
  another drawing, which is not read (counted as `skipped: INSERT (xref)`).
- `the drawing needs more than N block instances|triangles|line points (the
  limit); the rest is left out` (see Limits).
- `the drawing has no units (INSUNITS 0) ...`, `the drawing is less than 1 cm
  across ...` (see below) and the series DWG hint.

### Limits

Crafted or damaged drawings could make the converter allocate without end
or recurse until the stack overflows. These limits stop that; each was
measured (raised until the process was killed or overflowed, then set below
that point; see `crates/dwg2gltf/src/limits.rs` and
`examples/limit_probe.rs`). Real drawings stay far below them:

| Limit | Value | Measured crash point | Largest real value seen |
| --- | --- | --- | --- |
| block instances per drawing (MINSERT cells included) | 1 000 000 | ~1.4 M MINSERT cells or ~3.3 M nested instances at 8 GB | 5 708 |
| triangles per drawing (before instancing) | 10 000 000 | ~13.5 M at 8 GB | 2.2 M |
| polyline points per drawing | 60 000 000 | ~95 M at 8 GB | ~142 000 |
| INSERT nesting depth | 1 000 | 2 000-5 000 on a 2 MiB stack, 20 000-50 000 on 8 MiB | 16 |
| SPLINE degree (ACIS splines too) | 100 | degree 2000: 82 s for one spline | 5 (AutoCAD allows 25); ACIS 6 |
| ACIS subtype nesting | 10 000 | 20 000-40 000 on a 2 MiB stack | 8 |
| triangles per ACIS face | 100 000 | refinement 0.15 s per face at the limit; the boundary's triangulation before it is not bounded by it (it grows faster than the square of the boundary's points: 65 536 points 27 s; only the edges' sampling, at most 4 097 points an edge, limits them) | slowest face 0.2 s; largest boundary 5 037 points (0.03 s) |
| control points of an ACIS sum surface (a curve swept along another) | 1 000 000 | two curves of 50 000 points would take 60 GB (computed) | 1 026 |
| control points one ACIS stream keeps (its faces' surfaces and edges' curves) | 4 000 000 | records sharing one sum surface of 1 M points: 40 MB each, 40 GB from a 100 KB file | 351 141 (1.07 M in one drawing) |
| tokens an ACIS subtype unfolds to with those it refers to | 50 000 000 | (at the limit 2.0-2.6 s and 2.37 GB peak) | 10.2 M (next largest 21 000) |
| tokens all unfoldings of one ACIS stream produce together | 200 000 000 | (about 10 s) | 40.6 M (next largest 1.3 M) |

The memory limits are sized so one drawing stays below about 6 GB; reaching
two of them in the same drawing can add up. A block that inserts itself
(directly or through other blocks; AutoCAD refuses these) is left out as
`INSERT (block inserts itself)` instead of being repeated down to the nesting limit.
Values that are garbage rather than large are rejected without a limit: an
arc sweeps at most one full turn, non-finite angles give no geometry, and an
ACIS spline whose knots ask for more control points than its data holds is
not read. Running out of memory or stack outside these limits still aborts
the process (Rust cannot catch that); please report such a file.

### Drawings in meters that say millimeters

```sh
dwg2gltf --units auto drawings/ -o out/
```

Some exporters of OFML geometry store drawings in meters but declare
millimeters (INSUNITS 4), so they come out 1000 times too small. Nothing
inside a file tells which is right, and the same folder can hold genuine
millimeter parts too. So the units are only changed on request:

- A drawing in millimeters, centimeters, decimeters, inches, feet or yards
  that comes out less than 1 cm across gets a warning.
- `--units auto` takes those drawings as meters and keeps the others. A
  series DWG is judged by its largest block, for all of its blocks.
- `--units m` takes every drawing as meters.

### Series DWGs (block libraries)

```sh
dwg2gltf --seriesdwg library.dwg -o out/   # -> out/library/<block>.glb, one per article
```

A series DWG keeps its articles as block definitions. Model space is
either empty, so a plain conversion gives an empty file (and a warning that
points here), or lays the articles out, an `INSERT` of each. `--seriesdwg`
(alias `--blocks`) writes every named block with content, the blocks
`--list-blocks` prints (not anonymous, not an xref), each with its base
point at the origin. A block that another block inserts is written as a
file of its own too (a handle can be an article alone) and stays an
instance inside the blocks that insert it. Model space itself is
not written (a warning says so when it has content). File names are the block names, made safe for Windows;
names equal apart from case, or equal once made safe (`A/B` and `A_B`), get `~2`, `~3`, ... in
the order of the drawing's blocks, so such a name can move to another block
when a block is added before it. Blocks with nothing to show
(only annotation or hidden layers) are listed and skipped. A drawing without
named blocks with content fails with a hint to convert it without `--seriesdwg`.

```sh
dwg2gltf --list-blocks library.dwg                     # one name per line
dwg2gltf --seriesdwg library.dwg --block Leg --block "Table B" -o out/
```

`--list-blocks` prints the name of every named block with content (not an
xref, not starting with `*`), inserted or not, one per line in file order,
UTF-8, and nothing else on stdout; it takes exactly one drawing and writes
no files. `--block <name>` (repeatable, only with `--seriesdwg`) converts
exactly the named blocks instead of all of them. Names compare ignoring case, as in DWG; of two blocks
whose names differ only in case, `--block` picks the first in the file, so
the second cannot be chosen by name. A name that matches no block fails the
drawing (`no block named "<name>" in the drawing (--list-blocks shows
them)`), and no block of it is converted: the names come from
`--list-blocks` of the same file, so a name it does not have means the
drawing changed since, and the whole selection is in doubt.

`--blocks-file <file>` (only with `--seriesdwg`, not with `--block`) takes
the same selection from a file, without the command line's length limit
(32,767 characters on Windows): UTF-8, one name per line exactly as
`--list-blocks` prints them, LF or CRLF line ends, a byte order mark and
empty lines skipped, nothing else trimmed. A file that cannot be read, is
not UTF-8 or names no block is an argument error (exit code 2).

Decoding the drawing is most of the time of `--list-blocks` as of a
conversion: on a 140 MB series drawing with 578 blocks, 45 s for the list
(LibreDWG's decode 31 s, copying it 9 s, the rest under 2 s), 50 s for
the conversion of every block to GEO, which decodes the file again (56 s
with `--with-dwg`), on this machine.

### Report file

`--report <file>` (only with `--seriesdwg`) writes, at the end of the run,
what each drawing and each block came to as JSON (UTF-8, no byte order
mark), for callers that read a file instead of parsing the summary on
stdout. Stdout and the exit codes stay as above.

- The name must end in `.json` (any case), which no input or output of
  the run does, and must not be an input or the `--blocks-file`;
  otherwise `error: --report <file>: <why>` and exit code 2, before
  anything is removed or written. `--blocks-file` is only read, whole,
  before anything is written.
- A report from an earlier run is removed as soon as the report's path
  has passed that check, before the other arguments are checked. Then a
  file is made and removed in the report's folder: a folder that is
  missing or read-only is `error: cannot write <file>: <reason>` and exit
  code 2, before anything is converted.
- The report is written whole at the end (as every output, see above).

What the report file means after each exit code:

| Exit code | Report |
| --- | --- |
| 0, 3 | present and complete: a record per drawing |
| 1 | present and complete, the failed drawings with status `failed`; absent when the report itself could not be written at the end (`error: cannot write <file>: …`) |
| 2 | absent (an argument error, no input found): not written, and one from an earlier run removed, except when the report's own path was refused or the command line could not be parsed at all (clap's usage error), where the file at that path is not touched |
| killed | absent, or the last run's when killed before the arguments were read; the output folder holds what the run had finished (see above: clear it) |

```json
{
  "report": "dwg2gltf series",
  "version": 1,
  "dwg2gltf": "0.2.0",
  "drawings": [
    {
      "input": "lib.dwg",
      "folder": "out/lib",
      "status": "converted",
      "error": null,
      "warnings": [],
      "blocks": [
        {
          "name": "Table B",
          "status": "written",
          "files": ["out/lib/Table B.geo", "out/lib/Table B.dwg"],
          "triangles": 24,
          "lines": 0,
          "instances": 1,
          "converted": {"MESH": 2},
          "repaired": {},
          "skipped": {},
          "warnings": []
        },
        {
          "name": "Plan",
          "status": "without geometry",
          "files": [],
          "triangles": 0,
          "lines": 0,
          "instances": 0,
          "converted": {},
          "repaired": {},
          "skipped": {"LINE (no geometry)": 2},
          "warnings": []
        }
      ]
    }
  ]
}
```

- `version` counts up when a reader has to change; fields may be added
  without that.
- One record per input drawing in the order converted; inputs not
  converted because the run stopped (stdout cannot be written) have none.
- `status`: `converted`; `nothing to convert` (exit code 3: no chosen block
  has anything to show; its blocks are listed, all without geometry);
  `failed` (exit code 1, `error` says why, `blocks` is empty, and no file
  the run wrote for the drawing is left).
  `error` is `null` when converted.
- `warnings` of a drawing: all its warnings (its blocks' too), as stdout
  prints them.
- `blocks`: every block converted, in the order asked for (`--block`,
  `--blocks-file`) or the file's order, once each. `name` is the name in
  the drawing (the selection may differ in case). `status` is `written` or
  `without geometry` (nothing 3D to show, such as a plan symbol of lines
  only: no file; for `--format egms` nothing 2D to show, such as a block of
  3D only). `files` are the paths written for the block, built from
  `-o` as on stdout: its `.geo` (or `.obj`, `.glb`, `.dwg`, `.egms`), then with
  `--with-dwg` its `.dwg`. For EGMS, `lines` counts the records written
  (lines, arcs, circles, ellipses, points, texts) and `triangles` is 0,
  and `layers` (EGMS only) names the layers of the entities in the symbol
  once each, in the order of their first record (the first is the file's
  `layer` record; empty without geometry), so that a caller can check
  every layer, where the file names only one.
  Use these paths rather than the naming rule
  above. The counts are the block's own: `converted`, `repaired` and
  `skipped` map the labels of the stdout lines of those names to counts.


### Compressed output

```sh
dwg2gltf chair.dwg --compress       # about 2.5x smaller, for the web
```

`--compress` optimizes and compresses the file the way gltfpack and
glTF-Transform do:

- vertex positions are stored as 16-bit integers over each mesh's bounds and
  normals as 16-bit (`KHR_mesh_quantization`);
- triangles and vertices are reordered for the GPU vertex cache;
- vertex and index data are compressed with meshoptimizer's codecs
  (`EXT_meshopt_compression`);
- textures are re-encoded as WebP at quality 85 when that is smaller
  (`EXT_texture_webp`); normal maps losslessly.

The error is at most half a quantization step, 1/(2 x 65535) of a mesh's
size (0.015 mm for a 2 m sofa).
three.js, Babylon.js, model-viewer and glTF-Transform read these files.
Importers without meshopt support (Blender 4.2, for one) do not, so plain
output stays the default. Equal textures are stored once either way.

## GEO and OBJ (OFML)

`--format geo` and `--format obj` (or an `-o` file ending in `.geo` or
`.obj`) write the converted geometry as one flat list of triangles, with
block inserts resolved into world coordinates, for OFML data:

- `.geo`: the plain text mesh format of the OFML tools: a line
  `<vertices> <faces> 1`, the vertices (`x y z`, 5 decimals without
  trailing zeros: `0.5`, `1`, `0`, never `-0`), then the faces (`3 a b c`,
  counting from 1). Corners that print the same are one vertex, listed
  where they first occur, so faces share vertices across hard edges too (a
  box has 8 vertices, not 24). Reference GEO files differ in this: some
  share vertices across hard edges as well, others keep a vertex per side
  of a hard edge and share them only within curved surfaces. GEO carries no
  normals; how a reader shades a shared vertex is up to the reader. A
  triangle with two corners at one printed position has no area and is
  left out. Every triangle is written in both windings (`3 a b c`
  followed by `3 c b a`), as the other GEO writers do. CRLF line ends.
- `.obj`: `v` and `vn` lines (6 decimals) and faces `f a//n b//n c//n`, each
  triangle once. Vertex normals as in the glTF output; no texture
  coordinates, no materials, no `.mtl` file (materials come from the OFML
  data). LF line ends.
- `--obj-uvs` (with `--format obj`, also with `--seriesdwg` and
  `--with-dwg`): `vt u v` lines after the normals, one per vertex, and
  faces `f a/a/a`, when every triangle of the file has UVs stored in the
  drawing (`EDWG_TEX_COORDS_2D`, as `gltf2dwg --keep-uvs` writes them).
  The numbers are the stored ones (v upwards, 6 decimals): no projection,
  no material transform, no unit scaling, unchanged by mirroring inserts.
  The `v` and `vn` lines stay as without the option. A file with a
  triangle without stored UVs is written without `vt`, as without the
  option, and stderr names it: `warning: <file>: not every triangle has
  stored UVs (EDWG_TEX_COORDS_2D); written without vt`. The GEO and the
  `--with-dwg` DWG never carry UVs.

Coordinates:

- Axes: a DWG point (X, Y, Z) is written as (X, Z, -Y), Y up, as in glTF.
  `--z-up` keeps the DWG axes, which is not the OFML convention.
- Units: the coordinates are taken as meters and written unchanged, because
  OFML drawings hold meters whatever INSUNITS says. `--units <unit>`
  converts from that unit to meters as for glTF, `--units auto` included.
- With `--seriesdwg` each block keeps its own coordinate origin (its base
  point is not moved to the origin, unlike glTF output), so the file lines
  up with the GEO the BricsCAD chain writes.

Lines (lines, arcs, polylines) are never written, so `--no-lines` and
`--plan-symbols` change nothing here; a drawing or block with only lines has
nothing to convert (`--allow-empty` writes `0 0 1` or an empty OBJ).
`--compress` is refused (exit 2).

A Process Monitor capture of pCon.planner ME 8.15 (2026-12-07) showed that
where `name.geo` and `name.obj` lie in the same OFML series folder, the
planner opens only the `.obj` (8 of 8 names in the series checked), never the
`.geo`. So the OBJ decides how an article looks in pCon.planner, while PDC2's
own preview is built from the GEO. Whether pCon.planner projects textures on
an OBJ without `vt` lines the same way as on a GEO is not yet tested. For
parts whose texture must follow the shape (wood grain along an arc),
`gltf2dwg --keep-uvs` and `dwg2gltf --format obj --obj-uvs` carry UVs from
a glTF to the OBJ:

```sh
gltf2dwg top.glb --keep-uvs -o top.dwg
dwg2gltf top.dwg --format obj --obj-uvs     # top.obj with vt lines
```

## Single-block DWG

`--format dwg` (or an `-o` file ending in `.dwg`) writes the triangles of
the GEO as a DWG, the single-block DWG PDC2 keeps next to each block's GEO;
with `--seriesdwg --format geo` (or `obj`), `--with-dwg` writes each
block's DWG next to its file, `<block>.dwg`, from the same conversion:

- Content: the GEO's triangles, each once (the GEO has every triangle in
  both windings), as one `MESH` (several above 2^20 faces) on layer `0`,
  with a normal per vertex (`ADSK_XREC_SUBDVERTEXNORMALS`) and no
  `EDWG_DOUBLE_SIDED_FACES` record, which OFML reads as double-sided. No
  solids, no materials, no lines: what has no triangles gets no DWG (a
  block of lines only is listed as without geometry, as for GEO).
- Coordinates: as the GEO's, in DWG's axes (Z up: GEO (X, Y, Z) is DWG
  (X, -Z, Y)), INSUNITS meters; with `--seriesdwg` in the block's own
  coordinates (its base point not moved). `--units` applies as for GEO.
- Version R2018. This is the drawing `--format obj` followed by
  `gltf2dwg` writes (without OBJ's rounding to 6 decimals), which
  pCon.planner showed like the BricsCAD chain's single-block DWG of the
  same part (R2018 and R2010 alike, 2026-12).
- The same drawing gives the same bytes each time, as the GEO does: the
  DWG is dated 2000-01-01, not with the time it is written (`gltf2dwg`
  keeps the time of writing).
- A block gets both files or neither, also on a full disk: its DWG is
  written first, then its GEO, each whole or not at all (see
  [Usage](#usage)); when the DWG cannot be written the drawing fails
  (`FAILED lib.dwg: cannot write out/lib/<block>.dwg: <reason>`, exit
  code 1) before the block's GEO is written, and when the GEO cannot be
  written its DWG is removed again. Either way the drawing leaves no file
  of this run.
- `dwg2gltf <block>.dwg --format geo` gives the block's GEO back: on 1,643
  blocks of 23 series drawings byte for byte for 1,574, and the same
  triangle count, bounds and area (1e-6) for the rest, where welding the
  read positions within 1 um moved a printed digit.

## EGMS (OFML 2D symbols)

`--format egms` (or an `-o` file ending in `.egms`) writes the 2D content of
model space, or with `--seriesdwg` of each block, as an OFML 2D symbol: the
file PDC2 imports as an article's plan view, so far written by a BricsCAD
script and PDC2. The file is the one PDC2's own writer makes:

- `EGM version 1 0`, `common egm_type 0 x2DSYMBOL`, then one
  `begin gr2dobj compound 0` ... `end gr2dobj compound 0` with
  `gr2dobj layer 0 <layer>`, `gr2dobj color 0 0 0 0` and the records,
  indented by 4 spaces. CRLF line ends, Windows-1252.
- Numbers rounded to 4 decimals and printed with 6 (`0.250000`, never
  `-0.000000`); angles in radians, counter-clockwise, 0 to 2 pi.
- One layer for the file: that of the entity of the first record (the old
  route took it from the first entity it wrote). A layer name with
  characters other than `A-Z a-z 0-9 _` gets a warning.

What the entities become, block inserts resolved into the block's (or the
drawing's) coordinates:

| Entity | Records |
| --- | --- |
| `LINE`, `3D POLYLINE` | `lines 0 1 x1 y1 x2 y2` per segment |
| `LWPOLYLINE`, `2D POLYLINE` | a segment each: `lines`, or `arc` where it has a bulge; also segments of length 0, as exploding the polyline gives them |
| `ARC`, `CIRCLE` | `arc 0 cx cy r a0 a1` (counter-clockwise from a0 to a1), `circle 0 cx cy r`; under a mirroring insert or extrusion -Z the arc as it is drawn. Under an uneven scale a circle becomes an `ellipse`, an arc lines (see below) |
| `ELLIPSE` | full: `ellipse 0 cx cy rx ry rotation`; part of one: lines (see below) |
| `SPLINE` | lines, 0.1 mm from the curve at most; samples that print alike are one point, so no line of length 0 |
| `POINT` | `points 0 1 x y` |
| `TEXT` | `font_height 0 h`, `font_aspect_ratio 0 f` (when the width factor is not 1) and `text 0 x y rotation width "text"` at the insertion point, width = characters x height as PDC2 writes it, `"` and `\` escaped. The control codes are written as the characters they show (`%%d` °, `%%c` Ø, `%%p` ±, `%%%` %, `%%nnn`, `\U+xxxx`; the toggles `%%o`, `%%u` left out); a character Windows-1252 lacks is written as `?` and counted on the `repaired:` line. A mirrored text (an insert with a negative scale) cannot be drawn mirrored: it is written readable over the same extent, from the far end of its mirrored baseline (insertion point plus the record's width), turned half a turn, on the same side of the baseline |

Arcs and ellipse parts as lines lie within 0.1 mm of the curve for radii
(for an ellipse its major half-axis) up to about 1.3 m; the lines are at
most 256 a turn, so a larger curve is off by up to 0.000075 times its
radius (0.2 mm at 2.8 m).
Numbers are rounded as the old route rounded them: from the 15 significant
digits a double prints as, half away from zero (0.27574999999999994 is
0.2758).

Left out and counted on the `skipped:` line: 3D content (`3DFACE`, meshes,
solids and surfaces: `(3D in a 2D symbol)`), and what EGMS has no record
for (`HATCH`, `SOLID`, `MTEXT`, dimensions, attributes: `(not in EGMS)`).
Hidden layers and invisible entities are left out as for the other formats.
The records come in the order the old route wrote them (a block's entities
from the last to the first, the pieces of exploded polylines and inserts
before them), so that a symbol PDC2 already has compares line by line.

Coordinates are the drawing's numbers, unchanged (OFML drawings hold meters
whatever INSUNITS says); with `--seriesdwg` each block keeps its own origin,
as for GEO. A block or drawing without 2D content has nothing to convert
(exit code 3 when nothing of the run had; `--allow-empty` writes a symbol
without records). `--compress`, `--z-up` and `--units auto` are refused
(exit code 2), as is `--with-dwg` without `--seriesdwg` (with it, see
[2D single-block DWG](#2d-single-block-dwg)); `--no-lines` and
`--plan-symbols` change nothing.

Compared with 1,700 symbols of the old route of four manufacturers' series
(2026-12): 1,474 byte for byte, 130 the same records but for the last
printed digit (3) or an angle of 0 written as 2 pi (127), 6 the same
geometry within 0.6 mm (spline chords); 83 differ where the old route was
wrong against the DWG (67 with
arcs under a mirror or extrusion -Z whose angles were not mirrored, 5 with
spline curves cut by chords 2 to 19 mm off) or wrote texts as strokes (11),
6 come from another writer (the same records, another layer name) and 1
from a drawing changed since. With `--seriesdwg`, 442 of these symbols' blocks
in 30 series drawings: 378 as from the single-block DWGs (339 byte for byte),
and 64 differ because the series drawing does: other layer names (46) or
other entities (18) than the single-block DWG the symbol was made from.

### 2D single-block DWG

With `--seriesdwg --format egms`, `--with-dwg` writes next to each block's
symbol its 2D single-block DWG, `<block>.dwg`: the DWG PDC2 keeps for a
2D block, so far cut out of the series drawing by BricsCAD. The block's
entities are copied, not redrawn:

- Kinds: `LINE`, `ARC`, `CIRCLE`, `ELLIPSE`, `LWPOLYLINE`, `POLYLINE_2D`
  and `POLYLINE_3D` with their vertices, `SPLINE`, `POINT`, `TEXT`, and
  `HATCH` with a solid fill and polyline boundaries, each written as the
  same kind with the same values (points, bulges, widths, angles, knots
  and weights, text style, alignment, extrusion, thickness, elevation)
  and the same color (index or true color, as stored), linetype,
  linetype scale, lineweight and visibility. No curve becomes lines.
- Tables: the layers, linetypes and text styles the entities use, with
  their names, colors, on/off, frozen, locked, plot and lineweight
  settings and linetypes (name, description, dashes); layer `0`, the
  linetypes `ByLayer`, `ByBlock`, `Continuous` and the style `Standard`
  always, spelled as in the series drawing. A linetype's shapes or texts
  are left out with a warning (its dashes stay).
- Coordinates: the block's own, its base point not moved (as for its
  symbol); `--units` scales them to meters as it scales the symbol (as
  for the 3D pair), so the DWG converts back to the same symbol without
  it. Inserted blocks are exploded as `EXPLODE` does, in the order of
  the symbol's records: their entities are moved, turned and evenly scaled
  into place (mirrored ones too), keeping their own layer, color and
  linetype; the DWG has no `INSERT` and no block definition. An entity
  that an uneven scale would turn into another curve (arc, circle,
  ellipse, polyline with arcs, spline, text, hatch) is left out and
  counted (`(uneven INSERT scale, not in the 2D DWG)`); lines, points
  and 3D polylines take any scale.
- Drawing: R2018, INSUNITS meters as the 3D single-block DWG (OFML
  drawings hold meters whatever their INSUNITS says, and the old route's
  DWGs say 0, 1, 4, 5 or 6 for the same meter geometry), metric, `PDMODE` 2
  (as the old route's DWGs), the extents of the entities. Dated
  2000-01-01, so the same block gives the same bytes.
- Left out and counted on the `skipped:` line (`<KIND> (not in the 2D
  DWG)`): every other kind, such as `MTEXT`, dimensions, `SOLID`, 3D
  faces, meshes and solids (which the symbol counts as well, as `(3D in a
  2D symbol)`), and hatches with a gradient, a pattern or an edge boundary
  (`HATCH (gradient, …)`, `(pattern, …)`, `(edge boundary, …)`). An
  entity's transparency is not kept and a color book color is kept as its
  index, each with a warning. Inserts the symbol leaves out (hidden,
  nested too deep, xrefs) are left out the same way.

What a caller sees (as for GEO with `--with-dwg`, see [Single-block
DWG](#single-block-dwg)):

| Case | Files | Stdout / stderr | Exit | Report |
| --- | --- | --- | --- | --- |
| Block with 2D content | `<block>.egms` and `<block>.dwg` | the usual lines; what the DWG leaves out on `skipped:` | 0 | `written`, `files` [egms, dwg] |
| Block without 2D content | none | listed as without geometry | 0 | `without geometry`, `files` [] |
| No chosen block with 2D content | none | the "nothing to convert" error | 3 | `nothing to convert` |
| A DWG or symbol cannot be written | none of the drawing (the DWG goes first; pairs written before are removed again) | `FAILED lib.dwg: cannot write out/lib/<block>.<ext>: <reason>` | 1 | `failed`, `blocks` [] |
| `--with-dwg` with EGMS without `--seriesdwg` | none | an argument error | 2 | - |

The symbols are the ones written without `--with-dwg`, and `dwg2gltf
<block>.dwg --format egms` gives the block's symbol back. Measured
(2026-12) on 1,700 single-block DWGs of the old route (four
manufacturers) and 442 blocks of 30 series drawings: the symbol of every
written DWG is byte for byte the symbol of its source, and the entities
read back with the same values in all 1,700 and in 440 of the 442; the
other 2 are splines whose R2007 source does not store two flags that R2018
does (written as AutoCAD writes them). Every written DWG decodes without
error. Not yet opened in BricsCAD, AutoCAD or pCon.planner.

## Convert into DWG

```sh
gltf2dwg chair.glb                     # -> chair.dwg next to the input
gltf2dwg model.obj -o out/             # OBJ (+ MTL), STL, .gltf work the same
gltf2dwg chair.glb --units mm          # drawing units (glTF meters are scaled)
gltf2dwg part.stl --input-units mm     # OBJ and STL carry no units (default m)
gltf2dwg chair.glb --dwg-version r2013 # r2010, r2013 or r2018 (default)
gltf2dwg top.glb --keep-uvs            # UVs on the MESH also without a texture
```

Each mesh becomes a `MESH` entity (split above about a million faces, the
most LibreDWG's encoder writes); a mesh used several times, also through
`EXT_mesh_gpu_instancing`, becomes a block with one `INSERT` per use. Each
material becomes a layer in its color, a DWG `MATERIAL`, and an embedded
OFML material archive with the PBR values and the texture, with the UVs,
normals and double-sided flag stored on the mesh as OFML records. OFML
applications show the textures; AutoCAD and BricsCAD show the colors.
UVs are stored only for textured materials; `--keep-uvs` stores them
(`EDWG_TEX_COORDS_2D`, v upwards: 1 - v of glTF) for every primitive that
has them, so that `dwg2gltf` can write them: into a glTF as `TEXCOORD_0`,
for textured materials always and without a texture with `--glb-uvs` (when
every triangle of a primitive has them; glTF's v direction again, so a glTF
round trip returns the input's UVs), and into an OBJ as `vt` with
`--obj-uvs` (see [GEO and OBJ](#geo-and-obj-ofml)).
`--z-up` keeps the input's axes (glTF and OBJ are taken as Y-up, STL as Z-up).
Faces without normals get the ones their format means: flat for glTF and
STL, and for OBJ flat or smoothed by their `s` smoothing group.

Data pages are compressed as AutoCAD writes them: a single box takes about
6 KB.

## three.js loader

```sh
npm install @jamie-io/three-dwg-loader three
```

```js
import { DWGLoader } from '@jamie-io/three-dwg-loader';
scene.add( await new DWGLoader().loadAsync( 'chair.dwg' ) );
```

`packages/three-dwg-loader` is a three.js loader. It needs no change to
three.js. The converter (`crates/dwg2gltf-wasm`, LibreDWG included) runs as
WebAssembly in a worker and converts like `dwg2gltf`; floating point
can differ in the last digits, and with it the triangle count. three's
`GLTFLoader` then builds the scene. Series DWGs become one object per
article. `DWGExporter` writes three.js objects as DWG, with the `gltf2dwg`
code. The module is about 1.5 MB with brotli. To build it from source:
`rustup target add wasm32-wasip1`, wasi-sdk in `~/opt/wasi-sdk` (or
`$WASI_SDK_PATH`), then `scripts/build-wasm.sh`. Conversion takes 1.3 to
1.5 times as long as with the native tool. Options, errors, deployment and
tests are in [its README](packages/three-dwg-loader/README.md). Like
everything here, it is GPL-3.0-or-later.

## C interface (dwg2gltf.dll)

```sh
cargo build --release -p dwg2gltf-capi   # -> target/release/libdwg2gltf.so (and .a)
scripts/build-dll.sh                     # -> target/x86_64-pc-windows-gnu/release/dwg2gltf.dll
                                         # (cargo build for x86_64-pc-windows-gnu, build paths stripped)
```

`crates/dwg2gltf-capi` builds the converter as a shared library with a C
interface ([`include/dwg2gltf.h`](include/dwg2gltf.h), C99, every struct and
function documented there). It is meant for native viewers: instead of a
GLB to parse, the application gets the scene as arrays it can upload to the
GPU directly, and can still save the GLB.

```c
#include "dwg2gltf.h"

DwgOptions options;
DwgScene *scene;
dwg_options_init(&options);              /* or pass NULL for the defaults */
if (dwg_scene_open_file("chair.dwg", &options, &scene) != DWG_OK) {
    fprintf(stderr, "%s\n", dwg_last_error());
    return 1;
}
const DwgSceneData *s = dwg_scene_data(scene);
for (uint32_t i = 0; i < s->instance_count; i++) {
    const DwgInstance *inst = &s->instances[i];
    const DwgMesh *m = &s->meshes[inst->mesh];
    /* m->positions, normals, uvs, indices; m->submeshes[k]: material and
       index range; m->edges: visible edges as a line list; inst->world */
}
const uint8_t *glb; size_t len;
dwg_scene_to_glb(scene, &glb, &len);     /* the GLB dwg2gltf would write */
dwg_scene_free(scene);
```

- **Scene**: meshes (one per block and inherited style, as in the GLB:
  float positions and normals, UVs when textured, uint32 indices, one
  submesh per material with its index range, triangle and line
  submeshes), nodes (the block instance tree: name, inserted block, DWG
  handle, parent, local and world matrices in double), instances (each
  node with a mesh, with its float world matrix), materials, textures (the
  image files as stored, with their MIME type), warnings, the converter's
  summary and counts, bounds and units.
- **Frame**: glTF's, right-handed, Y up, meters; the unit scale and the
  turn from DWG's Z up are in the root node's matrix. Matrices are
  column-major, which is also the memory order of a Direct3D row-vector
  matrix. Base colors are linear RGBA.
- **Visible edges** per mesh: boundary, non-manifold and crease edges
  (faces meeting at more than 30 degrees by default, `crease_angle`, where
  the mesh is not shaded smooth), welded across seams, so a box has 12 and
  a cylinder only its rims.
- **Options** (`DwgOptions`, versioned by its `size` field; zero means
  default): no lines, plan symbols, no edges, Z up, empty drawing is an
  error, units (drawing, auto or an INSUNITS code), crease angle, limits.
- Errors are status codes with a message (`dwg_last_error`, per thread);
  panics are caught. Conversion runs on its own thread with a large stack.
  A crash inside LibreDWG on a corrupt file ends the process.
- `examples/c/scene_info.c` prints what a drawing gives
  (`cargo test -p dwg2gltf-capi` compiles and runs it).

**Delphi**: [`bindings/delphi/Dwg2Gltf.pas`](bindings/delphi/Dwg2Gltf.pas)
declares the records and functions (`cdecl`, `external 'dwg2gltf.dll'`,
Win64) and UTF-8 string helpers; typed pointers can be indexed
(`Data.meshes[I]`). `examples/delphi/SceneInfo.dpr` is the C example in
Delphi:

```pascal
uses SysUtils, Dwg2Gltf;
var Scene: PDwgScene; Data: PDwgSceneData;
begin
  if DwgOpenFile('chair.dwg', nil, Scene) <> DWG_OK then
    raise Exception.Create(DwgLastError);
  Data := dwg_scene_data(Scene);
  WriteLn(Data.instance_count, ' instances, ', Data.edge_count, ' edges');
  dwg_scene_free(Scene);
end.
```

Build it with `dcc64 SceneInfo.dpr` and put `dwg2gltf.dll` next to the
executable. `scripts/test-delphi.sh` cross-builds the DLL, checks that the
Delphi records have the Rust structs' sizes and offsets, and runs
SceneInfo under Wine (`DCC64` names the compiler command).

**Windows DLL**: cross-compiled on Linux with the Rust target
`x86_64-pc-windows-gnu` (`rustup target add x86_64-pc-windows-gnu`) and
mingw-w64 (`x86_64-w64-mingw32-gcc`, which the `cc` crate and rustc pick
for that target by themselves; set `CC_x86_64_pc_windows_gnu` and the
target's `linker` for another one). The DLL exports only the `dwg_*`
functions and imports only Windows system DLLs (kernel32, ntdll and the
Universal C Runtime), so it needs no mingw runtime next to it; a Delphi
application loads it by name, without an import library. Building on
Windows with the `x86_64-pc-windows-msvc` target should work the same way
(the `cc` crate drives MSVC for LibreDWG) but has not been tried.

## Delphi viewer example

![Measuring between circle centers and from an arc's midpoint, silhouettes in hidden line, x-ray](examples/delphi/viewer/screenshot.png)

[`examples/delphi/viewer`](examples/delphi/viewer) is a Direct3D 11 viewer
for DWG files in Delphi (Win64) on top of `dwg2gltf.dll`, meant as a
starting point for a viewer inside a larger application. It needs nothing
but the DLL and Windows' own `d3d11`, `dxgi`, `d3dcompiler_47`,
`windowscodecs` and `comctl32`: no engine, no third-party units.

- **Device**: hardware, else WARP (Windows' software rasterizer, which is
  what a remote desktop session without a GPU gets); 4x MSAA when
  available; a lost device (driver update, session moved) is recreated.
- **Upload once, draw instanced**: per mesh a vertex buffer, an index
  buffer and an edge index buffer; textures decoded with WIC into sRGB
  textures with mipmaps; one instance buffer with every instance's matrix.
  Each submesh is one `DrawIndexedInstanced` for all instances of its mesh.
  The world matrices are taken in double from `DwgNode.world` and moved
  next to the scene's center before going to float.
- **Shading**: Blinn-Phong with a headlight and a sky/ground ambient, base
  color times texture, transparent materials sorted back to front,
  double-sided faces lit on the side that is seen (`SV_IsFrontFace`, which
  also covers mirrored block instances). The HLSL is a string in the unit,
  compiled at start with `D3DCompile`.
- **Modes** (keys 1 to 6): shaded, shaded with edges, hidden line (white
  faces, black edges), wireframe (edges only), triangles, x-ray. The edges
  are the DLL's visible edges, drawn over faces pushed back by the
  rasterizer's depth bias, as quads from a geometry shader so their width
  follows the DPI.
- **Silhouettes** (S): the DLL's edges are creases and boundaries, so a
  sphere, a cylinder's side or a fillet has no line along its outline. In
  shaded with edges and hidden line the faces also write their normal and
  1 / depth into a second target, and a full-screen pass draws a line
  where 1 / depth bends (it is linear across any plane, so only outlines
  and steps show) or the normal jumps (parts meeting at an angle).
- **X-ray**: weighted blended order-independent transparency (colors
  summed, coverage multiplied in two extra targets, then composed), so the
  picture does not depend on the drawing order and stays still while the
  view turns.
- **Camera**: orbit (left drag), pan (right or middle drag, or shift and
  left drag), zoom to the cursor (wheel), fit (F), front/back/left/right/
  top/bottom/isometric views, perspective or orthographic (O).
- **Measuring** (M): click two points; the CPU picker (ray against each
  instance's box, then a bounding volume hierarchy per mesh) snaps within
  12 pixels to end points, midpoints, centers and points of the visible
  edges and of line geometry, skips points hidden by other geometry, and
  falls back to the surface. Edges are joined into chains where two meet
  without turning by more than 45 degrees, so a tessellated arc snaps to
  its own end points and the midpoint halfway along it, and a closed round
  chain (a circle, a hole's rim) to its center. The status bar shows the
  snap and the distance with its components along the drawing's axes, in
  millimeters.
- **Material presets**: as in the drawing, white clay, grey metal, glass.
- **Block tree**: the scene's nodes (block name, handle) in a tree view
  that fills on expansion; selecting a node highlights its instances, and
  clicking an object in the view selects its block instance in the tree.
- **Window**: the drawing is converted on a worker thread (the status bar
  counts the seconds, Esc drops the result) and uploaded on the UI thread
  when it arrives; `DwgViewer.manifest` asks for themed controls and
  per-monitor DPI awareness, and fonts, line widths, markers and the snap
  radius follow the DPI. No resource compiler is needed:
  `make_res.py` writes `DwgViewer.res` from the manifest.

The units are layered so the rendering part can be copied as it is:
`Dwg2Gltf.Math` (vectors, matrices, ray tests), `Dwg2Gltf.Camera`,
`Dwg2Gltf.D3D11` (device, render target, WIC), `Dwg2Gltf.Renderer` and
`Dwg2Gltf.Picking` only need a window handle; `ViewerDocument` holds an
open drawing and `ViewerWindow` is the window around them, in plain Win32
so the example compiles with the RTL alone. In a VCL application the 3D
view is any windowed control: create the `TRenderTarget` with
`Panel.Handle`, render and present from its `WM_PAINT`, call `Resize` when
it changes size, and send its mouse events to the camera and picker as
`ViewerWindow` does.

```sh
cd examples/delphi/viewer && dcc64 DwgViewer.dpr  # put dwg2gltf.dll next to DwgViewer.exe
DwgViewer chair.dwg                                # the window
DwgViewer chair.dwg --screenshot out.png           # out-shaded.png, out-edges.png, ... and exit
          [--size 960x720] [--view iso] [--material clay] [--ortho] [--warp]
          [--no-outlines] [--scale 1.5] [--select NODE] [--measure X1,Y1,X2,Y2]
```

`--screenshot` renders every mode offscreen into PNG files without opening
a window and prints the device, the scene, the draw calls and the frame
time; `--warp` forces software rendering; `--scale` renders as for a
screen at that many times 96 DPI; `--measure` snaps at two pixels and
draws the measurement into `out-measure.png`.

`scripts/build-delphi-viewer.sh` cross-builds the DLL, compiles the viewer
and `PickingTest.dpr` (picking against brute force, camera rays and
projection, snapping, without a GPU) with `DCC64`, runs the test under
Wine and renders BricsCAD test drawings in every mode into
`target/delphi-viewer/`. Wine's Direct3D 11 runs on OpenGL or Vulkan and
needs a display; it has no WARP (`--warp` uses the GPU there). Under Wine
a presented frame showed only with the next one, so the view draws a
settle frame 100 ms after the last change. Compiled with Delphi 13 (dcc64).

Not done: normal maps; cancelling a conversion inside the DLL (Esc only
drops its result, the thread runs to the end); silhouettes of transparent
faces; the first snap on a large drawing waits for the mesh's bounding
volume hierarchy (a few hundred milliseconds), which a production viewer
would build in the background.

## What gets converted

| DWG | glTF |
| --- | --- |
| `MESH` (SubDMesh), `POLYLINE` polyface/polygon mesh, `3DFACE`, `SOLID`/`TRACE` | triangles with smoothed normals (30 degree crease; a `MESH` without normals at the angle in its `EDWG_NORMAL_SMOOTHNESS` record, or 53 degrees) |
| `LINE`, `ARC`, `CIRCLE`, `ELLIPSE`, `LWPOLYLINE` (bulges), 2D/3D `POLYLINE`, `SPLINE` | `LINES`; with thickness they become extruded surfaces (a circle a closed cylinder, a `SOLID` a prism); polylines with a width become filled bands |
| `3DSOLID`, `BODY`, `REGION`, `SURFACE` and the other ACIS surfaces | triangles, tessellated from the B-rep (see below) |
| `INSERT` / `MINSERT` | one node per instance sharing the block's mesh |
| layer/ByBlock colors, `MATERIAL` objects, embedded OFML material archives | PBR materials, embedded textures |
| `INSUNITS` | scale to meters; Z-up becomes Y-up |

OFML extension data: per-vertex UVs from the `EDWG_TEX_COORDS_2D` XRecord
(or AutoCAD's `ADSK_XREC_SUBDVERTEXTEXCOORDS`; without a texture only with
`--glb-uvs`, in the unit they are stored in), vertex normals from
`ADSK_XREC_SUBDVERTEXNORMALS`, materials embedded as zip archives
(`material.mat` + textures) under `EDWG_MATERIAL_DICT`, base materials
linked through `EDWG_BASE_MATERIAL`, OFML `auto`/`prjx|y|z`/`rotate`
texture mapping, AutoCAD material mappers (`ACAD_MATERIAL_MAPPER`), layer-0
and ByBlock inheritance from the INSERT, double-sided faces, 0.1 mm curve
deviation. `MESH` is drawn as its level-0 cage.

Hidden/frozen layers are skipped (an `INSERT` on an off layer still shows
what its block draws on other layers, as in AutoCAD). Every run prints what
was converted, what was skipped and why, and what had to be repaired.

### Orientation

Every triangle is wound counter-clockwise around its front, and its normals
point the same way:

- ACIS faces face outwards by their face and surface sense, so solids are
  closed and outward.
- Faces stored inside out are turned to match their neighbours, and a
  closed shell that faces inwards is turned outwards (`repaired: triangle
  turned to match its neighbours`). Examples are a polyface wound one way
  in places and the other way elsewhere, or a pyramid of `3DFACE`s wound
  inwards.
- A `MESH` triangle whose winding disagrees with its stored vertex normals
  is turned to face them.
- Self-intersecting (bow-tie) and non-planar polygons are split so that no
  triangle faces backwards. A quad is split along the diagonal whose worse
  triangle faces along the quad's normal most, so a twisted or bow-tie
  quad keeps its inverted triangle smallest.
- With `--quad-split fixed` a quad of a mesh entity is split along a fixed
  diagonal instead, as measured on BricsCAD's exports: polyface, polygon
  mesh and `MESH` faces from their first to their third corner, `3DFACE`s
  from the second to the fourth. The other diagonal is taken only where
  the fixed one would give a triangle facing against the quad's normal
  (a concave quad) or one under 1e-10 of the quad's area (three corners
  in a line) and the other does not; BricsCAD does the same. A twisted
  or bow-tie quad where both splits have such a triangle keeps the fixed
  one, as BricsCAD does, and the turning above still applies. The other
  polygons (solids, extrusions, curves, ACIS faces) are not affected.
  Polygon meshes were not in the measured exports; they take the
  polyface rule.

The tests check this on synthetic drawings, and `tests/bricscad/measure.py`
checks the facing of every BricsCAD test drawing.

## ACIS solids

The converter reads the solid modeler data itself (no ACIS kernel needed):

- **Storage**: SAT text (R2000 to R2004, decrypted by LibreDWG), SAB binary
  inline in the entity (R2007 to R2010, some R2013+), and SAB in the R2013+
  `AcDsPrototype_1b` data-storage section, including streams paged across
  `blob01` segments. ACIS 4.0 up to ASM 223 (`ASM BinaryFile4`).
- **Geometry**: planes, cones/cylinders, spheres, tori and NURBS surfaces;
  straight, elliptic and NURBS edge curves (on a closed NURBS curve an
  edge's parameter may run on past the knots' end), curves given on a surface
  (`par_int_cur`) and the contact curves of rolling-ball blends; body
  transforms (for example
  bodies stored in mm, Y-up, with a transform into the drawing).
- **Procedural surfaces** (blends, sweeps, offsets) use their embedded NURBS
  approximation when it fits the face boundary. Pipes and rolling-ball
  blends saved without one are evaluated from their spine (a circle swept
  along it). Sum surfaces (a curve swept along a line, `sum_spl_sur`) are
  evaluated from their two curves, surfaces of revolution (a line or an
  ellipse turned about an axis, `rot_spl_sur`, SAT 4.0 `rotsur`) from
  their profile and axis. Anything else gets a Coons patch over
  the boundary (3/4-sided faces) or a flat triangulation.
- **Tessellation**: boundary edges are sampled once per edge (watertight;
  an open arc includes its extreme points along the axes),
  faces are triangulated in their parameter domain (seams of periodic
  surfaces, including closed NURBS, and poles closed on the face's side,
  holes bridged), Delaunay-flipped and refined until the surface deviates
  less than 0.1 mm, or 0.1 % of the body size where that is more, but
  never more than 0.5 mm unless the body is over 2.5 m across (then
  0.02 % of its size). A torus
  face bounded by lines of its own parameters (a pipe elbow between two tube
  circles, a rounded edge between two ring circles, a rounded corner) starts
  from a grid in those parameters, its steps along the ring and round the
  tube each sized for that tolerance; so does such a face on a surface of
  revolution that stays off its axis, and a tube face that ends in a cut
  across the tube (a handle's bend where its straight part begins): the
  grid runs up to the last line before the cut, the cut's own points are
  joined to it. A strip that one step across keeps within the tolerance
  (a small rounded edge at a large body's tolerance) is a ladder from one
  long side to the other, without a row between them: across a round that
  is the round's chord, a chamfer, which the round's steps (below) replace
  wherever it would lie more than 0.1 mm inside the round. Each diagonal
  is taken so that its triangles face the surface where the long sides'
  chords sag across the strip by more than it is wide. A round across such
  a grid takes at least sixteen steps a full turn of the surface's normal
  (a quarter round four) where the tolerance alone would take fewer, but
  no more than 0.1 mm needs (a 1 mm round two a quarter, one under
  0.35 mm one). A sphere's or a torus's face that is no grid (a rounded
  box's corner ball, a round cut obliquely) is split inside wherever an
  edge further off than 0.1 mm turns the normal more than a twelfth of
  a turn; its boundary stays as sampled; such
  a strip gets its rows at its long sides' own points (the rows nearer
  each side at that side's), not refined further, and so does a strip
  under 20 tolerances across that the tolerance gives as many rows or
  more, where rows at either side's points keep the tolerance along it. Faces come out
  facing outwards (ACIS
  face sense and surface sense).
- **Fallbacks are reported**: a face without usable surface data is filled
  from its boundary, and the summary says so; so is a face with an edge
  whose curve could not be read (the edge is drawn straight), and a face
  whose triangles have no area although its boundary is larger than the
  tolerance (a face the parameter mapping folded flat), and one with a
  boundary point left out of its triangles (a spike's tip). A face left
  coarser than the tolerance is reported too: refinement stopped
  converging or used up its rounds, or a rounded strip kept as it was
  built (one step across, or with rows at its long sides' points, which
  refinement would tent) lies further off the surface than the tolerance
  inside, by a few hundredths of a millimetre. So is a refined face with
  triangles turned against its surface that fold against their
  neighbours by more than a right angle (a round narrower than its long
  sides' chords sag, where no ladder of their points keeps every triangle
  facing it; a face started from its boundary that is narrower than its
  boundary chords sag), and a cone's, sphere's or torus's face whose
  output lies off its surface by more than the tolerance, at a
  triangle's centre or an edge's midpoint (its boundary points lie off
  the surface or at other parameters, and refinement cannot tell how
  far the triangles beside them lie off it). A face without that note
  is held to the tolerance at its edges' midpoints; a triangle's centre
  can lie up to a third further off. Triangles without width
  that refinement leaves (a sphere's pole, a point on a boundary chord's
  line) are dropped before the turned ones are counted.

## Limitations

- Text, dimensions, hatches, leaders, viewports, lights and images are not exported.
- Dynamic blocks are exported in their current state (LibreDWG's anonymous block).
- `gltf2dwg`: AutoCAD/BricsCAD show material colors, not textures (DWG
  materials refer to external image files). Not written: glTF animation,
  skins, cameras, lights, vertex colors. Texture transforms are applied to
  the UVs and morph targets at the mesh's default weights. Reads
  meshopt-compressed and quantized files and WebP textures (stored as PNG
  in the material archive); a file that requires another extension (Draco,
  KTX2, ...) is refused. LibreDWG's r2010+ writer is new upstream; check
  important files in your CAD program.

## LibreDWG

`crates/libredwg-sys` holds the decoder and encoder sources of a LibreDWG
master snapshot (commit `0459dc33`, 2026-11-26), which has the security fixes
made since the 0.14 release, with seven patches (details in
[its README](crates/libredwg-sys/README.md)):

- The decompressed AcDs section, where R2013+ solids keep their ACIS data, is
  kept for the converter instead of being freed.
- R14 to R2010 `LOFTEDSURFACE` entities are decoded as far as their ACIS
  data, instead of being kept as unknown entities.
- The embedded MTEXT of R2010+ `ATTRIB`/`ATTDEF` no longer reads past the end
  of the handle stream on a damaged file.
- Writing: functions to add MESH and MATERIAL objects, encoder size limits
  raised above what real files use, and materials that were dropped from
  entities.
- Writing large drawings: the encoder no longer reserves a buffer that grows
  with the square of the file size, and its buffers double instead of
  growing by 4 KB (0.4 s instead of 18 s on Windows for a 98,022 face mesh).
- The build without the DXF writer compiles.

Two fixes the converter needed are upstream now: LibreDWG 0.14 and older read
the MESH smoothness level (DXF 91) as a vertex count, so every `MESH` with a
non-zero level decoded as garbage, and read the R2007+ plot-style and
material flag bits in swapped order.

## Layout

```
crates/dwg2gltf/            the converter library and the dwg2gltf / gltf2dwg commands
crates/dwg2gltf-wasm/       the WebAssembly module's C ABI for the three.js loader
crates/dwg2gltf-capi/       the shared library's C interface (dwg2gltf.dll, libdwg2gltf.so)
include/                    its C header
bindings/delphi/            its Delphi unit
examples/                   C and Delphi examples of the shared library
crates/libredwg-sys/        LibreDWG bindings, vendored C sources and their patches
packages/three-dwg-loader/  three.js loader and exporter (npm package, WebAssembly)
tools/qa/                   comparison of converted GLBs with reference GLBs (qa.py) and its helpers
tests/bricscad/             generated BricsCAD drawings and their exact expected values
docs/                       implementation notes
scripts/                    build-wasm.sh, test-delphi.sh
vendor/                     vendored Rust crates (offline builds)
```

`samples/` is ignored by git: a place for your own drawings, conversions and
QA runs.

| Crate / module | Owns |
| --- | --- |
| `libredwg-sys` | vendored LibreDWG, `config.h`, C shim, bindings (64-bit and wasm32) |
| `dwg2gltf::dwg` | decoding a file and copying `Dwg_Data` into plain Rust data |
| `dwg2gltf::model` | handles, layers, colors, units, materials (DWG and embedded OFML material archives), ACIS lookup |
| `dwg2gltf::convert` | entity geometry, block instancing, style inheritance, glTF materials |
| `dwg2gltf::mesh`, `geom`, `gltf` | welding and normals, curve sampling and triangulation, GLB writer |
| `dwg2gltf::compress` | `--compress`: quantization, meshopt coding, WebP textures |
| `dwg2gltf::acis` | AcDs section, SAB/SAT tokens, B-rep, NURBS, tessellation |
| `dwg2gltf::input`, `export`, `dwg_writer`, `ofml` | glTF/OBJ/STL reading, DWG writing (`gltf2dwg`), the OFML records and material archives |
| `dwg2gltf-wasm` | the WebAssembly module's C ABI (`dgl_*`) for the three.js loader and exporter |
| `dwg2gltf-capi` | the shared library's C interface (`dwg_*`): scene arrays, visible edges, GLB |
| `dwg2gltf::edges` | visible edges of a mesh (boundary, non-manifold, crease) |
| `packages/three-dwg-loader` | `DWGLoader`, `DWGExporter`, their shared worker pool, the WASI shim, demo and Node tests |

[docs/IMPLEMENTATION_NOTES.md](docs/IMPLEMENTATION_NOTES.md) has the
file-format details (LibreDWG quirks, OFML records, ACIS/SAB/AcDs layouts),
the tessellation algorithm and the verification workflow.

## Testing

```sh
cargo test --release                # unit tests, synthetic drawings, BricsCAD drawings
cargo clippy --all-targets
cargo test -p dwg2gltf-wasm         # the WebAssembly module's C ABI, natively
cargo test -p dwg2gltf-capi         # the C interface, its header layout, the C example
scripts/build-wasm.sh && (cd packages/three-dwg-loader && npm install && npm test)   # wasm against the CLI
```

`tests/bricscad/` holds drawings made by BricsCAD from scripts: one known
shape in each, in every DWG version from R14 to 2018, each with exact
expected bounds, area, volume and facing (see
[its README](tests/bricscad/README.md)). To measure a build against all of
them:

```sh
cargo build --release
python3 tests/bricscad/measure.py --root tests/bricscad/dwg/v27 \
    --binary target/release/dwg2gltf --commit "$(git rev-parse --short HEAD)"
python3 -m unittest discover -s tests/bricscad   # the generator's and measurer's own tests
```

It writes `tests/bricscad/report/v27.md` and prints the counts (`match`,
`bounds only`, `differs`, `failed`).

## Comparing with reference GLBs

`tools/qa/qa.py` converts a folder of DWGs, compares every GLB with a reference GLB of the same
drawing (from any other converter), renders both with Blender, writes an HTML report and diffs runs.

```sh
python3 -m venv .venv
.venv/bin/pip install numpy scipy pillow scikit-image
```

Renders need Blender (`BLENDER=/path/to/blender`, default `/usr/bin/blender`); Noto Sans fonts are
used for collages when present. `node tools/qa/validate.js *.glb` runs the Khronos validator
(`npm install gltf-validator`).

### Layout

DWGs go in a folder (default `samples/`, git-ignored), directly or in top-level subfolders
("groups"). The reference of `<dir>/<stem>.dwg` is `<dir>/ref/<stem>.glb`; DWGs without one are
counted and skipped. A drawing is identified as `<group>/<file>`.

```
samples/
  a.dwg             ref/a.glb
  solids/b.dwg      solids/ref/b.glb
  surfaces/c.dwg    surfaces/ref/c.glb
```

### Running

```sh
.venv/bin/python tools/qa/qa.py run                                  # build, convert, compare, render, report
.venv/bin/python tools/qa/qa.py run --bin path/to/dwg2gltf --skip-render
.venv/bin/python tools/qa/qa.py run --subset 40 --group solids --skip-collage
```

| Option | Meaning |
| --- | --- |
| `--samples DIR`, `--out DIR` | input folder (default `samples/`), output folder (default `samples/compare/`) |
| `--bin PATH` | use this binary instead of `cargo build --release` |
| `--opt ARG` | extra dwg2gltf option, part of the cache key (repeatable) |
| `--subset N`, `--group G ...` | a fixed sample of N drawings; only these subfolders |
| `--list FILE` | only the DWGs listed in FILE, one path per line relative to `--samples` (`#` comments allowed) |
| `--settle SECONDS` | skip DWGs modified in the last SECONDS, for a folder that is still being filled |
| `--group-names TSV` | display names of groups in the report and on collages, slides and failure sheets: a TSV whose first two columns are group and display name (a header line is allowed) |
| `--skip-render`, `--skip-collage` | no Blender renders at all; no collages, slides or shots |
| `--plugins FILE ...` | extra metrics |
| `--workers N`, `--timeout 600` | parallel convert+compare processes (default: all cores, fewer when memory is short, about 2.5 GB each); seconds per conversion |
| `--keep-glbs 4` | GLB cache cap in GB, `all` or `none` |
| `--min-free-gb 12` | refuse to start with less free disk space |

Limited runs (`--subset`, `--group`, `--list`, `--skip-render`, or DWGs skipped by `--settle`) do not
move `latest` unless `--set-latest`.

Every drawing is converted with the new binary, but a comparison is only computed when the GLB is new:
results are cached by the GLB's content (`cache/compare-glb/`), so a change that touches a few drawings
compares only those. Drawings run slowest first, using the times of the previous run, so one long
conversion does not hold up the end of a run.

| Output (in `--out`) | Content |
| --- | --- |
| `runs/<id>/results.csv` | one row per DWG: status, score, categories, every metric |
| `runs/<id>/run.json` | converter, options, thresholds, metric code hash, counts, timings |
| `runs/<id>/report/index.html` | warn/fail rows worst first: reference, ours, SSIM difference; a passing sample |
| `runs/<id>/collage/`, `shots/` | collage and slide sheets of the selection, `failures_NN.png` |
| `runs/<id>/renders_index.json` | rendered images per drawing |
| `latest`, `renders_index.json` | the last full run |
| `diffs/<a>__<b>/` | `index.html` and `diff.json` of `qa.py diff` |
| `cache/` | converted GLBs, comparisons, renders, file hashes |

The run id is `<date>-<commit>[-dirty]-<binary sha256>`. Our GLBs are cached by DWG hash, binary hash
and options, comparisons also by reference hash and metric code, renders by settings and camera box,
so an unchanged drawing is not converted, compared or rendered again. GLBs of passing drawings are
deleted after the comparison and converted again when a render needs them; `qa.py prune` applies
the same policy to the whole cache.

### Diff and selection

```sh
.venv/bin/python tools/qa/qa.py diff [A] [B]      # default: last full run with another binary vs latest
```

A regression is a worse status or a score drop of more than `--score-drop` (10). Exit code 1 when
there are more than `--max-regressions` (0). Drawings whose DWG or reference changed are listed,
not judged. Older `results.csv` files that call the group column `folder` are read as `group`, so
diffs, `select` and `prune` work across them. `qa.py select` picks passing drawings for collages, slides and shots and writes
`<out>/selection.json` (`--selection PATH` elsewhere); without that file those images are skipped.

### Extra report sections

A tool that wraps `qa.py` can put its own sections into `report/index.html` (after the thresholds,
before the rows), for example a separate review of the renders:

```python
import report                                     # tools/qa/report.py
report.build(run_dir, rows, bad, show, diff_cache, info, extra_sections=[("Review", "<p>...</p>")])
report.add_section("runs/<id>/report/index.html", "Review", "<table>...</table>")  # after the run
```

`add_section` replaces a section with the same title (or `sid=`), so running the later step again
does not repeat it.

### Shared test helpers

`crates/dwg2gltf/tests/common/mod.rs` holds the builder of small synthetic drawings (`Doc`, `layer`,
`entity`, `BYLAYER`), `tempdir` and the read-back helpers (`read_back`, `world_triangles`,
`orientation_faults`, `bounds`). A test crate outside this workspace that depends on `dwg2gltf` and
`serde_json` can use them with `#[path = "<dwg-rs>/crates/dwg2gltf/tests/common/mod.rs"] mod common;`.

### Plugins

A plugin is a Python file with `METRICS = [fn(ctx, res), ...]`; each function reads the prepared
context (both meshes in the reference's frame, surface samples, nearest-point queries; see
`compare.prepare`) and writes columns into `res`. Plugin files are part of the metric code hash.

### Metrics and thresholds

Both meshes are brought into the reference's frame (a constant axis or unit transform is detected
and fails), duplicate faces removed, 30,000 surface points sampled per side. Distances are
relative to the bounding-box diagonal; a point farther than 1 % of it lies on a part the other side
lacks. A value at or below *warn* passes, above *fail* fails.

| Check | Warn | Fail | Measures |
| --- | --- | --- | --- |
| chamfer | 0.002 | 0.01 | symmetric mean surface distance |
| haus95 | 0.01 | 0.05 | 95th percentile of the larger one-sided distance |
| extent_err | 0.01 | 0.05 | largest relative bounding-box size difference |
| area_err | 0.10 | 0.30 | \|log(area ratio)\| without duplicate faces |
| missing | 0.01 | 0.05 | share of the reference surface with nothing of ours nearby |
| extra | 0.01 | 0.05 | share of our surface with nothing of the reference nearby |
| inside_out | 0.01 | 0.05 | share of coincident surface with opposite normals |
| color | 0.10 | 0.25 | mean sRGB distance of base colour on coincident surface |
| texture | 0.10 | 0.40 | share of coincident surface textured on one side only |
| normal_map | 0.10 | 1.01 | share with a normal map only in the reference (warns only) |
| tex_scale | 0.18 | 0.41 | \|log\| of the median texture repeats-per-metre ratio |
| center_off | 0.01 | 0.05 | bounding-box centre offset (placement; warns only) |

The score starts at 100 and loses 10 to 40 per check above *warn*, 40 for a transform and 5 for an
offset. `inside_out` is not judged when more than 30 % of the reference's faces are duplicated with
both windings.

## License

Copyright (C) 2026 Jamie Jahn. GPL-3.0-or-later, see [LICENSE](LICENSE).
LibreDWG (GPL-3.0-or-later, Free Software Foundation) is included in
`crates/libredwg-sys/libredwg/`, taken from upstream master (commit
`0459dc33`) plus the patches listed above.
