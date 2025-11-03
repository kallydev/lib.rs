use anyhow::Context;
use crate_db::builddb::ClippyDb;
use crates_index::{DependencyKind, Version};
use kitchen_sink::CratesIoIndexLookup;
use kitchen_sink::KitchenSink;
use kitchen_sink::running;
use kitchen_sink::{Origin, RichCrate};
use kitchen_sink::{SemVer, VersionReq};
use log::{debug, info, warn};
use rand::Rng;
use rand::rngs::SmallRng;
use tokio::time::Instant;
use std::cell::RefCell;
use std::time::Duration;
use util::FxHashMap as HashMap;
use util::FxHashSet as HashSet;
use util::{CowAscii, SmolStr};

pub(crate) struct CrateToRun {
    pub krate: RichCrate,
    pub version: SemVer,
}

pub(crate) struct Batch<'a> {
    pub(crate) batch: HashMap<SmolStr, CrateToRun>,
    pub(crate) links: HashSet<SmolStr>,
    pub(crate) clippy_db: &'a ClippyDb,
    pub(crate) kitchen_sink: &'a KitchenSink,
    pub(crate) lookup: &'a CratesIoIndexLookup,
    pub(crate) already_tried: HashSet<SmolStr>,
    // adding deps searches same things a lot
    pub(crate) already_tried_ver: HashSet<String>,
    pub(crate) built_versions: HashMap<SmolStr, SemVer>,
    pub(crate) built_versions_nightly: HashMap<SmolStr, SemVer>,

    pub(crate) rng: SmallRng,

    pub borked: HashSet<SmolStr>,
}

#[derive(Debug)]
pub(crate) enum AddResult {
    Added(Origin),
    Done,
    Incompatible,
    Dupe,
    Sucks,
}

impl Batch<'_> {
    pub(crate) async fn add_one(&mut self, crate_version: &Version) -> Result<AddResult, anyhow::Error> {
        running()?;

        if self.borked.contains(crate_version.name()) {
            return Ok(AddResult::Incompatible);
        }

        if self.already_tried.contains(crate_version.name()) {
            return Ok(AddResult::Dupe);
        }

        if self.can_add_to_batch(crate_version).is_none() {
            return Ok(AddResult::Incompatible);
        }

        let origin = Origin::from_crates_io_name(crate_version.name());
        let rank = self.kitchen_sink.crate_ranking_for_builder(&origin).unwrap_or(0.3);
        if rank < self.rng.random_range(0.1..0.4) {
            return Ok(AddResult::Sucks);
        }

        if !self.already_tried_ver.insert(format!("{}-{}", crate_version.name(), crate_version.version())) {
            return Ok(AddResult::Dupe);
        }

        let version = SemVer::parse(crate_version.version())?;
        if self.clippy_db.version_built(&origin)?.is_some_and(|old| old >= version) {
            debug!("{}@{version} already done", crate_version.name());
            return Ok(AddResult::Done);
        }

        let krate = self.kitchen_sink.rich_crate_async(&origin).await?;

        if !self.already_tried.insert(crate_version.name().into()) {
            return Ok(AddResult::Dupe);
        }

        if self.rng.random_bool(0.9) {
            let krate_ver = self.kitchen_sink.rich_crate_version_stale_is_ok(&origin, Instant::now() + Duration::from_secs(4)).await?;
            if krate_ver.category_slugs().iter().any(|s| s == "cryptography::cryptocurrencies") {
                return Ok(AddResult::Sucks);
            }
        }

        info!("https://lib.rs/compat/{}#{version} needs to be built", crate_version.name());

        if let Some(l) = crate_version.links() {
            self.links.insert(l.into());
        }
        self.batch.insert(krate.name().into(), CrateToRun { krate, version });

        self.add_dependencies(crate_version).await?;

        Ok(AddResult::Added(origin))
    }

    pub(crate) async fn add_dependencies(&mut self, crate_version: &Version) -> Result<(), anyhow::Error> {
        for dep in crate_version.dependencies().iter().filter(|d| d.kind() != DependencyKind::Dev && !d.is_optional() && d.target().is_none()).take(50) {
            if self.batch.contains_key(dep.crate_name()) {
                continue;
            }
            if let Some(c) = self.lookup.get(&dep.crate_name().as_ascii_lowercase()) {
                let req = VersionReq::parse(dep.requirement())?;
                if let Some(dep_ver) = c.versions().iter().rev().take(50).find(|&v| !v.is_yanked() && v.version().parse().ok().is_some_and(|v| req.matches(&v))) {
                    match Box::pin(self.add_one(dep_ver)).await {
                        Ok(AddResult::Added(_)) => {
                            debug!("Added dependency https://lib.rs/crates/{}#{}", dep_ver.name(), dep_ver.version());
                        },
                        Ok(AddResult::Dupe | AddResult::Sucks) => {},
                        Ok(_reason) => {
                            // info!("Skipped dep https://lib.rs/crates/{}#{}, because {reason:?}", dep_ver.name(), dep_ver.version());
                            Box::pin(self.add_dependencies(dep_ver)).await.context("Can't add deps recursively")?;
                        },
                        Err(e) => warn!("Can't add dep https://lib.rs/crates/{} to batch: {e}", dep_ver.name()),
                    }
                }
            }
            if self.batch.len() > 150 {
                break;
            }
        }
        Ok(())
    }

    pub(crate) async fn add(&mut self, crate_version: &Version) -> Result<bool, anyhow::Error> {
        let AddResult::Added(origin) = self.add_one(crate_version).await? else {
            return Ok(false);
        };

        // proc macros need a user
        if (self.batch.len() < 30 || is_a_proc_macro(crate_version))
            && let Some(rev) = self.kitchen_sink.index()?.deps_stats()?.crates_io_full_dependents_stats_of(&origin) {
                let self_mut = RefCell::new(self);
                // adding influences selecting, so add some first
                for try_size in [2, 30] {
                    let mut candidates: Vec<_> = rev.rev_dep_names_default.iter()
                        .take(150)
                        .filter_map(|rev_name| {
                            self_mut.borrow().lookup.get(&rev_name.as_ascii_lowercase())
                        })
                        .filter_map(|rev| {
                            // take few latest to avoid linearly searching and parsing too much
                            rev.versions().iter().rev().take(20).filter(|&v| {
                                // don't add sys crates, they're too hard to build
                                if v.is_yanked() || v.links().is_some() || v.dependencies().iter().any(|d| d.name().ends_with("-sys")) {
                                    return false;
                                }
                                true
                            }).take(5).find_map(|v| {
                                let new_deps = self_mut.borrow_mut().can_add_to_batch(v)?;
                                Some((new_deps, v))
                            })
                        })
                        .take(try_size)
                        .collect();
                    candidates.sort_by_key(|c| c.0);
                    candidates.truncate(try_size / 2);

                    for (_, parent) in candidates {
                        let res = self_mut.borrow_mut().add_one(parent).await;
                        match res {
                            Ok(AddResult::Added(_)) => {
                                debug!("Added parent {}@{}", parent.name(), parent.version());
                            },
                            Ok(reason) => debug!("Skipped parent {}@{}, because {reason:?}", parent.name(), parent.version()),
                            Err(e) => warn!("Can't add {} to batch: {e}", parent.name()),
                        }
                    }
                }
            }
        Ok(true)
    }

    // true if some, returns number of new direct deps it will cost
    pub(crate) fn can_add_to_batch(&self, crate_version: &Version) -> Option<usize> {
        if self.batch.contains_key(crate_version.name()) || self.already_tried.contains(crate_version.name()) || self.borked.contains(crate_version.name()) {
            return None;
        }

        if matches!(crate_version.name(), "syn" | "quote" | "proc-macro-error" | "proc-macro2") {
            return None;
        }

        if let Some(l) = crate_version.links()
            && self.links.contains(l) {
                return None;
            }

        let mut new_deps = 0;
        let can = crate_version.dependencies().iter()
            .filter(|&d| d.kind() != DependencyKind::Dev) // even optional ones must match
            .take(1000)
            .filter_map(|d| {
                new_deps += 1;
                let existing = self.batch.get(d.crate_name())?;
                new_deps -= 1;
                let req = d.requirement();
                if req.starts_with('=') || req.contains(',') {
                    new_deps += 2; // increase cost of problematic requirements
                }
                Some((existing, req.parse::<VersionReq>().ok()?))
            })
            .all(|(existing, req)| req.matches(&existing.version));

        can.then_some(new_deps)
    }

    pub(crate) fn take(&mut self) -> Vec<CrateToRun> {
        self.already_tried_ver.clear();
        self.links.clear();
        self.batch.drain().map(|(_, v)| v).collect()
    }
}

pub(crate) fn is_a_proc_macro(crate_version: &Version) -> bool {
    crate_version.name().contains("derive") || crate_version.name().contains("proc-macro") ||
        crate_version.dependencies().iter().any(|d| d.crate_name().starts_with("proc-macro"))
}
