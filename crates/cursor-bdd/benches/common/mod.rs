//! Workloads W1 to W3 (docs/design.md, section 3), written once against a small engine trait
//! and run on both `cursor-bdd` and OxiDD. Shared by the two bench targets and the `gate`
//! example through `#[path]`.

#![allow(dead_code)]

use std::time::{Duration, Instant};

use cursor_bdd::{Bdd, Lit, Manager};
use oxidd::bcdd::{BCDDFunction, BCDDManagerRef};
use oxidd::{BooleanFunction, Function, HasLevel, Manager as _, ManagerRef, Node};

/// SplitMix64: a deterministic generator, so both engines see the same inputs.
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// What a workload needs from a BDD engine.
pub trait Engine {
    type F: Clone;
    /// Start a task: forget everything from the previous one.
    fn begin_task(&mut self);
    /// Allocate the next task-local variable (0, 1, 2, ... within a task).
    fn new_var(&mut self) -> u32;
    fn lit(&mut self, var: u32, positive: bool) -> Self::F;
    fn tt(&mut self) -> Self::F;
    fn ff(&mut self) -> Self::F;
    fn and(&mut self, f: &Self::F, g: &Self::F) -> Self::F;
    fn or(&mut self, f: &Self::F, g: &Self::F) -> Self::F;
    fn and_not(&mut self, f: &Self::F, g: &Self::F) -> Self::F;
    fn is_false(&self, f: &Self::F) -> bool;
    fn is_const(&self, f: &Self::F) -> bool;
    /// Prime irredundant cover; calls `emit` per cube. Returns the number of cubes.
    fn isop(&mut self, f: &Self::F, emit: &mut dyn FnMut(&[Lit])) -> usize;
}

// ---------------------------------------------------------------------------------------------
// cursor-bdd

/// `cursor-bdd`: one manager, `reset` per task.
pub struct Cursor {
    pub m: Manager,
}

impl Cursor {
    pub fn new() -> Self {
        Cursor { m: Manager::new() }
    }
}

impl Engine for Cursor {
    type F = Bdd;
    #[inline]
    fn begin_task(&mut self) {
        self.m.reset();
    }
    #[inline]
    fn new_var(&mut self) -> u32 {
        self.m.new_var()
    }
    #[inline]
    fn lit(&mut self, var: u32, positive: bool) -> Bdd {
        self.m.lit(var, positive)
    }
    #[inline]
    fn tt(&mut self) -> Bdd {
        Bdd::TRUE
    }
    #[inline]
    fn ff(&mut self) -> Bdd {
        Bdd::FALSE
    }
    #[inline]
    fn and(&mut self, f: &Bdd, g: &Bdd) -> Bdd {
        self.m.and(*f, *g)
    }
    #[inline]
    fn or(&mut self, f: &Bdd, g: &Bdd) -> Bdd {
        self.m.or(*f, *g)
    }
    #[inline]
    fn and_not(&mut self, f: &Bdd, g: &Bdd) -> Bdd {
        self.m.and_not(*f, *g)
    }
    #[inline]
    fn is_false(&self, f: &Bdd) -> bool {
        f.is_false()
    }
    #[inline]
    fn is_const(&self, f: &Bdd) -> bool {
        f.is_const()
    }
    fn isop(&mut self, f: &Bdd, emit: &mut dyn FnMut(&[Lit])) -> usize {
        let mut n = 0;
        self.m.isop(*f, |c| {
            n += 1;
            emit(c)
        });
        n
    }
}

// ---------------------------------------------------------------------------------------------
// OxiDD

/// OxiDD's complement-edge BDD (`oxidd::bcdd`), single-threaded.
///
/// "Reset per task" maps onto one long-lived manager whose variables are created once and
/// reused by every task. `cursor-bdd` puts each new variable on top of the order, so task-local
/// variable `i` is OxiDD variable `vars - 1 - i` (OxiDD's variable 0 is the root level): both
/// engines then work with the same order. At the end of a task
/// the workload drops all its handles; every `gc_every` tasks the engine runs OxiDD's garbage
/// collector, which frees the dead nodes and clears the apply cache. Literals are cached as
/// functions, so `lit` is a reference-count increment.
pub struct Oxidd {
    pub mref: BCDDManagerRef,
    pos: Vec<BCDDFunction>,
    neg: Vec<BCDDFunction>,
    t: BCDDFunction,
    f: BCDDFunction,
    next_var: u32,
    tasks: u64,
    pub gc_every: u64,
}

impl Oxidd {
    /// `nodes`: inner-node capacity; `cache`: apply-cache entries; `vars`: variables created up
    /// front (more are added on demand).
    pub fn new(nodes: usize, cache: usize, vars: u32, gc_every: u64) -> Self {
        let mref = oxidd::bcdd::new_manager(nodes, cache, 1);
        let (t, f) = mref.with_manager_shared(|m| (BCDDFunction::t(m), BCDDFunction::f(m)));
        let mut e = Oxidd {
            mref,
            pos: Vec::new(),
            neg: Vec::new(),
            t,
            f,
            next_var: 0,
            tasks: 0,
            gc_every: gc_every.max(1),
        };
        e.ensure_vars(vars);
        e
    }

    fn ensure_vars(&mut self, n: u32) {
        let have = self.pos.len() as u32;
        if n <= have {
            return;
        }
        let (pos, neg) = self.mref.with_manager_exclusive(|m| {
            m.add_vars(n - have);
            let pos: Vec<BCDDFunction> = (have..n)
                .map(|v| BCDDFunction::var(m, v).expect("out of nodes"))
                .collect();
            let neg: Vec<BCDDFunction> = (have..n)
                .map(|v| BCDDFunction::not_var(m, v).expect("out of nodes"))
                .collect();
            (pos, neg)
        });
        self.pos.extend(pos);
        self.neg.extend(neg);
    }

    /// Run OxiDD's garbage collector now.
    pub fn gc(&self) -> usize {
        self.mref.with_manager_shared(|m| m.gc())
    }

    pub fn num_inner_nodes(&self) -> usize {
        self.mref.with_manager_shared(|m| m.num_inner_nodes())
    }

    /// OxiDD variable of task-local variable `var` (newest on top).
    fn oxidd_var(&self, var: u32) -> usize {
        self.pos.len() - 1 - var as usize
    }

    fn level(f: &BCDDFunction) -> u32 {
        f.with_manager_shared(|m, e| match m.get_node(e) {
            Node::Inner(n) => n.level(),
            Node::Terminal(_) => u32::MAX,
        })
    }

    /// Minato-Morreale through OxiDD's public API; the same algorithm as `Manager::isop`.
    fn isop_rec(
        &mut self,
        l: &BCDDFunction,
        u: &BCDDFunction,
        stack: &mut Vec<Lit>,
        emit: &mut dyn FnMut(&[Lit]),
        count: &mut usize,
    ) -> BCDDFunction {
        if !l.satisfiable() {
            return self.f.clone();
        }
        if u.valid() {
            *count += 1;
            emit(stack);
            return self.t.clone();
        }
        let x = Self::level(l).min(Self::level(u));
        let local = self.oxidd_var(x) as u32;
        let cof = |g: &BCDDFunction| {
            if Self::level(g) == x {
                let (t, e) = g.cofactors().expect("inner node");
                (e, t)
            } else {
                (g.clone(), g.clone())
            }
        };
        let (l0, l1) = cof(l);
        let (u0, u1) = cof(u);
        // `a.imp_strict(b)` is `NOT a AND b`.
        let l0n = u1.imp_strict(&l0).expect("out of nodes");
        stack.push(Lit {
            var: local,
            positive: false,
        });
        let c0 = self.isop_rec(&l0n, &u0, stack, emit, count);
        stack.pop();
        let l1n = u0.imp_strict(&l1).expect("out of nodes");
        stack.push(Lit {
            var: local,
            positive: true,
        });
        let c1 = self.isop_rec(&l1n, &u1, stack, emit, count);
        stack.pop();
        let a = c0.imp_strict(&l0).expect("out of nodes");
        let b = c1.imp_strict(&l1).expect("out of nodes");
        let ld = a.or(&b).expect("out of nodes");
        let ud = u0.and(&u1).expect("out of nodes");
        let cd = self.isop_rec(&ld, &ud, stack, emit, count);
        let cx = self.pos[x as usize].ite(&c1, &c0).expect("out of nodes");
        cx.or(&cd).expect("out of nodes")
    }
}

impl Engine for Oxidd {
    type F = BCDDFunction;
    fn begin_task(&mut self) {
        self.next_var = 0;
        self.tasks += 1;
        if self.tasks.is_multiple_of(self.gc_every) {
            self.gc();
        }
    }
    #[inline]
    fn new_var(&mut self) -> u32 {
        let v = self.next_var;
        // OxiDD adds variables only at the bottom, so the mapping needs all of them up front.
        assert!(
            (v as usize) < self.pos.len(),
            "more task-local variables than created up front"
        );
        self.next_var += 1;
        v
    }
    #[inline]
    fn lit(&mut self, var: u32, positive: bool) -> BCDDFunction {
        if positive {
            self.pos[self.oxidd_var(var)].clone()
        } else {
            self.neg[self.oxidd_var(var)].clone()
        }
    }
    #[inline]
    fn tt(&mut self) -> BCDDFunction {
        self.t.clone()
    }
    #[inline]
    fn ff(&mut self) -> BCDDFunction {
        self.f.clone()
    }
    #[inline]
    fn and(&mut self, f: &BCDDFunction, g: &BCDDFunction) -> BCDDFunction {
        f.and(g).expect("out of nodes")
    }
    #[inline]
    fn or(&mut self, f: &BCDDFunction, g: &BCDDFunction) -> BCDDFunction {
        f.or(g).expect("out of nodes")
    }
    #[inline]
    fn and_not(&mut self, f: &BCDDFunction, g: &BCDDFunction) -> BCDDFunction {
        // `g.imp_strict(f)` is `NOT g AND f`: one apply call, no separate negation.
        g.imp_strict(f).expect("out of nodes")
    }
    #[inline]
    fn is_false(&self, f: &BCDDFunction) -> bool {
        *f == self.f
    }
    #[inline]
    fn is_const(&self, f: &BCDDFunction) -> bool {
        *f == self.f || *f == self.t
    }
    fn isop(&mut self, f: &BCDDFunction, emit: &mut dyn FnMut(&[Lit])) -> usize {
        let mut count = 0;
        let mut stack = Vec::new();
        self.isop_rec(f, f, &mut stack, emit, &mut count);
        count
    }
}

// ---------------------------------------------------------------------------------------------
// Workloads

/// Size of the global update universe.
pub const UNIVERSE: u64 = 100_000;
/// Update ids touched by one W1 task.
pub const IDS_PER_TASK: usize = 40;
/// Operations per W1 task.
pub const OPS_PER_TASK: usize = 2_000;
/// Live functions per W1 task.
const POOL: usize = 32;
/// W1 functions are kept at 2 to this many variables.
const MAX_SUPPORT: u32 = 6;

/// Result of a workload run: operation count, a checksum that must agree between engines, and
/// the time spent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Run {
    pub ops: u64,
    pub checksum: u64,
    pub time: Duration,
}

impl Run {
    pub fn add(&mut self, other: Run) {
        self.ops += other.ops;
        self.checksum = self.checksum.wrapping_mul(31).wrapping_add(other.checksum);
        self.time += other.time;
    }
}

struct W1Task<'a, E: Engine> {
    e: &'a mut E,
    rng: &'a mut Rng,
    ids: [u32; IDS_PER_TASK],
    /// `(global id, local var)`, in order of first use.
    vars: Vec<(u32, u32)>,
    ops: u64,
}

impl<E: Engine> W1Task<'_, E> {
    /// Local variable of a global update id, allocated on first use.
    fn var_of(&mut self, id: u32) -> u32 {
        if let Some(&(_, v)) = self.vars.iter().find(|&&(g, _)| g == id) {
            return v;
        }
        let v = self.e.new_var();
        self.vars.push((id, v));
        v
    }

    /// A fresh 2-variable function: `l1 AND l2` or `l1 OR l2`. One operation.
    fn fresh(&mut self) -> (E::F, u64) {
        let a = self.ids[self.rng.below(IDS_PER_TASK as u64) as usize];
        let mut b = self.ids[self.rng.below(IDS_PER_TASK as u64) as usize];
        if b == a {
            b = self.ids[(self.ids.iter().position(|&x| x == a).unwrap() + 1) % IDS_PER_TASK];
        }
        let (va, vb) = (self.var_of(a), self.var_of(b));
        let r = self.rng.next();
        let la = self.e.lit(va, r & 1 == 1);
        let lb = self.e.lit(vb, r & 2 == 2);
        self.ops += 1;
        let f = if r & 4 == 4 {
            self.e.and(&la, &lb)
        } else {
            self.e.or(&la, &lb)
        };
        (f, (1u64 << va) | (1u64 << vb))
    }
}

/// W1, one task: pick 40 ids, run about `OPS_PER_TASK` mixed `and` / `or` / `and_not` /
/// emptiness tests on functions of 2 to 6 variables.
pub fn w1_task<E: Engine>(e: &mut E, rng: &mut Rng) -> Run {
    e.begin_task();
    let mut ids = [0u32; IDS_PER_TASK];
    for id in ids.iter_mut() {
        *id = rng.below(UNIVERSE) as u32;
    }
    let mut t = W1Task {
        e,
        rng,
        ids,
        vars: Vec::with_capacity(IDS_PER_TASK),
        ops: 0,
    };
    let mut pool: Vec<(E::F, u64)> = (0..POOL).map(|_| t.fresh()).collect();
    let mut checksum = 0u64;
    while (t.ops as usize) < OPS_PER_TASK {
        let i = t.rng.below(POOL as u64) as usize;
        let j = t.rng.below(POOL as u64) as usize;
        let kind = t.rng.below(10);
        if kind < 3 {
            // Emptiness test: is f AND g empty?
            t.ops += 1;
            let r = t.e.and(&pool[i].0, &pool[j].0);
            checksum = checksum
                .wrapping_mul(3)
                .wrapping_add(t.e.is_false(&r) as u64);
            continue;
        }
        let mask = pool[i].1 | pool[j].1;
        if mask.count_ones() > MAX_SUPPORT {
            pool[i] = t.fresh();
            continue;
        }
        t.ops += 1;
        let r = match kind {
            3..=5 => t.e.and(&pool[i].0, &pool[j].0),
            6..=7 => t.e.or(&pool[i].0, &pool[j].0),
            _ => t.e.and_not(&pool[i].0, &pool[j].0),
        };
        if t.e.is_const(&r) {
            checksum = checksum.wrapping_add(7);
            pool[i] = t.fresh();
        } else {
            pool[i] = (r, mask);
        }
    }
    Run {
        ops: t.ops,
        checksum,
        time: Duration::ZERO,
    }
}

/// W1: `tasks` tasks, timed as a whole.
pub fn w1<E: Engine>(e: &mut E, seed: u64, tasks: usize) -> Run {
    let mut rng = Rng(seed);
    let start = Instant::now();
    let mut run = Run::default();
    for _ in 0..tasks {
        run.add(w1_task(e, &mut rng));
    }
    run.time = start.elapsed();
    run
}

/// Random weights in `1..=100` for W2.
pub fn weights(seed: u64, k: usize) -> Vec<u32> {
    let mut rng = Rng(seed);
    (0..k).map(|_| 1 + rng.below(100) as u32).collect()
}

/// W2, one task: the guards "sum of the selected weights = c" for every reachable `c`, by a
/// layered DP that adds one variable (on top of the order) per layer. Returns the guards
/// indexed by `c` (`None` where unreachable).
pub fn w2_task<E: Engine>(e: &mut E, w: &[u32]) -> (Vec<Option<E::F>>, u64) {
    e.begin_task();
    let mut ops = 0u64;
    let mut dp: Vec<Option<E::F>> = vec![Some(e.tt())];
    for &wi in w {
        let v = e.new_var();
        let x = e.lit(v, true);
        let wi = wi as usize;
        let mut next: Vec<Option<E::F>> = vec![None; dp.len() + wi];
        for (c, slot) in next.iter_mut().enumerate() {
            let stay = dp.get(c).and_then(|g| g.as_ref());
            let take = c.checked_sub(wi).and_then(|p| dp[p].as_ref());
            *slot = match (stay, take) {
                (None, None) => None,
                (Some(s), None) => {
                    ops += 1;
                    Some(e.and_not(s, &x))
                }
                (None, Some(t)) => {
                    ops += 1;
                    Some(e.and(t, &x))
                }
                (Some(s), Some(t)) => {
                    ops += 3;
                    let a = e.and_not(s, &x);
                    let b = e.and(t, &x);
                    Some(e.or(&a, &b))
                }
            };
        }
        dp = next;
    }
    (dp, ops)
}

/// W2 for every `k` in `ks`.
pub fn w2<E: Engine>(e: &mut E, seed: u64, ks: std::ops::RangeInclusive<usize>) -> Run {
    let mut run = Run::default();
    for k in ks {
        let w = weights(seed + k as u64, k);
        let start = Instant::now();
        let (dp, ops) = w2_task(e, &w);
        let time = start.elapsed();
        let reachable = dp.iter().filter(|g| g.is_some()).count() as u64;
        drop(dp);
        run.add(Run {
            ops,
            checksum: reachable,
            time,
        });
    }
    run
}

/// W3a: `isop` on every W2 guard for the given `k`. Only the cover extraction is timed; the
/// operation count is the number of cubes emitted.
pub fn w3_sums<E: Engine>(e: &mut E, seed: u64, k: usize) -> Run {
    let w = weights(seed + k as u64, k);
    let (dp, _) = w2_task(e, &w);
    let mut lits = 0u64;
    let start = Instant::now();
    let mut cubes = 0u64;
    for g in dp.iter().flatten() {
        cubes += e.isop(g, &mut |c| lits += c.len() as u64) as u64;
    }
    Run {
        ops: cubes,
        checksum: lits,
        time: start.elapsed(),
    }
}

/// Variables of the W3b DNFs.
pub const DNF_VARS: u32 = 24;

/// W3b: `isop` on random 3-literal DNFs with 50, 100, ..., 500 cubes over `DNF_VARS`
/// variables. Building the DNF is not timed; the operation count is the number of cubes
/// emitted.
///
/// Each random 3-literal cube covers 1/8 of the space, so with 50 or more cubes the function is
/// almost a tautology and its prime cover is short (a few dozen cubes in total over all ten
/// DNFs). The time goes into the `and_not` / `or` calls on the large intermediate BDDs, not
/// into emitting cubes.
pub fn w3_dnf<E: Engine>(e: &mut E, seed: u64) -> Run {
    let mut rng = Rng(seed);
    let mut run = Run::default();
    for terms in (50..=500).step_by(50) {
        e.begin_task();
        for _ in 0..DNF_VARS {
            e.new_var();
        }
        let mut f = e.ff();
        for _ in 0..terms {
            let mut cube = e.tt();
            let mut used = 0u32;
            while used.count_ones() < 3 {
                let v = rng.below(u64::from(DNF_VARS)) as u32;
                if used & (1 << v) != 0 {
                    continue;
                }
                used |= 1 << v;
                let l = e.lit(v, rng.next() & 1 == 1);
                cube = e.and(&cube, &l);
            }
            f = e.or(&f, &cube);
        }
        let mut lits = 0u64;
        let start = Instant::now();
        let cubes = e.isop(&f, &mut |c| lits += c.len() as u64) as u64;
        run.add(Run {
            ops: cubes,
            checksum: lits,
            time: start.elapsed(),
        });
    }
    run
}
