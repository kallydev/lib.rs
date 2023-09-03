use crate::Page;
use crate::make_link_fixer;
use crate::templates;
use kitchen_sink::KitchenSink;
use log::warn;
use rich_crate::Origin;
use rich_crate::RichCrateVersion;

pub struct InstallPage<'a> {
    pub is_dev: bool,
    pub is_build: bool,
    pub ver: &'a RichCrateVersion,
    pub kitchen_sink: &'a KitchenSink,
    pub
    api_reference_url: Option<String>,
}

impl<'a> InstallPage<'a> {
    pub async fn new(ver: &'a RichCrateVersion, kitchen_sink: &'a KitchenSink) -> InstallPage<'a> {
        let (is_build, is_dev) = kitchen_sink.is_build_or_dev(ver.origin()).await.expect("deps");
        let api_reference_url = if kitchen_sink.has_docs_rs(ver.origin(), ver.short_name(), ver.version()).await {
            Some(format!("https://docs.rs/{}", ver.short_name()))
        } else {
            None
        };
        Self { is_dev, is_build, ver, kitchen_sink, api_reference_url }
    }

    pub(crate) fn page(&self) -> Page {
        Page {
            title: self.page_title(),
            item_name: Some(self.ver.short_name().to_string()),
            item_description: self.ver.description().map(|d| d.to_string()),
            noindex: true,
            search_meta: false,
            critical_css_data: Some("../../style/public/install.css"),
            critical_css_dev_url: Some("/install.css"),
            ..Default::default()
        }
    }

    /// docs.rs link, if available
    pub(crate) fn api_reference_url(&self) -> Option<&str> {
        self.api_reference_url.as_deref()
    }

    pub(crate) fn page_title(&self) -> String {
        format!("How to install the {} crate", self.ver.short_name())
    }
}
