// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Convert AutoCAD DWG drawings to glTF 2.0 (GLB), with support for the
//! OFML extension data in DWG files (UVs, normals, embedded materials), and
//! glTF/GLB, OBJ and STL meshes to DWG.
//! DWG decoding and encoding by LibreDWG (bundled).

pub mod acis;
mod compress;
pub mod convert;
pub mod dwg;
pub mod dwg2d;
pub mod dwg_writer;
pub mod edges;
pub mod egms;
pub mod export;
pub mod files;
pub mod flat;
pub mod geom;
pub mod gltf;
pub mod input;
pub mod limits;
pub mod mapper;
pub mod mesh;
pub mod model;
pub mod ofml;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

pub use convert::{Converter, Options, QuadSplit, Stats};
pub use dwg::DwgReadError;
pub use dwg_writer::{DwgVersion, WriteError};
pub use export::{WriteOptions, WriteStats};
pub use gltf::GltfWriter;
pub use input::InputError;
pub use limits::Limits;
pub use model::Document;

#[derive(Debug)]
pub enum Error {
    Read(DwgReadError),
    NoModelSpace,
    /// `--seriesdwg` on a drawing without named blocks with content.
    NoSeriesBlocks,
    /// A block chosen by name that the drawing does not have.
    NoSuchBlock(String),
    /// A non-finite number in the converted geometry (glTF, GEO or OBJ),
    /// such as a matrix product that overflows; nothing was written.
    NonFinite,
    /// Nothing to show (no triangles, no lines) and
    /// [`Options::allow_empty`] not set; nothing was written.
    Empty(Box<Stats>),
    /// [`Error::Empty`] for a series DWG ([`series`], [`write_series`]):
    /// none of the chosen blocks has anything to show. Each block with its
    /// own counts, none with a file.
    EmptySeries(Box<SeriesStats>),
    /// A glTF/OBJ/STL file that cannot be read.
    Input(InputError),
    Write(WriteError),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Read(e) => e.fmt(f),
            Error::NoModelSpace => f.write_str("drawing has no *Model_Space block"),
            Error::NoSeriesBlocks => f.write_str(
                "not a series DWG: no named block has content (--list-blocks shows \
                 none); convert it without --seriesdwg",
            ),
            Error::NoSuchBlock(name) => write!(
                f,
                "no block named \"{name}\" in the drawing (--list-blocks shows them)"
            ),
            Error::NonFinite => f.write_str("non-finite number in the converted geometry"),
            Error::Empty(stats) => fmt_empty(f, stats),
            Error::EmptySeries(series) => fmt_empty(f, &series.stats),
            Error::Input(e) => e.fmt(f),
            Error::Write(e) => e.fmt(f),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

fn fmt_empty(f: &mut fmt::Formatter, stats: &Stats) -> fmt::Result {
    write!(
        f,
        "nothing to convert (no triangles, no lines), no file written; \
         --allow-empty writes it anyway\n{stats}"
    )
}

impl From<DwgReadError> for Error {
    fn from(e: DwgReadError) -> Self {
        Error::Read(e)
    }
}

impl From<InputError> for Error {
    fn from(e: InputError) -> Self {
        Error::Input(e)
    }
}

impl From<WriteError> for Error {
    fn from(e: WriteError) -> Self {
        Error::Write(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Convert one DWG file to `dst` (.glb, or .gltf with an embedded buffer).
pub fn convert(src: &Path, dst: &Path, options: &Options) -> Result<Stats, Error> {
    let doc = Document::new(dwg::read(src)?, Some(src));
    write_document(&doc, dst, options)
}

/// [`convert`] for a decoded drawing. A `.geo` or `.obj` `dst` gets the
/// scene as one flat triangle list (see [`flat`]), never compressed; an
/// `.egms` `dst` model space as a 2D symbol (see [`egms`]). Its `units`
/// and `block_origin` are used as `options` give them; the OFML defaults
/// (meters, block origin) are set by the command line.
pub fn write_document(doc: &Document, dst: &Path, options: &Options) -> Result<Stats, Error> {
    if extension(dst) == "egms" {
        return write_egms(doc, dst, options);
    }
    let options = flat_options(&extension(dst), options);
    let (gltf, stats) = convert_document(doc, &options)?;
    write_scene(gltf, dst, options.y_up, false, options.obj_uvs)?;
    Ok(stats)
}

/// The extension of `path`, lowercase ASCII (empty without one).
fn extension(path: &Path) -> String {
    path.extension()
        .map_or(String::new(), |e| e.to_string_lossy().to_ascii_lowercase())
}

/// Whether files with the extension `ext` hold a flat triangle list (a
/// `.dwg` output is a single-block DWG, see [`flat::FlatMesh::to_dwg`]).
fn is_flat(ext: &str) -> bool {
    ["geo", "obj", "dwg"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
}

/// `options` for writing files with the extension `ext`: for `.geo`, `.obj`
/// and `.dwg` without lines, which those files do not hold (a drawing with
/// only lines has nothing to convert), and without compression, which they
/// cannot be written from; stored UVs only for `.obj`.
fn flat_options(ext: &str, options: &Options) -> Options {
    Options {
        lines: options.lines && !is_flat(ext),
        compress: options.compress && !is_flat(ext),
        obj_uvs: options.obj_uvs && ext.eq_ignore_ascii_case("obj"),
        ..options.clone()
    }
}

/// Write `gltf` to `dst`: as GEO or OBJ text for a `.geo` or `.obj` file,
/// as a single-block DWG for a `.dwg` file (`y_up`: the scene is Y-up),
/// else as glTF. With `with_dwg` a `.geo` or `.obj` file gets that DWG next
/// to it (same name, `.dwg`), and both are written or neither: the DWG
/// first, removed again when the GEO or OBJ cannot be written. With
/// `obj_uvs` (see [`Options::obj_uvs`]) an OBJ some of whose triangles have
/// no stored UVs is written without them, and a warning on stderr names it.
fn write_scene(
    gltf: GltfWriter,
    dst: &Path,
    y_up: bool,
    with_dwg: bool,
    obj_uvs: bool,
) -> Result<(), Error> {
    let ext = extension(dst);
    if !is_flat(&ext) {
        return gltf.write(dst);
    }
    if gltf.has_non_finite() {
        return Err(Error::NonFinite);
    }
    let mesh = flat::flatten(&gltf);
    if !mesh.is_finite() {
        return Err(Error::NonFinite);
    }
    if ext == "dwg" {
        return write_dwg(&mesh, dst, y_up);
    }
    let text = if ext == "geo" {
        mesh.to_geo()
    } else {
        if obj_uvs && mesh.uvs.is_none() {
            eprintln!(
                "warning: {}: not every triangle has stored UVs \
                 (EDWG_TEX_COORDS_2D); written without vt",
                dst.display()
            );
        }
        mesh.to_obj()
    };
    if !with_dwg {
        return write_file(dst, text);
    }
    let dwg = dst.with_extension("dwg");
    write_dwg(&mesh, &dwg, y_up)?;
    write_file(dst, text).inspect_err(|_| {
        let _ = files::remove_retrying(&dwg);
    })
}

/// Model space as an EGMS file (see [`egms::symbol`]); with nothing in it
/// to draw [`Error::Empty`], or with [`Options::allow_empty`] a file
/// without records.
fn write_egms(doc: &Document, dst: &Path, options: &Options) -> Result<Stats, Error> {
    let ms = doc.model_space.ok_or(Error::NoModelSpace)?;
    let (symbol, mut stats) = egms::symbol(doc, ms, options);
    stats
        .warnings
        .extend(convert::model_space_warnings(doc, symbol.is_none()));
    let symbol = match symbol {
        Some(symbol) => symbol,
        None if options.allow_empty => egms::Symbol {
            layer: "0".into(),
            records: vec![],
            layers: vec![],
        },
        None => return Err(Error::Empty(Box::new(stats))),
    };
    if !symbol.is_finite() {
        return Err(Error::NonFinite);
    }
    write_file(dst, symbol.to_egms())?;
    Ok(stats)
}

/// `mesh` as a single-block DWG in `dst` (see [`write_file`]).
fn write_dwg(mesh: &flat::FlatMesh, dst: &Path, y_up: bool) -> Result<(), Error> {
    let data = mesh
        .to_dwg(y_up)
        .map_err(|e| Error::Write(WriteError(format!("cannot write {}: {e}", dst.display()))))?;
    write_file(dst, data)
}

/// [`files::write_atomic`]: `dst` whole or not at all, also on a full
/// disk; its error names the file (a read-only output gave "Permission
/// denied" with only the drawing's name).
pub(crate) fn write_file(dst: &Path, data: impl AsRef<[u8]>) -> Result<(), Error> {
    files::write_atomic(dst, data.as_ref()).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("cannot write {}: {e}", dst.display()),
        ))
    })
}

/// [`convert`] in memory: a DWG file image to GLB bytes. `name` names the
/// drawing in error messages. Material images kept in separate files are
/// left out (see [`Document::with_texture_files`] to supply them).
pub fn convert_bytes(
    data: Vec<u8>,
    name: &str,
    options: &Options,
) -> Result<(Vec<u8>, Stats), Error> {
    let doc = Document::with_texture_files(dwg::read_bytes(data, name)?, Box::new(|_| None));
    let (gltf, stats) = convert_document(&doc, options)?;
    Ok((gltf.to_glb()?, stats))
}

/// Convert a decoded drawing's model space (compressed if `options` say so).
pub fn convert_document(doc: &Document, options: &Options) -> Result<(GltfWriter, Stats), Error> {
    let (mut gltf, stats) = Converter::new(doc, options.clone()).run()?;
    if stats.is_empty() && !options.allow_empty {
        return Err(Error::Empty(Box::new(stats)));
    }
    if options.compress {
        gltf.compress();
    }
    Ok((gltf, stats))
}

/// The warning of a series drawing whose model space has content
/// ([`Series::model_space`]).
pub const MODEL_SPACE_WARNING: &str =
    "model space has content too, which --seriesdwg does not export";

/// What [`series`] converted.
#[derive(Default, Debug)]
pub struct Series {
    /// The names of the blocks handed over, in order.
    pub written: Vec<String>,
    /// Blocks with nothing to show (only annotation or hidden geometry).
    pub empty: Vec<String>,
    /// Whether model space has content, which a series export leaves out.
    pub model_space: bool,
    /// All blocks together.
    pub stats: Stats,
    /// Every block converted, in order (with and without something to
    /// show), with its own counts; no files.
    pub blocks: Vec<SeriesBlock>,
}

impl fmt::Display for Series {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt_series(
            f,
            self.written.len(),
            &self.empty,
            &self.stats,
            self.model_space,
        )
    }
}

/// What [`write_series`] wrote.
#[derive(Default, Debug)]
pub struct SeriesStats {
    /// Block name and the file written for it.
    pub written: Vec<(String, PathBuf)>,
    /// Blocks with nothing to show (only annotation or hidden geometry).
    pub empty: Vec<String>,
    /// Whether model space has content, which a series export leaves out.
    pub model_space: bool,
    /// All blocks together.
    pub stats: Stats,
    /// Every block converted, in order (with and without something to
    /// show).
    pub blocks: Vec<SeriesBlock>,
}

/// One block of [`Series`] or [`SeriesStats`].
#[derive(Debug)]
pub struct SeriesBlock {
    pub name: String,
    /// Whether it has something to show (it was handed over).
    pub written: bool,
    /// In [`SeriesStats`], the files written for it: its file, and with
    /// [`Options::with_dwg`] its DWG. None without something to show.
    pub files: Vec<PathBuf>,
    /// Its own counts.
    pub stats: Stats,
    /// For EGMS ([`egms_series`]): the layers of the entities in its
    /// symbol, in the order of first use ([`egms::Symbol::layers`]); None
    /// for the other formats.
    pub layers: Option<Vec<String>>,
}

impl fmt::Display for SeriesStats {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt_series(
            f,
            self.written.len(),
            &self.empty,
            &self.stats,
            self.model_space,
        )
    }
}

fn fmt_series(
    f: &mut fmt::Formatter,
    written: usize,
    empty: &[String],
    stats: &Stats,
    model_space: bool,
) -> fmt::Result {
    write!(f, "blocks: {written} written")?;
    if !empty.is_empty() {
        write!(
            f,
            ", {} without geometry ({})",
            empty.len(),
            empty.join(", ")
        )?;
    }
    write!(f, "\n{stats}")?;
    if model_space {
        write!(f, "\nwarning: {MODEL_SPACE_WARNING}")?;
    }
    Ok(())
}

/// The names of the named blocks of the drawing `src` (see
/// [`Document::named_blocks`]), in file order.
pub fn list_blocks(src: &Path) -> Result<Vec<String>, Error> {
    let doc = Document::new(dwg::read(src)?, Some(src));
    Ok(doc
        .named_blocks()
        .into_iter()
        .map(|i| match &doc.objects[i].data {
            dwg::Data::BlockHeader(b) => b.name.clone(),
            _ => unreachable!("named_blocks returns block headers"),
        })
        .collect())
}

/// Convert a series DWG: one file per block, named after the block, into
/// `dir`. The blocks are those named in `blocks` (see
/// [`Document::blocks_named`]), or, when it is empty, every named block with
/// content (see [`Document::named_blocks`]). With [`Options::with_dwg`] each
/// `.geo` or `.obj` file gets its single-block DWG next to it.
pub fn convert_series(
    src: &Path,
    dir: &Path,
    ext: &str,
    blocks: &[String],
    options: &Options,
) -> Result<SeriesStats, Error> {
    let doc = Document::new(dwg::read(src)?, Some(src));
    series_files(&doc, Some(src), dir, ext, blocks, options)
}

/// [`convert_series`] for a decoded drawing. All or nothing: when the
/// drawing fails (a file cannot be written, a block is not in the drawing,
/// nothing to convert), the files it wrote are removed again, and so is
/// its folder when this made it.
pub fn write_series(
    doc: &Document,
    dir: &Path,
    ext: &str,
    blocks: &[String],
    options: &Options,
) -> Result<SeriesStats, Error> {
    series_files(doc, None, dir, ext, blocks, options)
}

/// [`write_series`], never writing over `input` (the drawing's file: an
/// input in the output folder under a block's file name fails the
/// drawing).
fn series_files(
    doc: &Document,
    input: Option<&Path>,
    dir: &Path,
    ext: &str,
    blocks: &[String],
    options: &Options,
) -> Result<SeriesStats, Error> {
    let input = input.and_then(|p| std::fs::canonicalize(p).ok());
    let is_input = |p: &Path| {
        input
            .as_ref()
            .is_some_and(|i| std::fs::canonicalize(p).is_ok_and(|p| p == *i))
    };
    let blocks = if blocks.is_empty() {
        let blocks = doc.named_blocks();
        if blocks.is_empty() {
            return Err(Error::NoSeriesBlocks);
        }
        blocks
    } else {
        doc.blocks_named(blocks).map_err(Error::NoSuchBlock)?
    };
    // all or nothing: until it is complete, what the drawing has written
    // goes again when it fails (an error, a panic), and so does its folder
    // when this made it
    let mut written = Written {
        files: vec![],
        dir: (!dir.exists()).then(|| dir.to_path_buf()),
    };
    std::fs::create_dir_all(dir).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("cannot create {}: {e}", dir.display()),
        ))
    })?;
    let mut taken = HashSet::new();
    let mut paths = vec![];
    let options = flat_options(ext, options);
    let egms = ext.eq_ignore_ascii_case("egms");
    let with_dwg = options.with_dwg && (egms || is_flat(ext) && !ext.eq_ignore_ascii_case("dwg"));
    // the block's file (and DWG), never the input
    let mut place = |name: &str| {
        let dst = dir.join(format!("{}.{ext}", files::unique_stem(name, &mut taken)));
        let dwg = dst.with_extension("dwg");
        if let Some(p) = [&dst, &dwg][..1 + with_dwg as usize]
            .iter()
            .find(|p| is_input(p))
        {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("cannot write {}: it is the input drawing", p.display()),
            )));
        }
        Ok((dst, dwg))
    };
    let out = if egms {
        egms_series(doc, &blocks, &options, |block, name, symbol, stats| {
            let (dst, dwg) = place(name)?;
            // the DWG first, as for a GEO or OBJ file
            if with_dwg {
                let (data, report) = dwg2d::write(doc, block, &options).map_err(|e| {
                    Error::Write(WriteError(format!("cannot write {}: {e}", dwg.display())))
                })?;
                write_file(&dwg, data)?;
                written.files.push(dwg);
                stats.merge(Stats {
                    skipped: report.skipped,
                    warnings: report.warnings,
                    ..Stats::default()
                });
            }
            write_file(&dst, symbol.to_egms())?;
            written.files.push(dst.clone());
            paths.push(dst);
            Ok(())
        })?
    } else {
        series(doc, &blocks, &options, |name, gltf| {
            let (dst, dwg) = place(name)?;
            write_scene(gltf, &dst, options.y_up, with_dwg, options.obj_uvs)?;
            if with_dwg {
                written.files.push(dwg);
            }
            written.files.push(dst.clone());
            paths.push(dst);
            Ok(())
        })?
    };
    written.files.clear();
    written.dir = None;
    // the written blocks, in order, are those `each` took
    let mut taken = paths.iter();
    let mut blocks = out.blocks;
    for b in blocks.iter_mut().filter(|b| b.written) {
        let p = taken.next().expect("a file per written block");
        b.files = if with_dwg {
            vec![p.clone(), p.with_extension("dwg")]
        } else {
            vec![p.clone()]
        };
    }
    Ok(SeriesStats {
        written: out.written.into_iter().zip(paths).collect(),
        empty: out.empty,
        model_space: out.model_space,
        stats: out.stats,
        blocks,
    })
}

/// Files a series drawing has written, and its folder if the run made it:
/// removed when dropped, unless taken out first.
struct Written {
    files: Vec<PathBuf>,
    dir: Option<PathBuf>,
}

impl Drop for Written {
    fn drop(&mut self) {
        for f in &self.files {
            let _ = files::remove_retrying(f);
        }
        if let Some(dir) = &self.dir {
            // only when empty
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Convert `blocks` (block header indices, as [`Document::named_blocks`]
/// returns them) one at a time, each with its base point at the origin
/// unless [`Options::block_origin`] is set, and hand each block's name and
/// glTF to `each`. Blocks with nothing to show go to [`Series::empty`]
/// instead. The blocks share the file's units, so whether the drawing is
/// too small for them ([`convert::tiny_drawing`]) is judged once, by the
/// largest of the drawing's series blocks (also those that `blocks` leaves
/// out) together with the blocks already converted, which with a block
/// selection may be blocks other blocks insert.
pub fn series(
    doc: &Document,
    blocks: &[usize],
    options: &Options,
    mut each: impl FnMut(&str, GltfWriter) -> Result<(), Error>,
) -> Result<Series, Error> {
    let mut options = options.clone();
    let mut auto_warning = None;
    if options.auto_units
        && let Some((warning, true)) = tiny_series(doc, &options, &HashMap::new())
    {
        options.units = Some(6);
        auto_warning = Some(warning);
    }
    let mut out = Series {
        model_space: doc.model_space.is_some_and(|ms| doc.block_has_content(ms)),
        ..Series::default()
    };
    let mut measured = HashMap::new();
    for &block in blocks {
        let (gltf, stats) = Converter::new(doc, options.clone()).run_block(block);
        let name = match &doc.objects[block].data {
            dwg::Data::BlockHeader(b) => b.name.clone(),
            _ => panic!("series: object {block} is not a block header"),
        };
        out.stats.merge(stats.clone());
        out.blocks.push(SeriesBlock {
            name: name.clone(),
            written: gltf.is_some(),
            files: vec![],
            stats,
            layers: None,
        });
        measured.insert(block, gltf.as_ref().and_then(convert::scene_size));
        let Some(mut gltf) = gltf else {
            out.empty.push(name);
            continue;
        };
        if options.compress {
            gltf.compress();
        }
        each(&name, gltf)?;
        out.written.push(name);
    }
    if let Some(warning) = auto_warning {
        out.stats.warnings.push(warning);
    } else if !options.auto_units
        && let Some((warning, _)) = tiny_series(doc, &options, &measured)
    {
        out.stats.warnings.push(warning);
    }
    if out.written.is_empty() && !options.allow_empty {
        return Err(Error::EmptySeries(Box::new(SeriesStats {
            written: vec![],
            empty: out.empty,
            model_space: out.model_space,
            stats: out.stats,
            blocks: out.blocks,
        })));
    }
    Ok(out)
}

/// [`series`] for EGMS files: each block as a 2D symbol (see
/// [`egms::symbol`]), handed to `each` with its block header index, its
/// name and its counts (for what `each` adds); blocks with nothing to draw
/// in EGMS go to [`Series::empty`].
pub fn egms_series(
    doc: &Document,
    blocks: &[usize],
    options: &Options,
    mut each: impl FnMut(usize, &str, egms::Symbol, &mut Stats) -> Result<(), Error>,
) -> Result<Series, Error> {
    let mut out = Series {
        model_space: doc.model_space.is_some_and(|ms| doc.block_has_content(ms)),
        ..Series::default()
    };
    for &block in blocks {
        let (symbol, mut stats) = egms::symbol(doc, block, options);
        let name = match &doc.objects[block].data {
            dwg::Data::BlockHeader(b) => b.name.clone(),
            _ => panic!("series: object {block} is not a block header"),
        };
        let written = symbol.is_some();
        let layers = Some(symbol.as_ref().map_or(vec![], |s| s.layers.clone()));
        if let Some(symbol) = symbol {
            if !symbol.is_finite() {
                return Err(Error::NonFinite);
            }
            each(block, &name, symbol, &mut stats)?;
            out.written.push(name.clone());
        } else {
            out.empty.push(name.clone());
        }
        out.stats.merge(stats.clone());
        out.blocks.push(SeriesBlock {
            name,
            written,
            files: vec![],
            stats,
            layers,
        });
    }
    if out.written.is_empty() && !options.allow_empty {
        return Err(Error::EmptySeries(Box::new(SeriesStats {
            written: vec![],
            empty: out.empty,
            model_space: out.model_space,
            stats: out.stats,
            blocks: out.blocks,
        })));
    }
    Ok(out)
}

/// [`convert::tiny_drawing`] for a series DWG, by the largest of its series
/// blocks and the blocks already converted (with a block selection these may
/// be blocks other blocks insert). `measured`: the sizes of blocks already
/// converted; the series blocks not among them are converted to measure
/// them, until one is 1 cm or more across.
fn tiny_series(
    doc: &Document,
    options: &Options,
    measured: &HashMap<usize, Option<f64>>,
) -> Option<(String, bool)> {
    // only for the units it second-guesses
    convert::tiny_drawing(doc, options, Some(0.0))?;
    let unmeasured = doc
        .named_blocks()
        .into_iter()
        .filter(|b| !measured.contains_key(b))
        .map(|b| {
            let (gltf, _) = Converter::new(doc, options.clone()).run_block(b);
            gltf.as_ref().and_then(convert::scene_size)
        });
    let mut largest: Option<f64> = None;
    // empty blocks have no size; a block 1 cm or more across ends it (and
    // the conversions of the blocks after it)
    for size in measured.values().copied().chain(unmeasured).flatten() {
        convert::tiny_drawing(doc, options, Some(size))?;
        largest = Some(largest.map_or(size, |m| m.max(size)));
    }
    convert::tiny_drawing(doc, options, largest)
}

/// Convert one glTF/GLB, OBJ or STL file to the DWG file `dst`.
pub fn convert_to_dwg(src: &Path, dst: &Path, options: &WriteOptions) -> Result<WriteStats, Error> {
    let scene = input::load(src)?;
    let (data, stats) = export::write(&scene, options)?;
    write_file(dst, data)?;
    Ok(stats)
}
