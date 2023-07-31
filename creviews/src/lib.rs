use crev_lib::ProofStore;
use crev_data::Id;
use crev_data::proof::ContentExt;
use crev_data::proof::content::CommonOps;
pub use crev_data::proof::Date;
pub use crev_data::Level;
pub use crev_data::Rating;
pub use crev_data::Version;
use crev_lib::{Error, Local};
use log::{debug, warn, error};

pub mod security;

pub mod vet;

pub struct Creviews {
    crev_local: Local,
}

impl Creviews {
    pub fn new() -> Result<Self, Error> {
        let local = Local::auto_create_or_open()
            .map_err(|e| { error!("crev fail {e}"); e})?;
        debug!("crev opened at u={} p={}", local.user_dir_path().display(), local.user_proofs_path().display());
        Ok(Self { crev_local: local })
    }

    pub fn setup(&self) -> Result<(), Error> {
        if self.crev_local.get_current_userid().is_err() {
            warn!("no identity in crev, making new");
            let locked_id = self.crev_local.generate_id(None, false, || Ok(String::new()))?;
            let unlocked = locked_id.to_unlocked("")?;
            let draft = self.crev_local.build_trust_proof(&unlocked.id, vec![
                Id::crevid_from_str("u29pQAWxKpw1aLrmramSI9CiN8MQflnsFwo_b3leURY")?,
                Id::crevid_from_str("Cp62JH-iG2VWsrPVHauh-zKH-S1lv9WJmPd_m7KFjUI")?,
                Id::crevid_from_str("vfFGLngrNij8Mtla7J0RfdSmQqM4meJFZ128_04L780")?,
            ], crev_data::TrustLevel::High, vec![])?;
            debug!("crev adding root trust {draft:?}");
            self.crev_local.insert(&draft.sign_by(&unlocked)?)?;
            self.update()?;
        }
        Ok(())
    }

    pub fn update(&self) -> Result<(), Error> {
        debug!("fetching all creviews");
        self.crev_local.fetch_all()
            .map_err(|e| {error!("crev {e}"); e})
    }

    pub fn reviews_for_crate(&self, crate_name: &str) -> Result<Vec<Review>, Error> {
        let db = self.crev_local.load_db()?;

        let mut reviews: Vec<_> = db.get_pkg_reviews_for_name("https://crates.io", crate_name).map(|r| {
            let (thoroughness, understanding, rating) = r
                .review().map_or_else(|| (Level::None, Level::None, Rating::Neutral), |r| (r.thoroughness, r.understanding, r.rating));

            let from = r.from();
            let mut issues = Vec::new();
            for a in &r.advisories {
                issues.push(ReviewIssue {
                    ids: a.ids.clone(),
                    comment_markdown: a.comment.clone(),
                    severity: a.severity,
                });
            }
            for a in &r.issues {
                issues.push(ReviewIssue {
                    ids: vec![a.id.clone()],
                    comment_markdown: a.comment.clone(),
                    severity: a.severity,
                });
            }

            Review {
                author_id: from.id.to_string(),
                author_url: db.lookup_url(&from.id).verified().map(|u| u.url.to_string()),
                unmaintained: r.flags.unmaintained,
                version: r.package.id.version.clone(),
                thoroughness,
                understanding,
                rating,
                comment_markdown: r.comment.clone(),
                date: r.common.date,
                issues,
            }
        }).collect();

        reviews.sort_unstable_by(|a, b| b.author_url.is_some().cmp(&a.author_url.is_some())
            .then(b.version.cmp(&a.version))
            .then_with(|| b.date.cmp(&a.date)));

        Ok(reviews)
    }
}

pub struct Review {
    pub author_id: String,
    pub author_url: Option<String>,
    pub unmaintained: bool,
    pub version: Version,
    pub thoroughness: Level,
    pub understanding: Level,
    pub rating: Rating,
    pub comment_markdown: String,
    pub date: Date,
    pub issues: Vec<ReviewIssue>,
}

pub struct ReviewIssue {
    pub ids: Vec<String>,
    pub severity: Level,
    pub comment_markdown: String,
}

#[test]
fn smoke_test() {
    let c = Creviews::new().unwrap();
    let r = c.reviews_for_crate("rgb").unwrap();
    assert!(r.len() > 1);
}
