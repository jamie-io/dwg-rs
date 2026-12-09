// SPDX-FileCopyrightText: 2026 Jamie Jahn
// SPDX-License-Identifier: GPL-3.0-or-later

//! Input discovery and output naming for the command line tools.

use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Exit code when every file converted except some with nothing to convert.
pub const EXIT_EMPTY: u8 = 3;

pub fn has_ext(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Files as given, plus every file with one of `exts` below the directories
/// (recursively, sorted). Each comes with its directory relative to the
/// directory argument it was found in (empty for files given directly), so
/// outputs can mirror the input tree.
pub fn collect(inputs: &[PathBuf], exts: &[&str]) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut files = vec![];
    for p in inputs {
        if p.is_dir() {
            find(p, Path::new(""), exts, &mut files).map_err(|e| {
                io::Error::new(e.kind(), format!("cannot list {}: {e}", p.display()))
            })?;
        } else {
            files.push((p.clone(), PathBuf::new()));
        }
    }
    Ok(files)
}

fn find(
    dir: &Path,
    rel: &Path,
    exts: &[&str],
    out: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    entries.sort();
    for p in entries {
        if p.is_dir() {
            let sub = rel.join(p.file_name().unwrap_or_default());
            find(&p, &sub, exts, out)?;
        } else if has_ext(&p, exts) {
            out.push((p, rel.to_path_buf()));
        }
    }
    Ok(())
}

/// `src`'s name with extension `ext`, in `dir` or next to `src`.
pub fn output_path(src: &Path, dir: Option<&Path>, ext: &str) -> PathBuf {
    let dir = dir.map_or_else(
        || src.parent().map(Path::to_path_buf).unwrap_or_default(),
        Path::to_path_buf,
    );
    // not with_extension: "a.1.dwg" must become "a.1.glb"
    let mut name = src.file_stem().unwrap_or_default().to_os_string();
    if !ext.is_empty() {
        name.push(format!(".{ext}"));
    }
    dir.join(name)
}

/// A file name (without extension) for `name` that is valid on Windows too
/// and not yet in `taken`, compared ignoring case; adds it to `taken`.
pub fn unique_stem(name: &str, taken: &mut HashSet<String>) -> String {
    let mut stem: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows drops trailing dots and spaces and reserves device names
    stem.truncate(stem.trim_end_matches(['.', ' ']).len());
    let device = stem.split('.').next().unwrap_or("").to_ascii_uppercase();
    if stem.is_empty()
        || ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str())
        || (device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.as_bytes()[3].is_ascii_digit())
    {
        stem.push('_');
    }
    let mut unique = stem.clone();
    let mut n = 1;
    while !taken.insert(unique.to_lowercase()) {
        n += 1;
        unique = format!("{stem}~{n}");
    }
    unique
}

/// Write `data` to `dst` whole or not at all: into a temporary file in the
/// same folder, renamed to `dst` when complete. On an error (a full disk)
/// the temporary file is removed again, so only a process killed while
/// writing leaves one (`~dwg2gltf-<process>-<n>.tmp`; short, so that any
/// name `dst` can have works). An existing read-only `dst` is an error, as
/// writing it in place was: the system's own (opening it for writing).
pub fn write_atomic(dst: &Path, data: &[u8]) -> io::Result<()> {
    if std::fs::metadata(dst).is_ok_and(|m| m.is_file() && m.permissions().readonly()) {
        return Err(std::fs::OpenOptions::new()
            .write(true)
            .open(dst)
            .err()
            .unwrap_or_else(|| io::ErrorKind::PermissionDenied.into()));
    }
    let tmp = temporary(dst);
    std::fs::write(&tmp, data)
        .and_then(|()| retry(|| std::fs::rename(&tmp, dst), passing, std::thread::sleep))
        .inspect_err(|_| {
            let _ = remove_retrying(&tmp);
        })
}

/// `std::fs::remove_file`, tried again for about a second on Windows when
/// another program holds the file for a moment (see [`passing`]); a file
/// that is not there ends it at once.
pub fn remove_retrying(path: &Path) -> io::Result<()> {
    retry(|| std::fs::remove_file(path), passing, std::thread::sleep)
}

/// Whether `e` can be a file held open for a moment by another program:
/// on Windows a virus scanner or the indexer opening a file just written
/// makes renaming or removing it fail with "Access is denied" (5) or "used
/// by another process" (32). Elsewhere nothing is.
fn passing(e: &io::Error) -> bool {
    cfg!(windows) && (e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32))
}

/// `op`, tried again after an error `again` accepts, with waits growing
/// from 10 ms, at most [`TRIES`] times in about a second; the last error
/// when every try failed, any other error at once.
fn retry<T>(
    mut op: impl FnMut() -> io::Result<T>,
    again: impl Fn(&io::Error) -> bool,
    mut sleep: impl FnMut(std::time::Duration),
) -> io::Result<T> {
    let mut tries = 1;
    loop {
        match op() {
            Err(e) if tries < TRIES && again(&e) => {
                sleep(std::time::Duration::from_millis(10 << (tries - 1).min(4)));
                tries += 1;
            }
            r => return r,
        }
    }
}

/// How often [`retry`] tries: waits of 10, 20, 40, 80 and 5 × 160 ms.
const TRIES: u32 = 10;

/// A new temporary file name in `dst`'s folder, for [`write_atomic`].
fn temporary(dst: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        "~dwg2gltf-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    match dst.parent() {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

/// Whether [`write_atomic`] can write `dst` now, as far as a file can be
/// made in its folder (tried, and removed again): for an output written
/// at the end of a long run.
pub fn can_write(dst: &Path) -> io::Result<()> {
    let tmp = temporary(dst);
    std::fs::File::create(&tmp)?;
    std::fs::remove_file(&tmp)
}

/// Whether `a` and `b` name one existing file (also through another case on
/// Windows, or a link).
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Convert every input (directories searched for `in_exts`), printing each
/// result and its summary. `-o` is a file when it has one of `out_exts`,
/// else a directory; outputs get extension `ext`. A file that fails, or
/// panics, is reported and the next one converted. An output that would be
/// its own input (`.dwg` next to `.dwg`) fails without converting.
///
/// A summary that cannot be written to stdout fails its file: the output
/// it names is removed again, stderr says why, and the run stops there
/// (one more line says how many inputs were not converted).
///
/// Exit code: 0 all converted, 1 a file failed, 2 bad arguments,
/// [`EXIT_EMPTY`] when the only failures are errors `empty` accepts
/// (nothing to convert).
pub fn batch<S: Display, E: Display>(
    inputs: &[PathBuf],
    in_exts: &[&str],
    output: Option<&Path>,
    out_exts: &[&str],
    ext: &str,
    convert: impl Fn(&Path, &Path) -> Result<S, E>,
    empty: impl Fn(&E) -> bool,
) -> ExitCode {
    let done = |_: &Path, _: &Path, _: Outcome<&S, &E>| {};
    let remove = |dst: &Path, _: &S| {
        let what = if dst.is_file() && remove_retrying(dst).is_ok() {
            "removed"
        } else {
            "kept"
        };
        format!("{} {what}", dst.display())
    };
    batch_reported(
        inputs, in_exts, output, out_exts, ext, convert, empty, remove, done,
    )
}

/// How an input of [`batch_reported`] ended.
pub enum Outcome<S, E> {
    /// Converted, and its summary written to stdout.
    Converted(S),
    /// The conversion's error (nothing to convert included).
    Error(E),
    /// Failed outside the conversion (the output is the input or was
    /// already written, a folder cannot be created, an internal error, the
    /// summary cannot be written): the message after `FAILED <input>: `.
    Failed(String),
}

/// [`batch`], handing each input's input path, output path and outcome
/// to `done` once it has ended (not the inputs after a stop). `remove`
/// removes what `convert` wrote for an input whose summary cannot be
/// written, and says what it did for the `FAILED` line (`<output>
/// removed`).
#[allow(clippy::too_many_arguments)]
pub fn batch_reported<S: Display, E: Display>(
    inputs: &[PathBuf],
    in_exts: &[&str],
    output: Option<&Path>,
    out_exts: &[&str],
    ext: &str,
    convert: impl Fn(&Path, &Path) -> Result<S, E>,
    empty: impl Fn(&E) -> bool,
    remove: impl Fn(&Path, &S) -> String,
    mut done: impl FnMut(&Path, &Path, Outcome<&S, &E>),
) -> ExitCode {
    let files = match collect(inputs, in_exts) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            eprintln!("error: no input files found");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let single_file_out = output.is_some_and(|o| has_ext(o, out_exts));
    if single_file_out && files.len() > 1 {
        eprintln!("error: -o names a file but several inputs were given; pass a directory");
        return ExitCode::from(2);
    }
    if let (Some(out), false) = (output, single_file_out) {
        if let Err(e) = std::fs::create_dir_all(out) {
            eprintln!("error: cannot create {}: {e}", out.display());
            return ExitCode::from(2);
        }
    }
    let mut failures = 0;
    let mut empties = 0;
    // which input each output was written for: two inputs must never share one
    let mut written: HashMap<PathBuf, &Path> = HashMap::new();
    for (k, (src, rel)) in files.iter().enumerate() {
        let dst = match output {
            Some(out) if single_file_out => out.to_path_buf(),
            Some(out) => output_path(src, Some(&out.join(rel)), ext),
            None => output_path(src, None, ext),
        };
        let mut fail = |msg: String| {
            failures += 1;
            eprintln!("FAILED {}: {msg}", src.display());
            done(src, &dst, Outcome::Failed(msg));
        };
        if let Some(first) = written.get(&dst) {
            fail(format!(
                "{} was already written for {}; rename one of them",
                dst.display(),
                first.display()
            ));
            continue;
        }
        written.insert(dst.clone(), src);
        // a .dwg output next to its .dwg input (--format dwg without -o)
        if same_file(src, &dst) {
            fail(format!(
                "the output {} is the input; pass -o",
                dst.display()
            ));
            continue;
        }
        if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = std::fs::create_dir_all(parent) {
                fail(format!("cannot create {}: {e}", parent.display()));
                continue;
            }
        }
        // a bug (or a limit that is missing) must not end the whole run
        match catch_unwind(AssertUnwindSafe(|| convert(src, &dst))) {
            Ok(Ok(stats)) => {
                let summary = format!(
                    "{} -> {}\n  {}\n",
                    src.display(),
                    dst.display(),
                    stats.to_string().replace('\n', "\n  ")
                );
                // a caller that cannot see the summary cannot tell the
                // output from a stale one: it fails, and what was written
                // for it is removed again
                let mut out = io::stdout().lock();
                if let Err(e) = out.write_all(summary.as_bytes()).and_then(|()| out.flush()) {
                    failures += 1;
                    let msg = format!(
                        "cannot write the summary to stdout: {e}; {}",
                        remove(&dst, &stats)
                    );
                    let _ = writeln!(io::stderr(), "FAILED {}: {msg}", src.display());
                    done(src, &dst, Outcome::Failed(msg));
                    // nor would any after it: stop rather than convert and
                    // remove each
                    let _ = writeln!(
                        io::stderr(),
                        "error: stdout cannot be written; {} inputs not converted",
                        files.len() - k - 1
                    );
                    break;
                }
                done(src, &dst, Outcome::Converted(&stats));
            }
            Ok(Err(e)) => {
                if empty(&e) {
                    empties += 1;
                } else {
                    failures += 1;
                }
                eprintln!(
                    "FAILED {}: {}",
                    src.display(),
                    e.to_string().replace('\n', "\n  ")
                );
                done(src, &dst, Outcome::Error(&e));
            }
            Err(panic) => {
                failures += 1;
                let msg = panic
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                eprintln!("FAILED {}: internal error: {msg}", src.display());
                done(src, &dst, Outcome::Failed(format!("internal error: {msg}")));
            }
        }
    }
    if failures > 0 {
        ExitCode::FAILURE
    } else if empties > 0 {
        ExitCode::from(EXIT_EMPTY)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_tries_again_only_what_passes() {
        let busy = || io::Error::from(io::ErrorKind::PermissionDenied);
        let again = |e: &io::Error| e.kind() == io::ErrorKind::PermissionDenied;
        let mut waits = vec![];
        // fails twice, then works
        let mut n = 0;
        let r = retry(
            || {
                n += 1;
                if n < 3 { Err(busy()) } else { Ok(n) }
            },
            again,
            |d| waits.push(d.as_millis()),
        );
        assert_eq!(r.unwrap(), 3);
        assert_eq!(waits, [10, 20]);
        // always fails: the last error, after TRIES tries in about a second
        let (mut n, mut waits) = (0, vec![]);
        let r: io::Result<()> = retry(
            || {
                n += 1;
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("try {n}"),
                ))
            },
            again,
            |d| waits.push(d.as_millis()),
        );
        assert_eq!(r.unwrap_err().to_string(), format!("try {TRIES}"));
        assert_eq!(n, TRIES);
        assert_eq!(waits.iter().sum::<u128>(), 950);
        // another error: no second try
        let (mut n, mut waits) = (0, vec![]);
        let r: io::Result<()> = retry(
            || {
                n += 1;
                Err(io::Error::from(io::ErrorKind::NotFound))
            },
            again,
            |d| waits.push(d),
        );
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!((n, waits.len()), (1, 0));
    }

    #[test]
    fn only_windows_errors_pass() {
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        let in_use = io::Error::from_raw_os_error(32);
        assert_eq!(passing(&denied), cfg!(windows));
        assert_eq!(passing(&in_use), cfg!(windows));
        assert!(!passing(&io::Error::from(io::ErrorKind::NotFound)));
    }

    #[test]
    fn output_names() {
        assert_eq!(
            output_path(Path::new("d/a.1.dwg"), None, "glb"),
            Path::new("d/a.1.glb")
        );
        assert_eq!(
            output_path(Path::new("d/chair.glb"), Some(Path::new("out")), "dwg"),
            Path::new("out/chair.dwg")
        );
        // a directory per input (--seriesdwg)
        assert_eq!(
            output_path(Path::new("d/a.1.dwg"), None, ""),
            Path::new("d/a.1")
        );
    }

    #[test]
    fn block_file_names() {
        let mut taken = HashSet::new();
        let mut stem = |name| unique_stem(name, &mut taken);
        assert_eq!(stem("Chair A"), "Chair A");
        assert_eq!(stem("chair a"), "chair a~2");
        assert_eq!(stem("CHAIR A"), "CHAIR A~3");
        assert_eq!(stem("a/b:c*?"), "a_b_c__");
        assert_eq!(stem("end. "), "end");
        assert_eq!(stem("con"), "con_");
        assert_eq!(stem("Lpt1.x"), "Lpt1.x_");
        assert_eq!(stem("COMPANY"), "COMPANY");
        assert_eq!(stem(""), "_");
        // equal once made safe: numbered in the order they come
        assert_eq!(stem("A/B"), "A_B");
        assert_eq!(stem("A_B"), "A_B~2");
    }

    #[test]
    fn batch_mirrors_tree_and_refuses_collisions() {
        let root = std::env::temp_dir().join(format!("dwg2gltf-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for f in ["in/a/model.gltf", "in/b/model.gltf", "in/b/model.stl"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"").unwrap();
        }
        let converted = std::cell::RefCell::new(vec![]);
        batch(
            &[root.join("in")],
            &["gltf", "stl"],
            Some(&root.join("out")),
            &["dwg"],
            "dwg",
            |src, dst| {
                std::fs::write(dst, b"x").unwrap();
                converted.borrow_mut().push(src.to_path_buf());
                Ok::<_, String>("ok")
            },
            |_| false,
        );
        assert!(root.join("out/a/model.dwg").exists());
        assert!(root.join("out/b/model.dwg").exists());
        // b/model.stl would overwrite b/model.dwg: refused, not converted
        assert_eq!(converted.borrow().len(), 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// One input per name in `names` (in a fresh directory), run through
    /// `batch` with `convert`; the exit code and the inputs attempted.
    fn run_batch(
        tag: &str,
        names: &[&str],
        convert: impl Fn(&str) -> Result<&'static str, String>,
    ) -> (String, Vec<String>) {
        let root = std::env::temp_dir().join(format!("dwg2gltf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for n in names {
            std::fs::write(root.join(format!("{n}.dwg")), b"").unwrap();
        }
        let tried = std::cell::RefCell::new(vec![]);
        let code = batch(
            std::slice::from_ref(&root),
            &["dwg"],
            Some(&root.join("out")),
            &[],
            "glb",
            |src, _| {
                let stem = src.file_stem().unwrap().to_string_lossy().into_owned();
                tried.borrow_mut().push(stem.clone());
                convert(&stem)
            },
            |e| e == "empty",
        );
        std::fs::remove_dir_all(&root).unwrap();
        (format!("{code:?}"), tried.into_inner())
    }

    #[test]
    fn batch_survives_a_panicking_file() {
        let (code, tried) = run_batch("panic", &["a", "b", "c"], |stem| {
            if stem == "b" {
                panic!("boom in {stem}");
            }
            Ok("ok")
        });
        assert_eq!(tried, ["a", "b", "c"]);
        assert_eq!(code, format!("{:?}", ExitCode::FAILURE));
    }

    #[test]
    fn batch_never_writes_over_its_input() {
        let root = std::env::temp_dir().join(format!("dwg2gltf-self-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("part.dwg");
        std::fs::write(&src, b"drawing").unwrap();
        let converted = std::cell::Cell::new(false);
        let code = batch(
            std::slice::from_ref(&src),
            &["dwg"],
            None,
            &["dwg"],
            "dwg",
            |_, dst| {
                converted.set(true);
                std::fs::write(dst, b"x").unwrap();
                Ok::<_, String>("ok")
            },
            |_| false,
        );
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::FAILURE));
        assert!(!converted.get());
        assert_eq!(std::fs::read(&src).unwrap(), b"drawing");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn batch_reports_how_each_input_ended() {
        let root = std::env::temp_dir().join(format!("dwg2gltf-done-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for n in ["a", "b", "c"] {
            std::fs::write(root.join(format!("{n}.dwg")), b"").unwrap();
        }
        let mut ended = vec![];
        batch_reported(
            std::slice::from_ref(&root),
            &["dwg"],
            Some(&root.join("out")),
            &[],
            "glb",
            |src, _| match src.file_stem().unwrap().to_str().unwrap() {
                "a" => Ok("ok"),
                "b" => Err("broken".to_string()),
                _ => panic!("boom"),
            },
            |_| false,
            |_, _| String::new(),
            |src, dst, outcome| {
                let what = match outcome {
                    Outcome::Converted(s) => format!("converted {s}"),
                    Outcome::Error(e) => format!("error {e}"),
                    Outcome::Failed(m) => format!("failed {m}"),
                };
                let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
                ended.push(format!("{} {} {what}", name(src), name(dst)));
            },
        );
        assert_eq!(
            ended,
            [
                "a.dwg a.glb converted ok",
                "b.dwg b.glb error broken",
                "c.dwg c.glb failed internal error: boom"
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn batch_exit_codes() {
        let ok = format!("{:?}", ExitCode::SUCCESS);
        let empty = format!("{:?}", ExitCode::from(EXIT_EMPTY));
        let failed = format!("{:?}", ExitCode::FAILURE);
        assert_eq!(run_batch("ok", &["a"], |_| Ok("ok")).0, ok);
        let only_empty = |s: &str| match s {
            "a" => Err("empty".to_string()),
            _ => Ok("ok"),
        };
        assert_eq!(run_batch("empty", &["a", "b"], only_empty).0, empty);
        // a real failure wins over an empty file
        let both = |s: &str| match s {
            "a" => Err("empty".to_string()),
            _ => Err("broken".to_string()),
        };
        assert_eq!(run_batch("both", &["a", "b"], both).0, failed);
    }
}
