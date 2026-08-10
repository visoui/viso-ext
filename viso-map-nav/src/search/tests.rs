use super::*;

fn place(name: &str, category: Option<&str>, lon: f64, lat: f64, importance: f32) -> Place {
    Place {
        name: name.into(),
        other_names: Vec::new(),
        category: category.map(Into::into),
        position: LonLat::new(lon, lat),
        importance,
        address: Address::default(),
    }
}

fn index() -> SearchIndex {
    let mut b = SearchBuilder::new();
    let mut monaco = place("Monaco", Some("place=city"), 7.4246, 43.7384, 0.9);
    monaco.other_names = vec!["摩纳哥".into(), "Mónaco".into()];
    b.add(monaco);
    b.add(place(
        "Monte-Carlo",
        Some("place=suburb"),
        7.4167,
        43.7396,
        0.6,
    ));
    b.add(place(
        "Fontvieille",
        Some("place=suburb"),
        7.4155,
        43.7276,
        0.5,
    ));
    b.add(place("Menton", Some("place=town"), 7.4975, 43.7747, 0.7));
    b.add(place(
        "Café de Paris",
        Some("amenity=cafe"),
        7.4276,
        43.7397,
        0.2,
    ));
    b.add(place(
        "Café Llorca",
        Some("amenity=cafe"),
        7.4185,
        43.7442,
        0.1,
    ));
    // A café far away, important but not near.
    b.add(place(
        "Café de Flore",
        Some("amenity=cafe"),
        2.3327,
        48.8541,
        0.3,
    ));
    b.add(place(
        "Pharmacie du Rocher",
        Some("amenity=pharmacy"),
        7.4230,
        43.7310,
        0.1,
    ));
    b.add(place(
        "Moneghetti",
        Some("place=neighbourhood"),
        7.4140,
        43.7360,
        0.3,
    ));
    let mut street = place(
        "Boulevard des Moulins",
        Some("highway=street"),
        7.4290,
        43.7430,
        0.25,
    );
    street.address.city = Some("Monaco".into());
    b.add(street);
    let mut shop = place("Carrefour", Some("shop=supermarket"), 7.4170, 43.7290, 0.15);
    shop.address.street = Some("Centre Commercial de Fontvieille".into());
    b.add(shop);
    for i in 0..50 {
        b.add(place(
            &format!("Monbar {i}"),
            Some("amenity=bar"),
            2.3 + f64::from(i) * 0.01,
            48.8,
            0.05,
        ));
    }
    b.build()
}

fn names(hits: &[SearchHit]) -> Vec<&str> {
    hits.iter().map(|h| h.name.as_str()).collect()
}

#[test]
fn prefixes_complete_to_the_important_places() {
    let ix = index();
    let o = SearchOptions::default();
    assert_eq!(names(&ix.search("Mon", &o))[0], "Monaco");
    assert_eq!(names(&ix.search("monte c", &o))[0], "Monte-Carlo");
    assert_eq!(names(&ix.search("montecarlo", &o))[0], "Monte-Carlo");
    assert_eq!(names(&ix.search("Fontv", &o))[0], "Fontvieille");
    // A finished word is not a prefix.
    assert!(ix.search("Mon ", &o).is_empty());
    assert_eq!(names(&ix.search("摩纳", &o))[0], "Monaco");
    assert_eq!(names(&ix.search("monaco", &o))[0], "Monaco");
    assert_eq!(names(&ix.search("MÓNACO", &o))[0], "Monaco");
}

#[test]
fn typos_still_find_places() {
    let ix = index();
    let o = SearchOptions::default();
    assert_eq!(names(&ix.search("Fontvielle", &o))[0], "Fontvieille");
    assert_eq!(names(&ix.search("Mentn ", &o))[0], "Menton");
    assert!(ix.search("xyzzy", &o).is_empty());
}

#[test]
fn categories_are_asked_for_in_any_language() {
    let ix = index();
    let near = SearchOptions {
        near: Some(LonLat::new(7.4246, 43.7384)),
        ..SearchOptions::default()
    };
    for q in ["cafe", "coffee", "Kaffee", "咖啡", "caffè", "coff"] {
        let hits = ix.search(q, &near);
        assert!(!hits.is_empty(), "{q}");
        assert_eq!(
            hits[0].category.as_deref(),
            Some("amenity=cafe"),
            "{q}: {:?}",
            names(&hits)
        );
        // Nearby cafés before the one in Paris.
        let flore = hits.iter().position(|h| h.name == "Café de Flore");
        let paris = hits.iter().position(|h| h.name == "Café de Paris").unwrap();
        assert!(flore.is_none_or(|f| f > paris), "{q}: {:?}", names(&hits));
    }
    let hits = ix.search("pharmacy", &near);
    assert_eq!(names(&hits), ["Pharmacie du Rocher"]);
    // A category with a place word: the supermarket in Fontvieille.
    let hits = ix.search("supermarket fontvieille", &near);
    assert_eq!(hits[0].name, "Carrefour");
}

#[test]
fn nearness_reorders_equal_matches() {
    let ix = index();
    // Near Paris, the bars there; the city of Monaco still comes first
    // for its own name.
    let paris = SearchOptions {
        near: Some(LonLat::new(2.3, 48.8)),
        ..SearchOptions::default()
    };
    let hits = ix.search("monb", &paris);
    assert_eq!(hits[0].name, "Monbar 0");
    assert!(hits[0].distance.unwrap() < 100.0);
    let within = SearchOptions {
        max_distance: Some(5_000.0),
        near: Some(LonLat::new(7.4246, 43.7384)),
        ..SearchOptions::default()
    };
    assert!(
        ix.search("cafe", &within)
            .iter()
            .all(|h| h.distance.unwrap() <= 5_000.0)
    );
    assert_eq!(
        names(&ix.search("moulins", &within)),
        ["Boulevard des Moulins"]
    );
    assert_eq!(
        ix.search("moulins", &within)[0].address.city.as_deref(),
        Some("Monaco")
    );
}

#[test]
fn indexes_round_trip_and_reject_damage() {
    let ix = index();
    let bytes = ix.to_bytes();
    let back = SearchIndex::from_bytes(&bytes).unwrap();
    let o = SearchOptions::default();
    assert_eq!(back.search("caf", &o), ix.search("caf", &o));
    assert_eq!(back.len(), ix.len());
    let mut bad = bytes.clone();
    // Scribble over the postings.
    let at = bytes.len() / 2;
    for b in &mut bad[at..at + 64] {
        *b = 0xff;
    }
    let _ = SearchIndex::from_bytes(&bad);
    assert!(SearchIndex::from_bytes(&bytes[..bytes.len() / 3]).is_err());
}

#[test]
fn addresses_are_shown_and_searched_by_their_local_parts() {
    let mut b = SearchBuilder::new();
    let mut bakery = place("Boulangerie", Some("shop=bakery"), 6.13, 49.61, 0.2);
    bakery.address = Address {
        street: Some("Grand-Rue".into()),
        housenumber: Some("12".into()),
        postcode: Some("L-1660".into()),
        district: Some("Ville-Haute".into()),
        city: Some("Luxembourg".into()),
        region: Some("Canton Luxembourg".into()),
        country: Some("Lëtzebuerg".into()),
    };
    b.add(bakery.clone());
    let mut other = place("Boulangerie", Some("shop=bakery"), 5.98, 49.50, 0.2);
    other.address.city = Some("Esch-sur-Alzette".into());
    other.address.country = Some("Lëtzebuerg".into());
    b.add(other);
    let mut town = place("Esch-sur-Alzette", Some("place=town"), 5.98, 49.49, 0.6);
    town.address.country = Some("Lëtzebuerg".into());
    b.add(town);
    let ix = SearchIndex::from_bytes(&b.build().to_bytes()).unwrap();
    let o = SearchOptions::default();
    let hits = ix.search("boulangerie ville-haute", &o);
    assert_eq!(hits[0].address, bakery.address);
    assert_eq!(
        hits[0].address.to_string(),
        "Grand-Rue 12, Ville-Haute, L-1660 Luxembourg"
    );
    let city = |q: &str| ix.search(q, &o)[0].address.city.clone().unwrap();
    assert_eq!(city("boulangerie esch"), "Esch-sur-Alzette");
    assert_eq!(city("boulangerie l-1660"), "Luxembourg");
    // The country names no place, but is shown where nothing nearer is.
    assert!(ix.search("letzebuerg", &o).is_empty());
    let town = &ix.search("esch-sur-alzette", &o)[0];
    assert_eq!(town.address.to_string(), "Lëtzebuerg");
    assert!(Address::default().is_empty());
}
