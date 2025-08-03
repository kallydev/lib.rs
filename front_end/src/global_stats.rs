use crate::{Page, Urler, templates};
use blocking::{ablock_in_place, block_in_place};
use categories::{CATEGORIES, Category, CategoryMap};
use chrono::prelude::*;
use kitchen_sink::{CompatByCrateVersion, CrateOwnerStat, DepsStats, KitchenSink, Origin, RendCtx};
use locale::Numeric;
use peeking_take_while::PeekableExt;
use rand::SeedableRng;
use rand::rngs::SmallRng;
use rand::seq::SliceRandom;
use rayon::prelude::*;
use render_readme::Renderer;
use std::cmp::Reverse;
use util::{FxHashMap as HashMap, SmolStr, smol_fmt};

#[derive(Debug)]
pub struct GlobalStats {
    pub(crate) total_crate_num: u32,
    pub(crate) total_owners_at_month: Vec<u32>,
    pub(crate) max_total_owners: u32,
    pub(crate) max_daily_downloads_rate: u32,
    pub(crate) max_downloads_per_week: u64,
    pub(crate) start_week_offset: u32,
    pub(crate) dl_grid_line_every: u64,
    pub(crate) weeks_to_reach_max_downloads: u32,
    pub(crate) dl_per_day_this_year: (u64, u64),
    pub(crate) dl_per_day_last_year: (u64, u64),

    pub(crate) hs_releases: Histogram,
    pub(crate) hs_sizes: Histogram,
    pub(crate) hs_bandwidth_sizes: Histogram,
    pub(crate) hs_deps1: Histogram,
    pub(crate) hs_deps2: Histogram,
    pub(crate) hs_rev_deps: Histogram,
    pub(crate) hs_maintenance: Histogram,
    pub(crate) hs_age: Histogram,
    pub(crate) hs_languish: Histogram,
    pub(crate) hs_owner_crates: Histogram,

    pub(crate) vs: Vec<Vs>,

    pub(crate) categories: Vec<TreeBox>,

    pub(crate) rustc_stats_all: Vec<Compat>,
    pub(crate) rustc_stats_recent: Vec<Compat>,
    pub(crate) rustc_stats_recent_num: usize,

    pub(crate) rustc_usage: Option<Vec<(u16, f32, f32)>>,
}

pub type CallbackFn = fn(&Urler, &str) -> String;

impl GlobalStats {
    #[must_use]
    pub(crate) fn relative_increase(val: (u64, u64)) -> String {
        format!("{:.1}×", val.0 as f64 / val.1 as f64)
    }

    #[must_use]
    pub(crate) fn dl_ratio_up(&self) -> bool {
        let r1 = self.dl_per_day_this_year.0 as f64 / self.dl_per_day_this_year.1 as f64;
        let r2 = self.dl_per_day_last_year.0 as f64 / self.dl_per_day_last_year.1 as f64;
        r1 > r2
    }
}

fn downloads_over_time(start: NaiveDate, mut day: NaiveDate, kitchen_sink: &KitchenSink) -> Result<Vec<(u64, u64)>, anyhow::Error> {
    let mut current_year = 0;
    let mut current = [0; 366];
    let mut dl = Vec::new();
    while day > start {
        let year = day.year() as u16;
        if year != current_year {
            current_year = year;
            current = kitchen_sink.total_year_downloads(current_year)?;
        }
        let n = current[day.ordinal0() as usize];
        if n > 0 {
            break;
        }
        day -= chrono::Duration::try_days(1).unwrap();
    }
    while day > start {
        let mut weekday_sum = 0;
        let mut weekend_sum = 0;
        for _ in 0..7 {
            let year = day.year() as u16;
            if year != current_year {
                current_year = year;
                current = kitchen_sink.total_year_downloads(current_year)?;
            }
            let n = current[day.ordinal0() as usize];
            match day.weekday() {
                // this sucks a bit due to mon/fri being UTC, and overlapping with the weekend
                // in the rest of the world.
                Weekday::Sat | Weekday::Sun => weekend_sum += n,
                _ => weekday_sum += n,
            }
            day -= chrono::Duration::try_days(1).unwrap();
        }
        dl.push((weekday_sum, weekend_sum));
    }
    dl.reverse();
    Ok(dl)
}

#[derive(Debug)]
pub(crate) struct Vs {
    pub label: &'static str,
    pub labels: Vec<&'static str>,
    pub values: Vec<(f32, u32)>,
}

pub async fn render_global_stats(out: &mut Vec<u8>, kitchen_sink: &KitchenSink, _: &Renderer, rend: &RendCtx) -> Result<(), anyhow::Error> {
    let start = NaiveDate::from_ymd_opt(2015, 5, 15).unwrap(); // Rust 1.0
    let end = Utc::now().date_naive() - chrono::Duration::try_days(2).unwrap();

    let (recent_crates, all_compat, all_owners) = futures::try_join!(
        kitchen_sink.notable_recently_updated_crates(4100, rend),
        kitchen_sink.all_crate_compat(),
        kitchen_sink.crate_all_owners(),
    )?;

    let ((ostats, rev_deps), (rustc_stats, dl)) = rayon::join(
        || rayon::join(
            || block_in_place("owner_stats", || owner_stats(kitchen_sink, &all_owners, start)),
            || block_in_place("rev_deps", || kitchen_sink.crates_io_all_rev_deps_counts())),
        || rayon::join(
            || block_in_place("rustc_stats", move || recent_rustc_stats(start, end, recent_crates, all_compat)),
            || block_in_place("all-dl", || downloads_over_time(start, end, kitchen_sink)),
    ));
    let (total_owners_at_month, hs_owner_crates) = ostats?;
    let (rustc_stats_all, rustc_stats_recent_num, rustc_stats_recent) = rustc_stats?;
    let dl = dl?;
    let rev_deps = rev_deps?;

    let rustc_usage = kitchen_sink.get_rust_usage_crates_io_stats().map(make_rustc_usage_chart);

    assert!(dl.len() >= 52 * 2);
    let this_year = &dl[dl.len() - 52..];
    let last_year = &dl[dl.len() - 52 * 2..dl.len() - 52];

    fn sum2(s: &[(u64, u64)]) -> (u64, u64) {
        let mut a_sum = 0;
        let mut b_sum = 0;
        for &(a, b) in s {
            a_sum += a;
            b_sum += b;
        }
        (a_sum, b_sum)
    }
    let max_daily_downloads_rate = this_year.iter().map(move |(d, e)| (d / 5).max(e / 2)).max().unwrap_or(0) as u32;
    let downloads_this_year = sum2(this_year);
    let downloads_last_year = sum2(last_year);
    let max_downloads_per_week = dl.iter().map(|(a, b)| a + b).max().unwrap_or(0);
    let max_total_owners = total_owners_at_month.iter().copied().max().unwrap_or(0);
    let dl_grid_line_every = (max_downloads_per_week / 6_000_000) * 1_000_000;
    let mut hs_deps1 = Histogram::new(
        kitchen_sink.get_stats_histogram("deps")?.expect("hs_deps"),
        true,
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16, 18, 20, 25, 30, 40, 60, 80, 100, 120, 150],
        |n| if n > 11 { format!("≥{n}") } else { n.to_string() },
    );
    let hs_deps2 = Histogram {
        max: hs_deps1.max,
        buckets: hs_deps1.buckets.split_off(10),
        bucket_labels: hs_deps1.bucket_labels.split_off(10),
    };

    let mut hs_rev_deps = Histogram::new(rev_deps, true,
        &[0,1,2,5,15,50,100,300,1000,2500,5000,10000,20000,50000],
        |n| if n > 2 {format!("≥{n}")} else {n.to_string()});

    hs_rev_deps.buckets.iter_mut().take(5).for_each(|b| b.examples.truncate(5));

    let age_label = |n| match n {
        0..=1 => "≤1 week".to_string(),
        2..=4 => format!("≤{n} weeks"),
        5 => "≤1 month".to_string(),
        6..=51 => format!("≤{} months", (f64::from(n) / (365. / 12. / 7.)).round()),
        52 => "≤1 year".to_string(),
        _ => format!("≤{} years", (f64::from(n) / 52.).round()),
    };

    let index = kitchen_sink.index()?;
    let deps_stats = index.deps_stats()?;
    let vs = vec![
        vsm(deps_stats, "Runtimes", &["tokio", "async-std", "smol", "pollster"]).unwrap(),
        vsm(deps_stats, "Web frameworks", &["rocket", "actix-web", "axum", "tower", "warp", "poem", "gotham", "rouille"]).unwrap(),
        vsm(deps_stats, "TLS clients", &["rustls", "openssl", "native-tls"]).unwrap(),
        vsm(deps_stats, "git clients", &["gix", "git2"]).unwrap(),
        vsm(deps_stats, "Loggers", &["tracing", "log", "slog"]).unwrap(),
        vsm(deps_stats, "Error handling", &["thiserror", "anyhow", "snafu", "quick-error", "eyre", "miette"]).unwrap(),
        vsm(deps_stats, "Argument parsers", &["getopts", "clap", "pico-args", "argh", "argparse"]).unwrap(),
        vsm(deps_stats, "Markdown parsers", &["comrak", "markdown", "pulldown-cmark"]).unwrap(),
        vsm(deps_stats, "TOML parsers", &["toml", "toml_edit", "basic-toml"]).unwrap(),
        // vsm(deps_stats, "Windows API", &["windows", "windows-sys", "winapi"]).unwrap(), // needs better platform-specific resolution
        vsm(deps_stats, "Binary encoders", &["capnp", "protobuf", "prost", "rmp-serde", "bincode", "ciborium"]).unwrap(),
        vsm(deps_stats, "JSON parsers", &["serde_json", "simd-json", "json5", "tinyjson", "miniserde"]).unwrap(),
        // vsm(deps_stats, "Text format", &["serde_yaml", "toml", "serde_json", "serde_urlencoded", "csv"]).unwrap(),
        vsm(deps_stats, "Parser generators", &["nom", "pom", "pest", "combine", "lalrpop", "peg"]).unwrap(),
        vsm(deps_stats, "XML parsers", &["quick-xml", "xml-rs", "xmlparser", "xml5ever", "elementtree", "rxml", "libxml"]).unwrap(),
        vsm(deps_stats, "Temp files", &["tempfile", "tempdir"]).unwrap(),
        // vsm(deps_stats, "Sortable floats", &["ordered-float", "noisy_float"]).unwrap(),
        // vsm(deps_stats, "System dirs", &["directories", "dirs", "directories-next", "dirs-next"]).unwrap(),
    ];

    let start_week_offset = start.ordinal0() / 7;
    let total_crate_num = index.number_of_all_crates()? as u32;
    let mut hs_bandwidth_sizes = Histogram::new(kitchen_sink.get_stats_histogram("bandwidth_sizes")?.expect("hs_bandwidth_sizes"), true, &[1,10,100,1_000,10_000,100_000,1_000_000,5_000_000,10_000_000], |n| {
        let mut t = format_bytes(u64::from(n) * 1_000_000);
        t.insert(0, '≥'); t
    });

    hs_bandwidth_sizes.buckets.iter_mut().enumerate().for_each(|(i, c)| c.examples.truncate(i + 3)); // small = boring

    let categories = category_stats(kitchen_sink)?;

    let mut tmp_sum = 0;
    let stats = GlobalStats {
        total_crate_num,
        total_owners_at_month,
        max_total_owners,
        max_daily_downloads_rate,
        start_week_offset,
        weeks_to_reach_max_downloads: dl.iter().copied().take_while(move |(d, e)| { tmp_sum += (d + e) as u32; tmp_sum < max_daily_downloads_rate }).count() as u32,
        dl_per_day_this_year: (downloads_this_year.0 / 5, downloads_this_year.1 / 2),
        dl_per_day_last_year: (downloads_last_year.0 / 5, downloads_last_year.1 / 2),
        max_downloads_per_week,
        dl_grid_line_every,
        hs_releases: Histogram::new(kitchen_sink.get_stats_histogram("releases")?.expect("hs_releases"), true, &[1,2,4,8,16,32,50,100,500], |n| if n > 2 {format!("≥{n}")} else {n.to_string()}),
        hs_sizes: Histogram::new(kitchen_sink.get_stats_histogram("sizes")?.expect("hs_sizes"), false, &[1,10,50,100,500,1_000,5_000,10_000,50_000,150_000], |n| {
            let mut t = format_bytes(u64::from(n) * 1_000);
            t.insert(0, '≤'); t
        }),
        hs_bandwidth_sizes,
        hs_deps1, hs_deps2,
        hs_maintenance: Histogram::new(kitchen_sink.get_stats_histogram("maintenance")?.expect("hs_maintenance"), false, &[0, 1, 5, 26, 52, 52*2, 52*3, 52*5, 52*7, 52*10], |n| match n {
            0 => "one-off".to_string(),
            1 => "≤1 week".to_string(),
            2..=4 => format!("≤{n} weeks"),
            5 => "≤1 month".to_string(),
            6..=51 => format!("≤{} months", (f64::from(n) / (365./12./7.)).round()),
            52 => "≤1 year".to_string(),
            _ => format!("≤{} years", (f64::from(n) / 52.).round()),
        }),
        hs_age: Histogram::new(kitchen_sink.get_stats_histogram("age")?.expect("hs_age"), false, &[5, 13, 26, 52, 52*2, 52*3, 52*4, 52*5, 52*7, 52*10], age_label),
        hs_languish: Histogram::new(kitchen_sink.get_stats_histogram("languish")?.expect("hs_languish"), false, &[5, 13, 26, 52, 52*2, 52*3, 52*4, 52*5, 52*7, 52*10], age_label),
        hs_owner_crates,
        categories,
        rustc_stats_all,
        rustc_stats_recent,
        rustc_stats_recent_num,
        hs_rev_deps,
        vs,
        rustc_usage,
    };

    ablock_in_place("globhtml", move || {
        let urler = Urler::new(None);
        templates::global_stats_html(out, &Page {
            title: "State of the Rust/Cargo crates ecosystem".to_owned(),
            description: Some("How many packages there are? How many dependencies they have? Which crate is the oldest or biggest? Is Rust usage growing?".to_owned()),
            noindex: false,
            search_meta: true,
            critical_css_data: Some(include_str!("../../style/public/globalstats.css")),
            critical_css_dev_url: Some("/globalstats.css"),
            ..Default::default()
        }, &dl, &stats, &urler)
    }).await?;
    Ok(())
}

fn make_rustc_usage_chart(mut data: Vec<(u16, bool, u64)>) -> Vec<(u16, f32, f32)> {
    data.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));

    let mut out: Vec<_> = data.into_iter().map(|(ver, is_nightly, cnt)| {
        (ver, is_nightly, cnt, 0, 0)
    }).collect();

    let mut sum_nightly = 0;
    for (_, is_nightly, cnt, _, total_nightly) in &mut out {
        if *is_nightly {
            sum_nightly += *cnt;
        }
        *total_nightly = sum_nightly;
    }

    // x-nightly is older than x-stable
    out.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

    let mut sum = 0;
    for (_, _, cnt, running_total, _) in &mut out {
        sum += *cnt;
        *running_total = sum;
    }

    let sum_scale = 100. / sum as f64;
    let mut prev_stable = None;
    let mut prev_nightly = None;
    let mut version_list: Vec<_> = out.into_iter()
        .filter(|&(_, nightly, ..)| !nightly)
        .filter(|&(ver, ..)| ver >= 50 || ver % 5 == 0)
        .filter(|&(.., total, _)| (total as f64) < (sum as f64 * 0.999))
        .map(move |(ver, _, _, total, total_nightly)| {
            let stable = total as f64 * sum_scale;
            let nightly = total_nightly as f64 * sum_scale;

            (ver, stable as f32, nightly as f32)
        })
        .filter(|&(_, stable, nightly)| {
            // don't show extra column if it's within 0.1%
            let looks_the_same = prev_stable.is_some_and(|prev: f32| {
                    let next_threshold = if prev.round() <= 98.0 { prev.round()+1. } else { prev + 0.099 };
                    next_threshold >= stable
                }) &&
                prev_nightly.is_some_and(|prev: f32| prev.round()+1. >= nightly);
            if looks_the_same {
                false
            } else {
                prev_stable = Some(stable);
                prev_nightly = Some(nightly);
                true
            }
        })
        .collect();

    // remove nightly columns that already maxed out
    let nightly_max = version_list.last().map(|&(_, _, n)| n.round()).unwrap_or_default();
    if let Some(pos) = version_list.iter().position(|&(_, _, n)| n.round() >= nightly_max) {
        for (_, _, n) in version_list.iter_mut().skip(pos + 1) {
            *n = -1.;
        }
    }

    version_list
}

fn vsm(deps_stats: &DepsStats, label: &'static str, crates: &[&'static str]) -> Option<Vs> {
    let mut pairs = crates.iter().filter_map(|&c| {
        let v = deps_stats.crates_io_dependents_stats_of(&Origin::from_crates_io_name(c))?.runtime.def;
        Some((c, v))
    }).collect::<Vec<_>>();
    pairs.sort_by_key(|&(_, v)| Reverse(v));
    let sum: u32 = pairs.iter().map(|&(_, v)| v).sum();
    let values = pairs.iter().map(|&(_, v)| (v as f32 * 100. / sum as f32, v)).collect::<Vec<_>>();

    let labels = pairs.iter().map(|&(l, _)| l).collect::<Vec<_>>();
    Some(Vs { label, labels, values })
}

impl Vs {
    #[must_use]
    pub(crate) fn fg(n: usize) -> &'static str {
        if n&1 != 0 { "#fff" } else { "#000" }
    }
    #[must_use]
    pub(crate) fn bg(n: usize) -> &'static str {
        const PAL: &[&str] = &[
            "#e4f1f0", //$azure-web:
            "#197278", //$caribbean-current:
            "#ffefd6", //$papaya-whip:
            "#151e3f", //$space-cadet:
            "#f3edfc", //$lilac-haze:
            "#950952", //$murrey:
        ];
        PAL[n % PAL.len()]
    }
}

#[allow(unused)]
#[derive(Debug)]
pub(crate) struct CatByTime {
    pub columns: Vec<SmolStr>,
    pub rows: Vec<(SmolStr, SmolStr, Vec<CatByTimeItem>)>,
}

#[allow(unused)]
#[derive(Debug, Copy, Clone)]
pub(crate) struct CatByTimeItem {
    pub num: u32,
    pub pos: u32,
}

#[allow(unused)]
fn categories_by_time(cat_ts: HashMap<SmolStr, Vec<u64>>) -> CatByTime {
    let now = Utc::now();
    let current_year = now.year();
    // 2015 was wild and noisy
    let max_years = current_year as usize - 2016 + 1;
    let year_ago = now.timestamp() as u64 - 365 * 24 * 3600;
    let mut by_year = cat_ts.into_iter().enumerate().map(|(cat_i, (k, ts))| {
        let mut by_year = vec![CatByTimeItem { num:0, pos:0, }; max_years];
        for t in ts.iter().copied() {
            if t > year_ago {
                by_year[0].num += 1u32;
            }
            let year = Utc.timestamp_opt(t as _, 0).unwrap().year();
            if year < current_year && year >= 2016 {
                let bucket_id = current_year - year;
                by_year[bucket_id as usize].num += 1;
            }
        }
        let colors = [
            [0xff, 0xf1, 0xe6],
            [0xe2, 0xec, 0xe9],
            [0xDC, 0xED, 0xC1],
            [0xcd, 0xda, 0xfd],
            [0xbe, 0xe1, 0xe6],
            [0xfd, 0xe2, 0xe4],
            [0xdf, 0xe7, 0xfd],
            [0xFF, 0xD3, 0xB6],
            [0xea, 0xe4, 0xe9],
            [0xd0, 0xd1, 0xff],
            [0xf4, 0xda, 0xe2],
            [0xde, 0xc3, 0xe1],
            [0xd4, 0xe0, 0xf9],
            [0xFF, 0xD3, 0xB6],
            [0xDF, 0xCB, 0xD2],
        ];
        let c = colors[cat_i % colors.len()];
        let color = smol_fmt!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);

        (k, color, by_year)
    }).collect::<Vec<_>>();

    for y in (0..max_years).rev() {
        by_year.sort_unstable_by_key(|(_, _, v)| Reverse(v[y].num));
        by_year.iter_mut().enumerate().for_each(|(i, (_, _, v))| {
            v[y].pos = (1 + i) as u32;
        });
    }

    CatByTime {
        columns: (0..max_years).map(|y| if y == 0 { "last 365d".into() } else { smol_fmt!("{}", current_year - y as i32) }).collect(),
        rows: by_year,
    }
}

fn recent_rustc_stats(start: NaiveDate, end: NaiveDate, recent_crates: Vec<(Origin, f64)>, mut compat_data: HashMap<Origin, CompatByCrateVersion>) -> Result<(Vec<Compat>, usize, Vec<Compat>), anyhow::Error> {
    let latest_rustc_version = end.signed_duration_since(start).num_weeks()/6;
    let rustc_stats_all = rustc_stats(&compat_data, latest_rustc_version as u16)?;
    let mut recent_compat = HashMap::with_capacity_and_hasher(recent_crates.len().min(4000), Default::default());
    let mut rustc_stats_recent_num = 0;
    for (o, _) in recent_crates {
        if let Some(v) = compat_data.remove(&o) {
            recent_compat.insert(o, v);
            rustc_stats_recent_num += 1;
            if rustc_stats_recent_num >= 4000 {
                break;
            }
        }
    }
    let rustc_stats_recent = rustc_stats(&recent_compat, latest_rustc_version as u16)?;
    Ok((rustc_stats_all, rustc_stats_recent_num, rustc_stats_recent))
}

#[derive(Default, Copy, Clone, Debug)]
pub struct Compat {
    pub(crate) bad: u32,
    pub(crate) maybe_bad: u32,
    pub(crate) unknown: u32,
    pub(crate) maybe_ok: u32,
    pub(crate) ok: u32,
}

impl Compat {
    #[must_use] pub(crate) fn sum(&self) -> u32 {
        self.bad + self.maybe_bad + self.unknown + self.maybe_ok + self.ok
    }
}

fn rustc_stats(compat: &HashMap<Origin, CompatByCrateVersion>, max_rust_version: u16) -> Result<Vec<Compat>, anyhow::Error> {
    let mut rustc_versions = compat.par_iter().filter_map(|(_, c)| {
        // can't compile any recent versions?
        if !c.iter().rev().take(10).any(|(_, c)| c.has_ever_built() || c.has_explicit_msrv()) {
            return None;
        }

        let mut seen_any_stable = false;
        // will be sorted from latest
        let relevant_versions: Vec<_> = c.iter().rev().take(20)
            .filter(|&(_, c)| c.has_ever_built() || c.newest_bad_certain().is_some() || c.oldest_ok_likely().is_some())
            .filter(|&(v, _)| if v.pre.is_empty() { seen_any_stable = true; true } else { !seen_any_stable })
            .take(10)
            .collect();

        if relevant_versions.is_empty() {
            return None;
        }

        // Threat the latest as authoritative bound for MSRV if it has this info (in case it fixed previous breakage)
        let oldest_ok_of_latest = relevant_versions[0].1.oldest_ok().unwrap_or(999);
        let mut oldest_ok_likely_of_latest = relevant_versions[0].1.oldest_ok_likely().unwrap_or(999);

        // if there's explicit MSRV, believe it
        if relevant_versions[0].1.has_explicit_msrv() {
            if let Some(msrv_bad) = relevant_versions[0].1.newest_bad_likely() {
                oldest_ok_likely_of_latest = oldest_ok_likely_of_latest.min(msrv_bad+1);
            }
        }

        // Assume crates never get more compatible (except the latest)
        let newest_bad = relevant_versions.iter()
            .filter_map(|&(_, c)| c.newest_bad())
            .filter(|&newest_bad| newest_bad < oldest_ok_of_latest)
            .max().unwrap_or(0);

        // Look at other successful recent builds to fill the uncertainity gap
        let oldest_ok = relevant_versions.iter()
            .flat_map(|&(_, c)| c.all_ok_likely_rustc_versions())
            .filter(|&oldest_ok| oldest_ok > newest_bad)
            .min().unwrap_or(999)
            .min(oldest_ok_of_latest)
            .min(oldest_ok_likely_of_latest);

        // For the certain ones use only the latest datapoint
        let newest_bad_own_fault = relevant_versions.iter()
            .find_map(|&(_, c)| c.newest_bad_own_fault())
            .filter(|&newest_bad| newest_bad < oldest_ok_likely_of_latest)
            .unwrap_or(0);

        let oldest_ok_certain = relevant_versions.iter()
            .find_map(|&(_, c)| c.oldest_ok_certain())
            .filter(|&oldest_ok_certain| oldest_ok_certain > newest_bad)
            .unwrap_or(999);

        Some([oldest_ok_certain, oldest_ok, newest_bad, newest_bad_own_fault])
    }).fold_with(vec![Compat::default(); (max_rust_version + 1) as usize], |mut rustc_versions, [oldest_ok_certain, oldest_ok, newest_bad, newest_bad_own_fault]| {
        for (ver, c) in rustc_versions.iter_mut().enumerate() {
            let ver = ver as u16;
            if ver >= oldest_ok {
                if ver >= oldest_ok_certain {
                    c.ok += 1;
                } else {
                    c.maybe_ok += 1;
                }
            } else if ver <= newest_bad {
                if ver <= newest_bad_own_fault {
                    c.bad += 1;
                } else {
                    c.maybe_bad += 1;
                }
            } else {
                c.unknown += 1;
            }
        }
        rustc_versions
    })
    .reduce_with(|mut a,b| {
        for (a,b) in a.iter_mut().zip(b) {
            a.ok += b.ok;
            a.maybe_ok += b.maybe_ok;
            a.bad += b.bad;
            a.maybe_bad += b.maybe_bad;
            a.unknown += b.unknown;
        }
        a
    })
    .unwrap_or_default();

    // resize to width
    let width = 330;
    for c in &mut rustc_versions {
        let sum = c.sum();
        if sum == 0 {
            continue;
        }

        c.bad = (c.bad * width + width / 2) / sum;
        c.ok = (c.ok * width + width / 2) / sum;
        c.maybe_bad = (c.maybe_bad * width + width / 2) / sum;
        c.maybe_ok = (c.maybe_ok * width + width / 2) / sum;
        c.unknown = width - c.bad - c.ok - c.maybe_bad - c.maybe_ok;
    }
    Ok(rustc_versions)
}

fn cat_slugs(sub: &'static CategoryMap) -> Vec<TreeBox> {
    let mut out = Vec::with_capacity(sub.len());
    for c in sub.values() {
        if c.slug == "uncategorized" || c.slug == "std" {
            continue;
        }
        out.push(TreeBox {
            cat: c,
            label: c.name.to_string(),
            title: c.name.to_string(),
            count: 0,
            owners: 0,
            bounds: treemap::Rect::new(),
            color: SmolStr::new(),
            font_size: 12.,
            sub: cat_slugs(&c.sub),
        });
    }
    out
}

#[derive(Debug, Clone)]
pub struct TreeBox {
    pub cat: &'static Category,
    pub title: String,
    pub label: String,
    pub font_size: f32,
    /// SVG fill
    pub color: SmolStr,
    pub count: u32,
    pub owners: u32,
    pub bounds: treemap::Rect,
    pub sub: Vec<TreeBox>,
}

impl TreeBox {
    #[must_use] pub(crate) fn line_y(&self, nth: usize) -> f32 {
        (self.font_size * 1.1).mul_add((nth+1) as f32, self.bounds.y as f32 + 1.)
    }
    #[must_use] pub(crate) fn can_fit_count(&self) -> bool {
        self.line_y(self.label.lines().count()) + 1. - (self.bounds.y as f32) < self.bounds.h as f32
    }
}

impl treemap::Mappable for TreeBox {
    fn size(&self) -> f64 { self.owners.into() }

    fn bounds(&self) -> &treemap::Rect { &self.bounds }

    fn set_bounds(&mut self, b: treemap::Rect) { self.bounds = b; }
}

#[inline(never)]
fn prepare_category_roots() -> Vec<TreeBox> {
    use treemap::Rect;

    let mut roots = cat_slugs(&CATEGORIES.root);
    #[track_caller]
    fn take_cat(slug: &str, items: &mut Vec<TreeBox>) -> TreeBox {
        let pos = items.iter().position(|i| i.cat.slug == slug).unwrap_or_else(|| panic!("{slug} in {items:?}"));
        items.swap_remove(pos)
    }
    #[track_caller]
    fn get_cat<'a>(slug: &str, items: &'a mut Vec<TreeBox>) -> &'a mut TreeBox {
        let pos = items.iter().position(|i| i.cat.slug == slug).unwrap_or_else(|| panic!("{slug} in {items:?}"));
        &mut items[pos]
    }
    fn new_cat(sub: Vec<TreeBox>) -> TreeBox {
        TreeBox {
            cat: CATEGORIES.root.values().next().unwrap(),
            title: String::new(),
            label: String::new(),
            font_size: 0.,
            color: SmolStr::new(),
            count: 0,
            owners: 0,
            bounds: Rect::new(),
            sub,
        }
    }

    // names don't fit
    get_cat("database-implementations", &mut roots).label = "Database".into();
    get_cat("simulation", &mut roots).label = "Sim".into();
    get_cat("caching", &mut roots).label = "Cache".into();
    get_cat("config", &mut roots).label = "Config".into();
    get_cat("os", &mut roots).label = "OS".into();
    get_cat("internationalization", &mut roots).label = "i18n".into();
    get_cat("authentication", &mut roots).label = "Auth".into();
    get_cat("visualization", &mut roots).label = "Visualize".into();
    get_cat("accessibility", &mut roots).label = "a11y".into();
    get_cat("science::robotics", &mut get_cat("science", &mut roots).sub).label = "Robots".into();
    get_cat("science::geo", &mut get_cat("science", &mut roots).sub).label = "Geo".into();
    get_cat("compilers", &mut roots).label = "Lang".into();
    get_cat("os::macos-apis", &mut get_cat("os", &mut roots).sub).label = "Apple".into();
    get_cat("rendering::engine", &mut get_cat("rendering", &mut roots).sub).label = "Engine".into();
    get_cat("rendering::data-formats", &mut get_cat("rendering", &mut roots).sub).label = "Formats".into();

    // group them in a more sensible way
    let parsers = vec![take_cat("parsing", &mut roots), take_cat("parser-implementations", &mut roots)];
    roots.push(new_cat(parsers));

    let hw = vec![take_cat("embedded", &mut roots), take_cat("hardware-support", &mut roots), take_cat("no-std", &mut roots)];
    roots.push(new_cat(hw));

    let db = vec![take_cat("database", &mut roots), take_cat("database-implementations", &mut roots)];
    roots.push(new_cat(db));

    let gg = vec![take_cat("game-development", &mut roots), take_cat("games", &mut roots)];
    roots.push(new_cat(gg));

    let int = take_cat("command-line-interface", &mut roots);
    let cli = vec![int, take_cat("command-line-utilities", &mut roots)];
    roots.push(new_cat(cli));

    let mut editors = take_cat("text-editors", &mut roots);
    editors.label = "Editors".into();
    let txt = vec![
        take_cat("text-processing", &mut roots),
        editors,
        take_cat("template-engine", &mut roots),
        take_cat("value-formatting", &mut roots),
    ];
    roots.push(new_cat(txt));

    let wasm = take_cat("wasm", &mut roots);
    get_cat("web-programming", &mut roots).sub.push(wasm);

    let mut asyn = take_cat("asynchronous", &mut roots);
    asyn.label = "Async".into();
    get_cat("network-programming", &mut roots).sub.push(asyn);

    let mut proc = take_cat("development-tools::procedural-macro-helpers", &mut get_cat("development-tools", &mut roots).sub);
    proc.label = "Proc macros".into();
    get_cat("rust-patterns", &mut roots).sub.push(proc);

    let concurrency = take_cat("concurrency", &mut roots);
    get_cat("rust-patterns", &mut roots).sub.push(concurrency);

    let mut cr = get_cat("cryptography", &mut roots).sub.remove(0);
    cr.label = "Crypto Magic Beans".into();
    roots.push(cr);
    roots
}

fn category_stats(kitchen_sink: &KitchenSink) -> Result<Vec<TreeBox>, anyhow::Error> {
    use treemap::{Rect, TreemapLayout};
    let mut roots = prepare_category_roots();

    // first layout of top-level boxes (won't be used for anything other than second layout)
    for top in &mut roots {
        let (count, owners) = if top.label.is_empty() { (0, None) } else { kitchen_sink.category_crate_count(&top.cat.slug)? };
        top.count = count;
        top.owners = owners.unwrap_or(count / 2);

        let mut top_copy = top.clone();
        top_copy.sub = Vec::new();

        for i in &mut top.sub {
            let (count, owners) = kitchen_sink.category_crate_count(&i.cat.slug)?;
            let owners = owners.unwrap_or(count / 2);
            i.count = count;
            i.owners = owners;
            top.count += i.count;
            top.owners += i.owners;
            assert!(i.sub.is_empty());
        }
        if top_copy.count > 0 {
            top.sub.insert(0, top_copy);
        }
    }

    let mut items_flattened = Vec::new();
    let layout = TreemapLayout::new();
    layout.layout_items(&mut roots, Rect::from_points(0.0, 0.0, 1000., 600.));

    for parent in &mut roots {
        let layout = TreemapLayout::new();
        layout.layout_items(&mut parent.sub, parent.bounds);
        items_flattened.append(&mut parent.sub);
    }

    postprocess_treebox_items(&mut items_flattened);

    Ok(items_flattened)
}

fn postprocess_treebox_items(items: &mut [TreeBox]) {
    let colors = [
        [0xff, 0xf1, 0xe6],
        [0xe2, 0xec, 0xe9],
        [0xDC, 0xED, 0xC1],
        [0xcd, 0xda, 0xfd],
        [0xbe, 0xe1, 0xe6],
        [0xfd, 0xe2, 0xe4],
        [0xdf, 0xe7, 0xfd],
        [0xFF, 0xD3, 0xB6],
        [0xea, 0xe4, 0xe9],
        [0xd0, 0xd1, 0xff],
        [0xf4, 0xda, 0xe2],
        [0xde, 0xc3, 0xe1],
        [0xd4, 0xe0, 0xf9],
        [0xFF, 0xD3, 0xB6],
        [0xDF, 0xCB, 0xD2],
    ];
    let len = items.len() as f32;
    for (i, item) in &mut items.iter_mut().enumerate() {
        let x = (i as f32 / len).mul_add(0.2, 0.8);
        let c = colors[i % colors.len()];
        let c = [
            (c[0] as f32).mul_add(x, (1. - x) * 200.) as u8,
            (c[1] as f32).mul_add(x, (1. - x) * 100.) as u8,
            (c[2] as f32).mul_add(x, (1. - x) * 200.) as u8,
        ];
        let mut l = lab::Lab::from_rgb(&c);
        l.l = (l.l + 90.) * 0.5; // fix my bad palette
        let c = l.to_rgb();
        item.color = smol_fmt!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);

        let ideal_max_width = (item.bounds.w as f32 * 1.2 / (item.font_size / 1.7)) as usize;
        let maybe_label = textwrap::wrap(&item.label, textwrap::Options::new(ideal_max_width).break_words(false));

        let chars = maybe_label.iter().map(|w| w.len()).max().unwrap_or(1);
        let lines = maybe_label.len();
        let try_font_size = item.font_size
            .min(item.bounds.h as f32  / (lines as f32 * 1.05) - 4.)
            .min(item.bounds.w as f32  * 1.6 / chars as f32)
            .max(4.);

        let max_width = (item.bounds.w as f32 / (try_font_size / 1.7)) as usize;
        let must_break = ideal_max_width < chars * 2 / 3 && item.bounds.h as f32 > item.font_size * 2.;

        let label = textwrap::wrap(&item.label, textwrap::Options::new(max_width).break_words(must_break));
        let chars = label.iter().map(|w| w.len()).max().unwrap_or(1);
        let lines = label.len();
        item.label = label.join("\n");
        item.font_size = item.font_size
            .min(item.bounds.h as f32  / (lines as f32 * 1.05) - 4.)
            .min(item.bounds.w as f32  * 1.6 / chars as f32)
            .max(4.);
    }
}

fn owner_stats(kitchen_sink: &KitchenSink, all_owners: &[CrateOwnerStat], start: NaiveDate) -> Result<(Vec<u32>, Histogram), anyhow::Error> {
    assert!(all_owners.len() > 1000);
    let mut owner_crates_with_ids = HashMap::default();
    let mut total_owners_at_month = vec![0u32; (Utc::now().date_naive().signed_duration_since(start).num_days() as usize).div_ceil(30)];
    let mut sum = 0;
    for o in all_owners {
        // account creation history
        let (y, m, _d) = o.created_at;
        if y < 2015 || (y == 2015 && m < 5) {
            sum += 1;
            continue;
        }
        let mon_num = (y as usize - 2015) * 12 + m as usize - 5;
        if mon_num < total_owners_at_month.len() {
            total_owners_at_month[mon_num] += 1;
        }
        // update histogram
        let t = owner_crates_with_ids.entry(o.num_crates).or_insert((0, Vec::<u64>::new()));
        t.0 += 1;
        if t.1.len() < 1000 {
            t.1.push(o.github_id);
        }
    }

    // convert IDs to logins
    let owner_crates = owner_crates_with_ids.into_iter().map(|(k, (pop, mut id_examples))| {
        let mut examples = Vec::with_capacity(id_examples.len().min(10));
        if k <= 50 {
            id_examples.sort_unstable(); // promote low-id users for normal amount of crates
        } else {
            id_examples.sort_unstable_by_key(|v| !v); // show newest users for potentially-spammy crate sets
        }
        // but include one counter-example just to make things more interesting
        if let Some(tmp) = id_examples.pop() {
            id_examples.insert(0, tmp);
        }
        for id in id_examples {
            if let Ok(login) = kitchen_sink.login_by_github_id(id) {
                if kitchen_sink.crates_io_login_on_blocklist(&login, Some(id as _)).is_none() { // github logins currently equal crates_io_logins
                    examples.push(login.into());
                    if examples.len() >= 10 {
                        break;
                    }
                }
            }
        }
        (k, (pop, examples))
    }).collect();

    // trim empty end
    while total_owners_at_month.last().is_some_and(|&l| l == 0) {
        total_owners_at_month.pop();
    }
    for n in &mut total_owners_at_month {
        sum += *n;
        *n = sum;
    }
    let mut hs_owner_crates = Histogram::new(owner_crates, true, &[1, 2, 3, 6, 25, 50, 75, 100, 150, 200, 1000, 2000], |n| {
        if n >= 3 { format!("≥{n}") } else { n.to_string() }
    });
    hs_owner_crates.buckets.iter_mut().take(4).for_each(|c| c.examples.truncate(5)); // normal amount of crates is boring
    Ok((total_owners_at_month, hs_owner_crates))
}

#[derive(Debug)]
pub struct Histogram {
    pub max: u32,
    pub buckets: Vec<Bucket>,
    pub bucket_labels: Vec<String>,
}

#[derive(Debug)]
pub struct Bucket {
    /// population
    pub count: u32,
    pub threshold: u32,
    pub examples: Vec<String>,
}

impl Bucket {
    #[must_use]
    pub(crate) fn new(threshold: u32) -> Self {
        Self {
            threshold,
            count: 0,
            examples: Vec::with_capacity(BUCKET_MAX_EXAMPLES),
        }
    }
}

const BUCKET_MAX_EXAMPLES: usize = 25;

impl Histogram {
    #[must_use]
    pub(crate) fn perc(&self, val: u32) -> f32 {
        val as f32 / (self.max as f32 / 100.)
    }

    /// `greater_mode` - bucket means this many or more, otherwise it's <=
    pub(crate) fn new(data: kitchen_sink::StatsHistogram, greater_mode: bool, bucket_thresholds: &[u32], label: fn(u32) -> String) -> Self {
        let mut data: Vec<_> = data.into_iter().collect();
        data.sort_unstable_by_key(|d| d.0);
        let mut data = data.into_iter().fuse().peekable();

        fn make_bucket(mut b: Bucket, (key, (size, mut val)): (u32, (u32, Vec<String>))) -> Bucket {
            debug_assert!(size as usize >= val.len());
            b.count += size;
            if b.examples.len() < BUCKET_MAX_EXAMPLES {
                b.examples.append(&mut val);
            }
            if key > b.threshold {
                b.threshold = key;
            }
            b
        }

        let mut rng = SmallRng::from_rng(&mut rand::rng());

        #[allow(clippy::unused_peekable)] // used
        let mut buckets: Vec<_> = bucket_thresholds
            .windows(2)
            .map(|thr_pair| (thr_pair[0], thr_pair[1]))
            .chain(std::iter::once((bucket_thresholds.last().copied().unwrap(), !0)))
            .map(|(threshold, next_thr)| {
                let mut b = data
                    .by_ref()
                    .peeking_take_while(|d| if greater_mode { d.0 < next_thr } else { d.0 <= threshold })
                    .fold(Bucket::new(0), make_bucket);
                if greater_mode {
                    b.threshold = threshold;
                } else {
                    // round threshold to max if close, otherwise show actual
                    if b.threshold / 9 > threshold / 10 {
                        b.threshold = threshold;
                    }
                }
                b.examples.shuffle(&mut rng);
                b
            })
            .filter(|bucket| bucket.count > 0)
            .collect();

        let other = data.fold(Bucket::new(0), make_bucket);
        if other.count > 0 {
            buckets.push(other);
        }

        Self {
            max: buckets.iter().map(|b| b.count).max().unwrap_or(0),
            bucket_labels: buckets.iter().map(|b| label(b.threshold)).collect(),
            buckets,
        }
    }
}

#[must_use]
pub(crate) fn round2(num: f32) -> SmolStr {
    smol_fmt!("{:0.2}", num)
}

#[must_use]
pub(crate) fn url_for_crate_name(url: &Urler, name: &str) -> String {
    url.crate_by_origin(&Origin::from_crates_io_name(name))
}

#[must_use]
pub(crate) fn url_for_rev_deps(url: &Urler, name: &str) -> String {
    url.reverse_deps(&Origin::from_crates_io_name(name)).unwrap()
}

#[must_use]
pub(crate) fn versions_for_crate_name(url: &Urler, name: &str) -> String {
    url.all_versions(&Origin::from_crates_io_name(name)).unwrap()
}

#[must_use]
pub(crate) fn format_number(num: u32) -> String {
    Numeric::english().format_int(num)
}

#[must_use]
pub(crate) fn format_bytes(bytes: u64) -> String {
    let (num, unit) = match bytes {
        0..=        999_999 => (bytes.div_ceil(1000), "KB"),
        0..=      9_999_999 => return format!("{}MB", ((bytes + 250_000) / 500_000) as f64 * 0.5),
        0..=    999_999_999 => ((bytes + 500_000) / 1_000_000, "MB"),
        0..=999_999_999_999 => return format!("{}GB", ((bytes + 250_000_000) / 500_000_000) as f64 * 0.5),
        _ => ((bytes + 500_000_000_000) / 1_000_000_000_000, "TB"),
    };
    format!("{}{unit}", Numeric::english().format_int(num))
}
