use log::{error, info};
use parking_lot::Mutex;
use parse_cfg::Target;
use rayon::prelude::*;
use rich_crate::Origin;
use rusqlite::*;
use semver::Version as SemVer;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::num::Saturating;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::path::Path;
use std::sync::LazyLock as Lazy;
use util::{FxHashMap as HashMap, SmolStr};

// Templates for some common platform's cfgs to include deps that are likely to be relevant
static LINUX_PROPS: Lazy<HashMap<&str, &[&str]>> = Lazy::new(|| [
    ("panic",  &["unwind"][..]),
    ("target_arch",  &["x86_64"]),
    ("target_endian",  &["little"]),
    ("target_env",  &["gnu"]),
    ("target_family",  &["unix"]),
    ("target_feature",  &["fxsr", "sse", "sse2"]),
    ("target_has_atomic",  &["8", "16", "32", "64", "ptr"]),
    ("target_os",  &["linux"]),
    ("target_pointer_width",  &["64"]),
    ("target_vendor",  &["unknown"]),
    ("unix",  &[""]),
].into_iter().collect());

static WINDOWS_PROPS: Lazy<HashMap<&str, &[&str]>> = Lazy::new(|| [
    ("panic",  &["unwind"][..]),
    ("target_arch",  &["x86", "i686"]),
    ("target_endian",  &["little"]),
    ("target_env",  &["msvc"]),
    ("target_family",  &["windows"]),
    ("target_feature",  &["fxsr", "sse", "sse2"]),
    ("target_has_atomic",  &["8", "16", "32", "ptr"]),
    ("target_os",  &["windows"]),
    ("target_pointer_width",  &["32"]),
    ("target_vendor",  &["pc"]),
    ("windows",  &[""]),
].into_iter().collect());

static MACOS_PROPS: Lazy<HashMap<&str, &[&str]>> = Lazy::new(|| [
    ("panic", &["abort"][..]),
    ("target_abi", &[""]),
    ("target_arch", &["aarch64"]),
    ("target_endian", &["little"]),
    ("target_env", &[""]),
    ("target_family", &["unix"]),
    ("target_feature", &["aes", "crc", "dit", "dotprod", "dpb", "dpb2", "fcma", "fhm", "flagm", "fp16", "frintts", "jsconv", "lor", "lse", "neon", "paca", "pacg", "pan", "pmuv3", "ras", "rcpc", "rcpc2", "rdm", "sb", "sha2", "sha3", "ssbs", "v8.1a", "v8.2a", "v8.3a", "v8.4a", "vh"]),
    ("target_has_atomic", &["128", "16", "32", "64", "8", "ptr"]),
    ("target_has_atomic_equal_alignment", &["128", "16", "32", "64", "8", "ptr"]),
    ("target_has_atomic_load_store", &["128", "16", "32", "64", "8", "ptr"]),
    ("target_os", &["macos"]),
    ("target_pointer_width", &["64"]),
    ("target_thread_local", &[""]),
    ("target_vendor", &["apple"]),
    ("unix", &[""]),
].into_iter().collect());

#[must_use]
pub fn is_compat_relevant_target(t: &str) -> bool {
    let Ok(t) = Target::parse_ref(t) else { return false };
    [&LINUX_PROPS, &WINDOWS_PROPS, &MACOS_PROPS].into_iter().any(move |props| {
        t.eval(move |k, v| {
            if props.get(k).is_some_and(move |values| values.contains(&v)) { Some(v) } else { None }
        })
    })
}

pub struct BuildDb {
    pub(crate) conn: Mutex<Connection>,
}

impl UnwindSafe for BuildDb {}
impl RefUnwindSafe for BuildDb {}

pub type RustcMinorVersion = u16;

#[derive(Debug, Clone)]
pub struct CompatibilityInfo {
    pub rustc_version: RustcMinorVersion, // 1.x.0
    pub crate_version: SemVer,
    pub compat: Compat,
    pub reason: Option<Box<str>>,
}

#[derive(Debug, Clone, Default)]
pub struct CompatRanges {
    has_ever_built: bool,
    ok: BTreeMap<RustcMinorVersion, (Compat, Option<Box<str>>)>,
    bad: BTreeMap<RustcMinorVersion, (Compat, Option<Box<str>>)>,
    required_deps: BTreeMap<Box<str>, (SemVer, RustcMinorVersion)>,
}

impl CompatRanges {
    pub fn requires_dependency_version(&mut self, dep_name: &str, dep_version: SemVer, newest_bad: RustcMinorVersion) {
        self.required_deps.insert(dep_name.into(), (dep_version, newest_bad));
    }

    pub fn required_deps(&self) -> impl Iterator<Item = (&str, (&SemVer, RustcMinorVersion))> {
        self.required_deps.iter().map(|(k, (v, r))| (&**k, (v, *r)))
    }

    #[must_use]
    pub fn has_ever_built(&self) -> bool {
        self.has_ever_built
    }

    #[must_use]
    pub fn has_explicit_msrv(&self) -> bool {
        self.bad.values().any(|c| c.1.as_deref().is_some_and(|reason| reason == "rust-version"))
    }

    /// note that it compiled fine with this version
    pub fn add_compat(&mut self, rustc_minor_ver: RustcMinorVersion, new_compat: Compat, mut reason: Option<Box<str>>) -> bool {
        let mut modified = true;
        if new_compat.successful() {
            if new_compat == Compat::VerifiedWorks {
                self.has_ever_built = true;
            }
            &mut self.ok
        } else {
            &mut self.bad
        }
        .entry(rustc_minor_ver)
        .and_modify(|existing_compat| {
            if new_compat.is_better(&existing_compat.0) {
                *existing_compat = (new_compat, reason.take());
            } else {
                modified = false;
            }
        })
        .or_insert((new_compat, reason));
        modified
    }

    #[must_use]
    pub fn compat_data_for_rustc(&self, rustc_version: RustcMinorVersion) -> Option<(Compat, Option<&str>)> {
        match (self.ok.get(&rustc_version), self.bad.get(&rustc_version)) {
            (Some((ok, ok_reason)), Some((bad, bad_reason))) => {
                Some(if ok.is_better(bad) {
                    (*ok, ok_reason.as_deref())
                } else {
                    (*bad, bad_reason.as_deref())
                })
            }
            (Some(any), _) | (_, Some(any)) => Some((any.0, any.1.as_deref())),
            _ => None,
        }
    }

    #[must_use]
    pub fn oldest_ok(&self) -> Option<RustcMinorVersion> { self.ok.keys().copied().next() }

    #[must_use]
    pub fn newest_bad(&self) -> Option<RustcMinorVersion> { self.bad.keys().rev().copied().next() }

    #[must_use]
    pub fn newest_bad_compat(&self) -> Option<(RustcMinorVersion, Compat)> { self.bad.iter().rev().map(|(&c, v)| (c, v.0)).next() }

    pub fn remove_uncertain_self_failures(&mut self) {
        for c in self.bad.values_mut() {
            if c.0 == Compat::SuspectedIncompatible {
                c.0 = Compat::BrokenDeps;
            }
        }
    }

    pub fn normalize(&mut self) {
        // First delete false positives. Cargo has this problem that it fails open when
        // it's too old to even recognize new unstable features. Non-contiguous MSRV ranges would be confusing,
        // so we simplify it to first stable version that does support the feature.
        if let Some(newest_bad) = self.newest_bad_certain() {
            self.ok.retain(|&ok_ver, _| ok_ver > newest_bad);
        }
        // remove bad speculative okays
        if let Some(newest_bad) = self.newest_bad() {
            self.ok.retain(|&ok_ver, (c, _)| *c != Compat::MaybeWorks || ok_ver > newest_bad);
        }
        // Then remove all spurious failures
        if let Some(oldest_ok) = self.oldest_ok() {
            self.bad.retain(|&bad_ver, _| bad_ver < oldest_ok);
        }
    }

    #[must_use] pub fn newest_bad_certain(&self) -> Option<RustcMinorVersion> {
        self.bad.iter().rev()
            .find(|(_, c)| c.0 == Compat::DefinitelyIncompatible)
            .map(|(&v, _)| v)
    }

    #[must_use] pub fn newest_bad_own_fault(&self) -> Option<RustcMinorVersion> {
        self.bad.iter().rev()
            .find(|(_, c)| c.0 == Compat::DefinitelyIncompatible || c.0 == Compat::LikelyIncompatible || c.0 == Compat::SuspectedIncompatible)
            .map(|(&v, _)| v)
    }

    #[must_use] pub fn newest_bad_likely(&self) -> Option<RustcMinorVersion> {
        self.bad.iter().rev()
            .find(|(_, c)| c.0 == Compat::DefinitelyIncompatible || c.0 == Compat::LikelyIncompatible || c.0 == Compat::BrokenDepsLikely)
            .map(|(&v, _)| v)
    }

    #[must_use] pub fn newest_bad_likely_reason(&self) -> Option<(RustcMinorVersion, Option<&str>)> {
        self.bad.iter().rev()
            .find(|(_, c)| c.0 == Compat::DefinitelyIncompatible || c.0 == Compat::LikelyIncompatible || c.0 == Compat::BrokenDepsLikely)
            .map(|(&v, r)| (v, r.1.as_deref()))
    }

    #[must_use] pub fn oldest_ok_certain(&self) -> Option<RustcMinorVersion> {
        self.ok.iter()
            .find(|(_, c)| c.0 == Compat::VerifiedWorks)
            .map(|(&v, _)| v)
    }

    #[must_use] pub fn oldest_ok_likely(&self) -> Option<RustcMinorVersion> {
        self.ok.iter()
            .find(|(_, c)| c.0 != Compat::MaybeWorks)
            .map(|(&v, _)| v)
    }

    pub fn all_rustc_versions(&self) -> impl Iterator<Item=RustcMinorVersion> + '_ {
        self.ok.keys().copied().chain(self.bad.keys().copied())
    }

    pub fn all_ok_likely_rustc_versions(&self) -> impl Iterator<Item = RustcMinorVersion> + '_ {
        self.ok.iter().filter(|(_, c)| c.0 != Compat::MaybeWorks).map(|(&v, _)| v)
    }
}

pub type CompatByCrateVersion = BTreeMap<SemVer, CompatRanges>;

#[derive(Debug)]
pub struct RustcCompatRange {
    // crate version
    pub crate_newest_ok: Option<SemVer>,
    pub crate_newest_bad: Option<SemVer>,
    pub crate_oldest_bad: Option<SemVer>,
}

#[derive(Debug)]
pub struct CrateCompatInfo {
    pub origin: Origin,
    pub rustc_versions: Vec<(RustcMinorVersion, RustcCompatRange)>,
    pub old_crates_broken_up_to: Option<SemVer>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Compat {
    VerifiedWorks = b'Y',
    ProbablyWorks = b'y',
    /// rust-version and inconclusive checks
    MaybeWorks = b'v',
    /// inconclusive build failures
    BrokenDeps = b'n',
    BrokenDepsLikely = b'D',
    SuspectedIncompatible = b'N',
    LikelyIncompatible = b'x',
    DefinitelyIncompatible = b'X',
}

impl Compat {
    #[allow(clippy::should_implement_trait)]
    #[track_caller]
    #[must_use]
    pub fn from_str(s: &str) -> Self {
        match s {
            "Y" => Self::VerifiedWorks,
            "y" => Self::ProbablyWorks,
            "v" => Self::MaybeWorks,
            "n" => Self::BrokenDeps,
            "D" => Self::BrokenDepsLikely,
            "N" => Self::SuspectedIncompatible,
            "x" => Self::LikelyIncompatible,
            "X" => Self::DefinitelyIncompatible,
            _ => panic!("bad compat str {s}"),
        }
    }

    #[must_use]
    pub fn successful(&self) -> bool {
        matches!(self, Self::VerifiedWorks | Self::ProbablyWorks | Self::MaybeWorks)
    }

    #[must_use]
    pub fn certainity(&self) -> u8 {
        match self {
            Self::VerifiedWorks => 9,
            Self::DefinitelyIncompatible => 8,
            Self::LikelyIncompatible => 6,
            Self::BrokenDepsLikely => 4,
            Self::SuspectedIncompatible => 3,
            Self::ProbablyWorks => 2,
            Self::BrokenDeps => 1,
            Self::MaybeWorks => 0,
        }
    }

    #[must_use]
    pub fn is_better(&self, other: &Self) -> bool {
        (self.successful() && !other.successful() && self.certainity() > 0) ||
            (self.successful() == other.successful() && self.certainity() > other.certainity())
    }

    #[must_use]
    pub fn as_char(self) -> char {
        self as u8 as char
    }
}

impl BuildDb {
    pub fn new(path: impl AsRef<Path>) -> Result<Self> {
        let db = Connection::open(path.as_ref())?;
        db.execute_batch("
            PRAGMA busy_timeout = 5000;
            CREATE TABLE IF NOT EXISTS build_results (
                origin TEXT NOT NULL,
                version TEXT NOT NULL,
                rustc_version TEXT NOT NULL,
                compat TEXT NOT NULL,
                reason TEXT
            );
            CREATE UNIQUE INDEX IF NOT EXISTS build_results_ver on build_results(origin, version, rustc_version);
            ")?;
        Ok(Self {
            conn: Mutex::new(db),
        })
    }

    pub fn get_compat_raw(&self, origin: &Origin) -> Result<Vec<CompatibilityInfo>> {
        let conn = self.conn.lock();
        let mut get = conn.prepare_cached(r"SELECT rustc_version, version, compat, reason FROM build_results WHERE origin = ?1")?;
        let origin_str = origin.to_str();
        let res = get.query_map([origin_str.as_str()], Self::compat_row)?;
        res.collect()
    }

    pub fn get_compat(&self, origin: &Origin) -> Result<CompatByCrateVersion> {
        let conn = self.conn.lock();
        let mut get = conn.prepare_cached(r"SELECT rustc_version, version, compat, reason FROM build_results WHERE origin = ?1")?;
        let origin_str = origin.to_str();
        let mut rows = get.query([origin_str.as_str()])?;
        let mut compat = CompatByCrateVersion::new();
        while let Some(row) = rows.next()? {
            Self::append_compat(&mut compat, Self::compat_row(row)?);
        }
        Ok(compat)
    }

    pub fn postprocess_compat(compat: &mut CompatByCrateVersion) {
        let mut prev_oldest_ok = None;

        for c in compat.values_mut().rev() {
            if let (Some(prev_ok), Some(newest_bad)) = (prev_oldest_ok, c.newest_bad()) {
                // bad data or unexpected change in compatibility?
                if prev_ok < newest_bad {
                    prev_oldest_ok = None;
                }
            }

            // assume that if the new version built with old rust, then older version will too
            if let Some(prev_oldest_ok) = prev_oldest_ok {
                c.add_compat(prev_oldest_ok, Compat::ProbablyWorks, Some("assumed from a newer version".into()));
            }
            prev_oldest_ok = c.oldest_ok_likely();
        }

        let mut has_any_build = false;
        // assume that once support for old Rust is dropped, it's not restored
        let mut prev_newest_bad = None;
        for (ver, c) in compat.iter_mut() {
            has_any_build |= c.has_ever_built();

            // if it never built, it may be garbage data
            if !has_any_build {
                c.remove_uncertain_self_failures();
            }

            if let (Some((prev_bad, _)), Some(oldest_ok)) = (prev_newest_bad, c.oldest_ok()) {
                // bad data or unexpected change in compatibility?
                if prev_bad >= oldest_ok {
                    prev_newest_bad = None;
                    has_any_build = false;
                }
            }

            if let Some((prev_newest_bad, compat)) = prev_newest_bad {
                c.add_compat(prev_newest_bad, match compat {
                    Compat::VerifiedWorks => Compat::ProbablyWorks,
                    Compat::ProbablyWorks => Compat::MaybeWorks,
                    Compat::DefinitelyIncompatible | Compat::LikelyIncompatible => Compat::SuspectedIncompatible,
                    Compat::BrokenDepsLikely => Compat::BrokenDeps,
                    other => other,
                }, Some("assumed from older version".into()));
            }

            // skip over prerelease versions, because breakage during beta may not be indicative of stable versions
            if ver.pre.is_empty() {
                prev_newest_bad = c.newest_bad_compat();
            } else {
                has_any_build = false;
            }

            // fix data after all the changes
            c.normalize();
        }
    }

    // Assume semver-compatible crates don't break compat
    pub fn postprocess_compat_optimistic_lax_msrv(compat: &mut CompatByCrateVersion, max_spread: u16) {
        let mut prev: Option<(_, &SemVer)> = None;
        let mut changes_left = 0; // change only a few versions, because MSRV could vary over time
        for (ver, c) in compat.iter_mut() {
            match prev {
                Some((prev_oldest_ok_c, prev_ver)) if changes_left > 0 && ver.major == prev_ver.major && ver.pre == prev_ver.pre && (ver.major != 0 || ver.minor == prev_ver.minor) && prev_oldest_ok_c > c.newest_bad().unwrap_or(0) => {
                    let new_oldest_ok = c.oldest_ok_certain().unwrap_or(999);
                    if new_oldest_ok <= prev_oldest_ok_c {
                        changes_left = max_spread;
                    } else if (ver.minor != prev_ver.minor || ver.major == 0 || !ver.pre.is_empty()) && new_oldest_ok > prev_oldest_ok_c {
                        changes_left -= 1;
                    }
                    let guessed_compat = prev_oldest_ok_c + (4u16.saturating_sub(changes_left));
                    c.add_compat(guessed_compat, Compat::MaybeWorks, Some(format!("assumed from prev {prev_ver}").into()));
                    c.normalize();
                    if new_oldest_ok <= guessed_compat {
                        prev = Some((new_oldest_ok, ver));
                    }
                },
                _ => {
                    prev = c.oldest_ok_certain().zip(Some(ver));
                    changes_left = max_spread;
                },
            }
        }
    }

    pub fn get_all_compat_by_crate(&self) -> Result<HashMap<Origin, CompatByCrateVersion>> {
        let conn = self.conn.lock();
        let mut get = conn.prepare_cached(r"SELECT rustc_version, version, compat, reason, origin FROM build_results")?;

        let mut by_crate = HashMap::with_capacity_and_hasher(60000, Default::default());

        let mut rows = get.query([])?;
        while let Some(row) = rows.next()? {
            let compat = Self::compat_row(row)?;
            let origin = SmolStr::from(row.get_ref(4)?.as_str()?);

            by_crate.entry(origin).or_insert_with(Vec::default).push(compat);
        }

        Ok(by_crate.into_par_iter().map(|(origin, compat)| {
            let origin = Origin::from_str(&origin);
            let mut by_ver = BTreeMap::new();
            for c in compat {
                Self::append_compat(&mut by_ver, c);
            }
            (origin, by_ver)
        }).collect())
    }

    fn append_compat(by_ver: &mut CompatByCrateVersion, c: CompatibilityInfo) {
        by_ver.entry(c.crate_version)
            .or_default()
            .add_compat(c.rustc_version, c.compat, c.reason);
    }

    fn compat_row(row: &Row<'_>) -> Result<CompatibilityInfo> {
        let rustc_version = row.get_ref_unwrap(0).as_str()?;
        let crate_version = row.get_ref_unwrap(1).as_str()?;
        let compat = Compat::from_str(row.get_ref_unwrap(2).as_str()?);
        let reason = row.get_unwrap(3);
        Ok(CompatibilityInfo {
            rustc_version: rustc_version.split('.').nth(1).and_then(|v| v.parse().ok())
                .ok_or_else(|| Error::ToSqlConversionFailure(rustc_version.into()))?,
            crate_version: garbage_parse(crate_version),
            compat,
            reason,
        })
    }

    pub fn get_all_compat(&self) -> Result<Vec<CrateCompatInfo>> {
        let by_crate = self.get_all_compat_by_crate()?;

        Ok(by_crate.into_iter().map(|(origin, compat)| {
            let mut rustc_versions = BTreeSet::new();
            let mut old_crates_broken_up_to = None;
            let mut seen_any_ok_build = false;
            // versions are iterated from oldest thanks to btree
            for (crate_ver, c) in &compat {
                // there are pre-rust-1.0 crates that are broken in their 1.0 versions
                if !seen_any_ok_build {
                    if c.has_ever_built() {
                        seen_any_ok_build = true;
                    } else if c.newest_bad().is_some() {
                        old_crates_broken_up_to = Some(crate_ver);
                    }
                }
                for v in c.all_rustc_versions() {
                    rustc_versions.insert(v);
                }
            }
            // if everything is broken, we just don't know if it's a pre-1.0 problem or bad crate.
            // assume only 0.x crates are rotten. If someone released 1.x then it should have been usable!
            if !seen_any_ok_build || old_crates_broken_up_to.is_some_and(|v| v.major > 0) {
                old_crates_broken_up_to = None;
            }
            let rustc_versions = rustc_versions.into_iter().map(|rv| {
                let crate_oldest_bad = compat.iter()
                    .filter(|(crate_ver, _)| old_crates_broken_up_to.is_none_or(|b| *crate_ver > b))
                    .filter(|(_, rustc)| rustc.newest_bad().is_none_or(|v| rv <= v))
                    .map(|(crate_ver, _)| crate_ver).min();
                let crate_newest_bad = compat.iter()
                    .filter(|(_, rustc)| rustc.newest_bad().is_none_or(|v| rv <= v))
                    .map(|(crate_ver, _)| crate_ver).max();
                let crate_newest_ok = compat.iter()
                    .filter(|(crate_ver, _)| old_crates_broken_up_to.is_none_or(|b| *crate_ver > b))
                    .filter(|(_, rustc)| rustc.oldest_ok().is_none_or(|v| rv >= v))
                    .map(|(crate_ver, _)| crate_ver).max();
                (rv, RustcCompatRange {
                    crate_newest_bad: crate_newest_bad.cloned(),
                    crate_oldest_bad: crate_oldest_bad.cloned(),
                    crate_newest_ok: crate_newest_ok.cloned(),
                })
            }).collect();
            CrateCompatInfo {
                origin,
                rustc_versions,
                old_crates_broken_up_to: old_crates_broken_up_to.cloned(),
            }
        }).collect())
    }

    pub fn optimize(&self, origin: &Origin, compat: &CompatByCrateVersion) -> Result<()> {
        let origin_str = origin.to_str();
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut deleted = 0;
        {
            let mut delete_older_rustc = tx.prepare_cached(r"DELETE FROM build_results WHERE origin = ?1 AND version = ?2 AND rustc_version < ?3")?;
            let mut delete_newer_rustc = tx.prepare_cached(r"DELETE FROM build_results WHERE origin = ?1 AND version = ?2 AND rustc_version > ?3")?;
            let mut last_ok = None;
            let mut last_bad = None;
            for (crate_ver, ranges) in compat {
                let lo = mem::replace(&mut last_ok, ranges.oldest_ok_likely());
                let lb = mem::replace(&mut last_bad, ranges.newest_bad_likely());
                let spread = if lo != last_ok || lb != last_bad {
                    15
                } else {
                    1
                };

                let crate_ver = crate_ver.to_string();
                if let Some(rustc_version) = ranges.oldest_ok_certain() {
                    let rv = rustc_version + spread;
                    let rustc_version = format!("1.{rv}.0");
                    if rv < 100 {
                        deleted += delete_newer_rustc.execute((&origin_str, &crate_ver, &rustc_version))?;
                    }
                }
                if let Some(rustc_version) = ranges.newest_bad_certain() {
                    let rv = rustc_version.saturating_sub(spread);
                    let rustc_version = format!("1.{rv}.0");
                    if rv < 100 {
                        deleted += delete_older_rustc.execute((&origin_str, &crate_ver, &rustc_version))?;
                    }
                }
            }
        }
        tx.commit()?;
        if deleted > 0 {
            log::info!("deleted {deleted} rows of {origin:?}");
        }
        Ok(())
    }

    pub fn set_compat_multi(&self, rows: &[SetCompatMulti<'_>]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut get = tx.prepare_cached(r"SELECT compat FROM build_results WHERE origin = ?1 AND version = ?2 AND rustc_version = ?3")?;
            let mut insert = tx.prepare_cached(r"INSERT OR REPLACE INTO build_results(origin, version, rustc_version, compat, reason) VALUES(?1, ?2, ?3, ?4, ?5)")?;

            let mut to_insert = Vec::with_capacity(rows.len());

            for &SetCompatMulti { origin, ver, rustc_version, compat: new_compat, reason } in rows {
                if rustc_version < 14 {
                    error!("Bogus compat data: {:?}", (origin, ver, rustc_version, new_compat));
                    continue;
                }
                let ver = ver.to_string();
                let rustc_version = format!("1.{rustc_version}.0");
                let origin_str = origin.to_str();

                let existing = get.query_row([origin_str.as_str(), &ver, &rustc_version], |row| {
                    Ok(Compat::from_str(row.get_ref_unwrap(0).as_str()?))
                });
                match existing {
                    Ok(existing) => {
                        if !new_compat.is_better(&existing) || existing.is_better(&new_compat) {
                            continue;
                        }
                    },
                    Err(Error::QueryReturnedNoRows) => {},
                    Err(e) => return Err(e),
                }

                to_insert.push((origin, origin_str, ver, rustc_version, new_compat, reason));
            }

            for (origin, origin_str, ver, rustc_version, new_compat, reason) in to_insert {
                let result_str = new_compat.as_char().to_string();
                insert.execute([origin_str.as_str(), &ver, &rustc_version, &result_str, reason])?;
                info!("https://lib.rs/compat/{}#{ver} R.{rustc_version}={new_compat:?} ({reason})", origin.package_name_icase());
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_compat(&self, origin: &Origin, ver: &SemVer, rustc_version: RustcMinorVersion, compat: Compat, reason: &str) -> Result<()> {
        self.set_compat_multi(&[SetCompatMulti {origin, ver, rustc_version, compat, reason}])
    }
}

pub struct SetCompatMulti<'a> {
    pub origin: &'a Origin,
    pub ver: &'a SemVer,
    pub rustc_version: RustcMinorVersion,
    pub compat: Compat,
    pub reason: &'a str,
}

fn garbage_parse(v: &str) -> SemVer {
    SemVer::parse(v).or_else(|_| SemVer::parse(v.split('-').next().unwrap())).unwrap_or_else(|_| SemVer {
        major: 0,
        minor: 0,
        patch: 0,
        pre: semver::Prerelease::EMPTY,
        build: semver::BuildMetadata::new("parse_error").expect("et tu"),
    })
}

pub struct ClippyResult {
    pub count: u32,
    pub code: SmolStr,
    pub msg: String,
}

pub struct ClippyDb {
    pub(crate) conn: Mutex<Connection>,
}

impl UnwindSafe for ClippyDb {}
impl RefUnwindSafe for ClippyDb {}

impl ClippyDb {
    pub fn new(path: impl AsRef<Path>) -> Result<Self> {
        let db = Connection::open(path.as_ref())?;
        db.execute_batch("
            PRAGMA busy_timeout = 5000;
            CREATE TABLE IF NOT EXISTS crates (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                origin          TEXT NOT NULL UNIQUE,
                version         TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS clippy_results (
                id INTEGER NOT NULL,
                count INTEGER NOT NULL,
                code TEXT NOT NULL,
                msg TEXT
            );
            CREATE INDEX IF NOT EXISTS clippy_results_id on clippy_results(id);
            CREATE INDEX IF NOT EXISTS clippy_results_code on clippy_results(code);
            CREATE INDEX IF NOT EXISTS clippy_crates_origin on crates(origin);
        ")?;
        Ok(Self {
            conn: Mutex::new(db),
        })
    }

    pub fn version_built(&self, origin: &Origin) -> Result<Option<SemVer>> {
        Self::version_built_conn(&self.conn.lock(), origin)
    }

    fn version_built_conn(conn: &Connection, origin: &Origin) -> Result<Option<SemVer>> {
        let origin_str = origin.to_str();
        let mut get = conn.prepare_cached(r"SELECT version FROM crates WHERE origin = ?1")?;
        let s: Option<String> = get.query_row([&origin_str], |row| row.get(0)).optional()?;
        Ok(s.and_then(|s| s.parse().ok()))
    }

    /// Gives latest version it has
    pub fn clippy_issues_of_crate(&self, origin: &Origin) -> Result<Vec<ClippyResult>> {
        let origin_str = origin.to_str();
        let conn = &mut *self.conn.lock();
        let mut get = conn.prepare_cached(r"SELECT cr.count, cr.code, cr.msg FROM clippy_results cr JOIN crates c USING (id) WHERE c.origin = ?")?;
        let rows = get.query_map((origin_str,), |row| {
            Ok(ClippyResult {
                count: row.get(0)?,
                code: row.get_ref(1)?.as_str()?.into(),
                msg: row.get(2)?,
            })
        })?;
        rows.collect()
    }

    pub fn set(&self, origin: &Origin, ver: &SemVer, warnings: &HashMap<String, (String, Saturating<u16>)>, errors: &HashMap<String, (String, Saturating<u16>)>) -> Result<()> {
        let origin_str = origin.to_str();
        let ver_str = ver.to_string();
        let conn = &mut *self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let has_newer_ver_already = Self::version_built_conn(&tx, origin)?.is_some_and(|old| old >= *ver);
        if !has_newer_ver_already {
            let mut get_id = tx.prepare_cached(r"SELECT id FROM crates WHERE origin = ?1")?;
            let mut insert_crate = tx.prepare_cached(r"INSERT OR REPLACE INTO crates(origin, version) VALUES(?1,?2)")?;
            let mut update_crate = tx.prepare_cached(r"UPDATE crates SET version = ?2 WHERE origin = ?1")?;
            let mut clean = tx.prepare_cached(r"DELETE FROM clippy_results WHERE id = ?1")?;
            let mut ins = tx.prepare_cached(r"INSERT OR IGNORE INTO clippy_results(id, count, code, msg) VALUES(?1,?2,?3,?4)")?;
            if !update_crate.execute([&origin_str, &ver_str]).is_ok_and(|changed| changed > 0) {
                insert_crate.execute([&origin_str, &ver_str])?;
            }
            let id: i64 = get_id.query_row([&origin_str], |row| row.get(0))?;
            clean.execute([id])?;
            for (code, (msg, count)) in warnings.iter().chain(errors) {
                ins.execute((id, count.0, code, msg))?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[test]
fn compat_check() {
    assert!(is_compat_relevant_target("cfg(unix)"));
    assert!(is_compat_relevant_target("i686-pc-windows-msvc"));
    assert!(is_compat_relevant_target(r#"cfg(all(target_os = "windows", target_feature = "fxsr"))"#));
    assert!(!is_compat_relevant_target(r#"cfg(all(target_os = "windows", target_feature = "aes"))"#));
    assert!(!is_compat_relevant_target(r#"cfg(any(target_pointer_width = "8", target_feature = "sideways-florp"))"#));
}
