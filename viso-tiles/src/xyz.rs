//! Tiles from a server by URL template — `{z}/{x}/{y}` and friends —
//! fetched through `viso-net`, kept in a [`DiskCache`] when given one, and
//! served from it while offline.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::Arc;
use std::time::Duration;

use viso_common::Reply;
use viso_net::Client;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::cache::{self, CacheEntry, DiskCache};
use crate::codec;
use crate::{Error, Result, TileFormat, TileInfo, TileJson, TileSource, run};

/// How a source counts tile rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scheme {
    /// From the north, as web maps do.
    #[default]
    Xyz,
    /// From the south, as TMS and MBTiles do.
    Tms,
}

/// A tile server addressed by URL templates. `{z}`, `{x}` and `{y}` stand
/// for the tile, `{-y}` for its row counted from the south, `{q}` for its
/// quadkey and `{s}` for one of the subdomains, chosen by tile so a tile
/// always comes from the same one. Several templates spread the load the
/// same way.
#[derive(Clone)]
pub struct XyzSource {
    client: Client,
    templates: Vec<String>,
    subdomains: Vec<String>,
    scheme: Scheme,
    info: TileInfo,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    cache: Option<Arc<DiskCache>>,
    fallback_age: Duration,
}

impl std::fmt::Debug for XyzSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XyzSource")
            .field("templates", &self.templates)
            .finish_non_exhaustive()
    }
}

impl XyzSource {
    /// A source fetching through `client` from `template`; the format is
    /// guessed from the template's extension.
    pub fn new(client: &Client, template: impl Into<String>) -> XyzSource {
        let template = template.into();
        let extension = template
            .split(['?', '#'])
            .next()
            .and_then(|path| path.rsplit('/').next())
            .and_then(|last| last.rsplit_once('.'))
            .map_or("", |(_, ext)| ext);
        let format = TileFormat::from_name(extension);
        XyzSource {
            client: client.clone(),
            subdomains: vec!["a".into(), "b".into(), "c".into()],
            scheme: Scheme::Xyz,
            info: TileInfo {
                tile_compression: if format.is_vector() {
                    codec::Compression::Unknown
                } else {
                    codec::Compression::None
                },
                format,
                ..TileInfo::default()
            },
            templates: vec![template],
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            cache: None,
            fallback_age: Duration::from_secs(3600),
        }
    }

    /// The server a TileJSON document describes.
    pub fn from_tilejson(client: &Client, tilejson: &TileJson) -> Result<XyzSource> {
        let first = tilejson
            .tiles
            .first()
            .ok_or_else(|| Error::format("the TileJSON lists no tile URLs"))?;
        let mut source = XyzSource::new(client, first.clone());
        source.templates = tilejson.tiles.clone();
        source.scheme = tilejson.scheme;
        let format = if tilejson.info.format == TileFormat::Unknown {
            source.info.format.clone()
        } else {
            tilejson.info.format.clone()
        };
        source.info = TileInfo {
            format,
            tile_compression: source.info.tile_compression,
            ..tilejson.info.clone()
        };
        Ok(source)
    }

    /// The names `{s}` takes; `a`, `b` and `c` unless set.
    pub fn subdomains<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.subdomains = names.into_iter().map(Into::into).collect();
        self
    }

    pub fn scheme(mut self, scheme: Scheme) -> Self {
        self.scheme = scheme;
        self
    }

    /// The zooms the server has: tiles outside them are not asked for.
    pub fn zooms(mut self, min: u8, max: u8) -> Self {
        self.info.min_zoom = min;
        self.info.max_zoom = max;
        self
    }

    /// Everything the source says about its tiles.
    pub fn with_info(mut self, info: TileInfo) -> Self {
        self.info = info;
        self
    }

    /// Keeps tiles in `cache`, and answers from it while fresh or offline.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn cache(mut self, cache: Arc<DiskCache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// How long a tile stays fresh when the server says nothing about it.
    pub fn fallback_age(mut self, age: Duration) -> Self {
        self.fallback_age = age;
        self
    }

    /// The URL of tile `z/x/y`.
    pub fn url(&self, z: u8, x: u32, y: u32) -> String {
        let pick = (x as usize).wrapping_add(y as usize);
        let template = &self.templates[pick % self.templates.len()];
        let n = 1u32 << z;
        let row = match self.scheme {
            Scheme::Xyz => y,
            Scheme::Tms => n - 1 - y,
        };
        let mut url = template
            .replace("{z}", &z.to_string())
            .replace("{x}", &x.to_string())
            .replace("{y}", &row.to_string())
            .replace("{-y}", &(n - 1 - y).to_string());
        if url.contains("{q}") {
            url = url.replace("{q}", &quadkey(z, x, y));
        }
        if url.contains("{s}") && !self.subdomains.is_empty() {
            url = url.replace("{s}", &self.subdomains[pick % self.subdomains.len()]);
        }
        url
    }

    fn wanted(&self, z: u8, x: u32, y: u32) -> bool {
        if z < self.info.min_zoom || z > self.info.max_zoom || z > 30 {
            return false;
        }
        if x >= 1 << z || y >= 1 << z {
            return false;
        }
        match self.info.bounds {
            Some(bounds) => {
                let tile = crate::tile_id::tile_bounds(z, x, y);
                tile.west < bounds.east
                    && tile.east > bounds.west
                    && tile.south < bounds.north
                    && tile.north > bounds.south
            }
            None => true,
        }
    }

    fn fetch(&self, z: u8, x: u32, y: u32, unpack: bool) -> Reply<Option<Vec<u8>>> {
        if !self.wanted(z, x, y) {
            return Reply::ready(Ok(None));
        }
        let this = self.clone();
        run::spawn(async move {
            let data = this.load(this.url(z, x, y)).await?;
            match data {
                Some(data) if unpack => {
                    codec::decompress(data, codec::Compression::Unknown).map(Some)
                }
                other => Ok(other),
            }
        })
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    async fn load(&self, url: String) -> Result<Option<Vec<u8>>> {
        let response = self
            .client
            .get(&url)
            .validate_status(|s| (200..300).contains(&s) || matches!(s, 404 | 410))
            .send()
            .await?;
        match response.status() {
            204 | 404 | 410 => Ok(None),
            _ => Ok(Some(response.bytes().await?)),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    async fn load(&self, url: String) -> Result<Option<Vec<u8>>> {
        let Some(cache) = self.cache.clone() else {
            return self.request(&url, None).await.map(|(data, _)| data);
        };
        let key = url.clone();
        let reading = cache.clone();
        let stored = run::blocking(move || reading.get(&key)).await?;
        let now = cache::now();
        if let Some(entry) = &stored
            && entry.is_fresh(now)
        {
            return Ok((!entry.missing).then(|| entry.body.clone()));
        }
        match self.request(&url, stored.as_ref()).await {
            Ok((data, Some(entry))) => {
                let key = url.clone();
                // Storing waits on the disk, not on the answer.
                run::background(move || {
                    let _ = cache.put(&key, &entry);
                });
                Ok(data)
            }
            Ok((data, None)) => Ok(data),
            // Offline, or the server failing: a stale tile beats none.
            Err(error) => match stored {
                Some(entry) if !entry.missing => Ok(Some(entry.body)),
                _ => Err(error),
            },
        }
    }

    /// Asks the server, revalidating `stored` when there is one; answers
    /// the tile and what to cache.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    async fn request(
        &self,
        url: &str,
        stored: Option<&CacheEntry>,
    ) -> Result<(Option<Vec<u8>>, Option<CacheEntry>)> {
        let mut request = self
            .client
            .get(url)
            .validate_status(|s| (200..300).contains(&s) || matches!(s, 304 | 404 | 410));
        if let Some(entry) = stored {
            if let Some(etag) = &entry.etag {
                request = request.header("If-None-Match", etag.clone());
            }
            if let Some(modified) = &entry.last_modified {
                request = request.header("If-Modified-Since", modified.clone());
            }
        }
        let response = request.send().await?;
        let status = response.status();
        let header = |name: &str| response.header(name).map(str::to_owned);
        let now = cache::now();
        let fresh_until = cache::freshness(
            header("cache-control").as_deref(),
            header("expires").as_deref(),
            header("date").as_deref(),
            header("last-modified").as_deref(),
            now,
            self.fallback_age,
        );
        let (etag, last_modified) = (header("etag"), header("last-modified"));
        match status {
            304 => {
                let mut entry = stored.cloned().unwrap_or_default();
                entry.stored_at = now;
                entry.fresh_until = fresh_until.unwrap_or(now);
                entry.etag = etag.or(entry.etag);
                entry.last_modified = last_modified.or(entry.last_modified);
                let data = (!entry.missing).then(|| entry.body.clone());
                Ok((data, Some(entry)))
            }
            204 | 404 | 410 => {
                let entry = fresh_until.map(|fresh_until| CacheEntry {
                    missing: true,
                    stored_at: now,
                    fresh_until,
                    ..CacheEntry::default()
                });
                Ok((None, entry))
            }
            _ => {
                let body = response.bytes().await?;
                let entry = fresh_until.map(|fresh_until| CacheEntry {
                    body: body.clone(),
                    etag,
                    last_modified,
                    stored_at: now,
                    fresh_until,
                    missing: false,
                });
                Ok((Some(body), entry))
            }
        }
    }
}

fn quadkey(z: u8, x: u32, y: u32) -> String {
    (1..=z)
        .rev()
        .map(|i| {
            let mask = 1u32 << (i - 1);
            let digit = u8::from(x & mask != 0) + 2 * u8::from(y & mask != 0);
            char::from(b'0' + digit)
        })
        .collect()
}

impl TileSource for XyzSource {
    fn info(&self) -> &TileInfo {
        &self.info
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        self.fetch(z, x, y, true)
    }

    fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        self.fetch(z, x, y, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_fill_in() {
        let client = Client::new();
        let source = XyzSource::new(
            &client,
            "https://{s}.tiles.test/{z}/{x}/{y}.png?k={-y}&q={q}",
        );
        assert_eq!(source.info.format, TileFormat::Png);
        assert_eq!(
            source.url(3, 1, 2),
            "https://a.tiles.test/3/1/2.png?k=5&q=021"
        );
        let tms = source.clone().scheme(Scheme::Tms);
        assert_eq!(tms.url(3, 1, 2), "https://a.tiles.test/3/1/5.png?k=5&q=021");
        assert_eq!(quadkey(0, 0, 0), "");
    }
}
