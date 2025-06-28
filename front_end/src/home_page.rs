#![allow(unused_imports)]
use crate::{Page, Utc};
use cargo_toml::MaintenanceStatus;
use categories::{CATEGORIES, Category, CategoryMap};
use chrono::DateTime;
use futures::prelude::*;
use kitchen_sink::{ArcRichCrateVersion, CrateAuthor, KitchenSink, RendCtx, stopped};
use locale::Numeric;
use log::error;
use rich_crate::{Origin, RichCrate, RichCrateVersion};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, timeout, timeout_at};
use util::{FxHashMap as HashMap, FxHashSet as HashSet};

/// Editorialize the category list a little
const CATEGORY_RANK_ADJUST: [(&str, f64); 33] = [
    ("asynchronous", 1.1),
    ("command-line-utilities", 1.4), // app downloads are naturally smaller
    ("command-line-interface", 1.1),
    ("concurrency", 1.2),
    ("cryptocurrencies", 0.1),
    ("cryptography::cryptocurrencies", 0.1),
    ("database", 1.25),
    ("database-implementations", 1.2),
    ("date-and-time", 0.9),
    ("development-tools::cargo-plugins", 1.3), // app downloads are naturally smaller
    ("development-tools::procedural-macro-helpers", 0.1),
    ("development-tools::profiling", 0.9),
    ("embedded", 1.1),
    ("finance", 1.2),
    ("game-development", 1.1),
    ("gui", 1.1),
    ("memory-management", 1.1),
    ("multimedia", 1.15),
    ("no-std", 0.75),
    ("science", 0.9),
    ("config", 0.9),
    ("science::math", 0.9),
    ("science::bio", 1.2),
    ("science::robotics", 0.5),
    ("simulation", 1.1),
    ("email", 1.1),
    ("template-engine", 0.8),
    ("text-editors", 0.8),
    ("text-processing", 0.85),
    ("value-formatting", 0.7),
    ("wasm", 0.9),
    ("web-programming", 1.1),
    ("web-programming::websocket", 0.2),
];

/// The list on the homepage looks flat, but it's actually a tree.
///
/// Each category contains list of top/most relevant crates in it.
pub(crate) struct HomeCategory {
    pub pop: usize,
    pub cat: &'static Category,
    pub sub: Vec<HomeCategory>,
    pub top: Vec<ArcRichCrateVersion>,
    dl: usize,
}

/// Computes data used on the home page on <https://lib.rs/>
pub(crate) struct HomePage<'a> {
    crates: &'a KitchenSink,
}

pub(crate) type Recents<'a> = &'a [(RichCrate, ArcRichCrateVersion, Vec<CrateAuthor>)];

impl<'a> HomePage<'a> {
    pub(crate) async fn new(crates: &'a KitchenSink) -> Result<HomePage<'a>, anyhow::Error> {
        Ok(Self { crates })
    }

    pub(crate) async fn recently_updated_crates(&self, rend: &RendCtx) -> Result<Vec<(RichCrate, ArcRichCrateVersion, Vec<CrateAuthor>)>, anyhow::Error> {
        let recents = Box::pin(self.crates.notable_recently_updated_crates(60, rend)).await?;
        Ok(stream::iter(recents)
            .map(move |(o, _)| async move {
                let (c, v) = futures::try_join!(self.crates.rich_crate_async(&o), self.crates.rich_crate_version_stale_is_ok(&o)).ok()?;
                let deadline = (Instant::now() + Duration::from_secs(3)).min(rend.deadline.into()) - Duration::from_millis(33);
                let authors = self.crates.crate_owners_and_contributors(&v, deadline).await.ok().map(|(mut a, mut o, ..)| {
                        a.append(&mut o);
                        a
                    }).unwrap_or_default();
                Some((c, v, authors))
            })
            .buffer_unordered(8)
            .filter_map(|x| async move { x })
            .collect::<Vec<_>>()
            .await)
    }

    pub(crate) fn total_crates(&self) -> String {
        Numeric::english().format_int(self.crates.index().unwrap().number_of_all_crates().unwrap())
    }

    /// List of all categories, sorted, with their most popular and newest crates.
    pub(crate) async fn all_categories(&self, rend: &RendCtx) -> Vec<HomeCategory> {
        let seen = &mut HashSet::with_capacity_and_hasher(5000, Default::default());
        let mut all = self.make_all_categories(&CATEGORIES.root, seen, rend.deadline.into(), rend).await;
        blocking::awatch("add_upd", self.add_updated_to_all_categories(&mut all, seen, rend)).await;
        all
    }

    /// Add most recently updated crates to the list of top crates in each category
    fn add_updated_to_all_categories<'z, 's: 'z>(&'s self, cats: &'z mut [HomeCategory], seen: &'z mut HashSet<Origin>, rend: &'z RendCtx) -> std::pin::Pin<Box<dyn 'z + Send + Future<Output=()>>> {
        let deadline = (Instant::now() + Duration::from_secs(5)).min(rend.deadline.into()) - Duration::from_millis(10);
        Box::pin(async move {
        // it's not the same order as before, but that's fine, it adds more variety
        for cat in cats {
            // depth first
            let ((), recently_updated) = futures::join!(
                self.add_updated_to_all_categories(&mut cat.sub, seen, rend),
                self.crates.recently_updated_crates_in_category(&cat.cat.slug, deadline, rend)
            );

            // Aim for 140 characters of crate names, so that categories are visually similar
            let mut text_length = cat.top.iter().map(|c| c.short_name().len() as u32 + 1).sum::<u32>();
            for (o, _) in recently_updated.expect("recently_updated_crates_in_category") {
                if seen.insert(o.clone()) {
                    if let Ok(Ok(c)) = timeout_at(deadline, self.crates.rich_crate_version_stale_is_ok(&o)).await {
                        let m = c.maintenance();
                        if c.is_yanked() || c.is_hidden() || c.is_spam() || c.repository().is_none() || (m != MaintenanceStatus::None && m != MaintenanceStatus::ActivelyDeveloped) {
                            continue;
                        }
                        text_length += c.short_name().len() as u32 + 1;
                        cat.top.push(c);
                        if text_length >= 140 {
                            break;
                        }
                    }
                }
            }
        }})
    }

    /// A crate can be in multiple categories, so `seen` ensures every crate is shown only once
    /// across all categories.
    fn make_all_categories<'z, 's: 'z>(&'s self, root: &'static CategoryMap, seen: &'z mut HashSet<Origin>, deadline: Instant, rend: &'z RendCtx) -> std::pin::Pin<Box<dyn 'z + Send + Future<Output=Vec<HomeCategory>>>> {
        Box::pin(async move {
            if root.is_empty() {
                return Vec::new();
            }

            let mut c = Vec::new();
            for cat in root.values() {
                if matches!(cat.slug.as_str(), "std" | "uncategorized" | "cryptography::cryptocurrencies") {
                    continue;
                }

                if stopped() {
                    return Vec::new();
                }
                // depth first - important!
                let sub = self.make_all_categories(&cat.sub, seen, deadline - Duration::from_millis(50), rend).await;

                let own_pop = self.crates.category_crate_count(&cat.slug);
                let own_pop = own_pop.unwrap_or((0, None)).0 as usize; // FIXME: use despammed value?

                c.push(HomeCategory {
                    // make container as popular as its best child (already sorted), because homepage sorts by top-level only
                    pop: sub.first().map_or(0, |c| c.pop).max(own_pop),
                    dl: sub.first().map_or(0, |c| c.dl),
                    top: Vec::with_capacity(8),
                    sub,
                    cat,
                });
            }
            c.sort_unstable_by(|a, b| b.pop.cmp(&a.pop));

            let mut c = future::join_all(c.into_iter().map(|cat| async move {
                let top = timeout_at(deadline, self.crates.top_crates_in_category(&cat.cat.slug, Default::default(), deadline - Duration::from_millis(40), rend)).await;
                (cat, top.map_err(anyhow::Error::from).and_then(|x| x.map_err(anyhow::Error::from)))
            }))
            .await;

            // mark seen from least popular (assuming they're more specific)
            for (cat, top) in c.iter_mut().rev() {
                let top: Vec<_> = top.as_ref().map(|v| v.as_slice())
                    .map_err(|e| error!("top fail: {e}")).unwrap_or_default()
                    .iter()
                    .take(35)
                    .filter(|c| seen.get(c).is_none())
                    .take(8)
                    .cloned().collect();

                let dl = stream::iter(top.clone())
                    .map(|c| async move { self.crates.downloads_per_month_or_equivalent(&c).await })
                    .buffer_unordered(8)
                    .fold(0, |sum, dl| async move {
                        sum + dl.ok().flatten().unwrap_or(0)
                    }).await;

                let top_resolved = future::join_all(
                    top.into_iter()
                    .filter(|c| seen.insert(c.clone()))
                    .map(|c| async move {
                        timeout_at(deadline - Duration::from_millis(30), self.crates.rich_crate_version_stale_is_ok(&c).map_err(anyhow::Error::new)).await?
                    })).await;

                for c in top_resolved {
                    match c {
                        Ok(c) => {
                            if c.is_hidden() || c.is_spam() {
                                continue;
                            }
                            cat.top.push(c);
                        },
                        Err(e) => error!("catstream: {e} (in {})", cat.cat.slug),
                    }
                }
                cat.dl = dl.max(cat.dl);
            }

            let mut ranked = c.into_iter().map(|(c, _)| (c.cat.slug.as_str(), (c.dl * c.pop, c))).collect::<HashMap<_, _>>();

            // this is artificially inflated by popularity of syn/quote in serde
            if let Some(pmh) = ranked.get_mut("development-tools::procedural-macro-helpers") {
                pmh.0 /= 32;
            }

            // move new category out of parent for the homepage, so that it's are sorted by its own popularity
            if let Some(c) = ranked.get_mut("science").map(|(_, c)| c.sub.remove(c.sub.iter().position(|c| c.cat.slug == "science::bio").unwrap())) {
                ranked.insert(c.cat.slug.as_str(), (c.dl * c.pop, c));
            }
            if let Some(c) = ranked.get_mut("science").map(|(_,c)| c.sub.remove(c.sub.iter().position(|c| c.cat.slug == "science::robotics").unwrap())) {
                ranked.insert(c.cat.slug.as_str(), (c.dl * c.pop, c));
            }

            for &(slug, adjust) in &CATEGORY_RANK_ADJUST {
                if let Some(c) = ranked.get_mut(slug) {
                    c.0 = (c.0 as f64 * adjust) as usize;
                }
            }

            // these categories are easily confusable, so keep them together
            Self::avg_pair(&mut ranked, "hardware-support", "embedded");
            Self::avg_pair(&mut ranked, "parser-implementations", "parsing");
            Self::avg_pair(&mut ranked, "games", "game-development");
            Self::avg_pair(&mut ranked, "web-programming", "wasm");
            Self::avg_pair(&mut ranked, "asynchronous", "concurrency");
            Self::avg_pair(&mut ranked, "rendering", "multimedia");
            Self::avg_pair(&mut ranked, "emulators", "simulation");
            Self::avg_pair(&mut ranked, "value-formatting", "template-engine");
            Self::avg_pair(&mut ranked, "database-implementations", "database");
            Self::avg_pair(&mut ranked, "command-line-interface", "command-line-utilities");

            let mut c = ranked.into_values().collect::<Vec<_>>();
            c.sort_unstable_by(|a, b| b.0.cmp(&a.0));

            c.into_iter().map(|(_, c)| c).collect()
        })
    }

    fn avg_pair(ranked: &mut HashMap<&str, (usize, HomeCategory)>, a: &str, b: &str) {
        if let Some(&(a_rank, _)) = ranked.get(a) {
            let b_rank = ranked.get(b).expect("sibling category").0;
            ranked.get_mut(a).expect("avg cat").0 = (a_rank * 17 + b_rank * 15) / 32;
            ranked.get_mut(b).expect("avg cat").0 = (a_rank * 15 + b_rank * 17) / 32;
        }
    }

    pub(crate) fn last_modified(&self, allver: &RichCrate) -> DateTime<Utc> {
        *allver.versions().iter().map(|a| &a.created_at).max().expect("no versions?")
    }

    /// for the feed
    pub(crate) fn now(&self) -> String {
        Utc::now().to_rfc3339()
    }

    pub(crate) fn page(&self) -> Page {
        Page {
            title: "Lib.rs — home for Rust crates".to_owned(),
            description: Some("List of Rust libraries and applications. An unofficial experimental opinionated alternative to crates.io".to_owned()),
            alternate: Some("https://lib.rs/atom.xml".to_string()),
            alternate_type: Some("application/atom+xml"),
            canonical: Some("https://lib.rs".to_string()),
            noindex: false,
            search_meta: true,
            critical_css_data: Some(include_str!("../../style/public/home.css")),
            critical_css_dev_url: Some("/home.css"),
            ..Default::default()
        }
    }
}
