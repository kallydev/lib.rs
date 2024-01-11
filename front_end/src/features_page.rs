use ahash::HashMap;
use ahash::HashSet;
use rich_crate::Repo;
use crate::base_urls_fallback;
use cargo_toml::features::{FeatureDependencyDetail, FeatureDependency, Feature, Features, Resolver};
use crate::make_link_fixer;
use crate::Page;
use crate::render_maybe_markdown_paragraph;
use crate::Renderer;
use crate::SmolStr;
use crate::templates;
use crate::Urler;
use kitchen_sink::DependencyKind;
use kitchen_sink::Index;
use kitchen_sink::KitchenSink;
use kitchen_sink::KitchenSinkErr;
use kitchen_sink::{Target, Cfg};
use log::error;
use manifest::is_no_std_feature;
use render_readme::LinksContext;
use rich_crate::Dependency;
use rich_crate::DetailedFeatures;
use rich_crate::Origin;
use rich_crate::RichCrateVersion;
use semver::Version as SemVer;
use semver::VersionReq;
use std::cell::RefCell;
use std::collections::BTreeSet;

use udedokei::synscrape::FeaturesEnableItems;
use util::CowAscii;

pub type FeaturesPageBorrow<'a> = &'a FeaturesPage<'a>;

#[derive(Debug, Ord, PartialOrd, Eq, PartialEq, Copy, Clone)]
pub(crate) enum Order {
    Default,
    Std,
    Alloc,
    Full,
    Manual(u16), // as in [features] section
    OtherExplicit,
    Dependency(u16), // as in [dependencies] section
    OtherDependency,
    OtherImplicitLast,
    OtherJunk, // these are implied features probably not meant to be set
}

pub struct FeaturesPage<'a> {
    pub(crate) features: Vec<FeatExtra<'a>>,
    pub(crate) only_dependencies: Vec<FeatExtra<'a>>,
    pub(crate) ver: &'a RichCrateVersion,
    renderer: &'a Renderer,
    kitchen_sink: &'a KitchenSink,
    pub(crate) default_feature_is_empty: bool,

    all_deps: HashMap<&'a str, DepMetaKindExtra<'a>>,
    pub(crate) features_enabled_by_default: HashSet<&'a str>,
    pub(crate) cargo_toml_url: Option<String>,
    pub(crate) has_long_keys: bool,
    pub(crate) all_features_are_boring: bool,
    pub(crate) removed_hidden_features: bool,
    pub(crate) preface: String,
    pub(crate) deps_preface: String,
    /// Key is package name
    dep_comment_once: RefCell<HashSet<(&'a str, &'a str)>>,
    pub(crate) has_items_enabled_by_features: bool,
}

#[derive(Debug)]
pub(crate) struct DepSummary<'a> {
    pub origin: Origin,
    pub d: &'a FeatureDependency<'a>,
    pub detail: &'a FeatureDependencyDetail<'a>,
    pub dep_kind: DependencyKind,
    pub comment: &'a str,
    /// If req matches old ver
    pub not_latest: Option<VersionReq>,
    /// this is info from the dependency, not from the features
    target_crate_features: Option<&'a HashMap<SmolStr, Vec<SmolStr>>>,
    is_dep_only: bool,
}

#[derive(Debug)]
struct DepMetaKindExtra<'a> {
    d: FeatureDependency<'a>,
    comment: &'a str,
    /// req matches old dep
    not_latest: Option<VersionReq>,
    /// this is info from the dependency, not from the features
    target_crate_features: Option<HashMap<SmolStr, Vec<SmolStr>>>,
    /// Seen action with dep:? for it? so its features are explicit and not visible in feature-deps
    is_dep_only: bool,
}

impl<'a> DepMetaKindExtra<'a> {
    pub(crate) fn find_best(&self, prefer_optional: bool) -> Option<(&FeatureDependencyDetail<'a>, DependencyKind)> {
        [
            (self.d.normal.as_ref(), DependencyKind::Normal, prefer_optional),
            (self.d.build.as_ref(), DependencyKind::Build, prefer_optional),
            (self.d.normal.as_ref(), DependencyKind::Normal, true),
            (self.d.build.as_ref(), DependencyKind::Build, true),
            (self.d.dev.as_ref(), DependencyKind::Dev, true), // avoid dev, since it's very irrelevant
        ].into_iter()
        .filter_map(|(d, k, opt)| Some((d?, k, opt)))
        .find(|(d, _, preferred)| !preferred || d.is_optional)
        .map(|(d, k, _)| (d, k))
    }

    pub(crate) fn set_comment(&mut self, key: &str, comment: &'a str) {
        if !self.comment.is_empty() {
            return;
        }
        let trimmed_comment = comment.trim();
        if trimmed_comment == key || trimmed_comment == self.d.crate_name {
            return;
        }
        self.comment = comment;
    }
}

#[derive(Debug)]
pub(crate) struct FeatExtra<'a> {
    order: Order,
    pub(crate) dep_kind: DependencyKind,
    pub(crate) merged_keys: Vec<&'a str>,
    pub(crate) comment: &'a str,
    pub(crate) f: Feature<'a>,
    pub(crate) items_enabled_by_feature: Vec<&'a str>,
    // pub(crate) enables_deps_merged: Option<(&'static str, Vec<ActionsCombined<'a>>)>,
}

impl<'a> FeatExtra<'a> {
    fn set_comment(&mut self, comment: &'a str) {
        if !self.comment.is_empty() {
            return;
        }
        // skip trivial repetition
        let trimmed_comment = comment.trim();
        // TODO: check against target package name too
        if trimmed_comment == self.f.key || self.f.enables_deps.contains_key(trimmed_comment) || self.f.enables_features.contains(trimmed_comment) {
            return;
        }
        self.comment = comment;
    }
}

impl<'a> FeaturesPage<'a> {
    pub(crate) fn render_comment(&self, s: &str) -> templates::Html<String> {
        let mut tmp = None;
        let base_url = base_urls_fallback(self.ver, &mut tmp);
        let own_crate_name = Some(self.ver.short_name());
        let check = &move |name: &str| Origin::try_from_crates_io_name(name).map_or(false, move |o| self.kitchen_sink.crate_exists(&o));
        let res = render_maybe_markdown_paragraph(s, self.renderer, &LinksContext {
            base_url, own_crate_name,
            nofollow: render_readme::Links::Ugc,
            link_own_crate_to_crates_io: false,
            link_fixer: Some(&make_link_fixer(own_crate_name, base_url, Some(&check))),
        });
        res // borrow checker nonsense
    }

    pub(crate) fn new(renderer: &'a Renderer, krate: &'a RichCrateVersion, kitchen_sink: &'a KitchenSink, _urler: &Urler) -> Result<Self, KitchenSinkErr> {
        let items_enabled_by_features = krate.features_enable_items();
        let is_test_related_crate = krate.category_slugs().iter().any(|s| s == "development-tools::testing");
        let is_profiling_related_crate = krate.category_slugs().iter().any(|s| s == "development-tools::profiling");

        let Features { features: all_features, dependencies: all_deps, removed_hidden_features , .. } = Resolver::<ahash::RandomState>::new_with_hasher_and_filter(&|k| {
            items_enabled_by_features.contains_key(k)
        }).parse(krate.manifest());
        let mut all_deps: HashMap<_, _> = all_deps.into_iter().map(|(k, d)| {
            (k, DepMetaKindExtra { d, comment: "", not_latest: None, target_crate_features: None, is_dep_only: false })
        }).collect();
        let mut all_features: HashMap<_, _> = all_features.into_iter().map(|(k, mut f)| {
            f.enables_deps.iter().filter(|&(_, a)| a.is_dep_only).for_each(|(&dep_key, _)| {
                if let Some(d) = all_deps.get_mut(dep_key) {
                    d.is_dep_only = true;
                }
            });

            let dep_kind = f.enables_deps.iter()
                .filter(|&(_, a)| !a.is_conditional)
                .filter_map(|(&dep_key, _)| all_deps.get(dep_key))
                .filter_map(|d| d.find_best(true))
                .filter_map(|(d, k)| if d.is_optional { Some(k) } else { None })
                .reduce(|a, b| {
                    use DependencyKind::*;
                    if a == Normal || b == Normal { Normal }
                    else if a == Build || b == Build { Build }
                    else { a }
                })
                .unwrap_or(DependencyKind::Normal);

            let order = if dep_kind == DependencyKind::Dev {
                Order::OtherJunk
            } else if f.explicit {
                if k == "default" { Order::Default } else { Order::OtherExplicit }
            } else {
                // referenced implicit features are probably just deps in the pre-"dep:" scheme
                if f.is_referenced() { Order::OtherImplicitLast } else { Order::OtherDependency }
            };

            // reduce name repetition for binary names
            if f.required_by_bins.len() == 1 && f.required_by_bins[0] == krate.short_name() {
                f.required_by_bins[0] = ""; // front-end template supports this
            }

            (k, FeatExtra {
                f, dep_kind, order,
                merged_keys: Vec::new(), comment: "",
                items_enabled_by_feature: Vec::new(),
            })
        }).collect();

        let mut preface = String::new();
        let mut deps_preface = String::new();
        if let Some(d) = krate.detailed_features() {
            Self::add_sort_order_and_comments(&mut preface, &mut deps_preface, d, &mut all_features, &mut all_deps)
        }
        let has_items_enabled_by_features = Self::add_items_enabled_by_feature(&mut all_features, items_enabled_by_features);

        let default_feature = all_features.get("default");
        let features_enabled_by_default = default_feature.into_iter().flat_map(|f| f.f.enables_features.iter().chain(f.f.enables_deps.keys()).copied()).collect();
        let default_feature_is_empty = default_feature.map_or(true, |f| f.f.enables_deps.is_empty() && f.f.enables_features.is_empty() && !f.f.is_referenced());
        let default_feature_has_comment = default_feature.map_or(false, |f| !f.comment.is_empty());
        // just don't bother showing it if it's a dud
        if default_feature_is_empty && !default_feature_has_comment {
            all_features.remove("default");
        }

        let (mut features_resolved, mut only_dependencies): (Vec<_>, _) = all_features.into_values().partition(|f| f.f.explicit);
        Self::sort(&mut features_resolved, is_test_related_crate, is_profiling_related_crate);
        Self::sort(&mut only_dependencies, is_test_related_crate, is_profiling_related_crate);

        let has_long_keys = features_resolved.iter().any(|f| f.f.key.len() > 30 || f.merged_keys.iter().any(|f| f.len() > 25));
        if features_resolved.len() >= 5 {
            Self::merge(&mut features_resolved, items_enabled_by_features, has_long_keys);
        }

        let all_features_are_boring = only_dependencies.is_empty() && items_enabled_by_features.is_empty() &&
            features_resolved.iter().all(|f| f.comment.is_empty() && f.f.required_by_bins.is_empty())
            && all_deps.values().all(|d| d.comment.is_empty());

        let index = kitchen_sink.index()?;
        all_deps.iter_mut().for_each(move |(&dep_key, dep_meta)| {
            if let Some((not_latest, target_crate_features)) = Self::target_crate_features_for_dependency(dep_meta.d.dep(), dep_key, index) {
                dep_meta.target_crate_features = Some(target_crate_features);
                dep_meta.not_latest = not_latest;
            }
        });

        Ok(Self {
            preface, deps_preface,
            has_long_keys,
            default_feature_is_empty,
            kitchen_sink,
            features: features_resolved,
            only_dependencies,
            cargo_toml_url: krate.cargo_toml_url(),
            ver: krate,
            renderer,
            all_deps,
            features_enabled_by_default,
            all_features_are_boring,
            removed_hidden_features,
            dep_comment_once: Default::default(),
            has_items_enabled_by_features,
        })
    }

    pub(crate) fn parse_target(&self, target: &str) -> Target<SmolStr> {
        Target::<SmolStr>::parse_generic(target).unwrap_or_else(|_| {
            Target::Cfg(Cfg::Is(target.into()))
        })
    }

    /// get actual features from the index (used later to remove irrelevant defaults)
    /// first arg is version if it wasn't latest
    fn target_crate_features_for_dependency(dep: &Dependency, name: &str, index: &Index) -> Option<(Option<VersionReq>, HashMap<SmolStr, Vec<SmolStr>>)> {
        if !dep.is_crates_io() {
            return None;
        }
        let dep_name_lc = dep.package().unwrap_or(name).as_ascii_lowercase();
        let crates_io_crates = index.crates_io_crates().ok()?;
        let krate = crates_io_crates.get(&dep_name_lc)?;

        let mut latest_stable = None;
        let mut latest_unstable = None;
        let req = VersionReq::parse(dep.req()).ok()?;
        let (matched_ver, ver) = krate.versions().iter().rev() // from most recent
            .filter(|ver| !ver.is_yanked())
            .filter_map(|ver| {
                let v = SemVer::parse(ver.version()).ok()?;
                let latest = if v.pre.is_empty() {
                    &mut latest_stable
                } else {
                    &mut latest_unstable
                };
                if latest.as_ref().map_or(true, |l| *l < v) {
                    *latest = Some(v.clone());
                }
                if req.matches(&v) { Some((v, ver)) } else { None }
            })
            .max_by(|a,b| a.0.cmp(&b.0))?;
        let features = ver.features().iter().map(|(k, v)| (k.into(), v.iter().map(SmolStr::from).collect())).collect();
        let is_latest = latest_stable.map_or(false, |l| l == matched_ver) || latest_unstable.map_or(false, |l| l == matched_ver);
        Some((if !is_latest { Some(req) } else { None }, features))
    }

    fn merge(features: &mut Vec<FeatExtra<'a>>, items_enabled: &'a FeaturesEnableItems, has_long_keys: bool) {
        let mut last: Option<&mut FeatExtra<'a>> = None;
        let mut merged_some = false;
        for feature_extra in features.iter_mut() {
            let FeatExtra { comment, f, dep_kind, .. } = &mut *feature_extra;
            if f.key == "default" {
                last = None;
                continue;
            }
            if let Some(FeatExtra { comment: last_comment, f: last, merged_keys: last_merged_keys, dep_kind: last_dep_kind, .. }) = last.as_mut() {
                if comment == last_comment &&
                f.explicit && last.explicit &&
                f.enables_deps == last.enables_deps &&
                f.enables_features == last.enables_features &&
                f.enabled_by == last.enabled_by &&
                dep_kind == last_dep_kind &&
                f.required_by_bins == last.required_by_bins &&
                items_enabled.get(f.key) == items_enabled.get(last.key) {
                    let mut key_text_len = f.key.len() as u32 + last.key.len() as u32 + last_merged_keys.iter().map(|k| k.len() as u32 + 3).sum::<u32>();
                    if has_long_keys {
                        key_text_len = key_text_len * 2 / 3;
                    }
                    let labels_len = last.enabled_by.iter().map(|k| k.len().min(30) as u32 + 2).sum::<u32>() * 2 / 3;
                    let features_len = last.enables_features.iter().map(|k| k.len().min(30) as u32).sum::<u32>() * 3 / 4;
                    // either fit all on one line, or if the line has to be long anyway, then cram it
                    if features_len < 80 && (key_text_len < 38 || key_text_len + labels_len + features_len < 50 || labels_len + features_len > 50) {
                        last_merged_keys.push(last.key);
                        last.key = f.key;
                        f.key = "";

                        merged_some = true;
                        continue;
                    }
                }
            }
            last = Some(feature_extra);
        }
        if merged_some {
            features.retain(|f| !f.f.key.is_empty());
        }
    }

    /// Sort only items between comments, because comments sometimes say "features below are xxx"
    fn sort(features: &mut [FeatExtra<'a>], is_test_related_crate: bool, is_profiling_related_crate: bool) {
        let cmp = |a: &FeatExtra<'_>, b: &FeatExtra<'_>| a.order.cmp(&b.order)
            .then_with(|| a.f.enabled_by.len().cmp(&b.f.enabled_by.len()))
            .then_with(|| b.f.enables_features.len().cmp(&a.f.enables_features.len()))
            .then_with(|| a.f.key.cmp(b.f.key));
        // sort first by best-known order
        features.sort_unstable_by(cmp);

        // find de-facto "all" feature
        let mut changed = false;
        let num_features = features.len()/2;
        // rev because last max wins
        if let Some(biggest) = features.iter_mut().rev().max_by_key(|f| f.f.enables_features.len()) {
            if biggest.order >= Order::OtherExplicit && biggest.f.enables_features.len() > 5.max(num_features/2) {
                biggest.order = Order::Full;
                changed = true;
            }
        }

        features.iter_mut().filter(|f| f.comment.is_empty()).for_each(|f| {
            if let Some(o) = Self::order_for_feature_name(f.f.key, is_test_related_crate, is_profiling_related_crate) {
                if f.order != o {
                    changed = true;
                    f.order = o;
                }
            }
        });

        if !changed {
            return;
        }

        let mut f = features;
        loop {
            let skip = f.iter().take_while(|f| !f.comment.is_empty()).count();
            if skip > 0 {
                f = &mut f[skip..];
            }
            let take = f.iter().take_while(|f| f.comment.is_empty()).count();
            if take == 0 {
                return;
            }
            let (sort, rest) = f.split_at_mut(take);
            debug_assert!(sort.iter().all(|f| f.comment.is_empty()));
            sort.sort_unstable_by(cmp);
            f = rest;
        }
    }

    fn add_sort_order_and_comments(preface: &mut String, deps_preface: &mut String, details: &'a DetailedFeatures, all_features: &mut HashMap<&'a str, FeatExtra<'a>>, all_deps: &mut HashMap<&'a str, DepMetaKindExtra<'a>>) {
        // Apply manual order and comments to [features] section
        for (i, det) in details.features.iter().enumerate() {
            if !det.key.is_empty() {
                if let Some(f) = all_features.get_mut(&*det.key) {
                    // comments must be displayed in order, because they contain phrases like "features below are…"
                    f.order = Order::Manual(i as _);
                    f.set_comment(&det.comment);
                }
            } else {
                // empty key is a hack to mean preface
                *preface = det.comment.clone();
            }
        }

        // Empty key is a hack to mean preface
        if let Some(det) = details.normal.iter().find(|d| d.key.is_empty()) {
            *deps_preface = det.comment.clone();
        }

        // Apply manual order and comments to [dependencies] sections
        for (i, src) in [&details.normal, &details.build, &details.dev].into_iter().flatten().enumerate() {
            // deps_preface is already handled, and intentionally skips build/dev because UI doesn't group by build/dev
            if src.key.is_empty() { continue; }

            if !src.comment.is_empty() {
                if let Some(dep) = all_deps.get_mut(&*src.key) {
                    dep.set_comment(&src.key, &src.comment);
                }
            }
            if let Some(f) = all_features.get_mut(&*src.key) {
                if matches!(f.order, Order::OtherDependency | Order::OtherImplicitLast) {
                    // dev-only fetures are useless
                    f.order = Order::Dependency(i as _);
                }
            }
        }
    }

    fn add_items_enabled_by_feature(all_features: &mut HashMap<&'a str, FeatExtra<'a>>, items_enabled_by_features: &'a FeaturesEnableItems) -> bool {
        let mut added = false;
        for feature in all_features.values_mut() {
            if let Some(items) = items_enabled_by_features.get(feature.f.key) {
                let items: Vec<_> = items.iter()
                    .map(|item| item.as_str())
                    .filter(|&item| !feature.comment.contains(&*item)).collect();
                if !items.is_empty() {
                    added = true;
                }
                feature.items_enabled_by_feature = items;
            }
        }
        added
    }

    pub(crate) fn if_is_dep<'x: 'a>(&'x self, f: &FeatExtra<'a>) -> Option<DepSummary<'a>> {
        let f = &f.f;
        if f.explicit { return None; } // unless it only has [dep:foo]?
        debug_assert!(f.enables_features.is_empty());
        debug_assert!(f.enables_deps.keys().eq([&f.key]));
        self.dep_for_key(f.key, true)
    }

    fn dep_for_key(&'a self, dep_key: &'a str, prefer_optional: bool) -> Option<DepSummary<'a>> {
        let dep_extra = self.all_deps.get(dep_key)?;
        let (detail, dep_kind) = dep_extra.find_best(prefer_optional)?;
        let origin = if let Some(repo) = dep_extra.d.dep().git().and_then(|git| Repo::new(git).ok()).and_then(|r| Origin::from_repo(&r, dep_extra.d.crate_name)) {
            repo
        } else {
            Origin::from_crates_io_name(dep_extra.d.crate_name)
        };
        Some(DepSummary {
            origin,
            detail, dep_kind,
            d: &dep_extra.d,
            comment: dep_extra.comment,
            target_crate_features: dep_extra.target_crate_features.as_ref(),
            not_latest: dep_extra.not_latest.clone(),
            is_dep_only: dep_extra.is_dep_only,
        })
    }

    pub(crate) fn page(&self) -> Page {
        let no_useful_content = self.only_dependencies.is_empty() && self.features.is_empty();
        Page {
            title: format!("Feature flags of {} crate", self.ver.capitalized_name()),
            item_name: Some(self.ver.short_name().to_string()),
            item_description: self.ver.description().map(|d| d.to_string()),
            noindex: no_useful_content || self.ver.is_yanked() || self.ver.is_spam() || self.ver.is_hidden(),
            search_meta: false,
            critical_css_data: Some(include_str!("../../style/public/features.css")),
            critical_css_dev_url: Some("/features.css"),
            ..Default::default()
        }
    }

    fn order_for_feature_name(key: &str, is_test_related_crate: bool, is_profiling_related_crate: bool) -> Option<Order> {
        if key == "default" {
            return Some(Order::Default);
        }
        if is_no_std_feature(key) {
            return Some(if key.contains("alloc") { Order::Alloc } else { Order::Std });
        }

        if key.starts_with('_') || key.ends_with('_') {
            return Some(Order::OtherJunk);
        }
        let tmp;
        let key_name_simplified = if !key.bytes().any(|b| b == b'_') { key } else {
            tmp = key.replace('_', "-"); &tmp
        }.trim_matches('-');
        let is_internal = key_name_simplified.starts_with("internal-") || key_name_simplified.ends_with("-private");
        if is_internal {
            return Some(Order::OtherJunk);
        }
        match key_name_simplified.strip_prefix("unstable-").unwrap_or(key_name_simplified) {
            // TODO: std not handled until we can check comments and it's okay to change order?
            "doc" | "docs" | "docsrs" | "docs-rs" | "docs-only" | "doc-cfg" | "rustdoc" |
            "nightly-docs" | "external-doc" => Some(Order::OtherJunk), // common hacks

            "deprecated" => Some(Order::OtherJunk),

            // these are used to enable private features
            "test" | "test-util" | "test-utils" | "testutils" | "test-helpers" | "test-e2e" | "testing" | "nightly-testing" |
            "test-support" | "integration-tests" | "integration-test" | "ui-tests" | "slow-tests" |
            "test-suite" | "testsuite" | "all-tests" | "test-vectors" | "testmock" | "testing-helpers" |
            "fuzz" | "fuzz-testing" | "fuzztarget" | "fuzzing" | "with-fuzzer" | "fuzz-helpers" | "libfuzzer" |
            "mock" | "arbitrary" | "criterion" | "proptest" if !is_test_related_crate => Some(Order::OtherJunk),

            "bench" | "benchmark" | "benching" | "benchmarks" | "runtime-benchmarks" | "with-bench" | "nightly-bench" |
            "benchmarking" | "bench-it" | "bencher" | "criterion-bench" if !is_profiling_related_crate => Some(Order::OtherJunk),

            "full" | "all" => Some(Order::Full),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ActionsCombined<'a> {
    /// key, conditional, dep
    pub deps: Vec<(&'a str, bool, DepSummary<'a>)>,
    pub dep_features: &'a BTreeSet<&'a str>,
    pub extra_dep_features: &'a [String],
    pub default_features: bool,
    pub default_is: Option<&'a str>,
    pub hide_deps: bool,
    pub show_comment: bool,
    any_conditional: bool,
}

impl<'a> ActionsCombined<'a> {
    pub fn an_example_feature(&self) -> Option<&'a str> {
        if self.default_features { Some("default") }
        else {
            self.dep_features.first().copied().or_else(|| {
                self.extra_dep_features.get(0).map(|s| s.as_str())
            })
        }
    }

    // features, second feature if related, + package
    pub fn all_features(&self) -> impl Iterator<Item = ((&str, Option<&str>), &Origin)> {
        let feature_names = self.dep_features.iter().copied()
            .chain(self.extra_dep_features.iter().map(|s| s.as_str()))
            .filter(|&f| f != "default")
            .map(|f| (f, None))
            .chain(if self.default_features { Some(("default", self.default_is)) } else { None });
        let mut n = 0;
        let deps = self.deps.as_slice();
        let example_deps = std::iter::from_fn(move || {
            let some_dep = deps.get(n % deps.len()).map(|(_, _, s)| &s.origin);
            n += 1;
            some_dep
        });
        feature_names.zip(example_deps)
    }
}

impl<'a> FeaturesPage<'a> {
    /// Merge adjacent actions to reduce repetition
    pub(crate) fn enables_deps_merged(&'a self, feature: &'a Feature, fcomment: &str, items_enabled_by_feature: &[&str]) -> Option<(&'static str, Vec<ActionsCombined<'a>>)> {
        if feature.enables_deps.is_empty() {
            return None;
        }

        let mut unique_comments = HashSet::default();
        let mut out = Vec::<ActionsCombined>::with_capacity(feature.enables_deps.len());
        for (&dep_key, action) in feature.enables_deps.iter() {

            let Some(mut s) = self.dep_for_key(dep_key, action.is_conditional || action.dep_features.is_empty()) else {
                error!("all deps should have been collected for {dep_key} of {}", self.ver.short_name());
                continue;
            };

            if !s.comment.is_empty() && (s.comment == fcomment || s.comment == dep_key) {
                s.comment = "";
            }
            let show_comment = !s.comment.is_empty() &&
                self.dep_comment_once.borrow_mut().insert((s.d.crate_name, s.comment)) &&
                unique_comments.insert(s.comment);

            // if it's an implicit feature from an optional dep, use optional dep's features
            let (extra_dep_features, default_features) = if !feature.explicit && action.dep_features.is_empty() {
                let dep = s.d.dep();
                let reqs = dep.req_features();
                let has_default = dep.detail().map_or(true, |d| d.default_features) || reqs.iter().any(|r| r == "default");
                (reqs, has_default)
            } else { (&[][..], action.dep_features.contains(&"default")) };

            if let Some(dc) = out.last_mut() {
                // don't merge if they have comments, so that comment can be printed on its own line
                if !show_comment && !dc.show_comment &&
                    dc.dep_features == &action.dep_features &&
                    dc.extra_dep_features == extra_dep_features &&
                    dc.default_features == default_features
                {
                    if action.is_conditional { dc.any_conditional = true; }
                    dc.deps.push((dep_key, action.is_conditional, s));
                    continue;
                }
            }

            out.push(ActionsCombined {
                hide_deps: false,
                any_conditional: action.is_conditional,
                deps: vec![(dep_key, action.is_conditional, s)],
                dep_features: &action.dep_features,
                extra_dep_features,
                default_features,
                show_comment,
                default_is: None,
            });
        }

        // check if defaults are redundant (don't warn about default-features=true if the target has no defaults)
        out.iter_mut().for_each(|dc| {
            let useless_default = dc.deps.iter().all(|(_, _, s)| {
                let tdefaults = s.target_crate_features.and_then(|f| f.get("default")).map(|d| d.as_slice()).unwrap_or_default();
                tdefaults.is_empty()
            });
            if useless_default {
                dc.default_features = false;
            }
            dc.default_is = dc.deps.iter().map(|(_, _, s)| {
                if let [only] = s.target_crate_features?.get("default")?.as_slice() {
                    Some(only.as_str())
                } else {
                    None
                }
            }).reduce(|a,b| {
                if a == b { a } else { None } // all defaults must equal
            }).flatten();
        });

        let mut intro_text = "Enables";

        if let [only] = out.as_mut_slice() {
            let all_deps_boring = only.deps.iter().all(move |(key, is_conditional, s)| {
                s.not_latest.is_none() &&
                (!feature.explicit || !s.is_dep_only) && // otherwise there's no link to the crate from the simplified feature
                !is_conditional &&
                *key == feature.key && s.origin.package_name_icase().eq_ignore_ascii_case(feature.key)
            });
            // hiding the extra deps line also hides the link to the dep being enabled if it's an explicit feature (with dep: syntax) :/
            if all_deps_boring {
                let has_any_features_set = only.all_features().next().is_some();
                if !has_any_features_set && !only.show_comment && items_enabled_by_feature.is_empty() {
                    return None; // default values, no deps no comments, nothing to show
                }

                intro_text = if has_any_features_set { "With" } else { "" };
                only.hide_deps = true;
            }
        } else {
            out.iter_mut().for_each(|dc| {
                // stable sort. already sorted by key. put optional and build last
                dc.deps.sort_by(|a,b| {
                    a.1.cmp(&b.1)
                        .then_with(move || (a.2.dep_kind != DependencyKind::Normal).cmp(&(b.2.dep_kind != DependencyKind::Normal)))
                });
            });
            out.sort_by(|a,b| {
                // with comments last to avoid breaking the flow
                a.show_comment.cmp(&b.show_comment)
                    // conditional last
                    .then_with(move || a.any_conditional.cmp(&b.any_conditional))
                    // longer last, because they're unreadable
                    .then_with(move || a.deps.len().cmp(&b.deps.len()))
            })
        }

        Some((intro_text, out))
    }
}
