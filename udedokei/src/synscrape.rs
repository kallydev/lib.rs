use syn::{Expr, Attribute, Field, ForeignItemFn, Ident, ItemConst, ItemMod, ItemStatic, ItemStruct, ItemTrait, ItemType, Meta, TraitItemFn};
use syn::visit::Visit;
use syn::{File, ItemFn, Visibility};

#[derive(Debug, Clone)]
pub enum ItemKind {
    Module,
    Other,
}
#[derive(Debug, Clone)]
pub struct Item {
    pub name: String,
    pub doc: Option<String>,
    pub public: bool,
    pub kind: ItemKind,
}

#[derive(Debug, Clone)]
pub struct ModuleScrape {
    pub file_stem: String,
    pub items: Vec<Item>,
}

struct ModuleScraper<'ast> {
    inner: ModuleScrape,
    in_trait_vis: Option<&'ast Visibility>,
}

impl ModuleScraper<'_> {
    fn scrape(&mut self, name: &Ident, attrs: &[Attribute], vis: &Visibility, kind: ItemKind) {
        let mut doc = String::new();
        for at in attrs {
            match &at.meta {
                Meta::NameValue(v) => if let Some(id) = v.path.get_ident() {
                    if id == "doc" {
                        if let Expr::Lit(l) = &v.value {
                            if let syn::Lit::Str(s) = &l.lit {
                                doc.push_str(&s.value());
                                doc.push('\n');
                            }
                        }
                    }
                }
                _ => {},
            }
        }

        self.inner.items.push(Item {
            public: matches!(vis, Visibility::Public(_)),
            name: name.to_string(),
            doc: Some(doc).filter(|d| !d.is_empty()),
            kind,
        });
    }
}

impl<'ast> Visit<'ast> for ModuleScraper<'ast> {
    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        self.scrape(&i.sig.ident, &i.attrs, &i.vis, ItemKind::Other);
    }

    fn visit_item_mod(&mut self, i: &'ast ItemMod) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Other);
        syn::visit::visit_item_mod(self, i);
    }

    fn visit_item_struct(&mut self, i: &'ast ItemStruct) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Other);
        syn::visit::visit_item_struct(self, i);
    }
    fn visit_item_trait(&mut self, i: &'ast ItemTrait) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Other);
        self.in_trait_vis = Some(&i.vis);
        syn::visit::visit_item_trait(self, i);
        self.in_trait_vis = None;
    }

    fn visit_trait_item_fn(&mut self, i: &'ast TraitItemFn) {
        if let Some(vis) = self.in_trait_vis {
            self.scrape(&i.sig.ident, &i.attrs, vis, ItemKind::Other);
        }
    }

    fn visit_item_const(&mut self, i: &'ast ItemConst) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Other);
    }

    fn visit_foreign_item_fn(&mut self, i: &'ast ForeignItemFn) {
        self.scrape(&i.sig.ident, &i.attrs, &i.vis, ItemKind::Other);
    }

    fn visit_item_static(&mut self, i: &'ast ItemStatic) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Other);
    }

    fn visit_field(&mut self, i: &'ast Field) {
        if let Some(ident) = &i.ident {
            self.scrape(ident, &i.attrs, &i.vis, ItemKind::Other);
        }
    }

    fn visit_item_type(&mut self, i: &'ast ItemType) {
        self.scrape(&i.ident, &i.attrs, &i.vis, ItemKind::Other);
    }
}

impl ModuleScrape {
    pub fn from_file(file_stem: String, source: &str) -> Result<Self, syn::Error> {
        let syntax_tree: File = syn::parse_str(source)?;
        let f = ModuleScrape { file_stem, items: vec![] };
        let mut tmp = ModuleScraper { inner: f, in_trait_vis: None, };
        tmp.visit_file(&syntax_tree);
        Ok(tmp.inner)
    }
}

#[test]
fn source_items() {
    let s = ModuleScrape::from_file("hi".into(), "#[test] fn foo() {}\n/// Hello\npub trait Tr { fn tr(); }").unwrap();
    assert_eq!("hi", s.file_stem);

    assert_eq!(s.items[0].name, "foo");
    assert!(!s.items[0].public);
    assert!(s.items[0].doc.is_none());

    assert_eq!(s.items[1].name, "Tr");
    assert!(s.items[1].public);
    assert_eq!(s.items[1].doc.as_deref().unwrap().trim(), "Hello");

    assert_eq!(s.items[2].name, "tr");
    assert!(s.items[2].public);
    assert!(s.items[2].doc.is_none());
}
