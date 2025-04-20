use crate::{Page, Urler, templates};
use render_readme::Renderer;

pub struct NotFoundPage<'a> {
    markup: &'a Renderer,
    pub results: &'a [search_index::CrateFound],
    pub query: &'a str,
    pub item_label: &'a str,
    pub item_orig_name: &'a str,
}

impl NotFoundPage<'_> {
    pub(crate) fn new<'a>(query: &'a str, item_label: &'a str, item_orig_name: &'a str, results: &'a [search_index::CrateFound], markup: &'a Renderer) -> NotFoundPage<'a> {
        NotFoundPage { markup, results, query, item_label, item_orig_name }
    }

    #[must_use]
    pub(crate) fn page(&self) -> Page {
        Page {
            title: "Crate not found".into(),
            description: Some("Error".into()),
            noindex: true,
            search_meta: true,
            critical_css_data: Some(include_str!("../../style/public/search.css")),
            ..Default::default()
        }
    }

    /// For color of the version
    ///
    /// It tries to guess which versions seem "unstable".
    ///
    /// TODO: Merge with the better version history analysis from the individual crate page.
    #[must_use]
    pub(crate) fn version_class(&self, ver: &str) -> &str {
        let v = semver::Version::parse(ver).expect("semver");
        match (v.major, v.minor, v.patch, !v.pre.is_empty()) {
            (1..=15, _, _, false) => "stable",
            (0, m, p, false) if m >= 2 && p >= 3 => "stable",
            (m, ..) if m >= 1 => "okay",
            (0, 1, p, _) if p >= 10 => "okay",
            (0, 3..=10, p, _) if p > 0 => "okay",
            _ => "unstable",
        }
    }

    /// Nicely rounded number of downloads
    ///
    /// To show that these numbers are just approximate.
    #[must_use]
    pub(crate) fn downloads(&self, num: u64) -> (String, &str) {
        match num {
            a @ 0..=99 => (format!("{a}"), ""),
            a @ 0..=500 => (format!("{}", a / 10 * 10), ""),
            a @ 0..=999 => (format!("{}", a / 50 * 50), ""),
            a @ 0..=9999 => (format!("{}.{}", a / 1000, a % 1000 / 100), "K"),
            a @ 0..=999_999 => (format!("{}", a / 1000), "K"),
            a => (format!("{}.{}", a / 1_000_000, a % 1_000_000 / 100_000), "M"),
        }
    }

    /// Used to render descriptions
    #[must_use]
    pub(crate) fn render_maybe_markdown_str(&self, s: &str) -> templates::Html<String> {
        crate::render_maybe_markdown_str(s, self.markup, None, None)
    }
}

pub fn render_404_page(out: &mut Vec<u8>, query: &str, item_label: &str, item_orig_name: &str, results: &[search_index::CrateFound], markup: &Renderer) -> Result<(), anyhow::Error> {
    let mut urler = Urler::new(None);
    urler.add_anti_bot_prefix();
    let page = NotFoundPage::new(query, item_label, item_orig_name, results, markup);
    templates::not_found_html(out, &page, &urler)?;
    Ok(())
}
