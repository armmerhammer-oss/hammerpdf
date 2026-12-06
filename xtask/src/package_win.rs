//! `cargo xtask package-win`: build release Windows x64 + 32-bit TWAIN binaries and assemble
//! the standalone portable bundle in `dist/HammerPDF-win-x64/`.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::gates;

const X64_TARGET: &str = "x86_64-pc-windows-msvc";
const X86_TARGET: &str = "i686-pc-windows-msvc";
const DEFAULT_BUNDLE_REL: &str = "dist/HammerPDF-win-x64";
const DEFAULT_RELEASE_JOBS: usize = 2;

const PE_MACHINE_AMD64: u16 = 0x8664;
const PE_MACHINE_I386: u16 = 0x014C;
const PE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const PE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;

const REQUIRED_THAI_MODEL_FILES: &[&str] = &[
    "paddle-text-detection.onnx",
    "paddle-thai-recognition.onnx",
    "paddle-thai-dict.txt",
    "ATTRIBUTION.txt",
    "paddle-text-detection.onnx.LICENCE.txt",
    "paddle-thai-recognition.onnx.LICENCE.txt",
    "paddle-thai-dict.txt.LICENCE.txt",
];

const ROOT_COMPLIANCE_FILES: &[(&str, &str)] = &[
    ("LICENSE-MIT", "LICENSE-MIT"),
    ("LICENSE-APACHE", "LICENSE-APACHE"),
    ("NOTICE", "NOTICE"),
    ("ATTRIBUTION.toml", "ATTRIBUTION.toml"),
    ("ATTRIBUTION.md", "ATTRIBUTION.md"),
    ("README.md", "README.md"),
    ("assets/app-icon/LICENSE-document.txt", "LICENSE-document.txt"),
];

const FORBIDDEN_BUNDLE_TERMS: &[&str] = &["hippocraft", "artcraft"];

const PORTABLE_MARKER_TEXT: &str = "\
HammerPDF portable mode

While this file sits next to HammerPDF.exe, HammerPDF keeps its settings, log files,
crash-recovery autosaves, OCR user dictionary, and new digital IDs in the PdfCraftData
folder beside it, and writes nothing to %APPDATA% or %LOCALAPPDATA%.

Copy the entire HammerPDF-win-x64 folder to move HammerPDF with your portable settings,
offline Thai/English OCR models, OFL Thai fonts, and 32-bit TWAIN scanner helper.
Delete this file if you want HammerPDF to use the standard per-user %APPDATA% folders.
";

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    help: bool,
    skip_build: bool,
    out_dir: Option<PathBuf>,
    jobs: Option<usize>,
}

/// Parsed PE machine and subsystem header values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeHeader {
    pub machine: u16,
    pub subsystem: u16,
}

/// Inputs and destination required to assemble a portable Windows x64 bundle.
#[derive(Debug, Clone)]
pub struct BundleSpec {
    pub root: PathBuf,
    pub hammerpdf_exe: PathBuf,
    pub cli_exe: PathBuf,
    pub twain32_exe: PathBuf,
    pub thai_models_dir: PathBuf,
    pub ocrs_models_dir: Option<PathBuf>,
    pub fonts_dir: PathBuf,
    pub out_dir: PathBuf,
}

/// Summary of the assembled portable Windows x64 bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleSummary {
    pub out_dir: PathBuf,
    pub files: Vec<String>,
    pub copied_ocrs_models: usize,
}

/// `cargo xtask package-win [--skip-build] [--out DIR] [--jobs N]`.
pub fn run(args: &[String]) -> Result<()> {
    let opts = parse_args(args)?;
    if opts.help {
        println!("Usage: cargo xtask package-win [--skip-build] [--out DIR] [--jobs N]");
        return Ok(());
    }

    let root = gates::root();
    let (fonts_dir_abs, fonts_dir_env) = resolve_fonts_dir(&root, std::env::var_os("CRAFT_FONTS_DIR").as_deref())?;
    let i18n_dir_env = resolve_i18n_dir(&root, std::env::var_os("CRAFT_I18N_DIR").as_deref());
    let jobs = resolve_jobs(opts.jobs, std::env::var_os("CARGO_BUILD_JOBS").as_deref());

    if !opts.skip_build {
        build_x64_release(&root, &fonts_dir_env, i18n_dir_env.as_deref(), jobs)?;
        build_twain32_release(&root, jobs)?;
    }

    let x64_release = workspace_target_dir(&root).join(X64_TARGET).join("release");
    let twain32_release = twain32_target_dir(&root).join(X86_TARGET).join("release");
    let hammerpdf_exe = x64_release.join("HammerPDF.exe");
    let cli_exe = x64_release.join("hammerpdf-cli.exe");
    let twain32_exe = twain32_release.join("hammerpdf-twain32.exe");

    verify_pe_binary(&hammerpdf_exe, PE_MACHINE_AMD64, PE_SUBSYSTEM_WINDOWS_GUI)?;
    verify_pe_binary(&cli_exe, PE_MACHINE_AMD64, PE_SUBSYSTEM_WINDOWS_CUI)?;
    verify_pe_binary(&twain32_exe, PE_MACHINE_I386, PE_SUBSYSTEM_WINDOWS_CUI)?;

    let out_dir = match opts.out_dir {
        Some(dir) if dir.is_absolute() => dir,
        Some(dir) => root.join(dir),
        None => root.join(DEFAULT_BUNDLE_REL),
    };
    let ocrs_dir = root.join("assets/models");
    let spec = BundleSpec {
        root: root.clone(),
        hammerpdf_exe,
        cli_exe,
        twain32_exe,
        thai_models_dir: root.join("models"),
        ocrs_models_dir: ocrs_dir.is_dir().then_some(ocrs_dir),
        fonts_dir: fonts_dir_abs,
        out_dir,
    };

    let summary = assemble_bundle(&spec)?;
    println!(
        "package-win: assembled {} ({} files, ocrs extra files: {})",
        summary.out_dir.display(),
        summary.files.len(),
        summary.copied_ocrs_models
    );
    Ok(())
}

fn parse_args(args: &[String]) -> Result<Options> {
    let mut opts = Options::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => opts.help = true,
            "--skip-build" => opts.skip_build = true,
            "--out" => {
                let Some(val) = it.next() else {
                    bail!("--out requires a directory path");
                };
                opts.out_dir = Some(PathBuf::from(val));
            }
            "--jobs" | "-j" => {
                let Some(val) = it.next() else {
                    bail!("--jobs requires a positive integer");
                };
                let parsed: usize = val.parse().with_context(|| format!("invalid --jobs value `{val}`"))?;
                if parsed == 0 {
                    bail!("--jobs must be at least 1");
                }
                opts.jobs = Some(parsed);
            }
            other => bail!("unknown argument `{other}` (expected --skip-build, --out DIR, --jobs N, or --help)"),
        }
    }
    Ok(opts)
}

fn resolve_jobs(cli_jobs: Option<usize>, env_jobs: Option<&OsStr>) -> Option<usize> {
    if let Some(j) = cli_jobs {
        return Some(j);
    }
    if env_jobs.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    Some(DEFAULT_RELEASE_JOBS)
}

fn workspace_target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if p.is_absolute() { p } else { root.join(p) }
        }
        None => root.join("target"),
    }
}

fn twain32_target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if p.is_absolute() { p } else { root.join(p) }
        }
        None => root.join("tools/hammerpdf-twain32/target"),
    }
}

fn resolve_input_path(root: &Path, raw: &OsStr) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { root.join(p) }
}

fn resolve_font_manifest_root(dir: &Path) -> Option<PathBuf> {
    if dir.join("manifest.txt").is_file() {
        Some(dir.to_path_buf())
    } else if dir.join("fonts/manifest.txt").is_file() {
        Some(dir.join("fonts"))
    } else {
        None
    }
}

fn resolve_fonts_dir(root: &Path, env_val: Option<&OsStr>) -> Result<(PathBuf, String)> {
    if let Some(raw) = env_val.filter(|v| !v.is_empty()) {
        let candidate = resolve_input_path(root, raw);
        if let Some(font_root) = resolve_font_manifest_root(&candidate) {
            return Ok((font_root, Path::new(raw).to_string_lossy().into_owned()));
        }
    }
    let repo_fonts = root.join("fonts");
    if let Some(font_root) = resolve_font_manifest_root(&repo_fonts) {
        return Ok((font_root, "fonts".to_owned()));
    }
    bail!("Thai fonts directory `fonts/` with `manifest.txt` was not found")
}

fn resolve_i18n_dir(root: &Path, env_val: Option<&OsStr>) -> Option<String> {
    if let Some(raw) = env_val.filter(|v| !v.is_empty()) {
        let candidate = resolve_input_path(root, raw);
        if candidate.join("locales").is_dir() {
            return Some(Path::new(raw).to_string_lossy().into_owned());
        }
    }
    let sibling = root.join("../craft-i18n");
    if sibling.join("locales").is_dir() { Some("../craft-i18n".to_owned()) } else { None }
}

fn cargo_bin() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn build_x64_release(root: &Path, fonts_dir_env: &str, i18n_dir_env: Option<&str>, jobs: Option<usize>) -> Result<()> {
    let mut cmd = Command::new(cargo_bin());
    cmd.current_dir(root)
        .args(["build", "--release", "--locked", "-p", "pdfcraft", "-p", "pdfcraft-cli", "--target", X64_TARGET])
        .env("CRAFT_FONTS_DIR", fonts_dir_env)
        .env("PDFCRAFT_BUILD_CHANNEL", "stable");

    if let Some(j) = jobs {
        cmd.args(["--jobs", &j.to_string()]);
    }
    if cfg!(windows) {
        cmd.env("PDFCRAFT_REQUIRE_WINRES", "1");
    }
    if let Some(i18n) = i18n_dir_env {
        cmd.env("CRAFT_I18N_DIR", i18n);
    } else {
        eprintln!("package-win: warning: ../craft-i18n not found; building without embedded UI translations");
    }

    let rustflags_var = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS";
    if std::env::var_os(rustflags_var).is_none() {
        cmd.env(rustflags_var, "-C target-feature=+crt-static");
    }

    run_checked(cmd, "cargo build --release --locked -p pdfcraft -p pdfcraft-cli --target x86_64-pc-windows-msvc")
}

fn build_twain32_release(root: &Path, jobs: Option<usize>) -> Result<()> {
    let mut cmd = Command::new(cargo_bin());
    cmd.current_dir(root).args(["build", "--release", "--locked", "--manifest-path", "tools/hammerpdf-twain32/Cargo.toml", "--target", X86_TARGET]);

    if let Some(j) = jobs {
        cmd.args(["--jobs", &j.to_string()]);
    }
    let rustflags_var = "CARGO_TARGET_I686_PC_WINDOWS_MSVC_RUSTFLAGS";
    if std::env::var_os(rustflags_var).is_none() {
        cmd.env(rustflags_var, "-C target-feature=+crt-static");
    }

    run_checked(cmd, "cargo build --release --locked --manifest-path tools/hammerpdf-twain32/Cargo.toml --target i686-pc-windows-msvc")
}

fn run_checked(mut cmd: Command, label: &str) -> Result<()> {
    eprintln!("$ {label}");
    let status = cmd.status().with_context(|| format!("{label}: failed to start"))?;
    if !status.success() {
        bail!("{label}: exited with {status}");
    }
    Ok(())
}

/// Parses the COFF machine and Windows optional-header subsystem from a PE executable.
pub fn parse_pe_header(bytes: &[u8]) -> Result<PeHeader> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        bail!("not a valid MZ/PE executable");
    }
    let pe_offset = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    let header_end = pe_offset.checked_add(0x5E).context("PE header offset overflow")?;
    if header_end > bytes.len() {
        bail!("truncated PE header");
    }
    if &bytes[pe_offset..pe_offset + 4] != b"PE\0\0" {
        bail!("missing PE signature");
    }
    let machine = u16::from_le_bytes([bytes[pe_offset + 4], bytes[pe_offset + 5]]);
    let subsystem = u16::from_le_bytes([bytes[pe_offset + 0x5C], bytes[pe_offset + 0x5D]]);
    Ok(PeHeader { machine, subsystem })
}

fn verify_pe_binary(path: &Path, expected_machine: u16, expected_subsystem: u16) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("reading executable {}", path.display()))?;
    let header = parse_pe_header(&bytes).with_context(|| format!("inspecting PE header of {}", path.display()))?;
    if header.machine != expected_machine {
        bail!("{} has COFF machine 0x{:04X}, expected 0x{:04X}", path.display(), header.machine, expected_machine);
    }
    if header.subsystem != expected_subsystem {
        bail!("{} has PE subsystem {}, expected {}", path.display(), header.subsystem, expected_subsystem);
    }
    Ok(())
}

/// Assemble and verify the standalone portable bundle described by `spec`.
pub fn assemble_bundle(spec: &BundleSpec) -> Result<BundleSummary> {
    ensure_nonempty_file(&spec.hammerpdf_exe, "HammerPDF.exe")?;
    ensure_nonempty_file(&spec.cli_exe, "hammerpdf-cli.exe")?;
    ensure_nonempty_file(&spec.twain32_exe, "hammerpdf-twain32.exe")?;
    validate_thai_models(&spec.thai_models_dir)?;
    let fonts_src = resolve_font_manifest_root(&spec.fonts_dir).unwrap_or_else(|| spec.fonts_dir.clone());
    let font_entries = validate_fonts_dir(&fonts_src)?;
    for (src_rel, _) in ROOT_COMPLIANCE_FILES {
        ensure_nonempty_file(&spec.root.join(src_rel), src_rel)?;
    }

    if spec.out_dir.exists() {
        fs::remove_dir_all(&spec.out_dir).with_context(|| format!("cleaning previous bundle directory {}", spec.out_dir.display()))?;
    }
    fs::create_dir_all(&spec.out_dir).with_context(|| format!("creating bundle directory {}", spec.out_dir.display()))?;

    copy_file_into(&spec.hammerpdf_exe, &spec.out_dir.join("HammerPDF.exe"))?;
    copy_file_into(&spec.cli_exe, &spec.out_dir.join("hammerpdf-cli.exe"))?;
    copy_file_into(&spec.twain32_exe, &spec.out_dir.join("hammerpdf-twain32.exe"))?;

    let dest_models = spec.out_dir.join("models");
    let copied_ocrs_models = copy_models(&spec.thai_models_dir, spec.ocrs_models_dir.as_deref(), &dest_models)?;

    let dest_fonts = spec.out_dir.join("fonts");
    copy_fonts(&fonts_src, &dest_fonts, &font_entries)?;

    for (src_rel, dest_name) in ROOT_COMPLIANCE_FILES {
        copy_file_into(&spec.root.join(src_rel), &spec.out_dir.join(dest_name))?;
    }
    fs::write(spec.out_dir.join("portable.txt"), PORTABLE_MARKER_TEXT).context("writing portable.txt")?;

    let files = verify_bundle_layout(&spec.out_dir)?;
    Ok(BundleSummary { out_dir: spec.out_dir.clone(), files, copied_ocrs_models })
}

fn ensure_nonempty_file(path: &Path, label: &str) -> Result<()> {
    let meta = fs::metadata(path).with_context(|| format!("missing required file `{label}` at {}", path.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        bail!("required file `{label}` at {} is empty or not a regular file", path.display());
    }
    Ok(())
}

fn copy_file_into(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst).with_context(|| format!("copying {} -> {}", src.display(), dst.display()))?;
    Ok(())
}

fn validate_thai_models(models_dir: &Path) -> Result<()> {
    if !models_dir.is_dir() {
        bail!("Thai OCR models directory missing at {} (run `cargo xtask models-thai`)", models_dir.display());
    }
    for name in REQUIRED_THAI_MODEL_FILES {
        let path = models_dir.join(name);
        if !path.is_file() {
            bail!("missing Thai OCR model asset {} (run `cargo xtask models-thai`)", path.display());
        }
        let len = fs::metadata(&path)?.len();
        if len == 0 {
            bail!("Thai OCR model asset {} is empty", path.display());
        }
    }
    Ok(())
}

fn is_safe_single_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', ':']) && name != "." && name != ".."
}

fn validate_fonts_dir(fonts_dir: &Path) -> Result<Vec<String>> {
    let manifest_path = fonts_dir.join("manifest.txt");
    let manifest = fs::read_to_string(&manifest_path).with_context(|| format!("reading {}", manifest_path.display()))?;
    let mut files = BTreeSet::new();
    files.insert("manifest.txt".to_owned());

    for (line_no, raw) in manifest.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('|').map(str::trim).collect();
        if cols.len() < 6 {
            bail!("{}:{}: malformed font manifest row", manifest_path.display(), line_no + 1);
        }
        let font_file = cols[2];
        let licence_file = cols[5];
        if !is_safe_single_name(font_file) || !is_safe_single_name(licence_file) {
            bail!("{}:{}: unsafe font or notice filename", manifest_path.display(), line_no + 1);
        }
        ensure_nonempty_file(&fonts_dir.join(font_file), font_file)?;
        ensure_nonempty_file(&fonts_dir.join(licence_file), licence_file)?;
        files.insert(font_file.to_owned());
        files.insert(licence_file.to_owned());
    }
    if files.len() <= 1 {
        bail!("{} declared no font entries", manifest_path.display());
    }
    Ok(files.into_iter().collect())
}

fn copy_models(thai_models_dir: &Path, ocrs_models_dir: Option<&Path>, dest_models: &Path) -> Result<usize> {
    fs::create_dir_all(dest_models)?;
    let mut copied_names = BTreeSet::new();
    for entry in fs::read_dir(thai_models_dir).with_context(|| format!("reading {}", thai_models_dir.display()))? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().is_some_and(|e| e == "part") {
            continue;
        }
        let Some(name_str) = path.file_name().and_then(OsStr::to_str) else { continue };
        if name_str.starts_with('.') {
            continue;
        }
        copied_names.insert(name_str.to_owned());
        copy_file_into(&path, &dest_models.join(name_str))?;
    }

    let Some(ocrs_dir) = ocrs_models_dir.filter(|d| d.is_dir()) else {
        return Ok(0);
    };
    let mut extra = 0usize;
    for entry in fs::read_dir(ocrs_dir).with_context(|| format!("reading {}", ocrs_dir.display()))? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let Some(name_str) = path.file_name().and_then(OsStr::to_str) else { continue };
        if name_str.starts_with('.') {
            continue;
        }
        let should_copy = name_str.ends_with(".onnx") || name_str.ends_with(".rten") || name_str.ends_with(".LICENCE.txt");
        if should_copy {
            if !copied_names.insert(name_str.to_owned()) {
                bail!("model filename collision between Thai and ocrs model directories: `{name_str}`");
            }
            copy_file_into(&path, &dest_models.join(name_str))?;
            extra += 1;
        }
    }

    let ocrs_attr = ocrs_dir.join("ATTRIBUTION.txt");
    if ocrs_attr.is_file() {
        let thai_attr_path = dest_models.join("ATTRIBUTION.txt");
        let mut combined = fs::read_to_string(&thai_attr_path).unwrap_or_default();
        let ocrs_text = fs::read_to_string(&ocrs_attr).with_context(|| format!("reading {}", ocrs_attr.display()))?;
        if !ocrs_text.trim().is_empty() && !combined.contains(ocrs_text.trim()) {
            if !combined.ends_with('\n') && !combined.is_empty() {
                combined.push('\n');
            }
            combined.push('\n');
            combined.push_str(&ocrs_text);
            fs::write(&thai_attr_path, combined).context("updating models/ATTRIBUTION.txt")?;
        }
    }
    Ok(extra)
}

fn copy_fonts(fonts_dir: &Path, dest_fonts: &Path, files: &[String]) -> Result<()> {
    fs::create_dir_all(dest_fonts)?;
    for name in files {
        copy_file_into(&fonts_dir.join(name), &dest_fonts.join(name))?;
    }
    Ok(())
}

/// Verify the packaged bundle directory has all expected deliverables and no proprietary names.
pub fn verify_bundle_layout(bundle_dir: &Path) -> Result<Vec<String>> {
    let required = [
        "HammerPDF.exe",
        "hammerpdf-cli.exe",
        "hammerpdf-twain32.exe",
        "LICENSE-MIT",
        "LICENSE-APACHE",
        "LICENSE-document.txt",
        "NOTICE",
        "ATTRIBUTION.toml",
        "ATTRIBUTION.md",
        "README.md",
        "portable.txt",
        "fonts/manifest.txt",
        "models/ATTRIBUTION.txt",
        "models/paddle-text-detection.onnx",
        "models/paddle-thai-recognition.onnx",
        "models/paddle-thai-dict.txt",
    ];
    for rel in required {
        ensure_nonempty_file(&bundle_dir.join(rel), rel)?;
    }
    let mut collected = Vec::new();
    collect_relative_files(bundle_dir, bundle_dir, &mut collected)?;
    collected.sort();
    for rel in &collected {
        let lower = rel.to_ascii_lowercase();
        for forbidden in FORBIDDEN_BUNDLE_TERMS {
            if lower.contains(forbidden) {
                bail!("bundle contains forbidden asset path `{rel}`");
            }
        }
    }
    Ok(collected)
}

fn collect_relative_files(base: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_relative_files(base, &path, out)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(base).unwrap_or(&path);
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("hammerpdf-pkg-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn synthetic_pe(machine: u16, subsystem: u16) -> Vec<u8> {
        let pe = 0x80usize;
        let mut buf = vec![0u8; pe + 0x60];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        buf[pe + 4..pe + 6].copy_from_slice(&machine.to_le_bytes());
        buf[pe + 0x5C..pe + 0x5E].copy_from_slice(&subsystem.to_le_bytes());
        buf
    }

    fn populate_fixture_workspace(root: &Path, with_ocrs: bool) -> BundleSpec {
        let hammerpdf_exe = root.join("bin/HammerPDF.exe");
        let cli_exe = root.join("bin/hammerpdf-cli.exe");
        let twain32_exe = root.join("bin/hammerpdf-twain32.exe");
        write_file(&hammerpdf_exe, &synthetic_pe(PE_MACHINE_AMD64, PE_SUBSYSTEM_WINDOWS_GUI));
        write_file(&cli_exe, &synthetic_pe(PE_MACHINE_AMD64, PE_SUBSYSTEM_WINDOWS_CUI));
        write_file(&twain32_exe, &synthetic_pe(PE_MACHINE_I386, PE_SUBSYSTEM_WINDOWS_CUI));

        let thai_models_dir = root.join("models");
        for name in REQUIRED_THAI_MODEL_FILES {
            let body = if *name == "ATTRIBUTION.txt" { b"Thai OCR models\n".as_slice() } else { b"thai-data".as_slice() };
            write_file(&thai_models_dir.join(name), body);
        }

        let ocrs_models_dir = if with_ocrs {
            let dir = root.join("assets/models");
            write_file(&dir.join("text-detection.onnx"), b"det");
            write_file(&dir.join("text-recognition.onnx"), b"rec");
            write_file(&dir.join("text-detection.onnx.LICENCE.txt"), b"CC-BY-SA-4.0");
            write_file(&dir.join("ATTRIBUTION.txt"), b"English ocrs models\n");
            Some(dir)
        } else {
            None
        };

        let fonts_dir = root.join("fonts");
        write_file(
            &fonts_dir.join("manifest.txt"),
            b"# test\nSarabun | Regular | Sarabun-Regular.ttf | Thai | OFL-1.1 | OFL-Sarabun.txt | deadbeef | https://example.org\n",
        );
        write_file(&fonts_dir.join("Sarabun-Regular.ttf"), b"ttf");
        write_file(&fonts_dir.join("OFL-Sarabun.txt"), b"SIL OFL 1.1");

        for (src_rel, _) in ROOT_COMPLIANCE_FILES {
            write_file(&root.join(src_rel), b"notice");
        }

        BundleSpec {
            root: root.to_path_buf(),
            hammerpdf_exe,
            cli_exe,
            twain32_exe,
            thai_models_dir,
            ocrs_models_dir,
            fonts_dir,
            out_dir: root.join("dist/HammerPDF-win-x64"),
        }
    }

    #[test]
    fn parse_args_accepts_skip_build_and_out() {
        let args = vec!["--skip-build".to_owned(), "--out".to_owned(), "custom-dist".to_owned(), "--jobs".to_owned(), "2".to_owned()];
        let opts = parse_args(&args).unwrap();
        assert!(opts.skip_build);
        assert_eq!(opts.out_dir, Some(PathBuf::from("custom-dist")));
        assert_eq!(opts.jobs, Some(2));
        assert_eq!(resolve_jobs(None, None), Some(DEFAULT_RELEASE_JOBS));
        assert_eq!(resolve_jobs(None, Some(OsStr::new("4"))), None);
        assert!(parse_args(&["--unknown".to_owned()]).is_err());
        assert!(parse_args(&["--out".to_owned()]).is_err());
        assert!(parse_args(&["--jobs".to_owned(), "0".to_owned()]).is_err());
    }

    #[test]
    fn pe_header_parser_validates_amd64_gui_and_i386_console() {
        let x64_gui = synthetic_pe(PE_MACHINE_AMD64, PE_SUBSYSTEM_WINDOWS_GUI);
        assert_eq!(parse_pe_header(&x64_gui).unwrap(), PeHeader { machine: PE_MACHINE_AMD64, subsystem: PE_SUBSYSTEM_WINDOWS_GUI });
        let x86_cui = synthetic_pe(PE_MACHINE_I386, PE_SUBSYSTEM_WINDOWS_CUI);
        assert_eq!(parse_pe_header(&x86_cui).unwrap(), PeHeader { machine: PE_MACHINE_I386, subsystem: PE_SUBSYSTEM_WINDOWS_CUI });
        assert!(parse_pe_header(b"not a pe").is_err());
    }

    #[test]
    fn resolve_fonts_dir_falls_back_from_missing_config_default_to_repo_fonts() {
        let root = temp_dir("fonts-fallback");
        write_file(&root.join("fonts/manifest.txt"), b"# ok\n");
        let (dir, env_val) = resolve_fonts_dir(&root, Some(OsStr::new("../missing-craft-fonts"))).unwrap();
        assert_eq!(dir, root.join("fonts"));
        assert_eq!(env_val, "fonts");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn assemble_bundle_creates_complete_layout_and_merges_optional_ocrs_models() {
        let root = temp_dir("assemble-ok");
        let spec = populate_fixture_workspace(&root, true);
        let summary = assemble_bundle(&spec).unwrap();
        assert_eq!(summary.copied_ocrs_models, 3);
        assert!(summary.files.contains(&"HammerPDF.exe".to_owned()));
        assert!(summary.files.contains(&"hammerpdf-cli.exe".to_owned()));
        assert!(summary.files.contains(&"hammerpdf-twain32.exe".to_owned()));
        assert!(summary.files.contains(&"models/paddle-text-detection.onnx".to_owned()));
        assert!(summary.files.contains(&"models/paddle-thai-recognition.onnx".to_owned()));
        assert!(summary.files.contains(&"models/paddle-thai-dict.txt".to_owned()));
        assert!(summary.files.contains(&"models/text-detection.onnx".to_owned()));
        assert!(summary.files.contains(&"models/text-recognition.onnx".to_owned()));
        assert!(summary.files.contains(&"fonts/Sarabun-Regular.ttf".to_owned()));
        assert!(summary.files.contains(&"fonts/OFL-Sarabun.txt".to_owned()));
        assert!(summary.files.contains(&"LICENSE-MIT".to_owned()));
        assert!(summary.files.contains(&"LICENSE-APACHE".to_owned()));
        assert!(summary.files.contains(&"LICENSE-document.txt".to_owned()));
        assert!(summary.files.contains(&"NOTICE".to_owned()));
        assert!(summary.files.contains(&"ATTRIBUTION.toml".to_owned()));
        assert!(summary.files.contains(&"portable.txt".to_owned()));

        let attribution = fs::read_to_string(spec.out_dir.join("models/ATTRIBUTION.txt")).unwrap();
        assert!(attribution.contains("Thai OCR models"));
        assert!(attribution.contains("English ocrs models"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn assemble_bundle_rejects_missing_thai_model_or_font_notice() {
        let root = temp_dir("assemble-missing");
        let spec = populate_fixture_workspace(&root, false);
        fs::remove_file(spec.thai_models_dir.join("paddle-thai-dict.txt")).unwrap();
        assert!(assemble_bundle(&spec).is_err());
        write_file(&spec.thai_models_dir.join("paddle-thai-dict.txt"), b"dict");

        fs::remove_file(spec.fonts_dir.join("OFL-Sarabun.txt")).unwrap();
        assert!(assemble_bundle(&spec).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolve_fonts_dir_supports_nested_fonts_manifest_layout() {
        let root = temp_dir("fonts-nested");
        let parent = root.join("craft-fonts-parent");
        write_file(
            &parent.join("fonts/manifest.txt"),
            b"Sarabun | Regular | Sarabun-Regular.ttf | Thai | OFL-1.1 | OFL-Sarabun.txt | deadbeef | https://example.org\n",
        );
        write_file(&parent.join("fonts/Sarabun-Regular.ttf"), b"ttf");
        write_file(&parent.join("fonts/OFL-Sarabun.txt"), b"SIL OFL 1.1");

        let (resolved_abs, env_val) = resolve_fonts_dir(&root, Some(parent.as_os_str())).unwrap();
        assert_eq!(resolved_abs, parent.join("fonts"));
        assert_eq!(env_val, parent.to_string_lossy());
        let listed = validate_fonts_dir(&resolved_abs).unwrap();
        assert!(listed.contains(&"Sarabun-Regular.ttf".to_owned()));

        let mut spec = populate_fixture_workspace(&root, false);
        spec.fonts_dir = parent;
        let summary = assemble_bundle(&spec).unwrap();
        assert!(summary.files.contains(&"fonts/Sarabun-Regular.ttf".to_owned()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copy_models_skips_hidden_dotfiles_and_rejects_collisions() {
        let root = temp_dir("models-filter");
        let thai = root.join("thai");
        let ocrs = root.join("ocrs");
        let dest = root.join("dest");

        write_file(&thai.join("paddle-text-detection.onnx"), b"det");
        write_file(&thai.join(".DS_Store"), b"junk");
        write_file(&ocrs.join("text-recognition.onnx"), b"rec");
        write_file(&ocrs.join(".hidden.onnx"), b"junk");

        let copied = copy_models(&thai, Some(&ocrs), &dest).unwrap();
        assert_eq!(copied, 1);
        assert!(!dest.join(".DS_Store").exists());
        assert!(!dest.join(".hidden.onnx").exists());
        assert!(dest.join("text-recognition.onnx").is_file());

        // Filename collision between Thai and ocrs model directories must fail loudly.
        write_file(&ocrs.join("paddle-text-detection.onnx"), b"duplicate");
        assert!(copy_models(&thai, Some(&ocrs), &dest).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
