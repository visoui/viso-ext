//! Administrative areas: countries, regions, cities and their districts,
//! and postcode areas, from boundary relations, with a fast test of which
//! contain a point. They give search results their address and the
//! routing graph the side of the road traffic keeps to.

use std::collections::HashMap;

use crate::geom::{P, Rect};
use crate::layers::Tags;

fn tag<'a>(tags: &Tags<'a>, key: &str) -> Option<&'a str> {
    tags.iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .filter(|v| !v.is_empty())
}

/// Countries where traffic keeps to the left, by ISO 3166-1 code.
const LEFT_HAND: [&str; 76] = [
    "AG", "AI", "AU", "BB", "BD", "BM", "BN", "BS", "BT", "BW", "CC", "CK", "CX", "CY", "DM", "FJ",
    "FK", "GB", "GD", "GG", "GS", "GY", "HK", "ID", "IE", "IM", "IN", "IO", "JE", "JM", "JP", "KE",
    "KI", "KN", "KY", "LC", "LK", "LS", "MO", "MS", "MT", "MU", "MV", "MW", "MY", "MZ", "NA", "NF",
    "NP", "NR", "NU", "NZ", "PG", "PK", "PN", "SB", "SC", "SG", "SH", "SR", "SZ", "TC", "TH", "TK",
    "TL", "TO", "TT", "TV", "TZ", "UG", "VC", "VG", "VI", "WS", "ZA", "ZM",
];

/// What a boundary relation is, before its shape is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AreaInfo {
    pub name: Box<str>,
    /// `admin_level`, 1 to 11; 0 for a postcode area.
    pub level: u8,
    pub postcode: Option<Box<str>>,
    /// Traffic keeps to the left (for countries).
    pub left_hand: bool,
}

/// An administrative or postcode area's description, if `tags` (a
/// relation's) are one.
pub fn area_info(tags: &Tags) -> Option<AreaInfo> {
    match tag(tags, "boundary")? {
        "administrative" => {
            let level: u8 = tag(tags, "admin_level")?.parse().ok()?;
            if !(1..=11).contains(&level) {
                return None;
            }
            let iso = tag(tags, "ISO3166-1:alpha2").or_else(|| tag(tags, "ISO3166-1"));
            Some(AreaInfo {
                name: tag(tags, "name")?.into(),
                level,
                postcode: tag(tags, "postal_code").map(Into::into),
                left_hand: level == 2
                    && (tag(tags, "driving_side") == Some("left")
                        || iso.is_some_and(|c| LEFT_HAND.contains(&c))),
            })
        }
        "postal_code" => {
            let code = tag(tags, "postal_code").or_else(|| tag(tags, "ref"))?;
            Some(AreaInfo {
                name: tag(tags, "name").unwrap_or(code).into(),
                level: 0,
                postcode: Some(code.into()),
                left_hand: false,
            })
        }
        _ => None,
    }
}

/// A polygon's edges in horizontal bands, so a point is tested against
/// the few edges of its band only.
struct Shape {
    rect: Rect,
    y0: f64,
    band: f64,
    starts: Vec<u32>,
    /// `[x0, y0, x1, y1]`.
    segments: Vec<[f64; 4]>,
}

impl Shape {
    fn new(rings: &[Vec<P>]) -> Shape {
        let mut rect = Rect::EMPTY;
        let mut all: Vec<[f64; 4]> = Vec::new();
        for ring in rings {
            for (i, &a) in ring.iter().enumerate() {
                let b = ring[(i + 1) % ring.len()];
                rect.add(a);
                if a[1] != b[1] {
                    all.push([a[0], a[1], b[0], b[1]]);
                }
            }
        }
        let bands = (all.len() / 4).clamp(1, 1 << 14);
        let band = (rect.height() / bands as f64).max(f64::MIN_POSITIVE);
        let index = |y: f64| (((y - rect.y0) / band) as usize).min(bands - 1);
        let mut lists: Vec<Vec<u32>> = vec![Vec::new(); bands];
        for (k, s) in all.iter().enumerate() {
            let (lo, hi) = (index(s[1].min(s[3])), index(s[1].max(s[3])));
            for list in &mut lists[lo..=hi] {
                list.push(k as u32);
            }
        }
        let mut starts = Vec::with_capacity(bands + 1);
        let mut segments = Vec::new();
        for list in lists {
            starts.push(segments.len() as u32);
            segments.extend(list.into_iter().map(|k| all[k as usize]));
        }
        starts.push(segments.len() as u32);
        Shape {
            rect,
            y0: rect.y0,
            band,
            starts,
            segments,
        }
    }

    /// Even-odd over every ring, so holes are left out.
    fn contains(&self, p: P) -> bool {
        if p[0] < self.rect.x0 || p[0] > self.rect.x1 || p[1] < self.rect.y0 || p[1] > self.rect.y1
        {
            return false;
        }
        let bands = self.starts.len() - 1;
        let b = (((p[1] - self.y0) / self.band) as usize).min(bands - 1);
        let mut inside = false;
        for s in &self.segments[self.starts[b] as usize..self.starts[b + 1] as usize] {
            if (s[1] > p[1]) != (s[3] > p[1])
                && p[0] < (s[2] - s[0]) * (p[1] - s[1]) / (s[3] - s[1]) + s[0]
            {
                inside = !inside;
            }
        }
        inside
    }

    fn heap_bytes(&self) -> usize {
        self.starts.len() * 4 + self.segments.len() * 32
    }
}

/// Grid cells over the unit square, for finding areas near a point.
const CELL: f64 = 1.0 / 4096.0;

fn cell(p: P) -> (i32, i32) {
    ((p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32)
}

/// Areas with their shapes.
#[derive(Default)]
pub struct Areas {
    infos: Vec<AreaInfo>,
    shapes: Vec<Shape>,
    grid: HashMap<(i32, i32), Vec<u32>>,
}

impl Areas {
    pub fn new() -> Areas {
        Areas::default()
    }

    /// Adds an area: its rings, outer and inner alike.
    pub fn add(&mut self, info: AreaInfo, rings: &[Vec<P>]) {
        if rings.iter().all(|r| r.len() < 3) {
            return;
        }
        let shape = Shape::new(rings);
        let id = self.infos.len() as u32;
        let (x0, y0) = cell([shape.rect.x0, shape.rect.y0]);
        let (x1, y1) = cell([shape.rect.x1, shape.rect.y1]);
        for cx in x0..=x1 {
            for cy in y0..=y1 {
                self.grid.entry((cx, cy)).or_default().push(id);
            }
        }
        self.infos.push(info);
        self.shapes.push(shape);
    }

    pub fn len(&self) -> usize {
        self.infos.len()
    }

    pub fn is_empty(&self) -> bool {
        self.infos.is_empty()
    }

    /// The areas containing `p`.
    pub fn at(&self, p: P) -> impl Iterator<Item = &AreaInfo> + '_ {
        self.grid
            .get(&cell(p))
            .into_iter()
            .flatten()
            .filter(move |&&k| self.shapes[k as usize].contains(p))
            .map(|&k| &self.infos[k as usize])
    }

    /// Whether any country where traffic keeps left is among them.
    pub fn has_left_hand(&self) -> bool {
        self.infos.iter().any(|a| a.left_hand)
    }

    /// Whether traffic keeps to the left at `p`.
    pub fn left_hand_at(&self, p: P) -> bool {
        self.at(p).any(|a| a.left_hand)
    }

    /// The areas around `p` that make its address: those giving its
    /// postcode, district, city, region and country, by number, or
    /// `u32::MAX`.
    pub fn address_ids(&self, p: P) -> [u32; 5] {
        let mut found: Vec<u32> = self
            .grid
            .get(&cell(p))
            .into_iter()
            .flatten()
            .copied()
            .filter(|&k| self.shapes[k as usize].contains(p))
            .collect();
        found.sort_by_key(|&k| self.infos[k as usize].level);
        let level = |k: &u32| self.infos[*k as usize].level;
        // The most local level of those given wins.
        let named = |levels: &[u8]| -> u32 {
            levels
                .iter()
                .rev()
                .find_map(|&l| found.iter().find(|k| level(k) == l).copied())
                .unwrap_or(u32::MAX)
        };
        let city = named(&[6, 7, 8]);
        let mut district = named(&[9, 10]);
        if district != u32::MAX
            && city != u32::MAX
            && self.infos[district as usize].name == self.infos[city as usize].name
        {
            district = u32::MAX;
        }
        let postcode = found
            .iter()
            .filter(|k| level(k) == 0)
            .chain(found.iter().filter(|k| level(k) > 0).rev())
            .find(|&&k| self.infos[k as usize].postcode.is_some())
            .copied()
            .unwrap_or(u32::MAX);
        [postcode, district, city, named(&[3, 4]), named(&[2])]
    }

    /// The address parts `address_ids` found.
    pub fn address(&self, ids: [u32; 5]) -> AreaAddress {
        let info = |k: u32| self.infos.get(k as usize);
        let name = |k: u32| info(k).map(|a| a.name.clone());
        AreaAddress {
            postcode: info(ids[0]).and_then(|a| a.postcode.clone()),
            district: name(ids[1]),
            city: name(ids[2]),
            region: name(ids[3]),
            country: name(ids[4]),
        }
    }

    /// The address parts of the areas around `p`.
    pub fn address_at(&self, p: P) -> AreaAddress {
        self.address(self.address_ids(p))
    }

    pub fn heap_bytes(&self) -> usize {
        self.shapes.iter().map(Shape::heap_bytes).sum::<usize>()
            + self.grid.values().map(|v| v.len() * 4 + 32).sum::<usize>()
    }
}

/// What the areas around a place say of its address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AreaAddress {
    pub postcode: Option<Box<str>>,
    pub district: Option<Box<str>>,
    pub city: Option<Box<str>>,
    pub region: Option<Box<str>>,
    pub country: Option<Box<str>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f64, y: f64, size: f64) -> Vec<P> {
        vec![[x, y], [x + size, y], [x + size, y + size], [x, y + size]]
    }

    fn info(name: &str, level: u8) -> AreaInfo {
        AreaInfo {
            name: name.into(),
            level,
            postcode: None,
            left_hand: false,
        }
    }

    #[test]
    fn areas_nest_into_an_address() {
        let mut a = Areas::new();
        let o = 0.5;
        a.add(
            AreaInfo {
                left_hand: true,
                ..info("Land", 2)
            },
            &[square(o, o, 0.01)],
        );
        a.add(info("Shire", 4), &[square(o, o, 0.005)]);
        // A city with a hole: the enclave of another.
        a.add(
            info("Town", 8),
            &[square(o, o, 0.002), square(o + 0.0005, o + 0.0005, 0.0005)],
        );
        a.add(
            info("Enclave", 8),
            &[square(o + 0.0005, o + 0.0005, 0.0005)],
        );
        a.add(info("Old Town", 9), &[square(o, o, 0.0004)]);
        a.add(
            AreaInfo {
                postcode: Some("1234".into()),
                ..info("1234", 0)
            },
            &[square(o, o, 0.003)],
        );
        let at = a.address_at([o + 0.0001, o + 0.0001]);
        assert_eq!(at.city.as_deref(), Some("Town"));
        assert_eq!(at.district.as_deref(), Some("Old Town"));
        assert_eq!(at.region.as_deref(), Some("Shire"));
        assert_eq!(at.country.as_deref(), Some("Land"));
        assert_eq!(at.postcode.as_deref(), Some("1234"));
        let hole = a.address_at([o + 0.0007, o + 0.0007]);
        assert_eq!(hole.city.as_deref(), Some("Enclave"));
        assert_eq!(hole.district, None);
        let out = a.address_at([o + 0.004, o + 0.004]);
        assert_eq!(out.city, None);
        assert_eq!(out.postcode, None);
        assert!(a.left_hand_at([o + 0.009, o + 0.009]));
        assert!(!a.left_hand_at([o + 0.02, o]));
    }

    #[test]
    fn many_edges_band_correctly() {
        // A circle of 4,000 points against the plain test.
        let ring: Vec<P> = (0..4000)
            .map(|i| {
                let t = i as f64 / 4000.0 * std::f64::consts::TAU;
                [
                    0.5 + 0.01 * t.cos(),
                    0.5 + 0.01 * (3.0 * t).sin().mul_add(0.2, t.sin()),
                ]
            })
            .collect();
        let shape = Shape::new(std::slice::from_ref(&ring));
        for i in 0..2000 {
            let p = [
                0.49 + (i % 50) as f64 * 0.0004,
                0.488 + (i / 50) as f64 * 0.0006,
            ];
            assert_eq!(
                shape.contains(p),
                crate::geom::point_in_ring(p, &ring),
                "{p:?}"
            );
        }
    }

    #[test]
    fn tags_make_areas() {
        let city = area_info(&[
            ("type", "boundary"),
            ("boundary", "administrative"),
            ("admin_level", "8"),
            ("name", "Esch"),
        ])
        .unwrap();
        assert_eq!(city.level, 8);
        let uk = area_info(&[
            ("boundary", "administrative"),
            ("admin_level", "2"),
            ("name", "United Kingdom"),
            ("ISO3166-1", "GB"),
        ])
        .unwrap();
        assert!(uk.left_hand);
        let code = area_info(&[("boundary", "postal_code"), ("postal_code", "4001")]).unwrap();
        assert_eq!((code.level, code.postcode.as_deref()), (0, Some("4001")));
        assert!(area_info(&[("boundary", "protected_area"), ("name", "x")]).is_none());
    }
}
