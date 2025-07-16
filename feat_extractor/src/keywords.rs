use categories::normalize_keyword;
use categories::{Specifics, SpecificsAction, Synonyms};
use crate::IDENT_STOPWORDS;
use crate::stopwords::COND_STOPWORDS;
use crate::stopwords::KEYWORD_STOPWORDS;
use crate::STOPWORDS;
use either::Either;
use heck::ToSnakeCase;
use itertools::Itertools;
use itertools::{Position};
use log::debug;
use log::warn;
use rich_crate::Manifest;
use std::borrow::Cow;
use std::fmt;
use std::num::Saturating;
use synscrape::TextFromSourceCode;
use synscrape::{ItemKind, ModuleScrape};
use util::crate_name_fuzzy_eq;
use util::crate_name_trim_common_suffixes;
use unicode_normalization::UnicodeNormalization;
use util::{
    CowAscii, FxHashMap as HashMap, FxHashSet as HashSet, SmolStr, pick_top_n_unstable_by, smol_fmt
};
use util::FloatCmp;

// drops boilerplate sections
#[must_use]
pub fn filter_sections_by_relevance<'a>(own_name: &str, readme_by_section: &'a [(String, String)]) -> Vec<(&'a str, Weight)> {
    let mut out = Vec::with_capacity(readme_by_section.len());

    let install_boilerplate1 = format!("cargo install {own_name}");
    let install_boilerplate1b = format!("cargo binstall {own_name}");
    let install_boilerplate2 = format!("cargo add {own_name}");
    let install_boilerplate3 = format!("{own_name} = ");
    let mut seen_text = HashSet::default();
    let mut unused_previous_relevance = None;
    for (section_orig, text) in readme_by_section {
        if !seen_text.insert(text) {
            continue;
        }
        let section_s = section_orig.trim().to_lowercase();
        let section = section_s
            // strip decorative emoji and list numbers
            .trim_start_matches(|c: char| c as u32 > 0xFFFF || c.is_ascii_digit())
            .trim_start_matches(['.', ' '])
            .trim_start_matches("the ")
            .trim_start_matches("rust ")
            .trim_start_matches("our ")
            .trim_start_matches("some ")
            .trim_end_matches(['s', '!', ':']) // singular
            .trim_end_matches(" instruction")
            .trim_end_matches(" requirement")
            .trim_end_matches(" crate");

        // skip boilerplate
        if section.starts_with("minimum supported rust") || section.starts_with("minimum rust version") || section.contains("install rustc") {
            continue;
        }
        if matches!(section, "license" | "licensing" | "contact" | "todo" | "get help" | "code formatting" | "formatting" | "contribution" | "contributing" | "copyright" | "sponsor" | "sponsored" | "financial support" | "license and link" | "インストール" |
            "semantic versioning" | "compatibility policy" | "maintenance" | "building" | "msrv" | "out of scope" | "minimum rustc" | "your contribution" | "cargo.toml" | "link" | "unsupported" | "unimplemented" | "stability and msrv" | "about contribution" |
             "version compatibility" | "about the author" | "binary download" | "non-goal" | "build proce" | "benchmarking" | "version support" | "test" | "code of conduct" | "prerequisite" | "build from source" | "download a binary release" |
             "tests and benchmark" | "version policy" | "release schedule" | "supported rust version" | "get it from crates.io" | "install from crates.io" | "install rust" | "using cargo" | "using homebrew" | "using nix" | "via cargo" | "via homebrew" | "via nix") {
            continue;
        }
        let few_sections_added = out.len() <= 2;
        let mut relevance = if matches!(section, "info" | "detail" | "documentation for api endpoint" | "synopsi" | "implementation detail" | "how does it work" | "known-issue" | "known-limitation" | "use case" | "tldr" |
            "motivation" | "summary" | "description" | "introduction" | "main feature" | "overview" | "how it work") ||
            section.starts_with("about") || section.starts_with("what is ") || section == own_name { 1.0 }
        else if matches!(section, "feature flag" | "feature" | "crate feature" | "background" | "capabilitie" | "key capabilitie" | "core capabilitie" | "" | "basic example" | "further detail") || section.starts_with("example") ||
            section.starts_with("how to ") || section.starts_with("usage example") { 0.6 }
        else if matches!(section, "usage" | "how to use" | "how to use it") {
            if text.contains("[dependencies") || text.contains("[dev-dependencies") { 0.1 } else { 0.45 }
        }
        else if matches!(section, "getting started" | "quick start" | "quickstart" | "documentation" | "design goal" | "roadmap" | "project goal" | "issue" | "running test" | "doc" |
            "warning" | "goal" | "reference" | "blog post" | "performance" | "content" | "table of content" | "developer setup" | "stress testing" | "using docker") ||
            section.starts_with("compiling") || section.starts_with("planned") || section.starts_with("future ") || section.starts_with("policy") { 0.3 }
        else if section.contains("install") || section.contains("contributing") || section.starts_with("contributing") ||
            section.contains("license") || section.contains("sponsor") || section_s.starts_with("rust version") ||
            matches!(section, "change" | "开发示例" | "ci" | "about contribution" | "table of content" | "setup" | "dependencie" | "limitation" | "safety" | "community" | "acknowledgement" |
            "alternative" | "other project" | "related project" | "credit" | "participating" | "acknowledge" | "changelog" | "benchmark" | "platform" | "rust version" | "getting help" |
            "release history" | "troubleshooting" | "testing" | "current state" | "authors and acknowledgment" | "badge" | "building from source" | "see also" |
            "author" | "warning" | "debugging" | "dev setup" | "deployment" | "versioning" | "regenerating source" | "disclaimer" | "requirement" | "required" | "recent change" | "contact") { 0.08 }
        else {
            let section_header_weight = Weight::new(if section_s.contains(own_name) { 1. } else if few_sections_added { 0.25 } else { 0.1 }, true, Sources::README);
            out.push((section_orig.as_str(), section_header_weight));
            0.4
        };

        // bonus for the first (useful) section, assuming readmes start from synopsis
        if few_sections_added {
            relevance = (relevance * 1.8_f32).min(1.05);
        }

        // the section list is flat, but often it's "installation" followed by a sub-section with nothing in between
        if let Some(prev) = unused_previous_relevance.replace(relevance) {
            relevance *= prev;
        }

        // render readme to DOM, extract nodes
        for par in text.split('\n') {
            let par_orig = par.trim_ascii_start();
            if par_orig.starts_with("* [ ]") {
                relevance *= 0.1;
            }
            let par_orig = par.trim_start_matches(|c: char| c.is_whitespace() || c == '#' || c == '=' || c == '*' || c == '-' || c == '/' || c == '!');
            if par_orig.is_empty() {
                continue;
            }
            let par = par_orig.as_ascii_lowercase().replace('`', "");
            let par = &*par;
            if par == "cargo test" || par == "cargo build" || par == "cargo fmt" || par.starts_with("cargo build ") || par.starts_with("cargo clippy ") ||
                par.starts_with("cargo install ") || par.starts_with("cargo binstall ") || par.starts_with("brew install ") || par.starts_with("apt-get install ") || par.starts_with("apt install ") {
                relevance *= 0.5;
                continue;
            }
            if par.starts_with("[dependencies") || par.contains(&install_boilerplate1) || par.contains(&install_boilerplate1b) || par.contains(&install_boilerplate2) || par.starts_with(&install_boilerplate3) {
                relevance *= 0.4;
                continue;
            }
            if par.starts_with("getting started") || par.starts_with("start by ") {
                continue;
            }

            // example code makes messy keywords
            if par.starts_with("assert") || par.starts_with("println") || par.starts_with("let ") || par.contains(" --help") || par.starts_with("rust_log=") ||
                par.starts_with("extern crate") ||
                par.starts_with("sudo ") || par.starts_with("git clone ") || par.contains(" = ") || par.contains("()") || par.contains(", --") {
                relevance *= 0.8;
                continue;
            }
            if par.starts_with("licensed under either of") || par.starts_with("license:") || par.starts_with("this code is licensed under")
            || par.starts_with("unless you explicitly state otherwise, any contribution") || par.contains("apache license 2.0")
            || par.contains("sh.rustup.rs") || par.contains("rustup update") || par.starts_with("this program is free software")
            || par.starts_with("add to cargo.toml") || par.contains(" your cargo.toml") || par.starts_with("at your option")
            || par.contains("without any warranty")
            || par.contains("the following line to your") || par.starts_with("in cargo.toml") || par.contains("your crate's cargo.toml") {
                continue;
            }

            if par.contains('<') || par.contains("std::") { // code?
                if par.contains("<out>") { // CLI example
                    relevance *= 0.5;
                }
                relevance *= 0.8;
            }
            if par.contains("...") { // terminal? code?
                relevance *= 0.95;
            }
            if par.starts_with("cd ") {
                continue;
            }

            out.push((par_orig, Weight::new(relevance, few_sections_added || relevance > 0.4, Sources::README)));
            unused_previous_relevance = None;
            relevance *= 0.999;
        }
    }
    out
}

/// (names, docstrings)
#[must_use]
pub fn extract_text_from_source_code(modules: Vec<ModuleScrape>) -> TextFromSourceCode {
    let mut names = HashMap::with_capacity_and_hasher(modules.len() * 2, Default::default());
    let mut texts = Vec::with_capacity(modules.len() * 2);
    let keyword_stopwords = &*KEYWORD_STOPWORDS;
    let ident_stopwords = &*IDENT_STOPWORDS;
    let stopwords = &*STOPWORDS;

    for m in modules {
        let is_test_module = m.file_stem == "tests" || m.file_stem == "test";
        for item in m.items {
            // ModuleScrape adds name of struct or trait before '.'
            let (prefix, name) = item.name.rsplit_once('.')
                .map(|(prefix, name)| (if !item.is_test { Some(normalize_keyword(prefix)).filter(|w| !ident_stopwords.contains(&**w)) } else { None }, name))
                .unwrap_or((None, item.name.as_str()));
            let prefix = prefix.as_deref().map(chop3words);
            let weight = if item.public { 4u32 } else { 2 } + match item.kind {
                ItemKind::Macro => 1, // Dunno, these are guesses
                ItemKind::Module => 1, // Dunno, these are guesses
                ItemKind::Fn => 4,
                ItemKind::Const => 2,
                ItemKind::Struct => 2,
                ItemKind::Trait => 1,
                ItemKind::Type => 2,
                ItemKind::Field => 3,
            };
            let name = name.to_snake_case();
            let name = ["_", "get_", "set_", "is_", "as_", "parse_", "read_", "non_", "write_", "partial_", "max_", "build_", "num_", "bench_", "test_", "async_",  "should_", "temp_", "my_", "to_", "try_", "into_", "from_", "map_", "with_", "new_"].into_iter().fold(name.as_str(), |name, pref| name.strip_prefix(pref).unwrap_or(name));
            let name = ["_", "_ref", "_mut", "_async", "_t", "_get", "_opt", "_num", "_generic", "_eq", "_ext", "_str", "_iter", "_bench", "_write", "_test", "_int", "_char", "_slice", "_only", "_tests", "_at", "_options"].into_iter().fold(name, |name, pref| name.strip_suffix(pref).unwrap_or(name));

            let mut prev_word = None;
            for word in name.split('_').filter(|w| !w.is_empty() && !stopwords.contains(w) && !ident_stopwords.contains(w) && w.bytes().any(|b| !b.is_ascii_digit())) {
                if word.len() > 1 && !keyword_stopwords.contains(word) {
                    names.entry(SmolStr::from(word))
                        .and_modify(|old_weight| *old_weight += 2 * weight).or_insert(weight);
                }
                if let Some(prev) = &prev_word && *prev != word {
                    names.entry(smol_fmt!("{prev}-{word}"))
                        .and_modify(|old_weight| *old_weight += 4 * weight).or_insert(3 * weight);
                }
                if let Some(prefix) = prefix && !prefix.contains(word) {
                    names.entry(smol_fmt!("{prefix}-{word}"))
                        .and_modify(|old_weight| *old_weight += 3 * weight).or_insert(2 * weight);
                }
                prev_word = Some(word);
            }

            if let Some(doc) = item.doc {
                if is_bad_doc_text(&doc) {
                    continue;
                }
                texts.push((if item.is_test || is_test_module { 1 } else { 2 * weight }, doc));
            }
        }
        let val = names.entry(m.file_stem).or_insert(1);
        if *val < 1 << 16 {
            *val *= 2;
        }
        if names.len() > 10000 {
            break;
        }
    }

    let cond_stopwords = &*COND_STOPWORDS;
    let to_kill = names.iter_mut().filter_map(|(keyword, v)| {
        let words = cond_stopwords.get(keyword.as_str()).copied()?;
        if words.is_none() {
            *v += 2;
            *v *= 2; // no list means all words, so demote all others by promoting this one (scores are relative)
        }
        words
    }).flat_map(|words| words.iter().copied()).collect::<Vec<_>>();
    for kw in to_kill {
        if let Some(v) = names.get_mut(kw) {
            *v /= 4;
        }
    }

    let (mut names_single, mut names_double): (Vec<_>, Vec<_>) = names.into_iter().map(|(k, v)| (v, k)).partition(|(_, k)| k.contains('-'));
    for names in [&mut names_single, &mut names_double] {
        let limit = names.len() / 2 + 20;
        pick_top_n_unstable_by(names, limit, |a, b| b.0.cmp(&a.0));
    }
    names_double.append(&mut names_single);

    TextFromSourceCode {
        idents: names_double,
        doc: texts,
    }
}

fn is_bad_doc_text(doc: &str) -> bool {
    doc.contains("cargo test") || doc.contains("RUST_LOG=")
}

#[must_use]
#[inline(never)]
fn word_segmentation<'a>(ranked_phrases: &[(Cow<'_, str>, Weight)]) -> Vec<Vec<(SmolStr, Weight)>> {
    ranked_phrases.iter().flat_map(move |(phrase, kw)| {
        let mut rest_of_phrase_weight = if phrase.contains("❌") { 0.1 } else { 1. };
        // sentence granularity
        phrase.split(['\n', ';', '!', '?']).flat_map(|line| line.split(". "))
            .update(move |sentence| {
                if kw.sources.intersects(Sources::README | Sources::DOCS | Sources::REPO_META | Sources::GUESS) {
                    *sentence = trim_sentence_intro(sentence);
                }
            })
            // barrier for merging compound words - these become new phrases
            .flat_map(|sentence| sentence.split(','))
            .map(move |fragment| {
                let looks_like_negation = fragment.split_once([' ','_']).map(|(w, _)| w.eq_ignore_ascii_case("no")).unwrap_or(false);
                let mut fragment_weight = if looks_like_negation { 0.9 } else { 1.0 };
                // now the words in the sentence or sentence fragment
                // no . here to avoid making "com" keyword
                fragment.split([' ', '\t', '(', ')', '"', '{', '}', '#', '`', '[', ']', '~'])
                .map(move |word| (word.trim_matches(['.', ':', '*', '\'', '/']), kw.clone()))
                .flat_map(move |(mut word, mut kw)| {
                    let trimmed = word
                        .trim_start_matches("https://github.com/")
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .trim_start_matches("&amp")
                        .trim_start_matches("&quot")
                        .trim_start_matches("www.");
                    if trimmed != word {
                        kw.mul_weight(0.8);
                        kw.visible = false;
                    }
                    let trimmed = trimmed
                        .trim_start_matches("crates.io/crates/")
                        .trim_end_matches(".html")
                        .trim_end_matches(".pdf")
                        .trim_end_matches(".com")
                        .trim_end_matches(".org")
                        .trim_end_matches("index.html");
                    if trimmed != word && trimmed.len() > 2 {
                        kw.mul_weight(0.9);
                        word = trimmed;
                    }

                    let word_lc = &*word.as_ascii_lowercase();
                    if matches!(word_lc, "excluding" | "❌" | "👎" | "except" | "excludes" | "unlike" | "avoids") {
                        rest_of_phrase_weight *= 0.5;
                        fragment_weight *= 0.2;
                    } else if matches!(word_lc, "not" | "without" | "doesn't" | "opposite" | "rather" | "don't" | "won't" | "cant" | "isn't" | "wasn't" | "instead" | "never" | "than" | "can't" | "cannot") {
                        rest_of_phrase_weight *= 0.9;
                        fragment_weight *= 0.8;
                    }

                    kw.mul_weight(rest_of_phrase_weight * fragment_weight);

                    word.split(['/', '\\', '<', '>', '、', '。', '，', '《','（','）']).map(move|word| (word, kw.clone()))
                })
                .flat_map(move |(word, mut kw)| {
                    if word.len() < 25 && !word.contains("::") && !word.contains('.') && word.is_ascii() {
                        Either::Left([(word, kw)].into_iter())
                    } else {
                        kw.mul_weight(0.98);
                        if word.starts_with("std::") {
                            kw.visible = false;
                            kw.mul_weight(0.3);
                        }
                        // too long for a keyword
                        Either::Right(
                            // don't include '-', because it breaks e-mail etc.
                            word.split([':', '&', '#', '*', '@', '\''])
                                .flat_map(|word| {
                                    let mut num_chars = 0;
                                    word.split(move |ch| {
                                        let is_hiragana = ch >= '\u{3040}' && ch <= '\u{309F}';
                                        if is_hiragana || (num_chars >= 3 && matches!(ch, '的' | '了')) {
                                            num_chars = 0;
                                            return true;
                                        }
                                        num_chars += if ch > '\u{1F100}' { 11 } else if ch > '\u{ff}' { 4 } else { 1 };
                                        if ch == '\u{200C}' { num_chars /= 2; }
                                        let brk = num_chars > 32 ||
                                            (num_chars > 16 && ch == '_') ||
                                            (num_chars > 20 && ch == '.') ||
                                            matches!(ch, '呢' | '\u{FE0E}' | '\u{FE0F}') ||
                                            ((ch > '~' || num_chars > 8) && deunicode::deunicode_char(ch).and_then(|c| c.as_bytes().first()).is_some_and(u8::is_ascii_punctuation));
                                        if brk {
                                            num_chars = 0;
                                        } else {
                                            num_chars += 1;
                                        }
                                        brk
                                    })
                                })
                                .map(|word| word.trim_matches(['-', '一']))
                                .filter(|w| !w.is_empty())
                                .map(move |w| (w, kw.clone())))
                    }
                })
                .map(|(word, mut kw)| {
                    let word = word.trim_matches(|c: char| c.is_ascii_punctuation() || c == '®' || c.is_control() || c.is_whitespace())
                        .trim_end_matches("'s").trim_end_matches("'d").trim_end_matches("'ll").trim_end_matches("'re");
                    if !word.starts_with(|c: char| c.is_ascii_alphabetic()) { kw.mul_weight(0.8) }
                    (word, kw)
                })
                .filter(|&(word, _)| {
                    (word.len() > 4 || word.chars().count() > 1) && !word.starts_with("std::")
                })
                .map(|(mut word, kw)| {
                    let tmp: String;
                    if !word.is_ascii() {
                        tmp = word.nfkc().collect();
                        word = &tmp;
                    }


                    #[cfg(debug_assertions)]
                    let word = &normalize_keyword(word);

                    debug_assert!(!word.starts_with('-'));
                    debug_assert!(!word.ends_with('-'));

                    (normalize_keyword(word), kw)
                })
                .filter(|(word, _)| !word.is_empty()) // normalize may fail for strings without letters
                .collect::<Vec<_>>()
            })
        })
        .collect()
}

impl KeywordsExtractor<'_> {
    fn filter_stopwords(&self, set: &mut Vec<(SmolStr, Weight)>) {
        const REVERSERS: [&str; 7] = ["of", "of", "at", "about", "for", "for", "with"];
        const NO_REV: [&str; 14] = ["binding", "platform", "runtime", "tool", "command", "trait", "struct", "type", "cli", "framework", "macro", "build", "algorithm", "grammar"];
        const JOINERS: [&str; 7] = ["and", "on", "in", "on", "in", "n", "as"];

        // this is removing stopwords too early
        let mut prev_word = None;
        let mut prev_word_keep = false;
        set.retain_mut(move |(word, kw)| {
            let word_no_the = word.strip_suffix("-the").unwrap_or(word);

            let keep = (kw.sources.contains(Sources::KEYWORDS) && !kw.sources.contains(Sources::DERIVED)) ||
                (!KEYWORD_STOPWORDS.contains(&word_no_the) || REVERSERS.contains(&word_no_the)|| JOINERS.contains(&word_no_the)); // we'll need "of" to flip compounds

            if let Some(prev_word) = prev_word.replace(word.clone()) && (!keep || !prev_word_keep) {
                let pair = smol_fmt!("{prev_word}-{word_no_the}");
                let interesting = self.specifics.get_relations(&pair).is_some() || self.specifics.get_combined(&pair).is_some();
                if interesting && !KEYWORD_STOPWORDS.contains(&*pair) && self.specifics.is_bland(&*pair).is_none() {
                    log::debug!("fudge-keeping {pair}");
                    if !prev_word_keep {
                        *word = pair;
                    }
                    return true;
                }
            }
            prev_word_keep = keep;
            keep
        });

        if set.len() > 2 {
            for i in 1..set.len()-1 {
                let mut next_word_substitute = None;
                if let Ok([curr, next1, next2]) = set.get_disjoint_mut([i, i+1, i+2]) && (REVERSERS.contains(&&*curr.0) || JOINERS.contains(&&*curr.0)) {
                    let pair = smol_fmt!("{}-{}", next1.0, next2.0);
                    let interesting = self.specifics.get_relations(&pair).is_some() || KEYWORD_STOPWORDS.contains(&*next1.0);
                    let compound_word = interesting &&
                        self.specifics.get_splits(&pair).is_none() &&
                        !KEYWORD_STOPWORDS.contains(&*pair);
                    if compound_word {
                        let mut next_kw = next1.1.clone();
                        next_kw.sources |= Sources::DERIVED;
                        next_kw.combine_weight(&next2.1);
                        next_word_substitute = Some((pair, next_kw));
                    }
                }

                let Ok([prev, curr, next]) = set.get_disjoint_mut([i-1, i, i+1]) else {
                    continue;
                };
                let next = if let Some(n) = &next_word_substitute { n } else { next };

                if JOINERS.contains(&&*prev.0) || JOINERS.contains(&&*next.0) || REVERSERS.contains(&&*prev.0) || REVERSERS.contains(&&*next.0) {
                    continue;
                }
                else if REVERSERS.contains(&curr.0.trim_end_matches("-the")) {
                    // keep the words joined
                    log::debug!("combined R {}+{}+{}", prev.0, curr.0, next.0);
                    let new = smol_fmt!("{}-{}-{}", self.tag_synonyms.normalize(&prev.0, 5).0, curr.0, self.tag_synonyms.normalize(&next.0, 5).0);
                    if self.specifics.is_bland(&new).is_some() {
                        continue;
                    }
                    curr.0 = new;

                    curr.1.sources |= Sources::DERIVED;
                    curr.1.combine_weight(&prev.1);
                    curr.1.combine_weight(&next.1);
                    // this isn't the preferred form of keywords, it's here only to fix some bad cases
                    curr.1.mul_weight(0.5);
                    if NO_REV.contains(&curr.0.trim_end_matches('s')) {
                        curr.1.mul_weight(0.15);
                    }
                    set.swap(i-1, i); // keep the two words adjacent after the combined one

                    // swap the order to change "build of dep" to "dep-build", or "info about lib" to "lib-info"
                    set.swap(i+1, i);
                }
                else if JOINERS.contains(&curr.0.trim_end_matches("-the")) {
                    // web-and-native shouldn't be web-native
                    log::debug!("combined J {}+{}+{}", prev.0, curr.0, next.0);
                    let new = smol_fmt!("{}-{}-{}", self.tag_synonyms.normalize(&prev.0, 5).0, curr.0, self.tag_synonyms.normalize(&next.0, 5).0);
                    if self.specifics.is_bland(&new).is_some() {
                        continue;
                    }
                    curr.0 = new;

                    curr.1.sources |= Sources::DERIVED;
                    curr.1.combine_weight(&prev.1);
                    curr.1.combine_weight(&next.1);
                    curr.1.mul_weight(0.33);
                    set.swap(i-1, i); // still keep the two words adjacent
                }
            }
        }
    }

    #[must_use]
    #[inline(never)]
    fn combined_keywords(&self, mut all_words: Vec<Vec<(SmolStr, Weight)>>, mut keywords_out: KeywordBag) -> KeywordBag {
        for set in &mut all_words {
            self.filter_stopwords(set);
        }

        let keyword_stopwords = &*KEYWORD_STOPWORDS;
        for (word, kw) in all_words.iter_mut().flatten() {
            debug_assert!(!word.starts_with('-'));
            debug_assert!(!word.ends_with('-'));
            for _ in word.split('-').filter(move |&w| keyword_stopwords.contains(w)) {
                kw.mul_weight(0.8); // mutate in place for three_word_compounds
            }
            let (norm, norm_w) = self.tag_synonyms.normalize(word, 4);
            if norm == word {
                keywords_out.add_same(norm, kw);
            } else {
                debug_assert!(norm_w >= 0.75);

                // three_word_compounds doesn't want synonyms
                if let Some(orig_kw) = keywords_out.keywords.get_mut(word) {
                    orig_kw.mul_weight(0.2 + 0.8 * (1. - norm_w));
                }
                keywords_out.add_derived(norm, kw.clone());
            }
        }

        self.three_word_compounds(&all_words, &mut keywords_out);

        self.demote_stems_of_compounds(&mut keywords_out);

        // First pass of stopwords
        // (stopwords are not removed entirely yet, because they can be used in compound-keywords)
        let cond_stopwords = &*COND_STOPWORDS;
        let to_kill = keywords_out.keywords.iter_mut().flat_map(move |(k, kw)| {
            let Some(words) = cond_stopwords.get(k.as_str()).copied() else {
                return &[][..];
            };
            let Some(words) = words else {
                kw.add_weight(0.5);
                kw.mul_weight(2.); // no list means all words, so demote all others by promoting this one (scores are relative)
                return &[];
            };
            words
        }).copied().collect::<Vec<_>>();
        for word in to_kill {
            if let Some(kw) = keywords_out.keywords.get_mut(word) {
                kw.mul_weight(0.75);
            }
        }

        // Add synonyms
        let mut syn = Vec::new();
        keywords_out.keywords.iter().for_each(|(w, kw)| {
            if let Some((s, w2)) = self.tag_synonyms.get(w) {
                let mut kw = kw.clone();
                kw.mul_weight(w2);
                kw.sources |= Sources::DERIVED;
                syn.push((s, kw.clone()));
                if let Some((s, w3)) = self.tag_synonyms.get(w) {
                    kw.mul_weight(w3);
                    syn.push((s, kw));
                }
            }
        });

        for (word, kw) in syn {
            keywords_out.add_derived(word, kw);
        }

        log::trace!("auto_keywords before {keywords_out:?}");

        self.fuzzy_three_word_compounds(all_words, &mut keywords_out);

        // Now real stopwords
        for (w, kw) in &mut keywords_out.keywords {
            let real_keyword = !kw.sources.contains(Sources::DERIVED) && kw.sources.contains(Sources::KEYWORDS);
            if !real_keyword && keyword_stopwords.contains(&**w) {
                kw.visible = false;
                kw.mul_weight(0.1);
            }

            // these look redundant
            if categories::CATEGORIES.root.contains_key(&**w) {
                kw.mul_weight(0.6);
            }
        }

        keywords_out
    }

    fn fuzzy_three_word_compounds(&self, all_words: Vec<Vec<(SmolStr, Weight)>>, keywords_out: &mut KeywordBag) {
        let keyword_stopwords = &*KEYWORD_STOPWORDS;

        // Make compound-word keywords
        for set in all_words {
            let set = set.iter()
                .flat_map(|(word, kw)| {
                    // if it's already a compount word, it makes keywords that are too long
                    let splits = word.as_bytes().iter().filter(|&&b| b == b'-').count();
                    if word.len() < 20 && (word.len() < 15 || splits <= 1) {
                        Either::Right([(word.as_str(), kw.clone())].into_iter())
                    } else {
                        Either::Left(word.split('-').filter(|p| !p.is_empty())
                            .map(move |part| {
                                let mut kw2 = kw.clone();
                                kw2.mul_weight(0.9);
                                (part, kw2)
                            }))
                    }
                })
                // push extra to flush loop using prev word
                .chain([("", Weight::new(0.0, false, Sources::empty()))]);
            let mut prev_prev_word: Option<(_, Weight)> = None;
            let mut prev_word: Option<(_, Weight)> = None;
            // lower weight on compound keywords with a stopword skipped
            // because they may make less sense without a word
            let mut had_a_stopword = false;
            for (w_orig, mut kw) in set {
                let (w, norm_w) = self.tag_synonyms.normalize(w_orig, 4);

                if let Some(kw2) = keywords_out.get(w_orig) {
                    if kw2.combined_score() > kw.combined_score() {
                        kw = kw2;
                    }
                    if w_orig != w {
                        if let Some(kw3) = keywords_out.get(w) {
                            if kw3.combined_score() > kw.combined_score() {
                                kw = kw3;
                            }
                        } else {
                            kw.mul_weight(norm_w);
                        }
                    }
                }

                if let Some(((prev_prev, mut prev_prev_w), (mut prev, mut prev_w))) = prev_prev_word.take().zip(prev_word.clone()) {
                    // Don't make silly "word-word" keywords
                    if w == prev {
                        continue;
                    }
                    // word-foo-word is also weird (but don't skip because it will be gone in the next iteration)
                    if w == prev_prev || prev == prev_prev || keyword_stopwords.contains(prev_prev) {
                        had_a_stopword = true;
                        prev_prev_w.visible = false;
                        prev_prev_w.mul_weight(0.1);
                    }

                    // fudge to skip middle word that is a stopword
                    let prev_stopword = !prev_w.sources.contains(Sources::KEYWORDS) && keyword_stopwords.contains(prev);
                    if prev_stopword {
                        if keyword_stopwords.contains(w) {
                            had_a_stopword = true;
                            continue;
                        }
                        prev = w;
                        prev_w = kw.clone();
                    }

                    let s_orig = smol_fmt!("{prev_prev}-{prev}-{w}");
                    let long_words = if let Some((synonym, similarity)) = self.tag_synonyms.get(&s_orig) {
                        let similarity = similarity.powi(2); // force it to pick one or the other
                        [Some((synonym.into(), similarity)), Some((s_orig, 1. - similarity))]
                    } else {
                        [Some((s_orig, 1.)), None]
                    };
                    let recognized_long = long_words[1].is_some();
                    let mut added_long = false;
                    let mut added_as_visible = false;
                    for (s, synonym_weight) in long_words.into_iter().flatten() {
                        let pop = self.all_keywords.get(&*s).copied().unwrap_or(0);
                        if !prev_stopword && pop > 0 && !w.is_empty() && !keyword_stopwords.contains(&*s) {
                            added_long = true;

                            let vis = pop > 5 && kw.visible && prev_w.visible && prev_prev_w.visible;
                            if vis {
                                added_as_visible = true;
                            }
                            let w3 = if had_a_stopword { 1.01 } else { 1.2 } * synonym_weight *
                                (kw.weight() * prev_w.weight() * prev_prev_w.weight()).cbrt(); // geomean
                            let kw3 = Weight::new(w3, vis, (prev_prev_w.sources & prev_w.sources & kw.sources) | Sources::DERIVED);
                            keywords_out.add_derived(s, kw3);
                        }
                    }
                    if !added_long { // if there's "windows-operating-system", don't add "windows-operating"
                        let s = smol_fmt!("{prev_prev}-{prev}");
                        let pairs = if let Some((synonym, similarity)) = self.tag_synonyms.get(&s) {
                            let similarity = similarity.powi(2);
                            [Some((synonym.into(), similarity)), Some((s, 1. - similarity))]
                        } else {
                            [Some((s, 1.)), None]
                        };
                        for (s, synonym_weight) in pairs.into_iter().flatten() {
                            let pop = self.all_keywords.get(&*s).copied().unwrap_or(0);

                            // add bland non-stopwords just to avoid having bland keywords
                            let add_it = pop > 0 ||
                                (self.specifics.is_bland(&s).is_none() &&
                                 !keyword_stopwords.contains(prev_prev) && self.specifics.is_bland(prev_prev).is_some() &&
                                 !keyword_stopwords.contains(prev) && self.specifics.is_bland(prev).is_some());

                            if add_it && !keyword_stopwords.contains(&*s) {
                                let vis = !recognized_long && pop > 10 && prev_w.visible && prev_prev_w.visible;
                                if vis {
                                    added_as_visible = true;
                                }
                                let kw2 = if had_a_stopword || pop == 0 { 0.97 } else { 1.04 } * synonym_weight *
                                    (prev_prev_w.weight() * prev_w.weight()).sqrt(); // geomean
                                let kw2 = Weight::new(kw2 * 0.5, vis, (prev_w.sources & prev_prev_w.sources) | Sources::DERIVED);
                                keywords_out.add_derived(s, kw2);
                            }
                        }
                    }
                    if added_as_visible {
                        // if this keyword is visible, downgrade the next one to avoid overlapping
                        kw.mul_weight(if added_long { 0.7 } else { 0.9 });
                    }
                }

                had_a_stopword = false;

                if matches!(w, "or" | "nor" | "not" | "non") {
                    // "hot or cold" makes nonsense "hot-cold" keywords.
                    prev_word = None;
                }
                prev_prev_word = prev_word.replace((w, kw));
            }
        }
    }

    fn demote_stems_of_compounds(&self, keywords_out: &mut KeywordBag) {
        let good_compound_keywords = keywords_out.keywords.iter_mut().filter_map(|(word, kw)| {
            if !word.contains('-') {
                return None;
            }
            let (word, _) = self.all_keywords.get_key_value(word.as_str())?;
            kw.mul_weight(1.1);
            Some(word.as_str()) // borrow from all_keywords instead of keywords_out
        }).collect_vec();

        // if it has `command-line-utilities`, then kill `command-line`
        let mut seen = HashSet::default();
        for word in good_compound_keywords {
            let mut next_split = word;
            let mut found_weights = 0.;
            let mut last_suffix = None;
            std::iter::from_fn(move || {
                match next_split.rsplit_once('-') {
                    Some((stem, suffix)) => {
                        last_suffix = Some(suffix);
                        next_split = stem;
                        Some(stem)
                    },
                    None => last_suffix.take(), // for two-word keywords, demote both sides
                }
            }).for_each(|redundant_stem| {
                if let Some(kw) = keywords_out.keywords.get_mut(redundant_stem)
                    && seen.insert(redundant_stem) {
                        found_weights += kw.weight() * 0.25;
                        kw.mul_weight(0.5);
                    }
            });

            if found_weights > 0. {
                keywords_out.keywords.get_mut(word).unwrap().add_weight(found_weights);
            }
        }
    }

    fn three_word_compounds(&self, all_words: &[Vec<(SmolStr, Weight)>], keywords_out: &mut KeywordBag) {
        let stopwords = &*KEYWORD_STOPWORDS;
        let mut compound_trie = HashMap::default();
        for phrase in all_words {
            let fragments = phrase.iter().flat_map(|(word, kw)| {
                debug_assert!(!word.is_empty(), "{phrase:#?}");
                self.tag_synonyms.normalize(word, 5).0.split('-')
                    .filter(|word| !word.is_empty())
                    .filter(|word| !["a", "an", "the"].contains(word))
                    .with_position().map(move |(pos, w)| (w, (pos, kw)))
            });
            for ((a, aw), (b, bw), (c, cw)) in fragments.tuple_windows() {
                if a == b || b == c || a == c || stopwords.contains(a) || stopwords.contains(c) {
                    continue;
                }
                if cw.0 == Position::First || aw.0 == Position::Last {
                    continue;
                }
                let mut kw = aw.1.clone();
                kw.combine_weight(bw.1);
                kw.combine_weight(cw.1);

                compound_trie.entry(a)
                    .or_insert_with(HashMap::default)
                    .entry(b)
                    .or_insert_with(HashMap::default)
                    .entry(c)
                    .and_modify(|old: &mut (Weight, Saturating<u8>)| {
                        old.0.combine_weight(&kw);
                        old.1 += 1;
                    })
                    .or_insert((kw, Saturating(0u8)));
            }
        }

        let top_k = compound_trie.into_iter().flat_map(|(a, bs)| {
            bs.into_iter().flat_map(move |(b, cs)| {
                cs.into_iter().filter(|&(_, (_, cnt))| cnt.0 > 1).map(move |(c, (mut kw, mut cnt))| {
                    if self.specifics.is_bland(a).is_some() != self.specifics.is_bland(c).is_some() {
                        cnt += 1;
                    }
                    if cnt.0 < 5 {
                        kw.mul_weight((5. + f32::from(cnt.0)) / 10.);
                    }
                    if stopwords.contains(b) {
                        kw.mul_weight(0.8);
                    }
                    if stopwords.contains(a) {
                        kw.mul_weight(0.5);
                    }
                    if stopwords.contains(c) {
                        kw.mul_weight(0.3);
                    }
                    (kw.combined_score(), kw, a, b, c)
                })
            })
        }).k_largest_relaxed_by(15, |a, b| a.0.fcmp(b.0));

        for (i, (_, mut kw, a, b, c)) in top_k.into_iter().enumerate() {
            let mut new_keyword = smol_fmt!("{a}-{b}-{c}");
            // picks dates and IPs
            if !new_keyword.as_bytes().iter().any(|&b| b.is_ascii_alphabetic()) {
                continue;
            }
            if self.specifics.is_bland(&new_keyword).is_some() {
                continue;
            }
            if self.specifics.get_splits(&new_keyword).is_some() {
                kw.mul_weight(0.1);
            }
            if let Some((norm, w)) = self.tag_synonyms.get(&new_keyword) {
                kw.mul_weight(w);
                new_keyword = norm.into();
            } else if new_keyword.len() <= 8 {
                kw.mul_weight(0.5);
            }

            // discover abbreviations?
            let abbrev: SmolStr = new_keyword.split('-').filter_map(|word| word.chars().next()).collect();
            if let Some(abbr_w) = keywords_out.keywords.get_mut(&abbrev) {
                abbr_w.add_weight(kw.weight() * 0.1);
                kw.add_weight(abbr_w.weight() * 0.5);
                debug!("abbrev: {} == {new_keyword} {:0.2}", abbrev.to_ascii_uppercase(), abbr_w.combined_score());
            }

            let pop = self.all_keywords.get(&new_keyword).copied().unwrap_or(0) as usize;
            debug!("found 3-keyword: {new_keyword} {:0.2} pop={pop}", kw.combined_score());
            let nth = (10 + i) as f32 / 20.;

            kw.mul_weight(nth / 10.);
            kw.mul_weight(nth);
            if pop < 5 {
                kw.mul_weight(0.25);
            }

            keywords_out.add_derived(new_keyword, kw);
        }
    }
}

fn chop3words(s: &str) -> &str {
    let mut words = 0;
    for (pos, ch) in s.char_indices() {
        if ch == ' ' || ch == '-' {
            words += 1;
            if words >= 2 {
                return &s[0..pos];
            }
        }
    }
    s
}

fn popular_keyword_weight(word: &str, mut pop: u32) -> f32 {
    let compounds = word.split('-').count().min(3);
    pop = (1 + compounds as u32).pow(2).min(18) * pop / 4;

    if pop < 15 {
        (10 + pop) as f32 / 25.
    } else if pop > 1000 {
        2000_f32.sqrt() / ((1000 + pop) as f32).sqrt()
    } else {
        1.
    }
}

use bitflags::bitflags;

bitflags! {
    #[derive(Debug, Clone, Copy)]
    pub struct Sources: u8 {
        /// Cargo.toml
        const KEYWORDS = 1 << 0;
        const DESCRIPTION = 1 << 1;
        const README = 1 << 2;
        /// From source code
        const IDENTS = 1 << 3;
        const DOCS = 1 << 4;
        /// GitHub topics
        const REPO_META = 1 << 5;
        const GUESS = 1 << 6;
        /// Combined other keywords
        const DERIVED = 1 << 7;
    }
}

impl Sources {
    #[must_use]
    pub fn visible_source(self) -> bool {
        self.intersects(Self::KEYWORDS | Self::DESCRIPTION | Self::README | Self::DOCS | Self::REPO_META)
    }
}

mod weight {
    use super::Sources;

    #[derive(Debug, Clone)]
    pub struct Weight {
        /// Max relevance
        weight: f32,
        /// Can be displayed on the page (is not an internal marker)
        pub visible: bool,
        /// All places where it has been found
        pub sources: Sources,
    }

    impl Weight {
        #[must_use]
        pub fn new(weight: f32, visible: bool, sources: Sources) -> Self {
            Self {
                weight,
                visible,
                sources,
            }
        }

        #[must_use]
        pub fn is_original_keyword(&self) -> bool {
            self.sources.contains(Sources::KEYWORDS) && !self.sources.contains(Sources::DERIVED)
        }

        #[must_use]
        pub fn weight(&self) -> f32 {
            self.weight
        }

        pub fn set_weight(&mut self, weight: f32) {
            self.weight = weight;
        }

        pub fn mul_weight(&mut self, factor: f32) {
            self.weight *= factor;
        }

        pub fn add_weight(&mut self, factor: f32) {
            self.weight += factor;
        }

        pub fn combine_weight(&mut self, other: &Self) {
            let min_w = self.weight.min(other.weight);
            let max_w = self.weight.max(other.weight);
            self.set_weight(min_w.mul_add(0.3, max_w));
            debug_assert!(self.weight.is_finite(), "{self:#?}");
            debug_assert!(other.weight.is_finite(), "{other:#?}");
        }

        pub fn combine_sources(&mut self, other: &mut Self) {
            self.combine_weight(other);

            if self.sources.contains(Sources::DERIVED) && !other.sources.contains(Sources::DERIVED) && !other.sources.contains(Sources::GUESS) && other.sources.visible_source() {
                self.sources.remove(Sources::DERIVED);
            } else if other.sources.contains(Sources::DERIVED) && !self.sources.contains(Sources::DERIVED) && !self.sources.contains(Sources::GUESS) && self.sources.visible_source() {
                other.sources.remove(Sources::DERIVED);
            }

            self.sources |= other.sources - (Sources::GUESS | Sources::DERIVED);
            if other.visible && !self.visible && self.sources.visible_source() {
                self.visible = true;
            }
        }

        #[must_use]
        pub fn combined_score(&self) -> f32 {
            debug_assert!(self.weight.is_finite(), "{self:#?}");

            const MAX_SCORE: i8 = 16;
            let src_num = (self.sources & !Sources::DERIVED).bits().count_ones() as i8;
            let score = if src_num > 1 { 3 } else { -1 } +
                if src_num > 2 { src_num } else { 0 } +
                if self.sources.contains(Sources::KEYWORDS) { 14 } else { -1 } +
                if self.sources.contains(Sources::DESCRIPTION) { 9 } else { 0 } +
                if self.sources.contains(Sources::README) { 2 } else { -1 } +
                if self.sources.contains(Sources::IDENTS) { 2 } else { 0 } +
                if self.sources.contains(Sources::DOCS) { 1 } else { 0 } +
                if self.sources.contains(Sources::REPO_META) { 4 } else { 0 } +
                if self.sources.contains(Sources::GUESS) { 1 } else { 0 } +
                if self.sources.contains(Sources::DERIVED) { -1 } else { 0 } +
                // if visible, the guess matches explicit sources, so it's a good guess
                if self.sources.contains(Sources::GUESS) && src_num > 1 && self.visible { 4 } else if src_num > 1 { 2 } else { -1 };

            self.weight * f32::from(1 + score.clamp(0, MAX_SCORE)) / f32::from(1 + MAX_SCORE)
        }
    }
}
pub use weight::*;

struct KeywordBag {
    keywords: HashMap<SmolStr, Weight>,
}

impl KeywordBag {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            keywords: HashMap::default(),
        }
    }

    #[must_use]
    pub(crate) fn get(&self, keyword: &str) -> Option<Weight> {
        self.keywords.get(keyword).cloned()
    }

    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub(crate) fn insert(&mut self, name: impl Into<SmolStr>, mut kw: Weight) {
        self.add_same(name, &mut kw);
    }

    #[cfg_attr(debug_assertions, track_caller)]
    pub(crate) fn add_same(&mut self, name: impl Into<SmolStr>, kw: &mut Weight) {
        let name = name.into();
        debug_assert_eq!(name, normalize_keyword(&name));
        self.keywords.entry(name)
            .and_modify(|k| {
                k.combine_sources(kw);
            })
            .or_insert(kw.clone());
    }

    #[cfg_attr(debug_assertions, track_caller)]
    pub(crate) fn add_derived(&mut self, name: impl Into<SmolStr>, mut kw: Weight) {
        kw.sources |= Sources::DERIVED;
        self.add_same(name, &mut kw);
    }
}

impl fmt::Debug for KeywordBag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = self.keywords.iter().map(|(k, w)| {
            let vis = if w.visible { "" } else { "_" };
            let src = if w.sources.intersects(Sources::KEYWORDS) { "#" }
                else if w.sources.intersects(Sources::DESCRIPTION) { "" }
                else if w.sources.intersects(Sources::README) { ">" }
                else if w.sources.intersects(Sources::REPO_META) { "@" }
                else if w.sources.intersects(Sources::DOCS | Sources::IDENTS) { "&" }
                else if w.sources.intersects(Sources::GUESS) { "?" }
                else { "" };
            let der = if w.sources.contains(Sources::DERIVED) { "+" } else { "" };
            let s = w.combined_score();
            let s = if s > 0.25 && s < 0.9 { (s * 10.).round() / 10. } else { (s * 100.).round() / 100. };
            (format!("{src}{der}{vis}{k}"), s)
        }).collect::<Vec<_>>();
        pick_top_n_unstable_by(&mut list, 50, |a, b| b.1.fcmp(a.1));
        f.debug_map().entries(list).finish()
    }
}

pub struct KeywordsInputs<'a> {
    pub repo_relevance: f32,
    pub manifest: &'a Manifest,
    pub readme_by_section: &'a [(String, String)],
    pub github_description: Option<&'a str>,
    pub github_keywords: Option<&'a [String]>,
    pub bad_categories: &'a [SmolStr],
    pub text_from_source_code: &'a TextFromSourceCode,
    pub parent_crate_name: Option<&'a str>,
}

pub struct KeywordsExtractor<'a> {
    pub all_keywords: &'a HashMap<SmolStr, u32>,
    pub tag_synonyms: &'a Synonyms,
    pub specifics: &'a Specifics,
}

impl KeywordsExtractor<'_> {
    /// Visible and invisible, with weights
    pub fn auto_keywords_for_package(&self, inp: &KeywordsInputs<'_>) -> (Vec<(f32, SmolStr)>, Vec<(f32, SmolStr)>) {
        let package = inp.manifest.package();
        let mut all_phrases = filter_sections_by_relevance(package.name(), inp.readme_by_section);

        let name_trimmed = package.name().trim_start_matches("rust").trim_end_matches("rust")
            .trim_end_matches("-core").trim_end_matches("4rs");
        for k in name_trimmed.split(|c: char| !c.is_ascii_alphanumeric()).filter(|k| k.len() > 2) {
            if k == "internal" || k == "rs" || k == "impl" || k == "shared" {
                continue;
            }
            // there are some janky crate names, which shoudln't imply they're visible keywords
            all_phrases.push((k, Weight::new(0.8, false, Sources::DESCRIPTION)));
            let no_digits = k.trim_matches(|c: char| c.is_ascii_digit());
            if no_digits != k {
                all_phrases.push((no_digits, Weight::new(0.6, false, Sources::DESCRIPTION)));
            }
        }

        let name_spaces = package.name.chars().map(|c| if c != '_' && c != '_' { c } else { ' ' }).collect::<String>();
        all_phrases.push((name_spaces.as_str(), Weight::new(1.0f32, false, Sources::DESCRIPTION)));

        if let Some(desc) = package.description() {
            all_phrases.push((trim_sentence_intro(desc), Weight::new(1.0f32, true, Sources::DESCRIPTION)));
            all_phrases.push((desc, Weight::new(0.1f32, false, Sources::DESCRIPTION)));
        }

        if let Some(s) = inp.github_description {
            all_phrases.push((s, Weight::new(inp.repo_relevance, true, Sources::REPO_META)));
        }

        let mut all_phrases = clean_phrases(all_phrases);

        // add as a phrase to enable combining of adjacent keywords
        all_phrases.push((package.keywords().join(" ").into(), Weight::new(1.0, true, Sources::KEYWORDS)));

        // start collecting actual keywords
        let mut existing_keywords = self.keywords_from_doc_idents(inp.text_from_source_code);

        if let Some(links) = package.links() {
            existing_keywords.insert(normalize_keyword(links), Weight::new(0.9, true, Sources::DESCRIPTION));
            if let Some(lib) = links.strip_prefix("lib").filter(|k| !k.is_empty()) {
                existing_keywords.insert(normalize_keyword(lib), Weight::new(0.89, false, Sources::DESCRIPTION));
            }
        }

        for k in inp.manifest.features.keys() {
            let k = k.trim_start_matches("use_").trim_start_matches("with_");
            if KEYWORD_STOPWORDS.contains(k) || matches!(k, "full" | "rt" | "bin" | "serde1" | "serde" | "rand" | "rng" | "md5" | "macro"
                | "core" | "zeroize" | "default-tls" | "capi" | "trace" | "bench" | "unstable" | "debug" | "std" | "tokio" | "static"
                | "dynamic" | "test" | "log" | "serialize" | "time" | "vendored" | "doc" | "docs" | "alloc" | "arbitrary" | "runtime-benchmarks"
                |"testing" | "native-tls") {
                continue;
            }
            let kw = Weight::new(0.1, false, Sources::IDENTS | Sources::DERIVED);
            existing_keywords.insert(normalize_keyword(k), kw);
        }

        for k in inp.github_keywords.unwrap_or_default() {
            let k = normalize_keyword(k);
            let (k1, weight1) = self.tag_synonyms.normalize(&k, 1);
            let (k2, weight2) = self.tag_synonyms.normalize(&k, 3);
            if k1 != k2 {
                existing_keywords.insert(k2, Weight::new(inp.repo_relevance * weight2, false, Sources::REPO_META | Sources::DERIVED));
            }
            existing_keywords.insert(k1, Weight::new(inp.repo_relevance * weight1, true, Sources::REPO_META));
        }

        for k in inp.bad_categories {
            existing_keywords.insert(normalize_keyword(k), Weight::new(0.99, true, Sources::KEYWORDS));
        }

        if let Some(n) = inp.parent_crate_name {
            let kw = Weight::new(0.95, false, Sources::REPO_META);
            existing_keywords.add_derived(normalize_keyword(n), kw.clone());
            all_phrases.push((n.into(), kw));
        }

        // but also explicitly add them word by word
        let must_keep_keywords: Vec<_> = package.keywords().iter().map(|k| {
            let mut k = normalize_keyword(k);
            let (alt, _) = self.tag_synonyms.normalize(&k, 4);
            if alt != k {
                k = alt.into();
            }
            k
        }).collect();

        for k in &must_keep_keywords {
            existing_keywords.insert(k.as_str(), Weight::new(3., true, Sources::KEYWORDS));
        }

        #[cfg(debug_assertions)]
        all_phrases.sort_by(|a, b| b.1.weight().fcmp(a.1.weight()));

        self.auto_keywords_raw(&all_phrases, existing_keywords.keywords, must_keep_keywords, package.name())
    }

    // visible + invisible
    #[must_use]
    pub fn auto_keywords_raw(&self, all_phrases: &[(Cow<'_, str>, Weight)], existing_keywords: HashMap<SmolStr, Weight>, must_keep_keywords: Vec<SmolStr>, own_name: &str) -> (Vec<(f32, SmolStr)>, Vec<(f32, SmolStr)>) {
        let existing_keywords = KeywordBag { keywords: existing_keywords };

        // if we have very little input text, then keywords will suck, so make them all less certain
        let input_data_amount = all_phrases.iter().map(|(text, kw)| if kw.visible { kw.weight() } else { 0.1 * kw.weight() } * text.len() as f32).sum::<f32>();
        let overall_certainity = 0.4 + ((input_data_amount+1.).sqrt() / 16.).min(0.5);

        #[cfg(debug_assertions)] {
            debug!("guessing auto_keywords {} from {} phrases: dat={input_data_amount:0.2} maxq={overall_certainity:0.2}", own_name, all_phrases.len());
            let mut acc = String::new();
            let mut last_w = all_phrases.get(0).map(|(_, w)| w.weight()).unwrap_or(0.);
            let mut last_sources = all_phrases.get(0).map(|(_, w)| w.sources).unwrap_or(Sources::empty());
            for (text, kw) in all_phrases {
                if last_sources.bits() != kw.sources.bits() || acc.len() > 120 || kw.weight() < last_w - 0.05 {
                    debug!("{last_sources:?} {last_w:0.2}: {acc}");
                    last_w = kw.weight();
                    last_sources = kw.sources;
                    acc.clear();
                }
                acc.push_str(if kw.visible { " . " } else { " _ " });
                acc.push_str(text);
            }
            debug!("{last_sources:?}  {last_w:0.2}: {acc}");
        }

        debug!("existing_keywords `{own_name}`: {existing_keywords:?}");
        let mut keywords = self.combined_keywords(word_segmentation(all_phrases), existing_keywords);

        // TF-IDF etc
        keywords.keywords.iter_mut().for_each(|(w, kw)| {
            let pop = self.all_keywords.get(&**w).copied().unwrap_or(0);
            kw.mul_weight(0.5 + popular_keyword_weight(w, pop));
            if !kw.visible {
                kw.mul_weight(if w.contains('-') { 0.95 } else { 0.8 });
            }
            if !w.chars().any(char::is_alphabetic) {
                kw.mul_weight(0.5);
            }
            debug_assert!(kw.weight().is_finite());
        });

        // not needed?
        // Make sure keywords specified by the package are there
        for k in &must_keep_keywords {
            let k = k.as_str();
            let kw = if let Some(kw) = keywords.keywords.get_mut(k) {
                kw
            } else {
                let (syn, syn_weight) = self.tag_synonyms.normalize(&k, 1);
                if let Some(kw) = keywords.keywords.get_mut(syn) {
                    kw
                } else {
                    warn!("how did it lose a keyword!? #{k}");
                    keywords.insert(k, Weight::new(syn_weight, true, Sources::KEYWORDS));
                    continue;
                }
            };
            if !kw.visible {
                debug!("auto_keywords kw needed vis #{k}");
                kw.visible = true;
            }
            if kw.weight() < 0.8 {
                debug!("auto_keywords kw needed fixing #{k}");
                kw.set_weight(0.8);
            }
        }

        if !keywords.keywords.contains_key("cargo-subcommand") {
            for mentionable in ["cargo", "cargo-toml", "cargo-clean", "cargo-check", "cargo-install", "cargo-build", "cargo-test"] {
                if let Some(kw) = keywords.keywords.get_mut(mentionable) {
                    // if only in readme, this could be just bad readme scrape
                    if (kw.sources & !Sources::DERIVED).bits() == Sources::README.bits() {
                        kw.mul_weight(0.1);
                    }
                }
            }
        }

        // first pass on sorting out the raw keywords, before synonyms
        self.weight_to_more_specific_keywords(&mut keywords, 0.2, false);

        // synonyms once before combining
        self.move_weight_to_synonyms(&mut keywords);

        self.combine_into_more_specific_keywords(&mut keywords);

        self.weight_to_more_specific_keywords(&mut keywords, 0.8, false);

        // synonyms again after combining
        self.move_weight_to_synonyms(&mut keywords);

        // prefer compound words for "bland" keywords like "operation"
        self.demote_bland_keywords(&mut keywords, 0.15, false);

        // moves only towards higher weight, ensuring that it weight doesn't get spread
        // to keywords that will be discarded anyway
        self.weight_to_more_specific_keywords(&mut keywords, 1., true);

        self.split_keywords(&mut keywords);

        self.demote_bland_keywords(&mut keywords, 0.1, false);
        self.demote_bland_keywords(&mut keywords, 0.6, true);

        hide_broken_keywords(&mut keywords);

        debug!("auto_keywords {own_name} after tfidf {keywords:?}");

        let mut all: Vec<_> = keywords.keywords.into_iter()
            .filter(|(_, kw)| kw.weight() > 0.0001) // that's before normalization?
            .collect();

        pick_top_n_unstable_by(&mut all, 125, |a, b| b.1.combined_score().fcmp(a.1.combined_score()));

        // hide long tail of chaff
        for (word, kw) in all.iter_mut().skip(4) {
            if kw.visible && !kw.sources.contains(Sources::KEYWORDS) && !self.all_keywords.contains_key(word) {
                kw.visible = false;
            }
        }

        // Make at least 4 visible keywords
        let too_few_visible = all.iter().filter(|(_, kw)| kw.visible).take(4).count() < 4;
        if too_few_visible {
            let mut dupes = HashSet::default();
            all.iter_mut()
                .filter(move |(k, kw)| {
                    let novel = dupes.insert(SmolStr::from(self.tag_synonyms.normalize(k, 1).0));
                    kw.visible || (novel && kw.sources.visible_source() && !kw.sources.contains(Sources::DERIVED))
                })
                .take(3)
                .for_each(|(w, kw)| {
                    debug!("Added '{w}' {kw:?} fallback to visible keywords");
                    kw.visible = true;
                });
        }

        let num_original_visible_keywords = self.mark_dupes_invisible(own_name, &mut all);

        // Original keywords were good enough to keep
        if num_original_visible_keywords > 0 {
            let allowable_words: HashSet<_> = must_keep_keywords.iter().flat_map(|w| w.split('-')).collect();
            debug!("kept {num_original_visible_keywords} keywords");
            for (word, kw) in all.iter_mut().skip(4usize.saturating_sub(num_original_visible_keywords)) {
                if kw.is_original_keyword() {
                    continue;
                }
                // try to salvage improved keywords?
                if word.contains('-') && word.split('-').all(|w| allowable_words.contains(w)) && self.specifics.is_bland(word).is_none() {
                    continue;
                }
                kw.visible = false;
            }
        }

        // the highest score can be far above others, so prefer to saturate than drop others
        let first = all.first().map_or(1., |(_, kw)| kw.combined_score());
        let others = all.get(1).map_or(f32::INFINITY, |(_, kw)| kw.combined_score() * 1.1)
            .min(all.get(2).map_or(f32::INFINITY, |(_, kw)| kw.combined_score() * 1.25));
        let norm = others.max(first.sqrt() / 4.).min(first);

        let mut out_visible = Vec::with_capacity(all.len().min(32));
        let mut out_invisible = Vec::with_capacity(all.len().min(32));
        let mut redundant = HashSet::default();
        all.into_iter().for_each(|(word, kw)| {
            let score = (kw.combined_score() * overall_certainity * (1. / norm)).min(1.);
            let mut vis = kw.visible;
            if vis && out_visible.len() >= 10 { vis = false; }
            if vis && out_visible.len() >= 3 && redundant.contains(word.as_str()) { vis = false; }
            if vis && out_visible.len() >= 5 && self.specifics.is_bland(word.as_str()).is_some() { vis = false; }
            if !vis && out_invisible.len() >= 32 { return; }

            let keep = score > 0.01 && (score > 0.05 || (vis && out_visible.len() < 3) || (!vis && out_invisible.len() < 5));
            if keep {
                if vis {
                    // if there's 'api-client' keyword, don't show 'api' and 'client'
                    if let Some((_, iter)) = self.specifics.get_combined(&word) {
                        redundant.extend(iter.filter_map(|w| word.contains(w.with.trim_end_matches('s')).then_some(w.with)));
                    }
                }
                if vis { &mut out_visible } else { &mut out_invisible }.push((score, word));
            }
        });

        debug!("auto_keywords fin {} ({}vis/{num_original_visible_keywords}orig) {out_visible:?} + {out_invisible:?}", own_name, out_visible.len());
        (out_visible, out_invisible)
    }

    fn mark_dupes_invisible(&self, own_name: &str, all: &mut [(SmolStr, Weight)]) -> usize {
        let trimmed_own_name = crate_name_trim_common_suffixes(own_name);
        let mut dupes = HashSet::default();
        dupes.insert(Cow::Borrowed("for"));
        dupes.insert(Cow::Borrowed("of"));
        dupes.insert(Cow::Borrowed("in"));

        // sorted by weight, so more important always wins
        let mut prev_word = None;
        let mut num_original_visible_keywords = 0;
        all.iter_mut().for_each(|(name, kw)| {
            let name = &**name;

            if crate_name_fuzzy_eq(crate_name_trim_common_suffixes(name), trimmed_own_name) {
                kw.mul_weight(0.9);
                kw.visible = false;
            }

            if !kw.visible { return; }

            // use orig keywords to remove other dupes,
            // but don't let auto-keywords dupes remove orig keywords
            if !kw.is_original_keyword() {
                if dupes.contains(name) {
                    kw.visible = false;
                }

                if let Some((replaced, _)) = self.tag_synonyms.get(name) && dupes.contains(replaced) {
                    kw.visible = false;
                }
            }

            if !kw.visible { return; }

            dupes.insert(Cow::Borrowed(name));

            // don't have "data-structures, data, structures"
            let mut rest = name;
            while let Some((part1, part2)) = rest.rsplit_once('-') {
                dupes.extend([Cow::Borrowed(part1), Cow::Borrowed(part2)]);
                dupes.insert(format!("{part2}-for-{part1}").into());
                rest = part1;
            }
            let mut rest = name;
            while let Some((part1, part2)) = rest.split_once('-') {
                dupes.extend([Cow::Borrowed(part1), Cow::Borrowed(part2)]);
                dupes.insert(format!("{part2}-of-{part1}").into());
                rest = part1;
            }

            // don't have "data, structures, data-structures"
            if let Some(prev) = prev_word.replace(name) {
                if self.specifics.is_bland(name).is_none() && self.specifics.is_bland(prev).is_none() {
                    dupes.insert(format!("{prev}-{name}").into());
                    dupes.insert(format!("{name}-for-{prev}").into());
                    dupes.insert(format!("{name}-of-{prev}").into());
                }
            }

            // derived will be the same keywords but joined
            if kw.is_original_keyword() {
                num_original_visible_keywords += 1;
            }
        });
        num_original_visible_keywords
    }

    fn demote_bland_keywords(&self, keywords: &mut KeywordBag, strength: f32, to_larger_only: bool) {
        let mut bland_targets = HashMap::default();
        for (dest_word, dest_kw) in keywords.keywords.iter_mut() {
            let dest_word = dest_word.as_str();
            // treat it like a stopword
            if self.specifics.is_bland(dest_word).is_some() {
                let remove = 0.1 * strength;
                dest_kw.mul_weight(1.0 - remove);
                continue;
            }
            if !dest_word.contains('-') || self.specifics.get_splits(dest_word).is_some() {
                continue;
            }
            for part in dest_word.split('-') {
                let Some(bland) = self.specifics.is_bland(part) else {
                    continue;
                };
                bland_targets.entry(bland.keyword()).or_insert_with(|| (bland, Vec::new())).1.push((SmolStr::from(dest_word), dest_kw.clone()));
            }
        }

        let mut to_apply = MergeQueue {
            to_apply: HashMap::default(),
            strength,
            to_larger_only,
            #[cfg(debug_assertions)]
            debug_log: Vec::new(),
        };

        for (action, targets) in bland_targets.values() {
            if let Some(src_kw) = keywords.keywords.get_mut(action.keyword()) {
                for (dest_word, dest_kw) in targets {
                    to_apply.add_to_merge_queue(&dest_word, dest_kw.visible, dest_kw.combined_score(), *action, src_kw);
                }
            }
        }
        to_apply.apply_merge_queue(keywords);

        #[cfg(debug_assertions)]
        to_apply.debug_dump();
    }

    fn move_weight_to_synonyms(&self, keywords: &mut KeywordBag) {
        // Swap normalized synonyms to have higher score than irregular keywords
        let mut synonyms_found = HashMap::<_, (_, Weight)>::default();
        keywords.keywords.iter_mut().for_each(|(orig_keyword, orig_kw)| {
            debug_assert!(orig_kw.weight().is_finite());

            let s = if !orig_keyword.is_ascii() {
                // pokémon -> pokemon
                let ascii_ver = normalize_keyword(&deunicode::deunicode(orig_keyword));
                self.tag_synonyms.get(&ascii_ver).map(|(word, weight)| (word, weight * 0.5))
                    .or_else(|| {
                        // too-short words can match any random stuff
                        (ascii_ver.len() > 3).then_some((self.all_keywords.get_key_value(&ascii_ver)?.0.as_str(), 0.5))
                    })
            } else {
                self.tag_synonyms.get(orig_keyword)
            };

            let Some((preferred_word, synonym_weight)) = s else {
                return;
            };

            let to_give = orig_kw.weight() * (0.5 + 0.5 * (1. - synonym_weight));
            synonyms_found.entry(preferred_word)
                .and_modify(|(sum, kw): &mut (_, _)| {
                    *sum += to_give;
                    kw.sources |= orig_kw.sources;
                    kw.visible |= orig_kw.visible;
                })
                .or_insert((to_give, orig_kw.clone()));
            debug!("Synonym {orig_keyword} {:?} => {preferred_word} + {to_give:0.2}", orig_kw.weight());
            orig_kw.add_weight(-to_give);
        });
        for (preferred_word, (sum, mut kw)) in synonyms_found {
            if let Some(preferred) = keywords.keywords.get_mut(preferred_word) {
                debug!("  synonym {preferred_word} += {sum:0.2}");
                preferred.add_weight(sum);
                preferred.sources |= kw.sources - Sources::DERIVED;
                preferred.visible |= kw.visible;
            } else {
                debug!("  synonym {preferred_word} == {sum:0.2}");
                kw.set_weight(sum);
                keywords.add_derived(preferred_word, kw);
            }
        }
    }

    fn combine_into_more_specific_keywords(&self, keywords: &mut KeywordBag) {
        // Merge well-known keyword pairs
        let to_combine = keywords.keywords.keys().filter_map(|k| self.specifics.get_combined(k)).collect_vec();
        for (first, second) in to_combine {
            let first_kw = keywords.keywords.get(first).cloned().unwrap();
            for action in second {
                let with = action.with;
                if !action.matches(|u| keywords.keywords.contains_key(u)) {
                    continue;
                }
                if let Some(second_kw) = keywords.keywords.get(with).cloned() {
                    let unified_sources = Sources::DERIVED |
                        (first_kw.sources & second_kw.sources) |
                        (first_kw.sources & Sources::GUESS) |
                        (second_kw.sources & Sources::GUESS);
                    let both_visible = first_kw.visible && second_kw.visible;
                    let same_source = first_kw.sources.intersection(second_kw.sources).intersects(Sources::KEYWORDS | Sources::DESCRIPTION | Sources::README | Sources::DOCS | Sources::IDENTS);
                    let combined_visible = unified_sources.intersects(Sources::KEYWORDS | Sources::DESCRIPTION) && both_visible;
                    let mut combined = Weight::new(
                        (first_kw.weight() * second_kw.weight())
                            * if combined_visible { 1.1 } else if both_visible { 0.9 } else { 0.2 }
                            * if same_source { 1.03 } else { 0.8 },
                        combined_visible,
                        unified_sources,
                    );
                    let mut new_k = smol_fmt!("{first}-{with}");
                    debug!("combined{} {first}+{with} {:0.2} vis={both_visible:?}/{combined_visible:?}", if keywords.keywords.contains_key(&new_k) { "++" } else { " new" }, combined.combined_score());
                    let found = if let Some(old) = keywords.keywords.get_mut(&new_k) {
                        if old.sources.visible_source() {
                            combined.set_weight(combined.weight().sqrt()); // geomean
                        }
                        // agrees with the primary source
                        if !old.sources.intersects(Sources::DERIVED) {
                            combined.add_weight(0.1);
                        } else if !same_source {
                            combined.mul_weight(0.95);
                        }
                        old.combine_sources(&mut combined);
                        true
                    } else {
                        combined.mul_weight(0.8);
                        if let Some((synonym, synonym_weight)) = self.tag_synonyms.get(&new_k)
                            && synonym_weight > 0.5 {
                                new_k = synonym.into();
                            }
                        keywords.keywords.insert(new_k, combined);
                        false
                    };

                    if found {
                        for (word, weight, vis) in [(first, 0.97, first_kw.visible), (with, 0.95, second_kw.visible)] {
                            if (!vis || (first_kw.visible == second_kw.visible))
                                && let Some(kw) = keywords.keywords.get_mut(word).filter(|kw| !kw.is_original_keyword()) {
                                kw.mul_weight(weight);
                            }
                        }
                    }
                }
            }
        }
    }

    fn split_keywords(&self, keywords: &mut KeywordBag) {
        let to_apply = keywords.keywords.iter().filter_map(|(k, kw)| {
            // don't split original keywords
            if !kw.sources.contains(Sources::DERIVED) {
                return None;
            }
            let mut cloned = kw.clone();
            cloned.sources |= Sources::DERIVED;
            self.specifics.get_splits(k).zip(Some(cloned))
        }).collect_vec();
        for ((src_word, n, iter), new_kw) in to_apply {
            debug!("{src_word}@{new_kw:?} split/{n}");
            for dest_word in iter {
                keywords.keywords.entry(dest_word.into())
                    .and_modify(|old| {
                        if old.weight() < new_kw.weight() {
                            old.combine_weight(&new_kw);
                        }
                        old.combine_sources(&mut new_kw.clone());
                    })
                    .or_insert(new_kw.clone());
                debug!(" => {dest_word}");
            }

            let source_kw = keywords.keywords.get_mut(src_word).unwrap();
            source_kw.visible = false;
            source_kw.mul_weight(0.98);
        }
    }

    fn weight_to_more_specific_keywords(&self, keywords: &mut KeywordBag, strength: f32, to_larger_only: bool) {
        // Shift weight towards more specific keywords
        let set_conditions = [
            // first try to combine better keyword sources
            |kw: &Weight| kw.sources.intersects(Sources::KEYWORDS | Sources::DESCRIPTION | Sources::REPO_META),
            // now combine all 1st party info
            |kw: &Weight| !kw.sources.intersects(Sources::GUESS | Sources::DERIVED),
            // then do the rest (with the previous batches included)
            |_: &Weight| true,
            // then a second pass over potentially previously changed keywords to propagate changes further
            |kw: &Weight| kw.sources.intersects(Sources::GUESS | Sources::DERIVED),
        ];

        let mut to_apply = MergeQueue {
            to_apply: HashMap::default(),
            strength,
            to_larger_only,
            #[cfg(debug_assertions)]
            debug_log: Vec::new(),
        };
        for cond in set_conditions {
            let unspecific = keywords.keywords.iter()
                .filter(|(_, kw)| cond(kw))
                .filter_map(|(k, kw)| self.specifics.get_relations(k).zip(Some(kw.clone())))
                .collect_vec();
            for ((dest_word, iter), dest_kw) in unspecific {
                let dest_visible = dest_kw.visible;
                let dest_weight = dest_kw.combined_score();
                for action in iter {
                    if !action.cond().matches(|u| keywords.keywords.contains_key(u)) {
                        continue;
                    }
                    if let Some(src_kw) = keywords.keywords.get_mut(action.keyword()) {
                        to_apply.add_to_merge_queue(dest_word, dest_visible, dest_weight, action, src_kw);
                    }
                }
            }
            to_apply.apply_merge_queue(keywords);
        }

        #[cfg(debug_assertions)]
        to_apply.debug_dump();
    }

    fn keywords_from_doc_idents(&self, text_from_source_code: &TextFromSourceCode) -> KeywordBag {
        let mut doc_phrases = Vec::new();

        let max_doc_weight = text_from_source_code.doc.iter().map(|&(w, _)| w).max().unwrap_or(1).max(1) as f32;
        for (w, text) in &text_from_source_code.doc {
            let w = *w as f32 / max_doc_weight;
            let mut seen_lines = HashSet::default();
            for (i, line) in text.lines().enumerate() {
                let line = line.trim_start();
                if line.is_empty() {
                    continue;
                }
                let w2 = 1. - (i as f32 / 100.).min(0.15);
                if seen_lines.insert(line) {
                    doc_phrases.push((line, Weight::new(w * w2 * 0.39, false, Sources::DOCS)));
                }
            }
        }

        let doc_phrases = clean_phrases(doc_phrases);
        let mut doc_keywords = self.combined_keywords(word_segmentation(&doc_phrases), KeywordBag::new());
        debug_assert!(doc_keywords.keywords.keys().all(|k| *k == normalize_keyword(k)));

        // normalize weight, because doc can be very long and add up to very dominating keywords
        let max_weight = doc_keywords.keywords.values().map(|kw| kw.weight()).max_by(|a, b| b.fcmp(*a)).unwrap_or(1.).max(1.);
        doc_keywords.keywords.values_mut().for_each(move |kw| kw.mul_weight(1. / max_weight));

        let ident_max = 0.8 * text_from_source_code.idents.iter().map(|&(w, _)| w).max().unwrap_or(1).max(1) as f32;
        text_from_source_code.idents.iter().for_each(|(w, k)| {
            let weight = (*w as f32 / ident_max).sqrt() * if k.contains('-') { 1. } else { 0.75 };
            doc_keywords.insert(normalize_keyword(k), Weight::new(weight, false, Sources::IDENTS));
        });

        // normalize again, because idents can be repetitive too,
        // and now clamp to 0.5 max weight, because other sources should be able to have higher weight than these
        let max_weight = doc_keywords.keywords.values().map(|kw| kw.weight()).max_by(|a, b| b.fcmp(*a)).unwrap_or(1.).max(1.);
        doc_keywords.keywords.values_mut().for_each(move |kw| kw.mul_weight(0.5 * 1. / max_weight));

        debug!("auto_keywords from docs/idents {doc_keywords:?}");
        doc_keywords
    }
}

struct MergeQueue<'a> {
    to_apply: HashMap<&'a str, (f32, Vec<(&'a str, f32, bool)>)>,
    strength: f32,
    to_larger_only: bool,
    #[cfg(debug_assertions)]
    debug_log: Vec<(f32, f32, &'a str, &'a str, bool)>,
}

impl<'a> MergeQueue<'a> {
    fn apply_merge_queue(&mut self, keywords: &mut KeywordBag) {
        for (src_word, (mut src_weight, mut dests)) in self.to_apply.drain() {
            // start with the highest instead of weighed avg
            dests.sort_by(|a, b| b.1.fcmp(a.1));
            for (dest_word, ratio, fold) in dests {
                let to_give = src_weight * ratio * self.strength;
                debug_assert!(to_give.is_finite(), "{src_weight} * {ratio} * {}", self.strength);
                keywords.keywords.get_mut(dest_word).unwrap().add_weight(to_give);
                if fold {
                    src_weight -= to_give;
                }
                #[cfg(debug_assertions)]
                self.debug_log.push((to_give, ratio * self.strength, dest_word, src_word, fold));
            }
            keywords.keywords.get_mut(src_word).unwrap().set_weight(src_weight);
        }
    }

    fn add_to_merge_queue(&mut self, dest_word: &'a str, dest_visible: bool, dest_weight: f32, action: SpecificsAction<'a>, kw: &mut Weight) {
        let src_word = action.keyword();
        let src_weight = kw.combined_score();
        let mut ratio = if src_weight < 0.0001 || (self.to_larger_only && src_weight > dest_weight) {
            return;
        } else if self.to_larger_only {
            1.0
        } else {
            (dest_weight / src_weight).clamp(0.05, 0.9) // don't let a barely-used keyword kill another keyword
        };
        if kw.sources.contains(Sources::KEYWORDS) {
            ratio *= 0.4; // prefer to keep explicit keywords even if bad
        } else if kw.sources.contains(Sources::DESCRIPTION) && !kw.sources.contains(Sources::DERIVED) {
            ratio *= 0.9; // prefer to keep explicit keywords even if bad
        }
        if !dest_visible && kw.visible {
            ratio *= 0.05; // don't take weight away that hides visible keywords
        } else if dest_visible && !kw.visible {
            ratio *= 0.2; // maybe a bad guess
        }
        let (fold, ratio) = match action {
            SpecificsAction::Fold(_) => (true, ratio),
            SpecificsAction::Increase(_) => (false, ratio),
            SpecificsAction::Decrease(_) => {
                let new_ratio = (0.9 - ratio.sqrt() * self.strength).max(0.01);
                debug_assert!(new_ratio.is_finite());
                #[cfg(debug_assertions)]
                self.debug_log.push(((kw.weight() * new_ratio) - kw.weight(), new_ratio, src_word, dest_word, false));
                kw.mul_weight(new_ratio);
                (true, ratio * 0.1)
            },
        };
        self.to_apply.entry(src_word).or_insert_with(|| (kw.weight(), Vec::new())).1.push((dest_word, ratio, fold));
    }

    #[cfg(debug_assertions)]
    fn debug_dump(self) {
        let sources = self.debug_log.iter().map(|&(_, _, _, s, ..)| s).collect::<HashSet<_>>();
        let (mut debug_log, mut sinks): (Vec<_>, Vec<_>) = self.debug_log.into_iter().sorted_unstable_by(|a, b|  a.0.fcmp(b.0)).partition(|&(_, _, d, ..)| sources.contains(d));
        debug_log.append(&mut sinks);
        let mut tmp = Vec::with_capacity(debug_log.len());
        while let Some(next) = debug_log.pop() {
            if let Some(pos) = debug_log.iter().rposition(|x| x.2 == next.3) {
                tmp.push(debug_log.remove(pos));
            }
            tmp.push(next);
        }
        for (to_give, ratio, dest_word, src_word, fold) in tmp.into_iter().take(50) {
            if to_give > 0.001 {
                debug!("specifics: {}{dest_word} {to_give:+0.2} {} {src_word} * {ratio:0.2}",
                    if sources.contains(dest_word) { "⇅ " } else { "⛳︎" },
                    if fold { "<=" } else { "+=" });
            }
        }
    }
}

fn hide_broken_keywords(keywords: &mut KeywordBag) {
    for (word, kw) in &mut keywords.keywords {
        let mut s = word.split('-');
        let prefix = s.next().unwrap_or_default();
        if s.filter(|&rest| rest == prefix).count() >= 2 {
            log::warn!("found weirdly repetitive keyword! {word}");
            kw.visible = false;
        }
        let mut s = word.rsplit('-');
        let suffix = s.next().unwrap_or_default();
        if s.filter(|&rest| rest == suffix).count() >= 2 {
            log::warn!("found weirdly repetitive keyword! {word}");
            kw.visible = false;
        }
    }
}

fn clean_phrases(all_phrases: Vec<(&str, Weight)>) -> Vec<(Cow<'_, str>, Weight)> {
    all_phrases.into_iter().map(|(text, kw)| {
        let mut text = Cow::Borrowed(if kw.sources.contains(Sources::KEYWORDS) || kw.sources.contains(Sources::DESCRIPTION) { text } else { trim_sentence_intro(text) });
        if text.contains("://") {
            text = text.replace("http://", " ").replace("https://", " ").replace("index.html", "").into();
        }
        if text.contains('’') {
            text = text.replace('’', "'").into();
        }
        if text.contains("on the fly") {
            text = text.replace("on the fly", "on-the-fly").into();
        }
        let text_lc = text.as_ascii_lowercase();
        if text_lc.contains("rust programming language") {
            text = text_lc.replace("rust programming language", "rust").into();
        }
        (text, kw)
    }).collect()
}

// Remove "this is a …"
pub fn trim_sentence_intro(text: &str) -> &str {
    let mut text = text.trim_ascii();
    let min_len = text.len() / 2;
    while let Some((word, rest)) = text.split_once([' ', '\t', ',', '.', ':']) {
        let word = word.trim_matches(|c: char| c.is_ascii_punctuation()).trim_end_matches("'s");
        if !word.is_empty() {
            let word = &*word.as_ascii_lowercase();
            if !STOPWORDS.contains(word) && !IDENT_STOPWORDS.contains(word) &&
                !matches!(word,  "i" | "allowing" | "getting" | "if" | "install" | "set" | "get" | "return" | "tool" | "was" | "going" | "software" |
                    "package" | "lets" | "integrates" | "facilitates" | "designed" | "let" | "provide" | "support" | "for" | "growing" |
                     "help" | "helps" | "methods" | "functions" | "convenient" | "a" | "an" | "the" | "it" | "this" | "is" | "pure" |
                     "blazingly" | "blazing" | "very" | "easy" | "my" | "working" | "work" | "goal" | "minimalistic" | "minimalist" |
                     "simple" | "use" | "library" | "crate" | "rusty" | "which" | "provides" | "providing" | "implementation" | "rust" | "to" | "tiny" | "little" |
                     "-" | "–" | "of" | "helpful" | "and" | "easy-to-use" | "yet" | "another" | "make" | "you" | "with" | "utility" | "utilities") {
                break;
            }
        }
        text = rest;
        if text.len() < min_len {
            break;
        }
    }
    while let Some((rest, word)) = text.rsplit_once([' ', '\t', ',', '.', ':']) {
        if !word.is_empty() {
            let word = &*word.as_ascii_lowercase();
            if !STOPWORDS.contains(word) && !matches!(word, "for" | "in" | "the" | "using" | "tool" | "toolset" | "rust" | "library" | "util" | "utility" | "language" | "programming") {
                break;
            }
        }
        text = rest;
        if text.len() < min_len {
            break;
        }
    }
    text
}

#[test]
fn trim_test() {
    assert_eq!("Template    … aligner", trim_sentence_intro("this IS a Template    … aligner in Rust language"));
}
