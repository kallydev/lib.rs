use ahash::HashSet;
use parse_cfg::Cfg;
use syn::{Expr, Attribute, Field, ForeignItemFn, Ident, ItemConst, ItemMod, ItemStatic, ItemStruct, ItemTrait, ItemType, Meta, TraitItemFn, ItemEnum, ItemForeignMod};
use syn::visit::Visit;
use syn::{File, ItemFn, Visibility};
use log::{debug, warn};
use util::PushString;

#[derive(Debug, Clone)]
pub enum ItemKind {
    Module,
    Fn,
    Const,
    Struct,
    Trait,
    Type,
    Field,
}
#[derive(Debug, Clone)]
pub struct Item {
    pub name: String,
    pub doc: Option<String>,
    pub public: bool,
    pub is_test: bool,
    pub kind: ItemKind,
    pub features: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct ModuleScrape {
    pub file_stem: String,
    pub items: Vec<Item>,
}

struct ModuleScraper<'ast> {
    inner: ModuleScrape,
    in_parent_vis: Vec<&'ast Visibility>,
    in_parent_name: Vec<&'ast Ident>,
}

impl ModuleScraper<'_> {
    fn scrape(&mut self, name: &Ident, attrs: &[Attribute], vis: &Visibility, kind: ItemKind) {
        let mut doc = String::new();
        let mut features = HashSet::default();
        let public = matches!(vis, Visibility::Public(_)) &&
            (self.in_parent_vis.is_empty() || self.in_parent_vis.iter().all(|vis| matches!(vis, Visibility::Public(_))));
        let mut is_test = false;
        for at in attrs {
            match &at.meta {
                Meta::List(v) if public => if v.path.get_ident().map_or(false, |id| id == "cfg") {
                    fn capture_features(cfg: &Cfg<&str>, out: &mut HashSet<String>) {
                        match cfg {
                            Cfg::Any(cfgs) | Cfg::All(cfgs) => cfgs.iter().for_each(move |c| capture_features(c, out)),
                            Cfg::Equal("feature", v) => if !out.contains(*v) { out.insert(v.to_string()); },
                            Cfg::Is(_) | Cfg::Not(_) | Cfg::Equal(_, _) => {},
                        }
                    }
                    let cfg_expr = v.tokens.to_string();
                    match Cfg::<&str>::parse_inner_expr(&cfg_expr) {
                        Ok(cfg) => capture_features(&cfg, &mut features),
                        Err(e) => {
                            warn!("invalid cfg({cfg_expr}) in {}: {e}", self.inner.file_stem);
                            continue;
                        },
                    };
                },
                Meta::Path(v) => if v.get_ident().map_or(false, |id| id == "test" || id == "bench") || v.segments.iter().map(|s| &s.ident).eq(["tokio", "test"]) {
                    is_test = true;
                },
                Meta::NameValue(v) => if v.path.get_ident().map_or(false, |id| id == "doc") {
                    if let Expr::Lit(l) = &v.value {
                        if let syn::Lit::Str(s) = &l.lit {
                            let text = s.value();
                            let text = text.as_str();
                            if !text.trim_start().is_empty() {
                                doc.reserve(1 + text.len());
                                if !doc.is_empty() {
                                    doc.push_ascii_in_cap(b'\n');
                                }
                                doc.push_str_in_cap(&text);
                            }
                        }
                    }
                },
                _ => {},
            }
        }

        self.inner.items.push(Item {
            public,
            is_test,
            name: if let Some(parent) = self.in_parent_name.last() { format!("{parent}.{name}") } else { name.to_string() },
            doc: Some(doc).filter(|d| !d.is_empty()),
            features,
            kind,
        });
    }
}

impl<'ast> Visit<'ast> for ModuleScraper<'ast> {
    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        self.scrape(&i.sig.ident, &i.attrs, &i.vis, ItemKind::Fn);
    }

    fn visit_item_foreign_mod(&mut self, i: &'ast ItemForeignMod) {
        for i in &i.items {
            match i {
                syn::ForeignItem::Fn(i) => self.scrape(&i.sig.ident, &i.attrs, &i.vis, ItemKind::Fn),
                syn::ForeignItem::Static(i) => self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Const),
                syn::ForeignItem::Type(i) => self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Type),
                _ => {}
            }
        }
    }

    fn visit_item_enum(&mut self, i: &'ast ItemEnum) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Type);
    }

    fn visit_item_mod(&mut self, i: &'ast ItemMod) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Module);
        self.in_parent_vis.push(&i.vis);
        self.in_parent_name.push(&i.ident);
        syn::visit::visit_item_mod(self, i);
        self.in_parent_name.pop();
        self.in_parent_vis.pop();
    }

    fn visit_item_struct(&mut self, i: &'ast ItemStruct) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Struct);
        self.in_parent_vis.push(&i.vis);
        self.in_parent_name.push(&i.ident);
        syn::visit::visit_item_struct(self, i);
        self.in_parent_name.pop();
        self.in_parent_vis.pop();
    }
    fn visit_item_trait(&mut self, i: &'ast ItemTrait) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Trait);
        self.in_parent_vis.push(&i.vis);
        self.in_parent_name.push(&i.ident);
        syn::visit::visit_item_trait(self, i);
        self.in_parent_name.pop();
        self.in_parent_vis.pop();
    }

    fn visit_trait_item_fn(&mut self, i: &'ast TraitItemFn) {
        if let Some(vis) = self.in_parent_vis.last() {
            self.scrape(&i.sig.ident, &i.attrs, vis, ItemKind::Fn);
        }
    }

    fn visit_item_const(&mut self, i: &'ast ItemConst) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Const);
    }

    fn visit_item_static(&mut self, i: &'ast ItemStatic) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Const);
    }

    fn visit_field(&mut self, i: &'ast Field) {
        if let Some(ident) = &i.ident {
            self.scrape(ident, &i.attrs, &i.vis, ItemKind::Field);
        }
    }

    fn visit_item_type(&mut self, i: &'ast ItemType) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Type);
    }
}

impl ModuleScrape {
    pub fn from_file(file_stem: String, source: &str) -> Result<Self, syn::Error> {
        let syntax_tree: File = syn::parse_str(source)?;
        let f = ModuleScrape { file_stem, items: vec![] };
        let mut tmp = ModuleScraper { inner: f, in_parent_vis: vec![], in_parent_name: vec![] };
        tmp.visit_file(&syntax_tree);
        for i in tmp.inner.items.iter().filter(|i| !i.features.is_empty()) {
            debug!("scraped features {} {i:#?}", tmp.inner.file_stem);
        }
        Ok(tmp.inner)
    }
}

#[test]
fn source_items() {
    let s = ModuleScrape::from_file("hi".into(), "#[tokio::test] fn foo() {}\n/// Hello\npub trait Tr { #[cfg(feature = \"foo\")] fn tr(); }").unwrap();
    assert_eq!("hi", s.file_stem);

    assert_eq!(s.items[0].name, "foo");
    assert!(!s.items[0].public);
    assert!(s.items[0].is_test);
    assert!(s.items[0].doc.is_none());

    assert_eq!(s.items[1].name, "Tr");
    assert!(s.items[1].public);
    assert!(!s.items[1].is_test);
    assert_eq!(s.items[1].doc.as_deref().unwrap().trim(), "Hello");

    assert_eq!(s.items[2].name, "Tr.tr");
    assert!(s.items[2].public);
    assert!(s.items[2].features.iter().eq(["foo"]));
    assert!(s.items[2].doc.is_none());
}
