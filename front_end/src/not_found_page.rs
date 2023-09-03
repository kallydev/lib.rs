use crate::templates;
use crate::Page;
use crate::Urler;

pub struct NotFoundPage<'a> {

    pub query: &'a str,
    pub item_name: &'a str,
}

impl NotFoundPage<'_> {
    pub(crate) fn new<'a>(query: &'a str, item_name: &'a str, _results: &'a [()]) -> NotFoundPage<'a> {
        NotFoundPage { query, item_name }
    }

    #[must_use] pub(crate) fn page(&self) -> Page {
        Page {
            title: "Crate not found".into(),
            description: Some("Error".into()),
            noindex: true,
            search_meta: true,
            // critical_css_data: Some("../../style/public/search.css"),
            ..Default::default()
        }
    }
}

pub fn render_404_page(out: &mut Vec<u8>, query: &str, item_name: &str, results: &[()]) -> Result<(), anyhow::Error> {
    let urler = Urler::new(None);
    let page = NotFoundPage::new(query, item_name, results);
    templates::not_found_html(out, &page, &urler)?;
    Ok(())
}
