#![allow(unused_crate_dependencies)]
#![allow(dead_code)]

use categories::Synonyms;
use itertools::Itertools;
use kitchen_sink::KitchenSink;
use search_index::{CrateSearchIndex, QueryType};
use std::cmp::Reverse;
use std::path::Path;
use util::{FxHashMap as HashMap, FxHashSet as HashSet, SmolStr, smol_fmt};

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let crates = KitchenSink::new_default().await?;
    let synon = Synonyms::new(crates.main_data_dir())?;

    let all_kw = &crates.crate_db.db_explicit_keywords()?;
    let index = CrateSearchIndex::new(KitchenSink::data_path()?)?;

    if false {
        related_compounds(all_kw, &index)?;
    }

    normalize_flip(&synon, all_kw);
    normalize_dashes(&synon, all_kw.keys().map(|k| k.as_str()));
    normalize_plural(&synon, all_kw);
    top_other(all_kw, &synon, &index, &crates.main_data_dir().join("ambiguate.csv"));
    other_group(all_kw, &synon, &index);
    Ok(())
}

fn related_compounds(all_kw: &HashMap<SmolStr, u32>, index: &CrateSearchIndex) -> Result<(), anyhow::Error> {
    println!("# related_compounds");
    for k1 in all_kw.keys() {
        let res = index.search(k1, 100, QueryType::Relevance)?;
        if res.dividing_keywords.is_empty() {
            continue;
        }
        let mut printed = false;
        for k in &res.dividing_keywords {
            if all_kw.contains_key(format!("{k1}-{k}").as_str()) {
                if !printed { print!("{k1}:"); printed = true; }
                print!(" +{k}");
            }
            if all_kw.contains_key(format!("{k}-{k1}").as_str()) {
                if !printed { print!("{k1}:"); printed = true; }
                print!(" {k}+");
            }
        }
        if printed { println!(); }
    }
    Ok(())
}

fn other_group(all_kw: &HashMap<SmolStr, u32>, synon: &Synonyms, index: &CrateSearchIndex) {
    println!("# other_group");
    for k in all_kw.keys() {
        let mut groups = HashSet::default();
        let mut check = |prefixed: String| {
            if all_kw.contains_key(prefixed.as_str()) {
                groups.insert(prefixed);
            } else if let Some((alias, _)) = synon.get(&prefixed) {
                if alias.contains('-') && all_kw.contains_key(alias) {
                    groups.insert(alias.into());
                }
            }
        };

        if let Ok(serp) = index.search(k, 150, QueryType::Keyword) {
            for other in &serp.dividing_keywords {
                check(format!("{other}-{k}"));
                check(format!("{k}-{other}"));
                if let Some((alias, _)) = synon.get(k) {
                    check(format!("{other}-{alias}"));
                    check(format!("{alias}-{other}"));
                }
            }
        }
        if !groups.is_empty() {
            println!("{k} => {}", groups.iter().map(|n| synon.normalize(n, 1)).join(", "));
        }
    }
}

fn top_other(all_kw: &HashMap<SmolStr, u32>, synon: &Synonyms, index: &CrateSearchIndex, dest: &Path) {
    println!("# top_other");
    use std::fmt::Write;
    let mut results = String::new();
    let mut rev_match: HashMap<SmolStr, SmolStr> = HashMap::default();
    for k in all_kw.keys() {
        let k = synon.normalize(k, 1);

        if let Some((other, _)) = top_other_keyword(index, k, &[k, synon.normalize(k, 1)]) {
            let other = synon.normalize(&other, 1);
            if let Some(reverse) = rev_match.get(other) {
                if reverse == k && synon.normalize(k, 1) != other {
                    println!("{other},{k},2");
                    let _ = writeln!(&mut results, "{other},{k}");
                }
            } else {
                rev_match.insert(k.into(), other.into());
            }
        }
    }
    std::fs::write(dest, results).unwrap();
}

fn normalize_dashes<'a>(synon: &Synonyms, all_kw: impl IntoIterator<Item = &'a str> + Clone) {
    println!("# normalize_dashes");
    let mut most_popular: HashMap<String, &str> = HashMap::default();
    for k in all_kw.clone() {
        let nodashed = k.replace('-', "");
        most_popular.entry(nodashed)
            .or_insert(k); // relies on sort order to pick most common

    }
    for k in all_kw {
        if let Some(undashed) = most_popular.get(k).copied() {
            if k != undashed && synon.get(k).is_none() && synon.get(undashed).is_none() {
                println!("{k},{undashed},4");
            }
        }
    }
}

fn normalize_flip(synon: &Synonyms, all_kw: &HashMap<SmolStr, u32>) {
    println!("# normalize_flip");
    for (k, &kw) in all_kw {
        if let Some((a, b)) = k.split_once('-') {
            let flipped = smol_fmt!("{b}-{a}");
            if let Some(flipped_w) = all_kw.get(flipped.as_str()).copied() {
                if flipped_w > kw && synon.get(flipped.as_str()).is_none() && synon.get(k.as_str()).is_none() {
                    println!("{k},{flipped},5");
                }
            }
            if let Some((c, d)) = a.split_once('-') {
                let flipped = smol_fmt!("{b}-{d}-{c}");
                if let Some(flipped_w) = all_kw.get(flipped.as_str()).copied() {
                    if flipped_w > kw && synon.get(flipped.as_str()).is_none() && synon.get(k.as_str()).is_none() {
                        println!("{k},{flipped},5");
                    }
                }
            }
        }
    }
}

fn normalize_plural(synon: &Synonyms, all_kw: &HashMap<SmolStr, u32>) {
    println!("# normalize_plural");
    let mut all_kw = all_kw.iter()
        .filter(|&(_, v)| *v > 2)
        .map(|(k, v)| (k.as_str(), *v)).collect::<Vec<(&str, u32)>>();
    all_kw.sort_by_key(|(_, v)| Reverse(*v));

    let mut most_popular: HashMap<&str, &str> = HashMap::default();
    for (k, _) in all_kw {
        let singular = k.strip_suffix('s').unwrap_or(k);
        let print = |k, prev, n| {
            let prev = synon.normalize(prev, 1);
            if k != prev && synon.get(k).is_none() && synon.get(prev).is_none() { println!("{k},{prev},{n}"); }
        };
        if singular.len() > 2 {
            most_popular.entry(singular)
                .and_modify(|prev| print(k, prev, 5))
                .or_insert_with(|| k); // relies on sort order to pick most common
        }

        if let Some(singular) = k.strip_suffix("es") {
            if singular.len() > 2 {
                most_popular.entry(singular)
                    .and_modify(|prev| print(k, prev, 4))
                    .or_insert_with(|| k);
            }
        }
    }
}

/// Most common + alterantive unrelated to most common
fn top_other_keyword(index: &CrateSearchIndex, query: &str, skip_words: &[&str]) -> Option<(SmolStr, Vec<SmolStr>)> {
    let res = index.search(query, 300, QueryType::Keyword).ok()?.crates;
    if res.len() < 25 {
        return None; // noisy data?
    }
    let mut keyword_sets = res.iter().map(|k| {
        let mut k: Vec<_> = k.keywords_normalized()
            .filter(|k| !skip_words.contains(k)).collect();
        k.sort_unstable();
        k
    }).collect::<HashSet<_>>();

    let most_common = most_common_in_results(&keyword_sets)?;
    let mut alt = Vec::new();
    let mut last = most_common.as_str();
    for _ in 0..5 {
        keyword_sets.retain(|s| !s.contains(&last));
        if keyword_sets.len() < 50 {
            break;
        }
        if let Some(another) = most_common_in_results(&keyword_sets) {
            alt.push(another);
            last = alt.last().unwrap();
        } else {
            break;
        }
    }
    Some((most_common, alt))
}

fn most_common_in_results(keyword_sets: &HashSet<Vec<&str>>) -> Option<SmolStr> {
    let mut counts: HashMap<&str, u32> = HashMap::default();
    for k in keyword_sets {
        for k in k {
            *counts.entry(k).or_default() += 1;
        }
    }
    let most_common = counts.into_iter().max_by_key(|&(_, v)| v).map(|(k, _)| k.into())?;
    Some(most_common)
}
