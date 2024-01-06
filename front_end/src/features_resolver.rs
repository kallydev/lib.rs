use ahash::HashMap;
use crate::features::Order;
use kitchen_sink::DependencyKind;
use rich_crate::Dependency;
use rich_crate::Manifest;
use semver::VersionReq;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::hash_map::Entry;
use util::SmolStr;

pub(crate) struct FeaturesResolver<'a> {
    pub all_features: HashMap<&'a str, Feat<'a>>,
    pub all_deps: HashMap<&'a str, DepMetaKind<'a>>,
    pub removed_underscore_features: bool,
}

#[derive(Debug, PartialEq)]
pub struct DepAction<'a> {
    /// has ?
    pub is_conditional: bool,
    /// has dep: or ?
    pub is_dep_only: bool,
    /// text after slash (combined from multiple instances)
    pub dep_features: Vec<&'a str>,
}

#[derive(Debug)]
pub struct Feat<'a> {
    pub(crate) order: Order,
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

    pub(crate) fn set_comment(&mut self, comment: &'a str) {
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

pub struct DepMeta<'a> {
    pub dep: &'a Dependency,
    pub is_optional: bool,
    pub only_for_targets: BTreeSet<&'a str>,
}

#[derive(Default)]
pub struct DepMetaKind<'a> {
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

    pub(crate) fn best(&self, prefer_optional: bool) -> Option<(&DepMeta<'a>, DependencyKind)> {
        [
            (&self.normal, DependencyKind::Normal),
            (&self.build, DependencyKind::Build),
            (&self.dev, DependencyKind::Dev),
        ].into_iter()
        .filter_map(|(d, k)| Some((d.as_ref()?, k)))
        .find(move |(d, _)| !prefer_optional || d.is_optional)
    }

    pub(crate) fn set_comment(&mut self, key: &str, comment: &'a str) {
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

impl<'a> FeaturesResolver<'a> {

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

    pub(crate) fn new(krate: &'a Manifest, items_enabled_by_features: &HashMap<SmolStr, Vec<String>>) -> Self {
        let has_explicit_default = krate.features.contains_key("default");

        // explicit features never overlap with deps, unless using "dep:" syntax
        let mut all_features: HashMap<&str, _> = krate.features.iter().take(1000).map(|(key, f)| (key.as_str(), f.as_slice()))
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

        let mut referenced_as_dep = HashMap::default();
        // features and deps mentioned in [features]
        all_features.values().for_each(|f| {
            f.enables_deps.iter().for_each(|(&dep_key, a)| {
                referenced_as_dep.insert(dep_key, a.is_dep_only);
            });
            f.enables_features.iter().copied().for_each(|feature_key| {
                referenced_as_dep.entry(feature_key).or_insert(false); // don't overwrite dep
            });
        });

        // First one wins, so order is important
        let mut all_deps = HashMap::default();
        Self::add_implied_optional_deps(&mut all_deps, &krate.dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Normal, None);
        Self::add_implied_optional_deps(&mut all_deps, &krate.build_dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Build, None);
        Self::add_implied_optional_deps(&mut all_deps, &krate.dev_dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Dev, None);
        for (target_cfg, target_deps) in &krate.target  {
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Normal, Some(target_cfg));
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.build_dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Build, Some(target_cfg));
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.dev_dependencies, &mut all_features, &mut referenced_as_dep, DependencyKind::Dev, Some(target_cfg));
        }
        drop(referenced_as_dep);

        krate.bin.iter().for_each(|bin| {
            for f in &bin.required_features {
                if let Some(f) = all_features.get_mut(f.as_str()) {
                    f.required_by.push(bin.name.as_deref().unwrap_or_else(|| {
                        if krate.bin.len() == 1 { "" } else { krate.package().name() }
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

        Self {
            all_features,
            all_deps,
            removed_underscore_features,
        }
    }
}
