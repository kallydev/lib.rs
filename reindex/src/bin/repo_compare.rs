#![allow(dead_code)]
#![allow(unused)]

use futures::try_join;
use futures::join;
use ahash::{HashSet, HashSetExt};
use anyhow::anyhow;
use debcargo_list::DebcargoList;
use feat_extractor::{is_autopublished, is_deprecated, is_squatspam, wlita};
use futures::future::join_all;
use futures::stream::StreamExt;
use futures::Future;
use itertools::Itertools;
use kitchen_sink::{
    running, Stop, stop, stopped, ArcRichCrateVersion, CrateOwners, KitchenSink, Origin, RichCrate, RichCrateVersion, SemVer, SpawnAbortOnDrop, VersionPopularity
};
use log::{debug, info, warn};
use parking_lot::Mutex;
use rand::seq::SliceRandom;
use rand::thread_rng;
use ranking::{CrateTemporalInputs, CrateVersionInputs, OverallScoreInputs};
use render_readme::{Links, LinksContext, Renderer};
use repo_url::Repo;
use rich_crate::Dependency;
use search_index::{CrateSearchIndex, Indexer, IndexerData};
use simple_cache::TempCache;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::pin::Pin;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use triomphe::Arc;
use udedokei::LanguageExt;
use util::{CowAscii, SmolStr};

/// `(ver, downloads_per_month, source_code_texts, score)`
type SearchIndexDataTmp = (ArcRichCrateVersion, usize, Vec<SmolStr>, f64);

fn main() -> ExitCode {
    if let Err(e) = run() {
        eprintln!("Failed: {e}");
        for c in e.chain() {
            eprintln!("  {c}");
        }
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn run() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("repocompare")
        .build()?;


    let kitchen_sink = rt.block_on(KitchenSink::new_default())?;
    let _ = std::fs::create_dir_all(kitchen_sink.main_data_dir().join("compr2"));

    let explicit_crates: Vec<_> = std::env::args().skip(1).filter_map(|n| Origin::try_from_crates_io_name(&n)).collect();
    let crate_origins = if !explicit_crates.is_empty() {
        explicit_crates
    } else {
        let mut all = kitchen_sink.index()?.all_crates()?;
        all.shuffle(&mut thread_rng());
        all
    };
    running()?;

    rt.block_on(SpawnAbortOnDrop(rt.spawn(main_loop(kitchen_sink, crate_origins))))?;

    Ok(())
}

async fn main_loop(ref kitchen_sink: KitchenSink, crate_origins: Vec<Origin>) -> Result<(), anyhow::Error> {
    let index = kitchen_sink.index()?;
    futures::stream::iter(crate_origins.into_iter().enumerate()).for_each_concurrent(3, move |(i, origin)| async move {
        log::debug!("{i} {origin:?}…");
        if let Err(e) = do_crate(kitchen_sink, &origin).await {
            log::error!("Failed {}: {e}", origin.package_name_icase());
            for c in e.chain() {
                log::error!("  • {c}");
            }
        }
    }).await;
    Ok(())
}

async fn do_crate(kitchen_sink: &KitchenSink, origin: &Origin) -> Result<(), anyhow::Error> {
    let k = kitchen_sink.rich_crate_version_async(&origin).await?; // TODO should prefer stable
    let Some(repo) = k.repository() else {
        return Ok(()); // TODO: mark as lacking repo
    };

    let out_path = kitchen_sink.main_data_dir().join("compr2").join(format!("_{}@{}.json", k.short_name(), k.version()));
    if out_path.exists() {
        debug!("Skipped {out_path:?}");
        return Ok(());
    }

    let (path_in_repo, sha1) = k.repository_vcs_info();
    log::info!("{}", repo.canonical_http_url(path_in_repo.unwrap_or_default(), sha1.map(hex::encode).as_deref()));

    let tarball = kitchen_sink.download_crate_tarball(k.short_name(), k.version());
    // TODO: if sha1 is known, do shallow and fetch the commit
    let checkout = kitchen_sink.checkout_repo(repo.clone(), false);
    let (tarball, checkout) = try_join!(tarball, checkout)?;
    let (_g, stop) = Stop::new();

    let mut ko = tarball::comparator::Comparator::new(k.short_name(), k.version(), path_in_repo, sha1);
    if let Err(e) = ko.check(&tarball, &checkout, &stop) {
        for e in anyhow::Error::from(e).chain() {
            ko.issues.push(tarball::comparator::Issue::FatalError(e.to_string())); // TODO nicer
        }
    }

    std::fs::write(out_path, serde_json::to_vec(&ko)?)?;

    Ok(())
}











