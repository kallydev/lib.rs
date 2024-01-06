pub use cargo_toml::Dependency;
pub use cargo_toml::{DepsSet, Edition, Resolver, FeatureSet, MaintenanceStatus, TargetDepsSet};
pub use manifest::Detail;
pub use manifest::DetailedFeatures;
pub use parse_cfg::{Cfg, Target};

use ahash::HashSet;
use cargo_toml::{Manifest, Package, OptionalFile};
use crate::Author;
use crate::Markup;
use crate::Origin;
use crate::Readme;
use crate::SmolStr;
use manifest::IdentifiedBinFile;
use manifest::{is_no_std_feature, is_no_std_keyword};
use repo_url::Repo;
use serde::{Serialize, Deserialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use udedokei::synscrape::FeaturesEnableItems;
use udedokei::synscrape::TextFromSourceCode;
use util::{PushString, CowAscii};

#[derive(Debug, Clone)]
pub struct RichCrateVersion {
    origin: Origin,
    derived: Derived,
    authors: Vec<Author>,
    repo: Option<Repo>,

    // Manifest content
    manifest: Manifest,
}

pub struct RichCrateRepoInfo<'a> {
    pub repo: &'a Repo,
    pub exact_url: Option<String>,
    pub project_url: String,
}

/// Data for a specific version of a crate.
///
/// Crates.rs uses this only for the latest version of a crate.
impl RichCrateVersion {
    pub fn new(origin: Origin, manifest: Manifest, derived: Derived) -> Self {
        let package = manifest.package();
        if let Origin::GitHub { .. } = &origin {
            debug_assert!(package.repository().is_some());
        }
        let s = Self {
            origin,
            repo: package.repository().and_then(|r| Repo::new(r).ok()),
            authors: match package.authors() {
                [one] => one.split(',').map(Author::new).collect(), // common mistake to use comma-separated string
                rest => rest.iter().map(|a| Author::new(a)).collect(),
            },
            derived,
            manifest,
        };
        if let Origin::GitHub { .. } = &s.origin {
            debug_assert!(s.repo.is_some());
        }
        s
    }

    fn package(&self) -> &Package {
        self.manifest.package()
    }

    #[inline]
    #[must_use] pub fn homepage(&self) -> Option<&str> {
        self.package().homepage()
    }

    #[must_use] pub fn documentation(&self) -> Option<&str> {
        self.package().documentation()
    }

    #[must_use] pub fn edition(&self) -> Edition {
        self.package().edition()
    }

    #[must_use] pub fn has_own_keywords(&self) -> bool {
        !self.package().keywords().is_empty()
    }

    #[must_use] pub fn has_own_categories(&self) -> bool {
        !self.package().categories().is_empty()
    }

    #[must_use] pub fn manifest_raw_categories(&self) -> &[String] {
        self.package().categories()
    }

    /// Finds preferred capitalization for the name
    #[must_use] pub fn capitalized_name(&self) -> &str {
        &self.derived.capitalized_name
    }

    #[must_use] pub fn category_slugs(&self) -> &[SmolStr] {
        &self.derived.categories
    }

    #[must_use] pub fn license(&self) -> Option<&str> {
        self.package().license()
    }

    #[must_use] pub fn license_name(&self) -> Option<&str> {
        self.package().license().map(|s| match s {
            "" => "(unspecified)",
            "MIT OR Apache-2.0" | "MIT/Apache-2.0" | "MIT / Apache-2.0" => "MIT/Apache",
            "Apache-2.0/ISC/MIT" => "MIT/Apache/ISC",
            "BSD-3-Clause AND Zlib" => "BSD+Zlib",
            "CC0-1.0" => "CC0",
            s => s,
        })
    }

    #[must_use] pub fn license_file(&self) -> Option<&Path> {
        self.package().license_file()
    }

    /// Either original keywords or guessed ones
    #[must_use] pub fn keywords(&self) -> &[SmolStr] {
        &self.derived.keywords
    }

    /// Globally unique URL-like string identifying source & the crate within that source
    #[inline]
    #[must_use] pub fn origin(&self) -> &Origin {
        &self.origin
    }

    #[must_use] pub fn docs_rs_url(&self) -> Option<String> {
        Some(format!("https://docs.rs/{}/{}/{}", self.short_name(), self.version(), self.short_name()))
    }

    /// Readable name
    #[inline]
    #[must_use] pub fn short_name(&self) -> &str {
        &self.package().name
    }

    /// Without trailing '.' to match website's style
    #[must_use] pub fn description(&self) -> Option<&str> {
        let d = self.package().description()
            .filter(|&d| d != "description")? // win crates
            .trim();

        if d.contains(". ") { // multiple sentences, leave them alone
            return Some(d)
        }
        Some(d.trim_end_matches('.'))
            .filter(|&d| d != self.short_name()) // spams
    }

    /// Only explicitly-specified authors
    #[must_use] pub fn authors(&self) -> &[Author] {
        &self.authors
    }

    #[inline]
    #[must_use] pub fn repository(&self) -> Option<&Repo> {
        self.repo.as_ref()
    }

    #[must_use]
    pub fn cargo_toml_url(&self) -> Option<String> {
        self.repository().map(|repo| {
            let relpath = self.derived.path_in_repo.as_deref().unwrap_or("").trim_end_matches('/');
            let cargo_toml_path = format!("{relpath}{}Cargo.toml", if !relpath.is_empty() {"/"} else {""});

            let sha1 = self.derived.vcs_info_git_sha1.filter(|_| !self.derived.canonical_http_url_sha1_broken);
            repo.canonical_http_url_sha1(&cargo_toml_path, sha1)
        })
    }

    pub fn repository_http_url(&self) -> Option<RichCrateRepoInfo> {
        self.repository().map(|repo| {
            let relpath = self.derived.path_in_repo.as_deref().unwrap_or("");
            // URLs with sha1 are ugly, so use them only if we know the sha1 is valid.
            let sha1 = self.derived.vcs_info_git_sha1.filter(|_| !self.derived.canonical_http_url_sha1_broken);
            let project_url = repo.canonical_http_url("", None);
            let exact_url = if !relpath.is_empty() || sha1.is_some() {
                Some(repo.canonical_http_url_sha1(relpath, sha1)).filter(|u| u != &project_url)
            } else { None };
            RichCrateRepoInfo {
                repo,
                exact_url,
                project_url,
            }
        })
    }

    pub fn repository_http_url_at_sha1(&self, sha1: &[u8; 20]) -> Option<String> {
        self.repository().map(|repo| {
            let relpath = self.derived.path_in_repo.as_deref().unwrap_or("");
            repo.canonical_http_url_sha1(relpath, Some(*sha1))
        })
    }

    /// The path may be from `vcs_info` (not trusted)
    #[must_use] pub fn has_path_in_repo(&self) -> bool {
        self.derived.path_in_repo.is_some()
    }

    #[must_use] pub fn readme(&self) -> Option<&Readme> {
        self.derived.readme.as_ref()
    }

    #[must_use] pub fn readme_was_missing(&self) -> bool {
        self.derived.readme_was_missing
    }

    #[must_use] pub fn readme_raw_path(&self) -> Option<&Path> {
        self.package().readme().as_path()
    }

    /// Contents of the `src/lib.rs` from the crate, if available
    #[must_use] pub fn lib_file(&self) -> Option<&str> {
        self.derived.lib_file.as_deref()
    }

    /// Contents of the `src/main.rs` from the crate, if available
    #[must_use] pub fn bin_file(&self) -> Option<&str> {
        self.derived.bin_file.as_deref()
    }

    #[must_use] pub fn lib_file_markdown(&self) -> Option<Markup> {
        self.derived.lib_file.as_ref().and_then(|code| {
            let out = extract_doc_comments(code);
            if !out.trim_start().is_empty() {
                Some(Markup::Markdown(out))
            } else {
                None
            }
        })
    }

    #[must_use] pub fn has_buildrs(&self) -> bool {
        self.derived.has_buildrs || matches!(self.package().build, Some(OptionalFile::Path(_) | OptionalFile::Flag(true)))
    }

    #[must_use] pub fn has_code_of_conduct(&self) -> bool {
        self.derived.has_code_of_conduct
    }

    #[must_use] pub fn has_examples(&self) -> bool {
        !self.manifest.example.is_empty()
    }

    #[must_use] pub fn has_tests(&self) -> bool {
        !self.manifest.test.is_empty()
    }

    #[must_use] pub fn has_benches(&self) -> bool {
        !self.manifest.bench.is_empty()
    }

    #[must_use] pub fn has_badges(&self) -> bool {
        self.manifest.badges.appveyor.is_some() ||
            self.manifest.badges.circle_ci.is_some() ||
            self.manifest.badges.gitlab.is_some() ||
            self.manifest.badges.codecov.is_some() ||
            self.manifest.badges.coveralls.is_some()
    }

    #[must_use] pub fn maintenance(&self) -> MaintenanceStatus {
        self.manifest.badges.maintenance.status
    }

    #[must_use] pub fn links(&self) -> Option<&str> {
        self.manifest.links()
    }

    #[inline]
    #[must_use] pub fn version(&self) -> &str {
        self.package().version()
    }

    pub fn version_semver(&self) -> Result<semver::Version, semver::Error> {
        semver::Version::parse(self.version())
    }

    #[must_use] pub fn is_yanked(&self) -> bool {
        self.derived.is_yanked
    }

    #[must_use] pub fn is_spam(&self) -> bool {
        self.derived.spam
    }

    #[must_use] pub fn is_hidden(&self) -> bool {
        self.derived.hidden
    }

    /// With comments
    #[must_use] pub fn detailed_features(&self) -> Option<&DetailedFeatures> {
        self.derived.features_comments.as_ref()
    }

    /// Feature to item mapping
    #[must_use] pub fn features_enable_items(&self) -> &FeaturesEnableItems {
        &self.derived.features_enable_items
    }

    #[must_use] pub fn lib_name(&self) -> Cow<str> {
        self.manifest.lib.as_ref()
            .and_then(|l| l.name.as_deref().map(Cow::Borrowed))
            .unwrap_or_else(move || {
                self.short_name().as_ascii_normalized(|ch| if ch == b'-' { b'_'} else { ch })
            })
    }

    #[must_use] pub fn has_lib(&self) -> bool {
        !self.is_proc_macro() && (self.derived.lib_file.is_some() || self.manifest.lib.is_some())
    }

    #[must_use] pub fn has_bin(&self) -> bool {
        self.manifest.has_bin()
    }

    #[must_use] pub fn bin_names(&self) -> Vec<&str> {
        self.manifest.bin.iter().map(|bin| {
            bin.name.as_deref().unwrap_or_else(|| self.short_name())
        }).collect()
    }

    // has cargo-prefixed bin
    #[must_use] pub fn has_cargo_bin(&self) -> bool {
        self.manifest.has_cargo_bin()
    }

    #[must_use] pub fn is_proc_macro(&self) -> bool {
        self.manifest.is_proc_macro()
    }

    #[must_use] pub fn is_app(&self) -> bool {
        self.has_bin() && !self.is_proc_macro() && !self.has_lib()
    }

    /// Does it use nightly-only features
    #[must_use] pub fn is_nightly(&self) -> bool {
        self.derived.is_nightly
    }

    #[must_use] pub fn is_no_std(&self) -> bool {
        self.package().categories().iter().any(|c| c == "no-std" || c == "no-std::no-alloc") ||
            self.package().keywords().iter().any(|c| is_no_std_keyword(c)) ||
            self.features().keys().any(|k| is_no_std_feature(k))
    }

    #[must_use] pub fn is_sys(&self) -> bool {
        self.manifest.is_sys(self.has_buildrs())
    }

    #[must_use] pub fn has_runtime_deps(&self) -> bool {
        !self.manifest.dependencies.is_empty() || self.manifest.target.values().any(|target| !target.dependencies.is_empty())
    }

    #[must_use] pub fn features(&self) -> &BTreeMap<String, Vec<String>> {
        &self.manifest.features
    }

    #[must_use] pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Runtime, dev, build
    #[must_use] pub fn direct_dependencies(&self) -> (Vec<RichDep>, Vec<RichDep>, Vec<RichDep>) {
        self.manifest.direct_dependencies()
    }

    #[must_use] pub fn direct_dependencies_targets(&self) -> &TargetDepsSet {
        &self.manifest.target
    }

    #[must_use] pub fn direct_dependencies_normal(&self) -> &BTreeMap<String, Dependency> {
        &self.manifest.dependencies
    }

    #[must_use] pub fn direct_dependencies_dev(&self) -> &BTreeMap<String, Dependency> {
        &self.manifest.dev_dependencies
    }

    #[must_use] pub fn direct_dependencies_build(&self) -> &BTreeMap<String, Dependency> {
        &self.manifest.build_dependencies
    }

    #[must_use] pub fn language_stats(&self) -> &udedokei::Stats {
        &self.derived.language_stats
    }

    #[must_use] pub fn explicit_msrv(&self) -> Option<&str> {
        self.package().rust_version()
    }

    /// compressed (whole tarball) and decompressed (extracted files only)
    #[inline]
    #[must_use] pub fn crate_size(&self) -> (u64, u64) {
        (u64::from(self.derived.crate_compressed_size), u64::from(self.derived.crate_decompressed_size))
    }
}

pub trait ManifestExt {
    fn direct_dependencies(&self) -> (Vec<RichDep>, Vec<RichDep>, Vec<RichDep>);
    fn has_bin(&self) -> bool;
    fn has_cargo_bin(&self) -> bool;
    fn is_proc_macro(&self) -> bool;
    fn is_sys(&self, has_buildrs: bool) -> bool;
    fn links(&self) -> Option<&str>;
}
impl ManifestExt for Manifest {
    fn is_proc_macro(&self) -> bool {
        self.lib.as_ref().map_or(false, |lib| lib.proc_macro)
    }

    fn has_bin(&self) -> bool {
        !self.bin.is_empty()
    }

    fn has_cargo_bin(&self) -> bool {
        // we get binaries normalized, so no need to check for package name
        self.bin.iter().any(|b| b.name.as_ref().map_or(false, |n| n.starts_with("cargo-")))
    }

    fn links(&self) -> Option<&str> {
        self.package().links()
    }

    fn is_sys(&self, has_buildrs: bool) -> bool {
        let name = &self.package().name;
        !self.has_bin() &&
            has_buildrs &&
            !self.is_proc_macro() &&
            (self.links().is_some() ||
                (
                    name.ends_with("-sys") ||
                        name.ends_with("_sys") ||
                        self.package().categories().iter().any(|c| c == "external-ffi-bindings")
                    // _dll suffix is a false positive
                ))
    }

    /// run dev build
    fn direct_dependencies(&self) -> (Vec<RichDep>, Vec<RichDep>, Vec<RichDep>) {
        fn to_dep(dep_key: &str, dep: &Dependency) -> RichDep {
            RichDep {
                package: dep.package().unwrap_or(dep_key).into(),
                user_alias: dep_key.into(),
                dep: dep.clone(),
                only_for_features: BTreeMap::new(),
                only_for_targets: Vec::new(),
                with_features: Vec::new(),
            }
        }
        let mut normal: BTreeMap<SmolStr, RichDep> = self.dependencies.iter().map(|(k, v)| (k.into(), to_dep(k, v))).collect();
        let mut build: BTreeMap<SmolStr, RichDep> = self.build_dependencies.iter().map(|(k, v)| (k.into(), to_dep(k, v))).collect();
        let mut dev: BTreeMap<SmolStr, RichDep> = self.dev_dependencies.iter().map(|(k, v)| (k.into(), to_dep(k, v))).collect();

        fn add_targets(dest: &mut BTreeMap<SmolStr, RichDep>, src: &DepsSet, target: &str) {
            let target = Target::<SmolStr>::parse_generic(target).unwrap_or_else(|_| {
                Target::Cfg(Cfg::Equal("target".into(), target.into()))
            });

            for (dep_key, dep) in src {
                use std::collections::btree_map::Entry::*;
                match dest.entry(dep_key.as_str().into()) {
                    Vacant(e) => {
                        let mut d = to_dep(dep_key, dep);
                        d.only_for_targets = vec![target.clone()];
                        e.insert(d);
                    },
                    Occupied(mut e) => {
                        let d = e.get_mut();
                        // otherwise don't add platform info to existing cross-platform deps
                        if !d.only_for_targets.is_empty() {
                            d.only_for_targets.push(target.clone());
                        }
                    },
                }
            }
        }
        for (target_str, plat) in &self.target {
            add_targets(&mut normal, &plat.dependencies, target_str);
            add_targets(&mut build, &plat.build_dependencies, target_str);
            add_targets(&mut dev, &plat.dev_dependencies, target_str);
        }

        // Don't display deps twice if they're required anyway
        for (dep_key, _) in normal.iter().filter(|(_, d)| !d.dep.optional()) {
            dev.remove(dep_key.as_str());
            build.remove(dep_key.as_str());
        }
        for (dep_key, _) in build.iter().filter(|(_, d)| !d.dep.optional()) {
            dev.remove(dep_key.as_str());
        }

        fn parse_action(action: &str) -> (&str, Option<&str>) {
            let mut depstr = action.splitn(2, '/');
            let mut dep_key = depstr.next().unwrap_or_default();
            let with_feature = depstr.next();
            dep_key = dep_key.strip_prefix("dep:").unwrap_or(dep_key);
            dep_key = dep_key.strip_suffix('?').unwrap_or(dep_key);
            (dep_key, with_feature)
        }

        let default_features = self.features.get("default")
            .map(|d| d.iter().map(|s| parse_action(s).0).collect::<HashSet<_>>())
            .unwrap_or_default();

        for (for_feature, actions) in self.features.iter().filter(|&(n, _)| n != "default") {
            let for_feature = for_feature.as_str();
            for action in actions {
                let (dep_key, with_feature) = parse_action(action);
                if let Some(dep) = normal.get_mut(dep_key).or_else(|| build.get_mut(dep_key)) {
                    let default_enabled = default_features.get(for_feature).is_some();
                    if default_enabled {
                        if let Some(with_feature) = with_feature {
                            if !dep.dep.req_features().iter().any(|f| f == with_feature)
                                && !dep.with_features.iter().any(|f| &**f == with_feature)
                            {
                                dep.with_features.push(with_feature.into())
                            }
                        }
                    }
                    *dep.only_for_features.entry(for_feature.into()).or_insert(false) |= default_enabled;
                }
            }
        }
        fn convsort(dep: BTreeMap<SmolStr, RichDep>) -> Vec<RichDep> {
            let mut dep: Vec<_> = dep.into_values().map(|mut dep| {
                    if dep.only_for_features.is_empty() && dep.user_alias != dep.package {
                        dep.only_for_features.insert(dep.user_alias.clone(), false);
                    }
                    dep
                })
                .collect();
            dep.sort_unstable_by(|a,b| {
                a.dep.optional().cmp(&b.dep.optional())
                .then(a.only_for_targets.is_empty().cmp(&b.only_for_targets.is_empty()))
                .then(a.only_for_features.cmp(&b.only_for_features))
                .then(a.package.cmp(&b.package))
            });
            dep
        }
        (convsort(normal), convsort(dev), convsort(build))
    }
}

pub struct RichDep {
    pub package: SmolStr,
    pub user_alias: SmolStr,
    pub dep: Dependency,
    /// it's optional, used only for a platform
    pub only_for_targets: Vec<Target<SmolStr>>,
    /// it's optional, used only if parent crate's feature is enabled
    pub only_for_features: BTreeMap<SmolStr, bool>,
    /// When used, these features of this dependency are enabled
    pub with_features: Vec<SmolStr>,
}

impl RichDep {
    pub fn origin(&self) -> Origin {
        if let Some(repo) = self.dep.git().and_then(|git| Repo::new(git).ok()).and_then(|r| Origin::from_repo(&r, &self.package)) {
            repo
        } else {
            Origin::from_crates_io_name(&self.package)
        }
    }

    pub fn for_features(&self) -> impl Iterator<Item = (&str, bool)> + '_ {
        self.only_for_features.iter().map(|(k, v)| (&**k, *v))
    }

    #[must_use] pub fn is_optional(&self) -> bool {
        !self.only_for_features.is_empty()
    }
}

/// Metadata guessed
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Derived {
    pub categories: Vec<SmolStr>,
    pub keywords: Vec<SmolStr>,
    pub path_in_repo: Option<String>,
    pub language_stats: udedokei::Stats,
    pub crate_compressed_size: u32,
    pub crate_decompressed_size: u32,
    pub is_nightly: bool,
    pub capitalized_name: String,
    pub readme: Option<Readme>,
    pub lib_file: Option<String>,
    pub has_buildrs: bool,
    pub has_code_of_conduct: bool,
    pub is_yanked: bool,
    #[serde(default)]
    pub bin_file: Option<String>,
    #[serde(default)]
    pub vcs_info_git_sha1: Option<[u8; 20]>,

    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub spam: bool,
    /// If true, the readme may be scraped from root of the repo,
    /// and not be specific to this crate.
    #[serde(default)]
    pub readme_was_missing: bool,

    #[serde(default)]
    pub canonical_http_url_sha1_broken: bool,

    #[serde(default)]
    pub features_comments: Option<DetailedFeatures>,
    #[serde(default)]
    pub features_enable_items: FeaturesEnableItems,
}

/// Metadata guessed
#[derive(Debug, Clone, Default)]
pub struct CrateVersionSourceData {
    pub github_keywords: Option<Vec<String>>,
    pub github_description: Option<String>,
    pub language_stats: udedokei::Stats,
    pub crate_compressed_size: u32,
    pub crate_decompressed_size: u32,
    pub is_nightly: bool,
    pub capitalized_name: String,
    pub readme: Option<Readme>,
    pub lib_file: Option<String>,
    /// src/main.rs
    pub bin_file: Option<String>,
    pub path_in_repo: Option<String>,
    pub vcs_info_git_sha1: Option<[u8; 20]>,
    pub has_buildrs: bool,
    pub has_code_of_conduct: bool,
    pub is_yanked: bool,
    pub readme_was_missing: bool,
    pub canonical_http_url_sha1_broken: bool,
    /// names (idents) and doctext weighed
    pub text_from_source_code: TextFromSourceCode,

    pub features_comments: Option<DetailedFeatures>,
    pub features_enable_items: FeaturesEnableItems,
    pub suspicious_binary_files: Vec<IdentifiedBinFile>,
}

pub fn extract_doc_comments(code: &str) -> String {
    let mut out = String::with_capacity(code.len() / 2);
    let mut is_in_block_mode = false;
    for l in code.lines() {
        let l = l.trim_start();
        if is_in_block_mode {
            if let Some(offset) = l.find("*/") {
                is_in_block_mode = false;
                out.push_str(&l[0..offset]);
            } else {
                out.push_str(l);
            }
            out.push_ascii(b'\n');
        } else if l.starts_with("/*!") && !l.contains("*/") {
            is_in_block_mode = true;
            let rest = &l[3..];
            out.push_str(rest);
            if !rest.trim().is_empty() {
                out.push_ascii(b'\n');
            }
        } else if let Some(doccomment) = l.strip_prefix("//!") {
            out.push_str(doccomment);
            out.push_ascii(b'\n');
        }
    }
    out
}

#[test]
fn parse() {
    assert_eq!("hello\nworld", extract_doc_comments("/*!\nhello\nworld */").trim());
}
