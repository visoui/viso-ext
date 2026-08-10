//! What OpenStreetMap tags mean for travel: which ways a car, a bicycle or
//! a walker may use, in which directions, how fast, and which barriers on
//! nodes stop them.

/// How the route is travelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Car,
    Bike,
    Foot,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Car, Mode::Bike, Mode::Foot];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub(crate) const fn bit(self) -> u8 {
        1 << self as u8
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Car => "car",
            Mode::Bike => "bike",
            Mode::Foot => "foot",
        }
    }

    pub fn from_name(name: &str) -> Option<Mode> {
        match name {
            "car" | "drive" | "driving" => Some(Mode::Car),
            "bike" | "bicycle" | "cycling" => Some(Mode::Bike),
            "foot" | "walk" | "walking" => Some(Mode::Foot),
            _ => None,
        }
    }
}

/// The kind of way, coarsely: what a turn instruction or a style needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum RoadClass {
    Motorway,
    Trunk,
    Primary,
    Secondary,
    Tertiary,
    Unclassified,
    Residential,
    LivingStreet,
    Service,
    Track,
    Cycleway,
    Path,
    Footway,
    Pedestrian,
    Steps,
    Ferry,
}

impl RoadClass {
    pub(crate) fn from_u8(v: u8) -> RoadClass {
        use RoadClass::*;
        const ALL: [RoadClass; 16] = [
            Motorway,
            Trunk,
            Primary,
            Secondary,
            Tertiary,
            Unclassified,
            Residential,
            LivingStreet,
            Service,
            Track,
            Cycleway,
            Path,
            Footway,
            Pedestrian,
            Steps,
            Ferry,
        ];
        ALL.get(v as usize).copied().unwrap_or(Service)
    }

    /// Roads meant for through traffic, by the rank a turn onto them has.
    pub fn is_major(self) -> bool {
        self <= RoadClass::Tertiary
    }
}

/// Edge flags.
pub(crate) mod flags {
    pub const ROUNDABOUT: u16 = 1;
    pub const LINK: u16 = 2;
    pub const TUNNEL: u16 = 4;
    pub const BRIDGE: u16 = 8;
    pub const TOLL: u16 = 16;
    pub const UNPAVED: u16 = 32;
    /// Set per mode (`<< mode.index()`): the edge is not both reachable
    /// from and left into the mode's main network, by its one-ways and
    /// barriers, so routes neither start nor end on it.
    pub const OFF_MAIN_CAR: u16 = 1 << 8;
}

/// What a way means for travel: its class, its speed per mode and
/// direction (km/h, 0 where it may not be used), and how it is named.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WayAttrs {
    pub class: Option<RoadClass>,
    /// `speeds[mode][0]` along the way's node order, `[1]` against it.
    pub speeds: [[u8; 2]; 3],
    pub roundabout: bool,
    pub link: bool,
    pub tunnel: bool,
    pub bridge: bool,
    pub toll: bool,
    pub unpaved: bool,
    pub name: Option<String>,
    pub reference: Option<String>,
    /// A ferry's crossing time, from its `duration` tag, in minutes.
    pub ferry_minutes: Option<f32>,
}

impl WayAttrs {
    pub fn usable(&self) -> bool {
        self.speeds.iter().flatten().any(|&s| s > 0)
    }

    pub(crate) fn flags(&self) -> u16 {
        let mut f = 0;
        for (on, bit) in [
            (self.roundabout, flags::ROUNDABOUT),
            (self.link, flags::LINK),
            (self.tunnel, flags::TUNNEL),
            (self.bridge, flags::BRIDGE),
            (self.toll, flags::TOLL),
            (self.unpaved, flags::UNPAVED),
        ] {
            if on {
                f |= bit;
            }
        }
        f
    }
}

/// Tags of a way or node, looked up by key.
pub trait Tags {
    fn tag(&self, key: &str) -> Option<&str>;
}

impl<K: AsRef<str>, V: AsRef<str>> Tags for [(K, V)] {
    fn tag(&self, key: &str) -> Option<&str> {
        self.iter()
            .find(|(k, _)| k.as_ref() == key)
            .map(|(_, v)| v.as_ref())
    }
}

impl<K: AsRef<str>, V: AsRef<str>, const N: usize> Tags for [(K, V); N] {
    fn tag(&self, key: &str) -> Option<&str> {
        self.as_slice().tag(key)
    }
}

impl<K: AsRef<str>, V: AsRef<str>> Tags for Vec<(K, V)> {
    fn tag(&self, key: &str) -> Option<&str> {
        self.as_slice().tag(key)
    }
}

impl<S: std::hash::BuildHasher> Tags for std::collections::HashMap<String, String, S> {
    fn tag(&self, key: &str) -> Option<&str> {
        self.get(key).map(String::as_str)
    }
}

/// How an access tag value treats a mode.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Access {
    Yes,
    /// Allowed, but only to reach a place on it: discouraged as a through
    /// route.
    Destination,
    No,
}

fn access_value(v: &str) -> Option<Access> {
    // Several values ("yes;destination") take the first.
    match v.split(';').next().unwrap_or(v).trim() {
        "yes" | "permissive" | "designated" | "official" | "public" | "permit" => Some(Access::Yes),
        "destination" | "delivery" | "customers" | "discouraged" | "local" => {
            Some(Access::Destination)
        }
        "no" | "private" | "agricultural" | "forestry" | "emergency" | "military"
        | "restricted" | "psv" | "bus" | "unknown" => Some(Access::No),
        _ => None,
    }
}

/// The most specific access tag of `keys` (general first) that says
/// something, else `default`.
fn access(tags: &(impl Tags + ?Sized), keys: &[&str], default: Access) -> Access {
    let mut result = default;
    for key in keys {
        if let Some(a) = tags.tag(key).and_then(access_value) {
            result = a;
        }
    }
    result
}

const CAR_KEYS: [&str; 4] = ["access", "vehicle", "motor_vehicle", "motorcar"];
const BIKE_KEYS: [&str; 3] = ["access", "vehicle", "bicycle"];
const FOOT_KEYS: [&str; 2] = ["access", "foot"];

/// A `maxspeed` value in km/h: numbers, `mph`, and the common
/// country-coded zones.
pub fn parse_maxspeed(v: &str) -> Option<f64> {
    let v = v.split(';').next()?.trim();
    match v {
        "walk" => return Some(6.0),
        "none" | "signals" => return None,
        _ => {}
    }
    if let Some((_, zone)) = v.split_once(':') {
        return match zone {
            "urban" | "zone30" | "zone:30" => Some(if zone == "urban" { 50.0 } else { 30.0 }),
            "zone20" => Some(20.0),
            "living_street" | "walk" => Some(7.0),
            "rural" => Some(if v.starts_with("DE") || v.starts_with("AT") {
                100.0
            } else {
                80.0
            }),
            "trunk" => Some(100.0),
            "motorway" => Some(if v.starts_with("DE") { 130.0 } else { 120.0 }),
            "bicycle_road" | "cyclestreet" => Some(30.0),
            _ => None,
        };
    }
    let (number, mph) = match v.strip_suffix("mph") {
        Some(n) => (n.trim(), true),
        None => (
            v.trim_end_matches("km/h").trim_end_matches("kmh").trim(),
            false,
        ),
    };
    let n: f64 = number.parse().ok()?;
    if !(1.0..=300.0).contains(&n) {
        return None;
    }
    Some(if mph { n * 1.609_344 } else { n })
}

/// A `duration` value (`HH:MM`, `HH:MM:SS`, `MM` or ISO 8601 `PT1H30M`)
/// in minutes.
pub fn parse_duration_minutes(v: &str) -> Option<f32> {
    let v = v.trim();
    if let Some(iso) = v.strip_prefix("PT").or_else(|| v.strip_prefix("pt")) {
        let mut minutes = 0.0f32;
        let mut number = String::new();
        for c in iso.chars() {
            if c.is_ascii_digit() || c == '.' {
                number.push(c);
                continue;
            }
            let n: f32 = number.parse().ok()?;
            number.clear();
            minutes += match c.to_ascii_uppercase() {
                'H' => n * 60.0,
                'M' => n,
                'S' => n / 60.0,
                _ => return None,
            };
        }
        return (minutes > 0.0).then_some(minutes);
    }
    let parts: Vec<f32> = v
        .split(':')
        .map(|p| p.trim().parse().ok())
        .collect::<Option<_>>()?;
    let minutes = match parts[..] {
        [m] => m,
        [h, m] => h * 60.0 + m,
        [h, m, s] => h * 60.0 + m + s / 60.0,
        _ => return None,
    };
    (minutes > 0.0).then_some(minutes)
}

fn yes(v: Option<&str>) -> bool {
    matches!(v, Some("yes" | "true" | "1"))
}

/// Speeds per class with no `maxspeed`, km/h: car, bike, foot. Car
/// speeds are typical averages, below the legal limits.
fn defaults(class: RoadClass) -> [f64; 3] {
    use RoadClass::*;
    match class {
        Motorway => [105.0, 0.0, 0.0],
        Trunk => [85.0, 14.0, 5.0],
        Primary => [60.0, 16.0, 5.0],
        Secondary => [52.0, 17.0, 5.0],
        Tertiary => [42.0, 17.0, 5.0],
        Unclassified => [33.0, 17.0, 5.0],
        Residential => [27.0, 17.0, 5.0],
        LivingStreet => [10.0, 12.0, 5.0],
        Service => [15.0, 14.0, 5.0],
        Track => [10.0, 12.0, 5.0],
        Cycleway => [0.0, 19.0, 5.0],
        Path => [0.0, 13.0, 4.5],
        Footway => [0.0, 0.0, 5.0],
        Pedestrian => [0.0, 0.0, 5.0],
        Steps => [0.0, 0.0, 2.5],
        Ferry => [20.0, 20.0, 20.0],
    }
}

/// What a way means for travel; `None` for ways no mode may use.
pub fn classify_way(tags: &(impl Tags + ?Sized)) -> Option<WayAttrs> {
    use RoadClass::*;
    let highway = tags.tag("highway");
    let ferry = tags.tag("route") == Some("ferry");
    let (class, link) = if ferry {
        (Ferry, false)
    } else {
        match highway? {
            "motorway" => (Motorway, false),
            "motorway_link" => (Motorway, true),
            "trunk" => (Trunk, false),
            "trunk_link" => (Trunk, true),
            "primary" => (Primary, false),
            "primary_link" => (Primary, true),
            "secondary" => (Secondary, false),
            "secondary_link" => (Secondary, true),
            "tertiary" => (Tertiary, false),
            "tertiary_link" => (Tertiary, true),
            "unclassified" | "road" => (Unclassified, false),
            "residential" => (Residential, false),
            "living_street" => (LivingStreet, false),
            "service" => (Service, false),
            "track" => (Track, false),
            "cycleway" => (Cycleway, false),
            "path" | "bridleway" => (Path, false),
            "footway" | "corridor" => (Footway, false),
            "pedestrian" => (Pedestrian, false),
            "steps" => (Steps, false),
            _ => return None,
        }
    };
    if !ferry && tags.tag("area") == Some("yes") {
        return None;
    }
    if matches!(tags.tag("impassable"), Some("yes"))
        || matches!(tags.tag("construction"), Some(c) if !c.is_empty() && c != "no")
    {
        return None;
    }
    let base = defaults(class);
    let unpaved = matches!(
        tags.tag("surface"),
        Some(
            "unpaved"
                | "gravel"
                | "fine_gravel"
                | "dirt"
                | "earth"
                | "ground"
                | "grass"
                | "sand"
                | "mud"
                | "compacted"
                | "pebblestone"
                | "woodchips"
        )
    ) || matches!(tags.tag("tracktype"), Some("grade3" | "grade4" | "grade5"));

    // Car.
    let car_default = if base[0] > 0.0 {
        Access::Yes
    } else {
        Access::No
    };
    let car_access = if ferry {
        access(tags, &["motor_vehicle", "motorcar"], Access::Yes)
    } else {
        access(tags, &CAR_KEYS, car_default)
    };
    let mut car = match car_access {
        Access::No => 0.0,
        _ => {
            let posted = tags.tag("maxspeed").and_then(parse_maxspeed);
            let mut s = match posted {
                // Traffic runs below the limit, and further below it on
                // slower roads, where junctions are closer together.
                Some(limit) => limit * if limit >= 90.0 { 0.85 } else { 0.7 },
                None => base[0],
            };
            if class == Service && matches!(tags.tag("service"), Some("parking_aisle" | "driveway"))
            {
                s = s.min(10.0);
            }
            if unpaved {
                s *= 0.6;
            }
            if car_access == Access::Destination {
                s *= 0.5;
            }
            s.max(if base[0] > 0.0 || car_access != Access::No {
                3.0
            } else {
                0.0
            })
        }
    };
    if !ferry && base[0] == 0.0 && car_access != Access::Yes {
        car = 0.0;
    }

    // Bicycle.
    let bike_default = match class {
        Motorway => Access::No,
        Footway | Pedestrian | Steps => Access::No,
        _ => Access::Yes,
    };
    let bike_access = access(tags, &BIKE_KEYS, bike_default);
    let mut bike = match (bike_access, tags.tag("bicycle")) {
        (Access::No, Some("dismount")) => 5.0,
        (Access::No, _) => 0.0,
        _ => {
            let mut s = if base[1] > 0.0 { base[1] } else { 14.0 };
            if matches!(tags.tag("bicycle"), Some("dismount")) {
                s = 5.0;
            } else if matches!(tags.tag("bicycle"), Some("use_sidepath")) {
                s *= 0.5;
            }
            if unpaved {
                s *= 0.7;
            }
            if bike_access == Access::Destination {
                s *= 0.7;
            }
            s
        }
    };
    if class == Steps && !matches!(tags.tag("bicycle"), Some("yes" | "designated")) {
        bike = 0.0;
    }
    if matches!(tags.tag("bicycle"), Some("dismount")) {
        bike = 5.0;
    }

    // Foot.
    let foot_default = match class {
        Motorway => Access::No,
        Trunk if yes(tags.tag("motorroad")) => Access::No,
        _ if yes(tags.tag("motorroad")) => Access::No,
        _ => Access::Yes,
    };
    let foot = match access(tags, &FOOT_KEYS, foot_default) {
        Access::No => 0.0,
        _ => base[2],
    };
    if yes(tags.tag("motorroad")) {
        bike = 0.0;
    }

    // Directions.
    let roundabout = matches!(tags.tag("junction"), Some("roundabout" | "circular"));
    let oneway = tags.tag("oneway");
    let mut forward_only = roundabout || (class == Motorway) || yes(oneway);
    let mut backward_only = matches!(oneway, Some("-1" | "reverse"));
    if matches!(oneway, Some("no")) {
        forward_only = false;
        backward_only = false;
    }
    if backward_only {
        forward_only = false;
    }
    let car_closed = matches!(oneway, Some("reversible" | "alternating"));
    let directions = |speed: f64, fwd_only: bool, bwd_only: bool| -> [u8; 2] {
        // Slow but usable stays usable.
        let s = if speed > 0.0 {
            speed.round().clamp(1.0, 250.0) as u8
        } else {
            0
        };
        [if bwd_only { 0 } else { s }, if fwd_only { 0 } else { s }]
    };
    let bike_contraflow = matches!(tags.tag("oneway:bicycle"), Some("no"))
        || tags
            .tag("cycleway")
            .is_some_and(|c| c.starts_with("opposite"))
        || tags
            .tag("cycleway:left")
            .is_some_and(|c| c.starts_with("opposite"))
        || tags
            .tag("cycleway:right")
            .is_some_and(|c| c.starts_with("opposite"));
    let bike_oneway = yes(tags.tag("oneway:bicycle"));
    let (bike_fwd, bike_bwd) = if bike_contraflow {
        (false, false)
    } else {
        (forward_only || bike_oneway, backward_only)
    };
    let foot_fwd = yes(tags.tag("oneway:foot"));
    let speeds = [
        if car_closed {
            [0, 0]
        } else {
            directions(car, forward_only, backward_only)
        },
        directions(bike, bike_fwd, bike_bwd),
        directions(foot, foot_fwd, false),
    ];
    let attrs = WayAttrs {
        class: Some(class),
        speeds,
        roundabout,
        link,
        tunnel: tags.tag("tunnel").is_some_and(|t| t != "no"),
        bridge: tags.tag("bridge").is_some_and(|t| t != "no"),
        toll: yes(tags.tag("toll")),
        unpaved,
        name: tags
            .tag("name")
            .filter(|n| !n.is_empty())
            .map(str::to_owned),
        reference: tags.tag("ref").filter(|n| !n.is_empty()).map(str::to_owned),
        ferry_minutes: if ferry {
            tags.tag("duration").and_then(parse_duration_minutes)
        } else {
            None
        },
    };
    attrs.usable().then_some(attrs)
}

/// The modes a node stops (a bit per [`Mode`]), from its `barrier` and
/// access tags; 0 for nodes that stop no one.
pub fn barrier_modes(tags: &(impl Tags + ?Sized)) -> u8 {
    let Some(barrier) = tags.tag("barrier") else {
        return 0;
    };
    let car = Mode::Car.bit();
    let bike = Mode::Bike.bit();
    let foot = Mode::Foot.bit();
    let mut blocked = match barrier {
        "bollard" | "block" | "jersey_barrier" | "chain" | "log" | "rope"
        | "motorcycle_barrier" | "planter" => car,
        "cycle_barrier" | "swing_gate" => car,
        "kissing_gate" | "stile" | "turnstile" | "full-height_turnstile" | "step" => car | bike,
        "wall" | "fence" | "hedge" | "retaining_wall" | "ditch" | "city_wall" | "debris" => {
            car | bike | foot
        }
        "gate" | "lift_gate" | "toll_booth" | "border_control" | "entrance" | "cattle_grid"
        | "height_restrictor" | "sliding_gate" | "barrier_board" => 0,
        _ => 0,
    };
    let checks: [(Mode, &[&str]); 3] = [
        (Mode::Car, &CAR_KEYS),
        (Mode::Bike, &BIKE_KEYS),
        (Mode::Foot, &FOOT_KEYS),
    ];
    for (mode, keys) in checks {
        let default = if blocked & mode.bit() != 0 {
            Access::No
        } else {
            Access::Yes
        };
        match access(tags, keys, default) {
            Access::No => blocked |= mode.bit(),
            _ => blocked &= !mode.bit(),
        }
    }
    // Locked gates with no access tags stay passable: maps rarely say
    // whether they are locked, and closed ones are tagged.
    if matches!(tags.tag("locked"), Some("yes")) {
        blocked |= car | bike;
    }
    blocked
}

/// Whether a node holds traffic lights (`highway=traffic_signals`), and
/// for which direction of the way they stand, from
/// `traffic_signals:direction` or `direction`.
pub fn traffic_signals(tags: &(impl Tags + ?Sized)) -> Option<super::SignalDirection> {
    use super::SignalDirection::*;
    if tags.tag("highway") != Some("traffic_signals") {
        return None;
    }
    Some(
        match tags
            .tag("traffic_signals:direction")
            .or_else(|| tags.tag("direction"))
        {
            Some("forward") => Forward,
            Some("backward") => Backward,
            _ => Both,
        },
    )
}

/// A turn restriction relation: its kind and the modes it binds, from
/// `restriction`, `restriction:<mode>` and `except` tags.
pub fn classify_restriction(tags: &(impl Tags + ?Sized)) -> Option<(bool, u8)> {
    if tags.tag("type") != Some("restriction") {
        return None;
    }
    let (value, mut modes) = match tags.tag("restriction") {
        Some(v) => (v, Mode::Car.bit() | Mode::Bike.bit()),
        None => {
            if let Some(v) = tags
                .tag("restriction:motorcar")
                .or_else(|| tags.tag("restriction:motor_vehicle"))
            {
                (v, Mode::Car.bit())
            } else {
                (tags.tag("restriction:bicycle")?, Mode::Bike.bit())
            }
        }
    };
    let only = if value.starts_with("only_") {
        true
    } else if value.starts_with("no_") {
        false
    } else {
        return None;
    };
    if let Some(except) = tags.tag("except") {
        for e in except.split(';') {
            match e.trim() {
                "bicycle" => modes &= !Mode::Bike.bit(),
                "motorcar" | "motor_vehicle" => modes &= !Mode::Car.bit(),
                _ => {}
            }
        }
    }
    (modes != 0).then_some((only, modes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn way(tags: &[(&str, &str)]) -> Option<WayAttrs> {
        classify_way(tags)
    }

    #[test]
    fn modes_and_directions() {
        let res = way(&[("highway", "residential"), ("name", "Rue Grimaldi")]).unwrap();
        assert_eq!(res.speeds, [[27, 27], [17, 17], [5, 5]]);
        assert_eq!(res.name.as_deref(), Some("Rue Grimaldi"));

        let one = way(&[("highway", "residential"), ("oneway", "yes")]).unwrap();
        assert_eq!(one.speeds[0], [27, 0]);
        assert_eq!(one.speeds[1], [17, 0]);
        assert_eq!(one.speeds[2], [5, 5]);
        let contra = way(&[
            ("highway", "residential"),
            ("oneway", "yes"),
            ("oneway:bicycle", "no"),
        ])
        .unwrap();
        assert_eq!(contra.speeds[1], [17, 17]);
        let rev = way(&[("highway", "primary"), ("oneway", "-1"), ("maxspeed", "50")]).unwrap();
        assert_eq!(rev.speeds[0], [0, 35]);

        let motorway = way(&[("highway", "motorway"), ("maxspeed", "130")]).unwrap();
        assert_eq!(motorway.speeds[0], [111, 0]);
        assert_eq!(motorway.speeds[1], [0, 0]);
        assert_eq!(motorway.speeds[2], [0, 0]);
        let ring = way(&[("highway", "tertiary"), ("junction", "roundabout")]).unwrap();
        assert!(ring.roundabout);
        assert_eq!(ring.speeds[0][1], 0);

        let footway = way(&[("highway", "footway")]).unwrap();
        assert_eq!(footway.speeds, [[0, 0], [0, 0], [5, 5]]);
        let shared = way(&[("highway", "footway"), ("bicycle", "yes")]).unwrap();
        assert_eq!(shared.speeds[1], [14, 14]);
        assert_eq!(way(&[("highway", "service"), ("access", "private")]), None);
        let private_car = way(&[("highway", "service"), ("motor_vehicle", "no")]).unwrap();
        assert_eq!(private_car.speeds[0], [0, 0]);
        assert_eq!(way(&[("highway", "pedestrian"), ("area", "yes")]), None);
        assert_eq!(way(&[("highway", "proposed")]), None);
        assert_eq!(way(&[("building", "yes")]), None);
        let ferry = way(&[("route", "ferry"), ("duration", "01:30")]).unwrap();
        assert_eq!(ferry.ferry_minutes, Some(90.0));
        assert_eq!(ferry.class, Some(RoadClass::Ferry));
    }

    #[test]
    fn values_parse() {
        assert_eq!(parse_maxspeed("50"), Some(50.0));
        assert_eq!(parse_maxspeed("30 mph").map(|v| v.round()), Some(48.0));
        assert_eq!(parse_maxspeed("DE:urban"), Some(50.0));
        assert_eq!(parse_maxspeed("FR:zone30"), Some(30.0));
        assert_eq!(parse_maxspeed("none"), None);
        assert_eq!(parse_duration_minutes("PT1H15M"), Some(75.0));
        assert_eq!(parse_duration_minutes("45"), Some(45.0));
        assert_eq!(parse_duration_minutes("0:20:30"), Some(20.5));
    }

    #[test]
    fn barriers_and_restrictions() {
        assert_eq!(barrier_modes(&[("barrier", "bollard")]), Mode::Car.bit());
        assert_eq!(barrier_modes(&[("barrier", "gate")]), 0);
        assert_eq!(
            barrier_modes(&[("barrier", "gate"), ("access", "private")]),
            7
        );
        assert_eq!(
            barrier_modes(&[("barrier", "gate"), ("access", "no"), ("foot", "yes")]),
            3
        );
        assert_eq!(barrier_modes(&[("barrier", "stile")]), 3);
        assert_eq!(barrier_modes(&[("highway", "crossing")]), 0);
        assert_eq!(
            classify_restriction(&[("type", "restriction"), ("restriction", "no_left_turn")]),
            Some((false, 3))
        );
        assert_eq!(
            classify_restriction(&[
                ("type", "restriction"),
                ("restriction", "only_straight_on"),
                ("except", "bicycle")
            ]),
            Some((true, 1))
        );
        assert_eq!(classify_restriction(&[("type", "multipolygon")]), None);
    }
}
