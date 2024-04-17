use ahash::{HashMap, HashSet};
use cargo_toml::{AbstractFilesystem, Manifest, Product};
use chrono::{DateTime, Utc};
use crate::option_hex;
use crate::{read_archive_files, UnarchiverError, MAX_FILE_SIZE};
use crate_git_checkout::git2;
use crate_git_checkout::{GitError, CloneOptions, ObjectType, Oid, Repository};
use crate_git_checkout::{ConnectedRemote, GitFS, Tree, TreeEntry};
use log::{debug, error, info, warn};
use repo_url::Repo;
use serde::{Deserialize, Serialize};
use similar::ChangeTag;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashSet as StdHashSet};
use std::error::Error;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::Acquire;
use std::time::{Duration, Instant};
use util::{pick_top_n_unstable_by, SmolStr};

/// Some have super long `authors = []` list
const MAX_CARGO_TOML_SIZE: u64 = 45_000;

#[derive(Debug, Deserialize, Serialize)]
pub enum Issue {
    NoSha1InPackage,
    NoPathInPackage,
    PathInRepoNotDiscovered,
    NoMatchingTag,
    NoMatchingTagForVer(String),
    NoMatchingTagForSha {
        #[serde(with = "hex")]
        sha1: [u8; 20],
    },
    /// The search is done on a partial fetch, so it could have been found later
    PackageNotFoundInRepo,
    /// vcs info was bad?
    PackageNotFoundAtKnownPath,
    PackageVersionNotFoundInRepo,
    /// It means tags, not whole repo
    SearchedRepoForReleases,
    SearchedRepoForCommit,
    UsedHeadCommitAsFallback,
    /// Cargo.toml lacks [package]
    ManifestWithoutPackage,
    MismatchedFeatures,
    MismatchedProduct(String),
    MismatchedPackage(String),
    MismatchedDependency(String),
    // not used
    ManifestNotCompared,

    ManifestOrigMissing,
    ManifestCargoMissing,
    ManifestParsingError(String),
    FileTooLarge(PathBuf),
    NonUtf8Path(String),
    TarSizeInvalid(PathBuf),
    InvalidPath(PathBuf),
    BrokenSubmodulePath(PathBuf),
    NotFoundInRepo(PathBuf),
    CargoMovedFile(PathBuf),
    FoundInRepoButNotAtPath(PathBuf),
    FileDiffersFromRepo(PathBuf),
    /// Tag is misleading, doesn't match expected sha1
    TagWrongSha(String),
    ShaNotInHeadBranch(u32),
    ShaNotFoundInRepo(#[serde(with = "hex")] [u8; 20]),
    FetchError(String),
    RepositoryGone(String),
    FatalError(String),
    TooManyErrors,
}

impl Issue {
    pub fn is_fatal(&self) -> bool {
        match self {
            Issue::NoSha1InPackage => false,
            Issue::NoPathInPackage => false,
            Issue::PathInRepoNotDiscovered => false,
            Issue::NoMatchingTag => false,
            Issue::NoMatchingTagForVer(_) => false,
            Issue::NoMatchingTagForSha { .. } => false,
            // the search is done on a partial fetch, so it could have been found later
            Issue::PackageNotFoundInRepo => false,
            Issue::PackageNotFoundAtKnownPath => false,
            Issue::PackageVersionNotFoundInRepo => false,
            Issue::SearchedRepoForReleases => false,
            Issue::SearchedRepoForCommit => false,
            Issue::UsedHeadCommitAsFallback => false,
            Issue::CargoMovedFile(_) => false,
            Issue::TagWrongSha(_) => false,
            Issue::ShaNotInHeadBranch(_) => false,
            Issue::ShaNotFoundInRepo(_) => false,

            Issue::ManifestWithoutPackage => true,
            Issue::MismatchedFeatures => true,
            Issue::MismatchedProduct(_) => true,
            Issue::MismatchedPackage(_) => true,
            Issue::MismatchedDependency(_) => true,
            Issue::ManifestNotCompared => true,
            Issue::ManifestOrigMissing => true,
            Issue::ManifestCargoMissing => true,
            Issue::ManifestParsingError(_) => true,
            Issue::FileTooLarge(_) => true,
            Issue::NonUtf8Path(_) => true,
            Issue::TarSizeInvalid(_) => true,
            Issue::InvalidPath(_) => true,
            Issue::BrokenSubmodulePath(_) => true,
            Issue::FileDiffersFromRepo(_) => true,
            Issue::FatalError(_) => true,
            Issue::RepositoryGone(_) => true,
            Issue::TooManyErrors => true,

            Issue::NotFoundInRepo(p) if p.as_os_str() == "Cargo.lock" => false,
            Issue::NotFoundInRepo(_) => true,

            Issue::FoundInRepoButNotAtPath(p) if p.as_os_str().eq_ignore_ascii_case("README.md") || p.as_os_str().eq_ignore_ascii_case("LICENSE") => false,
            Issue::FoundInRepoButNotAtPath(_) => true,

            Issue::FetchError(_) => false,
        }
    }

    pub fn message(&self) -> Cow<'_, str> {
        match self {
            Issue::ManifestParsingError(msg) |
            Issue::RepositoryGone(msg) |
            Issue::FetchError(msg) |
            Issue::FatalError(msg) => msg.into(),
            Issue::MismatchedProduct(msg) |
            Issue::MismatchedPackage(msg) |
            Issue::MismatchedDependency(msg) => format!("Dependencies don't match: {msg}").into(),
            Issue::ManifestWithoutPackage => "Cargo.toml could not be parsed, missing [package]".into(),
            Issue::MismatchedFeatures => "Cargo.toml and Cargo.toml.orig had different [features]".into(),
            Issue::ManifestNotCompared => "Cargo.toml and Cargo.toml.orig from the crate tarball could not be verified".into(),
            Issue::ManifestOrigMissing => "Cargo.toml.orig from the crate tarball could not be verified".into(),
            Issue::ManifestCargoMissing => "Cargo.toml not found in the crate tarball".into(),
            Issue::FileTooLarge(p) if p.as_os_str() == "Cargo.toml" => "Cargo.toml was suspiciously large".into(),
            Issue::FileTooLarge(p) if p.as_os_str() == ".cargo_vcs_info.json" => ".cargo_vcs_info.json was suspiciously large".into(),
            Issue::FileTooLarge(p) => format!("File '{}' was too large", p.display()).into(),
            Issue::NonUtf8Path(p) => format!("Crate tarball contained a non-UTF-8 path: '{p}'").into(),
            Issue::TarSizeInvalid(p) => format!("Crate tarball contained path '{}' with incorrect file size metadata", p.display()).into(),
            Issue::InvalidPath(p) => format!("Crate tarball contained a malformed or forbidden path: '{}'", p.display()).into(),
            Issue::BrokenSubmodulePath(p) => format!("Repository had submodule with an invalid or unsupported path: '{}'", p.display()).into(),
            Issue::NotFoundInRepo(p) => format!("File '{}' has not been found in the repository", p.display()).into(),
            Issue::CargoMovedFile(p) => format!("File '{}' has been found, but Cargo packaged it in a different location", p.display()).into(),
            Issue::FoundInRepoButNotAtPath(p) => format!("File '{}' has been found in the repository at the expected location", p.display()).into(),
            Issue::FileDiffersFromRepo(p) => format!("File '{}' in the published crate is different than the same file in the repository", p.display()).into(),
            Issue::TagWrongSha(tag) => format!("Crate tarball has been published from a different commit than the commit tagged by git tag '{tag}'").into(),
            Issue::ShaNotInHeadBranch(n) => format!("Crate tarball has been published from a commit that is not in the main branch (searched {n} commits deep)").into(),
            Issue::ShaNotFoundInRepo(sha1) => format!("Crate tarball has been published from the commit {}, which is not in the repository", hex::encode(sha1)).into(),
            Issue::TooManyErrors => "Too many errors".into(),

            Issue::NoSha1InPackage => "The crates.io package has no commit hash associated with it".into(),
            Issue::NoPathInPackage => "The crates.io package has no information about its path inside its repository".into(),
            Issue::PathInRepoNotDiscovered => "Could not discover crate's location in its repository (via tags)".into(),
            Issue::NoMatchingTag => "There is no tag matching package's commit hash".into(),
            Issue::NoMatchingTagForVer(ver) => format!("There is no matching git tag containing version '{ver}'").into(),
            Issue::NoMatchingTagForSha { sha1 } => format!("The package has been published from commit {}, but there is not tag for this commit", hex::encode(sha1)).into(),
            Issue::PackageNotFoundInRepo => "Could not find Cargo.toml for this package in its repo (via tags)".into(),
            Issue::PackageNotFoundAtKnownPath => "Could not find Cargo.toml for this package in its repo (via vcs info)".into(),
            Issue::PackageVersionNotFoundInRepo => "Found Cargo.toml for this package in its repo (via tags), but the version was different".into(),
            Issue::SearchedRepoForReleases => "Had to search content of all git tags due to lack of commit/path information in the package".into(),
            Issue::SearchedRepoForCommit => "Had to perform fuzzy search of the head branch due to lack of commit information in the package".into(),
            Issue::UsedHeadCommitAsFallback => "Could not find any matching commit in the repository. Used latest commit as a fallback. The results may be incorrect.".into(),
        }
    }
}

pub struct Comparator<'a> {
    repository_is_gone: bool,

    crate_name: &'a str, ver: &'a str,
    checkout_base_path: &'a Path,
    tarball: &'a [u8],
    sha1: Option<[u8; 20]>,
    path_in_repo: Option<Cow<'a, str>>,

    repository: Option<Repository>,
    submodules: HashMap<PathBuf, (String, [u8; 20], Option<Repository>)>,

    manifest_published: Option<Manifest>,
    manifest_orig: Option<Manifest>,

    report: Report,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct UsedRepo {
    /// Actual commit used
    #[serde(default, with = "hex")]
    pub sha1: [u8; 20],

    /// The sha1 is in the HEAD/main branch starting at this commit.
    /// If this commit is still in the HEAD/main, then sha1 is too.
    /// Not always checked.
    #[serde(default, with = "option_hex", skip_serializing_if = "Option::is_none")]
    pub reachable_from: Option<[u8; 20]>,

    /// Repo URL
    pub url: String,

    /// Location in the parent repo
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submodule_path: Option<String>,

    /// Location in the repo itself
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crate_path: Option<String>,

    /// Tag, if any matched
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Report {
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

    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct ReportResult<'a> {
    pub fatal_errors: Vec<&'a Issue>,
    pub has_a_good_tag: bool,
    pub all_files_verified: bool,
    pub cargo_lock_skipped: bool,
}

impl Report {
    pub fn push(&mut self, issue: Issue) {
        debug!("{}: {issue:?}", self.repos_used.get(0).map(|r| r.url.as_str()).unwrap_or("?"));
        self.issues.push(issue);
    }

    pub fn result(&self) -> ReportResult<'_> {
        let fatal_errors: Vec<_> = self.issues.iter().filter(|&i| i.is_fatal()).collect();
        let cargo_lock_skipped = self.issues.iter().any(|i| matches!(i, Issue::NotFoundInRepo(p) if p.as_os_str() == "Cargo.lock"));

        let has_a_good_tag = self.repos_used.get(0).is_some_and(|r| r.tag.is_some()) &&
            !self.issues.iter().any(|i| matches!(i, Issue::UsedHeadCommitAsFallback | Issue::SearchedRepoForCommit | Issue::SearchedRepoForReleases | Issue::PathInRepoNotDiscovered | Issue::PackageNotFoundInRepo| Issue::PackageNotFoundAtKnownPath | Issue::NoPathInPackage | Issue::NoMatchingTagForVer(_)));

        let all_files_verified = fatal_errors.is_empty() && self.verified_files > 0 && self.skipped_files <= 2 &&
            (self.tried_files == self.verified_files || (cargo_lock_skipped && self.tried_files == self.verified_files + 1));

        ReportResult {
            fatal_errors,
            has_a_good_tag,
            all_files_verified,
            cargo_lock_skipped,
        }
    }
}

impl<'a> Comparator<'a> {
    pub fn new(crate_name: &'a str, ver: &'a str, tarball: &'a [u8], path_in_repo: Option<&'a str>, sha1: Option<&'a [u8; 20]>, checkout_base_path: &'a Path) -> Self {
        Self {
            repository_is_gone: false,
            crate_name, ver,
            tarball,
            checkout_base_path,
            path_in_repo: path_in_repo.map(Cow::Borrowed),
            sha1: sha1.and_then(|s| s[..].try_into().ok()),
            repository: None,
            submodules: HashMap::default(),
            manifest_published: None,
            manifest_orig: None,
            report: Report {
                version: 13,
                repos_used: Vec::new(),
                issues: vec![],
                verified_files: 0,
                tried_files: 0,
                skipped_files: 0,
                created_at: Some(Utc::now()),
            }
        }
    }

    pub fn init(&mut self, repo_url: &Repo, stop: &AtomicU32) -> Result<(), UnarchiverError> {
        blocking::block_in_place(format_args!("repo-ck-{repo_url:?}"), move || {
            let res = self.get_repo(repo_url, stop);
            self.result_to_report(res)?;
            if self.repository_is_gone {
                return Ok(());
            }

            if stop.load(Acquire) > 0 {
                return Err(crate_git_checkout::Error::Aborted.into());
            }

            debug_assert!(self.sha1.is_some());
            let res = self.parse_gitmodules();
            self.result_to_report(res)?;
            Ok(())
        })
    }

    // TODO: recheck commit shas and path_in_repo by getting and comparing Cargo.toml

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
        let repo_path = git_repo.path();
        let mut remote = ConnectedRemote::new(&git_repo, "origin")?;

        if stop.load(Acquire) > 0 {
            return Err(crate_git_checkout::Error::Aborted.into());
        }

        // Search tags in the repo
        let refs = remote.ls()?;
        let ver_no_suffix = self.ver.split_once('+').map(|(v,_)| v).unwrap_or(self.ver);
        let ver_no_zero = ver_no_suffix.strip_suffix(".0");
        let mut tags_match_sha1 = false;
        let mut version_tag_found = false;
        let mut num_tags = 0;
        let mut refs: Vec<_> = refs.into_iter().filter_map(|(name, commit_id)| {
            debug!("{} refs {name} = {}", self.crate_name, hex::encode(commit_id));

            let name = name.strip_prefix("refs/tags/")?;
            num_tags += 1;

            // fuzzy logic to find most similar/relevant tag
            let mut fitness = 0u8;
            let sha_matches = self.sha1.is_some_and(|sha1| if commit_id == sha1 { fitness += 20; true } else { false });
            tags_match_sha1 |= sha_matches;

            let name = name.strip_prefix(self.crate_name).map(|r| {
                fitness += 4;
                r.trim_start_matches(|c:char| c.is_ascii_punctuation())
            }).unwrap_or_else(|| {
                if name.contains(self.crate_name) {
                    fitness += 2;
                }
                name
            });
            let name = name.strip_prefix('v').inspect(|_| fitness += 2).unwrap_or(name);
            let name = name.strip_suffix("^{}").inspect(|_| fitness += 1).unwrap_or(name); // fat git tags
            let tag_matches = if self.ver == name || ver_no_suffix == name { fitness += 1; true } else { name.starts_with(ver_no_suffix) };
            version_tag_found |= tag_matches;

            (tag_matches || sha_matches || name.contains(ver_no_suffix) || ver_no_zero.is_some_and(|z| z == name))
                .then_some((fitness, SmolStr::from(name), commit_id))
        }).take(400).collect();

        // if there are many tags, pick just few most fitting
        pick_top_n_unstable_by(&mut refs, 7, |a,b| b.0.cmp(&a.0));

        if version_tag_found {
            if let Some(sha1) = &self.sha1 {
                // If the package has a sha1, and tags for versions, there should be a match
                let tags_with_ver: Vec<_> = refs.iter().filter(|(_, tag_name, _)| tag_name.contains(ver_no_suffix)).collect();
                if !tags_with_ver.is_empty() && !tags_with_ver.iter().any(|(_,_, commit_id)| commit_id == sha1) {
                    self.report.push(Issue::TagWrongSha(tags_with_ver[0].1.as_str().into()));
                }
            }
        } else {
            self.report.push(Issue::NoMatchingTagForVer(ver_no_suffix.into()));
            debug!("No tag for {}@{ver_no_suffix} ({num_tags} total)", self.crate_name);
        }

        if !tags_match_sha1 {
            // Report on sha1 embedded by Cargo
            if let Some(sha1) = self.sha1 {
                self.report.push(Issue::NoMatchingTagForSha { sha1 });
            }
        } else if self.sha1.as_ref().is_some_and(|sha| refs.iter().any(|(.., oid)| oid == sha)) {
            // just fetch tags if they match
            fetch_shas.clear();
        }

        // Get commits of the relevant tags and sha1. It may fail due to a bad sha1.
        let mut fetch_tags: Vec<_> = refs.iter().map(|(_, name, _)| String::from(&**name)).collect();
        let fetch_res = blocking::block_in_place(format!("fetch {fetch_tags:?}"), || crate_git_checkout::fetch_repository(&mut remote, &CloneOptions {
            shallow_depth: (!fetch_shas.is_empty() || !fetch_tags.is_empty()).then_some(10),
            avoid_heavy_repos: false,
            deadline: Instant::now() + Duration::from_secs(60),
            fetch_tags: fetch_tags.clone(),
            fetch_shas,
            update: true,
        }, stop)).inspect_err(|e| self.report.push(Issue::FetchError(e.to_string())));

        if let Err(crate_git_checkout::Error::Git(e)) = fetch_res {
            if is_fatal_git_err(&e) {
                return Err(e.into());
            }

            // fetch could have failed due to a bad sha1, but if the sha1 wasn't the cause
            // then just try fetching everything
            if tags_match_sha1 || self.sha1.is_none() {
                fetch_tags.clear()
            }
            warn!("Fetching {} tags again due to previous error: {e}", fetch_tags.len());
            if let Err(e) = blocking::block_in_place("fetch2", || crate_git_checkout::fetch_repository(&mut remote, &CloneOptions {
                shallow_depth: None,
                avoid_heavy_repos: false,
                deadline: Instant::now() + Duration::from_secs(60),
                fetch_tags,
                fetch_shas: vec![],
                update: true,
            }, stop)) {
                // if git2 can't, try again with CLI git
                if !repo_path.exists() {
                    return Err(UnarchiverError::OtherGit("Repo dir not on disk".into()));
                }
                let status = std::process::Command::new("git")
                    .current_dir(repo_path)
                    .args(["fetch", "origin", "--filter=blob:limit=1m"])
                    .status();
                if !status.as_ref().is_ok_and(|s| s.success()) {
                    self.report.push(Issue::FetchError(e.to_string()));
                    if let Err(e) = status {
                        self.report.push(Issue::FatalError(format!("git CLI fallback: {e}")));
                    }
                }
            }
        }

        // now the repo should have the sha1 fetched, so it can be checked
        if let Some(sha1) = &self.sha1 {
            let maybe_commit = Oid::from_bytes(sha1).and_then(|oid| git_repo.find_commit(oid))
                .inspect_err(|e| debug!("sha1's commit == {e}"));
            let keep_the_sha = if let Ok(commit) = maybe_commit {
                match self.path_in_repo.as_deref() {
                    Some(path) => {
                        let tree = commit.tree().inspect_err(|e| debug!("bad tree of commit {sha1:?} == {e}"))?;
                        if tree.get_path(&Path::new(path).join("Cargo.toml")).is_ok() {
                            // TODO: check package name?
                            true
                        } else {
                            self.report.push(Issue::PackageNotFoundAtKnownPath);
                            false
                        }
                    },
                    None => true // keep the sha, search for the path later
                }
            } else {
                self.report.push(Issue::ShaNotFoundInRepo(*sha1));
                if tags_match_sha1 {
                    // if there's a correct tag, it's our fault we didn't get it
                    let _ = std::fs::remove_dir_all(repo_path);
                    return Err(UnarchiverError::OtherGit("Sha matches a tag, but is not in the fetched repo".into()));
                }
                false
            };
            if !keep_the_sha {
                refs.retain(|(_, tag_name, commit_id)| {
                    if commit_id == sha1 { // that shouldn't happen? but just in case refs[0] is used later
                        error!("bad tag? {tag_name}");
                    }
                    commit_id != sha1
                });
                self.sha1 = None;
            }
        }


        // last chance to quickly complete the data
        let mut fallback_path_in_repo = None;
        if self.sha1.is_none() || self.path_in_repo.is_none() {
            let mut any_packages = false;
            let mut matched_package = false;
            let mut matched_package_version = false;
            let candidate_refs = self.sha1.as_ref().into_iter().map(|sha| ("sha1", sha))
                .chain(refs.iter().map(|(_, name, oid)| (name.as_str(), oid)));
            for (debug_name, commit_id) in candidate_refs {
                let Ok(commit) = Oid::from_bytes(commit_id).and_then(|oid| git_repo.find_commit(oid)) else {
                    continue;
                };
                let (packages_found, _) = crate_git_checkout::find_manifests_in_tree(&git_repo, &commit, stop)?;
                let found_ver = packages_found.iter().filter(|&f| f.manifest.package.as_ref().is_some_and(|p| {
                    any_packages = true;
                    if p.name == self.crate_name {
                        matched_package = true;
                        if p.version.get().is_ok_and(|v| v == self.ver) {
                            fallback_path_in_repo = None; // will use exact
                            matched_package_version = true;
                            return true;
                        }
                        if fallback_path_in_repo.is_none() {
                            fallback_path_in_repo = Some(f.inner_path.clone());
                        }
                    }
                    false
                }))
                .min_by_key(|f| (
                    !self.path_in_repo.as_deref().is_some_and(|p| p == f.inner_path), // prefer match
                    f.inner_path.len() as u16 // prefer rootmost package to avoid tests
                ));

                if let Some(found_ver) = found_ver {
                    fallback_path_in_repo = None;
                    if self.sha1.is_none() {
                        debug!("Using sha1 from tag {debug_name} of {}", self.crate_name);
                        self.sha1 = found_ver.commit.as_bytes().try_into().ok();
                    }
                    if self.path_in_repo.is_none() {
                        self.path_in_repo = Some(found_ver.inner_path.clone().into());
                    }
                    self.report.push(Issue::SearchedRepoForReleases);
                    break;
                }
            }
            if matched_package && !matched_package_version {
                self.report.push(Issue::PackageVersionNotFoundInRepo);
            } else if !matched_package && any_packages {
                self.report.push(Issue::PackageNotFoundInRepo);
            } else {
                debug!("scaning of {} refs failed {any_packages} {matched_package} {matched_package_version}", refs.len());
            }
        }

        let mut reachable_from = None;

        // still no sha after checking tags, find commit by content similarity
        if !tags_match_sha1 && self.sha1.is_none() {
            std::thread::scope(|s| {
                info!("Using slow similarity search of the repo of {}", self.crate_name);
                let (tx, rx) = crossbeam_channel::bounded(4);
                let res = s.spawn(blocking::closure("git-hash-tarball", || {
                    let mut done = 0;
                    read_archive_files(self.tarball, self.crate_name, self.ver, |_, mut file, is_safe| {
                        if !is_safe || done > 300 {
                            return Ok(());
                        }
                        // code files and cargo.lock are better indicators than large blobs anyway
                        if file.size() < 1_000_000 {
                            let path = &*file.path()?;
                            // autogenerated won't be in the repo
                            if path.as_os_str() != ".cargo_vcs_info.json" && path.as_os_str() != "Cargo.toml" {
                                let mut buf = Vec::new();
                                file.read_to_end(&mut buf)?;
                                tx.send(buf).map_err(|_| crate_git_checkout::Error::Aborted)?;
                                done += 1;
                            }
                        }
                        Ok(())
                    }, stop)?;
                    drop(tx);
                    Ok::<_, UnarchiverError>(())
                }));

                let (start_oid, h) = history_iterator_from_head(&git_repo, &mut remote, stop)?;

                let hashes: HashSet<_> = rx.into_iter().map(|b| blob_hash(&b)).collect();
                res.join().map_err(|_| UnarchiverError::InternalError("panic"))??;

                debug!("{} tarball has {} unique hashable files", self.crate_name, hashes.len());
                if hashes.is_empty() {
                    return Err(UnarchiverError::OtherGit("no sha1 and no useful files in the tarball".into()));
                }

                let mut best_commit = None::<[u8; 20]>;
                let mut best_score = 0;
                let mut path_in_repo = None;

                let mut any_packages = false;
                let mut matched_package = false;
                for c in h.into_iter().take(1000) {
                    if stop.load(Acquire) > 0 {
                        return Err(crate_git_checkout::Error::Aborted.into());
                    }

                    if c.is_merge {
                        continue;
                    }
                    // TODO: bitmask may be faster?
                    let mut remaining = hashes.clone();
                    let new_score = self.check_commit_fitness(&git_repo, stop, &c.commit, &mut remaining)
                        .inspect_err(|_| debug!("Can't compute fitness"))?;
                    if new_score > best_score || remaining.is_empty() {
                        let (packages_found, _) = match crate_git_checkout::find_manifests_in_tree(&git_repo, &c.commit, stop) {
                            Ok(res) => res,
                            Err(err) => {
                                warn!("Can't get manifests from commit: {err}");
                                continue;
                            }
                        };
                        let found_ver = packages_found.into_iter().filter(|f| f.manifest.package.as_ref().is_some_and(|p| {
                            any_packages = true;
                            if p.name == self.crate_name {
                                matched_package = true;
                                if p.version.get().is_ok_and(|v| v == self.ver) {
                                    fallback_path_in_repo = None; // will use exact
                                    return true;
                                }
                                if fallback_path_in_repo.is_none() {
                                    fallback_path_in_repo = Some(f.inner_path.clone());
                                }
                            }
                            false
                        }))
                        .min_by_key(|f| (
                            !self.path_in_repo.as_deref().is_some_and(|p| p == f.inner_path), // prefer match
                            f.inner_path.len() as u16 // prefer rootmost package to avoid tests
                        ));

                        if let Some(found_ver) = found_ver {
                            path_in_repo = Some(found_ver.inner_path);
                            fallback_path_in_repo = None;
                            best_score = new_score;
                            best_commit = c.commit.id().as_bytes().try_into().ok();
                            if remaining.is_empty() {
                                debug!("Found perfect match");
                                break;
                            }
                        }
                    }
                }
                self.report.push(Issue::SearchedRepoForCommit);
                info!("Closest {} commit was {best_score}/{}", hashes.len(), self.crate_name);
                if let Some(sha1) = best_commit {
                    reachable_from = start_oid.as_bytes().try_into().ok();
                    self.sha1 = Some(sha1);
                    self.path_in_repo = path_in_repo.map(Cow::Owned);
                } else if matched_package {
                    self.report.push(Issue::PackageVersionNotFoundInRepo);
                } else if any_packages {
                    self.report.push(Issue::PackageNotFoundInRepo);
                }
                Ok(())
            })?;
        }

        let has_valid_sha1 = self.sha1.as_ref().and_then(|sha| Oid::from_bytes(sha).ok())
            .and_then(|oid| git_repo.find_commit(oid).inspect_err(|e| warn!("got sha for an invalid commit {oid}: {e}"))
                .ok()?.tree().inspect_err(|e| warn!("commit {oid} has bad tree: {e}")).ok())
            .is_some();
        if !has_valid_sha1 {
            if let Some(sha1) = self.sha1 {
                self.report.push(Issue::ShaNotFoundInRepo(sha1));
            }

            let commit = git_repo.head().and_then(|h| h.peel_to_commit())
                .or_else(|_| git_repo.find_reference("refs/heads/main")?.peel_to_commit())
                .or_else(|_| git_repo.find_reference("refs/heads/master")?.peel_to_commit())
                .or_else(|_| git_repo.find_reference("FETCH_HEAD")?.peel_to_commit())
                .inspect_err(|e| error!("repo has no main? {e} {repo_url:?}"))?;
            self.sha1 = commit.id().as_bytes().try_into().ok();
            reachable_from = self.sha1;
            self.report.push(Issue::UsedHeadCommitAsFallback);
        }

        let Some(sha1) = self.sha1 else {
            return Err(crate_git_checkout::Error::BrokenRepo.into());
        };

        let tag = refs.into_iter().find(|(_, _, commit_id)| commit_id == &sha1).map(|(_, tag_name, _)| tag_name.into());
        // if there's a nice tag, check if it's in the main branch
        if tag.is_some() && reachable_from.is_none() {
            let (start_oid, h) = history_iterator_from_head(&git_repo, &mut remote, stop)?;
            let mut checked = 0;
            if h.into_iter().any(|c| { checked += 1; c.commit.id().as_bytes() == sha1 }) {
                reachable_from = start_oid.as_bytes().try_into().ok();
                debug!("The commit is accesible from main branch, {checked} commits back");
            } else {
                self.report.push(Issue::ShaNotInHeadBranch(checked));
            }
        }
        drop(remote); // disconnect

        if self.path_in_repo.is_none() {
            self.report.push(Issue::PathInRepoNotDiscovered);

            if let Some(p) = fallback_path_in_repo {
                self.path_in_repo = Some(p.into());
            }
        }

        self.report.repos_used.push(UsedRepo {
            sha1,
            url: repo_url.canonical_git_url(),
            submodule_path: None,
            crate_path: self.path_in_repo.as_ref().map(|c| (**c).to_owned()),
            tag,
            reachable_from,
        });

        self.repository = Some(git_repo);

        Ok(())
    }

    fn check_commit_fitness(&self, git_repo: &Repository, stop: &AtomicU32, commit: &git2::Commit<'_>, hashes: &mut HashSet<[u8; 20]>) -> Result<u32, crate_git_checkout::Error> {
        let mut score = 0;
        let mut tree = commit.tree()?;
        if let Some(path) = self.path_in_repo.as_deref() {
            if let Ok(subtree) = tree.get_path(Path::new(path)).and_then(|e| e.to_object(git_repo)).and_then(|o| o.peel_to_tree()) {
                score += 2;
                tree = subtree;
            }
        }
        Ok(score + self.check_commit_tree_fitness(git_repo, stop, tree, hashes)?)
    }

    fn check_commit_tree_fitness(&self, git_repo: &Repository, stop: &AtomicU32, tree: Tree<'_>, hashes: &mut HashSet<[u8; 20]>) -> Result<u32, crate_git_checkout::Error> {
        let mut score = 0;
        for e in &tree {
            if hashes.is_empty() {
                break;
            }
            if stop.load(Acquire) > 0 {
                return Err(crate_git_checkout::Error::Aborted);
            }
            if (e.filemode() & 0o0120000) == 0o0120000 {
                continue; // symlink ;(
            }
            match e.kind() {
                Some(ObjectType::Tree) => {
                    score += self.check_commit_tree_fitness(git_repo, stop, e.to_object(&git_repo)?.peel_to_tree()?, hashes)?;
                },
                Some(ObjectType::Blob) => {
                    if hashes.remove(e.id().as_bytes()) {
                        score += 1;
                    }
                },
                _ => {}
            }
        }
        Ok(score)
    }


    pub fn check(mut self, stop: &AtomicU32) -> Result<Report, UnarchiverError> {
        blocking::block_in_place(format!("repo-ck-{}", self.crate_name), move || {
            if !self.repository_is_gone {
                let res = self.check_inner(stop);
                self.result_to_report(res)?;
            }
            info!("{}@{} {:#?}", self.crate_name, self.ver, self.report.result());
            Ok(self.report)
        })
    }

    fn result_to_report(&mut self, res: Result<(), UnarchiverError>) -> Result<(), UnarchiverError> {
        use crate_git_checkout::Error as E2;
        match res {
            ok @ Ok(_) => ok,
            Err(UnarchiverError::Checkout(E2::Git(e))) if e.class() == git2::ErrorClass::Http && e.code() == git2::ErrorCode::Auth  => {
                // remember this and don't retry
                self.repository_is_gone = true;
                self.report.push(Issue::RepositoryGone(format!("Can't checkout the repository. It's either gone or private: {e}")));
                Ok(())
            },
            Err(err @ (UnarchiverError::Timeout | UnarchiverError::InternalError(_) | UnarchiverError::Io(_) | UnarchiverError::Checkout(E2::Aborted | E2::Git(_) | E2::NoDiskSpace | E2::BrokenRepo))) => {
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
                Ok(())
            },
        }
    }

    fn check_inner(&mut self, stop: &AtomicU32) -> Result<(), UnarchiverError> {
        let (sender, files_in_tar) = crossbeam_channel::bounded(1);
        let mut tar_file_paths = Vec::new();
        std::thread::scope(move |s| {
            let name = self.crate_name;
            let ver = self.ver;
            let archive = self.tarball;
            let t = s.spawn(blocking::closure("git-untarball", move || {
                // gunzips on a thread
                read_archive_files(archive, name, ver, move |prefix, file, _is_safe| {
                    let path = file.path()?;
                    let Ok(rel_path) = path.strip_prefix(prefix).map(PathBuf::from) else {
                        return Err(UnarchiverError::InvalidPath("not in crate dir", path.into_owned()));
                    };

                    let size = file.size();
                    let file_data = if size < MAX_FILE_SIZE {
                        let mut buf = Vec::with_capacity(size as _);
                        file.take(size+1).read_to_end(&mut buf)?;
                        Some(buf)
                    } else {
                        None
                    };
                    sender.send((file_data, size, rel_path)).map_err(|_| crate_git_checkout::Error::Aborted.into())
                }, stop)
            }));

            let (ref repository, sha1) = self.repository.take().zip(self.sha1.as_ref()).ok_or(UnarchiverError::InternalError("no repo?"))?;
            let commit_tree = repository.find_commit(Oid::from_bytes(sha1)?)?.tree()?;

            for (file_data, size, tar_rel_path) in files_in_tar {
                if stop.load(Acquire) > 0 {
                    return Err(crate_git_checkout::Error::Aborted.into());
                }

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

                    if size > MAX_CARGO_TOML_SIZE {
                        self.report.push(Issue::FileTooLarge(tar_rel_path.clone()));
                    }
                    if self.manifest_published.is_some() {
                        self.report.push(Issue::ManifestParsingError("Duplicate Cargo.toml?".into()));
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
                    if self.manifest_orig.is_some() {
                        self.report.push(Issue::ManifestParsingError("Duplicate Cargo.toml.orig?".into()));
                    }
                    if size > MAX_CARGO_TOML_SIZE {
                        self.report.push(Issue::FileTooLarge(tar_rel_path.clone()));
                    }

                    // orig manifest may require a workspace, so allow parsing to fail
                    self.manifest_orig = Manifest::from_slice(&file_data).map_err(|e| {
                        for e in anyhow::Error::from(e).chain() {
                            self.report.push(Issue::ManifestParsingError(format!("Cargo.toml.orig parse error: {e}")));
                        }
                    }).ok().map(|mut manif| {
                        if let Err(e) = manif.complete_from_abstract_filesystem::<cargo_toml::Value, _>(GitFS {
                            root: &commit_tree,
                            current_dir: Path::new(self.path_in_repo.as_deref().unwrap_or_default()),
                            repo: &repository,
                        }, None) {
                            for e in anyhow::Error::from(e).chain() {
                                self.report.push(Issue::ManifestParsingError(format!("Cargo.toml.orig workspace error: {e}")));
                            }
                        }
                        manif
                    });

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
                        // check if it's a file in the root of the crate
                        if let Some(expected_file_name) = expected_repo_path.file_name().filter(|&f| f == expected_repo_path.as_os_str()) {
                            if let Some(package) = self.manifest_published.as_ref().and_then(|m| m.package.as_ref()) {
                                let fixup_paths = [
                                    package.readme.get().ok().and_then(|r| r.as_path())
                                        .filter(|p| p.components().any(|c| matches!(c, Component::ParentDir))),
                                    package.license_file.as_ref().and_then(|l| l.get().ok().map(|p| p.as_path()))
                                        .filter(|p| p.components().any(|c| matches!(c, Component::ParentDir))),
                                ];
                                for fixup_path in fixup_paths.into_iter().flatten() {
                                    // Cargo moves ../../README to /README, and case-insensitive fs can cause case change to value in Cargo.toml
                                    // https://github.com/rust-lang/cargo/issues/13722
                                    if let Some(fixup_file_name) = fixup_path.file_name().filter(|f| f.eq_ignore_ascii_case(expected_file_name)) {
                                        self.report.push(Issue::CargoMovedFile(fixup_path.into()));
                                        if let Ok(entry) = Self::get_path_with_symlinks(&commit_tree, repository, fixup_file_name.as_ref()) {
                                            debug!("Correcting path {expected_repo_path:?} + {fixup_path:?} = /{fixup_file_name:?}");
                                            break 'found_entry (repository, Some(entry));
                                        }
                                        break;
                                    }
                                }
                            }
                        }

                        for s_path in expected_repo_path.ancestors().skip(1) {
                            let Some((s_url, s_sha, s_repo)) = self.submodules.get_mut(s_path) else {
                                continue;
                            };
                            let Ok(in_submodule_path) = expected_repo_path.strip_prefix(s_path) else {
                                continue; // should not happen
                            };
                            let s_repo = match s_repo {
                                Some(r) => r,
                                None => {
                                    info!("Cloning submodule {s_url} @ {}", s_path.display());
                                    if self.report.repos_used.len() > 15 {
                                        return Err(UnarchiverError::OtherGit(format!("Too many submodules")));
                                    }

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
                                        tag: None,
                                        url: s_repo_url.canonical_git_url(),
                                        submodule_path: Some(s_path.as_os_str().to_string_lossy().into_owned()),
                                        crate_path: None,
                                        reachable_from: None,
                                    });
                                    s_repo.get_or_insert(new_repo)
                                },
                            };
                            let submodule = s_repo.find_commit(Oid::from_bytes(&s_sha[..])?)?.tree()?;
                            break 'found_entry (&*s_repo, Self::get_path_with_symlinks(&submodule, repository, in_submodule_path).ok());
                        }
                        debug!("not found in repo at {expected_repo_path:?}: {err} {:?}", err.source());
                        (repository, None)
                    }
                };

                if let Some(entry) = &matching_entry {
                    if let Some(issue) = Self::check_path(entry_repository, entry, &file_data, &tar_rel_path)? {
                        if tar_rel_path != expected_repo_path {
                            info!("Checked remapped path tar {tar_rel_path:?} => repo {expected_repo_path:?}");
                        }
                        self.report.push(issue);
                        if self.report.issues.len() > 100 {
                            self.report.push(Issue::TooManyErrors);
                            break;
                        }
                    } else {
                        self.report.verified_files += 1;
                        continue;
                    }
                }

                let oid = Oid::from_bytes(&blob_hash(&file_data[..]))?;
                if let Err(e) = entry_repository.find_blob(oid) {
                    if matching_entry.is_none() { // already reported difference
                        debug!("{tar_rel_path:?} not in repo at all: {e}");
                        self.report.push(Issue::NotFoundInRepo(if tar_rel_path == Path::new("Cargo.toml.orig") { "Cargo.toml".into() } else { tar_rel_path }));
                    }
                } else {
                    self.report.push(Issue::FoundInRepoButNotAtPath(expected_repo_path));
                }
            }

            if let Some(manif) = &mut self.manifest_published {
                // Required by autobins, etc.
                if let Err(e) = manif.complete_from_abstract_filesystem::<cargo_toml::Value, _>(&PathsFs { tar_file_paths }, None) {
                     self.report.push(Issue::ManifestParsingError(e.to_string()));
                }
            }

            if let Err(issue) = self.compare_manifests() {
                self.report.push(issue);
            }
            t.join().unwrap()
        })
    }


    fn compare_manifests(&mut self) -> Result<(), Issue> {
        let mpub = self.manifest_published.take().ok_or(Issue::ManifestCargoMissing)?;
        let morig = self.manifest_orig.take().ok_or(Issue::ManifestOrigMissing)?;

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

        let missing = BTreeMap::new();
        let all_the_deps = [
            // crates-io crates don't care about dev deps
            (&mpub.dependencies, &morig.dependencies),
            (&mpub.build_dependencies, &morig.build_dependencies)
        ].into_iter()
            .chain(mpub.target.iter().flat_map(|(t, deps)| {
                let orig_deps = morig.target.get(t);
                [
                    (&deps.dependencies, orig_deps.map(|o| &o.dependencies).unwrap_or(&missing)),
                    (&deps.build_dependencies, orig_deps.map(|o| &o.build_dependencies).unwrap_or(&missing)),
                ]
            }));

        for (pub_deps, orig_deps) in all_the_deps {
            for (key, pub_dep) in pub_deps {
                let Ok(pub_req) = pub_dep.try_req() else {
                    self.report.push(Issue::MismatchedDependency(format!("'{key}' uses workspace inheritance even on crates.io")));
                    continue;
                };
                // this is assymetric, it's OK to have fewer deps in the published crate (Cargo will drop path/git deps)
                let Some(orig_dep) = orig_deps.get(key) else {
                    self.report.push(Issue::MismatchedDependency(format!("'{key}' is missing in the original Cargo.toml")));
                    continue;
                };
                let Ok(orig_req) = orig_dep.try_req() else {
                    self.report.push(Issue::MismatchedDependency(format!("'{key}' uses workspace inheritance, but the root workspace is not available")));
                    continue;
                };
                let pub_pkg = pub_dep.package().unwrap_or(key);
                let orig_pkg = orig_dep.package().unwrap_or(key);
                if pub_pkg != orig_pkg {
                    self.report.push(Issue::MismatchedDependency(format!("'{key}' uses different packages: '{pub_pkg}' vs '{orig_pkg}'")));
                    continue;
                }
                if pub_req != orig_req && orig_req != "*" {
                    self.report.push(Issue::MismatchedDependency(format!("'{key}' uses different versions: '{pub_req}' vs '{orig_req}'")));
                    continue;
                }
            }
        }

        let ppub = mpub.package.as_ref().ok_or(Issue::ManifestWithoutPackage)?;
        if ppub.workspace.is_some() {
            return Err(Issue::ManifestParsingError("crates.io package has a workspace".into()));
        }

        let porig = mpub.package.as_ref().ok_or(Issue::ManifestWithoutPackage)?;
        if ppub.name != porig.name {
            return Err(Issue::MismatchedPackage("package.name".into()));
        }

        if ppub.version != porig.version {
            return Err(Issue::MismatchedPackage("package.version".into()));
        }

        if ppub.repository != porig.repository {
            return Err(Issue::MismatchedPackage("package.repository".into()));
        }

        if ppub.links != porig.links {
            return Err(Issue::MismatchedPackage("package.links".into()));
        }

        if ppub.build != porig.build {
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
        if entry.kind().is_some_and(|k| k == ObjectType::Commit) {
            return Ok(Some(Issue::BrokenSubmodulePath(tarball_path.into())));
        }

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
        let (repository, sha1) = self.repository.as_ref().zip(self.sha1.as_ref()).ok_or(UnarchiverError::InternalError("no repo"))?;

        let commit_tree = repository.find_commit(Oid::from_bytes(sha1)?)?.tree()?;

        let Some(gitmodules) = commit_tree.get_name(".gitmodules") else {
            return Ok(());
        };

        let gitmodules = gitmodules.to_object(repository)?.peel_to_blob()?;
        let gitmodules = gitmodules.content();
        if gitmodules.len() > 20_000 {
            return Err(UnarchiverError::OtherGit(format!(".gitmodules {}B", gitmodules.len())))
        }
        debug!("Got submodules: {}", String::from_utf8_lossy(gitmodules));

        let config = gix_config::File::default();
        let s = gix_submodule::File::from_bytes(gitmodules, None, &config).map_err(|e| UnarchiverError::OtherGit(e.to_string()))?;
        for name in s.names().take(200) {
            let mut url = s.url(name).map_err(|e| UnarchiverError::OtherGit(e.to_string()))?.to_string();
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
                            if url.starts_with(['.','/']) { // submodule url can be a relative path! relative to parent repo URL!
                                if let Some(root_repo) = self.report.repos_used.get(0) {
                                    url = crate_git_checkout::join_path(root_repo.url.as_str().trim_end_matches(".git"), Path::new(&url)).to_string_lossy().into_owned();
                                    info!("Used relative submodule URL for {name} -> {url}");
                                }
                            }
                            let r = Repo::new(&url).map_err(|e| UnarchiverError::OtherGit(e.to_string()))?;
                            new.insert((r.canonical_git_url(), commit_hash, None));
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
            let link_path = Path::new(std::str::from_utf8(link.content()).map_err(|_| UnarchiverError::InvalidSymlink(path.into()))?);
            if link_path.is_absolute() {
                return Err(UnarchiverError::InvalidSymlink(link_path.into()));
            }
            let joined_path = crate_git_checkout::join_path(path.parent().unwrap_or(path), link_path);
            info!("Following symlink {path:?} -> {link_path:?} = {joined_path:?}");
            let new_entry = tree.get_path(&joined_path).map_err(|e| {
                debug!("Bad symlink: {e}");
                UnarchiverError::InvalidSymlink(joined_path.into())
            })?;
            if (new_entry.filemode() & 0o0120000) == 0o0120000 {
                return Err(UnarchiverError::InvalidSymlink(link_path.into()));
            }
            return Ok(new_entry);
        }
        Ok(entry)
    }
}

fn history_iterator_from_head<'r>(git_repo: &'r Repository, remote: &mut ConnectedRemote<'r>, stop: &AtomicU32) -> Result<(Oid, crate_git_checkout::HistoryIter<'r>), UnarchiverError> {
    blocking::block_in_place("unshallow", move || {
    let default_branch = remote.default_branch()?;
    debug!("def branch is {default_branch}");

    let commit_ref_maybe = git_repo.find_reference(&default_branch).and_then(|h| h.peel_to_commit());
    if git_repo.is_shallow() || commit_ref_maybe.is_err() {
        // unshallow to have history to search
        // TODO: --filter=blob:none would be great
        crate_git_checkout::fetch_repository(remote, &CloneOptions {
            shallow_depth: None,
            avoid_heavy_repos: true,
            deadline: Instant::now() + Duration::from_secs(60),
            fetch_tags: vec![],
            fetch_shas: vec![],
            update: true
        }, stop).inspect_err(|e| warn!("can't unshallow? {e}"))?;
    }

    let commit_ref = commit_ref_maybe
        .or_else(|_| git_repo.find_reference(&default_branch)?.peel_to_commit())
        .or_else(|_| git_repo.head()?.peel_to_commit())
        .or_else(|_| git_repo.find_reference("FETCH_HEAD")?.peel_to_commit())
        .inspect_err(|e| error!("expected repo to be unshallow {e}"))?;

    Ok((commit_ref.id(), crate_git_checkout::HistoryIter::new(commit_ref)))
    })
}

fn is_fatal_git_err(e: &GitError) -> bool {
    match e.class() {
        git2::ErrorClass::Ssl => true,
        git2::ErrorClass::Http if e.code() == git2::ErrorCode::Auth => true, // that's github's 404
        _ => {
            debug!("{e:?} {e} may be recoverable?");
            false
        },

    }
}

pub struct CompareDb {
    root_path: PathBuf,
}

impl CompareDb {
    pub fn new(root_path: PathBuf) -> Self {
        Self { root_path }
    }

    fn path(&self, crate_name: &str, crate_version: &str) -> io::Result<PathBuf> {
        if !mundne_path(crate_name) || !mundne_path(crate_version) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(self.root_path.join(format!("_{crate_name}@{crate_version}.json")))
    }

    pub fn report_for(&self, crate_name: &str, crate_version: &str) -> io::Result<Report> {
        let data = std::fs::read(self.path(crate_name, crate_version)?)?;
        serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn save_report_for(&self, report: &Report, crate_name: &str, crate_version: &str) -> io::Result<()> {
        let data = serde_json::to_vec(report).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        std::fs::write(self.path(crate_name, crate_version)?, data)
    }
}

fn mundne_path(p: &str) -> bool {
    p.as_bytes().iter().all(|&b| {
        b >= b' ' && b != b'/' && b != b'\\' && b != b':' && b != b'"' && b < 127
    })
}

struct PathsFs {
    tar_file_paths: Vec<String>,
}

impl AbstractFilesystem for PathsFs {
    fn file_names_in(&self, rel_path: &str) -> Result<StdHashSet<Box<str>>, io::Error> {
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
