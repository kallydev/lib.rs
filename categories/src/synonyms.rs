use arrayvec::ArrayVec;
use heck::AsKebabCase;
use itertools::Itertools;
use log::error;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::path::Path;
use std::{fmt, fs, io};
use util::{smol_fmt, CowAscii, FxHashMapSeed as HashMap, FxHashSet, SmolStr};

pub struct Synonyms {
    mapping: HashMap<SmolStr, (SmolStr, u8)>,
}

impl Synonyms {
    #[cold]
    pub fn new(data_dir: &Path) -> io::Result<Self> {
        let lines = fs::read_to_string(data_dir.join("tag-synonyms.csv"))?;
        let mut mapping = HashMap::<SmolStr, (SmolStr, u8)>::with_capacity_and_hasher(2500, Default::default());
        let mut needs_fixing = false;
        for l in lines.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
            let fail = move || io::Error::new(io::ErrorKind::InvalidData, format!("synonyms error at: {l}"));
            let mut cols = l.splitn(3, ',');
            let find = SmolStr::from(cols.next().ok_or_else(fail)?);
            let replace = SmolStr::from(cols.next().ok_or_else(fail)?);
            let score: u8 = cols.next().and_then(|p| p.parse().ok()).ok_or_else(fail)?;
            if score > 5 {
                error!("synonym borked score: {l}");
            }
            match mapping.entry(find) {
                Entry::Occupied(mut e) => {
                    if e.get().1 < score {
                        error!("duplicate synonym {l} and {}", e.get().0);
                        needs_fixing = true;
                        e.insert((replace, score));
                    }
                },
                Entry::Vacant(e) => {
                    e.insert((replace, score));
                },
            }
        }
        if cfg!(debug_assertions) {
            let mut dump = Vec::new();
            for k in mapping.keys() {
                let mut s = &**k;
                if std::iter::from_fn(|| { s = &*mapping.get(s)?.0; Some(s) }).take(21).count() >= 20 {
                    error!("Loop at {k},{s}");
                    needs_fixing = true;
                    dump.push(k.clone());
                }
            }
            for k in dump {
                mapping.remove(&k);
            }
            if needs_fixing {
                let mut fixed = mapping.iter().map(|(k, (v, n))| {
                   format!("{k},{v},{n}")
                }).collect::<Vec<String>>();
                fixed.sort();
                fs::write(data_dir.join("tag-synonyms.csv"), fixed.join("\n")).unwrap();
            }
        }
        Ok(Self { mapping })
    }

    #[inline]
    #[must_use]
    pub fn get(&self, keyword: &str) -> Option<(&str, f32)> {
        let (tag, votes) = self.mapping.get(keyword)?;
        let relevance = (f32::from(*votes) / 5. + 0.1).min(1.);
        Some((tag, relevance))
    }

    fn get_matching(&self, keyword: &str, min_votes: u8) -> Option<(&str, f32)> {
        let (tag, votes) = self.mapping.get(keyword)?;
        if *votes >= min_votes {
            return Some((tag, f32::from(*votes) / 5.));
        }
        None
    }

    #[must_use]
    pub fn max_normalize<'a>(&'a self, keyword: &'a str) -> Cow<'a, str> {
        self.max_normalize_inner(keyword, 2)
    }

    fn max_normalize_inner<'a>(&'a self, keyword: &'a str, mut depth: u8) -> Cow<'a, str> {
        let mut keyword = Cow::Borrowed(self.mapping.get(keyword).map(|(k,_)| {
            self.mapping.get(k.as_str()).map(|(k2,_)| k2.as_str()).unwrap_or(k)
        }).unwrap_or(keyword));
        if depth == 0 {
            return keyword;
        }
        depth -= 1;
        let mut has_multiple_hyphens = false;
        if let Some((start, end)) = keyword.split_once('-') {
            if end.contains('-') {
                has_multiple_hyphens = true;
            }
            let start2 = self.max_normalize_inner(start, depth);
            let end2 = self.max_normalize_inner(end, depth);
            if start2 != start || end2 != end {
                keyword = if start2 != end2 {
                    format!("{start2}-{end2}").into()
                } else {
                    start2.to_string().into()
                };
            }
        }
        if has_multiple_hyphens && let Some((start, end)) = keyword.rsplit_once('-') {
            let start2 = self.max_normalize_inner(start, depth);
            let end2 = self.max_normalize_inner(end, depth);
            if start2 != start || end2 != end {
                keyword = format!("{start2}-{end2}").into();
            }
        }
        keyword
    }

    #[must_use]
    pub fn normalize<'a>(&'a self, keyword: &'a str, min_votes: u8) -> (&'a str, f32) {
        debug_assert!(min_votes > 0 && min_votes <= 5);
        if let Some((alt, w1)) = self.get_matching(keyword, min_votes.min(5)) {
            debug_assert_ne!(alt, keyword);
            if let Some((alt2, w2)) = self.get_matching(alt, (min_votes + 1).clamp(4, 5)) {
                debug_assert_ne!(alt2, keyword);
                return (alt2, w1 * w2);
            }
            return (alt, w1);
        }
        (keyword, 1.)
    }

    #[inline]
    #[must_use]
    pub fn map_normalize(&self, word: SmolStr, min_votes: u8) -> SmolStr {
        if let Some((w, _)) = self.get_matching(&word, min_votes) {
            w.into()
        } else {
            word
        }
    }

    pub fn dump_values(&self) -> impl Iterator<Item = &(SmolStr, u8)> {
        self.mapping.values()
    }
}

pub struct WordPairs {
    map: HashMap<SmolStr, SmolStr>,
}

impl WordPairs {
    #[cold]
    pub fn new(path: &Path) -> io::Result<Self> {
        let mut map = HashMap::default();

        let amb = fs::read_to_string(path)?;
        amb.lines().filter_map(|l| l.split_once(',')).for_each(|(a, b)| {
            let b = b.split(',').next().unwrap_or_default();
            debug_assert_eq!(a, normalize_keyword(a));
            debug_assert_eq!(b, normalize_keyword(b));
            map.insert(a.into(), b.into());
            map.insert(b.into(), a.into());
        });

        Ok(Self { map })
    }

    #[inline]
    #[must_use]
    pub fn contains(&self, word: &str, other_word: &str) -> bool {
        self.map.get(word).is_some_and(|o| o == other_word) ||
            self.map.get(other_word).is_some_and(|o| o == word)
    }

    #[inline]
    #[must_use]
    pub fn get(&self, word: &str) -> Option<&str> {
        self.map.get(word).map(|v| &**v)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SpecificsAction<'a> {
    Increase(SpecificsCond<'a>),
    Decrease(SpecificsCond<'a>),
    Fold(SpecificsCond<'a>),
}

impl<'a> SpecificsAction<'a> {
    #[must_use]
    pub fn cond(&self) -> &SpecificsCond<'a> {
        let (Self::Increase(w) | Self::Decrease(w) | Self::Fold(w)) = self;
        w
    }

    #[must_use]
    pub fn keyword(&self) -> &'a str {
        self.cond().with
    }
}

#[derive(Clone, Copy)]
pub struct SpecificsCond<'a> {
    pub with: &'a str,
    include_exclude: &'a str,
}

impl fmt::Debug for SpecificsCond<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        f.write_str(self.with)?;
        f.write_str(self.include_exclude)
    }
}

impl<'a> SpecificsCond<'a> {
    fn new_plain(keyword: &'a str) -> Self {
        Self { with: keyword, include_exclude: "" }
    }

    fn new(action: &'a str) -> Self {
        debug_assert!(!action.starts_with(['+', '-']));
        let (with, include_exclude) = action.split_once(['!', '?']).and_then(|(w, _)| action.split_at_checked(w.len())).unwrap_or((action, ""));
        Self { with, include_exclude }
    }

    pub fn unless(&self) -> impl Iterator<Item = &str> {
        self.conditions().filter_map(|(id, w)| (id == b'!').then_some(w))
    }

    pub fn only_if_all(&self) -> impl Iterator<Item = &str> {
        self.conditions().filter_map(|(id, w)| (id == b'?').then_some(w))
    }

    pub fn matches(&self, cb: impl Fn(&str) -> bool + Copy) -> bool {
        self.only_if_all().all(cb) && !self.unless().any(cb)
    }

    fn conditions(&self) -> impl Iterator<Item = (u8, &str)> {
        let mut rest = self.include_exclude;
        std::iter::from_fn(move || {
            let (id, r) = rest.split_at_checked(1)?;
            let (word, r) = r.as_bytes().iter().position(|&b| b == b'?' || b == b'!').and_then(|pos| r.split_at_checked(pos)).unwrap_or((r, ""));
            rest = r;
            Some((id.as_bytes()[0], word))
        })
    }
}

#[derive(Default)]
pub struct Specifics {
    combine: HashMap<SmolStr, String>,
    relate: HashMap<SmolStr, String>,
    split: HashMap<SmolStr, ArrayVec<u8, 4>>,
    bland: FxHashSet<SmolStr>,
}

impl Specifics {
    #[inline(never)]
    pub fn new(path: &Path) -> io::Result<Self> {

        let mut parsed = Self::default();

        let errors = parsed.parse_keywords(
            &fs::read_to_string(path.join("specific-keywords.txt"))?,
            &fs::read_to_string(path.join("bland-keywords.txt"))?,
        );

        let mut borked = Vec::new();

        #[cfg(debug_assertions)]
        let mut parsed = parsed;

        #[cfg(debug_assertions)] {
            parsed.check_across_lists();

            use rayon::prelude::*;
            borked.par_extend(parsed.relate.par_iter().flat_map(|(k, _)| {
                let mut borked = Vec::new();
                let _ = parsed.check_relations_recurse(k, &mut borked, &mut vec![], &mut 100000);
                borked
            }));
        }

        if errors || cfg!(debug_assertions) {
            if errors { log::error!("Found sytax errors"); }
            parsed.dump_lists(path, &mut borked)?;
        }

        Ok(parsed)
    }

    fn parse_keywords(&mut self, lines: &str, bland: &str) -> bool {
        let mut errors = false;
        for line in lines.lines() {
            let line = line.trim_ascii();

            let ((keyword, rest), must_have_prefix, list) = if let Some(parts) = line.split_once(" < ") {
                (parts, false, &mut self.relate)
            } else if let Some(parts) = line.split_once(" & ") {
                (parts, true, &mut self.relate)
            } else if let Some(parts) = line.split_once(" + ") {
                (parts, false, &mut self.combine)
            } else if line.contains('.') {
                let mut prev = 0;
                let splits: ArrayVec<_, 4> = line.as_bytes().iter().enumerate()
                    .filter_map(|(i, &ch)| (ch == b'.').then_some(i))
                    .map(move |n| {
                        (n - std::mem::replace(&mut prev, n+1)) as u8
                    })
                    .take(4).collect();
                let keyword = line.replace('.', "-");
                if splits.is_empty() || keyword.is_empty() {
                    error!("bad line {line}");
                    errors = true;
                    continue;
                }
                if self.split.insert(keyword.into(), splits).is_some() {
                    error!("dupe line {line}");
                    errors = true;
                }
                continue;
            } else {
                if !line.is_empty() {
                    error!("Bad line: {line}");
                    errors = true;
                }
                continue;
            };

            let keyword = SpecificsCond::new(keyword.trim_ascii_end());
            if keyword.with.is_empty() {
                error!("bad line: {line}");
                errors = true;
                continue;
            }
            let list = list.entry(SmolStr::from(keyword.with)).or_default();

            list.reserve(rest.trim_ascii_start().len());
            for word in rest.split([' ', ',']).filter(|b| !b.is_empty()) {
                let stem = word.trim_start_matches(['-', '+']).split(['!', '?']).next().unwrap_or_default();
                if stem.is_empty() || stem == keyword.with || must_have_prefix != word.starts_with(['-', '+']) {
                    error!("bad line: {line}");
                    errors = true;
                    continue;
                }
                if !list.is_empty() {
                    list.push(',');
                }
                debug_assert!(!word.is_empty());
                list.push_str(word);
                if !keyword.include_exclude.is_empty() {
                    list.push_str(keyword.include_exclude);
                }
            }
            debug_assert!(!list.is_empty(), "s lne: {line}");

            #[cfg(debug_assertions)] {
                let mut borked = vec![];
                self.check_relations_recurse(keyword.with, &mut borked, &mut vec![], &mut 20);
                if !borked.is_empty() {
                    error!("Dropped line '{line}'\n because of {}", keyword.with);
                    self.relate.remove(keyword.with);
                    self.check_across_lists();
                }
            }
        }

        #[cfg(debug_assertions)]
        let errors = errors || ![&self.combine, &self.relate].into_iter().any(Self::check_list);

        self.bland.extend(bland.lines().filter(|&l| !l.is_empty()).map(SmolStr::from));
        errors
    }

    #[cfg(debug_assertions)]
    fn check_relations_recurse<'a>(&'a self, k: &'a str, borked: &mut Vec<(&'a str, &'a str)>, stack: &mut Vec<(&'a str, SpecificsAction<'a>)>, fuel: &mut isize) -> bool {
        if *fuel <= 0 {
            let l = stack.len().saturating_sub(5);
            drop(stack.drain(..l));
            return false;
        }

        let Some((_, iter)) = self.get_relations(k) else {
            if stack.last().is_some_and(|(sk, _)| *sk == "__bork") {
                *fuel -= 1;
                return false;
            }
            return true;
        };
        if stack.len() & 7 == 0 || stack.len() > 80 {
            *fuel -= 1;
            if stack.iter().skip(5).any(|(sk, _)| *sk == k) {
                let pos = stack.iter().rposition(|(sk, _)| *sk == k).unwrap_or(0);
                for (i, s) in stack.iter().enumerate().skip(pos.saturating_sub(3)) {
                    if borked.iter().any(|&(b1, b2)| (b1 == s.0 && b2 == s.1.keyword()) || (b2 == s.0 && b1 == s.1.keyword())) {
                        return false;
                    }
                    log::warn!("{k} looped: {i}. {:?} # {}", s.1, s.0);
                    borked.push((s.0, s.1.keyword()));
                }
                stack.push(("__bork", SpecificsAction::Fold(SpecificsCond::new("bork"))));
                return false;
            }
        }

        for item in iter.step_by(stack.len() / 10 + 1) {
            let cond = match item {
                SpecificsAction::Decrease(_) => continue,
                SpecificsAction::Increase(c) | SpecificsAction::Fold(c) => c,
            };
            if !cond.matches(|k| stack.iter().any(|s| s.0 == k)) {
                *fuel -= 1;
                continue;
            }
            stack.push((k, item));
            let res = self.check_relations_recurse(cond.with, borked, stack, fuel);
            stack.pop();
            if !res {
                return false;
            }
            *fuel -= 1;
        }
        true
    }

    #[cfg(debug_assertions)]
    fn check_across_lists(&mut self) {
        let mut pairs = HashMap::default();
        let mut to_remove = Vec::new();
        for k in self.relate.keys() {
            let k = k.as_str();
            let Some((_, other)) = self.get_relations(k) else { continue; };
            for other in other {
                let cond = other.cond();
                let action = match other {
                    SpecificsAction::Increase(_) => "& +",
                    SpecificsAction::Decrease(_) => "& -",
                    SpecificsAction::Fold(_) => "< ",
                };
                let other = other.keyword();
                if let Some(old_action) = pairs.insert((k, other, cond.include_exclude), action) && old_action != action {
                    log::warn!("duplicate relation {k} {action}{other} and {k} {old_action}{other}");
                    to_remove.push((k.to_string(), other.to_string(), false));
                    break;
                }
            }

            let Some((_, other)) = self.get_relations(k) else { continue; };
            for other in other {
                let cond = other.cond();
                if cond.include_exclude.is_empty() {
                    continue;
                }
                let other = other.keyword();
                if let Some(action) = pairs.get(&(k, other, "")) {
                    log::warn!("lost condition on relation {k} {action}{other}");
                    to_remove.push((k.to_string(), other.to_string(), true));
                    break;
                }
            }
        }

        for (k, word_to_remove, uncond_only) in to_remove {
            let actions = self.relate.get_mut(k.as_str()).unwrap();
            for prefix in ["-","","+"] {
                let mut found = false;
                let updated = actions.split(',').filter_map(|action| {
                    let word = if !uncond_only { action.split_once(['!','?']).map(|(p,_)|p).unwrap_or(action) } else { action };
                    if let Some(word) = word.strip_prefix(prefix) {
                        if word == word_to_remove {
                            found = true;
                            return None;
                        }
                    }
                    Some(action)
                }).join(",");
                if found {
                    error!("removed relation {k} {prefix}{word_to_remove}");
                    *actions = updated;
                    break;
                }
            }
        }
    }

    #[cfg(debug_assertions)]
    fn check_list(list: &HashMap<SmolStr, String>) -> bool {
        use std::collections::HashSet;

        for (head, list) in list {
            let mut dupes = HashSet::<&str>::default();
            if *head != normalize_keyword(head) || head.is_empty() {
                return false;
            }
            dupes.insert(head.as_str());
            for mut item in list.split(',') {
                let (first, rest) = item.split_at(1);
                if first == "-" || first == "+" {
                    item = rest;
                }
                debug_assert!(!item.is_empty());

                if !dupes.insert(item) {
                    error!("Duplicate list item '{item}' in {head} {list}");
                    return false;
                }
                if let Some((s, _)) = item.split_once(['!', '?']) {
                    debug_assert!(!s.is_empty());
                    if dupes.contains(s) {
                        error!("both ?! and non-?! versions of {item} in {list}");
                        return false;
                    }
                }
                for keyword in item.split(['!', '?']) {
                    if keyword.is_empty() || keyword != normalize_keyword(keyword) {
                        error!("Syntax error in: {head} ... {item}: {list}");
                        return false;
                    }
                }
            }
        }
        true
    }

    #[inline]
    #[must_use]
    pub fn get_combined<'s>(&'s self, word: &str) -> Option<(&'s str, impl Iterator<Item = SpecificsCond<'s>> + 's)> {
        let (k, v) = self.combine.get_key_value(word)?;
        Some((k, v.split(',').map(SpecificsCond::new)))
    }

    #[inline]
    #[must_use]
    pub fn get_splits<'s>(&'s self, word: &str) -> Option<(&'s str, usize, impl Iterator<Item = &'s str> + 's)> {
        let (k, v) = self.split.get_key_value(word)?;
        let mut rest = k.as_str();
        let mut iter = v.clone().into_iter().map(usize::from);
        Some((k, 1 + v.len(), std::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            if let Some(n) = iter.next() {
                let (part, r) = rest.split_at_checked(n+1)?;
                rest = r;
                let (part, _) = part.split_at_checked(n)?;
                Some(part)
            } else {
                let part = rest;
                rest = &rest[..0];
                Some(part)
            }
        })))
    }

    #[inline]
    #[must_use]
    pub fn get_relations<'s>(&'s self, word: &str) -> Option<(&'s str, impl Iterator<Item = SpecificsAction<'s>> + 's)> {
        let (k, v) = self.relate.get_key_value(word)?;
        Some((k, v.split(',').filter_map(move |action| {
            let (prefix, suffix) = action.split_at_checked(1)?;
            Some(match prefix {
                "+" => SpecificsAction::Increase(SpecificsCond::new(suffix)),
                "-" => SpecificsAction::Decrease(SpecificsCond::new(suffix)),
                _ => SpecificsAction::Fold(SpecificsCond::new(action)),
            })
        })))
    }

    pub fn extra_keywords(&self) -> impl Iterator<Item = SmolStr> {
        self.relate.keys().cloned()
            .chain(self.combine.iter().flat_map(|(k1, rest)| {
                rest.split(',').map(move |k2| {
                    let k2 = k2.trim_start_matches(['+','-']).split(['!','?']).next().unwrap();
                    debug_assert!(!k2.is_empty());
                    smol_fmt!("{k1}-{k2}")
                })
            })
        )
    }

    pub fn is_bland<'s>(&'s self, keyword: &str) -> Option<SpecificsAction<'s>> {
        self.bland.get(keyword).map(|keyword| {
            SpecificsAction::Fold(SpecificsCond::new_plain(keyword))
        })
    }
    pub fn all_bland_keywords(&self) -> impl Iterator<Item = &str> + '_ {
        self.bland.iter().map(|s| s.as_str())
    }

    #[cold]
    fn dump_lists(&self, path: &Path, borked: &mut Vec<(&str, &str)>) -> Result<(), io::Error> {
        let mut out = Vec::new();
        for (k, v) in &self.relate {
            dump_list(k, &mut v.split(',').map(|w| (w, if w.starts_with(['-', '+']) { b'&' } else { b'<' })), &mut out, borked);
        }
        for (k, v) in &self.combine {
            dump_list(k, &mut v.split(',').map(|w| (w, b'+')), &mut out, borked);
        }
        for k in self.split.keys() {
            out.push(self.get_splits(k).unwrap().2.join("."));
        }
        out.sort_unstable();
        let mut out = out.join("\n");
        out.push('\n');
        fs::write(path.join("specific-keywords.txt"), out)?;
        Ok(())
    }
}

#[test]
fn split() {
    let mut s = Specifics::default();
    let err = s.parse_keywords("f12345.ba-bazz\na.b\na1.b.c33333.d.e4", "");
    assert!(!err);

    let (_, n, mut i) = s.get_splits("f12345-ba-bazz").unwrap();
    assert_eq!(2, n);
    assert_eq!("f12345", i.next().unwrap());
    assert_eq!("ba-bazz", i.next().unwrap());
    assert_eq!(None, i.next());

    let (_, n, mut i) = s.get_splits("a-b").unwrap();
    assert_eq!(2, n);
    assert_eq!("a", i.next().unwrap());
    assert_eq!("b", i.next().unwrap());
    assert_eq!(None, i.next());

    let (_, n, mut i) = s.get_splits("a1-b-c33333-d-e4").unwrap();
    assert_eq!(5, n);
    assert_eq!("a1", i.next().unwrap());
    assert_eq!("b", i.next().unwrap());
    assert_eq!("c33333", i.next().unwrap());
    assert_eq!("d", i.next().unwrap());
    assert_eq!("e4", i.next().unwrap());
    assert_eq!(None, i.next());
}

#[test]
fn s_cond() {
    let c = SpecificsCond::new("k?req1?req2!not1!not2?req3");
    assert_eq!("k", c.with);
    assert_eq!("?req1?req2!not1!not2?req3", c.include_exclude);
    let mut cc = c.conditions();
    assert_eq!((b'?', "req1"), cc.next().unwrap());
    assert_eq!((b'?', "req2"), cc.next().unwrap());
    assert_eq!((b'!', "not1"), cc.next().unwrap());
}

#[cold]
fn dump_list_common<'a>(items: &'a [(SpecificsCond<'a>, (u8, u8))]) -> HashMap<(u8, &'a str), u16> {
    let mut common = HashMap::default();
    for k in items.iter().flat_map(|(i, _)| i.conditions()) {
        *common.entry(k).or_insert(0u16) += 1;
    }
    let max = items.len() as u16;
    common.retain(|&(op, _), n| *n == max && (max > 1 || op == b'?'));
    common
}

#[cold]
#[track_caller]
fn dump_list(k: &str, items: &mut dyn Iterator<Item = (&str, u8)>, out: &mut Vec<String>, borked: &mut Vec<(&str, &str)>) {
    use std::fmt::Write;

    let mut items = items.map(|(word, op)| {
        debug_assert!(!word.is_empty(), "{k}, {:?}", op as char);
        let plus = match word.as_bytes().get(0).copied().unwrap_or(0) {
            x @ (b'+' | b'-') => x,
            _ => b' ',
        };
        (SpecificsCond::new(word.trim_start_matches(['+','-'])), (op, plus))
    }).collect_vec();
    items.sort_unstable_by_key(|&(i, op)| (op, i.with, i.include_exclude));
    items.dedup_by(|(a, op1), (b, op2)| op1 == op2 && a.with == b.with && a.include_exclude == b.include_exclude);

    for per_op in items.chunk_by(|(_, (a, _)), (_, (b, _))| a == b) {
        let Some((_, (op, _))) = per_op.first().copied() else {
            continue;
        };
        let mut chunk_len = 0;
        let mut items_left = per_op.len();
        let chunked = per_op.chunk_by(move |(a, (_, aplus)), (b, (_, bplus))| {
            items_left -= 1;
            let a_ex = a.include_exclude.len();
            let b_ex = b.include_exclude.len();
            chunk_len += a.with.len() + a_ex / 4 + 3;
            if items_left <= 1 && aplus == bplus {
                return true;
            }
            let est_used = (chunk_len + b_ex).saturating_sub(a_ex) + if aplus == bplus { 0 } else { 10 };
            if est_used < 25 || (items_left < 5 && est_used + (items_left * (10 + b_ex)) < 40) {
                return true;
            }
            let split = est_used > 60 || a.with.as_bytes().first() != b.with.as_bytes().first();
            if split {
                chunk_len = 0;
            }
            !split
        });
        for chunk in chunked {
            let common = dump_list_common(chunk);

            let mut s = k.to_string();
            for &(cond, cond_kw) in common.keys().sorted_unstable() {
                write!(&mut s, "{}{cond_kw}", cond as char).unwrap();
            }
            write!(&mut s, " {}", op as char).unwrap();
            for &(v, (_, plus)) in chunk.iter().sorted_unstable_by_key(|a| (a.0.include_exclude.len().div_ceil(5), a.0.with)) {
                if plus != b'-' && let Some(found) = borked.iter().position(|&(a, b)| (a == k && b == v.with) || (b == k && a == v.with)) {
                    log::error!("Dropped {k} {} at {s}; found at {found}", v.with);
                    out.push(format!("{k} & -{}", v.with));
                    borked.swap_remove(found);
                    continue;
                }

                write!(&mut s, " {}{}", if plus == b'+' { "+" } else if plus == b'-' { "-" } else {""}, v.with).unwrap();
                for (cond, cond_kw) in v.conditions().filter(|c| !common.contains_key(c)) {
                    write!(&mut s, "{}{cond_kw}", cond as char).unwrap();
                }
            }
            out.push(s);
        }
    }
}

#[must_use]
#[cfg_attr(debug_assertions, track_caller)]
pub fn normalize_keyword(k_input: &str) -> SmolStr {
    debug_assert!(!k_input.trim_start().is_empty(), "empty kw: '{k_input}' {}", k_input.len());
    if k_input.as_bytes().iter().all(|&b| (b.is_ascii_lowercase() && b.is_ascii_alphanumeric()) || b == b'-') {
        return k_input.trim_matches('-').into();
    }

    let k = k_input.split(|c: char| c.is_ascii_whitespace() || c == '_' || c == '-').map(|k| {
        match k.trim_end_matches("'s").trim_end_matches("’s") {
            "I/O" => "io",
            "i/o" => "io",
            "C++" => "cpp",
            "C/C++" => "c-or-cpp",
            "c++" => "cpp",
            "OSes" => "os",
            "LaTeX" => "latex",
            "XeTeX" => "xetex",
            "CHAdeMO" => "chademo",
            other => other,
        }
    })
    .flat_map(|k| k.split('/'))
    .map(|mut k| {
        // SSDs, APIs, etc.
        let mut chars = k.chars();
        if let Some((last, before_last)) = chars.next_back().zip(chars.next_back())
            && k.len() > 2 && last == 's' && before_last.is_ascii_uppercase() {
                k = k.trim_end_matches('s');
            }

        let mut k = Cow::Borrowed(k);

        if k.contains('%') {
            k = k.replace('%', "percent").into();
        }

        if k.contains('&') {
            k = k.replace('&', " and ").into();
        }

        // MiB, GiB
        if k.ends_with("iB") {
            k.to_mut().make_ascii_lowercase();
        }

        // iOS etc.
        let mut chars = k.chars();
        if let Some((first, second)) = chars.next().zip(chars.next()) {
            let like_ios = first.is_ascii_lowercase() && second.is_ascii_uppercase();
            let like_tex = k.len() == 3 && first.is_ascii_uppercase() && second.is_ascii_lowercase() && chars.next().is_some_and(|t| t.is_ascii_uppercase());
            if like_ios || like_tex {
                k.to_mut().make_ascii_lowercase();
            }
        }

        let k_lower = k.as_ascii_lowercase();
        for prefix in ["rfc", "iso", "iec", "bcp"] {
            if let Some(rest) = k_lower.strip_prefix(prefix) {
                if rest.len() >= 2 && rest.as_bytes().iter().all(|&b| b.is_ascii_digit()) {
                    k = format!("{prefix}-{rest}").into();
                }
                break;
            }
        }

        // i-os and java-script look bad
        if k.contains("Script") {
            k.to_mut().make_ascii_lowercase();
        }

        k
    })
    .filter(|k| !k.is_empty())
    .take(30)
    .join(" ");

    let mut res = smol_fmt!("{}", AsKebabCase(k.as_str()));
    if res.trim_start().is_empty() {
        log::debug!("'{k_input}' created empty keyword");
        let k = deunicode::deunicode_with_tofu_cow(&k, "-");
        res = smol_fmt!("{}", AsKebabCase(&k));
        if cfg!(debug_assertions) && res.trim_start().is_empty() {
            log::warn!("'{k_input}' -> {k} created empty keyword");
        }
    }
    if res.len() > 65 && res.get(..55).is_some() {
        res.truncate(55);
        res.push('…');
    }
    res
}

#[test]
fn loads_data_file() {
    Synonyms::new("../data/".as_ref()).unwrap();
}
