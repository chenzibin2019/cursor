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
//! At most `2^31 - 2` nodes and `2^32 - 2` variables per manager. Exceeding the node limit
//! panics. The recursive operations (`and`, `or`, `and_not`, `xor`, `ite`, `restrict`, `isop`)
//! recurse once per variable on a path, so their stack depth is bounded by the number of
//! variables in the support of the operands (a few hundred bytes of stack per level); tasks
//! with thousands of variables on one path should run on threads with a large stack. Handles from one manager must not be used with another, and handles are invalidated
//! by [`Manager::reset`] and (unless rewritten) by [`Manager::gc`]; using a stale handle gives
//! meaningless results or a panic, never undefined behavior.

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
        }
    }

    fn terminal() -> Node {
        Node {
            level: TERMINAL_LEVEL,
            lo: Bdd::TRUE,
            hi: Bdd::TRUE,
        }
    }

    /// Forget all nodes and variables. Every handle except the two constants becomes invalid.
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
        assert!(idx < MAX_NODES, "BDD node limit exceeded");
        self.nodes.push(key);
        self.unique[i] = idx as u32;
        self.stats.nodes_created += 1;
        // Load factor at most 3/4.
        if 4 * idx >= 3 * self.unique.len() {
            self.grow_tables();
        }
        Bdd((idx as u32) << 1)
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

    /// Cover of the interval `[l, u]`; `stack` holds the literals of the enclosing branches.
    fn isop_rec(
        &mut self,
        l: Bdd,
        u: Bdd,
        stack: &mut Vec<Lit>,
        emit: &mut impl FnMut(&[Lit]),
    ) -> Bdd {
        if l.is_false() {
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
