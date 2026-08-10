//! Turn-by-turn instructions from a route: where it turns, forks, enters a
//! roundabout or a ramp, and which way, judged from the angles of the
//! roads that meet at each junction it passes.

use super::profile::RoadClass;
use super::{Route, RouteGraph};
use crate::geo::{LonLat, turn_angle};

/// What to do at a maneuver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManeuverKind {
    Depart,
    /// Straight on, where the road's name changes.
    Continue,
    SlightLeft,
    SlightRight,
    Left,
    Right,
    SharpLeft,
    SharpRight,
    UTurn,
    /// At a fork.
    KeepLeft,
    KeepRight,
    /// Off a motorway or trunk road, onto a ramp.
    RampLeft,
    RampRight,
    /// From a ramp onto a motorway or trunk road.
    Merge,
    /// Into a roundabout, leaving by its `exit`-th exit.
    Roundabout {
        exit: u8,
    },
    Ferry,
    Arrive,
}

/// Which side something is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Ahead,
}

/// One instruction along a route.
#[derive(Clone, Debug, PartialEq)]
pub struct Maneuver {
    pub kind: ManeuverKind,
    pub position: LonLat,
    /// The index of its position in the route's points.
    pub point: usize,
    /// Metres along the route.
    pub at: f64,
    /// Degrees from north, approaching and leaving.
    pub bearing_before: f64,
    pub bearing_after: f64,
    /// The road taken, by name, and by number.
    pub name: Option<String>,
    pub reference: Option<String>,
    /// To the next maneuver: metres, and seconds.
    pub distance: f64,
    pub duration: f64,
    /// For [`ManeuverKind::Arrive`]: the destination's side of the road.
    pub side: Side,
}

impl Maneuver {
    /// The instruction in English, as a fallback where an app does not
    /// word its own from the kind and the names.
    pub fn instruction(&self) -> String {
        let onto = match (&self.name, &self.reference) {
            (Some(n), Some(r)) => format!(" onto {n} ({r})"),
            (Some(n), None) => format!(" onto {n}"),
            (None, Some(r)) => format!(" onto {r}"),
            (None, None) => String::new(),
        };
        match self.kind {
            ManeuverKind::Depart => {
                let on = onto.replacen(" onto ", " on ", 1);
                format!("Head {}{on}", compass(self.bearing_after))
            }
            ManeuverKind::Continue => format!("Continue{onto}"),
            ManeuverKind::SlightLeft => format!("Bear left{onto}"),
            ManeuverKind::SlightRight => format!("Bear right{onto}"),
            ManeuverKind::Left => format!("Turn left{onto}"),
            ManeuverKind::Right => format!("Turn right{onto}"),
            ManeuverKind::SharpLeft => format!("Turn sharp left{onto}"),
            ManeuverKind::SharpRight => format!("Turn sharp right{onto}"),
            ManeuverKind::UTurn => format!("Make a U-turn{onto}"),
            ManeuverKind::KeepLeft => format!("Keep left{onto}"),
            ManeuverKind::KeepRight => format!("Keep right{onto}"),
            ManeuverKind::RampLeft => format!("Take the ramp on the left{onto}"),
            ManeuverKind::RampRight => format!("Take the ramp on the right{onto}"),
            ManeuverKind::Merge => format!("Merge{onto}"),
            ManeuverKind::Roundabout { exit } => {
                format!("At the roundabout, take the {} exit{onto}", ordinal(exit))
            }
            ManeuverKind::Ferry => format!("Take the ferry{onto}"),
            ManeuverKind::Arrive => match self.side {
                Side::Left => "You have arrived; your destination is on the left".into(),
                Side::Right => "You have arrived; your destination is on the right".into(),
                Side::Ahead => "You have arrived".into(),
            },
        }
    }
}

fn compass(bearing: f64) -> &'static str {
    const NAMES: [&str; 8] = [
        "north",
        "northeast",
        "east",
        "southeast",
        "south",
        "southwest",
        "west",
        "northwest",
    ];
    NAMES[(((bearing + 22.5).rem_euclid(360.0)) / 45.0) as usize % 8]
}

fn ordinal(n: u8) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// How far from a junction bearings are taken, in metres: past the
/// kinks right at it.
const LOOK: f64 = 15.0;

/// The bearing of `points` from their first point, `LOOK` metres along.
fn bearing_along(points: &[LonLat]) -> f64 {
    let mut walked = 0.0;
    for w in points.windows(2) {
        let len = w[0].distance(w[1]);
        if walked + len >= LOOK {
            let t = if len > 0.0 {
                (LOOK - walked) / len
            } else {
                0.0
            };
            return points[0].bearing(w[0].lerp(w[1], t));
        }
        walked += len;
    }
    match (points.first(), points.last()) {
        (Some(a), Some(b)) if a != b => a.bearing(*b),
        _ => 0.0,
    }
}

/// The instructions for `route`.
pub(crate) fn maneuvers(g: &RouteGraph, route: &Route) -> Vec<Maneuver> {
    let mode = route.mode;
    let mut out: Vec<Maneuver> = Vec::new();
    let names = |e: u32| {
        let info = g.edge(e);
        (
            info.name.map(str::to_owned),
            info.reference.map(str::to_owned),
        )
    };
    let bearing_at = |distance: f64, ahead: bool| -> f64 {
        let (here, _) = route.point_at(distance);
        let (there, _) = route.point_at(if ahead {
            distance + LOOK
        } else {
            distance - LOOK
        });
        if ahead {
            here.bearing(there)
        } else {
            there.bearing(here)
        }
    };
    let make =
        |kind, point: usize, before: f64, after: f64, name: (Option<String>, Option<String>)| {
            Maneuver {
                kind,
                position: route.points[point],
                point,
                at: route.distances[point],
                bearing_before: before,
                bearing_after: after,
                name: name.0,
                reference: name.1,
                distance: 0.0,
                duration: 0.0,
                side: Side::Ahead,
            }
        };

    let first = route.edges.first().map(|e| e.edge);
    out.push(make(
        ManeuverKind::Depart,
        0,
        0.0,
        bearing_at(0.0, true),
        first.map(names).unwrap_or((None, None)),
    ));

    let edges = &route.edges;
    let mut i = 0;
    while i + 1 < edges.len() {
        let (inc, outg) = (edges[i], edges[i + 1]);
        let point = inc.last_point;
        let v = {
            let info = g.edge(inc.edge);
            if inc.reversed { info.from } else { info.to }
        };
        let at = route.distances[point];
        // Turns within a step of either end are the snap's, not the route's.
        if at < 2.0 || route.distance() - at < 2.0 {
            i += 1;
            continue;
        }
        let before = bearing_at(at, false);
        let after = bearing_at(at, true);
        let angle = turn_angle(before, after);
        let (in_info, out_info) = (g.edge(inc.edge), g.edge(outg.edge));

        // The other ways on from here.
        let mut others: Vec<(f64, RoadClass)> = Vec::new();
        for arc in g.arcs(v) {
            if arc.edge == inc.edge || (arc.edge == outg.edge && arc.reversed == outg.reversed) {
                continue;
            }
            if g.weight(mode, arc.edge, arc.reversed).is_none()
                || !g.turn_allowed(
                    inc.edge << 1 | u32::from(inc.reversed),
                    arc.edge << 1 | u32::from(arc.reversed),
                    mode,
                )
            {
                continue;
            }
            let pts = g.edge_points(arc.edge, arc.reversed);
            others.push((
                turn_angle(before, bearing_along(&pts)),
                g.edge(arc.edge).class,
            ));
        }

        // Into a roundabout: count the exits passed.
        if out_info.roundabout && !in_info.roundabout {
            let mut exit = 0u8;
            let mut j = i + 1;
            while j < edges.len() && g.edge(edges[j].edge).roundabout {
                let e = edges[j];
                let info = g.edge(e.edge);
                let w = if e.reversed { info.from } else { info.to };
                let leaving = j + 1 < edges.len() && !g.edge(edges[j + 1].edge).roundabout;
                let exits_here = g.arcs(w).any(|arc| {
                    !g.edge(arc.edge).roundabout
                        && arc.edge != e.edge
                        && g.weight(mode, arc.edge, arc.reversed).is_some()
                });
                if exits_here || leaving {
                    exit = exit.saturating_add(1);
                }
                if leaving {
                    break;
                }
                j += 1;
            }
            let taken = edges
                .get(j + 1)
                .map(|e| names(e.edge))
                .unwrap_or((None, None));
            out.push(make(
                ManeuverKind::Roundabout { exit: exit.max(1) },
                point,
                before,
                after,
                taken,
            ));
            i = j + 1;
            continue;
        }
        if in_info.roundabout {
            i += 1;
            continue;
        }

        let name_changed = names(outg.edge) != names(inc.edge)
            && (out_info.name.is_some() || out_info.reference.is_some());
        let highway = |c: RoadClass| matches!(c, RoadClass::Motorway | RoadClass::Trunk);
        let kind = if out_info.class == RoadClass::Ferry && in_info.class != RoadClass::Ferry {
            Some(ManeuverKind::Ferry)
        } else if highway(in_info.class) && !in_info.link && out_info.link {
            Some(if angle < 0.0 {
                ManeuverKind::RampLeft
            } else {
                ManeuverKind::RampRight
            })
        } else if in_info.link && highway(out_info.class) && !out_info.link {
            Some(ManeuverKind::Merge)
        } else if others.is_empty() {
            // A bend, not a junction: only a new name is worth saying.
            (name_changed && angle.abs() < 45.0).then_some(ManeuverKind::Continue)
        } else if angle.abs() < 25.0 {
            // Straight on, or one side of a fork.
            match others.iter().find(|(a, c)| {
                (a - angle).abs() < 40.0 && c.is_major() == out_info.class.is_major()
            }) {
                Some((other, _)) => Some(if angle < *other {
                    ManeuverKind::KeepLeft
                } else {
                    ManeuverKind::KeepRight
                }),
                None => name_changed.then_some(ManeuverKind::Continue),
            }
        } else {
            let a = angle.abs();
            let left = angle < 0.0;
            Some(match a {
                a if a < 50.0 => {
                    if left {
                        ManeuverKind::SlightLeft
                    } else {
                        ManeuverKind::SlightRight
                    }
                }
                a if a < 125.0 => {
                    if left {
                        ManeuverKind::Left
                    } else {
                        ManeuverKind::Right
                    }
                }
                a if a < 170.0 => {
                    if left {
                        ManeuverKind::SharpLeft
                    } else {
                        ManeuverKind::SharpRight
                    }
                }
                _ => ManeuverKind::UTurn,
            })
        };
        if let Some(kind) = kind {
            out.push(make(kind, point, before, after, names(outg.edge)));
        }
        i += 1;
    }

    let last = route.points.len() - 1;
    let end_at = route.distance();
    let before = bearing_at(end_at, false);
    let mut arrive = make(ManeuverKind::Arrive, last, before, before, (None, None));
    let to_query = route.points[last].bearing(route.end.query);
    if route.end.distance > 3.0 {
        let side = turn_angle(before, to_query);
        arrive.side = if side < -20.0 && side > -160.0 {
            Side::Left
        } else if side > 20.0 && side < 160.0 {
            Side::Right
        } else {
            Side::Ahead
        };
    }
    out.push(arrive);

    for k in 0..out.len() - 1 {
        let (a, b) = (out[k].point, out[k + 1].point);
        out[k].distance = route.distances[b] - route.distances[a];
        out[k].duration = route.times[b] - route.times[a];
    }
    // Near the start the first turn may coincide with the departure.
    out.dedup_by(|b, a| b.point == a.point && b.kind == a.kind);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(compass(2.0), "north");
        assert_eq!(compass(100.0), "east");
        assert_eq!(compass(350.0), "north");
        assert_eq!(ordinal(1), "1st");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(11), "11th");
        assert_eq!(ordinal(23), "23rd");
    }
}
