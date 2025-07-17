#![allow(unused_crate_dependencies)]
#![allow(dead_code)]

use categories::{Specifics, Synonyms, WordPairs};
use itertools::Itertools;
use kitchen_sink::KitchenSink;
use rayon::prelude::*;
use search_index::{CrateSearchIndex, QueryType};
use std::cmp::Reverse;
use std::path::Path;
use util::{smol_fmt, FxHashMap as HashMap, FxHashSet as HashSet, SmolStr};

struct SynonymsFinder<'k> {
    synon: &'k Synonyms,
    not_synon: WordPairs,
    specifics: &'k Specifics,
    all_kw: &'k HashMap<SmolStr, u32>,
    index: CrateSearchIndex,
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let crates = KitchenSink::new_default().await?;
    let not_synon = WordPairs::new(&crates.main_data_dir().join("not-synonyms.csv"))?;

    let all_kw = crates.all_explicit_keywords().await?;
    eprintln!("# got {} kw", all_kw.len());

    let index = CrateSearchIndex::new_standalone(KitchenSink::data_path()?)?;

    let f = SynonymsFinder {
        synon: crates.synonyms(),
        not_synon,
        specifics: &crates.specifics,
        all_kw,
        index,
    };

    f.bland();
    f.abbrevs();

    if true {
        f.related_compounds()?;
    }

    f.other_group();
    f.normalize_flip();
    f.normalize_dashes();
    f.normalize_plural();
    f.top_other(&crates.main_data_dir().join("ambiguate.csv"));

    eprintln!("# prec upd…");
    crates.crate_db.update_keyword_precision()?;
    Ok(())
}

impl SynonymsFinder<'_> {
    fn bland(&self) {
        let mut w = HashMap::default();
        for (k, &n) in self.all_kw {
            for k in k.split('-') {
                *w.entry(k).or_insert(0) += n;
            }
        }

        let bland = w.into_iter().filter(|&(w, n)| n > 5 && self.specifics.is_bland(w).is_none())
            .update(|(w, n)| {
                for suffix in ["ing", "ly", "ed", "ies", "able"] {
                    if w.ends_with(suffix) {
                        *n += 10;
                        *n *= 2;
                        break;
                    }
                }
                *n = n.saturating_sub(w.len() as u32);
            })
            .sorted_unstable_by_key(|&(_, n)| Reverse(n))
            .map(|(w, _)| w)
            .take(1000);

        println!("# bland");
        for b in bland {
            println!("{b}");
        }
        println!("# /bland");
    }

    fn abbrevs(&self) {
        let mut map = HashMap::default();
        for (kw, pop) in self.all_kw {
            let abbr: SmolStr = kw.split('-').flat_map(|c| c.chars().next()).collect();
            if abbr.len() > 2 && self.all_kw.contains_key(&abbr) {
                *map.entry(abbr).or_insert_with(HashMap::default).entry(kw).or_insert(0) += 20 + pop;
            }
        }
        for (abbr, expansions) in map {
            for (e, v) in expansions.into_iter().filter(|&(_, v)| v > 70).k_largest_relaxed_by_key(3, |&(_, v)| v) {
                self.emit(e, &abbr, (v/70).clamp(1, 5) as u8);
            }
        }
    }

    fn related_compounds(&self) -> Result<(), anyhow::Error> {
        println!("# related_compounds");
        self.all_kw.par_iter().try_for_each(|(outer_keyword, _)| {
            let res = self.index.search(outer_keyword, 100, QueryType::Relevance)?;
            if res.dividing_keywords.is_empty() {
                return Ok(());
            }
            for other in &res.dividing_keywords {
                for (k1, k2) in [(other, outer_keyword), (outer_keyword, other)] {
                    let both = format!("{k1}-{k2}");
                    if self.all_kw.get(both.as_str()).is_some_and(|p| *p > 33) && self.can_emit(k1, k2) {
                        if self.specifics.get_relations(&both).is_some_and(|(_, mut r)| !r.any(|has| has.keyword() == k1 || has.keyword() == k2)) {
                            println!("{k1}-{k2} < {k1}");
                            println!("{k1}-{k2} < {k2}");
                        } else {
                            let res_k1 = self.index.search(&format!("{k1} -{k2}"), 100, QueryType::Relevance)?;
                            let res_k1 = res_k1.dividing_keywords.iter().map(|k| k.as_str()).collect::<HashSet<&str>>();
                            let res_k2 = self.index.search(&format!("{k2} -{k1}"), 100, QueryType::Relevance)?;
                            let res_k2 = res_k2.dividing_keywords.iter().map(|k| k.as_str()).collect::<HashSet<&str>>();
                            let res_both = self.index.search(&both, 100, QueryType::Relevance)?;
                            let res_both = res_both.dividing_keywords.iter().map(|k| k.as_str()).collect::<HashSet<&str>>();
                            let diff1 = res_both.difference(&res_k1).chain(res_both.difference(&res_k2))
                                .filter_map(|&w| (w != k1 && w != k2).then_some((w, self.all_kw.get(w)?)))
                                .k_smallest_relaxed_by_key(3, |&(_, pop)| pop)
                                .dedup()
                                .map(|(w, _)| format!("?{w}")).format("");
                            let common = res_both.union(&res_k1).chain(res_both.union(&res_k2));
                            let common = common
                                .filter_map(|&w| (w != k1 && w != k2).then_some((w, self.all_kw.get(w)?)))
                                .k_largest_relaxed_by_key(3, |&(_, n)| n)
                                .dedup().map(|(w, _)| format!("!{w}")).format("");
                            println!("{k1} + {k2}");
                            println!("{k1}{diff1} + {k2}{common}");
                        }
                    }
                }
            }
            Ok(())
        })
    }

    fn other_group(&self) {
        println!("# other_group");
        self.all_kw.par_iter().for_each(|(k, _)| {
            let k = k.as_str();
            let cut = k.rsplit_once('-').and_then(|(k, _)| k.contains('-').then_some(k));
            let mut groups = HashSet::default();
            let mut check = |prefixed: String| {
                if self.all_kw.contains_key(prefixed.as_str()) {
                    groups.insert(prefixed);
                } else if let Some((alias, _)) = self.synon.get(&prefixed) {
                    if alias.contains('-') && self.all_kw.contains_key(alias) {
                        groups.insert(alias.into());
                    }
                }
            };

            let mut serp = match self.index.search(k, 150, QueryType::Keyword) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("search fail at {k}: {e}");
                    return;
                },
            };

            if serp.dividing_keywords.is_empty() {
                serp = self.index.search(&k.replace('-', " "), 150, QueryType::Quick).unwrap();
                if serp.crates.is_empty() && (k.len() < 10 || !k.contains('-')) {
                    eprintln!("zero results for {k} even after fallback");
                }
            }
            for other in &serp.dividing_keywords {
                if self.not_synon.contains(k, other) {
                    continue;
                }
                check(format!("{other}-{k}"));
                check(format!("{other}{k}"));
                check(format!("{k}-{other}"));
                check(format!("{k}{other}"));
                if let Some(cut) = cut {
                    check(format!("{cut}-{other}"));
                    check(format!("{cut}{other}"));
                    check(format!("{other}-{cut}"));
                    check(format!("{other}{cut}"));
                }
                if let Some((alias, _)) = self.synon.get(k) {
                    if self.not_synon.contains(alias, other) {
                        continue;
                    }

                    check(format!("{other}-{alias}"));
                    check(format!("{other}{alias}"));
                    check(format!("{alias}-{other}"));
                    check(format!("{alias}{other}"));
                }
            }

            let k = self.synon.normalize(k, 3).0;
            for n in groups {
                self.emit(k, self.synon.normalize(&n, 1).0, 2);
            }
        });
    }

    fn top_other(&self, dest: &Path) {
        println!("# top_other");
        use std::fmt::Write;
        let mut results = String::new();
        let mut rev_match: HashMap<SmolStr, SmolStr> = HashMap::default();
        for k in self.all_kw.keys() {
            let k = self.synon.normalize(k, 1).0;
            if let Some((other, alt)) = self.top_other_keyword(k, &[k, self.synon.normalize(k, 1).0]) {
                let other = self.synon.normalize(&other, 1).0;
                if self.not_synon.contains(k, other) {
                    continue;
                }
                if let Some(reverse) = rev_match.get(other) {
                    if reverse == k && self.synon.normalize(k, 1).0 != other {
                        // println!("{other},{k},2 # {alt:?}");
                        println!("{other} & -{k}");
                        for ch in alt.chunks_exact(2).take(3) {
                            println!("{other} & -{} -{}", ch[0], ch[1]);
                        }
                        let _ = writeln!(&mut results, "{other},{k}");
                    }
                } else {
                    rev_match.insert(k.into(), other.into());
                }
            }
        }
        std::fs::write(dest, results).unwrap();
    }

    fn normalize_dashes<'a>(&self) {
        println!("# normalize_dashes");
        let mut most_popular: HashMap<String, (&str, u32)> = HashMap::default();
        for (k, pop) in self.all_kw {
            let pop = *pop;
            let nodashed = k.replace('-', "");
            most_popular.entry(nodashed).and_modify(|old| if pop > old.1 { *old = (k, pop); }).or_insert((k, pop));
            most_popular.entry(k.split('-').map(|s| self.synon.normalize(s, 3).1).join("-")).and_modify(|old| if pop > old.1 { *old = (k, pop); }).or_insert((k, pop));
        }
        for k in self.all_kw.keys() {
            if let Some((undashed, pop)) = most_popular.get(k.as_str()).copied() {
                let undashed_s = self.synon.normalize(undashed, 1).0;
                if k != undashed && k != undashed_s {
                    self.emit(k, undashed_s, (1 + pop / 20).min(5) as u8);
                }
            }
        }
    }

    fn normalize_flip(&self) {
        println!("# normalize_flip");
        for (k, &kw) in self.all_kw {
            let pairs = [k.split_once('-'), k.rsplit_once('-').filter(|(a, _)| a.contains('-'))].into_iter().flatten().flat_map(|(a,b)| {
                [
                    (5, Some((a, b))),
                    (4, self.synon.get(a).map(|(a, _)| (a, b))),
                    (4, self.synon.get(b).map(|(b, _)| (a, b))),
                    (2, a.rsplit_once('-').map(|(a, _)| (a, b))),
                    (2, b.split_once('-').map(|(_, b)| (a, b))),
                    (4, a.strip_suffix('s').zip(b.strip_suffix('s'))),
                    (4, a.strip_suffix("es").or(a.strip_suffix('s')).zip(b.strip_suffix("es").or(b.strip_suffix('s')))),
                    (3, a.strip_suffix("ing").or(a.strip_suffix("ed")).zip(b.strip_suffix("ing").or(b.strip_suffix("ed")))),
                ]
            }).filter_map(|(s, w)| Some(s).zip(w));
            let mut seen = HashSet::default();
            for (score, (a, b)) in pairs {
                for flipped in [smol_fmt!("{b}-{a}"), smol_fmt!("{b}{a}")] {
                    if let Some(flipped_w) = self.all_kw.get(flipped.as_str()).copied() {
                        if flipped_w > kw {
                            let flipped_norm = self.synon.max_normalize(&flipped);
                            if seen.insert(SmolStr::from(&*flipped_norm)) {
                                self.emit(k, &flipped_norm, score);
                            }
                        }
                    }
                    if let Some((c, d)) = a.split_once('-') {
                        for flipped in [smol_fmt!("{b}-{d}-{c}"), smol_fmt!("{b}{d}{c}")] {
                            if let Some(flipped_w) = self.all_kw.get(flipped.as_str()).copied() {
                                if flipped_w > kw {
                                    let flipped_norm = self.synon.max_normalize(&flipped);
                                    if seen.insert(SmolStr::from(&*flipped_norm)) {
                                        self.emit(k, &flipped_norm, score);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn normalize_plural(&self) {
        println!("# normalize_plural");
        let mut all_kw = self.all_kw.iter()
            .filter(|&(_, v)| *v > 2)
            .map(|(k, v)| (k.as_str(), *v)).collect::<Vec<(&str, u32)>>();
        all_kw.sort_by_key(|(_, v)| Reverse(*v));

        let mut most_popular: HashMap<&str, &str> = HashMap::default();
        for (k, _) in all_kw {
            let words = [
                (5, Some(k.strip_suffix('s').unwrap_or(k))),
                (4, k.strip_suffix("es")),
                (4, k.strip_suffix("ies")),
                (4, k.strip_suffix("ing")),
                (4, k.strip_suffix("ed")),
                (3, k.strip_suffix("ded")),
                (3, k.strip_suffix("eds")),
                (3, k.strip_suffix("able")),
                (3, k.strip_suffix("ings")),
                (2, k.strip_suffix("ll").and_then(|_| k.strip_suffix("l"))), // not plural just typo
                (1, k.strip_suffix("ful")),
                (1, k.strip_suffix("lly")),
                (1, k.strip_suffix("ly")),
            ].into_iter().filter_map(|(s, w)| Some(s).zip(w));
            for (score, singular) in words {
                if singular.len() > 2 {
                    most_popular.entry(singular)
                        .and_modify(|prev| {
                            let prev = self.synon.normalize(prev, 1).0;
                            if k != prev && self.synon.get(k).is_none() && self.synon.get(prev).is_none() {
                                self.emit(k, prev, score);
                            }
                        })
                        .or_insert_with(|| k); // relies on sort order to pick most common
                }
            }
        }
    }

    /// Most common + alterantive unrelated to most common
    fn top_other_keyword(&self, query: &str, skip_words: &[&str]) -> Option<(SmolStr, Vec<SmolStr>)> {
        let mut res = self.index.search(query, 300, QueryType::Keyword).ok()?.crates;
        if res.len() < 10 {
            res = self.index.search(&query.replace('-', " "), 300, QueryType::Quick).ok()?.crates;
            if res.len() < 20 {
                return None; // noisy data?
            }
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

    fn can_emit(&self, k1: &str, k2: &str) -> bool {
        k1 != k2 &&
        !self.not_synon.contains(k1, k2) &&
        !self.not_synon.contains(k2, k1) &&
        self.specifics.get_combined(k1).is_none_or(|(_, mut c)| !c.any(|c| c.with == k2)) &&
        self.specifics.get_combined(k2).is_none_or(|(_, mut c)| !c.any(|c| c.with == k1)) &&
        self.specifics.get_relations(k1).is_none_or(|(_, mut c)| !c.any(|c| c.keyword() == k2)) &&
        self.specifics.get_relations(k2).is_none_or(|(_, mut c)| !c.any(|c| c.keyword() == k1)) &&
        self.synon.get(k1).is_none_or(|(s1, _)| self.can_emit(s1, k2)) &&
        self.synon.get(k2).is_none_or(|(s2, _)| self.can_emit(k1, s2))
    }

    fn emit(&self, k1: &str, k2: &str, score: u8) {
        if self.can_emit(k1, k2) {
            let k1 = self.synon.normalize(k1, 1).0;
            println!("{k1},{k2},{score}");
            println!("{k1} & -{k2}");
            println!("{k1} < {k2}");
        }
    }
}

fn pairs(word: &str) -> impl Iterator<Item = &str> {
    [0].into_iter().chain(
    word.as_bytes().iter().copied().enumerate()
        .filter_map(|(i, ch)| (ch == b'-').then_some(i+1))).chain([word.len()+1])
        .tuple_windows().filter_map(|(start, mid, end)| {
            if mid <= start+1 || mid+1 >= end {
                return None;
            }
            word.get(start..end-1)
        })
}

#[test]
fn pairs_test() {
    let mut p = pairs("-foo-bar-x-y-quz--bork-");
    assert_eq!("foo-bar", p.next().unwrap());
    assert_eq!("bar-x", p.next().unwrap());
    assert_eq!("x-y", p.next().unwrap());
    assert_eq!("y-quz", p.next().unwrap());
    assert_eq!(None, p.next());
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
