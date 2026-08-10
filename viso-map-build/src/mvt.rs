//! Mapbox Vector Tiles 2.1: encoding layers of features, and decoding them
//! back to check a tile.

use std::collections::HashMap;

use crate::proto::{Fields, Packed, ProtoError, Writer, unzigzag, zigzag};

/// The coordinate range of a tile.
pub const EXTENT: u32 = 4096;

/// A property value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl Eq for Value {}

impl std::hash::Hash for Value {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        match self {
            Value::Str(s) => (0u8, s).hash(h),
            Value::Int(i) => (1u8, i).hash(h),
            Value::Float(f) => (2u8, f.to_bits()).hash(h),
            Value::Bool(b) => (3u8, b).hash(h),
        }
    }
}

/// A feature's shape, in tile coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Points(Vec<[i32; 2]>),
    Lines(Vec<Vec<[i32; 2]>>),
    /// Rings: outer rings positive (clockwise on screen), each followed
    /// by its holes.
    Polygons(Vec<Vec<[i32; 2]>>),
}

/// A layer being written.
pub struct LayerWriter {
    name: String,
    keys: Vec<String>,
    key_ids: HashMap<String, u32>,
    values: Vec<Value>,
    value_ids: HashMap<Value, u32>,
    features: Vec<Vec<u8>>,
}

impl LayerWriter {
    pub fn new(name: &str) -> LayerWriter {
        LayerWriter {
            name: name.to_owned(),
            keys: Vec::new(),
            key_ids: HashMap::new(),
            values: Vec::new(),
            value_ids: HashMap::new(),
            features: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }

    pub fn len(&self) -> usize {
        self.features.len()
    }

    /// Adds a feature; shapes with nothing left to draw are skipped.
    pub fn add(&mut self, id: Option<u64>, shape: &Shape, props: &[(&str, Value)]) {
        let (kind, geometry) = match shape {
            Shape::Points(p) if !p.is_empty() => (1, encode_points(p)),
            Shape::Lines(l) => (2, encode_rings(l, false)),
            Shape::Polygons(r) => (3, encode_rings(r, true)),
            _ => return,
        };
        if geometry.is_empty() {
            return;
        }
        let mut tags = Vec::with_capacity(props.len() * 2);
        for (name, v) in props {
            let next = self.keys.len() as u32;
            let k = *self.key_ids.entry((*name).to_owned()).or_insert(next);
            if k == next {
                self.keys.push((*name).to_owned());
            }
            let next = self.values.len() as u32;
            let vi = *self.value_ids.entry(v.clone()).or_insert(next);
            if vi == next {
                self.values.push(v.clone());
            }
            tags.push(u64::from(k));
            tags.push(u64::from(vi));
        }
        let mut f = Writer::new();
        if let Some(id) = id {
            f.varint(1, id);
        }
        f.packed(2, tags);
        f.varint(3, kind);
        f.packed(4, geometry.into_iter().map(u64::from));
        self.features.push(f.buf);
    }

    fn encode(&self, out: &mut Writer) {
        let mut l = Writer::new();
        l.varint(15, 2);
        l.bytes(1, self.name.as_bytes());
        for f in &self.features {
            l.bytes(2, f);
        }
        for k in &self.keys {
            l.bytes(3, k.as_bytes());
        }
        for v in &self.values {
            let mut m = Writer::new();
            match v {
                Value::Str(s) => m.bytes(1, s.as_bytes()),
                Value::Float(f) => m.fixed64(3, f.to_bits()),
                Value::Int(i) if *i >= 0 => m.varint(5, *i as u64),
                Value::Int(i) => m.varint(6, zigzag(*i)),
                Value::Bool(b) => m.varint(7, u64::from(*b)),
            }
            l.bytes(4, &m.buf);
        }
        l.varint(5, u64::from(EXTENT));
        out.bytes(3, &l.buf);
    }
}

fn command(id: u32, count: u32) -> u32 {
    (id & 7) | (count << 3)
}

fn encode_points(points: &[[i32; 2]]) -> Vec<u32> {
    let mut out = vec![command(1, points.len() as u32)];
    let mut cur = [0i32, 0i32];
    for p in points {
        out.push(zigzag(i64::from(p[0] - cur[0])) as u32);
        out.push(zigzag(i64::from(p[1] - cur[1])) as u32);
        cur = *p;
    }
    out
}

fn encode_rings(parts: &[Vec<[i32; 2]>], closed: bool) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = [0i32, 0i32];
    for part in parts {
        // Repeated points add nothing.
        let mut pts: Vec<[i32; 2]> = Vec::with_capacity(part.len());
        for p in part {
            if pts.last() != Some(p) {
                pts.push(*p);
            }
        }
        if closed && pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        if pts.len() < if closed { 3 } else { 2 } {
            continue;
        }
        out.push(command(1, 1));
        out.push(zigzag(i64::from(pts[0][0] - cur[0])) as u32);
        out.push(zigzag(i64::from(pts[0][1] - cur[1])) as u32);
        cur = pts[0];
        out.push(command(2, (pts.len() - 1) as u32));
        for p in &pts[1..] {
            out.push(zigzag(i64::from(p[0] - cur[0])) as u32);
            out.push(zigzag(i64::from(p[1] - cur[1])) as u32);
            cur = *p;
        }
        if closed {
            out.push(command(7, 1));
        }
    }
    out
}

/// A tile being written.
#[derive(Default)]
pub struct TileWriter {
    layers: Vec<LayerWriter>,
}

impl TileWriter {
    pub fn new() -> TileWriter {
        TileWriter::default()
    }

    pub fn layer(&mut self, name: &str) -> &mut LayerWriter {
        if let Some(i) = self.layers.iter().position(|l| l.name == name) {
            return &mut self.layers[i];
        }
        self.layers.push(LayerWriter::new(name));
        self.layers.last_mut().unwrap()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(LayerWriter::is_empty)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        for l in &self.layers {
            if !l.is_empty() {
                l.encode(&mut w);
            }
        }
        w.buf
    }
}

/// A decoded feature.
#[derive(Clone, Debug, PartialEq)]
pub struct Feature {
    pub id: Option<u64>,
    pub shape: Shape,
    pub props: Vec<(String, Value)>,
}

impl Feature {
    pub fn prop(&self, key: &str) -> Option<&Value> {
        self.props.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        match self.prop(key) {
            Some(Value::Str(s)) => Some(s),
            _ => None,
        }
    }
}

/// A decoded layer.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub name: String,
    pub extent: u32,
    pub features: Vec<Feature>,
}

/// Decodes a tile.
pub fn decode(bytes: &[u8]) -> Result<Vec<Layer>, ProtoError> {
    let mut layers = Vec::new();
    for f in Fields::new(bytes) {
        let (n, v) = f?;
        if n != 3 {
            continue;
        }
        let mut name = String::new();
        let mut extent = 4096;
        let mut raw_features = Vec::new();
        let mut keys = Vec::new();
        let mut values = Vec::new();
        for f in Fields::new(v.bytes()) {
            let (n, v) = f?;
            match n {
                1 => name = v.str().to_owned(),
                2 => raw_features.push(v.bytes()),
                3 => keys.push(v.str().to_owned()),
                4 => {
                    let mut value = Value::Bool(false);
                    for f in Fields::new(v.bytes()) {
                        let (k, x) = f?;
                        value = match k {
                            1 => Value::Str(x.str().to_owned()),
                            2 => Value::Float(f64::from(f32::from_bits(x.varint() as u32))),
                            3 => Value::Float(f64::from_bits(x.varint())),
                            4 => Value::Int(x.varint() as i64),
                            5 => Value::Int(x.varint() as i64),
                            6 => Value::Int(unzigzag(x.varint())),
                            7 => Value::Bool(x.varint() != 0),
                            _ => value,
                        };
                    }
                    values.push(value);
                }
                5 => extent = v.varint() as u32,
                _ => {}
            }
        }
        let mut features = Vec::new();
        for raw in raw_features {
            let (mut id, mut tags, mut kind, mut geometry) = (None, Vec::new(), 0, Vec::new());
            for f in Fields::new(raw) {
                let (n, v) = f?;
                match n {
                    1 => id = Some(v.varint()),
                    2 => tags = Packed::new(v.bytes()).collect(),
                    3 => kind = v.varint(),
                    4 => geometry = Packed::new(v.bytes()).map(|x| x as u32).collect(),
                    _ => {}
                }
            }
            let mut props = Vec::new();
            for pair in tags.as_chunks::<2>().0 {
                let k = keys
                    .get(pair[0] as usize)
                    .ok_or(ProtoError("tag key out of range"))?;
                let v = values
                    .get(pair[1] as usize)
                    .ok_or(ProtoError("tag value out of range"))?;
                props.push((k.clone(), v.clone()));
            }
            let parts = decode_geometry(&geometry)?;
            let shape = match kind {
                1 => Shape::Points(parts.into_iter().flatten().collect()),
                2 => Shape::Lines(parts),
                3 => Shape::Polygons(parts),
                _ => return Err(ProtoError("unknown geometry type")),
            };
            features.push(Feature { id, shape, props });
        }
        layers.push(Layer {
            name,
            extent,
            features,
        });
    }
    Ok(layers)
}

fn decode_geometry(g: &[u32]) -> Result<Vec<Vec<[i32; 2]>>, ProtoError> {
    let mut parts: Vec<Vec<[i32; 2]>> = Vec::new();
    let mut cur = [0i32, 0i32];
    let mut i = 0;
    while i < g.len() {
        let (id, count) = (g[i] & 7, g[i] >> 3);
        i += 1;
        match id {
            1 | 2 => {
                for _ in 0..count {
                    let (dx, dy) = (
                        g.get(i).ok_or(ProtoError("geometry ends early"))?,
                        g.get(i + 1).ok_or(ProtoError("geometry ends early"))?,
                    );
                    cur[0] += unzigzag(u64::from(*dx)) as i32;
                    cur[1] += unzigzag(u64::from(*dy)) as i32;
                    i += 2;
                    if id == 1 {
                        parts.push(vec![cur]);
                    } else {
                        parts
                            .last_mut()
                            .ok_or(ProtoError("LineTo before MoveTo"))?
                            .push(cur);
                    }
                }
            }
            7 => {}
            _ => return Err(ProtoError("unknown geometry command")),
        }
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_round_trip() {
        let mut t = TileWriter::new();
        let road = Shape::Lines(vec![vec![[0, 0], [100, 0], [100, 0], [100, 50]]]);
        t.layer("streets").add(
            Some(7),
            &road,
            &[
                ("kind", Value::Str("primary".into())),
                ("bridge", Value::Bool(true)),
            ],
        );
        t.layer("streets").add(
            None,
            &road,
            &[
                ("kind", Value::Str("primary".into())),
                ("layer", Value::Int(-1)),
            ],
        );
        let square = Shape::Polygons(vec![vec![[0, 0], [10, 0], [10, 10], [0, 10]]]);
        t.layer("buildings").add(None, &square, &[]);
        t.layer("pois").add(
            None,
            &Shape::Points(vec![[5, 5]]),
            &[("name", Value::Str("Café".into()))],
        );
        t.layer("empty")
            .add(None, &Shape::Lines(vec![vec![[1, 1]]]), &[]);
        let layers = decode(&t.encode()).unwrap();
        assert_eq!(
            layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
            ["streets", "buildings", "pois"]
        );
        let s = &layers[0];
        assert_eq!(s.features.len(), 2);
        assert_eq!(s.features[0].id, Some(7));
        assert_eq!(
            s.features[0].shape,
            Shape::Lines(vec![vec![[0, 0], [100, 0], [100, 50]]])
        );
        assert_eq!(s.features[0].str("kind"), Some("primary"));
        assert_eq!(s.features[0].prop("bridge"), Some(&Value::Bool(true)));
        assert_eq!(s.features[1].prop("layer"), Some(&Value::Int(-1)));
        assert_eq!(
            layers[1].features[0].shape,
            Shape::Polygons(vec![vec![[0, 0], [10, 0], [10, 10], [0, 10]]])
        );
        assert_eq!(layers[2].features[0].str("name"), Some("Café"));
    }
}
