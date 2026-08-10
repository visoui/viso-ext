//! Turns: what passing through a junction costs (by its angle, the side
//! of the road traffic keeps to, U-turns and traffic lights), and which
//! turns restrictions forbid, including those reaching through a run of
//! ways.
//!
//! A restriction is a run of arcs: the one arrived by, any it must pass
//! along, then the one it bans (`no_*`) or demands (`only_*`). The
//! restrictions of a graph make one matching automaton over arcs, with a
//! node per prefix of a run and failure links between them, so a search
//! knows, from the node it holds and the arc it takes, both whether the
//! step is allowed and the node it holds next. Nodes one arc deep are the
//! arc itself; only deeper ones, inside a run through ways, need search
//! states of their own.

use std::collections::HashMap;

use super::profile::Mode;

/// Turn restrictions, each a run of arcs (`edge << 1 | reversed`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Restrictions {
    /// Where each run starts in `arcs`; one more than there are runs.
    pub starts: Vec<u32>,
    pub arcs: Vec<u32>,
    /// Bit 0: `only_*`; bits 1–3: the modes bound.
    pub kinds: Vec<u8>,
}

impl Restrictions {
    pub fn new() -> Restrictions {
        Restrictions {
            starts: vec![0],
            ..Restrictions::default()
        }
    }

    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    /// Run `i`: its arcs, whether it is `only_*`, and its modes.
    pub fn get(&self, i: usize) -> (&[u32], bool, u8) {
        let run = &self.arcs[self.starts[i] as usize..self.starts[i + 1] as usize];
        (run, self.kinds[i] & 1 != 0, self.kinds[i] >> 1)
    }

    pub fn push(&mut self, arcs: &[u32], only: bool, modes: u8) {
        self.arcs.extend_from_slice(arcs);
        self.starts.push(self.arcs.len() as u32);
        self.kinds.push(u8::from(only) | (modes & 7) << 1);
    }

    /// Sorts the runs and drops repeats.
    pub fn normalize(&mut self) {
        let mut runs: Vec<(Vec<u32>, u8)> = (0..self.len())
            .map(|i| {
                let (arcs, only, modes) = self.get(i);
                (arcs.to_vec(), u8::from(only) | modes << 1)
            })
            .collect();
        runs.sort_unstable();
        runs.dedup();
        *self = Restrictions::new();
        for (arcs, kind) in runs {
            self.push(&arcs, kind & 1 != 0, kind >> 1);
        }
    }
}

/// What a restriction says of the arc after a prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rule {
    to: u32,
    only: bool,
    modes: u8,
}

const ROOT: u32 = 0;
const NO_STATE: u32 = u32::MAX;

/// The restriction automaton, built when a graph is loaded.
#[derive(Clone, Debug, Default)]
pub(crate) struct TurnTable {
    /// A bit per arc: whether some restriction starts with it.
    first_bits: Vec<u64>,
    /// `(arc, node)` for those arcs, sorted.
    first: Vec<(u32, u32)>,
    /// Per node: the arc it ends with, its failure link, its children
    /// `(arc, node)` sorted, and the rules of it and every suffix.
    node_arc: Vec<u32>,
    fail: Vec<u32>,
    child_start: Vec<u32>,
    children: Vec<(u32, u32)>,
    rule_start: Vec<u32>,
    rules: Vec<Rule>,
    /// Per node, its extra search state, for nodes two or more arcs deep.
    extra: Vec<u32>,
    /// Per extra state, its node.
    extra_nodes: Vec<u32>,
}

impl TurnTable {
    pub fn new(restrictions: &Restrictions, arc_count: usize) -> TurnTable {
        // The trie of every run's prefix, without its last arc.
        let mut node_arc = vec![u32::MAX];
        let mut depth = vec![0u32];
        let mut kids: Vec<HashMap<u32, u32>> = vec![HashMap::new()];
        let mut own: Vec<Vec<Rule>> = vec![Vec::new()];
        for i in 0..restrictions.len() {
            let (run, only, modes) = restrictions.get(i);
            let Some((&to, prefix)) = run.split_last() else {
                continue;
            };
            if prefix.is_empty() {
                continue;
            }
            let mut node = ROOT;
            for &arc in prefix {
                node = match kids[node as usize].get(&arc) {
                    Some(&c) => c,
                    None => {
                        let c = node_arc.len() as u32;
                        kids[node as usize].insert(arc, c);
                        node_arc.push(arc);
                        depth.push(depth[node as usize] + 1);
                        kids.push(HashMap::new());
                        own.push(Vec::new());
                        c
                    }
                };
            }
            own[node as usize].push(Rule { to, only, modes });
        }
        let count = node_arc.len();
        let mut child_start = Vec::with_capacity(count + 1);
        let mut children = Vec::new();
        for k in &kids {
            child_start.push(children.len() as u32);
            let mut list: Vec<(u32, u32)> = k.iter().map(|(&a, &c)| (a, c)).collect();
            list.sort_unstable();
            children.extend(list);
        }
        child_start.push(children.len() as u32);
        let mut table = TurnTable {
            first_bits: vec![0; arc_count.div_ceil(64)],
            first: Vec::new(),
            node_arc,
            fail: vec![ROOT; count],
            child_start,
            children,
            rule_start: Vec::new(),
            rules: Vec::new(),
            extra: vec![NO_STATE; count],
            extra_nodes: Vec::new(),
        };
        // Failure links breadth first, so every shorter node is done.
        let mut order = Vec::with_capacity(count);
        let mut queue = std::collections::VecDeque::new();
        let roots: Vec<(u32, u32)> = table.kids(ROOT).to_vec();
        for (arc, c) in roots {
            table.fail[c as usize] = ROOT;
            if (arc as usize) < arc_count {
                table.first_bits[arc as usize / 64] |= 1 << (arc % 64);
                table.first.push((arc, c));
            }
            queue.push_back(c);
        }
        while let Some(n) = queue.pop_front() {
            order.push(n);
            let list: Vec<(u32, u32)> = table.kids(n).to_vec();
            for (arc, c) in list {
                let mut f = table.fail[n as usize];
                let link = loop {
                    if let Some(x) = table.child(f, arc) {
                        break x;
                    }
                    if f == ROOT {
                        break ROOT;
                    }
                    f = table.fail[f as usize];
                };
                table.fail[c as usize] = link;
                queue.push_back(c);
            }
        }
        table.first.sort_unstable();
        // Each node's rules and its suffixes', which order makes ready.
        let mut flat: Vec<Vec<Rule>> = vec![Vec::new(); count];
        for &n in &order {
            let mut r = own[n as usize].clone();
            r.extend_from_slice(&flat[table.fail[n as usize] as usize]);
            flat[n as usize] = r;
        }
        for r in &flat {
            table.rule_start.push(table.rules.len() as u32);
            table.rules.extend_from_slice(r);
        }
        table.rule_start.push(table.rules.len() as u32);
        for (n, &d) in depth.iter().enumerate() {
            if d >= 2 {
                table.extra[n] = table.extra_nodes.len() as u32;
                table.extra_nodes.push(n as u32);
            }
        }
        table
    }

    fn kids(&self, n: u32) -> &[(u32, u32)] {
        &self.children
            [self.child_start[n as usize] as usize..self.child_start[n as usize + 1] as usize]
    }

    fn child(&self, n: u32, arc: u32) -> Option<u32> {
        let k = self.kids(n);
        k.binary_search_by_key(&arc, |c| c.0).ok().map(|i| k[i].1)
    }

    /// Whether any restriction binds `mode`.
    pub fn binds(&self, mode: Mode) -> bool {
        self.rules.iter().any(|r| r.modes & mode.bit() != 0)
    }

    /// The search states past the arcs' own.
    pub fn extra_states(&self) -> usize {
        self.extra_nodes.len()
    }

    /// The node an arc's own state holds: the restrictions starting with
    /// it, or none.
    #[inline]
    pub fn arc_node(&self, arc: u32) -> u32 {
        let i = arc as usize;
        if i / 64 >= self.first_bits.len() || self.first_bits[i / 64] & (1 << (i % 64)) == 0 {
            return ROOT;
        }
        match self.first.binary_search_by_key(&arc, |f| f.0) {
            Ok(k) => self.first[k].1,
            Err(_) => ROOT,
        }
    }

    /// The node of extra state `k`, and the arc it arrived by.
    #[inline]
    pub fn extra_node(&self, k: u32) -> (u32, u32) {
        let n = self.extra_nodes[k as usize];
        (n, self.node_arc[n as usize])
    }

    /// Whether, holding `node`, `mode` may go on by arc `to`.
    #[inline]
    pub fn allows(&self, node: u32, to: u32, mode: Mode) -> bool {
        if node == ROOT {
            return true;
        }
        let rules = &self.rules
            [self.rule_start[node as usize] as usize..self.rule_start[node as usize + 1] as usize];
        let mut allowed = true;
        for r in rules {
            if r.modes & mode.bit() == 0 {
                continue;
            }
            if r.only {
                if r.to != to {
                    return false;
                }
            } else if r.to == to {
                allowed = false;
            }
        }
        allowed
    }

    /// The extra state reached from `node` by arc `to`, or `None` where
    /// the arc's own state holds all that matters.
    #[inline]
    pub fn next(&self, node: u32, to: u32) -> Option<u32> {
        let mut n = node;
        let reached = loop {
            if let Some(c) = self.child(n, to) {
                break c;
            }
            if n == ROOT {
                return None;
            }
            n = self.fail[n as usize];
        };
        let e = self.extra[reached as usize];
        (e != NO_STATE).then_some(e)
    }

    pub fn heap_bytes(&self) -> usize {
        self.first_bits.len() * 8
            + self.first.len() * 8
            + self.node_arc.len() * 12
            + self.child_start.len() * 4
            + self.children.len() * 8
            + self.rule_start.len() * 4
            + self.rules.len() * 12
            + self.extra_nodes.len() * 4
    }
}

/// Which travel along a way traffic lights on one of its nodes hold up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalDirection {
    /// Both, or not said: inside an edge, the lights count for travel
    /// towards the nearer end, where they usually stand before a junction,
    /// or both ways near the middle.
    Both,
    /// Travel along the way's node order.
    Forward,
    Backward,
}

/// Edge flags for traffic lights inside an edge, met going along it or
/// against it.
pub(crate) const SIGNAL_FORWARD: u16 = 1 << 6;
pub(crate) const SIGNAL_BACKWARD: u16 = 1 << 7;
/// Edge flag: traffic keeps to the left.
pub(crate) const LEFT_HAND: u16 = 1 << 11;
/// Vertex flag: traffic lights at the junction.
pub(crate) const SIGNAL_VERTEX: u8 = 8;

/// The wait at traffic lights, in ms, on average over red and green.
pub(crate) const fn signal_delay(mode: Mode) -> u32 {
    match mode {
        Mode::Car => 6000,
        Mode::Bike => 4000,
        Mode::Foot => 0,
    }
}

/// Whether no turn, U-turn or traffic light costs `mode` any time.
pub(crate) const fn turns_free(mode: Mode) -> bool {
    matches!(mode, Mode::Foot)
}

/// Turning back at a dead end, in ms.
pub(crate) const fn u_turn_cost(mode: Mode) -> u32 {
    match mode {
        Mode::Car => 20_000,
        Mode::Bike => 5000,
        Mode::Foot => 0,
    }
}

/// The time a turn of `degrees` (positive right) at a junction costs, in
/// ms, beyond the road's own: slowing for it and, on the far side of the
/// road, waiting for a gap in the oncoming traffic. Straight on is free.
#[inline]
pub(crate) fn turn_cost(mode: Mode, degrees: f64, left_hand: bool) -> u32 {
    let a = degrees.abs();
    if a < 20.0 {
        return 0;
    }
    let t = ((a - 20.0) / 160.0).min(1.0);
    // Crossing the oncoming lanes: a left turn where traffic keeps right.
    let far = if left_hand {
        degrees > 0.0
    } else {
        degrees < 0.0
    };
    let (base, slope) = match (mode, far) {
        (Mode::Car, false) => (1000.0, 3000.0),
        (Mode::Car, true) => (2500.0, 5500.0),
        (Mode::Bike, false) => (500.0, 1500.0),
        (Mode::Bike, true) => (1000.0, 3000.0),
        (Mode::Foot, _) => return 0,
    };
    (base + slope * t) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(runs: &[(&[u32], bool)]) -> TurnTable {
        let mut r = Restrictions::new();
        for (arcs, only) in runs {
            r.push(arcs, *only, 1);
        }
        r.normalize();
        TurnTable::new(&r, 64)
    }

    #[test]
    fn a_ban_through_a_way_holds_only_along_the_whole_run() {
        // From 2 along 4 then 6, not onto 8.
        let t = table(&[(&[2, 4, 6, 8], false)]);
        assert_eq!(t.extra_states(), 2);
        let n2 = t.arc_node(2);
        assert_ne!(n2, ROOT);
        assert_eq!(t.arc_node(4), ROOT);
        assert!(t.allows(n2, 4, Mode::Car));
        let s4 = t.next(n2, 4).unwrap();
        let (n4, arc) = t.extra_node(s4);
        assert_eq!(arc, 4);
        let s6 = t.next(n4, 6).unwrap();
        let (n6, _) = t.extra_node(s6);
        assert!(!t.allows(n6, 8, Mode::Car));
        assert!(t.allows(n6, 8, Mode::Bike));
        assert!(t.allows(n6, 10, Mode::Car));
        // Leaving the run drops back to the arcs' own states.
        assert_eq!(t.next(n4, 12), None);
        assert_eq!(t.next(n6, 8), None);
        // Arriving along 4 without coming from 2 binds nothing.
        assert_eq!(t.next(ROOT, 4), None);
    }

    #[test]
    fn overlapping_runs_follow_failure_links() {
        // 2 → 4 → 6 bans 8; 4 → 6 alone bans 10; at a node, 4 then 6
        // must also see the second.
        let t = table(&[(&[2, 4, 6, 8], false), (&[4, 6, 10], false)]);
        let n2 = t.arc_node(2);
        let (n4, _) = t.extra_node(t.next(n2, 4).unwrap());
        let (n6, _) = t.extra_node(t.next(n4, 6).unwrap());
        assert!(!t.allows(n6, 8, Mode::Car));
        assert!(!t.allows(n6, 10, Mode::Car));
        // Arriving by 4 without 2 before it sees only the second ban.
        let m4 = t.arc_node(4);
        assert!(t.allows(m4, 6, Mode::Car));
        let (m6, _) = t.extra_node(t.next(m4, 6).unwrap());
        assert!(!t.allows(m6, 10, Mode::Car));
        assert!(t.allows(m6, 8, Mode::Car));
    }

    #[test]
    fn only_turns_allow_one_way_on() {
        let t = table(&[(&[2, 4], true)]);
        let n = t.arc_node(2);
        assert!(t.allows(n, 4, Mode::Car));
        assert!(!t.allows(n, 6, Mode::Car));
        assert_eq!(t.extra_states(), 0);
    }

    #[test]
    fn far_side_turns_cost_more() {
        let right = turn_cost(Mode::Car, 90.0, false);
        let left = turn_cost(Mode::Car, -90.0, false);
        assert!(left > right, "{left} {right}");
        // Mirrored where traffic keeps left.
        assert_eq!(turn_cost(Mode::Car, 90.0, true), left);
        assert_eq!(turn_cost(Mode::Car, 10.0, false), 0);
        assert_eq!(turn_cost(Mode::Foot, 90.0, false), 0);
        assert!(turn_cost(Mode::Car, 170.0, false) > turn_cost(Mode::Car, 120.0, false));
    }
}
