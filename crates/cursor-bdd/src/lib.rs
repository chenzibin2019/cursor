//! Arena BDD kernel with complement edges. See docs/design.md, section 3.
//!
//! The workload this kernel is built for is millions of very small BDDs (a handful of variables
//! each), every one of them living for one short task. Hence one arena [`Manager`] per task,
//! `u32` handles with a complement bit, no reference counting, no garbage collection on the
//! normal path, and a cheap [`Manager::reset`] between tasks.
//!
//! # Representation
//!
//! * A [`Bdd`] is a `u32`: bit 0 is the complement flag, the remaining bits are a node index.
//!   Node 0 is the single terminal, so [`Bdd::TRUE`] is `Bdd(0)` and [`Bdd::FALSE`] is `Bdd(1)`.
//! * Canonical form: the then-edge (`hi`) of a stored node is never complemented. Together with
//!   the usual reduction rule (no node with `lo == hi`) and hash-consing, equal functions have
//!   equal handles, so equivalence is an integer comparison.
//! * The variable order is the variable index, newest on top: a larger index is closer to the
//!   root, and the terminal lies below every variable. [`Manager::new_var`] returns 0, 1, 2, ...
//!   and places each new variable above all existing ones. Existing nodes stay valid, since none
//!   of them refers to the new variable. This makes the dominant operation of the engine,
//!   `guard AND lit(v)` for a variable `v` the guard does not mention yet (very often one just
//!   allocated), a single node: with `v` on top it is `mk(v, FALSE, guard)`, whereas with `v` at
//!   the bottom it would copy the whole guard.
//! * Internally a node stores its *level* `var + 1`, with level 0 for the terminal, so the top
//!   variable of two operands is a plain `max`.
//! * Children always have smaller node indices than their parents (a node is created after its
//!   children). [`Manager::gc`] preserves this.
//!
//! # Limits
//!
//! At most `2^31 - 2` nodes and `2^32 - 2` variables per manager. Without a node limit
//! ([`Manager::set_node_limit`]) exceeding the node capacity panics. With a limit, an operation
//! that needs a node beyond it puts the manager into an overflow state instead (see
//! [`Manager::overflowed`]): nothing more is created, every operation returns promptly with a
//! meaningless but valid handle, and only [`Manager::reset`] leaves the state.
//!
//! The recursive operations (`and`, `or`, `and_not`, `xor`, `ite`, `restrict`, `isop`) recurse
//! once per variable on a path, so their stack depth is bounded by the number of variables in
//! the support of the operands (a few hundred bytes of stack per level); tasks with thousands of
//! variables on one path should run on threads with a large stack. Handles from one manager
//! must not be used with another (except as the source of [`Manager::import`]), and handles are
//! invalidated by [`Manager::reset`] and (unless rewritten) by [`Manager::gc`]; using a stale
//! handle gives meaningless results or a panic, never undefined behavior.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::collections::HashSet;

/// A Boolean function in some [`Manager`]: a node index plus a complement flag.
///
/// Negation is free (`!f` flips bit 0). Two handles from the same manager are equal exactly when
/// they denote the same function.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Bdd(u32);

impl Bdd {
    /// The constant true function.
    pub const TRUE: Bdd = Bdd(0);
    /// The constant false function.
    pub const FALSE: Bdd = Bdd(1);

    /// True if this is the constant true function.
    #[inline(always)]
    pub fn is_true(self) -> bool {
        self.0 == 0
    }

    /// True if this is the constant false function.
    #[inline(always)]
    pub fn is_false(self) -> bool {
        self.0 == 1
    }

    /// True if this is one of the two constants.
    #[inline(always)]
    pub fn is_const(self) -> bool {
        self.0 < 2
    }

    /// The raw handle value. Only meaningful together with the manager that created it; useful
    /// as a hash-map key or for compact storage.
    #[inline(always)]
    pub fn raw(self) -> u32 {
        self.0
    }

    /// Node index of this handle.
    #[inline(always)]
    fn index(self) -> usize {
        (self.0 >> 1) as usize
    }

    /// The complement flag as `0` or `1`.
    #[inline(always)]
    fn comp(self) -> u32 {
        self.0 & 1
    }

    /// The handle with the complement flag cleared.
    #[inline(always)]
    fn regular(self) -> Bdd {
        Bdd(self.0 & !1)
    }
}

impl std::ops::Not for Bdd {
    type Output = Bdd;

    #[inline(always)]
    fn not(self) -> Bdd {
        Bdd(self.0 ^ 1)
    }
}

/// A manager-local variable. Variables are numbered in creation order and a newer one (a larger
/// index) is closer to the root, so conjoining a guard with a fresh variable makes one node.
pub type Var = u32;

/// A literal: a variable or its negation.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Lit {
    /// The variable.
    pub var: Var,
    /// `true` for the variable itself, `false` for its negation.
    pub positive: bool,
}

/// The callback [`Manager::gc`] passes to the caller's root visitor: call it once per handle.
pub type Visit<'a> = &'a mut dyn FnMut(&mut Bdd);

/// Counters describing the work a manager has done since it was created (they survive
/// [`Manager::reset`] and [`Manager::gc`]).
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Inner nodes created.
    pub nodes_created: u64,
    /// Largest number of nodes (terminal included) the arena has held at once.
    pub peak_nodes: usize,
    /// Operation-cache lookups.
    pub cache_lookups: u64,
    /// Operation-cache hits.
    pub cache_hits: u64,
    /// Calls to [`Manager::reset`].
    pub resets: u64,
    /// Calls to [`Manager::gc`].
    pub gcs: u64,
}

/// State of [`Manager::isop_bounded_with`].
struct Bounded<'a, E> {
    /// Handles live across the recursive calls in progress.
    roots: Vec<Bdd>,
    /// Literals of the enclosing branches.
    lits: Vec<Lit>,
    emit: &'a mut E,
    cubes: usize,
    max_cubes: usize,
    max_nodes: usize,
    /// Seven eighths of `max_nodes`.
    give_up: usize,
    /// Collect at the entry of a call when the manager holds more nodes than this.
    threshold: usize,
    gc: CoverGc,
}

impl<E> Bounded<'_, E> {
    fn next_threshold(&self, live: usize) -> usize {
        self.gc
            .min
            .max(self.gc.grow.max(1).saturating_mul(live))
            .min(self.max_nodes)
    }
}

/// An arena node: 12 bytes. `level` is `var + 1` (0 for the terminal), so a larger level is
/// closer to the root. `lo` and `hi` are handles; `hi` is never complemented.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
struct Node {
    level: u32,
    lo: Bdd,
    hi: Bdd,
}

/// Level of the terminal: below every variable.
const TERMINAL_LEVEL: u32 = 0;

/// Largest node count (terminal included); keeps `index << 1 | 1` within `u32`.
const MAX_NODES: usize = (1 << 31) - 1;

/// Unique-table slots after `new` (4 KiB).
const UNIQUE_DEFAULT: usize = 1 << 10;
/// A unique table up to this size (256 KiB) is kept by `reset`; a larger one is replaced by a
/// default-sized one, so the cost of `reset` stays bounded.
const UNIQUE_KEEP: usize = 1 << 16;
/// Operation-cache entries after `new` (16 KiB).
const CACHE_DEFAULT: usize = 1 << 10;
/// A cache up to this size (256 KiB) is kept by `reset`.
const CACHE_KEEP: usize = 1 << 14;
/// The cache grows with the unique table (one entry per four slots) up to this many entries
/// (16 MiB).
const CACHE_MAX: usize = 1 << 20;
/// Node capacity kept across `reset`; a larger arena is released.
const NODES_KEEP: usize = 1 << 16;
/// Node capacity reserved by `new` and after a shrinking `reset`.
const NODES_DEFAULT: usize = 1 << 10;

/// Default of [`CoverGc::min`]: no collection during a bounded cover extraction until the
/// manager holds this many nodes.
pub const COVER_GC_MIN: usize = 1 << 16;
/// Default of [`CoverGc::grow`]: after a collection that leaves `live` nodes, the next one
/// comes when the manager holds `grow * live` nodes.
pub const COVER_GC_GROW: usize = 2;

/// Largest number of variables a function may depend on for [`Manager::isop_small`].
pub const ISOP_SMALL_VARS: usize = 6;
/// Inner nodes [`Manager::isop_small`] collects at most (a function of six variables has fewer).
const ISOP_SMALL_NODES: usize = 63;
/// Per bit `j` of a minterm index: the minterms in which the variable of bit `j` is 1.
const TT_MASKS: [u64; ISOP_SMALL_VARS] = [
    0xAAAA_AAAA_AAAA_AAAA,
    0xCCCC_CCCC_CCCC_CCCC,
    0xF0F0_F0F0_F0F0_F0F0,
    0xFF00_FF00_FF00_FF00,
    0xFFFF_0000_FFFF_0000,
    0xFFFF_FFFF_0000_0000,
];

/// Cofactors `(t|x=0, t|x=1)` of the truth table `t` by the variable of bit `j`, as tables
/// that do not depend on that bit.
#[inline(always)]
fn tt_cofactors(t: u64, j: usize) -> (u64, u64) {
    let m = TT_MASKS[j];
    let s = 1u32 << j;
    let t0 = t & !m;
    let t1 = t & m;
    (t0 | (t0 << s), t1 | (t1 >> s))
}

/// Minato-Morreale on truth tables: the cover of the interval `[l, u]` (`l` implies `u`), with
/// the steps and the emission order of `Manager::isop_rec`. `vars[j]` is the variable of bit
/// `j`; `lits[..depth]` holds the literals of the enclosing branches. Returns the cover.
fn isop_tt(
    l: u64,
    u: u64,
    vars: &[Var],
    lits: &mut [Lit; ISOP_SMALL_VARS],
    depth: usize,
    count: &mut usize,
    emit: &mut impl FnMut(&[Lit]),
) -> u64 {
    if l == 0 {
        return 0;
    }
    if u == u64::MAX {
        *count += 1;
        emit(&lits[..depth]);
        return u64::MAX;
    }
    // The highest variable on which `l` or `u` depends: the top variable of the pair.
    let mut j = vars.len();
    let (l0, l1, u0, u1) = loop {
        debug_assert!(j > 0, "a non-constant interval depends on some variable");
        j -= 1;
        let (l0, l1) = tt_cofactors(l, j);
        let (u0, u1) = tt_cofactors(u, j);
        if l0 != l1 || u0 != u1 {
            break (l0, l1, u0, u1);
        }
    };
    let var = vars[j];
    lits[depth] = Lit {
        var,
        positive: false,
    };
    let c0 = isop_tt(l0 & !u1, u0, vars, lits, depth + 1, count, emit);
    lits[depth] = Lit {
        var,
        positive: true,
    };
    let c1 = isop_tt(l1 & !u0, u1, vars, lits, depth + 1, count, emit);
    let cd = isop_tt(
        (l0 & !c0) | (l1 & !c1),
        u0 & u1,
        vars,
        lits,
        depth,
        count,
        emit,
    );
    let m = TT_MASKS[j];
    (c0 & !m) | (c1 & m) | cd
}

/// Why [`Manager::isop_bounded`] stopped.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum CoverStop {
    /// The cover has more cubes than allowed; exactly `max_cubes` cubes were emitted.
    TooManyCubes,
    /// The extraction needs more nodes than allowed: a collection left more than seven eighths
    /// of `max_nodes` live, or the manager reached its node limit.
    TooManyNodes,
}

/// The collection rule of [`Manager::isop_bounded_with`]: a collection runs at the entry of a
/// recursive call when the manager holds more than a threshold, and afterwards the threshold
/// is `min(max(min, grow * live), max_nodes)`, `live` being the nodes the collection left.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct CoverGc {
    /// Smallest threshold.
    pub min: usize,
    /// Growth factor of the threshold over the live nodes; at least 1.
    pub grow: usize,
}

impl Default for CoverGc {
    fn default() -> Self {
        CoverGc {
            min: COVER_GC_MIN,
            grow: COVER_GC_GROW,
        }
    }
}

/// Reusable buffers of [`Manager::var_weights`], [`Manager::import_ordered`],
/// [`Manager::import_with`] and [`Manager::node_count_capped`]. Their sizes
/// follow the functions passed, not the managers: a few words per node of the function.
#[derive(Clone, Debug, Default)]
pub struct OrderScratch {
    /// Open-addressing set of node indices (0: empty slot), a power-of-two length.
    keys: Vec<u32>,
    /// Per slot of `keys`: the position of that node in `order`.
    vals: Vec<u32>,
    /// The inner nodes of the function, ascending by index (children first).
    order: Vec<u32>,
    /// Depth-first stack of the collection.
    stack: Vec<u32>,
    /// Per position: fractions of ones and of zeros of the regular node.
    dens: Vec<(f64, f64)>,
    /// Per position: probability that a random path from the root passes the node.
    reach: Vec<f64>,
    /// Per variable up to the top one: the weight being summed.
    acc: Vec<f64>,
    /// Per position: the image of the regular node in the destination manager.
    images: Vec<Bdd>,
    /// Lossy direct-mapped memo of the rebuild: `[level, then, else, result]`, level 0 empty.
    memo: Vec<[u32; 4]>,
    /// Node set of [`Manager::node_count_capped`], empty between calls.
    seen: NodeSet,
}

/// Open-addressing set of node indices that is emptied by clearing only the slots it filled,
/// so that a use costs time proportional to the nodes inserted, not to the table.
#[derive(Clone, Debug, Default)]
struct NodeSet {
    /// Slots (0: empty), a power-of-two length or empty.
    keys: Vec<u32>,
    /// The indices inserted, in insertion order.
    items: Vec<u32>,
}

impl NodeSet {
    /// Inserts `idx` (not 0); true if it was absent. Keeps the load at most one half.
    #[inline]
    fn insert(&mut self, idx: u32) -> bool {
        if 2 * (self.items.len() + 1) > self.keys.len() {
            self.grow();
        }
        let mask = self.keys.len() - 1;
        let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
        loop {
            i &= mask;
            match self.keys[i] {
                0 => {
                    self.keys[i] = idx;
                    self.items.push(idx);
                    return true;
                }
                k if k == idx => return false,
                _ => i += 1,
            }
        }
    }

    #[cold]
    fn grow(&mut self) {
        let size = (self.keys.len() * 2).max(64);
        self.keys.clear();
        self.keys.resize(size, 0);
        let mask = size - 1;
        for &idx in &self.items {
            let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
            loop {
                i &= mask;
                if self.keys[i] == 0 {
                    self.keys[i] = idx;
                    break;
                }
                i += 1;
            }
        }
    }

    /// Empties the set, in time proportional to its items.
    fn clear(&mut self) {
        let mask = self.keys.len().wrapping_sub(1);
        for &idx in &self.items {
            let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
            loop {
                i &= mask;
                if self.keys[i] == idx {
                    self.keys[i] = 0;
                    break;
                }
                i += 1;
            }
        }
        self.items.clear();
    }
}

/// Smallest and largest number of entries of the rebuild memo of [`Manager::import_ordered`].
const MEMO_MIN: usize = 1 << 10;
const MEMO_MAX: usize = 1 << 22;

impl OrderScratch {
    /// Empty buffers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Position of node `idx` (an inner node of the collected function).
    #[inline]
    fn pos(&self, idx: u32) -> usize {
        let mask = self.keys.len() - 1;
        let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
        loop {
            i &= mask;
            if self.keys[i] == idx {
                return self.vals[i] as usize;
            }
            debug_assert!(self.keys[i] != 0, "node not collected");
            i += 1;
        }
    }

    /// Inserts `idx`; true if it was absent. Keeps the load at most one half.
    #[inline]
    fn insert(&mut self, idx: u32) -> bool {
        if 2 * (self.order.len() + 1) > self.keys.len() {
            self.grow();
        }
        let mask = self.keys.len() - 1;
        let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
        loop {
            i &= mask;
            match self.keys[i] {
                0 => {
                    self.keys[i] = idx;
                    return true;
                }
                k if k == idx => return false,
                _ => i += 1,
            }
        }
    }

    #[cold]
    fn grow(&mut self) {
        let size = (self.keys.len() * 2).max(1 << 10);
        self.keys.clear();
        self.keys.resize(size, 0);
        let mask = size - 1;
        for &idx in &self.order {
            let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
            loop {
                i &= mask;
                if self.keys[i] == 0 {
                    self.keys[i] = idx;
                    break;
                }
                i += 1;
            }
        }
    }

    /// Collects the inner nodes of `f` in `src` into `order`, ascending, and sets their
    /// positions. Deterministic: the result does not depend on the traversal.
    fn collect(&mut self, src: &Manager, f: Bdd) {
        self.order.clear();
        self.stack.clear();
        let size = self.keys.len().clamp(1 << 10, 1 << 12);
        self.keys.clear();
        self.keys.resize(size, 0);
        if f.index() != 0 {
            self.stack.push(f.index() as u32);
        }
        while let Some(i) = self.stack.pop() {
            if !self.insert(i) {
                continue;
            }
            self.order.push(i);
            let n = src.nodes[i as usize];
            for c in [n.lo.index(), n.hi.index()] {
                if c != 0 {
                    self.stack.push(c as u32);
                }
            }
        }
        // Children have smaller indices than their parents.
        self.order.sort_unstable();
        self.vals.clear();
        self.vals.resize(self.keys.len(), 0);
        let mask = self.keys.len() - 1;
        for (p, &idx) in self.order.iter().enumerate() {
            let mut i = (u64::from(idx).wrapping_mul(K_MIX) >> 32) as usize;
            loop {
                i &= mask;
                if self.keys[i] == idx {
                    self.vals[i] = p as u32;
                    break;
                }
                i += 1;
            }
        }
    }

    /// Fractions `(ones, zeros)` of the child handle `c` of a collected node.
    #[inline]
    fn child_dens(&self, c: Bdd) -> (f64, f64) {
        let (o, z) = if c.index() == 0 {
            (1.0, 0.0)
        } else {
            self.dens[self.pos(c.index() as u32)]
        };
        if c.comp() == 1 {
            (z, o)
        } else {
            (o, z)
        }
    }
}

/// Multipliers for the multiplicative hashes (odd 64-bit constants with well-mixed bits).
const K_VAR: u64 = 0x9E37_79B9_7F4A_7C15;
const K_MIX: u64 = 0xBF58_476D_1CE4_E5B9;

/// Unique-table hash of a node key; the caller takes the top bits.
#[inline(always)]
fn node_hash(level: u32, lo: Bdd, hi: Bdd) -> u64 {
    let x = u64::from(lo.0) | (u64::from(hi.0) << 32);
    (x ^ u64::from(level).wrapping_mul(K_VAR)).wrapping_mul(K_MIX)
}

/// Cache hash of an `and` key; the caller takes the top bits.
#[inline(always)]
fn pair_hash(f: Bdd, g: Bdd) -> u64 {
    ((u64::from(f.0) << 32) | u64::from(g.0)).wrapping_mul(K_MIX)
}

/// One direct-mapped cache entry: `[f, g, result, epoch]`. An entry is valid only if its epoch
/// is the manager's current one, so `reset` empties the cache in O(1) by advancing the epoch.
/// Epochs start at 1, so a zeroed entry is never valid.
type CacheEntry = [u32; 4];

/// A BDD arena with its unique table and operation cache. One per task.
#[derive(Clone, Debug)]
pub struct Manager {
    nodes: Vec<Node>,
    /// Open addressing with linear probing; a slot holds a node index, 0 means empty.
    unique: Vec<u32>,
    /// `64 - log2(unique.len())`.
    unique_shift: u32,
    cache: Vec<CacheEntry>,
    /// `64 - log2(cache.len())`.
    cache_shift: u32,
    /// Current cache epoch, at least 1.
    epoch: u32,
    num_vars: u32,
    stats: Stats,
    /// The limit set by [`Manager::set_node_limit`].
    limit: Option<usize>,
    /// Node count at which the next node is refused: the limit, at most [`MAX_NODES`].
    cap: usize,
    /// A node was refused because of the limit; cleared by `reset`.
    overflow: bool,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

impl Manager {
    /// An empty manager: no variables, only the terminal node.
    pub fn new() -> Self {
        let mut nodes = Vec::with_capacity(NODES_DEFAULT);
        nodes.push(Self::terminal());
        Manager {
            nodes,
            unique: vec![0; UNIQUE_DEFAULT],
            unique_shift: 64 - UNIQUE_DEFAULT.trailing_zeros(),
            cache: vec![[0; 4]; CACHE_DEFAULT],
            cache_shift: 64 - CACHE_DEFAULT.trailing_zeros(),
            epoch: 1,
            num_vars: 0,
            stats: Stats {
                peak_nodes: 1,
                ..Stats::default()
            },
            limit: None,
            cap: MAX_NODES,
            overflow: false,
        }
    }

    /// Limits the number of nodes, terminal included, that the arena may hold; `None` removes
    /// the limit (the default). The limit survives [`Manager::reset`] and [`Manager::gc`].
    ///
    /// With a limit, an operation that needs a new node while [`Manager::num_nodes`] is at
    /// least the limit (or at the capacity of the handle encoding, `2^31 - 1`) creates no node
    /// and puts the manager into the overflow state ([`Manager::overflowed`]). In that state
    /// every operation returns promptly with a valid but meaningless handle; results are
    /// meaningless until [`Manager::reset`], the only way out. Handles created before the
    /// overflow stay valid as handles, and [`Manager::gc`] may still be called. Without a
    /// limit, passing the capacity panics.
    ///
    /// Setting a limit below the current node count does not remove nodes: the next node
    /// needed overflows.
    pub fn set_node_limit(&mut self, limit: Option<usize>) {
        self.limit = limit;
        self.cap = limit.map_or(MAX_NODES, |l| l.min(MAX_NODES));
    }

    /// The limit set by [`Manager::set_node_limit`].
    pub fn node_limit(&self) -> Option<usize> {
        self.limit
    }

    /// True if an operation needed a node beyond the limit since the last reset (see
    /// [`Manager::set_node_limit`]). Every result computed since then is meaningless.
    #[inline(always)]
    pub fn overflowed(&self) -> bool {
        self.overflow
    }

    fn terminal() -> Node {
        Node {
            level: TERMINAL_LEVEL,
            lo: Bdd::TRUE,
            hi: Bdd::TRUE,
        }
    }

    /// Forget all nodes and variables. Every handle except the two constants becomes invalid.
    /// Leaves the overflow state; keeps the node limit.
    ///
    /// The cost is bounded and does not depend on how large the previous task grew:
    ///
    /// * the cache is emptied in O(1) by advancing an epoch stamp;
    /// * a unique table of at most 64 Ki slots is kept, and cleared either slot by slot from the
    ///   old nodes (when it is sparse) or by one `memset` of at most 256 KiB;
    /// * larger tables, and an arena with room for more than 64 Ki nodes, are dropped and
    ///   replaced by default-sized ones.
    ///
    /// Keeping moderately grown tables matters: tasks of similar size follow each other, and
    /// growing the tables again in every task would cost more than the task itself.
    pub fn reset(&mut self) {
        self.note_peak();
        self.stats.resets += 1;
        if self.unique.len() > UNIQUE_KEEP {
            self.unique = vec![0; UNIQUE_DEFAULT];
            self.unique_shift = 64 - UNIQUE_DEFAULT.trailing_zeros();
        } else if self.nodes.len() * 8 < self.unique.len() {
            // Sparse: zero exactly the slots the old nodes occupy.
            let mask = self.unique.len() - 1;
            for idx in 1..self.nodes.len() {
                let n = self.nodes[idx];
                let mut i = (node_hash(n.level, n.lo, n.hi) >> self.unique_shift) as usize;
                loop {
                    i &= mask;
                    if self.unique[i] as usize == idx {
                        self.unique[i] = 0;
                        break;
                    }
                    i += 1;
                }
            }
        } else {
            self.unique.fill(0);
        }
        self.nodes.truncate(1);
        if self.nodes.capacity() > NODES_KEEP {
            self.nodes = Vec::with_capacity(NODES_DEFAULT);
            self.nodes.push(Self::terminal());
        }
        if self.cache.len() > CACHE_KEEP {
            self.cache = vec![[0; 4]; CACHE_DEFAULT];
            self.cache_shift = 64 - CACHE_DEFAULT.trailing_zeros();
            self.epoch = 1;
        } else {
            self.clear_cache();
        }
        self.num_vars = 0;
        self.overflow = false;
    }

    /// [`Manager::reset`], and the unique table and the operation cache back to their default
    /// sizes: the manager then behaves exactly like [`Manager::new`] with the same node limit,
    /// its counters excepted. After a plain `reset` the sizes depend on earlier work, and with
    /// them which results the lossy cache still holds; with collections in between (as in
    /// [`Manager::isop_bounded`]) that decides how many nodes are recreated. Costs at most two
    /// small allocations more than `reset`.
    pub fn reset_to_new(&mut self) {
        self.reset();
        if self.unique.len() != UNIQUE_DEFAULT {
            self.unique = vec![0; UNIQUE_DEFAULT];
            self.unique_shift = 64 - UNIQUE_DEFAULT.trailing_zeros();
        }
        if self.cache.len() != CACHE_DEFAULT {
            self.cache = vec![[0; 4]; CACHE_DEFAULT];
            self.cache_shift = 64 - CACHE_DEFAULT.trailing_zeros();
            self.epoch = 1;
        }
    }

    /// Invalidate every cache entry by advancing the epoch.
    fn clear_cache(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            // After 2^32 - 1 clears old stamps could match again: zero the cache once.
            self.cache.fill([0; 4]);
            self.epoch = 1;
        }
    }

    /// A new variable, placed at the top of the order (above all existing variables).
    /// Variables are numbered 0, 1, 2, ... in allocation order.
    pub fn new_var(&mut self) -> Var {
        let v = self.num_vars;
        assert!(v < u32::MAX - 1, "too many variables");
        self.num_vars += 1;
        v
    }

    /// Number of variables created since `new` or the last `reset`.
    pub fn num_vars(&self) -> u32 {
        self.num_vars
    }

    /// Number of nodes in the arena, terminal included.
    pub fn num_nodes(&self) -> usize {
        self.nodes.len()
    }

    /// The literal `var` (if `positive`) or `NOT var`.
    pub fn lit(&mut self, var: Var, positive: bool) -> Bdd {
        assert!(var < self.num_vars, "variable {var} not allocated");
        let f = self.mk_level(var + 1, Bdd::FALSE, Bdd::TRUE);
        if positive {
            f
        } else {
            !f
        }
    }

    #[inline(always)]
    fn node(&self, f: Bdd) -> Node {
        self.nodes[f.index()]
    }

    /// Level of the root of `f`: `var + 1`, or 0 for constants.
    #[inline(always)]
    fn level(&self, f: Bdd) -> u32 {
        self.nodes[f.index()].level
    }

    /// The top variable of `f` (the largest variable index it depends on), or `None` for a
    /// constant.
    pub fn top_var(&self, f: Bdd) -> Option<Var> {
        self.level(f).checked_sub(1)
    }

    /// Cofactors `(f|var=0, f|var=1)` of `f` with respect to `var`, which must not lie below the
    /// top variable of `f` (that is, `var >= top_var(f)`, or `f` constant). O(1).
    #[inline(always)]
    pub fn cofactors(&self, f: Bdd, var: Var) -> (Bdd, Bdd) {
        self.cofactors_level(f, var + 1)
    }

    #[inline(always)]
    fn cofactors_level(&self, f: Bdd, level: u32) -> (Bdd, Bdd) {
        let n = self.node(f);
        debug_assert!(level >= n.level);
        if n.level == level {
            let c = f.comp();
            (Bdd(n.lo.0 ^ c), Bdd(n.hi.0 ^ c))
        } else {
            (f, f)
        }
    }

    /// The function `if var then hi else lo`, where `lo` and `hi` must not depend on `var` or
    /// any variable above it (every variable they depend on is smaller than `var`). This is the
    /// reduce-and-hash-cons step, O(1) expected.
    pub fn mk(&mut self, var: Var, lo: Bdd, hi: Bdd) -> Bdd {
        self.mk_level(var + 1, lo, hi)
    }

    /// `mk` by level (`var + 1`).
    #[inline]
    fn mk_level(&mut self, level: u32, lo: Bdd, hi: Bdd) -> Bdd {
        debug_assert!(level > self.level(lo) && level > self.level(hi));
        if lo == hi {
            return lo;
        }
        // Canonical form: the then-edge is never complemented.
        let c = hi.comp();
        let r = self.unique_lookup(level, Bdd(lo.0 ^ c), Bdd(hi.0 ^ c));
        Bdd(r.0 ^ c)
    }

    /// Find or insert the node `(level, lo, hi)`; `hi` is regular.
    #[inline]
    fn unique_lookup(&mut self, level: u32, lo: Bdd, hi: Bdd) -> Bdd {
        let mask = self.unique.len() - 1;
        let mut i = (node_hash(level, lo, hi) >> self.unique_shift) as usize;
        let key = Node { level, lo, hi };
        loop {
            i &= mask;
            let slot = self.unique[i];
            if slot == 0 {
                break;
            }
            if self.nodes[slot as usize] == key {
                return Bdd(slot << 1);
            }
            i += 1;
        }
        let idx = self.nodes.len();
        if idx >= self.cap {
            return self.refuse_node();
        }
        self.nodes.push(key);
        self.unique[i] = idx as u32;
        self.stats.nodes_created += 1;
        // Load factor at most 3/4.
        if 4 * idx >= 3 * self.unique.len() {
            self.grow_tables();
        }
        Bdd((idx as u32) << 1)
    }

    /// The arena is full: overflow if a limit is set, panic otherwise. Returns the meaningless
    /// result of the refused node.
    #[cold]
    #[inline(never)]
    fn refuse_node(&mut self) -> Bdd {
        assert!(self.limit.is_some(), "BDD node limit exceeded");
        self.overflow = true;
        Bdd::FALSE
    }

    /// Double the unique table, and grow the cache along with it.
    #[cold]
    fn grow_tables(&mut self) {
        let size = self.unique.len() * 2;
        self.rebuild_unique(size);
        let want = (size / 4).clamp(CACHE_DEFAULT, CACHE_MAX);
        if want > self.cache.len() {
            // The cache is lossy: start the larger one empty.
            self.cache = vec![[0; 4]; want];
            self.cache_shift = 64 - want.trailing_zeros();
        }
    }

    /// Replace the unique table by one of `size` slots holding every inner node.
    fn rebuild_unique(&mut self, size: usize) {
        debug_assert!(size.is_power_of_two());
        let mut table = vec![0u32; size];
        let shift = 64 - size.trailing_zeros();
        let mask = size - 1;
        for (idx, n) in self.nodes.iter().enumerate().skip(1) {
            let mut i = (node_hash(n.level, n.lo, n.hi) >> shift) as usize;
            loop {
                i &= mask;
                if table[i] == 0 {
                    table[i] = idx as u32;
                    break;
                }
                i += 1;
            }
        }
        self.unique = table;
        self.unique_shift = shift;
    }

    fn note_peak(&mut self) {
        self.stats.peak_nodes = self.stats.peak_nodes.max(self.nodes.len());
    }

    /// Conjunction. The hot path: terminal cases first, then the cache, then recursion.
    #[inline]
    pub fn and(&mut self, f: Bdd, g: Bdd) -> Bdd {
        // Order the operands so that the cache sees one key per unordered pair; this also puts
        // a constant, and `h` next to `!h`, in a fixed place.
        let (f, g) = if f.0 <= g.0 { (f, g) } else { (g, f) };
        if f.0 < 2 {
            return if f.is_true() { g } else { Bdd::FALSE };
        }
        if f.0 == g.0 {
            return f;
        }
        if f.0 ^ g.0 == 1 {
            return Bdd::FALSE;
        }
        self.and_rec(f, g)
    }

    /// `and` for ordered, non-constant, non-trivial operands.
    fn and_rec(&mut self, f: Bdd, g: Bdd) -> Bdd {
        let slot = (pair_hash(f, g) >> self.cache_shift) as usize & (self.cache.len() - 1);
        self.stats.cache_lookups += 1;
        let e = self.cache[slot];
        if e[0] == f.0 && e[1] == g.0 && e[3] == self.epoch {
            self.stats.cache_hits += 1;
            return Bdd(e[2]);
        }
        if self.overflow {
            // Results are meaningless anyway: unwind without recursing or caching.
            return Bdd::FALSE;
        }
        let nf = self.node(f);
        let ng = self.node(g);
        let (fc, gc) = (f.comp(), g.comp());
        let level = nf.level.max(ng.level);
        let (f0, f1) = if nf.level == level {
            (Bdd(nf.lo.0 ^ fc), Bdd(nf.hi.0 ^ fc))
        } else {
            (f, f)
        };
        let (g0, g1) = if ng.level == level {
            (Bdd(ng.lo.0 ^ gc), Bdd(ng.hi.0 ^ gc))
        } else {
            (g, g)
        };
        let lo = self.and(f0, g0);
        let hi = self.and(f1, g1);
        let r = self.mk_level(level, lo, hi);
        // The cache may have been replaced by a larger one during the recursion.
        let slot = (pair_hash(f, g) >> self.cache_shift) as usize & (self.cache.len() - 1);
        self.cache[slot] = [f.0, g.0, r.0, self.epoch];
        r
    }

    /// Disjunction, through complement: `f OR g = NOT (NOT f AND NOT g)`.
    #[inline]
    pub fn or(&mut self, f: Bdd, g: Bdd) -> Bdd {
        !self.and(!f, !g)
    }

    /// `f AND NOT g`.
    #[inline]
    pub fn and_not(&mut self, f: Bdd, g: Bdd) -> Bdd {
        self.and(f, !g)
    }

    /// True if `f AND g` is not the constant false. Builds the conjunction.
    #[inline]
    pub fn intersects(&mut self, f: Bdd, g: Bdd) -> bool {
        !self.and(f, g).is_false()
    }

    /// Exclusive or. Not on the hot path: two conjunctions and a disjunction.
    pub fn xor(&mut self, f: Bdd, g: Bdd) -> Bdd {
        let a = self.and_not(f, g);
        let b = self.and_not(g, f);
        self.or(a, b)
    }

    /// `if f then g else h`. Not on the hot path: built from `and` and `or`.
    pub fn ite(&mut self, f: Bdd, g: Bdd, h: Bdd) -> Bdd {
        let a = self.and(f, g);
        let b = self.and_not(h, f);
        self.or(a, b)
    }

    /// The cofactor of `f` with `var` fixed to `value`.
    pub fn restrict(&mut self, f: Bdd, var: Var, value: bool) -> Bdd {
        let mut memo = HashMap::new();
        self.restrict_rec(f, var + 1, value, &mut memo)
    }

    /// `restrict` with the variable given by its level.
    fn restrict_rec(
        &mut self,
        f: Bdd,
        level: u32,
        value: bool,
        memo: &mut HashMap<u32, Bdd>,
    ) -> Bdd {
        let n = self.node(f);
        if n.level < level {
            // Everything below the variable: `f` does not depend on it.
            return f;
        }
        let c = f.comp();
        if n.level == level {
            let child = if value { n.hi } else { n.lo };
            return Bdd(child.0 ^ c);
        }
        if self.overflow {
            return Bdd::FALSE;
        }
        let key = f.regular().0;
        let r = if let Some(&r) = memo.get(&key) {
            r
        } else {
            let lo = self.restrict_rec(n.lo, level, value, memo);
            let hi = self.restrict_rec(n.hi, level, value, memo);
            let r = self.mk_level(n.level, lo, hi);
            memo.insert(key, r);
            r
        };
        Bdd(r.0 ^ c)
    }

    /// Value of `f` at the point given by `assignment`.
    pub fn eval(&self, f: Bdd, assignment: impl Fn(Var) -> bool) -> bool {
        let mut f = f;
        loop {
            let n = self.node(f);
            if n.level == TERMINAL_LEVEL {
                return f.is_true();
            }
            let child = if assignment(n.level - 1) { n.hi } else { n.lo };
            f = Bdd(child.0 ^ f.comp());
        }
    }

    /// Value of `f` when every variable equals `value`.
    pub fn eval_uniform(&self, f: Bdd, value: bool) -> bool {
        self.eval(f, |_| value)
    }

    /// The variables `f` depends on, ascending.
    pub fn support(&self, f: Bdd) -> Vec<Var> {
        let mut vars = Vec::new();
        self.visit_nodes(f, |n| vars.push(n.level - 1));
        vars.sort_unstable();
        vars.dedup();
        vars
    }

    /// Number of distinct nodes of `f`, the terminal included (so a constant has 1).
    pub fn node_count(&self, f: Bdd) -> usize {
        let mut count = 1;
        self.visit_nodes(f, |_| count += 1);
        count
    }

    /// `min(node_count(f), cap)`: the number of nodes of `f`, terminal included, or `cap` as
    /// soon as `f` is known to have at least `cap` nodes. Time O(min(nodes of `f`, `cap`)); no
    /// allocation once `scratch` has grown to that size.
    pub fn node_count_capped(&self, f: Bdd, cap: usize, scratch: &mut OrderScratch) -> usize {
        let mut count = 1;
        if count >= cap {
            return cap;
        }
        let seen = &mut scratch.seen;
        let stack = &mut scratch.stack;
        stack.clear();
        if f.index() != 0 {
            seen.insert(f.index() as u32);
            stack.push(f.index() as u32);
            count += 1;
        }
        while let Some(i) = stack.pop() {
            if count >= cap {
                break;
            }
            let n = self.nodes[i as usize];
            for c in [n.lo.index(), n.hi.index()] {
                if c != 0 && seen.insert(c as u32) {
                    stack.push(c as u32);
                    count += 1;
                }
            }
        }
        seen.clear();
        count.min(cap)
    }

    /// Call `visit` once for every inner node reachable from `f`.
    fn visit_nodes(&self, f: Bdd, mut visit: impl FnMut(Node)) {
        let mut seen = HashSet::new();
        let mut stack = vec![f.index()];
        while let Some(i) = stack.pop() {
            if i == 0 || !seen.insert(i) {
                continue;
            }
            let n = self.nodes[i];
            visit(n);
            stack.push(n.lo.index());
            stack.push(n.hi.index());
        }
    }

    /// Irredundant sum-of-products cover of `f` (Minato-Morreale on the interval `[f, f]`).
    ///
    /// Every cube of the cover is passed to `emit` exactly once, as a slice of literals in
    /// descending variable index (root first, the order in which the recursion meets them). Every cube is a prime implicant of `f`, and no cube can be
    /// dropped. Returns the cover as a BDD, which equals `f`. `FALSE` emits nothing; `TRUE`
    /// emits one empty cube.
    pub fn isop(&mut self, f: Bdd, mut emit: impl FnMut(&[Lit])) -> Bdd {
        let mut stack = Vec::new();
        self.isop_rec(f, f, &mut stack, &mut emit)
    }

    /// [`Manager::isop`] for a function of at most [`ISOP_SMALL_VARS`] variables, on truth
    /// tables, without creating a node: emits exactly the cubes `isop(f)` emits, in the same
    /// order and with the same literal order, and returns `Some((cubes, nodes))`, `nodes` being
    /// the number of nodes of `f`, terminal included (as [`Manager::node_count`]). Returns
    /// `None`, having emitted nothing, if `f` depends on more variables.
    ///
    /// The nodes of `f` are collected depth-first into a fixed-size array; the traversal stops
    /// with `None` at the first node that carries a seventh distinct variable, or when more
    /// than 63 inner nodes have been collected (a function of six variables has fewer), so on a
    /// large function the answer costs a handful of node visits. The `j`-th smallest variable
    /// of the support is bit `j` of a minterm index; a `u64` truth table per node is computed
    /// bottom-up (children have smaller indices than their parents), and the Minato-Morreale
    /// recursion of `isop` runs on the tables of the root. Touches no table of the manager and
    /// allocates nothing.
    pub fn isop_small(&self, f: Bdd, mut emit: impl FnMut(&[Lit])) -> Option<(usize, usize)> {
        if f.is_const() {
            if f.is_true() {
                emit(&[]);
                return Some((1, 1));
            }
            return Some((0, 1));
        }
        // Inner nodes of `f` (each pushed once), and the levels of its support.
        let mut idx = [0u32; ISOP_SMALL_NODES];
        let mut n = 1;
        idx[0] = f.index() as u32;
        let mut stack = [0u32; ISOP_SMALL_NODES];
        stack[0] = idx[0];
        let mut sp = 1;
        let mut levels = [0u32; ISOP_SMALL_VARS];
        let mut k = 0;
        while sp > 0 {
            sp -= 1;
            let node = self.nodes[stack[sp] as usize];
            if !levels[..k].contains(&node.level) {
                if k == ISOP_SMALL_VARS {
                    return None;
                }
                levels[k] = node.level;
                k += 1;
            }
            for c in [node.lo.index() as u32, node.hi.index() as u32] {
                if c != 0 && !idx[..n].contains(&c) {
                    if n == ISOP_SMALL_NODES {
                        return None;
                    }
                    idx[n] = c;
                    n += 1;
                    stack[sp] = c;
                    sp += 1;
                }
            }
        }
        // Children first; the root, an ancestor of every other node, last.
        idx[..n].sort_unstable();
        levels[..k].sort_unstable();
        let mut vars = [0 as Var; ISOP_SMALL_VARS];
        for j in 0..k {
            vars[j] = levels[j] - 1;
        }
        let mut tt = [0u64; ISOP_SMALL_NODES];
        // The table of a child handle: the regular terminal is TRUE.
        let child = |tt: &[u64], c: Bdd| -> u64 {
            let t = if c.index() == 0 {
                u64::MAX
            } else {
                let p = idx[..n]
                    .binary_search(&(c.index() as u32))
                    .expect("child collected");
                tt[p]
            };
            if c.comp() == 1 {
                !t
            } else {
                t
            }
        };
        for p in 0..n {
            let node = self.nodes[idx[p] as usize];
            let j = levels[..k]
                .binary_search(&node.level)
                .expect("level collected");
            let (lo, hi) = (child(&tt, node.lo), child(&tt, node.hi));
            let m = TT_MASKS[j];
            tt[p] = (hi & m) | (lo & !m);
        }
        let root = if f.comp() == 1 { !tt[n - 1] } else { tt[n - 1] };
        let mut lits = [Lit {
            var: 0,
            positive: false,
        }; ISOP_SMALL_VARS];
        let mut count = 0;
        isop_tt(root, root, &vars[..k], &mut lits, 0, &mut count, &mut emit);
        Some((count, n + 1))
    }

    /// Cover of the interval `[l, u]`; `stack` holds the literals of the enclosing branches.
    fn isop_rec(
        &mut self,
        l: Bdd,
        u: Bdd,
        stack: &mut Vec<Lit>,
        emit: &mut impl FnMut(&[Lit]),
    ) -> Bdd {
        if l.is_false() || self.overflow {
            return Bdd::FALSE;
        }
        if u.is_true() {
            emit(stack);
            return Bdd::TRUE;
        }
        let level = self.level(l).max(self.level(u));
        let x = level - 1;
        let (l0, l1) = self.cofactors_level(l, level);
        let (u0, u1) = self.cofactors_level(u, level);

        // Cubes that need NOT x: minterms of L0 not admitted when x = 1.
        let l0n = self.and_not(l0, u1);
        stack.push(Lit {
            var: x,
            positive: false,
        });
        let c0 = self.isop_rec(l0n, u0, stack, emit);
        stack.pop();

        // Cubes that need x.
        let l1n = self.and_not(l1, u0);
        stack.push(Lit {
            var: x,
            positive: true,
        });
        let c1 = self.isop_rec(l1n, u1, stack, emit);
        stack.pop();

        // What is left is covered by cubes without x, admitted on both sides.
        let a = self.and_not(l0, c0);
        let b = self.and_not(l1, c1);
        let ld = self.or(a, b);
        let ud = self.and(u0, u1);
        let cd = self.isop_rec(ld, ud, stack, emit);

        let cx = self.mk_level(level, c0, c1);
        self.or(cx, cd)
    }

    /// [`Manager::isop`] with a bounded cube count and node count, collecting garbage during
    /// the extraction. For a manager that holds nothing else the caller needs, typically one
    /// that holds only `f` after [`Manager::reset`] and [`Manager::import`]: **every handle of
    /// this manager other than the two constants, `f` included, is invalid afterwards**,
    /// whatever the outcome. Uses the default collection rule ([`CoverGc::default`]).
    ///
    /// Emits exactly the cubes `isop(f)` emits, in the same order and with the same literal
    /// order, and returns their number. Stops at once with [`CoverStop::TooManyCubes`] when one
    /// more cube than `max_cubes` would be emitted (so `max_cubes` cubes have been emitted), and
    /// with [`CoverStop::TooManyNodes`] when a collection leaves more than seven eighths of
    /// `max_nodes` live or the manager reaches its node limit ([`Manager::set_node_limit`]); in
    /// the latter case the manager is in the overflow state.
    pub fn isop_bounded(
        &mut self,
        f: Bdd,
        max_cubes: usize,
        max_nodes: usize,
        emit: impl FnMut(&[Lit]),
    ) -> Result<usize, CoverStop> {
        self.isop_bounded_with(f, max_cubes, max_nodes, CoverGc::default(), emit)
    }

    /// [`Manager::isop_bounded`] with an explicit collection rule (for tests and tuning).
    ///
    /// The handles live across a recursive call (the four cofactors, then the sub-covers; at
    /// most five per frame) are kept on an explicit root stack and read back after the call. At
    /// the entry of a call, when the manager holds more than the threshold, it is collected with
    /// that stack and the call's own operands as the only roots. The threshold starts as if a
    /// collection had left the nodes the manager holds at the start, and after a collection that
    /// leaves `live` nodes becomes `min(max(gc.min, gc.grow * live), max_nodes)`. The
    /// collections are counted in [`Stats::gcs`].
    pub fn isop_bounded_with(
        &mut self,
        f: Bdd,
        max_cubes: usize,
        max_nodes: usize,
        gc: CoverGc,
        mut emit: impl FnMut(&[Lit]),
    ) -> Result<usize, CoverStop> {
        let mut st = Bounded {
            roots: Vec::new(),
            lits: Vec::new(),
            emit: &mut emit,
            cubes: 0,
            max_cubes,
            max_nodes,
            give_up: max_nodes - max_nodes / 8,
            threshold: 0,
            gc,
        };
        st.threshold = st.next_threshold(self.nodes.len());
        self.isop_bounded_rec(f, f, &mut st)?;
        if self.overflow {
            return Err(CoverStop::TooManyNodes);
        }
        Ok(st.cubes)
    }

    /// `isop_rec` with the bounds and the collections of [`Manager::isop_bounded_with`].
    fn isop_bounded_rec<E: FnMut(&[Lit])>(
        &mut self,
        l: Bdd,
        u: Bdd,
        st: &mut Bounded<'_, E>,
    ) -> Result<Bdd, CoverStop> {
        if self.overflow {
            return Err(CoverStop::TooManyNodes);
        }
        if l.is_false() {
            return Ok(Bdd::FALSE);
        }
        if u.is_true() {
            if st.cubes == st.max_cubes {
                return Err(CoverStop::TooManyCubes);
            }
            st.cubes += 1;
            (st.emit)(&st.lits);
            return Ok(Bdd::TRUE);
        }
        let (mut l, mut u) = (l, u);
        if self.nodes.len() > st.threshold {
            st.roots.push(l);
            st.roots.push(u);
            let roots = &mut st.roots;
            self.gc(&mut |visit: Visit<'_>| {
                for r in roots.iter_mut() {
                    visit(r);
                }
            });
            u = st.roots.pop().expect("pushed above");
            l = st.roots.pop().expect("pushed above");
            let live = self.nodes.len();
            if live > st.give_up {
                return Err(CoverStop::TooManyNodes);
            }
            st.threshold = st.next_threshold(live);
        }
        let level = self.level(l).max(self.level(u));
        let x = level - 1;
        let (l0, l1) = self.cofactors_level(l, level);
        let (u0, u1) = self.cofactors_level(u, level);
        let base = st.roots.len();
        st.roots.extend_from_slice(&[l0, l1, u0, u1]);

        // Cubes that need NOT x.
        let l0n = self.and_not(l0, u1);
        st.lits.push(Lit {
            var: x,
            positive: false,
        });
        let c0 = self.isop_bounded_rec(l0n, u0, st)?;
        st.lits.pop();
        st.roots.push(c0);

        // Cubes that need x.
        let (l1, u0, u1) = (st.roots[base + 1], st.roots[base + 2], st.roots[base + 3]);
        let l1n = self.and_not(l1, u0);
        st.lits.push(Lit {
            var: x,
            positive: true,
        });
        let c1 = self.isop_bounded_rec(l1n, u1, st)?;
        st.lits.pop();

        // Cubes without x.
        let r = &st.roots[base..base + 5];
        let (l0, l1, u0, u1, c0) = (r[0], r[1], r[2], r[3], r[4]);
        st.roots.truncate(base);
        let a = self.and_not(l0, c0);
        let b = self.and_not(l1, c1);
        let ld = self.or(a, b);
        let ud = self.and(u0, u1);
        st.roots.push(c0);
        st.roots.push(c1);
        let cd = self.isop_bounded_rec(ld, ud, st)?;
        let (c0, c1) = (st.roots[base], st.roots[base + 1]);
        st.roots.truncate(base);

        let cx = self.mk_level(level, c0, c1);
        Ok(self.or(cx, cd))
    }

    /// Copies the function `f` of `src`, a manager with the same variable numbering, into this
    /// one and returns its handle here. Builds the nodes of `f` bottom-up with the
    /// reduce-and-hash-cons step, so an empty manager afterwards holds exactly the nodes of `f`
    /// (no Boolean operation is needed, the order being the same). Variables of `src` that this
    /// manager has not allocated yet are allocated. Time and memory are O(nodes of `f`).
    ///
    /// [`Manager::import_with`] with buffers that live for this call only; callers that import
    /// many functions keep an [`OrderScratch`] and call that instead.
    pub fn import(&mut self, src: &Manager, f: Bdd) -> Bdd {
        self.import_with(src, f, &mut OrderScratch::new())
    }

    /// [`Manager::import`] with the node set, the sorted node order and the images kept in
    /// `scratch`: no allocation once `scratch` has grown to the size of `f`. The nodes of `f`
    /// are made in ascending source index (children first), so the result, and the nodes this
    /// manager holds afterwards, are those of `import`.
    pub fn import_with(&mut self, src: &Manager, f: Bdd, scratch: &mut OrderScratch) -> Bdd {
        self.num_vars = self.num_vars.max(src.num_vars);
        if f.is_const() {
            return f;
        }
        scratch.collect(src, f);
        scratch.images.clear();
        for p in 0..scratch.order.len() {
            let n = src.nodes[scratch.order[p] as usize];
            let image = |c: Bdd| {
                if c.index() == 0 {
                    c
                } else {
                    Bdd(scratch.images[scratch.pos(c.index() as u32)].0 ^ c.comp())
                }
            };
            let (lo, hi) = (image(n.lo), image(n.hi));
            let r = self.mk_level(n.level, lo, hi);
            scratch.images.push(r);
        }
        let root = scratch.images[scratch.order.len() - 1];
        Bdd(root.0 ^ f.comp())
    }

    /// For every variable `x` in the support of `f`, its *weight*
    ///
    /// ```text
    /// weight_f(x) = sum over the nodes v of f labelled x of reach(v) * |dens(hi(v)) - dens(lo(v))|
    /// ```
    ///
    /// where `dens(g)` is the fraction of all assignments that satisfy `g` and `reach(v)` the
    /// probability that the path of a uniformly random assignment, followed from the root of
    /// `f`, passes `v` (1 at the root; every node passes half of its value to each child). The
    /// weight is a lower bound of the influence of `x` on `f` (the probability that flipping
    /// `x` changes `f`), equal to it when at every node labelled `x` one cofactor implies the
    /// other (for example when `f` is monotone in `x`). Writes `(x, weight)` to `out`, ascending
    /// by `x`, one entry per variable of the support (nothing for a constant), and returns
    /// the number of nodes of `f`, terminal included (as [`Manager::node_count`]).
    ///
    /// One pass over the nodes of `f`: time O(nodes of `f` · log), memory in `scratch`
    /// proportional to the nodes of `f` plus one word per variable up to the top one, not to
    /// the size of the manager.
    ///
    /// Numerics: every node keeps both its fraction of ones and its fraction of zeros (a
    /// complemented edge swaps them, never `1 - x`), and the difference of the two cofactors is
    /// taken on the side whose values are smaller, so that sparse and dense functions keep
    /// their relative precision. The traversal and the summation order are fixed, so the
    /// result is deterministic. `reach` halves at every level, so below about 1,070 levels
    /// under the root (and densities on paths that long) it underflows to 0: the weights of
    /// variables that only occur that deep are 0, and a caller that breaks ties by position
    /// keeps them in their relative order at the bottom.
    pub fn var_weights(
        &self,
        f: Bdd,
        scratch: &mut OrderScratch,
        out: &mut Vec<(Var, f64)>,
    ) -> usize {
        out.clear();
        if f.is_const() {
            return 1;
        }
        scratch.collect(self, f);
        let m = scratch.order.len();
        scratch.dens.clear();
        for p in 0..m {
            let n = self.nodes[scratch.order[p] as usize];
            let (l1, l0) = scratch.child_dens(n.lo);
            let (h1, h0) = scratch.child_dens(n.hi);
            scratch
                .dens
                .push((0.5 * l1 + 0.5 * h1, 0.5 * l0 + 0.5 * h0));
        }
        let top = self.level(f) as usize;
        scratch.acc.clear();
        scratch.acc.resize(top, 0.0);
        scratch.reach.clear();
        scratch.reach.resize(m, 0.0);
        scratch.reach[m - 1] = 1.0;
        // Parents before children: a node's reach is complete when it is visited.
        for p in (0..m).rev() {
            let r = scratch.reach[p];
            let n = self.nodes[scratch.order[p] as usize];
            let (l1, l0) = scratch.child_dens(n.lo);
            let (h1, h0) = scratch.child_dens(n.hi);
            let diff = if l1 + h1 <= l0 + h0 {
                (h1 - l1).abs()
            } else {
                (h0 - l0).abs()
            };
            scratch.acc[(n.level - 1) as usize] += r * diff;
            let half = 0.5 * r;
            for c in [n.lo, n.hi] {
                if c.index() != 0 {
                    let q = scratch.pos(c.index() as u32);
                    scratch.reach[q] += half;
                }
            }
        }
        // The support: the variables that label a node.
        let mut seen = std::mem::take(&mut scratch.reach);
        seen.clear();
        seen.resize(top, 0.0);
        for &i in &scratch.order {
            seen[(self.nodes[i as usize].level - 1) as usize] = 1.0;
        }
        for (x, (&s, &w)) in seen.iter().zip(&scratch.acc).enumerate() {
            if s != 0.0 {
                out.push((x as Var, w));
            }
        }
        scratch.reach = seen;
        m + 1
    }

    /// Builds in this manager the function `f` of `src` with every source variable `v` of its
    /// support renamed to `var_map[v]`, and returns its handle, or `None` as soon as this
    /// manager holds more than `max_nodes` nodes (terminal included) or overflows its node
    /// limit ([`Manager::set_node_limit`]). After `None` the manager holds an unspecified set
    /// of nodes, possibly in the overflow state: the caller resets it.
    ///
    /// `var_map` must be defined on the support of `f` and injective there; the order of the
    /// renamed variables may differ arbitrarily from that of the source (with the identity
    /// map the result is the function [`Manager::import`] gives). Variables up to the largest
    /// image are allocated here.
    ///
    /// Bottom-up over the nodes of `f`, children first: the image of a node labelled `v` is
    /// `if x then image(hi) else image(lo)` for `x = var_map[v]`, which can lie anywhere
    /// relative to the variables of the two images. One recursion over the pair of images
    /// computes it: while the top of the pair lies above `x` it descends on both cofactors,
    /// once both lie below `x` it makes the node of `x`. The pair is normalized so that the
    /// then-image is regular (complementing both complements the result), and the results are
    /// memoized in a lossy direct-mapped table in `scratch`, keyed by `(x, then, else)`, sized
    /// for the nodes of `f`. A lost entry only costs time.
    pub fn import_ordered(
        &mut self,
        src: &Manager,
        f: Bdd,
        var_map: &[Var],
        max_nodes: usize,
        scratch: &mut OrderScratch,
    ) -> Option<Bdd> {
        if self.overflow || self.nodes.len() > max_nodes {
            return None;
        }
        if f.is_const() {
            return Some(f);
        }
        scratch.collect(src, f);
        let m = scratch.order.len();
        let mut top = 0;
        for &i in &scratch.order {
            let x = var_map[(src.nodes[i as usize].level - 1) as usize];
            assert!(x < u32::MAX - 1, "too many variables");
            top = top.max(x + 1);
        }
        self.num_vars = self.num_vars.max(top);
        let size = (2 * m).next_power_of_two().clamp(MEMO_MIN, MEMO_MAX);
        scratch.memo.clear();
        scratch.memo.resize(size, [0; 4]);
        scratch.images.clear();
        for p in 0..m {
            let n = src.nodes[scratch.order[p] as usize];
            let image = |c: Bdd| {
                if c.index() == 0 {
                    c
                } else {
                    Bdd(scratch.images[scratch.pos(c.index() as u32)].0 ^ c.comp())
                }
            };
            let (lo, hi) = (image(n.lo), image(n.hi));
            let level = var_map[(n.level - 1) as usize] + 1;
            let r = self.ite_level(level, hi, lo, max_nodes, &mut scratch.memo);
            if self.overflow || self.nodes.len() > max_nodes {
                return None;
            }
            scratch.images.push(r);
        }
        Some(Bdd(scratch.images[m - 1].0 ^ f.comp()))
    }

    /// `if x then g1 else g0` for the variable at `level`, on which neither `g1` nor `g0`
    /// depends; `x` may lie anywhere relative to their variables. See
    /// [`Manager::import_ordered`].
    fn ite_level(
        &mut self,
        level: u32,
        g1: Bdd,
        g0: Bdd,
        max_nodes: usize,
        memo: &mut [[u32; 4]],
    ) -> Bdd {
        if g1 == g0 {
            return g1;
        }
        let top = self.level(g1).max(self.level(g0));
        if top < level {
            return self.mk_level(level, g0, g1);
        }
        debug_assert!(top > level, "the images depend on the variable placed");
        // One key per pair and polarity: the then-image regular.
        let c = g1.comp();
        let (a, b) = (Bdd(g1.0 ^ c), Bdd(g0.0 ^ c));
        let h = ((u64::from(a.0) << 32) | u64::from(b.0))
            .wrapping_mul(K_MIX)
            .wrapping_add(u64::from(level).wrapping_mul(K_VAR));
        let slot = (h >> (64 - memo.len().trailing_zeros())) as usize;
        let e = memo[slot];
        if e[0] == level && e[1] == a.0 && e[2] == b.0 {
            return Bdd(e[3] ^ c);
        }
        if self.overflow || self.nodes.len() > max_nodes {
            // The caller gives up: unwind without recursing or memoizing.
            return Bdd::FALSE;
        }
        let (a0, a1) = self.cofactors_level(a, top);
        let (b0, b1) = self.cofactors_level(b, top);
        let r0 = self.ite_level(level, a0, b0, max_nodes, memo);
        let r1 = self.ite_level(level, a1, b1, max_nodes, memo);
        let r = self.mk_level(top, r0, r1);
        memo[slot] = [level, a.0, b.0, r.0];
        Bdd(r.0 ^ c)
    }

    /// Mark-and-compact garbage collection. A safety valve for unusually large tasks, never
    /// needed on the normal path.
    ///
    /// `roots` must call its argument once for every handle the caller still holds. It is called
    /// twice: first to mark the live nodes, then, after compaction, to rewrite each handle in
    /// place. Handles not visited become invalid. Node order is preserved (children keep smaller
    /// indices than parents), the unique table is rebuilt and the operation cache cleared.
    pub fn gc(&mut self, roots: &mut dyn FnMut(Visit<'_>)) {
        self.note_peak();
        self.stats.gcs += 1;
        let n = self.nodes.len();
        let mut live = vec![false; n];
        live[0] = true;
        roots(&mut |b: &mut Bdd| live[b.index()] = true);
        // Children have smaller indices, so one downward sweep marks everything reachable.
        for i in (1..n).rev() {
            if live[i] {
                let node = self.nodes[i];
                live[node.lo.index()] = true;
                live[node.hi.index()] = true;
            }
        }
        // Sliding compaction; `remap[i]` is the new index of live node `i`.
        let mut remap = vec![0u32; n];
        let mut next = 1usize;
        for i in 1..n {
            if live[i] {
                let node = self.nodes[i];
                let lo = Bdd((remap[node.lo.index()] << 1) | node.lo.comp());
                let hi = Bdd(remap[node.hi.index()] << 1);
                self.nodes[next] = Node {
                    level: node.level,
                    lo,
                    hi,
                };
                remap[i] = next as u32;
                next += 1;
            }
        }
        self.nodes.truncate(next);
        let mut size = UNIQUE_DEFAULT;
        while 4 * next >= 3 * size {
            size *= 2;
        }
        self.rebuild_unique(size);
        self.clear_cache();
        roots(&mut |b: &mut Bdd| *b = Bdd((remap[b.index()] << 1) | b.comp()));
    }

    /// Work counters since this manager was created.
    pub fn stats(&self) -> Stats {
        let mut s = self.stats;
        s.peak_nodes = s.peak_nodes.max(self.nodes.len());
        s
    }
}
