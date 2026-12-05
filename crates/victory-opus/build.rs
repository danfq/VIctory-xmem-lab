//! Builds the reference libopus (float, no DNN features) as a static library
//! with `cc`, from the release tarball: fetched once into `OUT_DIR` with
//! `curl` and checked against its SHA-256 before `tar` unpacks the folders
//! the library is made of and their source lists. `VICTORY_LIBOPUS_SRC` names an unpacked
//! tree of the same release instead, for builds without network.
//!
//! The source lists come from the release's own `*_sources.mk`. On x86-64
//! the SIMD paths are built as libopus's configure would: a level the Rust
//! target already requires (`-C target-cpu=x86-64-v3` gives SSE4.1 and AVX2)
//! is presumed, so its code is called directly; a level it does not require
//! is compiled with its own flags and picked at runtime from CPUID.

use std::path::{Path, PathBuf};
use std::process::Command;

const VERSION: &str = "1.6.1";
/// From <https://downloads.xiph.org/releases/opus/SHA256SUMS.txt>.
const SHA256: &str = "6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1";
const PARTS: [&str; 7] = [
    "celt",
    "silk",
    "src",
    "include",
    "celt_sources.mk",
    "silk_sources.mk",
    "opus_sources.mk",
];

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|e| panic!("libopus: running {command:?}: {e}"));
    assert!(status.success(), "libopus: {command:?} failed: {status}");
}

fn sha256(file: &Path) -> Option<String> {
    let out = Command::new("sha256sum").arg(file).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| {
        text.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned()
    })
}

/// The unpacked release: `VICTORY_LIBOPUS_SRC`, or fetched into `out`.
fn sources(out: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("VICTORY_LIBOPUS_SRC") {
        let dir = PathBuf::from(dir);
        let version = std::fs::read_to_string(dir.join("package_version")).unwrap_or_default();
        assert!(
            version.contains(&format!("\"{VERSION}\"")),
            "libopus: VICTORY_LIBOPUS_SRC must be an unpacked opus-{VERSION}.tar.gz, not {}",
            dir.display()
        );
        return dir;
    }
    let dir = out.join(format!("opus-{VERSION}"));
    let done = dir.join(".unpacked");
    if done.exists() && PARTS.iter().all(|p| dir.join(p).exists()) {
        return dir;
    }
    let tarball = out.join(format!("opus-{VERSION}.tar.gz"));
    if sha256(&tarball).as_deref() != Some(SHA256) {
        let url = format!("https://downloads.xiph.org/releases/opus/opus-{VERSION}.tar.gz");
        let part = tarball.with_extension("part");
        run(Command::new("curl")
            .args(["-fL", "--retry", "3", "-sS", "-o"])
            .arg(&part)
            .arg(&url));
        let sum = sha256(&part);
        assert!(
            sum.as_deref() == Some(SHA256),
            "libopus: {url} is not the file expected (SHA-256 {sum:?}, expected {SHA256})"
        );
        std::fs::rename(&part, &tarball).expect("libopus: keeping the tarball");
    }
    let _ = std::fs::remove_dir_all(&dir);
    run(Command::new("tar")
        .arg("-xzf")
        .arg(&tarball)
        .arg("-C")
        .arg(out)
        .args(PARTS.map(|f| format!("opus-{VERSION}/{f}"))));
    std::fs::write(&done, "").expect("libopus: marking the tree unpacked");
    dir
}

/// The files of each list in a `*_sources.mk` (`NAME = a.c \` lines).
fn source_lists(dir: &Path, mk: &str) -> Vec<(String, Vec<String>)> {
    let text = std::fs::read_to_string(dir.join(mk))
        .unwrap_or_else(|e| panic!("libopus: reading {mk}: {e}"));
    text.replace("\\\n", " ")
        .lines()
        .filter_map(|line| {
            let (name, files) = line.split_once('=')?;
            Some((
                name.trim().to_owned(),
                files.split_whitespace().map(str::to_owned).collect(),
            ))
        })
        .collect()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=VICTORY_LIBOPUS_SRC");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let dir = sources(&out);
    let mut lists: Vec<_> = ["celt_sources.mk", "silk_sources.mk", "opus_sources.mk"]
        .iter()
        .flat_map(|mk| source_lists(&dir, mk))
        .collect();
    let mut take = |name: &str| -> Vec<PathBuf> {
        let i = lists
            .iter()
            .position(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("libopus: no {name} in the source lists"));
        lists.swap_remove(i).1.iter().map(|f| dir.join(f)).collect()
    };

    let mut build = cc::Build::new();
    build
        // The release's root too: `silk/x86` includes `celt/x86/x86cpu.h`.
        .includes(["", "include", "celt", "silk", "silk/float"].map(|d| dir.join(d)))
        .define("OPUS_BUILD", None)
        .define("USE_ALLOCA", None)
        .define("ENABLE_HARDENING", None)
        .warnings(false)
        .cargo_warnings(false);
    let compiler = build.get_compiler();
    // Plain MSVC takes SSE4.1 intrinsics as they are and AVX2 by `/arch`;
    // GCC, Clang and clang-cl want each feature named.
    let msvc = compiler.is_like_msvc() && !compiler.is_like_clang_cl();
    if !compiler.is_like_msvc() {
        build.define("HAVE_LRINTF", None).define("HAVE_LRINT", None);
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        build.define("HAVE_ALLOCA_H", None);
    }
    let mut files = Vec::new();
    for list in [
        "CELT_SOURCES",
        "SILK_SOURCES",
        "SILK_SOURCES_FLOAT",
        "OPUS_SOURCES",
        "OPUS_SOURCES_FLOAT",
    ] {
        files.extend(take(list));
    }
    // Levels picked at runtime: their files and flags.
    let mut detected = Vec::new();
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
        let features = std::env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
        let has = |f: &str| features.split(',').any(|x| x == f);
        // A level's lists, whether the target requires it, and its flags.
        // SSE and SSE2 are part of x86-64 itself.
        let levels: [(&str, &[&str], bool, &[&str]); 4] = [
            ("SSE", &["CELT_SOURCES_SSE"], true, &[]),
            ("SSE2", &["CELT_SOURCES_SSE2"], true, &[]),
            (
                "SSE4_1",
                &["CELT_SOURCES_SSE4_1", "SILK_SOURCES_SSE4_1"],
                has("sse4.1"),
                if msvc { &[] } else { &["-msse4.1"] },
            ),
            (
                "AVX2",
                &[
                    "CELT_SOURCES_AVX2",
                    "SILK_SOURCES_AVX2",
                    "SILK_SOURCES_FLOAT_AVX2",
                ],
                has("avx2") && has("fma"),
                if msvc {
                    &["/arch:AVX2"]
                } else {
                    &["-mavx", "-mfma", "-mavx2"]
                },
            ),
        ];
        build.define("CPU_INFO_BY_C", None);
        files.extend(take("CELT_SOURCES_X86_RTCD"));
        files.extend(take("SILK_SOURCES_X86_RTCD"));
        for (level, names, presumed, flags) in levels {
            build.define(&format!("OPUS_X86_MAY_HAVE_{level}"), None);
            let level_files = names.iter().flat_map(|&n| take(n));
            if presumed {
                build.define(&format!("OPUS_X86_PRESUME_{level}"), None);
                for flag in flags {
                    build.flag(flag);
                }
                files.extend(level_files);
            } else {
                detected.push((level_files.collect::<Vec<_>>(), flags));
            }
        }
        if !detected.is_empty() {
            build.define("OPUS_HAVE_RTCD", None);
        }
    }
    // A detected level's files get its flags; the rest of the library only
    // the target's, so it runs on any CPU the Rust code runs on.
    let mut objects = Vec::new();
    for (level_files, flags) in detected {
        let mut level = build.clone();
        level.files(level_files);
        for flag in flags {
            level.flag(flag);
        }
        objects.extend(level.compile_intermediates());
    }
    build.files(files).objects(objects).compile("opus");
}
