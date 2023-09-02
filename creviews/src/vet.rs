use unicase::UniCase;
use futures::future::join_all;
use ahash::HashMap;
use std::fmt;
use std::{time::Duration, collections::hash_map::Entry};
use quick_error::quick_error;
use semver::VersionReq;
use semver::Version as SemVer;
use log::debug;
use util::PushString;

quick_error! {
    #[derive(Debug)]
    pub enum Error {
        Req(e: reqwest::Error) {
            display("Error fetching vet")
            source(e)
            from()
        }
        Toml(e: toml::de::Error) {
            display("Error parsing vet")
            source(e)
            from()
        }
    }
}

pub struct Vetter {
    client: reqwest::Client,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct AuditsUrl {
    url: StrOrVec,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Registry {
    registry: HashMap<String, AuditsUrl>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
pub enum StrOrVec {
    Str(String),
    Vec(Vec<String>),
}

impl AsRef<[String]> for StrOrVec {
    #[inline]
    fn as_ref(&self) -> &[String] {
        match self {
            Self::Str(s) => std::slice::from_ref(s),
            Self::Vec(v) => v,
        }
    }
}


impl From<StrOrVec> for Vec<String> {
    #[inline]
    fn from(s: StrOrVec) -> Vec<String> {
        match s {
            StrOrVec::Str(s) => vec![s],
            StrOrVec::Vec(v) => v,
        }
    }
}

impl AsMut<Vec<String>> for StrOrVec {
    fn as_mut(&mut self) -> &mut Vec<String> {
        match self {
            Self::Str(_) => {
                let val = std::mem::replace(self, StrOrVec::Str(String::new()));
                *self = StrOrVec::Vec(vec![match val {
                    StrOrVec::Str(s) => s,
                    _ => unreachable!(),
                }]);
                match self {
                    StrOrVec::Vec(v) => v,
                    _ => unreachable!(),
                }
            },
            Self::Vec(v) => v,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
pub enum StrOrNum {
    Str(String),
    Num(i64),
}

pub struct VetVersionRef<'a> {
    pub version: &'a str,
    pub git_rev: Option<&'a str>,
}

impl<'a> VetVersionRef<'a> {
    fn new(s: &'a str) -> Self {
        let (version, git_rev) = s.split_once("@git:").map(|(v, g)| (v, Some(g))).unwrap_or((s, None));
        Self { version, git_rev }
    }
}

impl fmt::Display for VetVersionRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.version)?;
        if let Some(rev) = self.git_rev {
            f.write_str("@git:")?;
            f.write_str(rev)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Audit {
    pub aggregated_from: Option<String>,
    pub version: Option<String>,
    pub delta: Option<String>,
    pub violation: Option<VersionReq>,
    pub criteria: StrOrVec,
    pub who: Option<StrOrVec>,
    pub notes: Option<String>,
}

impl Audit {
    // make key with all semantically important fields except criteria
    pub fn review_key_without_criteria(&self, crate_name: &str) -> String {
        let mut w = self.who.iter().flat_map(|s| s.as_ref().iter().map(|s| s.as_str())).collect::<Vec<_>>();
        w.sort_unstable();
        let mut k = w.join("|");
        k.reserve(100 + crate_name.len());
        k.push_str_in_cap(crate_name);
        k.push_ascii_in_cap(b'+');
        k.push_str(self.notes.as_deref().unwrap_or_default());
        k.push_ascii(b';');
        k.push_str(self.version.as_deref().unwrap_or_default());
        k.push_str(self.delta.as_deref().unwrap_or_default());
        k.push_ascii(b'v');
        k.push_str(&self.violation.as_ref().map(|v| v.to_string()).unwrap_or_default());
        k
    }

    pub fn delta(&self) -> Option<(VetVersionRef, VetVersionRef)> {
        self.delta.as_deref().and_then(|d| {
            let (from, to) = d.split_once("->")?;
            Some((VetVersionRef::new(from.trim_end()), VetVersionRef::new(to.trim_start())))
        })
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct WildcardAudit {
    pub who: Option<StrOrVec>,
    pub criteria: StrOrVec,
    pub user_id: StrOrNum,
    pub start: Option<String>,
    pub end: Option<String>,
    pub renew: Option<bool>,
    pub notes: Option<String>,
    pub aggregated_from: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Trusted {
    pub criteria: StrOrVec,
    pub user_id: StrOrNum,
    pub start: Option<String>,
    pub end: Option<String>,
    pub notes: Option<String>,
    pub aggregated_from: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Criterion {
    pub description: Option<String>,
    pub description_url: Option<String>,
    pub implies: Option<StrOrVec>,
    pub aggregated_from: Option<String>,
}

#[derive(Debug, Clone, Hash, Eq, PartialEq, serde::Deserialize)]
#[serde(transparent)]
pub struct CrateName(
    #[serde(deserialize_with = "u")]
    pub UniCase<String>
);

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct AuditsFile {
    #[serde(default)]
    pub criteria: HashMap<String, Criterion>,

    #[serde(default)]
    pub wildcard_audits: HashMap<CrateName, Vec<WildcardAudit>>,

    #[serde(default)]
    pub audits: HashMap<CrateName, Vec<Audit>>,

    #[serde(default)]
    pub trusted: HashMap<CrateName, Vec<Trusted>>,
}


fn u<'de, D>(deserializer: D) -> Result<UniCase<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: String = serde::Deserialize::deserialize(deserializer)?;
    Ok(UniCase::new(value))
}

#[derive(Debug, Clone)]
pub struct AuditSource {
    pub name: String,
    pub url: String,
    pub audits: AuditsFile,
}

impl AuditSource {
    pub fn view_url(&self) -> &str {
        // weird google repo
        self.url.strip_suffix("?format=TEXT").unwrap_or(&self.url)
    }

    pub fn host(&self) -> &str {
        self.url.strip_prefix("https://").unwrap_or(&self.url).split('/').next().unwrap()
    }

    /// username, repo
    pub fn github_repo(&self) -> Option<(&str, &str)> {
        let mut parts = self.url
            .strip_prefix("https://raw.githubusercontent.com/")?
            .split('/');
        Some((parts.next()?, parts.next()?))
    }
}

#[derive(Debug, Clone)]
pub struct Review<'a> {
    pub crate_name: &'a str,
    pub src: &'a AuditSource,
    pub audit: AuditKind<'a>,
}

impl<'a> Review<'a> {
    pub fn criteria(&self) -> &[String] {
        match self.audit {
            AuditKind::Audit(a) => a.criteria.as_ref(),
            AuditKind::WildcardAudit(a) => a.criteria.as_ref(),
            AuditKind::Trusted(a) => a.criteria.as_ref(),
        }
    }

    pub fn aggregated_from(&self) -> Option<&str> {
        match self.audit {
            AuditKind::Audit(a) => a.aggregated_from.as_deref(),
            AuditKind::WildcardAudit(a) => a.aggregated_from.as_deref(),
            AuditKind::Trusted(a) => a.aggregated_from.as_deref(),
        }
    }

    pub fn aggregated_from_host(&self) -> Option<&str> {
        let url = self.aggregated_from()?;
        if let Some(gh) = url.strip_prefix("https://raw.githubusercontent.com/") {
            // second slash
            if let Some((pos, _)) = gh.bytes().enumerate().filter(|&(_, c)| c == b'/').nth(1) {
                return Some(&gh[..pos]);
            }
        }
        let url = url.strip_prefix("https://").unwrap_or(url);
        let url = url.split('/').next()?;

        let known_host = match self.src.github_repo() {
            Some(("google", _)) => Some(".googlesource.com"),
            Some(("mozilla", _)) => Some(".mozilla.org"),
            _ => None,
        };
        if let Some(h) = known_host {
            return Some(url.strip_suffix(h).unwrap_or(url));
        }
        Some(url)
    }

    pub fn who(&self) -> &[String] {
        match self.audit {
            AuditKind::Audit(a) => a.who.as_ref().map(|w| w.as_ref()).unwrap_or_default(),
            AuditKind::WildcardAudit(a) => a.who.as_ref().map(|w| w.as_ref()).unwrap_or_default(),
            AuditKind::Trusted(a) => match &a.user_id {
                StrOrNum::Str(s) => std::slice::from_ref(s),
                StrOrNum::Num(_) => &[],
            },
        }
    }

    pub fn delta(&self) -> Option<(VetVersionRef, VetVersionRef)> {
        if let AuditKind::Audit(a) = self.audit {
            a.delta()
        } else { None }
    }

    pub fn start(&self) -> Option<&str> {
        match self.audit {
            AuditKind::Audit(_) => None,
            AuditKind::WildcardAudit(a) => a.start.as_deref(),
            AuditKind::Trusted(a) => a.start.as_deref(),
        }
    }

    pub fn end(&self) -> Option<&str> {
        match self.audit {
            AuditKind::Audit(_) => None,
            AuditKind::WildcardAudit(a) => a.end.as_deref(),
            AuditKind::Trusted(a) => a.end.as_deref(),
        }
    }

    pub fn version(&self) -> Option<VetVersionRef> {
        match self.audit {
            AuditKind::Audit(a) => {
                a.version.as_deref().map(VetVersionRef::new).or_else(|| a.delta().map(|d| d.1))
            },
            AuditKind::WildcardAudit(_) |
            AuditKind::Trusted(_) => None,
        }
    }

    pub fn notes(&self) -> Option<&str> {
        match self.audit {
            AuditKind::Audit(a) => a.notes.as_deref(),
            AuditKind::WildcardAudit(a) => a.notes.as_deref(),
            AuditKind::Trusted(a) => a.notes.as_deref(),
        }
    }

    pub fn violation(&self) -> Option<&VersionReq> {
        if let AuditKind::Audit(a) = self.audit {
            a.violation.as_ref()
        } else { None }
    }

    pub fn is_wildcard_trust(&self) -> bool {
        matches!(self.audit, AuditKind::WildcardAudit(_) | AuditKind::Trusted(_))
    }

    pub fn audit_type_label(&self) -> &str {
        match self.audit {
            AuditKind::Audit(a) => if a.violation.is_some() { "Rejected" } else { "Audited" },
            AuditKind::WildcardAudit(_) => "Self-approved",
            AuditKind::Trusted(_) => "Trusted without checking",
        }
    }
}

#[derive(Debug, Clone)]
pub enum AuditKind<'a> {
    Audit(&'a Audit),
    WildcardAudit(&'a WildcardAudit),
    Trusted(&'a Trusted),
}

#[derive(Debug, Clone)]
pub struct AuditSources {
    pub all: Vec<AuditSource>,
}

impl AuditSources {
    pub fn for_crate(&self, name: &str) -> Vec<Review<'_>> {
        let iname = CrateName(UniCase::new(name.into()));
        let mut out = vec![];

        for src in &self.all {
            if let Some((cname, audits)) = src.audits.audits.get_key_value(&iname) {
                for audit in audits {
                    out.push(Review {
                        crate_name: cname.0.as_str(),
                        src,
                        audit: AuditKind::Audit(audit),
                    });
                }
            }
            if let Some((cname, waudits)) = src.audits.wildcard_audits.get_key_value(&iname) {
                for audit in waudits {
                    out.push(Review {
                        crate_name: cname.0.as_str(),
                        src,
                        audit: AuditKind::WildcardAudit(audit),
                    });
                }
            }
        }

        // Unconditionally trusted crates are least useful, so use as last resort
        if out.is_empty() {
            for src in &self.all {
                if let Some((cname, taudits)) = src.audits.trusted.get_key_value(&iname) {
                    for audit in taudits {
                        out.push(Review {
                            crate_name: cname.0.as_str(),
                            src,
                            audit: AuditKind::Trusted(audit),
                        });
                    }
                }
            }
        }
        out
    }

    fn cleaned(mut self, resolve_crates_io_id: &(dyn Fn(i64) -> String + Send + Sync)) -> Self {
        for s in &mut self.all {
            // these are built-in ones and repos are not allowed to override them
            s.audits.criteria.retain(|k, _| k != "safe-to-deploy" && k != "safe-to-run");

            for c in &mut s.audits.criteria.values_mut() {
                // our UI only supports text
                if let (Some(url), None) = (&c.description_url, &c.description) {
                    if url.starts_with("https://") {
                        c.description = Some(format!("[See URL]({url})"));
                    }
                }
            }

            // Using a private crates-io ID is such a bad idea…
            for t in s.audits.trusted.values_mut().flatten() {
                if let StrOrNum::Num(id) = t.user_id {
                    t.user_id = StrOrNum::Str(resolve_crates_io_id(id));
                }
            }
            for t in &mut s.audits.wildcard_audits.values_mut().flatten() {
                if let StrOrNum::Num(id) = t.user_id {
                    t.user_id = StrOrNum::Str(resolve_crates_io_id(id));
                }
            }

            for (CrateName(crate_name), audits) in &mut s.audits.audits.iter_mut() {
                let mut tmp = HashMap::<String, &mut Audit>::default();
                tmp.reserve(audits.len());

                // for some reason there are nearly-dupe reviews that add only one criterion at a time
                for a in &mut *audits {
                    // merge criteria
                    match tmp.entry(a.review_key_without_criteria(crate_name)) {
                        Entry::Occupied(mut dupe) => {
                            let dupe = dupe.get_mut().criteria.as_mut();
                            let new_criteria = a.criteria.as_mut();
                            // this is quadratic, so don't allow DoS
                            if dupe.len() + new_criteria.len() > 20 { continue; }
                            for c in new_criteria.drain(..) {
                                if !dupe.contains(&c) {
                                    dupe.push(c);
                                }
                            }
                        },
                        Entry::Vacant(e) => {
                            e.insert(a);
                        },
                    }
                }

                // drain() in dedupe emptied these
                audits.retain(|a| {
                    !a.criteria.as_ref().is_empty()
                });

                // TODO: this should be tracking continuity for each criterion separately,
                // but safe-to-deploy is generally the best case, so this as a minimum required should be safe enough.
                let mut has_full_reviews_up_to = audits.iter()
                    .filter(|a| a.delta.is_none() && a.criteria.as_ref().iter().any(|c| c == "safe-to-deploy"))
                    .filter_map(|a| SemVer::parse(a.version.as_deref()?).ok())
                    .filter(|v| v.pre.is_empty())
                    .max();

                // Fix deltas
                audits.retain_mut(|a| {
                    if let Some((mut f, mut t)) = a.delta() {
                        let Ok(mut f_semver) = SemVer::parse(f.version) else {
                            return false;
                        };
                        let Ok(mut t_semver) = SemVer::parse(t.version) else {
                            return false;
                        };
                        let mut new_delta = None;
                        if t_semver < f_semver {
                            std::mem::swap(&mut t_semver, &mut f_semver);
                            std::mem::swap(&mut f, &mut t);
                            debug!("Fixed flipped delta in {t}->{f} {crate_name}@{}", s.name);
                            new_delta = Some(format!("{f} -> {t}"));
                        }

                        // if a delta review has a full review as a base, pretend it's a full review too
                        if let Some(max) = &has_full_reviews_up_to {
                            let not_pre = f_semver.pre.is_empty() && t_semver.pre.is_empty();
                            let from_overlaps = f_semver < *max || (f_semver == *max && f.git_rev.is_none()); // can't compare git hashes
                            if not_pre && from_overlaps && t_semver > *max && a.criteria.as_ref().iter().any(|c| c == "safe-to-deploy") {
                                debug!("found base for {f} -> {t} in {max} in {crate_name}@{}", s.name);
                                a.version = Some(t.to_string());
                                a.delta = None;
                                new_delta = None;
                                has_full_reviews_up_to = Some(t_semver);
                            }
                        }
                        if new_delta.is_some() {
                            a.delta = new_delta; // f and t were borrowed from delta
                        }
                    }
                    true
                });
            }
        }
        self
    }
}

impl Vetter {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent("lib.rs/vet")
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(10))
                .build().unwrap(),
        }
    }

    async fn fetch_text(&self, url: &str) -> Result<String, Error> {
        Ok(Box::pin(self.client.get(url).send().await?.error_for_status()?.text()).await?)
    }

    async fn fetch_audits_from_url(&self, url: &str) -> Result<AuditsFile, Error> {
        debug!("fetching vet audit from {url}");

        let data = self.fetch_text(url).await?;
        Ok(toml::from_str(&data).or_else(|e| {
            if let Some(debased) = base64::decode(&data).ok().and_then(|d| String::from_utf8(d).ok()) {
                log::warn!("worked around google vcs mystery base64 for {url}");
                toml::from_str(&debased)
            } else {
                Err(e)
            }
        }).map_err(|e| {
            log::error!("parse error {e} of {url}, data: {:#?}", toml::from_str::<toml::Value>(&data));
            e
        })?)
    }

    async fn fetch_registry_from_url(&self, url: &str) -> Result<Vec<AuditSource>, Error> {
        debug!("fetching vet registry from {url}");
        let reg: Registry = {
            let data = self.fetch_text(url).await?;
            toml::from_str(&data)?
        };
        self.fetch_registry(reg).await
    }

    async fn fetch_registry(&self, reg: Registry) -> Result<Vec<AuditSource>, Error> {
        let audits = join_all(reg.registry.into_iter().flat_map(|(name, r)| Vec::from(r.url).into_iter().map(move |url| { let name = name.clone(); async move {
            let audits = self.fetch_audits_from_url(&url).await?;
            Ok::<_, Error>(AuditSource {
                name,
                url,
                audits,
            })
        }}))).await
            .into_iter()
            .filter_map(|res| match res {
                Ok(a) => Some(a),
                Err(e) => {
                    use std::error::Error;
                    log::error!("Audit fetch failed: {e} -> {:?}", e.source()); None
                },
            })
            .collect();
        Ok(audits)
    }

    #[inline]
    pub async fn fetch_all(&self, resolve_crates_io_id: &(dyn Fn(i64) -> String + Send + Sync)) -> Result<AuditSources, Error> {
        let all = self.fetch_registry_from_url("https://raw.githubusercontent.com/bholley/cargo-vet/main/registry.toml").await?;
        // let mut googlesource = self.fetch_registry(Registry {
        //     registry: [
        //         ("chromeos".into(), AuditsUrl { url: StrOrVec::Str("https://chromium.googlesource.com/chromiumos/third_party/rust_crates/+/main/cargo-vet/audits.toml?format=TEXT".into())}),
        //         ("fuchsia".into(), AuditsUrl { url: StrOrVec::Str("https://fuchsia.googlesource.com/fuchsia/+/refs/heads/main/third_party/rust_crates/supply-chain/audits.toml?format=TEXT".into())}),
        //     ].into_iter().collect(),
        // }).await?;
        // all.append(&mut googlesource);
        Ok(AuditSources {
            all,
        }.cleaned(resolve_crates_io_id))
    }
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread")]
async fn vetload() {
    let _ = env_logger::try_init();
    use std::error::Error;
    fn is_send<T: Send>(v: T) -> T {v}
    let v = is_send(Vetter::new().fetch_all(&|_| String::new())).await.map_err(|e| {eprintln!("{}", e.source().unwrap()); e}).unwrap();
    assert!(v.all.len() > 1);
}
