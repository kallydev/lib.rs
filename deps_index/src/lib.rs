#![allow(clippy::len_without_is_empty)]

mod index;
pub use index::*;
use rich_crate::Origin;
use triomphe::Arc;
use std::path::PathBuf;

mod deps_stats;
mod index_of_git_crates;
pub use crates_index::Crate as CratesIndexCrate;
pub use crates_index::Version as CratesIndexVersion;
pub use deps_stats::*;

#[derive(Debug, Clone, thiserror::Error)]
pub enum DepsErr {
    #[error("crate not found: {0:?}")]
    CrateNotFound(Origin),
    #[error("crate {0} not found in repo {1}")]
    CrateNotFoundInRepo(Box<str>, Box<str>),
    #[error("crate is not a package: {0:?}")]
    NotAPackage(Origin),

    #[error("Error when parsing verison of {}", _0)]
    SemverParsingError(String),
    #[error("Stopped")]
    Stopped,
    #[error("Deps stats timeout")]
    DepsNotAvailable,
    #[error("Crates index: {0}")]
    Crates(String),
    #[error("Crates index err")]
    CratesIndex(#[source] Arc<crates_index::Error>),
    #[error("Index is empty or parsing failed")]
    IndexBroken,
    #[error("Error in git index file {0:?}: {1}")]
    LocalGitIndexFile(PathBuf, String),
    #[error("Git crate {0:?} can't be indexed, because it's not on the list")]
    GitCrateNotAllowed(Origin),

    #[error("No versions found that match given semver requirement {}", _0)]
    NoVersionsMatched(String),
}
