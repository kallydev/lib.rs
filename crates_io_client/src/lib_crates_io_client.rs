use serde::Serialize;
use serde::de::DeserializeOwned;
pub use simple_cache::Error;
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fetcher::Fetcher;
use simple_cache::{SimpleFetchCache, TempCacheJson};

use std::path::Path;
use urlencoding::Encoded;
mod crate_deps;
mod crate_meta;
mod crate_owners;
pub use crate::crate_deps::*;
pub use crate::crate_meta::*;
pub use crate::crate_owners::*;

pub struct CratesIoClient {
    fetcher: Arc<Fetcher>,
    metacache: SimpleFetchCache,
    ownerscache: TempCacheJson<(String, CrateOwnersFile)>,
    tarballs_path: PathBuf,
    readmes: SimpleFetchCache,
}

impl CratesIoClient {
    #[inline(never)]
    pub fn new(cache_base_path: &Path) -> Result<Self, Error> {
        let fetcher = Arc::new(Fetcher::new(4));
        Ok(Self {
            metacache: SimpleFetchCache::new(cache_base_path.join("cratesiometadb.bin"), fetcher.clone(), true)?,
            ownerscache: TempCacheJson::new(cache_base_path.join("cratesioowners.bin"), fetcher.clone(), Duration::from_secs(3600 * 24 * 14))?,
            readmes: SimpleFetchCache::new(cache_base_path.join("readmes.db"), fetcher.clone(), false)?,
            tarballs_path: cache_base_path.join("tarballs"),
            fetcher,
        })
    }

    pub fn cleanup(&self) {
        let _ = self.ownerscache.save();
    }

    pub fn cache_only(&mut self, no_net: bool) -> &mut Self {
        self.ownerscache.set_cache_only(no_net);
        self.metacache.set_cache_only(no_net);
        self.readmes.set_cache_only(no_net);
        self
    }

    pub fn crate_data_url(&self, crate_name: &str, version: &str) -> String {
        // it really uses unencoded names, e.g. + is accepted, %2B is not!
        format!("https://static.crates.io/crates/{crate_name}/{crate_name}-{version}.crate")
    }

    #[inline(never)]
    pub async fn crate_data(&self, crate_name: &str, version: &str) -> Result<Vec<u8>, Error> {
        if version.is_empty() {
            return Err(Error::Other(format!("{crate_name} missing version")));
        }

        let tarball_path = self.tarballs_path.join(format!("{}/{}.crate", fs_safe(crate_name), fs_safe(version)));
        if let Ok(data) = std::fs::read(&tarball_path) {
            return Ok(data);
        }

        if self.ownerscache.cache_only() {
            return Err(Error::NotInCache);
        }

        let url = self.crate_data_url(crate_name, version);
        let data = self.fetcher.fetch(&url).await?;
        if data.len() < 10 || data[0] != 31 || data[1] != 139 {
            return Err(Error::Other(format!("Not tarball: {url}")));
        }
        let _ = std::fs::create_dir_all(tarball_path.parent().unwrap());
        std::fs::write(&tarball_path, &data)?;
        Ok(data)
    }

    #[inline(never)]
    pub async fn readme(&self, crate_name: &str, version: &str) -> Result<Option<Vec<u8>>, Error> {
        if version.is_empty() {
            return Err(Error::Other(format!("{crate_name} missing version")));
        }
        let key = format!("{crate_name}.html");
        let url = format!("https://crates.io/api/v1/crates/{}/{}/readme", Encoded(crate_name), Encoded(version));
        self.readmes.get_cached((&key, version), &url).await
    }

    pub async fn crate_meta(&self, crate_name: &str, as_of_version: &str) -> Result<Option<CrateMetaFile>, Error> {
        let url = format!("https://crates.io/api/v1/crates/{}?include=versions", Encoded(crate_name));
        self.metacache.fetch_cached_deserialized((crate_name, as_of_version), url).await
    }

    #[inline(never)]
    pub async fn crate_owners(&self, crate_name: &str, as_of_version: &str) -> Result<Option<Vec<CrateOwner>>, Error> {
        let url = format!("https://crates.io/api/v1/crates/{}/owners", Encoded(crate_name));
        let Some(mut res) = self.get_json_from::<CrateOwnersFile>(&self.ownerscache, (crate_name, as_of_version), url).await? else {
            return Ok(None);
        };

        for o in res.users.iter_mut().filter(|o| o.github_id.is_none()) {
            o.github_id = o.avatar.as_ref().and_then(|url| github_id_from_avatar_url(url));
        }
        Ok(Some(res.users))
    }

    async fn get_json_from<B: Serialize + DeserializeOwned + Clone + Send>(&self, from_cache: &TempCacheJson<(String, B)>, key: (&str, &str), url: String) -> Result<Option<B>, Error> {
        if let Some((ver, res)) = from_cache.get(key.0)?
            && (ver == key.1 || from_cache.cache_only()) {
                return Ok(Some(res));
            }

        if from_cache.cache_only() {
            return Err(Error::NotInCache);
        }

        from_cache.delete(key.0)?; // out of date

        let res = from_cache.get_json(key.0, url, |raw: B| Some((key.1.to_string(), raw))).await?;
        Ok(res.map(|(_, res)| res))
    }
}

fn github_id_from_avatar_url(avatar: &str) -> Option<u32> {
    let suffix = avatar.split(".githubusercontent.com/u/").nth(1)?;
    suffix.split('?').next()?.parse().ok()
}

fn fs_safe(name: &str) -> Cow<'_, str> {
    if name.as_bytes().iter().all(|&c| c >= b' ' && c != b'/' && c != b'\\' && c < 0x7f) {
        name.into()
    } else {
        use std::fmt::Write;
        name.as_bytes().iter().fold(String::new(), |mut s, b| { write!(&mut s, "{b:02x}").unwrap(); s }).into()
    }
}

#[test]
fn test_fallback() {
    let o = CrateOwner {
        crates_io_login: "uname".into(),
        kind: OwnerKind::User,
        url: Some("https://github.com/uname".into()),
        name: Some("John Tompkins".into()),
        avatar: Some("https://avatars.githubusercontent.com/u/42054836?v=4".into()),
        github_id: None,
        invited_at: None,
        invited_by_github_id: None,
        last_seen_at: None,
        contributor_only: true,
        not_a_person: false,
        crates_io_id: Some(9947),
    };
    assert_eq!(42054836, o.github_id().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn cratesioclient() {
    let client = CratesIoClient::new(Path::new("../data")).expect("new");

    client.crate_meta("capi", "0.0.1").await.unwrap();
    let owners = client.crate_owners("cargo-deb", "1.10.0").await.expect("crate_owners").expect("found some");
    assert_eq!(1, owners.len(), "that will fail when metadata updates");
    assert!(CratesIoClient::new(Path::new("../data")).expect("new").cache_only(true).crate_data("fail404", "999").await.is_err());
}
