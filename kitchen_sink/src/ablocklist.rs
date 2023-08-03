use crate::CrateOwner;
use ahash::HashMap;
use smartstring::alias::String as SmolStr;
use std::path::Path;
use std::io;

pub enum ABlockReason {
    /// Their crates are considered spam, malware, or otherwise junk.
    /// reason
    Banned(Box<str>),
    /// Their crates are OK, but they don't want to be on the site.
    /// reason, url
    Hidden(Box<str>, Option<SmolStr>),
}

#[derive(Debug, Copy, Clone)]
pub enum ABlockAction<'a> {
    Ban(&'a str),
    Redirect,
    Block(&'a str, Option<&'a str>),
}

pub struct ABlockList {
    by_lc_github_login: HashMap<SmolStr, ABlockReason>,
}

impl ABlockList {
    pub fn new(path: &Path) -> io::Result<Self> {
        let list = std::fs::read_to_string(path)?;

        Ok(Self {
            by_lc_github_login: Self::parse_list(&list)?,
        })
    }

    #[must_use]
    pub fn actions_for_owners<'a>(&'a self, owners: &[CrateOwner]) -> Vec<ABlockAction<'a>> {
        let mut all = true;
        let (bans, hides): (Vec<_>, Vec<_>) = owners.iter()
            .filter_map(|owner| {
                if !all {
                    return None;
                }
                let r = self.get(&owner.crates_io_login);
                if r.is_none() {
                    all = false;
                }
                r
            })
            .map(|a| match a {
                ABlockReason::Banned(s) => ABlockAction::Ban(&s),
                ABlockReason::Hidden(s, l) if !s.is_empty() => ABlockAction::Block(&s, l.as_deref()),
                ABlockReason::Hidden(..) => ABlockAction::Redirect,
            })
            .partition(|a| matches!(a, ABlockAction::Ban(_)));

        // some crates are co-owned by both legit and banned owners,
        // so banning by "any" would interfere with legit users' usage,
        if !all {
            return vec![];
        }
        if !bans.is_empty() {
            bans
        } else {
            hides
        }
    }

    #[must_use] pub fn get(&self, username: &str) -> Option<&ABlockReason> {
        let u;
        let mut username = username;
        if !username.bytes().all(|b| b.is_ascii_lowercase()) {
            u = username.to_ascii_lowercase();
            username = &u;
        }
        self.by_lc_github_login.get(username)
    }

    fn parse_list(list: &str) -> io::Result<HashMap<SmolStr, ABlockReason>> {
        let mut out = HashMap::default();
        for (n, l) in list.lines().enumerate() {
            let line = l.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (k, v) = Self::parse_line(line).ok_or_else(|| io::Error::new(io::ErrorKind::Other, format!("ablocklist line {n} is borked: {line}")))?;
            out.insert(k, v);
        }
        Ok(out)
    }

    fn parse_line(line: &str) -> Option<(SmolStr, ABlockReason)> {
        let mut parts = line.splitn(4, ',');
        let username = parts.next()?.trim();
        debug_assert_eq!(username, username.to_ascii_lowercase());
        let kind = parts.next()?.trim();
        let url = parts.next()?.trim();
        let reason = parts.next()?.trim();

        let b = match kind {
            "b" => ABlockReason::Banned(reason.into()),
            "h" => ABlockReason::Hidden(reason.into(), (!url.is_empty()).then(|| url.into())),
            _ => return None,
        };
        Some((username.into(), b))
    }
}
