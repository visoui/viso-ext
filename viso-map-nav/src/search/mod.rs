//! Place search: names, other names and addresses as words, with the
//! last word of a query completed as typed, kinds of place asked for by
//! everyday words, and results ranked by how well they match, how
//! important the place is and how near.
//!
//! Places are numbered by importance, most important first, so every
//! list of places a word leads to is in rank order: the first entries are
//! the best candidates, and a list can be cut short. Lists are stored as
//! varint gaps; each place also keeps the words it has, to check a
//! candidate against every word of the query, and a grid finds places
//! near a point.

mod category;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::fmt::{self, FormatError, Reader, Strings, Writer, get_varint, put_varint};
use crate::geo::{self, LonLat};
use crate::text::{self, ends_in_word, normalize, tokens, within_edits};

pub use category::{Category, categories, category};

const MAGIC: [u8; 4] = *b"VMNS";
const VERSION: u32 = 2;
const NONE: u32 = u32::MAX;
const NO_CATEGORY: u16 = u16::MAX;

/// How a word is part of a place.
const FIELD_NAME: u32 = 0;
const FIELD_OTHER_NAME: u32 = 1;
const FIELD_ADDRESS: u32 = 2;

/// A place to index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub name: String,
    /// Names in other languages, old names, short names.
    pub other_names: Vec<String>,
    /// Its kind, as an OpenStreetMap tag `key=value`.
    pub category: Option<String>,
    pub position: LonLat,
    /// 0 to 1: a capital near 1, a bench near 0.
    pub importance: f32,
    /// Where it is, shown with it and searched.
    pub address: Address,
}

/// A place's address, from the street down to the country, each part
/// where known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Address {
    pub street: Option<String>,
    pub housenumber: Option<String>,
    pub postcode: Option<String>,
    /// The part of the city: a borough, a quarter.
    pub district: Option<String>,
    /// The city, town or village.
    pub city: Option<String>,
    /// The state, province or region.
    pub region: Option<String>,
    pub country: Option<String>,
}

impl Address {
    pub fn is_empty(&self) -> bool {
        self.searched().iter().all(|p| p.is_none())
            && self.region.is_none()
            && self.country.is_none()
    }

    /// The parts searched for: those a query names a place by, so a
    /// region's or country's name does not find all of it.
    fn searched(&self) -> [&Option<String>; 5] {
        [
            &self.street,
            &self.housenumber,
            &self.postcode,
            &self.district,
            &self.city,
        ]
    }
}

/// One line: street and number, district, postcode and city; or, for a
/// place with none of those, its region and country.
impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let join = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => Some(format!("{a} {b}")),
            (a, b) => a.clone().or(b.clone()),
        };
        let mut parts = [
            join(&self.street, &self.housenumber),
            self.district.clone(),
            join(&self.postcode, &self.city),
        ];
        if parts.iter().all(Option::is_none) {
            parts = [self.region.clone(), self.country.clone(), None];
        }
        let mut first = true;
        for p in parts.iter().flatten() {
            if !first {
                f.write_str(", ")?;
            }
            f.write_str(p)?;
            first = false;
        }
        Ok(())
    }
}

/// Address parts a place shares with others, stored once.
const AREA_PARTS: usize = 5;

/// Builds a [`SearchIndex`]. Each place is taken apart as it is added:
/// its words and shared texts interned, the rest kept compact, so a
/// country's millions of places fit.
pub struct SearchBuilder {
    docs: Vec<Doc>,
    /// Per place, its words as `word << 2 | field`, best field first.
    doc_words: Vec<u32>,
    /// Words by their provisional id, and the ids by word.
    words: Vec<Box<str>>,
    word_ids: HashMap<Box<str>, u32>,
    /// Streets, numbers and area parts, each once.
    texts: Strings,
    shared: HashMap<Box<str>, u32>,
    areas: Vec<u32>,
    area_ids: HashMap<[u32; AREA_PARTS], u32>,
    categories: Vec<Box<str>>,
    category_ids: HashMap<Box<str>, u32>,
}

/// A place as the builder keeps it.
struct Doc {
    name: Box<str>,
    lon: i32,
    lat: i32,
    importance: f32,
    category: u32,
    street: u32,
    number: u32,
    area: u32,
    /// Where its words start in `doc_words`.
    words: u32,
}

fn intern(ids: &mut HashMap<Box<str>, u32>, list: &mut impl FnMut(&str) -> u32, s: &str) -> u32 {
    if let Some(&id) = ids.get(s) {
        return id;
    }
    let id = list(s);
    ids.insert(s.into(), id);
    id
}

impl Default for SearchBuilder {
    fn default() -> SearchBuilder {
        SearchBuilder {
            docs: Vec::new(),
            doc_words: Vec::new(),
            words: Vec::new(),
            word_ids: HashMap::new(),
            texts: Strings::new(),
            shared: HashMap::new(),
            areas: Vec::new(),
            area_ids: HashMap::new(),
            categories: Vec::new(),
            category_ids: HashMap::new(),
        }
    }
}

impl SearchBuilder {
    pub fn new() -> SearchBuilder {
        SearchBuilder::default()
    }

    pub fn add(&mut self, place: Place) {
        if place.name.trim().is_empty() {
            return;
        }
        let words_start = self.doc_words.len();
        let add_word = |b: &mut SearchBuilder, word: &str, field: u32| {
            let words = &mut b.words;
            let id = intern(
                &mut b.word_ids,
                &mut |w| {
                    words.push(w.into());
                    (words.len() - 1) as u32
                },
                word,
            );
            b.doc_words.push(id << 2 | field);
        };
        let mut names = vec![(place.name.as_str(), FIELD_NAME)];
        names.extend(
            place
                .other_names
                .iter()
                .map(|o| (o.as_str(), FIELD_OTHER_NAME)),
        );
        for (name, field) in names {
            let t = tokens(name);
            // "Monte-Carlo" is also found as "montecarlo".
            if t.len() > 1 && t.len() <= 4 && !t.iter().any(|w| w.chars().any(text::is_cjk)) {
                add_word(self, &t.concat(), FIELD_OTHER_NAME);
            }
            for w in &t {
                add_word(self, w, field);
            }
        }
        for part in place.address.searched().into_iter().flatten() {
            for w in tokens(part) {
                add_word(self, &w, FIELD_ADDRESS);
            }
        }
        // Each word once, in its best field.
        let mine = &mut self.doc_words[words_start..];
        mine.sort_unstable();
        let mut kept = words_start;
        for k in words_start..self.doc_words.len() {
            let w = self.doc_words[k];
            if kept == words_start || self.doc_words[kept - 1] >> 2 != w >> 2 {
                self.doc_words[kept] = w;
                kept += 1;
            }
        }
        self.doc_words.truncate(kept);

        let texts = &mut self.texts;
        let mut shared = |s: &Option<String>| -> u32 {
            match s {
                None => NONE,
                Some(s) => intern(&mut self.shared, &mut |s| texts.push(s), s),
            }
        };
        let a = &place.address;
        let street = shared(&a.street);
        let number = shared(&a.housenumber);
        let area = [&a.postcode, &a.district, &a.city, &a.region, &a.country].map(shared);
        let area = if area == [NONE; AREA_PARTS] {
            NONE
        } else {
            let areas = &mut self.areas;
            *self.area_ids.entry(area).or_insert_with(|| {
                areas.extend_from_slice(&area);
                (areas.len() / AREA_PARTS - 1) as u32
            })
        };
        let category = match &place.category {
            None => NONE,
            Some(c) => {
                let categories = &mut self.categories;
                intern(
                    &mut self.category_ids,
                    &mut |c| {
                        categories.push(c.into());
                        (categories.len() - 1) as u32
                    },
                    c,
                )
            }
        };
        let (lon, lat) = place.position.to_e7();
        self.docs.push(Doc {
            name: place.name.into(),
            lon,
            lat,
            importance: place.importance,
            category,
            street,
            number,
            area,
            words: words_start as u32,
        });
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// The words of the place added `k`th.
    fn words_of(&self, k: usize) -> &[u32] {
        let end = self
            .docs
            .get(k + 1)
            .map_or(self.doc_words.len(), |d| d.words as usize);
        &self.doc_words[self.docs[k].words as usize..end]
    }

    pub fn build(mut self) -> SearchIndex {
        // Places by importance, most important first.
        let mut order: Vec<u32> = (0..self.docs.len() as u32).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.docs[a as usize], &self.docs[b as usize]);
            b.importance
                .total_cmp(&a.importance)
                .then_with(|| a.name.cmp(&b.name))
        });
        let n = order.len();
        // Words and categories in sorted order, and each provisional id's
        // place in it.
        let sorted_ids = |list: &[Box<str>]| -> (Vec<u32>, Vec<u32>) {
            let mut by_text: Vec<u32> = (0..list.len() as u32).collect();
            by_text.sort_unstable_by(|&a, &b| list[a as usize].cmp(&list[b as usize]));
            let mut rank = vec![0u32; list.len()];
            for (r, &id) in by_text.iter().enumerate() {
                rank[id as usize] = r as u32;
            }
            (by_text, rank)
        };
        let (word_order, word_rank) = sorted_ids(&self.words);
        let (category_order, category_rank) = sorted_ids(&self.categories);

        let mut texts = std::mem::take(&mut self.texts);
        let mut doc_name = Vec::with_capacity(n);
        let mut doc_street = Vec::with_capacity(n);
        let mut doc_number = Vec::with_capacity(n);
        let mut doc_area = Vec::with_capacity(n);
        let mut doc_lon = Vec::with_capacity(n);
        let mut doc_lat = Vec::with_capacity(n);
        let mut doc_importance = Vec::with_capacity(n);
        let mut doc_category = Vec::with_capacity(n);
        // Forward lists as they are written; postings counted first.
        let mut fwd_start = vec![0u32];
        let mut fwd = Vec::new();
        let mut post_count = vec![0u32; self.words.len()];
        let mut mine: Vec<u32> = Vec::new();
        for &k in &order {
            let d = &self.docs[k as usize];
            doc_name.push(texts.push(&d.name));
            doc_street.push(d.street);
            doc_number.push(d.number);
            doc_area.push(d.area);
            doc_lon.push(d.lon);
            doc_lat.push(d.lat);
            doc_importance.push((d.importance.clamp(0.0, 1.0) * 255.0).round() as u8);
            doc_category.push(if d.category == NONE {
                NO_CATEGORY
            } else {
                category_rank[d.category as usize] as u16
            });
            mine.clear();
            mine.extend(
                self.words_of(k as usize)
                    .iter()
                    .map(|&w| word_rank[(w >> 2) as usize] << 2 | (w & 3)),
            );
            mine.sort_unstable();
            let mut prev = 0u32;
            for (i, &v) in mine.iter().enumerate() {
                put_varint(&mut fwd, u64::from(if i == 0 { v } else { v - prev }));
                prev = v;
                post_count[(v >> 2) as usize] += 1;
            }
            fwd_start.push(fwd.len() as u32);
        }
        // Postings: places per word, in rank order, as varint gaps.
        let mut at: Vec<u32> = Vec::with_capacity(post_count.len() + 1);
        let mut total = 0u32;
        for &c in &post_count {
            at.push(total);
            total += c;
        }
        let mut lists = vec![0u32; total as usize];
        for (doc, &k) in order.iter().enumerate() {
            for &w in self.words_of(k as usize) {
                let r = word_rank[(w >> 2) as usize] as usize;
                lists[at[r] as usize] = doc as u32;
                at[r] += 1;
            }
        }
        drop(at);
        let mut dict = Strings::new();
        let mut post_start = vec![0u32];
        let mut postings = Vec::new();
        let mut from = 0usize;
        for (r, &id) in word_order.iter().enumerate() {
            dict.push(&self.words[id as usize]);
            let list = &lists[from..from + post_count[r] as usize];
            from += list.len();
            let mut prev = 0u32;
            for (i, &doc) in list.iter().enumerate() {
                put_varint(
                    &mut postings,
                    u64::from(if i == 0 { doc } else { doc - prev }),
                );
                prev = doc;
            }
            post_start.push(postings.len() as u32);
        }
        drop(lists);
        let mut categories = Strings::new();
        let mut cat_start = vec![0u32];
        let mut cat_posts = Vec::new();
        let mut by_category: Vec<Vec<u32>> = vec![Vec::new(); self.categories.len()];
        for (doc, &c) in doc_category.iter().enumerate() {
            if c != NO_CATEGORY {
                by_category[c as usize].push(doc as u32);
            }
        }
        for (&id, docs) in category_order.iter().zip(&by_category) {
            categories.push(&self.categories[id as usize]);
            let mut prev = 0;
            for (k, &d) in docs.iter().enumerate() {
                put_varint(&mut cat_posts, u64::from(if k == 0 { d } else { d - prev }));
                prev = d;
            }
            cat_start.push(cat_posts.len() as u32);
        }
        let cell = 100_000i32;
        let mut cells: Vec<(u64, u32)> = (0..n)
            .map(|d| {
                (
                    cell_key(doc_lon[d].div_euclid(cell), doc_lat[d].div_euclid(cell)),
                    d as u32,
                )
            })
            .collect();
        cells.sort_unstable();
        let mut grid_keys = Vec::new();
        let mut grid_start = vec![0u32];
        let mut grid_docs = Vec::with_capacity(n);
        for (i, &(k, d)) in cells.iter().enumerate() {
            if i > 0 && cells[i - 1].0 != k {
                grid_start.push(grid_docs.len() as u32);
            }
            if i == 0 || cells[i - 1].0 != k {
                grid_keys.push(k);
            }
            grid_docs.push(d);
        }
        if !grid_keys.is_empty() {
            grid_start.push(grid_docs.len() as u32);
        }
        SearchIndex {
            texts,
            doc_name,
            doc_street,
            doc_number,
            doc_area,
            areas: std::mem::take(&mut self.areas),
            doc_lon,
            doc_lat,
            doc_importance,
            doc_category,
            dict,
            post_start,
            postings,
            fwd_start,
            fwd,
            categories,
            cat_start,
            cat_posts,
            cell,
            grid_keys,
            grid_start,
            grid_docs,
        }
    }
}

fn cell_key(x: i32, y: i32) -> u64 {
    (u64::from(x as u32) << 32) | u64::from(y as u32)
}

/// What a search is about besides its words.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SearchOptions {
    /// Rank places near this point higher: the map's centre, or where the
    /// user is.
    pub near: Option<LonLat>,
    /// Leave out places farther than this from `near`, metres.
    pub max_distance: Option<f64>,
    pub limit: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            near: None,
            max_distance: None,
            limit: 10,
        }
    }
}

/// A place found.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// Its number in the index.
    pub id: u32,
    pub name: String,
    pub category: Option<String>,
    pub position: LonLat,
    pub address: Address,
    /// From the `near` point, metres.
    pub distance: Option<f64>,
    pub score: f64,
}

/// A place search index, loaded.
pub struct SearchIndex {
    texts: Strings,
    doc_name: Vec<u32>,
    doc_street: Vec<u32>,
    doc_number: Vec<u32>,
    /// Per place, its area parts' entry in `areas`, or `NONE`.
    doc_area: Vec<u32>,
    /// Postcode, district, city, region and country texts, five a set.
    areas: Vec<u32>,
    doc_lon: Vec<i32>,
    doc_lat: Vec<i32>,
    doc_importance: Vec<u8>,
    doc_category: Vec<u16>,
    /// Words, sorted.
    dict: Strings,
    post_start: Vec<u32>,
    postings: Vec<u8>,
    fwd_start: Vec<u32>,
    fwd: Vec<u8>,
    categories: Strings,
    cat_start: Vec<u32>,
    cat_posts: Vec<u8>,
    cell: i32,
    grid_keys: Vec<u64>,
    grid_start: Vec<u32>,
    grid_docs: Vec<u32>,
}

impl std::fmt::Debug for SearchIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchIndex")
            .field("places", &self.len())
            .field("words", &self.dict.len())
            .finish()
    }
}

/// One query word, resolved against the dictionary.
#[derive(Clone, Debug)]
struct Term {
    /// Word ids it matches, as ranges.
    ranges: Vec<(u32, u32)>,
    /// The word itself, if in the dictionary: a full match.
    exact: Option<u32>,
    /// What a match is worth: completed or corrected words less.
    weight: f64,
}

impl Term {
    fn matches(&self, word: u32) -> Option<f64> {
        if self.exact == Some(word) {
            return Some(1.0);
        }
        self.ranges
            .iter()
            .any(|&(lo, hi)| word >= lo && word < hi)
            .then_some(self.weight)
    }

    fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// How many places a word's list yields before it is cut.
const CANDIDATES: usize = 4000;

impl SearchIndex {
    pub fn len(&self) -> usize {
        self.doc_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.doc_name.is_empty()
    }

    pub fn word_count(&self) -> usize {
        self.dict.len()
    }

    /// The memory the index takes, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.texts.heap_bytes()
            + self.doc_name.len() * (4 * 6 + 1 + 2)
            + self.areas.len() * 4
            + self.dict.heap_bytes()
            + self.post_start.len() * 4
            + self.postings.len()
            + self.fwd_start.len() * 4
            + self.fwd.len()
            + self.categories.heap_bytes()
            + self.cat_start.len() * 4
            + self.cat_posts.len()
            + self.grid_keys.len() * 12
            + self.grid_docs.len() * 4
    }

    /// The place numbered `id`.
    pub fn place(&self, id: u32) -> SearchHit {
        self.hit(id, 0.0, None)
    }

    fn hit(&self, id: u32, score: f64, near: Option<LonLat>) -> SearchHit {
        let i = id as usize;
        let position = LonLat::from_e7(self.doc_lon[i], self.doc_lat[i]);
        SearchHit {
            id,
            name: self.texts.get(self.doc_name[i]).to_owned(),
            category: (self.doc_category[i] != NO_CATEGORY).then(|| {
                self.categories
                    .get(u32::from(self.doc_category[i]))
                    .to_owned()
            }),
            position,
            address: self.address(i),
            distance: near.map(|p| p.distance(position)),
            score,
        }
    }

    fn address(&self, i: usize) -> Address {
        let text = |t: u32| (t != NONE).then(|| self.texts.get(t).to_owned());
        let area = self.doc_area[i];
        let part = |k: usize| {
            if area == NONE {
                None
            } else {
                text(self.areas[area as usize * AREA_PARTS + k])
            }
        };
        Address {
            street: text(self.doc_street[i]),
            housenumber: text(self.doc_number[i]),
            postcode: part(0),
            district: part(1),
            city: part(2),
            region: part(3),
            country: part(4),
        }
    }

    fn word(&self, id: u32) -> &str {
        self.dict.get(id)
    }

    /// The id of `word`, if indexed.
    fn find_word(&self, word: &str) -> Option<u32> {
        let (mut lo, mut hi) = (0usize, self.dict.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.word(mid as u32).cmp(word) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid as u32),
            }
        }
        None
    }

    /// The ids of the words starting with `prefix`.
    fn prefix_range(&self, prefix: &str) -> (u32, u32) {
        let n = self.dict.len();
        let first = partition(n, |i| self.word(i) < prefix);
        let end = partition(n, |i| {
            let w = self.word(i);
            w < prefix || w.starts_with(prefix)
        });
        (first as u32, end.max(first) as u32)
    }

    fn term(&self, word: &str, prefix: bool) -> Term {
        let exact = self.find_word(word);
        let mut ranges = Vec::new();
        if prefix {
            let (lo, hi) = self.prefix_range(word);
            if lo < hi {
                ranges.push((lo, hi));
            }
        } else if let Some(id) = exact {
            ranges.push((id, id + 1));
        }
        Term {
            ranges,
            exact,
            weight: if prefix { 0.75 } else { 1.0 },
        }
    }

    /// Words within a typo or two of `word` (of its start, for a word
    /// still being typed).
    fn fuzzy_term(&self, word: &str, prefix: bool) -> Term {
        let len = word.chars().count();
        let max = if len >= 8 { 2 } else { 1 };
        let mut ranges = Vec::new();
        // Words sharing the first letter: typos rarely hit it, and the
        // scan stays short.
        let first: String = word.chars().take(1).collect();
        let (lo, hi) = self.prefix_range(&first);
        for id in lo..hi {
            let w = self.word(id);
            let candidate: String = if prefix {
                w.chars().take(len).collect()
            } else {
                w.to_owned()
            };
            if within_edits(word, &candidate, max) {
                ranges.push((id, id + 1));
                if ranges.len() >= 64 {
                    break;
                }
            }
        }
        Term {
            ranges,
            exact: None,
            weight: 0.5,
        }
    }

    /// The places of word lists `ranges`, best first, up to `limit`.
    fn postings(&self, ranges: &[(u32, u32)], limit: usize) -> Vec<u32> {
        let mut out = Vec::new();
        let mut budget = 400_000usize;
        for &(lo, hi) in ranges {
            for id in lo..hi {
                let bytes = &self.postings[self.post_start[id as usize] as usize
                    ..self.post_start[id as usize + 1] as usize];
                let mut at = 0;
                let mut doc = 0u64;
                let mut k = 0;
                while k < limit && budget > 0 {
                    let Some(v) = get_varint(bytes, &mut at) else {
                        break;
                    };
                    doc = if k == 0 { v } else { doc + v };
                    out.push(doc as u32);
                    k += 1;
                    budget -= 1;
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out.truncate(limit);
        out
    }

    /// The size of a term's lists, in bytes: a cheap stand-in for their
    /// length.
    fn term_cost(&self, term: &Term) -> usize {
        term.ranges
            .iter()
            .map(|&(lo, hi)| (self.post_start[hi as usize] - self.post_start[lo as usize]) as usize)
            .sum()
    }

    /// The words of place `doc`, with the field each is in.
    fn doc_words(&self, doc: u32, out: &mut Vec<(u32, u32)>) {
        out.clear();
        let bytes = &self.fwd
            [self.fwd_start[doc as usize] as usize..self.fwd_start[doc as usize + 1] as usize];
        let mut at = 0;
        let mut v = 0u64;
        let mut k = 0;
        while let Some(d) = get_varint(bytes, &mut at) {
            v = if k == 0 { d } else { v + d };
            out.push(((v >> 2) as u32, (v & 3) as u32));
            k += 1;
        }
    }

    /// How well place `doc` matches every term, or `None` if one is
    /// missing.
    fn text_score(&self, doc: u32, terms: &[Term], words: &mut Vec<(u32, u32)>) -> Option<f64> {
        if terms.is_empty() {
            return Some(0.0);
        }
        self.doc_words(doc, words);
        let mut total = 0.0;
        for t in terms {
            let mut best: Option<f64> = None;
            for &(w, field) in words.iter() {
                if let Some(m) = t.matches(w) {
                    let f = match field {
                        FIELD_NAME => 1.0,
                        FIELD_OTHER_NAME => 0.85,
                        _ => 0.55,
                    };
                    best = Some(best.unwrap_or(0.0).max(m * f));
                }
            }
            total += best?;
        }
        Some(total / terms.len() as f64)
    }

    /// Places in the grid cells around `p`, nearest cells first, until
    /// `enough` or `radius` metres.
    fn nearby(
        &self,
        p: LonLat,
        radius: f64,
        enough: usize,
        keep: impl Fn(u32) -> bool,
    ) -> Vec<u32> {
        let (lon, lat) = p.to_e7();
        let (cx, cy) = (lon.div_euclid(self.cell), lat.div_euclid(self.cell));
        let cell_m = f64::from(self.cell)
            * 1e-7
            * geo::METRES_PER_DEGREE
            * p.lat.to_radians().cos().max(0.1);
        let rings = ((radius / cell_m).ceil() as i32).clamp(1, 200);
        let mut out = Vec::new();
        for r in 0..=rings {
            for dx in -r..=r {
                for dy in -r..=r {
                    if dx.abs() != r && dy.abs() != r {
                        continue;
                    }
                    if let Ok(i) = self.grid_keys.binary_search(&cell_key(cx + dx, cy + dy)) {
                        let docs = &self.grid_docs
                            [self.grid_start[i] as usize..self.grid_start[i + 1] as usize];
                        out.extend(docs.iter().copied().filter(|&d| keep(d)));
                    }
                }
            }
            if out.len() >= enough {
                break;
            }
        }
        out
    }

    fn category_docs(&self, c: u32, limit: usize) -> Vec<u32> {
        let bytes = &self.cat_posts
            [self.cat_start[c as usize] as usize..self.cat_start[c as usize + 1] as usize];
        let mut out = Vec::new();
        let mut at = 0;
        let mut doc = 0u64;
        while out.len() < limit {
            let Some(v) = get_varint(bytes, &mut at) else {
                break;
            };
            doc = if out.is_empty() { v } else { doc + v };
            out.push(doc as u32);
        }
        out
    }

    /// The categories a query names, with the query words left over.
    fn find_category(&self, words: &[String], prefix: bool) -> Option<(usize, Vec<usize>)> {
        for (phrase, cat) in category::phrases() {
            let n = phrase.len();
            if n == 0 || n > words.len() {
                continue;
            }
            for start in 0..=words.len() - n {
                let fits = (0..n).all(|k| {
                    let (q, p) = (&words[start + k], &phrase[k]);
                    let last = start + k == words.len() - 1;
                    q == p
                        || (last && prefix && q.chars().count() >= 3 && p.starts_with(q.as_str()))
                });
                if fits {
                    let rest = (0..words.len())
                        .filter(|&i| i < start || i >= start + n)
                        .collect();
                    return Some((*cat, rest));
                }
            }
        }
        None
    }

    /// The places matching `query`, best first.
    pub fn search(&self, query: &str, options: &SearchOptions) -> Vec<SearchHit> {
        let words = tokens(query);
        if words.is_empty() || self.is_empty() {
            return Vec::new();
        }
        let prefix = ends_in_word(query);
        let near = options.near;
        let limit = options.limit.max(1);
        let mut scores: HashMap<u32, f64> = HashMap::new();
        let mut scratch = Vec::new();
        let normalized_query = tokens(query).join(" ");

        let rank = |doc: u32, text: f64, reach: Option<f64>| -> Option<f64> {
            let i = doc as usize;
            let importance = f64::from(self.doc_importance[i]) / 255.0;
            let mut score = text * 2.0 + importance * 1.5;
            if let Some(p) = near {
                let d = p.distance(LonLat::from_e7(self.doc_lon[i], self.doc_lat[i]));
                if options.max_distance.is_some_and(|m| d > m) {
                    return None;
                }
                let reach = reach.unwrap_or(1_500.0 + importance * importance * 150_000.0);
                score -= (1.0 + d / reach).log2() * 0.6;
            }
            Some(score)
        };
        let reach_of = |doc: u32| -> Option<f64> {
            let c = self.doc_category[doc as usize];
            (c != NO_CATEGORY)
                .then(|| category(self.categories.get(u32::from(c))).map(|c| c.reach))
                .flatten()
        };

        // By name.
        let mut terms: Vec<Term> = words
            .iter()
            .enumerate()
            .map(|(i, w)| self.term(w, prefix && i == words.len() - 1))
            .collect();
        for (i, t) in terms.iter_mut().enumerate() {
            if t.is_empty() && words[i].chars().count() >= 4 {
                *t = self.fuzzy_term(&words[i], prefix && i == words.len() - 1);
            }
        }
        if terms.iter().all(|t| !t.is_empty()) {
            let driver = terms.iter().min_by_key(|t| self.term_cost(t)).unwrap();
            let mut candidates = self.postings(&driver.ranges, CANDIDATES);
            if let Some(p) = near {
                candidates.extend(self.nearby(p, 20_000.0, 2000, |_| true));
            }
            let mut seen = HashSet::new();
            for doc in candidates {
                if !seen.insert(doc) {
                    continue;
                }
                let Some(mut text) = self.text_score(doc, &terms, &mut scratch) else {
                    continue;
                };
                let name = normalize(self.texts.get(self.doc_name[doc as usize]));
                let name = tokens(&name).join(" ");
                if name == normalized_query {
                    text += 0.6;
                } else if name.starts_with(&normalized_query) {
                    text += 0.3;
                }
                if let Some(s) = rank(doc, text, reach_of(doc)) {
                    let e = scores.entry(doc).or_insert(f64::NEG_INFINITY);
                    *e = e.max(s);
                }
            }
        }

        // By kind of place.
        if let Some((cat, rest)) = self.find_category(&words, prefix) {
            let key = category::categories()[cat].key;
            let reach = category::categories()[cat].reach;
            if let Some(c) =
                (0..self.categories.len() as u32).find(|&c| self.categories.get(c) == key)
            {
                let rest_terms: Vec<Term> = rest
                    .iter()
                    .map(|&i| self.term(&words[i], prefix && i == words.len() - 1))
                    .collect();
                let mut candidates = self.category_docs(c, 500);
                if let Some(p) = near {
                    let c16 = c as u16;
                    candidates.extend(self.nearby(p, reach * 3.0, limit * 4, |d| {
                        self.doc_category[d as usize] == c16
                    }));
                }
                for doc in candidates {
                    let Some(text) = self.text_score(doc, &rest_terms, &mut scratch) else {
                        continue;
                    };
                    let text = 0.9 + text * 0.5;
                    if let Some(s) = rank(doc, text, Some(reach)) {
                        let e = scores.entry(doc).or_insert(f64::NEG_INFINITY);
                        *e = e.max(s);
                    }
                }
            }
        }

        let mut ranked: Vec<(u32, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        // One hit per name and spot: a street split in pieces, say.
        let mut out: Vec<SearchHit> = Vec::new();
        for (doc, score) in ranked {
            let hit = self.hit(doc, score, near);
            if out
                .iter()
                .any(|h| h.name == hit.name && h.position.distance(hit.position) < 150.0)
            {
                continue;
            }
            out.push(hit);
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    pub fn open(path: impl AsRef<Path>) -> std::io::Result<SearchIndex> {
        let bytes = std::fs::read(path)?;
        SearchIndex::from_bytes(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new(MAGIC, VERSION);
        self.texts.write(&mut w, b"TSTR", b"TIDX");
        w.u32s(b"DNAM", &self.doc_name);
        w.u32s(b"DSTR", &self.doc_street);
        w.u32s(b"DNUM", &self.doc_number);
        w.u32s(b"DARE", &self.doc_area);
        w.u32s(b"AREA", &self.areas);
        w.i32s(b"DLON", &self.doc_lon);
        w.i32s(b"DLAT", &self.doc_lat);
        w.section(b"DIMP", self.doc_importance.clone());
        w.u16s(b"DCAT", &self.doc_category);
        self.dict.write(&mut w, b"WSTR", b"WIDX");
        w.u32s(b"PSTA", &self.post_start);
        w.section(b"POST", self.postings.clone());
        w.u32s(b"FSTA", &self.fwd_start);
        w.section(b"FWRD", self.fwd.clone());
        self.categories.write(&mut w, b"CSTR", b"CIDX");
        w.u32s(b"CSTA", &self.cat_start);
        w.section(b"CPST", self.cat_posts.clone());
        w.i32s(b"GCEL", &[self.cell]);
        let mut keys = Vec::with_capacity(self.grid_keys.len() * 8);
        for k in &self.grid_keys {
            keys.extend_from_slice(&k.to_le_bytes());
        }
        w.section(b"GKEY", keys);
        w.u32s(b"GSTA", &self.grid_start);
        w.u32s(b"GDOC", &self.grid_docs);
        w.finish()
    }

    pub fn from_bytes(bytes: &[u8]) -> fmt::Result<SearchIndex> {
        let r = Reader::new(bytes, MAGIC, VERSION)?;
        let keys_raw = r.section(b"GKEY")?;
        if !keys_raw.len().is_multiple_of(8) {
            return Err(FormatError::Corrupt("grid"));
        }
        let index = SearchIndex {
            texts: Strings::read(&r, b"TSTR", b"TIDX")?,
            doc_name: r.u32s(b"DNAM")?,
            doc_street: r.u32s(b"DSTR")?,
            doc_number: r.u32s(b"DNUM")?,
            doc_area: r.u32s(b"DARE")?,
            areas: r.u32s(b"AREA")?,
            doc_lon: r.i32s(b"DLON")?,
            doc_lat: r.i32s(b"DLAT")?,
            doc_importance: r.section(b"DIMP")?.to_vec(),
            doc_category: r.u16s(b"DCAT")?,
            dict: Strings::read(&r, b"WSTR", b"WIDX")?,
            post_start: r.u32s(b"PSTA")?,
            postings: r.section(b"POST")?.to_vec(),
            fwd_start: r.u32s(b"FSTA")?,
            fwd: r.section(b"FWRD")?.to_vec(),
            categories: Strings::read(&r, b"CSTR", b"CIDX")?,
            cat_start: r.u32s(b"CSTA")?,
            cat_posts: r.section(b"CPST")?.to_vec(),
            cell: *r
                .i32s(b"GCEL")?
                .first()
                .ok_or(FormatError::Corrupt("grid"))?,
            grid_keys: keys_raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| u64::from_le_bytes(*c))
                .collect(),
            grid_start: r.u32s(b"GSTA")?,
            grid_docs: r.u32s(b"GDOC")?,
        };
        index.validate()?;
        Ok(index)
    }

    fn validate(&self) -> fmt::Result<()> {
        let bad = FormatError::Corrupt;
        let n = self.doc_name.len();
        if self.doc_street.len() != n
            || self.doc_number.len() != n
            || self.doc_area.len() != n
            || self.doc_lon.len() != n
            || self.doc_lat.len() != n
            || self.doc_importance.len() != n
            || self.doc_category.len() != n
        {
            return Err(bad("place arrays"));
        }
        let texts = self.texts.len() as u32;
        let text = |t: &u32| *t == NONE || *t < texts;
        if self.doc_name.iter().any(|&t| t >= texts)
            || !self.doc_street.iter().all(text)
            || !self.doc_number.iter().all(text)
            || !self.areas.iter().all(text)
        {
            return Err(bad("place names"));
        }
        let area_sets = self.areas.len() / AREA_PARTS;
        if !self.areas.len().is_multiple_of(AREA_PARTS)
            || self
                .doc_area
                .iter()
                .any(|&a| a != NONE && a as usize >= area_sets)
        {
            return Err(bad("place areas"));
        }
        let cats = self.categories.len();
        if self
            .doc_category
            .iter()
            .any(|&c| c != NO_CATEGORY && c as usize >= cats)
        {
            return Err(bad("place categories"));
        }
        let offsets = |starts: &[u32], count: usize, len: usize| {
            starts.len() == count + 1
                && starts.first() == Some(&0)
                && starts.windows(2).all(|w| w[0] <= w[1])
                && *starts.last().unwrap() as usize == len
        };
        if !offsets(&self.post_start, self.dict.len(), self.postings.len())
            || !offsets(&self.fwd_start, n, self.fwd.len())
            || !offsets(&self.cat_start, cats, self.cat_posts.len())
            || !offsets(&self.grid_start, self.grid_keys.len(), self.grid_docs.len())
        {
            return Err(bad("lists"));
        }
        if self.cell <= 0 || self.grid_docs.iter().any(|&d| d as usize >= n) {
            return Err(bad("grid"));
        }
        // Every list entry must name a place or word in range; decoding is
        // cheap next to loading.
        let check = |starts: &[u32], bytes: &[u8], limit: u64, shift: u32| -> bool {
            starts.windows(2).all(|w| {
                let list = &bytes[w[0] as usize..w[1] as usize];
                let mut at = 0;
                let mut v = 0u64;
                let mut k = 0;
                while at < list.len() {
                    let Some(d) = get_varint(list, &mut at) else {
                        return false;
                    };
                    v = if k == 0 { d } else { v.saturating_add(d) };
                    if v >> shift >= limit {
                        return false;
                    }
                    k += 1;
                }
                true
            })
        };
        if !check(&self.post_start, &self.postings, n as u64, 0)
            || !check(&self.fwd_start, &self.fwd, self.dict.len() as u64, 2)
            || !check(&self.cat_start, &self.cat_posts, n as u64, 0)
        {
            return Err(bad("list entries"));
        }
        Ok(())
    }
}

/// The first index in `0..n` where `pred` turns false.
fn partition(n: usize, pred: impl Fn(u32) -> bool) -> usize {
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if pred(mid as u32) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[cfg(test)]
mod tests;
