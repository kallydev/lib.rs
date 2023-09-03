
use crate::Page;
use crate::templates;
use crate::Urler;



use util::SmolStr;

pub struct SearchPage<'a> {
    pub dym: &'a [SmolStr],
    pub nothing_found_without_dym: bool,
}

impl SearchPage<'_> {
    pub(crate) fn new<'a>(_query: &'a str) -> SearchPage<'a> {

        SearchPage {
            dym: &[],
            nothing_found_without_dym: false,
        }
    }

    pub(crate) fn new_keyword<'a>(_keyword: &'a str) -> SearchPage<'a> {

        SearchPage {
            dym: &[],
            nothing_found_without_dym: false,
        }
    }


    #[must_use] pub(crate) fn top_keywords(&self) -> Vec<&str> {
        vec![]
    }

    #[must_use] pub(crate) fn page(&self) -> Page {

        Page {
            title: "".into(),
            ..Default::default()
        }
    }

}


pub fn render_serp_page(out: &mut Vec<u8>, query: &str) -> Result<(), anyhow::Error> {
    let urler = Urler::new(None);
    let page = SearchPage::new(query);
    templates::serp_html(out, &page, &urler)?;
    Ok(())
}

pub fn render_keyword_page(out: &mut Vec<u8>, keyword: &str) -> Result<(), anyhow::Error> {
    let urler = Urler::new(None);
    let page = SearchPage::new_keyword(keyword);
    templates::serp_html(out, &page, &urler)?;
    Ok(())
}
