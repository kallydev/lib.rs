use categories::Specifics;
use itertools::Itertools;
use kitchen_sink::Synonyms;
use kitchen_sink::keyword_dump::*;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::num::Saturating;
use util::{FxHashMap as HashMap, FxHashMapSeed, SmolStr};

type KeywordId = u32;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Assuming you have your documents and keywords ready
    eprintln!("# Starting…");
    let kitchen_sink = kitchen_sink::KitchenSink::new_default().await?;
    let synon = Synonyms::new(kitchen_sink.main_data_dir())?;
    let specifics = Specifics::new(kitchen_sink.main_data_dir())?;

    eprintln!("# Loading…");
    let (mut documents, mut keywords) = kitchen_sink.crate_db.raw_keyword_dump(0.25)?;
    keywords.retain(|_, k| !k.str.contains([':', '*', ' ', '@']));
    let keywords = make_dense(&mut documents, keywords);

    eprintln!("# {} docs, {} kw", documents.len(), keywords.len());

    mutual_info(documents, &keywords, &synon, &specifics);
    Ok(())
}

fn calculate_co_occurrences(documents: HashMap<usize, CrateKeywords>, keywords: &[KeywordStr], keyword_synonyms: &HashMap<KeywordId, KeywordId>) -> (FxHashMapSeed<(KeywordId, KeywordId), f32>, Vec<Saturating<u16>>, Vec<f32>) {
    let mut keyword_joint_weighed_count: FxHashMapSeed<(KeywordId, KeywordId), f32> = FxHashMapSeed::with_capacity_and_hasher(keywords.len()/2, Default::default());
    let mut keyword_weighed_count: Vec<f32> = vec![0f32; keywords.len()];
    let mut keyword_crate_count: Vec<Saturating<u16>> = vec![Saturating(0); keywords.len()];

    let duplicates = downrank_repetitions(&documents);

    // First pass: calculate individual and joint keyword weights
    let mut total_doc_weight = 0f64;
    let num_crates = documents.len();
    for (n, mut c) in documents.into_values().enumerate() {
        // ignore junk keywords
        c.keywords.retain(|k| k.explicit || k.weight > 0.0025);
        if c.keywords.is_empty() {
            continue;
        }

        // rescale keyword weights to approx 0..1
        let max_k_weight = c.keywords.iter().map(|k| k.weight).max_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal)).unwrap_or(0.);
        if max_k_weight < 0.00001 {
            continue;
        }

        let name = c.origin.package_name_icase();
        let mut doc_weight = c.ranking + ((1 + c.keywords.len()).min(8) as f32 / 5.0);

        if let Some((prefix, rest)) = name.split_once(['-', '_']) {
            let (_, suffix) = rest.rsplit_once(['-', '_']).unwrap_or_default();

            let a = duplicates.get(prefix).copied();
            let b = duplicates.get(suffix).copied();
            if let Some(num_dupes) = a.zip(b).map(|(a, b)| a.max(b)).or(a.or(b)) {
                let ratio = 10. / (10. + f32::from(num_dupes));
                doc_weight *= ratio;
            }
        }

        total_doc_weight += f64::from(doc_weight);
        for k in &mut c.keywords {
            k.weight /= max_k_weight.max(0.2);
        }

        // Build context vectors for each keyword based on co-occurrence
        for (start, k1) in c.keywords.iter().enumerate() {
            let k1_id = keyword_synonyms.get(&k1.keyword_id).copied().unwrap_or(k1.keyword_id);
            let k1_weight = if k1.explicit { k1.weight + 0.1 } else { k1.weight };

            // Update total weight
            keyword_weighed_count[k1_id as usize] += doc_weight * k1_weight;
            keyword_crate_count[k1_id as usize] += 1;

            // Calculate joint weights for mutual information
            for k2 in c.keywords.iter().skip(start + 1) {
                if k2.weight < 0.01 {
                    continue;
                }
                let k2_id = keyword_synonyms.get(&k2.keyword_id).copied().unwrap_or(k2.keyword_id);
                if k1_id == k2_id {
                    continue;
                }

                // Record co-occurence with deduplication (k1 < k2)
                let both_keywords = if k1_id < k2_id {
                    (k1_id, k2_id)
                } else {
                    (k2_id, k1_id)
                };
                *keyword_joint_weighed_count.entry(both_keywords).or_insert(0.) += (doc_weight * k1.weight) * (doc_weight * k2.weight);
            }
        }

        // this eats too much memory
        if keyword_joint_weighed_count.capacity() > 100_000_000 {
            eprintln!("# gave up after {n}/{num_crates} crates");
            break;
        }
    }
    drop(duplicates);

    let total_doc_weight_inv = 1. / total_doc_weight;
    for v in &mut keyword_weighed_count {
        if *v < 0.00025 {
            *v = 0.; // clear useless ones
        } else {
            *v = (f64::from(*v) * total_doc_weight_inv) as f32;
            assert!(v.is_finite());
        }
    }

    let keyword_weighed_count_normalized = keyword_weighed_count;
    (keyword_joint_weighed_count, keyword_crate_count, keyword_weighed_count_normalized)
}

fn mutual_info(documents: HashMap<usize, CrateKeywords>, keywords: &[KeywordStr], synon: &Synonyms, specifics: &Specifics) {
    let keyword_synonyms = map_synonyms_to_ids(keywords, synon);

    let (keyword_joint_weighed_count, keyword_crate_count, keyword_weighed_count_normalized) = calculate_co_occurrences(documents, keywords, &keyword_synonyms);

    let mut keyword_context_vectors = HashMap::with_capacity_and_hasher(2000 + keywords.len() / 128, Default::default());

    let mut skipped_pmi_pairs = 0u32;
    let mut weak_pmis = 0u32;
    let mut pmi_to_sample = 0.;

    // Calculate and print mutual information
    //
    // (in-place edit to save mem)
    let mut pmi_values = keyword_joint_weighed_count;
    for (&(k1, k2), value) in &mut pmi_values {
        let joint_weight = std::mem::replace(value, 0.);
        assert!(joint_weight.is_finite());

        if joint_weight < 0.000001 || k1 == k2 {
            skipped_pmi_pairs += 1;
            continue;
        }

        // Get individual keyword weights
        let w1 = keyword_weighed_count_normalized[k1 as usize];
        let w2 = keyword_weighed_count_normalized[k2 as usize];

        if w1 == 0. || w2 == 0. { // zeroed earlier
            // rare or irrelevant
            skipped_pmi_pairs += 1;
            continue;
        }

        let c1 = keyword_crate_count[k1 as usize].0;
        let c2 = keyword_crate_count[k2 as usize].0;
        if c1 <= 20 || c2 <= 20 {
            // noisy
            skipped_pmi_pairs += 1;
            continue;
        }
        let k1str = keywords[k1 as usize].str.as_str();
        let k2str = keywords[k2 as usize].str.as_str();
        // if !k1str.contains('-') && !k2str.contains('-') {
        //     // noisy
        //     skipped_pmi_pairs += 1;
        //     continue;
        // }

        let k1 = keyword_synonyms.get(&k1).copied().unwrap_or(k1);
        let k2 = keyword_synonyms.get(&k2).copied().unwrap_or(k2);

        let ctx1 = keyword_context_vectors.entry(k1).or_insert_with(BTreeMap::new);
        if ctx1.len() > 500 {
            continue;
        }
        ctx1.insert(k2, w2);
        let ctx2 = keyword_context_vectors.entry(k2).or_insert_with(BTreeMap::new);
        if ctx2.len() > 500 {
            continue;
        }
        ctx2.insert(k1, w1);

        if c1 < 400 && c2 < 400 {
            // too much data to sift through
            skipped_pmi_pairs += 1;
            continue;
        }

        // if (0.001 + w1.max(w2)) / (0.001 + w1.min(w2)) > 1000. {
        //     skipped_pmi_pairs += 1;
        //     continue;
        // }

        // Calculate mutual information
        let mut mi = (f64::from(joint_weight) * f64::from(joint_weight)) / (f64::from(w1) * f64::from(w2));
        assert!(mi.is_finite());

        if k1str.contains(k2str) || k2str.contains(k1str) {
            mi *= 2.;
        }

        if mi > 2.2 {
            let k1s = keywords[k1 as usize].str.as_str();
            let k2s = keywords[k2 as usize].str.as_str();
            if specifics.get_relations(k1s).is_some_and(|(_, mut o)| o.any(|o| o.keyword() == k2s)) ||
                specifics.get_relations(k2s).is_some_and(|(_, mut o)| o.any(|o| o.keyword() == k1s)) {
                    continue;
                }
            if specifics.get_combined(k1s).is_some_and(|(_, mut o)| o.any(|o| o.with == k2s)) ||
                specifics.get_combined(k2s).is_some_and(|(_, mut o)| o.any(|o| o.with == k1s)) {
                    continue;
                }
            let mi = mi.ln();
            // Store PMI values for later hypernym detection
            *value = mi as f32;
            if mi > pmi_to_sample {
                pmi_to_sample = mi;
                eprintln!("# {} × {} = {mi:0.5}", keywords[k1 as usize].str, keywords[k2 as usize].str);
            }
        } else {
            pmi_to_sample *= 0.9999;
            weak_pmis += 1;
        }
    }

    eprintln!("{} keyword pairs, {} correlated pairs, skipped {skipped_pmi_pairs}/{} pairs due to rare keywords",
        pmi_values.len() as u32 - skipped_pmi_pairs,
        pmi_values.len() as u32 - skipped_pmi_pairs - weak_pmis,
        pmi_values.len());
    eprintln!("keyword_context_vectors = {}", keyword_context_vectors.len());

    // Identify hyponym/hypernym relationships
    detect_hypernyms(
        &keyword_context_vectors,
        &keyword_weighed_count_normalized,
        &pmi_values,
        keywords,synon
    );
}

fn downrank_repetitions(documents: &HashMap<usize, CrateKeywords>) -> HashMap<SmolStr, u8> {
    // De-rank repetitive/too similar entries
    let mut duplicates = HashMap::default();
    for c in documents.values() {
        let name = c.origin.package_name_icase();
        let Some((prefix, rest)) = name.split_once(['-','_']) else {
            continue;
        };
        *duplicates.entry(prefix).or_insert(Saturating(0u16)) += 1;

        if let Some((_, suffix)) = rest.rsplit_once(['-','_']) {
            *duplicates.entry(suffix).or_insert(Saturating(0u16)) += 1;
        }
    }
    duplicates.remove("cargo");
    duplicates.remove("build");
    duplicates.remove("serde");
    let duplicates: HashMap<_, _> = duplicates.into_iter().filter(|&(_, v)| v.0 > 5).map(|(k, v)| (SmolStr::from(k), (v.0-5).min(255) as u8)).collect();
    duplicates
}

fn map_synonyms_to_ids(keywords: &[KeywordStr], synon: &Synonyms) -> HashMap<KeywordId, KeywordId> {
    let keyword_synonyms1 = keywords.iter().enumerate().filter_map(|(i, k)| {
        Some((synon.get(&k.str)?.0, i as u32))
    }).collect::<HashMap<_, _>>();

    let keyword_synonyms = keywords.iter().enumerate().filter_map(|(to, k)| {
        let from = keyword_synonyms1.get(k.str.as_str()).copied()?;
        Some((from, to as u32))
    }).collect::<HashMap<_, _>>();
    drop(keyword_synonyms1);
    eprintln!("# {} synonyms", keyword_synonyms.len());
    keyword_synonyms
}

// Detect hypernym relationships using multiple statistical measures
fn detect_hypernyms(
    keyword_context_vectors: &HashMap<KeywordId, BTreeMap<KeywordId, f32>>,
    keyword_weighed_count_normalized: &[f32],
    pmi_values: &FxHashMapSeed<(KeywordId, KeywordId), f32>,
    keywords: &[KeywordStr],
    synon: &Synonyms,
) {
    eprintln!("# detecting based on {} pairs", pmi_values.len());
    let mut results = Vec::new();
    let mut pmis = 0;
    let mut incremental_results = 5000;
    // For each pair of keywords with context vectors
    for (&(k1_id, k2_id), &pmi) in pmi_values {
        if pmi == 0. {
            continue; // Skip if we don't have PMI for this pair
        }
        pmis += 1;
        if (pmis % 10000) == 0 {
            eprintln!("# {pmis}…");
        }

        let Some(k1_contexts) = keyword_context_vectors.get(&k1_id).filter(|k| !k.is_empty()) else { continue; };
        let Some(k2_contexts) = keyword_context_vectors.get(&k2_id).filter(|k| !k.is_empty()) else { continue; };

        // 1. Entropy-based measure
        let k1_entropy = calculate_entropy(k1_contexts);
        let k2_entropy = calculate_entropy(k2_contexts);

        let h1 = hypernym_score(k1_id, k1_contexts, k1_entropy, k2_id, k2_contexts, k2_entropy, keyword_weighed_count_normalized);
        let h2 = hypernym_score(k2_id, k2_contexts, k2_entropy, k1_id, k1_contexts, k1_entropy, keyword_weighed_count_normalized);
        let (hypernym_id, hyponym_id, rel_score) = if h1 > h2 {
            (k1_id, k2_id, h1 / (0.01 + h2))
        } else {
            (k2_id, k1_id, h2 / (0.01 + h1))
        };

        let score = rel_score * f64::from(if pmi > 0.1 { 0.1 + pmi } else { pmi });
        if score > 0.03 {
            results.push((score, hyponym_id, hypernym_id, pmi));
            if results.len() > incremental_results {
                incremental_results *= 2;
                print_results(keywords, synon, &mut results);
            }
        }
    }
    eprintln!("# from {pmis} pmis to {} relations", results.len());
    print_results(keywords, synon, &mut results);
}

fn print_results(keywords: &[KeywordStr], synon: &Synonyms,  results: &mut Vec<(f64, u32, u32, f32)>) {
    results.sort_by(|a,b| b.0.total_cmp(&a.0));
    let max = results.len()/2;
    results.truncate(max);

    let take = (max/2).min(250);

    let mut top_by_id = HashMap::default();
    for (_, hyponym_id, hypernym_id, _) in results.iter().take(take).copied() {
        for (k1, k2) in [(hyponym_id, hypernym_id), (hypernym_id, hyponym_id)] {
            let others = top_by_id.entry(k1).or_insert_with(|| Vec::with_capacity(31));
            if others.len() < others.capacity() {
                others.push(k2);
            }
        }
    }
    for (k, v) in &top_by_id {
        eprintln!("# {} => {}", keywords[*k as usize].str, v.iter().map(|&id| keywords[id as usize].str.as_str()).format(", "));
    }

    for (_score, hyponym_id, hypernym_id, pmi) in results.drain(..take).sorted_by_key(|&(_, hyponym_id, hypernym_id, _)| (hypernym_id, hyponym_id)) {
        let hyponym = synon.max_normalize(keywords[hyponym_id as usize].str.as_str());
        let hypernym = keywords[hypernym_id as usize].str.as_str();
        let top1 = top_by_id.get(&hyponym_id).is_some_and(|list| list.contains(&hypernym_id));
        let top2 = top_by_id.get(&hypernym_id).is_some_and(|list| list[..list.len().min(5)].contains(&hyponym_id));
        if !top1 && !top2 {
            continue;
        }
        if pmi < 10. || !top1 || !top2 {
            println!("{hyponym} & -{hypernym}");
        } else {
            println!("{hyponym} < {hypernym}");
        }
    }
}

fn hypernym_score(hypernym_id: KeywordId, hypernym_ctx: &BTreeMap<KeywordId, f32>, hypernym_ent: f32, hyponym_id: KeywordId, hyponym_ctx: &BTreeMap<KeywordId, f32>, hyponym_ent: f32, keyword_weighed_count_normalized: &[f32]) -> f64 {
    let inclusion_score = calculate_inclusion(hypernym_ctx, hyponym_ctx);

    let ent_ratio = 1.0 + hypernym_ent / (0.1 + hyponym_ent);

    // Get frequencies
    let hypo_freq = 0.01 + f64::from(keyword_weighed_count_normalized[hyponym_id as usize]);
    let hyper_freq = 0.01 + f64::from(keyword_weighed_count_normalized[hypernym_id as usize]);

    // Hypernyms typically appear more frequently than their hyponyms
    // dampen, because we already use tf-idf to filter too-common words
    let freq_ratio = 0.2f64.mul_add((hyper_freq / hypo_freq).ln().abs(), 1.0);

    inclusion_score * freq_ratio * f64::from(ent_ratio)
}

// Calculate entropy of a context distribution
fn calculate_entropy(contexts: &BTreeMap<KeywordId, f32>) -> f32 {
    let total: f32 = contexts.values().copied().sum();

    contexts.values().copied().map(|w| { let p = w / total; -p * p.ln() }).sum()
}

// Calculate inclusion score (Clarke's measure)
fn calculate_inclusion(hypernym: &BTreeMap<KeywordId, f32>, hyponym: &BTreeMap<KeywordId, f32>) -> f64 {
    let total1: f64 = hypernym.values().map(|&w| f64::from(w)).sum();
    let total2: f64 = hyponym.values().map(|&w| f64::from(w)).sum();

    let mut inclusion_sum = 0f64;
    let mut common_contexts = 0u32;

    // Normalize each context vector
    for (&k2_id, &weight2) in hyponym {
        let p2 = f64::from(weight2) / total2;
        if let Some(&weight1) = hypernym.get(&k2_id) {
            common_contexts += 1;
            let p1 = f64::from(weight1) / total1;
            inclusion_sum += p1.min(p2) / p2;
        }
    }
    if common_contexts == 0 {
        return 0.;
    }

    // Weigh by proportion of shared contexts
    inclusion_sum * (f64::from(common_contexts) / hyponym.len() as f64)
}

fn make_dense(documents: &mut HashMap<usize, CrateKeywords>, mut keywords: HashMap<KeywordId, KeywordStr>) -> Vec<KeywordStr> {
    let mut freelist = Vec::new();
    let max_id = keywords.len() as KeywordId;
    let mut new = (0..max_id)
        .map(|id| {
            keywords.remove(&id).unwrap_or_else(|| {
                freelist.push(id);
                KeywordStr { str: SmolStr::new(), visible: false }
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(freelist.len(), keywords.len());

    let mut remap = FxHashMapSeed::default();
    for (old_id, k) in keywords {
        assert!(old_id >= max_id);

        let Some(next_id) = freelist.pop() else {
            return vec![];
        };
        remap.insert(old_id, next_id);
        new[next_id as usize] = k;
    }
    drop(freelist);

    for d in documents.values_mut() {
        d.keywords.retain_mut(|k| {
            if k.keyword_id < max_id {
                return true;
            }
            let Some(new_id) = remap.get(&k.keyword_id).copied() else {
                return false;
            };
            k.keyword_id = new_id;
            true
        });
    }
    new
}
