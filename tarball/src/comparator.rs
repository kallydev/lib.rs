use log::debug;
use serde::Serialize;
use crate::{read_sanitized_archive_files, UnarchiverError, MAX_FILE_SIZE};
use crate_git_checkout::{Oid, Repository};
use std::{borrow::Cow, io::Read, path::{Path, PathBuf}, sync::atomic::AtomicU32};


#[derive(Serialize)]
pub enum Issue {
    NoSha1InPackage,
    NoPathInPackage,
    NoMatchingTag,
    PackageNotFoundInRepo,
    PackageVersionNotFoundInRepo,
    SearchedRepoForReleases,
    FileTooLarge(PathBuf),
    TarSizeInvalid(PathBuf),
    NotFoundInRepo(PathBuf),
    FoundInRepoButNotAtPath(PathBuf),
    FileDiffersFromRepo(PathBuf),
    /// Tag is misleading, doesn't match expected sha1
    TagWrongSha(String),
    FatalError(String),
}

#[derive(Serialize)]
pub struct Comparator<'a> {
    crate_name: &'a str, ver: &'a str,
    sha1: Option<[u8; 20]>,
    path_in_repo: Option<Cow<'a, str>>,

    pub issues: Vec<Issue>, // TODO: handle Result too
    verified_files: usize,
    tried_files: usize,
}

impl<'a> Comparator<'a> {
    pub fn new(crate_name: &'a str, ver: &'a str, path_in_repo: Option<&'a str>, sha1: Option<&'a [u8; 20]>,) -> Self {
        Self {
            crate_name, ver,
            path_in_repo: path_in_repo.map(Cow::Borrowed),
            issues: vec![],
            sha1: sha1.and_then(|s| s[..].try_into().ok()),
            verified_files: 0,
            tried_files: 0,
        }
    }

    pub fn check(&mut self, archive: &[u8], checkout: &Repository, stop: &AtomicU32) -> Result<(), UnarchiverError> {
        if self.path_in_repo.is_none() || self.sha1.is_none() {
            if self.sha1.is_none() {
                self.issues.push(Issue::NoSha1InPackage);
            }

            if self.path_in_repo.is_none() {
                self.issues.push(Issue::NoPathInPackage);
            }

            let mut packages_found = crate_git_checkout::find_versions(&checkout, self.crate_name, stop)?;
            if let Some(mut found) = packages_found.remove(self.crate_name) {
                if let Some(found_ver) = found.remove(self.ver) {
                    self.sha1 = Some(found_ver.commit);
                    self.path_in_repo = Some(found_ver.inner_path.into());
                    self.issues.push(Issue::SearchedRepoForReleases);
                } else {
                    self.issues.push(Issue::PackageVersionNotFoundInRepo);
                }
            } else {
                self.issues.push(Issue::PackageNotFoundInRepo);
            }
        }

        let mut tags = crate_git_checkout::tags(&checkout, self.crate_name)?;
        if let Some(sha1) = self.sha1 {
            tags.retain(|(t, c)| {
                let matches = c.as_ref().ok().is_some_and(|c| c.id().as_bytes() == sha1);
                if !matches && (t == self.ver || t.strip_prefix('v').is_some_and(|t| t == self.ver)) {
                    self.issues.push(Issue::TagWrongSha(t.to_string()));
                }
                matches
            });
            if tags.is_empty() {
                self.issues.push(Issue::NoMatchingTag);
            }
            debug!("Found matching tags: {tags:?} for v{}", self.ver);
        } else {
            let ver = self.ver;
            let crate_name = self.crate_name;
            let ver_no_suffix = ver.split_once('+').map(|(p, _)| p);
            let found = tags.into_iter().find(move |(tag, _c)| {
                // support "package/v1.2" in monorepos
                let tag = tag.strip_prefix(crate_name).map(|t| t.trim_start_matches(|c: char| c.is_ascii_punctuation())).unwrap_or(tag);
                let tag = tag.strip_prefix('v').unwrap_or(tag);
                tag == ver || ver_no_suffix.is_some_and(move |ver| tag == ver)
            });
            if let Some((tag_name, commit)) = found {
                let oid = commit?.id();
                self.sha1 = oid.as_bytes().try_into().ok();
                debug!("Found tag matching ver {tag_name}");
            }
        }


        let (sender, files_in_tar) = crossbeam_channel::bounded(1);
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

            let commit_tree = if let Some(sha1) = self.sha1 {
                checkout.find_commit(Oid::from_bytes(&sha1).map_err(git2err)?).map_err(git2err)?.tree().map_err(git2err)?
            } else {
                // TODO: set sha1 here
                checkout.head().map_err(git2err)?.peel_to_tree().map_err(git2err)?
            };

            for (file_data, size, mut rel_path) in files_in_tar {
                if rel_path.as_os_str() == ".cargo_vcs_info.json" && size < 1000 {
                    continue; // TODO: parse?
                }

                if rel_path.as_os_str() == "Cargo.toml" && size < 10000 {
                    continue; // TODO: verify it matches .orig?
                }

                self.tried_files += 1;

                let Some(file_data) = file_data else {
                    self.issues.push(Issue::FileTooLarge(rel_path));
                    continue;
                };
                if file_data.len() != size as usize {
                    self.issues.push(Issue::TarSizeInvalid(rel_path));
                    continue;
                }
                if rel_path.as_os_str() == "Cargo.toml.orig" {
                    rel_path = "Cargo.toml".into();
                }

                let expected_path = if let Some(p) = &self.path_in_repo {
                    Path::new(&**p).join(&rel_path)
                } else {
                    rel_path.clone()
                };

                match commit_tree.get_path(&expected_path) {
                    Ok(entry) => {
                        let obj = entry.to_object(checkout).map_err(git2err)?;
                        let blob = obj.peel_to_blob().map_err(git2err)?;
                        let repo_bytes = blob.content();
                        if repo_bytes == file_data {
                            self.verified_files += 1;
                            continue;
                        }
                        self.issues.push(Issue::FileDiffersFromRepo(rel_path.clone()));
                    },
                    Err(e) => {
                        debug!("not found in repo at {expected_path:?}: {e}");
                    }
                }

                let git_blob_hash = blob_hash(&file_data[..]);
                let oid = Oid::from_bytes(&git_blob_hash).map_err(git2err)?;
                if let Err(e) = checkout.find_blob(oid) {
                    debug!("{rel_path:?} not in repo at all: {e}");
                    self.issues.push(Issue::NotFoundInRepo(rel_path));
                } else {
                    self.issues.push(Issue::FoundInRepoButNotAtPath(expected_path));
                }
            }
            t.join().unwrap()
        })
    }
}

fn git2err(e: crate_git_checkout::GitError) -> UnarchiverError {
    UnarchiverError::Checkout(crate_git_checkout::Error::Git(e))
}

fn blob_hash(data: &[u8]) -> [u8; 20] {
    use sha1::{Sha1, Digest};
    let mut hasher = Sha1::new();

    hasher.update(format!("blob {}\0", data.len()).as_bytes());
    hasher.update(data);
    hasher.finalize().into()
}
