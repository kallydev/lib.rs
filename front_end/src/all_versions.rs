use crate::reverse_dependencies::DownloadsBar;
use crate::{Page, Urler, limit_text_len};
use chrono::{DateTime, Utc};
use kitchen_sink::{CrateOwners, CratesIndexVersion, KitchenSink, KitchenSinkErr, Origin, Severity};
use log::debug;
use rich_crate::{CrateOwner, RichCrate, RichCrateVersion};
use semver::Version as SemVer;
use std::mem;
use unicase::Ascii;
use util::{CowAscii, FxHashMap as HashMap, FxHashSet as HashSet, SmolStr};

pub(crate) struct AllVersions<'a> {
    pub(crate) origin: Origin,
    pub(crate) is_yanked: bool,
    pub(crate) version_history: Vec<VerRow<'a>>,
    pub(crate) changelog_url: Option<String>,
    pub(crate) capitalized_name: String,
    pub(crate) has_authors: bool,
    pub(crate) authors_in_feat_column: bool,
    pub(crate) has_feat_changes: bool,
    pub(crate) has_deps_changes: bool,
    pub(crate) most_recent_features: HashSet<&'a str>,
    pub(crate) only_owner: Option<CrateOwner>,
}

#[derive(Debug)]
pub(crate) struct VerRow<'a> {
    pub yanked: bool,
    pub security_advisory_url: Option<String>,
    pub is_semver_major_change: bool,
    pub version: SemVer,
    pub release_date: DateTime<Utc>,
    // pub git_rev: Option<String>,
    pub deps_added: Vec<(&'a str, Origin)>,
    pub deps_removed: Vec<&'a str>,
    pub deps_upgraded: Vec<(&'a str, SmolStr, Option<Origin>)>,
    pub feat_added: Vec<&'a str>,
    pub feat_removed: Vec<&'a str>,
    pub dl: DownloadsBar,
    pub published_by: Option<(SmolStr, Option<SmolStr>)>,
    pub yanked_by: Option<(SmolStr, Option<SmolStr>)>,
    pub msrv: Option<(u16, u16, bool)>, // min version, max version, both are rustc minor v; true if certain
    pub version_url: Option<String>,
    pub version_url_label: &'static str,
    pub links_changed: Option<(Option<&'a str>, Option<&'a str>)>,
}

impl VerRow<'_> {
    pub(crate) fn version_split(&self) -> (String, Option<String>) {
        let mut ver_str = self.version.to_string();
        if let Some((ver, suffix)) = ver_str.split_once('+') {
            let suffix = limit_text_len(suffix, 30, 40).into_owned();
            let len = ver.len();
            ver_str.truncate(len);
            (ver_str, Some(suffix))
        } else {
            (ver_str, None)
        }
    }
}

/// Don't display everything for weird crates
const MAX_CHANGES: usize = 128;
const MAX_DEPS: usize = 1024;
const MAX_VERSIONS: usize = 2048;

impl<'a> AllVersions<'a> {
    pub(crate) async fn new(all: &'a RichCrate, krate: &'a RichCrateVersion, mut all_versions: &'a [CratesIndexVersion], kitchen_sink: &KitchenSink, urler: &Urler) -> Result<AllVersions<'a>, KitchenSinkErr> {
        let origin = all.origin().clone();
        let is_yanked = all.is_yanked();

        // Truncate to avoid excessively large crates. Newest are at the end.
        let mut ver_dates = all.versions();
        if ver_dates.len() > MAX_VERSIONS {
            ver_dates = &ver_dates[ver_dates.len() - MAX_VERSIONS..];
        }
        if all_versions.len() > MAX_VERSIONS {
            all_versions = &all_versions[all_versions.len() - MAX_VERSIONS..];
        }

        let (changelog_url, downloads, all_owners, release_meta) = futures::join!(
            kitchen_sink.changelog_url(krate),
            kitchen_sink.recent_downloads_by_version(&origin),
            kitchen_sink.crate_owners(&origin, CrateOwners::All),
            async {
                match &origin {
                    Origin::CratesIo(name) => {
                        kitchen_sink.crates_io_meta(name).await
                            .map_err(|e| log::error!("allver: {e}"))
                            .map(|m| m.versions)
                            .unwrap_or_default()
                    },
                    _ => Vec::new(),
                }
            }
        );
        let advisories = kitchen_sink.advisories_for_crate(&origin)?;
        debug!("advisories for {}: {advisories:?}", krate.short_name());
        let mut all_owners = all_owners.unwrap_or_default();
        let only_owner = if all_owners.len() == 1 { all_owners.pop() } else { None };
        let mut release_meta: HashMap<_, _> = release_meta.into_iter()
            .map(|v| (v.num, v.audit_actions))
            .collect();
        let downloads = downloads.map_err(|e| log::error!("d/l: {e}")).unwrap_or_default();
        let capitalized_name = krate.capitalized_name().to_string();
        let ver_dates: HashMap<_, _> = ver_dates.iter().map(|v| (v.num.as_str(), v)).collect();

        let mut combined_meta: Vec<_> = {
            let index = kitchen_sink.index()?;
            let crates_io_index = &*index.crates_io_crates()?;
            all_versions.iter().filter_map(|version_meta| {
            let num = version_meta.version();
            let sem: SemVer = num.parse().ok()?;
            let audit = release_meta.remove(num)?;
            let release_date = ver_dates.get(num)?.created_at;

            let mut required_deps = HashMap::with_capacity_and_hasher(version_meta.dependencies().len().min(MAX_DEPS), Default::default());

            for req in version_meta.dependencies().iter().take(MAX_DEPS) {
                if req.kind() == kitchen_sink::DependencyKind::Dev {
                    continue;
                }

                let dep_name_lc = &*req.crate_name().as_ascii_lowercase();
                let ver_req = req.requirement();
                let actual_version = match crates_io_index.highest_version_matching_requirement_by_lowercase_name(dep_name_lc, ver_req) {
                    Ok(semver) => semver,
                    Err(e) => {
                        log::warn!("{capitalized_name} requires broken {dep_name_lc} {ver_req}: {e}");
                        continue;
                    },
                };

                let mapped_to_major = map_to_major(&actual_version);
                let display_version = match crates_io_index.lowest_version_matching_requirement_by_lowercase_name(dep_name_lc, ver_req) {
                    Ok(semver) => if !semver_major_differs(&semver, &actual_version) {
                        semver
                    } else {
                        actual_version
                    },
                    Err(e) => {
                        log::debug!("{e}");
                        actual_version
                    },
                };

                // TODO: track changes to req.is_optional()?
                required_deps.entry(Ascii::new(req.crate_name())).or_insert_with(HashMap::default)
                    .insert(mapped_to_major, display_version);
            }

            Some((sem, version_meta, release_date, required_deps, audit))
        }).collect() };
        combined_meta.sort_unstable_by(|(a, ..), (b, ..)| a.cmp(b));

        let compat = crate::is_send(kitchen_sink.rustc_compatibility(all)).await?;

        let mut prev_required_deps = None::<HashMap<Ascii<&str>, HashMap<_, _>>>;
        let mut prev_features = None::<(HashSet<_>, _)>;
        let mut prev_semver = None::<SemVer>;
        let mut prev_links = combined_meta.first().and_then(|(_, meta, ..)| meta.links());
        let mut version_history: Vec<_> = combined_meta.into_iter().enumerate().map(|(nth, (version, version_meta, release_date, required_deps, mut audit))| {
            let advisory = advisories.iter()
                .filter(|a| !a.withdrawn() && a.versions.is_vulnerable(&version))
                .max_by_key(|a| a.severity().unwrap_or(Severity::None));
            let security_advisory_url = advisory.and_then(|a| a.id().url());

            let yanked = version_meta.is_yanked();

            let dl = {
                let num = downloads.get(&version_meta.version().try_into().unwrap()).copied().unwrap_or(0);
                DownloadsBar {
                    num,
                    str: crate::format_downloads(num),
                    perc: 0., // fixed later
                    num_width: 0.,
                }
            };

            // let git_rev = None;

            let is_semver_major_change = match &prev_semver {
                Some(prev) => semver_major_differs(prev, &version),
                None => false,
            };
            prev_semver = Some(version.clone());

            let yanked_by = audit.iter().position(|a| a.action == "yank").map(|pos| audit.remove(pos).user).map(|u| (u.login, u.name));

            let published_by = audit.iter().position(|a| a.action == "publish").map(|pos| audit.remove(pos).user).map(|u| (u.login, u.name));

            if yanked {
                // everything intentionally left empty, don't update prev deps, so
                // that only stable compares with stable
                return VerRow {
                    links_changed: None,
                    yanked,
                    security_advisory_url,
                    version,
                    release_date,
                    is_semver_major_change,
                    deps_added: Vec::new(),
                    deps_removed: Vec::new(),
                    deps_upgraded: Vec::new(),
                    feat_added: Vec::new(),
                    feat_removed: Vec::new(),
                    dl,
                    yanked_by,
                    published_by,
                    msrv: None,
                    version_url: None,
                    version_url_label: "",
                }
            }

            let links_changed = (version_meta.links() != prev_links).then_some((version_meta.links(), prev_links));
            prev_links = version_meta.links();

            let mut feat_added = Vec::new();
            let mut feat_removed = Vec::new();
            let mut deps_removed = Vec::new();
            let mut deps_upgraded = Vec::new();
            let mut deps_added = Vec::new();

            if let Some(mut prev) = mem::take(&mut prev_required_deps) {
                for (new_k, new_v) in &required_deps {
                    match prev.remove(new_k) {
                        Some(prev_v) => {
                            // both versions have the same crate
                            for (k, new) in new_v {
                                if !prev_v.contains_key(k) && deps_upgraded.len() < MAX_CHANGES {
                                    deps_upgraded.push((new_k.into_inner(), new.to_string().into(), None));
                                }
                            }
                        },
                        None => if deps_added.len() < MAX_CHANGES {
                            deps_added.push(new_k.into_inner());
                        }
                    }
                }
                if deps_removed.len() < MAX_CHANGES {
                    deps_removed.extend(prev.into_keys()
                        .filter(|k| !required_deps.contains_key(k))
                        .take(MAX_CHANGES)
                        .map(|k| k.into_inner()));
                }
            }
            prev_required_deps = Some(required_deps);
            deps_added.sort_unstable();
            deps_upgraded.sort_unstable();
            deps_removed.sort_unstable();

            let deps = crate::features_page::ManifestDepParser::new(version_meta);
            let ft = deps.parse();

            // all things that won't cause cargo to refuse the feature name, including implicit features
            let features_max_set: HashSet<&str> = ft.features.values()
                .map(|f| f.key)
                .collect();

            // features that are intended to be public
            let features_min_set: HashSet<&str> = ft.features.values()
                // not-explicit means a dep. Deps referenced from features are often internal detail,
                // and are not meant to be public.
                .filter(|f| f.key != "default" && f.is_user_facing())
                .map(|f| f.key)
                .collect();

            if let Some((prev_min, prev_max)) = &prev_features {
                feat_added.extend(features_min_set.difference(prev_max).take(MAX_CHANGES));
                feat_removed.extend(prev_min.difference(&features_max_set).take(MAX_CHANGES));
            }

            prev_features = Some((features_min_set, features_max_set));
            feat_added.sort_unstable();
            feat_removed.sort_unstable();

            let msrv = compat.get(&version).and_then(|c| {
                c.oldest_ok().map(|oldest_ok| {
                    let exact = c.newest_bad().is_some();
                    (c.newest_bad().map_or(oldest_ok, |n| n + 1), oldest_ok, exact)
                })
            });

            let (version_url, version_url_label) = if let Some(url) = kitchen_sink.canonical_http_of_crate_at_version_cached(&origin, version_meta.version()) {
                let label = if url.starts_with("https://docs.rs") {"src"} else {"git"};
                (url, label)
            } else if krate.repository().is_some() {
                (urler.git_source(&origin, version_meta.version(), nth < 3), "git")
            } else {
                (urler.docs_rs_source(version_meta.name(), version_meta.version()), "src")
            };

            VerRow {
                links_changed,
                security_advisory_url,
                yanked,
                version,
                release_date,
                is_semver_major_change,
                deps_removed,
                deps_added: deps_added.into_iter().map(|d| (d, Origin::from_crates_io_name(d))).collect(),
                deps_upgraded,
                feat_added,
                feat_removed,
                dl,
                yanked_by,
                published_by,
                msrv,
                version_url: Some(version_url),
                version_url_label,
            }
        }).collect();

        // they were scanned from oldest, so last one is most recent
        let most_recent_features = prev_features.map(|(_, max_set)| max_set).unwrap_or_default();

        // Add license changes. Take from datadump to avoid tarballs?
        // Add owner changes. Already have data based on dates.
        // Add publishers. needs api scraping
        // Add cargo audit and crev

        // make max artificially higher, so that small number of downloads looks small
        let dl_max = version_history.iter().map(|v| v.dl.num).max().unwrap_or(0).max(100) as f32 + 100.0;
        for i in &mut version_history {
            i.dl.perc = i.dl.num as f32 / dl_max * 100.0;
            i.dl.str = crate::format_downloads(i.dl.num);
            i.dl.num_width = 7.0f32.mul_add((i.dl.str.0.len() + i.dl.str.1.len()) as f32, 4.); // approx visual width of the number
        }

        let mut limit_link_spam = HashMap::default();
        for (dep, _, link_it) in version_history.iter_mut().rev().flat_map(|v| v.deps_upgraded.iter_mut()) {
            let n = limit_link_spam.entry(*dep).or_insert(0u8);
            if *n < 3 {
                *n += 1;
                *link_it = Some(Origin::from_crates_io_name(dep));
            }
        }

        // don't show authors only if there's only one owner, and all publishes/yanks are by them
        let has_authors = only_owner.as_ref().is_none_or(|only_owner| {
            version_history.iter()
            .flat_map(|v| v.published_by.iter().map(|(l, _)| l).chain(v.yanked_by.iter().map(|(l, _)| l)))
            .any(move |login| login != &only_owner.crates_io_login)
        });

        let has_feat_changes = version_history.iter().any(|v| !v.feat_added.is_empty() || !v.feat_removed.is_empty());
        let has_deps_changes = version_history.iter().any(|v| !v.deps_added.is_empty() || !v.deps_removed.is_empty() || !v.deps_upgraded.is_empty() || v.links_changed.is_some());

        Ok(Self {
            has_authors,
            authors_in_feat_column: has_authors && has_deps_changes && has_feat_changes,
            only_owner,
            has_feat_changes,
            has_deps_changes,
            changelog_url,
            most_recent_features,
            version_history,
            capitalized_name,
            origin,
            is_yanked,
        })
    }

    pub(crate) fn page(&self) -> Page {
        Page {
            title: format!("All releases of {}", self.capitalized_name),
            item_name: None,
            item_description: None,
            noindex: true,
            search_meta: false,
            critical_css_data: Some(include_str!("../../style/public/all_versions.css")),
            critical_css_dev_url: Some("/all_versions.css"),
            ..Default::default()
        }
    }
}

fn map_to_major(v: &SemVer) -> (bool, bool, u64) {
    let pre = !v.pre.is_empty();
    if v.major == 0 {
        (pre, false, v.minor)
    } else {
        (pre, true, v.major)
    }
}

fn semver_major_differs(a: &SemVer, b: &SemVer) -> bool {
    a.major != b.major || (a.major == 0 && a.minor != b.minor) || a.pre.is_empty() != b.pre.is_empty()
}
