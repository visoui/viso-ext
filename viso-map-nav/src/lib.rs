//! `viso-map-nav` — offline place search, routing, turn-by-turn
//! navigation and elevation profiles for Viso map apps.
//!
//! - [`SearchIndex`]: places by name, with autocomplete, category words in
//!   several languages and ranking by importance and nearness.
//! - [`RouteGraph`]: the road and path network for cars, bicycles and
//!   walkers, built from OpenStreetMap by [`GraphBuilder`]; [`Router`]
//!   finds fastest routes with A*, obeying one-ways, access, barriers and
//!   turn restrictions, and words them as [`Maneuver`]s.
//! - [`NavSession`]: follows a route from position fixes: where on the
//!   route the traveller is, what is next, when they arrive, and when they
//!   have left it and need a new route.
//! - [`elevation`]: heights from SRTM `.hgt` files and Terrarium or
//!   Mapbox terrain-RGB tiles, and profiles along a route.
//!
//! Nothing here draws or touches a UI; every call is plain computation
//! over data in memory, to be run wherever the app likes (searches and
//! routes take milliseconds, so off the UI thread for large regions).

#![forbid(unsafe_code)]

pub mod elevation;
mod fmt;
pub mod geo;
mod graph;
mod nav;
mod search;
mod text;

pub use fmt::FormatError;
pub use geo::LonLat;
pub use graph::{
    Arc, EdgeInfo, GraphBuilder, Landmarks, Maneuver, ManeuverKind, Mode, OsmRestriction,
    RoadClass, Route, RouteEdge, RouteGraph, Router, SNAP_DISTANCE, SearchStats, Side,
    SignalDirection, Snap, Tags, Via, Walk, WayAttrs, barrier_modes, classify_restriction,
    classify_way, traffic_signals,
};
pub use nav::{Announcement, Fix, NavOptions, NavSession, NavState, NavUpdate};
pub use search::{
    Address, Category, Place, SearchBuilder, SearchHit, SearchIndex, SearchOptions, categories,
    category,
};
