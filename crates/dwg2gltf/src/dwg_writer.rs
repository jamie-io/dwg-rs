// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build a DWG file with the bundled LibreDWG encoder.
//!
//! Next to `dwg` (reading), this is the only module that touches LibreDWG.
//! Everything else talks to [`DwgBuilder`] with plain Rust data and handles.

use std::ffi::{CString, c_char, c_short, c_void};
use std::sync::MutexGuard;
use std::{fmt, ptr, slice};

use libredwg_sys as sys;

use crate::dwg::{self, Handle};
use crate::geom::{Vec2, Vec3};
use crate::ofml;

/// The DWG versions with MESH and MATERIAL that the writer offers.
/// LibreDWG's r2007 writer is new and not tested here, so r2007 is not
/// among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DwgVersion {
    R2010,
    R2013,
    R2018,
}

impl DwgVersion {
    pub const NAMES: [(&'static str, DwgVersion); 3] = [
        ("r2010", DwgVersion::R2010),
        ("r2013", DwgVersion::R2013),
        ("r2018", DwgVersion::R2018),
    ];

    fn sys(self) -> sys::Dwg_Version_Type {
        match self {
            DwgVersion::R2010 => sys::DWG_VERSION_TYPE_R_2010,
            DwgVersion::R2013 => sys::DWG_VERSION_TYPE_R_2013,
            DwgVersion::R2018 => sys::DWG_VERSION_TYPE_R_2018,
        }
    }
}

#[derive(Debug)]
pub struct WriteError(pub String);

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

type Result<T> = std::result::Result<T, WriteError>;

fn fail<T>(what: &str) -> Result<T> {
    Err(WriteError(format!("LibreDWG could not add {what}")))
}

fn cstr(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| WriteError(format!("name contains a NUL byte: {s:?}")))
}

fn bd(p: Vec3) -> sys::Dwg_Bitcode_3BD {
    sys::Dwg_Bitcode_3BD {
        x: p[0],
        y: p[1],
        z: p[2],
    }
}

unsafe fn handle(r: sys::BITCODE_H) -> Handle {
    if r.is_null() {
        0
    } else {
        unsafe { (*r).absolute_ref }
    }
}

fn point(p: Vec3) -> sys::dwg_point_3d {
    sys::dwg_point_3d {
        x: p[0],
        y: p[1],
        z: p[2],
    }
}

/// Where entities go: model space or a block definition.
#[derive(Clone, Copy)]
pub struct Block(*mut sys::Dwg_Object_BLOCK_HEADER);

/// Layer and MATERIAL of an entity (both by handle).
#[derive(Clone, Copy)]
pub struct Style {
    pub layer: Handle,
    pub material: Option<Handle>,
}

/// An entity's or a layer's color as written.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrawColor {
    ByLayer,
    ByBlock,
    /// An AutoCAD color index, 1 to 255.
    Index(u16),
    /// A true color, 0xRRGGBB.
    Rgb(u32),
    /// An entity color as a file stored it.
    Raw(dwg::RawColor),
}

impl DrawColor {
    /// The color a decoded color says: by its method byte where it has
    /// one, else by its index (256 ByLayer, 0 ByBlock).
    pub fn of(c: &dwg::Color) -> DrawColor {
        match c.rgb.map(|v| (v >> 24, v & 0xFF_FFFF)) {
            Some((0xC0, _)) => DrawColor::ByLayer,
            Some((0xC1, _)) => DrawColor::ByBlock,
            Some((0xC2, v)) => DrawColor::Rgb(v),
            Some((0xC3, v)) => DrawColor::Index((v & 0xFF) as u16),
            _ => match c.index.map(|i| i.unsigned_abs()) {
                Some(256) => DrawColor::ByLayer,
                None | Some(0) => DrawColor::ByBlock,
                Some(i) => DrawColor::Index(i as u16),
            },
        }
    }
}

/// How an entity is drawn: layer, color, linetype (handles of the drawing
/// being built) and lineweight.
#[derive(Debug, Clone, Copy)]
pub struct Pen {
    pub layer: Handle,
    pub color: DrawColor,
    /// 0 ByLayer, 1 ByBlock, 2 Continuous, 3 `ltype`.
    pub ltype_flags: u8,
    pub ltype: Handle,
    pub ltype_scale: f64,
    /// See [`dwg::LineStyle::linewt`].
    pub linewt: u8,
    pub invisible: bool,
}

/// A LAYER as written.
pub struct LayerDef<'a> {
    pub name: &'a str,
    pub color: DrawColor,
    pub off: bool,
    pub frozen: bool,
    pub locked: bool,
    pub plot: bool,
    pub linewt: u8,
    /// Its LTYPE in the drawing being built.
    pub ltype: Handle,
}

/// The planar placement of an entity: its extrusion (normal), thickness
/// and, for the kinds that have one, elevation.
#[derive(Debug, Clone, Copy)]
pub struct Plane {
    pub extrusion: Vec3,
    pub thickness: f64,
    pub elevation: f64,
}

/// A POLYLINE_2D vertex: OCS point, bulge, flag, widths and its own pen.
pub struct Vertex2d {
    pub point: Vec3,
    pub bulge: f64,
    pub flag: u8,
    pub widths: [f64; 2],
    pub pen: Pen,
}

/// A MESH entity with the OFML extension records.
pub struct MeshData<'a> {
    pub vertices: &'a [Vec3],
    /// Polygons: vertex count, then the indices.
    pub faces: &'a [u32],
    pub normals: Option<&'a [Vec3]>,
    /// DWG convention: v grows upwards.
    pub uvs: Option<&'a [Vec2]>,
    /// Written as EDWG_DOUBLE_SIDED_FACES when set.
    pub double_sided: Option<bool>,
}

pub struct DwgBuilder {
    dwg: *mut sys::Dwg_Data,
    /// NOD/PXCAD_DICT/EDWG_MATERIAL_DICT, created on first use.
    archive_dict: *mut sys::Dwg_Object_DICTIONARY,
    /// LibreDWG is not reentrant; held until drop has freed `dwg`.
    _lock: MutexGuard<'static, ()>,
}

impl Drop for DwgBuilder {
    fn drop(&mut self) {
        // SAFETY: dwg came from dwg2gltf_new (calloc) and is freed once
        unsafe {
            sys::dwg_free(self.dwg);
            sys::dwg2gltf_free(self.dwg as *mut c_void);
        }
    }
}

// All pointers below are LibreDWG objects owned by self.dwg. Object structs
// (Dwg_Object_*, Dwg_Entity_*) stay where they are; only the Dwg_Object array
// moves when objects are added, so no Dwg_Object pointer is kept.
impl DwgBuilder {
    /// A new drawing whose coordinates are in `insunits` (AutoCAD units code).
    pub fn new(version: DwgVersion, insunits: i32) -> Result<Self> {
        let lock = sys::lock();
        let dwg = unsafe { sys::dwg2gltf_new(version.sys(), insunits as u16) };
        if dwg.is_null() {
            return fail("a document");
        }
        Ok(DwgBuilder {
            dwg,
            archive_dict: ptr::null_mut(),
            _lock: lock,
        })
    }

    fn handleref(&self, code: u8, handle: Handle) -> *mut sys::Dwg_Object_Ref {
        unsafe { sys::dwg_add_handleref(self.dwg, code, handle, ptr::null()) }
    }

    fn handle(obj: *const c_void) -> Handle {
        unsafe { sys::dwg2gltf_handle(obj) }
    }

    /// Layer "0".
    pub fn layer_zero(&self) -> Handle {
        unsafe {
            let clayer = (*self.dwg).header_vars.CLAYER;
            if clayer.is_null() {
                0
            } else {
                (*clayer).absolute_ref
            }
        }
    }

    pub fn model_space(&self) -> Block {
        unsafe {
            let ms = sys::dwg_model_space_object(self.dwg);
            Block((*(*ms).tio.object).tio.BLOCK_HEADER)
        }
    }

    /// The drawing extents (header EXTMIN/EXTMAX), for the initial zoom.
    pub fn set_extents(&mut self, min: Vec3, max: Vec3) {
        unsafe {
            let h = &mut (*self.dwg).header_vars;
            h.EXTMIN = sys::Dwg_Bitcode_3BD {
                x: min[0],
                y: min[1],
                z: min[2],
            };
            h.EXTMAX = sys::Dwg_Bitcode_3BD {
                x: max[0],
                y: max[1],
                z: max[2],
            };
        }
    }

    /// The drawing's creation and update dates (header TDCREATE, TDUPDATE
    /// and their UTC forms), as a Julian day number and the milliseconds
    /// of that day; LibreDWG sets them to the time the drawing is made.
    pub fn set_date(&mut self, day: u32, ms: u32) {
        let date = sys::Dwg_Bitcode_TimeBLL {
            days: day,
            ms,
            value: day as f64 + ms as f64 / 86_400_000.0,
        };
        unsafe {
            let h = &mut (*self.dwg).header_vars;
            h.TDCREATE = date;
            h.TDUPDATE = date;
            h.TDUCREATE = date;
            h.TDUUPDATE = date;
        }
    }

    /// A layer with a true color and the Continuous linetype.
    pub fn layer(&mut self, name: &str, rgb: [u8; 3]) -> Result<Handle> {
        let name = cstr(name)?;
        unsafe {
            let layer = sys::dwg_add_LAYER(self.dwg, name.as_ptr());
            if layer.is_null() {
                return fail("a layer");
            }
            // an unset color would be written as ByBlock
            (*layer).color.rgb = 0xC200_0000 | u32::from_be_bytes([0, rgb[0], rgb[1], rgb[2]]);
            let cont = (*self.dwg).header_vars.LTYPE_CONTINUOUS;
            if !cont.is_null() {
                (*layer).ltype = self.handleref(5, (*cont).absolute_ref);
            }
            Ok(Self::handle(layer as *const c_void))
        }
    }

    /// A MATERIAL with a diffuse color override. Names must be unique.
    pub fn material(&mut self, name: &str, rgb: [u8; 3], opacity: f64) -> Result<Handle> {
        let name = cstr(name)?;
        unsafe {
            let m = sys::dwg_add_MATERIAL(self.dwg, name.as_ptr());
            if m.is_null() {
                return fail("a material");
            }
            (*m).diffuse_color.flag = 1;
            (*m).diffuse_color.rgb = 0xC200_0000 | u32::from_be_bytes([0, rgb[0], rgb[1], rgb[2]]);
            (*m).opacity_percent = opacity;
            sys::dwg2gltf_free((*m).description as *mut c_void);
            (*m).description = sys::dwg_add_u8_input(self.dwg, c"gltf2dwg".as_ptr());
            Ok(Self::handle(m as *const c_void))
        }
    }

    /// An embedded OFML material archive for the MATERIAL called `name`.
    pub fn material_archive(&mut self, name: &str, package: &[u8]) -> Result<()> {
        let name = cstr(name)?;
        let pxcad = cstr(ofml::PXCAD_DICT)?;
        let key = cstr(ofml::MATERIAL_DICT)?;
        unsafe {
            if self.archive_dict.is_null() {
                let nod_entry = sys::dwg_add_DICTIONARY(self.dwg, pxcad.as_ptr(), ptr::null(), 0);
                if nod_entry.is_null() {
                    return fail(ofml::PXCAD_DICT);
                }
                self.archive_dict = sys::dwg2gltf_add_dictionary(nod_entry, key.as_ptr());
                if self.archive_dict.is_null() {
                    return fail(ofml::MATERIAL_DICT);
                }
            }
            let x = sys::dwg_add_XRECORD(self.archive_dict, name.as_ptr());
            if x.is_null()
                || sys::dwg_add_XRECORD_chunks(
                    x,
                    310,
                    package.len(),
                    package.as_ptr(),
                    ofml::ARCHIVE_CHUNK,
                )
                .is_null()
            {
                return fail("a material archive");
            }
        }
        Ok(())
    }

    /// A block definition; finish it with [`DwgBuilder::end_block`].
    pub fn block(&mut self, name: &str) -> Result<Block> {
        let name = cstr(name)?;
        unsafe {
            let hdr = sys::dwg_add_BLOCK_HEADER(self.dwg, name.as_ptr());
            if hdr.is_null() {
                return fail("a block");
            }
            (*hdr).explodable = 1;
            if sys::dwg_add_BLOCK(hdr, name.as_ptr()).is_null() {
                return fail("a block");
            }
            Ok(Block(hdr))
        }
    }

    pub fn end_block(&mut self, block: Block) -> Result<()> {
        if unsafe { sys::dwg_add_ENDBLK(block.0) }.is_null() {
            return fail("a block end");
        }
        Ok(())
    }

    unsafe fn style(&self, ent: *mut sys::Dwg_Object_Entity, style: Style) {
        unsafe {
            (*ent).layer = self.handleref(5, style.layer);
            if let Some(m) = style.material {
                // kept by the encoder for add API drawings
                // (libredwg-entity-material.patch)
                (*ent).material_flags = 3;
                (*ent).material = self.handleref(5, m);
            }
        }
    }

    pub fn mesh(&mut self, block: Block, m: &MeshData, style: Style) -> Result<()> {
        // LibreDWG's encoder writes an empty MESH (without an error) when a
        // list exceeds 16M values; the caller splits bigger meshes
        const ENC_MAX_COUNT: usize = 0x100_0000;
        if m.faces.len() > ENC_MAX_COUNT / 2 || m.vertices.len() > ENC_MAX_COUNT / 4 {
            return Err(WriteError(format!(
                "a MESH with {} vertices and {} face values is too large to encode",
                m.vertices.len(),
                m.faces.len()
            )));
        }
        let verts: Vec<sys::dwg_point_3d> = m.vertices.iter().map(|&p| point(p)).collect();
        unsafe {
            let mesh = sys::dwg_add_MESH(
                block.0,
                verts.len() as u32,
                verts.as_ptr(),
                m.faces.len() as u32,
                m.faces.as_ptr(),
            );
            if mesh.is_null() {
                return fail("a MESH");
            }
            self.style((*mesh).parent, style);
            if m.double_sided.is_none() && m.uvs.is_none() && m.normals.is_none() {
                return Ok(());
            }
            let xdic = sys::dwg_add_xdictionary(mesh as *const c_void);
            if xdic.is_null() {
                return fail("an extension dictionary");
            }
            let record = |key: &str| -> Result<*mut sys::Dwg_Object_XRECORD> {
                let x = sys::dwg_add_XRECORD(xdic, cstr(key)?.as_ptr());
                if x.is_null() { fail(key) } else { Ok(x) }
            };
            if let Some(ds) = m.double_sided {
                sys::dwg_add_XRECORD_bool(record(ofml::DOUBLE_SIDED)?, 290, ds as u8);
            }
            if let Some(uvs) = m.uvs {
                let bytes: Vec<u8> = uvs.iter().flatten().flat_map(|c| c.to_le_bytes()).collect();
                let x = record(ofml::TEX_COORDS)?;
                if sys::dwg_add_XRECORD_chunks(x, 310, bytes.len(), bytes.as_ptr(), ofml::UV_CHUNK)
                    .is_null()
                {
                    return fail(ofml::TEX_COORDS);
                }
            }
            if let Some(normals) = m.normals {
                let values: Vec<f64> = normals.iter().flatten().copied().collect();
                const CODES: [c_short; 3] = [40, 41, 42];
                let x = record(ofml::VERTEX_NORMALS)?;
                if sys::dwg_add_XRECORD_reals(x, 3, CODES.as_ptr(), values.len(), values.as_ptr())
                    .is_null()
                {
                    return fail(ofml::VERTEX_NORMALS);
                }
            }
        }
        Ok(())
    }

    pub fn line(&mut self, block: Block, a: Vec3, b: Vec3, style: Style) -> Result<()> {
        unsafe {
            let line = sys::dwg_add_LINE(block.0, &point(a), &point(b));
            if line.is_null() {
                return fail("a LINE");
            }
            self.style((*line).parent, style);
        }
        Ok(())
    }

    /// An INSERT of the block `name`; `ins_pt` is in the OCS of `extrusion`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        owner: Block,
        name: &str,
        ins_pt: Vec3,
        scale: Vec3,
        rotation: f64,
        extrusion: Vec3,
        style: Style,
    ) -> Result<()> {
        let name = cstr(name)?;
        unsafe {
            let ins = sys::dwg_add_INSERT(
                owner.0,
                &point(ins_pt),
                name.as_ptr() as *const c_char,
                scale[0],
                scale[1],
                scale[2],
                rotation,
            );
            if ins.is_null() {
                return fail("an INSERT");
            }
            (*ins).extrusion = sys::Dwg_Bitcode_3BD {
                x: extrusion[0],
                y: extrusion[1],
                z: extrusion[2],
            };
            self.style((*ins).parent, style);
        }
        Ok(())
    }

    // -- 2D drawings ----------------------------------------------------------

    /// Point display (header PDMODE, PDSIZE) and metric measurement.
    pub fn set_display(&mut self, pdmode: u16, pdsize: f64, metric: bool) {
        unsafe {
            let h = &mut (*self.dwg).header_vars;
            h.PDMODE = pdmode;
            h.PDSIZE = pdsize;
            h.MEASUREMENT = metric as u16;
        }
    }

    /// The object whose handle is `h`, or null.
    unsafe fn object_of(&self, h: Handle) -> *mut sys::Dwg_Object {
        unsafe {
            let dwg = &*self.dwg;
            (0..dwg.num_objects as usize)
                .map(|i| dwg.object.add(i))
                .find(|&o| (*o).handle.value == h)
                .unwrap_or(ptr::null_mut())
        }
    }

    /// Replace the text field `*field` by `text` (UTF-8).
    unsafe fn set_text(&self, field: *mut *mut c_char, text: &str) -> Result<()> {
        let text = cstr(text)?;
        unsafe {
            sys::dwg2gltf_free(*field as *mut c_void);
            *field = sys::dwg_add_u8_input(self.dwg, text.as_ptr());
        }
        Ok(())
    }

    /// Zeroed C memory for `n` values of `T`, which the drawing frees.
    fn calloc<T>(&self, n: usize) -> Result<*mut T> {
        let p = unsafe { sys::dwg2gltf_calloc(n.max(1), std::mem::size_of::<T>()) };
        if p.is_null() {
            return Err(WriteError("out of memory".into()));
        }
        Ok(p as *mut T)
    }

    /// The LTYPE every drawing has (ByLayer, ByBlock, Continuous) that
    /// `name` names, ignoring case, given `name`'s spelling and
    /// `description`.
    pub fn standard_ltype(&mut self, name: &str, description: &str) -> Result<Option<Handle>> {
        let hv = unsafe { &(*self.dwg).header_vars };
        let found = [
            ("ByLayer", hv.LTYPE_BYLAYER),
            ("ByBlock", hv.LTYPE_BYBLOCK),
            ("Continuous", hv.LTYPE_CONTINUOUS),
        ]
        .into_iter()
        .find(|(n, r)| n.eq_ignore_ascii_case(name) && !r.is_null());
        let Some((_, r)) = found else {
            return Ok(None);
        };
        let h = unsafe { (*r).absolute_ref };
        unsafe {
            let o = self.object_of(h);
            if o.is_null() {
                return fail("a linetype");
            }
            let lt = (*(*o).tio.object).tio.LTYPE;
            self.set_text(&mut (*lt).name, name)?;
            self.set_text(&mut (*lt).description, description)?;
        }
        Ok(Some(h))
    }

    /// An LTYPE of plain dashes (> 0), gaps (< 0) and dots (0).
    pub fn ltype(
        &mut self,
        name: &str,
        description: &str,
        pattern_len: f64,
        dashes: &[f64],
    ) -> Result<Handle> {
        let cname = cstr(name)?;
        unsafe {
            let lt = sys::dwg_add_LTYPE(self.dwg, cname.as_ptr());
            if lt.is_null() {
                return fail("a linetype");
            }
            if !description.is_empty() {
                self.set_text(&mut (*lt).description, description)?;
            }
            (*lt).pattern_len = pattern_len;
            let n = dashes.len().min(255);
            let out = self.calloc::<sys::Dwg_LTYPE_dash>(n)?;
            for (i, &length) in dashes.iter().take(n).enumerate() {
                let d = &mut *out.add(i);
                d.parent = lt;
                d.length = length;
                d.style = self.handleref(5, 0);
                d.scale = 1.0;
            }
            (*lt).numdashes = n as u8;
            (*lt).dashes = out;
            Ok(Self::handle(lt as *const c_void))
        }
    }

    /// A STYLE (text style); the drawing's "Standard" one when `s` has
    /// that name (ignoring case), set to its values.
    pub fn text_style(&mut self, s: &dwg::TextStyle) -> Result<Handle> {
        unsafe {
            let standard = (*self.dwg).header_vars.TEXTSTYLE;
            let mut st = ptr::null_mut();
            if s.name.eq_ignore_ascii_case("Standard") && !standard.is_null() {
                let o = self.object_of((*standard).absolute_ref);
                if !o.is_null() {
                    st = (*(*o).tio.object).tio.STYLE;
                    self.set_text(&mut (*st).name, &s.name)?;
                }
            }
            if st.is_null() {
                st = sys::dwg_add_STYLE(self.dwg, cstr(&s.name)?.as_ptr());
                if st.is_null() {
                    return fail("a text style");
                }
            }
            self.set_text(&mut (*st).font_file, &s.font)?;
            if !s.bigfont.is_empty() {
                self.set_text(&mut (*st).bigfont_file, &s.bigfont)?;
            }
            (*st).text_size = s.height;
            (*st).width_factor = s.width_factor;
            (*st).oblique_angle = s.oblique;
            (*st).generation = s.generation;
            (*st).last_height = s.last_height;
            (*st).is_shape = s.is_shape as u8;
            (*st).is_vertical = s.is_vertical as u8;
            Ok(Self::handle(st as *const c_void))
        }
    }

    /// A LAYER; layer "0" is the drawing's own, set to `def`'s values.
    pub fn layer_2d(&mut self, def: &LayerDef) -> Result<Handle> {
        unsafe {
            let layer = if def.name == "0" {
                let o = self.object_of(self.layer_zero());
                if o.is_null() {
                    return fail("layer 0");
                }
                (*(*o).tio.object).tio.LAYER
            } else {
                sys::dwg_add_LAYER(self.dwg, cstr(def.name)?.as_ptr())
            };
            if layer.is_null() {
                return fail("a layer");
            }
            let l = &mut *layer;
            let (index, rgb) = match def.color {
                DrawColor::Rgb(v) => (0, 0xC200_0000 | v),
                DrawColor::Index(i) => (i as i16, 0xC300_0000 | i as u32),
                // not layer colors; as the writer of an unset one
                DrawColor::ByLayer | DrawColor::ByBlock | DrawColor::Raw(_) => (7, 0xC300_0007),
            };
            l.color.index = index;
            l.color.rgb = rgb;
            l.color.method = (rgb >> 24) as _;
            l.off = def.off as u8;
            l.frozen = def.frozen as u8;
            l.locked = def.locked as u8;
            l.plotflag = def.plot as u8;
            l.linewt = def.linewt;
            if def.ltype != 0 {
                l.ltype = self.handleref(5, def.ltype);
            }
            Ok(Self::handle(layer as *const c_void))
        }
    }

    unsafe fn pen(&self, ent: *mut sys::Dwg_Object_Entity, pen: &Pen) {
        unsafe {
            let e = &mut *ent;
            e.layer = self.handleref(5, pen.layer);
            let c = &mut e.color;
            (c.index, c.flag, c.rgb, c.method) = match pen.color {
                DrawColor::ByLayer => (256, 0, 0, 0),
                DrawColor::ByBlock => (0, 0, 0, 0),
                DrawColor::Index(i) => (i as i16, 0, 0, 0),
                // the ENC's flag 0x80: an RGB value follows
                DrawColor::Rgb(v) => (0, 0x80, 0xC200_0000 | v, 0xC2),
                // a color book entry (0x40) as its index: the book is not
                // carried over
                DrawColor::Raw(r) if r.flag & 0x40 != 0 => (r.index, 0, 0, 0),
                // without a transparency (0x20), which LibreDWG does not
                // write back as it reads it
                DrawColor::Raw(r) => (r.index, r.flag & 0x80, r.rgb, (r.rgb >> 24) as _),
            };
            e.ltype_flags = pen.ltype_flags;
            if pen.ltype_flags == 3 {
                e.ltype = self.handleref(5, pen.ltype);
            }
            e.ltype_scale = pen.ltype_scale;
            e.linewt = pen.linewt;
            e.invisible = pen.invisible as u16;
        }
    }

    pub fn line_2d(
        &mut self,
        block: Block,
        a: Vec3,
        b: Vec3,
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        unsafe {
            let line = sys::dwg_add_LINE(block.0, &point(a), &point(b));
            if line.is_null() {
                return fail("a LINE");
            }
            (*line).extrusion = bd(plane.extrusion);
            (*line).thickness = plane.thickness;
            self.pen((*line).parent, pen);
        }
        Ok(())
    }

    /// A CIRCLE, `center` in OCS.
    pub fn circle(
        &mut self,
        block: Block,
        center: Vec3,
        radius: f64,
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        unsafe {
            let c = sys::dwg_add_CIRCLE(block.0, &point(center), radius);
            if c.is_null() {
                return fail("a CIRCLE");
            }
            (*c).extrusion = bd(plane.extrusion);
            (*c).thickness = plane.thickness;
            self.pen((*c).parent, pen);
        }
        Ok(())
    }

    /// An ARC, `center` in OCS, angles in radians.
    pub fn arc(
        &mut self,
        block: Block,
        center: Vec3,
        radius: f64,
        angles: [f64; 2],
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        unsafe {
            let a = sys::dwg_add_ARC(block.0, &point(center), radius, angles[0], angles[1]);
            if a.is_null() {
                return fail("an ARC");
            }
            // as given (the add API moves them into -pi..pi)
            (*a).start_angle = angles[0];
            (*a).end_angle = angles[1];
            (*a).extrusion = bd(plane.extrusion);
            (*a).thickness = plane.thickness;
            self.pen((*a).parent, pen);
        }
        Ok(())
    }

    /// An ELLIPSE: center and major axis in WCS, parameters in radians.
    #[allow(clippy::too_many_arguments)]
    pub fn ellipse(
        &mut self,
        block: Block,
        center: Vec3,
        major: Vec3,
        ratio: f64,
        params: [f64; 2],
        extrusion: Vec3,
        pen: &Pen,
    ) -> Result<()> {
        unsafe {
            let e = sys::dwg_add_ELLIPSE(block.0, &point(center), 1.0, ratio);
            if e.is_null() {
                return fail("an ELLIPSE");
            }
            (*e).sm_axis = bd(major);
            (*e).axis_ratio = ratio;
            (*e).start_angle = params[0];
            (*e).end_angle = params[1];
            (*e).extrusion = bd(extrusion);
            self.pen((*e).parent, pen);
        }
        Ok(())
    }

    /// An LWPOLYLINE with the flag as stored (which says what it has:
    /// 4 constant width, 8 elevation, 2 thickness, 1 extrusion, 16
    /// bulges, 32 widths; 512 closed, 256 linetype generation).
    #[allow(clippy::too_many_arguments)]
    pub fn lwpolyline(
        &mut self,
        block: Block,
        flag: u16,
        points: &[Vec2],
        bulges: &[f64],
        const_width: f64,
        widths: &[[f64; 2]],
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        let pts: Vec<sys::dwg_point_2d> = points
            .iter()
            .map(|p| sys::dwg_point_2d { x: p[0], y: p[1] })
            .collect();
        unsafe {
            let l = sys::dwg_add_LWPOLYLINE(block.0, pts.len() as i32, pts.as_ptr());
            if l.is_null() || (*l).num_points as usize != pts.len() {
                return fail("an LWPOLYLINE");
            }
            let l = &mut *l;
            // vertex ids are not kept
            l.flag = flag & !1024;
            l.const_width = const_width;
            l.elevation = plane.elevation;
            l.thickness = plane.thickness;
            l.extrusion = bd(plane.extrusion);
            if !bulges.is_empty() {
                let out = self.calloc::<f64>(bulges.len())?;
                ptr::copy_nonoverlapping(bulges.as_ptr(), out, bulges.len());
                l.bulges = out;
                l.num_bulges = bulges.len() as u32;
            }
            if !widths.is_empty() {
                let out = self.calloc::<sys::Dwg_LWPOLYLINE_width>(widths.len())?;
                for (i, w) in widths.iter().enumerate() {
                    (*out.add(i)).start = w[0];
                    (*out.add(i)).end = w[1];
                }
                l.widths = out;
                l.num_widths = widths.len() as u32;
            }
            self.pen(l.parent, pen);
        }
        Ok(())
    }

    /// The entities LibreDWG added right after the entity `parent` (the
    /// vertices of a polyline and its SEQEND), by their handles.
    unsafe fn followers(
        &self,
        parent: *mut sys::Dwg_Object_Entity,
        handles: &[Handle],
    ) -> Result<Vec<*mut sys::Dwg_Object_Entity>> {
        unsafe {
            let dwg = &*self.dwg;
            let first = (*parent).objid as usize + 1;
            let mut out = vec![];
            for (k, &h) in handles.iter().enumerate() {
                let i = first + k;
                if i >= dwg.num_objects as usize || (*dwg.object.add(i)).handle.value != h {
                    return fail("a polyline vertex");
                }
                out.push((*dwg.object.add(i)).tio.entity);
            }
            Ok(out)
        }
    }

    /// A POLYLINE_2D with its vertices; `flag` and `curve_type` as stored.
    #[allow(clippy::too_many_arguments)]
    pub fn polyline_2d(
        &mut self,
        block: Block,
        flag: u16,
        curve_type: u16,
        widths: [f64; 2],
        vertices: &[Vertex2d],
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        let pts: Vec<sys::dwg_point_2d> = vertices
            .iter()
            .map(|v| sys::dwg_point_2d {
                x: v.point[0],
                y: v.point[1],
            })
            .collect();
        unsafe {
            let p = sys::dwg_add_POLYLINE_2D(block.0, pts.len() as i32, pts.as_ptr());
            if p.is_null() {
                return fail("a POLYLINE_2D");
            }
            let pl = &mut *p;
            pl.flag = flag;
            pl.curve_type = curve_type;
            pl.start_width = widths[0];
            pl.end_width = widths[1];
            pl.elevation = plane.elevation;
            pl.thickness = plane.thickness;
            pl.extrusion = bd(plane.extrusion);
            self.pen(pl.parent, pen);
            let mut handles: Vec<Handle> = (0..vertices.len())
                .map(|i| handle(*pl.vertex.add(i)))
                .collect();
            handles.push(handle(pl.seqend));
            let subs = self.followers(pl.parent, &handles)?;
            for (v, &e) in vertices.iter().zip(&subs) {
                let x = &mut *(*e).tio.VERTEX_2D;
                x.point = bd(v.point);
                x.bulge = v.bulge;
                x.flag = v.flag;
                x.start_width = v.widths[0];
                x.end_width = v.widths[1];
                self.pen(e, &v.pen);
            }
            // the SEQEND
            self.pen(subs[vertices.len()], pen);
        }
        Ok(())
    }

    /// A POLYLINE_3D with its vertices (WCS point, flag and pen).
    pub fn polyline_3d(
        &mut self,
        block: Block,
        flag: u8,
        curve_type: u8,
        vertices: &[(Vec3, u8, Pen)],
        pen: &Pen,
    ) -> Result<()> {
        let pts: Vec<sys::dwg_point_3d> = vertices.iter().map(|v| point(v.0)).collect();
        unsafe {
            let p = sys::dwg_add_POLYLINE_3D(block.0, pts.len() as i32, pts.as_ptr());
            if p.is_null() {
                return fail("a POLYLINE_3D");
            }
            let pl = &mut *p;
            pl.flag = flag;
            pl.curve_type = curve_type;
            self.pen(pl.parent, pen);
            let mut handles: Vec<Handle> = (0..vertices.len())
                .map(|i| handle(*pl.vertex.add(i)))
                .collect();
            handles.push(handle(pl.seqend));
            let subs = self.followers(pl.parent, &handles)?;
            for (v, &e) in vertices.iter().zip(&subs) {
                (*(*e).tio.VERTEX_3D).flag = v.1;
                self.pen(e, &v.2);
            }
            self.pen(subs[vertices.len()], pen);
        }
        Ok(())
    }

    /// A SPLINE: control points (with weights) and knots, or fit points
    /// (scenario 2), as `x` says.
    #[allow(clippy::too_many_arguments)]
    pub fn spline(
        &mut self,
        block: Block,
        degree: usize,
        ctrl: &[Vec3],
        weights: &[f64],
        knots: &[f64],
        fit: &[Vec3],
        x: &dwg::SplineExtra,
        pen: &Pen,
    ) -> Result<()> {
        let fits: Vec<sys::dwg_point_3d> = fit.iter().map(|&p| point(p)).collect();
        unsafe {
            let s = sys::dwg_add_SPLINE(
                block.0,
                fits.len() as i32,
                fits.as_ptr(),
                &point(x.beg_tangent),
                &point(x.end_tangent),
            );
            if s.is_null() {
                return fail("a SPLINE");
            }
            let s = &mut *s;
            s.scenario = x.scenario as u16;
            // AutoCAD's values for a spline by control points; a fit point
            // spline's are kept
            (s.splineflags, s.knotparam) = if x.scenario == 2 {
                (x.splineflags, x.knotparam)
            } else {
                (0, 15)
            };
            s.degree = degree as u16;
            s.rational = x.rational as u8;
            s.closed_b = x.closed as u8;
            s.periodic = x.periodic as u8;
            s.weighted = x.weighted as u8;
            s.knot_tol = x.knot_tol;
            s.ctrl_tol = x.ctrl_tol;
            s.fit_tol = x.fit_tol;
            if x.scenario != 2 {
                let k = self.calloc::<f64>(knots.len())?;
                ptr::copy_nonoverlapping(knots.as_ptr(), k, knots.len());
                s.knots = k;
                s.num_knots = knots.len() as u32;
                let c = self.calloc::<sys::Dwg_SPLINE_control_point>(ctrl.len())?;
                for (i, p) in ctrl.iter().enumerate() {
                    let cp = &mut *c.add(i);
                    cp.parent = s;
                    (cp.x, cp.y, cp.z) = (p[0], p[1], p[2]);
                    cp.w = if x.weighted {
                        weights.get(i).copied().unwrap_or(1.0)
                    } else {
                        0.0
                    };
                }
                s.ctrl_pts = c;
                s.num_ctrl_pts = ctrl.len() as u32;
            }
            self.pen(s.parent, pen);
        }
        Ok(())
    }

    /// A POINT (WCS).
    pub fn point(
        &mut self,
        block: Block,
        p: Vec3,
        x_ang: f64,
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        unsafe {
            let pt = sys::dwg_add_POINT(block.0, &point(p));
            if pt.is_null() {
                return fail("a POINT");
            }
            (*pt).x_ang = x_ang;
            (*pt).extrusion = bd(plane.extrusion);
            (*pt).thickness = plane.thickness;
            self.pen((*pt).parent, pen);
        }
        Ok(())
    }

    /// A TEXT in OCS at `plane.elevation`; `style` a STYLE of this drawing
    /// (0: the default).
    pub fn text(
        &mut self,
        block: Block,
        t: &dwg::Text,
        style: Handle,
        generation: u16,
        plane: Plane,
        pen: &Pen,
    ) -> Result<()> {
        let value = cstr(&t.value)?;
        let ins = [t.insertion[0], t.insertion[1], plane.elevation];
        unsafe {
            let x = sys::dwg_add_TEXT(block.0, value.as_ptr(), &point(ins), t.height);
            if x.is_null() {
                return fail("a TEXT");
            }
            let x = &mut *x;
            let a = t.alignment.unwrap_or(t.insertion);
            x.alignment_pt = sys::BITCODE_2DPOINT { x: a[0], y: a[1] };
            x.rotation = t.rotation;
            x.width_factor = t.width_factor;
            x.oblique_angle = t.oblique;
            x.horiz_alignment = t.h_align;
            x.vert_alignment = t.v_align;
            x.generation = generation;
            x.thickness = plane.thickness;
            x.extrusion = bd(plane.extrusion);
            if style != 0 {
                x.style = self.handleref(5, style);
            }
            self.pen(x.parent, pen);
        }
        Ok(())
    }

    /// A HATCH with polyline boundary paths (edge paths are the caller's
    /// to leave out), in OCS at `h.elevation`.
    pub fn hatch(
        &mut self,
        block: Block,
        h: &dwg::Hatch,
        extrusion: Vec3,
        pen: &Pen,
    ) -> Result<()> {
        let name = cstr(&h.name)?;
        unsafe {
            let x = sys::dwg_add_HATCH(
                block.0,
                h.pattern_type as i32,
                name.as_ptr(),
                false,
                0,
                ptr::null_mut(),
            );
            if x.is_null() {
                return fail("a HATCH");
            }
            let x = &mut *x;
            x.is_solid_fill = h.solid as u8;
            x.is_associative = h.associative as u8;
            x.style = h.style;
            x.elevation = h.elevation;
            x.extrusion = bd(extrusion);
            if let Some(px) = h.pixel_size {
                x.has_derived = 1;
                x.pixel_size = px;
            }
            sys::dwg2gltf_free(x.paths as *mut c_void);
            let paths = self.calloc::<sys::Dwg_HATCH_Path>(h.paths.len())?;
            x.paths = paths;
            for (i, hp) in h.paths.iter().enumerate() {
                let p = &mut *paths.add(i);
                p.parent = x;
                p.flag = hp.flag;
                p.closed = hp.closed as u8;
                p.bulges_present = !hp.bulges.is_empty() as u8;
                let pts = self.calloc::<sys::Dwg_HATCH_PolylinePath>(hp.points.len())?;
                for (k, q) in hp.points.iter().enumerate() {
                    let v = &mut *pts.add(k);
                    v.parent = p;
                    v.point = sys::BITCODE_2RD { x: q[0], y: q[1] };
                    v.bulge = hp.bulges.get(k).copied().unwrap_or(0.0);
                }
                p.polyline_paths = pts;
                p.num_segs_or_paths = hp.points.len() as u32;
            }
            x.num_paths = h.paths.len() as u32;
            self.pen(x.parent, pen);
        }
        Ok(())
    }

    /// Encode the drawing.
    pub fn encode(self) -> Result<Vec<u8>> {
        let mut data = ptr::null_mut();
        let mut size = 0;
        let error = unsafe { sys::dwg2gltf_encode(self.dwg, &mut data, &mut size) };
        // (DWG_ERR_CRITICAL is DWG_ERR_CLASSESNOTFOUND)
        if error >= sys::DWG_ERROR_DWG_ERR_CLASSESNOTFOUND as i32 || data.is_null() {
            return Err(WriteError(format!(
                "LibreDWG cannot encode the drawing (error 0x{error:x})"
            )));
        }
        let out = unsafe { slice::from_raw_parts(data, size) }.to_vec();
        unsafe { sys::dwg2gltf_free(data as *mut c_void) };
        Ok(out)
    }
}
