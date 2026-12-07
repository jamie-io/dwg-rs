// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shapes from the BricsCAD test drawings (`tests/bricscad`) checked
//! against their right answers in `expected.json`, with the tolerances of
//! `tests/bricscad/measure.py`. All of them are measured by that script;
//! these are the files a fix was made for.

use std::path::{Path, PathBuf};

use dwg2gltf::Options;
use dwg2gltf::geom::{cross, dot};
use serde_json::Value;

mod common;
use common::{bounds, read_back, world_triangles};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/bricscad/dwg/v27")
}

/// Area (mm²), volume (mm³) and bounds (mm) of a converted file, in the
/// drawing's own units like measure.py (R14 has no INSUNITS: mm).
fn measure(file: &Path, version: &str) -> (f64, f64, ([f64; 3], [f64; 3])) {
    let out = std::env::temp_dir().join(format!(
        "dwg2gltf-bricscad-{}-{}.glb",
        std::process::id(),
        file.file_stem().unwrap().to_string_lossy()
    ));
    let options = Options {
        y_up: false,
        units: (version == "AC1014").then_some(4),
        ..Options::default()
    };
    let stats = dwg2gltf::convert(file, &out, &options).unwrap();
    assert!(
        stats.skipped.is_empty() && stats.repaired.is_empty(),
        "{}: {stats}",
        file.display()
    );
    let back = read_back(&out);
    let volume: f64 = world_triangles(&out)
        .iter()
        .map(|([a, b, c], _)| dot(*a, cross(*b, *c)) / 6.0)
        .sum();
    std::fs::remove_file(&out).unwrap();
    let (lo, hi) = bounds(&back.points);
    let mm = |p: [f64; 3]| p.map(|v| v * 1e3);
    (back.area * 1e6, volume * 1e9, (mm(lo), mm(hi)))
}

/// Every version of `shape` matches its right answer.
fn check(family: &str, shape: &str) {
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("expected.json")).unwrap())
            .unwrap();
    let mut seen = 0;
    for (file, entry) in expected.as_object().unwrap() {
        if entry["family"] != family || entry["shape"] != shape || entry["status"] != "ok" {
            continue;
        }
        seen += 1;
        let version = entry["version"].as_str().unwrap();
        let (area, volume, (lo, hi)) = measure(&root().join(file), version);
        let want_area = entry["area"].as_f64().unwrap();
        let want_volume = entry["volume"].as_f64().unwrap();
        let want: Vec<f64> = entry["bounds"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()))
            .collect();
        let diagonal = (0..3)
            .map(|k| (want[3 + k] - want[k]).powi(2))
            .sum::<f64>()
            .sqrt();
        let tol = 0.2 + 1e-4 * diagonal;
        let got: Vec<f64> = lo.iter().chain(&hi).copied().collect();
        assert!(
            got.iter().zip(&want).all(|(a, b)| (a - b).abs() <= tol),
            "{file}: bounds {got:?}, expected {want:?}"
        );
        assert!(
            (area - want_area).abs() <= 0.01 * want_area,
            "{file}: area {area:.1}, expected {want_area:.1}"
        );
        assert!(
            (volume - want_volume).abs() <= 0.01 * want_volume + 0.1 * want_area,
            "{file}: volume {volume:.1}, expected {want_volume:.1}"
        );
    }
    assert_eq!(seen, 7, "{shape}: one file per DWG version");
}

/// A sphere a cylinder runs through along x: its face has two holes and no
/// outer loop, one hole across the sphere's seam. Only a cap was left.
#[test]
fn trim_sphere_hole_seam() {
    check("trim", "trim_sphere_hole_seam");
}

/// A cylinder a smaller one runs through: the band's seam was cut open
/// inside a hole, which was lost; and in R14 and 2000 (old SAT) the hole's
/// spline edges were dropped.
#[test]
fn trim_cylinder_hole() {
    check("trim", "trim_cylinder_hole");
}

#[test]
fn trim_cylinder_hole_seam() {
    check("trim", "trim_cylinder_hole_seam");
}

/// A plain SURFACE (class AcDbSurface) keeps its ACIS data inside the
/// entity before R2013, with the fields of a PLANESURFACE; LibreDWG did not
/// decode the class, so the surface was skipped. BricsCAD's planar surface
/// in R2000, with its class renamed to SURFACE, must convert as before.
#[test]
fn plain_surface_r2000() {
    let file = "surface/surface_planar/surface_planar_AC1015.dwg";
    let dwg = std::fs::read(root().join(file)).unwrap();
    let renamed = rename_class(&dwg, "PLANESURFACE", "SURFACE", "AcDbSurface");
    let path = std::env::temp_dir().join(format!(
        "dwg2gltf-bricscad-{}-plain_surface_AC1015.dwg",
        std::process::id()
    ));
    std::fs::write(&path, renamed).unwrap();
    let out = path.with_extension("glb");
    let stats = dwg2gltf::convert(&path, &out, &Options::default()).unwrap();
    std::fs::remove_file(&out).unwrap();
    assert_eq!(stats.converted.get("SURFACE"), Some(&1), "{stats}");
    // the same shape as the PLANESURFACE (measure.py checks that one)
    let got = measure(&path, "AC1015");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(got, measure(&root().join(file), "AC1015"));
}

/// An R2000 drawing with the class whose DXF name is `from` renamed to
/// `dxf` / `cpp`. R2000 stores its classes uncompressed: the classes section
/// (section locator record 1) is rewritten in place and the space it no
/// longer needs left as zeros, which nothing reads (objects are found
/// through the object map).
fn rename_class(dwg: &[u8], from: &str, dxf: &str, cpp: &str) -> Vec<u8> {
    assert_eq!(&dwg[..6], b"AC1015");
    let u32_at = |d: &[u8], at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
    let records = u32_at(dwg, 0x15) as usize;
    let header_end = 0x19 + 9 * records;
    assert_eq!(
        crc(&dwg[..header_end]),
        u16::from_le_bytes([dwg[header_end], dwg[header_end + 1]])
    );
    let record = (0..records)
        .map(|i| 0x19 + 9 * i)
        .find(|&r| dwg[r] == 1)
        .unwrap();
    let (start, size) = (
        u32_at(dwg, record + 1) as usize,
        u32_at(dwg, record + 5) as usize,
    );
    let data_len = u32_at(dwg, start + 16) as usize;
    assert_eq!(data_len + 38, size);
    let data = &dwg[start + 20..start + 20 + data_len];
    let stored = &dwg[start + 20 + data_len..start + 22 + data_len];
    assert_eq!(
        crc(&dwg[start + 16..start + 20 + data_len]).to_le_bytes(),
        stored
    );

    // number, proxy flags, app, C++ and DXF name, was-a-proxy, item class
    // id; written back unchanged (`same`) and with the names replaced
    let mut r = Bits::read(data);
    let (mut same, mut renamed) = (Bits::default(), Bits::default());
    let mut found = false;
    while r.pos / 8 < data_len - 1 {
        let (number, flags) = (r.bs(), r.bs());
        let names = [r.tv(), r.tv(), r.tv()];
        let (zombie, id) = (r.bit(), r.bs());
        let mut new = names.clone();
        if names[2].strip_suffix(&[0]).unwrap_or(&names[2]) == from.as_bytes() {
            found = true;
            // keep the terminating 0 if the names have one
            let zero = names[2].last() == Some(&0);
            for (name, s) in new[1..].iter_mut().zip([cpp, dxf]) {
                *name = s.as_bytes().to_vec();
                name.extend(zero.then_some(0));
            }
        }
        for (w, names) in [(&mut same, &names), (&mut renamed, &new)] {
            w.put_bs(number);
            w.put_bs(flags);
            names.iter().for_each(|s| w.put_tv(s));
            w.put(zombie as u32, 1);
            w.put_bs(id);
        }
    }
    assert!(found, "no class {from}");
    assert_eq!(same.data, data, "the classes re-encode unchanged");
    let data = renamed.data;

    let mut section = dwg[start..start + 16].to_vec();
    section.extend((data.len() as u32).to_le_bytes());
    section.extend(&data);
    section.extend(crc(&section[16..]).to_le_bytes());
    section.extend(&dwg[start + size - 16..start + size]);
    assert!(section.len() <= size);
    let mut out = dwg.to_vec();
    out[record + 5..record + 9].copy_from_slice(&(section.len() as u32).to_le_bytes());
    section.resize(size, 0);
    out[start..start + size].copy_from_slice(&section);
    let header_crc = crc(&out[..header_end]);
    out[header_end..header_end + 2].copy_from_slice(&header_crc.to_le_bytes());
    out
}

/// DWG's CRC-16 (reflected polynomial 0xA001) with the seed 0xC0C1.
fn crc(data: &[u8]) -> u16 {
    data.iter().fold(0xC0C1, |crc, &b| {
        let mut x = (crc ^ b as u16) & 0xFF;
        for _ in 0..8 {
            x = if x & 1 != 0 {
                (x >> 1) ^ 0xA001
            } else {
                x >> 1
            };
        }
        (crc >> 8) ^ x
    })
}

/// DWG bit stream (most significant bit first): BS, TV (R2000) and bits.
#[derive(Default)]
struct Bits {
    data: Vec<u8>,
    pos: usize,
}

impl Bits {
    fn read(data: &[u8]) -> Bits {
        Bits {
            data: data.to_vec(),
            pos: 0,
        }
    }

    fn get(&mut self, n: usize) -> u32 {
        (0..n).fold(0, |v, _| {
            let bit = self.data[self.pos / 8] >> (7 - self.pos % 8) & 1;
            self.pos += 1;
            v << 1 | bit as u32
        })
    }

    fn bit(&mut self) -> u8 {
        self.get(1) as u8
    }

    fn bs(&mut self) -> u16 {
        match self.get(2) {
            0 => u16::from_le_bytes([self.get(8) as u8, self.get(8) as u8]),
            1 => self.get(8) as u16,
            2 => 0,
            _ => 256,
        }
    }

    fn tv(&mut self) -> Vec<u8> {
        let n = self.bs();
        (0..n).map(|_| self.get(8) as u8).collect()
    }

    fn put(&mut self, v: u32, n: usize) {
        for i in (0..n).rev() {
            if self.pos % 8 == 0 {
                self.data.push(0);
            }
            *self.data.last_mut().unwrap() |= ((v >> i & 1) as u8) << (7 - self.pos % 8);
            self.pos += 1;
        }
    }

    /// As LibreDWG and BricsCAD write it.
    fn put_bs(&mut self, v: u16) {
        match v {
            0 => self.put(2, 2),
            256 => self.put(3, 2),
            1..=255 => self.put(1 << 8 | v as u32, 10),
            _ => {
                self.put(0, 2);
                self.put(v as u32 & 0xFF, 8);
                self.put(v as u32 >> 8, 8);
            }
        }
    }

    fn put_tv(&mut self, s: &[u8]) {
        self.put_bs(s.len() as u16);
        s.iter().for_each(|&b| self.put(b as u32, 8));
    }
}
