use util::{pick_top_n_unstable_by, SmolStr};
use log::error;
use std::collections::HashSet;
use ahash::HashMap;
use cargo_toml::{AbstractFilesystem, Manifest, Product};
use similar::ChangeTag;
use crate::{read_sanitized_archive_files, UnarchiverError, MAX_FILE_SIZE};
use crate_git_checkout::{ConnectedRemote, GitFS, Tree, TreeEntry};
use crate_git_checkout::{CloneOptions, ObjectType, Oid, Repository};
use log::{debug, info, warn};
use repo_url::Repo;
use serde::Serialize;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::error::Error;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicU32;
use std::time::{Duration, Instant};


#[derive(Debug, Serialize)]
pub enum Issue {
    NoSha1InPackage,
    NoPathInPackage,
    NoMatchingTag,
    NoMatchingTagForVer(String),
    NoMatchingTagForSha {
        #[serde(with = "hex")]
        sha1: [u8; 20],
    },
    PackageNotFoundInRepo,
    PackageVersionNotFoundInRepo,
    SearchedRepoForReleases,
    ManifestWithoutPackage,
    MismatchedFeatures,
    MismatchedProduct(String),
    MismatchedPackage(String),
    MismatchedDependency(String),
    ManifestNotCompared,
    ManifestParsingError(String),
    FileTooLarge(PathBuf),
    NonUtf8Path(String),
    TarSizeInvalid(PathBuf),
    InvalidPath(PathBuf),
    BrokenSubmodulePath(PathBuf),
    NotFoundInRepo(PathBuf),
    FoundInRepoButNotAtPath(PathBuf),
    FileDiffersFromRepo(PathBuf),
    /// Tag is misleading, doesn't match expected sha1
    TagWrongSha(String),
    ShaNotFoundInRepo(String),
    FatalError(String),
}

pub struct Comparator<'a> {
    crate_name: &'a str, ver: &'a str,
    checkout_base_path: &'a Path,
    sha1: Option<[u8; 20]>,
    path_in_repo: Option<Cow<'a, str>>,

    repository: Option<Repository>,
    submodules: HashMap<PathBuf, (String, [u8; 20], Option<Repository>)>,

    manifest_published: Option<Manifest>,
    manifest_orig: Option<Manifest>,

    report: Report,
}

#[derive(Serialize)]
pub struct UsedRepo {
    /// Actual commit used
    #[serde(default, with = "hex")]
    pub sha1: [u8; 20],

    /// Repo URL
    pub url: String,

    /// Location in the parent repo
    pub submodule_path: Option<String>,
    /// Location in the repo itself
    pub crate_path: Option<String>,
}

#[derive(Serialize)]
pub struct Report {
    /// Actual commit tried
    #[serde(default, with = "hex")]
    pub sha1: [u8; 20],

    /// Problems found
    pub issues: Vec<Issue>,

    /// Number of normal files in tarball
    pub tried_files: usize,

    /// OK if equal `tried_files`
    pub verified_files: usize,

    /// Not included in `tried_files` due to being Cargo-generated
    #[serde(default)]
    pub skipped_files: usize,

    /// FIY to reproduce results
    #[serde(default)]
    pub repos_used: Vec<UsedRepo>,

    /// Check if needs refresh
    #[serde(default)]
    pub version: u8,
}

impl Report {
    pub fn push(&mut self, issue: Issue) {
        debug!("{}: {issue:?}", hex::encode(&self.sha1[0..4]));
        self.issues.push(issue);
    }
}

impl<'a> Comparator<'a> {
    pub fn new(crate_name: &'a str, ver: &'a str, path_in_repo: Option<&'a str>, sha1: Option<&'a [u8; 20]>, checkout_base_path: &'a Path) -> Self {
        Self {
            crate_name, ver,
            checkout_base_path,
            path_in_repo: path_in_repo.map(Cow::Borrowed),
            sha1: sha1.and_then(|s| s[..].try_into().ok()),
            repository: None,
            submodules: HashMap::default(),
            manifest_published: None,
            manifest_orig: None,
            report: Report {
                version: 4,
                repos_used: Vec::new(),
                sha1: [0; 20],
                issues: vec![],
                verified_files: 0,
                tried_files: 0,
                skipped_files: 0,
            }
        }
    }

    pub fn init(&mut self, repo_url: &Repo, stop: &AtomicU32) -> Result<(), UnarchiverError> {
        let res = self.get_repo(repo_url, stop);
        self.result_to_report(res)?;
        debug_assert!(self.sha1.is_some());

        if stop.load(std::sync::atomic::Ordering::Acquire) > 0 {
            return Err(UnarchiverError::Timeout);
        }

        let res = self.parse_gitmodules();
        self.result_to_report(res)?;
        Ok(())
    }

    fn get_repo(&mut self, repo_url: &Repo, stop: &AtomicU32) -> Result<(), UnarchiverError> {
        let mut fetch_shas = vec![];

        if let Some(sha1) = self.sha1 {
            fetch_shas.push(sha1);
        } else {
            self.report.push(Issue::NoSha1InPackage);
        }

        if self.path_in_repo.is_none() {
            self.report.push(Issue::NoPathInPackage);
        }

        let (git_repo, _) = crate_git_checkout::open_repository(repo_url, self.checkout_base_path)?;
        let mut remote = ConnectedRemote::new(&git_repo, "origin")?;

        if stop.load(std::sync::atomic::Ordering::Acquire) > 0 {
            return Err(UnarchiverError::Timeout);
        }

        let refs = remote.ls()?;
        let ver_no_suffix = self.ver.split_once('+').map(|(v,_)| v).unwrap_or(self.ver);
        let mut sha_verified = false;
        let mut named_tag_found = false;
        let mut num_tags = 0;
        let mut refs: Vec<_> = refs.into_iter().filter_map(|(name, commit_id)| {
            debug!("{} refs {name} = {}", self.crate_name, hex::encode(commit_id));

            let name = name.strip_prefix("refs/tags/")?;
            num_tags += 1;

            let sha_matches = self.sha1.is_some_and(|sha1| commit_id == sha1);
            sha_verified |= sha_matches;

            let mut fitness = 0u8;
            let name = name.strip_prefix(self.crate_name).map(|r| {
                fitness += 4;
                r.trim_start_matches(|c:char| c.is_ascii_punctuation())
            }).unwrap_or(name);
            let name = name.strip_prefix('v').inspect(|_| fitness += 2).unwrap_or(name);
            let name = name.strip_suffix("^{}").inspect(|_| fitness += 1).unwrap_or(name); // fat git tags
            let tag_matches = if ver_no_suffix == name { fitness += 1; true } else { name.starts_with(ver_no_suffix) };
            named_tag_found |= tag_matches;

            (tag_matches || sha_matches).then_some((fitness, SmolStr::from(name), commit_id))
        }).collect();

        if !named_tag_found {
            self.report.push(Issue::NoMatchingTagForVer(ver_no_suffix.into()));
            debug!("No tag for {}@{ver_no_suffix} ({num_tags} total)", self.crate_name);
        }

        pick_top_n_unstable_by(&mut refs, 5, |a,b| b.0.cmp(&a.0));
        let fetch_tags: Vec<_> = refs.iter().map(|(_, name, _)| String::from(&**name)).collect();
        crate_git_checkout::fetch_repository(&mut remote, &CloneOptions {
            shallow_depth: (!fetch_shas.is_empty() || !fetch_tags.is_empty()).then_some(1),
            avoid_heavy_repos: false,
            deadline: Instant::now() + Duration::from_secs(60),
            fetch_tags,
            fetch_shas,
            update: true,
        }, stop)?;

        if let Some(sha1) = self.sha1 {
            if !sha_verified {
                self.report.push(Issue::NoMatchingTagForSha { sha1 });
            }
        } else {
            if let Some((_, tag_name, commit_id)) = refs.get(0) {
                debug!("Found a fallback tag '{tag_name}' for {}@{}", self.crate_name, self.ver);
                self.sha1 = Some(*commit_id);
            }
        }
        drop(refs);

        if self.path_in_repo.is_none() || self.sha1.is_none() {
            let packages_found = crate_git_checkout::find_versions(&git_repo, self.crate_name, stop)?;
            if let Some(found) = packages_found.get(self.crate_name) {
                if let Some(found_ver) = found.get(self.ver) {
                    if !sha_verified {
                        debug!("Using approximate fallback sha");
                        self.sha1 = Some(found_ver.commit);
                    }
                    self.path_in_repo = Some(found_ver.inner_path.clone().into());
                    self.report.push(Issue::SearchedRepoForReleases);
                } else {
                    self.report.push(Issue::PackageVersionNotFoundInRepo);
                }
            } else {
                self.report.push(Issue::PackageNotFoundInRepo);
            }
        }

        let oid = self.sha1.as_ref().and_then(|sha| Oid::from_bytes(sha).ok());
        if let Some(oid) = oid {
            if git_repo.find_commit(oid).is_err() {
                warn!("Got sha1, but it's not in the repo (verified={sha_verified} {oid}). Cloning everything {}.", self.crate_name);
                crate_git_checkout::clone_repository(repo_url, self.checkout_base_path, &CloneOptions {
                    shallow_depth: None, avoid_heavy_repos: false,
                    deadline: Instant::now() + Duration::from_secs(30),
                    fetch_tags: vec![],
                    fetch_shas: if sha_verified { vec![self.sha1.unwrap()] } else { vec![] },
                    update: true
                }, stop)?;
            }
        }
        drop(remote); // disconnect

        let has_valid_sha1 = oid.and_then(|oid| git_repo.find_commit(oid).ok()?.tree().ok()).is_some();
        if !has_valid_sha1 {
            self.report.push(Issue::ShaNotFoundInRepo(self.sha1.map(hex::encode).unwrap_or_default()));

            let commit = git_repo.head()?.peel_to_commit()
                .or_else(|_| git_repo.find_reference("FETCH_HEAD")?.peel_to_commit())
                .or_else(|_| git_repo.find_reference("main").or_else(|_| git_repo.find_reference("master"))?.peel_to_commit())?;
            self.sha1 = commit.id().as_bytes().try_into().ok();
        }

        let Some(sha1) = self.sha1 else {
            return Err(crate_git_checkout::Error::BrokenRepo.into());
        };

        self.report.sha1 = sha1;
        self.report.repos_used.push(UsedRepo {
            sha1,
            url: repo_url.canonical_git_url(),
            submodule_path: None,
            crate_path: self.path_in_repo.as_ref().map(|c| (**c).to_owned()),
        });
        self.repository = Some(git_repo);

        Ok(())
    }

    pub fn check(mut self, archive: &[u8], stop: &AtomicU32) -> Result<Report, UnarchiverError> {
        let res = self.check_inner(archive, stop);
        self.result_to_report(res)?;
        if self.report.verified_files > 0 {
            info!("Successfully verified {}/{}-{} files in {}@{}",
                self.report.verified_files, self.report.tried_files, self.report.skipped_files,
                self.crate_name, self.ver);
        }
        Ok(self.report)
    }

    fn result_to_report<T: Default>(&mut self, res: Result<T, UnarchiverError>) -> Result<T, UnarchiverError> {
        use crate_git_checkout::Error as E2;
        match res {
            ok @ Ok(_) => ok,
            Err(err @ (UnarchiverError::Timeout | UnarchiverError::Io(_) | UnarchiverError::Checkout(E2::Aborted | E2::Git(_) | E2::NoDiskSpace | E2::BrokenRepo))) => {
                warn!("Fatal error ({}): {err} {:?}", self.crate_name, err.source());
                Err(err)
            },
            Err(err) if self.sha1.is_none() => {
                error!("Fatal error [no sha1] ({}): {err} {:?}", self.crate_name, err.source());
                Err(err)
            },
            Err(err) => {
                debug!("Soft fail ({}): {err} {:?}", self.crate_name, err.source());
                for e in anyhow::Error::from(err).chain() {
                    self.report.push(Issue::FatalError(e.to_string()));
                }
                Ok(T::default())
            },
        }
    }

    fn check_inner(&mut self, archive: &[u8], stop: &AtomicU32) -> Result<(), UnarchiverError> {
        let (sender, files_in_tar) = crossbeam_channel::bounded(1);
        let mut tar_file_paths = Vec::new();
        std::thread::scope(move |s| {
            let name = self.crate_name;
            let ver = self.ver;
            let t = s.spawn(move || {
                // gunzips on a thread
                read_sanitized_archive_files(archive, name, ver, move |prefix, file| {
                    let path = file.path()?;
                    let Ok(rel_path) = path.strip_prefix(prefix).map(PathBuf::from) else {
                        return Err(UnarchiverError::InvalidPath(path.into_owned()));
                    };

                    let size = file.size();
                    let file_data = if size < MAX_FILE_SIZE {
                        let mut buf = Vec::with_capacity(size as _);
                        file.take(size+1).read_to_end(&mut buf)?;
                        Some(buf)
                    } else {
                        None
                    };
                    sender.send((file_data, size, rel_path)).map_err(|_| UnarchiverError::Timeout)
                }, stop)
            });

            let repository = &self.repository.take().ok_or(UnarchiverError::InternalError("no repo?"))?;
            let commit_tree = repository.find_commit(Oid::from_bytes(&self.report.sha1)?)?.tree()?;

            for (file_data, size, tar_rel_path) in files_in_tar {
                let Some(file_name) = tar_rel_path.file_name() else {
                    self.report.push(Issue::InvalidPath(tar_rel_path));
                    continue;
                };

                if file_name == ".cargo_vcs_info.json" {
                    self.report.skipped_files += 1;

                    if size > 1_000 {
                        self.report.push(Issue::FileTooLarge(tar_rel_path.clone()));
                    }
                    continue; // TODO: parse?
                }

                if let Some(p) = tar_rel_path.to_str() {
                    tar_file_paths.push(p.into());
                } else {
                    self.report.push(Issue::NonUtf8Path(tar_rel_path.as_os_str().to_string_lossy().into_owned()));
                }

                if file_name == "Cargo.toml" {
                    self.report.skipped_files += 1;

                    if size > 10_000 {
                        self.report.push(Issue::FileTooLarge(tar_rel_path.clone()));
                    }
                    self.manifest_published = file_data.as_deref()
                        .ok_or_else(|| "Could not get file data".to_string())
                        .map(|f| Manifest::from_slice(f).map_err(|e| e.to_string()))
                        .and_then(|res| res)
                        .map_err(|err| {
                            self.report.push(Issue::ManifestParsingError(err));
                        }).ok();
                    continue; // it's not in repo
                }

                self.report.tried_files += 1;

                let Some(file_data) = file_data else {
                    self.report.push(Issue::FileTooLarge(tar_rel_path));
                    continue;
                };
                if file_data.len() != size as usize {
                    self.report.push(Issue::TarSizeInvalid(tar_rel_path));
                    continue;
                }

                let repo_rel_path = if file_name == "Cargo.toml.orig" {
                    // orig manifest may require a workspace, so allow parsing to fail
                    self.manifest_orig = Manifest::from_slice(&file_data).and_then(|mut manif| {
                        manif.complete_from_abstract_filesystem::<cargo_toml::Value, _>(GitFS {
                            root: &commit_tree,
                            current_dir: Path::new(self.path_in_repo.as_deref().unwrap_or_default()),
                            repo: &repository,
                        }, None)?;
                        Ok(manif)
                    }).map_err(|e| {
                        self.report.push(Issue::ManifestParsingError(format!("Cargo.toml.orig parse error: {e}")));
                    }).ok();

                    PathBuf::from("Cargo.toml") // will be rebased on path_in_repo
                } else {
                    tar_rel_path.clone()
                };

                let expected_repo_path = if let Some(p) = self.path_in_repo.as_deref() {
                    Path::new(p).join(&repo_rel_path)
                } else {
                    repo_rel_path
                };

                let (entry_repository, matching_entry) = match Self::get_path_with_symlinks(&commit_tree, repository, &expected_repo_path) {
                    Ok(entry) => (repository, Some(entry)),
                    Err(err) => 'found_entry: {
                        if let Some(package) = &self.manifest_published.as_ref().and_then(|m| m.package.as_ref()) {
                            if let Some(expected_file_name) = expected_repo_path.file_name() {
                                let fixup_paths = [
                                    package.readme.get().ok().and_then(|r| r.as_path()),
                                    package.license_file.as_ref().and_then(|l| l.get().ok().map(|p| p.as_path())),
                                ];
                                for path in fixup_paths.into_iter().flatten() {
                                    // Cargo moves ../../README to ./README
                                    if path.file_name().is_some_and(move |f| f == expected_file_name) && path.components().any(|c| matches!(c, Component::ParentDir)) {
                                        if let Ok(entry) = Self::get_path_with_symlinks(&commit_tree, repository, &expected_repo_path) {
                                            debug!("Correcting path {path:?}");
                                            break 'found_entry (repository, Some(entry));
                                        }
                                        break;
                                    }
                                }
                            }
                        }

                        for (s_path, (s_url, s_sha, s_repo)) in &mut self.submodules {
                            if let Ok(in_submodule_path) = expected_repo_path.strip_prefix(s_path) {
                                let s_repo = match s_repo {
                                    Some(r) => r,
                                    None => {
                                        info!("Cloning submodule {s_url} @ {}", s_path.display());
                                        let s_repo_url = Repo::new(&s_url).map_err(|e| UnarchiverError::OtherGit(format!("Bad submodule URL {s_url}: {e}")))?;
                                        let new_repo = crate_git_checkout::clone_repository(&s_repo_url, self.checkout_base_path, &CloneOptions {
                                            shallow_depth: Some(1),
                                            avoid_heavy_repos: false,
                                            deadline: Instant::now() + Duration::from_secs(50),
                                            fetch_tags: vec![],
                                            fetch_shas: vec![*s_sha],
                                            update: true,
                                        }, stop)?;

                                        self.report.repos_used.push(UsedRepo {
                                            sha1: *s_sha,
                                            url: s_repo_url.canonical_git_url(),
                                            submodule_path: Some(s_path.as_os_str().to_string_lossy().into_owned()),
                                            crate_path: None,
                                        });
                                        s_repo.get_or_insert(new_repo)
                                    },
                                };
                                let submodule = s_repo.find_commit(Oid::from_bytes(&s_sha[..])?)?.tree()?;
                                break 'found_entry (&*s_repo, Self::get_path_with_symlinks(&submodule, repository, in_submodule_path).ok());
                            }
                        }
                        debug!("not found in repo at {expected_repo_path:?}: {err}");
                        (repository, None)
                    }
                };

                if let Some(entry) = matching_entry {
                    if let Some(issue) = Self::check_path(entry_repository, &entry, &file_data, &tar_rel_path)? {
                        if tar_rel_path != expected_repo_path {
                            info!("Checked remapped path tar {tar_rel_path:?} => repo {expected_repo_path:?}");
                        }
                        self.report.push(issue);
                    } else {
                        self.report.verified_files += 1;
                        continue;
                    }
                } else {
                    let git_blob_hash = blob_hash(&file_data[..]);
                    let oid = Oid::from_bytes(&git_blob_hash)?;
                    if let Err(e) = entry_repository.find_blob(oid) {
                        debug!("{tar_rel_path:?} not in repo at all: {e}");
                        self.report.push(Issue::NotFoundInRepo(tar_rel_path));
                    } else {
                        self.report.push(Issue::FoundInRepoButNotAtPath(expected_repo_path));
                    }
                }
            }

            if let Some(manif) = &mut self.manifest_published {
                // Required by autobins, etc.
                manif.complete_from_abstract_filesystem::<cargo_toml::Value, _>(&PathsFs { tar_file_paths }, None)?;
            }

            if let Err(issue) = self.compare_manifests() {
                self.report.push(issue);
            }
            t.join().unwrap()
        })
    }

    fn compare_manifests(&mut self) -> Result<(), Issue> {
        let (mpub, morig) = self.manifest_published.take().zip(self.manifest_orig.take())
            .ok_or(Issue::ManifestNotCompared)?;

        if mpub.features != morig.features {
            self.report.push(Issue::MismatchedFeatures);
        }

        if mpub.features != morig.features {
            self.report.push(Issue::MismatchedFeatures);
        }

        if let Err(issue) = Self::compare_product("lib", mpub.lib.as_ref(), morig.lib.as_ref()) {
            self.report.push(issue);
        }

        if mpub.bin.len() != morig.bin.len() {
            return Err(Issue::MismatchedProduct(format!("Number of [[bin]] inconsistent")));
        }

        let mut pub_bin: Vec<_> = mpub.bin.iter().collect();
        pub_bin.sort_by(|a, b| a.path.cmp(&b.path).then(a.name.cmp(&b.name)));
        let mut orig_bin: Vec<_> = morig.bin.iter().collect();
        orig_bin.sort_by(|a, b| a.path.cmp(&b.path).then(a.name.cmp(&b.name)));

        for (pub_bin, orig_bin) in mpub.bin.iter().zip(&morig.bin) {
            if let Err(issue) = Self::compare_product("bin", Some(pub_bin), Some(orig_bin)) {
                self.report.push(issue);
            }
        }

        // crates-io crates don't care about dev deps
        for (pub_deps, orig_deps) in [(&mpub.dependencies, &morig.dependencies), (&mpub.build_dependencies, &morig.build_dependencies)] {
            for (key, dep) in pub_deps {
                // this is assymetric, it's OK to have fewer deps in the published crate (Cargo will drop path/git deps)
                if orig_deps.get(key).is_none() {
                    self.report.push(Issue::MismatchedDependency(format!("{key} = '{}'", dep.try_req().unwrap_or("???"))));
                }
            }
        }

        let ppub = mpub.package.as_ref().ok_or(Issue::ManifestWithoutPackage)?;
        let morig = mpub.package.as_ref().ok_or(Issue::ManifestWithoutPackage)?;

        if mpub.workspace.is_some() || ppub.workspace.is_some() {
            return Err(Issue::ManifestParsingError("has a workspace".into()));
        }

        if ppub.name != morig.name {
            return Err(Issue::MismatchedPackage("package.name".into()));
        }

        if ppub.version != morig.version {
            return Err(Issue::MismatchedPackage("package.version".into()));
        }

        if ppub.repository != morig.repository {
            return Err(Issue::MismatchedPackage("package.repository".into()));
        }

        if ppub.links != morig.links {
            return Err(Issue::MismatchedPackage("package.links".into()));
        }

        if ppub.build != morig.build {
            return Err(Issue::MismatchedPackage("package.build".into()));
        }

        Ok(())
    }

    fn compare_product(name: &str, pub_prod: Option<&Product>, orig_prod: Option<&Product>) -> Result<(), Issue> {
        if pub_prod.is_some() != orig_prod.is_some() {
            return Err(Issue::MismatchedProduct(format!("Existence of [{name}] inconsistent")));
        }
        Ok(())
    }

    fn check_path(repository: &Repository, entry: &TreeEntry<'_>, file_data: &[u8], tarball_path: &Path) -> Result<Option<Issue>, UnarchiverError> {
        let blob = entry.to_object(repository).and_then(|o| o.peel_to_blob()).inspect_err(|e| warn!("bad blob {e}"))?;
        let repo_bytes = blob.content();
        if repo_bytes == file_data {
            Ok(None)
        } else {
            if repo_bytes.len() < 10_000 && repo_bytes.len().abs_diff(file_data.len()) < 5000 {
                use similar::TextDiff;
                if let Some((a, b)) = std::str::from_utf8(repo_bytes).ok().zip(std::str::from_utf8(file_data).ok()) {
                    let a = &a.replace("\r\n", "\n");
                    let b = &b.replace("\r\n", "\n");
                    let diff = TextDiff::configure()
                        .timeout(Duration::from_secs(2))
                        .algorithm(similar::Algorithm::Patience)
                        .newline_terminated(true)
                        .diff_lines(a, b);
                    for l in diff.iter_all_changes().filter(|l| l.tag() != ChangeTag::Equal).take(100) {
                        debug!("DIFF {}{}", l.tag(), l.as_str().unwrap_or_default().trim_end());
                    }
                }
            }

            Ok(Some(Issue::FileDiffersFromRepo(tarball_path.into())))
        }
    }

    fn parse_gitmodules(&mut self) -> Result<(), UnarchiverError> {
        let repository = self.repository.as_ref().ok_or(UnarchiverError::InternalError("no repo"))?;

        let commit_tree = repository.find_commit(Oid::from_bytes(&self.report.sha1)?)?.tree()?;

        let Some(gitmodules) = commit_tree.get_name(".gitmodules") else {
            return Ok(());
        };

        let gitmodules = gitmodules.to_object(repository)?.peel_to_blob()?;
        debug!("Got submodules: {}", String::from_utf8_lossy(gitmodules.content()));

        let config = gix_config::File::default();
        let s = gix_submodule::File::from_bytes(gitmodules.content(), None, &config).map_err(|e| UnarchiverError::OtherGit(e.to_string()))?;
        for name in s.names() {
            let url = s.url(name).map_err(|e| UnarchiverError::OtherGit(e.to_string()))?.to_string();
            match self.submodules.entry(s.path(name).map_err(|e| UnarchiverError::OtherGit(e.to_string()))?.to_string().into()) {
                Entry::Occupied(old) => {
                    if old.get().0 != url {
                        return Err(UnarchiverError::OtherGit(format!("Submodule {name} has two URLs: {url} and {}", old.get().0)));
                    }
                },
                Entry::Vacant(new) => {
                    let path = new.key();
                    match commit_tree.get_path(path) {
                        Ok(entry) if entry.kind().is_some_and(|k| k == ObjectType::Commit) => {
                            let commit_hash = entry.id().as_bytes().try_into().unwrap();
                            debug!("Got submodule {name} at {}/ == {} @ {}", new.key().display(), url, hex::encode(&commit_hash));
                            new.insert((url, commit_hash, None));
                        },
                        _ => {
                            self.report.push(Issue::BrokenSubmodulePath(path.to_owned()));
                        }
                    }
                },
            }
        }
        Ok(())
    }

    fn get_path_with_symlinks(tree: &Tree<'_>, repo: &Repository, path: &Path) -> Result<TreeEntry<'static>, UnarchiverError> {
        let entry = tree.get_path(path)?;
        if (entry.filemode() & 0o0120000) == 0o0120000 {
            let link = entry.to_object(repo)?.peel_to_blob()?;
            let link_path = Path::new(std::str::from_utf8(link.content()).map_err(|_| crate_git_checkout::Error::BrokenRepo)?);
            if link_path.is_absolute() {
                return Err(UnarchiverError::InvalidPath(link_path.into()));
            }
            let joined_path = crate_git_checkout::join_path(path.parent().unwrap_or(path), link_path);
            info!("Following symlink {path:?} -> {link_path:?} = {joined_path:?}");
            return Ok(tree.get_path(&joined_path)?);
        }
        Ok(entry)
    }
}

struct PathsFs {
    tar_file_paths: Vec<String>,
}

impl AbstractFilesystem for PathsFs {
    fn file_names_in(&self, rel_path: &str) -> Result<HashSet<Box<str>>, io::Error> {
        Ok(self.tar_file_paths.iter()
            .filter_map(move |p| p.strip_prefix(rel_path).and_then(|r| r.strip_prefix('/')))
            .filter(|name| !name.contains('/'))
            .map(From::from)
            .collect())
    }
}

fn blob_hash(data: &[u8]) -> [u8; 20] {
    use sha1::{Sha1, Digest};
    let mut hasher = Sha1::new();

    hasher.update(format!("blob {}\0", data.len()).as_bytes());
    hasher.update(data);
    hasher.finalize().into()
}
