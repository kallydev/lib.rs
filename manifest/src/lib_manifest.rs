use toml_edit::Table;
use serde::{Serialize, Deserialize};
use itertools::Itertools;
use toml_edit::Item;
use toml_edit::Document;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Detail {
    pub key: Box<str>,
    pub comment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetailedFeatures {
    pub features: Vec<Detail>,

    pub normal: Vec<Detail>,
    pub dev: Vec<Detail>,
    pub build: Vec<Detail>,
}

impl DetailedFeatures {
    pub fn from_toml(data: &str) -> Result<Self, toml_edit::TomlError> {

        let doc = data.parse::<Document>()?;
        let mut features = Vec::new();
        if let Some(Item::Table(f)) = doc.get("features") {
            for (k, v) in f.get_values() {
                let mut comment = String::new();
                for k in &k {
                    Self::decor_to_comment(k.decor().prefix(), &mut comment);
                }
                Self::decor_to_comment(v.decor().suffix(), &mut comment);
                debug_assert_eq!(1, k.len());
                for k in &k {
                    features.push(Detail { key: k.get().into(), comment });
                    break;
                }
            }
        }
        let mut build = Vec::new();
        if let Some(Item::Table(f)) = doc.get("build-dependencies") {
            Self::read_features_from(f, &mut build);
        }
        let mut normal = Vec::new();
        if let Some(Item::Table(f)) = doc.get("dependencies") {
            Self::read_features_from(f, &mut normal);
        }
        let mut dev = Vec::new();
        if let Some(Item::Table(f)) = doc.get("dev-dependencies") {
            Self::read_features_from(f, &mut dev);
        }
        Ok(Self {
            features, normal, dev, build,
        })
    }

    #[inline(never)]
    fn read_features_from(table: &Table, out: &mut Vec<Detail>) {
        for (k, v) in table.get_values() {
            let mut comment = String::new();
            for k in &k {
                Self::decor_to_comment(k.decor().prefix(), &mut comment);
            }
            Self::decor_to_comment(v.decor().suffix(), &mut comment);
            debug_assert_eq!(1, k.len());
            for k in &k {
                out.push(Detail { key: k.get().into(), comment });
                break;
            }
        }
    }

    #[inline(never)]
    fn decor_to_comment(decor: Option<&toml_edit::RawString>, comment: &mut String) {
        let decor = decor.and_then(|s| s.as_str()).map(|s| s.trim()).unwrap_or_default();
        if decor.is_empty() {
            return;
        }

        let lines = decor.lines()
            .map(|l| l.trim_matches('#').trim())
            .filter(|l| !l.is_empty() && !l.starts_with("TODO:"));
        if !comment.is_empty() {
            comment.push('\n');
        }
        comment.extend(Itertools::intersperse(lines, "\n"));
    }
}

pub fn is_no_std_keyword(c: &str) -> bool {
    let Some(no_no) = c.strip_prefix("no").or_else(|| c.strip_prefix("use"))
        .and_then(|c| c.strip_prefix(['-', '_'])) else { return false };
    matches!(no_no.strip_prefix("lib").unwrap_or(c), "std" | "alloc")
}

pub fn is_no_std_feature(c: &str) -> bool {
    c == "std" || c == "alloc" || is_no_std_keyword(c)
}
