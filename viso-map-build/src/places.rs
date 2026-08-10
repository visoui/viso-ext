//! What OpenStreetMap objects become in the place search: settlements,
//! named points of interest, streets and house addresses, with how
//! important each is and the words it is also found by.

use std::sync::OnceLock;

use crate::layers::Tags;

fn tag<'a>(tags: &Tags<'a>, key: &str) -> Option<&'a str> {
    tags.iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .filter(|v| !v.is_empty())
}

/// A searchable object's description, before its position is known.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaceInfo {
    pub name: Box<str>,
    pub other_names: Vec<Box<str>>,
    /// `key=value`, a search category where one fits.
    pub category: Option<&'static str>,
    pub importance: f32,
    /// A settlement whose name is the address of places this far around,
    /// metres; 0 when it is not one.
    pub settlement: f32,
    /// The address its tags give.
    pub street: Option<Box<str>>,
    pub housenumber: Option<Box<str>>,
    pub postcode: Option<Box<str>>,
    pub city: Option<Box<str>>,
}

/// The search category `key`, as the category list holds it.
fn known_category(key: &str) -> Option<&'static str> {
    viso_map_nav::category(key).map(|c| c.key)
}

/// The categories as (key, value, `key=value`).
fn category_tags() -> &'static [(&'static str, &'static str, &'static str)] {
    static TAGS: OnceLock<Vec<(&'static str, &'static str, &'static str)>> = OnceLock::new();
    TAGS.get_or_init(|| {
        viso_map_nav::categories()
            .iter()
            .filter_map(|c| c.key.split_once('=').map(|(k, v)| (k, v, c.key)))
            .collect()
    })
}

/// Keys whose objects are worth finding by name even outside the known
/// categories.
const NAMED_KEYS: [&str; 12] = [
    "amenity",
    "shop",
    "tourism",
    "leisure",
    "historic",
    "office",
    "craft",
    "healthcare",
    "man_made",
    "railway",
    "aeroway",
    "natural",
];

/// Other names a place is known by.
fn other_names(tags: &Tags, name: &str) -> Vec<Box<str>> {
    let mut out: Vec<Box<str>> = Vec::new();
    for (k, v) in tags {
        let wanted = k.starts_with("name:")
            || matches!(
                *k,
                "alt_name"
                    | "old_name"
                    | "short_name"
                    | "official_name"
                    | "int_name"
                    | "loc_name"
                    | "brand"
            );
        if !wanted || v.is_empty() || *v == name {
            continue;
        }
        for v in v.split(';').map(str::trim).filter(|v| !v.is_empty()) {
            if v != name && !out.iter().any(|o| &**o == v) {
                out.push(v.into());
            }
        }
    }
    out.truncate(24);
    out
}

/// The street an object's address names.
fn street<'a>(tags: &Tags<'a>) -> Option<&'a str> {
    tag(tags, "addr:street").or_else(|| tag(tags, "addr:place"))
}

/// The settlement kinds, as (importance, the distance their name stays
/// the address of places around, metres).
fn settlement(kind: &str) -> Option<(f32, f64)> {
    Some(match kind {
        "city" => (0.85, 15_000.0),
        "town" => (0.65, 6_000.0),
        "village" => (0.45, 2_500.0),
        "suburb" | "borough" => (0.4, 0.0),
        "hamlet" => (0.3, 1_000.0),
        "quarter" | "island" => (0.3, 0.0),
        "neighbourhood" | "isolated_dwelling" | "farm" | "islet" | "square" | "locality" => {
            (0.2, 0.0)
        }
        _ => return None,
    })
}

/// A node's or area's place in the search, if it has one.
pub fn place_info(tags: &Tags) -> Option<PlaceInfo> {
    let postcode = tag(tags, "addr:postcode").map(Into::into);
    let city = tag(tags, "addr:city").map(Into::into);
    let Some(name) = tag(tags, "name") else {
        // A bare house address, named by its street and number.
        let number = tag(tags, "addr:housenumber")?;
        let street = street(tags)?;
        return Some(PlaceInfo {
            name: format!("{street} {number}").into(),
            category: known_category("place=address"),
            importance: 0.05,
            postcode,
            city,
            ..PlaceInfo::default()
        });
    };
    let wiki = tag(tags, "wikidata").is_some() || tag(tags, "wikipedia").is_some();
    let mut info = PlaceInfo {
        name: name.into(),
        other_names: other_names(tags, name),
        street: street(tags).map(Into::into),
        housenumber: street(tags)
            .and(tag(tags, "addr:housenumber"))
            .map(Into::into),
        postcode,
        city,
        ..PlaceInfo::default()
    };
    if let Some(kind) = tag(tags, "place") {
        let (importance, reach) = settlement(kind)?;
        let population = tag(tags, "population")
            .and_then(|v| v.replace([',', ' ', '.'], "").parse::<f64>().ok())
            .unwrap_or(0.0);
        let capital = matches!(tag(tags, "capital"), Some("yes" | "2"));
        info.importance = (importance
            + if capital { 0.08 } else { 0.0 }
            + (population.max(1.0).log10() / 7.0 * 0.1) as f32)
            .min(1.0);
        info.category = known_category(&format!("place={kind}"));
        info.settlement = reach as f32;
        info.street = None;
        info.housenumber = None;
        return Some(info);
    }
    let category = category_tags()
        .iter()
        .find(|(k, v, _)| tag(tags, k) == Some(*v))
        .map(|c| c.2);
    let base = match category {
        Some("aeroway=aerodrome") => 0.5,
        Some("railway=station") => 0.35,
        Some(
            "tourism=museum" | "tourism=attraction" | "tourism=zoo" | "leisure=stadium"
            | "amenity=university",
        ) => 0.3,
        Some("amenity=hospital" | "amenity=townhall" | "shop=mall") => 0.28,
        Some(_) => 0.2,
        None if NAMED_KEYS.iter().any(|k| tag(tags, k).is_some()) => 0.15,
        None if tag(tags, "building").is_some() => 0.1,
        None => return None,
    };
    info.importance = base + if wiki { 0.1 } else { 0.0 };
    info.category = category;
    Some(info)
}

/// A named street's place in the search: its name, other names and
/// importance.
pub fn street_info(tags: &Tags) -> Option<PlaceInfo> {
    let highway = tag(tags, "highway")?;
    let importance = match highway {
        "motorway" | "trunk" => 0.22,
        "primary" => 0.2,
        "secondary" => 0.18,
        "tertiary" => 0.16,
        "residential" | "unclassified" | "living_street" | "pedestrian" => 0.12,
        "service" | "footway" | "cycleway" | "path" | "track" | "steps" => 0.08,
        _ if highway.ends_with("_link") => return None,
        _ => return None,
    };
    let name = tag(tags, "name")?;
    let mut other = other_names(tags, name);
    if let Some(r) = tag(tags, "ref") {
        other.push(r.into());
    }
    Some(PlaceInfo {
        name: name.into(),
        other_names: other,
        category: known_category("highway=street"),
        importance,
        ..PlaceInfo::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_become_places() {
        let city = place_info(&[
            ("place", "city"),
            ("name", "Monaco"),
            ("name:it", "Monaco"),
            ("name:zh", "摩纳哥"),
            ("population", "38367"),
            ("capital", "yes"),
        ])
        .unwrap();
        assert_eq!(city.category, Some("place=city"));
        assert!(city.importance > 0.9, "{}", city.importance);
        assert_eq!(city.other_names, ["摩纳哥".into()]);
        assert!(city.settlement > 0.0);
        let cafe = place_info(&[
            ("amenity", "cafe"),
            ("name", "Café de Paris"),
            ("addr:street", "Place du Casino"),
            ("addr:housenumber", "1"),
        ])
        .unwrap();
        assert_eq!(cafe.category, Some("amenity=cafe"));
        assert_eq!(cafe.street.as_deref(), Some("Place du Casino"));
        assert_eq!(cafe.housenumber.as_deref(), Some("1"));
        let shop = place_info(&[("shop", "car"), ("name", "Garage")]).unwrap();
        assert_eq!(shop.category, None);
        let house = place_info(&[
            ("building", "yes"),
            ("addr:street", "Rue Grimaldi"),
            ("addr:housenumber", "12"),
        ])
        .unwrap();
        assert_eq!(&*house.name, "Rue Grimaldi 12");
        assert_eq!(house.category, Some("place=address"));
        assert!(place_info(&[("building", "yes")]).is_none());
        assert!(place_info(&[("place", "ocean"), ("name", "x")]).is_none());
        let street = street_info(&[
            ("highway", "primary"),
            ("name", "Boulevard Albert Ier"),
            ("ref", "D6098"),
        ])
        .unwrap();
        assert_eq!(street.other_names, ["D6098".into()]);
        assert!(street_info(&[("highway", "primary")]).is_none());
    }
}
