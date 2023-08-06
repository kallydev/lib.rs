use crate::Origin;
pub use crates_io_client::CrateOwner;
pub use crates_io_client::OwnerKind;
use smartstring::alias::String as SmolStr;
use chrono::{DateTime, Utc};
use serde::{Serialize, Deserialize};

/// Struct representing all versions of the crate
/// (metadata that is version-independent or for all versions).
///
/// Currently just a wrapper around crates.io API data.
#[derive(Debug)]
pub struct RichCrate {
    origin: Origin,
    name: SmolStr,
    versions: Vec<CrateVersion>,
}

#[derive(Debug, Clone)]
pub struct CrateVersion {
    pub num: SmolStr, // "1.4.0",
    pub updated_at: DateTime<Utc>, // "2018-01-29T23:10:11.539889+00:00",
    pub created_at: DateTime<Utc>, // "2018-01-29T23:10:11.539889+00:00",
    // pub downloads: usize,   // 154,
    // pub features: HashMap<String, Vec<String>>,
    pub yanked: bool,
    // pub license: Option<String>, // "MIT",
}

impl RichCrate {
    #[must_use] pub fn new(origin: Origin, name: SmolStr, versions: Vec<CrateVersion>) -> Self {
        Self { origin, name, versions }
    }

    #[must_use] pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use] pub fn origin(&self) -> &Origin {
        &self.origin
    }

    #[must_use] pub fn versions(&self) -> &[CrateVersion] {
        &self.versions
    }

    #[must_use] pub fn most_recent_version(&self) -> &str {
        self.versions.iter()
            .filter(|v| !v.yanked)
            .max_by_key(|v| &v.created_at)
            .map(|v| v.num.as_str())
            .unwrap_or("")
    }

    #[must_use] pub fn most_recent_release(&self) -> DateTime<Utc> {
        *self.versions.iter().map(|v| &v.created_at).max().unwrap()
    }

    #[must_use] pub fn is_yanked(&self) -> bool {
        self.versions.iter().all(|v| v.yanked)
    }
}

/// Rev dependencies added/removed given month
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DependerChangesMonthly {
    pub year: u16,
    pub month0: u16,
    pub added: u32,
    /// Actively removed
    pub removed: u32,
    /// Just stopped counting as active crate
    pub expired: u32,

    pub added_total: u32,
    pub removed_total: u32,
    pub expired_total: u32,
    pub users_total: u16,
}

impl DependerChangesMonthly {
    #[must_use] pub fn running_total(&self) -> u32 {
        self.added_total - self.removed_total - self.expired_total
    }
}


#[derive(Debug, Copy, Clone)]
pub struct TractionStats {
    /// 1.0 - still at its peak
    /// < 1 - heading into obsolescence
    /// < 0.3 - dying
    ///
    pub former_glory: f64,

    /// 1.0 = real traction, 0 = internal crate
    pub external_usage: f64,

    /// current usage / previous quarter usage
    pub growth: f64,

    pub active_users: u16,

    /// FYI only (debug)
    pub peak_active_users: u16,
}
