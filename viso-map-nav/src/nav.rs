//! Following a route: position fixes matched onto it, how far along and
//! how long to go, what comes next and when to say so, arrival, and
//! leaving the route.

use crate::geo::{self, Frame, LonLat, turn_angle};
use crate::graph::{Maneuver, ManeuverKind, Mode, Route, RouteGraph, SNAP_DISTANCE};

/// A position fix, as a location service gives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub position: LonLat,
    /// The radius the true position lies within, metres.
    pub accuracy: f64,
    /// Direction of travel, degrees from north, where known.
    pub heading: Option<f64>,
    /// Metres per second, where known.
    pub speed: Option<f64>,
    /// Seconds, on any clock that does not go back.
    pub time: f64,
}

impl Fix {
    pub fn new(position: LonLat, time: f64) -> Fix {
        Fix {
            position,
            accuracy: 10.0,
            heading: None,
            speed: None,
            time,
        }
    }
}

/// How a session judges a traveller's progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavOptions {
    /// Farther from the route than this, in metres (or one and a half
    /// times the fix's accuracy, if larger), the traveller may have left it.
    pub off_route_distance: f64,
    /// For this many seconds, they have left it.
    pub off_route_grace: f64,
    /// Within this many metres of the end, they have arrived.
    pub arrive_distance: f64,
    /// Instructions are announced this many seconds ahead, early and
    /// again shortly before; at least the paired metres.
    pub announce_early: (f64, f64),
    pub announce_late: (f64, f64),
}

impl NavOptions {
    /// Defaults for a mode of travel.
    pub fn for_mode(mode: Mode) -> NavOptions {
        match mode {
            Mode::Car => NavOptions {
                off_route_distance: 40.0,
                off_route_grace: 4.0,
                arrive_distance: 25.0,
                announce_early: (30.0, 300.0),
                announce_late: (8.0, 60.0),
            },
            Mode::Bike => NavOptions {
                off_route_distance: 30.0,
                off_route_grace: 5.0,
                arrive_distance: 20.0,
                announce_early: (25.0, 120.0),
                announce_late: (8.0, 30.0),
            },
            Mode::Foot => NavOptions {
                off_route_distance: 25.0,
                off_route_grace: 8.0,
                arrive_distance: 15.0,
                announce_early: (40.0, 60.0),
                announce_late: (10.0, 15.0),
            },
        }
    }
}

/// Where the traveller is with respect to the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavState {
    /// On the route.
    OnRoute,
    /// Off it for a moment; perhaps a poor fix.
    Uncertain,
    /// Off it for longer than the grace: time for a new route.
    OffRoute,
    Arrived,
}

/// An instruction to say now.
#[derive(Clone, Debug, PartialEq)]
pub struct Announcement {
    /// The maneuver, by index in the route's.
    pub maneuver: usize,
    /// Metres before it, as said.
    pub distance: f64,
    /// Whether this is the announcement right before it.
    pub imminent: bool,
    /// In English, as a fallback.
    pub text: String,
}

/// What a fix tells.
#[derive(Clone, Debug, PartialEq)]
pub struct NavUpdate {
    pub state: NavState,
    /// The fix put onto the route.
    pub matched: LonLat,
    /// The route's bearing there.
    pub bearing: f64,
    /// Metres along the route.
    pub along: f64,
    /// From the fix to the route, metres.
    pub off_distance: f64,
    pub remaining_distance: f64,
    /// Seconds, at the pace travelled so far.
    pub remaining_time: f64,
    /// The time of arrival, on the fixes' clock.
    pub eta: f64,
    /// The next maneuver, by index in the route's.
    pub next: Option<usize>,
    pub distance_to_next: f64,
    pub announcement: Option<Announcement>,
}

/// Navigation along one route, fed with fixes.
pub struct NavSession {
    route: Route,
    options: NavOptions,
    along: f64,
    started: bool,
    last_time: Option<f64>,
    off_since: Option<f64>,
    arrived: bool,
    /// Stages announced per maneuver: bit 0 early, bit 1 late.
    announced: Vec<u8>,
    /// Planned seconds per real second, smoothed.
    pace: f64,
}

impl NavSession {
    pub fn new(route: Route) -> NavSession {
        let options = NavOptions::for_mode(route.mode);
        NavSession::with_options(route, options)
    }

    pub fn with_options(route: Route, options: NavOptions) -> NavSession {
        let announced = vec![0; route.maneuvers.len()];
        NavSession {
            route,
            options,
            along: 0.0,
            started: false,
            last_time: None,
            off_since: None,
            arrived: false,
            announced,
            pace: 1.0,
        }
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    pub fn options(&self) -> &NavOptions {
        &self.options
    }

    /// Takes a new route, as after a reroute, keeping the pace learned.
    pub fn replace_route(&mut self, route: Route) {
        let pace = self.pace;
        *self = NavSession::with_options(route, self.options);
        self.pace = pace;
    }

    /// A new route from the fix to the old one's destination, starting
    /// along the direction of travel; the session switches to it.
    pub fn reroute(&mut self, graph: &RouteGraph, fix: &Fix) -> Option<&Route> {
        let mode = self.route.mode;
        let start = match fix.heading.filter(|_| fix.speed.is_none_or(|s| s > 1.0)) {
            Some(h) => graph.snap_heading(fix.position, h, mode, SNAP_DISTANCE),
            None => graph.snap(fix.position, mode, SNAP_DISTANCE),
        }?;
        let mut end = self.route.end;
        // The goal stays where it was asked for.
        end.direction = None;
        let route = graph.router().route_snapped(start, end, mode)?;
        self.replace_route(route);
        Some(&self.route)
    }

    /// Matches `fix` onto the route and says where the traveller is.
    pub fn update(&mut self, fix: Fix) -> NavUpdate {
        let route = &self.route;
        let (matched, along, off, segment) = self.match_fix(&fix);
        let threshold = self
            .options
            .off_route_distance
            .max((fix.accuracy * 1.5).min(100.0));
        let on = off <= threshold;

        // Pace: planned seconds covered per real second, once moving.
        if let Some(last) = self.last_time {
            let dt = fix.time - last;
            if on && dt > 0.5 && along > self.along {
                let planned = route.time_at(along) - route.time_at(self.along);
                let ratio = (planned / dt).clamp(0.3, 3.0);
                self.pace += (ratio - self.pace) * 0.15;
            }
        }
        if on && (along >= self.along || route.mode == Mode::Foot) {
            self.along = along;
        }
        if on {
            self.started = true;
        }
        self.last_time = Some(fix.time);

        let state = if self.arrived {
            NavState::Arrived
        } else if on {
            self.off_since = None;
            if route.distance() - self.along <= self.options.arrive_distance && self.started {
                self.arrived = true;
                NavState::Arrived
            } else {
                NavState::OnRoute
            }
        } else {
            let since = *self.off_since.get_or_insert(fix.time);
            if fix.time - since >= self.options.off_route_grace {
                NavState::OffRoute
            } else {
                NavState::Uncertain
            }
        };

        let along = self.along;
        let remaining_distance = (route.distance() - along).max(0.0);
        let planned_left = (route.duration() - route.time_at(along)).max(0.0);
        let remaining_time = planned_left / self.pace.clamp(0.5, 1.5);
        let next = route
            .maneuvers
            .iter()
            .position(|m| m.at > along + 1.0 && m.kind != ManeuverKind::Depart);
        let distance_to_next = next.map_or(remaining_distance, |i| route.maneuvers[i].at - along);
        let bearing = {
            let (a, b) = (
                route.points[segment],
                route.points[(segment + 1).min(route.points.len() - 1)],
            );
            if a == b { 0.0 } else { a.bearing(b) }
        };
        let announcement = match (state, next) {
            (NavState::OnRoute, Some(i)) => self.announce(i, distance_to_next, fix.speed),
            _ => None,
        };
        NavUpdate {
            state,
            matched: if on { matched } else { fix.position },
            bearing,
            along,
            off_distance: off,
            remaining_distance,
            remaining_time,
            eta: fix.time + remaining_time,
            next,
            distance_to_next,
            announcement,
        }
    }

    /// The best place on the route for `fix`: near the last one, ahead of
    /// it rather than behind, and running the way the fix heads.
    fn match_fix(&self, fix: &Fix) -> (LonLat, f64, f64, usize) {
        let route = &self.route;
        let frame = Frame::new(fix.position);
        let reach = 150.0 + fix.speed.unwrap_or(15.0).max(0.0) * 20.0;
        let (lo, hi) = if self.started {
            (self.along - 40.0, self.along + reach)
        } else {
            (f64::NEG_INFINITY, f64::INFINITY)
        };
        let mut best: Option<(f64, LonLat, f64, f64, usize)> = None;
        let search = |lo: f64, hi: f64, best: &mut Option<(f64, LonLat, f64, f64, usize)>| {
            let first = route
                .distances
                .partition_point(|&d| d < lo)
                .saturating_sub(1);
            for i in first..route.points.len() - 1 {
                if route.distances[i] > hi {
                    break;
                }
                let (a, b) = (route.points[i], route.points[i + 1]);
                let hit = geo::project_on_segment((0.0, 0.0), frame.project(a), frame.project(b));
                let along =
                    route.distances[i] + (route.distances[i + 1] - route.distances[i]) * hit.t;
                let mut score = hit.distance;
                if let (Some(h), true) = (fix.heading, fix.speed.is_none_or(|s| s > 1.5))
                    && a != b
                {
                    score += turn_angle(h, a.bearing(b)).abs() / 180.0 * 25.0;
                }
                if self.started && along < self.along - 5.0 {
                    score += (self.along - along) * 0.5;
                }
                if best.as_ref().is_none_or(|b| score < b.0) {
                    *best = Some((score, a.lerp(b, hit.t), along, hit.distance, i));
                }
            }
        };
        search(lo, hi, &mut best);
        // Far from the window, look along the whole route: the fix may have
        // jumped, or the traveller rejoined further on.
        if best
            .as_ref()
            .is_none_or(|b| b.3 > self.options.off_route_distance)
            && self.started
        {
            let mut wide = None;
            search(f64::NEG_INFINITY, f64::INFINITY, &mut wide);
            if let Some(w) = wide
                && best.as_ref().is_none_or(|b| w.3 < b.3 - 10.0)
            {
                best = Some(w);
            }
        }
        match best {
            Some((_, p, along, distance, segment)) => (p, along, distance, segment),
            None => (
                route.points[0],
                0.0,
                fix.position.distance(route.points[0]),
                0,
            ),
        }
    }

    fn announce(&mut self, i: usize, distance: f64, speed: Option<f64>) -> Option<Announcement> {
        let m: &Maneuver = &self.route.maneuvers[i];
        let speed = speed.filter(|s| *s > 0.5).unwrap_or(match self.route.mode {
            Mode::Car => 13.0,
            Mode::Bike => 5.0,
            Mode::Foot => 1.4,
        });
        let (early_s, early_m) = self.options.announce_early;
        let (late_s, late_m) = self.options.announce_late;
        let early = (early_s * speed).max(early_m);
        let late = (late_s * speed).max(late_m);
        let done = self.announced[i];
        let (stage, imminent) = if distance <= late {
            (2u8, true)
        } else if distance <= early && done & 1 == 0 {
            (1u8, false)
        } else {
            return None;
        };
        if done & stage != 0 {
            return None;
        }
        self.announced[i] |= stage | if imminent { 1 } else { 0 };
        let action = m.instruction();
        let text = if imminent || m.kind == ManeuverKind::Arrive && distance < late {
            action
        } else {
            let mut lower = action;
            if let Some(c) = lower.get(0..1) {
                let c = c.to_lowercase();
                lower.replace_range(0..1, &c);
            }
            format!("In {}, {lower}", spoken_distance(distance))
        };
        Some(Announcement {
            maneuver: i,
            distance,
            imminent,
            text,
        })
    }
}

/// A distance as said aloud: to 10 m under 100, 50 m under a kilometre,
/// then tenths of a kilometre.
fn spoken_distance(metres: f64) -> String {
    if metres < 100.0 {
        format!("{} m", ((metres / 10.0).round() * 10.0).max(10.0))
    } else if metres < 950.0 {
        format!("{} m", (metres / 50.0).round() * 50.0)
    } else {
        let km = (metres / 100.0).round() / 10.0;
        if km.fract() == 0.0 {
            format!("{km:.0} km")
        } else {
            format!("{km:.1} km")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::tests::{node_pos, town};

    fn drive(route: &Route, step: f64, offset: (f64, f64)) -> Vec<Fix> {
        let mut fixes = Vec::new();
        let mut d = 0.0;
        let mut t = 0.0;
        while d <= route.distance() + 0.1 {
            let (p, seg) = route.point_at(d);
            let a = route.points[seg];
            let b = route.points[(seg + 1).min(route.points.len() - 1)];
            let p = LonLat::new(p.lon + offset.0, p.lat + offset.1);
            fixes.push(Fix {
                position: p,
                accuracy: 8.0,
                heading: (a != b).then(|| a.bearing(b)),
                speed: Some(8.0),
                time: t,
            });
            d += step;
            t += step / 8.0;
        }
        fixes
    }

    #[test]
    fn a_trip_along_the_route_announces_and_arrives() {
        let g = town(|_| {});
        let route = g
            .route(
                node_pos(1, 0).lerp(node_pos(1, 1), 0.5),
                node_pos(4, 5),
                Mode::Car,
            )
            .unwrap();
        let turn = route
            .maneuvers
            .iter()
            .position(|m| m.kind == ManeuverKind::Left)
            .unwrap();
        let mut nav = NavSession::new(route.clone());
        let mut announced = Vec::new();
        let mut last = None;
        // A few metres to the side, as fixes are.
        for fix in drive(&route, 10.0, (0.00004, 0.00003)) {
            let u = nav.update(fix);
            assert_ne!(u.state, NavState::OffRoute, "{u:?}");
            assert!(u.off_distance < 10.0);
            if let Some(a) = u.announcement.clone() {
                announced.push(a);
            }
            last = Some(u);
        }
        let last = last.unwrap();
        assert_eq!(last.state, NavState::Arrived);
        assert!(last.remaining_distance < 25.0);
        let for_turn: Vec<_> = announced.iter().filter(|a| a.maneuver == turn).collect();
        assert_eq!(for_turn.len(), 2, "{announced:?}");
        assert!(for_turn[0].text.starts_with("In "), "{}", for_turn[0].text);
        assert!(for_turn[0].text.contains("turn left onto Col 5"));
        assert_eq!(for_turn[1].text, "Turn left onto Col 5");
        assert!(for_turn[1].imminent);
    }

    #[test]
    fn leaving_the_route_is_noticed_and_rerouted() {
        let g = town(|_| {});
        let route = g.route(node_pos(1, 0), node_pos(1, 7), Mode::Car).unwrap();
        let mut nav = NavSession::new(route);
        let start = nav.update(Fix::new(node_pos(1, 1), 0.0));
        assert_eq!(start.state, NavState::OnRoute);
        let eta = start.eta;
        assert!(eta > 0.0);
        // Turned north up Col 2 instead.
        let mut state = NavState::OnRoute;
        let mut t = 1.0;
        for k in 1..=10 {
            let p = node_pos(1, 2).lerp(node_pos(2, 2), f64::from(k) / 10.0);
            let mut fix = Fix::new(p, t);
            fix.heading = Some(0.0);
            fix.speed = Some(8.0);
            state = nav.update(fix).state;
            t += 1.5;
        }
        assert_eq!(state, NavState::OffRoute);
        let mut fix = Fix::new(node_pos(1, 2).lerp(node_pos(2, 2), 0.9), t);
        fix.heading = Some(0.0);
        fix.speed = Some(8.0);
        let new = nav.reroute(&g, &fix).unwrap();
        // Onward north, not a U-turn in the street.
        assert!(
            new.points[1].lat >= new.points[0].lat - 1e-9,
            "{:?}",
            &new.points[..3]
        );
        assert!(new.end.position.distance(node_pos(1, 7)) < 1.0);
        let u = nav.update(fix);
        assert_eq!(u.state, NavState::OnRoute);
    }

    #[test]
    fn distances_are_spoken_round() {
        assert_eq!(spoken_distance(47.0), "50 m");
        assert_eq!(spoken_distance(312.0), "300 m");
        assert_eq!(spoken_distance(1260.0), "1.3 km");
        assert_eq!(spoken_distance(2000.0), "2 km");
    }
}
