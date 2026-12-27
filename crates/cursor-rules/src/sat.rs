//! The Boolean core of the exact search (design.md, section 5): conflict-driven clause learning
//! in the MiniSat layout, with a theory that is told about every assigned literal.
//!
//! Literals are `u32` values `var << 1 | negative`. Clauses live in one `Vec<u32>` arena (two
//! header words, then the literals) and are named by their offset. Two literals of each clause
//! are watched, each watch carrying a blocker literal that often makes looking at the clause
//! unnecessary. Conflicts are analysed to the first unique implication point, the learnt clause
//! is minimized recursively (with an explicit stack), variables are chosen by VSIDS from a binary
//! heap with saved phases, restarts follow the Luby sequence, and learnt clauses are reduced by
//! literal block distance with the arena compacted once enough of it is garbage.
//!
//! The theory runs once Boolean propagation has reached its fixpoint: it is handed the new trail
//! literals in trail order and may answer with a conflict clause (all of whose literals are
//! false), or accept the literal and propose implied literals, each with its explanation clause.
//! Explanations are stored in the arena like other clauses but not watched: they only serve as
//! reasons, and are freed when their literal is unassigned. On backtracking the theory is told to
//! retract exactly the literals it had accepted, newest first.
//!
//! Nothing depends on time, hashing or randomness: the same clauses in the same order give the
//! same search and the same counters.

/// A theory that sees the assigned literals in trail order. Only positive literals may matter
/// to it: the solver stops as soon as every original clause has a true literal and leaves the
/// remaining variables false.
pub(crate) trait Theory {
    /// `lit` became true; `assign` holds every variable's value (`UNDEF` for unassigned). Return
    /// `false` to reject it, with the conflict clause in `conflict`: literals that are all false
    /// under the current assignment and that include `lit`'s negation. A rejected literal is not
    /// retracted later. When accepting, the theory may append implied literals to `implied`,
    /// each as its explanation clause preceded by its length: the implied literal first (on an
    /// unassigned variable), then literals that are all false now.
    fn assert_lit(
        &mut self,
        lit: u32,
        assign: &[u8],
        conflict: &mut Vec<u32>,
        implied: &mut Vec<u32>,
    ) -> bool;
    /// Undo the acceptance of `lit`; calls come in the reverse order of acceptance.
    fn retract_lit(&mut self, lit: u32);
}

/// Pure SAT.
#[cfg(test)]
pub(crate) struct NoTheory;

#[cfg(test)]
impl Theory for NoTheory {
    fn assert_lit(&mut self, _: u32, _: &[u8], _: &mut Vec<u32>, _: &mut Vec<u32>) -> bool {
        true
    }
    fn retract_lit(&mut self, _: u32) {}
}

/// The answer of [`Solver::solve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Sat,
    Unsat,
    /// The conflict limit was reached first.
    Unknown,
}

/// Search parameters; the defaults are the usual ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Params {
    /// Conflicts per unit of the Luby sequence.
    pub restart_unit: u64,
    /// Conflicts before the first reduction of the learnt clauses.
    pub reduce_first: u64,
    /// Growth of the interval between reductions.
    pub reduce_inc: u64,
    /// Compact the arena after every reduction that deleted something, instead of only when a
    /// fifth of it is garbage.
    pub compact_always: bool,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            restart_unit: 100,
            reduce_first: 2000,
            reduce_inc: 300,
            compact_always: false,
        }
    }
}

/// Counters of one solver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub decisions: u64,
    pub propagations: u64,
    pub conflicts: u64,
    pub theory_conflicts: u64,
    pub restarts: u64,
    pub learnt_clauses: u64,
    pub deleted_clauses: u64,
}

pub(crate) const UNDEF: u8 = 2;
const TRUE: u8 = 1;
const FALSE: u8 = 0;
const NO_REASON: u32 = u32::MAX;
const NO_LIT: u32 = u32::MAX;
/// Header words of a clause: length, then flags (bit 0 learnt, bit 1 deleted, bit 2 theory
/// explanation, LBD above).
const HDR: usize = 2;
const LEARNT: u32 = 1;
const DELETED: u32 = 2;
const EXPLANATION: u32 = 4;
const LBD_SHIFT: u32 = 3;

#[derive(Clone, Copy, Debug)]
struct Watch {
    cref: u32,
    blocker: u32,
}

enum Conflict {
    Clause(u32),
    /// The clause is in `Solver::conflict`.
    Theory,
}

/// Binary max-heap of variables by activity; ties go to the smaller variable.
struct VarHeap {
    heap: Vec<u32>,
    /// Position in `heap`, or `u32::MAX` when absent.
    index: Vec<u32>,
}

impl VarHeap {
    #[inline]
    fn before(act: &[f64], a: u32, b: u32) -> bool {
        let (x, y) = (act[a as usize], act[b as usize]);
        x > y || (x == y && a < b)
    }
    fn contains(&self, v: u32) -> bool {
        self.index[v as usize] != u32::MAX
    }
    fn up(&mut self, mut i: usize, act: &[f64]) {
        let v = self.heap[i];
        while i > 0 {
            let p = (i - 1) / 2;
            if !Self::before(act, v, self.heap[p]) {
                break;
            }
            self.heap[i] = self.heap[p];
            self.index[self.heap[i] as usize] = i as u32;
            i = p;
        }
        self.heap[i] = v;
        self.index[v as usize] = i as u32;
    }
    fn down(&mut self, mut i: usize, act: &[f64]) {
        let v = self.heap[i];
        let n = self.heap.len();
        loop {
            let l = 2 * i + 1;
            if l >= n {
                break;
            }
            let r = l + 1;
            let c = if r < n && Self::before(act, self.heap[r], self.heap[l]) {
                r
            } else {
                l
            };
            if !Self::before(act, self.heap[c], v) {
                break;
            }
            self.heap[i] = self.heap[c];
            self.index[self.heap[i] as usize] = i as u32;
            i = c;
        }
        self.heap[i] = v;
        self.index[v as usize] = i as u32;
    }
    fn insert(&mut self, v: u32, act: &[f64]) {
        if self.contains(v) {
            return;
        }
        self.heap.push(v);
        let i = self.heap.len() - 1;
        self.index[v as usize] = i as u32;
        self.up(i, act);
    }
    fn increased(&mut self, v: u32, act: &[f64]) {
        if self.contains(v) {
            self.up(self.index[v as usize] as usize, act);
        }
    }
    fn pop(&mut self, act: &[f64]) -> Option<u32> {
        let top = *self.heap.first()?;
        let last = self.heap.pop().expect("not empty");
        self.index[top as usize] = u32::MAX;
        if !self.heap.is_empty() {
            self.heap[0] = last;
            self.index[last as usize] = 0;
            self.down(0, act);
        }
        Some(top)
    }
}

/// The Luby sequence 1, 1, 2, 1, 1, 2, 4, ... scaled by powers of `y`.
fn luby(y: f64, mut x: u64) -> f64 {
    let (mut size, mut seq) = (1u64, 0i32);
    while size < x + 1 {
        seq += 1;
        size = 2 * size + 1;
    }
    while size - 1 != x {
        size = (size - 1) >> 1;
        seq -= 1;
        x %= size;
    }
    y.powi(seq)
}

/// A CDCL solver over a fixed number of variables, with theory `T`.
pub(crate) struct Solver<T: Theory> {
    pub(crate) theory: T,
    params: Params,
    arena: Vec<u32>,
    /// Words of deleted clauses still in the arena.
    wasted: usize,
    learnts: Vec<u32>,
    /// `watches[l]`: clauses watching `l`, visited when `l` becomes false.
    watches: Vec<Vec<Watch>>,
    assign: Vec<u8>,
    level: Vec<u32>,
    reason: Vec<u32>,
    polarity: Vec<bool>,
    activity: Vec<f64>,
    var_inc: f64,
    heap: VarHeap,
    trail: Vec<u32>,
    trail_lim: Vec<u32>,
    qhead: usize,
    /// Trail literals before this position have been accepted by the theory.
    theory_head: usize,
    seen: Vec<u8>,
    level_mark: Vec<u32>,
    level_stamp: u32,
    tmp: Vec<u32>,
    learnt: Vec<u32>,
    to_clear: Vec<u32>,
    stack: Vec<u32>,
    conflict: Vec<u32>,
    implied: Vec<u32>,
    ok: bool,
    /// `orig_occ[l]`: original clauses holding literal `l` (only those with two or more
    /// literals; the others are decided at level 0).
    orig_occ: Vec<Vec<u32>>,
    /// Per original clause: how many of its literals are true.
    true_count: Vec<u32>,
    /// Original clauses with no true literal. When it reaches zero the clauses are satisfied
    /// with every unassigned variable false.
    unsat_orig: usize,
    next_reduce: u64,
    reduce_interval: u64,
    pub(crate) counters: Counters,
}

impl<T: Theory> Solver<T> {
    pub(crate) fn new(num_vars: usize, theory: T, params: Params) -> Self {
        assert!(
            num_vars < (u32::MAX >> 1) as usize,
            "too many variables for u32 literals"
        );
        let activity = vec![0.0; num_vars];
        let mut heap = VarHeap {
            heap: Vec::with_capacity(num_vars),
            index: vec![u32::MAX; num_vars],
        };
        for v in 0..num_vars as u32 {
            heap.insert(v, &activity);
        }
        Solver {
            theory,
            params,
            arena: Vec::new(),
            wasted: 0,
            learnts: Vec::new(),
            watches: vec![Vec::new(); 2 * num_vars],
            assign: vec![UNDEF; num_vars],
            level: vec![0; num_vars],
            reason: vec![NO_REASON; num_vars],
            polarity: vec![false; num_vars],
            activity,
            var_inc: 1.0,
            heap,
            trail: Vec::with_capacity(num_vars),
            trail_lim: Vec::new(),
            qhead: 0,
            theory_head: 0,
            seen: vec![0; num_vars],
            level_mark: vec![0; num_vars + 1],
            level_stamp: 0,
            tmp: Vec::new(),
            learnt: Vec::new(),
            to_clear: Vec::new(),
            stack: Vec::new(),
            conflict: Vec::new(),
            implied: Vec::new(),
            ok: true,
            orig_occ: vec![Vec::new(); 2 * num_vars],
            true_count: Vec::new(),
            unsat_orig: 0,
            next_reduce: params.reduce_first,
            reduce_interval: params.reduce_first,
            counters: Counters::default(),
        }
    }

    /// The phase tried first when `var` is decided (until the search saves another).
    pub(crate) fn set_phase(&mut self, var: u32, positive: bool) {
        self.polarity[var as usize] = positive;
    }

    /// Decide `var` before the variables without such a preference, as long as conflicts have
    /// not bumped others above it (the initial activity is far below one bump).
    pub(crate) fn prefer(&mut self, var: u32) {
        self.activity[var as usize] = 1e-3;
        self.heap.increased(var, &self.activity);
    }

    /// The value of `var` after [`Self::solve`] returned `Sat` (unassigned variables are false).
    #[cfg(test)]
    pub(crate) fn model_value(&self, var: u32) -> bool {
        self.assign[var as usize] == TRUE
    }

    #[inline]
    fn value(&self, lit: u32) -> u8 {
        let a = self.assign[(lit >> 1) as usize];
        if a == UNDEF {
            UNDEF
        } else {
            a ^ (lit & 1) as u8
        }
    }

    #[inline]
    fn decision_level(&self) -> u32 {
        self.trail_lim.len() as u32
    }

    #[inline]
    fn enqueue(&mut self, lit: u32, reason: u32) {
        let v = (lit >> 1) as usize;
        debug_assert_eq!(self.assign[v], UNDEF);
        self.assign[v] = (lit & 1 == 0) as u8;
        self.level[v] = self.decision_level();
        self.reason[v] = reason;
        self.trail.push(lit);
        for &c in &self.orig_occ[lit as usize] {
            let t = &mut self.true_count[c as usize];
            if *t == 0 {
                self.unsat_orig -= 1;
            }
            *t += 1;
        }
    }

    fn alloc(&mut self, lits: &[u32], learnt: bool, lbd: u32) -> u32 {
        let cref = u32::try_from(self.arena.len()).expect("clause arena exceeds u32 offsets");
        self.arena.push(lits.len() as u32);
        self.arena
            .push(if learnt { LEARNT } else { 0 } | lbd.min(1 << 28) << LBD_SHIFT);
        self.arena.extend_from_slice(lits);
        u32::try_from(self.arena.len()).expect("clause arena exceeds u32 offsets");
        cref
    }

    fn attach(&mut self, cref: u32) {
        let c = cref as usize;
        let (a, b) = (self.arena[c + HDR], self.arena[c + HDR + 1]);
        self.watches[a as usize].push(Watch { cref, blocker: b });
        self.watches[b as usize].push(Watch { cref, blocker: a });
    }

    /// Adds an original clause; only before [`Self::solve`]. Returns `false` once the clauses
    /// are known to be unsatisfiable.
    pub(crate) fn add_clause(&mut self, lits: &[u32]) -> bool {
        debug_assert_eq!(self.decision_level(), 0);
        if !self.ok {
            return false;
        }
        self.tmp.clear();
        self.tmp.extend_from_slice(lits);
        self.tmp.sort_unstable();
        self.tmp.dedup();
        // `l` and `l ^ 1` are adjacent after sorting.
        if self.tmp.windows(2).any(|w| w[0] ^ 1 == w[1]) {
            return true;
        }
        let mut keep = Vec::with_capacity(self.tmp.len());
        for &l in &self.tmp {
            match self.value(l) {
                TRUE => return true,
                FALSE => {}
                _ => keep.push(l),
            }
        }
        match keep.len() {
            0 => {
                self.ok = false;
                false
            }
            1 => {
                self.enqueue(keep[0], NO_REASON);
                true
            }
            _ => {
                let cref = self.alloc(&keep, false, 0);
                self.attach(cref);
                let id = self.true_count.len() as u32;
                self.true_count.push(0);
                self.unsat_orig += 1;
                for &l in &keep {
                    self.orig_occ[l as usize].push(id);
                }
                true
            }
        }
    }

    /// Boolean propagation to fixpoint; the conflicting clause, if any.
    fn propagate(&mut self) -> Option<u32> {
        let mut conflict = None;
        while self.qhead < self.trail.len() {
            let p = self.trail[self.qhead];
            self.qhead += 1;
            self.counters.propagations += 1;
            let false_lit = p ^ 1;
            let mut ws = std::mem::take(&mut self.watches[false_lit as usize]);
            let (mut i, mut j) = (0, 0);
            while i < ws.len() {
                let w = ws[i];
                i += 1;
                if self.value(w.blocker) == TRUE {
                    ws[j] = w;
                    j += 1;
                    continue;
                }
                let c = w.cref as usize;
                let base = c + HDR;
                let len = self.arena[c] as usize;
                if self.arena[base] == false_lit {
                    self.arena.swap(base, base + 1);
                }
                let first = self.arena[base];
                let nw = Watch {
                    cref: w.cref,
                    blocker: first,
                };
                if first != w.blocker && self.value(first) == TRUE {
                    ws[j] = nw;
                    j += 1;
                    continue;
                }
                let mut moved = false;
                for k in 2..len {
                    let l = self.arena[base + k];
                    if self.value(l) != FALSE {
                        self.arena.swap(base + 1, base + k);
                        self.watches[l as usize].push(nw);
                        moved = true;
                        break;
                    }
                }
                if moved {
                    continue;
                }
                ws[j] = nw;
                j += 1;
                if self.value(first) == FALSE {
                    conflict = Some(w.cref);
                    self.qhead = self.trail.len();
                    while i < ws.len() {
                        ws[j] = ws[i];
                        j += 1;
                        i += 1;
                    }
                } else {
                    self.enqueue(first, w.cref);
                }
            }
            ws.truncate(j);
            self.watches[false_lit as usize] = ws;
            if conflict.is_some() {
                break;
            }
        }
        conflict
    }

    /// Boolean propagation, then the theory on the literals it has not seen yet, until neither
    /// has anything new.
    fn propagate_all(&mut self) -> Option<Conflict> {
        loop {
            if let Some(c) = self.propagate() {
                return Some(Conflict::Clause(c));
            }
            if self.theory_head == self.trail.len() {
                return None;
            }
            while self.theory_head < self.trail.len() {
                let lit = self.trail[self.theory_head];
                let ok = self.theory.assert_lit(
                    lit,
                    &self.assign,
                    &mut self.conflict,
                    &mut self.implied,
                );
                if !ok {
                    self.counters.theory_conflicts += 1;
                    return Some(Conflict::Theory);
                }
                self.theory_head += 1;
                if !self.implied.is_empty() {
                    self.enqueue_implied();
                }
            }
        }
    }

    /// Enqueues the theory's implied literals with their explanations as reasons.
    fn enqueue_implied(&mut self) {
        let implied = std::mem::take(&mut self.implied);
        let mut i = 0;
        while i < implied.len() {
            let len = implied[i] as usize;
            let clause = &implied[i + 1..i + 1 + len];
            i += 1 + len;
            // The theory proposes unassigned variables, but a literal proposed twice by one
            // call (or already enqueued) is skipped.
            if self.value(clause[0]) != UNDEF {
                continue;
            }
            debug_assert!(clause[1..].iter().all(|&l| self.value(l) == FALSE));
            let cref = self.alloc(clause, false, 0);
            self.arena[cref as usize + 1] |= EXPLANATION;
            self.enqueue(clause[0], cref);
        }
        self.implied = implied;
        self.implied.clear();
    }

    fn backtrack(&mut self, lvl: u32) {
        if self.decision_level() <= lvl {
            return;
        }
        let lim = self.trail_lim[lvl as usize] as usize;
        while self.theory_head > lim {
            self.theory_head -= 1;
            self.theory.retract_lit(self.trail[self.theory_head]);
        }
        for i in (lim..self.trail.len()).rev() {
            let lit = self.trail[i];
            let v = (lit >> 1) as usize;
            let r = self.reason[v];
            if r != NO_REASON && self.arena[r as usize + 1] & EXPLANATION != 0 {
                // An explanation is only needed while its literal is assigned.
                self.arena[r as usize + 1] |= DELETED;
                self.wasted += HDR + self.arena[r as usize] as usize;
            }
            self.assign[v] = UNDEF;
            self.reason[v] = NO_REASON;
            self.polarity[v] = lit & 1 == 0;
            for &c in &self.orig_occ[lit as usize] {
                let t = &mut self.true_count[c as usize];
                *t -= 1;
                if *t == 0 {
                    self.unsat_orig += 1;
                }
            }
            self.heap.insert(v as u32, &self.activity);
        }
        self.trail.truncate(lim);
        self.trail_lim.truncate(lvl as usize);
        self.qhead = self.qhead.min(lim);
    }

    fn bump(&mut self, v: usize) {
        self.activity[v] += self.var_inc;
        if self.activity[v] > 1e100 {
            for a in &mut self.activity {
                *a *= 1e-100;
            }
            self.var_inc *= 1e-100;
        }
        self.heap.increased(v as u32, &self.activity);
    }

    fn load_clause(&mut self, cref: u32) {
        let c = cref as usize;
        let len = self.arena[c] as usize;
        self.tmp.clear();
        self.tmp
            .extend_from_slice(&self.arena[c + HDR..c + HDR + len]);
    }

    #[inline]
    fn abstract_level(&self, v: usize) -> u32 {
        1 << (self.level[v] & 31)
    }

    /// First-UIP analysis into `self.learnt` (asserting literal first, a literal of the
    /// backjump level second); returns the backjump level and the LBD.
    fn analyze(&mut self, conflict: Conflict) -> (u32, u32) {
        match conflict {
            Conflict::Clause(c) => self.load_clause(c),
            Conflict::Theory => {
                self.tmp.clear();
                self.tmp.extend_from_slice(&self.conflict);
            }
        }
        self.learnt.clear();
        self.learnt.push(NO_LIT);
        let cur = self.decision_level();
        let mut path = 0u32;
        let mut p = NO_LIT;
        let mut index = self.trail.len();
        loop {
            for k in 0..self.tmp.len() {
                let q = self.tmp[k];
                if q == p {
                    continue;
                }
                let v = (q >> 1) as usize;
                if self.seen[v] == 0 && self.level[v] > 0 {
                    self.bump(v);
                    self.seen[v] = 1;
                    if self.level[v] >= cur {
                        path += 1;
                    } else {
                        self.learnt.push(q);
                    }
                }
            }
            loop {
                index -= 1;
                if self.seen[(self.trail[index] >> 1) as usize] != 0 {
                    break;
                }
            }
            p = self.trail[index];
            let v = (p >> 1) as usize;
            self.seen[v] = 0;
            path -= 1;
            if path == 0 {
                break;
            }
            let r = self.reason[v];
            debug_assert_ne!(r, NO_REASON);
            self.load_clause(r);
        }
        self.learnt[0] = p ^ 1;

        // Recursive minimization: drop literals implied by the others.
        self.to_clear.clear();
        self.to_clear.extend_from_slice(&self.learnt);
        let mut abstract_levels = 0u32;
        for i in 1..self.learnt.len() {
            abstract_levels |= self.abstract_level((self.learnt[i] >> 1) as usize);
        }
        let mut j = 1;
        for i in 1..self.learnt.len() {
            let l = self.learnt[i];
            let v = (l >> 1) as usize;
            if self.reason[v] == NO_REASON || !self.lit_redundant(l, abstract_levels) {
                self.learnt[j] = l;
                j += 1;
            }
        }
        self.learnt.truncate(j);
        for k in 0..self.to_clear.len() {
            self.seen[(self.to_clear[k] >> 1) as usize] = 0;
        }

        // Backjump level: the highest level among the rest, moved to position 1.
        let mut bt = 0;
        if self.learnt.len() > 1 {
            let mut max_i = 1;
            for i in 2..self.learnt.len() {
                if self.level[(self.learnt[i] >> 1) as usize]
                    > self.level[(self.learnt[max_i] >> 1) as usize]
                {
                    max_i = i;
                }
            }
            self.learnt.swap(1, max_i);
            bt = self.level[(self.learnt[1] >> 1) as usize];
        }
        // LBD: distinct decision levels in the clause.
        self.level_stamp = self.level_stamp.wrapping_add(1);
        if self.level_stamp == 0 {
            self.level_mark.fill(0);
            self.level_stamp = 1;
        }
        let mut lbd = 0;
        for &l in &self.learnt {
            let lv = self.level[(l >> 1) as usize] as usize;
            if self.level_mark[lv] != self.level_stamp {
                self.level_mark[lv] = self.level_stamp;
                lbd += 1;
            }
        }
        (bt, lbd)
    }

    /// Is `lit` (false, in the learnt clause) implied by literals already in it? MiniSat's
    /// check, with an explicit stack instead of recursion.
    fn lit_redundant(&mut self, lit: u32, abstract_levels: u32) -> bool {
        self.stack.clear();
        self.stack.push(lit);
        let top = self.to_clear.len();
        while let Some(q) = self.stack.pop() {
            let c = self.reason[(q >> 1) as usize] as usize;
            let len = self.arena[c] as usize;
            for k in 1..len {
                let l = self.arena[c + HDR + k];
                let v = (l >> 1) as usize;
                if self.seen[v] == 0 && self.level[v] > 0 {
                    if self.reason[v] != NO_REASON && self.abstract_level(v) & abstract_levels != 0
                    {
                        self.seen[v] = 1;
                        self.stack.push(l);
                        self.to_clear.push(l);
                    } else {
                        for t in top..self.to_clear.len() {
                            self.seen[(self.to_clear[t] >> 1) as usize] = 0;
                        }
                        self.to_clear.truncate(top);
                        return false;
                    }
                }
            }
        }
        true
    }

    fn locked(&self, cref: u32) -> bool {
        let l = self.arena[cref as usize + HDR];
        self.reason[(l >> 1) as usize] == cref && self.value(l) == TRUE
    }

    /// Deletes about half of the learnt clauses: those with the largest LBD first, older ones
    /// first among equals. Clauses with LBD at most 2 and reason clauses stay.
    fn reduce(&mut self) {
        let mut cands: Vec<u32> = self
            .learnts
            .iter()
            .copied()
            .filter(|&c| !self.locked(c) && self.arena[c as usize + 1] >> LBD_SHIFT > 2)
            .collect();
        cands.sort_unstable_by_key(|&c| {
            (
                std::cmp::Reverse(self.arena[c as usize + 1] >> LBD_SHIFT),
                c,
            )
        });
        let k = (self.learnts.len() / 2).min(cands.len());
        if k == 0 {
            return;
        }
        for &c in &cands[..k] {
            let c = c as usize;
            self.arena[c + 1] |= DELETED;
            self.wasted += HDR + self.arena[c] as usize;
        }
        self.counters.deleted_clauses += k as u64;
        let arena = &self.arena;
        let alive = |c: u32| arena[c as usize + 1] & DELETED == 0;
        self.learnts.retain(|&c| alive(c));
        for ws in &mut self.watches {
            ws.retain(|w| alive(w.cref));
        }
        if self.params.compact_always || self.wasted * 5 > self.arena.len() {
            self.compact();
        }
    }

    /// Copies the live clauses into a fresh arena and renames every reference. The flags word
    /// of each old clause is overwritten with its new offset on the way.
    fn compact(&mut self) {
        let mut fresh = Vec::with_capacity(self.arena.len() - self.wasted);
        let mut c = 0;
        while c < self.arena.len() {
            let len = self.arena[c] as usize;
            if self.arena[c + 1] & DELETED == 0 {
                let nc = fresh.len() as u32;
                fresh.extend_from_slice(&self.arena[c..c + HDR + len]);
                self.arena[c + 1] = nc;
            }
            c += HDR + len;
        }
        let old = &self.arena;
        for ws in &mut self.watches {
            for w in ws.iter_mut() {
                w.cref = old[w.cref as usize + 1];
            }
        }
        for r in &mut self.reason {
            if *r != NO_REASON {
                *r = old[*r as usize + 1];
            }
        }
        for c in &mut self.learnts {
            *c = old[*c as usize + 1];
        }
        self.arena = fresh;
        self.wasted = 0;
    }

    /// Searches until a model, a proof of unsatisfiability, or a conflict beyond the first
    /// `conflict_limit` (counted over the solver's life).
    pub(crate) fn solve(&mut self, conflict_limit: u64) -> Outcome {
        if !self.ok {
            return Outcome::Unsat;
        }
        let mut restarts = 0u64;
        loop {
            let budget = (luby(2.0, restarts) * self.params.restart_unit as f64) as u64;
            if let Some(o) = self.search(budget.max(1), conflict_limit) {
                return o;
            }
            restarts += 1;
            self.counters.restarts += 1;
        }
    }

    /// One restart interval: `None` when `budget` conflicts have passed.
    fn search(&mut self, budget: u64, conflict_limit: u64) -> Option<Outcome> {
        let mut here = 0u64;
        loop {
            if let Some(conflict) = self.propagate_all() {
                if self.decision_level() == 0 {
                    self.counters.conflicts += 1;
                    self.ok = false;
                    return Some(Outcome::Unsat);
                }
                // At most `conflict_limit` conflicts are analysed in total.
                if self.counters.conflicts >= conflict_limit {
                    return Some(Outcome::Unknown);
                }
                self.counters.conflicts += 1;
                here += 1;
                let (bt, lbd) = self.analyze(conflict);
                self.backtrack(bt);
                if self.learnt.len() == 1 {
                    self.enqueue(self.learnt[0], NO_REASON);
                } else {
                    let learnt = std::mem::take(&mut self.learnt);
                    let cref = self.alloc(&learnt, true, lbd);
                    self.learnt = learnt;
                    self.learnts.push(cref);
                    self.attach(cref);
                    self.enqueue(self.learnt[0], cref);
                }
                self.counters.learnt_clauses += 1;
                self.var_inc /= 0.95;
            } else {
                if here >= budget {
                    self.backtrack(0);
                    return None;
                }
                if self.counters.conflicts >= self.next_reduce {
                    self.reduce_interval += self.params.reduce_inc;
                    self.next_reduce = self.counters.conflicts + self.reduce_interval;
                    self.reduce();
                } else if self.wasted > 1 << 16 && self.wasted * 2 > self.arena.len() {
                    // Freed explanations alone can fill the arena between reductions.
                    self.compact();
                }
                if self.unsat_orig == 0 {
                    return Some(Outcome::Sat);
                }
                let v = loop {
                    match self.heap.pop(&self.activity) {
                        None => return Some(Outcome::Sat),
                        Some(v) if self.assign[v as usize] == UNDEF => break v,
                        Some(_) => {}
                    }
                };
                self.counters.decisions += 1;
                self.trail_lim.push(self.trail.len() as u32);
                let lit = v << 1 | (!self.polarity[v as usize]) as u32;
                self.enqueue(lit, NO_REASON);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn satisfies(cnf: &[Vec<u32>], model: &dyn Fn(u32) -> bool) -> bool {
        cnf.iter()
            .all(|c| c.iter().any(|&l| model(l >> 1) == (l & 1 == 0)))
    }

    fn solve(n: usize, cnf: &[Vec<u32>]) -> (Outcome, bool) {
        let mut s = Solver::new(n, NoTheory, Params::default());
        for c in cnf {
            s.add_clause(c);
        }
        let o = s.solve(u64::MAX);
        let model_ok = o == Outcome::Sat && satisfies(cnf, &|v| s.model_value(v));
        (o, model_ok)
    }

    #[test]
    fn luby_sequence() {
        let s: Vec<f64> = (0..15).map(|i| luby(2.0, i)).collect();
        assert_eq!(
            s,
            [1., 1., 2., 1., 1., 2., 4., 1., 1., 2., 1., 1., 2., 4., 8.]
        );
    }

    /// Three pigeons in two holes: variable `2 * p + h` puts pigeon `p` in hole `h`.
    #[test]
    fn pigeonhole_three_into_two_is_unsatisfiable() {
        let var = |p: u32, h: u32| 2 * p + h;
        let mut cnf: Vec<Vec<u32>> = (0..3)
            .map(|p| vec![var(p, 0) << 1, var(p, 1) << 1])
            .collect();
        for h in 0..2 {
            for p in 0..3 {
                for q in p + 1..3 {
                    cnf.push(vec![var(p, h) << 1 | 1, var(q, h) << 1 | 1]);
                }
            }
        }
        assert_eq!(solve(6, &cnf).0, Outcome::Unsat);
        // With one pigeon fewer it fits, and the model is checked.
        let two: Vec<Vec<u32>> = cnf
            .into_iter()
            .filter(|c| c.iter().all(|&l| l >> 1 < 4))
            .collect();
        assert_eq!(solve(4, &two), (Outcome::Sat, true));
    }

    /// An implication chain `x0 -> x1 -> ... -> x9` with `x0` and `NOT x9`: unsatisfiable by
    /// propagation alone; without `NOT x9` the model sets the whole chain.
    #[test]
    fn implication_chain() {
        let mut cnf: Vec<Vec<u32>> = (0..9u32).map(|i| vec![i << 1 | 1, (i + 1) << 1]).collect();
        cnf.push(vec![0]);
        assert_eq!(solve(10, &cnf), (Outcome::Sat, true));
        cnf.push(vec![9 << 1 | 1]);
        assert_eq!(solve(10, &cnf).0, Outcome::Unsat);
    }
}
