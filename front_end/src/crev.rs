use ahash::HashSet;
use crate::Page;
use crate::templates;
use crate::urler::Urler;
use kitchen_sink::KitchenSink;
use kitchen_sink::Origin;
use kitchen_sink::SemVer;
use rich_crate::RichCrateVersion;
use std::borrow::Cow;



pub struct ReviewsPage<'a> {
    pub(crate) ver: &'a RichCrateVersion,
    /// hide text, show non-latest warning, review
    pub(crate) version: SemVer,
    pub(crate) cargo_crev_origin: Origin,
    pub(crate) cargo_vet_origin: Origin,
    pub(crate) cargo_audit_origin: Origin,
    pub(crate) crate_tarball_download_url: Option<String>,
}


impl<'a> ReviewsPage<'a> {
    pub(crate) async fn new(ver: &'a RichCrateVersion, k: &'a KitchenSink, _url: &Urler) -> ReviewsPage<'a> {
        let version: SemVer = ver.version().parse().expect("semver");
        let cargo_crev_origin = Origin::from_crates_io_name("cargo-crev");
        let cargo_vet_origin = Origin::from_crates_io_name("cargo-vet");
        let cargo_audit_origin = Origin::from_crates_io_name("cargo-audit");

        // Eliminate reviews that are repetitive (some authors copypaste same boilerplate for every version)

        let _non_latest_shown = false; // remind about latest ver before first outdated reivew


        let owners_s = k.crate_owners(ver.origin(), kitchen_sink::CrateOwners::All).await.unwrap_or_default();
        let _owners: HashSet<_> = owners_s.iter().filter_map(|o| o.github_login()).collect();

        drop(owners_s);

        let _non_latest_shown = false;
        Self {
            version,
            ver,
            cargo_crev_origin,
            cargo_vet_origin,
            cargo_audit_origin,
            crate_tarball_download_url: k.crate_tarball_download_url(ver),
        }
    }

    pub(crate) fn issue_url<'b>(&self, id: &'b str) -> Option<Cow<'b, str>> {
        if id.starts_with("https://") {
            return Some(id.into());
        }
        if id.starts_with("RUSTSEC-") {
            return Some(format!("https://github.com/RustSec/advisory-db/blob/HEAD/crates/{}/{id}.md", self.ver.short_name()).into());
        }
        None
    }

    pub(crate) fn issue_id<'b>(&self, id: &'b str) -> &'b str {
        id.trim_start_matches("https://")
    }


    /// class, label - for cargo vet
    pub(crate) fn version_compare_opt(&self, v: Option<&SemVer>) -> Option<(&str, &str)> {
        let Some(v) = v else {
            return Some(("current", "(all versions)"))
        };
        Some(self.version_compare(v))
    }

    /// class, label
    pub(crate) fn version_compare(&self, other: &SemVer) -> (&str, &str) {
        if &self.version <= other {
            ("current", "(current)")
        } else if self.version.major > 0 && self.version.major == other.major && self.version.minor == other.minor {
            ("old", "(older version)")
        } else {
            ("outdated", "(older version)")
        }
    }

    pub(crate) fn page(&self) -> Page {
        Page {
            ..Default::default()
        }
    }


    pub(crate) fn render_title(&self, title_markdown_ish: &str) -> templates::Html<String> {
        crate::render_maybe_markdown_str(title_markdown_ish, None, Some(self.ver.short_name()))
    }

    pub(crate) fn render_comment(&self, _markdown: &str) -> templates::Html<String> {
        let html = String::new();
        templates::Html(html)
    }
}
