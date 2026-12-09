// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Resource limits against crafted or corrupt drawings.
//!
//! Each limit was measured with `examples/limit_probe.rs` (release build,
//! run under `systemd-run --user --scope -p MemoryMax=8G` and `timeout`):
//! the parameter was raised until the process was killed, overflowed its
//! stack or took minutes, then the limit set below that point. Where the
//! crash point depends on the machine's memory, the limits share a budget of
//! about 6 GB peak for one drawing (8 GB was the kill point when measuring);
//! two limits reached in the same drawing can add up. "Real" is the largest
//! value seen in real-world drawings.
//!
//! Going over a limit leaves the affected entities out with a `skipped:`
//! reason and a warning; it never aborts the conversion.

/// INSERTs nested deeper than this are left out ("INSERT (nesting too
/// deep)"). Converting recurses once per level: a chain of distinct blocks
/// overflowed the stack between 2 000 and 5 000 levels on a 2 MiB thread
/// and between 20 000 and 50 000 on the 8 MiB main thread (was 64 before
/// it was measured). Blocks inserting themselves are caught separately.
/// Real: 16.
pub const MAX_NESTING: usize = 1000;

/// Block instances (glTF nodes) per drawing, MINSERT cells included.
/// Measured: 2.45 KB per instance from nested INSERTs (2.1 M instances:
/// 5.1 GB peak, 4.2 M: killed at 8 GB), 5.8 KB per MINSERT cell (1 M:
/// 5.8 GB, 2 M: killed). Real: 5 708 instances, no MINSERT with more than
/// one cell.
pub const MAX_INSTANCES: usize = 1_000_000;

/// Triangles per drawing (all meshes and ACIS bodies, counted before
/// instancing). Measured: about 600 bytes and 4 us per triangle end to end
/// (8 M: 4.8 GB in 33 s, 12 M: 7.0 GB in 55 s, 16 M: killed at 8 GB).
/// Real: 2.2 M per drawing.
pub const MAX_TRIANGLES: usize = 10_000_000;

/// Polyline points per drawing (lines, arcs, curves). Measured: about
/// 82 bytes per point end to end (25.6 M points: 2.1 GB, 256 M: killed at
/// 8 GB, crash point about 95 M). Real: about 142 000.
pub const MAX_LINE_POINTS: usize = 60_000_000;

/// SPLINE degree. Sampling costs degree^3: degree 300 takes 0.25 s per
/// spline, 1000 takes 8.5 s, 2000 takes 82 s. AutoCAD allows at most 25;
/// real: 5. ACIS splines (curves, 2D curves, surfaces) over it are not
/// read either (a point costs the degree squared, and refinement takes
/// many thousand a face); real: 6.
pub const MAX_SPLINE_DEGREE: usize = 100;

/// Nesting of ACIS subtype blocks (`{ ... }`). Reading, walking and freeing
/// them recurses once per level: the stack overflowed between 20 000 and
/// 40 000 levels on a 2 MiB thread (cargo test's default) and between
/// 200 000 and 250 000 on the 8 MiB main thread. Real: 8.
pub const MAX_ACIS_NESTING: usize = 10_000;

/// Control points one ACIS stream (a 3DSOLID, BODY or REGION) keeps in
/// its faces' surfaces and its edges' curves until they are tessellated.
/// Records can share one subtype, and each builds it again: a few bytes a
/// record repeated a sum surface's net of a million points (40 MB), and
/// a file of 100 KB asked for 40 GB. Past it a face is filled from its
/// boundary ("ACIS face filled from its boundary only") and an edge's
/// curve is lost ("ACIS face with an edge curve not read"). About 40
/// bytes a point: 160 MB. Real: 351 141 (in surfaces at most 124 000, in
/// curves 228 000); all streams of one drawing together 1.07 M.
pub const MAX_ACIS_STREAM_CONTROL_POINTS: usize = 4_000_000;

/// Tokens one ACIS subtype unfolds to with the subtypes it refers to
/// (`ref n`, followed eight levels deep) put in: subtypes that each refer
/// to the one before several times multiply. Past it the unfold is cut:
/// what needs it is not read (its face or edge gets the note an
/// unreadable one gets) and the stream notes "ACIS subtype over the
/// unfold limit". Measured: an unfold at the limit takes 2.0 to 2.6 s and
/// 2.37 GB peak (the output vector's growth on top of about 35 bytes a
/// token); 10.2 M tokens took 1.2 s and 360 MB. Real: 10.2 M (one drawing
/// of 49 KB; the next largest 21 000).
pub const MAX_ACIS_FLAT_TOKENS: usize = 50_000_000;

/// Tokens all unfoldings of one ACIS stream together may produce: six
/// readers unfold a record's subtypes, each once per record, so a stream
/// of many records could repeat the unfold above until the caller's time
/// limit. Past it unfolding is cut as at [`MAX_ACIS_FLAT_TOKENS`] (noted
/// "ACIS subtype over the unfold limit"). Measured: an unfold at the
/// limit above takes 2.0 to 2.6 s, so this about 10 s. Real: 40.6 M (the
/// drawing above, four unfolds of its 10.2 M), next largest 1.3 M.
pub const MAX_ACIS_STREAM_TOKENS: usize = 200_000_000;

/// Triangles per ACIS face before refinement stops (the face is then
/// reported as "refined to the triangle limit"). A full sphere refined to
/// it takes about 0.15 s (128 000 triangles). It does not bound the work
/// before refinement: triangulating and flipping a face's boundary polygon
/// grows faster than the square of its points (a planar band of 16 384
/// points 0.9 s, 32 768 points 3.6 s, 65 536 points 27 s), and only the
/// edges' sampling (at most 4097 points an edge, its `MAX_SAMPLE_DEPTH`)
/// limits those points.
pub const MAX_TRIANGLES_PER_FACE: usize = 100_000;

/// Control points of an ACIS sum surface (a curve swept along another),
/// whose net is the product of the two curves' control points: every
/// other spline is bounded by the data actually in the file, this one by
/// its square (two curves of 50,000 points, 2.7 MB of SAB, asked for
/// 60 GB). Over it the surface is not read and its face is filled from
/// its boundary ("ACIS face filled from its boundary only"). A million
/// takes 32 MB. Real: 1,026 (a surface of revolution, 289).
pub const MAX_SURFACE_CONTROL_POINTS: usize = 1_000_000;

/// The per-drawing limits a conversion uses ([`crate::Options::limits`]);
/// the defaults are the constants above, tests use small ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub instances: usize,
    pub triangles: usize,
    pub line_points: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            instances: MAX_INSTANCES,
            triangles: MAX_TRIANGLES,
            line_points: MAX_LINE_POINTS,
        }
    }
}
