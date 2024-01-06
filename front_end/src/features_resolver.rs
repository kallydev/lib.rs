use ahash::HashMap;
use kitchen_sink::DependencyKind;
use rich_crate::Dependency;
use rich_crate::Manifest;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::hash_map::Entry;

pub(crate) struct FeaturesResolver<'a> {
    pub all_features: HashMap<&'a str, Feature<'a>>,
    pub all_deps: HashMap<&'a str, DepMetaKind<'a>>,
    pub removed_underscore_features: bool,
}

/// How an enabled feature affects the dependency
#[derive(Debug, PartialEq)]
pub struct DepAction<'a> {
    /// Uses `?` syntax, so it doesn't enable the depenency
    pub is_conditional: bool,
    /// Uses `dep:` or `?` syntax, so it doesn't imply a feature name
    pub is_dep_only: bool,
    /// Features of the dependency to enable (text after slash, possibly combined from multiple instances)
    pub dep_features: Vec<&'a str>,
}

#[derive(Debug)]
pub struct Feature<'a> {
    /// Name of the feature
    pub(crate) key: &'a str,
    /// Deps by their manifest key (the key isn't always the same as the crate name)
    pub(crate) enables_deps: BTreeMap<&'a str, DepAction<'a>>,
    /// Enables these explicitly named features
    pub(crate) enables_features: BTreeSet<&'a str>,
    /// Keys of other features that enable this feature (this is shallow, not recursive)
    pub(crate) enabled_by: BTreeSet<&'a str>,

    /// Names of binaries that have `required-features = [this feature]`
    pub(crate) required_by_bins: Vec<&'a str>,

    /// If true, it's from `[features]`. If false, it's from `[dependencies]`.
    pub(crate) explicit: bool,
}

impl<'a> Feature<'a> {
    /// `enabled_by` except `"default"`
    pub(crate) fn non_default_enabled_by(&self) -> impl Iterator<Item = &str> {
        self.enabled_by.iter().copied().filter(|&e| e != "default")
    }

    pub(crate) fn is_enabled_by_default(&self) -> bool {
        self.enabled_by.contains("default")
    }

    /// Is any feature using this one?
    pub(crate) fn is_referenced(&self) -> bool {
        !self.enabled_by.is_empty()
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
}

impl<'a> DepMetaKind<'a> {
    fn get_mut(&mut self, kind: DependencyKind) -> &mut Option<DepMeta<'a>> {
        match kind {
            DependencyKind::Normal => &mut self.normal,
            DependencyKind::Dev => &mut self.dev,
            DependencyKind::Build => &mut self.build,
        }
    }
}

impl<'a> FeaturesResolver<'a> {
    fn add_implied_optional_deps(all_deps: &mut HashMap<&'a str, DepMetaKind<'a>>, deps: &'a BTreeMap<String, Dependency>, all_features: &mut HashMap<&'a str, Feature<'a>>, referenced_as_dep: &mut HashMap<&'a str, bool>, dep_kind: DependencyKind, only_for_target: Option<&'a str>) {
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

            let out = entry.or_insert_with(DepMetaKind::default).get_mut(dep_kind).get_or_insert_with(|| DepMeta {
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
                all_features.entry(key).or_insert_with(|| Feature {
                    key,
                    enables_features: BTreeSet::default(),
                    enables_deps: BTreeMap::from_iter([(key, DepAction {
                        is_dep_only: false,
                        is_conditional: false,
                        dep_features: vec![],
                    })]),
                    enabled_by: BTreeSet::new(), // will do later
                    required_by_bins: vec![],
                    explicit: false,
                });
            }
        }
    }

    pub(crate) fn new(krate: &'a Manifest, always_keep: &dyn Fn(&str) -> bool) -> Self {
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

                (feature_key, Feature {
                    key: feature_key,
                    enables_features,
                    required_by_bins: vec![],
                    enables_deps,
                    explicit: true,
                    enabled_by: BTreeSet::new(), // fixed later
                })
            }).collect();

        let all_deps = Self::add_deps(krate, &mut all_features);

        Self::set_required_by_bins(krate, &mut all_features);

        Self::set_enabled_by(&mut all_features);

        let removed_underscore_features = Self::remove_underscore_features(&mut all_features, always_keep);

        Self {
            all_features,
            all_deps,
            removed_underscore_features,
        }
    }

    fn add_deps(krate: &'a Manifest, all_features: &mut HashMap<&'a str, Feature<'a>>) -> HashMap<&'a str, DepMetaKind<'a>> {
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
        Self::add_implied_optional_deps(&mut all_deps, &krate.dependencies, all_features, &mut referenced_as_dep, DependencyKind::Normal, None);
        Self::add_implied_optional_deps(&mut all_deps, &krate.build_dependencies, all_features, &mut referenced_as_dep, DependencyKind::Build, None);
        for (target_cfg, target_deps) in &krate.target  {
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.dependencies, all_features, &mut referenced_as_dep, DependencyKind::Normal, Some(target_cfg));
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.build_dependencies, all_features, &mut referenced_as_dep, DependencyKind::Build, Some(target_cfg));
        }
        Self::add_implied_optional_deps(&mut all_deps, &krate.dev_dependencies, all_features, &mut referenced_as_dep, DependencyKind::Dev, None);
        for (target_cfg, target_deps) in &krate.target  {
            Self::add_implied_optional_deps(&mut all_deps, &target_deps.dev_dependencies, all_features, &mut referenced_as_dep, DependencyKind::Dev, Some(target_cfg));
        }
        all_deps
    }

    fn set_required_by_bins(krate: &'a Manifest, all_features: &mut HashMap<&'a str, Feature<'a>>) {
        krate.bin.iter().for_each(|bin| {
            for f in &bin.required_features {
                if let Some(f) = all_features.get_mut(f.as_str()) {
                    f.required_by_bins.push(bin.name.as_deref().unwrap_or_else(|| krate.package().name()));
                }
            }
        });
    }

    fn set_enabled_by(all_features: &mut HashMap<&'a str, Feature<'a>>) {
        // Set enabled_by
        let mut all_enabled_by = HashMap::default();
        all_features.iter().for_each(|(&feature_key, f)| {
            f.enables_features.iter().copied()
                .for_each(|action_key| {
                    all_enabled_by.entry(action_key).or_insert_with(BTreeSet::new).insert(feature_key);
                });
        });

        // TODO: resolve features recursively? ["enables_foo", "foo?/x"] may happen
        all_enabled_by.into_iter().for_each(|(key, enabled_by)| {
            if let Some(f) = all_features.get_mut(key) {
                f.enabled_by = enabled_by;
            }
        });
    }

    fn remove_underscore_features(all_features: &mut HashMap<&str, Feature<'_>>, always_keep: &dyn Fn(&str) -> bool) -> bool {
        // find __features
        let mut janky_features = HashMap::default();
        all_features.retain(|&k, f| {
            let remove = k.starts_with('_') &&
                f.enables_deps.is_empty() && // can't be bothered to merge actions properly
                !always_keep(k) && // that is useful info
                !f.enables_features.iter().any(|k| k.starts_with('_')); // recursive bad features are too annoying to remove
            if remove {
                janky_features.insert(k, (std::mem::take(&mut f.enables_features), std::mem::take(&mut f.enabled_by))); false
            } else {
                true
            }
        });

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
        removed_underscore_features
    }
}

