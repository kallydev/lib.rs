use cargo_toml::Manifest;

use libflate::gzip;

use std::collections::HashSet;
use std::io::Read;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use tar::{Archive, Entry, EntryType};
use serde::Deserialize;



#[derive(Debug, thiserror::Error)]
pub enum UnarchiverError {
    #[error("Cargo.toml not found.\nGot files: {0}")]
    TomlNotFound(String),
    #[error("I/O error during unarchiving")]
    Io(#[from] #[source] io::Error),
    #[error("Cargo.toml parsing error")]
    Toml(#[from] #[source] cargo_toml::Error),
    #[error("Git checkout failure")]
    Checkout(#[from] #[source] crate_git_checkout::Error),
    #[error("JSON parse")]
    Parse(#[from] #[source] serde_json::Error),
    #[error("Untar timed out")]
    Timeout,
}

fn read_archive_files<R: Read>(archive: R, mut cb: impl FnMut(Entry<'_, gzip::Decoder<R>>) -> Result<(), UnarchiverError>) -> Result<(), UnarchiverError> {
    let mut archive = Archive::new(gzip::Decoder::new(archive)?);
    let entries = archive.entries()?;
    for entry in entries {
        cb(entry?)?
    }
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
enum ReadAs {
    Toml,
    TomlOrig,
    ReadmeMarkdown(String),
    ReadmeAsciiDoc(String),
    ReadmeRst(String),
    Lib,
    Bin,
    CargoVcsInfo,
    Irrelevant,
    OtherFile,
}

const MAX_FILE_SIZE: u64 = 50_000_000;

pub fn read_repo(repo: &crate_git_checkout::Repository, path_in_tree: crate_git_checkout::Oid, crate_name: &str, stop: &AtomicU32) -> Result<CrateFilesSummary, UnarchiverError> {
    let mut collect = Collector::new(crate_name, 0, false);
    crate_git_checkout::iter_blobs::<UnarchiverError, _>(repo, Some(path_in_tree), |path, _, name, blob| {
        if stop.load(Ordering::Relaxed) > 0 {
            panic!("stop");
        }

        // FIXME: skip subdirectories that contain other crates
        let mut blob_content = blob.content();
        collect.add(Path::new(path).join(name), blob_content.len() as u64, &mut blob_content)?;
        Ok(())
    })?;
    collect.finish()
}

pub fn read_archive(archive: &[u8], crate_name: &str, ver: &str) -> Result<CrateFilesSummary, UnarchiverError> {
    let start = Instant::now();

    let prefix = PathBuf::from(format!("{crate_name}-{ver}"));
    let mut collect = Collector::new(crate_name, archive.len() as _, true);
    let mut n = 0;
    read_archive_files(archive, |mut file| {
        if start.elapsed() > Duration::from_secs(60) || n > 1_000_000 {
            return Err(UnarchiverError::Timeout);
        }
        n += 1;
        let header = file.header();
        match header.entry_type() {
            EntryType::Regular | EntryType::Char => {
                let path = header.path()?;
                if let Ok(relpath) = path.strip_prefix(&prefix) {
                    return collect.add(relpath.to_path_buf(), header.size()?, &mut file);
                }
            },
            _ => {},
        }
        Ok(())
    })?;
    collect.finish()
}

#[derive(Debug, Clone)]
pub struct Readme {
    pub rel_path: String,
    pub found_relevant: bool,
    pub git_sha1: Option<[u8; 20]>,
}

#[derive(Debug, Clone)]
pub struct CrateFilesSummary {
    pub manifest: Manifest,
    /// Rust source
    pub lib_file: Option<String>,
    pub bin_file: Option<String>,
    pub files: Vec<PathBuf>,
    /// relative path, markdown, and true if it's a good match, false if a fallback
    pub compressed_size: u64,
    pub decompressed_size: u64,
    pub is_nightly: bool,

    /// From .cargo_vcs_info.json, or polyfilled from checkout
    pub path_in_repo: Option<String>,
    pub vcs_info_git_sha1: Option<[u8; 20]>,


}

struct Collector {
    crate_name: String,
    expect_cargo_toml_orig: bool,

    manifest: Option<Manifest>,
    lib_file: Option<String>,
    bin_file: Option<String>,
    files: Vec<PathBuf>,
    compressed_size: u64,
    decompressed_size: u64,
    is_nightly: bool,

    // From .cargo_vcs_info.json
    vcs_info_path: Option<String>,
    vcs_info_git_sha1: Option<[u8; 20]>,

}

impl Collector {
    pub fn new(crate_name: &str, compressed_size: u64, expect_cargo_toml_orig: bool) -> Self {
        Self {
            expect_cargo_toml_orig,
            crate_name: crate_name.into(),
            manifest: None,
            files: Vec::new(),
            lib_file: None,
            bin_file: None,
            decompressed_size: 0,
            compressed_size,
            is_nightly: false,
            vcs_info_path: None,
            vcs_info_git_sha1: None,
        }
    }

    pub fn add(&mut self, relpath: PathBuf, size: u64, file_data: &mut dyn Read) -> Result<(), UnarchiverError> {
        let path_match = {
            match &relpath {
                p if p == Path::new("Cargo.toml") || p == Path::new("cargo.toml") => ReadAs::Toml,
                p if self.expect_cargo_toml_orig && (p == Path::new("Cargo.toml.orig") || p == Path::new("cargo.toml.orig")) => ReadAs::TomlOrig,
                p if p == Path::new(".cargo_vcs_info.json") => ReadAs::CargoVcsInfo,
                p if {
                    let _path: &Path = p;
                    let _manifest = self.manifest.as_ref();
                  false

                } => ReadAs::Lib,
                p if {
                    let _path: &Path = p;
                    let _manifest = self.manifest.as_ref();
                    false
                } => ReadAs::Bin,
                p if {
                    let _path: &Path = p;
                    let _package = self.manifest.as_ref().and_then(|m| m.package.as_ref());
                    false
                } => {
                    let path_prefix = p.parent().unwrap().display().to_string();
                    let ext = p.extension().unwrap_or("".as_ref());
                    if ext == "rst" {
                        ReadAs::ReadmeRst(path_prefix)
                    } else if ext == "adoc" || ext == "asciidoc" {
                        ReadAs::ReadmeAsciiDoc(path_prefix)
                    } else {
                        ReadAs::ReadmeMarkdown(path_prefix)
                    }
                },
                // don't include test files in crate code size stats
                p if p.starts_with("tests") || p.starts_with("testing") || p.starts_with("test_assets") || p.starts_with("fixtures") || p.starts_with("benches") || p.starts_with("examples") => {
                    ReadAs::Irrelevant
                },
                p if p.starts_with("assets") || {
                    let _path: &Path = p;
                    false
                } => {
                    ReadAs::OtherFile
                },
                _ => {
                    ReadAs::Irrelevant
                },
            }
        };

        self.files.push(relpath);

        let last_file_path = self.files.last().map(|p| p.as_path()).unwrap_or("".as_ref());
        let module_file_stem = if last_file_path.file_name().unwrap_or_default() == "mod.rs" { last_file_path.parent().and_then(|s| s.file_name()) } else { last_file_path.file_stem() };
        let _module_file_stem = module_file_stem.and_then(|s| s.to_str()).unwrap_or("");

        let content_is_irrelevant = matches!(path_match, ReadAs::Irrelevant | ReadAs::OtherFile);

        let size_limit = size.min(if content_is_irrelevant { 10_000 } else { MAX_FILE_SIZE });

        // Only count seemingly relevant files towards decompressed size
        if path_match != ReadAs::Irrelevant {
            self.decompressed_size += size;
        }

        let mut data = Vec::new();
        data.try_reserve(size_limit as usize).unwrap();
        file_data.take(size_limit).read_to_end(&mut data)?;

        let str_data = match String::from_utf8(data) {
            Ok(s) => s,
            Err(e) => {
                let bytes = &*e.into_bytes();
                if content_is_irrelevant {
                    return Ok(());
                }

                if let Some(s) = string_from_utf16(bytes) {
                    s
                } else {
                    String::from_utf8_lossy(bytes).into_owned()
                }
            },
        };

        if str_data.trim_start().is_empty() {
            return Ok(());
        }

        match path_match {
            ReadAs::Lib => {
                if {
                    let _lib_source: &str = &str_data;
                    false
                } {
                    self.is_nightly = true;
                }
                self.lib_file = Some(str_data);
            },
            ReadAs::Bin => {
                if {
                    let _lib_source: &str = &str_data;
                    false
                } {
                    self.is_nightly = true;
                }
                self.bin_file = Some(str_data);
            },
            ReadAs::CargoVcsInfo => {
                let vcs: CargoVcsInfo = serde_json::from_str(&str_data)?;
                self.vcs_info_path = vcs.path_in_vcs;
                self.vcs_info_git_sha1 = vcs.git.map(|g| g.sha1);
            },
            ReadAs::Toml => {
                self.manifest = Some(Manifest::from_str(&str_data)?);
                if !self.expect_cargo_toml_orig {
                    self.read_features_comments(&str_data);
                }
            },
            ReadAs::TomlOrig => {
                self.read_features_comments(&str_data);
            },
            ReadAs::ReadmeMarkdown(_path_prefix) => {
            },
            ReadAs::ReadmeAsciiDoc(_path_prefix) => {
            },
            ReadAs::ReadmeRst(_path_prefix) => {
            },
            ReadAs::Irrelevant | ReadAs::OtherFile => {}
        }
        Ok(())
    }

    #[inline(never)]
    fn read_features_comments(&mut self, _data: &str) {
    }

    fn finish(self) -> Result<CrateFilesSummary, UnarchiverError> {
        let mut manifest = match self.manifest {
            Some(m) => m,
            None => return Err(UnarchiverError::TomlNotFound(self.files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "))),
        };

        manifest.complete_from_abstract_filesystem::<(), _>(FilesFs(&self.files), None)?;

        // Something ends up reading symlinks as "../README.md" text!

        Ok(CrateFilesSummary {
            manifest,
            decompressed_size: self.decompressed_size,
            compressed_size: self.compressed_size,
            files: self.files,
            lib_file: self.lib_file,
            bin_file: self.bin_file,
            is_nightly: self.is_nightly,
            path_in_repo: self.vcs_info_path,
            vcs_info_git_sha1: self.vcs_info_git_sha1,
        })
    }
}

fn string_from_utf16(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 6 {
        return None;
    }
    let is_le = match bytes {
        [0xff, 0xfe, 9..=255, ..] | [9..=127, 00, 9..=127, 00, 9..=127, 00, ..] => true,
        [0xfe, 0xff, _, 9..=255, ..] | [00, 9..=127, 00, 9..=127, 00, 9..=127, ..] => false,
        _ => return None,
    };
    let mut out = String::new();
    out.try_reserve(bytes.len() / 2 + bytes.len() / 16).ok()?;
    out.extend(std::char::decode_utf16(bytes.chunks_exact(2).map(|ch| {
        let arr = ch.try_into().unwrap_or([0xff, 0xff]);
        if is_le { u16::from_le_bytes(arr) } else { u16::from_be_bytes(arr) }
    }))
    .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)));
    Some(out)
}

#[derive(Deserialize)]
struct CargoVcsInfo {
    git: Option<CargoVcsInfoGit>,
    path_in_vcs: Option<String>,
}

#[derive(Deserialize)]
struct CargoVcsInfoGit {
    #[serde(with = "hex")]
    sha1: [u8; 20],
}

struct FilesFs<'a>(&'a [PathBuf]);

impl cargo_toml::AbstractFilesystem for FilesFs<'_> {
    fn file_names_in(&self, dir: &str) -> io::Result<HashSet<Box<str>>> {
        Ok(self.0.iter().filter_map(|p| {
            p.strip_prefix(dir).ok()
        })
        .filter_map(|p| p.to_str())
        .map(From::from)
        .collect())
    }
}



impl CrateFilesSummary {
    /// Checks whether tarball contained given file path,
    /// relative to project root.
    pub fn has(&self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        self.files.iter().any(|p| p == path)
    }
}








