use ahash::HashMap;
use ahash::HashSet;
use crate::base_urls_fallback;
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
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::hash_map::Entry;
use udedokei::synscrape::FeaturesEnableItems;
use util::CowAscii;

pub type FeaturesPageBorrow<'a> = &'a FeaturesPage<'a>;

#[derive(Debug, Ord, PartialOrd, Eq, PartialEq, Copy, Clone)]
enum Order {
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

#[derive(Debug, PartialEq)]
pub(crate) struct DepAction<'a> {
    /// has ?
    pub is_conditional: bool,
    /// has dep: or ?
    pub is_dep_only: bool,
    /// text after slash (combined from multiple instances)
    pub dep_features: Vec<&'a str>,
}

#[derive(Debug)]
pub(crate) struct Feat<'a> {
    order: Order,
    pub(crate) key: &'a str,
    pub(crate) merged_keys: Vec<&'a str>,

    pub(crate) enables_deps: BTreeMap<&'a str, DepAction<'a>>,
    pub(crate) enables_features: BTreeSet<&'a str>,
    pub(crate) enabled_by: BTreeSet<&'a str>,

    /// required-features = []
    pub(crate) required_by: Vec<&'a str>,

    pub(crate) comment: &'a str,
    pub(crate) explicit: bool,
}

impl<'a> Feat<'a> {
    pub(crate) fn non_default_enabled_by(&self) -> impl Iterator<Item = &str> {
        self.enabled_by.iter().copied().filter(|&e| e != "default")
    }

    pub(crate) fn enabled_by_default(&self) -> bool {
        self.enabled_by.contains("default")
    }

    pub(crate) fn referenced(&self) -> bool {
        !self.enabled_by.is_empty()
    }

    fn set_comment(&mut self, comment: &'a str) {
        if !self.comment.is_empty() {
            return;
        }
        // skip trivial repetition
        let trimmed_comment = comment.trim();
        // TODO: check against target package name too
        if trimmed_comment == self.key || self.enables_deps.contains_key(trimmed_comment) || self.enables_features.contains(trimmed_comment) {
            return;
        }
        self.comment = comment;
    }
}

pub struct FeaturesPage<'a> {
    pub(crate) features: Vec<Feat<'a>>,
    pub(crate) only_dependencies: Vec<Feat<'a>>,
    pub(crate) ver: &'a RichCrateVersion,
    renderer: &'a Renderer,
    kitchen_sink: &'a KitchenSink,
    pub(crate) default_feature_is_empty: bool,

    pub(crate) items_enabled_by_features: &'a FeaturesEnableItems,
    all_deps: HashMap<&'a str, DepMetaKind<'a>>,
    pub(crate) features_enabled_by_default: HashSet<&'a str>,
    pub(crate) cargo_toml_url: Option<String>,
    pub(crate) has_long_keys: bool,
    pub(crate) all_features_are_boring: bool,
    pub(crate) removed_underscore_features: bool,
    pub(crate) preface: String,
    pub(crate) deps_preface: String,
    dep_comment_once: RefCell<HashSet<(&'a str, &'a str)>>,
}

pub(crate) struct DepMeta<'a> {
    pub dep: &'a Dependency,
    pub is_optional: bool,
    pub only_for_targets: BTreeSet<&'a str>,
}

#[derive(Default)]
struct DepMetaKind<'a> {
    pub normal: Option<DepMeta<'a>>,
    pub build: Option<DepMeta<'a>>,
    pub dev: Option<DepMeta<'a>>,
    pub comment: &'a str,
    /// req matches old dep
    pub not_latest: Option<VersionReq>,
    pub target_crate_features: Option<HashMap<SmolStr, Vec<SmolStr>>>,
}

impl<'a> DepMetaKind<'a> {
    fn entry(&mut self, kind: DependencyKind) -> &mut Option<DepMeta<'a>> {
        match kind {
            DependencyKind::Normal => &mut self.normal,
            DependencyKind::Dev => &mut self.dev,
            DependencyKind::Build => &mut self.build,
        }
    }

    pub fn best(&self, prefer_optional: bool) -> Option<(&DepMeta<'a>, DependencyKind)> {
        [
            (&self.normal, DependencyKind::Normal),
            (&self.build, DependencyKind::Build),
            (&self.dev, DependencyKind::Dev),
        ].into_iter()
        .filter_map(|(d, k)| Some((d.as_ref()?, k)))
        .find(move |(d, _)| !prefer_optional || d.is_optional)
    }

    fn set_comment(&mut self, key: &str, comment: &'a str) {
        if !self.comment.is_empty() {
            return;
        }
        let trimmed_comment = comment.trim();
        if trimmed_comment == key {
            return;
        }
        // skip trivial repetition
        if let Some((d, _)) = self.best(false) {
            if d.dep.package().map_or(false, move |p| p == trimmed_comment) {
                return;
            }
        }
        self.comment = comment;
    }
}

pub(crate) struct DepSummary<'a> {
    pub package: &'a str,
    pub m: &'a DepMeta<'a>,
    pub dep_kind: DependencyKind,
    pub comment: &'a str,
    /// If req matches old ver
    pub not_latest: Option<VersionReq>,
    pub target_crate_features: Option<&'a HashMap<SmolStr, Vec<SmolStr>>>,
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
        let in_features = krate.features();
        let has_explicit_default = in_features.contains_key("default");
        let items_enabled_by_features = krate.features_enable_items();
        let is_test_related_crate = krate.category_slugs().iter().any(|s| s == "development-tools::testing");
        let is_profiling_related_crate = krate.category_slugs().iter().any(|s| s == "development-tools::profiling");

        // explicit features never overlap with deps, unless using "dep:" syntax
        let mut all_features: HashMap<&str, _> = in_features.iter().take(1000).map(|(key, f)| (key.as_str(), f.as_slice()))
            .chain(if has_explicit_default { None } else { Some(("default", &[][..])) }) // there must always be the default key
            .map(|(feature_key, actions)| {
                // coalesce dep_feature
                let mut enables_deps = BTreeMap::new();
                let mut enables_features = BTreeSet::new();
                actions.iter().for_each(|action| {
                    let mut parts = action.splitn(2, '/');
                    let mut atarget = parts.next().unwrap_or_default();
                    let dep_feature = parts.next();

                    let is_dep_prefix = if let Some(k) = atarget.strip_prefix("dep:") { atarget = k; true } else { false };
                    let is_conditional = if let Some(k) = atarget.strip_suffix('?') { atarget = k; true  } else { false };

                    // dep-feature is old, doesn't actually mean it's dep:only!
                    let is_dep_only = is_dep_prefix || is_conditional;
                    if is_dep_only || dep_feature.is_some() {
                        let action = enables_deps.entry(atarget).or_insert(DepAction {
                            is_conditional,
                            is_dep_only,
                            dep_features: vec![],
                        });
                        if !is_conditional { action.is_conditional = false; }
                        if let Some(df) = dep_feature { action.dep_features.push(df); }
                    } else {
                        // dep/foo can be both
                        enables_features.insert(atarget);
                    }
                });

                (feature_key, Feat {
                    key: feature_key,
                    merged_keys: vec![],
                    enables_features,
                    required_by: vec![],
                    enables_deps,
                    order: if feature_key == "default" { Order::Default } else { Order::OtherExplicit },
                    explicit: true,
                    comment: "", // fixed later
                    enabled_by: BTreeSet::new(), // fixed later
                })
            }).collect();

        // TODO: fetch crates that it enables, and read their comments
        // TODO: handle "full" and "all" like std? "test-util"

        // sort build dev deps last?

        let mut referenced_as_dep = HashMap::default(); // features and deps mentioned in [features]
        all_features.values().for_each(|f| {
            f.enables_deps.iter().for_each(|(&dep_key, a)| {
                referenced_as_dep.insert(dep_key, a.is_dep_only);
            });
            f.enables_features.iter().copied().for_each(|feature_key| {
                referenced_as_dep.entry(feature_key).or_insert(false); // don't overwrite dep
            });
        });

        // First one wins, so order is important
        let target_deps = krate.direct_dependencies_targets();
        let mut all_deps = HashMap::default();
        Self::add_implied_optional_deps(&mut all_deps, krate.direct_dependencies_normal(), &mut all_features, &mut referenced_as_dep, DependencyKind::Normal, None);
        Self::add_implied_optional_deps(&mut all_deps, krate.direct_dependencies_build(), &mut all_features, &mut referenced_as_dep, DependencyKind::Build, None);
        Self::add_implied_optional_deps(&mut all_deps, krate.direct_dependencies_dev(), &mut all_features, &mut referenced_as_dep, DependencyKind::Dev, None);
        for (target_cfg, target_deps) in target_deps  {
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Normal, Some(target_cfg));
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.build_dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Build, Some(target_cfg));
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.dev_dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Dev, Some(target_cfg));
        }
        drop(referenced_as_dep);

        let manifest = krate.manifest();
        manifest.bin.iter().for_each(|bin| {
            for f in &bin.required_features {
                if let Some(f) = all_features.get_mut(f.as_str()) {
                    f.required_by.push(bin.name.as_deref().unwrap_or_else(|| {
                        if manifest.bin.len() == 1 { "" } else { krate.short_name() }
                    }));
                }
            }
        });

        // Set enabled_by
        let mut all_enabled_by = HashMap::default();
        all_features.iter().for_each(|(feature_key, f)| {
            f.enables_features.iter().copied()
                .for_each(|action_key| {
                    all_enabled_by.entry(action_key).or_insert_with(BTreeSet::new).insert(*feature_key);
                });
        });

        // TODO: resolve features recursively? ["enables_foo", "foo?/x"] may happen
        all_enabled_by.into_iter().for_each(|(key, enabled_by)| {
            if let Some(f) = all_features.get_mut(key) {
                f.enabled_by = enabled_by;
                // referenced implicit features are probably just deps in the pre-"dep:" scheme
                if !f.explicit && f.order == Order::OtherDependency && !f.enabled_by.is_empty() {
                    f.order = Order::OtherImplicitLast;
                }
            }
        });

        // find __features
        let mut janky_features = HashMap::default();
        all_features.retain(|&k, f| if k.starts_with('_') &&
            f.enables_deps.is_empty() && // can't be bothered to merge actions properly
            !items_enabled_by_features.contains_key(k) && // that is useful info
            !f.enables_features.iter().any(|k| k.starts_with('_')) // recursive bad features are too annoying to remove
            {
                janky_features.insert(k, (std::mem::take(&mut f.enables_features), std::mem::take(&mut f.enabled_by))); false
            } else { true });

        let removed_underscore_features = !janky_features.is_empty();
        // remove __features
        janky_features.into_iter().for_each(|(bad_feature, (bad_enables_features, bad_enabled_by))| {
            bad_enabled_by.iter().for_each(|&affected| {
                if let Some(f) = all_features.get_mut(affected) {
                    f.enables_features.remove(bad_feature);
                    f.enables_features.extend(&bad_enables_features);
                    f.enables_deps.remove(bad_feature);
                }
            });
            bad_enables_features.into_iter().for_each(|target| {
                if let Some(f) = all_features.get_mut(target) {
                    f.enabled_by.remove(bad_feature);
                    f.enabled_by.extend(&bad_enabled_by);
                }
            });
        });

        let mut preface = String::new();
        let mut deps_preface = String::new();
        if let Some(d) = krate.detailed_features() {
            Self::add_sort_order_and_comments(&mut preface, &mut deps_preface, d, &mut all_features, &mut all_deps)
        }

        let default_feature = all_features.get("default");
        let features_enabled_by_default = default_feature.into_iter().flat_map(|f| f.enables_features.iter().chain(f.enables_deps.keys()).copied()).collect();
        let default_feature_is_empty = default_feature.map_or(true, |f| f.enables_deps.is_empty() && f.enables_features.is_empty() && !f.referenced());
        let default_feature_has_comment = default_feature.map_or(false, |f| !f.comment.is_empty());
        // just don't bother showing it if it's a dud
        if default_feature_is_empty && !default_feature_has_comment {
            all_features.remove("default");
        }


        let (mut features_resolved, mut only_dependencies): (Vec<_>, _) = all_features.into_values().partition(|f| f.explicit);
        Self::sort(&mut features_resolved, is_test_related_crate, is_profiling_related_crate);
        Self::sort(&mut only_dependencies, is_test_related_crate, is_profiling_related_crate);


        let has_long_keys = features_resolved.iter().any(|f| f.key.len() > 30 || f.merged_keys.iter().any(|f| f.len() > 25));
        if features_resolved.len() >= 5 {
            Self::merge(&mut features_resolved, items_enabled_by_features, has_long_keys);
        }

        let all_features_are_boring = only_dependencies.is_empty() && items_enabled_by_features.is_empty() &&
            features_resolved.iter().all(|f| f.comment.is_empty() && f.required_by.is_empty())
            && all_deps.values().all(|d| d.comment.is_empty());

        let index = kitchen_sink.index()?;
        all_deps.iter_mut().for_each(move |(&dep_key, dep_meta)| {
            if let Some((dep, _)) = dep_meta.best(false) {
                if let Some((not_latest, target_crate_features)) = Self::target_crate_features_for_dependency(dep.dep, dep_key, index) {
                    dep_meta.target_crate_features = Some(target_crate_features);
                    dep_meta.not_latest = not_latest;
                }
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
            items_enabled_by_features,
            all_deps,
            features_enabled_by_default,
            all_features_are_boring,
            removed_underscore_features,
            dep_comment_once: Default::default(),
        })
    }

    /// get actual features from the index (used later to remove irrelevant defaults)
    /// first arg is version if it wasn't latest
    fn target_crate_features_for_dependency(dep: &Dependency, name: &str, index: &Index) -> Option<(Option<VersionReq>, HashMap<SmolStr, Vec<SmolStr>>)> {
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

    fn merge(features: &mut Vec<Feat<'a>>, items_enabled: &'a FeaturesEnableItems, has_long_keys: bool) {
        let mut last: Option<&mut Feat<'a>> = None;
        let mut merged_some = false;
        for f in features.iter_mut() {
            if f.key == "default" {
                last = None;
                continue;
            }
            if let Some(last) = last.as_mut() {
                if f.comment == last.comment &&
                f.explicit && last.explicit &&
                f.enables_deps == last.enables_deps &&
                f.enables_features == last.enables_features &&
                f.enabled_by == last.enabled_by &&
                f.required_by == last.required_by &&
                items_enabled.get(f.key) == items_enabled.get(last.key) {
                    let mut key_text_len = f.key.len() as u32 + last.key.len() as u32 + last.merged_keys.iter().map(|k| k.len() as u32 + 3).sum::<u32>();
                    if has_long_keys {
                        key_text_len = key_text_len * 2 / 3;
                    }
                    let labels_len = last.enabled_by.iter().map(|k| k.len().min(30) as u32 + 2).sum::<u32>() * 2 / 3;
                    let features_len = last.enables_features.iter().map(|k| k.len().min(30) as u32).sum::<u32>() * 3 / 4;
                    // either fit all on one line, or if the line has to be long anyway, then cram it
                    if features_len < 80 && (key_text_len < 38 || key_text_len + labels_len + features_len < 50 || labels_len + features_len > 50) {
                        last.merged_keys.push(last.key);
                        last.key = f.key;
                        f.key = "";

                        merged_some = true;
                        continue;
                    }
                }
            }
            last = Some(f);
        }
        if merged_some {
            features.retain(|f| !f.key.is_empty());
        }
    }

    /// Sort only items between comments, because comments sometimes say "features below are xxx"
    fn sort(features: &mut [Feat<'a>], is_test_related_crate: bool, is_profiling_related_crate: bool) {
        let cmp = |a: &Feat, b: &Feat| a.order.cmp(&b.order)
            .then_with(|| a.enabled_by.len().cmp(&b.enabled_by.len()))
            .then_with(|| b.enables_features.len().cmp(&a.enables_features.len()))
            .then_with(|| a.key.cmp(b.key));
        // sort first by best-known order
        features.sort_unstable_by(cmp);

        // find de-facto "all" feature
        let mut changed = false;
        let num_features = features.len()/2;
        // rev because last max wins
        if let Some(biggest) = features.iter_mut().rev().max_by_key(|f| f.enables_features.len()) {
            if biggest.order >= Order::OtherExplicit && biggest.enables_features.len() > 5.max(num_features/2) {
                biggest.order = Order::Full;
                changed = true;
            }
        }

        features.iter_mut().filter(|f| f.comment.is_empty()).for_each(|f| {
            if let Some(o) = Self::order_for_feature_name(f.key, is_test_related_crate, is_profiling_related_crate) {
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

    fn add_sort_order_and_comments(preface: &mut String, deps_preface: &mut String, details: &'a DetailedFeatures, all_features: &mut HashMap<&'a str, Feat<'a>>, all_deps: &mut HashMap<&'a str, DepMetaKind<'a>>) {
        // Apply manual order and comments to [features] section
        for (i, det) in details.features.iter().enumerate() {
            if !det.key.is_empty() {
                if let Some(f) = all_features.get_mut(&*det.key) {
                    f.order = Order::Manual(i as _);
                    f.set_comment(&det.comment);
                }
            } else {
                *preface = det.comment.clone();
            }
        }

        if let Some(det) = details.normal.iter().find(|d| d.key.is_empty()) {
            *deps_preface = det.comment.clone();
        }

        // Apply manual order and comments to [dependencies] sections
        let deps_comments = [
            details.normal.as_slice(),
            details.build.as_slice(),
            details.dev.as_slice(),
        ];
        for (i, src) in deps_comments.into_iter().flatten().enumerate() {
            if src.key.is_empty() { continue; }

            if !src.comment.is_empty() {
                if let Some(dep) = all_deps.get_mut(&*src.key) {
                    // TODO: don't use dev dep comment, unless only dep one is optional?
                    dep.set_comment(&src.key, &src.comment);
                }
            }
            if let Some(f) = all_features.get_mut(&*src.key) {
                if matches!(f.order, Order::OtherDependency | Order::OtherImplicitLast) {
                    f.order = Order::Dependency(i as _);
                }
            }
        }
    }

    pub(crate) fn items_enabled_by_feature(&self, feature: &Feat) -> Option<Vec<&str>> {
        let items = self.items_enabled_by_features.get(feature.key)?.as_slice();
        let items: Vec<_> = items.iter()
            .map(|item| item.as_str())
            .filter(|&item| !feature.comment.contains(&*item)).collect();

        (!items.is_empty()).then_some(items)
    }

    pub(crate) fn if_is_dep<'x: 'a>(&'x self, f: &Feat<'a>) -> Option<DepSummary<'a>> {
        if f.explicit { return None; } // unless it only has [dep:foo]?
        debug_assert!(f.enables_features.is_empty());
        debug_assert!(f.enables_deps.keys().eq([&f.key]));
        self.dep_for_key(f.key, true)
    }

    fn dep_for_key(&'a self, dep_key: &'a str, prefer_optional: bool) -> Option<DepSummary<'a>> {
        let d = self.all_deps.get(dep_key)?;
        let (m, dep_kind) = d.best(prefer_optional)?;
        Some(DepSummary {
            package: m.dep.package().unwrap_or(dep_key),
            m, dep_kind,
            comment: d.comment,
            target_crate_features: d.target_crate_features.as_ref(),
            not_latest: d.not_latest.clone(),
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

    fn add_implied_optional_deps(all_deps: &mut HashMap<&'a str, DepMetaKind<'a>>, deps: &'a BTreeMap<String, Dependency>, all_features: &mut HashMap<&'a str, Feat<'a>>, referenced_as_dep: &mut HashMap<&'a str, bool>, dep_kind: DependencyKind, only_for_target: Option<&'a str>) {
        for (key, dep) in deps.iter().take(1000) {
            let key = key.as_str();

            // We need to know about all deps referenced by features, or all optional ones.
            // We won't see optional build or dev dep feature, if there's normal non-optional dep. Not a big deal?
            let is_optional = dep.optional();
            let referenced = referenced_as_dep.get(key).copied();

            // if we added one for normal, then keep adding build and dev
            let entry = all_deps.entry(key);
            if !is_optional && referenced.is_none() && matches!(entry, Entry::Vacant(_)) {
                continue;
            }

            let out = entry.or_insert_with(DepMetaKind::default).entry(dep_kind).get_or_insert_with(|| DepMeta {
                dep,
                is_optional,
                // if creating, this is the first time seeing the dep, so it is target-specific, since general deps were processed earlier
                only_for_targets: only_for_target.into_iter().collect(),
            });
            // if already saw a target-specific dep, keep collecting targets
            if let Some(target) = only_for_target {
                if !out.only_for_targets.is_empty() {
                    out.only_for_targets.insert(target);
                }
            } else {
                debug_assert!(out.only_for_targets.is_empty());
            }

            if is_optional && referenced != Some(true) {
                all_features.entry(key).or_insert_with(|| Feat {
                    order: Order::OtherDependency,
                    key,
                    merged_keys: vec![],
                    enables_features: BTreeSet::default(),
                    enables_deps: BTreeMap::from_iter([(key, DepAction {
                        is_dep_only: false,
                        is_conditional: false,
                        dep_features: vec![],
                    })]),
                    enabled_by: BTreeSet::new(), // will do later
                    comment: "",
                    required_by: vec![],
                    explicit: false,
                });
            }
        }
    }
}

pub(crate) struct ActionsCombined<'a> {
    /// key, conditional, dep
    pub deps: Vec<(&'a str, bool, DepSummary<'a>)>,
    pub dep_features: &'a [&'a str],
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
    pub fn all_features(&self) -> impl Iterator<Item = ((&str, Option<&str>), &str)> {
        let feature_names = self.dep_features.iter().copied()
            .chain(self.extra_dep_features.iter().map(|s| s.as_str()))
            .filter(|&f| f != "default")
            .map(|f| (f, None))
            .chain(if self.default_features { Some(("default", self.default_is)) } else { None });
        let mut n = 0;
        let deps = self.deps.as_slice();
        let example_deps = std::iter::from_fn(move || {
            let some_dep = deps.get(n % deps.len()).map(|(_, _, s)| s.package);
            n += 1;
            some_dep
        });
        feature_names.zip(example_deps)
    }
}

impl<'a> FeaturesPage<'a> {
    /// Merge adjacent actions to reduce repetition
    pub(crate) fn enables_deps_merged(&'a self, feature: &'a Feat) -> Option<(&'static str, Vec<ActionsCombined<'a>>)> {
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

            if !s.comment.is_empty() && (s.comment == feature.comment || s.comment == dep_key) {
                s.comment = "";
            }
            let show_comment = !s.comment.is_empty() &&
                self.dep_comment_once.borrow_mut().insert((s.package, s.comment)) &&
                unique_comments.insert(s.comment);

            // if it's an implicit feature from an optional dep, use optional dep's features
            let (extra_dep_features, default_features) = if !feature.explicit && action.dep_features.is_empty() {
                let reqs = s.m.dep.req_features();
                let has_default = s.m.dep.detail().map_or(true, |d| d.default_features) || reqs.iter().any(|r| r == "default");
                (reqs, has_default)
            } else { (&[][..], action.dep_features.contains(&"default")) };

            if let Some(dc) = out.last_mut() {
                // don't merge if they have comments, so that comment can be printed on its own line
                if !show_comment && !dc.show_comment &&
                    dc.dep_features == action.dep_features &&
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
            let all_boring = only.deps.iter().all(move |(key, is_conditional, s)| {
                s.not_latest.is_none() &&
                !is_conditional && s.dep_kind == DependencyKind::Normal &&
                *key == feature.key && s.package == feature.key
            });
            if all_boring {
                let has_any_features_set = only.all_features().next().is_some();
                intro_text = if has_any_features_set { "With" } else { "" };

                if !has_any_features_set && !only.show_comment && self.items_enabled_by_feature(feature).is_none() {
                    return None; // default values, no deps no comments, nothing to show
                }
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
