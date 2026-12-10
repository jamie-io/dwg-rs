// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! `DWG2GLTF_BUILD` for `--version`: " (<short commit>)", with "-dirty"
//! when any tracked file of the repository differs from it, staged or not
//! (every crate, `vendor/`, `Cargo.lock`, also files that do not go into
//! the binary; untracked files do not count), or empty where the sources
//! are not a git checkout of this repository (a source archive, a package)
//! or git is missing. Nothing the converter writes uses it.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    println!("cargo:rerun-if-changed=build.rs");
    let build = describe(&manifest).unwrap_or_default();
    println!("cargo:rustc-env=DWG2GLTF_BUILD={build}");
}

fn describe(manifest: &Path) -> Option<String> {
    // only this repository's own checkout (crates/dwg2gltf in it), not a
    // repository the sources were copied into
    let root = manifest.parent()?.parent()?;
    let top = PathBuf::from(git(manifest, &["rev-parse", "--show-toplevel"])?);
    if std::fs::canonicalize(&top).ok()? != std::fs::canonicalize(root).ok()? {
        return None;
    }
    // again when HEAD moves (a commit, a checkout), the index changes or
    // any tracked file does (for "-dirty")
    let mut watch = vec!["HEAD".to_string(), "index".into(), "packed-refs".into()];
    watch.extend(git(manifest, &["symbolic-ref", "-q", "HEAD"]));
    for name in watch {
        let path = PathBuf::from(git(manifest, &["rev-parse", "--git-path", &name])?);
        println!("cargo:rerun-if-changed={}", manifest.join(path).display());
    }
    for file in git(root, &["ls-files", "-z"])?.split('\0') {
        if !file.is_empty() {
            println!("cargo:rerun-if-changed={}", root.join(file).display());
        }
    }
    let commit = git(manifest, &["rev-parse", "--short=7", "HEAD"])?;
    let dirty = git(manifest, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|s| !s.is_empty());
    Some(format!(" ({commit}{})", if dirty { "-dirty" } else { "" }))
}
