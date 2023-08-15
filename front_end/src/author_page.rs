use ahash::HashMap;
use ahash::HashMapExt;
use chrono::prelude::*;
use crate::Page;
use crate::url_domain;
use futures::future::join_all;
use futures::stream::StreamExt;
use kitchen_sink::ABlockReason;
use kitchen_sink::ArcRichCrateVersion;
use kitchen_sink::CrateOwner;
use kitchen_sink::CrateOwnerRow;
use kitchen_sink::CrateOwners;
use kitchen_sink::CResult;
use kitchen_sink::KitchenSink;
use kitchen_sink::Org;
use kitchen_sink::OwnerKind;
use kitchen_sink::RichAuthor;
use kitchen_sink::Rustacean;
use kitchen_sink::SocialAccount;
use kitchen_sink::User;
use kitchen_sink::UserType;
use log::error;
use smartstring::alias::String as SmolStr;
use std::borrow::Cow;
use std::cmp::Ordering;
use url::Url;

pub struct OwnedCrate {
    pub krate: ArcRichCrateVersion,
    pub dl: u32,
    pub ownership: CrateOwnerRow,
    pub all_owners: Vec<CrateOwner>,
}

/// Data sources used in `author.rs.html`
pub struct AuthorPage<'a> {
    pub(crate) aut: &'a RichAuthor,
    pub(crate) founder_crates: Vec<OwnedCrate>,
    pub(crate) member_crates: Vec<OwnedCrate>,
    pub(crate) orgs: Vec<Org>,
    pub(crate) social: Vec<SocialAccount>,
    pub(crate) joined: Option<DateTime<Utc>>,
    pub(crate) founder_total: usize,
    pub(crate) member_total: usize,
    pub(crate) keywords: Vec<SmolStr>,
    pub(crate) collab: Vec<User>,
    pub(crate) rustacean: Option<Rustacean>,
    // If Some, it's banned
    pub(crate) blocklist_reason: Option<&'a ABlockReason>,
    pub(crate) two_factor_authentication: Option<bool>,
    pub(crate) banned: bool,
    pub(crate) must_hide_data: bool,
}

impl<'a> AuthorPage<'a> {
    pub(crate) async fn new(aut: &'a RichAuthor, rows: Vec<CrateOwnerRow>, kitchen_sink: &'a KitchenSink) -> CResult<AuthorPage<'a>> {
        let rustacean = kitchen_sink.rustacean_for_github_login(&aut.github.login);

        let orgs = kitchen_sink.user_github_orgs(&aut.github.login).await?;
        let orgs = futures::stream::iter(orgs.unwrap_or_default()).map(|org| async move {
            kitchen_sink.github_org(&org.login).await
                .map_err(|e| error!("org: {} {e}", &org.login))
                .ok().and_then(|x| x)
        })
        .buffered(8)
        .filter_map(|c| async move {c})
        .collect().await;
        let joined = rows.iter().filter_map(|row| row.invited_at).min();

        let social = kitchen_sink.github_social(&aut.github.login).await.unwrap_or_default();

        let (mut founder, mut member): (Vec<_>, Vec<_>) = rows.into_iter().partition(|c| c.invited_by_github_id.is_none());
        let founder_total = founder.len();
        let member_total = member.len();
        founder.sort_unstable_by(|a, b| b.latest_release.cmp(&a.latest_release));
        founder.truncate(200);

        member.sort_unstable_by(|a, b| b.crate_ranking.partial_cmp(&a.crate_ranking).unwrap_or(Ordering::Equal));
        member.truncate(200);

        let (founder_crates, member_crates) = futures::join!(
            Self::look_up(kitchen_sink, founder),
            Self::look_up(kitchen_sink, member),
        );

        // Most common keywords
        let mut keywords = HashMap::new();
        let now = Utc::now();
        // Most collaborated with
        let mut collab = HashMap::new();
        for OwnedCrate { krate, ownership, all_owners, .. } in founder_crates.iter().chain(member_crates.iter()) {
            for (i, k) in krate.keywords().iter().enumerate() {
                // take first(-ish) keyword from each crate to avoid one crate taking most
                *keywords.entry(k).or_insert(0.) += (ownership.crate_ranking + 0.5) / (i + 2) as f32;
            }

            if let Some(the_owner) = all_owners.iter().find(|o| o.github_id == Some(aut.github.id)) {
                let owner_since = the_owner.invited_at.unwrap_or(ownership.oldest_release);
                let oldest = all_owners.iter().filter_map(|o| o.invited_at).min()
                    .unwrap_or(ownership.oldest_release).min(ownership.oldest_release);
                // max discounts young crates
                let crates_age = now.signed_duration_since(oldest).num_days().max(30 * 6) as f32;
                let own_days = now.signed_duration_since(owner_since).num_days();
                for other in all_owners {
                    if other.not_a_person || other.kind != OwnerKind::User || other.github_id == Some(aut.github.id) {
                        continue;
                    }
                    let Some(other_invited_at) = other.invited_at else { continue };
                    // How long co-owned together, relative to crate's age
                    let overlap = now.signed_duration_since(other_invited_at).num_days().min(own_days) as f32 / crates_age;
                    let relationship = if the_owner.invited_by_github_id == other.github_id {4.}
                        else if other.invited_by_github_id == the_owner.github_id {3.} else {1.};
                    collab.entry(other.github_id).or_insert((0., &other.crates_io_login)).0 += (ownership.crate_ranking + 0.5) * overlap * relationship;
                }
            }
        }
        let num_keywords = (1 + founder_total / 2 + member_total / 3).max(2).min(7);
        let mut keywords: Vec<_> = keywords.into_iter().collect();
        keywords.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        let keywords: Vec<_> = keywords.into_iter().take(num_keywords).map(|(k, _)| k.clone()).collect();

        let mut collab: Vec<_> = collab.into_values().collect();
        collab.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let collab: Vec<_> = join_all(collab.into_iter().take(100).map(|(_, login)| async move {
            kitchen_sink.user_by_github_login(login).await.map_err(|e| error!("{login}: {e}")).ok().and_then(|x| x)
        })).await.into_iter().flatten().collect();

        let blocklist_reason = kitchen_sink.crates_io_login_on_blocklist(&aut.github.login);

        Ok(Self {
            founder_crates, member_crates,
            founder_total, member_total,
            aut,
            orgs,
            social,
            joined,
            keywords,
            collab,
            rustacean,
            banned: blocklist_reason.map_or(false, |b| matches!(b, ABlockReason::Banned(..))),
            must_hide_data: blocklist_reason.map_or(false, |b| matches!(b, ABlockReason::Hidden(..))),
            blocklist_reason,
            two_factor_authentication: aut.github.two_factor_authentication,
        })
    }

    async fn look_up(kitchen_sink: &KitchenSink, rows: Vec<CrateOwnerRow>) -> Vec<OwnedCrate> {
        futures::stream::iter(rows.into_iter())
            .map(|ownership| async move {
                let krate = kitchen_sink.rich_crate_version_async(&ownership.origin).await.map_err(|e| error!("{e}")).ok()?;
                let dl = kitchen_sink.downloads_per_month(&ownership.origin).await.map_err(|e| error!("{e}")).ok()?.unwrap_or(0) as u32;
                let all_owners = kitchen_sink.crate_owners(&ownership.origin, CrateOwners::All).await
                    .map_err(|e| error!("author collab: {:?} {e}", ownership.origin)).unwrap_or_default();
                Some(OwnedCrate {krate, dl, ownership, all_owners })
            })
            .buffered(8)
            .filter_map(|f| async move {f})
            .collect().await
    }

    pub(crate) fn name(&self) -> Option<&str> {
        let gh_name = self.aut.name();
        if !gh_name.eq_ignore_ascii_case(self.login()) {
            return Some(gh_name);
        }
        self.rustacean.as_ref().and_then(|r| r.name.as_deref())
    }

    fn github_mastodon_link(&self) -> Option<(Cow<str>, Cow<str>)> {
        let s = self.social.iter().find(|i| i.provider == "mastodon")?;
        let url = Url::parse(&s.url).ok()?;
        let host = url.host_str()?;
        let user = url.path().trim_matches('/').trim_start_matches('@');

        Some((s.url.as_str().into(), format!("@{user}@{host}").into()))
    }

    /// URL, label
    pub(crate) fn mastodon_link(&self) -> Option<(Cow<str>, Cow<str>)> {
        if let Some(l) = self.github_mastodon_link() {
            return Some(l);
        }
        self.rustacean.as_ref()?.mastodon().map(|(url, label)| (url.into(), label.into()))
    }

    pub(crate) fn forum_link(&self) -> Option<(String, &str)> {
        self.rustacean
            .as_ref()
            .and_then(|r| r.discourse.as_deref())
            .map(|t| t.trim_start_matches('@'))
            .filter(|t| !t.is_empty())
            .map(|t| (format!("https://users.rust-lang.org/u/{t}"), t))
    }

    /// `(url, label)`
    pub(crate) fn homepage_link(&self) -> Option<(&str, Cow<'_, str>)> {
        let url = self.aut.github.blog.as_deref()
            .or_else(|| self.rustacean.as_ref().and_then(|r| r.website.as_deref()))
            .or_else(|| self.rustacean.as_ref().and_then(|r| r.blog.as_deref()))
            .or_else(|| self.social.iter().find(|r| r.provider == "generic").map(|r| r.url.as_str()));
        if let Some(url) = url {
            if url.starts_with("https://") || url.starts_with("http://") {
                let label = url_domain(url)
                    .map(|host| {
                        format!("Home ({host})").into()
                    })
                    .unwrap_or_else(|| "Homepage".into());
                return Some((url, label));
            }
        }
        None
    }

    pub(crate) fn joined_github(&self) -> Option<DateTime<FixedOffset>> {
        if let Some(d) = &self.aut.github.created_at {
            DateTime::parse_from_rfc3339(d).ok()
        } else {
            None
        }
    }

    pub(crate) fn org_name(org: &Org) -> &str {
        if let Some(name) = &org.name {
            if name.eq_ignore_ascii_case(&org.login) {
                return name;
            }
        }
        &org.login
    }

    pub(crate) fn format_month(date: &DateTime<Utc>) -> String {
        date.format("%b %Y").to_string()
    }

    pub(crate) fn is_org(&self) -> bool {
        self.aut.github.user_type == UserType::Org
    }

    pub(crate) fn login(&self) -> &str {
        &self.aut.github.login
    }

    pub(crate) fn github_url(&self) -> String {
        format!("https://github.com/{}", self.aut.github.login)
    }

    pub(crate) fn page(&self) -> Page {
        Page {
            title: format!("@{}'s Rust crates", self.login()),
            critical_css_data: Some(include_str!("../../style/public/author.css")),
            critical_css_dev_url: Some("/author.css"),
            noindex: self.joined.is_none() || self.blocklist_reason.is_some(),
            ..Default::default()
        }
    }
}
