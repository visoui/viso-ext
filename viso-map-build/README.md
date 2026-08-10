# viso-map-build

[![crates.io](https://img.shields.io/crates/v/viso-map-build.svg)](https://crates.io/crates/viso-map-build)
[![docs.rs](https://docs.rs/viso-map-build/badge.svg)](https://docs.rs/viso-map-build)
[![license](https://img.shields.io/crates/l/viso-map-build.svg)](#license)

Builds the data a Viso map app runs on from an OpenStreetMap extract: a
vector base map, a place search index and a routing graph, all for offline
use. It is a desktop command and a library; the app side reads its output
with `viso-tiles` and `viso-map-nav`.

```sh
viso-map-build build monaco-latest.osm.pbf -o monaco
#   monaco.pmtiles   vector tiles, zoom 0–14, Shortbread layers
#   monaco.search    place search (viso_map_nav::SearchIndex)
#   monaco.graph     routing graph (viso_map_nav::RouteGraph)

viso-map-build inspect monaco.pmtiles --check     # every tile decoded
viso-map-build inspect monaco.pmtiles 14/8529/5974
viso-map-build search monaco.search "cafe" --near 7.4246,43.7384
viso-map-build route monaco.graph 7.4155,43.7276 7.4370,43.7470 --mode bike
```

Options for `build`: `--min-zoom` and `--max-zoom` (0 and 14), `--threads`
(all cores), `--mbtiles` for an MBTiles archive instead of PMTiles,
`--no-gzip`, and `--no-tiles`, `--no-search` or `--no-graph` to skip one.

As a library: `pipeline::build(input, prefix, &Options, progress)`, or the
parts on their own: `pbf::Pbf` reads the file, `layers` and `places` say
what objects become, `tiles::cut` cuts features into tiles, `mvt` encodes
and decodes them.

## Reading the file

`pbf::Pbf` is its own OSM PBF reader. It reads the blob headers once, finds
where ways and relations start in a sorted file by bisection, and decodes
blocks on all cores in a sliding window, handing them over in file order on
the calling thread while the next ones decode; no more than two blocks per
thread are held at once. Dense nodes, ways, relations and their tags are
read straight from the protobuf bytes.

The build reads the file three times, each pass keeping only what later
work needs: relations first (multipolygons, admin boundaries, turn
restrictions), then ways (way node lists kept as delta-coded varints), then
nodes (positions, and the tags of points of interest).

## Tiles

Layers and attributes follow the [Shortbread](https://shortbread-tiles.org)
schema 1.1, so its styles work: all 26 layers, `ocean`, `water_polygons`,
`water_polygons_labels`, `water_lines`, `water_lines_labels`,
`dam_polygons`, `dam_lines`, `pier_polygons`, `pier_lines`, `boundaries`,
`boundary_labels`, `place_labels`, `land`, `sites`, `buildings`,
`addresses`, `streets`, `street_polygons`, `street_labels`,
`streets_polygons_labels`, `street_labels_points`, `bridges`,
`aerialways`, `ferries`, `public_transport` and `pois`, with the schema's
kinds, zooms and attributes: `way_area` on water areas (m² of the Mercator
plane) and on country and state labels (hectares on the sphere, which also
sets their zoom), the access attributes of streets, `ref_rows` and
`ref_cols` of street labels, default populations of places, and the
schema's feature order (larger areas and places first, streets by
`z_order`). The archive's metadata lists each layer's fields and zooms, with
the OpenStreetMap attribution.

Boundaries are the schema's: countries and states (`admin_level` 2 and 4)
only; lower levels go into the search's addresses instead. A country or
state is labelled only when every member way is in the extract, so the
neighbours an extract cuts through get no label in the wrong place.

Where the tiles still differ from the schema:

- `water_lines` and `water_lines_labels` keep their input order, not that
  of `layer=*`, and rivers and canals show from zoom 9 however short.
- Values outside the schema's lists are kept rather than dropped: more
  `land` kinds (`pitch`, `dog_park`, `flowerbed`, `religious`, `reedbed`),
  `bridleway` and `raceway` streets, `islet` and `square` places, more
  aerialways, and points of interest whose `amenity`, `shop`, `tourism` or
  `office` value the schema does not name.
- Names beyond `name`, `name_en` and `name_de` (1.1's `name_xx`) are not
  written.
- Extra attributes: `capital` on places, `bridge` and `z_order` on street
  labels.

The sea comes from coastline ways: joined into chains, cut at the
extract's box and closed along its edge with the water on their right;
islands become holes.

Each zoom simplifies features by half a pixel (a quarter at the top zoom)
and leaves out what is too small to see. Below the top zoom, streets,
rivers and boundaries of one kind are joined end to end, and land, water
and sea areas are joined with their neighbours of the same kind, shared
edges cancelling, before they are simplified, so low-zoom tiles hold a few
large shapes instead of thousands of small ones. Features spanning many
tiles are simplified once and cut by halving their range; the rest are
clipped in the tiles they reach. Tiles are encoded in parallel and written
in tile-id order, so the PMTiles archive is clustered, with identical tiles
stored once.

## Search and routing

Settlements, named points of interest (with their category for searches
like "cafe" or "pharmacie"), named streets (pieces of one name within
300 m joined into one place), house addresses and named areas go into the
search index, each with its address: the street, number, postcode and
city its tags give, and from the boundaries around it its postcode
(`boundary=postal_code`, or an area's `postal_code`), district
(`admin_level` 9–10), city (6–8, the most local), region (3–4) and country
(2). Where no boundary names a city, the nearest settlement does. Other
names (`name:*`, `alt_name`, `old_name`, a road's `ref`) are searchable too.

The routing graph takes every way a car, bicycle or walker may use, with
barriers, traffic lights and turn restrictions (through a node or through
ways; several from ways of a `no_entry` or to ways of a `no_exit` each make
one), and the side of the road traffic keeps to, from the countries'
boundaries in the extract (`driving_side=left`, or an ISO 3166-1 code of a
country driving on the left); see `viso-map-nav`.

## Numbers

Release build on an Apple M-series laptop (ten cores, other work running,
so times vary by half or more), all outputs:

| Extract | PBF | Time | Peak heap / footprint | Tiles z0–14 | Search | Graph |
|---|---|---|---|---|---|---|
| Monaco | 0.7 MiB | 0.07 s | 4 / 15 MiB | 283, 231 KiB | 2,049 places, 237 KiB | 4,863 vertices, 472 KiB |
| Luxembourg | 47.8 MiB | 2.8 s | 315 / 503 MiB | 1,908, 28 MiB | 202,995 places, 20 MiB | 177,040 vertices, 20 MiB |
| Belgium | 665 MiB | 65–125 s | 3.9 / 4.3 GiB | 22,930, 374 MiB | 4,535,013 places, 445 MiB | 1,803,069 vertices, 194 MiB |

The heap is what the build holds at its peak; the footprint, what the
process takes from the system, adds what the allocator keeps. Belgium
(73 million nodes, 11.5 million ways) is measured with
`--node-memory 256`.

Node positions are held in memory up to `--node-memory` (1 GiB by
default, 16 bytes a node); past it they go to a file beside the outputs,
sorted by id in 4 KiB pages, with only each page's first id and a cache
of pages up to the same budget in memory, and the file is removed when
the build ends. Belgium's 1.1 GiB of positions so go to disk by default.
At 256 MiB the build's peak heap falls from 6.2 GiB (before the search
index took its places apart as they come) to 3.9 GiB, its footprint from
5.5 to 4.3 GiB, for half again the time in the steps that look positions
up. What remains at the peak is the routing graph being built beside the
ways and places waiting for their positions, then the features waiting to
be cut into tiles.

## Licence of the data

Everything built from OpenStreetMap is © OpenStreetMap contributors,
available under the Open Database Licence; show the attribution the archive
carries wherever the map is shown.

## Installation

```sh
cargo install viso-map-build
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
